// SPDX-License-Identifier: MIT OR Apache-2.0

use super::release::{Outcome, finish_filing, release_due};
use super::*;
use crate::jmap::AppState;
use crate::mailstore::{ListOpts, MailboxRole};
use crate::runtime::{BuiltMaild, RuntimeOpts, build_runtime};
use std::time::Duration;

mod keywords;
mod send_once;

const MESSAGE: &[u8] = b"From: alice@example.com\r\nTo: bob@example.com\r\nBcc: hidden@example.net\r\nResent-Bcc: hidden@example.net\r\nSubject: original\r\nMessage-ID: <held@example.com>\r\n\r\nOriginal body.\r\n";

fn config(dir: &tempfile::TempDir) -> crate::config::Config {
    let path = |name| dir.path().join(name).to_str().unwrap().to_owned();
    crate::config::Config {
        database_path: path("db"),
        blob_dir: path("blobs"),
        mds_dir: path("mds"),
        spam_db_dir: Some(path("spam")),
        rule_stats_dir: Some(path("rules")),
        smtp_inbound: None,
        remote_delivery: false,
        ..Default::default()
    }
}

async fn runtime(config: &crate::config::Config, deliver: bool) -> BuiltMaild {
    build_runtime(
        config,
        RuntimeOpts {
            enable_bus: false,
            disable_outbound_delivery: !deliver,
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

fn accounts(state: &AppState) {
    state.db.conn.lock().unwrap().execute_batch(
        "INSERT INTO accounts(id,email,password) VALUES(1,'alice@example.com','x'),(2,'bob@example.com','x')",
    ).unwrap();
    for id in [1, 2] {
        state.mailstore.ensure_account_set(id).unwrap();
        crate::props::accounts::seed_default_mailboxes_idempotent(&state.mailstore, id).unwrap();
    }
}

pub(in crate::jmap) async fn fixture() -> (tempfile::TempDir, BuiltMaild) {
    let dir = tempfile::tempdir().unwrap();
    let built = runtime(&config(&dir), false).await;
    accounts(&built.app_state);
    (dir, built)
}

pub(in crate::jmap) fn draft(state: &AppState) -> ItemId {
    draft_of(state, MESSAGE)
}

fn draft_of(state: &AppState, data: &[u8]) -> ItemId {
    let store = &state.mailstore;
    let drafts = store
        .mailbox_by_role(1, MailboxRole::Drafts)
        .unwrap()
        .unwrap();
    let message = mail_parser::MessageParser::default().parse(data).unwrap();
    store
        .create_email(
            1,
            drafts,
            store.put_blob(data).unwrap(),
            crate::jmap::email::build_envelope(&message),
            &[],
            mds::Flags(0),
            mds::Tags::new(),
            Utc::now().timestamp_millis(),
        )
        .unwrap()
        .0
}

pub(super) fn request(source: ItemId, delay: &str, to: &[&str]) -> Value {
    let recipients: Vec<_> = to.iter().map(|addr| json!({"email":addr})).collect();
    json!({"create":{"a":{"emailId":source.0.to_string(),"identityId":"1","envelope":{
        "mailFrom":{"email":"alice@example.com","parameters":{"HOLDFOR":delay}},
        "rcptTo":recipients}}}})
}

async fn apply(state: &AppState, args: Value) -> Value {
    set(
        &state.db,
        &state.mailstore,
        &state.aliases_runtime,
        1,
        args,
        HashMap::new(),
    )
    .await
    .unwrap()
}

pub(super) async fn hold(state: &AppState, args: Value) -> (String, i64) {
    let res = apply(state, args).await;
    let created = &res["created"]["a"];
    let id = created["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{res}"))
        .to_owned();
    (id, instant(created["sendAt"].as_str().unwrap()).unwrap())
}

fn count(state: &AppState, sql: &str) -> i64 {
    state
        .db
        .conn
        .lock()
        .unwrap()
        .query_row(sql, [], |r| r.get(0))
        .unwrap()
}

fn execute(state: &AppState, sql: &str) {
    state.db.conn.lock().unwrap().execute_batch(sql).unwrap();
}

#[tokio::test]
async fn cancel_rejects_intervening_write() {
    use crate::jmap::state_write::{Point, call_with_write};

    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let new_hold = || request(draft(state), "600", &["bob@example.com"]);
    let (id, _) = hold(state, new_hold()).await;
    let old = changelog::current_state(&state.db.conn, 1, KIND)
        .await
        .unwrap();
    let mut other = String::new();
    let mut latest = String::new();
    let result = call_with_write(
        state,
        "EmailSubmission/set",
        json!({"ifInState":old,"update":{&id:{"undoStatus":"canceled"}}}),
        Point::BeforeWrite,
        async {
            other = hold(state, new_hold()).await.0;
            latest = changelog::current_state(&state.db.conn, 1, KIND)
                .await
                .unwrap();
        },
    )
    .await;
    assert_ne!(old, latest);
    let error = result.unwrap_err();
    let typed = error
        .downcast_ref::<crate::jmap::types::JmapMethodError>()
        .unwrap();
    assert_eq!(typed.error_type, "stateMismatch");
    let conn = state.db.conn.lock().unwrap();
    assert_eq!(
        changelog::current_state_conn(&conn, 1, KIND).unwrap(),
        latest
    );
    for key in [id, other] {
        assert_eq!(
            cancel_status(&conn, 1, &key).unwrap().as_deref(),
            Some("pending")
        );
    }
}

#[tokio::test]
async fn cancel_with_matching_state() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let (id, _) = hold(state, request(draft(state), "600", &["bob@example.com"])).await;
    let old = changelog::current_state(&state.db.conn, 1, KIND)
        .await
        .unwrap();
    let (reply, extra) = crate::jmap::mutation::call(
        state,
        1,
        "EmailSubmission/set",
        json!({"ifInState":old,"update":{&id:{"undoStatus":"canceled"}}}),
        &mut HashMap::new(),
    )
    .await
    .unwrap();
    assert!(extra.is_none());
    assert_eq!(reply["oldState"], old);
    assert_ne!(reply["newState"], old);
    assert_eq!(reply["updated"], json!({&id:{"undoStatus":"canceled"}}));
    let conn = state.db.conn.lock().unwrap();
    assert_eq!(
        reply["newState"],
        changelog::current_state_conn(&conn, 1, KIND).unwrap()
    );
    assert_eq!(
        cancel_status(&conn, 1, &id).unwrap().as_deref(),
        Some("canceled")
    );
}

fn items(state: &AppState, account: i32, role: MailboxRole) -> Vec<ItemId> {
    let mailbox = state
        .mailstore
        .mailbox_by_role(account, role)
        .unwrap()
        .unwrap();
    state
        .mailstore
        .list_emails_in_mailbox(account, mailbox, ListOpts::default())
        .unwrap()
        .into_iter()
        .map(|record| record.id)
        .collect()
}

#[tokio::test]
async fn held_mail_has_no_recipient_effects_and_strips_blind_headers_on_release() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let email = draft(state);
    let (stopped, first) = hold(
        state,
        request(email, "300", &["bob@example.com", "hidden@example.net"]),
    )
    .await;
    let cancel = apply(
        state,
        json!({"update":{&stopped:{"undoStatus":"canceled"}}}),
    )
    .await;
    assert_eq!(cancel["updated"][&stopped]["undoStatus"], "canceled");
    assert_eq!(
        release_due(state, move || first).await.unwrap(),
        Outcome::Skipped
    );
    let (_, due) = hold(
        state,
        request(email, "600", &["bob@example.com", "hidden@example.net"]),
    )
    .await;
    assert_eq!(
        release_due(state, move || due - 1).await.unwrap(),
        Outcome::Skipped
    );
    assert!(items(state, 2, MailboxRole::Inbox).is_empty());
    assert_eq!(count(state, "SELECT count(*) FROM smtp_delivery"), 0);
    assert_eq!(count(state, "SELECT count(*) FROM smtp_queue"), 0);
    assert_eq!(
        release_due(state, move || due).await.unwrap(),
        Outcome::Released
    );
    assert_eq!(count(state, "SELECT count(*) FROM smtp_queue"), 2);
    for entry in queue::list(&state.db.conn, 10).await.unwrap() {
        let bytes = queue::scheduled_payload(&state.db, entry.id, state.mailstore.authserv_id())
            .await
            .unwrap()
            .unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        assert!(text.contains("Original body."));
        assert!(!text.contains("Bcc:"));
        assert!(!text.contains("hidden@example.net"));
    }
    let conn = state.db.conn.lock().unwrap();
    assert_eq!(
        conn.query_row(
            "SELECT count(*) FROM smtp_delivery WHERE recipient='hidden@example.net'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
}

#[tokio::test]
async fn a_chat_line_and_a_crowd_of_authors_are_not_scheduled() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let sent = crate::jmap::email::set(
        &state.db,
        &state.mailstore,
        &state.domains_runtime,
        1,
        json!({"create":{"line":{(crate::jmap::chat::PROPERTY):{
            "to":"bob@example.com","topic":"","text":"hello","lineId":Uuid::new_v4()
        }}}}),
        &state.classifier,
    )
    .await
    .unwrap();
    assert!(sent["created"]["line"].is_object(), "{sent}");
    let line = state
        .mailstore
        .email_changes(1, 0)
        .unwrap()
        .created
        .into_iter()
        .find(|item| state.mailstore.is_chat_item(1, *item).unwrap())
        .unwrap();
    let refused = apply(state, request(line, "300", &["bob@example.com"])).await;
    let error = &refused["notCreated"]["a"];
    assert_eq!(error["type"], "forbiddenToSend", "{refused}");
    assert!(error["description"].as_str().unwrap().contains("chat line"));

    let authors = |count: usize| {
        let list: Vec<_> = (0..count).map(|n| format!("a{n}@example.com")).collect();
        format!("From: {}\r\nSubject: x\r\n\r\nbody\r\n", list.join(", "))
    };
    for (count, description) in [
        (
            MAX_AUTHORS,
            "From header is no longer authorised for this account",
        ),
        (MAX_AUTHORS + 1, "Message has too many From addresses"),
    ] {
        let error = authorize(
            &state.aliases_runtime,
            "alice@example.com",
            authors(count).as_bytes(),
            "alice@example.com",
        )
        .await
        .unwrap_err();
        let rejected = error.downcast_ref::<Rejected>().unwrap();
        assert_eq!(rejected.0["description"], description);
    }
    assert_eq!(
        count(state, "SELECT count(*) FROM scheduled_submissions"),
        0
    );
}

#[tokio::test]
async fn failed_release_rolls_back_and_stop_races_for_one_result() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let (id, due) = hold(
        state,
        request(
            draft(state),
            "300",
            &["bob@example.com", "other@example.net"],
        ),
    )
    .await;
    execute(
        state,
        "CREATE TRIGGER fail_receipt BEFORE INSERT ON smtp_delivery
        WHEN NEW.target='' BEGIN SELECT RAISE(ABORT,'test interruption'); END",
    );
    assert!(release_due(state, move || due).await.is_err());
    assert_eq!(count(state, "SELECT count(*) FROM smtp_queue"), 0);
    assert_eq!(count(state, "SELECT count(*) FROM submission_rate"), 0);
    assert_eq!(
        count(
            state,
            "SELECT count(*) FROM email_submissions WHERE undo_status='pending'"
        ),
        1
    );
    execute(state, "DROP TRIGGER fail_receipt");
    let (released, canceled) = tokio::join!(
        release_due(state, move || due),
        apply(state, json!({"update":{&id:{"undoStatus":"canceled"}}})),
    );
    if released.unwrap() == Outcome::Released {
        assert_eq!(canceled["notUpdated"][&id]["type"], "cannotUnsend");
        assert_eq!(canceled["notUpdated"][&id]["undoStatus"], "final");
        assert_eq!(count(state, "SELECT count(*) FROM smtp_queue"), 2);
    } else {
        assert_eq!(canceled["updated"][&id]["undoStatus"], "canceled");
        assert_eq!(count(state, "SELECT count(*) FROM smtp_queue"), 0);
    }
    assert_eq!(
        release_due(state, move || due).await.unwrap(),
        Outcome::Skipped
    );
    let (_, due) = hold(state, request(draft(state), "600", &["bob@example.com"])).await;
    assert_eq!(
        release_due(state, move || due).await.unwrap(),
        Outcome::Released
    );
    let exact_id: String = state.db.conn.lock().unwrap().query_row(
        "SELECT id FROM scheduled_submissions WHERE due_ms=(SELECT MAX(due_ms) FROM scheduled_submissions)",
        [], |r|r.get(0),
    ).unwrap();
    let canceled = apply(
        state,
        json!({"update":{&exact_id:{"undoStatus":"canceled"}}}),
    )
    .await;
    assert_eq!(canceled["notUpdated"][&exact_id]["type"], "cannotUnsend");
}

