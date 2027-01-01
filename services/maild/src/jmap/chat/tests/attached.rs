// SPDX-License-Identifier: MIT OR Apache-2.0

//! Lines with files, from the send to the last pin.

use super::*;
use crate::files::{Files, blob_id, owner, tests::Stand};
use crate::mailstore::files as table;
use std::collections::{BTreeMap, BTreeSet};

struct Shared {
    f: Fixture,
    stand: Arc<Stand>,
    files: Arc<Files>,
}

const CAROL: &str = "carol@example.com";

impl Shared {
    async fn new() -> Self {
        let f = Fixture::new().await;
        let stand = Stand::new();
        let files = Self::start(&f, &stand);
        Self { f, stand, files }
    }

    fn start(f: &Fixture, stand: &Arc<Stand>) -> Arc<Files> {
        let stage = f.root.path().join("stage");
        let (files, _) = Files::new(
            f.store.mds().clone(),
            f.db.conn.clone(),
            stand.clone(),
            stage,
        );
        files.clear_stage().unwrap();
        f.store.set_files(Some(files.clone()));
        files
    }

    /// Start maild's part again, at the same time of day.
    fn restart(&mut self) {
        let later = self.files.testing.later();
        self.files = Self::start(&self.f, &self.stand);
        self.files.testing.pass(Duration::from_millis(later as u64));
    }

    fn owner(&self, account: i32) -> String {
        owner(&self.f.account(account).key)
    }

    async fn upload(&self, account: i32, name: &str, bytes: &[u8]) -> Value {
        let set = self.f.store.account_set(account).unwrap();
        let body = tokio_stream::iter([Ok::<_, String>(bytes.to_vec())]);
        let owner = self.owner(account);
        let size = bytes.len() as u64;
        let (file, _) = self
            .files
            .upload(set, owner, name.into(), "text/plain".into(), size, body)
            .await
            .unwrap();
        json!({"blob": blob_id(&file.hash), "name": name})
    }

    fn needed(&self, account: i32) -> Vec<String> {
        let set = account_id_to_setid(account);
        table::needed(self.f.store.mds(), &set, self.files.now()).unwrap()
    }

    fn assert_pins(&self, account: i32, files: &[&Value]) {
        let mut hashes: Vec<_> = files
            .iter()
            .map(|file| file["blob"].as_str().unwrap()[3..].to_owned())
            .collect();
        hashes.sort();
        assert_eq!(self.stand.pins(&self.owner(account)), hashes);
        assert_eq!(self.needed(account), hashes);
    }
}

fn with_files(to: &str, text: &str, files: &[&Value]) -> Value {
    let mut args = start(to, text);
    args["files"] = json!(files);
    args
}

#[tokio::test]
async fn chat_with_files_rechecks_both_mailboxes_after_pinning() {
    for (change, error) in [
        ("recipient lock", "forbiddenToSend"),
        ("sender allowlist", "forbiddenToSend"),
        ("recipient key", "forbiddenToSend"),
        ("sender quota", "overQuota"),
        ("recipient quota", "failed"),
        ("chat group", "forbiddenToSend"),
    ] {
        let s = Shared::new().await;
        let f = &s.f;
        let file = s.upload(f.alice, "file.txt", b"file").await;
        let gate = s.stand.gate.lock().await;
        let bob = s.owner(f.bob);
        s.stand.state.lock().unwrap().block_pin = Some(bob.clone());
        let race = async {
            while s.stand.state.lock().unwrap().block_pin.is_some() {
                tokio::task::yield_now().await;
            }
            match change {
                "sender quota" => f.update_quota(f.alice, 1),
                "recipient quota" => f.update_quota(f.bob, 1),
                "chat group" => f.set_group("example.com", "").await.unwrap(),
                _ => {
                    let (sql, account) = match change {
                        "recipient lock" => {
                            ("UPDATE accounts SET password='!unused' WHERE id=?1", f.bob)
                        }
                        "sender allowlist" => (
                            "UPDATE accounts SET allowed_recipients='[]' WHERE id=?1",
                            f.alice,
                        ),
                        "recipient key" => {
                            ("UPDATE accounts SET chat_key='changed' WHERE id=?1", f.bob)
                        }
                        _ => unreachable!(),
                    };
                    f.db.conn.lock().unwrap().execute(sql, [account]).unwrap();
                }
            }
            drop(gate);
        };
        let request = json!({(PROPERTY):with_files(BOB, "first", &[&file])});
        let (result, ()) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(f.request(f.alice, request), race)
        })
        .await
        .unwrap();
        if error == "failed" {
            assert_eq!(
                result["created"]["line"]["state"], error,
                "{change}: {result}"
            );
            assert_eq!(f.copies(f.alice).len(), 1);
        } else {
            assert_eq!(
                result["notCreated"]["line"]["type"], error,
                "{change}: {result}"
            );
            assert!(f.copies(f.alice).is_empty());
        }
        assert!(f.copies(f.bob).is_empty());
        // A refused line lets its hold run out: 20 seconds of calls and 60 for a late one.
        s.files.testing.pass(Duration::from_secs(85));
        s.files.tidy().await;
        // maild never changes a key. It keeps the pins of one that it does not
        // know as removed.
        if change != "recipient key" {
            assert!(s.stand.pins(&bob).is_empty(), "{change}: a pin is left");
        }
    }
}

