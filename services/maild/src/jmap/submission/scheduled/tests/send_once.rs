// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::jmap::{mutation, submission};
use submission::key::PROPERTY;

fn immediate(source: ItemId) -> Value {
    json!({"create":{"a":{
        "emailId":source.0.to_string(),(PROPERTY):"once",
        "envelope":{"mailFrom":{"email":"alice@example.com"},
            "rcptTo":[{"email":"alice@example.com"},{"email":"bob@example.com"}]}
    }}})
}

async fn submit(state: &AppState, args: &Value) -> Value {
    submission::set(
        &state.db,
        &state.mailstore,
        &state.aliases_runtime,
        1,
        args.clone(),
    )
    .await
    .unwrap()
}

fn copies(state: &AppState) -> [usize; 2] {
    [1, 2].map(|account| items(state, account, MailboxRole::Inbox).len())
}

#[tokio::test]
async fn existing_submissions_gain_nullable_keys_on_startup() {
    let (dir, built) = fixture().await;
    let state = &built.app_state;
    execute(
        state,
        "DROP INDEX idx_submission_key;
         ALTER TABLE email_submissions DROP COLUMN submission_key;
         ALTER TABLE email_submissions DROP COLUMN payload_hash;
         INSERT INTO email_submissions(id,account_id,email_id,envelope_from)
         VALUES('old',1,'draft','alice@example.com')",
    );
    drop(built);
    let built = runtime(&config(&dir), false).await;
    let state = &built.app_state;
    let args = immediate(draft(state));
    let first = submit(state, &args).await;
    assert!(first["created"]["a"]["id"].is_string(), "{first}");
    assert_eq!(submit(state, &args).await["created"], first["created"]);
    assert_eq!(
        count(
            state,
            "SELECT count(*) FROM email_submissions WHERE submission_key IS NULL"
        ),
        1
    );
}