#[tokio::test]
async fn empty_envelope_sender_excludes_verified_from_for_authorised_local_account() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let bob = crate::db::account::get_by_id(&state.db.conn, 2)
        .await
        .unwrap()
        .unwrap();
    let alice = crate::smtp::inbound::LocalSubmitter {
        email: "alice@example.com",
        aliases: &state.aliases_runtime,
    };
    for from in [alice.email, ""] {
        queue::deliver_local_bytes(
            &state.db,
            &state.mailstore,
            &bob,
            MESSAGE,
            from,
            &bob.email,
            None,
            Some(alice),
        )
        .await
        .unwrap();
        let copies = items(state, 2, MailboxRole::Inbox);
        assert_eq!(copies.len(), 1);
        let record = state.mailstore.get_email(2, copies[0]).unwrap();
        if from.is_empty() {
            assert_eq!(record.verified_from, None);
        } else {
            assert_eq!(record.verified_from.unwrap().address, alice.email);
        }
        state.mailstore.delete_email(2, copies[0]).unwrap();
    }
}

#[tokio::test]
async fn local_retry_after_filing_is_idempotent_even_after_recipient_deletes_copy() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let person = crate::db::account::get_by_id(&state.db.conn, 2)
        .await
        .unwrap()
        .unwrap();
    let key = Some(crate::sieve::delivery::ScheduledAttempt::new(1));
    let deliver = || {
        queue::deliver_local_bytes(
            &state.db,
            &state.mailstore,
            &person,
            MESSAGE,
            "alice@example.com",
            "bob@example.com",
            key,
            None,
        )
    };
    deliver().await.unwrap();
    deliver().await.unwrap();
    let copies = items(state, 2, MailboxRole::Inbox);
    assert_eq!(copies.len(), 1);
    state.mailstore.delete_email(2, copies[0]).unwrap();
    deliver().await.unwrap();
    assert!(items(state, 2, MailboxRole::Inbox).is_empty());
}