#[tokio::test]
async fn a_line_with_a_file_and_no_text_is_sent_and_found_by_its_name() {
    let s = Shared::new().await;
    let f = &s.f;
    f.mailbox(f.bob, "Inbox", Some("\\Inbox"));
    let file = s.upload(f.alice, "Käse holiday.pdf", b"bytes").await;
    let mut named = file.clone();
    // Only maild's own type and size count.
    named["type"] = json!("text/html");
    named["size"] = json!(1);
    let line = f.send(f.alice, with_files(BOB, "", &[&named])).await;
    assert_eq!(line["state"], "delivered");
    s.assert_pins(f.alice, &[&file]);
    s.assert_pins(f.bob, &[&file]);

    for account in [f.alice, f.bob] {
        let copy = f.copies(account)[0];
        let blob = f.store.get_email(account, copy).unwrap().blob_hash;
        let raw = f.store.mds().get_blob(&blob).unwrap();
        let message = parse(&raw).unwrap();
        assert_eq!(message.body_text(0).unwrap(), "");
        let record = message.attachments().next().unwrap();
        let record: Value = serde_json::from_slice(record.contents()).unwrap();
        assert_eq!(
            record,
            json!([{"blob": file["blob"], "name": "Käse holiday.pdf", "type": "text/plain", "size": 5}])
        );
        assert_eq!(message.attachment_count(), 1);
    }
    for account in [f.alice, f.bob] {
        let args = json!({"chatId": line["chatId"], "after": 0});
        let page = f.chat_call(account, "Chat/lines", args).await.unwrap();
        assert_eq!(page["lines"][0]["text"], "");
        assert_eq!(
            page["lines"][0]["files"],
            json!([{"blob": file["blob"], "name": "Käse holiday.pdf", "type": "text/plain", "size": 5}])
        );
    }
    f.send(f.alice, start(BOB, "no files")).await;
    let args = json!({"chatId": line["chatId"], "after": 1});
    let page = f.chat_call(f.bob, "Chat/lines", args).await.unwrap();
    assert_eq!(page["lines"][0]["text"], "no files");
    assert!(page["lines"][0].get("files").is_none());
    let find = |text: &'static str| {
        let f = &s.f;
        async move {
            let args = json!({"filter":{"text":text},(PROPERTY):{"show":"chats"}});
            let page = email::query(&f.db, &f.store, f.bob, args).await.unwrap();
            page["ids"].as_array().unwrap().len()
        }
    };
    assert_eq!(find("holiday").await, 1);
    assert_eq!(find("vnd").await, 0);
    f.store.rebuild_search_index(f.bob).unwrap();
    assert_eq!(find("holiday").await, 1);
}

