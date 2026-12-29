// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

const ANN: &str = "ann@example.com";

#[tokio::test]
async fn people_old_store() {
    let f = Fixture::new().await;
    assert!(f.store.people_ready(f.alice));
    let inbox = f.mailbox(f.alice, "Inbox", Some("\\Inbox"));
    let sent = f.mailbox(f.alice, "Sent", Some("\\Sent"));
    let set = account_id_to_setid(f.alice);
    let id = f.letter(
        f.alice,
        sent,
        "From: alice@example.com\r\nTo: Ann <ann@example.com>",
        1,
    );
    f.letter(
        f.alice,
        inbox,
        "From: bob@example.com, ann@example.com\r\nTo: alice@example.com",
        2,
    );
    for chats in [false, true] {
        if chats {
            f.send(f.alice, start(BOB, "hello")).await;
        }
        f.store
            .mds()
            .with_set_tx(&set, |tx| {
                tx.tx()
                    .execute_batch(
                        "DROP TRIGGER mail_address_change;
                DROP TRIGGER mail_address_role;
                DROP TABLE mail_addresses;
                DELETE FROM schema_meta WHERE key='mail_addresses_ready';",
                    )
                    .unwrap();
                Ok(())
            })
            .unwrap();
        assert!(!f.store.people_ready(f.alice));
        assert_eq!(
            email::query(
                &f.db,
                &f.store,
                f.alice,
                json!({(PROPERTY):{"show":"mail"}})
            )
            .await
            .unwrap()["total"],
            1
        );
        f.store.backfill_addresses(&set).unwrap();
        assert!(f.store.people_ready(f.alice));
        f.store.backfill_addresses(&set).unwrap();
        let page = f.person(f.alice, ANN).await;
        assert_eq!(page["total"], 2);
        assert_eq!(page["ids"][1], id);
        assert_eq!(
            f.person(f.alice, BOB).await["total"],
            if chats { 2 } else { 1 }
        );
        let people = f.people(f.alice, 20).await;
        let ann = people["people"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["email"] == ANN)
            .unwrap();
        assert_eq!(ann["name"], "Ann");
        assert_eq!(ann["unread"], 1);
    }
}

#[tokio::test]
async fn people_moves_and_deletion() {
    let f = Fixture::new().await;
    let archive = f.mailbox(f.alice, "Archive", Some("\\Archive"));
    let drafts = f.mailbox(f.alice, "Drafts", Some("\\Drafts"));
    let sent = f.mailbox(f.alice, "Sent", Some("\\Sent"));
    let raw = b"From: other@example.com\r\nTo: ann@example.com\r\n\r\nhello";
    let blob = f.store.put_blob(raw).unwrap();
    let envelope = email::build_envelope(&parse(raw).unwrap());
    let (id, _) = f
        .store
        .create_with_memberships(
            f.alice,
            &[drafts],
            blob,
            envelope,
            &[],
            Flags(0),
            Tags::new(),
            1,
            false,
            0,
        )
        .unwrap();
    let draft = f.person(f.alice, ANN).await;
    assert_eq!(draft["total"], 0);
    assert_eq!(f.people(f.alice, 20).await["people"], json!([]));
    f.store.move_email(f.alice, id, sent).unwrap();
    let posted = f.person(f.alice, ANN).await;
    assert_ne!(draft["queryState"], posted["queryState"]);
    assert_eq!(posted["ids"], json!([id.0.to_string()]));
    assert_eq!(f.people(f.alice, 20).await["people"][0]["email"], ANN);
    f.store.move_email(f.alice, id, archive).unwrap();
    assert_eq!(f.people(f.alice, 20).await["people"], json!([]));
    let filed = f.person(f.alice, ANN).await;
    assert_eq!(filed["total"], 1);
    use crate::mailstore::MailboxRole;
    for role in [MailboxRole::Junk, MailboxRole::Archive] {
        f.store
            .update_mailbox(f.alice, archive, None, None, Some(Some(role)), None, None)
            .unwrap();
        let page = f.person(f.alice, ANN).await;
        assert_ne!(filed["queryState"], page["queryState"]);
        assert_eq!(page["total"], if role == MailboxRole::Junk { 0 } else { 1 });
    }
    f.store.delete_email(f.alice, id).unwrap();
    let gone = f.person(f.alice, ANN).await;
    assert_eq!(gone["total"], 0);
    assert_ne!(posted["queryState"], gone["queryState"]);
}