#[tokio::test]
async fn local_retry_tracks_mailboxes_after_sieve_filing_order_changes() {
    use crate::sieve::store::{activate, put};

    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let person = crate::db::account::get_by_id(&state.db.conn, 2)
        .await
        .unwrap()
        .unwrap();
    let key = Some(crate::sieve::delivery::ScheduledAttempt::new(1));
    let deliver = || {
        queue::deliver_local_bytes(
            &state.db,
            &state.mailstore,
            &person,
            MESSAGE,
            "alice@example.com",
            "bob@example.com",
            key,
            None,
        )
    };
    put(
        &state.db,
        2,
        "filing",
        r#"require "fileinto"; fileinto "Sent";"#,
        None,
    )
    .await
    .unwrap();
    activate(&state.db, 2, "filing").await.unwrap();
    deliver().await.unwrap();
    let sent = items(state, 2, MailboxRole::Sent);
    assert_eq!(sent.len(), 1);
    put(
        &state.db,
        2,
        "filing",
        r#"require "fileinto"; fileinto "INBOX"; fileinto "Sent";"#,
        None,
    )
    .await
    .unwrap();
    deliver().await.unwrap();
    assert_eq!(items(state, 2, MailboxRole::Inbox).len(), 1);
    assert_eq!(items(state, 2, MailboxRole::Sent), sent);
}

#[tokio::test]
async fn reopened_holds_catch_up_at_24_hours_and_expire_after_it() {
    let (dir, built) = fixture().await;
    let state = &built.app_state;
    let email = draft(state);
    let (_, first) = hold(state, request(email, "300", &["bob@example.com"])).await;
    let (missed, second) = hold(state, request(email, "600", &["other@example.net"])).await;
    drop(built);
    let built = runtime(&config(&dir), false).await;
    let state = &built.app_state;
    assert_eq!(
        release_due(state, move || first + 86_400_000)
            .await
            .unwrap(),
        Outcome::Released
    );
    assert_eq!(
        release_due(state, move || first - 600_000).await.unwrap(),
        Outcome::Skipped
    );
    assert_eq!(
        release_due(state, move || second + 86_400_001)
            .await
            .unwrap(),
        Outcome::Missed
    );
    assert_eq!(
        release_due(state, move || second + 86_400_002)
            .await
            .unwrap(),
        Outcome::Skipped
    );
    let fetched = crate::jmap::submission::get(&state.db, 1, json!({"ids":[missed]}))
        .await
        .unwrap();
    assert_eq!(fetched["list"][0]["undoStatus"], "pending");
    assert!(
        fetched["list"][0]["holdReason"]
            .as_str()
            .unwrap()
            .contains("24 hours")
    );
    assert_eq!(count(state, "SELECT count(*) FROM smtp_queue"), 1);
    let status = operator_status(&state.db, None, 20).await.unwrap();
    assert_eq!(status["held"], 1);
    assert!(status["nextSendAt"].is_null());
}

#[tokio::test]
async fn release_returned_to_held_keeps_its_searchable_summary() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    execute(
        state,
        "CREATE TRIGGER scheduled_item_summary_release
        AFTER UPDATE OF phase ON scheduled_submissions WHEN NEW.phase <> 'held'
        BEGIN DELETE FROM scheduled_item_summary WHERE submission_id=NEW.id; END;",
    );
    state.db.migrate().await.unwrap();
    for (delay, expected) in [(86_400_001, Outcome::Missed), (0, Outcome::Locked)] {
        let source = draft(state);
        let (_, due) = hold(state, request(source, "300", &["bob@example.com"])).await;
        if delay == 0 {
            execute(
                state,
                "UPDATE accounts SET password='!'||password WHERE id=1",
            );
        }
        assert_eq!(
            release_due(state, move || due + delay).await.unwrap(),
            expected
        );
        let reply = crate::jmap::item::query(
            &state.db,
            &state.mailstore,
            1,
            json!({"sides":["ahead"],"show":["mail"],"text":"original body"}),
        )
        .await
        .unwrap();
        let row = reply["ahead"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == source.0.to_string())
            .unwrap();
        assert_eq!(row["title"], "original");
        assert_eq!(row["preview"], "Original body.");
    }
}

