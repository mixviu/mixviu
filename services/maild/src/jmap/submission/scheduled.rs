// SPDX-License-Identifier: MIT OR Apache-2.0

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

use anyhow::Result;
use datetime::{DateTime, SecondsFormat, Utc};
use mds::ItemId;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::key::{self, Creation, InvalidKey, Key};
use crate::db::{Db, changelog};
use crate::mailstore::{MailStore, SqliteMailStore};
use crate::smtp::{envelope::valid_address, queue};
use crate::submission_guard::{self, Refusal};

mod alarms;
mod release;
/// There is more to do now, whatever the clock has become since.
const AT_ONCE: i64 = 0;
/// With nothing to do the timer still tells of a clock that was set.
const A_YEAR: i64 = 365 * 86_400_000;
pub(crate) use release::spawn;
#[cfg(test)]
pub(in crate::jmap) mod tests;

const KIND: &str = "EmailSubmission";
pub(crate) const MAX_DELAY: i64 = 365 * 24 * 3600;
const MAX_HELD: i64 = 200;
const MAX_STOPPED: i64 = 200;
const MAX_RECIPIENTS: usize = 1000;
// Each author costs a look at the aliases, now and again at the release.
const MAX_AUTHORS: usize = 32;
const MAX_SCHEDULED_BYTES: i64 = 250 * 1024 * 1024;
const MAX_FILTER_TERMS: usize = 64;
const MAX_SORT_FIELDS: usize = 3;
const MAX_FILING_PATCH_BYTES: usize = 64 * 1024;

pub(crate) async fn operator_status(db: &Db, after: Option<i64>, limit: i64) -> Result<Value> {
    let conn = db.conn.clone();
    tokio::task::spawn_blocking(move || -> Result<_> {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
        let tx = conn.unchecked_transaction()?;
        let (held, next): (i64, Option<i64>) = tx.query_row(
            "SELECT count(*), MIN(CASE WHEN hold_reason IS NULL THEN due_ms END)
             FROM scheduled_submissions WHERE phase='held'",
            [], |r| Ok((r.get(0)?,r.get(1)?)),
        )?;
        let order = if after.is_some() { "ASC" } else { "DESC" };
        let history = tx.prepare(&format!(
            "SELECT seq,id,action,at_ms,due_ms,reason FROM scheduled_submission_history
             WHERE seq>?1 ORDER BY seq {order} LIMIT ?2"
        ))?.query_map(params![after.unwrap_or(0),limit], |r| {
            Ok(json!({"seq":r.get::<_,i64>(0)?,"id":r.get::<_,String>(1)?,"action":r.get::<_,String>(2)?,
                "at":utc_date(r.get(3)?),"sendAt":utc_date(r.get(4)?),"reason":r.get::<_,Option<String>>(5)?}))
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({"held":held,"nextSendAt":next.map(utc_date),"history":history}))
    }).await?
}

pub(crate) fn utc_date(ms: i64) -> String {
    DateTime::from_timestamp_millis(ms)
        .expect("valid submission time")
        .to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

fn parameters(obj: &Value) -> &Value {
    &obj["envelope"]["mailFrom"]["parameters"]
}

pub(in crate::jmap) fn requests_hold(obj: &Value) -> bool {
    parameters(obj).as_object().is_some_and(|map| {
        map.keys()
            .any(|key| key.eq_ignore_ascii_case("HOLDUNTIL") || key.eq_ignore_ascii_case("HOLDFOR"))
    })
}

fn instant(value: &str) -> Option<i64> {
    let date = DateTime::parse_from_rfc3339(value).ok()?;
    let ms = date.timestamp_millis();
    let lower = DateTime::from_timestamp_millis(ms)?;
    Some(ms + i64::from(date.with_timezone(&Utc) > lower))
}

fn due_time(obj: &Value, now: i64) -> Option<(i64, Value)> {
    let map = parameters(obj).as_object()?;
    let mut hold = None;
    for (key, value) in map {
        let until = key.eq_ignore_ascii_case("HOLDUNTIL");
        if !until && !key.eq_ignore_ascii_case("HOLDFOR") {
            continue;
        }
        if hold.is_some() {
            return None;
        }
        let value = value.as_str()?;
        let due = if until {
            // The text is stored, and RFC 3339 allows any number of decimals.
            if value.len() > 40 || !value.ends_with('Z') || value.as_bytes().get(10) != Some(&b'T')
            {
                return None;
            }
            instant(value)?
        } else {
            if value.len() > 9
                || value.starts_with('0')
                || !value.bytes().all(|byte| byte.is_ascii_digit())
            {
                return None;
            }
            now + value.parse::<i64>().ok()? * 1000
        };
        if !(now + 1..=now + MAX_DELAY * 1000).contains(&due) {
            return None;
        }
        let key = if until { "HOLDUNTIL" } else { "HOLDFOR" };
        hold = Some((due, json!({key: value})));
    }
    hold
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(in crate::jmap) enum Filing {
    Sent,
    Update(Value),
    Destroy,
    None,
}

/// Sender-only metadata kept alongside the filing action, outside the message.
#[derive(Deserialize, Serialize)]
struct StoredFiling {
    action: Filing,
    flags: mds::Flags,
    tags: mds::Tags,
}

impl StoredFiling {
    fn capture(action: Filing, record: crate::mailstore::EmailRecord) -> Self {
        Self {
            action,
            flags: record.keywords,
            tags: record.tags,
        }
    }

    fn decode(json: &str) -> serde_json::Result<Self> {
        // Older holds stored just the action, including any Update patch.
        serde_json::from_str(json).or_else(|_| {
            Ok(Self {
                action: serde_json::from_str(json)?,
                flags: mds::Flags(0),
                tags: mds::Tags::new(),
            })
        })
    }
}

pub(in crate::jmap) fn filing(args: &Value, key: &str) -> Filing {
    let reference = format!("#{key}");
    if args["onSuccessDestroyEmail"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|id| id == &reference))
    {
        return Filing::Destroy;
    }
    if let Some(patch) = args["onSuccessUpdateEmail"].get(reference) {
        return Filing::Update(patch.clone());
    }
    if args["onSuccessDestroyEmail"].is_null() && args["onSuccessUpdateEmail"].is_null() {
        Filing::Sent
    } else {
        Filing::None
    }
}

#[derive(Debug)]
struct Rejected(Value);

impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
impl std::error::Error for Rejected {}

#[derive(Debug)]
struct CancelFailed(Uuid, Value);

impl std::fmt::Display for CancelFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Original submission could not be canceled")
    }
}