#[tokio::test]
async fn a_hash_that_is_not_yours_reads_like_one_that_does_not_exist() {
    let s = Shared::new().await;
    let f = &s.f;
    let secret = s.upload(f.bob, "secret", b"bob's own").await;
    let absent = json!({"blob": blob_id(&"0".repeat(64)), "name": "secret"});
    let expected = f.refuse(f.alice, with_files(BOB, "", &[&absent])).await;
    assert_eq!(expected["type"], "invalidProperties");
    assert_eq!(expected["properties"], json!(["files"]));
    let mine = s.upload(f.alice, "mine", b"alice's own").await;
    let hash = &mine["blob"];
    for bad in [
        json!([secret]),
        json!([mine, secret]),
        json!([{"blob": hash}]),
        json!([{"blob": hash, "name": ""}]),
        json!([{"blob": hash, "name": "a/b"}]),
        json!([{"blob": hash, "name": "a\nb"}]),
        json!([{"blob": hash, "name": "x".repeat(256)}]),
        json!([{"blob": hash, "name": "a", "url": "https://example.com/"}]),
        json!([{"blob": hash.as_str().unwrap().to_uppercase(), "name": "a"}]),
        json!([{"blob": &hash.as_str().unwrap()[3..], "name": "a"}]),
        json!([hash]),
        json!({"blob": hash, "name": "a"}),
        json!(vec![mine.clone(); 11]),
    ] {
        let mut args = start(BOB, "text");
        args["files"] = bad.clone();
        assert_eq!(f.refuse(f.alice, args).await, expected, "{bad}");
    }
    assert!(f.copies(f.alice).is_empty() && f.copies(f.bob).is_empty());
    s.assert_pins(f.alice, &[&mine]);

    // Being sent it gives the right, and losing the line takes it away.
    f.send(f.bob, with_files(ALICE, "", &[&secret])).await;
    f.send(f.alice, with_files(BOB, "back", &[&secret])).await;
    for copy in f.copies(f.alice) {
        f.store.delete_email(f.alice, copy).unwrap();
    }
    assert_eq!(
        f.refuse(f.alice, with_files(BOB, "", &[&secret])).await,
        expected
    );
    s.files.tidy().await;
    s.assert_pins(f.alice, &[&mine]);
    s.assert_pins(f.bob, &[&secret]);
}

#[tokio::test]
async fn a_line_in_the_trash_gives_no_right_but_keeps_its_file() {
    let s = Shared::new().await;
    let f = &s.f;
    let file = s.upload(f.bob, "a", b"bytes").await;
    let line = f.send(f.bob, with_files(ALICE, "", &[&file])).await;
    let patch = json!({"update":{(line["chatId"].as_str().unwrap()): {"trashTo": 1}}});
    let set = f.chat_call(f.alice, "Chat/set", patch).await.unwrap();
    assert!(set["updated"].is_object(), "{set}");
    f.refuse(f.alice, with_files(BOB, "", &[&file])).await;
    s.files.tidy().await;
    s.assert_pins(f.alice, &[&file]);
}

#[tokio::test]
async fn a_retry_needs_the_same_files_in_the_same_order() {
    let s = Shared::new().await;
    let f = &s.f;
    let one = s.upload(f.alice, "one", b"1").await;
    let two = s.upload(f.alice, "two", b"2").await;
    let args = with_files(BOB, "text", &[&one, &two]);
    let line = f.send(f.alice, args.clone()).await;
    // The uploads run out, but the line itself is the right to a Retry.
    s.files.testing.pass(Duration::from_secs(25 * 3600));
    s.files.tidy().await;
    s.stand.state.lock().unwrap().down = true;
    assert_eq!(f.send(f.alice, args.clone()).await["id"], line["id"]);
    s.stand.state.lock().unwrap().down = false;
    let mut renamed = two.clone();
    renamed["name"] = json!("three");
    for files in [
        json!([two, one]),
        json!([one]),
        json!([one, renamed]),
        json!([]),
    ] {
        let mut changed = args.clone();
        changed["files"] = files;
        let error = f.refuse(f.alice, changed).await;
        assert_eq!(error["properties"], json!(["files"]));
        assert_eq!(
            error["description"],
            "This lineId is already used with different files."
        );
    }
    assert_eq!(f.copies(f.bob).len(), 1);
}