#[tokio::test]
async fn locked_account_refuses_an_authenticated_send_and_keeps_its_hold() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let args = request(draft(state), "300", &["bob@example.com"]);
    let (id, due) = hold(state, args.clone()).await;
    state
        .db
        .conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE accounts SET password=?1||password WHERE id=1",
            [crate::bus::accounts::LOCK_PREFIX],
        )
        .unwrap();

    let error = crate::jmap::submission::create_bus_submission(
        &state.db,
        &state.mailstore,
        &state.aliases_runtime,
        1,
        &args["create"]["a"],
    )
    .await
    .unwrap_err();
    assert!(matches!(error.downcast_ref(), Some(Refusal::Locked)));
    assert_eq!(
        release_due(state, move || due).await.unwrap(),
        Outcome::Locked
    );
    assert_eq!(count(state, "SELECT count(*) FROM smtp_queue"), 0);
    assert_eq!(count(state, "SELECT count(*) FROM smtp_ndr_intent"), 0);
    assert!(items(state, 2, MailboxRole::Inbox).is_empty());

    execute(
        state,
        "UPDATE accounts SET password=substr(password,2) WHERE id=1",
    );
    assert_eq!(
        release_due(state, move || due + 1).await.unwrap(),
        Outcome::Skipped
    );
    let fetched = crate::jmap::submission::get(&state.db, 1, json!({"ids":[id]}))
        .await
        .unwrap();
    assert_eq!(fetched["list"][0]["undoStatus"], "pending");
    assert!(
        fetched["list"][0]["holdReason"]
            .as_str()
            .unwrap()
            .contains("locked")
    );
    let moved = apply(
        state,
        json!({"create":args["create"],"update":{id:{"undoStatus":"canceled"}}}),
    )
    .await;
    assert_eq!(moved["created"]["a"]["undoStatus"], "pending");
}

fn allow_only_bob_as_contact(state: &AppState) {
    execute(
        state,
        r#"UPDATE accounts SET allowed_recipients='"contacts"' WHERE id=1;
        INSERT INTO addressbooks(id,account_id,name) VALUES('a',1,'Work');
        INSERT INTO contacts(id,account_id,addressbook_id,uid,data)
        VALUES('b',1,'a','b','{"emails":{"a":{"address":"bob@example.com"}}}');"#,
    );
}

#[tokio::test]
async fn missing_contacts_in_immediate_held_and_replacement_submissions() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let email = draft(state);
    allow_only_bob_as_contact(state);
    let mut args = request(
        email,
        "600",
        &["Zoe@example.net", "bob@example.com", "amy@example.org"],
    );
    let expected = json!({
        "type":"forbiddenToSend",
        "description":"recipientNotAllowed. Ask a person to add Zoe@example.net, amy@example.org in Contacts.",
        "missingContacts":["Zoe@example.net","amy@example.org"]
    });
    let mut immediate = args.clone();
    immediate["create"]["a"]["envelope"]["mailFrom"] = json!({"email":"alice@example.com"});
    let result = crate::jmap::submission::set(
        &state.db,
        &state.mailstore,
        &state.aliases_runtime,
        1,
        immediate,
    )
    .await
    .unwrap();
    assert_eq!(result["notCreated"]["a"], expected);
    assert_eq!(
        apply(state, args.clone()).await["notCreated"]["a"],
        expected
    );

    let (id, _) = hold(state, request(email, "300", &["bob@example.com"])).await;
    args["update"] = json!({&id:{"undoStatus":"canceled"}});
    let result = apply(state, args).await;
    assert_eq!(result["notCreated"]["a"], expected);
    assert_eq!(
        result["notUpdated"][&id],
        json!({
            "type":"forbiddenToSend",
            "description":"Replacement submission was refused",
            "missingContacts":expected["missingContacts"]
        })
    );
}

#[tokio::test]
async fn contacts_only_held_mail_checks_again_at_release() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let email = draft(state);
    allow_only_bob_as_contact(state);
    let bad = apply(
        state,
        request(email, "300", &["bob@example.com", "outside@example.net"]),
    )
    .await;
    assert_eq!(bad["notCreated"]["a"]["type"], "forbiddenToSend");
    let (_, first) = hold(state, request(email, "300", &["bob@example.com"])).await;
    let (id, second) = hold(state, request(email, "600", &["bob@example.com"])).await;
    execute(state, "ALTER TABLE contact_emails RENAME TO unavailable");
    assert!(release_due(state, move || first).await.is_err());
    assert_eq!(count(state, "SELECT count(*) FROM smtp_queue"), 0);
    execute(state, "ALTER TABLE unavailable RENAME TO contact_emails");
    assert_eq!(
        release_due(state, move || first).await.unwrap(),
        Outcome::Released
    );
    execute(state, "DELETE FROM contacts");
    assert_eq!(
        release_due(state, move || second).await.unwrap(),
        Outcome::Refused
    );
    let fetched = crate::jmap::submission::get(&state.db, 1, json!({"ids":[id]}))
        .await
        .unwrap();
    let reason = fetched["list"][0]["holdReason"].as_str().unwrap();
    assert!(reason.contains("bob@example.com") && reason.contains("Contacts"));
    assert_eq!(count(state, "SELECT count(*) FROM smtp_queue"), 1);
}