impl std::error::Error for CancelFailed {}

fn reject(kind: &str, description: &str) -> Rejected {
    Rejected(json!({"type":kind,"description":description}))
}

fn invalid_time() -> Rejected {
    Rejected(json!({
        "type":"invalidProperties",
        "description":"Use one HOLDFOR or HOLDUNTIL parameter, from now to 365 days ahead",
        "properties":["envelope/mailFrom/parameters"]
    }))
}

struct Hold {
    key: Key,
    id: Uuid,
    email: Uuid,
    identity: String,
    thread: String,
    from: String,
    owner: String,
    recipients: Vec<String>,
    snapshot: Vec<u8>,
    summary: crate::db::item::MailSummary,
    due: i64,
    parameters: Value,
    filing: StoredFiling,
}

#[derive(Deserialize)]
struct Envelope {
    #[serde(rename = "mailFrom")]
    from: Address,
    #[serde(rename = "rcptTo")]
    to: Vec<Address>,
}

#[derive(Deserialize)]
struct Address {
    email: String,
}

fn validate_message(from: &str, recipients: &[String], size: usize, max: usize) -> Result<()> {
    if !valid_address(from, false) {
        return Err(reject("forbiddenMailFrom", "Invalid envelope sender").into());
    }
    if recipients.is_empty() {
        return Err(reject("noRecipients", "The envelope has no recipients").into());
    }
    if recipients.len() > MAX_RECIPIENTS {
        return Err(Rejected(json!({
            "type":"tooManyRecipients","description":"Too many envelope recipients",
            "maxRecipients":MAX_RECIPIENTS
        }))
        .into());
    }
    let invalid: Vec<_> = recipients
        .iter()
        .filter(|addr| !valid_address(addr, false))
        .collect();
    if !invalid.is_empty() {
        return Err(Rejected(json!({
            "type":"invalidRecipients","description":"Invalid envelope recipients",
            "invalidRecipients":invalid
        }))
        .into());
    }
    if size > max {
        return Err(Rejected(json!({
            "type":"tooLarge","description":"Message exceeds the size limit","maxSize":max
        }))
        .into());
    }
    Ok(())
}

