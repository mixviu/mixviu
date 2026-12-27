//! Bus citizen for the `blob.*` namespace: metadata commands, owner-tagged
//! pin events, GC sweep events and the props tree.
//!
//! blobd registers at Bus principal version 2 on a verified Unix
//! connection and declares a remote kind for every command
//! ([`remote_kind`]): `blob.has` and `blob.lane.get` are free queries for
//! every admitted member; the writes and `blob.fetch` are intents and the
//! other reads are private, so a remote caller needs an allow on this
//! node; `blob.put` names a path here, so it refuses one even then.
//! The caller comes from the verified delivery, never from the
//! request: where a command would act for an owner, a remote caller's `owner`
//! argument is ignored, and the owner is the account and node the broker
//! vouches for. The reads take it to choose among what the caller may see. Quotas are correctness,
//! not authorisation. Bytes never ride a frame: this namespace is
//! metadata only; the byte lane moves them. Every event publish carries
//! `retain: false` — noded's `topic.publish` defaults to `retain: true`,
//! which would replay the last event to any late subscriber.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use bus::bus::BusMessage;
use bus::native_client::{
    Delivery, IncomingCommand, NodedClient, UnixConnectOptions, UnixConnectOutcome,
    VerifiedConnection,
};
use bus::native_session::{Caller, RemoteKind};
use mds::blob::{self, PutMode};
use mds::types::BlobHash;
use serde_json::{Value, json};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tracing::{debug, error, info, warn};

use crate::core::reference::{self};
use crate::core::store::{PRIVATE_OWNER_PREFIX, PutOptions, StatInfo, Store, StoreError};
use crate::fetch::{FetchTarget, Fetcher, SubmitOutcome, TOPIC_FETCHED};
use crate::props::{BlobProps, PropsInput, props_diff_events};

pub const DEFAULT_SERVICE: &str = "blobd";
pub const TOPIC_PINNED: &str = "blob.pinned";
pub const TOPIC_UNPINNED: &str = "blob.unpinned";
pub const TOPIC_SWEPT: &str = "blob.swept";
pub const TOPIC_PROPS_CHANGED: &str = "blob.props.changed";

/// First retry after a lost or refused broker connection. It doubles up to
/// the cap, as the supervised Bus client does, and resets after a session
/// that registered: a broker restart is back within a second, not a minute.
const BROKER_RECONNECT_FIRST: Duration = Duration::from_millis(250);
const BROKER_RECONNECT_CAP: Duration = Duration::from_secs(30);
const OP_TIMEOUT: Duration = Duration::from_secs(60);

fn next_reconnect_delay(current: Duration) -> Duration {
    current.saturating_mul(2).min(BROKER_RECONNECT_CAP)
}

/// Who sent a command, as the broker vouched for it on the verified
/// connection. Owned, so the blocking dispatch can carry it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallerId {
    /// A verified local principal on this node's Unix socket.
    Local,
    /// A caller on an admitted mesh link: its node, and its account when
    /// the origin broker resolved one.
    Remote {
        node: String,
        account: Option<String>,
    },
    /// No broker identity (an unstamped delivery).
    Anonymous,
}

impl CallerId {
    pub fn from_caller(caller: Caller<'_>) -> Self {
        match caller {
            Caller::Local(_) => Self::Local,
            Caller::Remote(peer) => Self::Remote {
                node: peer.node.clone(),
                account: peer
                    .account
                    .name_resolved
                    .then(|| peer.account.name.clone()),
            },
            Caller::Anonymous => Self::Anonymous,
        }
    }
}

/// The remote kind blobd declares for each command (Fable's 25 Dec lanes
/// ruling, section 2). `query` is free to every admitted member and
/// refused for a peer set to `none`; `intent` and `private` need an allow
/// for a remote caller. `blob.list` and the other reads stay private: a
/// free listing would let any member enumerate hashes and fetch them.
pub fn remote_kind(command: &str) -> RemoteKind {
    match command {
        // The descriptor list: no store data.
        "HELP" | "app.describe" => RemoteKind::Query,
        "blob.has" | "blob.lane.get" => RemoteKind::Query,
        "blob.put" | "blob.pin" | "blob.unpin" | "blob.gc" | "blob.fetch" | "blob.upload.abort" => {
            RemoteKind::Intent
        }
        _ => RemoteKind::Private,
    }
}

/// The per-command remote kinds published with `noded.commands.set`.
pub fn remote_manifest() -> Vec<bus::CommandManifestEntry> {
    manifest()
        .into_iter()
        .map(|command| bus::CommandManifestEntry::Kind {
            kind: remote_kind(&command.name),
            name: command.name,
        })
        .collect()
}

/// blobd's own admission, behind the broker's: a query is open; any other
/// command needs a local principal or a remote caller whose account the
/// origin resolved. It holds on a node whose broker only observes.
fn admits(command: &str, caller: &CallerId) -> bool {
    remote_kind(command) == RemoteKind::Query
        || match caller {
            CallerId::Local => true,
            CallerId::Remote { account, .. } => account.is_some(),
            CallerId::Anonymous => false,
        }
}

fn caller_required(command: &str, caller: &CallerId) -> (u8, String, Vec<BusEvent>) {
    let (cause, hint) = match caller {
        CallerId::Remote { node, .. } => (
            "unresolved_account",
            format!(
                "The calling node {node} vouched for no account name for this caller, so blobd cannot name an owner. Call from an account that exists by name on {node}, or use blob.has and blob.lane.get, which need none."
            ),
        ),
        _ => (
            "no_broker_identity",
            "This delivery carries no broker identity. Call over the local Unix Bus socket; for mesh calls, the destination node needs noded.remote_policy=enforce and an allow for this command. blob.has and blob.lane.get need none.".to_string(),
        ),
    };
    (
        10,
        json!({
            "error": "caller identity required",
            "cause": cause,
            "command": command,
            "hint": hint,
        })
        .to_string(),
        Vec::new(),
    )
}

/// The pin and quota owner. A local caller may name one (`owner`), else
/// its registered name. A remote caller's `owner` argument is ignored:
/// the owner is the account and node the broker vouches for.
fn owner_for(command: &IncomingCommand, args: &Value, caller: &CallerId) -> String {
    match caller {
        CallerId::Remote {
            node,
            account: Some(account),
        } => format!("{account}@{node}"),
        CallerId::Remote {
            node,
            account: None,
        } => node.clone(),
        CallerId::Local | CallerId::Anonymous => owner_from(command, args),
    }
}

/// Most ids one `blob.has` may ask about. It is free to every member, so
/// its cost per call is bounded; today's callers (the fetch fan-out) ask
/// about one id.
pub(crate) const MAX_HAS_IDS: usize = 256;

/// One `retain: false` publication queued by a dispatch or a fetch
/// completion.
pub struct BusEvent {
    pub(crate) topic: &'static str,
    pub(crate) message: BusMessage,
}

/// Whether pins already read hold a private one.
fn held_private(pins: &[String]) -> bool {
    pins.iter().any(|pin| pin.starts_with(PRIVATE_OWNER_PREFIX))
}

/// The event for a pin that came or went. A private file has none, whichever
/// of its owners it is about: a subscriber may be on another node, and the
/// event names the hash and owner. When the store can't say, it stays quiet.
pub(crate) fn pin_event(
    store: &Store,
    topic: &'static str,
    hash: &BlobHash,
    owner: &str,
) -> Option<BusEvent> {
    if owner.starts_with(PRIVATE_OWNER_PREFIX) || store.private(hash).unwrap_or(true) {
        return None;
    }
    Some(domain_event(
        topic,
        json!({"blob": reference::blob_id(hash), "owner": owner}),
    ))
}

/// The dispatching citizen: a store plus its instance identity and
/// the fetch machinery.
pub struct Citizen {
    store: Arc<Store>,
    service: String,
    instance: String,
    lane_bind: Option<SocketAddr>,
    fetcher: Arc<Fetcher>,
    /// Whether the store last failed to say what other nodes may see.
    blind: AtomicBool,
    /// Commands admitted at once on a connection ([`MAX_IN_FLIGHT`];
    /// tests lower it).
    pub(crate) max_in_flight: usize,
    /// TEST ONLY (M2): per-command artificial dispatch latency, slept at
    /// the top of `dispatch` (on the blocking pool) so the connection
    /// loop's concurrency test can hold one command without a multi-GiB
    /// blob.
    #[cfg(test)]
    pub(crate) slow_commands: BTreeMap<String, Duration>,
}

impl Citizen {
    pub fn new(
        store: Arc<Store>,
        service: String,
        instance: String,
        lane_bind: Option<SocketAddr>,
        fetcher: Arc<Fetcher>,
    ) -> Self {
        Self {
            store,
            service,
            instance,
            lane_bind,
            fetcher,
            blind: AtomicBool::new(false),
            max_in_flight: MAX_IN_FLIGHT,
            #[cfg(test)]
            slow_commands: BTreeMap::new(),
        }
    }

    /// Synchronous dispatch: Bus command and its broker-vouched caller
    /// in, `(rc, body, events)` out. Store work is blocking file/SQLite
    /// IO, so the connection loop runs this on the blocking pool.
    pub fn dispatch_from(
        &self,
        command: &IncomingCommand,
        caller: &CallerId,
    ) -> (u8, String, Vec<BusEvent>) {
        #[cfg(test)]
        if let Some(delay) = self.slow_commands.get(&command.command) {
            std::thread::sleep(*delay);
        }
        if !admits(&command.command, caller) {
            return caller_required(&command.command, caller);
        }
        self.dispatch_inner(command, caller)
            .unwrap_or_else(|e| (10, error_body(&e), Vec::new()))
    }

    /// A verified local caller's dispatch.
    #[cfg(test)]
    pub(crate) fn dispatch(&self, command: &IncomingCommand) -> (u8, String, Vec<BusEvent>) {
        self.dispatch_from(command, &CallerId::Local)
    }

    fn dispatch_inner(
        &self,
        command: &IncomingCommand,
        caller: &CallerId,
    ) -> Result<(u8, String, Vec<BusEvent>), StoreError> {
        let args = resolve_args(command);

        if let Some(suffix) = command.command.strip_prefix("blob.props.") {
            return Ok(self.props_dispatch(suffix, args.as_ref()));
        }

        match command.command.as_str() {
            "HELP" | "app.describe" => Ok((0, json!(manifest()).to_string(), Vec::new())),
            "blob.put" => self.command_put(command, args.as_ref(), caller),
            "blob.stat" => self.command_stat(args.as_ref(), caller),
            "blob.path" => self.command_path(args.as_ref(), caller),
            "blob.url" => self.command_url(args.as_ref(), caller),
            "blob.has" => self.command_has(args.as_ref(), caller),
            "blob.lane.get" => self.command_lane_get(args.as_ref()),
            "blob.pin" => self.command_pin(command, args.as_ref(), true, caller),
            "blob.unpin" => self.command_pin(command, args.as_ref(), false, caller),
            "blob.list" => self.command_list(args.as_ref(), caller),
            "blob.quota" => self.command_quota(args.as_ref(), caller),
            "blob.gc" => self.command_gc(args.as_ref(), caller),
            "blob.info" => Ok(self.command_info()),
            "blob.fetch" => self.command_fetch(command, args.as_ref(), caller),
            "blob.upload.list" => {
                let owner = args
                    .as_ref()
                    .and_then(|a| a.get("owner"))
                    .map(|v| {
                        v.as_str()
                            .ok_or_else(|| StoreError::BadRequest("owner must be a string".into()))
                    })
                    .transpose()?;
                let uploads = self
                    .store
                    .upload_list(owner)?
                    .iter()
                    .filter_map(|s| {
                        if *caller == CallerId::Local {
                            Some(s.to_json())
                        } else if s.owner.starts_with(PRIVATE_OWNER_PREFIX) {
                            None
                        } else {
                            Some(s.to_json_for_others())
                        }
                    })
                    .collect::<Vec<_>>();
                Ok((0, json!({"uploads": uploads}).to_string(), Vec::new()))
            }
            "blob.upload.abort" => {
                let id = args
                    .as_ref()
                    .and_then(|a| a.get("upload"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| StoreError::BadRequest("upload string is required".into()))?;
                self.store.upload_abort(id)?;
                Ok((
                    0,
                    json!({"aborted": true, "upload": id}).to_string(),
                    Vec::new(),
                ))
            }
            other => Err(StoreError::BadRequest(format!(
                "unknown blob command: {other}"
            ))),
        }
    }

    // ---- Commands ----

    fn command_put(
        &self,
        command: &IncomingCommand,
        args: Option<&Value>,
        caller: &CallerId,
    ) -> Result<(u8, String, Vec<BusEvent>), StoreError> {
        // The path is one on this node: it could name any file blobd can
        // read, a private one included.
        if *caller != CallerId::Local {
            return Ok(refusal(
                "local_only",
                "blob.put reads a path on the node that runs it, so it answers only callers on this node. Run blob.put on the node that has the file, then blob.fetch it here with from set to that node.",
            ));
        }
        let args =
            args.ok_or_else(|| StoreError::BadRequest("blob.put requires a JSON body".into()))?;
        let path = args
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| StoreError::BadRequest("blob.put requires a path".into()))?;
        let mode = match args.get("mode").and_then(Value::as_str) {
            None | Some("copy") => PutMode::Copy,
            Some("reflink") => PutMode::Reflink,
            Some("hardlink") => PutMode::HardLink,
            Some(other) => {
                return Err(StoreError::BadRequest(format!(
                    "blob.put mode {other:?} is not one of copy|reflink|hardlink"
                )));
            }
        };
        let owner = owner_for(command, args, caller);
        let opts = PutOptions {
            owner: &owner,
            mime: args.get("mime").and_then(Value::as_str),
            name: args.get("name").and_then(Value::as_str),
            mode,
            immutable: args
                .get("immutable")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        };

        let before = self.props_input()?;
        let outcome = self.store.put(std::path::Path::new(path), &opts)?;
        let mut events = Vec::new();
        if outcome.newly_pinned {
            events.extend(pin_event(
                &self.store,
                TOPIC_PINNED,
                &outcome.reference.hash,
                &owner,
            ));
        }
        self.append_props_events(before, &mut events);
        Ok((0, outcome.reference.to_json().to_string(), events))
    }

