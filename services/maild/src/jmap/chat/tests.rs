// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::{
    jmap::{StateChannels, submission},
    mailstore::{DestroyPolicy, MailStore, account_id_to_setid},
    props::aliases,
};
use ::props::{
    Runtime,
    hooks::Hooks,
    memory::MemoryStore,
    record::{Actor, RecordKey, Version},
    runtime::SetOpts,
    store::MergeMode,
    value::PropValue,
};
use maild_bayesian::{ClassifierConfig, DefaultClassifier, storage::InMemoryBackend};
use mds::{ContainerAttrs, ContainerEvent, ContainerId, ItemId, SqliteCasMds};
use serde_json::json;

mod nodes;

const ALICE: &str = "alice@example.com";
const BOB: &str = "bob@example.com";

struct Fixture {
    db: Db,
    store: Arc<SqliteMailStore>,
    domains: Arc<Runtime>,
    aliases: Arc<Runtime>,
    classifier: Arc<DefaultClassifier>,
    push: StateChannels,
    alice: i32,
    bob: i32,
    root: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let db = Db::connect(
            root.path().join("mail.db").to_str().unwrap(),
            root.path().join("blobs").to_str().unwrap(),
        )
        .await
        .unwrap();
        db.migrate().await.unwrap();
        let store = Arc::new(SqliteMailStore::new(
            Arc::new(SqliteCasMds::open(root.path().join("mds")).unwrap()),
            "example.com",
        ));
        let push = StateChannels::default();
        store.set_push_sender(push.clone());
        let alice = create_account(&db, ALICE);
        let bob = create_account(&db, BOB);
        Self {
            db,
            store,
            push,
            alice,
            bob,
            root,
            domains: Arc::new(Runtime::new(
                "maild",
                domains::spec(Hooks::new(domains::DomainsHooks::new())),
                Arc::new(MemoryStore::new("maild")),
            )),
            aliases: Arc::new(Runtime::new(
                "maild",
                aliases::spec(Hooks::noop()),
                Arc::new(MemoryStore::new("maild")),
            )),
            classifier: Arc::new(DefaultClassifier::new(
                ClassifierConfig::default(),
                Arc::new(InMemoryBackend),
            )),
        }
    }

    async fn request(&self, account: i32, entry: Value) -> Value {
        email::set(
            &self.db,
            &self.store,
            &self.domains,
            account,
            json!({"create": {"line": entry}}),
            &self.classifier,
        )
        .await
        .unwrap()
    }

    async fn send(&self, account: i32, args: Value) -> Value {
        let response = self.request(account, json!({(PROPERTY): args})).await;
        let line = &response["created"]["line"];
        assert!(line.is_object(), "{response}");
        line.clone()
    }

    async fn refuse(&self, account: i32, args: Value) -> Value {
        let response = self.request(account, json!({(PROPERTY): args})).await;
        let error = &response["notCreated"]["line"];
        assert!(error.is_object(), "{response}");
        error.clone()
    }

    fn account(&self, account: i32) -> Member {
        member(&self.db.conn.lock().unwrap(), "id", account)
            .unwrap()
            .unwrap()
    }

    fn copies(&self, account: i32) -> Vec<ItemId> {
        self.store.email_changes(account, 0).unwrap().created
    }

    fn mailbox(&self, account: i32, name: &str, special_use: Option<&str>) -> ContainerId {
        self.store.ensure_account_set(account).unwrap();
        self.store
            .create_mailbox(
                account,
                name,
                None,
                ContainerAttrs {
                    special_use: special_use.map(str::to_owned),
                    subscribed: false,
                    extra: json!({}),
                },
            )
            .unwrap()
    }

    fn update_quota(&self, account: i32, quota: i64) {
        self.db
            .conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE accounts SET quota=?2 WHERE id=?1",
                params![account, quota],
            )
            .unwrap();
    }

    fn set_chat(&self, account: i32, enabled: bool) {
        self.db
            .conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE accounts SET chat=?2 WHERE id=?1",
                params![account, enabled],
            )
            .unwrap();
    }

    /// Stop immediately after the sender commit, as if the process crashed there.
    fn waiting(&self) -> (Line, Chat, EmailImport) {
        let sender = self.account(self.alice);
        let peer = self.account(self.bob);
        let chat = Chat {
            id: standing_id(&sender.key, &peer.key),
            peer_key: peer.key.clone(),
            topic: String::new(),
            addresses: Default::default(),
        };
        let (line, message) = store_sender(
            &self.db.conn,
            &self.store,
            &sender,
            &peer,
            &chat,
            &Uuid::new_v4().to_string(),
            "waiting",
            &[],
        )
        .unwrap();
        assert_eq!(line.state, LineState::Waiting);
        (line, chat, message.unwrap())
    }

    async fn set_group(&self, domain: &str, group: &str) -> Result<()> {
        let key = RecordKey::collection(domains::namespace_name(), domain.to_owned());
        let version = match self.domains.store().get(&key).await {
            Ok(snapshot) => snapshot.value.version,
            Err(::props::store::StoreError::NotFound) => Version::zero(),
            Err(err) => return Err(err.into()),
        };
        let mut value = domains::defaults_value(domain);
        if let PropValue::Object(map) = &mut value {
            map.insert("chat_group".into(), PropValue::String(group.into()));
        }
        self.domains.set(key, value, opts(version)).await?;
        Ok(())
    }
}

fn create_account(db: &Db, address: &str) -> i32 {
    db.conn
        .lock()
        .unwrap()
        .query_row(
            "INSERT INTO accounts(email,password) VALUES (?1,'unused') RETURNING id",
            [address],
            |row| row.get(0),
        )
        .unwrap()
}

fn opts(version: Version) -> SetOpts {
    SetOpts {
        expected_version: Some(version),
        merge: MergeMode::Replace,
        actor: Actor::service("chat-tests").unwrap(),
        cause: None,
        ts_ms: 0,
    }
}

fn start(to: &str, text: &str) -> Value {
    json!({"to":to, "lineId":Uuid::new_v4(), "text":text})
}

fn retry(line: &Line) -> Value {
    json!({"id":line.chat_id, "lineId":line.line_id, "text":"waiting"})
}

#[tokio::test]
async fn chat_off_settles_a_waiting_pair_without_replaying_it() {
    let f = Fixture::new().await;
    let first = f.send(f.alice, start(BOB, "already delivered")).await;
    let (waiting, chat, _) = f.waiting();
    assert_eq!(first["chatId"], chat.id);
    let lines = |account| f.chat_call(account, "Chat/lines", json!({"chatId":chat.id}));
    let before = lines(f.bob).await.unwrap();
    let mut events = f.push.subscribe_types(f.alice, true).unwrap();
    f.set_chat(f.bob, false);
    let stopped = f.send(f.alice, retry(&waiting)).await;
    assert_eq!(stopped["state"], "failed");
    assert_eq!(stopped["reason"]["code"], "chatDisabled");
    let event = events.try_recv().unwrap().chat.remove(0);
    assert_eq!(
        (event.what, event.seq, event.chat_id),
        ("state", waiting.seq, chat.id.clone())
    );
    assert_eq!(lines(f.bob).await.unwrap(), before);
    assert_eq!(
        lines(f.alice).await.unwrap()["lines"][1]["reason"]["code"],
        "chatDisabled"
    );
    f.set_chat(f.bob, true);
    assert_eq!(f.send(f.alice, retry(&waiting)).await, stopped);
    f.send(f.alice, start(BOB, "new line")).await;
    let after = lines(f.bob).await.unwrap();
    assert_eq!(after["lines"].as_array().unwrap().len(), 2);
    assert_eq!(after["lines"][0], before["lines"][0]);
    assert_eq!(after["lines"][1]["text"], "new line");
}

#[tokio::test]
async fn chat_disabled_pair_line_can_be_discarded() {
    let f = Fixture::new().await;
    let (waiting, chat, _) = f.waiting();
    f.set_chat(f.bob, false);
    assert_eq!(f.send(f.alice, retry(&waiting)).await["state"], "failed");
    let reply = f
        .chat_call(
            f.alice,
            "Chat/set",
            json!({"update":{(&chat.id):{"discard":waiting.line_id}}}),
        )
        .await
        .unwrap();
    assert_eq!(reply["updated"][&chat.id]["discard"], "discarded");
    assert!(f.store_items(f.alice).is_empty());
    assert!(f.store_items(f.bob).is_empty());
}

#[tokio::test]
async fn chat_disabled_retry_checks_files_and_leaves_the_line_alone() {
    let f = Fixture::new().await;
    let (waiting, _, _) = f.waiting();
    f.set_chat(f.bob, false);
    let mut different = retry(&waiting);
    different["files"] = json!([{"blob":format!("b3:{}", "a".repeat(64)),"name":"different.txt"}]);
    assert_eq!(
        f.refuse(f.alice, different.clone()).await["description"],
        Refusal::DifferentFiles.to_string()
    );
    let stopped = f.send(f.alice, retry(&waiting)).await;
    f.store
        .mds()
        .with_set_tx(&account_id_to_setid(f.alice), |tx| {
            tx.tx()
                .execute_batch(
                    "CREATE TRIGGER reject_repeat BEFORE UPDATE OF state ON mail_chat_lines
                     BEGIN SELECT RAISE(ABORT, 'rewrote a terminal line'); END;",
                )
                .unwrap();
            Ok(())
        })
        .unwrap();
    assert_eq!(f.send(f.alice, retry(&waiting)).await, stopped);
    assert_eq!(
        f.refuse(f.alice, different).await["description"],
        Refusal::DifferentFiles.to_string()
    );
}

fn item(value: &Value) -> ItemId {
    ItemId(value.as_str().unwrap().parse().unwrap())
}

mod aliases_cases;
mod attached;
mod people;
mod small_groups;

impl Fixture {
    /// The emails there are now, where copies() has all there ever were.
    fn store_items(&self, account: i32) -> Vec<ItemId> {
        let set = self.store.account_set(account).unwrap();
        let read = self.store.mds().with_set_read(&set, |db| {
            let mut statement = db
                .prepare("SELECT id FROM item ORDER BY received_at,id")
                .unwrap();
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap();
            Ok(rows
                .map(|id| ItemId(id.unwrap().parse().unwrap()))
                .collect())
        });
        read.unwrap()
    }

    async fn chat_call(&self, account: i32, method: &str, args: Value) -> Result<Value> {
        call(&self.db, &self.store, &self.domains, account, method, args).await
    }
}

#[tokio::test]
async fn chat_additions_lines_identify_the_requested_chat() {
    let f = Fixture::new().await;
    let line = f.send(f.alice, start(BOB, "hello")).await;
    for args in [
        json!({"chatId":line["chatId"],"after":0}),
        json!({"chatId":line["chatId"],"after":1}),
    ] {
        let result = f.chat_call(f.alice, "Chat/lines", args).await.unwrap();
        assert_eq!(result["chatId"], line["chatId"]);
    }
}