async fn authorize(
    aliases: &Arc<::props::Runtime>,
    from: &str,
    snapshot: &[u8],
    account: &str,
) -> Result<crate::db::item::MailSummary> {
    if !crate::props::aliases::sender_authorized(aliases, from, account).await {
        return Err(reject(
            "forbiddenMailFrom",
            "Envelope sender is no longer authorised for this account",
        )
        .into());
    }
    let message = mail_parser::MessageParser::default()
        .parse(snapshot)
        .ok_or_else(|| reject("invalidEmail", "Message could not be parsed"))?;
    let mut authors = crate::jmap::email::collect_envelope_addresses(message.from());
    authors.sort_unstable();
    authors.dedup();
    if authors.len() > MAX_AUTHORS {
        return Err(reject("forbiddenFrom", "Message has too many From addresses").into());
    }
    if authors.is_empty() {
        return Err(reject("forbiddenFrom", "Message has no From address").into());
    }
    for author in authors {
        if !crate::props::aliases::sender_authorized(aliases, &author, account).await {
            return Err(reject(
                "forbiddenFrom",
                "From header is no longer authorised for this account",
            )
            .into());
        }
    }
    Ok(crate::db::item::MailSummary::for_hold(&message))
}

async fn prepare(
    db: &Db,
    store: &Arc<SqliteMailStore>,
    aliases: &Arc<::props::Runtime>,
    account: i32,
    obj: &Value,
    filing: Filing,
    replacement: Option<Uuid>,
    now: i64,
) -> Result<Hold> {
    let (due, parameters) = due_time(obj, now).ok_or_else(invalid_time)?;
    let envelope: Envelope = serde_json::from_value(obj["envelope"].clone())
        .map_err(|_| reject("invalidProperties", "A complete envelope is required"))?;
    let email: Uuid = obj["emailId"]
        .as_str()
        .and_then(|id| id.parse().ok())
        .ok_or_else(|| reject("invalidProperties", "A valid emailId is required"))?;
    let previous = if let Some(id) = replacement {
        let conn = db.conn.clone();
        let source = tokio::task::spawn_blocking(move || -> Result<_> {
            let conn = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
            Ok(conn
                .query_row(
                    "SELECT h.thread_id,h.snapshot,h.filing FROM scheduled_submissions h
                 JOIN email_submissions s USING(id)
                 WHERE h.id=?1 AND h.account_id=?2 AND h.phase='held' AND s.email_id=?3",
                    params![id.to_string(), account, email.to_string()],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, Vec<u8>>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    },
                )
                .optional()?)
        })
        .await??;
        let Some((thread, snapshot, previous)) = source else {
            return Err(reject(
                "invalidProperties",
                "Replacement must name the original held email",
            )
            .into());
        };
        Some((thread, snapshot, StoredFiling::decode(&previous)?))
    } else {
        None
    };
    let store = store.clone();
    let (thread, snapshot, filing) = tokio::task::spawn_blocking(move || -> Result<_> {
        let item = ItemId(email);
        if let Some((thread, snapshot, mut saved)) = previous {
            if !matches!(filing, Filing::Sent) {
                saved.action = filing;
            }
            // Rescheduling still works if only the held snapshot survives.
            match store.get_email(account, item) {
                Ok(record) => saved = StoredFiling::capture(saved.action, record),
                Err(e) if e.to_string().starts_with("email not found") => {}
                Err(e) => return Err(e),
            }
            return Ok((thread, snapshot, saved));
        }
        if store.is_chat_item(account, item)? {
            return Err(reject("forbiddenToSend", &super::ChatSubmission.to_string()).into());
        }
        let record = store
            .get_email(account, item)
            .map_err(|_| reject("invalidProperties", "Email does not exist in this account"))?;
        let thread = store
            .thread_for_email(account, item)?
            .map(|id| id.to_string())
            .unwrap_or_default();
        let snapshot = store.read_blob(record.blob_hash)?;
        Ok((thread, snapshot, StoredFiling::capture(filing, record)))
    })
    .await??;
    if let Filing::Update(patch) = &filing.action
        && serde_json::to_vec(patch)?.len() > MAX_FILING_PATCH_BYTES
    {
        return Err(reject(
            "invalidProperties",
            "Scheduled onSuccessUpdateEmail patch exceeds 64 KiB",
        )
        .into());
    }
    let from = envelope.from.email;
    let mut seen = BTreeSet::new();
    let recipients: Vec<_> = envelope
        .to
        .into_iter()
        .map(|addr| addr.email)
        .filter(|addr| seen.insert(addr.clone()))
        .collect();
    validate_message(&from, &recipients, snapshot.len(), db.scheduled_max_size)?;
    let owner = crate::db::account::get_by_id(&db.conn, account)
        .await?
        .ok_or_else(|| reject("forbiddenToSend", "Submitting account no longer exists"))?;
    let summary = authorize(aliases, &from, &snapshot, &owner.email).await?;
    let identity = obj["identityId"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| account.to_string());
    let primary = account.to_string();
    let alias = format!(
        "{account}-alias-{}",
        blake3::hash(crate::props::aliases::canon(&from).as_bytes()).to_hex()
    );
    if identity != primary && identity != alias {
        return Err(reject(
            "invalidProperties",
            "Identity does not match this account or sender",
        )
        .into());
    }
    Ok(Hold {
        key: Key::default(),
        id: Uuid::new_v4(),
        email,
        identity,
        thread,
        from,
        owner: owner.email,
        recipients,
        snapshot,
        summary,
        due,
        parameters,
        filing,
    })
}

