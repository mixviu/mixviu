// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::jmap::{mutation, submission};
use submission::key::PROPERTY;

use crate::sieve::delivery::FILING_HOOK;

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
    // Both copies have arrived, so the operator can't be told otherwise.
    for id in ["min(id)", "max(id)"] {
        let id = count(state, &format!("SELECT {id} FROM smtp_queue"));
        let error = queue::cancel(&state.db, &state.mailstore, id, "operator")
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("already been delivered"),
            "{error}"
        );
    }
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
        taken_key(&submit(state, &changed).await, &answer["id"]);
    }
    assert_eq!(copies(state), [1, 1]);
}

fn taken_key(result: &Value, first: &Value) {
    let error = &result["notCreated"]["a"];
    assert_eq!(error["type"], "alreadyExists", "{result}");
    assert_eq!(&error["existingId"], first);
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
    taken_key(&apply(state, changed).await, &first["created"]["a"]["id"]);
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

#[tokio::test]
async fn same_bytes_with_a_reused_queue_number_and_new_submission_are_filed_again() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let first = submit(state, &immediate(draft(state))).await;
    assert!(first["created"]["a"].is_object(), "{first}");
    execute(
        state,
        "DELETE FROM smtp_delivery; DELETE FROM email_submissions;
         UPDATE sqlite_sequence SET seq=0 WHERE name='smtp_queue'",
    );
    let second = submit(state, &immediate(draft(state))).await;
    assert!(second["created"]["a"].is_object(), "{second}");
    assert_ne!(first["created"]["a"]["id"], second["created"]["a"]["id"]);
    assert_eq!(copies(state), [2, 2]);
}

const LIMIT: Duration = Duration::from_secs(10);

async fn wait_until(ready: impl Fn() -> bool) {
    tokio::time::timeout(LIMIT, async {
        while !ready() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

// Stop inside spawn_blocking, before the first append. Dropping the sender
// also releases the blocking thread if a test fails.
async fn paused_submission(
    state: Arc<AppState>,
    args: Value,
) -> (tokio::task::JoinHandle<Value>, std::sync::mpsc::Sender<()>) {
    let started = Arc::new(tokio::sync::Notify::new());
    let signal = started.clone();
    let (resume, receiver) = std::sync::mpsc::channel();
    let receiver = std::sync::Mutex::new(Some(receiver));
    let hook = Arc::new(move || {
        if let Some(rx) = receiver.lock().unwrap().take() {
            signal.notify_one();
            rx.recv_timeout(LIMIT)?;
        }
        Ok(())
    });
    let request = tokio::spawn(async move { FILING_HOOK.scope(hook, submit(&state, &args)).await });
    tokio::time::timeout(LIMIT, started.notified())
        .await
        .unwrap();
    (request, resume)
}

#[tokio::test]
async fn stalled_local_filing_does_not_block_other_accounts_worker_or_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(&dir);
    cfg.remote_delivery = true;
    let built = runtime(&cfg, true).await;
    let state = &built.app_state;
    accounts(state);
    let db = &state.db;
    let mut seed = immediate(draft(state));
    seed["create"]["a"][PROPERTY] = "seed".into();
    seed["create"]["a"]["envelope"]["rcptTo"] = json!([{"email":"bob@example.com"}]);
    submit(state, &seed).await;
    let source = items(state, 2, MailboxRole::Inbox)[0];
    let (request, resume) = paused_submission(state.clone(), immediate(draft(state))).await;
    tokio::time::timeout(LIMIT, async {
        assert_eq!(db.inline_ids.lock().unwrap().len(), 2);
        assert_eq!(queue::next_retry_delay(db, None).await.unwrap(), None);
        let id = count(state, "SELECT min(id) FROM smtp_queue");
        let error = queue::cancel(db, &state.mailstore, id, "operator")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("being delivered now, try again"));

        // A missing CAS blob proves the worker took a remote row without DNS or SMTP.
        let hash = mds::BlobHash([7; 32]);
        queue::enqueue_submission(db, "", &["remote@example.net".into()], hash, Uuid::new_v4())
            .await
            .unwrap();
        wait_until(|| {
            count(
                state,
                "SELECT count(*) FROM smtp_delivery WHERE last_reply='blob not found'",
            ) == 1
        })
        .await;
        let other = queue::enqueue_transaction(db, move |tx| {
            let id = queue::enqueue_entry(tx, "", &["other@example.net".into()], hash, None, None)?;
            tx.execute(
                "UPDATE smtp_queue SET next_retry=datetime('now','+1 hour') WHERE id=?1",
                [id],
            )?;
            Ok((id, false))
        })
        .await
        .unwrap();
        assert!(
            queue::cancel(db, &state.mailstore, other, "operator")
                .await
                .unwrap()
        );

        let mut bob = immediate(source);
        bob["create"]["a"]["envelope"]["mailFrom"]["email"] = "bob@example.com".into();
        let result = submission::set(db, &state.mailstore, &state.aliases_runtime, 2, bob)
            .await
            .unwrap();
        assert!(result["created"]["a"].is_object(), "{result}");
        assert_eq!(copies(state), [1, 1]);
        assert_eq!(items(state, 2, MailboxRole::Sent), [source]);
    })
    .await
    .unwrap();
    resume.send(()).unwrap();
    let response = tokio::time::timeout(LIMIT, request).await.unwrap().unwrap();
    assert!(response["created"]["a"].is_object(), "{response}");
    assert_eq!(copies(state), [2, 2]);
    assert!(db.inline_ids.lock().unwrap().is_empty());
}

#[tokio::test]
async fn disconnected_client_leaves_the_task_to_finish_all_filings_and_sent() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let source = draft(state);
    let (request, resume) = paused_submission(state.clone(), immediate(source)).await;
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    assert_eq!(state.db.inline_ids.lock().unwrap().len(), 2);
    assert!(
        tokio::time::timeout(Duration::from_millis(20), state.db.queue_wake.notified())
            .await
            .is_err()
    );
    resume.send(()).unwrap();
    wait_until(|| items(state, 1, MailboxRole::Sent) == [source]).await;
    assert!(state.db.inline_ids.lock().unwrap().is_empty());
    assert_eq!(copies(state), [1, 1]);
    assert_eq!(
        count(
            state,
            "SELECT count(*) FROM smtp_delivery WHERE status='delivered'"
        ),
        2
    );
    assert_eq!(count(state, "SELECT count(*) FROM smtp_queue"), 0);
}