async fn recover(dir: &tempfile::TempDir, args: &Value, answer: &Value) {
    let built = runtime(&config(dir), true).await;
    let state = &built.app_state;
    assert_eq!(submit(state, args).await["created"]["a"], *answer);
    tokio::time::timeout(Duration::from_secs(10), async {
        while count(state, "SELECT count(*) FROM smtp_queue") > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(copies(state), [1, 1]);
    assert_eq!(count(state, "SELECT count(*) FROM email_submissions"), 1);
    assert_eq!(count(state, "SELECT count(*) FROM submission_rate"), 1);
    assert_eq!(
        count(
            state,
            "SELECT count(*) FROM smtp_delivery WHERE status='delivered'"
        ),
        2
    );
}

#[tokio::test]
async fn faults_before_and_during_commit_leave_nothing_and_the_key_is_free() {
    for (inject, reset) in [
        (
            "CREATE TEMP TABLE accounts(id INTEGER)",
            "DROP TABLE temp.accounts",
        ),
        (
            "CREATE TEMP TRIGGER fail_second BEFORE INSERT ON smtp_delivery
             WHEN NEW.target='bob@example.com' BEGIN SELECT RAISE(ABORT,'second receipt'); END",
            "DROP TRIGGER fail_second",
        ),
    ] {
        let (dir, built) = fixture().await;
        let state = &built.app_state;
        let args = immediate(draft(state));
        execute(state, inject);
        let failed = submit(state, &args).await;
        assert_eq!(failed["notCreated"]["a"]["type"], "serverFail", "{failed}");
        execute(state, reset);
        assert_eq!(copies(state), [0, 0]);
        for table in [
            "email_submissions",
            "smtp_queue",
            "smtp_delivery",
            "submission_rate",
        ] {
            assert_eq!(count(state, &format!("SELECT count(*) FROM {table}")), 0);
        }
        let retry = submit(state, &args).await;
        assert!(retry["created"]["a"]["id"].is_string(), "{retry}");
        assert_eq!(copies(state), [1, 1]);
        drop(built);
        recover(&dir, &args, &retry["created"]["a"]).await;
    }
}

#[tokio::test]
async fn replay_during_fanout_then_restart_with_one_mailbox_still_owed() {
    let (dir, built) = fixture().await;
    let state = &built.app_state;
    let args = immediate(draft(state));
    let signal = Arc::new(tokio::sync::Notify::new());
    let retry = {
        let first = submission::AFTER_FIRST.scope(signal.clone(), submit(state, &args));
        tokio::pin!(first);
        tokio::select! {
            result = &mut first => panic!("expected interruption, got {result}"),
            _ = signal.notified() => {}
        }
        assert_eq!(copies(state), [1, 0]);
        assert_eq!(count(state, "SELECT count(*) FROM smtp_delivery"), 2);
        assert_eq!(count(state, "SELECT count(*) FROM smtp_queue"), 1);
        let retry = submit(state, &args).await;
        assert!(retry["created"]["a"]["id"].is_string(), "{retry}");
        assert_eq!(copies(state), [1, 0]);
        retry
        // Drop the unfinished request here, before the second delivery.
    };
    drop(built);
    recover(&dir, &args, &retry["created"]["a"]).await;
}

#[tokio::test]
async fn lost_receipts_after_filing_do_not_reverse_acceptance_or_duplicate_mail() {
    let (dir, built) = fixture().await;
    let state = &built.app_state;
    let source = draft(state);
    let args = immediate(source);
    execute(
        state,
        "CREATE TEMP TRIGGER fail_receipt BEFORE UPDATE OF status ON smtp_delivery
        BEGIN SELECT RAISE(ABORT,'lost receipt'); END",
    );
    let first = submit(state, &args).await;
    assert!(first["created"]["a"]["id"].is_string(), "{first}");
    assert_eq!(copies(state), [1, 1]);
    assert_eq!(count(state, "SELECT count(*) FROM smtp_queue"), 2);
    state.mailstore.delete_email(1, source).unwrap();
    assert_eq!(submit(state, &args).await["created"], first["created"]);
    assert_eq!(copies(state), [1, 1]);
    drop(built);
    recover(&dir, &args, &first["created"]["a"]).await;
}

#[tokio::test]
async fn simultaneous_creates_use_one_rate_slot_and_replay_before_admission() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let args = immediate(draft(state));
    execute(
        state,
        "UPDATE accounts SET allowed_recipients='[]',send_rate=1 WHERE id=1",
    );
    let refused = submit(state, &args).await;
    assert_eq!(refused["notCreated"]["a"]["type"], "forbiddenToSend");
    assert_eq!(copies(state), [0, 0]);
    execute(
        state,
        "UPDATE accounts SET allowed_recipients=NULL WHERE id=1",
    );
    let (first, second) = tokio::join!(submit(state, &args), submit(state, &args));
    let answer = &first["created"]["a"];
    assert!(answer["id"].is_string(), "{first}");
    assert_eq!(answer, &second["created"]["a"]);
    assert_eq!(copies(state), [1, 1]);
    assert_eq!(count(state, "SELECT count(*) FROM submission_rate"), 1);
    let get = submission::get(&state.db, 1, json!({"properties":[PROPERTY]}))
        .await
        .unwrap();
    assert_eq!(get["list"][0][PROPERTY], "once");
    assert_eq!(get["list"][0]["sendAt"], answer["sendAt"]);
    let all = submission::get(&state.db, 1, json!({})).await.unwrap();
    assert!(all["list"][0].get(PROPERTY).is_none());
    let mut changed = args.clone();
    changed["create"]["a"][PROPERTY] = "other".into();
    assert_eq!(
        submit(state, &changed).await["notCreated"]["a"]["type"],
        "tooManyRequests"
    );
    for (path, value) in [
        ("/create/a/emailId", json!(Uuid::new_v4())),
        (
            "/create/a/envelope/rcptTo/0/email",
            json!("other@example.net"),
        ),
        (
            "/create/a/envelope/mailFrom",
            json!({"email":"alice@example.com","parameters":{"HOLDFOR":"60"}}),
        ),
    ] {
        let mut changed = args.clone();
        *changed.pointer_mut(path).unwrap() = value;
        invalid_key(&submit(state, &changed).await);
    }
    assert_eq!(copies(state), [1, 1]);
}

fn invalid_key(result: &Value) {
    let error = &result["notCreated"]["a"];
    assert_eq!(error["type"], "invalidProperties", "{result}");
    assert_eq!(error["properties"], json!([PROPERTY]));
}

#[tokio::test]
async fn concurrent_replacements_share_one_new_hold() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let source = draft(state);
    let (id, _) = hold(state, request(source, "600", &["bob@example.com"])).await;
    let mut args = request(source, "900", &["bob@example.com"]);
    args["create"]["a"][PROPERTY] = "replace".into();
    args["update"] = json!({id:{"undoStatus":"canceled"}});
    let (first, second) = tokio::join!(apply(state, args.clone()), apply(state, args));
    assert!(first["created"]["a"]["id"].is_string(), "{first}");
    assert_eq!(first["created"], second["created"], "{second}");
    assert_eq!(count(state, "SELECT count(*) FROM email_submissions"), 2);
    assert_eq!(
        count(
            state,
            "SELECT count(*) FROM scheduled_submissions WHERE phase='held'"
        ),
        1
    );
}