#[tokio::test]
async fn held_admission_reserves_rate_only_on_release_and_refusals_have_receipts() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let email = draft(state);
    execute(
        state,
        "UPDATE accounts SET send_rate=1,allowed_recipients='[\"bob@example.com\"]' WHERE id=1",
    );
    let bad = apply(state, request(email, "300", &["outside@example.net"])).await;
    assert_eq!(bad["notCreated"]["a"]["type"], "forbiddenToSend");
    assert!(bad["notCreated"]["a"].get("missingContacts").is_none());
    let (_, first) = hold(state, request(email, "300", &["bob@example.com"])).await;
    let (limited, second) = hold(state, request(email, "600", &["bob@example.com"])).await;
    assert_eq!(count(state, "SELECT count(*) FROM submission_rate"), 0);
    assert_eq!(
        release_due(state, move || first).await.unwrap(),
        Outcome::Released
    );
    assert_eq!(count(state, "SELECT count(*) FROM submission_rate"), 1);
    assert_eq!(
        release_due(state, move || second).await.unwrap(),
        Outcome::Refused
    );
    let fetched = crate::jmap::submission::get(&state.db, 1, json!({"ids":[limited]}))
        .await
        .unwrap();
    assert_eq!(
        fetched["list"][0]["deliveryStatus"]["bob@example.com"]["delivered"],
        "no"
    );
    assert!(
        fetched["list"][0]["holdReason"]
            .as_str()
            .unwrap()
            .contains("rate")
    );
    assert_eq!(
        count(
            state,
            "SELECT count(*) FROM smtp_ndr_intent WHERE from_addr='alice@example.com'"
        ),
        1
    );
    let rate = apply(state, request(email, "900", &["bob@example.com"])).await;
    assert_eq!(rate["notCreated"]["a"]["type"], "tooManyRequests");
    execute(state, "UPDATE accounts SET send_rate=NULL WHERE id=1");
    let (_, third) = hold(state, request(email, "900", &["bob@example.com"])).await;
    execute(
        state,
        "UPDATE accounts SET allowed_recipients='[]' WHERE id=1",
    );
    assert_eq!(
        release_due(state, move || third).await.unwrap(),
        Outcome::Refused
    );
    execute(
        state,
        "UPDATE accounts SET allowed_recipients=NULL WHERE id=1",
    );
    let (_, fourth) = hold(state, request(email, "1200", &["bob@example.com"])).await;
    execute(
        state,
        "UPDATE accounts SET email='changed@example.com' WHERE id=1",
    );
    assert_eq!(
        release_due(state, move || fourth).await.unwrap(),
        Outcome::Refused
    );
    assert_eq!(count(state, "SELECT count(*) FROM smtp_queue"), 1);
    execute(
        state,
        "UPDATE accounts SET email='alice@example.com' WHERE id=1",
    );
    let (_, fifth) = hold(state, request(email, "1500", &["bob@example.com"])).await;
    let mut smaller = (**state).clone();
    smaller.db.scheduled_max_size = 1;
    assert_eq!(
        apply(&smaller, request(email, "1800", &["bob@example.com"])).await["notCreated"]["a"]["type"],
        "tooLarge"
    );
    assert_eq!(
        release_due(&smaller, move || fifth).await.unwrap(),
        Outcome::Refused
    );
}

#[tokio::test]
async fn release_refusal_sends_one_notice_with_count_and_keeps_recipient_results() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let recipients = ["bob@example.com", "other@example.net", "third@example.net"];
    let (id, due) = hold(state, request(draft(state), "300", &recipients)).await;
    execute(state, "UPDATE accounts SET send_rate=0 WHERE id=1");
    assert_eq!(
        release_due(state, move || due).await.unwrap(),
        Outcome::Refused
    );
    assert_eq!(count(state, "SELECT count(*) FROM smtp_ndr_intent"), 1);
    queue::retry_ndrs(&state.db.conn, |intent| async move {
        let notice = crate::smtp::bounce::generate_ndr(
            "example.com",
            &intent.from,
            intent.recipients(),
            &intent.error,
        )?;
        let notice = std::str::from_utf8(&notice)?;
        assert!(notice.contains("Send rate exceeded at release (3 recipients)"));
        assert!(!notice.contains("other@example.net"));
        Ok(())
    })
    .await
    .unwrap();
    let fetched = crate::jmap::submission::get(&state.db, 1, json!({"ids":[id]}))
        .await
        .unwrap();
    for recipient in recipients {
        let status = &fetched["list"][0]["deliveryStatus"][recipient];
        assert_eq!(status["delivered"], "no");
        assert_eq!(
            status["smtpReply"],
            "550 5.7.1 Send rate exceeded at release"
        );
    }
}

#[tokio::test]
async fn held_limit_is_per_account_and_stopping_reopens_a_slot() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let email = draft(state);
    let (first, _) = hold(state, request(email, "300", &["bob@example.com"])).await;
    // Copy only fixtures to reach the cap. The last slot and the refusal
    // both go through the submission method.
    execute(state,"INSERT INTO email_submissions(id,account_id,email_id,envelope_from,undo_status)
        WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<198)
        SELECT 'fixture-'||i,1,'fake','alice@example.com','pending' FROM n;
        INSERT INTO scheduled_submissions(id,account_id,due_ms,snapshot,filing,parameters,thread_id)
        SELECT id,1,4102444800000,x'00','\"None\"','{}','' FROM email_submissions WHERE id LIKE 'fixture-%'");
    hold(state, request(email, "600", &["bob@example.com"])).await;
    let limit = apply(state, request(email, "900", &["bob@example.com"])).await;
    assert_eq!(
        limit["notCreated"]["a"],
        json!({"type":"overQuota","description":"An account may hold at most 200 emails"})
    );
    apply(state, json!({"update":{first:{"undoStatus":"canceled"}}})).await;
    hold(state, request(email, "900", &["bob@example.com"])).await;
    assert_eq!(
        count(
            state,
            "SELECT count(*) FROM scheduled_submissions WHERE phase='held'"
        ),
        200
    );
}