#[tokio::test]
async fn chat_additions_lookup_recovers_only_the_callers_filed_line() {
    let f = Fixture::new().await;
    let mut first = start(BOB, "one");
    first["topic"] = json!("Lunch");
    let mut second = start(BOB, "two");
    second["topic"] = first["topic"].clone();
    let sent_one = f.send(f.alice, first.clone()).await;
    let sent_two = f.send(f.alice, second.clone()).await;
    assert_ne!(sent_one["chatId"], sent_two["chatId"]);
    let find = |account, to, topic, line_id| {
        f.chat_call(
            account,
            "Chat/lookup",
            json!({"to":to,"topic":topic,"lineId":line_id}),
        )
    };
    // Leave room for Alice's three misses and later recovery hits.
    {
        let conn = f.db.conn.lock().unwrap();
        let now = datetime::Utc::now().timestamp_millis();
        for _ in 0..26 {
            conn.execute(
                "INSERT INTO mail_chat_lookup_rate VALUES (?1,?2)",
                params![f.alice, now],
            )
            .unwrap();
        }
    }
    for (sent, args) in [(&sent_one, &first), (&sent_two, &second)] {
        assert_eq!(
            find(f.alice, BOB, "Lunch", args["lineId"].clone())
                .await
                .unwrap(),
            json!({"chatId":sent["chatId"]})
        );
    }
    let unknown = json!({"chatId":null});
    assert_eq!(
        find(f.alice, BOB, "Lunch", json!(Uuid::new_v4()))
            .await
            .unwrap(),
        unknown
    );
    assert_eq!(
        find(
            f.alice,
            "missing@example.com",
            "Lunch",
            first["lineId"].clone()
        )
        .await
        .unwrap(),
        unknown
    );
    assert_eq!(
        find(f.bob, ALICE, "Lunch", first["lineId"].clone())
            .await
            .unwrap(),
        unknown
    );
    assert_eq!(
        find(f.alice, BOB, "Other", first["lineId"].clone())
            .await
            .unwrap(),
        unknown
    );

    f.set_group("example.com", "").await.unwrap();
    assert_eq!(
        find(f.alice, BOB, "Lunch", first["lineId"].clone())
            .await
            .unwrap(),
        json!({"chatId":sent_one["chatId"]})
    );
    f.db.conn
        .lock()
        .unwrap()
        .execute("DELETE FROM accounts WHERE id=?1", [f.bob])
        .unwrap();
    assert_eq!(
        find(f.alice, BOB, "Lunch", first["lineId"].clone())
            .await
            .unwrap(),
        json!({"chatId":sent_one["chatId"]})
    );
    assert_eq!(f.copies(f.alice).len(), 2);
    assert_eq!(f.copies(f.bob).len(), 2);
    let rate: i64 =
        f.db.conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM mail_chat_lookup_rate WHERE account_id=?1",
                [f.alice],
                |r| r.get(0),
            )
            .unwrap();
    assert_eq!(rate, 29);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_additions_lookup_waits_for_a_send_to_finish() {
    let f = Arc::new(Fixture::new().await);
    let line_id = Uuid::new_v4().to_string();
    let sending = f.clone();
    let send_id = line_id.clone();
    let (locked, ready) = tokio::sync::oneshot::channel();
    let (file, can_file) = std::sync::mpsc::channel();
    let (filed, have_filed) = tokio::sync::oneshot::channel();
    let (finish, can_finish) = std::sync::mpsc::channel();
    let send = tokio::task::spawn_blocking(move || {
        let _lane = send_lane(sending.alice);
        locked.send(()).unwrap();
        can_file.recv_timeout(Duration::from_secs(5)).unwrap();
        let sender = sending.account(sending.alice);
        let peer = sending.account(sending.bob);
        let chat = Chat {
            id: Uuid::new_v4().to_string(),
            peer_key: peer.key.clone(),
            topic: "Lunch".into(),
            addresses: Default::default(),
        };
        let (mut line, message) = store_sender(
            &sending.db.conn,
            &sending.store,
            &sender,
            &peer,
            &chat,
            &send_id,
            "in progress",
            &[],
        )
        .unwrap();
        filed.send(chat.id.clone()).unwrap();
        can_finish.recv_timeout(Duration::from_secs(5)).unwrap();
        deliver(
            &sending.db.conn,
            &sending.store,
            &sender,
            &peer,
            chat,
            &mut line,
            message.unwrap(),
            None,
        )
        .unwrap();
        assert_eq!(line.state, LineState::Delivered);
    });
    ready.await.unwrap();
    let mut lookup = tokio::spawn(async move {
        f.chat_call(
            f.alice,
            "Chat/lookup",
            json!({"to":BOB,"topic":"Lunch","lineId":line_id}),
        )
        .await
        .unwrap()
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut lookup)
            .await
            .is_err()
    );
    file.send(()).unwrap();
    let id = have_filed.await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut lookup)
            .await
            .is_err()
    );
    finish.send(()).unwrap();
    send.await.unwrap();
    assert_eq!(lookup.await.unwrap(), json!({"chatId":id}));
}

#[tokio::test]
async fn chat_additions_mail_only_excludes_marked_inbox_lines_from_ids_and_search() {
    let f = Fixture::new().await;
    let inbox = f.mailbox(f.alice, "Inbox", Some("\\Inbox"));
    let alice = f.account(f.alice);
    let bob = f.account(f.bob);
    let mut ordinary = Vec::new();
    for (at, text) in ["lunch", "other", "other"].into_iter().enumerate() {
        let raw = compose(&bob, &alice, "Ordinary", text, &[]).unwrap();
        let blob = f.store.put_blob(&raw).unwrap();
        let (id, _) = f
            .store
            .append_emails(
                f.alice,
                inbox,
                vec![import(blob, &parse(&raw).unwrap(), at as i64 + 1)],
            )
            .unwrap()[0];
        ordinary.push(id.0.to_string());
    }
    let sent = f.send(f.bob, start(ALICE, "lunch")).await;
    let lines = f
        .chat_call(f.alice, "Chat/lines", json!({"chatId":sent["chatId"]}))
        .await
        .unwrap();
    let marked = item(&lines["lines"][0]["id"]);
    f.store.move_email(f.alice, marked, inbox).unwrap();

    let query = |args| email::query(&f.db, &f.store, f.alice, args);
    for flags in [Flags(0), Flags(Flags::SEEN)] {
        f.store
            .set_keywords(f.alice, marked, flags, Tags::new())
            .unwrap();
        let mut args = json!({
            "filter":{"inMailbox":inbox.0.to_string()},
            "sort":[{"property":"receivedAt","isAscending":true}],
            "limit":1,"calculateTotal":true,(PROPERTY):{"show":"mail"}
        });
        let mut ids = Vec::new();
        for position in 0..=ordinary.len() {
            args["position"] = json!(position);
            let result = query(args.clone()).await.unwrap();
            assert_eq!(result["position"], position);
            assert_eq!(result["total"], ordinary.len());
            assert!(result.get(PROPERTY).is_none());
            let page = result["ids"].as_array().unwrap();
            assert_eq!(page.len(), usize::from(position < ordinary.len()));
            ids.extend(page.iter().map(|id| id.as_str().unwrap().to_owned()));
        }
        assert_eq!(ids, ordinary);
        args["position"] = json!(0);
        args["filter"]["text"] = json!("lunch");
        let result = query(args.clone()).await.unwrap();
        assert_eq!(result["ids"], json!([ordinary[0]]));
        assert_eq!(result["total"], 1);
        assert!(result.get(PROPERTY).is_none());

        args.as_object_mut().unwrap().remove(PROPERTY);
        args["limit"] = json!(2);
        let plain = query(args).await.unwrap();
        assert_eq!(plain["ids"], json!([ordinary[0], marked.0.to_string()]));
        assert_eq!(plain["total"], 2);
    }
}

#[tokio::test]
async fn chat_line_windows_skip_holes_and_bound_serialized_bytes() {
    let f = Fixture::new().await;
    let a = f.send(f.alice, start(BOB, "one")).await;
    let b = f.send(f.alice, start(BOB, "two")).await;
    f.send(f.alice, start(BOB, "three")).await;
    f.store.delete_email(f.alice, item(&b["id"])).unwrap();
    for (window, expected) in [
        (json!({"after":1}), json!([3])),
        (json!({"before":3}), json!([1])),
        (json!({"around":2}), json!([1, 3])),
        (json!({}), json!([1, 3])),
    ] {
        let mut args = window;
        args["chatId"] = a["chatId"].clone();
        let result = f.chat_call(f.alice, "Chat/lines", args).await.unwrap();
        assert_eq!(result["lastSeq"], 3);
        let seqs: Vec<_> = result["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["seq"].clone())
            .collect();
        assert_eq!(json!(seqs), expected);
    }

    let (_line, chat, mut message) = f.waiting();
    let text = "\"".repeat(64 * 1024);
    let raw = compose(&f.account(f.alice), &f.account(f.bob), "", &text, &[]).unwrap();
    message.blob = f.store.put_blob(&raw).unwrap();
    for _ in 0..200 {
        f.store
            .file_chat_copy(
                f.alice,
                0,
                &chat,
                &Uuid::new_v4().to_string(),
                &message,
                &[],
                false,
            )
            .unwrap();
    }
    let page = f
        .chat_call(f.alice, "Chat/lines", json!({"chatId":chat.id,"limit":200}))
        .await
        .unwrap();
    assert_eq!(page["more"], true);
    assert!(serde_json::to_vec(&page).unwrap().len() <= 1024 * 1024);
    let lines = page["lines"].as_array().unwrap();
    assert_eq!(lines.last().unwrap()["seq"], 204);
    assert_eq!(lines.len(), 7);
    assert_eq!(lines[0]["text"], text);
}

#[tokio::test]
async fn chat_lookup_hides_refusals_and_has_its_own_limit() {
    let f = Fixture::new().await;
    let locked = create_account(&f.db, "locked@example.com");
    f.db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE accounts SET password='!unused' WHERE id=?1",
            [locked],
        )
        .unwrap();
    let expected = json!({"available":false,"chatId":null});
    for address in [
        ALICE,
        "missing@example.com",
        "locked@example.com",
        "invalid",
    ] {
        assert_eq!(
            f.chat_call(f.alice, "Chat/lookup", json!({"to":address}))
                .await
                .unwrap(),
            expected
        );
    }
    f.set_group("example.com", "").await.unwrap();
    assert_eq!(
        f.chat_call(f.alice, "Chat/lookup", json!({"to":BOB}))
            .await
            .unwrap(),
        expected
    );
    f.set_group("example.com", "example").await.unwrap();
    let request = json!({"to":BOB});
    assert_eq!(
        f.chat_call(f.alice, "Chat/lookup", request.clone())
            .await
            .unwrap(),
        json!({"available":true,"chatId":null})
    );
    let line = f.send(f.alice, start(BOB, "hello")).await;
    for _ in 6..30 {
        assert_eq!(
            f.chat_call(f.alice, "Chat/lookup", request.clone())
                .await
                .unwrap(),
            json!({"available":true,"chatId":line["chatId"]})
        );
    }
    let error = f
        .chat_call(f.alice, "Chat/lookup", request)
        .await
        .unwrap_err();
    assert_eq!(
        error
            .downcast_ref::<crate::jmap::types::JmapMethodError>()
            .unwrap()
            .error_type,
        "rateLimit"
    );
    assert_eq!(
        f.chat_call(f.bob, "Chat/lookup", json!({"to":ALICE}))
            .await
            .unwrap(),
        json!({"available":true,"chatId":line["chatId"]})
    );
}

#[tokio::test]
async fn chat_updates_stop_at_the_displayed_sequence_and_hide_foreign_ids() {
    let f = Fixture::new().await;
    let outsider = create_account(&f.db, "outsider@example.com");
    let one = f.send(f.bob, start(ALICE, "one")).await;
    let id = one["chatId"].as_str().unwrap();
    let two = f.send(f.bob, start(ALICE, "two")).await;
    assert_eq!(two["seq"], 2);

    let get = |account, id| f.chat_call(account, "Chat/get", json!({"ids":[id]}));
    let foreign = get(outsider, id).await.unwrap();
    assert_eq!(foreign["list"], json!([]));
    assert_eq!(foreign["notFound"], json!([id]));
    assert!(
        f.chat_call(outsider, "Chat/lines", json!({"chatId":id}))
            .await
            .is_err()
    );
    let set = |account, patch| f.chat_call(account, "Chat/set", json!({"update":{(id):patch}}));
    let foreign = set(outsider, json!({"readTo":1,"archivedTo":1,"trashTo":1}))
        .await
        .unwrap();
    assert_eq!(foreign["notUpdated"][id]["type"], "notFound");
    for property in ["readTo", "archivedTo", "trashTo"] {
        let response = set(f.alice, json!({(property):3})).await.unwrap();
        assert_eq!(response["notUpdated"][id]["type"], "invalidProperties");
    }
    let response = set(f.alice, json!({"readTo":1,"archivedTo":1}))
        .await
        .unwrap();
    assert_eq!(response["updated"][id]["unread"], 1);
    assert_eq!(response["updated"][id]["archived"], false);
    let response = set(f.alice, json!({"trashTo":1})).await.unwrap();
    assert_eq!(response["updated"][id]["lines"], 1);
    let lines = f
        .chat_call(f.alice, "Chat/lines", json!({"chatId":id}))
        .await
        .unwrap();
    assert_eq!(lines["lines"][0]["seq"], 2);
    assert_eq!(lines["lines"][0]["text"], "two");
    assert_eq!(get(f.alice, id).await.unwrap()["list"][0]["unread"], 1);
}