fn query_error(kind: &str, message: &str) -> anyhow::Error {
    super::JmapMethodError {
        error_type: kind.into(),
        description: Some(message.into()),
    }
    .into()
}

fn filter_sql(
    filter: &Value,
    binds: &mut Vec<rusqlite::types::Value>,
    depth: usize,
    remaining: &mut usize,
    remaining_ids: &mut usize,
) -> Result<String> {
    let invalid = || query_error("invalidArguments", "Malformed EmailSubmission filter");
    let terms = filter
        .as_object()
        .filter(|fields| !fields.contains_key("operator"))
        .map_or(1, |fields| fields.len().max(1));
    *remaining = remaining.checked_sub(terms).ok_or_else(|| {
        query_error(
            "unsupportedFilter",
            "EmailSubmission filter is limited to 64 terms",
        )
    })?;
    if filter.is_null() {
        return Ok("1".into());
    }
    anyhow::ensure!(depth < 16, invalid());
    let fields = filter.as_object().ok_or_else(invalid)?;
    if let Some(operator) = fields.get("operator") {
        let children = filter["conditions"]
            .as_array()
            .filter(|children| !children.is_empty())
            .ok_or_else(invalid)?;
        let children = children
            .iter()
            .map(|child| filter_sql(child, binds, depth + 1, remaining, remaining_ids))
            .collect::<Result<Vec<_>>>()?;
        let predicate = match operator.as_str() {
            Some("AND") => children.join(" AND "),
            Some("OR") => children.join(" OR "),
            Some("NOT") => format!("NOT ({})", children.join(" OR ")),
            _ => return Err(invalid()),
        };
        return Ok(format!("({predicate})"));
    }
    let mut conditions = Vec::new();
    for (key, value) in fields {
        let condition = match key.as_str() {
            "undoStatus" => {
                binds.push(value.as_str().ok_or_else(invalid)?.to_owned().into());
                "s.undo_status=?".to_owned()
            }
            "before" | "after" => {
                let at = value.as_str().and_then(instant).ok_or_else(invalid)?;
                binds.push(at.into());
                let operator = if key == "before" { "<" } else { ">=" };
                format!("COALESCE(h.due_ms,unixepoch(s.send_at)*1000){operator}?")
            }
            "emailIds" | "identityIds" | "threadIds" => {
                let ids = value
                    .as_array()
                    .filter(|ids| ids.iter().all(Value::is_string))
                    .ok_or_else(invalid)?;
                *remaining_ids = remaining_ids.checked_sub(ids.len()).ok_or_else(|| {
                    query_error(
                        "unsupportedFilter",
                        "EmailSubmission filter has too many IDs",
                    )
                })?;
                binds.push(serde_json::to_string(ids)?.into());
                let column = match key.as_str() {
                    "emailIds" => "s.email_id",
                    "identityIds" => "COALESCE(s.identity_id,CAST(s.account_id AS TEXT))",
                    _ => "h.thread_id",
                };
                format!("COALESCE({column} IN (SELECT value FROM json_each(?)),0)")
            }
            _ => {
                return Err(query_error(
                    "unsupportedFilter",
                    "Unknown EmailSubmission filter property",
                ));
            }
        };
        conditions.push(condition);
    }
    Ok(if conditions.is_empty() {
        "1".into()
    } else {
        format!("({})", conditions.join(" AND "))
    })
}

