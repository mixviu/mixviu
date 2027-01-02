// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! JMAP EmailSubmission methods (RFC 8621 §7).

use std::sync::Arc;

use anyhow::Result;
use serde::Deserialize;
use uuid::Uuid;

use super::types::*;
use crate::db::{self, Db};
use mds::ItemId;

use crate::mailstore::{MailStore, MailboxRole, SqliteMailStore};
use crate::smtp::queue;

mod key;
pub(crate) mod scheduled;

use key::{Creation, InvalidKey, Key};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet};

#[cfg(test)]
tokio::task_local! {
    static AFTER_FIRST: Arc<tokio::sync::Notify>;
    static PANIC_IN_LOOP: ();
}

/// EmailSubmission/set — queue messages for outbound delivery.
pub async fn set(
    db: &Db,
    mailstore: &Arc<SqliteMailStore>,
    aliases_runtime: &Arc<::props::Runtime>,
    account_id: i32,
    args: serde_json::Value,
) -> Result<serde_json::Value> {
    if args["create"]
        .as_object()
        .is_some_and(|map| map.values().any(scheduled::requests_hold))
        || args["update"]
            .as_object()
            .is_some_and(|map| !map.is_empty())
    {
        return scheduled::set(
            db,
            mailstore,
            aliases_runtime,
            account_id,
            args,
            Default::default(),
        )
        .await;
    }
    Ok(
        set_immediate(db, mailstore, aliases_runtime, account_id, args)
            .await?
            .0,
    )
}

/// Return fresh creation references separately so implicit Email/set actions
/// cannot run again for a replay, even within a single call.
pub(super) async fn set_immediate(
    db: &Db,
    mailstore: &Arc<SqliteMailStore>,
    aliases_runtime: &Arc<::props::Runtime>,
    account_id: i32,
    args: Value,
) -> Result<(Value, HashSet<String>)> {
    let mut fresh = HashSet::new();
    let acct = account_id.to_string();
    // Wontfix-by-design: EmailSubmission state stream stays on
    // db::changelog (mds tracks Mail items only). EmailSubmission
    // is its own JMAP type and has no MailStore-side surface.
    let old_state = db::changelog::current_state(&db.conn, account_id, "EmailSubmission").await?;

    let mut not_created = Map::new();
    let mut created_map = Map::new();
    let mut committed_state = old_state.clone();

    // Handle create
    if let Some(create) = args.get("create").and_then(|v| v.as_object()) {
        for (client_id, obj) in create {
            let legacy_sent_move = ["onSuccessUpdateEmail", "onSuccessDestroyEmail"]
                .iter()
                .all(|key| args.get(key).is_none_or(serde_json::Value::is_null));
            let result = key::create(db, account_id, obj, |key| {
                create_submission(
                    db,
                    mailstore,
                    aliases_runtime,
                    account_id,
                    obj,
                    legacy_sent_move,
                    true,
                    key,
                )
            })
            .await;
            match result {
                Ok(Creation::Fresh((id, send_at, state))) => {
                    committed_state = state.to_string();
                    fresh.insert(client_id.clone());
                    created_map.insert(client_id.clone(), json!({"id":id,"sendAt":send_at}));
                }
                Ok(Creation::Replay(answer)) => {
                    created_map.insert(client_id.clone(), answer);
                }
                Err(e) => {
                    if let Some(error) = e.downcast_ref::<InvalidKey>() {
                        not_created.insert(client_id.clone(), error.response());
                        continue;
                    }
                    let refusal = submission_error(&e);
                    if refusal.error_type == "serverFail" {
                        tracing::warn!(error = %e, "EmailSubmission create failed");
                    }
                    not_created.insert(client_id.clone(), json!(refusal));
                }
            }
        }
    }

    let new_state = db::changelog::current_state(&db.conn, account_id, "EmailSubmission")
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "Using submission state from commit");
            committed_state
        });
    let mut response = json!({"accountId":acct,"oldState":old_state,"newState":new_state});
    if !created_map.is_empty() {
        response["created"] = created_map.into();
    }
    if !not_created.is_empty() {
        response["notCreated"] = not_created.into();
    }
    Ok((response, fresh))
}

/// Deliver a Bus submission without attributing it to a signed-in account.
pub(crate) async fn create_bus_submission(
    db: &Db,
    mailstore: &Arc<SqliteMailStore>,
    aliases_runtime: &Arc<::props::Runtime>,
    account_id: i32,
    obj: &serde_json::Value,
) -> Result<Uuid> {
    Ok(create_submission(
        db,
        mailstore,
        aliases_runtime,
        account_id,
        obj,
        true,
        false,
        Key::default(),
    )
    .await?
    .0)
}

#[derive(Debug)]
struct ChatSubmission;

impl std::fmt::Display for ChatSubmission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("A chat line cannot be submitted as email. Write a new email instead.")
    }
}

impl std::error::Error for ChatSubmission {}

#[derive(Debug)]
struct ForbiddenMailFrom;

impl std::fmt::Display for ForbiddenMailFrom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Use your account address or an enabled alias as the envelope sender.")
    }
}

impl std::error::Error for ForbiddenMailFrom {}

pub(super) fn submission_error(e: &anyhow::Error) -> SetError {
    let kind = match e.downcast_ref::<crate::submission_guard::Refusal>() {
        Some(
            crate::submission_guard::Refusal::Locked | crate::submission_guard::Refusal::Recipient,
        ) => "forbiddenToSend",
        Some(crate::submission_guard::Refusal::Rate) => "tooManyRequests",
        None if e.is::<ChatSubmission>() => "forbiddenToSend",
        None if e.is::<ForbiddenMailFrom>() => "forbiddenMailFrom",
        None if matches!(
            e.downcast_ref::<crate::from_line::Error>(),
            Some(crate::from_line::Error::Forbidden(_))
        ) =>
        {
            "forbiddenFrom"
        }
        None => "serverFail",
    };
    SetError {
        error_type: kind.into(),
        description: Some(if kind == "serverFail" {
            "Submission could not be completed".into()
        } else {
            e.to_string()
        }),
        missing_contacts: e
            .downcast_ref::<crate::submission_guard::MissingContacts>()
            .map(|m| m.0.clone())
            .unwrap_or_default(),
        ..Default::default()
    }
}