#[tokio::test]
async fn mixed_query_state_is_shared_across_views_and_tracks_peer_changes() {
    async fn shared_state(f: &Fixture, inbox: ContainerId) -> Value {
        let mut state = None;
        for show in ["all", "chats", "mail"] {
            for property in ["receivedAt", "subject", "from"] {
                for text in [None, Some("lunch"), Some("unmatched")] {
                    let mut filter = json!({"inMailbox":inbox.0.to_string()});
                    if let Some(text) = text {
                        filter["text"] = json!(text);
                    }
                    let page = email::query(
                        &f.db,
                        &f.store,
                        f.alice,
                        json!({
                            "filter":filter,
                            "sort":[{"property":property,"isAscending":true}],
                            (PROPERTY):{"show":show}
                        }),
                    )
                    .await
                    .unwrap();
                    let current = &page["queryState"];
                    assert!(current.is_string());
                    if let Some(expected) = &state {
                        assert_eq!(current, expected, "{show}, {property}, {text:?}");
                    } else {
                        state = Some(current.clone());
                    }
                }
            }
        }
        state.unwrap()
    }

    let f = Fixture::new().await;
    let inbox = f.mailbox(f.alice, "Inbox", Some("\\Inbox"));
    let empty = shared_state(&f, inbox).await;
    f.send(f.alice, start(BOB, "lunch")).await;
    let with_chat = shared_state(&f, inbox).await;
    assert_ne!(with_chat, empty);

    let plain = || email::query(&f.db, &f.store, f.alice, json!({}));
    let plain_state = plain().await.unwrap()["queryState"].clone();
    f.db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE accounts SET email='new-address@example.com' WHERE id=?1",
            [f.bob],
        )
        .unwrap();
    let renamed = shared_state(&f, inbox).await;
    assert_ne!(renamed, with_chat);
    assert_eq!(plain().await.unwrap()["queryState"], plain_state);

    f.db.conn
        .lock()
        .unwrap()
        .execute("DELETE FROM accounts WHERE id=?1", [f.bob])
        .unwrap();
    assert_ne!(shared_state(&f, inbox).await, renamed);
    assert_eq!(plain().await.unwrap()["queryState"], plain_state);
}

/// Reads the chat list while another request adds a chat with a new peer during
/// each of the first `during` lookups. Returns the page and how many were made.
async fn mixed_page_while_chats_arrive(
    f: &Arc<Fixture>,
    during: usize,
) -> (anyhow::Result<crate::mailstore::chat::MixedPage>, usize) {
    let lookups = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (reader, count) = (f.clone(), lookups.clone());
    let runtime = tokio::runtime::Handle::current();
    let page = tokio::task::spawn_blocking(move || {
        reader.store.mixed_page(
            reader.alice,
            crate::mailstore::chat::MixedQuery {
                person: None,
                inbox: None,
                text: None,
                sort: Default::default(),
                opts: Default::default(),
                mode: crate::mailstore::chat::MixedMode::Chats,
            },
            |keys| {
                let lookup = count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                assert_eq!(keys.len(), 1, "only the new peer is looked up");
                if lookup < during {
                    let (done, wait) = std::sync::mpsc::channel();
                    let writer = reader.clone();
                    runtime.spawn(async move {
                        let peer = format!("new{lookup}@example.com");
                        writer.send(writer.alice, start(&peer, "hello")).await;
                        done.send(()).unwrap();
                    });
                    wait.recv_timeout(std::time::Duration::from_secs(20))
                        .expect("the mail set is free while peers are read");
                }
                Ok(std::collections::HashMap::new())
            },
        )
    })
    .await
    .unwrap();
    (page, lookups.load(std::sync::atomic::Ordering::Relaxed))
}

#[tokio::test(flavor = "multi_thread")]
async fn mixed_list_reads_peers_with_the_mail_set_free() {
    use crate::mailstore::chat::PEER_LOOKUPS;
    let f = Arc::new(Fixture::new().await);
    f.send(f.alice, start(BOB, "one")).await;
    for n in 0..=PEER_LOOKUPS {
        create_account(&f.db, &format!("new{n}@example.com"));
    }
    let (page, lookups) = mixed_page_while_chats_arrive(&f, 1).await;
    let page = page.unwrap();
    assert_eq!((page.total, page.chats.len(), lookups), (2, 2, 2));
}

#[tokio::test(flavor = "multi_thread")]
async fn mixed_list_gives_up_when_new_chats_never_stop() {
    use crate::mailstore::chat::PEER_LOOKUPS;
    let f = Arc::new(Fixture::new().await);
    f.send(f.alice, start(BOB, "one")).await;
    for n in 0..=PEER_LOOKUPS {
        create_account(&f.db, &format!("new{n}@example.com"));
    }
    let (page, lookups) = mixed_page_while_chats_arrive(&f, usize::MAX).await;
    assert!(page.err().unwrap().to_string().contains("Try again"));
    assert_eq!(lookups, PEER_LOOKUPS);
}

#[tokio::test]
async fn counts_left_behind_by_an_older_maild_are_mended_on_the_first_change() {
    let mut f = Fixture::new().await;
    let line = f.send(f.alice, start(BOB, "one")).await;
    let id = line["chatId"].as_str().unwrap().to_owned();
    let read = json!({"update":{(&id):{"readTo":1}}});
    f.chat_call(f.bob, "Chat/set", read.clone()).await.unwrap();
    assert_recount(&f, f.bob, 0);

    // What is left after another maild marked the line read.
    f.store
        .mds()
        .with_set_tx(&account_id_to_setid(f.bob), |tx| {
            tx.tx()
                .execute("UPDATE mail_chats SET unread=1", [])
                .unwrap();
            Ok(())
        })
        .unwrap();
    let open = |dir: &str| {
        Arc::new(SqliteMailStore::new(
            Arc::new(SqliteCasMds::open(f.root.path().join(dir)).unwrap()),
            "example.com",
        ))
    };
    // Close the first store before its files are opened again.
    f.store = open("other");
    f.store = open("mds");
    f.store.set_push_sender(f.push.clone());
    let mut changes = f.push.subscribe_types(f.bob, true).unwrap();
    f.chat_call(f.bob, "Chat/set", read).await.unwrap();
    assert_recount(&f, f.bob, 1);
    let change = changes.try_recv().unwrap();
    assert_eq!(change.chat.len(), 1);
    let event = &change.chat[0];
    assert_eq!((event.what, event.chat_id.as_str()), ("chat", id.as_str()));
}

#[tokio::test]
async fn mixed_list_paginates_sorts_searches_and_follows_visible_lines() {
    let f = Fixture::new().await;
    let inbox = f.mailbox(f.alice, "Inbox", Some("\\Inbox"));
    let from = f.account(create_account(&f.db, "zoe@example.com"));
    let raw = compose(&from, &f.account(f.alice), "Zoo", "ordinary", &[]).unwrap();
    let blob = f.store.put_blob(&raw).unwrap();
    let ordinary = f
        .store
        .append_emails(f.alice, inbox, vec![import(blob, &parse(&raw).unwrap(), 0)])
        .unwrap()[0]
        .0;
    let ordinary = ordinary.0.to_string();
    let first = f.send(f.alice, start(BOB, "lunch")).await;
    let newest = f.send(f.alice, start(BOB, "tomorrow")).await;
    let chat = first["chatId"].as_str().unwrap();
    let args = json!({"filter":{"inMailbox":inbox.0.to_string()},"limit":1,"calculateTotal":true,(PROPERTY):{"show":"all"}});
    let query = |args| email::query(&f.db, &f.store, f.alice, args);
    for (property, asc_chat) in [("receivedAt", false), ("subject", true), ("from", true)] {
        for ascending in [true, false] {
            let mut args = args.clone();
            args["sort"] = json!([{"property":property,"isAscending":ascending}]);
            let page = query(args.clone()).await.unwrap();
            assert_eq!(page["total"], 2);
            assert_eq!(page["position"], 0);
            let chat_first = asc_chat == ascending;
            assert_eq!(
                page["ids"],
                if chat_first {
                    json!([newest["id"]])
                } else {
                    json!([ordinary])
                }
            );
            args["position"] = json!(1);
            let page = query(args.clone()).await.unwrap();
            assert_eq!(page["position"], 1);
            assert_eq!(
                page["ids"],
                if chat_first {
                    json!([ordinary])
                } else {
                    json!([newest["id"]])
                }
            );
            args["position"] = json!(50);
            let page = query(args).await.unwrap();
            assert_eq!(page["position"], 2);
            assert_eq!(page["ids"], json!([]));
        }
    }
    f.store
        .move_email(f.alice, item(&newest["id"]), inbox)
        .unwrap();
    let page = query(args.clone()).await.unwrap();
    assert_eq!(page["total"], 2);
    let mut search = args.clone();
    search["filter"]["text"] = json!("lunch");
    let found = query(search).await.unwrap();
    assert_eq!(found["ids"], json!([newest["id"]]));
    assert_eq!(
        found[PROPERTY]["chats"][newest["id"].as_str().unwrap()]["matchSeq"],
        1
    );
    let update = |value| f.chat_call(f.alice, "Chat/set", json!({"update":{(chat):value}}));
    update(json!({"archivedTo":2})).await.unwrap();
    let archived = query(args.clone()).await.unwrap();
    assert_ne!(page["queryState"], archived["queryState"]);
    assert_eq!(archived["total"], 1);
    let third = f.send(f.bob, start(ALICE, "a new line")).await;
    assert_eq!(third["chatId"], chat);
    let page = query(args.clone()).await.unwrap();
    assert_eq!(page["total"], 2);
    let received = f
        .chat_call(
            f.alice,
            "Chat/lines",
            json!({"chatId":chat,"after":2,"limit":1}),
        )
        .await
        .unwrap();
    f.store
        .move_email(f.alice, item(&received["lines"][0]["id"]), inbox)
        .unwrap();
    let marks = |args| crate::jmap::mailbox::get(&f.db, &f.store, f.alice, args);
    let boxes = marks(json!({(PROPERTY):{}})).await.unwrap();
    let boxes = boxes["list"].as_array().unwrap();
    assert!(boxes.iter().any(|b| b["role"] == "inbox"
        && b[PROPERTY]["unreadChats"] == 1
        && b["unreadEmails"] == 1));
    assert!(boxes.iter().any(|b| b[PROPERTY]["chatBox"] == true));
    let plain = marks(json!({"ids":[inbox.0.to_string()]})).await.unwrap();
    assert_eq!(plain["list"][0]["unreadEmails"], 2);
    let trash = f.mailbox(f.alice, "Trash", Some("\\Trash"));
    f.store
        .move_email(f.alice, item(&received["lines"][0]["id"]), trash)
        .unwrap();
    f.store
        .mds()
        .with_set_tx(&account_id_to_setid(f.alice), |tx| {
            tx.tx()
                .execute(
                    "UPDATE mail_chats SET newest_seq=3,unread=1 WHERE chat_id=?1",
                    [chat],
                )
                .unwrap();
            Ok(())
        })
        .unwrap();
    let fallback = query(args.clone()).await.unwrap();
    assert_eq!(fallback["ids"], json!([newest["id"]]));
    assert_eq!(
        fallback[PROPERTY]["chats"][newest["id"].as_str().unwrap()]["unread"],
        0
    );
    update(json!({"trashTo":3})).await.unwrap();
    assert_eq!(query(args).await.unwrap()["total"], 1);
}