#[tokio::test]
async fn held_and_released_mail_share_a_byte_budget_until_the_last_queue_link_retires() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let args = request(
        draft(state),
        "300",
        &["bob@example.com", "other@example.net"],
    );
    let now = Utc::now().timestamp_millis();
    let limit = 2 * MESSAGE.len() as i64;
    execute(
        state,
        "INSERT INTO email_submissions(id,account_id,email_id,envelope_from,undo_status)
        VALUES('other-account-hold',2,'other-email','bob@example.com','pending')",
    );
    state.db.conn.lock().unwrap().execute(
        "INSERT INTO scheduled_submissions(id,account_id,due_ms,snapshot,filing,parameters,thread_id)
         VALUES('other-account-hold',2,4102444800000,zeroblob(?1),'\"None\"','{}','')",
        [limit],
    ).unwrap();
    let accept = || async {
        let prepared = prepare(
            &state.db,
            &state.mailstore,
            &state.aliases_runtime,
            1,
            &args["create"]["a"],
            Filing::Sent,
            None,
            now,
        )
        .await;
        commit_hold(&state.db, 1, None, prepared, limit).await
    };
    accept().await.unwrap().unwrap();
    accept().await.unwrap().unwrap();
    assert_eq!(set_error(accept().await.unwrap_err())["type"], "overQuota");
    assert_eq!(
        release_due(state, move || now + 300_000).await.unwrap(),
        Outcome::Released
    );
    assert_eq!(
        count(
            state,
            "SELECT count(*) FROM scheduled_submissions WHERE account_id=1 AND snapshot IS NOT NULL"
        ),
        1
    );
    assert_eq!(set_error(accept().await.unwrap_err())["type"], "overQuota");
    let entries = queue::list(&state.db.conn, 10).await.unwrap();
    assert_eq!(entries.len(), 2);
    queue::mark_delivered(&state.db.conn, entries[0].id)
        .await
        .unwrap();
    assert_eq!(set_error(accept().await.unwrap_err())["type"], "overQuota");
    assert_eq!(
        count(state, "SELECT count(*) FROM scheduled_queue_payloads"),
        1
    );
    queue::mark_delivered(&state.db.conn, entries[1].id)
        .await
        .unwrap();
    assert_eq!(
        count(state, "SELECT count(*) FROM scheduled_queue_payloads"),
        1
    );
    finish_filing(state).await.unwrap();
    assert_eq!(
        count(state, "SELECT count(*) FROM scheduled_queue_payloads"),
        0
    );
    assert_eq!(accept().await.unwrap().unwrap().0["undoStatus"], "pending");
}

#[tokio::test]
async fn hold_commits_the_prepared_bytes_after_the_draft_blob_is_collected() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let source = draft(state);
    let request = request(source, "300", &["bob@example.com"]);
    let prepared = prepare(
        &state.db,
        &state.mailstore,
        &state.aliases_runtime,
        1,
        &request["create"]["a"],
        Filing::Sent,
        None,
        Utc::now().timestamp_millis(),
    )
    .await
    .unwrap();
    let due = prepared.due;
    let hash = mds::blob::hash_bytes(MESSAGE);
    state.mailstore.delete_email(1, source).unwrap();
    assert!(
        state
            .mailstore
            .mds()
            .collect_unreferenced_blob(&hash)
            .unwrap()
    );
    assert!(state.mailstore.read_blob(hash).is_err());
    let result = commit_hold(&state.db, 1, None, Ok(prepared), MAX_SCHEDULED_BYTES)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.0["undoStatus"], "pending");
    assert_eq!(
        release_due(state, move || due).await.unwrap(),
        Outcome::Released
    );
}

#[tokio::test]
async fn stopping_an_already_stopped_hold_does_not_wake_the_timer() {
    let (_dir, built) = fixture().await;
    let mut state = (*built.app_state).clone();
    state.db.scheduled_wake = Default::default();
    let (id, _) = hold(&state, request(draft(&state), "300", &["bob@example.com"])).await;
    let wake = || tokio::time::timeout(Duration::ZERO, state.db.scheduled_wake.notified());
    wake().await.unwrap();
    let args = json!({"update":{&id:{"undoStatus":"canceled"}}});
    let first = apply(&state, args.clone()).await;
    assert_eq!(first["updated"][&id]["undoStatus"], "canceled");
    wake().await.unwrap();
    let second = apply(&state, args).await;
    assert_eq!(second["updated"][&id]["undoStatus"], "canceled");
    assert_eq!(second["newState"], first["newState"]);
    assert!(wake().await.is_err());
}

#[tokio::test]
async fn holding_and_stopping_keeps_only_the_newest_stops() {
    let (_dir, built) = fixture().await;
    let state = &*built.app_state;
    let source = draft(state);
    let mut ids = Vec::new();
    let mut last = Value::Null;
    for _ in 0..MAX_STOPPED + 2 {
        let (id, _) = hold(state, request(source, "300", &["bob@example.com"])).await;
        last = apply(state, json!({"update":{&id:{"undoStatus":"canceled"}}})).await;
        assert_eq!(last["updated"][&id]["undoStatus"], "canceled");
        ids.push(id);
    }
    let (kept, _) = hold(state, request(source, "300", &["bob@example.com"])).await;
    let got = super::super::get(&state.db, 1, json!({"ids":[ids[0],ids[1],ids[2],kept]}))
        .await
        .unwrap();
    assert_eq!(got["notFound"], json!([ids[0], ids[1]]));
    assert_eq!(got["list"].as_array().unwrap().len(), 2);
    for (sql, rows) in [
        ("SELECT count(*) FROM email_submissions", MAX_STOPPED + 1),
        (
            "SELECT count(*) FROM scheduled_submissions",
            MAX_STOPPED + 1,
        ),
        (
            "SELECT count(*) FROM scheduled_submission_history",
            2 * MAX_STOPPED + 1,
        ),
    ] {
        assert_eq!(count(state, sql), rows, "{sql}");
    }
    // The state of the last stop comes after the removal it caused.
    let conn = state.db.conn.lock().unwrap();
    let removed: i64 = conn
        .query_row(
            "SELECT MAX(id) FROM changelog WHERE object_id=?1",
            [&ids[1]],
            |row| row.get(0),
        )
        .unwrap();
    assert!(removed < last["newState"].as_str().unwrap().parse().unwrap());
}

#[test]
fn a_send_time_with_endless_decimals_is_refused() {
    let at = |decimals: usize| {
        let time = format!("2027-01-15T03:00:00.{}Z", "0".repeat(decimals));
        let obj = json!({"envelope":{"mailFrom":{"parameters":{"HOLDUNTIL":time}}}});
        due_time(&obj, instant("2027-01-15T02:00:00Z").unwrap())
    };
    assert!(at(9).is_some());
    assert!(at(100).is_none());
}

#[tokio::test]
async fn submission_get_limits_its_ids() {
    let (_dir, built) = fixture().await;
    let ids = vec![Uuid::nil().to_string(); crate::jmap::MAX_OBJECTS_PER_CALL + 1];
    let error = super::super::get(&built.app_state.db, 1, json!({"ids":ids}))
        .await
        .unwrap_err();
    let error = error
        .downcast_ref::<crate::jmap::types::JmapMethodError>()
        .unwrap();
    assert_eq!(error.error_type, "requestTooLarge");
}