async fn sender(
    db: &Db,
    aliases_runtime: &Arc<::props::Runtime>,
    account_id: i32,
    from_addr: &str,
    to_addrs: &[String],
) -> Result<String> {
    if to_addrs.is_empty() {
        anyhow::bail!("No recipients");
    }

    // RFC 6409 §6.1 — the envelope sender MUST be the authenticated
    // identity (or an enabled alias of it). JMAP submission previously
    // queued ANY envelope sender (an explicit `envelope.mailFrom` or a
    // composed `From:`) with no check, letting an authenticated user
    // spoof another sender — the SMTP submission path enforces this gate
    // (smtp/session.rs MAIL FROM) but JMAP did not. Resolve the account's
    // identity and authorize the sender the same way.
    let authed_email = db::account::get_by_id(&db.conn, account_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("submitting account {account_id} not found"))?
        .email;
    if from_addr.is_empty()
        || !crate::props::aliases::sender_authorized(aliases_runtime, from_addr, &authed_email)
            .await
    {
        return Err(ForbiddenMailFrom.into());
    }
    // Reject control chars in any address before they reach the outbound
    // SMTP `MAIL FROM` / `RCPT TO` command line (command injection).
    for addr in std::iter::once(from_addr).chain(to_addrs.iter().map(String::as_str)) {
        if addr.chars().any(|c| matches!(c, '\r' | '\n' | '\0')) {
            anyhow::bail!("address contains an illegal control character");
        }
    }

    Ok(authed_email)
}

struct Routes {
    local: BTreeMap<i32, (String, Vec<String>)>,
    remote: Vec<String>,
}

async fn routes(
    db: &Db,
    aliases_runtime: &Arc<::props::Runtime>,
    to_addrs: &[String],
) -> Result<Routes> {
    // One queue id per physical mailbox, one receipt per address and target.
    let mut remote = Vec::new();
    let mut local = BTreeMap::<_, (_, Vec<_>)>::new();
    let mut seen = HashSet::new();
    for addr in to_addrs {
        if !seen.insert(addr) {
            continue;
        }
        let targets =
            crate::props::aliases::recipient_accounts(aliases_runtime, &db.conn, addr).await?;
        if targets.is_empty() {
            remote.push(addr.clone());
        }
        for target in targets {
            local
                .entry(target.id)
                .or_insert_with(|| (target.email, Vec::new()))
                .1
                .push(addr.clone());
        }
    }
    Ok(Routes { local, remote })
}

pub(super) struct Prepared {
    submission_id: Uuid,
    account_id: i32,
    email_uuid: Uuid,
    authenticated: bool,
    key: Key,
    from_addr: String,
    to_addrs: Vec<String>,
    blob_hash: mds::BlobHash,
    routes: Routes,
}

type Attempt = (queue::FirstAttempt, i32, String);

impl Prepared {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn invitation(
        db: &Db,
        store: &Arc<SqliteMailStore>,
        aliases: &Arc<::props::Runtime>,
        account_id: i32,
        from_addr: String,
        to: String,
        bytes: Vec<u8>,
        key: String,
    ) -> Result<Self> {
        let to_addrs = vec![to];
        let owner = sender(db, aliases, account_id, &from_addr, &to_addrs).await?;
        crate::from_line::check(db, aliases, &owner, "jmap", &bytes).await?;
        let routes = routes(db, aliases, &to_addrs).await?;
        let ms = store.clone();
        let conn = db.conn.clone();
        let recipients = to_addrs.clone();
        let blob_hash = tokio::task::spawn_blocking(move || -> Result<_> {
            // `enqueue` decides. Asking first keeps refused replies, which
            // can be repeated without end, from leaving their bodies behind.
            {
                let conn = conn
                    .lock()
                    .map_err(|_| anyhow::anyhow!("submission DB lock poisoned"))?;
                let now = datetime::Utc::now().timestamp();
                crate::submission_guard::refuse_locked(&conn, account_id)?;
                crate::submission_guard::check_on(&conn, account_id, &recipients, now, 1)?;
            }
            ms.put_blob(&bytes)
        })
        .await??;
        Ok(Self {
            submission_id: Uuid::new_v4(),
            account_id,
            email_uuid: Uuid::nil(),
            authenticated: true,
            key: Key {
                value: Some(key),
                hash: None,
            },
            from_addr,
            to_addrs,
            blob_hash,
            routes,
        })
    }

    pub(super) fn queue_reply(self, tx: &rusqlite::Transaction<'_>) -> Result<()> {
        let at = scheduled::utc_date(datetime::Utc::now().timestamp_millis());
        self.enqueue(tx, &at, None)?;
        Ok(())
    }

    fn enqueue(
        self,
        tx: &rusqlite::Transaction<'_>,
        send_at: &str,
        inline: Option<&Db>,
    ) -> Result<(Vec<Attempt>, i64, bool)> {
        let Self {
            submission_id,
            account_id,
            email_uuid,
            authenticated,
            key,
            from_addr,
            to_addrs,
            blob_hash,
            routes: Routes { local, remote },
        } = self;
        if key.value.is_some() {
            crate::submission_guard::refuse_locked(tx, account_id)?;
            crate::submission_guard::reserve_on(
                tx,
                account_id,
                &to_addrs,
                datetime::Utc::now().timestamp(),
                1,
            )?;
        }
        tx.execute(
            "INSERT INTO email_submissions
             (id,account_id,email_id,envelope_from,envelope_to,send_at,authenticated,submission_key,payload_hash)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            rusqlite::params![submission_id.to_string(), account_id, email_uuid.to_string(), from_addr,
                serde_json::to_string(&to_addrs)?, send_at, authenticated, key.value, key.hash],
        )?;
        let state =
            db::changelog::record_tx(tx, account_id, "EmailSubmission", submission_id, "created")?;
        let mut work = Vec::new();
        for (account, (target, recipients)) in local {
            let id = queue::enqueue_entry(
                tx,
                &from_addr,
                &recipients,
                blob_hash,
                Some(submission_id),
                Some((account, &target)),
            )?;
            if let Some(db) = inline {
                let attempt = queue::FirstAttempt::begin(db, id);
                work.push((attempt, account, recipients[0].clone()));
            }
        }
        if !remote.is_empty() {
            let id = queue::enqueue_entry(
                tx,
                &from_addr,
                &remote,
                blob_hash,
                Some(submission_id),
                None,
            )?;
            if inline.is_some() {
                tracing::info!(queue_id=id,from=%from_addr,to=?remote,"EmailSubmission queued for remote delivery");
            }
        }
        Ok((work, state, !remote.is_empty()))
    }
}