#[tokio::test]
async fn key_bounds_and_account_scope() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let mut args = immediate(draft(state));
    for bad in [
        Value::Null,
        json!(1),
        json!(""),
        json!("a b"),
        json!("\t"),
        json!("\u{7f}"),
        json!("é"),
        json!("x".repeat(129)),
    ] {
        args["create"]["a"][PROPERTY] = bad;
        invalid_key(&submit(state, &args).await);
    }
    assert_eq!(copies(state), [0, 0]);
    args["create"]["a"][PROPERTY] = json!("!~".repeat(64));
    let alice = submit(state, &args).await;
    assert!(alice["created"]["a"]["id"].is_string());
    let source = items(state, 2, MailboxRole::Inbox)[0];
    args["create"]["a"]["emailId"] = source.0.to_string().into();
    args["create"]["a"]["envelope"]["mailFrom"]["email"] = "bob@example.com".into();
    let bob = submission::set(&state.db, &state.mailstore, &state.aliases_runtime, 2, args)
        .await
        .unwrap();
    assert!(bob["created"]["a"]["id"].is_string(), "{bob}");
    assert_ne!(alice["created"]["a"]["id"], bob["created"]["a"]["id"]);
    // Bob submitted his first Inbox copy. That source is now in Sent,
    // and the second send has delivered a fresh copy to each Inbox.
    assert_eq!(items(state, 2, MailboxRole::Sent), [source]);
    assert_eq!(copies(state), [2, 1]);
    assert_ne!(items(state, 2, MailboxRole::Inbox)[0], source);
}

#[tokio::test]
async fn duplicate_in_one_call_never_authorises_a_second_email_action() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let source = draft(state);
    let mut args = immediate(source);
    args["create"]["b"] = args["create"]["a"].clone();
    args["onSuccessDestroyEmail"] = json!(["#b"]);
    for _ in 0..2 {
        let (response, extra) = mutation::call(
            state,
            1,
            "EmailSubmission/set",
            args.clone(),
            &mut HashMap::new(),
        )
        .await
        .unwrap();
        assert!(response["created"]["a"]["id"].is_string(), "{response}");
        assert_eq!(response["created"]["a"], response["created"]["b"]);
        assert!(extra.is_none());
        assert_eq!(items(state, 1, MailboxRole::Drafts), [source]);
        assert_eq!(copies(state), [1, 1]);
    }
}