#[tokio::test]
async fn scheduled_set_returns_the_write_state_without_a_second_state_query() {
    use rusqlite::ffi;
    use std::{
        ffi::{CStr, c_void},
        sync::atomic::{AtomicUsize, Ordering},
    };

    struct Trace<'a> {
        db: &'a Db,
        reads: Box<AtomicUsize>,
    }
    impl Drop for Trace<'_> {
        fn drop(&mut self) {
            let conn = self.db.conn.lock().unwrap();
            // SAFETY: unregister under the connection lock before freeing reads.
            unsafe { ffi::sqlite3_trace_v2(conn.handle(), 0, None, std::ptr::null_mut()) };
        }
    }
    unsafe extern "C" fn record(
        _: std::ffi::c_uint,
        context: *mut c_void,
        statement: *mut c_void,
        _: *mut c_void,
    ) -> std::ffi::c_int {
        // SAFETY: SQLite supplies a live statement and the guard owns context.
        let sql = unsafe { ffi::sqlite3_sql(statement.cast()) };
        if !sql.is_null()
            && unsafe { CStr::from_ptr(sql) }
                .to_bytes()
                .starts_with(b"SELECT COALESCE(MAX(id), 0) FROM changelog")
        {
            unsafe { &*context.cast::<AtomicUsize>() }.fetch_add(1, Ordering::Relaxed);
        }
        0
    }
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let mut args = request(draft(state), "300", &["bob@example.com"]);
    args["create"]["b"] = args["create"]["a"].clone();
    let mut trace = Trace {
        db: &state.db,
        reads: Box::new(AtomicUsize::new(0)),
    };
    {
        let conn = state.db.conn.lock().unwrap();
        // SAFETY: the guard owns the stable callback pointer until deregistration.
        let rc = unsafe {
            ffi::sqlite3_trace_v2(
                conn.handle(),
                ffi::SQLITE_TRACE_STMT,
                Some(record),
                std::ptr::from_mut(&mut *trace.reads).cast(),
            )
        };
        assert_eq!(rc, ffi::SQLITE_OK);
    }
    let response = apply(state, args).await;
    let reads = trace.reads.load(Ordering::Relaxed);
    drop(trace);
    assert_eq!(reads, 1, "only oldState may be read");
    assert_eq!(response["oldState"], "0");
    assert_eq!(response["created"].as_object().unwrap().len(), 2);
    assert_eq!(
        response["newState"],
        changelog::current_state(&state.db.conn, 1, KIND)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn submission_query_limits_ids_across_fields_and_filter_branches() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let max = crate::jmap::MAX_OBJECTS_PER_CALL;
    let args = |n| {
        json!({"filter":{"operator":"OR","conditions":[
            {"emailIds":vec!["email";200],"identityIds":vec!["identity";200]},
            {"threadIds":vec!["thread";n]}
        ]}})
    };
    assert_eq!(
        query(&state.db, 1, args(max - 400)).await.unwrap()["ids"],
        json!([])
    );
    let error = query(&state.db, 1, args(max - 399)).await.unwrap_err();
    assert_eq!(
        error
            .downcast_ref::<crate::jmap::types::JmapMethodError>()
            .unwrap()
            .error_type,
        "unsupportedFilter"
    );
}

#[tokio::test]
async fn filing_patch_is_bounded_and_cleared_on_terminal_paths() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let source = draft(state);
    let mut args = request(source, "300", &["bob@example.com"]);
    args["onSuccessUpdateEmail"] = json!({"#a":{"keywords/test":"x".repeat(64 * 1024)}});
    let refused = apply(state, args.clone()).await;
    assert_eq!(refused["notCreated"]["a"]["type"], "invalidProperties");
    assert!(
        refused["notCreated"]["a"]["description"]
            .as_str()
            .unwrap()
            .contains("64 KiB")
    );

    args["onSuccessUpdateEmail"] = json!({"#a":{"keywords/$seen":true}});
    let (stopped, _) = hold(state, args.clone()).await;
    apply(state, json!({"update":{stopped:{"undoStatus":"canceled"}}})).await;
    let (_, due) = hold(state, args.clone()).await;
    execute(state, "UPDATE accounts SET send_rate=0 WHERE id=1");
    assert_eq!(
        release_due(state, move || due).await.unwrap(),
        Outcome::Refused
    );
    execute(state, "UPDATE accounts SET send_rate=NULL WHERE id=1");
    let (_, due) = hold(state, args).await;
    assert_eq!(
        release_due(state, move || due).await.unwrap(),
        Outcome::Released
    );
    finish_filing(state).await.unwrap();
    assert_eq!(
        count(state, "SELECT count(*) FROM scheduled_submissions"),
        3
    );
    assert_eq!(
        count(
            state,
            "SELECT count(*) FROM scheduled_submissions WHERE filing<>''"
        ),
        0
    );
}

#[tokio::test]
async fn held_send_reuses_the_email_id_when_the_draft_has_two_mailboxes() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let source = draft(state);
    let inbox = state
        .mailstore
        .mailbox_by_role(1, MailboxRole::Inbox)
        .unwrap()
        .unwrap();
    state
        .mailstore
        .add_memberships(1, source, &[inbox])
        .unwrap();
    let (_, due) = hold(state, request(source, "300", &["bob@example.com"])).await;
    let ahead =
        crate::jmap::item::query(&state.db, &state.mailstore, 1, json!({"sides":["ahead"]}))
            .await
            .unwrap();
    assert_eq!(ahead["ahead"]["rows"][0]["id"], source.0.to_string());
    assert!(ahead["ahead"]["rows"][0]["held"].is_object());
    assert_eq!(
        release_due(state, move || due).await.unwrap(),
        Outcome::Released
    );
    finish_filing(state).await.unwrap();
    assert_eq!(items(state, 1, MailboxRole::Sent), vec![source]);
    assert!(items(state, 1, MailboxRole::Drafts).is_empty());
    assert_eq!(items(state, 1, MailboxRole::Inbox), vec![source]);
    let past = crate::jmap::item::query(&state.db, &state.mailstore, 1, json!({"sides":["past"]}))
        .await
        .unwrap();
    assert_eq!(past["past"]["rows"][0]["id"], source.0.to_string());
    assert!(past["past"]["rows"][0].get("held").is_none());
}

