// SPDX-License-Identifier: MIT OR Apache-2.0

//! Email/set chat creation and local delivery.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Result, anyhow};
use mail_builder::{MessageBuilder, headers::content_type::ContentType, mime::MimePart};
use mds::{Flags, Mds, Tags};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use super::{email, types::SetError};
use crate::{
    db::Db,
    mailstore::{
        EmailImport, MailStore, SqliteMailStore,
        chat::{Chat, Line, LineState, Refusal},
    },
    props::domains,
};

mod methods;
pub(super) use methods::{call, mixed_query};

pub(super) const PROPERTY: &str = "https://mixviu.ai/jmap/chat";
const MAX_TEXT_BYTES: usize = 64 * 1024;
const MAX_TOPIC_CHARS: usize = 200;
const REFUSAL_FLOOR: Duration = Duration::from_millis(20);

// Serialise sends from the same account across the two store commits.
// Neither account's store lock is held while entering the other store.
static SEND_LANES: [Mutex<()>; 64] = [const { Mutex::new(()) }; 64];

#[derive(Deserialize)]
#[serde(untagged)]
enum Request {
    Existing(Existing),
    Start(Start),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Existing {
    id: Uuid,
    line_id: Uuid,
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Start {
    to: String,
    #[serde(default)]
    topic: String,
    line_id: Uuid,
    text: String,
}

struct Member {
    account: i32,
    address: String,
    key: String,
    quota: u64,
    allowed: Option<String>,
    name: Option<String>,
    locked: bool,
}

fn member(db: &Connection, lookup: &str, key: impl rusqlite::ToSql) -> Result<Option<Member>> {
    // The column comes from the caller's fixed set of indexed account keys.
    let query = format!(
        "SELECT id,email,chat_key,COALESCE(quota,0),allowed_recipients,name,
                substr(password,1,1)='!' FROM accounts WHERE {lookup}=?1"
    );
    Ok(db
        .prepare_cached(&query)?
        .query_row([key], member_row)
        .optional()?)
}

fn member_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Member> {
    let quota: i64 = row.get(3)?;
    Ok(Member {
        account: row.get(0)?,
        address: row.get(1)?,
        key: row.get(2)?,
        quota: quota.max(0) as u64,
        allowed: row.get(4)?,
        name: row.get(5)?,
        locked: row.get(6)?,
    })
}

fn domain(address: &str) -> &str {
    address.rsplit_once('@').map_or("", |(_, domain)| domain)
}

async fn group(runtime: &::props::Runtime, domain: &str) -> Result<String> {
    #[cfg(test)]
    GROUP_READS.with(|reads| reads.set(reads.get() + 1));
    let domain = domain.to_ascii_lowercase();
    let key = ::props::record::RecordKey::collection(domains::namespace_name(), domain.clone());
    match runtime.store().get(&key).await {
        Ok(snapshot) => Ok(domains::view(&snapshot.value)?.chat_group.unwrap_or(domain)),
        Err(::props::store::StoreError::NotFound) => Ok(domain),
        Err(err) => Err(err.into()),
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static GROUP_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) async fn may_send(runtime: &::props::Runtime, address: &str) -> Result<bool> {
    Ok(!group(runtime, domain(address)).await?.is_empty())
}

async fn admitted(
    runtime: &::props::Runtime,
    sender: &Member,
    address: &str,
    peer: Option<&Member>,
) -> Result<bool> {
    let (own_group, peer_group) = tokio::join!(
        group(runtime, domain(&sender.address)),
        group(runtime, domain(address)),
    );
    admitted_for_groups(sender, address, peer, &own_group?, &peer_group?)
}

fn admitted_for_groups(
    sender: &Member,
    address: &str,
    peer: Option<&Member>,
    own_group: &str,
    peer_group: &str,
) -> Result<bool> {
    let allowed = crate::submission_guard::recipients_allowed(
        sender.allowed.as_deref(),
        &[address.to_owned()],
    )?;
    Ok(!sender.locked
        && !own_group.is_empty()
        && own_group == peer_group
        && allowed
        && peer.is_some_and(|peer| sender.account != peer.account && !peer.locked))
}

fn send_lane(account: i32) -> std::sync::MutexGuard<'static, ()> {
    SEND_LANES[account as usize % SEND_LANES.len()]
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn invalid(description: &str) -> SetError {
    SetError {
        error_type: "invalidProperties".into(),
        description: Some(description.into()),
    }
}

fn classify(err: anyhow::Error) -> SetError {
    let Some(refusal) = err.downcast_ref::<Refusal>() else {
        tracing::warn!(error = %err, "chat create failed");
        return SetError {
            error_type: "serverFail".into(),
            description: Some("Chat could not be sent.".into()),
        };
    };
    let kind = match refusal {
        Refusal::Recipient => "forbiddenToSend",
        Refusal::OverQuota => "overQuota",
        Refusal::Rate => "tooManyRequests",
        _ => "invalidProperties",
    };
    SetError {
        error_type: kind.into(),
        description: Some(refusal.to_string()),
    }
}

pub(super) async fn create(
    db: &Db,
    store: &Arc<SqliteMailStore>,
    domains: &::props::Runtime,
    account: i32,
    entry: &Value,
) -> std::result::Result<Value, SetError> {
    if !entry.as_object().is_some_and(|object| object.len() == 1) {
        return Err(invalid("Chat create accepts only the chat property."));
    }
    let request: Request = serde_json::from_value(entry[PROPERTY].clone()).map_err(|_| {
        invalid("Supply a chat id or a recipient and optional topic, a UUID lineId, and text.")
    })?;
    let (line_id, text) = match &request {
        Request::Existing(args) => (args.line_id, &args.text),
        Request::Start(args) => {
            if args.topic.chars().take(MAX_TOPIC_CHARS + 1).count() > MAX_TOPIC_CHARS {
                return Err(invalid("A chat topic can have up to 200 characters."));
            }
            email::header_value(&args.topic).map_err(|_| invalid("Invalid chat topic."))?;
            (args.line_id, &args.text)
        }
    };
    if text.is_empty() {
        return Err(invalid("A chat line must contain text."));
    }
    if text.len() > MAX_TEXT_BYTES {
        return Err(classify(Refusal::TooLarge.into()));
    }

    let deadline = tokio::time::Instant::now() + REFUSAL_FLOOR;
    match send(db, store, domains, account, request, line_id.to_string()).await {
        Ok(line) => serde_json::to_value(line).map_err(|err| classify(err.into())),
        Err(err) => {
            if matches!(err.downcast_ref::<Refusal>(), Some(Refusal::Recipient)) {
                // Make a refused address's lookup and policy costs unobservable
                // in the normal request path, including in a batch of creates.
                tokio::time::sleep_until(deadline).await;
            }
            Err(classify(err))
        }
    }
}

async fn send(
    db: &Db,
    store: &Arc<SqliteMailStore>,
    domains: &::props::Runtime,
    account: i32,
    request: Request,
    line_id: String,
) -> Result<Line> {
    let conn = db.conn.clone();
    let ms = store.clone();
    let (request, existing, sender, peer) = tokio::task::spawn_blocking(move || {
        let existing = match &request {
            Request::Existing(args) => ms.chat(account, &args.id.to_string())?,
            Request::Start(_) => None,
        };
        let db = conn
            .lock()
            .map_err(|_| anyhow!("account DB lock poisoned"))?;
        let sender = member(&db, "id", account)?;
        let peer = match &request {
            Request::Start(args) => member(&db, "email", args.to.to_ascii_lowercase())?,
            Request::Existing(_) => member(
                &db,
                "chat_key",
                existing.as_ref().map(|chat| &chat.peer_key),
            )?,
        };
        Ok::<_, anyhow::Error>((request, existing, sender, peer))
    })
    .await??;

    // On the address path both group lookups and the allowlist check use
    // the requested address even when there was no matching account.
    let sender = sender.ok_or(Refusal::Recipient)?;
    let address = match &request {
        Request::Start(args) => args.to.to_ascii_lowercase(),
        Request::Existing(_) => peer
            .as_ref()
            .map_or_else(String::new, |p| p.address.clone()),
    };
    if !admitted(domains, &sender, &address, peer.as_ref()).await? {
        return Err(Refusal::Recipient.into());
    }
    let peer = peer.ok_or(Refusal::Recipient)?;

    let conn = db.conn.clone();
    let store = store.clone();
    tokio::task::spawn_blocking(move || {
        let _lane = send_lane(account);
        let (chat, text) = match request {
            Request::Existing(args) => (existing.ok_or(Refusal::Recipient)?, args.text),
            Request::Start(args) => {
                let id = if args.topic.is_empty() {
                    standing_id(&sender.key, &peer.key)
                } else {
                    store
                        .chat_for_first_line(account, Some(&peer.key), &args.topic, &line_id, None)?
                        .unwrap_or_else(|| Uuid::new_v4().to_string())
                };
                (
                    Chat {
                        id,
                        peer_key: peer.key.clone(),
                        topic: args.topic,
                    },
                    args.text,
                )
            }
        };
        let (mut line, message) =
            store_sender(&conn, &store, &sender, &peer, &chat, &line_id, &text)?;
        if let Some(message) = message {
            deliver(&conn, &store, &sender, &peer, chat, &mut line, message)?;
        }
        Ok(line)
    })
    .await?
}

fn standing_id(a: &str, b: &str) -> String {
    let mut keys = [a, b];
    keys.sort_unstable();
    Uuid::new_v5(&Uuid::NAMESPACE_OID, keys.join(":").as_bytes()).to_string()
}

fn reserve(conn: &Mutex<Connection>, account: i32, now: i64) -> Result<i64> {
    let mut conn = conn
        .lock()
        .map_err(|_| anyhow!("account DB lock poisoned"))?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute(
        "DELETE FROM mail_chat_rate WHERE account_id=?1 AND reserved_at<=?2",
        params![account, now - 60_000],
    )?;
    let used: i64 = tx.query_row(
        "SELECT COUNT(*) FROM mail_chat_rate WHERE account_id=?1",
        [account],
        |row| row.get(0),
    )?;
    if used >= 60 {
        return Err(Refusal::Rate.into());
    }
    tx.execute(
        "INSERT INTO mail_chat_rate(account_id,reserved_at) VALUES (?1,?2)",
        params![account, now],
    )?;
    let reservation = tx.last_insert_rowid();
    tx.commit()?;
    Ok(reservation)
}

fn store_sender(
    conn: &Mutex<Connection>,
    store: &SqliteMailStore,
    sender: &Member,
    peer: &Member,
    chat: &Chat,
    line_id: &str,
    text: &str,
) -> Result<(Line, Option<EmailImport>)> {
    let now = datetime::Utc::now();
    if let Some(stored) = store.chat_retry(sender.account, chat, line_id)? {
        let raw = store.mds().get_blob(&stored.blob)?;
        let parsed = parse(&raw)?;
        let original = parsed
            .body_text(0)
            .ok_or_else(|| anyhow!("chat copy has no text body"))?;
        if original != text {
            return Err(Refusal::DifferentText.into());
        }
        if stored.line.state == LineState::Delivered {
            return Ok((stored.line, None));
        }
        reserve(conn, sender.account, now.timestamp_millis())?;
        let message = import(stored.blob, &parsed, now.timestamp_millis());
        return Ok((stored.line, Some(message)));
    }

    let raw = compose(sender, peer, &chat.topic, text)?;
    if raw.len() > store.max_message_size {
        return Err(Refusal::TooLarge.into());
    }
    store.chat_sender_space(sender.account, chat, sender.quota, raw.len() as u64)?;
    let parsed = parse(&raw)?;
    let reservation = reserve(conn, sender.account, now.timestamp_millis())?;
    let filed = (|| {
        let blob = store.put_blob(&raw)?;
        let mut message = import(blob, &parsed, now.timestamp_millis());
        message.flags = Flags(Flags::SEEN);
        let line = store
            .file_chat_copy(sender.account, sender.quota, chat, line_id, &message, true)?
            .ok_or_else(|| anyhow!("missing sender copy"))?;
        message.flags = Flags(0);
        Ok((line, Some(message)))
    })();
    match filed {
        Ok(result) => Ok(result),
        Err(err) => {
            // An unfiled line consumes no slot. A crash can leave a
            // reservation behind, but the same window expires it.
            let refund = (|| -> Result<()> {
                conn.lock().map_err(|_| anyhow!("account DB lock poisoned"))?.execute(
                    "DELETE FROM mail_chat_rate WHERE rowid=?1 AND account_id=?2 AND reserved_at=?3",
                    params![reservation, sender.account, now.timestamp_millis()],
                )?;
                Ok(())
            })();
            if let Err(error) = refund {
                tracing::warn!(account = sender.account, %error, "chat rate refund failed");
            }
            Err(err)
        }
    }
}

fn peer_exists(conn: &Mutex<Connection>, peer: &Member) -> Result<bool> {
    let db = conn
        .lock()
        .map_err(|_| anyhow!("account DB lock poisoned"))?;
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM accounts WHERE id=?1 AND chat_key=?2)",
        params![peer.account, peer.key],
        |row| row.get(0),
    )?)
}

