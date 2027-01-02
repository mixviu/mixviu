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
    files::{self, FileError},
    mailstore::{
        EmailImport, MailStore, SqliteMailStore, account_id_to_setid,
        chat::{Chat, Line, LineState, PairAddresses, Refusal, StoredLine},
        files::{ChatFile, RECORD_TYPE, record},
    },
    props::domains,
};

mod groups;
pub(super) mod item;
pub(super) use groups::LIMIT as GROUP_MEMBERS;
pub(crate) use groups::peer;
pub(crate) use groups::{Queues, resume};
mod methods;
pub(super) use methods::{call, mixed_query, people};
mod person;
mod replay;
use person::{
    AliasUnavailable, address_access, address_spellings, check_binding, from_address, owns_address,
    person, refresh_members,
};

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
    #[serde(default)]
    files: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Start {
    to: String,
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    topic: String,
    line_id: Uuid,
    text: String,
    #[serde(default)]
    files: Value,
}

#[derive(Clone, PartialEq)]
struct Member {
    account: i32,
    address: String,
    key: String,
    quota: u64,
    allowed: Option<String>,
    name: Option<String>,
    access: ChatAccess,
}

impl Member {
    fn check(&self, db: &Connection, addresses: &[String]) -> Result<()> {
        use crate::submission_guard::{self, MissingContacts};
        match submission_guard::check_recipients(
            db,
            self.account,
            self.allowed.as_deref(),
            addresses,
        ) {
            Err(error) if error.is::<submission_guard::Refusal>() => {
                let refused = anyhow::Error::new(Refusal::Recipient);
                if let Ok(missing) = error.downcast::<MissingContacts>() {
                    return Err(refused.context(missing));
                }
                Err(refused)
            }
            other => other,
        }
    }