#[allow(clippy::too_many_arguments)]
async fn create_submission(
    db: &Db,
    mailstore: &Arc<SqliteMailStore>,
    aliases_runtime: &Arc<::props::Runtime>,
    account_id: i32,
    obj: &serde_json::Value,
    legacy_sent_move: bool,
    authenticated: bool,
    key: Key,
) -> Result<(Uuid, String, i64)> {
    #[derive(Deserialize)]
    struct SubmissionCreate {
        #[serde(rename = "emailId")]
        email_id: String,
        #[serde(rename = "identityId")]
        _identity_id: Option<String>,
        envelope: Option<Envelope>,
    }

    #[derive(Deserialize)]
    struct Envelope {
        #[serde(rename = "mailFrom")]
        mail_from: EnvelopeAddr,
        #[serde(rename = "rcptTo")]
        rcpt_to: Vec<EnvelopeAddr>,
    }

    #[derive(Deserialize)]
    struct EnvelopeAddr {
        email: String,
    }

    let sub: SubmissionCreate = serde_json::from_value(obj.clone())?;
    let email_uuid: Uuid = sub.email_id.parse()?;

    // : full migration onto MailStore. `get_email` is
    // account-scoped — only the submitter's own emails resolve, so
    // the prior `db::blob::id_owned_by_account` gate is subsumed.
    // CAS hashes are content-addressed (any bytes that hash to `h`
    // *are* the bytes for `h`), so there is no per-account UUID
    // smuggling vector to defend against either; the legacy
    // ownership gate has no analogue in the CAS world.
    let ms_for_get = mailstore.clone();
    let email_id = sub.email_id;
    let record = tokio::task::spawn_blocking(move || {
        let item = ItemId(email_uuid);
        if ms_for_get.is_chat_item(account_id, item)? {
            return Err(ChatSubmission.into());
        }
        ms_for_get
            .get_email(account_id, item)
            .map_err(|e| anyhow::anyhow!("get_email failed for {email_id}: {e}"))
    })
    .await
    .map_err(|e| anyhow::anyhow!("get_email spawn_blocking failed: {e}"))??;

    // Determine envelope
    let (from_addr, to_addrs) = if let Some(env) = sub.envelope {
        (
            env.mail_from.email,
            env.rcpt_to.into_iter().map(|a| a.email).collect(),
        )
    } else {
        // Auto-detect from substrate `EmailEnvelope`. RFC 8621
        // §7.1.2 specifies `rcptTo` is the union of To, Cc, and
        // Bcc. All three lists pass admission before any fan-out.
        // Delivery uses a Bcc-stripped blob; the draft remains intact.
        // Empty strings are filtered out so a missing header
        // doesn't enqueue an empty rcpt.
        let from = record.envelope.from.clone();
        let mut tos: Vec<String> = Vec::new();
        for list in [
            record.envelope.to.as_slice(),
            record.envelope.cc.as_slice(),
            record.envelope.bcc.as_slice(),
        ] {
            for addr in list {
                if !addr.is_empty() {
                    tos.push(addr.clone());
                }
            }
        }
        (from, tos)
    };

    let authed_email = sender(db, aliases_runtime, account_id, &from_addr, &to_addrs).await?;
    let ms = mailstore.clone();
    let hash = record.blob_hash;
    let bytes = tokio::task::spawn_blocking(move || ms.read_blob(hash)).await??;
    // Bus checked the rendered message before reserving the operation.
    if authenticated {
        crate::from_line::check(db, aliases_runtime, &authed_email, "jmap", &bytes).await?;
    }
    if key.value.is_none() {
        crate::submission_guard::admit(db, account_id, &to_addrs).await?;
    }
    let ms = mailstore.clone();
    let blob_hash = tokio::task::spawn_blocking(move || -> Result<_> {
        let (clean, _) = crate::smtp::headers::strip_own_results(&bytes, ms.authserv_id());
        let stripped = crate::sieve::delivery::strip_headers(&clean, |n| {
            n.eq_ignore_ascii_case("Bcc") || n.eq_ignore_ascii_case("Resent-Bcc")
        });
        if stripped == bytes {
            Ok(hash)
        } else {
            ms.put_blob(&stripped)
        }
    })
    .await??;
    let submission_id = Uuid::new_v4();

    let routes = routes(db, aliases_runtime, &to_addrs).await?;
    let queue_db = db.clone();
    let send_at = scheduled::utc_date(datetime::Utc::now().timestamp_millis());
    let (work, from_addr, send_at, state) = queue::enqueue_transaction(db, move |tx| {
        let prepared = Prepared {
            submission_id,
            account_id,
            email_uuid,
            authenticated,
            key,
            from_addr: from_addr.clone(),
            to_addrs,
            blob_hash,
            routes,
        };
        let (work, state, remote) = prepared.enqueue(tx, &send_at, Some(&queue_db))?;
        Ok(((work, from_addr, send_at, state), remote))
    })
    .await?;

    // Acceptance is durable. Dropping the request detaches this task, so
    // blocking mailbox work cannot outlive the guard protecting its row.
    let db = db.clone();
    let mailstore = mailstore.clone();
    let aliases_runtime = aliases_runtime.clone();
    #[cfg(test)]
    let interrupt = AFTER_FIRST.try_with(|_| ()).is_ok();
    #[cfg(test)]
    let panic_in_loop = PANIC_IN_LOOP.try_with(|_| ()).is_ok();
    let deliver = async move {
        let submission = submission_id.to_string();
        for (mut attempt, account, recipient) in work {
            #[cfg(test)]
            assert!(!panic_in_loop, "injected first attempt panic");
            let id = attempt.id;
            let submitter = authenticated.then_some(crate::smtp::inbound::LocalSubmitter {
                email: &authed_email,
                aliases: &aliases_runtime,
            });
            let mark = crate::sieve::delivery::ScheduledAttempt::of_submission(id, &submission);
            let result = queue::deliver_local(
                &db, &mailstore, account, blob_hash, &from_addr, &recipient, mark, submitter,
            )
            .await;
            let reply = match result {
                Ok(reply) => Some(reply),
                Err(error) => {
                    tracing::error!(queue_id=id,%error,"Local delivery deferred for retry");
                    None
                }
            };
            if let Err(error) = queue::finish_inline(&db, id, reply).await {
                tracing::error!(queue_id=id,%error,"Local receipt pending recovery");
            } else if reply.is_some() {
                attempt.delivered();
            }
            #[cfg(test)]
            if interrupt {
                return;
            }
        }
        if legacy_sent_move {
            move_to_sent(mailstore, account_id, email_uuid).await;
        }
    };
    #[cfg(test)]
    let deliver = {
        use crate::sieve::delivery::FILING_HOOK;
        let hook = FILING_HOOK
            .try_with(Arc::clone)
            .unwrap_or_else(|_| Arc::new(|| Ok(())));
        FILING_HOOK.scope(hook, deliver)
    };
    if let Err(error) = tokio::spawn(deliver).await {
        tracing::error!(%error, %submission_id, "Accepted submission left for queue recovery");
    }
    #[cfg(test)]
    if AFTER_FIRST.try_with(|signal| signal.notify_one()).is_ok() {
        std::future::pending::<()>().await;
    }

    Ok((submission_id, send_at, state))
}