#[tokio::test]
async fn blobd_stops_during_a_send() {
    let s = Shared::new().await;
    let f = &s.f;
    let file = s.upload(f.alice, "a", b"bytes").await;
    // Before the question whether files are on, and before the sender's pin.
    for calls in [0, 1] {
        s.stand.state.lock().unwrap().calls_left = Some(calls);
        let error = f.refuse(f.alice, with_files(BOB, "", &[&file])).await;
        assert_eq!(error["type"], "serverUnavailable", "{error}");
        assert!(f.copies(f.alice).is_empty() && f.copies(f.bob).is_empty());
        s.stand.state.lock().unwrap().down = false;
    }
    // A line without files doesn't need blobd.
    s.stand.state.lock().unwrap().down = true;
    f.send(f.alice, start(BOB, "text")).await;
    s.stand.state.lock().unwrap().down = false;

    // Before the other person's pin: they get nothing, and a Retry works.
    s.stand.state.lock().unwrap().calls_left = Some(2);
    let args = with_files(BOB, "", &[&file]);
    let line = f.send(f.alice, args.clone()).await;
    assert_eq!(line["state"], "failed");
    assert_eq!(f.copies(f.bob).len(), 1);
    s.stand.state.lock().unwrap().down = false;
    let again = f.send(f.alice, args).await;
    assert_eq!(
        (&again["id"], &again["state"]),
        (&line["id"], &json!("delivered"))
    );
    s.files.testing.pass(Duration::from_secs(200));
    s.files.tidy().await;
    s.assert_pins(f.alice, &[&file]);
    s.assert_pins(f.bob, &[&file]);
}

/// blobd's lane may come up at any time, so nobody's pins go before the
/// question.
#[tokio::test]
async fn a_send_asks_for_a_lane_before_each_persons_pins() {
    let s = Shared::new().await;
    let f = &s.f;
    let one = s.upload(f.alice, "one", b"1").await;
    let two = s.upload(f.alice, "two", b"2").await;
    s.stand.state.lock().unwrap().calls.clear();
    f.send(f.alice, with_files(BOB, "", &[&one, &two])).await;
    let (ask, pin) = ("blob.props.get", "blob.pin");
    assert_eq!(
        s.stand.state.lock().unwrap().calls,
        [ask, pin, pin, ask, pin, pin]
    );
    s.stand.state.lock().unwrap().lane = "192.0.2.1:9000".into();
    let error = f.refuse(f.alice, with_files(BOB, "", &[&one])).await;
    assert_eq!(error["type"], "serverUnavailable", "{error}");
}

#[tokio::test]
async fn a_full_share_at_the_other_end_fails_the_line() {
    let s = Shared::new().await;
    let f = &s.f;
    let file = s.upload(f.alice, "a", &[7; 1000]).await;
    s.upload(f.bob, "b", &[8; 600]).await;
    s.stand.state.lock().unwrap().share = 1500;
    let line = f.send(f.alice, with_files(BOB, "", &[&file])).await;
    assert_eq!(line["state"], "failed");
    assert!(f.copies(f.bob).is_empty());
    s.files.tidy().await;
    s.assert_pins(f.alice, &[&file]);
}

#[tokio::test]
async fn one_person_deletes_what_two_people_have() {
    let s = Shared::new().await;
    let f = &s.f;
    let hers = s.upload(f.alice, "hers", b"same bytes").await;
    let his = s.upload(f.bob, "his", b"same bytes").await;
    assert_eq!(hers["blob"], his["blob"]);
    create_account(&f.db, CAROL);
    let line = f.send(f.alice, with_files(CAROL, "", &[&hers])).await;
    s.files.testing.pass(Duration::from_secs(12 * 3600));
    s.upload(f.bob, "his", b"same bytes").await;
    s.files.testing.pass(Duration::from_secs(13 * 3600));
    f.store.delete_email(f.alice, item(&line["id"])).unwrap();
    s.files.tidy().await;
    s.assert_pins(f.alice, &[]);
    s.assert_pins(f.bob, &[&his]);
    let path = s.stand.path(&his["blob"].as_str().unwrap()[3..]);
    assert_eq!(std::fs::read(path).unwrap(), b"same bytes");
}