pub(crate) async fn query(db: &Db, account: i32, args: Value) -> Result<Value> {
    let mut binds = vec![i64::from(account).into()];
    let mut remaining = MAX_FILTER_TERMS;
    let mut remaining_ids = crate::jmap::MAX_OBJECTS_PER_CALL;
    let predicate = filter_sql(
        &args["filter"],
        &mut binds,
        0,
        &mut remaining,
        &mut remaining_ids,
    )?;
    let mut sort = Vec::new();
    if !args["sort"].is_null() {
        let comparators = args["sort"]
            .as_array()
            .ok_or_else(|| query_error("invalidArguments", "sort must be an array"))?;
        if comparators.len() > MAX_SORT_FIELDS {
            return Err(query_error(
                "unsupportedSort",
                "EmailSubmission sort is limited to three fields",
            ));
        }
        for comparator in comparators {
            let column = match comparator["property"].as_str() {
                Some("emailId") => "s.email_id",
                Some("threadId") => "h.thread_id",
                Some("sentAt" | "sendAt") => "COALESCE(h.due_ms,unixepoch(s.send_at)*1000)",
                _ => {
                    return Err(query_error(
                        "unsupportedSort",
                        "Unknown EmailSubmission sort property",
                    ));
                }
            };
            if !comparator["collation"].is_null() {
                return Err(query_error(
                    "unsupportedSort",
                    "EmailSubmission sort uses its default collation",
                ));
            }
            let direction = if comparator["isAscending"] == false {
                "DESC"
            } else {
                "ASC"
            };
            sort.push(format!("{column} {direction}"));
        }
    }
    if sort.is_empty() {
        sort.push("COALESCE(h.due_ms,unixepoch(s.send_at)*1000) DESC".into());
    }
    sort.push("s.id ASC".into());
    let order = sort.join(",");
    let conn = db.conn.clone();
    tokio::task::spawn_blocking(move || -> Result<_> {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
        let tx = conn.unchecked_transaction()?;
        let from = format!("FROM email_submissions s LEFT JOIN scheduled_submissions h USING(id)
            WHERE s.account_id=? AND {predicate}");
        let total: i64 = tx.query_row(&format!("SELECT count(*) {from}"), rusqlite::params_from_iter(&binds), |r| r.get(0))?;
        let pos = if let Some(anchor) = args["anchor"].as_str() {
            let sql = format!("SELECT pos FROM (SELECT s.id,row_number() OVER (ORDER BY {order})-1 AS pos {from}) WHERE id=?");
            let mut values = binds.clone();
            values.push(anchor.to_owned().into());
            let position: i64 = tx.query_row(&sql, rusqlite::params_from_iter(&values), |r| r.get(0))
                .optional()?.ok_or_else(|| query_error("anchorNotFound","EmailSubmission anchor is outside this query"))?;
            position.saturating_add(args["anchorOffset"].as_i64().unwrap_or(0))
        } else {
            let position = args["position"].as_i64().unwrap_or(0);
            if position < 0 { total.saturating_add(position) } else { position }
        }.clamp(0, total);
        let limit = args["limit"].as_u64().unwrap_or(1000).min(1000) as i64;
        binds.extend([limit.into(), pos.into()]);
        let ids = tx.prepare(&format!("SELECT s.id {from} ORDER BY {order} LIMIT ? OFFSET ?"))?
            .query_map(rusqlite::params_from_iter(&binds), |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({"accountId":account.to_string(),"queryState":changelog::current_state_conn(&tx,account,KIND)?,
            "canCalculateChanges":false,"position":pos,"ids":ids,"total":total}))
    }).await?
}

fn history(
    tx: &Connection,
    id: &str,
    action: &str,
    now: i64,
    due: i64,
    reason: Option<&str>,
) -> Result<()> {
    tx.execute(
        "INSERT INTO scheduled_submission_history(id,action,at_ms,due_ms,reason) VALUES(?1,?2,?3,?4,?5)",
        params![id, action, now, due, reason],
    )?;
    Ok(())
}

fn change(tx: &Connection, account: i32, id: Uuid, operation: &str) -> Result<i64> {
    Ok(changelog::record_tx(tx, account, KIND, id, operation)?)
}

fn cancel_status(tx: &Connection, account: i32, id: &str) -> Result<Option<String>> {
    Ok(tx
        .query_row(
            "SELECT undo_status FROM email_submissions WHERE account_id=?1 AND id=?2",
            params![account, id],
            |r| r.get(0),
        )
        .optional()?)
}

fn cancel(tx: &Connection, account: i32, id: Uuid, now: i64) -> Result<i64> {
    let key = id.to_string();
    let due = tx.query_row(
        "UPDATE scheduled_submissions SET phase='stopped', snapshot=NULL, hold_reason=NULL, filing=''
         WHERE id=?1 AND account_id=?2 AND phase='held' RETURNING due_ms",
        params![key, account],
        |r| r.get(0),
    )?;
    tx.execute(
        "UPDATE email_submissions SET undo_status='canceled' WHERE id=?1",
        [&key],
    )?;
    history(tx, &key, "stopped", now, due, None)?;
    drop_old_stops(tx, account)?;
    // Last, so that the returned state covers the removals as well.
    change(tx, account, id, "updated")
}

/// A stop frees a place among the held submissions but leaves its envelope.
/// Keep only the newest ones, so that holding and stopping can't grow without
/// end between two retention sweeps.
fn drop_old_stops(tx: &Connection, account: i32) -> Result<()> {
    let old = tx
        .prepare_cached(
            "SELECT h.id FROM scheduled_submissions h
             WHERE h.account_id=?1 AND h.phase='stopped'
             ORDER BY (SELECT MAX(a.seq) FROM scheduled_submission_history a WHERE a.id=h.id) DESC
             LIMIT -1 OFFSET ?2",
        )?
        .query_map(params![account, MAX_STOPPED], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in old {
        change(tx, account, id.parse()?, "destroyed")?;
        tx.execute(
            "DELETE FROM scheduled_submission_history WHERE id=?1",
            [&id],
        )?;
        tx.execute("DELETE FROM email_submissions WHERE id=?1", [&id])?;
    }
    Ok(())
}

fn insert(
    tx: &Connection,
    account: i32,
    hold: Hold,
    now: i64,
    byte_limit: i64,
) -> Result<(Value, i64)> {
    if hold.due <= now {
        return Err(invalid_time().into());
    }
    let still_owner: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM accounts WHERE id=?1 AND email=?2)",
        params![account, hold.owner],
        |r| r.get(0),
    )?;
    if !still_owner {
        return Err(reject("forbiddenToSend", "Submitting account identity changed").into());
    }
    submission_guard::refuse_locked(tx, account)?;
    submission_guard::check_on(tx, account, &hold.recipients, now / 1000, 1)?;
    let used: i64 = tx.query_row(
        "SELECT COALESCE((SELECT SUM(length(snapshot)) FROM scheduled_submissions
                          WHERE account_id=?1 AND phase='held'),0)
              + COALESCE((SELECT SUM(length(data)) FROM scheduled_queue_payloads
                          WHERE owner_account_id=?1),0)",
        [account],
        |row| row.get(0),
    )?;
    if i64::try_from(hold.snapshot.len())? > byte_limit.saturating_sub(used) {
        return Err(reject(
            "overQuota",
            "Scheduled mail exceeds the account's byte limit",
        )
        .into());
    }
    let count: i64 = tx.query_row(
        "SELECT count(*) FROM scheduled_submissions WHERE account_id=?1 AND phase='held'",
        [account],
        |r| r.get(0),
    )?;
    if count >= MAX_HELD {
        return Err(reject(
            "overQuota",
            &format!("An account may hold at most {MAX_HELD} emails"),
        )
        .into());
    }
    let id = hold.id.to_string();
    let send_at = utc_date(hold.due);
    tx.execute(
        "INSERT INTO email_submissions(id,account_id,email_id,identity_id,envelope_from,envelope_to,send_at,undo_status,authenticated,submission_key,payload_hash)
         VALUES(?1,?2,?3,?4,?5,?6,?7,'pending',1,?8,?9)",
        params![id, account, hold.email.to_string(), hold.identity, hold.from,
            serde_json::to_string(&hold.recipients)?, send_at, hold.key.value, hold.key.hash],
    )?;
    tx.execute(
        "INSERT INTO scheduled_submissions(id,account_id,due_ms,snapshot,filing,parameters,thread_id)
         VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![id,account,hold.due,hold.snapshot,serde_json::to_string(&hold.filing)?,
            hold.parameters.to_string(),hold.thread],
    )?;
    crate::db::item::write_held_summary(tx, account, &id, &hold.summary)?;
    history(tx, &id, "held", now, hold.due, None)?;
    let state = change(tx, account, hold.id, "created")?;
    Ok((
        json!({"id":id,"sendAt":send_at,"undoStatus":"pending","threadId":hold.thread}),
        state,
    ))
}