    fn allows(&self, db: &Connection, address: &str) -> Result<bool> {
        match self.check(db, &[address.to_owned()]) {
            Ok(()) => Ok(true),
            Err(error) if error.is::<Refusal>() => Ok(false),
            Err(error) => Err(error),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ChatAccess {
    Open,
    Locked,
    Off,
}

impl ChatAccess {
    pub(super) fn for_mailbox(locked: bool, chat: bool) -> Self {
        match (locked, chat) {
            (_, false) => Self::Off,
            (true, true) => Self::Locked,
            (false, true) => Self::Open,
        }
    }

    pub(super) fn is_open(self) -> bool {
        self == Self::Open
    }
}

const MEMBER_COLUMNS: &str = "id,email,chat_key,COALESCE(quota,0),allowed_recipients,name,
                              substr(password,1,1)='!',chat";

fn member(db: &Connection, lookup: &str, key: impl rusqlite::ToSql) -> Result<Option<Member>> {
    // The column comes from the caller's fixed set of indexed account keys.
    let query = format!("SELECT {MEMBER_COLUMNS} FROM accounts WHERE {lookup}=?1");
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
        access: ChatAccess::for_mailbox(row.get(6)?, row.get(7)?),
    })
}

fn domain(address: &str) -> &str {
    address.rsplit_once('@').map_or("", |(_, domain)| domain)
}

fn group_domain(name: &str) -> String {
    crate::smtp::envelope::dns_domain(name).unwrap_or_else(|| name.to_ascii_lowercase())
}

fn full_key(key: &str, address: &str) -> String {
    format!("{key}@{}", domain(address).to_ascii_lowercase())
}

async fn group(runtime: &::props::Runtime, domain: &str) -> Result<String> {
    #[cfg(test)]
    GROUP_READS.with(|reads| reads.set(reads.get() + 1));
    let domain = group_domain(domain);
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

async fn mailbox_pair_access(
    db: &Mutex<Connection>,
    runtime: &::props::Runtime,
    sender: &Member,
    address: &str,
    peer: Option<&Member>,
) -> Result<Option<ChatAccess>> {
    let (own_group, peer_group) = tokio::join!(
        group(runtime, domain(&sender.address)),
        group(runtime, domain(address)),
    );
    let conn = db.lock().map_err(|_| anyhow!("account DB lock poisoned"))?;
    if !sender.allows(&conn, address)? {
        return Ok(None);
    }
    Ok(pair_access(sender, peer, &own_group?, &peer_group?))
}

/// For showing a chat, not for sending: the list opens even when the contacts
/// can't be read, and the peer is then shown as not available.
fn admitted_for_groups(
    db: &Connection,
    sender: &Member,
    address: &str,
    peer: Option<&Member>,
    own_group: &str,
    peer_group: &str,
) -> Result<bool> {
    let allowed = match sender.allows(db, address) {
        Err(error) if error.is::<crate::submission_guard::ContactsUnavailable>() => false,
        other => other?,
    };
    Ok(
        allowed
            && pair_access(sender, peer, own_group, peer_group).is_some_and(ChatAccess::is_open),
    )
}

fn pair_access(
    sender: &Member,
    peer: Option<&Member>,
    own_group: &str,
    peer_group: &str,
) -> Option<ChatAccess> {
    peer.filter(|peer| {
        sender.access.is_open()
            && !own_group.is_empty()
            && own_group == peer_group
            && sender.account != peer.account
    })
    .map(|peer| peer.access)
}

fn require_recipient(access: Option<ChatAccess>) -> Result<()> {
    match access {
        Some(ChatAccess::Open) => Ok(()),
        Some(ChatAccess::Off) => Err(Refusal::ChatDisabled.into()),
        _ => Err(Refusal::Recipient.into()),
    }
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
        ..Default::default()
    }
}

/// A refused line. Only a fault in `files` names its property.
#[derive(Debug, serde::Serialize)]
pub(super) struct Refused {
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<Value>,
    #[serde(flatten)]
    error: SetError,
    #[serde(skip_serializing_if = "Option::is_none")]
    properties: Option<[&'static str; 1]>,
}

impl From<SetError> for Refused {
    fn from(error: SetError) -> Self {
        Self {
            reason: None,
            error,
            properties: None,
        }
    }
}

fn refused(err: anyhow::Error) -> Refused {
    let files = matches!(
        err.downcast_ref(),
        Some(Refusal::Files | Refusal::DifferentFiles | Refusal::RemoteFiles)
    );
    Refused {
        reason: match err.downcast_ref::<Refusal>() {
            Some(Refusal::Peer(code, node)) => Some(serde_json::json!({"code":code,"node":node})),
            Some(Refusal::RemoteFiles) => Some(serde_json::json!({"code":"remoteFiles"})),
            Some(Refusal::ChatDisabled) => Some(chat_disabled_reason()),
            _ => None,
        },
        error: classify(err),
        properties: files.then_some(["files"]),
    }
}

pub(crate) fn chat_disabled_reason() -> Value {
    serde_json::json!({"code":"chatDisabled","hint":"Use email to reach this mailbox."})
}

fn classify(err: anyhow::Error) -> SetError {
    if err.is::<AliasUnavailable>() {
        return SetError {
            error_type: "serverUnavailable".into(),
            description: Some(err.to_string()),
            ..Default::default()
        };
    }
    let file_error = match err.downcast_ref::<FileError>() {
        Some(FileError::Unavailable) => Some("serverUnavailable"),
        Some(FileError::Share | FileError::Space) => Some("overQuota"),
        _ => None,
    };
    if let Some(kind) = file_error {
        return SetError {
            error_type: kind.into(),
            description: Some(err.to_string()),
            ..Default::default()
        };
    }
    let Some(refusal) = err.downcast_ref::<Refusal>() else {
        tracing::warn!(error = %err, "chat create failed");
        return SetError {
            error_type: "serverFail".into(),
            description: Some("Chat could not be sent.".into()),
            ..Default::default()
        };
    };
    let kind = match refusal {
        Refusal::Recipient | Refusal::ChatDisabled => "forbiddenToSend",
        Refusal::OverQuota => "overQuota",
        Refusal::Rate => "tooManyRequests",
        _ => "invalidProperties",
    };
    let mut description = refusal.to_string();
    let mut missing_contacts = Vec::new();
    if let Ok(missing) = err.downcast::<crate::submission_guard::MissingContacts>() {
        description.push(' ');
        description.push_str(&missing.hint());
        missing_contacts = missing.0;
    }
    SetError {
        error_type: kind.into(),
        description: Some(description),
        missing_contacts,
        ..Default::default()
    }
}

pub(super) async fn create(
    db: &Db,
    store: &Arc<SqliteMailStore>,
    domains: &::props::Runtime,
    account: i32,
    entry: &Value,
) -> std::result::Result<Value, Refused> {
    if !entry.as_object().is_some_and(|object| object.len() == 1) {
        return Err(invalid("Chat create accepts only the chat property.").into());
    }
    // Groups resolve mailbox addresses only, before the local pair path.
    if let Some(answer) = groups::create(db, store, domains, account, &entry[PROPERTY]).await {
        return answer;
    }
    let request: Request = serde_json::from_value(entry[PROPERTY].clone()).map_err(|_| {
        invalid("Supply a chat id or a recipient and optional topic, a UUID lineId, and text.")
    })?;
    let (line_id, text, named) = match &request {
        Request::Existing(args) => (args.line_id, &args.text, &args.files),
        Request::Start(args) => {
            if args.topic.chars().take(MAX_TOPIC_CHARS + 1).count() > MAX_TOPIC_CHARS {
                return Err(invalid("A chat topic can have up to 200 characters.").into());
            }
            email::header_value(&args.topic).map_err(|_| invalid("Invalid chat topic."))?;
            (args.line_id, &args.text, &args.files)
        }
    };
    let named = named_files(named).ok_or_else(|| refused(Refusal::Files.into()))?;
    if text.is_empty() && named.is_empty() {
        return Err(invalid("A chat line must contain text.").into());
    }
    if text.len() > MAX_TEXT_BYTES {
        return Err(refused(Refusal::TooLarge.into()));
    }

    let deadline = tokio::time::Instant::now() + REFUSAL_FLOOR;
    let sent = send(
        db,
        store,
        domains,
        account,
        request,
        line_id.to_string(),
        named,
    );
    match sent.await {
        Ok(line) => {
            let mut answer = serde_json::to_value(&line).map_err(|err| refused(err.into()))?;
            if line.state == LineState::ChatDisabled {
                answer["reason"] = chat_disabled_reason();
            }
            Ok(answer)
        }
        Err(err) => {
            if matches!(
                err.downcast_ref::<Refusal>(),
                Some(Refusal::Recipient | Refusal::ChatDisabled)
            ) {
                // Make a refused address's lookup and policy costs unobservable
                // in the normal request path, including in a batch of creates.
                tokio::time::sleep_until(deadline).await;
            }
            Err(refused(err))
        }
    }
}

/// What a client may send as `files`. It is checked strictly, and every fault
/// has the same answer.
fn named_files(value: &Value) -> Option<Vec<files::Named>> {
    if value.is_null() {
        return Some(Vec::new());
    }
    let entries = value.as_array().filter(|list| list.len() <= files::MAX)?;
    let named = entries.iter().map(|entry| {
        let known = ["blob", "name", "type", "size"];
        let fields = entry.as_object()?;
        if !fields.keys().all(|key| known.contains(&key.as_str())) {
            return None;
        }
        let name = fields.get("name")?.as_str()?;
        Some(files::Named {
            hash: crate::blob_lane::blob_hex(fields.get("blob")?).ok()?.into(),
            name: files::http::name_ok(name).then(|| name.into())?,
        })
    });
    named.collect()
}

/// The files of a line on its way, and the pins that keep them meanwhile.
struct Attached {
    files: Vec<ChatFile>,
    pins: Vec<files::Taken>,
    /// The other person's pins are held too.
    ready: bool,
    service: Option<Arc<files::Files>>,
}

fn files_of(attached: Option<&Attached>) -> &[ChatFile] {
    attached.map_or(&[], |attached| &attached.files)
}

/// Pin the files for both people. This comes before the send lock, because
/// blobd may take its time.
async fn attach(
    store: &Arc<SqliteMailStore>,
    sender: &Member,
    peer: &Member,
    stored: Option<StoredLine>,
    named: &[files::Named],
) -> Result<Attached> {
    if let Some(stored) = &stored {
        if !same_files(
            &stored.files,
            named.iter().map(|file| (&file.hash, &file.name)),
        ) {
            return Err(Refusal::DifferentFiles.into());
        }
        if stored.line.state == LineState::Delivered {
            return Ok(Attached {
                files: stored.files.clone(),
                pins: Vec::new(),
                ready: true,
                service: None,
            });
        }
    }
    let service = store.files().ok_or(FileError::Unavailable)?;
    let set = account_id_to_setid(sender.account);
    let owner = files::owner(&sender.key);
    let (mine, files) = match stored {
        // The caller's own line is their right to its files.
        Some(stored) => (service.take(set, owner, &stored.files).await?, stored.files),
        None => service
            .claim(set, owner, named.to_vec())
            .await?
            .ok_or(Refusal::Files)?,
    };
    let (ms, account) = (store.clone(), peer.account);
    let set = tokio::task::spawn_blocking(move || ms.account_set(account)).await??;
    let mut pins = vec![mine];
    let theirs = service.take(set, files::owner(&peer.key), &files).await;
    let ready = match theirs {
        Ok(theirs) => {
            pins.push(theirs);
            true
        }
        Err(error) => {
            tracing::warn!(account = peer.account, %error, "chat peer pins failed");
            false
        }
    };
    Ok(Attached {
        files,
        pins,
        ready,
        service: Some(service),
    })
}

fn same_files<'a>(
    files: &'a [ChatFile],
    named: impl Iterator<Item = (&'a String, &'a String)>,
) -> bool {
    files.iter().map(|file| (&file.hash, &file.name)).eq(named)
}

async fn send(
    db: &Db,
    store: &Arc<SqliteMailStore>,
    domains: &::props::Runtime,
    account: i32,
    request: Request,
    line_id: String,
    named: Vec<files::Named>,
) -> Result<Line> {
    let conn = db.conn.clone();
    let ms = store.clone();
    let (request, existing, sender, peer, line_id, named, replayed) =
        tokio::task::spawn_blocking(move || {
            let existing = match &request {
                Request::Existing(args) => ms.chat(account, &args.id.to_string())?,
                Request::Start(_) => None,
            };
            let (sender, peer) = {
                let db = conn
                    .lock()
                    .map_err(|_| anyhow!("account DB lock poisoned"))?;
                let sender = member(&db, "id", account)?.ok_or(Refusal::Recipient)?;
                let peer = match &request {
                    Request::Start(_) => None,
                    Request::Existing(_) => member(
                        &db,
                        "chat_key",
                        existing.as_ref().map(|chat| &chat.peer_key),
                    )?,
                };
                (sender, peer)
            };
            let replayed = match &request {
                Request::Start(args) => {
                    replay::first_line(&conn, &ms, &sender, args, &line_id, &named)?
                }
                Request::Existing(_) => None,
            };
            Ok::<_, anyhow::Error>((request, existing, sender, peer, line_id, named, replayed))
        })
        .await??;
    if let Some(line) = replayed {
        return Ok(line);
    }

    // On the address path both group lookups and the allowlist check use
    // the requested address even when there was no matching account.
    let (to, from, peer) = match &request {
        Request::Start(args) => {
            let resolved = person(db, domains, &args.to).await?;
            let to = resolved.as_ref().map_or_else(
                || crate::props::aliases::canon(&args.to),
                |p| p.address.clone(),
            );
            let from = from_address(db, domains, &sender, args.from.as_deref()).await?;
            (to, from, resolved.map(|p| p.mailbox))
        }
        Request::Existing(_) => {
            let addresses = existing.as_ref().map(|chat| &chat.addresses);
            let to = addresses
                .and_then(|addresses| addresses.theirs.clone())
                .or_else(|| peer.as_ref().map(|p| p.address.clone()))
                .unwrap_or_default();
            (
                to,
                addresses.and_then(|addresses| addresses.mine.clone()),
                peer,
            )
        }
    };
    let access = address_access(db, domains, &sender, from.as_deref(), &to, peer.as_ref()).await?;
    if access != Some(ChatAccess::Off) {
        require_recipient(access)?;
    }
    let peer = peer.ok_or(Refusal::Recipient)?;
    let addresses = PairAddresses {
        mine: from,
        theirs: (to != peer.address).then_some(to),
    };
    verify_addresses(db, domains, &sender, &peer, &addresses).await?;

    let mut outgoing = Outgoing {
        conn: db.conn.clone(),
        store: store.clone(),
        sender,
        peer,
        request,
        existing,
        addresses,
        line_id,
        attached: None,
    };
    if access == Some(ChatAccess::Off) {
        return tokio::task::spawn_blocking(move || outgoing.stop_pending(&named)).await?;
    }
    let mut stop_pending = false;
    if !named.is_empty() {
        let stored;
        (outgoing, stored) = tokio::task::spawn_blocking(move || {
            let chat = outgoing.chat()?;
            let stored =
                outgoing
                    .store
                    .chat_retry(outgoing.sender.account, &chat, &outgoing.line_id)?;
            Ok::<_, anyhow::Error>((outgoing, stored))
        })
        .await??;
        let (sender, peer) = (&outgoing.sender, &outgoing.peer);
        outgoing.attached = Some(attach(store, sender, peer, stored, &named).await?);
        let (sender, peer) = refresh_members(db, sender, peer).await?;
        let addresses = &outgoing.addresses;
        let to = addresses.theirs.as_deref().unwrap_or(&peer.address);
        let access = address_access(
            db,
            domains,
            &sender,
            addresses.mine.as_deref(),
            to,
            Some(&peer),
        )
        .await?;
        stop_pending = access == Some(ChatAccess::Off);
        if !stop_pending {
            require_recipient(access)?;
        }
        verify_addresses(db, domains, &sender, &peer, addresses).await?;
        (outgoing.sender, outgoing.peer) = (sender, peer);
    }

    // The pins go along: they must last until both copies are filed, also
    // when the client has gone and nobody waits here any more.
    let (line, attached) = tokio::task::spawn_blocking(move || {
        let line = if stop_pending {
            outgoing.stop_pending(&named)
        } else {
            outgoing.file(&named)
        };
        (line, outgoing.attached)
    })
    .await?;
    for pins in attached.into_iter().flat_map(|attached| attached.pins) {
        pins.finish().await;
    }
    line
}

async fn verify_addresses(
    db: &Db,
    domains: &::props::Runtime,
    sender: &Member,
    peer: &Member,
    addresses: &PairAddresses,
) -> Result<()> {
    let (mine, theirs) = tokio::join!(
        owns_address(db, domains, sender, addresses.mine.as_deref()),
        owns_address(db, domains, peer, addresses.theirs.as_deref()),
    );
    if mine? && theirs? {
        Ok(())
    } else {
        Err(Refusal::Recipient.into())
    }
}

/// One line between its checks and its two copies.
struct Outgoing {
    conn: Arc<Mutex<Connection>>,
    store: Arc<SqliteMailStore>,
    sender: Member,
    peer: Member,
    request: Request,
    existing: Option<Chat>,
    addresses: PairAddresses,
    line_id: String,
    attached: Option<Attached>,
}

impl Outgoing {
    fn stop_pending(&self, named: &[files::Named]) -> Result<Line> {
        let _lane = send_lane(self.sender.account);
        self.stop_pending_in_lane(named)
    }