#[tokio::test]
#[ignore = "release timing on 100,000 messages, 5,000 people and 200 chats"]
async fn people_timings() {
    use std::time::Instant;
    let f = Fixture::new().await;
    let inbox = f.mailbox(f.alice, "Inbox", Some("\\Inbox"));
    let sent = f.mailbox(f.alice, "Sent", Some("\\Sent"));
    let mut outgoing = Vec::new();
    let mut incoming = Vec::new();
    for n in 0..5000 {
        let address = format!("peer{n}@example.com");
        if n < 200 {
            let peer = create_account(&f.db, &address);
            f.send(peer, start(ALICE, "hello")).await;
        }
        for (source, target, batch) in [
            (ALICE, address.as_str(), &mut outgoing),
            (address.as_str(), ALICE, &mut incoming),
        ] {
            let raw = format!(
                "From: Sender <{source}>\r\nTo: {target}\r\nSubject: subject {n}\r\n\r\nmessage {n}"
            );
            let blob = f.store.put_blob(raw.as_bytes()).unwrap();
            batch.push(import(blob, &parse(raw.as_bytes()).unwrap(), n));
        }
    }
    for i in 0..10 {
        for (folder, letters) in [(sent, &outgoing), (inbox, &incoming)] {
            for chunk in letters.chunks(500) {
                let batch = chunk
                    .iter()
                    .map(|entry| EmailImport {
                        blob: entry.blob,
                        envelope: entry.envelope.clone(),
                        received_at: entry.received_at + i * 10000,
                        flags: Flags(0),
                        tags: Tags::new(),
                        in_reply_to: vec![],
                    })
                    .collect();
                f.store.append_emails(f.alice, folder, batch).unwrap();
            }
        }
    }
    fn report(label: &str, mut times: Vec<f64>) -> (f64, f64) {
        times.sort_by(f64::total_cmp);
        let n = times.len();
        let median = times[n / 2];
        let p95 = times[(95 * n).div_ceil(100) - 1];
        println!("{label} n={n} median_ms={median:.4} p95_ms={p95:.4}");
        (median, p95)
    }
    let mut mixed = Vec::new();
    let mut people = Vec::new();
    let mut contact = Vec::new();
    let mut contact_search = Vec::new();
    let mut contact_common_search = Vec::new();
    for i in 0..23 {
        let now = Instant::now();
        let page = f
            .person(f.alice, &format!("peer{}@example.com", i * 7))
            .await;
        let elapsed = now.elapsed().as_secs_f64() * 1000.;
        assert_eq!(page["total"], 21);
        if i >= 2 {
            mixed.push(elapsed);
        }
        let now = Instant::now();
        let list = f.people(f.alice, 20).await;
        let elapsed = now.elapsed().as_secs_f64() * 1000.;
        assert_eq!(list["people"].as_array().unwrap().len(), 20);
        assert_eq!(list["more"], true);
        if i >= 2 {
            people.push(elapsed);
        }
        let addresses: Vec<_> = (0..10)
            .map(|n| format!("peer{}@example.com", i * 7 + n))
            .collect();
        for (filter, total, times) in [
            (json!({}), 210, &mut contact),
            (
                json!({"text":format!("message {}", i * 7)}),
                20,
                &mut contact_search,
            ),
            (json!({"text":"message"}), 200, &mut contact_common_search),
        ] {
            let args = json!({"filter":filter,(PROPERTY):{"show":"all","person":addresses}});
            let now = Instant::now();
            let page = email::query(&f.db, &f.store, f.alice, args).await.unwrap();
            let elapsed = now.elapsed().as_secs_f64() * 1000.;
            assert_eq!(page["total"], total);
            if i >= 2 {
                times.push(elapsed);
            }
        }
    }
    report("person", mixed);
    report("Chat/people", people);
    for (label, times) in [
        ("person (10 addresses)", contact),
        ("person (10 addresses, search)", contact_search),
        (
            "person (10 addresses, common search)",
            contact_common_search,
        ),
    ] {
        let (median, p95) = report(label, times);
        assert!(
            median < 50. && p95 < 100.,
            "{label} exceeded the timing target"
        );
    }
    let mut writes = Vec::new();
    for letter in incoming.into_iter().take(1001) {
        let now = Instant::now();
        f.store.append_emails(f.alice, inbox, vec![letter]).unwrap();
        writes.push(now.elapsed().as_secs_f64() * 1000.);
    }
    report("single append", writes);
}