#[tokio::test]
async fn a_deleted_line_leaves_its_file_in_the_share_of_who_reads_it() {
    let s = Shared::new().await;
    let f = &s.f;
    let file = s.upload(f.alice, "a", &[7; 4_000_000]).await;
    let line = f.send(f.alice, with_files(BOB, "", &[&file])).await;
    let hash = file["blob"].as_str().unwrap()[3..].to_owned();
    let set = account_id_to_setid(f.alice);
    let stalled = s.files.download(set, &hash).await.unwrap();
    s.files.testing.pass(Duration::from_secs(25 * 3600));
    f.store.delete_email(f.alice, item(&line["id"])).unwrap();
    s.files.tidy().await;
    assert!(s.needed(f.alice).is_empty());
    assert_eq!(s.stand.pins(&s.owner(f.alice)), [hash]);
    drop(stalled);
    tokio::time::timeout(Duration::from_secs(10), async {
        while !s.stand.pins(&s.owner(f.alice)).is_empty() {
            s.files.tidy().await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    s.assert_pins(f.alice, &[]);
    s.assert_pins(f.bob, &[&file]);
}

/// maild starts with files on, the real mail stores, and an accounts database
/// that is new, or older than these accounts.
#[tokio::test]
async fn a_wrong_accounts_database_costs_nobody_a_file() {
    let s = Shared::new().await;
    let f = &s.f;
    let file = s.upload(f.alice, "a", b"bytes").await;
    f.send(f.alice, with_files(BOB, "", &[&file])).await;
    let upload = s.upload(f.bob, "b", b"only uploaded").await;
    for others in [0, 3] {
        let place = tempfile::tempdir().unwrap();
        let path = |name| place.path().join(name).to_str().unwrap().to_owned();
        let wrong = Db::connect(&path("mail.db"), &path("blobs")).await.unwrap();
        wrong.migrate().await.unwrap();
        for n in 0..others {
            create_account(&wrong, &format!("other{n}@example.com"));
        }
        let (files, _) = Files::new(
            f.store.mds().clone(),
            wrong.conn.clone(),
            s.stand.clone(),
            f.root.path().join("stage"),
        );
        files.tidy().await;
        s.assert_pins(f.alice, &[&file]);
        s.assert_pins(f.bob, &[&file, &upload]);
        // Not even what has run out by now.
        files.testing.pass(Duration::from_secs(48 * 3600));
        files.tidy().await;
        s.assert_pins(f.alice, &[&file]);
        s.assert_pins(f.bob, &[&file, &upload]);
        assert_eq!(s.stand.stored().len(), 2);
    }
    // With the right one all goes on, and a real removal counts.
    remove_account(&f.db.conn, f.bob);
    s.files.tidy().await;
    s.assert_pins(f.alice, &[&file]);
    assert_eq!(s.stand.stored().len(), 1);
    assert!(s.needed(f.bob).is_empty());
}

#[tokio::test]
async fn a_retry_leaves_the_first_pin_held_until_its_call_expires() {
    let s = Shared::new().await;
    let f = &s.f;
    let bob = s.owner(f.bob);
    let file = s.upload(f.alice, "a", b"same").await;
    s.upload(f.bob, "b", b"same").await;
    let hash = &file["blob"].as_str().unwrap()[3..];

    // Both lane checks and the sender's pin succeed. Bob's pin gets no answer.
    let args = with_files(BOB, "", &[&file, &file]);
    s.stand.state.lock().unwrap().calls_left = Some(3);
    assert_eq!(f.send(f.alice, args.clone()).await["state"], "failed");
    s.stand.state.lock().unwrap().down = false;
    // A hold of the retry would last 30 seconds longer than the first one.
    s.files.testing.pass(Duration::from_secs(30));
    let line = f.send(f.alice, args).await;
    assert_eq!(line["state"], "delivered");
    s.files.tidy().await;
    s.assert_pins(f.bob, &[&file]);

    remove_account(&f.db.conn, f.bob);
    s.files.tidy().await;
    assert!(s.needed(f.bob).is_empty());
    assert_eq!(s.stand.pins(&bob), [hash]);
    s.assert_pins(f.alice, &[&file]);

    // One distinct hash allows two 10-second calls and 60 seconds for a late call:
    // 80 seconds from the first send, of which 30 have passed.
    s.files.testing.pass(Duration::from_secs(45));
    s.files.tidy().await;
    assert_eq!(s.stand.pins(&bob), [hash]);
    s.files.testing.pass(Duration::from_secs(10));
    s.files.tidy().await;
    assert!(s.stand.pins(&bob).is_empty());
    s.assert_pins(f.alice, &[&file]);
}

/// xorshift64*, so that a printed seed repeats a run.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33) as usize % limit
    }

    fn of<'a, T>(&mut self, items: &'a [T]) -> Option<&'a T> {
        (!items.is_empty()).then(|| &items[self.below(items.len())])
    }
}