#[tokio::test]
async fn held_send_keeps_its_only_non_drafts_mailbox() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let source = draft(state);
    let (_, due) = hold(state, request(source, "300", &["bob@example.com"])).await;
    let inbox = state
        .mailstore
        .mailbox_by_role(1, MailboxRole::Inbox)
        .unwrap()
        .unwrap();
    state.mailstore.move_email(1, source, inbox).unwrap();
    assert_eq!(
        release_due(state, move || due).await.unwrap(),
        Outcome::Released
    );
    finish_filing(state).await.unwrap();
    assert_eq!(items(state, 1, MailboxRole::Inbox), vec![source]);
    assert_eq!(items(state, 1, MailboxRole::Sent), vec![source]);
}

#[tokio::test]
async fn held_snapshot_survives_draft_deletion_and_files_sent_after_release() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let source = draft(state);
    let (_, due) = hold(state, request(source, "300", &["bob@example.com"])).await;
    assert!(items(state, 1, MailboxRole::Sent).is_empty());
    state.mailstore.delete_email(1, source).unwrap();
    let hash = mds::blob::hash_bytes(MESSAGE);
    state
        .mailstore
        .mds()
        .collect_unreferenced_blob(&hash)
        .unwrap();
    assert_eq!(
        release_due(state, move || due).await.unwrap(),
        Outcome::Released
    );
    finish_filing(state).await.unwrap();
    finish_filing(state).await.unwrap();
    let sent = items(state, 1, MailboxRole::Sent);
    assert_eq!(sent.len(), 1);
    assert_ne!(sent[0], source);
    assert!(state.mailstore.get_email(1, source).is_err());
    let copy = state.mailstore.get_email(1, sent[0]).unwrap();
    assert_eq!(state.mailstore.read_blob(copy.blob_hash).unwrap(), MESSAGE);

    let source = draft(state);
    let drafts = state
        .mailstore
        .mailbox_by_role(1, MailboxRole::Drafts)
        .unwrap()
        .unwrap()
        .0
        .to_string();
    let sent_box = state
        .mailstore
        .mailbox_by_role(1, MailboxRole::Sent)
        .unwrap()
        .unwrap()
        .0
        .to_string();
    let mut args = request(source, "600", &["bob@example.com"]);
    args["onSuccessUpdateEmail"] = json!({"#a":{
        format!("mailboxIds/{drafts}"):null,format!("mailboxIds/{sent_box}"):true,"keywords/$seen":true,
    }});
    let (_, due) = hold(state, args).await;
    assert!(items(state, 1, MailboxRole::Drafts).contains(&source));
    assert_eq!(
        release_due(state, move || due).await.unwrap(),
        Outcome::Released
    );
    finish_filing(state).await.unwrap();
    assert!(items(state, 1, MailboxRole::Sent).contains(&source));
    assert!(!items(state, 1, MailboxRole::Drafts).contains(&source));

    let (_, due) = hold(state, request(draft(state), "900", &["bob@example.com"])).await;
    execute(state, "DELETE FROM accounts WHERE id=1");
    assert_eq!(
        release_due(state, move || due).await.unwrap(),
        Outcome::Skipped
    );
    assert_eq!(
        count(state, "SELECT count(*) FROM scheduled_submissions"),
        0
    );
    assert_eq!(
        count(
            state,
            "SELECT count(*) FROM scheduled_submission_history WHERE reason='account deleted'"
        ),
        1
    );
}

#[tokio::test]
async fn scheduler_wakes_for_earlier_hold_and_delivers_locally() {
    let dir = tempfile::tempdir().unwrap();
    let built = runtime(&config(&dir), true).await;
    let state = &built.app_state;
    accounts(state);
    let mut push = state.state_tx.subscribe(1).unwrap();
    let source = keywords::marked_draft(state);
    let (later, _) = hold(state, request(source, "30", &["bob@example.com"])).await;
    let (earlier, _) = hold(state, request(source, "1", &["bob@example.com"])).await;
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let event = push.recv().await.unwrap();
            if event.changed.contains_key(KIND) {
                break;
            }
        }
        loop {
            if items(state, 2, MailboxRole::Inbox).len() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let fetched = crate::jmap::submission::get(&state.db, 1, json!({"ids":[earlier,later]}))
        .await
        .unwrap();
    assert_eq!(fetched["list"][0]["undoStatus"], "final");
    assert_eq!(fetched["list"][1]["undoStatus"], "pending");
    let copy = items(state, 2, MailboxRole::Inbox)[0];
    let record = state.mailstore.get_email(2, copy).unwrap();
    assert_eq!(record.keywords, mds::Flags(0));
    assert!(record.tags.is_empty());
    let proof = record.verified_from.unwrap();
    assert_eq!(proof.address, "alice@example.com");
    assert_eq!(proof.how, crate::mailstore::VerificationMethod::Local);
}

#[tokio::test]
async fn operator_schedule_provides_counts_and_redacted_transition_history() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let source = draft(state);
    let (stopped, first) = hold(state, request(source, "300", &["bob@example.com"])).await;
    let (_, second) = hold(state, request(source, "600", &["bob@example.com"])).await;
    let (_, third) = hold(state, request(source, "900", &["bob@example.com"])).await;
    let status = operator_status(&state.db, None, 50).await.unwrap();
    assert_eq!(status["held"], 3);
    assert_eq!(status["nextSendAt"], utc_date(first));
    apply(state, json!({"update":{stopped:{"undoStatus":"canceled"}}})).await;
    assert_eq!(
        release_due(state, move || second).await.unwrap(),
        Outcome::Released
    );
    execute(
        state,
        "UPDATE accounts SET allowed_recipients='[]' WHERE id=1",
    );
    assert_eq!(
        release_due(state, move || third).await.unwrap(),
        Outcome::Refused
    );
    let status = operator_status(&state.db, None, 50).await.unwrap();
    assert_eq!(status["held"], 0);
    assert!(status["nextSendAt"].is_null());
    let rows = status["history"].as_array().unwrap();
    let actions: Vec<_> = rows
        .iter()
        .map(|row| row["action"].as_str().unwrap())
        .collect();
    assert_eq!(
        actions,
        ["refused", "released", "stopped", "held", "held", "held"]
    );
    assert!(
        rows.iter()
            .all(|row| row["at"].as_str().unwrap().ends_with('Z'))
    );
    let wire = status.to_string();
    assert!(!wire.contains('@'));
    assert!(!wire.contains("Original body"));
}