    fn command_stat(
        &self,
        args: Option<&Value>,
        caller: &CallerId,
    ) -> Result<(u8, String, Vec<BusEvent>), StoreError> {
        let hash = blob_arg(args)?;
        // The one command that reads first: a file that turns private between
        // the two is hidden, and so is one that was private when it was read.
        let mut stat = self.store.stat(&hash);
        if self.hidden(&hash, caller)
            || *caller != CallerId::Local && !matches!(&stat, Ok(stat) if !held_private(&stat.pins))
        {
            stat = Ok(StatInfo::default());
        }
        let stat = stat?;
        let body = json!({
            "present": stat.present,
            "size": stat.size,
            "mime": stat.mime,
            "name": stat.name,
            "pins": stat.pins,
            "origin": stat.origin,
            "first_put": stat.first_put,
        });
        Ok((0, body.to_string(), Vec::new()))
    }

    fn command_path(
        &self,
        args: Option<&Value>,
        caller: &CallerId,
    ) -> Result<(u8, String, Vec<BusEvent>), StoreError> {
        let hash = blob_arg(args)?;
        self.refuse_private(&hash, caller)?;
        let path = self.store.path(&hash)?;
        Ok((0, json!({"path": path}).to_string(), Vec::new()))
    }

    fn command_url(
        &self,
        args: Option<&Value>,
        caller: &CallerId,
    ) -> Result<(u8, String, Vec<BusEvent>), StoreError> {
        let hash = blob_arg(args)?;
        let Some(lane) = self.lane_bind.as_ref() else {
            return Ok(refusal(
                "no_lane",
                "This blobd has no byte lane (lane_bind is unset), so it has no URL to give. On this node, read the bytes at the path from blob.path; from another node, blob.fetch the blob there.",
            ));
        };
        // The URL is only truthful while this node holds the bytes and
        // the lane gives them out.
        self.refuse_private(&hash, caller)?;
        self.store.path(&hash)?;
        // Another node was answered above. If the file has turned private
        // since, the lane refuses the URL.
        if *caller == CallerId::Local && !self.store.offered(&hash)? {
            return Ok(refusal(
                "private",
                "This is a private file, or one that nobody pins any more, so the byte lane doesn't serve it. Ask the service that holds it for a download; on this node, blob.path gives its path.",
            ));
        }
        let url = format!("http://{lane}/blob/{}", blob::hex(&hash));
        Ok((0, json!({"url": url}).to_string(), Vec::new()))
    }

    fn command_has(
        &self,
        args: Option<&Value>,
        caller: &CallerId,
    ) -> Result<(u8, String, Vec<BusEvent>), StoreError> {
        let args =
            args.ok_or_else(|| StoreError::BadRequest("blob.has requires a JSON body".into()))?;
        let ids = args
            .get("blobs")
            .and_then(Value::as_array)
            .ok_or_else(|| StoreError::BadRequest("blob.has requires blobs: [ids]".into()))?;
        if ids.len() > MAX_HAS_IDS {
            return Ok(refusal(
                "too_many_blobs",
                &format!(
                    "blob.has takes at most {MAX_HAS_IDS} ids per call (got {}). Split the list into calls of {MAX_HAS_IDS} or fewer.",
                    ids.len()
                ),
            ));
        }
        let mut hashes = Vec::with_capacity(ids.len());
        for id in ids {
            let id = id.as_str().ok_or_else(|| {
                StoreError::BadRequest("blob.has: every entry must be a blob id string".into())
            })?;
            hashes.push(parse_id(id)?);
        }
        let (present, missing): (Vec<_>, Vec<_>) = if *caller == CallerId::Local {
            self.store.has(&hashes)?
        } else {
            // Private files are missing to everyone outside this node.
            hashes
                .into_iter()
                .partition(|hash| !self.hidden(hash, caller))
        };
        let body = json!({
            "present": present.iter().map(reference::blob_id).collect::<Vec<_>>(),
            "missing": missing.iter().map(reference::blob_id).collect::<Vec<_>>(),
        });
        Ok((0, body.to_string(), Vec::new()))
    }

    /// `blob.lane.get {blob}` → `{port}`: the free query a fetching node
    /// asks before it opens the lane. Only the port: the reader takes the
    /// host from the signed inventory, never from this reply. Refused,
    /// with a hint, when this node has no lane or does not hold the blob.
    fn command_lane_get(
        &self,
        args: Option<&Value>,
    ) -> Result<(u8, String, Vec<BusEvent>), StoreError> {
        let hash = blob_arg(args)?;
        let Some(lane) = self.lane_bind else {
            return Ok(refusal(
                "no_lane",
                "This blobd has no byte lane (lane_bind is unset). Ask the other members with blob.has, then blob.lane.get a holder.",
            ));
        };
        if !matches!(self.store.offered(&hash), Ok(true)) {
            return Ok(refusal(
                "not_held",
                "This node does not hold the blob. Ask the other members with blob.has, then blob.lane.get a holder.",
            ));
        }
        Ok((0, json!({"port": lane.port()}).to_string(), Vec::new()))
    }

    /// Whether `caller` must be told that this node doesn't hold `hash`. Only
    /// other nodes are, and also when the store can't say: an error would give
    /// away that there is something here to ask about. Ask this first, not
    /// after a look at the file, so that an absent one takes the same steps.
    fn hidden(&self, hash: &BlobHash, caller: &CallerId) -> bool {
        if *caller == CallerId::Local {
            return false;
        }
        match self.store.offered(hash) {
            Ok(offered) => {
                self.blind.store(false, Ordering::Relaxed);
                !offered
            }
            Err(error) => {
                // Once: another node decides how often this runs.
                if !self.blind.swap(true, Ordering::Relaxed) {
                    warn!(
                        "the store can't say what other nodes may see, so they are told that nothing is here: {error}"
                    );
                }
                true
            }
        }
    }

    /// Another node can't pin a private file by its hash: that pin would
    /// outlive the file's own and then open it to the lane. It reads as a
    /// blob this node doesn't hold.
    fn refuse_private(&self, hash: &BlobHash, caller: &CallerId) -> Result<(), StoreError> {
        if self.hidden(hash, caller) {
            return Err(StoreError::NotPresent(blob::hex(hash)));
        }
        Ok(())
    }

    fn command_pin(
        &self,
        command: &IncomingCommand,
        args: Option<&Value>,
        pin: bool,
        caller: &CallerId,
    ) -> Result<(u8, String, Vec<BusEvent>), StoreError> {
        let args = args.ok_or_else(|| {
            StoreError::BadRequest(format!(
                "blob.{} requires a JSON body",
                if pin { "pin" } else { "unpin" }
            ))
        })?;
        let hash = blob_arg(Some(args))?;
        let owner = owner_for(command, args, caller);
        let hidden = self.hidden(&hash, caller);
        if pin && hidden {
            return Err(StoreError::NotPresent(blob::hex(&hash)));
        }

        // Another node may let go of a pin it had before the file turned
        // private, but isn't told that there was one to let go of: the reply
        // is the one for an absent file, and no event goes out.
        let before = if hidden {
            None
        } else {
            Some(self.props_input()?)
        };
        let changed = if pin {
            self.store.pin(&hash, &owner)?
        } else {
            self.store.unpin(&hash, &owner)? && !hidden
        };
        let mut events = Vec::new();
        if changed {
            // One body shape for every blob.pinned/blob.unpinned
            // producer (put, pin, fetch): {blob, owner} — the topic is
            // the type (n1).
            let topic = if pin { TOPIC_PINNED } else { TOPIC_UNPINNED };
            events.extend(pin_event(&self.store, topic, &hash, &owner));
        }
        if let Some(before) = before {
            self.append_props_events(before, &mut events);
        }
        Ok((
            0,
            json!({"blob": reference::blob_id(&hash), "owner": owner, "pinned": changed})
                .to_string(),
            events,
        ))
    }

    fn command_list(
        &self,
        args: Option<&Value>,
        caller: &CallerId,
    ) -> Result<(u8, String, Vec<BusEvent>), StoreError> {
        let owner = args.and_then(|a| a.get("owner")).and_then(Value::as_str);
        let limit = args
            .and_then(|a| a.get("limit"))
            .and_then(Value::as_u64)
            .unwrap_or(100)
            .clamp(1, 1000) as usize;
        let mut cursor = match args.and_then(|a| a.get("cursor")).and_then(Value::as_str) {
            Some(c) => Some(parse_id(c)?),
            None => None,
        };
        let mut blobs = Vec::new();
        let mut next = None;
        // Hidden rows may lie between the visible ones: read more at a time.
        let page = if *caller == CallerId::Local {
            limit
        } else {
            limit.max(256)
        };
        loop {
            let rows = self.store.list(owner, page, cursor.as_ref())?;
            let ended = rows.len() < page;
            for row in rows {
                cursor = Some(row.hash);
                // Another node sees neither a private file nor its hash, so
                // it is skipped here and is never the cursor.
                if blobs.len() == limit
                    || self.hidden(&row.hash, caller)
                    || (*caller != CallerId::Local && held_private(&row.pins))
                {
                    continue;
                }
                next = Some(reference::blob_id(&row.hash));
                blobs.push(json!({
                    "blob": reference::blob_id(&row.hash),
                    "size": row.size,
                    "mime": row.mime,
                    "name": row.name,
                    "origin": row.origin,
                    "first_put": row.first_put,
                    "pins": row.pins,
                }));
            }
            if ended || blobs.len() == limit {
                break;
            }
        }
        Ok((
            0,
            json!({"blobs": blobs, "next": next}).to_string(),
            Vec::new(),
        ))
    }

    fn command_quota(
        &self,
        args: Option<&Value>,
        caller: &CallerId,
    ) -> Result<(u8, String, Vec<BusEvent>), StoreError> {
        let owner = args.and_then(|a| a.get("owner")).and_then(Value::as_str);
        let report = if *caller == CallerId::Local {
            self.store.quota_report(owner)?
        } else {
            self.store.quota_report_for_others(owner)?
        };
        let owners: serde_json::Map<String, Value> = report
            .owners
            .iter()
            .map(|(name, q)| {
                (
                    name.clone(),
                    json!({"used": q.used, "limit": q.limit, "reserved": q.reserved}),
                )
            })
            .collect();
        let body = json!({
            "owners": owners,
            "total": {
                "used": report.total.used,
                "limit": report.total.limit,
                "reserved": report.total.reserved,
            },
        });
        Ok((0, body.to_string(), Vec::new()))
    }