#[tokio::test]
async fn chat_order_time_follows_the_newest_visible_sequence_and_repairs() {
    let f = Fixture::new().await;
    let first = f.send(f.alice, start(BOB, "first")).await;
    let last = f.send(f.alice, start(BOB, "last")).await;
    assert_eq!(first["chatId"], last["chatId"]);
    let set = account_id_to_setid(f.alice);
    let write_times = |first_ms, last_ms| {
        f.store
            .mds()
            .with_set_tx(&set, |tx| {
                for (line, at) in [(&first, first_ms), (&last, last_ms)] {
                    tx.tx()
                        .execute(
                            "UPDATE item SET received_at=?1 WHERE id=?2",
                            rusqlite::params![at, line["id"].as_str().unwrap()],
                        )
                        .unwrap();
                }
                Ok(())
            })
            .unwrap();
    };
    let newest = || {
        f.store
            .mds()
            .with_set_read(&set, |db| {
                Ok(db
                    .query_row("SELECT newest_seq,newest_at FROM mail_chats", [], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
                    })
                    .unwrap())
            })
            .unwrap()
    };
    write_times(9000, 2000);
    f.store.mds().with_set_tx(&set, |tx| {
        tx.tx().execute_batch("DROP INDEX mail_chats_newest_at; ALTER TABLE mail_chats DROP COLUMN newest_at;").unwrap();
        Ok(())
    }).unwrap();
    f.store.upgrade_chats().unwrap();
    assert_eq!(newest(), (2, 2000));
    write_times(9000, 3000);
    let restarted = SqliteMailStore::new(
        Arc::new(SqliteCasMds::open(f.root.path().join("mds")).unwrap()),
        "example.com",
    );
    restarted
        .with_mail_tx(f.alice, false, &set, |_| Ok(()))
        .unwrap();
    assert_eq!(newest(), (2, 3000));
    f.store.delete_email(f.alice, item(&last["id"])).unwrap();
    assert_eq!(newest(), (1, 9000));
}

#[tokio::test]
async fn started_at_stays_when_lines_come_and_go_and_an_older_store_gets_one() {
    let f = Fixture::new().await;
    f.mailbox(f.alice, "Inbox", Some("\\Inbox"));
    let first = f.send(f.alice, start(BOB, "first")).await;
    let id = first["chatId"].as_str().unwrap();
    let carol = create_account(&f.db, "carol@example.com");
    let sql = |account: i32, statement: &str| {
        f.store
            .mds()
            .with_set_tx(&account_id_to_setid(account), |tx| {
                tx.tx()
                    .execute_batch(statement)
                    .map_err(|err| mds::Error::Other(err.to_string()))
            })
            .unwrap();
    };
    // Move the past back, so that the dates differ without waiting.
    sql(
        f.alice,
        "UPDATE mail_chats SET started_at=1000; UPDATE item SET received_at=1000;",
    );
    f.send(f.alice, start("carol@example.com", "between")).await;
    let list = || async {
        email::query(
            &f.db,
            &f.store,
            f.alice,
            json!({"calculateTotal":true,(PROPERTY):{"show":"chats"}}),
        )
        .await
        .unwrap()
    };
    let row = |page: &Value, at: usize| {
        page[PROPERTY]["chats"][page["ids"][at].as_str().unwrap()].clone()
    };
    let page = list().await;
    assert_eq!(row(&page, 1)["id"], id);
    assert_eq!(row(&page, 1)["startedAt"], "1970-01-01T00:00:01.000Z");
    assert_eq!(row(&page, 1)["newestAt"], "1970-01-01T00:00:01.000Z");

    // A new line moves the row up. Its start stays.
    tokio::time::sleep(Duration::from_millis(5)).await;
    f.send(f.alice, start(BOB, "second")).await;
    let page = list().await;
    assert_eq!(row(&page, 0)["id"], id);
    assert_eq!(row(&page, 0)["startedAt"], "1970-01-01T00:00:01.000Z");
    assert_ne!(row(&page, 0)["newestAt"], "1970-01-01T00:00:01.000Z");
    f.store.delete_email(f.alice, item(&first["id"])).unwrap();
    let got = |account| {
        let f = &f;
        async move {
            f.chat_call(account, "Chat/get", json!({"ids":[id]}))
                .await
                .unwrap()["list"][0]
                .clone()
        }
    };
    let row = got(f.alice).await;
    assert_eq!((&row["lines"], &row["newestSeq"]), (&json!(1), &json!(2)));
    assert_eq!(row["startedAt"], "1970-01-01T00:00:01.000Z");

    // Stores of the first builds have no such column.
    for account in [f.alice, f.bob, carol] {
        sql(account, "ALTER TABLE mail_chats DROP COLUMN started_at;");
    }
    sql(f.bob, "UPDATE item SET received_at=2000;");
    sql(carol, "DELETE FROM membership; DELETE FROM item;");
    let before = datetime::Utc::now().timestamp_millis();
    f.store.upgrade_chats().unwrap();
    f.store.upgrade_chats().unwrap();
    assert_eq!(got(f.bob).await["startedAt"], "1970-01-01T00:00:02.000Z");
    let row = got(f.alice).await;
    assert_eq!(row["startedAt"], row["newestAt"]);
    let started: i64 = f
        .store
        .mds()
        .with_set_read(&account_id_to_setid(carol), |db| {
            db.query_row("SELECT started_at FROM mail_chats", [], |r| r.get(0))
                .map_err(|err| mds::Error::Other(err.to_string()))
        })
        .unwrap();
    assert!(started >= before);
}

#[tokio::test]
async fn one_unreadable_store_does_not_stop_the_others_upgrade() {
    let f = Fixture::new().await;
    create_account(&f.db, "carol@example.com");
    f.send(f.alice, start(BOB, "one")).await;
    f.send(f.alice, start("carol@example.com", "two")).await;
    // In the order of the upgrade, so the first one is broken.
    let sets = f.store.mds().list_sets().unwrap();
    assert_eq!(sets.len(), 3);
    let run = |set, statement: &str| {
        f.store.mds().with_set_tx(set, |tx| {
            tx.tx()
                .execute_batch(statement)
                .map_err(|err| mds::Error::Other(err.to_string()))
        })
    };
    for set in &sets {
        run(set, "ALTER TABLE mail_chats DROP COLUMN started_at;").unwrap();
    }
    run(&sets[0], "DROP TABLE mail_chat_lines;").unwrap();
    f.store.upgrade_chats().unwrap();
    let read = "UPDATE mail_chats SET started_at=started_at;";
    assert!(run(&sets[0], read).is_err());
    for set in &sets[1..] {
        run(set, read).unwrap();
    }
}

#[tokio::test]
async fn mixed_list_uses_projections_without_loading_message_payloads() {
    let f = Fixture::new().await;
    f.mailbox(f.alice, "Inbox", Some("\\Inbox"));
    let first = f.send(f.alice, start(BOB, "common word")).await;
    let second = f.send(f.alice, start(BOB, "newest")).await;
    for line in [&first, &second] {
        let email = f.store.get_email(f.alice, item(&line["id"])).unwrap();
        let path = mds::blob::blob_path(&f.store.mds().blobs_root(), &email.blob_hash);
        std::fs::remove_file(path).unwrap();
    }
    let response = email::query(
        &f.db,
        &f.store,
        f.alice,
        json!({"filter":{"text":"common"},"limit":1,(PROPERTY):{"show":"chats"}}),
    )
    .await
    .unwrap();
    assert_eq!(response["ids"], json!([second["id"]]));
    assert_eq!(
        response[PROPERTY]["chats"][second["id"].as_str().unwrap()]["matchSeq"],
        1
    );
}

type ImapRead =
    tokio::io::Lines<tokio::io::BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>;
type ImapWrite = tokio::io::WriteHalf<tokio::io::DuplexStream>;

async fn imap_command(imap: &mut (ImapRead, ImapWrite), command: &str) {
    use tokio::io::AsyncWriteExt;
    imap.1
        .write_all(format!("t {command}\r\n").as_bytes())
        .await
        .unwrap();
    loop {
        let line = tokio::time::timeout(Duration::from_secs(3), imap.0.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if line.starts_with("t ") {
            assert!(line.starts_with("t OK"), "{command}: {line}");
            break;
        }
    }
}

async fn logged_in_imap(f: &Fixture) -> (ImapRead, ImapWrite) {
    use tokio::io::{AsyncBufReadExt, BufReader};
    f.db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE accounts SET password=?1 WHERE id=?2",
            params![bcrypt::hash("fixture-password", 4).unwrap(), f.alice],
        )
        .unwrap();
    let (client, server) = tokio::io::duplex(32 * 1024);
    let db = f.db.clone();
    let store: Arc<dyn MailStore> = f.store.clone();
    tokio::spawn(crate::imap::session::handle_connection(
        server,
        "127.0.0.1:0".parse().unwrap(),
        None,
        Arc::new(crate::imap::ImapConfig::default()),
        db,
        store,
        crate::imap::session::AccountSlots::new(),
        "example.com".into(),
    ));
    let (read, write) = tokio::io::split(client);
    let mut read = BufReader::new(read).lines();
    assert!(read.next_line().await.unwrap().is_some());
    let mut imap = (read, write);
    imap_command(&mut imap, "LOGIN alice@example.com fixture-password").await;
    imap
}

fn assert_recount(f: &Fixture, account: i32, step: usize) {
    f.store
        .mds()
        .with_set_read(&account_id_to_setid(account), |db| {
            let mut chats = db
                .prepare("SELECT chat_id,newest_seq,unread FROM mail_chats")
                .unwrap();
            for row in chats
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                })
                .unwrap()
            {
                let (id, stored_newest, stored_unread) = row.unwrap();
                let mut lines = db
                    .prepare(
                        "SELECT l.seq,l.mine,m.flags,json_extract(c.attrs,'$.special_use')
                 FROM mail_chat_lines l JOIN membership m ON m.item_id=l.item_id
                 JOIN container c ON c.id=m.container_id WHERE l.chat_id=?1",
                    )
                    .unwrap();
                let mut recount = std::collections::BTreeMap::new();
                for row in lines
                    .query_map([&id], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, bool>(1)?,
                            r.get::<_, u32>(2)?,
                            r.get::<_, Option<String>>(3)?,
                        ))
                    })
                    .unwrap()
                {
                    let (seq, mine, flags, role) = row.unwrap();
                    let entry = recount.entry(seq).or_insert((false, false, mine));
                    entry.0 |= role.as_deref() == Some("\\Trash");
                    entry.1 |= flags & Flags::SEEN != 0;
                }
                let mut newest = 0;
                let mut unread = 0;
                for (seq, (trash, seen, mine)) in recount {
                    if !trash {
                        newest = seq;
                        if !seen && !mine {
                            unread += 1;
                        }
                    }
                }
                assert_eq!(
                    (stored_newest, stored_unread),
                    (newest, unread),
                    "step {step}, account {account}, chat {id}"
                );
            }
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn chat_review_expiry_matches_full_recount() {
    use crate::mailstore::{RetentionParams, expiry::sweep_blocking};

    let f = Fixture::new().await;
    let inbox = f.mailbox(f.alice, "Inbox", Some("\\Inbox"));
    let junk = f.mailbox(f.alice, "Junk", Some("\\Junk"));
    let trash = f.mailbox(f.alice, "Trash", Some("\\Trash"));
    let first = f.send(f.bob, start(ALICE, "Inbox line")).await;
    let id = &first["chatId"];
    for (mailbox, text) in [(junk, "Junk line"), (trash, "Trash line")] {
        f.send(f.bob, json!({"id":id,"lineId":Uuid::new_v4(),"text":text}))
            .await;
        let line = *f.copies(f.alice).last().unwrap();
        f.store.move_email(f.alice, line, mailbox).unwrap();
    }
    let kept = f.copies(f.alice)[0];
    f.store.move_email(f.alice, kept, inbox).unwrap();
    let record = f.store.get_email(f.alice, kept).unwrap();
    f.store
        .create_blob_ref(f.alice, record.blob_hash, record.size_bytes, 100)
        .unwrap();
    let get = || f.chat_call(f.alice, "Chat/get", json!({"ids":[id]}));
    let before = get().await.unwrap();
    assert_eq!(before["list"][0]["unread"], 2);
    assert_recount(&f, f.alice, 0);

    assert_eq!(sweep_blocking(f.store.mds(), 101).unwrap(), 1);
    assert_eq!(get().await.unwrap(), before);
    assert_recount(&f, f.alice, 1);

    let report = f
        .store
        .retention_sweep_account(
            f.alice,
            &RetentionParams {
                junk_retention_days: 1,
                trash_retention_days: 1,
                max_deletes_per_sweep: 10,
                dry_run: false,
            },
            datetime::Utc::now().timestamp_millis() + 2 * 86_400_000,
        )
        .unwrap();
    assert_eq!((report.junk_removed, report.trash_removed), (1, 1));
    let after = get().await.unwrap();
    assert_ne!(before["state"], after["state"]);
    assert_eq!(after["list"][0]["unread"], 1);
    assert_eq!(after["list"][0]["newestSeq"], 1);
    assert_eq!(
        f.store.get_email(f.alice, kept).unwrap().mailbox_ids,
        [inbox]
    );
    assert_recount(&f, f.alice, 2);
}

