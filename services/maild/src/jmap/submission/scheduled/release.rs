// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::jmap::{AppState, StateChange};
use crate::mailstore::{EmailImport, MailboxRole};
use std::{collections::BTreeMap, time::Duration};

const LATE_MS: i64 = 24 * 3600 * 1000;
const MISSED: &str = "Release time missed by more than 24 hours. Cancel or choose another time.";
const LOCKED: &str =
    "Account was locked at release time. Cancel or choose another time after unlocking.";

#[cfg(test)]
mod alarm_tests;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Released,
    Missed,
    Locked,
    Refused,
    Skipped,
}

struct Pending {
    id: Uuid,
    account: i32,
    due: i64,
    from: String,
    recipients: Vec<String>,
    snapshot: Vec<u8>,
}

async fn due_submission(db: &Db, now: i64, after: Option<(i64, Uuid)>) -> Result<Option<Pending>> {
    let conn = db.conn.clone();
    let (after_due, after_id) =
        after.map_or((i64::MIN, String::new()), |(due, id)| (due, id.to_string()));
    tokio::task::spawn_blocking(move || -> Result<_> {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
        let row = conn
            .query_row(
                "SELECT h.id,h.account_id,h.due_ms,s.envelope_from,s.envelope_to,h.snapshot
             FROM scheduled_submissions h JOIN email_submissions s USING(id)
             WHERE h.phase='held' AND h.hold_reason IS NULL AND h.due_ms<=?1
               AND (h.due_ms,h.id)>(?2,?3)
             ORDER BY h.due_ms,h.id LIMIT 1",
                params![now, after_due, after_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get::<_, String>(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()?;
        row.map(|(id, account, due, from, recipients, snapshot)| {
            Ok(Pending {
                id: id.parse()?,
                account,
                due,
                from,
                recipients: serde_json::from_str(&recipients)?,
                snapshot,
            })
        })
        .transpose()
    })
    .await?
}

struct Routes {
    local: BTreeMap<i32, (String, Vec<String>)>,
    remote: Vec<String>,
}

async fn routes(state: &AppState, pending: &Pending, owner: &str) -> Result<Routes> {
    validate_message(
        &pending.from,
        &pending.recipients,
        pending.snapshot.len(),
        state.db.scheduled_max_size,
    )?;
    authorize(
        &state.aliases_runtime,
        &pending.from,
        &pending.snapshot,
        owner,
    )
    .await?;
    let mut local = BTreeMap::<_, (_, Vec<_>)>::new();
    let mut remote = Vec::new();
    for recipient in &pending.recipients {
        let targets = crate::props::aliases::recipient_accounts(
            &state.aliases_runtime,
            &state.db.conn,
            recipient,
        )
        .await
        .map_err(|error| {
            // Any other error may pass, so the release is tried again.
            if error.is::<crate::props::aliases::NoLocalTargets>() {
                reject(
                    "invalidRecipients",
                    "An envelope recipient can no longer be routed",
                )
                .into()
            } else {
                error
            }
        })?;
        if targets.is_empty() {
            remote.push(recipient.clone());
        }
        for account in targets {
            local
                .entry(account.id)
                .or_insert_with(|| (account.email, Vec::new()))
                .1
                .push(recipient.clone());
        }
    }
    Ok(Routes { local, remote })
}

fn refusal(error: anyhow::Error) -> Result<String> {
    let reason = match error.downcast_ref::<Refusal>() {
        Some(Refusal::Locked) => return Err(error),
        Some(Refusal::Recipient) if error.is::<submission_guard::MissingContacts>() => {
            return Ok(error.to_string());
        }
        Some(Refusal::Recipient) => "An envelope recipient is no longer allowed",
        Some(Refusal::Rate) => "Send rate exceeded at release",
        None => match error.downcast_ref::<Rejected>() {
            Some(Rejected(value)) => value["description"]
                .as_str()
                .unwrap_or("Submission refused"),
            None => return Err(error),
        },
    };
    Ok(reason.into())
}

/// One pass over what is due when it starts, so that new mail can't prolong it.
/// A submission that fails is tried again in the next pass and never holds up
/// the ones behind it.
async fn release_all(
    state: &AppState,
    clock: impl Fn() -> i64 + Copy + Send + 'static,
) -> Result<()> {
    let now = clock();
    let mut after = None;
    let mut failed = None;
    while let Some(pending) = due_submission(&state.db, now, after).await? {
        let id = pending.id;
        after = Some((pending.due, id));
        if let Err(error) = release(state, pending, clock).await {
            tracing::error!(submission=%id, %error, "Scheduled submission wasn't released");
            failed = Some(error);
        }
    }
    failed.map_or(Ok(()), Err)
}

#[cfg(test)]
pub(super) async fn release_due(
    state: &AppState,
    clock: impl Fn() -> i64 + Send + 'static,
) -> Result<Outcome> {
    match due_submission(&state.db, clock(), None).await? {
        Some(pending) => release(state, pending, clock).await,
        None => Ok(Outcome::Skipped),
    }
}

async fn release(
    state: &AppState,
    pending: Pending,
    clock: impl Fn() -> i64 + Send + 'static,
) -> Result<Outcome> {
    let now = clock();
    let account = pending.account;
    let owner = crate::db::account::get_by_id(&state.db.conn, account).await?;
    let Some(owner) = owner else {
        return Ok(Outcome::Skipped);
    };
    let routes = if now - pending.due <= LATE_MS {
        Some(routes(state, &pending, &owner.email).await)
    } else {
        None
    };
    commit_release(state, pending, owner.email, routes, clock).await
}

async fn commit_release(
    state: &AppState,
    pending: Pending,
    owner: String,
    routes: Option<Result<Routes>>,
    clock: impl Fn() -> i64 + Send + 'static,
) -> Result<Outcome> {
    let account = pending.account;
    let (outcome, state_token) = queue::enqueue_transaction(&state.db, move |tx| {
        let now = clock();
        let id = pending.id.to_string();
        let due = pending.due;
        // The write acquires SQLite's writer lock before reading admission
        // state. Stop, account deletion and release contend on the same row.
        let claimed = tx.execute(
            "UPDATE scheduled_submissions SET phase='released'
             WHERE id=?1 AND phase='held' AND hold_reason IS NULL AND due_ms<=?2",
            params![id, now],
        )?;
        if claimed == 0 {
            return Ok(((Outcome::Skipped, None), false));
        }
        let (outcome, queued) = if submission_guard::locked_on(tx, account)? {
            tx.execute(
                "UPDATE scheduled_submissions SET phase='held',hold_reason=?2 WHERE id=?1",
                params![id, LOCKED],
            )?;
            history(tx, &id, "refused", now, due, Some("account locked"))?;
            (Outcome::Locked, false)
        } else if now - due > LATE_MS {
            tx.execute(
                "UPDATE scheduled_submissions SET phase='held',hold_reason=?2 WHERE id=?1",
                params![id, MISSED],
            )?;
            history(tx, &id, "refused", now, due, Some("missed release time"))?;
            (Outcome::Missed, false)
        } else {
            let Some(routes) = routes else {
                // Wall time moved back into the delivery window while we
                // were checking it. Roll the claim back and route afresh.
                tx.execute("UPDATE scheduled_submissions SET phase='held' WHERE id=?1", [&id])?;
                return Ok(((Outcome::Skipped, None), false));
            };
            let still_owner: bool = tx.query_row(
                "SELECT email=?2 FROM accounts WHERE id=?1",
                params![account, owner], |r| r.get(0),
            )?;
            if !still_owner {
                // Renamed since the routes were checked. Check them afresh for
                // the new address, and don't send a notice to the old one.
                tx.execute("UPDATE scheduled_submissions SET phase='held' WHERE id=?1", [&id])?;
                return Ok(((Outcome::Skipped, None), false));
            }
            let checked = routes.and_then(|routes| {
                submission_guard::reserve_on(tx, account, &pending.recipients, now / 1000, 1)?;
                Ok(routes)
            });
            tx.execute("UPDATE email_submissions SET undo_status='final' WHERE id=?1", [&id])?;
            match checked {
                Ok(routes) => {
                    tx.execute(
                        "INSERT INTO scheduled_queue_payloads(id,data,owner_account_id) VALUES(?1,?2,?3)",
                        params![id,pending.snapshot,account],
                    )?;
                    tx.execute(
                        "UPDATE scheduled_submissions SET snapshot=NULL,filing_pending=1 WHERE id=?1",
                        [&id],
                    )?;
                    for (target, (email, recipients)) in routes.local {
                        queue::enqueue_scheduled(tx, &pending.from, &recipients, pending.id, Some((target, &email)))?;
                    }
                    if !routes.remote.is_empty() {
                        queue::enqueue_scheduled(tx, &pending.from, &routes.remote, pending.id, None)?;
                    }
                    history(tx, &id, "released", now, due, None)?;
                    (Outcome::Released, true)
                }
                Err(error) => {
                    let reason = refusal(error)?;
                    tx.execute("UPDATE scheduled_submissions SET phase='refused',snapshot=NULL,hold_reason=?2,filing='' WHERE id=?1",
                        params![id,reason])?;
                    history(tx, &id, "refused", now, due, Some(&reason))?;
                    let notice_id = -tx.last_insert_rowid();
                    let reply = format!("550 5.7.1 {reason}");
                    for recipient in &pending.recipients {
                        queue::record_local(tx, pending.id, recipient, "", None, "bounced", &reply)?;
                    }
                    let notice = format!("{reply} ({} recipients)", pending.recipients.len());
                    tx.execute(
                        "INSERT INTO smtp_ndr_intent(queue_id,recipient,from_addr,error) VALUES(?1,'',?2,?3)",
                        params![notice_id,owner,notice],
                    )?;
                    (Outcome::Refused, true)
                }
            }
        };
        let token = changelog::record_tx(tx, account, KIND, pending.id, "updated")?;
        Ok(((outcome, Some(token)), queued))
    }).await?;
    if let Some(token) = state_token {
        let _ = state
            .state_tx
            .send(StateChange::single(account, KIND.into(), token.to_string()));
    }
    Ok(outcome)
}

struct SentWork {
    id: Uuid,
    account: i32,
    source: ItemId,
    snapshot: Vec<u8>,
    filing: StoredFiling,
}

pub(super) async fn finish_filing(state: &AppState) -> Result<()> {
    let conn = state.db.conn.clone();
    let work = tokio::task::spawn_blocking(move || -> Result<_> {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
        let row = conn
            .query_row(
                "SELECT h.id,h.account_id,s.email_id,p.data,h.filing
             FROM scheduled_submissions h JOIN email_submissions s USING(id)
             JOIN scheduled_queue_payloads p USING(id)
             WHERE h.filing_pending=1 AND h.filing_retry_ms<=?1
             ORDER BY h.filing_retry_ms,h.id LIMIT 1",
                [Utc::now().timestamp_millis()],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get(1)?,
                        r.get::<_, String>(2)?,
                        r.get(3)?,
                        r.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()?;
        row.map(|(id, account, source, snapshot, filing)| {
            Ok(SentWork {
                id: id.parse()?,
                account,
                source: ItemId(source.parse()?),
                snapshot,
                filing: StoredFiling::decode(&filing)?,
            })
        })
        .transpose()
    })
    .await??;
    let Some(work) = work else { return Ok(()) };
    let id = work.id;
    let result = file_sent(state, work).await;
    queue::enqueue_transaction(&state.db, move |tx| {
        match result {
            Ok(()) => {
                let id = id.to_string();
                tx.execute("UPDATE scheduled_submissions SET filing_pending=0,filing='' WHERE id=?1", [&id])?;
                tx.execute(
                    "DELETE FROM scheduled_queue_payloads WHERE id=?1
                     AND NOT EXISTS(SELECT 1 FROM scheduled_queue_links WHERE payload_id=?1)",
                    [&id],
                )?;
            }
            Err(error) => {
                tracing::warn!(submission=%id,%error,"Scheduled submission's Sent filing will retry");
                tx.execute(
                    "UPDATE scheduled_submissions SET filing_retry_ms=?2 WHERE id=?1",
                    params![id.to_string(),Utc::now().timestamp_millis()+60_000],
                )?;
            }
        }
        Ok(((),false))
    }).await
}

async fn file_sent(state: &AppState, work: SentWork) -> Result<()> {
    if matches!(work.filing.action, Filing::None) {
        return Ok(());
    }
    let SentWork {
        id,
        account,
        source,
        snapshot,
        filing: StoredFiling {
            action,
            flags,
            tags,
        },
    } = work;
    let store = state.mailstore.clone();
    let destroy = matches!(action, Filing::Destroy);
    let legacy = matches!(action, Filing::Sent);
    let email = tokio::task::spawn_blocking(move || -> Result<_> {
        let hash = store.put_blob(&snapshot)?;
        let existing = match store.get_email(account, source) {
            Ok(record) if record.blob_hash == hash => Some(record),
            Ok(_) => None,
            Err(error) if error.to_string().starts_with("email not found") => None,
            Err(error) => return Err(error),
        };
        if destroy || (!legacy && existing.is_some()) {
            return Ok(existing.map(|record| record.id));
        }
        let Some(sent) = store.mailbox_by_role(account, MailboxRole::Sent)? else {
            return Ok(None);
        };
        if existing.is_some() {
            let drafts = store.mailbox_by_role(account, MailboxRole::Drafts)?;
            let set = crate::mailstore::account_id_to_setid(account);
            store.with_mail_tx(account, false, &set, |tx| {
                let memberships = tx.item_memberships(&source)?;
                let in_sent = memberships.iter().any(|(id, _, _)| *id == sent);
                let from = memberships
                    .iter()
                    .map(|(id, _, _)| *id)
                    .find(|id| *id != sent && Some(*id) == drafts);
                match (in_sent, from) {
                    (true, Some(from)) => tx.remove_membership(&source, &from)?,
                    (true, None) => {}
                    (false, Some(from)) => {
                        tx.move_item(&source, &from, &sent, mds::Flags(0))?;
                    }
                    (false, None) if !memberships.is_empty() => {
                        tx.add_membership(&source, &sent, mds::Flags(0))?;
                    }
                    (false, None) => return Err(mds::Error::ItemNotFound(source.0.to_string())),
                }
                Ok(())
            })?;
            return Ok(Some(source));
        }
        let message = mail_parser::MessageParser::default()
            .parse(&snapshot)
            .ok_or_else(|| anyhow::anyhow!("Scheduled message snapshot could not be parsed"))?;
        let (item, _) = store.append_delivery(
            account,
            sent,
            EmailImport {
                blob: hash,
                envelope: crate::jmap::email::build_envelope(&message),
                in_reply_to: crate::jmap::email::extract_in_reply_to(&message),
                // A draft that was marked for removal must not take the copy with it.
                flags: mds::Flags(
                    (flags.0 & !(mds::Flags::DRAFT | mds::Flags::DELETED)) | mds::Flags::SEEN,
                ),
                tags,
                received_at: Utc::now().timestamp_millis(),
            },
            Some(crate::mailstore::ScheduledFiling {
                key: id,
                owner: crate::mailstore::FilingOwner::Sent(id),
            }),
            None,
        )?;
        Ok(Some(item))
    })
    .await??;
    let Some(item) = email else { return Ok(()) };
    let args = match action {
        Filing::Update(patch) => json!({"update":{item.0.to_string():patch}}),
        Filing::Destroy => json!({"destroy":[item.0.to_string()]}),
        Filing::Sent | Filing::None => return Ok(()),
    };
    let result = crate::jmap::email::set(
        &state.db,
        &state.mailstore,
        &state.domains_runtime,
        account,
        args,
        &state.classifier,
    )
    .await?;
    if !result["notUpdated"].is_null() || !result["notDestroyed"].is_null() {
        tracing::warn!(submission=%id, "Scheduled submission's Email/set action was refused");
    }
    Ok(())
}

async fn next_work(db: &Db) -> Result<(Option<i64>, Option<i64>)> {
    let conn = db.conn.clone();
    tokio::task::spawn_blocking(move || -> Result<_> {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(conn.query_row(
            "SELECT (SELECT MIN(due_ms) FROM scheduled_submissions WHERE phase='held' AND hold_reason IS NULL),
                    (SELECT MIN(filing_retry_ms) FROM scheduled_submissions WHERE filing_pending=1)",
            [], |r| Ok((r.get(0)?,r.get(1)?)),
        )?)
    }).await?
}

pub(crate) fn spawn(state: Arc<AppState>) -> Result<tokio::task::JoinHandle<()>> {
    let timer = RealtimeTimer::new()?;
    Ok(tokio::spawn(async move {
        let mut alarms = alarms::Pass::default();
        loop {
            if let Err(error) = run_step(&state, &timer, &mut alarms).await {
                tracing::error!(%error,"Scheduled submission work will retry");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }))
}

async fn send_step(state: &AppState) -> Result<Option<i64>> {
    let (next, filing) = next_work(&state.db).await?;
    let now = Utc::now().timestamp_millis();
    let filing_due = filing.is_some_and(|due| due <= now);
    // Neither filing nor release, failing or never done, prevents the other.
    if next.is_some_and(|due| due <= now) {
        let released = release_all(state, || Utc::now().timestamp_millis()).await;
        if filing_due {
            finish_filing(state).await?;
        }
        return released.map(|()| Some(super::AT_ONCE));
    }
    if filing_due {
        finish_filing(state).await?;
        return Ok(Some(super::AT_ONCE));
    }
    Ok(next.into_iter().chain(filing).min())
}

async fn run_step(
    state: &AppState,
    timer: &RealtimeTimer,
    alarms: &mut alarms::Pass,
) -> Result<()> {
    let now = Utc::now().timestamp_millis();
    let (mail, alarm) = tokio::join!(send_step(state), alarms.step(state, now));
    let next = mail?.into_iter().chain(alarm).min();
    if next.is_some_and(|due| due <= Utc::now().timestamp_millis()) {
        return Ok(());
    }
    let due = next.unwrap_or_else(|| Utc::now().timestamp_millis() + super::A_YEAR);
    if timer.arm(due)? {
        return Ok(());
    }
    tokio::select! {
        result = timer.wait(due) => result?,
        _ = state.db.scheduled_wake.notified() => {},
    }
    Ok(())
}

// Linux absolute realtime timers wake on clock steps and include suspended
// time. Re-read UTC before committing a claim even after a timer wake.
#[cfg(target_os = "linux")]
struct RealtimeTimer(tokio::io::unix::AsyncFd<std::os::fd::OwnedFd>);

#[cfg(target_os = "linux")]
impl RealtimeTimer {
    fn new() -> std::io::Result<Self> {
        use std::os::fd::FromRawFd;
        // SAFETY: on success timerfd_create returns a new owned descriptor.
        let fd = unsafe {
            libc::timerfd_create(libc::CLOCK_REALTIME, libc::TFD_CLOEXEC | libc::TFD_NONBLOCK)
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: fd is open and unowned. AsyncFd owns it until deregistration.
        let owned = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
        // SAFETY: the private timer only borrows this descriptor for timer I/O.
        unsafe { tokio::io::unix::AsyncFd::register(owned) }
            .map(Self)
            .map_err(std::io::Error::from)
    }

    /// `true` when the clock was set since the last time: look again first.
    fn arm(&self, due: i64) -> std::io::Result<bool> {
        use std::os::fd::AsRawFd;
        let time = libc::itimerspec {
            it_interval: libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            it_value: libc::timespec {
                tv_sec: (due / 1000) as libc::time_t,
                tv_nsec: ((due % 1000) * 1_000_000) as libc::c_long,
            },
        };
        // SAFETY: time is initialised and the descriptor belongs to self.
        let rc = unsafe {
            libc::timerfd_settime(
                self.0.get_ref().as_raw_fd(),
                libc::TFD_TIMER_ABSTIME | libc::TFD_TIMER_CANCEL_ON_SET,
                &time,
                std::ptr::null_mut(),
            )
        };
        if rc < 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ECANCELED) {
                return Err(error);
            }
            // The new deadline is armed even if the prior timer was canceled.
            return Ok(true);
        }
        Ok(false)
    }

    async fn wait(&self, _due: i64) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        self.0
            .async_io(tokio::io::Interest::READABLE, |fd| {
                let mut expirations = 0u64;
                // SAFETY: owned fd, writable buffer of the required eight bytes.
                let rc =
                    unsafe { libc::read(fd.as_raw_fd(), (&mut expirations as *mut u64).cast(), 8) };
                if rc < 0 {
                    let error = std::io::Error::last_os_error();
                    if error.raw_os_error() != Some(libc::ECANCELED) {
                        return Err(error);
                    }
                }
                Ok(())
            })
            .await
    }
}

#[cfg(test)]
#[tokio::test]
async fn account_locked_after_routing_stays_held() {
    use super::tests::{draft, fixture, hold, request};

    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let (_, due) = hold(state, request(draft(state), "300", &["bob@example.com"])).await;
    let pending = due_submission(&state.db, due, None).await.unwrap().unwrap();
    let owner = "alice@example.com";
    let routed = routes(state, &pending, owner).await.unwrap();
    assert!(!routed.local.is_empty());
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
    assert_eq!(
        commit_release(state, pending, owner.into(), Some(Ok(routed)), move || due)
            .await
            .unwrap(),
        Outcome::Locked
    );
    assert!(
        due_submission(&state.db, due, None)
            .await
            .unwrap()
            .is_none()
    );
    let conn = state.db.conn.lock().unwrap();
    assert_eq!(
        conn.query_row(
            "SELECT phase,hold_reason FROM scheduled_submissions",
            [],
            |row| { Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)) }
        )
        .unwrap(),
        ("held".into(), LOCKED.into())
    );
    assert_eq!(
        conn.query_row("SELECT count(*) FROM smtp_queue", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[cfg(test)]
#[tokio::test]
async fn account_renamed_after_routing_is_checked_again_for_the_new_address() {
    use super::tests::{draft, fixture, hold, request};

    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let (_, due) = hold(state, request(draft(state), "300", &["bob@example.com"])).await;
    let pending = due_submission(&state.db, due, None).await.unwrap().unwrap();
    let routed = routes(state, &pending, "alice@example.com").await.unwrap();
    let rename = |email: &str| {
        state
            .db
            .conn
            .lock()
            .unwrap()
            .execute("UPDATE accounts SET email=?1 WHERE id=1", [email])
            .unwrap();
    };
    rename("new@example.com");
    let outcome = commit_release(
        state,
        pending,
        "alice@example.com".into(),
        Some(Ok(routed)),
        move || due,
    )
    .await
    .unwrap();
    assert_eq!(outcome, Outcome::Skipped);
    assert_eq!(phases(state)[0].1, "held");
    let notices: i64 = state
        .db
        .conn
        .lock()
        .unwrap()
        .query_row("SELECT count(*) FROM smtp_ndr_intent", [], |row| row.get(0))
        .unwrap();
    assert_eq!(notices, 0);
    rename("alice@example.com");
    let pending = due_submission(&state.db, due, None).await.unwrap().unwrap();
    assert_eq!(
        release(state, pending, move || due).await.unwrap(),
        Outcome::Released
    );
}

#[cfg(test)]
fn phases(state: &AppState) -> Vec<(String, String)> {
    let conn = state.db.conn.lock().unwrap();
    let mut query = conn
        .prepare("SELECT id,phase FROM scheduled_submissions ORDER BY due_ms")
        .unwrap();
    query
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[cfg(test)]
#[tokio::test]
async fn a_failing_release_does_not_hold_up_the_ones_behind_it() {
    use super::tests::{draft, fixture, hold, request};

    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let source = draft(state);
    let (first, _) = hold(state, request(source, "300", &["bob@example.com"])).await;
    let (second, due) = hold(state, request(source, "600", &["bob@example.com"])).await;
    let sql = |sql: &str| state.db.conn.lock().unwrap().execute_batch(sql).unwrap();
    sql(&format!(
        "CREATE TRIGGER fail_first BEFORE UPDATE ON scheduled_submissions
         WHEN NEW.id='{first}' AND NEW.phase='released'
         BEGIN SELECT RAISE(ABORT,'test interruption'); END"
    ));
    assert!(release_all(state, move || due).await.is_err());
    assert_eq!(
        phases(state),
        [
            (first.clone(), "held".into()),
            (second.clone(), "released".into())
        ]
    );
    // It isn't lost: the next pass sends it once the fault is gone.
    sql("DROP TRIGGER fail_first");
    release_all(state, move || due).await.unwrap();
    assert_eq!(
        phases(state),
        [(first, "released".into()), (second, "released".into())]
    );
}

#[cfg(test)]
#[tokio::test]
async fn an_alias_without_a_mailbox_refuses_only_its_own_mail() {
    use super::tests::{draft, fixture, hold, request};
    use ::props::record::{Actor, RecordKey, Version};
    use ::props::runtime::SetOpts;
    use ::props::store::MergeMode;
    use ::props::value::PropValue;

    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let opts = || SetOpts {
        expected_version: Some(Version::zero()),
        merge: MergeMode::Replace,
        actor: Actor::service("test").unwrap(),
        cause: None,
        ts_ms: 0,
    };
    let object = |fields: [(&str, &str); 2]| {
        PropValue::Object(
            fields
                .map(|(key, value)| (key.to_owned(), PropValue::String(value.into())))
                .into(),
        )
    };
    let (carol, alias) = ("carol@example.com", "sales@example.com");
    built
        .accounts_runtime()
        .set(
            RecordKey::collection(crate::props::accounts::namespace_name(), carol),
            object([("email", carol), ("password", "x")]),
            opts(),
        )
        .await
        .unwrap();
    state
        .aliases_runtime
        .set(
            RecordKey::collection(crate::props::aliases::namespace_name(), alias),
            object([("address", alias), ("target", carol)]),
            opts(),
        )
        .await
        .unwrap();
    let source = draft(state);
    let (first, _) = hold(state, request(source, "300", &[alias])).await;
    let (second, due) = hold(state, request(source, "600", &["bob@example.com"])).await;
    state
        .db
        .conn
        .lock()
        .unwrap()
        .execute("DELETE FROM accounts WHERE email=?1", [carol])
        .unwrap();
    release_all(state, move || due).await.unwrap();
    assert_eq!(
        phases(state),
        [(first, "refused".into()), (second, "released".into())]
    );
    let notices: i64 = state
        .db
        .conn
        .lock()
        .unwrap()
        .query_row("SELECT count(*) FROM smtp_ndr_intent", [], |row| row.get(0))
        .unwrap();
    assert_eq!(notices, 1);
}

#[cfg(test)]
#[tokio::test(start_paused = true)]
async fn idle_scheduler_waits_only_for_a_change() {
    let (_dir, built) = super::tests::fixture().await;
    let timer = RealtimeTimer::new().unwrap();
    let state = built.app_state.clone();
    // The explicit step owns the wake below, so stop the runtime's task first.
    drop(built);
    let mut alarms = alarms::Pass::default();
    let step = run_step(&state, &timer, &mut alarms);
    tokio::pin!(step);
    assert!(
        tokio::time::timeout(Duration::from_secs(61), &mut step)
            .await
            .is_err()
    );
    state.db.scheduled_wake.notify_one();
    tokio::time::timeout(Duration::from_secs(1), step)
        .await
        .unwrap()
        .unwrap();
}

#[cfg(all(test, target_os = "linux"))]
#[tokio::test]
async fn idle_scheduler_keeps_only_the_watch_for_a_clock_change() {
    use std::os::fd::AsRawFd;

    let (_dir, built) = super::tests::fixture().await;
    let state = built.app_state.clone();
    drop(built);
    let timer = RealtimeTimer::new().unwrap();
    timer.arm(Utc::now().timestamp_millis() + 60_000).unwrap();
    state.db.scheduled_wake.notify_one();
    run_step(&state, &timer, &mut alarms::Pass::default())
        .await
        .unwrap();

    let mut spec = std::mem::MaybeUninit::<libc::itimerspec>::uninit();
    // SAFETY: the descriptor is owned by timer and spec is writable.
    assert_eq!(
        unsafe { libc::timerfd_gettime(timer.0.get_ref().as_raw_fd(), spec.as_mut_ptr()) },
        0
    );
    // SAFETY: timerfd_gettime succeeded and filled spec.
    let remaining = unsafe { spec.assume_init() }.it_value;
    assert!(remaining.tv_sec > 364 * 86_400);
}

#[cfg(not(target_os = "linux"))]
struct RealtimeTimer;

#[cfg(not(target_os = "linux"))]
impl RealtimeTimer {
    fn new() -> std::io::Result<Self> {
        Ok(Self)
    }
    fn arm(&self, _due: i64) -> std::io::Result<bool> {
        Ok(false)
    }
    async fn wait(&self, due: i64) -> std::io::Result<()> {
        tokio::time::sleep(Duration::from_millis(
            due.saturating_sub(Utc::now().timestamp_millis()).max(0) as u64,
        ))
        .await;
        Ok(())
    }
}