    fn command_gc(
        &self,
        args: Option<&Value>,
        caller: &CallerId,
    ) -> Result<(u8, String, Vec<BusEvent>), StoreError> {
        let dry_run = args
            .and_then(|a| a.get("dry_run"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let before = self.props_input()?;
        let sweep = self.store.gc(dry_run)?;
        let mut events = Vec::new();
        if !dry_run && !sweep.swept.is_empty() {
            events.push(domain_event(
                TOPIC_SWEPT,
                json!({"count": sweep.swept.len()}),
            ));
        }
        self.append_props_events(before, &mut events);
        let swept = sweep.swept.len();
        let body = json!({
            "dry_run": dry_run,
            "count": swept,
            "bytes_freed": sweep.bytes_freed,
            // The hashes may be of private files; another node gets the count.
            "swept": if *caller == CallerId::Local { sweep.swept } else { Vec::new() },
            "skipped": {
                "referenced": sweep.skipped_referenced,
                "pinned": sweep.skipped_pinned,
                "young": sweep.skipped_young,
            },
        });
        Ok((0, body.to_string(), events))
    }

    /// `blob.fetch {blob, from?, owner?}`: **replies immediately**,
    /// never a deferred reply (the 30 s mesh response timeout cannot
    /// carry a multi-GiB pull). Completion is the `blob.fetched`
    /// event plus the `blob.stat` transition. `blob` is a `b3:` id or
    /// a full reference (the reference's `origin` — and an `instance`
    /// member, if present — drive first-try resolution; `from`
    /// overrides the node).
    fn command_fetch(
        &self,
        command: &IncomingCommand,
        args: Option<&Value>,
        caller: &CallerId,
    ) -> Result<(u8, String, Vec<BusEvent>), StoreError> {
        let args =
            args.ok_or_else(|| StoreError::BadRequest("blob.fetch requires a JSON body".into()))?;
        let (hash, mut origin, mut instance) = match args.get("blob") {
            Some(Value::String(id)) => (parse_id(id)?, None, None),
            Some(value @ Value::Object(_)) => {
                let id = value.get("blob").and_then(Value::as_str).ok_or_else(|| {
                    StoreError::BadRequest("blob.fetch: a reference object needs a blob id".into())
                })?;
                let hash = parse_id(id)?;
                let origin = value
                    .get("origin")
                    .and_then(Value::as_str)
                    .map(String::from);
                let instance = value
                    .get("instance")
                    .and_then(Value::as_str)
                    .map(String::from);
                (hash, origin, instance)
            }
            _ => {
                return Err(StoreError::BadRequest(
                    "blob.fetch requires a blob id or a reference object".into(),
                ));
            }
        };
        if let Some(from) = args.get("from").and_then(Value::as_str) {
            origin = Some(from.to_string());
        }
        if let Some(name) = args.get("instance").and_then(Value::as_str) {
            instance = Some(name.to_string());
        }
        let owner = owner_for(command, args, caller);
        let id = reference::blob_id(&hash);

        // If the CAS already has it, pin to the caller and done — the
        // reply is the completion. For another node a private file is not
        // here, so that fetch goes on like any other.
        let away = *caller != CallerId::Local;
        if !self.hidden(&hash, caller)
            && matches!(blob::exists(&self.store.blobs_root(), &hash), Ok(true))
        {
            let before = self.props_input()?;
            let changed = self.store.pin(&hash, &owner)?;
            let mut events = Vec::new();
            if changed {
                events.extend(pin_event(&self.store, TOPIC_PINNED, &hash, &owner));
            }
            self.append_props_events(before, &mut events);
            let body = json!({
                "accepted": true,
                "blob": id,
                "origin": origin,
                "in_flight": false,
                "queued": false,
                "present": true,
            });
            return Ok((0, body.to_string(), events));
        }

        let target = origin.as_ref().map(|node| FetchTarget {
            node: node.clone(),
            instance: instance.clone(),
        });
        let before = self.props_input()?;
        let outcome = self.fetcher.submit(hash, target, owner, away);
        if outcome == SubmitOutcome::Busy {
            return Err(StoreError::Busy(
                "the fetch queue is full (fetch_queue_max)",
            ));
        }
        // in_flight: this call joined an existing fetch rather than
        // admitting a new one. queued: the fetch this call rides —
        // new or joined — is waiting for a concurrency slot.
        let in_flight = matches!(outcome, SubmitOutcome::Joined { .. });
        let queued = matches!(
            outcome,
            SubmitOutcome::Queued | SubmitOutcome::Joined { queued: true }
        );
        let mut events = Vec::new();
        self.append_props_events(before, &mut events);
        let body = json!({
            "accepted": true,
            "blob": id,
            "origin": origin,
            "in_flight": in_flight,
            "queued": queued,
            "present": false,
        });
        Ok((0, body.to_string(), events))
    }

    fn command_info(&self) -> (u8, String, Vec<BusEvent>) {
        let build = buildinfo::build_info!();
        let counts = self
            .store
            .counts()
            .map(|(blobs, pins)| json!({"blobs": blobs, "pins": pins}))
            .unwrap_or(Value::Null);
        let body = json!({
            "name": self.service,
            "schema": "blob.v1",
            "binary": build.pkg,
            "version": build.version,
            "git_sha": build.git_sha,
            "git_dirty": build.git_dirty,
            "build_time": build.build_time,
            "root": self.store.root(),
            "instance": self.instance,
            "lane_bind": self.lane_bind.map(|a| a.to_string()),
            "counts": counts,
            "uploads": self.store.upload_counts().map(|(active,reserved)|
                json!({"active": active, "reserved_bytes": reserved})).unwrap_or(Value::Null),
        });
        (0, body.to_string(), Vec::new())
    }

    // ---- Props ----

    fn props_input(&self) -> Result<PropsInput, StoreError> {
        let (counts_blobs, counts_pins) = self.store.counts()?;
        let quota = self.store.quota_report(None)?;
        let gauges = self.fetcher.gauges();
        Ok(PropsInput {
            lane_bind: self
                .lane_bind
                .as_ref()
                .map(|a| a.to_string())
                .unwrap_or_default(),
            lane_port: self.lane_bind.map(|a| a.port()).unwrap_or(0),
            root: self.store.root().display().to_string(),
            instance: self.instance.clone(),
            counts_blobs,
            counts_pins,
            quota_total_used: quota.total.used,
            quota_total_limit: quota.total.limit,
            generation: self.store.generation(),
            fetch_in_flight: gauges.in_flight,
            fetch_queued: gauges.queued,
            fetch_completed: gauges.completed,
            fetch_failed: gauges.failed,
        })
    }

    fn props_dispatch(&self, suffix: &str, args: Option<&Value>) -> (u8, String, Vec<BusEvent>) {
        if suffix == "watch" {
            return (
                0,
                json!({
                    "topic": TOPIC_PROPS_CHANGED,
                    "domain_topics": [
                        TOPIC_PINNED,
                        TOPIC_UNPINNED,
                        TOPIC_SWEPT,
                        TOPIC_FETCHED,
                    ],
                    "generation": self.store.generation(),
                    "bootstrap": "subscribe on this connection, then read blob.props.get",
                })
                .to_string(),
                Vec::new(),
            );
        }
        match self.props_input() {
            Ok(input) => {
                let props = BlobProps::new(&input);
                let response = props::bus::dispatch_props(&props, suffix, args, true);
                (response.rc.clamp(0, 255) as u8, response.body, Vec::new())
            }
            Err(e) => (10, error_body(&e), Vec::new()),
        }
    }

    /// Diff the props tree around a mutation into `blob.props.changed`
    /// events (transient leaves excluded by the shared differ).
    fn append_props_events(&self, before: PropsInput, events: &mut Vec<BusEvent>) {
        let after = match self.props_input() {
            Ok(input) => input,
            Err(_) => return,
        };
        events.extend(props_diff_events(&before, &after));
    }
}

// ---- Helpers ----

fn owner_from(command: &IncomingCommand, args: &Value) -> String {
    args.get("owner")
        .and_then(Value::as_str)
        .map(String::from)
        .unwrap_or_else(|| {
            if command.from.is_empty() {
                "unknown".into()
            } else {
                command.from.clone()
            }
        })
}

fn blob_arg(args: Option<&Value>) -> Result<BlobHash, StoreError> {
    let args = args
        .ok_or_else(|| StoreError::BadRequest("a JSON body with a blob id is required".into()))?;
    let id = args
        .get("blob")
        .and_then(Value::as_str)
        .ok_or_else(|| StoreError::BadRequest("a blob id is required".into()))?;
    parse_id(id)
}

fn parse_id(id: &str) -> Result<BlobHash, StoreError> {
    reference::parse_blob_id(id).ok_or_else(|| StoreError::InvalidBlob(id.to_string()))
}

fn error_body(e: &StoreError) -> String {
    json!({"error": e.to_string(), "hint": error_hint(e)}).to_string()
}

/// What to do about a refused command (helpful refusals).
fn error_hint(e: &StoreError) -> &'static str {
    match e {
        StoreError::InvalidBlob(_) => "Blob ids are b3: followed by 64 lower-case hex digits.",
        StoreError::NotPresent(_) | StoreError::Vanished(_) => {
            "This node does not hold the blob. blob.fetch it from a holder, or blob.put it on the node that has the file."
        }
        StoreError::QuotaOwner { .. } | StoreError::QuotaTotal { .. } => {
            "Free space with blob.unpin and blob.gc, or raise quota_owner or quota_total_bytes in this node's blobd config."
        }
        StoreError::BadRequest(_) => "Send HELP to blobd for each command's arguments.",
        StoreError::SourceInsideStore => {
            "The path is inside blobd's own store. Copy the file somewhere outside the store root, then blob.put that copy."
        }
        StoreError::Busy(_) => "Retry after the running work finishes.",
        StoreError::UploadMissing
        | StoreError::UploadConflict { .. }
        | StoreError::UploadLimit
        | StoreError::UploadVerify => {
            "Read the session with blob.upload.list, abort it with blob.upload.abort, then start the upload again."
        }
        StoreError::Locked(_)
        | StoreError::Mds(_)
        | StoreError::Db(_)
        | StoreError::CorruptInteger { .. }
        | StoreError::Io(_) => "The store failed on this node. Check this node's blobd log.",
    }
}

/// A refusal this citizen makes itself, with its hint.
fn refusal(error: &str, hint: &str) -> (u8, String, Vec<BusEvent>) {
    (
        10,
        json!({"error": error, "hint": hint}).to_string(),
        Vec::new(),
    )
}

pub(crate) fn domain_event(topic: &'static str, body: Value) -> BusEvent {
    let mut message = BusMessage::new();
    message.set("command", topic);
    message.body = body.to_string();
    BusEvent { topic, message }
}

/// Arguments are resolved in this order: JSON from the Bus `args`
/// header, the command's non-null `args` value, then JSON parsed from
/// the raw body.
fn resolve_args(command: &IncomingCommand) -> Option<Value> {
    if let Some(args) = command.header("args")
        && let Ok(value) = serde_json::from_str(args)
    {
        return Some(value);
    }
    if !command.args.is_null() {
        return Some(command.args.clone());
    }
    if !command.body.is_empty()
        && let Ok(value) = serde_json::from_str(&command.body)
    {
        return Some(value);
    }
    None
}

/// `IncomingCommand` is not `Clone`; the blocking pool needs an owned
/// copy, and every field is.
fn clone_command(command: &IncomingCommand) -> IncomingCommand {
    IncomingCommand {
        generation: command.generation,
        from: command.from.clone(),
        command: command.command.clone(),
        id: command.id.clone(),
        args: command.args.clone(),
        body: command.body.clone(),
        headers: command.headers.clone(),
    }
}

// ---- Connection lifetime ----

/// Where a dispatched command's reply and its events go. Production
/// wraps the live [`NodedClient`]; the M2 test records reply
/// timestamps. Splitting this from the client is what makes the
/// connection loop's concurrency testable without a broker.
/// `BoxFuture` (the crate's shared `Send` boxed future), the same
/// idiom the fetch traits use.
trait ReplySink: Send + Sync + 'static {
    /// One Bus reply. An Err means the reply channel is gone; the task
    /// drops the reply (the incoming channel closing is what triggers
    /// the reconnect).
    fn respond<'a>(
        &'a self,
        command: &'a IncomingCommand,
        rc: u8,
        body: &'a str,
    ) -> crate::fetch::BoxFuture<'a, Result<()>>;
    /// One `retain: false` event publication. An Err is the caller's
    /// to log; publishing stays best-effort.
    fn publish<'a>(&'a self, event: &'a BusEvent) -> crate::fetch::BoxFuture<'a, Result<()>>;
}

struct ClientSink(Arc<VerifiedConnection>);

impl ReplySink for ClientSink {
    fn respond<'a>(
        &'a self,
        command: &'a IncomingCommand,
        rc: u8,
        body: &'a str,
    ) -> crate::fetch::BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.0
                .client()
                .respond_parts(
                    &command.from,
                    &command.command,
                    command.id.as_deref(),
                    rc,
                    body,
                )
                .await
        })
    }

    fn publish<'a>(&'a self, event: &'a BusEvent) -> crate::fetch::BoxFuture<'a, Result<()>> {
        Box::pin(async move { publish_event(self.0.client(), event).await })
    }
}

/// Run the reconnecting citizen loop. Does not return during normal
/// operation; returns on SIGINT/SIGTERM. `command_max_concurrent` bounds
/// how many dispatches run at once; a slow command (a multi-GiB
/// `blob.put`, a CAS-walking `blob.gc`) holds one permit, not the
/// connection (M2).
pub async fn serve(citizen: Arc<Citizen>, command_max_concurrent: usize) -> Result<()> {
    let (options, url) = broker_options()?;
    serve_until(
        citizen,
        command_max_concurrent,
        shutdown_signal()?,
        crate::shutdown::Shutdown::default(),
        &url,
        &options,
    )
    .await
}

/// The verified Unix broker endpoint and account, read once from the
/// environment and node config (`MIX_BUS_SOCKET`, `MIX_BROKER_ACCOUNT`,
/// `noded.unix_socket`, `noded.account`). Principal v2 needs the native
/// session, so an unverified TCP fallback is never taken.
pub(crate) fn broker_options() -> Result<(UnixConnectOptions, String)> {
    let (mut options, url) = bus::client_helpers::BrokerEnvironment::capture()
        .resolve()
        .context("resolve the verified Unix Bus endpoint")?;
    options.require_native_session = true;
    // The verified lane is bounded: past it the library refuses BUSY.
    options.incoming_capacity = Some(MAX_IN_FLIGHT);
    Ok((options, url))
}

/// One verified Unix registration at principal v2, with HELP and the
/// per-command remote kinds published on it.
async fn connect_verified(
    service: &str,
    url: &str,
    options: &UnixConnectOptions,
    provenance: bus::RegisterProvenance,
) -> Result<VerifiedConnection> {
    let UnixConnectOutcome::VerifiedUnix(connection) =
        NodedClient::connect_unix(service, url, options, Some(provenance)).await?
    else {
        anyhow::bail!("blobd requires a verified Unix broker connection");
    };
    connection.client().set_commands(manifest());
    connection.client().set_command_manifest(remote_manifest());
    Ok(connection)
}

pub(crate) async fn serve_until(
    citizen: Arc<Citizen>,
    command_max_concurrent: usize,
    shutdown: impl std::future::Future<Output = Result<()>>,
    lifecycle: crate::shutdown::Shutdown,
    url: &str,
    options: &UnixConnectOptions,
) -> Result<()> {
    use crate::shutdown::{AbortTask, CLOSE_TIMEOUT};
    tokio::pin!(shutdown);
    // The fetch dispatcher: one task per admitted download, living
    // across broker reconnects.
    let _dispatcher = citizen.fetcher.spawn_dispatcher().await.map(AbortTask);
    let build = buildinfo::build_info!();
    let provenance = bus::RegisterProvenance::from_parts(
        build.pkg,
        build.version,
        build.git_sha,
        build.git_dirty,
        build.build_time,
        buildinfo::now_rfc3339(),
    );
    let service = citizen.service.clone();
    let permits = Arc::new(Semaphore::new(command_max_concurrent.max(1)));

    let mut delay = BROKER_RECONNECT_FIRST;
    loop {
        let connection = tokio::select! {
            biased;
            result = &mut shutdown => {
                lifecycle.stop.cancel();
                return result;
            }
            connection = tokio::time::timeout(
            OP_TIMEOUT,
            connect_verified(&service, url, options, provenance.clone()),
            ) => connection,
        };
        let registered = match connection {
            Ok(Ok(client)) => {
                let client = Arc::new(client);
                info!("registered as '{service}' at Bus principal v2");
                let mut stopped = None;
                let connection = run_connection(&citizen, &client, &permits, &lifecycle);
                tokio::pin!(connection);
                tokio::select! {
                    biased;
                    result = &mut shutdown => {
                        lifecycle.stop.cancel();
                        stopped = Some(result);
                        connection.await;
                    }
                    _ = &mut connection => {}
                }
                citizen.fetcher.set_client(None);
                let _ = tokio::time::timeout(CLOSE_TIMEOUT, client.client().close()).await;
                if let Some(result) = stopped {
                    return result;
                }
                true
            }
            Ok(Err(error)) => {
                warn!("broker unavailable; retrying in {delay:?}: {error}");
                false
            }
            Err(_) => {
                warn!("broker connection timed out; retrying in {delay:?}");
                false
            }
        };
        if registered {
            delay = BROKER_RECONNECT_FIRST;
        }
        tokio::select! {
            result = &mut shutdown => {
                lifecycle.stop.cancel();
                return result;
            },
            _ = tokio::time::sleep(delay) => {}
        }
        if !registered {
            delay = next_reconnect_delay(delay);
        }
    }
}