#[tokio::test]
async fn replay_while_deferred_never_queues_another_attempt() {
    let (dir, built) = fixture().await;
    let state = &built.app_state;
    let args = immediate(draft(state));
    let ms = &state.mailstore;
    let inbox = ms.mailbox_by_role(2, MailboxRole::Inbox).unwrap().unwrap();
    ms.update_mailbox(2, inbox, None, None, Some(None), None, None)
        .unwrap();
    let first = submit(state, &args).await;
    assert!(first["created"]["a"]["id"].is_string());
    assert_eq!(submit(state, &args).await["created"], first["created"]);
    assert_eq!(
        count(state, "SELECT count(*) FROM smtp_queue WHERE attempts=1"),
        1
    );
    ms.update_mailbox(
        2,
        inbox,
        None,
        None,
        Some(Some(MailboxRole::Inbox)),
        None,
        None,
    )
    .unwrap();
    assert_eq!(copies(state), [1, 0]);
    queue::flush(&state.db).await.unwrap();
    drop(built);
    recover(&dir, &args, &first["created"]["a"]).await;
}

#[tokio::test]
async fn holds_replay_the_original_answer_after_release_and_after_cancel() {
    let (dir, built) = fixture().await;
    let state = &built.app_state;
    let source = draft(state);
    let mut args = request(source, "300", &["bob@example.com"]);
    args["create"]["a"][PROPERTY] = "h".into();
    let (first, second) = tokio::join!(apply(state, args.clone()), apply(state, args.clone()));
    assert_eq!(first["created"], second["created"]);
    let due = instant(first["created"]["a"]["sendAt"].as_str().unwrap()).unwrap();
    let mut changed = args.clone();
    changed["create"]["a"]["envelope"]["mailFrom"]["parameters"]["HOLDFOR"] = "301".into();
    invalid_key(&apply(state, changed).await);
    let mut stop = args.clone();
    stop["create"]["a"][PROPERTY] = "c".into();
    let canceled = apply(state, stop.clone()).await;
    let id = canceled["created"]["a"]["id"].as_str().unwrap();
    let cancel = apply(state, json!({"update":{id:{"undoStatus":"canceled"}}})).await;
    assert_eq!(cancel["updated"][id]["undoStatus"], "canceled");
    assert_eq!(
        release_due(state, move || due).await.unwrap(),
        Outcome::Released
    );
    state.mailstore.delete_email(1, source).unwrap();
    drop(built);
    let built = runtime(&config(&dir), false).await;
    let state = &built.app_state;
    assert_eq!(apply(state, args).await["created"], first["created"]);
    assert_eq!(apply(state, stop).await["created"], canceled["created"]);
    assert_eq!(count(state, "SELECT count(*) FROM smtp_queue"), 1);
    assert_eq!(count(state, "SELECT count(*) FROM submission_rate"), 1);
    assert_eq!(count(state, "SELECT count(*) FROM email_submissions"), 2);
}

#[tokio::test]
async fn a_queue_number_that_comes_back_does_not_swallow_another_mail() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let first = submit(state, &immediate(draft(state))).await;
    assert!(first["created"]["a"].is_object(), "{first}");
    assert_eq!(copies(state), [1, 1]);
    // An older copy of the queue database beside the newer mailboxes.
    execute(
        state,
        "DELETE FROM smtp_queue; DELETE FROM smtp_delivery; DELETE FROM email_submissions;
         UPDATE sqlite_sequence SET seq=0 WHERE name='smtp_queue'",
    );
    let other = draft_of(
        state,
        b"From: alice@example.com\r\nTo: bob@example.com\r\nSubject: Another\r\n\r\nNew",
    );
    let second = submit(state, &immediate(other)).await;
    assert!(second["created"]["a"].is_object(), "{second}");
    assert_eq!(copies(state), [2, 2]);
}