fn set_error(error: anyhow::Error) -> Value {
    if let Some(error) = error.downcast_ref::<InvalidKey>() {
        return error.response();
    }
    if let Some(Rejected(value)) = error.downcast_ref() {
        return value.clone();
    }
    if let Some(missing) = error.downcast_ref::<submission_guard::MissingContacts>() {
        return json!({
            "type":"forbiddenToSend",
            "description":error.to_string(),
            "missingContacts":missing.0
        });
    }
    match error.downcast_ref::<Refusal>() {
        Some(Refusal::Locked) => {
            json!({"type":"forbiddenToSend","description":"Account is locked"})
        }
        Some(Refusal::Recipient) => {
            json!({"type":"forbiddenToSend","description":"An envelope recipient is not allowed"})
        }
        Some(Refusal::Rate) => json!({"type":"tooManyRequests","description":"Send rate exceeded"}),
        None => {
            tracing::warn!(%error, "Held submission failed");
            json!({"type":"serverFail","description":"Submission could not be completed"})
        }
    }
}

pub(in crate::jmap) async fn set(
    db: &Db,
    store: &Arc<SqliteMailStore>,
    aliases: &Arc<::props::Runtime>,
    account: i32,
    args: Value,
    filings: HashMap<String, std::result::Result<Filing, String>>,
) -> Result<Value> {
    let creates = args["create"].as_object().cloned().unwrap_or_default();
    let mut updates = args["update"].as_object().cloned().unwrap_or_default();
    let now = Utc::now().timestamp_millis();
    let mut candidates = if creates.is_empty() {
        HashMap::new()
    } else {
        move_candidates(db, account, &updates).await?
    };
    let mut plans = Vec::new();
    for (key, obj) in creates {
        let replacement = obj["emailId"]
            .as_str()
            .and_then(|id| id.parse::<Uuid>().ok())
            .and_then(|id| candidates.get_mut(&id.to_string()))
            .and_then(VecDeque::pop_front);
        if let Some(id) = &replacement {
            updates.remove(id);
        }
        let replacement = replacement.map(|id| id.parse::<Uuid>()).transpose()?;
        plans.push((key, replacement, obj));
    }
    let expected = args["ifInState"].as_str().map(str::to_owned);
    let (old, mut last_write, mut updated, mut not_updated) =
        queue::enqueue_transaction(db, move |tx| {
            let old = changelog::current_state_conn(tx, account, KIND)?;
            if expected.is_some_and(|expected| expected != old) {
                return Err(super::JmapMethodError {
                    error_type: "stateMismatch".into(),
                    description: None,
                }
                .into());
            }
            let now = Utc::now().timestamp_millis();
            let mut updated = Map::new();
            let mut not_updated = Map::new();
            let mut last_write = None;
            for (id, patch) in updates {
                let status = cancel_status(tx, account, &id)?;
                let failure = if patch != json!({"undoStatus":"canceled"}) {
                    Some(json!({"type":"invalidProperties","properties":["undoStatus"]}))
                } else {
                    match status.as_deref() {
                        Some("pending" | "canceled") => None,
                        Some(state) => Some(json!({"type":"cannotUnsend","undoStatus":state})),
                        None => Some(json!({"type":"notFound"})),
                    }
                };
                if let Some(failure) = failure {
                    not_updated.insert(id, failure);
                } else {
                    if status.as_deref() == Some("pending") {
                        last_write = Some(cancel(tx, account, id.parse()?, now)?);
                    }
                    updated.insert(id, json!({"undoStatus":"canceled"}));
                }
            }
            Ok(((old, last_write, updated, not_updated), false))
        })
        .await?;
    if last_write.is_some() {
        db.scheduled_wake.notify_one();
    }
    let mut created = Map::new();
    let mut not_created = Map::new();
    // Keep one prepared snapshot in memory. Each move uses one write
    // transaction for both its cancel and insert.
    for (key, replacement, obj) in plans {
        let filing = filings
            .get(&key)
            .cloned()
            .unwrap_or_else(|| Ok(filing(&args, &key)));
        let object = &obj;
        let result = key::create(db, account, object, |token| async move {
            let hold = match filing {
                Ok(filing) => {
                    prepare(
                        db,
                        store,
                        aliases,
                        account,
                        object,
                        filing,
                        replacement,
                        now,
                    )
                    .await
                }
                Err(property) => Err(Rejected(json!({
                    "type":"invalidProperties","properties":[property]
                }))
                .into()),
            };
            let hold = hold.map(|mut hold| {
                hold.key = token;
                hold
            });
            // A concurrent replacement can win both the cancellation and
            // the key. Give that race the same second lookup as an insert.
            commit_hold(db, account, replacement, hold, MAX_SCHEDULED_BYTES)
                .await?
                .map_err(|(id, error)| CancelFailed(id, error).into())
        })
        .await;
        match result {
            Ok(Creation::Replay(answer)) => {
                created.insert(key, answer);
                if let Some(id) = replacement {
                    not_updated.insert(id.to_string(), json!({"type":"forbiddenToSend","description":"A replay cannot replace another submission"}));
                }
            }
            Ok(Creation::Fresh((result, state))) => {
                created.insert(key, result);
                last_write = Some(state);
                if let Some(id) = replacement {
                    updated.insert(id.to_string(), json!({"undoStatus":"canceled"}));
                }
                db.scheduled_wake.notify_one();
            }
            Err(error) => {
                if let Some(failure) = error.downcast_ref::<CancelFailed>() {
                    not_updated.insert(failure.0.to_string(), failure.1.clone());
                    not_created.insert(
                        key,
                        json!({"type":"forbiddenToSend","description":failure.to_string()}),
                    );
                    continue;
                }
                let failure = set_error(error);
                if let Some(id) = replacement {
                    let mut refused = json!({
                        "type":"forbiddenToSend","description":"Replacement submission was refused"
                    });
                    if let Some(missing) = failure.get("missingContacts") {
                        refused["missingContacts"] = missing.clone();
                    }
                    not_updated.insert(id.to_string(), refused);
                }
                not_created.insert(key, failure);
            }
        }
    }
    let not_destroyed: Map<_, _> = args["destroy"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|id| (id.to_owned(), json!({"type":"forbidden"})))
        .collect();
    let new = last_write
        .map(|id| id.to_string())
        .unwrap_or_else(|| old.clone());
    let mut response = json!({"accountId":account.to_string(),"oldState":old,"newState":new});
    for (key, values) in [
        ("created", created),
        ("updated", updated),
        ("notCreated", not_created),
        ("notUpdated", not_updated),
        ("notDestroyed", not_destroyed),
    ] {
        if !values.is_empty() {
            response[key] = values.into();
        }
    }
    Ok(response)
}