async fn move_to_sent(ms: Arc<SqliteMailStore>, account_id: i32, email_uuid: Uuid) {
    // Best effort. A lookup or move error cannot undo acceptance.
    let move_outcome = tokio::task::spawn_blocking(move || {
        let sent_id = ms.mailbox_by_role(account_id, MailboxRole::Sent)?;
        Ok::<_, anyhow::Error>(sent_id.map(|id| ms.move_email(account_id, ItemId(email_uuid), id)))
    })
    .await;
    match move_outcome {
        Ok(Ok(Some(Err(e)))) => {
            tracing::warn!(error = %e, email_id = %email_uuid, "Sent-mailbox move skipped");
        }
        Ok(Err(e)) => {
            tracing::warn!(error = %e, email_id = %email_uuid, "Sent-mailbox lookup failed");
        }
        Err(e) => {
            tracing::warn!(error = %e, email_id = %email_uuid, "Sent-mailbox spawn_blocking failed");
        }
        Ok(Ok(None)) | Ok(Ok(Some(Ok(())))) => {}
    }
}

/// EmailSubmission/get — query submission status.
pub async fn get(db: &Db, account_id: i32, args: serde_json::Value) -> Result<serde_json::Value> {
    let acct = account_id.to_string();

    let ids: Option<Vec<String>> = args
        .get("ids")
        .and_then(|v| serde_json::from_value(v.clone()).ok());
    if ids
        .as_ref()
        .is_some_and(|ids| ids.len() > super::MAX_OBJECTS_PER_CALL)
    {
        return Err(super::types::JmapMethodError {
            error_type: "requestTooLarge".into(),
            description: Some("Too many submission IDs".into()),
        }
        .into());
    }

    let include_key = args["properties"]
        .as_array()
        .is_some_and(|names| names.iter().any(|name| name == key::PROPERTY));
    let conn = db.conn.clone();
    let (submissions, not_found, state) = tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let tx = conn.unchecked_transaction()?;
        let mut results = Vec::new();
        let mut not_found = Vec::new();
        let mut append = |row: &rusqlite::Row<'_>| -> Result<()> {
            let id: String = row.get(0)?;
            let email_id: String = row.get(1)?;
            let from: String = row.get(2)?;
            let to_json: String = row.get(3)?;
            let send_at: String = row.get(4)?;
            let undo_status: String = row.get(5)?;
            let identity: Option<String> = row.get(6)?;
            let thread: Option<String> = row.get(7)?;
            let parameters: Option<String> = row.get(8)?;
            let hold_reason: Option<String> = row.get(9)?;
            let to_addrs: Vec<String> = serde_json::from_str(&to_json).unwrap_or_default();
            let rcpt_to: Vec<_> = to_addrs
                .iter()
                .map(|email| serde_json::json!({"email": email}))
                .collect();
            let delivery_status = delivery_status(&tx, &id)?;
            let delivery_status = if undo_status == "pending" {
                serde_json::json!(delivery_status.unwrap_or_default())
            } else {
                serde_json::json!(delivery_status)
            };
            let mut item = serde_json::json!({
                "id": id,
                "emailId": email_id,
                "envelope": {
                    "mailFrom": {"email": from},
                    "rcptTo": rcpt_to,
                },
                "sendAt": send_at,
                "undoStatus": undo_status,
                "deliveryStatus": delivery_status,
            });
            if include_key {
                item[key::PROPERTY] = json!(row.get::<_, Option<String>>(10)?);
            }
            if let Some(parameters) = parameters {
                item["identityId"] = serde_json::json!(identity);
                item["threadId"] = serde_json::json!(thread);
                item["envelope"]["mailFrom"]["parameters"] = serde_json::from_str(&parameters)?;
                if let Some(reason) = hold_reason {
                    item["holdReason"] = reason.into();
                }
            }
            results.push(item);
            Ok(())
        };

        if let Some(ids) = ids {
            let mut stmt = tx.prepare(
                "SELECT s.id, s.email_id, s.envelope_from, s.envelope_to, s.send_at, s.undo_status,
                        s.identity_id,h.thread_id,h.parameters,h.hold_reason,s.submission_key
                 FROM email_submissions s LEFT JOIN scheduled_submissions h USING(id)
                 WHERE s.id = ?1 AND s.account_id = ?2",
            )?;
            for id in ids {
                let mut rows = stmt.query(rusqlite::params![id, account_id])?;
                if let Some(row) = rows.next()? {
                    append(row)?;
                } else {
                    not_found.push(id);
                }
            }
        } else {
            let mut stmt = tx.prepare(
                "SELECT s.id, s.email_id, s.envelope_from, s.envelope_to, s.send_at, s.undo_status,
                        s.identity_id,h.thread_id,h.parameters,h.hold_reason,s.submission_key
                 FROM email_submissions s LEFT JOIN scheduled_submissions h USING(id)
                 WHERE s.account_id = ?1 AND (s.undo_status='pending' OR s.id IN (
                    SELECT id FROM email_submissions WHERE account_id=?1
                    ORDER BY created_at DESC LIMIT 100
                 )) ORDER BY s.created_at DESC",
            )?;
            let mut rows = stmt.query([account_id])?;
            while let Some(row) = rows.next()? {
                append(row)?;
            }
        }
        let state = db::changelog::current_state_conn(&tx, account_id, "EmailSubmission")?;
        Ok::<_, anyhow::Error>((results, not_found, state))
    })
    .await??;

    Ok(serde_json::json!({
        "accountId": acct,
        "state": state,
        "list": submissions,
        "notFound": not_found,
    }))
}