    fn stop_pending_in_lane(&self, named: &[files::Named]) -> Result<Line> {
        let chat = self.chat()?;
        let Some(mut stored) = self
            .store
            .chat_replay(self.sender.account, &chat, &self.line_id)?
        else {
            return Err(Refusal::ChatDisabled.into());
        };
        let (Request::Existing(Existing { text, .. }) | Request::Start(Start { text, .. })) =
            &self.request;
        replay::check_text(&self.store.mds().get_blob(&stored.blob)?, text)?;
        if !same_files(
            &stored.files,
            named.iter().map(|file| (&file.hash, &file.name)),
        ) {
            return Err(Refusal::DifferentFiles.into());
        }
        if matches!(
            stored.line.state,
            LineState::Delivered | LineState::ChatDisabled
        ) {
            return Ok(stored.line);
        }
        let received = self.store.chat_receipt(
            self.peer.account,
            &chat.for_peer(&self.sender.key),
            &self.line_id,
        )?;
        self.store.finish_chat_line(
            self.sender.account,
            &mut stored.line,
            if received {
                LineState::Delivered
            } else {
                LineState::ChatDisabled
            },
        )?;
        Ok(stored.line)
    }

    fn chat(&self) -> Result<Chat> {
        match &self.request {
            Request::Existing(_) => Ok(self.existing.clone().ok_or(Refusal::Recipient)?),
            Request::Start(args) => {
                let (account, key) = (self.sender.account, &self.peer.key);
                let addresses = &self.addresses;
                let to = addresses.theirs.as_deref().unwrap_or(&self.peer.address);
                // The key finds a chat with the mailbox itself. For an alias that
                // would tell the sender which mailbox is behind it.
                let retry = self.store.chat_for_first_line(
                    account,
                    addresses.theirs.is_none().then_some(key.as_str()),
                    &args.topic,
                    &self.line_id,
                    to,
                    addresses.mine.as_deref(),
                )?;
                let id = match retry {
                    Some(id) => id,
                    None if args.topic.is_empty() => self.standing_chat()?,
                    None => Uuid::new_v4().to_string(),
                };
                let chat = Chat {
                    id,
                    peer_key: key.clone(),
                    topic: args.topic.clone(),
                    addresses: addresses.clone(),
                };
                check_binding(&self.store, &self.sender, &self.peer, &chat)?;
                Ok(chat)
            }
        }
    }