impl Fixture {
    async fn people(&self, account: i32, limit: u64) -> Value {
        crate::jmap::dispatch(
            &self.db,
            &self.store,
            &self.domains,
            &self.aliases,
            account,
            "Chat/people",
            json!({"limit":limit}),
            &self.classifier,
        )
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn people_eligibility_names_and_aliases() {
    let f = Fixture::new().await;
    let empty = json!({"accountId":f.alice.to_string(),"people":[],"more":false});
    assert_eq!(f.people(f.alice, 20).await, empty);
    for n in [0, 101] {
        assert!(
            methods::people(&f.db, &f.store, &f.aliases, f.alice, json!({"limit":n}))
                .await
                .is_err()
        );
    }
    let inbox = f.mailbox(f.alice, "Inbox", Some("\\Inbox"));
    let archive = f.mailbox(f.alice, "Archive", Some("\\Archive"));
    let sent = f.mailbox(f.alice, "Sent", Some("\\Sent"));
    let id = f.letter(
        f.alice,
        inbox,
        "From: Ann <ann@example.com>\r\nTo: alice@example.com",
        1000,
    );
    f.store
        .add_memberships(f.alice, item(&json!(id)), &[archive])
        .unwrap();
    assert_eq!(f.people(f.alice, 20).await, empty);
    let alias = "other@example.com";
    f.aliases
        .set(
            RecordKey::collection(aliases::namespace_name(), alias),
            PropValue::Object(std::collections::BTreeMap::from([
                ("address".into(), PropValue::String(alias.into())),
                ("target".into(), PropValue::String(ALICE.into())),
                ("enabled".into(), PropValue::Bool(true)),
            ])),
            opts(Version::zero()),
        )
        .await
        .unwrap();
    f.letter(f.alice,archive,"From: OTHER@example.com\r\nTo: ann@example.com, alice@example.com, other@example.com\r\nCc: bob@example.com",2000);
    assert_eq!(
        f.people(f.alice, 20).await,
        json!({"accountId":f.alice.to_string(),"more":false,
        "people":[{"email":ANN,"name":"Ann","unread":1,"newestAt":"1970-01-01T00:00:02.000Z"}]})
    );
    let name = "A".repeat(205);
    f.letter(
        f.alice,
        inbox,
        &format!("From: {name} <Ann@example.com>"),
        3000,
    );
    f.letter(
        f.alice,
        sent,
        "From: unknown@example.com\r\nTo: bob@example.com",
        3000,
    );
    let top = f.people(f.alice, 1).await;
    assert_eq!(top["more"], true);
    assert_eq!(top["people"].as_array().unwrap().len(), 1);
    assert_eq!(top["people"][0]["email"], ANN);
    assert_eq!(top["people"][0]["name"], "A".repeat(200));
    assert_eq!(top["people"][0]["unread"], 2);
    assert_eq!(f.people(f.alice, 100).await["people"][1]["email"], BOB);
    f.store
        .set_keywords(f.alice, item(&json!(id)), Flags(Flags::SEEN), Tags::new())
        .unwrap();
    assert_eq!(f.people(f.alice, 20).await["people"][0]["unread"], 1);
}

#[tokio::test]
async fn people_chat_order_and_mute() {
    let f = Fixture::new().await;
    let sent = f.mailbox(f.alice, "Sent", Some("\\Sent"));
    f.letter(
        f.alice,
        sent,
        "From: alice@example.com\r\nTo: ann@example.com",
        1,
    );
    f.db.conn
        .lock()
        .unwrap()
        .execute("UPDATE accounts SET name='Bob' WHERE id=?1", [f.bob])
        .unwrap();
    let line = f.send(f.bob, start(ALICE, "one")).await;
    f.send(f.bob, start(ALICE, "two")).await;
    let newest = f.people(f.alice, 20).await;
    assert_eq!(newest["people"][0]["email"], BOB);
    assert_eq!(newest["people"][0]["name"], "Bob");
    assert_eq!(newest["people"][0]["unread"], 1);
    let id = line["chatId"].as_str().unwrap();
    f.chat_call(f.alice, "Chat/set", json!({"update":{(id):{"muted":true}}}))
        .await
        .unwrap();
    f.letter(
        f.alice,
        sent,
        "From: alice@example.com\r\nTo: ann@example.com",
        4_000_000_000_000,
    );
    let newest = f.people(f.alice, 20).await;
    assert_eq!(newest["people"][0]["email"], ANN);
    assert_eq!(newest["people"][1]["email"], BOB);
    assert_eq!(newest["people"][1]["unread"], 0);
    f.chat_call(f.alice, "Chat/set", json!({"update":{(id):{"trashTo":2}}}))
        .await
        .unwrap();
    assert_eq!(
        f.people(f.alice, 20).await["people"],
        json!([newest["people"][0]])
    );
}

#[tokio::test]
async fn people_of_another_server_have_their_names() {
    let f = Fixture::new().await;
    let line = f.send(f.bob, start(ALICE, "hello")).await;
    f.store
        .mds()
        .with_set_tx(&account_id_to_setid(f.alice), |tx| {
            tx.tx()
                .execute(
                    "UPDATE mail_chats SET peer_key='key@beta.example.com' WHERE chat_id=?1",
                    [line["chatId"].as_str().unwrap()],
                )
                .unwrap();
            Ok(())
        })
        .unwrap();
    f.db.conn
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO chat_people(full_key,domain,address,name)
             VALUES('key@beta.example.com','beta.example.com','carol@beta.example.com','Carol')",
            [],
        )
        .unwrap();
    let people = f.people(f.alice, 20).await;
    let carol = people["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["email"] == "carol@beta.example.com")
        .unwrap_or_else(|| panic!("{people}"));
    assert_eq!(carol["name"], "Carol");
    assert_eq!(carol["unread"], 1);
}

#[tokio::test]
async fn people_separate_accounts() {
    let f = Fixture::new().await;
    for account in [f.alice, f.bob] {
        let sent = f.mailbox(account, "Sent", Some("\\Sent"));
        let id = f.letter(
            account,
            sent,
            &format!(
                "From: {}\r\nTo: Name{account} <ann@example.com>",
                f.account(account).address
            ),
            account as i64,
        );
        assert_eq!(f.person(account, ANN).await["ids"], json!([id]));
        if account == f.alice {
            f.letter(
                account,
                sent,
                "From: alice@example.com\r\nTo: extra@example.com",
                1,
            );
            assert_eq!(f.people(f.bob, 20).await["people"], json!([]));
        }
    }
    assert_eq!(
        f.people(f.bob, 20).await["people"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    for account in [f.alice, f.bob] {
        assert_eq!(f.person(account, ANN).await["total"], 1);
        assert_eq!(
            f.people(account, 20).await["people"][0]["name"],
            format!("Name{account}")
        );
    }
}

impl Fixture {
    fn letter(&self, account: i32, folder: ContainerId, headers: &str, at: i64) -> String {
        let raw = format!("{headers}\r\nSubject: note {at}\r\n\r\nlunch\r\n");
        let blob = self.store.put_blob(raw.as_bytes()).unwrap();
        self.store
            .append_emails(
                account,
                folder,
                vec![import(blob, &parse(raw.as_bytes()).unwrap(), at)],
            )
            .unwrap()[0]
            .0
            .0
            .to_string()
    }

    async fn person(&self, account: i32, address: &str) -> Value {
        email::query(
            &self.db,
            &self.store,
            account,
            json!({(PROPERTY):{"show":"all","person":address}}),
        )
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn person_exact_headers_and_folders() {
    let f = Fixture::new().await;
    assert_eq!(f.person(f.alice, ANN).await["total"], 0);
    let inbox = f.mailbox(f.alice, "Inbox", Some("\\Inbox"));
    let sent = f.mailbox(f.alice, "Sent", Some("\\Sent"));
    let archive = f.mailbox(f.alice, "Archive", Some("\\Archive"));
    let from = f.letter(f.alice, inbox, "From: ANN@example.com", 1);
    let before = f.person(f.alice, ANN).await;
    assert_eq!(before["ids"], json!([from]));
    let to = f.letter(
        f.alice,
        sent,
        "From: alice@example.com\r\nTo: bob@example.com, Ann <ann@example.com>",
        2,
    );
    assert_ne!(
        before["queryState"],
        f.person(f.alice, ANN).await["queryState"]
    );
    f.store
        .add_memberships(f.alice, item(&json!(to)), &[archive])
        .unwrap();
    let cc = f.letter(
        f.alice,
        archive,
        "From: bob@example.com\r\nCc: ann@example.com",
        3,
    );
    for name in ["Trash", "Junk", "Drafts"] {
        let folder = f.mailbox(f.alice, name, Some(&format!("\\{name}")));
        f.letter(f.alice, folder, "From: ann@example.com", 4);
    }
    f.letter(f.alice,inbox,"From: \"ann@example.com\" <joann@example.com>\r\nTo: ann@sub.example.com\r\nBcc: ann@example.com\r\nReply-To: ann@example.com",5);
    let page = f.person(f.alice, "Ann@EXAMPLE.com").await;
    assert_eq!(page["ids"], json!([cc, to, from]));
    assert_eq!(page["total"], 3);
    for bad in [
        json!(""),
        json!("ann"),
        json!("a@@b"),
        json!("Ann <ann@example.com>"),
        json!(null),
    ] {
        let err = email::query(
            &f.db,
            &f.store,
            f.alice,
            json!({(PROPERTY):{"show":"mail","person":bad}}),
        )
        .await
        .unwrap_err();
        assert_eq!(
            err.downcast_ref::<crate::jmap::types::JmapMethodError>()
                .unwrap()
                .error_type,
            "invalidArguments"
        );
    }
}

#[tokio::test]
async fn person_pages_and_moved_line() {
    let f = Fixture::new().await;
    let inbox = f.mailbox(f.alice, "Inbox", Some("\\Inbox"));
    let archive = f.mailbox(f.alice, "Archive", Some("\\Archive"));
    let first = f.letter(f.alice, inbox, "From: bob@example.com", 1);
    let other = f.letter(
        f.alice,
        archive,
        "From: alice@example.com\r\nTo: bob@example.com",
        1,
    );
    let unrelated = f.letter(f.alice, inbox, "From: ann@example.com", 2);
    create_account(&f.db, ANN);
    f.send(f.alice, start(ANN, "lunch")).await;
    let line = f.send(f.alice, start(BOB, "lunch")).await;
    let latest = f.send(f.alice, start(BOB, "later")).await;
    f.store
        .move_email(f.alice, item(&line["id"]), archive)
        .unwrap();
    let plain = email::query(
        &f.db,
        &f.store,
        f.alice,
        json!({(PROPERTY):{"show":"mail"}}),
    )
    .await
    .unwrap();
    assert_eq!(plain["ids"], json!([unrelated, first]));
    for property in ["receivedAt", "subject", "from"] {
        for asc in [true, false] {
            for search in [false, true] {
                let mut args = json!({"filter":{"inMailbox":inbox.0.to_string()},"sort":[{"property":property,"isAscending":asc}],
                    (PROPERTY):{"show":"all","person":BOB},"limit":1});
                if search {
                    args["filter"]["text"] = json!("lunch");
                }
                let mut ids = Vec::new();
                for n in 0..=3 {
                    args["position"] = json!(n);
                    let page = email::query(&f.db, &f.store, f.alice, args.clone())
                        .await
                        .unwrap();
                    assert_eq!(page["total"], 3);
                    assert_eq!(page["queryState"], plain["queryState"]);
                    if n == 3 {
                        assert_eq!(page["ids"], json!([]));
                        break;
                    }
                    let id = page["ids"][0].as_str().unwrap();
                    if page["ids"][0] == latest["id"] && search {
                        assert_eq!(page[PROPERTY]["chats"][id]["matchSeq"], 1);
                    }
                    ids.push(id.to_string());
                }
                ids.sort();
                let mut wanted = vec![
                    first.clone(),
                    other.clone(),
                    latest["id"].as_str().unwrap().to_string(),
                ];
                wanted.sort();
                assert_eq!(ids, wanted);
            }
        }
    }
    let matches = email::query(
        &f.db,
        &f.store,
        f.alice,
        json!({"filter":{"text":"later"},
        (PROPERTY):{"show":"all","person":BOB}}),
    )
    .await
    .unwrap();
    assert_eq!(matches["total"], 1);
    assert_eq!(matches["ids"], json!([latest["id"]]));
    let old = f.person(f.alice, BOB).await;
    let id = latest["chatId"].as_str().unwrap();
    f.chat_call(
        f.alice,
        "Chat/set",
        json!({"update":{(id):{"archivedTo":2}}}),
    )
    .await
    .unwrap();
    let new = f.person(f.alice, BOB).await;
    assert_ne!(old["queryState"], new["queryState"]);
    assert_eq!(new["total"], 2);
}

#[tokio::test]
async fn person_current_group_only() {
    let f = Fixture::new().await;
    create_account(&f.db, ANN);
    let line = f
        .send(
            f.alice,
            json!({"to":[BOB,ANN],"lineId":Uuid::new_v4(),"text":"hello"}),
        )
        .await;
    assert_eq!(f.people(f.alice, 20).await["people"], json!([]));
    let before = f.person(f.alice, BOB).await;
    assert_eq!(before["ids"], json!([line["id"]]));
    assert_eq!(f.person(f.bob, ALICE).await["total"], 1);
    let members = before[PROPERTY]["chats"][line["id"].as_str().unwrap()]["members"]
        .as_array()
        .unwrap();
    let bob = members.iter().find(|m| m["email"] == BOB).unwrap();
    f.send(
        f.alice,
        json!({"id":line["chatId"],"lineId":Uuid::new_v4(),"text":"","remove":[bob["id"]]}),
    )
    .await;
    let after = f.person(f.alice, BOB).await;
    assert_ne!(before["queryState"], after["queryState"]);
    assert_eq!(after["total"], 0);
    assert_eq!(f.person(f.bob, ALICE).await["total"], 0);
    assert_eq!(f.person(f.alice, ANN).await["total"], 1);
}

#[tokio::test]
async fn person_addresses_validate_and_collapse_duplicates() {
    let f = Fixture::new().await;
    let inbox = f.mailbox(f.alice, "Inbox", Some("\\Inbox"));
    let ann = f.letter(f.alice, inbox, "From: ann@example.com", 1);
    let bob = f.letter(f.alice, inbox, "From: bob@example.com", 2);
    let query = |person| {
        email::query(
            &f.db,
            &f.store,
            f.alice,
            json!({(PROPERTY):{"show":"all","person":person}}),
        )
    };
    let single = query(json!(ANN)).await.unwrap();
    assert_eq!(single["ids"], json!([ann]));
    assert_eq!(single, query(json!([ANN])).await.unwrap());
    assert_eq!(
        single,
        query(json!([ANN, ANN, "ANN@EXAMPLE.COM"])).await.unwrap()
    );

    let both = query(json!([ANN, BOB])).await.unwrap();
    assert_eq!(both["ids"], json!([bob, ann]));
    assert_eq!(
        both,
        query(json!([BOB, ANN, "BOB@example.com"])).await.unwrap()
    );
    assert_eq!(single, query(json!(vec![ANN; 10])).await.unwrap());
    for bad in [
        json!([]),
        json!(vec![ANN; 11]),
        json!([ANN, ""]),
        json!([ANN, "Bob <bob@example.com>"]),
        json!([ANN, "a@@b"]),
        json!([ANN, 7]),
        json!([ANN, null]),
        json!([ANN, [BOB]]),
        json!({"address":ANN}),
    ] {
        let err = query(bad).await.unwrap_err();
        assert_eq!(
            err.downcast_ref::<crate::jmap::types::JmapMethodError>()
                .unwrap()
                .error_type,
            "invalidArguments"
        );
    }
}

#[tokio::test]
async fn person_addresses_page_distinct_mail() {
    let f = Fixture::new().await;
    let inbox = f.mailbox(f.alice, "Inbox", Some("\\Inbox"));
    let archive = f.mailbox(f.alice, "Archive", Some("\\Archive"));
    let both = f.letter(
        f.alice,
        inbox,
        "From: bob@example.com\r\nCc: ann@example.com",
        1,
    );
    f.store
        .add_memberships(f.alice, item(&json!(both)), &[archive])
        .unwrap();
    let ann = f.letter(f.alice, archive, "From: ann@example.com", 3);
    let bob = f.letter(f.alice, inbox, "From: bob@example.com", 2);
    f.letter(f.alice, inbox, "From: other@example.com", 4);

    for property in ["receivedAt", "subject", "from"] {
        for asc in [false, true] {
            let all = match (property, asc) {
                ("from", true) => vec![&ann, &bob, &both],
                ("from", false) => vec![&both, &bob, &ann],
                (_, true) => vec![&both, &bob, &ann],
                (_, false) => vec![&ann, &bob, &both],
            };
            for (search, total) in [(None, 3), (Some("lunch"), 3), (Some("note 1"), 1)] {
                let mut filter = json!({"inMailbox":inbox.0.to_string()});
                if let Some(text) = search {
                    filter["text"] = json!(text);
                }
                let expected = if total == 1 { vec![&both] } else { all.clone() };
                for position in 0..=total {
                    let page = email::query(
                        &f.db,
                        &f.store,
                        f.alice,
                        json!({
                            "filter":filter,"sort":[{"property":property,"isAscending":asc}],
                            "position":position,"limit":1,(PROPERTY):{"show":"all","person":[ANN,BOB]}
                        }),
                    )
                    .await
                    .unwrap();
                    assert_eq!(page["total"], total);
                    let ids = expected
                        .get(position)
                        .map_or_else(|| json!([]), |id| json!([id]));
                    assert_eq!(page["ids"], ids);
                }
            }
        }
    }
}

#[tokio::test]
async fn person_addresses_match_each_chat_once() {
    let f = Fixture::new().await;
    let inbox = f.mailbox(f.alice, "Inbox", Some("\\Inbox"));
    let mail = f.letter(
        f.alice,
        inbox,
        "From: bob@example.com\r\nCc: ann@example.com",
        1,
    );
    create_account(&f.db, ANN);
    let dan = "dan@example.com";
    let eve = "eve@example.com";
    create_account(&f.db, dan);
    create_account(&f.db, eve);
    let bob = f.send(f.alice, start(BOB, "lunch")).await;
    let ann = f.send(f.alice, start(ANN, "lunch")).await;
    let group = f
        .send(
            f.alice,
            json!({"to":[ANN,BOB],"lineId":Uuid::new_v4(),"text":"lunch"}),
        )
        .await;
    f.send(f.alice, start(dan, "lunch")).await;
    f.send(
        f.alice,
        json!({"to":[dan,eve],"lineId":Uuid::new_v4(),"text":"lunch"}),
    )
    .await;

    for text in [None, Some("lunch")] {
        let filter = text.map_or_else(|| json!({}), |text| json!({"text":text}));
        let page = email::query(
            &f.db,
            &f.store,
            f.alice,
            json!({"filter":filter,(PROPERTY):{"show":"all","person":["ANN@EXAMPLE.COM",BOB]}}),
        )
        .await
        .unwrap();
        assert_eq!(page["total"], 4);
        let ids = page["ids"].as_array().unwrap();
        let rows = page[PROPERTY]["chats"].as_object().unwrap();
        assert_eq!(
            ids.iter()
                .filter(|v| v.as_str() == Some(mail.as_str()))
                .count(),
            1
        );
        assert_eq!(rows.len(), 3);
        for line in [&ann, &bob, &group] {
            let id = line["id"].as_str().unwrap();
            assert_eq!(ids.iter().filter(|v| v.as_str() == Some(id)).count(), 1);
            assert_eq!(rows[id]["id"], line["chatId"]);
        }
    }

    let page = email::query(
        &f.db,
        &f.store,
        f.alice,
        json!({(PROPERTY):{"show":"chats","person":["unused@example.com",ANN]}}),
    )
    .await
    .unwrap();
    assert_eq!(page["total"], 2);
    let ids = page["ids"].as_array().unwrap();
    assert!(ids.contains(&ann["id"]));
    assert!(ids.contains(&group["id"]));
}