fn deliver(
    conn: &Mutex<Connection>,
    store: &SqliteMailStore,
    sender: &Member,
    peer: &Member,
    mut chat: Chat,
    line: &mut Line,
    message: EmailImport,
) -> Result<()> {
    if !peer_exists(conn, peer)? {
        return store.finish_chat_line(sender.account, line, LineState::Failed);
    }
    chat.peer_key.clone_from(&sender.key);
    let state = match store.file_chat_copy(
        peer.account,
        peer.quota,
        &chat,
        &line.line_id,
        &message,
        false,
    ) {
        Ok(_) => {
            #[cfg(test)]
            tests::after_peer_filed(conn, peer.account);
            // AUTOINCREMENT account IDs are never reused. A matching row
            // here was present when the peer copy committed.
            if peer_exists(conn, peer)? {
                LineState::Delivered
            } else {
                LineState::Failed
            }
        }
        Err(error) => {
            tracing::warn!(account = peer.account, %error, "chat peer copy failed");
            LineState::Failed
        }
    };
    store.finish_chat_line(sender.account, line, state)
}

fn compose(sender: &Member, peer: &Member, topic: &str, text: &str) -> Result<Vec<u8>> {
    // Keep the exact bytes for retries, including whitespace and line endings.
    let mut encoded = Vec::new();
    mail_builder::encoders::base64::base64_encode_mime(text.as_bytes(), &mut encoded, false)?;
    let body = MimePart::new(
        ContentType::new("text/plain").attribute("charset", "utf-8"),
        String::from_utf8(encoded)?,
    )
    .transfer_encoding("base64");
    for address in [&sender.address, &peer.address] {
        email::header_value(address).map_err(|_| Refusal::Recipient)?;
        if address.contains(['<', '>', ',', ':', ';', '(', ')']) {
            return Err(Refusal::Recipient.into());
        }
    }
    let mut raw = Vec::new();
    let message_id = format!("{}@{}", Uuid::new_v4(), domain(&sender.address));
    MessageBuilder::new()
        .from(sender.address.as_str())
        .to(peer.address.as_str())
        .subject(if topic.is_empty() { "Chat" } else { topic })
        .message_id(message_id.as_str())
        .body(body)
        .write_to(&mut raw)?;
    Ok(raw)
}

fn parse(raw: &[u8]) -> Result<mail_parser::Message<'_>> {
    mail_parser::MessageParser::default()
        .parse(raw)
        .ok_or_else(|| anyhow!("invalid stored chat message"))
}

fn import(blob: mds::BlobHash, parsed: &mail_parser::Message<'_>, received_at: i64) -> EmailImport {
    EmailImport {
        blob,
        envelope: email::build_envelope(parsed),
        in_reply_to: Vec::new(),
        flags: Flags(0),
        tags: Tags::new(),
        received_at,
    }
}

#[cfg(test)]
mod tests;