#[tokio::test]
async fn chat_review_trash_membership_changes_emit_line() {
    let f = Fixture::new().await;
    let chat_box = f.mailbox(f.alice, "Chat", None);
    let trash = f.mailbox(f.alice, "Trash", Some("\\Trash"));
    let sent = f.send(f.bob, start(ALICE, "copy me")).await;
    let id = sent["chatId"].as_str().unwrap();
    let line = f.copies(f.alice)[0];
    let mut changes = f.push.subscribe_types(f.alice, true).unwrap();
    let lines = || f.chat_call(f.alice, "Chat/lines", json!({"chatId":id,"after":0}));
    let assert_line = |change: crate::jmap::StateChange| {
        assert_eq!(change.chat.len(), 1);
        let event = &change.chat[0];
        assert_eq!(
            (event.what, event.seq, event.chat_id.as_str()),
            ("line", 1, id)
        );
    };

    f.store
        .copy_message(f.alice, line, chat_box, trash, "copy", false)
        .unwrap();
    assert_line(changes.try_recv().unwrap());
    assert_eq!(
        f.store.get_email(f.alice, line).unwrap().mailbox_ids.len(),
        2
    );
    assert_eq!(lines().await.unwrap()["lines"], json!([]));

    assert_eq!(
        f.store
            .expunge_memberships(f.alice, trash, &[line])
            .unwrap(),
        1
    );
    assert_line(changes.try_recv().unwrap());
    assert_eq!(lines().await.unwrap()["lines"][0]["seq"], 1);

    let result = f
        .chat_call(f.alice, "Chat/set", json!({"update":{(id):{"trashTo":1}}}))
        .await
        .unwrap();
    assert!(result["updated"].get(id).is_some(), "{result}");
    assert_line(changes.try_recv().unwrap());
    assert_eq!(lines().await.unwrap()["lines"], json!([]));
}

#[tokio::test]
async fn chat_review_large_updates_emit_one_chat_event() {
    let f = Fixture::new().await;
    let first = f.send(f.bob, start(ALICE, "one")).await;
    let id = first["chatId"].as_str().unwrap();
    for _ in 1..40 {
        f.send(
            f.bob,
            json!({"id":id,"lineId":Uuid::new_v4(),"text":"line"}),
        )
        .await;
    }
    let mut changes = f.push.subscribe_types(f.alice, true).unwrap();
    for property in ["readTo", "trashTo"] {
        let result = f
            .chat_call(
                f.alice,
                "Chat/set",
                json!({"update":{(id):{(property):40}}}),
            )
            .await
            .unwrap();
        assert_eq!(result["updated"][id]["unread"], 0);
        let change = changes.try_recv().unwrap();
        assert_eq!(change.chat.len(), 1, "{property}");
        let event = &change.chat[0];
        assert_eq!(
            (event.what, event.seq, event.chat_id.as_str()),
            ("lines", 40, id)
        );
        assert!(changes.try_recv().is_err());
    }
    assert_recount(&f, f.alice, 0);
}

#[tokio::test]
async fn chat_review_object_limits_reject_the_whole_call() {
    let f = Fixture::new().await;
    let first = f.send(f.bob, start(ALICE, "unread")).await;
    let id = first["chatId"].as_str().unwrap();
    let limit = crate::jmap::MAX_OBJECTS_PER_CALL;
    let mut updates: serde_json::Map<String, Value> = (0..limit)
        .map(|n| (format!("missing{n}"), json!({"readTo":1})))
        .collect();
    updates.insert(id.into(), json!({"readTo":1}));
    for (method, args) in [
        ("Chat/get", json!({"ids":vec![id; limit + 1]})),
        ("Chat/set", json!({"update":updates})),
    ] {
        let err = f.chat_call(f.alice, method, args).await.unwrap_err();
        let err = err
            .downcast_ref::<crate::jmap::types::JmapMethodError>()
            .unwrap();
        assert_eq!(err.error_type, "requestTooLarge");
    }
    let view = f
        .chat_call(f.alice, "Chat/get", json!({"ids":[id]}))
        .await
        .unwrap();
    assert_eq!(view["list"][0]["unread"], 1);
}

#[tokio::test]
async fn chat_review_mailbox_counts_share_the_membership_snapshot() {
    let f = Fixture::new().await;
    let inbox = f.mailbox(f.alice, "Inbox", Some("\\Inbox"));
    let chat_box = f.mailbox(f.alice, "Chat", None);
    f.send(f.bob, start(ALICE, "move me")).await;
    let line = f.copies(f.alice)[0];
    let store = f.store.clone();
    let account = f.alice;
    let (started, ready) = tokio::sync::oneshot::channel();
    let (stop, mut running) = tokio::sync::oneshot::channel::<()>();
    let writer = tokio::task::spawn_blocking(move || {
        store.move_email(account, line, inbox).unwrap();
        started.send(()).unwrap();
        let mut dest = chat_box;
        while matches!(
            running.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ) {
            store.move_email(account, line, dest).unwrap();
            dest = if dest == inbox { chat_box } else { inbox };
            std::thread::yield_now();
        }
    });
    ready.await.unwrap();
    for _ in 0..150 {
        let result = crate::jmap::mailbox::get(&f.db, &f.store, account, json!({(PROPERTY):{}}))
            .await
            .unwrap();
        let list = result["list"].as_array().unwrap();
        let inbox_reply = list.iter().find(|row| row["role"] == "inbox").unwrap();
        assert_eq!(inbox_reply[PROPERTY]["unreadChats"], 1);
        assert_eq!(inbox_reply["unreadEmails"], 0, "{result}");
    }
    stop.send(()).unwrap();
    writer.await.unwrap();
}

#[tokio::test]
async fn chat_review_get_reads_each_domain_once() {
    let f = Fixture::new().await;
    for _ in 0..3 {
        let mut args = start(BOB, "topic line");
        args["topic"] = json!("Same topic");
        f.send(f.alice, args).await;
    }
    GROUP_READS.with(|reads| reads.set(0));
    let result = f
        .chat_call(f.alice, "Chat/get", json!({"ids":null}))
        .await
        .unwrap();
    assert_eq!(result["list"].as_array().unwrap().len(), 3);
    GROUP_READS.with(|reads| assert_eq!(reads.get(), 1));
}

#[tokio::test]
async fn chat_review_get_state_tracks_peer_projection() {
    let f = Fixture::new().await;
    let first = f.send(f.alice, start(BOB, "hello")).await;
    let id = first["chatId"].as_str().unwrap();
    let get = || f.chat_call(f.alice, "Chat/get", json!({"ids":[id]}));
    let original = get().await.unwrap();
    let select_all = f
        .chat_call(f.alice, "Chat/get", json!({"ids":null}))
        .await
        .unwrap();
    let select_none = f
        .chat_call(f.alice, "Chat/get", json!({"ids":[]}))
        .await
        .unwrap();
    assert_eq!(original["state"], select_all["state"]);
    assert_eq!(original["state"], select_none["state"]);

    f.db.conn
        .lock()
        .unwrap()
        .execute("UPDATE accounts SET name='Robert' WHERE id=?1", [f.bob])
        .unwrap();
    let renamed = get().await.unwrap();
    assert_ne!(renamed["state"], original["state"]);
    assert_eq!(renamed["list"][0]["peer"]["name"], "Robert");

    f.db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE accounts SET email='robert@example.com' WHERE id=?1",
            [f.bob],
        )
        .unwrap();
    let moved = get().await.unwrap();
    assert_ne!(moved["state"], renamed["state"]);
    assert_eq!(moved["list"][0]["peer"]["email"], "robert@example.com");

    f.set_group("example.com", "").await.unwrap();
    let disabled = get().await.unwrap();
    assert_ne!(disabled["state"], moved["state"]);
    assert_eq!(disabled["list"][0]["peer"]["available"], false);
    let err = f
        .chat_call(
            f.alice,
            "Chat/set",
            json!({"ifInState":moved["state"],"update":{(id):{"starred":true}}}),
        )
        .await
        .unwrap_err();
    assert_eq!(
        err.downcast_ref::<crate::jmap::types::JmapMethodError>()
            .unwrap()
            .error_type,
        "stateMismatch"
    );
    let current = f
        .chat_call(
            f.alice,
            "Chat/set",
            json!({"ifInState":disabled["state"],"update":{(id):{"starred":true}}}),
        )
        .await
        .unwrap();
    assert_eq!(current["oldState"], disabled["state"]);
    assert_eq!(current["newState"], get().await.unwrap()["state"]);

    remove_account(&f.db.conn, f.bob);
    let removed = get().await.unwrap();
    assert_ne!(removed["state"], current["newState"]);
    assert!(removed["list"][0]["peer"]["name"].is_null());
    assert_eq!(removed["list"][0]["peer"]["available"], false);
}