/// Run a request that may stop as a crash would.
fn until_stop<T>(work: impl Future<Output = T>) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(work))
    }))
    .ok()
}

#[tokio::test(flavor = "multi_thread")]
async fn random_steps_leave_exactly_the_pins_that_are_needed() {
    let seed = std::env::var("FILES_SEED")
        .ok()
        .and_then(|seed| seed.parse().ok())
        .unwrap_or_else(|| datetime::Utc::now().timestamp_micros() as u64);
    println!("FILES_SEED={seed}");
    let mut random = Random(seed | 1);
    let mut s = Shared::new().await;
    let addresses = [ALICE, BOB, CAROL];
    let mut people = [s.f.alice, s.f.bob, create_account(&s.f.db, CAROL)];
    // Everyone there ever was, with their owner in blobd.
    let mut owners: Vec<_> = people.iter().map(|id| (*id, s.owner(*id))).collect();
    let contents: Vec<Vec<u8>> = (0..6).map(|n| vec![n as u8; 100 + n]).collect();
    let hashes: Vec<_> = contents
        .iter()
        .map(|bytes| blake3::hash(bytes).to_hex().to_string())
        .collect();
    let mut reached = BTreeMap::new();
    let mut seen = [0usize; 7];
    for step in 0..8_000 {
        // Go on until chance has stopped it at every point.
        if step >= 800 && reached.len() == 7 {
            break;
        }
        s.f.db
            .conn
            .lock()
            .unwrap()
            .execute("DELETE FROM mail_chat_rate", [])
            .unwrap();
        let who = random.below(3);
        let account = people[who];
        let kind = random.below(12);
        let stops: &[_] = match kind {
            0..=2 => &["held", "put", "uploaded"],
            3..=7 => &["held", "pinned", "sender filed", "peer filed"],
            _ => &["unpinned"],
        };
        let stop = (random.below(2) == 0).then(|| *random.of(stops).unwrap());
        s.files.testing.stop_at(stop);
        let mut cut = false;
        if random.below(10) == 0 {
            s.stand.state.lock().unwrap().calls_left = Some(random.below(8));
        }
        match kind {
            0..=2 => {
                let set = s.f.store.account_set(account).unwrap();
                let bytes = random.of(&contents).unwrap().clone();
                let size = bytes.len() as u64;
                let body = tokio_stream::iter([Ok::<_, String>(bytes)]);
                let (name, kind) = ("a".into(), "text/plain".into());
                let done =
                    until_stop(
                        s.files
                            .upload(set, s.owner(account), name, kind, size, body),
                    );
                seen[0] += usize::from(matches!(done, Some(Ok(_))));
            }
            3..=7 => {
                // Own uploads, forwards and files that were never theirs.
                let set = account_id_to_setid(account);
                let named: Vec<_> = (0..1 + random.below(2))
                    .map(|_| random.of(&hashes).unwrap().clone())
                    .collect();
                let now = s.files.now();
                let theirs = named.iter().all(|hash| {
                    table::readable(s.f.store.mds(), &set, hash, now)
                        .unwrap()
                        .is_some()
                });
                let files: Vec<_> = named
                    .iter()
                    .map(|hash| json!({"blob": blob_id(hash), "name": "a"}))
                    .collect();
                let mut args = start(addresses[(who + 1 + random.below(2)) % 3], "");
                // A failed line would block the next one in its chat.
                args["topic"] = json!(format!("{step}"));
                args["files"] = json!(files);
                let quiet = stop.is_none() && s.stand.state.lock().unwrap().calls_left.is_none();
                let answer = until_stop(s.f.request(account, json!({(PROPERTY): args.clone()})));
                let created = answer
                    .as_ref()
                    .is_some_and(|a| a["created"]["line"].is_object());
                assert!(
                    theirs || !created,
                    "step {step}: sent a file they don't have"
                );
                assert!(!quiet || created == theirs, "step {step}: {answer:?}");
                seen[1] += usize::from(created);
                seen[2] += usize::from(!theirs);
                if theirs && random.below(2) == 0 {
                    let mut state = s.stand.state.lock().unwrap();
                    // The retry gets an answer. The call before it may still run.
                    cut |= state.down;
                    (state.down, state.calls_left) = (false, None);
                    drop(state);
                    s.files.testing.stop_at(None);
                    until_stop(s.f.request(account, json!({(PROPERTY): args})));
                }
            }
            8..=9 => {
                if let Some(copy) = random.of(&s.f.store_items(account)) {
                    s.f.store.delete_email(account, *copy).unwrap();
                    seen[3] += 1;
                }
            }
            10 => {
                s.files.testing.pass(Duration::from_secs(13 * 3600));
                seen[4] += 1;
            }
            _ => {
                if random.below(3) == 0 {
                    remove_account(&s.f.db.conn, account);
                    people[who] = create_account(&s.f.db, addresses[who]);
                    owners.push((people[who], s.owner(people[who])));
                    seen[5] += 1;
                }
            }
        }
        until_stop(s.files.tidy());
        s.files.testing.stop_at(None);
        for point in s.files.testing.stopped.lock().unwrap().drain(..) {
            *reached.entry(point).or_insert(0) += 1;
        }
        {
            let mut state = s.stand.state.lock().unwrap();
            state.calls_left = None;
            cut |= std::mem::replace(&mut state.down, false);
        }
        if stop.is_some() || cut {
            seen[6] += 1;
            s.restart();
            // The longest that a call from before could still run in blobd.
            s.files.testing.pass(Duration::from_secs(300));
        }
        s.files.tidy().await;

        let mut all = BTreeSet::new();
        for (id, owner) in &owners {
            let needed = if people.contains(id) {
                s.needed(*id)
            } else {
                Vec::new()
            };
            assert_eq!(
                s.stand.pins(owner),
                needed,
                "step {step} (kind {kind}, stop {stop:?}, blobd cut {cut}), account {id}"
            );
            all.extend(needed);
        }
        assert_eq!(
            s.stand.stored(),
            all.into_iter().collect::<Vec<_>>(),
            "step {step}"
        );
    }
    println!(
        "uploads, sends, refused, deletes, half days, removals, restarts: {seen:?}; stops: {reached:?}"
    );
    // Each kind of step did happen, and a stop at each point.
    assert!(seen.iter().all(|count| *count > 0), "{seen:?}");
    assert_eq!(reached.len(), 7, "{reached:?}");
}