    fn standing_chat(&self) -> Result<String> {
        let addresses = &self.addresses;
        if addresses != &PairAddresses::default() {
            // A copy filed before the ID format changed may live on either side.
            let reverse = PairAddresses {
                mine: addresses.theirs.clone(),
                theirs: addresses.mine.clone(),
            };
            if let Some(id) =
                self.store
                    .standing_chat(self.sender.account, &self.peer.key, addresses)?
            {
                return Ok(id);
            }
            if let Some(id) =
                self.store
                    .standing_chat(self.peer.account, &self.sender.key, &reverse)?
            {
                return Ok(id);
            }
        }
        Ok(standing_pair_id(&self.sender, &self.peer, addresses))
    }

    fn file(&self, named: &[files::Named]) -> Result<Line> {
        let _lane = send_lane(self.sender.account);
        if !mailbox_access(&self.conn, &self.sender)?.is_some_and(ChatAccess::is_open) {
            return Err(Refusal::Recipient.into());
        }
        let access = mailbox_access(&self.conn, &self.peer)?;
        if access == Some(ChatAccess::Off) {
            return self.stop_pending_in_lane(named);
        }
        let chat = self.chat()?;
        let (Request::Existing(Existing { text, .. }) | Request::Start(Start { text, .. })) =
            &self.request;
        let (conn, store, sender, peer) = (&self.conn, &self.store, &self.sender, &self.peer);
        let attached = self.attached.as_ref();
        let files = files_of(attached);
        let (mut line, message) =
            store_sender(conn, store, sender, peer, &chat, &self.line_id, text, files)?;
        if let Some(service) = attached.and_then(|attached| attached.service.as_ref()) {
            service.filed("sender filed");
        }
        if let Some(message) = message {
            deliver(
                conn, store, sender, peer, chat, &mut line, message, attached,
            )?;
        }
        Ok(line)
    }
}

fn standing_id(a: &str, b: &str) -> String {
    let mut keys = [a, b];
    keys.sort_unstable();
    Uuid::new_v5(&Uuid::NAMESPACE_OID, keys.join(":").as_bytes()).to_string()
}

fn standing_pair_id(sender: &Member, peer: &Member, addresses: &PairAddresses) -> String {
    if addresses == &PairAddresses::default() {
        return standing_id(&sender.key, &peer.key);
    }
    let mine = addresses.mine.as_deref().unwrap_or(&sender.address);
    let theirs = addresses.theirs.as_deref().unwrap_or(&peer.address);
    let mut pair = [(mine, &sender.key), (theirs, &peer.key)];
    pair.sort_unstable();
    let [(mine, sender), (theirs, peer)] = pair;
    let name = format!("chat-addresses\0{mine}\0{sender}\0{theirs}\0{peer}");
    Uuid::new_v5(&Uuid::NAMESPACE_OID, name.as_bytes()).to_string()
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

#[allow(clippy::too_many_arguments)]
fn store_sender(
    conn: &Mutex<Connection>,
    store: &SqliteMailStore,
    sender: &Member,
    peer: &Member,
    chat: &Chat,
    line_id: &str,
    text: &str,
    files: &[ChatFile],
) -> Result<(Line, Option<EmailImport>)> {
    let now = datetime::Utc::now();
    if let Some(stored) = store.chat_retry(sender.account, chat, line_id)? {
        let raw = store.mds().get_blob(&stored.blob)?;
        let parsed = replay::check_text(&raw, text)?;
        if !same_files(
            &stored.files,
            files.iter().map(|file| (&file.hash, &file.name)),
        ) {
            return Err(Refusal::DifferentFiles.into());
        }
        if matches!(
            stored.line.state,
            LineState::Delivered | LineState::ChatDisabled
        ) {
            return Ok((stored.line, None));
        }
        reserve(conn, sender.account, now.timestamp_millis())?;
        let message = import(stored.blob, &parsed, now.timestamp_millis());
        return Ok((stored.line, Some(message)));
    }

    let from = chat.addresses.mine.as_deref().unwrap_or(&sender.address);
    let to = chat.addresses.theirs.as_deref().unwrap_or(&peer.address);
    let raw = compose_addresses(from, to, &chat.topic, text, files)?;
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
            .file_chat_copy(
                sender.account,
                sender.quota,
                chat,
                line_id,
                &message,
                files,
                true,
            )?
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

fn mailbox_access(conn: &Mutex<Connection>, mailbox: &Member) -> Result<Option<ChatAccess>> {
    let db = conn
        .lock()
        .map_err(|_| anyhow!("account DB lock poisoned"))?;
    Ok(member(&db, "id", mailbox.account)?
        .filter(|current| current.key == mailbox.key)
        .map(|current| current.access))
}

#[allow(clippy::too_many_arguments)]
fn deliver(
    conn: &Mutex<Connection>,
    store: &SqliteMailStore,
    sender: &Member,
    peer: &Member,
    chat: Chat,
    line: &mut Line,
    message: EmailImport,
    attached: Option<&Attached>,
) -> Result<()> {
    let access = mailbox_access(conn, peer)?;
    if access.is_none() {
        return store.finish_chat_line(sender.account, line, LineState::Failed);
    }
    let chat = chat.for_peer(&sender.key);
    if access == Some(ChatAccess::Off) {
        let received = store.chat_receipt(peer.account, &chat, &line.line_id)?;
        return store.finish_chat_line(
            sender.account,
            line,
            if received {
                LineState::Delivered
            } else {
                LineState::ChatDisabled
            },
        );
    }
    // Without their pins they get no copy, unless an earlier try gave them one.
    if attached.is_some_and(|attached| !attached.ready)
        && !store.chat_receipt(peer.account, &chat, &line.line_id)?
    {
        return store.finish_chat_line(sender.account, line, LineState::Failed);
    }
    let state = match store.file_chat_copy(
        peer.account,
        peer.quota,
        &chat,
        &line.line_id,
        &message,
        files_of(attached),
        false,
    ) {
        Ok(_) => {
            if let Some(service) = attached.and_then(|attached| attached.service.as_ref()) {
                service.filed("peer filed");
            }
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

fn encoded_part(kind: ContentType<'static>, text: &str) -> Result<MimePart<'static>> {
    // Keep the exact bytes for retries, including whitespace and line endings.
    let mut encoded = Vec::new();
    mail_builder::encoders::base64::base64_encode_mime(text.as_bytes(), &mut encoded, false)?;
    Ok(MimePart::new(kind, String::from_utf8(encoded)?).transfer_encoding("base64"))
}

fn compose(
    sender: &Member,
    peer: &Member,
    topic: &str,
    text: &str,
    files: &[ChatFile],
) -> Result<Vec<u8>> {
    compose_addresses(&sender.address, &peer.address, topic, text, files)
}

fn compose_addresses(
    from: &str,
    to: &str,
    topic: &str,
    text: &str,
    files: &[ChatFile],
) -> Result<Vec<u8>> {
    let mut body = encoded_part(
        ContentType::new("text/plain").attribute("charset", "utf-8"),
        text,
    )?;
    if !files.is_empty() {
        let record = encoded_part(ContentType::new(RECORD_TYPE), &record(files))?;
        body = MimePart::new("multipart/mixed", vec![body, record]);
    }
    for address in [from, to] {
        email::header_value(address).map_err(|_| Refusal::Recipient)?;
        if address.contains(['<', '>', ',', ':', ';', '(', ')']) {
            return Err(Refusal::Recipient.into());
        }
    }
    let mut raw = Vec::new();
    let message_id = format!("{}@{}", Uuid::new_v4(), domain(from));
    MessageBuilder::new()
        .from(from)
        .to(to)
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