#[tokio::test]
async fn random_jmap_and_imap_changes_match_a_full_recount() {
    use rand::{Rng, SeedableRng, seq::SliceRandom};
    let seed = 27_122_026;
    println!("chat recount seed={seed}");
    let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
    let f = Fixture::new().await;
    let inbox = f.mailbox(f.alice, "Inbox", Some("\\Inbox"));
    let trash = f.mailbox(f.alice, "Trash", Some("\\Trash"));
    let first = f.send(f.bob, start(ALICE, "initial")).await;
    let id = first["chatId"].as_str().unwrap();
    let chat = f
        .store
        .list_mailboxes(f.alice)
        .unwrap()
        .into_iter()
        .find(|b| b.name == "Chat")
        .unwrap()
        .id;
    let mut wire = logged_in_imap(&f).await;
    let mut covered = [0; 11];
    for step in 0..320 {
        use crate::mailstore::ListOpts;
        let mut boxes = [(chat, "Chat"), (inbox, "Inbox"), (trash, "Trash")];
        boxes.shuffle(&mut rng);
        let mut all = Vec::new();
        for (mailbox, name) in boxes {
            let rows = f
                .store
                .list_emails_in_mailbox(f.alice, mailbox, ListOpts::default())
                .unwrap();
            all.extend(rows.into_iter().map(|row| (row, name)));
        }
        let last = f
            .chat_call(f.alice, "Chat/get", json!({"ids":[id]}))
            .await
            .unwrap()["list"][0]["lastSeq"]
            .as_i64()
            .unwrap();
        let bound = rng.gen_range(0..=last);
        let action = if all.is_empty() {
            rng.gen_range(0..2)
        } else {
            rng.gen_range(0..11)
        };
        match action {
            0 => {
                f.send(f.alice, start(BOB, "send")).await;
            }
            1 => {
                f.send(f.bob, start(ALICE, "receive")).await;
            }
            2 | 8 | 9 => {
                let property = if action == 2 {
                    "readTo"
                } else if action == 8 {
                    "archivedTo"
                } else {
                    "trashTo"
                };
                let reply = f
                    .chat_call(
                        f.alice,
                        "Chat/set",
                        json!({"update":{(id):{(property):bound}}}),
                    )
                    .await
                    .unwrap();
                assert!(reply["updated"][id].is_object(), "{reply}");
            }
            3..=6 => {
                let eligible: Vec<_> = all
                    .iter()
                    .filter(|(_, name)| match action {
                        4 => *name != "Trash",
                        5 => *name == "Trash",
                        _ => true,
                    })
                    .collect();
                let Some((row, name)) = eligible.choose(&mut rng).copied() else {
                    continue;
                };
                imap_command(&mut wire, &format!("SELECT {name}")).await;
                let uid = row.uid;
                match action {
                    3 => imap_command(&mut wire, &format!("UID STORE {uid} -FLAGS (\\Seen)")).await,
                    4 => {
                        if f.store
                            .get_email(f.alice, row.id)
                            .unwrap()
                            .mailbox_ids
                            .contains(&trash)
                        {
                            continue;
                        }
                        imap_command(&mut wire, &format!("UID COPY {uid} Trash")).await;
                    }
                    5 => {
                        if f.store
                            .get_email(f.alice, row.id)
                            .unwrap()
                            .mailbox_ids
                            .contains(&inbox)
                        {
                            continue;
                        }
                        imap_command(&mut wire, &format!("UID MOVE {uid} Inbox")).await;
                    }
                    6 => {
                        imap_command(&mut wire, &format!("UID STORE {uid} +FLAGS (\\Deleted)"))
                            .await;
                        imap_command(&mut wire, &format!("UID EXPUNGE {uid}")).await;
                    }
                    _ => unreachable!(),
                }
            }
            7 => {
                let (row, _) = all.choose(&mut rng).unwrap();
                let reply = email::set(
                    &f.db,
                    &f.store,
                    &f.domains,
                    f.alice,
                    json!({"destroy":[row.id.0.to_string()]}),
                    &f.classifier,
                )
                .await
                .unwrap();
                assert_eq!(reply["destroyed"], json!([row.id.0.to_string()]));
            }
            10 => {
                let (row, _) = all.choose(&mut rng).unwrap();
                if f.store
                    .get_email(f.alice, row.id)
                    .unwrap()
                    .mailbox_ids
                    .len()
                    != 1
                {
                    continue;
                }
                let item = row.id.0.to_string();
                let seen = if row.keywords.0 & Flags::SEEN == 0 {
                    Value::Bool(true)
                } else {
                    Value::Null
                };
                let reply = email::set(
                    &f.db,
                    &f.store,
                    &f.domains,
                    f.alice,
                    json!({"update":{(&item):{"keywords/$seen":seen}}}),
                    &f.classifier,
                )
                .await
                .unwrap();
                assert!(reply["updated"].get(&item).is_some(), "{reply}");
            }
            _ => unreachable!(),
        }
        covered[action] += 1;
        assert_recount(&f, f.alice, step);
        assert_recount(&f, f.bob, step);
    }
    assert!(covered.iter().all(|&n| n > 0), "{covered:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discard_and_retry_serialize_in_both_orders() {
    use crate::mailstore::chat::ChatPatch;
    for retry_wins in [false, true] {
        let f = Arc::new(Fixture::new().await);
        let (line, chat, _) = f.waiting();
        f.store
            .mds()
            .with_set_tx(&account_id_to_setid(f.alice), |tx| {
                tx.tx()
                    .execute(
                        "UPDATE item SET received_at=?1 WHERE id=?2",
                        params![datetime::Utc::now().timestamp_millis() - 11_000, line.id],
                    )
                    .unwrap();
                Ok(())
            })
            .unwrap();
        let retry_args = retry(&line);
        let patch_args = json!({"update":{(&chat.id):{"discard":line.line_id}}});
        let (locked, ready) = tokio::sync::oneshot::channel();
        let (go, start) = std::sync::mpsc::channel();
        let winner_fixture = f.clone();
        let line_id = line.line_id.clone();
        let chat_id = chat.id.clone();
        let winner = tokio::task::spawn_blocking(move || {
            let f = winner_fixture;
            let _lane = send_lane(f.alice);
            locked.send(()).unwrap();
            start.recv_timeout(Duration::from_secs(3)).unwrap();
            if retry_wins {
                let sender = f.account(f.alice);
                let peer = f.account(f.bob);
                let (mut line, message) = store_sender(
                    &f.db.conn,
                    &f.store,
                    &sender,
                    &peer,
                    &chat,
                    &line_id,
                    "waiting",
                    &[],
                )
                .unwrap();
                deliver(
                    &f.db.conn,
                    &f.store,
                    &sender,
                    &peer,
                    chat,
                    &mut line,
                    message.unwrap(),
                    None,
                )
                .unwrap();
                assert_eq!(line.state, LineState::Delivered);
            } else {
                let patch: ChatPatch = serde_json::from_value(json!({"discard":line_id})).unwrap();
                let outcome =
                    methods::apply_patch_locked(&f.db.conn, &f.store, f.alice, &chat_id, &patch)
                        .unwrap();
                assert!(matches!(outcome, Ok(Some("discarded"))));
            }
        });
        ready.await.unwrap();
        let (entered, contending) = tokio::sync::oneshot::channel();
        let loser_fixture = f.clone();
        let loser = tokio::spawn(async move {
            entered.send(()).unwrap();
            if retry_wins {
                loser_fixture
                    .chat_call(loser_fixture.alice, "Chat/set", patch_args)
                    .await
                    .unwrap()
            } else {
                loser_fixture.refuse(loser_fixture.alice, retry_args).await
            }
        });
        contending.await.unwrap();
        go.send(()).unwrap();
        winner.await.unwrap();
        let result = loser.await.unwrap();
        if retry_wins {
            assert_eq!(result["updated"][line.chat_id]["discard"], "delivered");
            assert_eq!(f.copies(f.bob).len(), 1);
        } else {
            assert!(
                result["description"]
                    .as_str()
                    .unwrap()
                    .contains("discarded"),
                "{result}"
            );
            assert!(f.copies(f.bob).is_empty());
        }
    }
}

#[tokio::test]
async fn discard_keeps_the_copy_when_the_peer_store_cannot_be_checked() {
    let f = Fixture::new().await;
    let (mut line, chat, _) = f.waiting();
    f.store
        .finish_chat_line(f.alice, &mut line, LineState::Failed)
        .unwrap();
    f.db.conn
        .lock()
        .unwrap()
        .execute("DELETE FROM accounts WHERE id=?1", [f.bob])
        .unwrap();
    let result = f
        .chat_call(
            f.alice,
            "Chat/set",
            json!({"update":{(&chat.id):{"discard":line.line_id}}}),
        )
        .await
        .unwrap();
    assert_eq!(result["notUpdated"][&chat.id]["type"], "invalidProperties");
    let result = f
        .chat_call(f.alice, "Chat/get", json!({"ids":[chat.id]}))
        .await
        .unwrap();
    assert_eq!(result["list"][0]["stuck"]["lineId"], line.line_id);
    assert_eq!(result["list"][0]["peer"]["available"], false);
}

#[tokio::test]
async fn simultaneous_starts_file_both_ways_and_notify_both_accounts() {
    let f = Fixture::new().await;
    let a_box = f.mailbox(f.alice, "Chat", None);
    let b_box = f.mailbox(f.bob, "Chat", None);
    let mut a_imap = f.store.subscribe_mailbox(f.alice, a_box).unwrap();
    let mut b_imap = f.store.subscribe_mailbox(f.bob, b_box).unwrap();
    let mut a_jmap = f.push.subscribe(f.alice).unwrap();
    let mut b_jmap = f.push.subscribe(f.bob).unwrap();

    let (a, b) = tokio::join!(
        f.send(f.alice, start(BOB, "from Alice")),
        f.send(f.bob, start(ALICE, "from Bob")),
    );
    assert_eq!(a["chatId"], b["chatId"]);
    for (owner, other, own, mailbox, imap, push) in [
        (f.alice, BOB, a, a_box, &mut a_imap, &mut a_jmap),
        (f.bob, ALICE, b, b_box, &mut b_imap, &mut b_jmap),
    ] {
        assert_eq!(own["state"], "delivered");
        let own_id = item(&own["id"]);
        let copies = f.copies(owner);
        assert_eq!(copies.len(), 2);
        for id in copies {
            let mail = f.store.get_email(owner, id).unwrap();
            assert_eq!(mail.mailbox_ids, vec![mailbox]);
            assert!(f.store.is_chat_item(owner, id).unwrap());
            assert_eq!(
                mail.keywords,
                Flags(if id == own_id { Flags::SEEN } else { 0 })
            );
            assert_eq!(
                if id == own_id {
                    mail.envelope.to[0].as_str()
                } else {
                    mail.envelope.from.as_str()
                },
                other
            );
            assert!(matches!(
                imap.try_recv(),
                Ok(ContainerEvent::ItemAdded { .. })
            ));
        }
        let events: Vec<_> = std::iter::from_fn(|| push.try_recv().ok())
            .filter(|event| !event.changed.is_empty())
            .collect();
        assert_eq!(events.len(), 2);
        f.store
            .mds()
            .with_set_read(&account_id_to_setid(owner), |db| {
                let stored: (i64, i64) = db
                    .query_row("SELECT newest_seq,unread FROM mail_chats", [], |row| {
                        Ok((row.get(0)?, row.get(1)?))
                    })
                    .unwrap();
                assert_eq!(stored, (2, 1));
                Ok(())
            })
            .unwrap();
        assert!(events.iter().all(|event| event.account_id == owner
            && event.changed.contains_key("Email")
            && event.changed.contains_key("Mailbox")));
        assert_eq!(
            events
                .iter()
                .filter(|event| event.changed.contains_key("EmailDelivery"))
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn line_ids_dedupe_only_within_one_sender_and_chat() {
    let f = Fixture::new().await;
    let mut req = start(BOB, "\nhello 🐨\r\n ");
    req["topic"] = json!("Hi");
    let line = f.send(f.alice, req.clone()).await;
    assert_eq!(f.send(f.alice, req.clone()).await, line);
    let mut by_id = json!({"id":line["chatId"], "lineId":req["lineId"], "text": req["text"]});
    assert_eq!(f.send(f.alice, by_id.clone()).await, line);
    by_id["text"] = json!("different");
    let error = f.refuse(f.alice, by_id.clone()).await;
    assert_eq!(error["description"], Refusal::DifferentText.to_string());
    assert_eq!(f.copies(f.alice).len(), 1);
    let reverse = f.send(f.bob, by_id).await;
    assert_eq!(reverse["lineId"], line["lineId"]);
    assert_eq!(reverse["chatId"], line["chatId"]);
    assert_eq!(f.copies(f.alice).len(), 2);
    assert_eq!(f.copies(f.bob).len(), 2);
}

#[tokio::test]
async fn crash_gap_retry_completes_one_copy_on_each_side() {
    let f = Fixture::new().await;
    let (line, _, _) = f.waiting();
    assert_eq!(f.copies(f.alice).len(), 1);
    assert!(f.copies(f.bob).is_empty());
    let result = f.send(f.alice, retry(&line)).await;
    assert_eq!(result["id"], line.id);
    assert_eq!(result["state"], "delivered");
    assert_eq!(f.copies(f.alice).len(), 1);
    assert_eq!(f.copies(f.bob).len(), 1);
}

#[tokio::test]
async fn late_retry_respects_receiver_tombstone() {
    let f = Fixture::new().await;
    let (line, mut chat, message) = f.waiting();
    chat.peer_key = f.account(f.alice).key;
    let received = f
        .store
        .file_chat_copy(f.bob, 0, &chat, &line.line_id, &message, &[], false)
        .unwrap()
        .unwrap();
    f.store
        .delete_email(f.bob, ItemId(received.id.parse().unwrap()))
        .unwrap();
    let result = f.send(f.alice, retry(&line)).await;
    assert_eq!(result["state"], "delivered");
    assert_eq!(f.copies(f.alice).len(), 1);
    assert!(f.copies(f.bob).is_empty());
}

#[tokio::test]
async fn waiting_line_blocks_until_trashed_and_old_retry_is_refused() {
    let f = Fixture::new().await;
    let (line, _, _) = f.waiting();
    let next = start(BOB, "next");
    assert_eq!(
        f.refuse(f.alice, next.clone()).await["description"],
        Refusal::Blocked.to_string()
    );
    let trash = f.mailbox(f.alice, "Trash", Some("\\Trash"));
    let id = ItemId(line.id.parse().unwrap());
    f.store.move_email(f.alice, id, trash).unwrap();
    assert_eq!(f.send(f.alice, next).await["state"], "delivered");
    assert_eq!(
        f.refuse(f.alice, retry(&line)).await["description"],
        Refusal::OlderLine.to_string()
    );
    f.store.delete_email(f.alice, id).unwrap();
    assert_eq!(
        f.refuse(f.alice, retry(&line)).await["description"],
        Refusal::Discarded.to_string()
    );
}

async fn append(store: Arc<SqliteMailStore>, account: i32, mailbox: &str, raw: Vec<u8>) {
    let head = format!("\"{mailbox}\"");
    let response = crate::imap::op::append::handle("test", &head, raw, account, store).await;
    assert!(response.starts_with("test OK"), "{response}");
}

#[tokio::test]
async fn chat_subjects_and_references_do_not_thread_and_imap_upload_is_mail() {
    let f = Fixture::new().await;
    f.mailbox(f.alice, "Inbox", Some("\\Inbox"));
    let fixture = &f;
    let send = |text| async move {
        let mut request = start(BOB, text);
        request["topic"] = json!("Hi");
        fixture.send(fixture.alice, request).await
    };
    let first = send("one").await;
    let second = send("two").await;
    assert_ne!(first["chatId"], second["chatId"]);
    append(
        f.store.clone(),
        f.alice,
        "Inbox",
        b"Subject: Hi\r\nMessage-ID: <ordinary@example.com>\r\n\r\nmail\r\n".to_vec(),
    )
    .await;
    let found = email::get(
        &f.db,
        &f.store,
        f.alice,
        json!({"properties":["id","subject","threadId"]}),
    )
    .await
    .unwrap();
    let rows = found["list"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|row| row["subject"] == "Hi"));
    assert_eq!(
        rows.iter().filter(|row| row["threadId"].is_null()).count(),
        2
    );

    let original = f.store.get_email(f.alice, item(&first["id"])).unwrap();
    let raw = f.store.mds().get_blob(&original.blob_hash).unwrap();
    let message_id = parse(&raw).unwrap().message_id().unwrap().to_owned();
    let state = f.store.email_state(f.alice).unwrap();
    append(
        f.store.clone(),
        f.alice,
        "Inbox",
        format!("Subject: Reference only\r\nReferences: <{message_id}>\r\n\r\nmail\r\n")
            .into_bytes(),
    )
    .await;
    let reference = f.store.email_changes(f.alice, state).unwrap().created[0];
    let thread = f
        .store
        .thread_for_email(f.alice, reference)
        .unwrap()
        .unwrap();
    assert_eq!(
        f.store.list_thread(f.alice, thread).unwrap(),
        vec![reference]
    );

    let state = f.store.email_state(f.alice).unwrap();
    append(f.store.clone(), f.alice, "Inbox", raw).await;
    let upload = f.store.email_changes(f.alice, state).unwrap().created[0];
    assert!(!f.store.is_chat_item(f.alice, upload).unwrap());
    let thread = f.store.thread_for_email(f.alice, upload).unwrap().unwrap();
    assert_eq!(f.store.list_thread(f.alice, thread).unwrap().len(), 2);
}

#[tokio::test]
async fn removed_account_leaves_readable_chat_and_reused_address_gets_new_chat() {
    let f = Fixture::new().await;
    let first = f.send(f.alice, start(BOB, "original")).await;
    let old_key = f.account(f.bob).key;
    f.db.conn
        .lock()
        .unwrap()
        .execute("DELETE FROM accounts WHERE id=?1", [f.bob])
        .unwrap();
    let chat = first["chatId"].as_str().unwrap();
    assert_eq!(
        f.store.chat(f.alice, chat).unwrap().unwrap().peer_key,
        old_key
    );
    assert_eq!(
        f.store
            .get_email(f.alice, item(&first["id"]))
            .unwrap()
            .envelope
            .to,
        [BOB]
    );
    let to_old = json!({"id":chat, "lineId":Uuid::new_v4(), "text":"still there?"});
    assert_eq!(
        f.refuse(f.alice, to_old.clone()).await["description"],
        Refusal::Recipient.to_string()
    );
    let new_bob = create_account(&f.db, BOB);
    assert_ne!(f.account(new_bob).key, old_key);
    assert_eq!(
        f.refuse(f.alice, to_old).await["description"],
        Refusal::Recipient.to_string()
    );
    let new = f.send(f.alice, start(BOB, "new person")).await;
    assert_ne!(new["chatId"], first["chatId"]);
    assert_eq!(f.copies(new_bob).len(), 1);
}

#[tokio::test]
async fn all_recipient_refusals_have_the_same_response() {
    let f = Fixture::new().await;
    let lookup = |to| f.chat_call(f.alice, "Chat/lookup", json!({"to":to}));
    let unavailable = json!({"available":false,"chatId":null});
    let cross = "bob@other.example.com";
    create_account(&f.db, cross);
    assert_eq!(lookup(cross).await.unwrap(), unavailable);
    let missing_request = start("nobody@other.example.com", "hello");
    let began = tokio::time::Instant::now();
    let expected = f.refuse(f.alice, missing_request).await;
    assert!(began.elapsed() >= REFUSAL_FLOOR);
    assert_eq!(
        expected,
        json!({"type":"forbiddenToSend","description":Refusal::Recipient.to_string()})
    );
    let began = tokio::time::Instant::now();
    assert_eq!(f.refuse(f.alice, start(cross, "hello")).await, expected);
    assert!(began.elapsed() >= REFUSAL_FLOOR);
    assert_eq!(f.refuse(f.alice, start(ALICE, "hello")).await, expected);

    for alias in ["alias@example.com", "@example.com"] {
        f.aliases
            .set(
                RecordKey::collection(aliases::namespace_name(), alias),
                PropValue::Object(std::collections::BTreeMap::from([
                    ("address".into(), PropValue::String(alias.into())),
                    ("target".into(), PropValue::String(BOB.into())),
                    ("enabled".into(), PropValue::Bool(true)),
                ])),
                opts(Version::zero()),
            )
            .await
            .unwrap();
    }
    for address in ["alias@example.com", "caught@example.com"] {
        let routed = aliases::recipient_accounts(&f.aliases, &f.db.conn, address)
            .await
            .unwrap();
        assert_eq!(routed[0].id, f.bob);
        assert_eq!(f.refuse(f.alice, start(address, "hello")).await, expected);
        assert_eq!(lookup(address).await.unwrap(), unavailable);
    }

    f.set_group("example.com", "").await.unwrap();
    assert_eq!(f.refuse(f.alice, start(BOB, "hello")).await, expected);
    f.set_group("example.com", "shared").await.unwrap();
    f.set_group("other.example.com", "shared").await.unwrap();
    assert!(f.set_group("other.example.com", "bad group").await.is_err());
    f.db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE accounts SET allowed_recipients='[\"alice@example.com\"]' WHERE id=?1",
            [f.alice],
        )
        .unwrap();
    assert_eq!(f.refuse(f.alice, start(BOB, "hello")).await, expected);
    assert_eq!(lookup(BOB).await.unwrap(), unavailable);
    assert!(f.copies(f.alice).is_empty());
    f.db.conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE accounts SET allowed_recipients='[\"*@other.example.com\"]' WHERE id=?1",
            [f.alice],
        )
        .unwrap();
    assert_eq!(
        f.send(f.alice, start(cross, "hello")).await["state"],
        "delivered"
    );
}

#[tokio::test]
async fn chat_mailbox_adopts_existing_follows_rename_and_recreates_after_delete() {
    let f = Fixture::new().await;
    let original = f.mailbox(f.alice, "Chat", None);
    append(
        f.store.clone(),
        f.alice,
        "Chat",
        b"Subject: ordinary\r\n\r\nmail\r\n".to_vec(),
    )
    .await;
    let ordinary = f.copies(f.alice)[0];
    let first = f.send(f.alice, start(BOB, "one")).await;
    assert_eq!(
        f.store
            .get_email(f.alice, item(&first["id"]))
            .unwrap()
            .mailbox_ids,
        vec![original]
    );
    assert!(!f.store.is_chat_item(f.alice, ordinary).unwrap());
    f.store
        .rename_mailbox(f.alice, original, "Saved chat", None)
        .unwrap();
    let second = f.send(f.alice, start(BOB, "two")).await;
    assert_eq!(
        f.store
            .get_email(f.alice, item(&second["id"]))
            .unwrap()
            .mailbox_ids,
        vec![original]
    );
    assert!(f.store.mailbox_by_name(f.alice, "Chat").unwrap().is_none());

    f.store
        .destroy_mailbox(f.alice, original, DestroyPolicy::Delete)
        .unwrap();
    let third = f.send(f.alice, start(BOB, "three")).await;
    let new_box = f.store.mailbox_by_name(f.alice, "Chat").unwrap().unwrap();
    assert_ne!(original, new_box);
    assert_eq!(
        f.store
            .get_email(f.alice, item(&third["id"]))
            .unwrap()
            .mailbox_ids,
        vec![new_box]
    );
    assert!(third["seq"].as_i64().unwrap() > second["seq"].as_i64().unwrap());
}

#[tokio::test]
async fn reopening_through_ordinary_mail_paths_keeps_chat_mail_and_threading() {
    let f = Fixture::new().await;
    let mut request = start(BOB, "line");
    request["topic"] = json!("Hi");
    let line = f.send(f.alice, request).await;
    let line_id = item(&line["id"]);
    let account = f.alice;
    let root = f.root.path().join("mds");
    drop(f.store);

    // MDS opens the persisted data independently of maild's chat module.
    let mds = Arc::new(SqliteCasMds::open(root).unwrap());
    assert!(
        mds.fetch_item_meta(&account_id_to_setid(account), &line_id)
            .is_ok()
    );
    let reopened = Arc::new(SqliteMailStore::new(mds, "example.com"));
    let chat_box = reopened.mailbox_by_name(account, "Chat").unwrap().unwrap();
    let mail = reopened.get_email(account, line_id).unwrap();
    assert_eq!(mail.mailbox_ids, vec![chat_box]);
    assert_eq!(
        parse(&reopened.mds().get_blob(&mail.blob_hash).unwrap())
            .unwrap()
            .body_text(0)
            .unwrap(),
        "line"
    );
    for raw in [
        b"Subject: Hi\r\nMessage-ID: <ordinary@example.com>\r\n\r\nordinary\r\n".as_slice(),
        b"Subject: Re: Hi\r\n\r\nordinary reply\r\n".as_slice(),
    ] {
        append(reopened.clone(), account, "Chat", raw.to_vec()).await;
    }
    let threads = reopened.list_threads(account, 0, 10).unwrap();
    assert_eq!(threads.len(), 1);
    let items = reopened.list_thread(account, threads[0].clone()).unwrap();
    assert_eq!(items.len(), 2);
    assert!(!items.contains(&line_id));
    assert!(reopened.is_chat_item(account, line_id).unwrap());
}

#[tokio::test]
async fn chat_create_and_submission_refuse_extra_properties_and_both_chat_copies() {
    let f = Fixture::new().await;
    let extra = f
        .request(
            f.alice,
            json!({(PROPERTY):start(BOB, "hi"), "mailboxIds":{}}),
        )
        .await;
    assert_eq!(extra["notCreated"]["line"]["type"], "invalidProperties");
    let response = f
        .refuse(
            f.alice,
            json!({"to":BOB, "lineId":Uuid::new_v4(), "text":"hi", "topic":"bad\r\nFrom:"}),
        )
        .await;
    assert_eq!(response["type"], "invalidProperties");
    f.send(f.alice, start(BOB, "line")).await;
    for account in [f.alice, f.bob] {
        let copy = f.copies(account)[0].0;
        let result = submission::set(
            &f.db,
            &f.store,
            &f.aliases,
            account,
            json!({"create":{"line":{"emailId":copy}}}),
        )
        .await
        .unwrap();
        assert_eq!(result["notCreated"]["line"]["type"], "forbiddenToSend");
        assert!(
            result["notCreated"]["line"]["description"]
                .as_str()
                .unwrap()
                .contains("Write a new email")
        );
    }
}

#[tokio::test]
async fn limits_apply_to_both_copies_and_chat_rate_is_separate() {
    let f = Fixture::new().await;
    let req = start(BOB, &"é".repeat(MAX_TEXT_BYTES / 2 + 1));
    assert_eq!(
        f.refuse(f.alice, req).await["description"],
        Refusal::TooLarge.to_string()
    );
    f.update_quota(f.alice, 1);
    assert_eq!(
        f.refuse(f.alice, start(BOB, "line")).await["type"],
        "overQuota"
    );
    assert!(f.copies(f.alice).is_empty());
    assert!(f.copies(f.bob).is_empty());
    f.update_quota(f.alice, 0);
    f.update_quota(f.bob, 1);
    let req = start(BOB, "line");
    let failed = f.send(f.alice, req.clone()).await;
    assert_eq!(failed["state"], "failed");
    assert!(f.copies(f.bob).is_empty());
    assert_eq!(
        f.refuse(f.alice, start(BOB, "next")).await["description"],
        Refusal::Blocked.to_string()
    );
    f.update_quota(f.bob, 0);
    assert_eq!(f.send(f.alice, req).await["state"], "delivered");
    assert_eq!(f.copies(f.alice).len(), 1);
    assert_eq!(f.copies(f.bob).len(), 1);

    f.db.conn
        .lock()
        .unwrap()
        .execute("UPDATE accounts SET send_rate=1 WHERE id=?1", [f.alice])
        .unwrap();
    crate::submission_guard::admit(&f.db, f.alice, &[BOB.into()])
        .await
        .unwrap();
    let now = datetime::Utc::now().timestamp_millis();
    f.db.conn
        .lock()
        .unwrap()
        .execute("DELETE FROM mail_chat_rate", [])
        .unwrap();
    for _ in 0..59 {
        reserve(&f.db.conn, f.alice, now).unwrap();
    }
    assert_eq!(
        f.send(f.alice, start(BOB, "60th")).await["state"],
        "delivered"
    );
    assert_eq!(
        f.refuse(f.alice, start(BOB, "61st")).await["type"],
        "tooManyRequests"
    );
    assert_eq!(
        f.send(f.bob, start(ALICE, "separate account")).await["state"],
        "delivered"
    );
}

#[tokio::test]
async fn configured_size_limit_and_sieve_discard_are_applied_at_the_right_entry_points() {
    let mut f = Fixture::new().await;
    Arc::get_mut(&mut f.store).unwrap().max_message_size = 16;
    assert_eq!(
        f.refuse(f.alice, start(BOB, "hello")).await["description"],
        Refusal::TooLarge.to_string()
    );
    assert!(f.copies(f.alice).is_empty());
    assert!(f.copies(f.bob).is_empty());
    Arc::get_mut(&mut f.store).unwrap().max_message_size = 64 * 1024;
    crate::sieve::store::put(&f.db, f.bob, "discard", "discard;", None)
        .await
        .unwrap();
    crate::sieve::store::activate(&f.db, f.bob, "discard")
        .await
        .unwrap();
    assert_eq!(
        f.send(f.alice, start(BOB, "hello")).await["state"],
        "delivered"
    );
    assert_eq!(f.copies(f.bob).len(), 1);
}

#[tokio::test]
async fn delivery_checks_the_peer_stores_owner() {
    let f = Fixture::new().await;
    let first = f.send(f.alice, start(BOB, "original")).await;
    f.store
        .mds()
        .with_set_tx(&account_id_to_setid(f.bob), |tx| {
            tx.tx()
                .execute(
                    "UPDATE mail_chats SET peer_key=?1",
                    [Uuid::new_v4().to_string()],
                )
                .map_err(|e| mds::Error::Other(e.to_string()))?;
            Ok(())
        })
        .unwrap();
    let second = f.send(f.alice, start(BOB, "wrong owner")).await;
    assert_eq!(second["chatId"], first["chatId"]);
    assert_eq!(second["state"], "failed");
    assert_eq!(f.copies(f.bob).len(), 1);
}

#[test]
fn old_accounts_get_unique_v4_keys_and_reopening_preserves_them() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE accounts (id INTEGER PRIMARY KEY AUTOINCREMENT, email TEXT UNIQUE);
         INSERT INTO accounts(email) VALUES ('old@example.com'), ('older@example.com');",
    )
    .unwrap();
    crate::db::account::migrate_chat_keys(&mut db).unwrap();
    db.execute("INSERT INTO accounts(email) VALUES ('new@example.com')", [])
        .unwrap();
    let keys = |db: &Connection| {
        db.prepare("SELECT chat_key FROM accounts ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let original = keys(&db);
    assert_eq!(original.len(), 3);
    assert_eq!(
        original
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        3
    );
    assert!(
        original
            .iter()
            .all(|key| key.parse::<Uuid>().unwrap().get_version_num() == 4)
    );
    crate::db::account::migrate_chat_keys(&mut db).unwrap();
    assert_eq!(keys(&db), original);

    // Only a deleted row counts as removed.
    db.execute("DELETE FROM accounts WHERE id=2", []).unwrap();
    let removed: Vec<String> = db
        .prepare("SELECT chat_key FROM removed_chat_keys")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(removed, original[1..2]);
}

std::thread_local! {
    static REMOVE_PEER_AFTER_FILING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn after_peer_filed(conn: &Mutex<Connection>, peer: i32) {
    if REMOVE_PEER_AFTER_FILING.replace(false) {
        remove_account(conn, peer);
    }
}

fn remove_account(conn: &Mutex<Connection>, account: i32) {
    conn.lock()
        .unwrap()
        .execute("DELETE FROM accounts WHERE id=?1", [account])
        .unwrap();
}

#[tokio::test]
async fn peer_removed_after_lookup_is_not_filed_even_if_recreated() {
    for recreate in [false, true] {
        let f = Fixture::new().await;
        let sender = f.account(f.alice);
        let peer = f.account(f.bob);
        let (mut line, chat, message) = f.waiting();
        remove_account(&f.db.conn, peer.account);
        let replacement = recreate.then(|| create_account(&f.db, BOB));

        deliver(
            &f.db.conn, &f.store, &sender, &peer, chat, &mut line, message, None,
        )
        .unwrap();
        assert_eq!(line.state, LineState::Failed);
        assert!(
            !f.store
                .mds()
                .list_sets()
                .unwrap()
                .contains(&account_id_to_setid(peer.account))
        );
        if let Some(replacement) = replacement {
            assert_ne!(replacement, peer.account);
            assert!(f.copies(replacement).is_empty());
        }
    }
}

#[tokio::test]
async fn peer_removed_after_filing_leaves_sender_failed() {
    let f = Fixture::new().await;
    let sender = f.account(f.alice);
    let peer = f.account(f.bob);
    let (mut line, chat, message) = f.waiting();
    REMOVE_PEER_AFTER_FILING.set(true);
    deliver(
        &f.db.conn, &f.store, &sender, &peer, chat, &mut line, message, None,
    )
    .unwrap();

    assert!(!REMOVE_PEER_AFTER_FILING.get());
    assert_eq!(f.copies(peer.account).len(), 1);
    assert_eq!(line.state, LineState::Failed);
    let stored_chat = f.store.chat(f.alice, &line.chat_id).unwrap().unwrap();
    let stored = f
        .store
        .chat_retry(f.alice, &stored_chat, &line.line_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.line.state, LineState::Failed);
}

#[tokio::test]
async fn pending_retries_consume_rate_slots_and_delivered_replays_do_not() {
    let f = Fixture::new().await;
    let (line, chat, _) = f.waiting();
    f.update_quota(f.bob, 1);
    let now = datetime::Utc::now().timestamp_millis();
    for _ in 0..58 {
        reserve(&f.db.conn, f.alice, now).unwrap();
    }

    let mut wrong = retry(&line);
    wrong["text"] = json!("different");
    assert_eq!(
        f.refuse(f.alice, wrong).await["description"],
        Refusal::DifferentText.to_string()
    );
    assert_eq!(f.send(f.alice, retry(&line)).await["state"], "failed");
    f.update_quota(f.bob, 0);
    assert_eq!(
        f.refuse(f.alice, retry(&line)).await["type"],
        "tooManyRequests"
    );
    let stored = f
        .store
        .chat_retry(f.alice, &chat, &line.line_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.line.state, LineState::Failed);
    assert!(f.copies(f.bob).is_empty());

    f.db.conn.lock().unwrap().execute(
        "UPDATE mail_chat_rate SET reserved_at=0 WHERE rowid=(SELECT MIN(rowid) FROM mail_chat_rate)",
        [],
    ).unwrap();
    let delivered = f.send(f.alice, retry(&line)).await;
    assert_eq!(delivered["state"], "delivered");
    assert_eq!(f.send(f.alice, retry(&line)).await, delivered);
    assert_eq!(
        f.refuse(f.alice, start(BOB, "next")).await["type"],
        "tooManyRequests"
    );
    assert_eq!(f.copies(f.bob).len(), 1);
}

#[tokio::test]
async fn chat_topic_limit_counts_unicode_scalars() {
    let f = Fixture::new().await;
    let boundary = "e\u{0301}".repeat(100);
    let mut request = start(BOB, "hi");
    request["topic"] = json!(format!("{boundary}x"));
    assert_eq!(
        f.refuse(f.alice, request.clone()).await,
        json!({"type":"invalidProperties","description":"A chat topic can have up to 200 characters."})
    );
    assert!(f.store.mds().list_sets().unwrap().is_empty());
    request["topic"] = json!(boundary);
    assert_eq!(f.send(f.alice, request).await["state"], "delivered");
}

#[tokio::test]
async fn empty_chat_text_is_refused_but_whitespace_is_kept() {
    let f = Fixture::new().await;
    let expected =
        json!({"type":"invalidProperties","description":"A chat line must contain text."});
    assert_eq!(f.refuse(f.alice, start(BOB, "")).await, expected);
    assert!(f.store.mds().list_sets().unwrap().is_empty());

    let request = start(BOB, " \t ");
    let line = f.send(f.alice, request.clone()).await;
    assert_eq!(f.send(f.alice, request).await, line);
    let empty_retry = json!({"id":line["chatId"], "lineId":line["lineId"], "text":""});
    assert_eq!(f.refuse(f.alice, empty_retry).await, expected);
    assert_eq!(f.copies(f.alice).len(), 1);
}

#[tokio::test]
async fn failing_rate_refund_preserves_the_filing_error() {
    let f = Fixture::new().await;
    let first = f.send(f.alice, start(BOB, "first")).await;
    let chat = f
        .store
        .chat(f.alice, first["chatId"].as_str().unwrap())
        .unwrap()
        .unwrap();
    f.store
        .mds()
        .with_set_tx(&account_id_to_setid(f.alice), |tx| {
            tx.tx()
                .execute_batch(
                    "CREATE TRIGGER fail_filing BEFORE INSERT ON mail_chat_lines
             BEGIN SELECT RAISE(ABORT, 'sender filing failed'); END;",
                )
                .map_err(|err| mds::Error::Other(err.to_string()))
        })
        .unwrap();
    f.db.conn
        .lock()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fail_refund BEFORE DELETE ON mail_chat_rate
         BEGIN SELECT RAISE(ABORT, 'rate refund failed'); END;",
        )
        .unwrap();

    let error = store_sender(
        &f.db.conn,
        &f.store,
        &f.account(f.alice),
        &f.account(f.bob),
        &chat,
        &Uuid::new_v4().to_string(),
        "second",
        &[],
    )
    .err()
    .expect("filing should fail");
    assert!(
        matches!(
            error.downcast_ref::<mds::Error>(),
            Some(mds::Error::Other(message)) if message == "sender filing failed"
        ),
        "{error}"
    );
    assert_eq!(f.copies(f.alice).len(), 1);
}

#[tokio::test]
async fn chat_send_recovers_a_poisoned_lane() {
    let f = Fixture::new().await;
    let account = (SEND_LANES.len() - 1) as i32;
    f.db.conn
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO accounts(id,email,password) VALUES (?1,'lane@example.com','unused')",
            [account],
        )
        .unwrap();
    let lane = &SEND_LANES[account as usize];
    let panic = std::panic::catch_unwind(|| {
        let _guard = lane.lock().unwrap();
        panic!("interrupt chat lane");
    });
    assert!(panic.is_err());
    assert!(lane.is_poisoned());
    assert_eq!(
        f.send(account, start(BOB, "hello")).await["state"],
        "delivered"
    );
    lane.clear_poison();
}

#[tokio::test]
async fn chat_group_refuses_uppercase_letters() {
    let f = Fixture::new().await;
    let error = f.set_group("example.com", "Shared-3").await.unwrap_err();
    assert!(error.to_string().contains("lowercase"), "{error}");
    f.set_group("example.com", "shared-3").await.unwrap();
    assert_eq!(
        f.send(f.alice, start(BOB, "hello")).await["state"],
        "delivered"
    );
}