fn delivery_status(
    conn: &rusqlite::Connection,
    submission_id: &str,
) -> rusqlite::Result<Option<serde_json::Map<String, serde_json::Value>>> {
    // For an alias, expose failure first, then a pending target, then an
    // unconfirmed delivery. All targets must be confirmed to report yes.
    // A completed local delivery is always yes: whether the recipient's
    // filter filed the message is theirs to know.
    let mut stmt = conn.prepare_cached(
        "SELECT recipient, COALESCE(rcpt_reply, last_reply), CASE
             WHEN status='bounced' THEN 'no'
             WHEN status IN ('queued','deferred') THEN 'queued'
             WHEN status='delivered' AND target<>'' THEN 'yes'
             ELSE 'unknown' END AS delivered
         FROM smtp_delivery WHERE submission_id=?1
         ORDER BY CASE delivered WHEN 'no' THEN 0 WHEN 'queued' THEN 1
                                 WHEN 'unknown' THEN 2 ELSE 3 END,
                  updated_at DESC, rowid DESC",
    )?;
    let mut rows = stmt.query([submission_id])?;
    let mut statuses = serde_json::Map::new();
    while let Some(row) = rows.next()? {
        let recipient: String = row.get(0)?;
        let reply: Option<String> = row.get(1)?;
        let delivered: String = row.get(2)?;
        statuses.entry(recipient).or_insert_with(|| {
            serde_json::json!({
                "smtpReply": smtp_reply(reply.as_deref().unwrap_or_default()),
                "delivered": delivered,
                "displayed": "unknown",
            })
        });
    }
    Ok((!statuses.is_empty()).then_some(statuses))
}

fn smtp_reply(stored: &str) -> String {
    fn split_code(text: &str) -> Option<(&str, &str)> {
        match text.as_bytes() {
            [b'2'..=b'5', b'0'..=b'9', b'0'..=b'9'] => Some((text, "")),
            [b'2'..=b'5', b'0'..=b'9', b'0'..=b'9', b' ' | b'-', ..] => {
                Some((&text[..3], &text[4..]))
            }
            _ => None,
        }
    }

    let mut lines = stored.lines();
    let first = lines.next().unwrap_or_default();
    // Older receipts can contain transport context ahead of the actual reply.
    let reply = split_code(first).or_else(|| split_code(first.split_once(": ")?.1));
    let Some((code, first_body)) = reply else {
        return String::new();
    };
    let first_body = first_body.trim_end();
    let mut result = code.to_string();
    if !first_body.is_empty() {
        result.push(' ');
        result.push_str(first_body);
    }
    for line in lines {
        let mut body = split_code(line)
            .filter(|(line_code, _)| *line_code == code)
            .map_or(line, |(_, body)| body);
        for word in first_body.split_whitespace() {
            let end = body.find(char::is_whitespace).unwrap_or(body.len());
            if &body[..end] != word {
                break;
            }
            body = body[end..].trim_start();
        }
        let body = body.trim_end();
        if !body.is_empty() {
            result.push(' ');
            result.push_str(body);
        }
    }
    result
}

#[cfg(test)]
mod smtp_reply_tests {
    use super::smtp_reply;

    #[test]
    fn smtp_reply_normalises_stored_replies() {
        for (stored, expected) in [
            (
                "RCPT TO rejected: 550-5.1.1 Unknown\r\n550 5.1.1 user ",
                "550 5.1.1 Unknown user",
            ),
            ("250", "250"),
            ("250 ", "250"),
            ("250-", "250"),
            ("Peer closed connection: no reply", ""),
        ] {
            assert_eq!(smtp_reply(stored), expected, "stored reply {stored:?}");
        }
    }
}

/// EmailSubmission/changes — returns changes since a given state.
pub async fn changes(
    db: &Db,
    account_id: i32,
    args: serde_json::Value,
) -> Result<serde_json::Value> {
    let acct = account_id.to_string();
    let since_state = args
        .get("sinceState")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);

    let max = args
        .get("maxChanges")
        .and_then(|v| v.as_i64())
        .unwrap_or(500);

    // Wontfix-by-design: EmailSubmission state stream stays on
    // db::changelog (mds tracks Mail items only).
    let result =
        db::changelog::changes_since(&db.conn, account_id, "EmailSubmission", since_state, max)
            .await?;

    let resp = ChangesResponse {
        account_id: acct,
        old_state: since_state.to_string(),
        new_state: result.new_state,
        has_more_changes: result.has_more_changes,
        created: result.created,
        updated: result.updated,
        destroyed: result.destroyed,
        updated_properties: None,
    };

    Ok(serde_json::to_value(resp)?)
}

/// Identity/get — list the account and its authorized sender aliases.
pub async fn identity_get(
    db: &Db,
    domains_runtime: std::sync::Arc<::props::Runtime>,
    aliases_runtime: &Arc<::props::Runtime>,
    account_id: i32,
    args: serde_json::Value,
) -> Result<serde_json::Value> {
    let mut response = account_identity_get(db, domains_runtime, account_id, args).await?;
    let Some(primary) = response["list"]
        .as_array()
        .and_then(|list| list.first())
        .cloned()
    else {
        return Ok(response);
    };
    let account = crate::props::aliases::canon(primary["email"].as_str().unwrap_or_default());
    let store = aliases_runtime.store();
    let addresses = match crate::props::aliases::sender_addresses(store.as_ref(), &account).await {
        Ok(addresses) => addresses,
        Err(error) => {
            // Preserve the account identity on a store fault, but never
            // advertise an alias whose authorization cannot be checked.
            tracing::warn!(%error, "Identity/get could not list sender aliases");
            return Ok(response);
        }
    };
    for address in addresses.into_iter().skip(1) {
        let mut identity = primary.clone();
        // JMAP ids use URL-safe characters and must stay short even for
        // long email addresses. Keep the primary account's existing id.
        identity["id"] = serde_json::json!(format!(
            "{account_id}-alias-{}",
            blake3::hash(address.as_bytes()).to_hex()
        ));
        identity["email"] = serde_json::json!(address);
        response["list"]
            .as_array_mut()
            .expect("primary identity list")
            .push(identity);
    }
    response["state"] = serde_json::json!(
        blake3::hash(serde_json::to_string(&response["list"])?.as_bytes())
            .to_hex()
            .to_string()
    );
    Ok(response)
}