async fn run_connection(
    citizen: &Arc<Citizen>,
    client: &Arc<VerifiedConnection>,
    permits: &Arc<Semaphore>,
    lifecycle: &crate::shutdown::Shutdown,
) {
    // The fetch machinery resolves and publishes through the live
    // connection; cleared when it ends, whenever it ends.
    citizen.fetcher.set_client(Some(Arc::clone(client)));
    run_connection_inner(citizen, client, permits, lifecycle).await;
    citizen.fetcher.set_client(None);
}

/// A command and the caller the broker vouched for on this connection.
/// A command, the caller the broker vouched for, and its in-flight slot
/// (none on the test path), released when the reply is written.
type Incoming = (IncomingCommand, CallerId, Option<OwnedSemaphorePermit>);

/// Commands admitted at once, queued or dispatching, from every caller.
/// Free queries take no `command_max_concurrent` permit, so this is what
/// bounds them: beyond it a command is refused `BUSY` at once. It is also
/// the verified lane's capacity, so the library refuses past it too.
pub(crate) const MAX_IN_FLIGHT: usize = 128;

/// The refusal for a command past [`MAX_IN_FLIGHT`] or the verified
/// lane's capacity: the library's `BUSY` shape, with a hint.
fn busy_body() -> String {
    json!({
        "error": "busy",
        "error_code": "BUSY",
        "message": "incoming command queue is full",
        "hint": "blobd has as many commands in flight as it admits. Retry after a short backoff; batch blob.has ids into one call rather than many.",
    })
    .to_string()
}

async fn run_connection_inner(
    citizen: &Arc<Citizen>,
    client: &Arc<VerifiedConnection>,
    permits: &Arc<Semaphore>,
    lifecycle: &crate::shutdown::Shutdown,
) {
    // The verified lane is the only receive path: each delivery carries
    // its caller, parsed on the transport, never from a request header.
    // The channel is unbounded in type but holds at most `in_flight`
    // entries: each carries one of its permits.
    let (tx, incoming) = mpsc::unbounded_channel::<Incoming>();
    let in_flight = Arc::new(Semaphore::new(citizen.max_in_flight));
    let reader = Arc::clone(client);
    let forward = crate::shutdown::AbortTask(tokio::spawn(async move {
        while let Some(delivery) = reader.recv_shared().await {
            let command = delivery.command();
            let slot = match delivery.delivery() {
                Delivery::Command if command.is_topic_delivery() => continue,
                Delivery::Command => Arc::clone(&in_flight).try_acquire_owned().ok(),
                // The library's lane was full: it owes this caller a refusal.
                Delivery::Refuse => None,
                Delivery::Gap => continue,
            };
            let Some(slot) = slot else {
                let _ = reader
                    .client()
                    .respond_parts(
                        &command.from,
                        &command.command,
                        command.id.as_deref(),
                        10,
                        &busy_body(),
                    )
                    .await;
                continue;
            };
            let caller = CallerId::from_caller(delivery.caller());
            if tx
                .send((clone_command(command), caller, Some(slot)))
                .is_err()
            {
                break;
            }
        }
    }));
    serve_commands_until(
        Arc::clone(citizen),
        Arc::new(ClientSink(Arc::clone(client))),
        incoming,
        Arc::clone(permits),
        lifecycle,
    )
    .await;
    drop(forward);
}

/// Whether `command` takes a `command_max_concurrent` permit (M2a): the
/// commands whose cost scales with data — a hash+copy `blob.put`, a CAS
/// walk `blob.gc`, an inventory `blob.list`, the quota-checked pin
/// writes. Everything else (`blob.fetch`'s early reply, `stat`,
/// `has`, `path`, `url`, `info`, `quota`, `props.*`) is a
/// sub-millisecond lookup or already async, and dispatches without
/// one.
fn takes_command_permit(command_name: &str) -> bool {
    matches!(
        command_name,
        "blob.put"
            | "blob.gc"
            | "blob.list"
            | "blob.pin"
            | "blob.unpin"
            | "blob.upload.list"
            | "blob.upload.abort"
    )
}

/// Dispatch every incoming command as its own task, the slow commands
/// bounded by `permits` (M2): the loop is only `recv` → spawn, so one slow command
/// never holds the queue — `blob.fetch`'s early reply and every other
/// command keep answering while a multi-GiB `blob.put` or a CAS walk
/// runs. Responding and publishing happen inside the task; no command
/// needs cross-command ordering (the store serialises what must be
/// serialised under its own locks). Returns when the incoming channel
/// closes, after draining the in-flight dispatches.
#[cfg(test)]
async fn serve_commands<S: ReplySink>(
    citizen: Arc<Citizen>,
    sink: Arc<S>,
    mut local: mpsc::UnboundedReceiver<IncomingCommand>,
    permits: Arc<Semaphore>,
) {
    // Every test command arrives as a verified local caller's.
    let (tx, incoming) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(command) = local.recv().await {
            if tx.send((command, CallerId::Local, None)).is_err() {
                break;
            }
        }
    });
    serve_commands_until(
        citizen,
        sink,
        incoming,
        permits,
        &crate::shutdown::Shutdown::default(),
    )
    .await;
}

async fn serve_commands_until<S: ReplySink>(
    citizen: Arc<Citizen>,
    sink: Arc<S>,
    mut incoming: mpsc::UnboundedReceiver<Incoming>,
    permits: Arc<Semaphore>,
    lifecycle: &crate::shutdown::Shutdown,
) {
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        let (command, caller, slot) = tokio::select! {
            biased;
            _ = lifecycle.stop.cancelled() => break,
            command = incoming.recv() => match command {
                Some(command) => command,
                None => break,
            }
        };
        let citizen = Arc::clone(&citizen);
        let sink = Arc::clone(&sink);
        let permits = Arc::clone(&permits);
        tasks.spawn(async move {
            // The in-flight slot is held until the reply and its events
            // are written.
            let _slot = slot;
            // Beyond command_max_concurrent a slow command waits here: its
            // reply is late, never lost. Quick commands take no permit,
            // so eight slow ones can never starve them (M2a).
            let _permit = if takes_command_permit(&command.command) {
                permits.acquire_owned().await.ok()
            } else {
                None
            };
            let dispatch_command = clone_command(&command);
            let (rc, body, events) = tokio::task::spawn_blocking(move || {
                citizen.dispatch_from(&dispatch_command, &caller)
            })
            .await
            .unwrap_or_else(|panic| {
                error!("dispatch of {} panicked: {panic}", command.command);
                (
                    10,
                    json!({
                        "error": "internal dispatch failure",
                        "hint": "blobd failed inside this command. Check this node's blobd log for the panic, then retry; the store is unchanged unless blob.stat says otherwise.",
                    })
                    .to_string(),
                    Vec::new(),
                )
            });
            if let Err(error) = sink.respond(&command, rc, &body).await {
                warn!(
                    "Bus response for {} failed; reply dropped: {error}",
                    command.command
                );
                return;
            }
            for event in events {
                match sink.publish(&event).await {
                    Ok(()) => {
                        debug!(topic = event.topic, retain = false, "published");
                    }
                    Err(error) => {
                        warn!("publish on {} failed (continuing): {error}", event.topic);
                    }
                }
            }
        });
        // Reap what has finished so the set does not grow without
        // bound over a long-lived connection.
        while tasks.try_join_next().is_some() {}
    }
    // The channel closed: let the in-flight dispatches answer before
    // the connection is torn down.
    let drain = async { while tasks.join_next().await.is_some() {} };
    tokio::pin!(drain);
    let timed_out = tokio::select! {
        biased;
        _ = lifecycle.stop.cancelled() => {
            tokio::time::timeout(crate::shutdown::DRAIN_TIMEOUT, &mut drain).await.is_err()
        }
        _ = &mut drain => false,
    };
    if timed_out {
        lifecycle.cancel.cancel();
        // Dropping the JoinSet aborts the async dispatch wrappers.
    }
}

async fn publish_event(client: &NodedClient, event: &BusEvent) -> Result<()> {
    let headers = BTreeMap::from([
        ("name".to_string(), event.topic.to_string()),
        // noded's topic.publish defaults retain: true; these events
        // must never replay to a late subscriber.
        ("retain".to_string(), "false".to_string()),
    ]);
    let wire = event.message.to_wire();
    tokio::time::timeout(
        OP_TIMEOUT,
        client.send_with_headers("noded", "topic.publish", &headers, &wire),
    )
    .await
    .context("publish timed out")?
    .context("publish failed")
}

#[cfg(unix)]
pub(crate) fn shutdown_signal() -> Result<impl std::future::Future<Output = Result<()>>> {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .context("install SIGTERM handler")?;
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
        .context("install SIGINT handler")?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => Ok(()),
            signal = terminate.recv() => signal
                .ok_or_else(|| anyhow!("SIGTERM stream ended"))
                .map(|_| ()),
        }
    })
}

#[cfg(not(unix))]
pub(crate) fn shutdown_signal() -> Result<impl std::future::Future<Output = Result<()>>> {
    Ok(async { tokio::signal::ctrl_c().await.context("listen for Ctrl-C") })
}