#[tokio::test]
async fn cancel_takes_a_row_that_filed_nothing_despite_an_old_mark() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let hook = Arc::new(|| anyhow::bail!("injected filing failure"));
    let args = immediate(draft(state));
    FILING_HOOK.scope(hook, submit(state, &args)).await;
    let id = count(state, "SELECT max(id) FROM smtp_queue");
    let account = count(
        state,
        "SELECT local_account_id FROM smtp_queue WHERE id=(SELECT max(id) FROM smtp_queue)",
    );
    // A mark of the same number from before a restore of the queue.
    state
        .mailstore
        .mds()
        .with_set_tx(&crate::mailstore::account_id_to_setid(account as i32), |tx| {
            tx.tx()
                .execute_batch(&format!(
                    "CREATE TABLE IF NOT EXISTS mail_scheduled_filings(
                        key TEXT PRIMARY KEY, item TEXT NOT NULL, mailbox TEXT NOT NULL,
                        uid INTEGER NOT NULL, validity INTEGER NOT NULL,
                        filed_at INTEGER NOT NULL DEFAULT (unixepoch()),
                        queue_id INTEGER, submission_id TEXT);
                     INSERT INTO mail_scheduled_filings(key,item,mailbox,uid,validity,filed_at,queue_id)
                     VALUES('old','old','old',1,1,unixepoch()-3600,{id})"
                ))
                .unwrap();
            Ok(())
        })
        .unwrap();
    assert!(
        queue::cancel(&state.db, &state.mailstore, id, "operator")
            .await
            .unwrap()
    );
    assert_eq!(count(state, "SELECT count(*) FROM smtp_queue"), 1);
    assert_eq!(copies(state), [0, 0]);
}

#[tokio::test]
async fn cancel_takes_the_remote_rest_of_a_row_that_was_filed_locally() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    execute(
        state,
        "CREATE TEMP TRIGGER fail_receipt BEFORE UPDATE OF status ON smtp_delivery
        BEGIN SELECT RAISE(ABORT,'lost receipt'); END",
    );
    submit(state, &immediate(draft(state))).await;
    assert_eq!(copies(state), [1, 1]);
    execute(state, "DROP TRIGGER fail_receipt");
    let id = count(state, "SELECT max(id) FROM smtp_queue");
    let cancel = || queue::cancel(&state.db, &state.mailstore, id, "operator");
    assert!(cancel().await.is_err());
    execute(
        state,
        &format!(
            "UPDATE smtp_delivery SET status='delivered' WHERE queue_id={id};
             INSERT INTO smtp_delivery(queue_id,recipient) VALUES({id},'remote@example.net')"
        ),
    );
    assert!(cancel().await.unwrap());
    let receipts = |status: &str| {
        count(
            state,
            &format!(
                "SELECT count(*) FROM smtp_delivery WHERE queue_id={id} AND status='{status}'"
            ),
        )
    };
    assert_eq!((receipts("delivered"), receipts("bounced")), (1, 1));
}

#[tokio::test]
async fn worker_retries_failed_first_attempt_without_flush_or_restart() {
    let dir = tempfile::tempdir().unwrap();
    let built = runtime(&config(&dir), true).await;
    let state = &built.app_state;
    accounts(state);
    let args = immediate(draft(state));
    let hook = Arc::new(|| anyhow::bail!("injected filing failure"));
    let result = FILING_HOOK.scope(hook, submit(state, &args)).await;
    assert!(result["created"]["a"].is_object(), "{result}");
    wait_until(|| count(state, "SELECT count(*) FROM smtp_queue") == 0).await;
    assert_eq!(copies(state), [1, 1]);
    assert_eq!(
        count(
            state,
            "SELECT count(*) FROM smtp_delivery WHERE status='delivered'"
        ),
        2
    );
    assert!(state.db.inline_ids.lock().unwrap().is_empty());
}

#[tokio::test]
async fn rollback_and_panic_release_all_first_attempts() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let args = immediate(draft(state));
    execute(
        state,
        "CREATE TEMP TRIGGER fail_second BEFORE INSERT ON smtp_delivery
        WHEN NEW.target='bob@example.com' BEGIN SELECT RAISE(ABORT,'second receipt'); END",
    );
    let result = submit(state, &args).await;
    assert_eq!(result["notCreated"]["a"]["type"], "serverFail");
    assert!(state.db.inline_ids.lock().unwrap().is_empty());
    execute(state, "DROP TRIGGER fail_second");
    let result = submission::PANIC_IN_LOOP
        .scope((), submit(state, &args))
        .await;
    assert!(result["created"]["a"].is_object(), "{result}");
    assert!(state.db.inline_ids.lock().unwrap().is_empty());
    assert_eq!(count(state, "SELECT count(*) FROM smtp_queue"), 2);
    assert_eq!(copies(state), [0, 0]);
}