/// The account's primary identity under the domain availability policy.
///
/// Phase 3: cross-product the account's row against the
/// `maild.domains` substrate. The account-domain must be present and
/// `enabled = true` for the identity to surface; if the namespace is
/// empty or the substrate read errors, fall back to the legacy
/// single-identity behavior so an Identity/get failure mid-session
/// can't lock the user out of submission UI.
async fn account_identity_get(
    db: &Db,
    domains_runtime: std::sync::Arc<::props::Runtime>,
    account_id: i32,
    _args: serde_json::Value,
) -> Result<serde_json::Value> {
    let acct = account_id.to_string();

    let account = db::account::get_by_id(&db.conn, account_id).await?;
    let Some(a) = account else {
        return Ok(serde_json::json!({
            "accountId": acct,
            "state": "0",
            "list": [],
            "notFound": [],
        }));
    };

    fn identity_json(a: &crate::db::account::Account) -> serde_json::Value {
        serde_json::json!({
            "id": a.id.to_string(),
            "name": a.name.clone().unwrap_or_default(),
            "email": a.email,
            "replyTo": null,
            "bcc": null,
            "textSignature": "",
            "htmlSignature": "",
            "mayDelete": false,
        })
    }

    let legacy_single = || vec![identity_json(&a)];

    let account_domain = match a.email.rsplit_once('@') {
        Some((_, d)) if !d.is_empty() => d.to_ascii_lowercase(),
        _ => {
            // Account email without an `@` — defensive; treat as
            // legacy fallback rather than block submission.
            return Ok(serde_json::json!({
                "accountId": acct,
                "state": "0",
                "list": legacy_single(),
                "notFound": [],
            }));
        }
    };

    let list_result = domains_runtime
        .store()
        .list(&crate::props::domains::namespace_name())
        .await;
    let namespace_empty = match list_result {
        Ok(snap) => snap.value.is_empty(),
        Err(e) => {
            tracing::warn!(
                error = %e,
                "maild.domains list error in identity_get — falling back to legacy single identity"
            );
            return Ok(serde_json::json!({
                "accountId": acct,
                "state": "0",
                "list": legacy_single(),
                "notFound": [],
            }));
        }
    };

    if namespace_empty {
        return Ok(serde_json::json!({
            "accountId": acct,
            "state": "0",
            "list": legacy_single(),
            "notFound": [],
        }));
    }

    let key = ::props::RecordKey::collection(
        crate::props::domains::namespace_name(),
        account_domain.clone(),
    );
    let record_result = domains_runtime.store().get(&key).await;

    let list = match record_result {
        Ok(snap) => match crate::props::domains::view(&snap.value) {
            Ok(view) if view.enabled => vec![identity_json(&a)],
            Ok(_) => vec![],
            Err(e) => {
                tracing::warn!(
                    domain = %account_domain,
                    error = %e,
                    "maild.domains view projection failed in identity_get — falling back to legacy single identity"
                );
                legacy_single()
            }
        },
        Err(::props::store::StoreError::NotFound) => vec![],
        Err(e) => {
            tracing::warn!(
                domain = %account_domain,
                error = %e,
                "maild.domains get error in identity_get — falling back to legacy single identity"
            );
            legacy_single()
        }
    };

    Ok(serde_json::json!({
        "accountId": acct,
        "state": "0",
        "list": list,
        "notFound": [],
    }))
}

#[cfg(test)]
mod identity_get_tests {
    //! Phase 3 commit 3 — `identity_get` × `maild.domains` matrix:
    //!
    //!   row enabled=true   → one identity
    //!   row enabled=false  → []
    //!   row absent (namespace non-empty) → []
    //!   namespace empty    → legacy single identity (back-compat)
    //!   substrate error    → legacy single identity (best-effort)
    use super::*;
    use crate::db::Db;
    use ::props::namespace::NamespaceName;
    use ::props::record::{AuditEpoch, Nseq, Record, RecordEvent};
    use ::props::store::{
        CompleteCommit, DeleteCommit, PropertyStore, ReconcileCommit, SetCommit, Snapshot,
        StoreError, StoreFuture,
    };
    use ::props::{
        Actor, Hooks, MemoryStore, MergeMode, RecordKey, Runtime, SetOpts, Version,
        value::PropValue,
    };
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn build_runtime() -> Arc<Runtime> {
        let store: Arc<dyn PropertyStore> = Arc::new(MemoryStore::new("maild"));
        Arc::new(Runtime::new(
            "maild",
            crate::props::domains::spec(Hooks::new(crate::props::domains::DomainsHooks::new())),
            store,
        ))
    }

    fn build_aliases_runtime() -> Arc<Runtime> {
        Arc::new(Runtime::new(
            "maild",
            crate::props::aliases::spec(Hooks::noop()),
            Arc::new(MemoryStore::new("maild")),
        ))
    }

    async fn seed_alias(runtime: &Arc<Runtime>, address: &str, target: &str, enabled: bool) {
        let value = PropValue::Object(std::collections::BTreeMap::from([
            ("address".into(), PropValue::String(address.into())),
            ("target".into(), PropValue::String(target.into())),
            ("enabled".into(), PropValue::Bool(enabled)),
        ]));
        runtime
            .set(
                RecordKey::collection(crate::props::aliases::namespace_name(), address.to_string()),
                value,
                SetOpts {
                    expected_version: Some(Version::zero()),
                    merge: MergeMode::Replace,
                    actor: Actor::service("identity-tests").expect("valid actor"),
                    cause: None,
                    ts_ms: 0,
                },
            )
            .await
            .expect("seed alias");
    }