#[tokio::test]
async fn small_groups_files_survive_removal() {
    let s = Shared::new().await;
    let f = &s.f;
    let c = create_account(&f.db, CAROL);
    let file = s.upload(f.alice, "brief.txt", b"one").await;
    let hash = &file["blob"].as_str().unwrap()[3..];
    let id = f
        .send(
            f.alice,
            json!({"to":[BOB,CAROL],"lineId":Uuid::new_v4(),"text":"","files":[file]}),
        )
        .await["chatId"]
        .clone();
    let row = f
        .chat_call(f.alice, "Chat/get", json!({"ids":[id]}))
        .await
        .unwrap();
    let bob = row["list"][0]["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["email"] == BOB)
        .unwrap();
    f.send(
        f.alice,
        json!({"id":id,"lineId":Uuid::new_v4(),"remove":[bob["id"]],"text":""}),
    )
    .await;
    for account in [f.alice, f.bob, c] {
        s.assert_pins(account, &[&file]);
        assert!(
            s.files
                .download(account_id_to_setid(account), hash)
                .await
                .is_some()
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn small_groups_handoff_and_removal() {
    for point in ["prepared", "rejoin", "pin", "filing"] {
        let s = Shared::new().await;
        let f = &s.f;
        let carol = create_account(&f.db, CAROL);
        let id = f
            .send(
                f.alice,
                json!({"to":[BOB,CAROL],"lineId":Uuid::new_v4(),"text":"start"}),
            )
            .await["chatId"]
            .clone();
        let row = f
            .chat_call(f.alice, "Chat/get", json!({"ids":[id]}))
            .await
            .unwrap();
        let bob = row["list"][0]["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["email"] == BOB)
            .unwrap();
        let file = s.upload(f.alice, "brief.txt", b"one").await;
        let hash = &file["blob"].as_str().unwrap()[3..];
        let args = json!({"id":id,"lineId":Uuid::new_v4(),"text":"secret","files":[file]});
        let remove = json!({"id":id,"lineId":Uuid::new_v4(),"remove":[bob["id"]],"text":""});
        let gate = s.stand.gate.lock().await;
        let pause = if point == "pin" {
            s.stand.state.lock().unwrap().block_pin = Some(s.owner(f.bob));
            None
        } else {
            let where_at = if point == "filing" {
                "filing"
            } else {
                "prepared"
            };
            Some(f.store.groups.pause_at(where_at, f.bob))
        };
        let race = async {
            if let Some((wait, go)) = pause {
                wait.await.unwrap();
                assert_eq!(s.stand.pins(&s.owner(f.bob)), [hash]);
                if point == "filing" {
                    let removal = f.send(carol, remove);
                    tokio::pin!(removal);
                    assert!(
                        tokio::time::timeout(Duration::from_millis(200), &mut removal)
                            .await
                            .is_err()
                    );
                    go.send(()).unwrap();
                    removal.await;
                } else {
                    f.send(carol, remove).await;
                    if point == "rejoin" {
                        f.send(
                            carol,
                            json!({"id":id,"lineId":Uuid::new_v4(),"add":[BOB],"text":""}),
                        )
                        .await;
                    }
                    go.send(()).unwrap();
                }
            } else {
                while s.stand.state.lock().unwrap().block_pin.is_some() {
                    tokio::task::yield_now().await;
                }
                f.send(carol, remove).await;
                drop(gate);
            }
        };
        tokio::time::timeout(Duration::from_secs(8), async {
            tokio::join!(f.send(f.alice, args.clone()), race);
        })
        .await
        .unwrap();
        let line = f.send(f.alice, args).await;
        let filed = point == "filing";
        if filed {
            assert_eq!(line["copies"]["delivered"], 2);
        } else {
            assert_eq!(
                line["copies"]["missing"],
                json!([{"email":BOB,"state":"dropped"}])
            );
        }
        let page = f
            .chat_call(f.bob, "Chat/lines", json!({"chatId":id}))
            .await
            .unwrap();
        assert_eq!(
            page["lines"]
                .as_array()
                .unwrap()
                .iter()
                .any(|l| l["text"] == "secret"),
            filed
        );
        s.files.tidy().await;
        assert_eq!(
            s.files
                .download(account_id_to_setid(f.bob), hash)
                .await
                .is_some(),
            filed
        );
        if !filed {
            s.assert_pins(f.bob, &[]);
        }
    }
}
