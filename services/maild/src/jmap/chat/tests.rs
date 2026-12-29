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

    /// Stop immediately after the sender commit, as if the process crashed there.
    fn waiting(&self) -> (Line, Chat, EmailImport) {
        let sender = self.account(self.alice);
        let peer = self.account(self.bob);
        let chat = Chat {
            id: standing_id(&sender.key, &peer.key),
            peer_key: peer.key.clone(),
            topic: String::new(),
        };
        let (line, message) = store_sender(
            &self.db.conn,
            &self.store,
            &sender,
            &peer,
            &chat,
            &Uuid::new_v4().to_string(),
            "waiting",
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

fn item(value: &Value) -> ItemId {
    ItemId(value.as_str().unwrap().parse().unwrap())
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
        let events = [push.try_recv().unwrap(), push.try_recv().unwrap()];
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
        .file_chat_copy(f.bob, 0, &chat, &line.line_id, &message, false)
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
    let cross = "bob@other.example.com";
    create_account(&f.db, cross);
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
            &f.db.conn, &f.store, &sender, &peer, chat, &mut line, message,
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
        &f.db.conn, &f.store, &sender, &peer, chat, &mut line, message,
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