    async fn seed(runtime: &Arc<Runtime>, domain: &str, mutate: impl FnOnce(&mut PropValue)) {
        let mut value = crate::props::domains::defaults_value(domain);
        mutate(&mut value);
        runtime
            .set(
                RecordKey::collection(crate::props::domains::namespace_name(), domain.to_string()),
                value,
                SetOpts {
                    expected_version: Some(Version::zero()),
                    merge: MergeMode::Replace,
                    actor: Actor::service("phase3-identity-tests").expect("valid actor"),
                    cause: None,
                    ts_ms: 0,
                },
            )
            .await
            .expect("seed row");
    }

    struct DbFixture {
        db: Db,
        _tmp: tempfile::TempDir,
    }

    async fn make_db_fixture() -> DbFixture {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("maild.sqlite");
        let blob_dir = tmp.path().join("blobs");
        let db = Db::connect(db_path.to_str().unwrap(), blob_dir.to_str().unwrap())
            .await
            .expect("Db::connect");
        db.migrate().await.expect("migrate");
        DbFixture { db, _tmp: tmp }
    }

    fn seed_account(db: &Db, email: &str) -> i32 {
        let conn = db.conn.lock().expect("lock db");
        let hash = bcrypt::hash("changeme", bcrypt::DEFAULT_COST).expect("hash");
        conn.execute(
            "INSERT INTO accounts (email, password, name) VALUES (?, ?, ?)",
            rusqlite::params![email, hash, "Test"],
        )
        .expect("insert account");
        conn.last_insert_rowid() as i32
    }

    fn list_count(v: &serde_json::Value) -> usize {
        v.get("list")
            .and_then(|l| l.as_array())
            .map(|a| a.len())
            .unwrap_or(0)
    }

    #[tokio::test]
    async fn returns_identity_when_domain_enabled() {
        let rt = build_runtime();
        let fx = make_db_fixture().await;
        let id = seed_account(&fx.db, "user@example.com");
        seed(&rt, "example.com", |_| {}).await; // defaults_value: enabled=true
        let out = identity_get(
            &fx.db,
            rt,
            &build_aliases_runtime(),
            id,
            serde_json::json!({}),
        )
        .await
        .unwrap();
        assert_eq!(list_count(&out), 1);
    }

    #[tokio::test]
    async fn returns_empty_when_domain_disabled() {
        let rt = build_runtime();
        let fx = make_db_fixture().await;
        let id = seed_account(&fx.db, "user@example.com");
        seed(&rt, "example.com", |v| {
            if let PropValue::Object(o) = v {
                o.insert("enabled".into(), PropValue::Bool(false));
            }
        })
        .await;
        let aliases = build_aliases_runtime();
        seed_alias(&aliases, "mc@example.com", "user@example.com", true).await;
        let out = identity_get(&fx.db, rt, &aliases, id, serde_json::json!({}))
            .await
            .unwrap();
        assert_eq!(list_count(&out), 0);
    }

    #[tokio::test]
    async fn returns_empty_when_domain_not_found() {
        let rt = build_runtime();
        let fx = make_db_fixture().await;
        let id = seed_account(&fx.db, "user@example.com");
        // Seed a *different* domain so the namespace is non-empty but
        // the account's domain is absent.
        seed(&rt, "other.example", |_| {}).await;
        let out = identity_get(
            &fx.db,
            rt,
            &build_aliases_runtime(),
            id,
            serde_json::json!({}),
        )
        .await
        .unwrap();
        assert_eq!(list_count(&out), 0);
    }

    #[tokio::test]
    async fn falls_back_to_legacy_when_namespace_empty() {
        let rt = build_runtime();
        let fx = make_db_fixture().await;
        let id = seed_account(&fx.db, "user@example.com");
        // Don't seed any rows — namespace is empty.
        let out = identity_get(
            &fx.db,
            rt,
            &build_aliases_runtime(),
            id,
            serde_json::json!({}),
        )
        .await
        .unwrap();
        assert_eq!(list_count(&out), 1);
    }

    // -- FaultyStore mirror for the substrate-error best-effort path.