async fn commit_hold(
    db: &Db,
    account: i32,
    replacement: Option<Uuid>,
    hold: Result<Hold>,
    byte_limit: i64,
) -> Result<HoldCommit> {
    queue::enqueue_transaction(db, move |tx| {
        let now = Utc::now().timestamp_millis();
        if let Some(id) = replacement {
            let error = match cancel_status(tx, account, &id.to_string())?.as_deref() {
                Some("pending") => None,
                Some(state) => Some(json!({"type":"cannotUnsend","undoStatus":state})),
                None => Some(json!({"type":"notFound"})),
            };
            if let Some(error) = error {
                return Ok((Err((id, error)), false));
            }
            cancel(tx, account, id, now)?;
        }
        Ok((Ok(insert(tx, account, hold?, now, byte_limit)?), false))
    })
    .await
}

type HoldCommit = std::result::Result<(Value, i64), (Uuid, Value)>;

async fn move_candidates(
    db: &Db,
    account: i32,
    updates: &Map<String, Value>,
) -> Result<HashMap<String, VecDeque<String>>> {
    let ids: Vec<_> = updates
        .iter()
        .filter(|(_, patch)| **patch == json!({"undoStatus":"canceled"}))
        .map(|(id, _)| id)
        .collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let ids = serde_json::to_string(&ids)?;
    let conn = db.conn.clone();
    tokio::task::spawn_blocking(move || -> Result<_> {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
        // Include final submissions so a release that won the race still
        // prevents creation of a replacement.
        let mut stmt = conn.prepare(
            "SELECT email_id,id FROM email_submissions
             WHERE account_id=?1 AND id IN (SELECT value FROM json_each(?2))
             AND undo_status IN ('pending','final')
             ORDER BY (undo_status='final'),id",
        )?;
        let mut candidates = HashMap::<String, VecDeque<String>>::new();
        let mut rows = stmt.query(params![account, ids])?;
        while let Some(row) = rows.next()? {
            candidates
                .entry(row.get(0)?)
                .or_default()
                .push_back(row.get(1)?);
        }
        Ok(candidates)
    })
    .await?
}