/// The stable discovery surface, including the read-only props interface.
fn manifest() -> Vec<bus::CommandDescriptor> {
    [
        ("HELP", &[][..], "List every command", true),
        (
            "app.describe",
            &[][..],
            "Describe the service commands",
            true,
        ),
        (
            "blob.put",
            &["path", "owner?", "mode?", "mime?", "name?", "immutable?"][..],
            "Store and pin a file",
            false,
        ),
        ("blob.stat", &["blob"][..], "Read blob metadata", true),
        (
            "blob.path",
            &["blob"][..],
            "Resolve a local blob path",
            true,
        ),
        (
            "blob.url",
            &["blob"][..],
            "Read the blob download URL",
            true,
        ),
        (
            "blob.has",
            &["blobs"][..],
            "Check local blob availability",
            true,
        ),
        (
            "blob.lane.get",
            &["blob"][..],
            "Read the byte lane port for a held blob",
            true,
        ),
        (
            "blob.pin",
            &["blob", "owner?"][..],
            "Pin a blob for an owner",
            false,
        ),
        (
            "blob.unpin",
            &["blob", "owner?"][..],
            "Remove an owner's pin",
            false,
        ),
        (
            "blob.list",
            &["owner?", "limit?", "cursor?"][..],
            "List stored blobs",
            true,
        ),
        (
            "blob.quota",
            &["owner?"][..],
            "Read storage quota usage",
            true,
        ),
        (
            "blob.gc",
            &["dry_run?"][..],
            "Collect unpinned blobs",
            false,
        ),
        ("blob.info", &[][..], "Read store identity and status", true),
        (
            "blob.fetch",
            &["blob", "from?", "instance?", "owner?"][..],
            "Fetch a blob from a peer",
            false,
        ),
        (
            "blob.upload.list",
            &["owner?"][..],
            "List pending uploads",
            true,
        ),
        (
            "blob.upload.abort",
            &["upload"][..],
            "Abort a pending upload",
            false,
        ),
        (
            "blob.props.get",
            &["path?"][..],
            "Read store properties",
            true,
        ),
        ("blob.props.list", &[][..], "List property paths", true),
        (
            "blob.props.describe",
            &["path"][..],
            "Describe a property",
            true,
        ),
        (
            "blob.props.watch",
            &[][..],
            "Read property observation topics",
            true,
        ),
    ]
    .into_iter()
    .map(|(name, args, description, read_only)| {
        bus::CommandDescriptor::new(name, args, description, read_only)
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::store::{StartupReport, StoreOptions};
    use crate::fetch::test_support::{NullPeers, NullResolver, TestSink};
    use crate::fetch::{FetchConfig, Fetcher};
    use serde_json::json;
    use std::time::Instant;
    use tempfile::TempDir;

    #[test]
    fn reconnect_backoff_starts_fast_doubles_and_caps() {
        let mut delay = BROKER_RECONNECT_FIRST;
        assert_eq!(delay, Duration::from_millis(250));
        let mut seen = vec![delay];
        for _ in 0..10 {
            delay = next_reconnect_delay(delay);
            seen.push(delay);
        }
        assert_eq!(seen[1], Duration::from_millis(500));
        assert_eq!(seen[2], Duration::from_secs(1));
        assert!(seen.iter().all(|d| *d <= BROKER_RECONNECT_CAP));
        assert_eq!(*seen.last().unwrap(), BROKER_RECONNECT_CAP);
    }

    fn citizen() -> (TempDir, Citizen) {
        let dir = TempDir::new().unwrap();
        let store = Store::open(
            dir.path().join("store"),
            StoreOptions {
                origin: "testnode".into(),
                quota_total_bytes: crate::core::DEFAULT_QUOTA_TOTAL_BYTES,
                quota_owner_default_bytes: crate::core::DEFAULT_QUOTA_OWNER_BYTES,
                owner_limits: BTreeMap::new(),
                cas_group: "blob".into(),
            },
        )
        .unwrap();
        let store = Arc::new(store);
        let fetcher = Fetcher::new(
            Arc::clone(&store),
            FetchConfig::default(),
            Some("10.42.0.5:4210".parse().unwrap()),
            "default".into(),
            crate::fetch::ClientSlot::default(),
            Arc::new(NullResolver),
            Arc::new(NullPeers),
            Arc::new(TestSink::default()),
        );
        (
            dir,
            Citizen::new(
                store,
                "blobd".into(),
                "default".into(),
                Some("10.42.0.5:4210".parse().unwrap()),
                Arc::new(fetcher),
            ),
        )
    }

    #[test]
    fn private_files_are_missing_to_other_nodes() {
        let (_dir, c) = citizen();
        let hash = mds::blob::hash_bytes(b"private");
        mds::blob::put(&c.store.blobs_root(), b"private").unwrap();
        c.store.pin(&hash, "file:person").unwrap();
        let id = reference::blob_id(&hash);
        let away = CallerId::Remote {
            node: "alpha".into(),
            account: Some("operator".into()),
        };
        let ask = |name: &str, body: Value, caller: &CallerId| {
            let (rc, body, _) = c.dispatch_from(&command(name, "tester", body), caller);
            (rc, serde_json::from_str::<Value>(&body).unwrap())
        };
        let many = json!({"blobs": [id]});
        let one = json!({"blob": id});
        assert_eq!(
            ask("blob.has", many.clone(), &CallerId::Local).1["present"],
            json!([id])
        );
        assert_eq!(ask("blob.has", many, &away).1["missing"], json!([id]));
        assert_eq!(
            ask("blob.lane.get", one.clone(), &away).1["error"],
            "not_held"
        );
        assert_eq!(
            ask("blob.url", one.clone(), &CallerId::Local).1["error"],
            "private"
        );

        let never = json!({"blob": reference::blob_id(&mds::blob::hash_bytes(b"never stored"))});
        let absent = ask("blob.pin", never, &away);
        let (rc, body) = ask("blob.pin", one.clone(), &away);
        assert_eq!(rc, absent.0, "{body}");
        assert_eq!(body["hint"], absent.1["hint"]);
        let (rc, body) = ask("blob.fetch", one.clone(), &away);
        assert_eq!((rc, &body["present"]), (0, &json!(false)), "{body}");
        assert_eq!(c.store.stat(&hash).unwrap().pins, ["file:person"]);

        // An allowed remote caller may read more, and still learns nothing.
        for name in ["blob.path", "blob.url"] {
            let never =
                json!({"blob": reference::blob_id(&mds::blob::hash_bytes(b"never stored"))});
            let (absent, hidden) = (ask(name, never, &away), ask(name, one.clone(), &away));
            assert_eq!(hidden.0, absent.0, "{name}");
            assert_eq!(hidden.1["hint"], absent.1["hint"], "{name}");
        }
        assert_eq!(ask("blob.stat", one.clone(), &away).1["present"], false);
        assert_eq!(ask("blob.stat", one.clone(), &away).1["pins"], json!([]));
        assert_eq!(
            ask("blob.stat", one.clone(), &CallerId::Local).1["present"],
            true
        );
        let open = [b"open one", b"open two"].map(|bytes| {
            let hash = mds::blob::hash_bytes(bytes);
            mds::blob::put(&c.store.blobs_root(), bytes).unwrap();
            c.store.pin(&hash, "web").unwrap();
            reference::blob_id(&hash)
        });
        let mut seen = Vec::new();
        let mut cursor = Value::Null;
        loop {
            let mut body = json!({"limit": 1});
            if !cursor.is_null() {
                body["cursor"] = cursor;
            }
            let page = ask("blob.list", body, &away).1;
            assert_ne!(page["next"], json!(id));
            if page["blobs"].as_array().unwrap().is_empty() {
                break;
            }
            seen.push(page["blobs"][0]["blob"].as_str().unwrap().to_string());
            cursor = page["next"].clone();
        }
        let mut open = open.to_vec();
        open.sort();
        assert_eq!(seen, open);
        assert_eq!(
            ask("blob.list", json!({}), &CallerId::Local).1["blobs"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        let owners = ask("blob.quota", json!({}), &away).1["owners"].clone();
        assert!(owners.get("file:person").is_none() && owners.get("web").is_some());

        // No event names a private file.
        let put = |owner: &str| {
            let path = _dir.path().join("said.txt");
            std::fs::write(&path, owner).unwrap();
            let body = json!({"path": path, "owner": owner});
            let (rc, body, events) =
                c.dispatch_from(&command("blob.put", "tester", body), &CallerId::Local);
            assert_eq!(rc, 0, "{body}");
            events.iter().filter(|e| e.topic == TOPIC_PINNED).count()
        };
        assert_eq!((put("file:person"), put("web")), (0, 1));
        // Nor when it is an ordinary owner that comes or goes.
        for name in ["blob.pin", "blob.unpin"] {
            let body = json!({"blob": id, "owner": "web"});
            let (rc, body, events) =
                c.dispatch_from(&command(name, "tester", body), &CallerId::Local);
            assert_eq!(rc, 0, "{body}");
            assert!(
                events
                    .iter()
                    .all(|e| ![TOPIC_PINNED, TOPIC_UNPINNED].contains(&e.topic)),
                "{name}"
            );
        }
        assert!(held_private(&["web".into(), "file:person".into()]));
        assert!(!held_private(&["web".into()]));

        // The owner a remote caller names is ignored, so it can neither lift a
        // private pin nor set one.
        let named = json!({"blob": id, "owner": "file:person"});
        ask("blob.unpin", named, &away);
        assert_eq!(c.store.stat(&hash).unwrap().pins, ["file:person"]);

        // Once its last pin has gone it waits for the sweep, still unseen.
        c.store.unpin(&hash, "file:person").unwrap();
        assert_ne!(ask("blob.pin", one.clone(), &away).0, 0);
        c.store.pin(&hash, "web").unwrap();
        assert_eq!(ask("blob.pin", one, &away).0, 0);
    }

    /// Verified Unix connect options for a socket this test owns.
    #[test]
    fn a_store_that_cannot_answer_hides_every_file_from_other_nodes() {
        let (dir, c) = citizen();
        let hash = mds::blob::hash_bytes(b"private");
        mds::blob::put(&c.store.blobs_root(), b"private").unwrap();
        c.store.pin(&hash, "file:person").unwrap();
        let never = mds::blob::hash_bytes(b"never stored");
        // The index is what tells whether the sweep would keep a file.
        rusqlite::Connection::open(dir.path().join("store/blobs.sqlite"))
            .unwrap()
            .execute_batch("ALTER TABLE blob RENAME TO blob_gone")
            .unwrap();
        assert!(c.store.offered(&hash).is_err());

        let away = CallerId::Remote {
            node: "alpha".into(),
            account: Some("operator".into()),
        };
        let ask = |name: &str, hash: &BlobHash| {
            let id = reference::blob_id(hash);
            let body = json!({"blob": id, "blobs": [id]});
            let (rc, body, _) = c.dispatch_from(&command(name, "tester", body), &away);
            // The two replies may differ in the hash that was asked about.
            (rc, body.replace(&mds::blob::hex(hash), "HASH"))
        };
        for name in [
            "blob.has",
            "blob.lane.get",
            "blob.stat",
            "blob.path",
            "blob.url",
            "blob.pin",
            "blob.fetch",
        ] {
            assert_eq!(ask(name, &hash), ask(name, &never), "{name}");
        }
        let (rc, body, _) = c.dispatch_from(&command("blob.list", "tester", json!({})), &away);
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!((rc, &body["blobs"]), (0, &json!([])), "{body}");
        assert_eq!(c.store.stat(&hash).unwrap().pins, ["file:person"]);
    }

    #[test]
    fn an_ordinary_owner_of_a_private_file_gives_nothing_away() {
        let (dir, c) = citizen();
        let away = CallerId::Remote {
            node: "alpha".into(),
            account: Some("operator".into()),
        };
        let ask = |name: &str, body: Value, caller: &CallerId| {
            let (rc, body, events) = c.dispatch_from(&command(name, "tester", body), caller);
            let body: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(rc, 0, "{name}: {body}");
            (body, events)
        };
        let put = |bytes: &[u8], more: Value| {
            let path = dir.path().join("put.bin");
            std::fs::write(&path, bytes).unwrap();
            let mut body = more;
            body["path"] = json!(path);
            ask("blob.put", body, &CallerId::Local).0
        };

        // A private owner leaves no name or type behind for a later one.
        let secret = json!({"owner": "file:person", "name": "secret.pdf"});
        let id = put(b"private", secret)["blob"].clone();
        let one = json!({"blob": id});
        let stat = ask("blob.stat", one.clone(), &CallerId::Local).0;
        assert_eq!((&stat["name"], &stat["mime"]), (&Value::Null, &Value::Null));
        assert_eq!(stat["present"], true);
        let open = put(b"private", json!({"owner": "web", "name": "cat.png"}));
        assert_eq!(
            (&open["name"], &open["mime"]),
            (&json!("cat.png"), &json!("image/png"))
        );

        // Nor does the open owner's name reach one that comes while it is hidden.
        let later = json!({"owner": "guest", "name": "mine.txt"});
        let guest = put(b"private", later);
        assert_eq!(
            (&guest["name"], &guest["mime"]),
            (&json!("mine.txt"), &json!("text/plain"))
        );
        ask(
            "blob.unpin",
            json!({"blob": id, "owner": "guest"}),
            &CallerId::Local,
        );

        // What an owner uses leaves the private file out.
        put(b"open", json!({"owner": "web"}));
        for body in [json!({}), json!({"owner": "web"})] {
            let used =
                |caller| ask("blob.quota", body.clone(), caller).0["owners"]["web"]["used"].clone();
            assert_eq!((used(&CallerId::Local), used(&away)), (json!(11), json!(4)));
        }
        let named = json!({"owner": "file:person"});
        assert_eq!(ask("blob.quota", named, &away).0["owners"], json!({}));
        // An owner that uses nothing else isn't in the list.
        let hash = mds::blob::hash_bytes(b"private");
        c.store.pin(&hash, "quiet").unwrap();
        let owners = |caller| ask("blob.quota", json!({}), caller).0["owners"].clone();
        assert_eq!(owners(&CallerId::Local)["quiet"]["used"], 7);
        assert!(owners(&away).get("quiet").is_none());
        c.store.unpin(&hash, "quiet").unwrap();
        // A pin from before pins had a size counts the file's.
        rusqlite::Connection::open(dir.path().join("store/blobd.sqlite"))
            .unwrap()
            .execute("UPDATE pins SET size_bytes = 0", [])
            .unwrap();
        let old = ask("blob.quota", json!({"owner": "web"}), &away).0;
        assert_eq!(old["owners"]["web"]["used"], 4);

        // A node with an older pin can let go of it, and hears what it would
        // about a file that was never here.
        c.store.pin(&hash, "operator@alpha").unwrap();
        let never = reference::blob_id(&mds::blob::hash_bytes(b"never stored"));
        let mut absent = ask("blob.unpin", json!({"blob": never}), &away).0;
        absent["blob"] = id;
        let (reply, events) = ask("blob.unpin", one, &away);
        assert_eq!(reply, absent);
        assert!(events.is_empty());
        assert_eq!(c.store.stat(&hash).unwrap().pins, ["file:person", "web"]);
    }

    #[test]
    fn another_node_cannot_put_a_path() {
        let (dir, c) = citizen();
        let hash = mds::blob::hash_bytes(b"private");
        let staged = dir.path().join("staged.bin");
        std::fs::write(&staged, b"private").unwrap();
        let local = json!({"path": staged, "owner": "file:person", "name": "secret.pdf"});
        let (rc, body, _) = c.dispatch(&command("blob.put", "maild", local));
        assert_eq!(rc, 0, "{body}");

        let away = CallerId::Remote {
            node: "alpha".into(),
            account: Some("operator".into()),
        };
        let kept = mds::blob::blob_path(&c.store.blobs_root(), &hash);
        let nothing = dir.path().join("nothing.bin");
        let replies = [&staged, &kept, &nothing].map(|path| {
            let body = json!({"path": path});
            let (rc, body, events) = c.dispatch_from(&command("blob.put", "x", body), &away);
            assert!(events.is_empty());
            (rc, body)
        });
        assert_eq!(replies[0].0, 10);
        assert_eq!(replies[0], replies[1]);
        assert_eq!(replies[0], replies[2]);
        let body: Value = serde_json::from_str(&replies[0].1).unwrap();
        assert_eq!(body["error"], "local_only");
        assert!(body["hint"].as_str().unwrap().contains("blob.fetch"));
        assert_eq!(c.store.stat(&hash).unwrap().pins, ["file:person"]);
    }

    fn unix_options(endpoint: &std::path::Path) -> UnixConnectOptions {
        let mut options = UnixConnectOptions::new(bus::native_client::BrokerAccount {
            // SAFETY: process credentials, never an application-supplied identity.
            uid: unsafe { libc::geteuid() },
            gid: unsafe { libc::getegid() },
        });
        options.endpoint = Some(endpoint.to_path_buf());
        options.default_endpoints = Vec::new();
        options.require_native_session = true;
        options
    }

    fn probe(id: &str, command_name: &str, body: Value) -> BusMessage {
        BusMessage::new()
            .with_header("type", "request")
            .with_header("command", command_name)
            .with_header("from", "tester")
            .with_header("to", "blobd")
            .with_header("id", id)
            .with_body(&body.to_string())
    }

    /// The stamp a broker puts on a local Unix caller's delivery.
    fn local(message: BusMessage) -> BusMessage {
        message.with_header(
            "broker_principal",
            &json!({
                "version": 1, "assurance": "local-unix", "owner_node": "beta",
                "unix_uid": 1000, "unix_gid": 1000, "peer_pid": 123,
                "broker_epoch": "01".repeat(16), "connection_id": "02".repeat(16),
                "session": null,
            })
            .to_string(),
        )
    }

    /// The identity a broker puts on a mesh caller's delivery; the
    /// account is resolved or not.
    fn remote(message: BusMessage, resolved: bool) -> BusMessage {
        let account = if resolved {
            json!({"name": "operator", "uid": 1000, "name_resolved": true})
        } else {
            json!({"name": bus::native_session::INVALID_ACCOUNT, "uid": 1000, "name_resolved": false})
        };
        message
            .with_header("broker_origin", "mesh")
            .with_header("broker_peer", "alpha")
            .with_header(
                "broker_principal",
                &json!({
                    "version": 2, "assurance": "peer-admitted", "node": "alpha",
                    "link": {"transport": "ws-d2", "epoch": 1, "key_fp": "ab".repeat(32)},
                    "account": account,
                    "service": "example-service", "session": null, "agent": "unclassified",
                    "kind": "intent", "allow": "example-allow",
                    "connection_id": "03".repeat(16), "broker_epoch": "01".repeat(16),
                })
                .to_string(),
            )
    }

    /// A verified Unix broker double: it answers the native handshake,
    /// keeps the published remote kinds, then sends `probes` one at a time
    /// and hands back the kinds and each reply. On shutdown it expects a
    /// clean WebSocket close.
    async fn fake_broker(
        listener: tokio::net::UnixListener,
        probes: Vec<BusMessage>,
        done: tokio::sync::oneshot::Sender<(Vec<Value>, Vec<BusMessage>)>,
    ) {
        broker_double(listener, probes, false, done).await
    }

    /// As [`fake_broker`]; with `burst`, every probe goes out at once
    /// and the replies come back in any order.
    async fn broker_double(
        listener: tokio::net::UnixListener,
        probes: Vec<BusMessage>,
        burst: bool,
        done: tokio::sync::oneshot::Sender<(Vec<Value>, Vec<BusMessage>)>,
    ) {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let mut kinds: Option<Vec<Value>> = None;
        let mut burst_ids: std::collections::BTreeSet<String> = probes
            .iter()
            .filter_map(|p| p.get("id").map(String::from))
            .collect();
        let mut burst_probes = if burst { probes.clone() } else { Vec::new() };
        let mut probes = if burst { Vec::new() } else { probes }.into_iter();
        let mut answers = Vec::new();
        let mut waiting: Option<String> = None;
        let mut done = Some(done);
        while let Some(frame) = socket.next().await {
            let wire = match frame.unwrap() {
                Message::Text(wire) => wire,
                Message::Close(_) => return,
                _ => continue,
            };
            let message = bus::parse(&wire).unwrap();
            if message.message_type() == Some("response") {
                if burst {
                    if message.get("id").is_some_and(|id| burst_ids.remove(id)) {
                        answers.push(message);
                        if burst_ids.is_empty()
                            && let Some(done) = done.take()
                        {
                            done.send((kinds.clone().unwrap(), std::mem::take(&mut answers)))
                                .unwrap();
                        }
                    }
                } else if waiting.is_some() && waiting.as_deref() == message.get("id") {
                    answers.push(message);
                    waiting = None;
                }
            } else if let Some(id) = message.get("id") {
                let body = match message.command_name() {
                    Some("noded.ping") => {
                        json!({"extensions": {"native-session": "1", "delivery-identity": 2}})
                    }
                    Some("noded.register") => {
                        assert_eq!(message.get("principal_versions"), Some("[1,2]"));
                        json!({"registered": message.get("from")})
                    }
                    Some("noded.commands.set") => {
                        let entries: Vec<Value> =
                            serde_json::from_str(&message.body).unwrap_or_default();
                        if !entries.is_empty() && entries.iter().all(|e| e.get("kind").is_some()) {
                            kinds = Some(entries);
                        }
                        json!({})
                    }
                    _ => json!({}),
                };
                let reply = BusMessage::new()
                    .with_header("type", "response")
                    .with_header("id", id)
                    .with_header("rc", "0")
                    .with_body(&body.to_string());
                socket
                    .send(Message::Text(reply.to_wire().into()))
                    .await
                    .unwrap();
            }
            if burst {
                if kinds.is_some() && !burst_probes.is_empty() {
                    for probe in std::mem::take(&mut burst_probes) {
                        socket
                            .send(Message::Text(probe.to_wire().into()))
                            .await
                            .unwrap();
                    }
                }
            } else if kinds.is_some() && waiting.is_none() {
                match probes.next() {
                    Some(probe) => {
                        waiting = probe.get("id").map(String::from);
                        socket
                            .send(Message::Text(probe.to_wire().into()))
                            .await
                            .unwrap();
                    }
                    None => {
                        if let Some(done) = done.take() {
                            done.send((kinds.clone().unwrap(), std::mem::take(&mut answers)))
                                .unwrap();
                        }
                    }
                }
            }
        }
        panic!("expected a clean WebSocket close");
    }

    fn reply_body(reply: &BusMessage) -> (Option<&str>, Value) {
        (
            reply.get("rc"),
            serde_json::from_str(&reply.body).unwrap_or(Value::Null),
        )
    }

    #[tokio::test]
    async fn verified_registration_declares_kinds_and_takes_the_caller_from_the_delivery() {
        let (dir, citizen) = citizen();
        let src = dir.path().join("held");
        std::fs::write(&src, b"held").unwrap();
        let held = citizen.store.put(&src, &PutOptions::new("filesd")).unwrap();
        let id = reference::blob_id(&held.reference.hash);
        let socket_dir = tempfile::Builder::new()
            .prefix("blobd-bus-")
            .tempdir_in("/tmp")
            .unwrap();
        let endpoint = socket_dir.path().join("broker.sock");
        let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
        let pin = |owner: &str| json!({"blob": id, "owner": owner});
        let probes = vec![
            local(probe("local-info", "blob.info", json!({}))),
            remote(probe("unresolved-pin", "blob.pin", pin("forged")), false),
            remote(probe("remote-pin", "blob.pin", pin("forged")), true),
            local(probe("local-pin", "blob.pin", pin("chosen"))),
            probe("anonymous-has", "blob.has", json!({"blobs": [id]})),
            probe("anonymous-lane", "blob.lane.get", json!({"blob": id})),
            probe("anonymous-list", "blob.list", json!({})),
        ];
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let broker = tokio::spawn(fake_broker(listener, probes, done_tx));
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        let options = unix_options(&endpoint);
        let citizen = Arc::new(citizen);
        let served = Arc::clone(&citizen);
        let service = tokio::spawn(async move {
            serve_until(
                served,
                2,
                async {
                    stop_rx.await.unwrap();
                    Ok(())
                },
                crate::shutdown::Shutdown::default(),
                "ws://127.0.0.1:1/ws",
                &options,
            )
            .await
        });
        let (kinds, replies) = tokio::time::timeout(Duration::from_secs(5), done_rx)
            .await
            .unwrap()
            .unwrap();

        // Every command declares its kind; only two blob reads are free.
        let expected: Vec<Value> = remote_manifest()
            .into_iter()
            .map(|entry| serde_json::to_value(entry).unwrap())
            .collect();
        assert_eq!(kinds, expected);
        assert_eq!(kinds.len(), manifest().len());
        let free: Vec<&str> = kinds
            .iter()
            .filter(|k| k["kind"] == "query")
            .map(|k| k["name"].as_str().unwrap())
            .collect();
        assert_eq!(free, ["HELP", "app.describe", "blob.has", "blob.lane.get"]);
        for name in ["blob.list", "blob.stat", "blob.props.get", "blob.info"] {
            assert!(
                kinds.contains(&json!({"name": name, "kind": "private"})),
                "{name}"
            );
        }
        for name in ["blob.put", "blob.fetch", "blob.pin", "blob.gc"] {
            assert!(
                kinds.contains(&json!({"name": name, "kind": "intent"})),
                "{name}"
            );
        }

        let [info, unresolved, remote_pin, local_pin, has, lane, list] = &replies[..] else {
            panic!("expected seven replies, got {replies:?}");
        };
        assert_eq!(reply_body(info).0, Some("0"));
        for (refused, cause, names) in [
            (unresolved, "unresolved_account", "account name"),
            (list, "no_broker_identity", "allow"),
        ] {
            let (rc, body) = reply_body(refused);
            assert_eq!(rc, Some("10"), "{body}");
            assert_eq!(body["error"], "caller identity required");
            assert_eq!(body["cause"], cause, "{body}");
            assert!(body["hint"].as_str().unwrap().contains(names), "{body}");
        }
        // A remote owner argument is ignored; a local one is honoured.
        assert_eq!(reply_body(remote_pin).1["owner"], "operator@alpha");
        assert_eq!(reply_body(local_pin).1["owner"], "chosen");
        let pins = citizen.store.stat(&held.reference.hash).unwrap().pins;
        assert!(pins.contains(&"operator@alpha".to_string()), "{pins:?}");
        assert!(pins.contains(&"chosen".to_string()), "{pins:?}");
        assert!(!pins.contains(&"forged".to_string()), "{pins:?}");
        assert_eq!(reply_body(has).1["present"], json!([id]));
        assert_eq!(reply_body(lane).1, json!({"port": 4210}));

        stop_tx.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(3), service)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), broker)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn free_queries_past_the_in_flight_bound_are_refused_busy() {
        // Remote blob.has takes no command permit; the in-flight bound is
        // what stops a burst of them queueing without limit.
        let (_dir, mut citizen) = citizen();
        citizen.max_in_flight = 2;
        citizen
            .slow_commands
            .insert("blob.has".into(), Duration::from_millis(400));
        let socket_dir = tempfile::Builder::new()
            .prefix("blobd-bus-")
            .tempdir_in("/tmp")
            .unwrap();
        let endpoint = socket_dir.path().join("broker.sock");
        let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
        let none = format!("b3:{}", "ab".repeat(32));
        let probes: Vec<BusMessage> = (0..6)
            .map(|i| {
                remote(
                    probe(&format!("has-{i}"), "blob.has", json!({"blobs": [none]})),
                    true,
                )
            })
            .collect();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let broker = tokio::spawn(broker_double(listener, probes, true, done_tx));
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        let options = unix_options(&endpoint);
        let service = tokio::spawn(async move {
            serve_until(
                Arc::new(citizen),
                2,
                async {
                    stop_rx.await.unwrap();
                    Ok(())
                },
                crate::shutdown::Shutdown::default(),
                "ws://127.0.0.1:1/ws",
                &options,
            )
            .await
        });
        let (_, replies) = tokio::time::timeout(Duration::from_secs(10), done_rx)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(replies.len(), 6, "every caller is answered");
        let busy: Vec<Value> = replies
            .iter()
            .map(|r| reply_body(r).1)
            .filter(|body| body["error_code"] == "BUSY")
            .collect();
        let served = replies.iter().filter(|r| r.get("rc") == Some("0")).count();
        assert_eq!(served, 2, "{replies:?}");
        assert_eq!(busy.len(), 4, "{replies:?}");
        assert!(
            busy.iter()
                .all(|b| b["hint"].as_str().is_some_and(|h| !h.is_empty()))
        );
        stop_tx.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(3), service)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), broker)
            .await
            .unwrap()
            .unwrap();
    }

    #[test]
    fn blob_has_takes_a_bounded_list() {
        let (_dir, c) = citizen();
        let id = format!("b3:{}", "ab".repeat(32));
        let ids = |n: usize| json!({"blobs": vec![id.clone(); n]});
        let (rc, body, _) = c.dispatch(&command("blob.has", "t", ids(MAX_HAS_IDS)));
        assert_eq!(rc, 0, "{body}");
        let (rc, body, _) = c.dispatch(&command("blob.has", "t", ids(MAX_HAS_IDS + 1)));
        assert_eq!(rc, 10, "{body}");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["error"], "too_many_blobs");
        assert!(body["hint"].as_str().unwrap().contains("Split"), "{body}");
    }

    #[test]
    fn refusals_name_their_real_cause() {
        let (_dir, mut c) = citizen();
        // blob.url with no lane names blob.path and blob.fetch.
        c.lane_bind = None;
        let id = format!("b3:{}", "ab".repeat(32));
        let (rc, body, _) = c.dispatch(&command("blob.url", "t", json!({"blob": id})));
        assert_eq!(rc, 10, "{body}");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["error"], "no_lane");
        let hint = body["hint"].as_str().unwrap();
        assert!(
            hint.contains("blob.path") && hint.contains("blob.fetch"),
            "{hint}"
        );
        // A source inside the store names the store, not HELP.
        let hint = error_hint(&StoreError::SourceInsideStore);
        assert!(hint.contains("inside blobd's own store"), "{hint}");
    }

    #[test]
    fn every_command_has_a_declared_kind_and_only_two_blob_reads_are_free() {
        for entry in manifest() {
            let kind = remote_kind(&entry.name);
            if entry.name.starts_with("blob.") && !entry.read_only {
                assert_eq!(kind, RemoteKind::Intent, "{}", entry.name);
            }
            if kind == RemoteKind::Query {
                assert!(
                    ["HELP", "app.describe", "blob.has", "blob.lane.get"]
                        .contains(&entry.name.as_str()),
                    "{}",
                    entry.name
                );
            }
        }
        assert_eq!(remote_kind("blob.list"), RemoteKind::Private);
        assert_eq!(remote_kind("blob.fetch"), RemoteKind::Intent);
    }

    #[tokio::test]
    async fn shutdown_interrupts_connecting_and_reconnect_sleep() {
        for accepts in [true, false] {
            let (_dir, citizen) = citizen();
            let socket_dir = tempfile::Builder::new()
                .prefix("blobd-bus-")
                .tempdir_in("/tmp")
                .unwrap();
            let endpoint = socket_dir.path().join("broker.sock");
            let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
            let options = unix_options(&endpoint);
            let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
            let service = tokio::spawn(async move {
                serve_until(
                    Arc::new(citizen),
                    2,
                    async {
                        stop_rx.await.unwrap();
                        Ok(())
                    },
                    crate::shutdown::Shutdown::default(),
                    "ws://127.0.0.1:1/ws",
                    &options,
                )
                .await
            });
            if accepts {
                let (_socket, _) = listener.accept().await.unwrap();
                stop_tx.send(()).unwrap();
            } else {
                drop(listener);
                tokio::time::sleep(Duration::from_millis(100)).await;
                stop_tx.send(()).unwrap();
            }
            tokio::time::timeout(Duration::from_secs(2), service)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
        }
    }

    fn command(command_name: &str, from: &str, args: Value) -> IncomingCommand {
        let mut headers = BTreeMap::new();
        if !args.is_null() {
            headers.insert("args".into(), args.to_string());
        }
        IncomingCommand {
            generation: 0,
            from: from.into(),
            command: command_name.into(),
            id: Some("1".into()),
            args: Value::Null,
            body: String::new(),
            headers,
        }
    }

    #[test]
    fn help_is_a_descriptor_list_of_answered_commands() {
        let (_dir, c) = citizen();
        let (rc, body, _) = c.dispatch(&command("HELP", "tester", json!({})));
        assert_eq!(rc, 0);
        let entries: Vec<bus::CommandDescriptor> = serde_json::from_str(&body).unwrap();
        assert_eq!(entries[0].name, "HELP");
        assert_eq!(
            c.dispatch(&command("app.describe", "tester", json!({}))).1,
            body
        );
        let registry = include_str!("../../../docs/docs/spec/bus/commands.conf.mix");
        for entry in entries {
            let (_, body, _) = c.dispatch(&command(&entry.name, "tester", json!({})));
            assert!(
                !body.contains("unknown blob command"),
                "{}: {body}",
                entry.name
            );
            assert!(!body.contains("UNKNOWN_COMMAND"), "{}: {body}", entry.name);
            if entry.name.starts_with("blob.") {
                let row = registry
                    .lines()
                    .find(|row| row.contains(&format!("name:\"{}\"", entry.name)))
                    .unwrap();
                assert_eq!(
                    entry.read_only,
                    row.contains("class:\"query\""),
                    "{}",
                    entry.name
                );
            }
        }
    }

    #[test]
    fn upload_list_abort_info_and_quota_dispatch() {
        let (_dir, c) = citizen();
        let (s, _) = c
            .store
            .upload_create(&crate::core::store::UploadCreate {
                owner: "tester".into(),
                size: 3,
                expected_hash: None,
                mime: "application/octet-stream".into(),
                name: None,
                key: None,
            })
            .unwrap();
        let (rc, body, _) = c.dispatch(&command(
            "blob.upload.list",
            "tester",
            json!({"owner":"tester"}),
        ));
        assert_eq!(rc, 0);
        let list: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(list["uploads"][0]["upload"], s.id);
        // Another node sees no private owner's session.
        let (private, _) = c
            .store
            .upload_create(&crate::core::store::UploadCreate {
                owner: "file:person".into(),
                size: 1,
                expected_hash: None,
                mime: "application/octet-stream".into(),
                name: None,
                key: None,
            })
            .unwrap();
        let away = CallerId::Remote {
            node: "alpha".into(),
            account: Some("operator".into()),
        };
        // An ordinary owner's is there whatever file it names, and doesn't say
        // which: it could be one that somebody holds as private.
        let hidden = mds::blob::put(&c.store.blobs_root(), b"private").unwrap();
        c.store.pin(&hidden, "file:person").unwrap();
        let (names_it, _) = c
            .store
            .upload_create(&crate::core::store::UploadCreate {
                owner: "tester".into(),
                size: 7,
                expected_hash: Some(hidden),
                mime: "application/octet-stream".into(),
                name: None,
                key: None,
            })
            .unwrap();
        let hex = mds::blob::hex(&hidden);
        for (caller, count) in [(&CallerId::Local, 3), (&away, 2)] {
            let (_, body, _) =
                c.dispatch_from(&command("blob.upload.list", "tester", json!({})), caller);
            // Nor its ID, which the lane would answer with the hash.
            for secret in [&hex, &names_it.id, &s.id] {
                assert_eq!(body.contains(secret.as_str()), *caller == CallerId::Local);
            }
            let list: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(list["uploads"].as_array().unwrap().len(), count);
        }
        c.store.upload_abort(&private.id).unwrap();
        c.store.upload_abort(&names_it.id).unwrap();
        let (rc, _, _) = c.dispatch(&command("blob.upload.list", "tester", json!({"owner":42})));
        assert_eq!(rc, 10);
        let (rc, body, _) = c.dispatch(&command("blob.info", "tester", Value::Null));
        assert_eq!(rc, 0);
        let info: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(info["uploads"], json!({"active":1,"reserved_bytes":3}));
        let (rc, body, _) = c.dispatch(&command("blob.quota", "tester", Value::Null));
        assert_eq!(rc, 0);
        let quota: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(quota["total"]["reserved"], 3);
        let (rc, _, _) = c.dispatch(&command(
            "blob.upload.abort",
            "tester",
            json!({"upload":s.id}),
        ));
        assert_eq!(rc, 0);
        assert_eq!(c.store.quota_report(None).unwrap().total.reserved, 0);
        assert!(matches!(
            c.store.upload_status(&s.id),
            Err(StoreError::UploadMissing)
        ));
        assert!(takes_command_permit("blob.upload.list"));
        assert!(takes_command_permit("blob.upload.abort"));
    }

    /// maild's own tests answer for blobd with a stand-in. These are the
    /// calls it makes and the fields it reads.
    #[test]
    fn maild_gets_the_answers_it_reads_for_a_file() {
        let (dir, mut c) = citizen();
        c.lane_bind = None;
        let owner = "file:person";
        let ask = |name: &str, body: Value| {
            let (rc, body, _) = c.dispatch(&command(name, "maild", body));
            (rc, serde_json::from_str::<Value>(&body).unwrap())
        };
        assert_eq!(ask("blob.props.get", json!({"path": "lane"})).1["bind"], "");
        let quota = || ask("blob.quota", json!({"owner": owner})).1;
        let before = quota();
        assert!(before["owners"][owner]["limit"].is_u64());

        let staged = dir.path().join("staged");
        std::fs::write(&staged, b"a file").unwrap();
        let hash = mds::blob::hash_bytes(b"a file");
        let id = reference::blob_id(&hash);
        let put = json!({"path": staged, "mode": "reflink", "owner": owner});
        let (rc, answer) = ask("blob.put", put);
        assert_eq!(
            (rc, &answer["blob"], &answer["size"]),
            (0, &json!(id), &json!(6))
        );
        let after = quota();
        for of in [&after["owners"][owner], &after["total"]] {
            assert_eq!((&of["used"], &of["reserved"]), (&json!(6), &json!(0)));
            assert!(of["limit"].is_u64());
        }
        let named = json!({"blob": id, "owner": owner});
        let blob = json!({"blob": id});
        let stat = ask("blob.stat", blob.clone()).1;
        assert_eq!(
            (&stat["present"], &stat["pins"]),
            (&json!(true), &json!([owner]))
        );
        let path = ask("blob.path", blob.clone()).1["path"].clone();
        let path = std::path::Path::new(path.as_str().unwrap()).to_owned();
        assert_eq!(path.file_name().unwrap().to_str(), Some(&id[3..]));
        assert_eq!(std::fs::read(&path).unwrap(), b"a file");

        assert_eq!(
            ask("blob.pin", named.clone()),
            (0, json!({"blob": id, "owner": owner, "pinned": false}))
        );
        assert_eq!(ask("blob.unpin", named.clone()).1["pinned"], true);
        assert_eq!(ask("blob.unpin", named).1["pinned"], false);
        assert_eq!(ask("blob.gc", json!({})).1["skipped"]["young"], 1);
        // A refusal has a JSON body, which is how maild tells it from no answer.
        let never = json!({"blob": reference::blob_id(&mds::blob::hash_bytes(b"no"))});
        let (rc, answer) = ask("blob.path", never);
        assert!(rc != 0 && answer["error"].is_string(), "{answer}");
    }

    #[test]
    fn put_stat_has_and_quota_dispatch() {
        let (dir, c) = citizen();
        let src = dir.path().join("dispatch.bin");
        std::fs::write(&src, b"dispatch me").unwrap();

        // put: pins to the calling service name, sniffs the mime.
        let (rc, body, events) = c.dispatch(&command("blob.put", "maild", json!({"path": src})));
        assert_eq!(rc, 0, "{body}");
        let reference: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(reference["mime"], "application/octet-stream");
        assert_eq!(reference["origin"], "testnode");
        assert_eq!(events.len(), 4, "pinned + 3 props.changed leaves");
        assert_eq!(events[0].topic, TOPIC_PINNED);
        assert!(events[1..].iter().all(|e| e.topic == TOPIC_PROPS_CHANGED));
        let id = reference["blob"].as_str().unwrap().to_string();

        // stat
        let (rc, body, _) = c.dispatch(&command("blob.stat", "maild", json!({"blob": id})));
        assert_eq!(rc, 0, "{body}");
        let stat: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(stat["present"], true);
        assert_eq!(stat["pins"], json!(["maild"]));

        // has
        let (rc, body, _) = c.dispatch(&command(
            "blob.has",
            "maild",
            json!({"blobs": [id, "b3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]}),
        ));
        assert_eq!(rc, 0, "{body}");
        let has: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(has["present"].as_array().unwrap().len(), 1);
        assert_eq!(has["missing"].as_array().unwrap().len(), 1);

        // quota
        let (rc, body, _) = c.dispatch(&command("blob.quota", "maild", json!({})));
        assert_eq!(rc, 0, "{body}");
        let quota: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(quota["owners"]["maild"]["used"], 11);
        assert_eq!(quota["total"]["used"], 11);
    }

    #[test]
    fn stat_returns_stored_name_and_metadata_or_explicit_null() {
        let (dir, c) = citizen();
        for (i, name) in [Some("stored.bin"), None].into_iter().enumerate() {
            let source = dir.path().join(format!("source-{i}"));
            std::fs::write(&source, format!("payload-{i}")).unwrap();
            let (rc, body, _) = c.dispatch(&command(
                "blob.put",
                "tester",
                json!({"path":source,"name":name,"mime":"application/x-stored"}),
            ));
            assert_eq!(rc, 0, "{body}");
            let reference: Value = serde_json::from_str(&body).unwrap();
            let (rc, body, _) = c.dispatch(&command(
                "blob.put",
                "tester",
                json!({"path":source,"name":"new-hint.txt","mime":"text/plain"}),
            ));
            assert_eq!(rc, 0, "{body}");
            let (rc, body, _) = c.dispatch(&command(
                "blob.stat",
                "tester",
                json!({"blob":reference["blob"]}),
            ));
            assert_eq!(rc, 0, "{body}");
            let stat: Value = serde_json::from_str(&body).unwrap();
            assert!(
                stat.get("name").is_some(),
                "name must be explicit even when null"
            );
            assert_eq!(stat["name"], json!(name));
            for field in ["mime", "size", "origin"] {
                assert_eq!(stat[field], reference[field]);
            }
        }
    }

    #[tokio::test]
    async fn bus_put_cannot_publish_session_inode_before_next_patch() {
        let (dir, c) = citizen();
        let (addr, _) = crate::lane::test_support::serve_store(
            Arc::clone(&c.store),
            std::time::Duration::from_secs(30),
        )
        .await;
        let client = reqwest::Client::new();
        let base = format!("http://{addr}/blob/uploads");
        let session: Value = client
            .post(&base)
            .header("X-Mix-Owner", "tester")
            .header("X-Mix-Size", "2")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let id = session["upload"].as_str().unwrap();
        let url = format!("{base}/{id}");
        assert_eq!(
            client
                .patch(&url)
                .header("Content-Range", "bytes 0-0/2")
                .body("a")
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        let staged = c.store.blobs_root().join(".uploads").join(id);
        let alias = dir.path().join("session-symlink");
        std::os::unix::fs::symlink(&staged, &alias).unwrap();
        for path in [&staged, &alias] {
            for mode in ["copy", "reflink", "hardlink"] {
                let (rc, body, _) = c.dispatch(&command(
                    "blob.put",
                    "other",
                    json!({"path":path,"mode":mode,"immutable":true}),
                ));
                assert_eq!(rc, 10, "{body}");
                assert!(
                    body.contains("invalid_arguments: source inside the store"),
                    "{body}"
                );
            }
        }
        assert_eq!(
            client
                .patch(&url)
                .header("Content-Range", "bytes 1-1/2")
                .body("b")
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert_eq!(std::fs::read(staged).unwrap(), b"ab");
        assert!(!c.store.stat(&mds::blob::hash_bytes(b"a")).unwrap().present);
    }

    #[test]
    fn put_owner_override_and_mode_validation() {
        let (dir, c) = citizen();
        let src = dir.path().join("override.txt");
        std::fs::write(&src, b"override").unwrap();

        let (rc, body, _) = c.dispatch(&command(
            "blob.put",
            "filesd",
            json!({"path": src, "owner": "capture", "name": "shot.png"}),
        ));
        assert_eq!(rc, 0, "{body}");
        let reference: Value = serde_json::from_str(&body).unwrap();
        // name drives the mime sniff when mime is absent.
        assert_eq!(reference["mime"], "image/png");
        assert_eq!(reference["name"], "shot.png");

        let src2 = dir.path().join("hard.bin");
        std::fs::write(&src2, b"hard").unwrap();
        let (rc, body, _) = c.dispatch(&command(
            "blob.put",
            "filesd",
            json!({"path": src2, "mode": "hardlink"}),
        ));
        assert_eq!(rc, 10, "{body}");
        let err: Value = serde_json::from_str(&body).unwrap();
        assert!(err["error"].as_str().unwrap().contains("immutable"));

        let (rc, _, _) = c.dispatch(&command(
            "blob.put",
            "filesd",
            json!({"path": src2, "mode": "warp"}),
        ));
        assert_eq!(rc, 10);
        let (rc, _, _) = c.dispatch(&command("blob.put", "filesd", json!({})));
        assert_eq!(rc, 10);
    }

    #[test]
    fn stat_path_url_error_and_fetch_present() {
        let (dir, c) = citizen();
        let src = dir.path().join("u.bin");
        std::fs::write(&src, b"url me").unwrap();
        let (_, body, _) = c.dispatch(&command("blob.put", "t", json!({"path": src})));
        let id = serde_json::from_str::<Value>(&body).unwrap()["blob"]
            .as_str()
            .unwrap()
            .to_string();

        let (rc, body, _) = c.dispatch(&command("blob.url", "t", json!({"blob": id})));
        assert_eq!(rc, 0, "{body}");
        let url: Value = serde_json::from_str(&body).unwrap();
        assert!(
            url["url"]
                .as_str()
                .unwrap()
                .starts_with("http://10.42.0.5:4210/blob/")
        );

        let (rc, _body, _) = c.dispatch(&command("blob.path", "t", json!({"blob": id})));
        assert_eq!(rc, 0);
        let missing = "b3:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let (rc, body, _) = c.dispatch(&command("blob.path", "t", json!({"blob": missing})));
        assert_eq!(rc, 10);
        assert!(body.contains("not_present"));

        // fetch of a present blob: the immediate reply is the
        // completion — pinned to the caller, no fetch started.
        let (rc, body, events) = c.dispatch(&command("blob.fetch", "maild", json!({"blob": id})));
        assert_eq!(rc, 0, "{body}");
        let reply: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(reply["accepted"], true);
        assert_eq!(reply["present"], true);
        assert_eq!(reply["in_flight"], false);
        assert_eq!(reply["origin"], Value::Null);
        assert_eq!(events[0].topic, TOPIC_PINNED);
        let pinned: Value = serde_json::from_str(&events[0].message.body).unwrap();
        assert_eq!(pinned["owner"], "maild");
        let stat = c
            .dispatch(&command("blob.stat", "maild", json!({"blob": id})))
            .1;
        assert!(
            serde_json::from_str::<Value>(&stat).unwrap()["pins"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| o == "maild")
        );

        let (rc, body, _) = c.dispatch(&command("blob.warp", "t", json!({})));
        assert_eq!(rc, 10);
        assert!(body.contains("unknown blob command"));

        let (rc, body, _) = c.dispatch(&command("blob.stat", "t", json!({"blob": "nope"})));
        assert_eq!(rc, 10);
        assert!(body.contains("invalid blob id"));
    }

    #[test]
    fn fetch_arg_shapes() {
        let (dir, c) = citizen();
        // A reference object drives origin/instance; bad shapes refuse.
        let (rc, _, _) = c.dispatch(&command("blob.fetch", "t", json!({"blob": 7})));
        assert_eq!(rc, 10);
        let (rc, _, _) = c.dispatch(&command("blob.fetch", "t", json!({})));
        assert_eq!(rc, 10);
        let (rc, body, _) = c.dispatch(&command(
            "blob.fetch",
            "t",
            json!({"blob": {"blob": "b3:tooshort"}}),
        ));
        assert_eq!(rc, 10, "{body}");
        assert!(body.contains("invalid blob id"));
        // A valid id for bytes we do not hold is accepted (the fetch
        // itself goes nowhere in this runtime-less test — the reply
        // shape is what is asserted).
        let absent = "b3:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
        let (rc, body, _) = c.dispatch(&command(
            "blob.fetch",
            "maild",
            json!({"blob": {"blob": absent, "size": 5, "mime": "text/plain", "origin": "alpha"}}),
        ));
        assert_eq!(rc, 0, "{body}");
        let reply: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(reply["accepted"], true);
        assert_eq!(reply["present"], false);
        assert_eq!(reply["origin"], "alpha");
        let _ = dir;
    }

    #[test]
    fn props_dispatch_lists_and_gets() {
        let (_dir, c) = citizen();
        let (rc, body, _) = c.dispatch(&command("blob.props.list", "t", json!({})));
        assert_eq!(rc, 0, "{body}");
        let list: Value = serde_json::from_str(&body).unwrap();
        assert!(list.as_array().unwrap().iter().any(|p| p == "counts.blobs"));

        let (rc, body, _) = c.dispatch(&command("blob.props.get", "t", json!({})));
        assert_eq!(rc, 0, "{body}");
        let got: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(got["lane"]["port"], 4210);

        let (rc, body, _) = c.dispatch(&command(
            "blob.props.get",
            "t",
            json!({"path": "lane.port"}),
        ));
        assert_eq!(rc, 0, "{body}");
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), 4210);

        let (rc, body, _) = c.dispatch(&command("blob.props.watch", "t", json!({})));
        assert_eq!(rc, 0);
        assert!(body.contains(TOPIC_PROPS_CHANGED));
    }

    #[test]
    fn unpin_then_gc_dry_run_dispatch() {
        let (dir, c) = citizen();
        let src = dir.path().join("gc.bin");
        std::fs::write(&src, b"gc me").unwrap();
        let (_, body, _) = c.dispatch(&command("blob.put", "tmp", json!({"path": src})));
        let id = serde_json::from_str::<Value>(&body).unwrap()["blob"]
            .as_str()
            .unwrap()
            .to_string();

        let (rc, body, events) = c.dispatch(&command("blob.unpin", "tmp", json!({"blob": id})));
        assert_eq!(rc, 0, "{body}");
        assert_eq!(events[0].topic, TOPIC_UNPINNED);

        // Young file: dry run finds nothing to sweep.
        let (rc, body, _) = c.dispatch(&command("blob.gc", "t", json!({"dry_run": true})));
        assert_eq!(rc, 0, "{body}");
        let gc: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(gc["count"], 0);
    }

    #[test]
    fn events_carry_the_topic_command_and_json_body() {
        let (dir, c) = citizen();
        let src = dir.path().join("ev.bin");
        std::fs::write(&src, b"event").unwrap();
        let (_, body, events) = c.dispatch(&command("blob.put", "maild", json!({"path": src})));
        let id = serde_json::from_str::<Value>(&body).unwrap()["blob"]
            .as_str()
            .unwrap()
            .to_string();

        let pinned = &events[0];
        assert_eq!(pinned.topic, "blob.pinned");
        let parsed: Value = serde_json::from_str(&pinned.message.body).unwrap();
        assert_eq!(parsed["blob"], id.as_str());
        assert_eq!(parsed["owner"], "maild");
    }

    #[test]
    fn pin_events_share_one_body_shape_across_producers() {
        // n1: blob.put, blob.pin and blob.unpin publish exactly
        // {blob, owner} — no `event` key; the topic is the type.
        // (blob.fetch's completion pin builds the same literal.)
        let (dir, c) = citizen();
        let src = dir.path().join("shape.bin");
        std::fs::write(&src, b"shape").unwrap();
        let (_, body, put_events) = c.dispatch(&command("blob.put", "maild", json!({"path": src})));
        let id = serde_json::from_str::<Value>(&body).unwrap()["blob"].clone();
        let (_, _, pin_events) = c.dispatch(&command(
            "blob.pin",
            "t",
            json!({"blob": id, "owner": "filesd"}),
        ));
        let (_, _, unpin_events) = c.dispatch(&command(
            "blob.unpin",
            "t",
            json!({"blob": id, "owner": "filesd"}),
        ));
        for (events, topic, owner) in [
            (&put_events, TOPIC_PINNED, "maild"),
            (&pin_events, TOPIC_PINNED, "filesd"),
            (&unpin_events, TOPIC_UNPINNED, "filesd"),
        ] {
            assert_eq!(events[0].topic, topic);
            let parsed: Value = serde_json::from_str(&events[0].message.body).unwrap();
            assert_eq!(parsed, json!({"blob": id, "owner": owner}), "{topic}");
        }
    }

    #[test]
    fn startup_report_shape() {
        // Sanity on the report the daemon logs at open.
        let report = StartupReport {
            tmp_removed: 2,
            orphans: vec!["abcd".into()],
        };
        assert_eq!(report.tmp_removed, 2);
        assert_eq!(report.orphans.len(), 1);
    }

    // ---- M2: one slow command never blocks another ----

    /// Records each reply with the instant it landed.
    #[derive(Default)]
    struct RecordSink(std::sync::Mutex<Vec<(String, Instant)>>);

    impl ReplySink for RecordSink {
        fn respond<'a>(
            &'a self,
            command: &'a IncomingCommand,
            _rc: u8,
            _body: &'a str,
        ) -> crate::fetch::BoxFuture<'a, Result<()>> {
            self.0
                .lock()
                .unwrap()
                .push((command.command.clone(), Instant::now()));
            Box::pin(std::future::ready(Ok(())))
        }

        fn publish<'a>(&'a self, _event: &'a BusEvent) -> crate::fetch::BoxFuture<'a, Result<()>> {
            Box::pin(std::future::ready(Ok(())))
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_slow_command_does_not_delay_a_concurrent_blob_info() {
        let (dir, mut c) = citizen();
        // A 2 s blob.put (the slow-command hook stands in for a multi-GiB
        // hash+copy+re-hash) dispatched first; blob.info arriving right
        // behind it must still answer within 200 ms.
        c.slow_commands
            .insert("blob.put".into(), Duration::from_secs(2));
        let citizen = Arc::new(c);
        let sink = Arc::new(RecordSink::default());
        let (tx, rx) = mpsc::unbounded_channel();
        let start = Instant::now();
        tx.send(command(
            "blob.put",
            "maild",
            json!({"path": dir.path().join("slow.bin")}),
        ))
        .unwrap();
        tx.send(command("blob.info", "maild", json!({}))).unwrap();
        drop(tx);
        serve_commands(
            Arc::clone(&citizen),
            Arc::clone(&sink),
            rx,
            Arc::new(Semaphore::new(8)),
        )
        .await;
        let replies = sink.0.lock().unwrap().clone();
        assert_eq!(replies.len(), 2, "both commands answered");
        let (_, info_at) = replies
            .iter()
            .find(|(command_name, _)| command_name == "blob.info")
            .expect("blob.info replied");
        let (_, put_at) = replies
            .iter()
            .find(|(command_name, _)| command_name == "blob.put")
            .expect("blob.put replied");
        assert!(
            info_at.duration_since(start) < Duration::from_millis(200),
            "blob.info answered in {:?} while blob.put was still running",
            info_at.duration_since(start)
        );
        assert!(
            put_at.duration_since(start) >= Duration::from_secs(2),
            "blob.put genuinely held its 2 s (measured {:?}) — the slow command was not running",
            put_at.duration_since(start)
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn eight_slow_commands_holding_every_permit_do_not_starve_blob_info() {
        // M2a: command_max_concurrent 8, eight 2 s blob.puts hold every
        // permit; blob.info takes none and still answers in 200 ms.
        let (dir, mut c) = citizen();
        c.slow_commands
            .insert("blob.put".into(), Duration::from_secs(2));
        let citizen = Arc::new(c);
        let sink = Arc::new(RecordSink::default());
        let (tx, rx) = mpsc::unbounded_channel();
        let start = Instant::now();
        for i in 0..8 {
            tx.send(command(
                "blob.put",
                "maild",
                json!({"path": dir.path().join(format!("slow{i}.bin"))}),
            ))
            .unwrap();
        }
        tx.send(command("blob.info", "maild", json!({}))).unwrap();
        drop(tx);
        serve_commands(
            Arc::clone(&citizen),
            Arc::clone(&sink),
            rx,
            Arc::new(Semaphore::new(8)),
        )
        .await;
        let replies = sink.0.lock().unwrap().clone();
        assert_eq!(replies.len(), 9, "every command answered");
        let (_, info_at) = replies
            .iter()
            .find(|(command_name, _)| command_name == "blob.info")
            .expect("blob.info replied");
        assert!(
            info_at.duration_since(start) < Duration::from_millis(200),
            "blob.info answered in {:?} behind eight permit-holding puts",
            info_at.duration_since(start)
        );
        assert!(takes_command_permit("blob.gc") && !takes_command_permit("blob.fetch"));
    }

    #[test]
    fn a_second_concurrent_gc_answers_busy() {
        // M2b: one GC owner. The first sweep is held open; a second
        // blob.gc racing it answers rc 10 busy at once.
        let (_dir, c) = citizen();
        *c.store.gc_hold.lock().unwrap() = Some(Duration::from_millis(500));
        let replies = std::thread::scope(|s| {
            let first = s.spawn(|| c.dispatch(&command("blob.gc", "t", json!({"dry_run": true}))));
            std::thread::sleep(Duration::from_millis(100));
            let second = c.dispatch(&command("blob.gc", "t", json!({"dry_run": true})));
            (first.join().unwrap(), second)
        });
        let ((rc_first, body_first, _), (rc_second, body_second, _)) = replies;
        assert_eq!(rc_first, 0, "{body_first}");
        assert_eq!(rc_second, 10, "{body_second}");
        assert!(body_second.contains("busy"), "{body_second}");
        // The lock releases with the sweep: the next gc runs.
        *c.store.gc_hold.lock().unwrap() = None;
        assert_eq!(c.dispatch(&command("blob.gc", "t", json!({}))).0, 0);
    }
}