    struct FaultyStore {
        inner: Arc<dyn PropertyStore>,
        fail_get: AtomicBool,
        fail_list: AtomicBool,
    }
    impl FaultyStore {
        fn new(inner: Arc<dyn PropertyStore>) -> Arc<Self> {
            Arc::new(Self {
                inner,
                fail_get: AtomicBool::new(false),
                fail_list: AtomicBool::new(false),
            })
        }
        fn set_fail_get(&self, v: bool) {
            self.fail_get.store(v, Ordering::SeqCst);
        }
    }
    impl PropertyStore for FaultyStore {
        fn get<'a>(&'a self, key: &'a RecordKey) -> StoreFuture<'a, Snapshot<Record>> {
            if self.fail_get.load(Ordering::SeqCst) {
                return Box::pin(async {
                    Err(StoreError::storage("FaultyStore: injected get error"))
                });
            }
            self.inner.get(key)
        }
        fn list<'a>(
            &'a self,
            namespace: &'a NamespaceName,
        ) -> StoreFuture<'a, Snapshot<Vec<Record>>> {
            if self.fail_list.load(Ordering::SeqCst) {
                return Box::pin(async {
                    Err(StoreError::storage("FaultyStore: injected list error"))
                });
            }
            self.inner.list(namespace)
        }
        fn commit_set<'a>(&'a self, op: SetCommit) -> StoreFuture<'a, (Record, RecordEvent)> {
            self.inner.commit_set(op)
        }
        fn commit_delete<'a>(&'a self, op: DeleteCommit) -> StoreFuture<'a, RecordEvent> {
            self.inner.commit_delete(op)
        }
        fn commit_complete<'a>(
            &'a self,
            op: CompleteCommit,
        ) -> StoreFuture<'a, (Record, RecordEvent)> {
            self.inner.commit_complete(op)
        }
        fn commit_reconcile<'a>(
            &'a self,
            op: ReconcileCommit,
        ) -> StoreFuture<'a, (Record, RecordEvent)> {
            self.inner.commit_reconcile(op)
        }
        fn events_since<'a>(
            &'a self,
            namespace: &'a NamespaceName,
            since_nseq: Nseq,
        ) -> StoreFuture<'a, Vec<RecordEvent>> {
            self.inner.events_since(namespace, since_nseq)
        }
        fn audit_epoch<'a>(&'a self, namespace: &'a NamespaceName) -> StoreFuture<'a, AuditEpoch> {
            self.inner.audit_epoch(namespace)
        }
        fn version_anchor<'a>(
            &'a self,
            key: &'a RecordKey,
        ) -> StoreFuture<'a, Option<::props::Version>> {
            self.inner.version_anchor(key)
        }
    }

    #[tokio::test]
    async fn falls_back_to_legacy_on_substrate_get_error() {
        let inner: Arc<dyn PropertyStore> = Arc::new(MemoryStore::new("maild"));
        let faulty = FaultyStore::new(inner);
        let runtime = Arc::new(Runtime::new(
            "maild",
            crate::props::domains::spec(Hooks::new(crate::props::domains::DomainsHooks::new())),
            faulty.clone() as Arc<dyn PropertyStore>,
        ));
        // Seed first so the namespace is non-empty (list succeeds);
        // then flip the get fault.
        seed(&runtime, "example.com", |_| {}).await;
        faulty.set_fail_get(true);

        let fx = make_db_fixture().await;
        let id = seed_account(&fx.db, "user@example.com");
        let out = identity_get(
            &fx.db,
            runtime,
            &build_aliases_runtime(),
            id,
            serde_json::json!({}),
        )
        .await
        .unwrap();
        // Best-effort: legacy single identity preserves submission UI.
        assert_eq!(list_count(&out), 1);
    }

    #[tokio::test]
    async fn advertises_only_enabled_aliases_for_this_account_with_stable_ids() {
        let domains = build_runtime();
        let aliases = build_aliases_runtime();
        let fx = make_db_fixture().await;
        let id = seed_account(&fx.db, "user@example.com");
        seed(&domains, "example.com", |_| {}).await;
        let before = identity_get(&fx.db, domains.clone(), &aliases, id, serde_json::json!({}))
            .await
            .unwrap();
        seed_alias(&aliases, "mc@example.com", "USER@example.com", true).await;
        seed_alias(&aliases, "off@example.com", "user@example.com", false).await;
        seed_alias(&aliases, "other@example.com", "other@example.com", true).await;
        let out = identity_get(&fx.db, domains.clone(), &aliases, id, serde_json::json!({}))
            .await
            .unwrap();
        let repeated = identity_get(&fx.db, domains, &aliases, id, serde_json::json!({}))
            .await
            .unwrap();
        assert_eq!(out, repeated);
        assert_eq!(list_count(&out), 2);
        assert_eq!(out["list"][0]["id"], id.to_string());
        assert_eq!(out["list"][0]["email"], "user@example.com");
        assert_eq!(out["list"][1]["email"], "mc@example.com");
        assert_ne!(out["list"][1]["id"], out["list"][0]["id"]);
        assert_ne!(out["state"], before["state"]);
        let alias_id = out["list"][1]["id"].as_str().unwrap();
        assert!(alias_id.len() <= 255);
        assert!(
            alias_id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        );
        // Every advertised address passes the same gate as EmailSubmission/set.
        for identity in out["list"].as_array().unwrap() {
            assert!(
                crate::props::aliases::sender_authorized(
                    &aliases,
                    identity["email"].as_str().unwrap(),
                    "user@example.com"
                )
                .await
            );
        }
    }

    #[tokio::test]
    async fn from_line_domain_read_failure_is_temporary() {
        let faulty = FaultyStore::new(Arc::new(MemoryStore::new("maild")));
        let aliases = Arc::new(Runtime::new(
            "maild",
            crate::props::aliases::spec(Hooks::noop()),
            faulty.clone() as Arc<dyn PropertyStore>,
        ));
        let mut fx = make_db_fixture().await;
        let data = b"From: user@other.example\r\n\r\n";
        faulty.fail_list.store(true, Ordering::SeqCst);
        for via in ["jmap", "smtp", "bus"] {
            fx.db.from_line.mode = crate::config::FromLineMode::Log;
            crate::from_line::check(&fx.db, &aliases, "user@example.com", via, data)
                .await
                .unwrap();
            fx.db.from_line.mode = crate::config::FromLineMode::Refuse;
            assert!(matches!(
                crate::from_line::check(&fx.db, &aliases, "user@example.com", via, data).await,
                Err(crate::from_line::Error::Unavailable)
            ));
        }
    }

    #[tokio::test]
    async fn from_line_compares_domains_that_are_no_dns_names() {
        let aliases = Arc::new(Runtime::new(
            "maild",
            crate::props::aliases::spec(Hooks::noop()),
            Arc::new(MemoryStore::new("maild")) as Arc<dyn PropertyStore>,
        ));
        let mut fx = make_db_fixture().await;
        seed_account(&fx.db, "root@[192.0.2.1]");
        seed_account(&fx.db, "user@example.com");
        fx.db.from_line.mode = crate::config::FromLineMode::Refuse;
        let check = |data: &'static [u8]| {
            crate::from_line::check(&fx.db, &aliases, "user@example.com", "jmap", data)
        };
        for foreign in [
            &b"From: user@other.example\r\n\r\n"[..],
            b"From: user@[192.0.2.2]\r\n\r\n",
        ] {
            check(foreign).await.unwrap();
        }
        for ours in [
            &b"From: boss@example.com\r\n\r\n"[..],
            b"From: root@[192.0.2.1]\r\n\r\n",
        ] {
            assert!(matches!(
                check(ours).await,
                Err(crate::from_line::Error::Forbidden(_))
            ));
        }
    }

    #[tokio::test]
    async fn alias_store_faults_never_advertise_an_unverified_sender() {
        let domains = build_runtime();
        let faulty = FaultyStore::new(Arc::new(MemoryStore::new("maild")));
        let aliases = Arc::new(Runtime::new(
            "maild",
            crate::props::aliases::spec(Hooks::noop()),
            faulty.clone() as Arc<dyn PropertyStore>,
        ));
        let fx = make_db_fixture().await;
        let id = seed_account(&fx.db, "user@example.com");
        seed(&domains, "example.com", |_| {}).await;
        seed_alias(&aliases, "mc@example.com", "user@example.com", true).await;
        for fail_list in [false, true] {
            faulty.set_fail_get(true);
            faulty.fail_list.store(fail_list, Ordering::SeqCst);
            let out = identity_get(&fx.db, domains.clone(), &aliases, id, serde_json::json!({}))
                .await
                .unwrap();
            assert_eq!(list_count(&out), 1);
            assert_eq!(out["list"][0]["email"], "user@example.com");
        }
    }
}
