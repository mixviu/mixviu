//! `blob.fetch`: cross-node pull over the byte lane, early reply,
//! completion through the `blob.fetched` event.
//!
//! The command **replies immediately** — never a deferred reply: the mesh
//! response timeout is 30 s (the mesh peer code) and a
//! multi-GiB pull outlives it. Completion is the `blob.fetched` event
//! (`retain: false`) plus the `blob.stat` transition `present:false →
//! true`.
//!
//! **Single-flight per hash:** a second `blob.fetch` for an in-flight
//! hash joins it, adds its pin on completion, and never starts a
//! second download.
//!
//! **Resolution:** `from` if given, else the reference's `origin` —
//! advisory, first try only. The lane **host** is the node's address in
//! the signed inventory (`mesh_addr` in the local `noded.peers` reply,
//! source `signed-inventory`); only the **port** comes from the peer, in
//! its reply to the free query `blob.lane.get {blob}` (the command
//! namespace is `blob.*`; the service is `blobd`, addressed
//! `blobd[-<instance>].<node>` through the local noded). A reply that
//! names another host is `lane_host_mismatch` and opens no connection.
//! When the source is unreachable, does not hold the blob or its lane
//! answers 404, the fetch fans `blob.has {blobs:[hash]}` out over
//! `noded.peers` (all peers, one round, bounded concurrency 4) and
//! fetches from the first `present`. `verify_failed` is terminal —
//! never retried against another peer.
//!
//! **Bounded:** at most `fetch_max_concurrent` (default 2) downloads
//! run; beyond that the command still replies `accepted` and the fetch
//! queues in-process up to `fetch_queue_max` (default 32) — above
//! that the command replies rc 10 `busy`. Never an unbounded queue. A
//! peer that never sends a response head, or a stalled body, aborts
//! after the same 30 s idle bound. The resolver
//! and peer roster sit behind small traits so tests inject them and
//! production wires noded; no unit test touches the Bus.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bus::PortReply;
use bus::native_client::{NodedClient, VerifiedConnection};
use futures_util::StreamExt;
use mds::blob;
use mds::types::BlobHash;
use serde_json::{Value, json};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tracing::{debug, warn};

use crate::citizen::{BusEvent, TOPIC_PINNED, domain_event, pin_event};
use crate::core::reference;
use crate::core::store::{PRIVATE_OWNER_PREFIX, Store};
use crate::lane::{ChannelReader, Frame};
use crate::props::{PropsInput, props_diff_events};

/// The completion event's topic, published `retain: false`.
pub const TOPIC_FETCHED: &str = "blob.fetched";

/// Idle read timeout on a lane response: no body bytes for this long
/// aborts the fetch (staging deleted) — the lane's upload bound,
/// mirrored.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// Frames buffered between the async response pump and the blocking
/// CAS writer (the lane's bound: backpressure, not throughput).
const PUMP_FRAMES: usize = 4;
/// TCP connect timeout for a lane GET — an unresponsive peer must not
/// hold a fetch slot for the mesh timeout.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Bound on the response head (m6): a peer that accepts the
/// connection and never answers must not hold a fetch slot either.
/// The idle bound, applied to the headers; short under test so the
/// hung-peer case runs in seconds.
const HEAD_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_secs(2)
} else {
    IDLE_TIMEOUT
};
/// `blob.has` fan-out concurrency bound (one round over the roster).
const FANOUT_CONCURRENCY: usize = 4;
/// Timeout around props/has Bus calls: above the 30 s mesh response
/// timeout, below the client's 60 s safety net, so a hung hop becomes
/// `origin_unreachable` instead of parking a slot.
const BUS_CALL_TIMEOUT: Duration = Duration::from_secs(35);
/// Timeout around one event publication (the citizen's own bound).
const PUBLISH_TIMEOUT: Duration = Duration::from_secs(60);
/// Backoff before the single record_fetch retry in the completion
/// path (F2): enough for a transient db hiccup to clear, short enough
/// not to hold the fetch task.
const PIN_RETRY_DELAY: Duration = Duration::from_millis(250);

pub(crate) type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The `blob.fetched` outcome taxonomy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchOutcome {
    /// Fetched, verified, pinned.
    Ok,
    /// No source was reachable at all — the origin would not resolve
    /// and no peer answered `blob.has`.
    OriginUnreachable,
    /// Sources answered and none holds the blob (a lane 404 or a
    /// peer's `has: false`).
    NotFoundAnywhere,
    /// The bytes a source served do not hash to the requested id.
    /// Terminal — never retried against another peer.
    VerifyFailed,
    /// The owner or total cap would be exceeded (declared
    /// `Content-Length` or the mid-stream counter).
    Quota,
    /// A holder was reached but the transfer or local ingest failed.
    Io,
    /// A source named a lane host other than its signed-inventory
    /// address. No connection was opened to it.
    LaneHostMismatch,
    /// A source's lane answered with a redirect. blobd follows none: a
    /// redirect could send the fetch to a host outside the inventory.
    LaneRedirect,
}

impl FetchOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::OriginUnreachable => "origin_unreachable",
            Self::NotFoundAnywhere => "not_found_anywhere",
            Self::VerifyFailed => "verify_failed",
            Self::Quota => "quota",
            Self::Io => "io",
            Self::LaneHostMismatch => "lane_host_mismatch",
            Self::LaneRedirect => "lane_redirect",
        }
    }

    /// What the caller can do next, carried in every failed
    /// `blob.fetched` (helpful refusals).
    pub fn hint(self) -> &'static str {
        match self {
            Self::Ok => "",
            Self::OriginUnreachable => {
                "No source answered. Check that the origin runs blobd with a lane and is in noded.peers, then fetch again."
            }
            Self::NotFoundAnywhere => {
                "No reachable member holds the blob. Ask its origin to blob.put or blob.pin it, then fetch again."
            }
            Self::VerifyFailed => {
                "The source served bytes that do not hash to the id. Fetch from another node with from, and check the source with blob.stat."
            }
            Self::Quota => {
                "Free space for the owner with blob.unpin and blob.gc, or raise quota_owner in this node's blobd config."
            }
            Self::Io => {
                "The transfer or the local store failed. Check this node's blobd log, then fetch again."
            }
            Self::LaneHostMismatch => {
                "The source named a lane host other than its signed-inventory address. Its lane_bind must use the node's mesh_addr."
            }
            Self::LaneRedirect => {
                "The source's lane answered with a redirect, and blobd follows none. Its blobd must serve the bytes itself on its mesh_addr; check for a proxy in front of its lane."
            }
        }
    }
}

/// The first-try source: a node name (never an IP) plus the remote
/// instance when the reference carries one.
#[derive(Debug, Clone)]
pub struct FetchTarget {
    pub node: String,
    pub instance: Option<String>,
}

/// Why a source gave no lane URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    /// The source is unreachable, holds no copy or has no lane: try the
    /// next source.
    Unreachable(String),
    /// The source named a lane host other than its signed-inventory
    /// address. No connection is opened to either host.
    HostMismatch(String),
}

/// Asks a source for its lane: the reply to the free query
/// `blob.lane.get {blob}` (the citizen's `blob.*` namespace — the
/// service is `blobd`, the command never carries the `blobd.` prefix)
/// addressed `blobd[-<instance>].<node>` through the local broker. The
/// reply is the peer's word, used for the port only: the [`Fetcher`]
/// takes the host from the [`Roster`] and checks the reply against it
/// ([`lane_url_from`]).
pub trait Resolver: Send + Sync {
    fn lane_reply<'a>(
        &'a self,
        node: &'a str,
        instance: Option<&'a str>,
        hash: &'a BlobHash,
    ) -> BoxFuture<'a, Result<Value, String>>;
}

/// The members and their lane hosts, read once per fetch attempt from
/// the local `noded.peers` and reused for the first try and the whole
/// holder fan-out.
#[derive(Debug, Clone, Default)]
pub struct Roster {
    /// Every peer, for the `blob.has` fan-out.
    names: Vec<String>,
    /// Each member's signed-inventory address; empty unless the roster
    /// came from the signed inventory.
    hosts: HashMap<String, std::net::IpAddr>,
    /// Why [`Self::host`] has no answer for any node (an unsigned roster).
    unsigned: Option<String>,
}

impl Roster {
    /// A roster from a `noded.peers` reply. Hosts are taken only from a
    /// reply whose source is the signed inventory.
    pub fn from_peers(peers: &Value) -> Self {
        let rows = peers
            .get("peers")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let names = rows
            .iter()
            .filter_map(|peer| peer.get("name").and_then(Value::as_str))
            .map(String::from)
            .collect();
        let source = peers.get("source").and_then(Value::as_str).unwrap_or("");
        if source != SIGNED_INVENTORY {
            return Self {
                names,
                hosts: HashMap::new(),
                unsigned: Some(format!(
                    "the local broker's roster is {:?}, not the signed inventory",
                    printable(source)
                )),
            };
        }
        let hosts = rows
            .iter()
            .filter_map(|peer| {
                let name = peer.get("name").and_then(Value::as_str)?;
                let addr = peer
                    .get("mesh_addr")
                    .and_then(Value::as_str)?
                    .parse()
                    .ok()?;
                Some((name.to_string(), addr))
            })
            .collect();
        Self {
            names,
            hosts,
            unsigned: None,
        }
    }

    /// TESTS ONLY: a signed roster from names and hosts.
    #[cfg(test)]
    pub(crate) fn signed(names: Vec<String>, hosts: HashMap<String, std::net::IpAddr>) -> Self {
        Self {
            names,
            hosts,
            unsigned: None,
        }
    }

    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// The lane host for `node`: its signed-inventory address. Never the
    /// peer's own word.
    pub fn host(&self, node: &str) -> Result<std::net::IpAddr, String> {
        if let Some(reason) = &self.unsigned {
            return Err(format!("{reason}; no lane host for {}", printable(node)));
        }
        self.hosts.get(node).copied().ok_or_else(|| {
            format!(
                "{} is not an active member with a mesh_addr in the signed inventory",
                printable(node)
            )
        })
    }
}

/// Longest peer-supplied text quoted in a log line or an event.
const QUOTED_MAX: usize = 128;

/// Peer-supplied text made safe to quote: at most [`QUOTED_MAX`] bytes,
/// every control or non-ASCII character escaped.
pub(crate) fn printable(text: &str) -> String {
    let mut end = text.len().min(QUOTED_MAX);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out: String = text[..end].chars().flat_map(char::escape_default).collect();
    if end < text.len() {
        out.push_str("...");
    }
    out
}

/// The command [`NodedResolver`] sends — `blob.lane.get`, the citizen's
/// own namespace (the service is `blobd`, the command is not
/// `blobd.lane.get`; B1). A shared constant so the citizen test can push
/// the resolver's exact command string through
/// [`crate::citizen::Citizen::dispatch`] and the two can never drift.
pub(crate) const RESOLVER_LANE_COMMAND: &str = "blob.lane.get";

/// The roster source the lane host must come from.
const SIGNED_INVENTORY: &str = "signed-inventory";

/// The lane URL from the inventory host and a `blob.lane.get` reply. The
/// reply supplies only the port; a `host` or `bind` that names any other
/// address is a [`ResolveError::HostMismatch`], checked before the port
/// so a wrong host is reported as such whatever else the reply says.
pub(crate) fn lane_url_from(
    host: std::net::IpAddr,
    to: &str,
    reply: &Value,
) -> Result<String, ResolveError> {
    // The address names a peer-supplied node or instance: quote it safely.
    let to = printable(to);
    let claimed = [
        reply
            .get("host")
            .and_then(Value::as_str)
            .map(|h| h.trim_matches(['[', ']']).to_string()),
        reply
            .get("bind")
            .and_then(Value::as_str)
            .map(|bind| match bind.parse::<SocketAddr>() {
                Ok(addr) => addr.ip().to_string(),
                Err(_) => bind.to_string(),
            }),
    ];
    for claimed in claimed.into_iter().flatten() {
        if claimed.parse::<std::net::IpAddr>().ok() != Some(host) {
            return Err(ResolveError::HostMismatch(format!(
                "{to} named lane host \"{}\"; its signed-inventory address is {host}",
                printable(&claimed)
            )));
        }
    }
    let port = reply
        .get("port")
        .and_then(Value::as_u64)
        .and_then(|port| u16::try_from(port).ok())
        .filter(|port| *port != 0)
        .ok_or_else(|| ResolveError::Unreachable(format!("{to} named no lane port")))?;
    Ok(format!("http://{}", SocketAddr::new(host, port)))
}

/// The `to` address [`NodedResolver`] uses: `blobd.<node>`, or
/// `blobd-<name>.<node>` when the reference carries an instance (the
/// same service name `Config::service_name` mints for a named
/// instance).
pub(crate) fn resolver_to(node: &str, instance: Option<&str>) -> String {
    match instance {
        Some(name) => format!("blobd-{name}.{node}"),
        None => format!("blobd.{node}"),
    }
}

/// The roster and the fallback. Production wires noded: one
/// `noded.peers` per fetch attempt for the [`Roster`], mesh-open
/// `blob.has` per peer for presence. `has` takes `self: Arc<Self>` so
/// the fan-out can run it bounded-concurrent on the runtime.
pub trait PeerSource: Send + Sync {
    fn roster(&self) -> BoxFuture<'static, Result<Roster, String>>;
    fn has(
        self: Arc<Self>,
        node: String,
        hash: BlobHash,
    ) -> BoxFuture<'static, Result<bool, String>>;
}

/// Where completion events go. Production: `topic.publish` with
/// `retain: false` through the live broker connection — noded's
/// `topic.publish` defaults to `retain: true`, which would replay the
/// last event to a late subscriber.
pub trait EventSink: Send + Sync {
    fn publish<'a>(&'a self, event: BusEvent) -> BoxFuture<'a, ()>;
}

/// The broker connection of the moment, shared by the production
/// resolver, peer source and event sink: blobd's own verified
/// connection exists per session (it reconnects), while the fetch
/// machinery lives across reconnects. `None` between connections —
/// resolution falls back, and events published then are buffered
/// (bounded, F7) for replay on the next connection.
#[derive(Clone, Default)]
pub struct ClientSlot {
    client: Arc<RwLock<Option<Arc<VerifiedConnection>>>>,
    pending: Arc<PendingEvents>,
}

impl ClientSlot {
    pub fn set(&self, client: Option<Arc<VerifiedConnection>>) {
        match client {
            Some(client) => {
                *self.client.write().unwrap() = Some(Arc::clone(&client));
                // F7: replay what was published while disconnected,
                // oldest first, before anything new publishes.
                let backlog = self.pending.drain();
                if !backlog.is_empty() {
                    tokio::spawn(async move {
                        for event in &backlog {
                            publish_event_via(client.client(), event).await;
                        }
                    });
                }
            }
            None => *self.client.write().unwrap() = None,
        }
    }

    fn get(&self) -> Option<Arc<VerifiedConnection>> {
        self.client.read().unwrap().clone()
    }

    fn buffer(&self, event: BusEvent) {
        self.pending.push(event);
    }

    #[cfg(test)]
    fn pending_len(&self) -> usize {
        self.pending.len()
    }

    #[cfg(test)]
    fn drain_pending_for_test(&self) -> Vec<BusEvent> {
        self.pending.drain()
    }
}

/// Events published while no broker connection exists, held for
/// replay on the next connection (F7). Bounded at 256 — a long
/// partition must not grow an unbounded queue — and beyond the bound
/// the OLDEST drop with a log line (recovery for a missed
/// `blob.fetched` is `blob.stat` present + the waiter's timeout).
#[derive(Default)]
pub(crate) struct PendingEvents {
    queue: Mutex<VecDeque<BusEvent>>,
}

impl PendingEvents {
    const CAP: usize = 256;

    pub(crate) fn push(&self, event: BusEvent) {
        let mut queue = self.queue.lock().unwrap();
        let dropped = if queue.len() >= Self::CAP {
            queue.pop_front()
        } else {
            None
        };
        queue.push_back(event);
        drop(queue);
        if let Some(dropped) = dropped {
            warn!(
                "fetch event backlog full ({}); dropping the oldest {} \
                 (recovery: blob.stat present + the waiter's timeout)",
                Self::CAP,
                dropped.topic
            );
        }
    }

    pub(crate) fn drain(&self) -> Vec<BusEvent> {
        self.queue.lock().unwrap().drain(..).collect()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.queue.lock().unwrap().len()
    }
}

// ---- Production wiring (noded through the client slot) ----

/// Asks a source for its lane port with `blob.lane.get` through the
/// local noded (the citizen's `blob.*` command namespace).
pub struct NodedResolver {
    client: ClientSlot,
}

impl NodedResolver {
    fn new(client: ClientSlot) -> Self {
        Self { client }
    }
}

/// One Bus call through the live connection, bounded by
/// [`BUS_CALL_TIMEOUT`]; an application refusal is an `Err` carrying its
/// message.
async fn bus_call(
    client: &NodedClient,
    to: &str,
    command: &str,
    args: Value,
) -> Result<Value, String> {
    let reply = tokio::time::timeout(BUS_CALL_TIMEOUT, client.call_typed(to, command, args))
        .await
        .map_err(|_| format!("{command} on {to} timed out"))?
        .map_err(|e| format!("{command} on {to}: {e}"))?;
    match reply {
        PortReply::Ok { value, .. } => Ok(value),
        // "Service 'blobd' not found" / "disconnected" / "Unknown mesh
        // node" / "Mesh bridge error" / a broker or blobd refusal — all
        // rc=10, all first-try-unreachable for this source.
        PortReply::AppError { message, .. } => Err(message),
    }
}

impl Resolver for NodedResolver {
    fn lane_reply<'a>(
        &'a self,
        node: &'a str,
        instance: Option<&'a str>,
        hash: &'a BlobHash,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move {
            let to = resolver_to(node, instance);
            let connection = self
                .client
                .get()
                .ok_or_else(|| "not connected to the broker".to_string())?;
            bus_call(
                connection.client(),
                &to,
                RESOLVER_LANE_COMMAND,
                json!({"blob": reference::blob_id(hash)}),
            )
            .await
        })
    }
}

/// The roster from `noded.peers` + mesh-open `blob.has`.
pub struct NodedPeers {
    client: ClientSlot,
}

impl NodedPeers {
    fn new(client: ClientSlot) -> Self {
        Self { client }
    }
}

impl PeerSource for NodedPeers {
    fn roster(&self) -> BoxFuture<'static, Result<Roster, String>> {
        let client = self.client.get();
        Box::pin(async move {
            let connection = client.ok_or_else(|| "not connected to the broker".to_string())?;
            let value = bus_call(connection.client(), "noded", "noded.peers", json!({})).await?;
            Ok(Roster::from_peers(&value))
        })
    }

    fn has(
        self: Arc<Self>,
        node: String,
        hash: BlobHash,
    ) -> BoxFuture<'static, Result<bool, String>> {
        Box::pin(async move {
            let connection = self
                .client
                .get()
                .ok_or_else(|| "not connected to the broker".to_string())?;
            let id = reference::blob_id(&hash);
            let to = format!("blobd.{node}");
            let value =
                bus_call(connection.client(), &to, "blob.has", json!({"blobs": [id]})).await?;
            Ok(value
                .get("present")
                .and_then(Value::as_array)
                .is_some_and(|present| present.iter().any(|v| v.as_str() == Some(id.as_str()))))
        })
    }
}

/// Publishes completion events `retain: false` through the live
/// connection; between connections the event is buffered (bounded,
/// see [`PendingEvents`]) and replayed on reconnect — best-effort
/// with a log line only if the backlog overflows (F7).
pub struct BusSink {
    client: ClientSlot,
}

impl BusSink {
    fn new(client: ClientSlot) -> Self {
        Self { client }
    }
}

impl EventSink for BusSink {
    fn publish<'a>(&'a self, event: BusEvent) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let Some(client) = self.client.get() else {
                // The 2026-09-26 silent failure: publishes going into a
                // slot nothing was ever going to write. Say it now.
                warn!(
                    topic = event.topic,
                    retain = false,
                    "client slot is None at publish time; buffering for reconnect"
                );
                self.client.buffer(event);
                return;
            };
            publish_event_via(client.client(), &event).await
        })
    }
}

/// One `retain: false` `topic.publish` through a live connection —
/// the shared home of the publication both the live sink and the
/// reconnect replay use. Never fails the caller: a lost broker logs
/// and continues (the `blob.stat` transition still happened).
async fn publish_event_via(client: &NodedClient, event: &BusEvent) {
    let headers = std::collections::BTreeMap::from([
        ("name".to_string(), event.topic.to_string()),
        // noded's topic.publish defaults retain: true; these
        // events must never replay to a late subscriber.
        ("retain".to_string(), "false".to_string()),
    ]);
    let wire = event.message.to_wire();
    match tokio::time::timeout(
        PUBLISH_TIMEOUT,
        client.send_with_headers("noded", "topic.publish", &headers, &wire),
    )
    .await
    {
        Ok(Ok(())) => debug!(topic = event.topic, retain = false, "fetch published"),
        Ok(Err(error)) => warn!(
            "fetch publish on {} failed (continuing): {error}",
            event.topic
        ),
        Err(_) => warn!("fetch publish on {} timed out (continuing)", event.topic),
    }
}

// ---- The fetcher ----

/// Bounds for the fetch machinery, from config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchConfig {
    /// Concurrent downloads; beyond it a fetch queues.
    pub max_concurrent: usize,
    /// Queue depth; a fetch beyond it is refused rc 10 `busy`.
    pub queue_max: usize,
    /// Total bound on one download's body (`fetch_deadline_secs`, m6);
    /// the idle timeout bounds only the gaps between frames.
    pub deadline: Duration,
}

impl Default for FetchConfig {
    fn default() -> Self {
        Self {
            max_concurrent: crate::core::config::DEFAULT_FETCH_MAX_CONCURRENT,
            queue_max: crate::core::config::DEFAULT_FETCH_QUEUE_MAX,
            deadline: Duration::from_secs(crate::core::config::DEFAULT_FETCH_DEADLINE_SECS),
        }
    }
}

impl FetchConfig {
    pub fn from_config(cfg: &crate::core::config::Config) -> Self {
        Self {
            max_concurrent: cfg.fetch_max_concurrent,
            queue_max: cfg.fetch_queue_max,
            deadline: Duration::from_secs(cfg.fetch_deadline_secs),
        }
    }
}

/// What [`Fetcher::submit`] decided — the command reply's `in_flight`
/// and `queued`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitOutcome {
    /// This call started the download: it took a concurrency slot at
    /// submit, so the download is not waiting on anything.
    Started,
    /// This call admitted a new fetch, but every slot is held: it
    /// waits in the (bounded) queue.
    Queued,
    /// A fetch for this hash was already in the system; the caller
    /// joined it (its pin lands on completion). `queued` is whether
    /// that fetch is still waiting for a slot.
    Joined { queued: bool },
    /// The queue is full; rc 10 `busy`.
    Busy,
}

/// Live gauges and lifetime counters (`fetch.*` props).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FetchGauges {
    pub in_flight: u64,
    pub queued: u64,
    pub completed: u64,
    pub failed: u64,
}

/// The owners an event may name: a private one's interest in a file isn't
/// for every subscriber.
fn named(owners: &[String]) -> Vec<&String> {
    owners
        .iter()
        .filter(|owner| !owner.starts_with(PRIVATE_OWNER_PREFIX))
        .collect()
}

struct Entry {
    /// Pin owners: the submitter plus every joiner.
    owners: Vec<String>,
    target: Option<FetchTarget>,
    /// Another node has asked too, so a file held here but not offered to it
    /// must be fetched as if it were not here.
    away: bool,
    /// True until the task holds a concurrency slot.
    queued: bool,
    /// The slot taken at submit (m5), handed to the task; `None` for a
    /// queued entry, whose task acquires one when it frees up.
    permit: Option<OwnedSemaphorePermit>,
}

#[derive(Default)]
struct FetchState {
    entries: HashMap<BlobHash, Entry>,
    /// Fetches holding a slot — the `fetch.in_flight` gauge. Raised
    /// only once a permit is held and lowered under this lock just
    /// before the permit drops, so it never exceeds
    /// `fetch_max_concurrent`.
    running: usize,
}

struct Inner {
    store: Arc<Store>,
    lane_bind: Option<SocketAddr>,
    instance: String,
    resolver: Arc<dyn Resolver>,
    peers: Arc<dyn PeerSource>,
    sink: Arc<dyn EventSink>,
    client: ClientSlot,
    /// Built on first use inside the runtime (construction itself
    /// must not require one — the citizen tests build a `Fetcher`
    /// outside any runtime). `Client` is a cheap `Arc` clone.
    http: OnceLock<reqwest::Client>,
    state: Mutex<FetchState>,
    slots: Arc<Semaphore>,
    jobs_tx: mpsc::UnboundedSender<BlobHash>,
    jobs_rx: tokio::sync::Mutex<Option<mpsc::UnboundedReceiver<BlobHash>>>,
    config: FetchConfig,
    completed: AtomicU64,
    failed: AtomicU64,
}

/// The fetch machinery: submit from the (synchronous) command dispatch,
/// download on the runtime, complete through the event sink.
/// Cheap to clone (`Arc` inside); construction never touches the
/// network.
#[derive(Clone)]
pub struct Fetcher(Arc<Inner>);

impl Fetcher {
    /// `client` is the ONE connection slot the resolver, peer source and
    /// event sink are wired around — the same slot
    /// [`Fetcher::set_client`] keeps current. It is a parameter (not
    /// created here) so `production` cannot hand the parts one slot
    /// while `Inner` keeps another: that exact wiring bug left every
    /// publish buffered and every resolution "not connected" with no
    /// error anywhere (found live, 2026-09-26).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        store: Arc<Store>,
        config: FetchConfig,
        lane_bind: Option<SocketAddr>,
        instance: String,
        client: ClientSlot,
        resolver: Arc<dyn Resolver>,
        peers: Arc<dyn PeerSource>,
        sink: Arc<dyn EventSink>,
    ) -> Self {
        let (jobs_tx, jobs_rx) = mpsc::unbounded_channel();
        Self(Arc::new(Inner {
            store,
            lane_bind,
            instance,
            resolver,
            peers,
            sink,
            client,
            http: OnceLock::new(),
            state: Mutex::new(FetchState::default()),
            slots: Arc::new(Semaphore::new(config.max_concurrent)),
            jobs_tx,
            jobs_rx: tokio::sync::Mutex::new(Some(jobs_rx)),
            config,
            completed: AtomicU64::new(0),
            failed: AtomicU64::new(0),
        }))
    }

    /// The production wiring: noded-addressed resolution, `noded.peers`
    /// fallback and Bus publication, all through the live connection
    /// slot [`Fetcher::set_client`] keeps current — ONE slot, shared by
    /// `Inner` and every part.
    pub fn production(
        store: Arc<Store>,
        cfg: &crate::core::config::Config,
        lane_bind: Option<SocketAddr>,
        instance: &str,
    ) -> Self {
        let client = ClientSlot::default();
        Self::new(
            store,
            FetchConfig::from_config(cfg),
            lane_bind,
            instance.to_string(),
            client.clone(),
            Arc::new(NodedResolver::new(client.clone())),
            Arc::new(NodedPeers::new(client.clone())),
            Arc::new(BusSink::new(client)),
        )
    }

    /// Submit a fetch. Synchronous and quick (a map insert and a
    /// channel send) — the command reply is immediate by construction.
    /// Admission is decided under the state lock by taking the slot
    /// itself (m5), never by reading a counter: a permit acquired →
    /// this call started the download and the task inherits the
    /// permit; none free → it queues (bounded); the queue full →
    /// `Busy`.
    pub fn submit(
        &self,
        hash: BlobHash,
        target: Option<FetchTarget>,
        owner: String,
        away: bool,
    ) -> SubmitOutcome {
        let outcome = self.submit_inner(hash, target.as_ref(), &owner, away);
        debug!(
            blob = reference::blob_id(&hash),
            origin = ?target.as_ref().map(|t| printable(&t.node)),
            instance = ?target
                .as_ref()
                .and_then(|t| t.instance.as_deref())
                .map(printable),
            owner = owner,
            outcome = ?outcome,
            "blob.fetch submitted"
        );
        outcome
    }

    fn submit_inner(
        &self,
        hash: BlobHash,
        target: Option<&FetchTarget>,
        owner: &str,
        away: bool,
    ) -> SubmitOutcome {
        let mut state = self.0.state.lock().unwrap();
        if let Some(entry) = state.entries.get_mut(&hash) {
            entry.owners.push(owner.to_string());
            entry.away |= away;
            return SubmitOutcome::Joined {
                queued: entry.queued,
            };
        }
        let permit = Arc::clone(&self.0.slots).try_acquire_owned().ok();
        let started = permit.is_some();
        if !started {
            let queued_count = state.entries.values().filter(|e| e.queued).count();
            if queued_count >= self.0.config.queue_max {
                return SubmitOutcome::Busy;
            }
        }
        if started {
            state.running += 1;
        }
        state.entries.insert(
            hash,
            Entry {
                owners: vec![owner.to_string()],
                target: target.cloned(),
                away,
                queued: !started,
                permit,
            },
        );
        drop(state);
        let _ = self.0.jobs_tx.send(hash);
        if started {
            SubmitOutcome::Started
        } else {
            SubmitOutcome::Queued
        }
    }

    /// Spawn the dispatcher (once, inside the runtime): one task per
    /// admitted fetch, each holding a concurrency slot for its whole
    /// download.
    pub async fn spawn_dispatcher(&self) -> Option<tokio::task::JoinHandle<()>> {
        let mut jobs_rx = self.0.jobs_rx.lock().await.take()?;
        let inner = Arc::clone(&self.0);
        Some(tokio::spawn(async move {
            let mut tasks = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    hash = jobs_rx.recv() => {
                        let Some(hash) = hash else { break };
                        let inner = Arc::clone(&inner);
                        tasks.spawn(async move { inner.run_fetch(hash).await; });
                    }
                    _ = tasks.join_next(), if !tasks.is_empty() => {}
                }
            }
        }))
    }

    /// The current broker connection for the production resolver, peer
    /// source and event sink; `None` between connections.
    pub fn set_client(&self, client: Option<Arc<VerifiedConnection>>) {
        self.0.client.set(client);
    }

    /// `fetch.in_flight` / `fetch.queued` gauges and lifetime
    /// `fetch.completed` / `fetch.failed` counters.
    pub fn gauges(&self) -> FetchGauges {
        let state = self.0.state.lock().unwrap();
        FetchGauges {
            in_flight: state.running as u64,
            queued: state.entries.values().filter(|e| e.queued).count() as u64,
            completed: self.0.completed.load(Ordering::Relaxed),
            failed: self.0.failed.load(Ordering::Relaxed),
        }
    }
}

impl Inner {
    /// One admitted fetch: slot, resolution chain, ingest, completion
    /// events. Runs as its own task; the entry exists for its whole
    /// lifetime (single-flight), removed only here.
    async fn run_fetch(self: Arc<Self>, hash: BlobHash) {
        // The slot is held for the whole download: a started fetch
        // inherits the permit submit took; a queued one waits for one
        // here.
        let submitted = self
            .state
            .lock()
            .unwrap()
            .entries
            .get_mut(&hash)
            .map(|entry| entry.permit.take());
        let permit = match submitted {
            None => return, // defensive: jobs and entries are 1:1
            Some(Some(permit)) => permit,
            Some(None) => match Arc::clone(&self.slots).acquire_owned().await {
                Ok(permit) => permit,
                Err(_) => return, // the semaphore is never closed
            },
        };
        let (target, owner, mut away) = {
            let mut state = self.state.lock().unwrap();
            let Some(entry) = state.entries.get_mut(&hash) else {
                return;
            };
            // A queued entry is promoted only now it holds a permit;
            // a started one was counted at submit.
            let promoted = entry.queued;
            entry.queued = false;
            let picked = (entry.target.clone(), entry.owners[0].clone(), entry.away);
            if promoted {
                state.running += 1;
            }
            picked
        };

        let mut attempt = self
            .execute(hash, target.clone(), owner.clone(), away)
            .await;

        // Completion: take the entry (its owners froze at this point —
        // later fetches for the same hash start fresh) and release the
        // slot. The gauge and the permit drop together under the state
        // lock (m5): a submit can never see a free count while the
        // permit is still held, so `Started` is always true and
        // `running` never exceeds `fetch_max_concurrent`. The download
        // is over; `complete()` pins and publishes outside the bound,
        // and its props diff sees the gauge already lowered.
        let mut permit = Some(permit);
        let (owners, away) = loop {
            let asked = {
                let mut state = self.state.lock().unwrap();
                // Another node joined after this fetch had settled for the
                // copy that is here: fetch again as if it were not.
                let local = attempt.outcome == FetchOutcome::Ok && attempt.origin_used.is_none();
                if local && !away && state.entries.get(&hash).is_some_and(|entry| entry.away) {
                    None
                } else {
                    let asked = state
                        .entries
                        .remove(&hash)
                        .map(|entry| (entry.owners, entry.away))
                        .unwrap_or_default();
                    state.running = state.running.saturating_sub(1);
                    drop(permit.take());
                    Some(asked)
                }
            };
            if let Some(asked) = asked {
                break asked;
            }
            away = true;
            attempt = self
                .execute(hash, target.clone(), owner.clone(), away)
                .await;
        };

        self.complete(hash, attempt, owners, away).await;
    }

    /// The resolution chain: origin first try, then the bounded
    /// `blob.has` fan-out over the peer roster, then classification.
    async fn execute(
        self: &Arc<Self>,
        hash: BlobHash,
        target: Option<FetchTarget>,
        owner: String,
        away: bool,
    ) -> Attempt {
        // The bytes may have landed while this fetch queued (a
        // concurrent put or fetch): nothing to move. Another node may not
        // learn that way that a private file is here, so for one the store is
        // asked first, whether the bytes are here or not.
        if (!away || self.store.offered(&hash).unwrap_or(false))
            && matches!(blob::exists(&self.store.blobs_root(), &hash), Ok(true))
        {
            let size = blob::size(&self.store.blobs_root(), &hash).unwrap_or(0);
            return Attempt::ok(None, size, "application/octet-stream".to_string(), None);
        }

        let mut answered_no = false; // a reachable source said "not present"
        let mut holder_failed = None; // a holder was reached but the transfer failed
        let mut too_slow = None; // a source outlived fetch_deadline_secs (m6)
        let mut mismatch = None; // a source named a host the inventory does not
        let mut redirected = None; // a source's lane answered with a redirect

        // One roster read for the whole attempt: the first try and the
        // fan-out take their hosts and names from it.
        let roster = self.peers.roster().await;

        let first = match &target {
            Some(target) => match self
                .lane_url(&roster, &target.node, target.instance.as_deref(), &hash)
                .await
            {
                Ok(url) => Some(url),
                Err(ResolveError::HostMismatch(error)) => {
                    mismatch = Some(error);
                    None
                }
                Err(ResolveError::Unreachable(_)) => None,
            },
            None => None,
        };
        if let (Some(target), Some(url)) = (target, first) {
            match self.try_source(&url, &hash, &owner).await {
                SourceOutcome::Fetched {
                    size,
                    mime,
                    reservation,
                } => return Attempt::ok(Some(target.node), size, mime, Some(reservation)),
                terminal @ (SourceOutcome::Verify { .. }
                | SourceOutcome::Quota(_)
                | SourceOutcome::Local(_)) => return Attempt::terminal(terminal),
                SourceOutcome::Lane404 => answered_no = true,
                // The origin served 200 and then failed — it
                // demonstrably holds the bytes; that is an `io`
                // outcome if nothing else serves them.
                SourceOutcome::StreamErr(error) => holder_failed = Some(error),
                SourceOutcome::Deadline(error) => too_slow = Some(error),
                SourceOutcome::Redirect(error) => redirected = Some(error),
                SourceOutcome::NetErr(_) => {}
            }
        }

        // Fallback: one round of `blob.has` over the roster, bounded.
        let peers = roster
            .as_ref()
            .map(|roster| roster.names().to_vec())
            .unwrap_or_default();
        let mut holders = Vec::new();
        for chunk in peers.chunks(FANOUT_CONCURRENCY) {
            let mut round = tokio::task::JoinSet::new();
            for peer in chunk {
                let peer = peer.clone();
                let source = Arc::clone(&self.peers);
                round.spawn(async move {
                    let result = source.has(peer.clone(), hash).await;
                    (peer, result)
                });
            }
            let mut by_peer: HashMap<String, Result<bool, String>> = HashMap::new();
            while let Some(joined) = round.join_next().await {
                if let Ok((peer, result)) = joined {
                    by_peer.insert(peer, result);
                }
            }
            for peer in chunk {
                match by_peer.get(peer.as_str()) {
                    Some(Ok(true)) => holders.push(peer.clone()),
                    Some(Ok(false)) => answered_no = true,
                    Some(Err(_)) | None => {} // unreachable peer: not an answer
                }
            }
        }

        for peer in &holders {
            match self.lane_url(&roster, peer, None, &hash).await {
                Ok(url) => match self.try_source(&url, &hash, &owner).await {
                    SourceOutcome::Fetched {
                        size,
                        mime,
                        reservation,
                    } => return Attempt::ok(Some(peer.clone()), size, mime, Some(reservation)),
                    terminal @ (SourceOutcome::Verify { .. }
                    | SourceOutcome::Quota(_)
                    | SourceOutcome::Local(_)) => return Attempt::terminal(terminal),
                    // A live holder's lane no longer serves it (a stale
                    // has): keep trying the remaining holders.
                    SourceOutcome::Lane404 => answered_no = true,
                    // The holder claimed the bytes (has: true) but the
                    // transfer failed — `io` if nothing else serves.
                    SourceOutcome::StreamErr(error) | SourceOutcome::NetErr(error) => {
                        holder_failed = Some(error)
                    }
                    SourceOutcome::Deadline(error) => too_slow = Some(error),
                    SourceOutcome::Redirect(error) => redirected = Some(error),
                },
                Err(ResolveError::HostMismatch(error)) => mismatch = Some(error),
                Err(ResolveError::Unreachable(_)) => continue,
            }
        }

        // Exhausted. Classify. A source that named a host outside the
        // signed inventory, or redirected the fetch, is reported first:
        // those are the loudest faults. A source that only failed by
        // outliving the deadline never served in time: unreachable, not
        // io (m6).
        if let Some(error) = mismatch {
            Attempt::failed(FetchOutcome::LaneHostMismatch, error)
        } else if let Some(error) = redirected {
            Attempt::failed(FetchOutcome::LaneRedirect, error)
        } else if let Some(error) = too_slow
            && holder_failed.is_none()
        {
            Attempt::failed(FetchOutcome::OriginUnreachable, error)
        } else if let Some(error) = holder_failed {
            Attempt::failed(
                FetchOutcome::Io,
                format!("a holder was reached but the transfer failed: {error}"),
            )
        } else if answered_no {
            Attempt::failed(
                FetchOutcome::NotFoundAnywhere,
                "no reachable node holds the blob".to_string(),
            )
        } else {
            Attempt::failed(
                FetchOutcome::OriginUnreachable,
                "no source was reachable: the origin would not resolve \
                 (or was not given) and no peer answered"
                    .to_string(),
            )
        }
    }

    /// The lane URL for `node`: the host from the attempt's roster (a
    /// node outside the signed inventory is never asked for a port), the
    /// port from the source's `blob.lane.get` reply, checked against the
    /// host by [`lane_url_from`].
    async fn lane_url(
        &self,
        roster: &Result<Roster, String>,
        node: &str,
        instance: Option<&str>,
        hash: &BlobHash,
    ) -> Result<String, ResolveError> {
        let to = resolver_to(node, instance);
        // Logged below; the node and instance may come from the caller.
        let shown = printable(&to);
        let result = async {
            let host = roster
                .as_ref()
                .map_err(|e| ResolveError::Unreachable(format!("noded.peers: {e}")))?
                .host(node)
                .map_err(ResolveError::Unreachable)?;
            let reply = self
                .resolver
                .lane_reply(node, instance, hash)
                .await
                .map_err(ResolveError::Unreachable)?;
            lane_url_from(host, &to, &reply)
        }
        .await;
        match &result {
            Ok(url) => {
                debug!(to = %shown, command_name = RESOLVER_LANE_COMMAND, rc = 0, url = %url, "lane resolved")
            }
            Err(ResolveError::HostMismatch(message)) => {
                warn!(to = %shown, command_name = RESOLVER_LANE_COMMAND, message = %message, "lane_host_mismatch; no connection opened")
            }
            Err(ResolveError::Unreachable(message)) => {
                debug!(to = %shown, command_name = RESOLVER_LANE_COMMAND, rc = 10, message = %message, "lane resolution failed")
            }
        }
        result
    }

    /// One `GET http://<lane>/blob/<hex>`: quota-checked from
    /// `Content-Length` before the first byte, streamed into mds
    /// staging (never buffered whole), the landed hash verified.
    async fn try_source(
        self: &Arc<Self>,
        url: &str,
        hash: &BlobHash,
        owner: &str,
    ) -> SourceOutcome {
        let hex = blob::hex(hash);
        let target = format!("{url}/blob/{hex}");
        let http = self
            .http
            .get_or_init(|| {
                reqwest::Client::builder()
                    .connect_timeout(CONNECT_TIMEOUT)
                    // A lane serves the bytes itself. Following a redirect
                    // would connect to a host the inventory never named.
                    .redirect(reqwest::redirect::Policy::none())
                    // Nor a proxy from HTTP_PROXY and the like: the GET
                    // goes to the inventory host and nowhere else.
                    .no_proxy()
                    .build()
                    .expect("build the fetch HTTP client")
            })
            .clone();
        let response = match tokio::time::timeout(HEAD_TIMEOUT, http.get(&target).send()).await {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                debug!(url = %target, "lane GET failed: {error}");
                return SourceOutcome::NetErr(format!("GET {target}: {error}"));
            }
            Err(_) => {
                debug!(
                    url = %target,
                    "lane GET sent no response head within {}s",
                    HEAD_TIMEOUT.as_secs()
                );
                return SourceOutcome::NetErr(format!(
                    "GET {target}: no response head within {}s",
                    HEAD_TIMEOUT.as_secs()
                ));
            }
        };
        match response.status() {
            reqwest::StatusCode::OK => {}
            reqwest::StatusCode::NOT_FOUND => {
                debug!(url = %target, status = 404, "lane GET");
                return SourceOutcome::Lane404;
            }
            status if status.is_redirection() => {
                let location = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .map(|v| printable(&String::from_utf8_lossy(v.as_bytes())))
                    .unwrap_or_default();
                warn!(url = %target, status = status.as_u16(), location = %location, "lane_redirect; not followed");
                return SourceOutcome::Redirect(format!(
                    "lane answered {status} for {target} (location \"{location}\"); redirects are not followed"
                ));
            }
            status => {
                debug!(url = %target, status = status.as_u16(), "lane GET");
                return SourceOutcome::NetErr(format!("lane answered {status} for {target}"));
            }
        }
        debug!(url = %target, status = 200, "lane GET serving body");

        // Quota before the first byte, reserved at admission (M3): the
        // declared Content-Length, or the whole remaining room when
        // absent — concurrent downloads for one owner can no longer
        // each spend the same headroom. The reservation travels with
        // the attempt and releases when the pin settles.
        let reservation = match self.store.reserve_upload(owner, response.content_length()) {
            Ok(reservation) => reservation,
            Err(e @ crate::core::store::StoreError::QuotaOwner { .. }) => {
                return SourceOutcome::Quota(e.to_string());
            }
            Err(e @ crate::core::store::StoreError::QuotaTotal { .. }) => {
                return SourceOutcome::Quota(e.to_string());
            }
            Err(e) => return SourceOutcome::Local(e.to_string()),
        };
        let cap = reservation.cap();
        let mime = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.split(';').next().unwrap_or(v).trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "application/octet-stream".to_string());

        let (tx, rx) = mpsc::channel::<Frame>(PUMP_FRAMES);
        let deadline = tokio::time::Instant::now() + self.config.deadline;
        let mut pump =
            crate::shutdown::AbortTask(tokio::spawn(pump_response(response, tx, cap, deadline)));
        let reader_store = Arc::clone(&self.store);
        let expected = *hash;
        // The reservation rides inside the write task (its release
        // must outlast the stream) and comes back out on success, so
        // it can outlive this frame and settle after the pin lands.
        let landed = tokio::task::spawn_blocking(move || {
            let landed = blob::put_reader_expect(
                &reader_store.blobs_root(),
                ChannelReader::new(rx),
                &expected,
            );
            (landed, reservation)
        })
        .await;
        let _ = (&mut pump.0).await;

        match landed {
            // put_reader_expect compared before committing, so a
            // success here is verified: the landed hash is the
            // requested one.
            Ok((Ok((_landed, size)), reservation)) => {
                debug!(url = %target, size, "fetched bytes verified");
                SourceOutcome::Fetched {
                    size,
                    mime,
                    reservation,
                }
            }
            Ok((Err(mds::Error::BlobCorrupt(message)), _reservation)) => {
                // The body did not hash to the requested id. Nothing
                // ever entered the CAS — mds removed the staging
                // before any commit — so there is nothing to undo.
                debug!(url = %target, "verify failed: {message}");
                SourceOutcome::Verify(message)
            }
            Ok((Err(error), _reservation)) => {
                // The abort reason rode inside the io::Error that
                // stopped the stream; put_reader_expect has already
                // deleted the staging file by the time it surfaces
                // here.
                match abort_kind(&error) {
                    Some(FetchAbort::Cap) => SourceOutcome::Quota(
                        "quota: the body passed the remaining cap mid-stream".to_string(),
                    ),
                    Some(FetchAbort::Deadline) => SourceOutcome::Deadline(format!(
                        "GET {target}: the body passed its total deadline of {}s \
                         (fetch_deadline_secs)",
                        self.config.deadline.as_secs()
                    )),
                    _ => SourceOutcome::StreamErr(error.to_string()),
                }
            }
            Err(join) => SourceOutcome::Local(format!("fetch write task failed: {join}")),
        }
    }

    /// Ingest on success, counters, and the completion events: one
    /// `blob.pinned` per newly pinned owner, the props diff, then
    /// `blob.fetched` last — it is the completion signal.
    ///
    /// The pin is the completion's contract: `ok` is never published
    /// without it (F2). A failed `record_fetch` is retried once after
    /// a short backoff (a transient db hiccup); a second failure turns
    /// the attempt into outcome `io` with the error, so every joined
    /// caller learns the truth instead of trusting an unpinned blob.
    async fn complete(
        self: &Arc<Self>,
        hash: BlobHash,
        mut attempt: Attempt,
        owners: Vec<String>,
        away: bool,
    ) {
        let id = reference::blob_id(&hash);
        let mut events = Vec::new();
        if attempt.outcome == FetchOutcome::Ok {
            // Settle the admission's quota reservation after the pins
            // account the real size (M3); on every other path it has
            // already dropped with the attempt's failure.
            let reservation = attempt.reservation.take();
            let before = self.props_input();
            let pin_result = match self.store.record_fetch_reserved(
                &hash,
                attempt.size.unwrap_or(0),
                attempt
                    .mime
                    .as_deref()
                    .unwrap_or("application/octet-stream"),
                attempt.origin_used.as_deref().unwrap_or("unknown"),
                &owners,
                reservation.as_ref(),
            ) {
                Ok(pinned) => Ok(pinned),
                Err(first) => {
                    warn!("record_fetch for {id} failed ({first}); retrying once");
                    tokio::time::sleep(PIN_RETRY_DELAY).await;
                    self.store
                        .record_fetch_reserved(
                            &hash,
                            attempt.size.unwrap_or(0),
                            attempt
                                .mime
                                .as_deref()
                                .unwrap_or("application/octet-stream"),
                            attempt.origin_used.as_deref().unwrap_or("unknown"),
                            &owners,
                            reservation.as_ref(),
                        )
                        .map_err(|second| format!("{first}; retry: {second}"))
                }
            };
            match pin_result {
                // R1: no owner fits its cap — the bytes landed but
                // nobody holds them, which is a quota outcome, not ok.
                Ok(pins) if pins.none_fit() => {
                    debug!(blob = id, refused = ?pins.refused, "no owner cap fits; nothing pinned");
                    self.failed.fetch_add(1, Ordering::Relaxed);
                    events.push(domain_event(
                        TOPIC_FETCHED,
                        json!({
                            "blob": id,
                            "outcome": FetchOutcome::Quota.as_str(),
                            "origin_used": Value::Null,
                            "error": "no owner's cap fits the fetched blob; nothing pinned",
                            "hint": FetchOutcome::Quota.hint(),
                            "refused": named(&pins.refused),
                        }),
                    ));
                }
                Ok(pins) => {
                    debug!(
                        blob = id,
                        pinned = ?pins.pinned,
                        held = ?pins.held,
                        refused = ?pins.refused,
                        "fetch pinned"
                    );
                    for owner in &pins.pinned {
                        events.extend(pin_event(&self.store, TOPIC_PINNED, &hash, owner));
                    }
                    self.completed.fetch_add(1, Ordering::Relaxed);
                    let after = self.props_input();
                    events.extend(props_diff_events(&before, &after));
                    let mut body = json!({
                        "blob": id,
                        "outcome": attempt.outcome.as_str(),
                        "origin_used": attempt.origin_used,
                        "size": attempt.size,
                    });
                    // R1: over-cap joiners are named; the owners that
                    // fit are pinned and the outcome stays ok for them.
                    let refused = named(&pins.refused);
                    if !refused.is_empty() {
                        body["refused"] = json!(refused);
                    }
                    events.push(domain_event(TOPIC_FETCHED, body));
                }
                Err(error) => {
                    warn!("pin for {id} failed after the download landed: {error}");
                    self.failed.fetch_add(1, Ordering::Relaxed);
                    events.push(domain_event(
                        TOPIC_FETCHED,
                        json!({
                            "blob": id,
                            "outcome": FetchOutcome::Io.as_str(),
                            "origin_used": Value::Null,
                            "error": format!("pin failed after the download landed: {error}"),
                            "hint": FetchOutcome::Io.hint(),
                        }),
                    ));
                }
            }
            drop(reservation);
        } else {
            debug!(
                blob = id,
                outcome = attempt.outcome.as_str(),
                error = ?attempt.error,
                "fetch failed"
            );
            self.failed.fetch_add(1, Ordering::Relaxed);
            events.push(domain_event(
                TOPIC_FETCHED,
                json!({
                    "blob": id,
                    "outcome": attempt.outcome.as_str(),
                    "origin_used": Value::Null,
                    "error": attempt.error,
                    "hint": attempt.outcome.hint(),
                }),
            ));
        }
        // An event names the hash to every subscriber. A fetch that is private
        // to all who asked has none, nor has one whose file is private by now;
        // they see it land through `blob.stat`. When another node asked too, it
        // was fetched as if it were not here, and the event says no more.
        let hidden = !owners.is_empty()
            && owners.iter().all(|o| o.starts_with(PRIVATE_OWNER_PREFIX))
            || !away && self.store.private(&hash).unwrap_or(true);
        if hidden {
            events.retain(|event| event.topic != TOPIC_FETCHED);
        }
        for event in events {
            self.sink.publish(event).await;
        }
    }

    /// A full props snapshot for the completion diff (the same shape
    /// the citizen serves); store failures degrade to defaults — a
    /// props glitch must not eat the `blob.fetched` event.
    fn props_input(&self) -> PropsInput {
        let (counts_blobs, counts_pins) = self.store.counts().unwrap_or((0, 0));
        let quota = self.store.quota_report(None).unwrap_or_default();
        let (in_flight, queued) = {
            let state = self.state.lock().unwrap();
            (
                state.running as u64,
                state.entries.values().filter(|e| e.queued).count() as u64,
            )
        };
        PropsInput {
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
            fetch_in_flight: in_flight,
            fetch_queued: queued,
            fetch_completed: self.completed.load(Ordering::Relaxed),
            fetch_failed: self.failed.load(Ordering::Relaxed),
        }
    }
}

// ---- Attempts and sources ----

/// The result of the resolution chain for one hash.
struct Attempt {
    outcome: FetchOutcome,
    origin_used: Option<String>,
    size: Option<u64>,
    mime: Option<String>,
    error: Option<String>,
    /// The download's quota reservation (M3), held from admission
    /// until the pins account the real size; `None` when the bytes
    /// were already present.
    reservation: Option<crate::core::store::Reservation>,
}

impl Attempt {
    fn ok(
        origin_used: Option<String>,
        size: u64,
        mime: String,
        reservation: Option<crate::core::store::Reservation>,
    ) -> Self {
        Self {
            outcome: FetchOutcome::Ok,
            origin_used,
            size: Some(size),
            mime: Some(mime),
            error: None,
            reservation,
        }
    }

    fn terminal(source: SourceOutcome) -> Self {
        let (outcome, error) = match source {
            SourceOutcome::Verify(message) => (FetchOutcome::VerifyFailed, message),
            SourceOutcome::Quota(error) => (FetchOutcome::Quota, error),
            SourceOutcome::Local(error) => (FetchOutcome::Io, error),
            other => (FetchOutcome::Io, format!("{other:?}")),
        };
        Self::failed(outcome, error)
    }

    fn failed(outcome: FetchOutcome, error: String) -> Self {
        Self {
            outcome,
            origin_used: None,
            size: None,
            mime: None,
            error: Some(error),
            reservation: None,
        }
    }
}

/// What one source said.
#[derive(Debug)]
enum SourceOutcome {
    Fetched {
        size: u64,
        mime: String,
        /// The admission's quota reservation (M3), carried to
        /// `complete` so it releases only after the pins account the
        /// real size.
        reservation: crate::core::store::Reservation,
    },
    /// Bytes did not hash to the requested id; terminal, never
    /// retried. mds's `put_reader_expect` rejected them before any
    /// commit, so no CAS entry exists under either hash; the message
    /// names both.
    Verify(String),
    /// Over the owner/total cap; terminal (the bytes are the same size
    /// from any peer).
    Quota(String),
    /// A live lane answered 404 — try the next source.
    Lane404,
    /// The source never served a body (connect refused, an odd
    /// status) — try the next source.
    NetErr(String),
    /// The body started and failed mid-stream — the source
    /// demonstrably holds the bytes.
    StreamErr(String),
    /// The body outlived `fetch_deadline_secs` (m6): the source is too
    /// slow to count as serving. Try the next source; with none, the
    /// outcome is `origin_unreachable` naming the deadline.
    Deadline(String),
    /// The lane answered with a redirect, which is never followed — try
    /// the next source; with none, the outcome is `lane_redirect`.
    Redirect(String),
    /// Local store failure; terminal.
    Local(String),
}

/// Why a fetch stream was aborted mid-body. Travels through the pump
/// channel inside an `io::Error` so `put_reader_expect`'s error path
/// (which deletes the staging file) runs before the classifier sees
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FetchAbort {
    Cap,
    Idle,
    /// The download's total deadline (`fetch_deadline_secs`) passed.
    Deadline,
}

impl std::fmt::Display for FetchAbort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cap => write!(f, "quota: the body passed the remaining cap mid-stream"),
            Self::Idle => write!(f, "lane read idle for over 30s"),
            Self::Deadline => write!(
                f,
                "download passed its total deadline (fetch_deadline_secs)"
            ),
        }
    }
}

impl std::error::Error for FetchAbort {}

fn abort_kind(error: &mds::Error) -> Option<FetchAbort> {
    match error {
        mds::Error::Io(io) => io.get_ref().and_then(|r| r.downcast_ref().copied()),
        _ => None,
    }
}

/// Pump the lane response into the channel the blocking CAS writer
/// reads, enforcing the mid-stream cap, the idle timeout and the total
/// `deadline` (the lane's own upload pump, mirrored).
async fn pump_response(
    response: reqwest::Response,
    tx: mpsc::Sender<Frame>,
    cap: u64,
    deadline: tokio::time::Instant,
) {
    let mut count: u64 = 0;
    let mut stream = response.bytes_stream();
    loop {
        let wake = deadline.min(tokio::time::Instant::now() + IDLE_TIMEOUT);
        let item = match tokio::time::timeout_at(wake, stream.next()).await {
            Err(_) => {
                let abort = if tokio::time::Instant::now() >= deadline {
                    FetchAbort::Deadline
                } else {
                    FetchAbort::Idle
                };
                let _ = tx.send(Frame::Abort(io::Error::other(abort))).await;
                return;
            }
            Ok(None) => {
                let _ = tx.send(Frame::Eof).await;
                return;
            }
            Ok(Some(Err(error))) => {
                let _ = tx
                    .send(Frame::Abort(io::Error::other(format!(
                        "lane body: {error}"
                    ))))
                    .await;
                return;
            }
            Ok(Some(Ok(bytes))) => bytes,
        };
        if item.is_empty() {
            continue;
        }
        count += item.len() as u64;
        if count > cap {
            let _ = tx
                .send(Frame::Abort(io::Error::other(FetchAbort::Cap)))
                .await;
            return;
        }
        if tx.send(Frame::Data(item)).await.is_err() {
            return; // reader gone; it owns the error surface now
        }
    }
}

// ---- Test support (injected resolver / roster / sink) ----

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::collections::HashSet;
    use std::time::Instant;

    /// Each node's `blob.lane.get` reply. `map(node, "http://ip:port")`
    /// answers `{port}` and records `ip` as the node's signed-inventory
    /// address for [`ListPeers::covering`]; `reply` sets any reply;
    /// nodes in `unreachable` always fail (the `Service 'blobd' not
    /// found` shape, from the fetcher's point of view).
    #[derive(Default)]
    pub(crate) struct MapResolver {
        replies: HashMap<String, Value>,
        hosts: HashMap<String, std::net::IpAddr>,
        unreachable: HashSet<String>,
    }

    impl MapResolver {
        pub(crate) fn map(mut self, node: &str, url: impl Into<String>) -> Self {
            let url = url.into();
            let addr: SocketAddr = url
                .trim_start_matches("http://")
                .parse()
                .expect("a test lane URL is http://ip:port");
            self.replies
                .insert(node.to_string(), json!({"port": addr.port()}));
            self.hosts.insert(node.to_string(), addr.ip());
            self
        }

        /// `node` is a member at `host` and answers `blob.lane.get`
        /// with `reply`, word for word.
        pub(crate) fn reply(mut self, node: &str, host: &str, reply: Value) -> Self {
            self.replies.insert(node.to_string(), reply);
            self.hosts.insert(node.to_string(), host.parse().unwrap());
            self
        }

        pub(crate) fn unreachable(mut self, node: &str) -> Self {
            self.unreachable.insert(node.to_string());
            self
        }
    }

    impl Resolver for MapResolver {
        fn lane_reply<'a>(
            &'a self,
            node: &'a str,
            _instance: Option<&'a str>,
            _hash: &'a BlobHash,
        ) -> BoxFuture<'a, Result<Value, String>> {
            Box::pin(std::future::ready(if self.unreachable.contains(node) {
                Err(format!(
                    "Service 'blobd' not found on {node} (test resolver)"
                ))
            } else {
                self.replies
                    .get(node)
                    .cloned()
                    .ok_or_else(|| format!("no lane mapped for {node} (test resolver)"))
            }))
        }
    }

    /// Always unreachable — for citizen tests that never fetch.
    pub(crate) struct NullResolver;

    impl Resolver for NullResolver {
        fn lane_reply<'a>(
            &'a self,
            node: &'a str,
            _instance: Option<&'a str>,
            _hash: &'a BlobHash,
        ) -> BoxFuture<'a, Result<Value, String>> {
            Box::pin(std::future::ready(Err(format!(
                "Service 'blobd' not found on {node} (null resolver)"
            ))))
        }
    }

    /// A fixed signed roster whose `blob.has` answers by checking the
    /// peer's real store — exactly what production's mesh-open
    /// `blob.has` would say. Fan-out peers sit on loopback, where the
    /// test lanes listen. `rosters` counts the roster reads.
    #[derive(Default)]
    pub(crate) struct ListPeers {
        peers: Vec<String>,
        hosts: HashMap<String, std::net::IpAddr>,
        stores: HashMap<String, Arc<Store>>,
        pub(crate) rosters: Arc<AtomicU64>,
    }

    impl ListPeers {
        pub(crate) fn with_peer(mut self, node: &str, store: Arc<Store>) -> Self {
            self.peers.push(node.to_string());
            self.hosts
                .entry(node.to_string())
                .or_insert(std::net::Ipv4Addr::LOCALHOST.into());
            self.stores.insert(node.to_string(), store);
            self
        }

        /// `node` is a member at `host` in the signed inventory, outside
        /// the fan-out list.
        pub(crate) fn host(mut self, node: &str, host: std::net::IpAddr) -> Self {
            self.hosts.insert(node.to_string(), host);
            self
        }

        /// Every node `resolver` maps is a member at the host its URL
        /// names, as the signed inventory would list it.
        pub(crate) fn covering(mut self, resolver: &MapResolver) -> Self {
            for (node, host) in &resolver.hosts {
                self.hosts.insert(node.clone(), *host);
            }
            self
        }
    }

    impl PeerSource for ListPeers {
        fn roster(&self) -> BoxFuture<'static, Result<Roster, String>> {
            self.rosters.fetch_add(1, Ordering::SeqCst);
            Box::pin(std::future::ready(Ok(Roster::signed(
                self.peers.clone(),
                self.hosts.clone(),
            ))))
        }

        fn has(
            self: Arc<Self>,
            node: String,
            hash: BlobHash,
        ) -> BoxFuture<'static, Result<bool, String>> {
            Box::pin(std::future::ready(Ok(self
                .stores
                .get(&node)
                .map(|store| blob::exists(&store.blobs_root(), &hash).unwrap_or(false))
                .unwrap_or(false))))
        }
    }

    /// An empty roster — for citizen tests that never fetch.
    pub(crate) struct NullPeers;

    impl PeerSource for NullPeers {
        fn roster(&self) -> BoxFuture<'static, Result<Roster, String>> {
            Box::pin(std::future::ready(Ok(Roster::default())))
        }

        fn has(
            self: Arc<Self>,
            _node: String,
            _hash: BlobHash,
        ) -> BoxFuture<'static, Result<bool, String>> {
            Box::pin(std::future::ready(Ok(false)))
        }
    }

    /// Records completion events; tests await them by topic.
    #[derive(Clone, Default)]
    pub(crate) struct TestSink(Arc<Mutex<Vec<BusEvent>>>);

    impl EventSink for TestSink {
        fn publish<'a>(&'a self, event: BusEvent) -> BoxFuture<'a, ()> {
            self.0.lock().unwrap().push(event);
            Box::pin(std::future::ready(()))
        }
    }

    impl TestSink {
        /// Wait (polling) for the newest event on `topic` whose body
        /// matches `pred`; `None` on timeout.
        pub(crate) async fn wait(
            &self,
            topic: &str,
            pred: impl Fn(&Value) -> bool,
            timeout: Duration,
        ) -> Option<Value> {
            let deadline = Instant::now() + timeout;
            loop {
                let found = {
                    let events = self.0.lock().unwrap();
                    events.iter().rev().find_map(|event| {
                        if event.topic != topic {
                            return None;
                        }
                        let value: Value = serde_json::from_str(&event.message.body).ok()?;
                        pred(&value).then_some(value)
                    })
                };
                if let Some(value) = found {
                    return Some(value);
                }
                if Instant::now() >= deadline {
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }

        /// Every event body seen on `topic`, in order.
        pub(crate) fn bodies(&self, topic: &str) -> Vec<Value> {
            self.0
                .lock()
                .unwrap()
                .iter()
                .filter(|event| event.topic == topic)
                .map(|event| serde_json::from_str(&event.message.body).unwrap_or(Value::Null))
                .collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{ListPeers, MapResolver, TestSink};
    use super::*;
    use crate::citizen::{CallerId, Citizen};
    use crate::core::store::{PutOptions, StoreOptions};
    use crate::lane::test_support::{counted_lane, options_for, pseudo_random};
    use bus::native_client::IncomingCommand;
    use std::collections::BTreeMap;
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    /// A citizen + fetcher pair over `store`, with the injected
    /// resolver, roster and recording sink, and the dispatcher running.
    async fn fetch_setup(
        store: Arc<Store>,
        lane_bind: Option<SocketAddr>,
        resolver: MapResolver,
        peers: ListPeers,
    ) -> (Citizen, Fetcher, TestSink) {
        let sink = TestSink::default();
        let peers = peers.covering(&resolver);
        let fetcher = Fetcher::new(
            Arc::clone(&store),
            FetchConfig::default(),
            lane_bind,
            "default".into(),
            ClientSlot::default(),
            Arc::new(resolver),
            Arc::new(peers),
            Arc::new(sink.clone()),
        );
        let citizen = Citizen::new(
            store,
            "blobd".into(),
            "default".into(),
            lane_bind,
            Arc::new(fetcher.clone()),
        );
        fetcher.spawn_dispatcher().await;
        (citizen, fetcher, sink)
    }

    /// A plain store (no lane) named `origin`.
    fn bare_store(origin: &str) -> (TempDir, Arc<Store>) {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store"), options_for(origin)).unwrap();
        (dir, Arc::new(store))
    }

    fn command(command_name: &str, from: &str, args: Value) -> IncomingCommand {
        let mut headers = BTreeMap::new();
        headers.insert("args".into(), args.to_string());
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

    fn tmp_is_empty(store: &Store) -> bool {
        match std::fs::read_dir(store.blobs_root().join(".tmp")) {
            Ok(mut entries) => entries.next().is_none(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => true,
            Err(_) => false,
        }
    }

    /// Read one HTTP/1.1 request head (through the blank line).
    async fn read_head(stream: &mut TcpStream) -> String {
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            assert_eq!(
                stream.read(&mut byte).await.unwrap(),
                1,
                "peer closed mid-head"
            );
            buf.push(byte[0]);
            if buf.ends_with(b"\r\n\r\n") {
                break;
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    // ---- B1: the resolver's exact command must be a citizen command ----

    #[test]
    fn resolver_lane_command_dispatches_through_the_citizen() {
        // B1 was exactly this drift: the resolver sent `blobd.props.get`,
        // the citizen routes only `blob.*`, and every remote resolution
        // answered "unknown blob command". Push the resolver's command
        // string through Citizen::dispatch so the two can never drift
        // again.
        let (dir, store) = bare_store("B");
        let src = dir.path().join("held");
        std::fs::write(&src, b"held bytes").unwrap();
        let held = store.put(&src, &PutOptions::new("filesd")).unwrap();
        let held_id = reference::blob_id(&held.reference.hash);
        let lane: SocketAddr = "10.42.0.9:4210".parse().unwrap();
        let fetcher = Fetcher::new(
            Arc::clone(&store),
            FetchConfig::default(),
            Some(lane),
            "default".into(),
            ClientSlot::default(),
            Arc::new(crate::fetch::test_support::NullResolver),
            Arc::new(crate::fetch::test_support::NullPeers),
            Arc::new(TestSink::default()),
        );
        let citizen = Citizen::new(
            store,
            "blobd".into(),
            "default".into(),
            Some(lane),
            Arc::new(fetcher),
        );
        let (rc, body, _) = citizen.dispatch(&command(
            RESOLVER_LANE_COMMAND,
            "maild",
            json!({"blob": held_id}),
        ));
        assert_eq!(rc, 0, "{body}");
        let reply: Value = serde_json::from_str(&body).unwrap();
        // The port only: the host is the reader's, from the inventory.
        assert_eq!(reply, json!({"port": 4210}));
        assert_eq!(
            lane_url_from("192.0.2.9".parse().unwrap(), "blobd.B", &reply),
            Ok("http://192.0.2.9:4210".to_string())
        );

        // A blob this node does not hold, and a malformed request, are
        // refused with a hint.
        let missing = reference::blob_id(&blob::hash_bytes(b"not here"));
        for args in [json!({"blob": missing}), json!({})] {
            let (rc, body, _) =
                citizen.dispatch(&command(RESOLVER_LANE_COMMAND, "maild", args.clone()));
            assert_eq!(rc, 10, "{args}: {body}");
            let reply: Value = serde_json::from_str(&body).unwrap();
            assert!(
                reply["hint"].as_str().is_some_and(|h| !h.is_empty()),
                "{reply}"
            );
        }

        // The addressing side of the same contract: instance targets
        // carry the service name Config::service_name mints.
        assert_eq!(resolver_to("alpha", None), "blobd.alpha");
        assert_eq!(resolver_to("alpha", Some("two")), "blobd-two.alpha");
        assert_eq!(
            resolver_to("alpha", Some("two")),
            format!(
                "{}.alpha",
                crate::core::config::Config::parse("name: two")
                    .unwrap()
                    .service_name()
            )
        );
    }

    // ---- The lane host is the inventory's, never the peer's ----

    #[test]
    fn lane_host_comes_from_the_signed_inventory_only() {
        let peers = json!({"source": "signed-inventory",
            "peers": [{"name": "A", "mesh_addr": "192.0.2.5"}, {"name": "B"}]});
        let roster = Roster::from_peers(&peers);
        assert_eq!(roster.names(), ["A", "B"]);
        let host = roster.host("A").unwrap();
        assert_eq!(host.to_string(), "192.0.2.5");
        assert!(roster.host("B").is_err(), "a member with no mesh_addr");
        assert!(roster.host("Z").is_err());
        // An unsigned roster still lists peers for the fan-out, but
        // names no lane host.
        let unsigned = Roster::from_peers(&json!({"source": "etc-roster-fallback",
            "peers": [{"name": "A", "mesh_addr": "192.0.2.5"}]}));
        assert_eq!(unsigned.names(), ["A"]);
        assert!(unsigned.host("A").is_err());

        // A wrong host is a mismatch whatever the port says: the host is
        // checked first.
        for reply in [
            json!({"host": "192.0.2.6"}),
            json!({"host": "192.0.2.6", "port": 0}),
            json!({"bind": "198.51.100.7:4210", "port": "x"}),
        ] {
            assert!(
                matches!(
                    lane_url_from(host, "blobd.A", &reply),
                    Err(ResolveError::HostMismatch(_))
                ),
                "{reply}"
            );
        }

        // A peer-supplied host is bounded and escaped before it is quoted.
        let hostile = format!("\n\u{1b}[31m{}é", "h".repeat(200));
        let Err(ResolveError::HostMismatch(message)) =
            lane_url_from(host, "blobd.A", &json!({"port": 4210, "host": hostile}))
        else {
            panic!("a hostile host is a mismatch");
        };
        assert!(
            !message.contains('\n') && !message.contains('\u{1b}'),
            "{message}"
        );
        assert!(message.contains("\\n\\u{1b}[31m"), "{message}");
        assert!(message.len() < 300, "{message}");
        assert_eq!(printable("a\nb"), "a\\nb");
        assert_eq!(printable(&"x".repeat(200)).len(), 128 + 3);
        // A multi-byte character across byte 128 is dropped whole.
        let across = format!("{}é{}", "x".repeat(127), "y".repeat(10));
        assert_eq!(printable(&across), format!("{}...", "x".repeat(127)));

        // The port only, or a host that agrees with the inventory.
        for reply in [
            json!({"port": 4210}),
            json!({"port": 4210, "host": "192.0.2.5"}),
            json!({"port": 4210, "bind": "192.0.2.5:4210"}),
        ] {
            assert_eq!(
                lane_url_from(host, "blobd.A", &reply),
                Ok("http://192.0.2.5:4210".to_string()),
                "{reply}"
            );
        }
        for reply in [
            json!({"port": 4210, "host": "192.0.2.6"}),
            json!({"port": 4210, "bind": "198.51.100.7:4210"}),
            json!({"port": 4210, "host": "lane.example.net"}),
        ] {
            assert!(
                matches!(
                    lane_url_from(host, "blobd.A", &reply),
                    Err(ResolveError::HostMismatch(_))
                ),
                "{reply}"
            );
        }
        for reply in [
            json!({}),
            json!({"port": 0}),
            json!({"port": 70000}),
            json!({"port": "4210"}),
        ] {
            assert!(
                matches!(
                    lane_url_from(host, "blobd.A", &reply),
                    Err(ResolveError::Unreachable(_))
                ),
                "{reply}"
            );
        }
        let v6: std::net::IpAddr = "fd00::5".parse().unwrap();
        assert_eq!(
            lane_url_from(v6, "blobd.A", &json!({"port": 4210})),
            Ok("http://[fd00::5]:4210".to_string())
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_lane_host_mismatch_is_its_own_outcome_with_a_hint() {
        // A is a member at 127.0.0.1 and names 127.0.0.2 as its lane host,
        // with a port that is listening on both: the fetcher's own check
        // refuses before any connection.
        let decoy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = decoy.local_addr().unwrap().port();
        let named = std::net::TcpListener::bind(("127.0.0.2", port)).ok();
        decoy.set_nonblocking(true).unwrap();
        if let Some(named) = &named {
            named.set_nonblocking(true).unwrap();
        }
        let (_dir_b, store_b) = bare_store("B");
        let resolver = MapResolver::default().reply(
            "A",
            "127.0.0.1",
            json!({"port": port, "host": "127.0.0.2"}),
        );
        let (citizen, _fetcher, sink) =
            fetch_setup(Arc::clone(&store_b), None, resolver, ListPeers::default()).await;
        let id = reference::blob_id(&blob::hash_bytes(b"held elsewhere"));
        let (rc, body, _) = citizen.dispatch(&command(
            "blob.fetch",
            "maild",
            json!({"blob": id, "from": "A"}),
        ));
        assert_eq!(rc, 0, "{body}");
        let event = sink
            .wait(
                TOPIC_FETCHED,
                |v| v["blob"] == id.as_str(),
                Duration::from_secs(10),
            )
            .await
            .expect("blob.fetched");
        assert_eq!(event["outcome"], "lane_host_mismatch", "{event}");
        assert!(event["hint"].as_str().unwrap().contains("mesh_addr"));
        assert!(
            !store_b
                .stat(&blob::hash_bytes(b"held elsewhere"))
                .unwrap()
                .present
        );
        // No connection to either address.
        assert!(decoy.accept().is_err(), "connected to the inventory host");
        if let Some(named) = named {
            assert!(named.accept().is_err(), "connected to the named host");
        }
    }

    /// Set only in the child process [`the_fetch_ignores_proxy_variables`]
    /// starts: proxy variables are process-wide, so they are set there,
    /// never in this test process.
    const PROXY_CHILD: &str = "BLOBD_TEST_PROXY_CHILD";

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn proxy_child_fetch_ignores_the_proxy() {
        if std::env::var_os(PROXY_CHILD).is_none() {
            return;
        }
        let (dir_a, store_a, addr_a, lane_a) = counted_lane(options_for("A")).await;
        let src = dir_a.path().join("held");
        std::fs::write(&src, pseudo_random(4096, 0x9A0C)).unwrap();
        let held = store_a.put(&src, &PutOptions::new("filesd")).unwrap();
        let id = reference::blob_id(&held.reference.hash);
        let (_dir_b, store_b) = bare_store("B");
        let resolver = MapResolver::default().map("A", format!("http://{addr_a}"));
        let (citizen, _fetcher, sink) =
            fetch_setup(Arc::clone(&store_b), None, resolver, ListPeers::default()).await;
        let (rc, body, _) = citizen.dispatch(&command(
            "blob.fetch",
            "maild",
            json!({"blob": id, "from": "A"}),
        ));
        assert_eq!(rc, 0, "{body}");
        let event = sink
            .wait(
                TOPIC_FETCHED,
                |v| v["blob"] == id.as_str(),
                Duration::from_secs(10),
            )
            .await
            .expect("blob.fetched");
        assert_eq!(event["outcome"], "ok", "{event}");
        assert_eq!(lane_a.gets(), 1);
    }

    #[test]
    fn the_fetch_ignores_proxy_variables() {
        use crate::ports::Start as _;

        // A proxy that only counts: a fetch that honoured HTTP_PROXY would
        // send its GET here, a host the inventory never named.
        let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        proxy.set_nonblocking(true).unwrap();
        let url = format!("http://{}", proxy.local_addr().unwrap());
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "fetch::tests::proxy_child_fetch_ignores_the_proxy",
                "--nocapture",
                "--test-threads",
                "1",
            ])
            .env(PROXY_CHILD, "1")
            .env_remove("NO_PROXY")
            .env_remove("no_proxy");
        for name in ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
            child.env(name, &url);
        }
        let out = child.start_for_output().unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "{text}");
        assert!(text.contains("1 passed"), "{text}");
        assert!(proxy.accept().is_err(), "the fetch connected to the proxy");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_lane_redirect_is_never_followed() {
        // A's lane answers 302 to another listener. Following it would
        // connect to a host the inventory never named.
        let elsewhere = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        elsewhere.set_nonblocking(true).unwrap();
        let target = elsewhere.local_addr().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let _ = read_head(&mut stream).await;
                let head = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://{target}/blob/x\r\n\
                     Content-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(head.as_bytes()).await;
            }
        });
        let (_dir_b, store_b) = bare_store("B");
        let resolver = MapResolver::default().map("A", format!("http://{addr}"));
        let (citizen, _fetcher, sink) =
            fetch_setup(Arc::clone(&store_b), None, resolver, ListPeers::default()).await;
        let id = reference::blob_id(&blob::hash_bytes(b"redirected"));
        let (rc, body, _) = citizen.dispatch(&command(
            "blob.fetch",
            "maild",
            json!({"blob": id, "from": "A"}),
        ));
        assert_eq!(rc, 0, "{body}");
        let event = sink
            .wait(
                TOPIC_FETCHED,
                |v| v["blob"] == id.as_str(),
                Duration::from_secs(10),
            )
            .await
            .expect("blob.fetched");
        assert_eq!(event["outcome"], "lane_redirect", "{event}");
        assert!(event["hint"].as_str().unwrap().contains("redirect"));
        assert!(elsewhere.accept().is_err(), "the redirect was followed");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn one_roster_read_serves_the_first_try_and_the_fan_out() {
        let (dir_c, store_c, addr_c, _lane_c) = counted_lane(options_for("C")).await;
        let (_dir_d, store_d) = bare_store("D");
        let src = dir_c.path().join("held");
        std::fs::write(&src, pseudo_random(4096, 0x0A11)).unwrap();
        let held = store_c.put(&src, &PutOptions::new("filesd")).unwrap();
        let id = reference::blob_id(&held.reference.hash);
        let (_dir_b, store_b) = bare_store("B");
        let resolver = MapResolver::default()
            .unreachable("A")
            .map("C", format!("http://{addr_c}"));
        let peers = ListPeers::default()
            .with_peer("D", store_d)
            .with_peer("C", Arc::clone(&store_c))
            .host("A", std::net::Ipv4Addr::LOCALHOST.into());
        let rosters = Arc::clone(&peers.rosters);
        let (citizen, _fetcher, sink) =
            fetch_setup(Arc::clone(&store_b), None, resolver, peers).await;
        let (rc, body, _) = citizen.dispatch(&command(
            "blob.fetch",
            "maild",
            json!({"blob": id, "from": "A"}),
        ));
        assert_eq!(rc, 0, "{body}");
        let event = sink
            .wait(
                TOPIC_FETCHED,
                |v| v["blob"] == id.as_str(),
                Duration::from_secs(10),
            )
            .await
            .expect("blob.fetched");
        assert_eq!(event["outcome"], "ok", "{event}");
        assert_eq!(
            rosters.load(Ordering::SeqCst),
            1,
            "noded.peers reads per attempt"
        );
    }

    // ---- The production wiring: ONE slot for Inner and every part ----

    #[tokio::test]
    async fn production_sink_buffers_into_the_slot_set_client_writes() {
        // Found live (2026-09-26): production handed the resolver, peer
        // source and sink one ClientSlot while `Inner` kept another, and
        // `set_client` wrote only Inner's — so every completion event
        // published into a slot that was forever None (buffered, F7) and
        // every resolution answered "not connected to the broker": each
        // fetch classified origin_unreachable with no error line
        // anywhere. The contract this pins: what the production sink
        // buffers before any client exists must land in the very slot
        // `set_client` writes.
        let (_dir, store) = bare_store("P");
        let fetcher =
            Fetcher::production(store, &crate::core::config::Config::default(), None, "p");
        fetcher
            .0
            .sink
            .publish(crate::citizen::domain_event(
                TOPIC_FETCHED,
                json!({"blob": "b3:wiring", "outcome": "ok"}),
            ))
            .await;
        assert_eq!(
            fetcher.0.client.pending_len(),
            1,
            "the production sink must buffer into the slot set_client writes"
        );
    }

    // ---- The main lane: A holds ≥ 32 MiB, B fetches ----

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn fetch_pulls_32mib_from_a_lane_to_b_and_pins() {
        // Node A: a real lane holding a ≥ 32 MiB blob (above
        // MAX_MESSAGE_BYTES 16 MiB, so it can never ride a Bus frame).
        let (dir_a, store_a, addr_a, _lane_a) = counted_lane(options_for("A")).await;
        let bytes = pseudo_random(32 * 1024 * 1024 + 123, 0x5EED);
        let src = dir_a.path().join("shot.png");
        std::fs::write(&src, &bytes).unwrap();
        let outcome = store_a.put(&src, &PutOptions::new("filesd")).unwrap();
        let hash = outcome.reference.hash;
        assert_eq!(hash, blob::hash_bytes(&bytes));
        let id = reference::blob_id(&hash);

        // Node B: a store plus a citizen whose resolver maps A's node
        // name to its loopback lane.
        let (_dir_b, store_b) = bare_store("B");
        let resolver = MapResolver::default().map("A", format!("http://{addr_a}"));
        let (citizen, fetcher, sink) =
            fetch_setup(Arc::clone(&store_b), None, resolver, ListPeers::default()).await;

        // The immediate reply: accepted, not present, not joined.
        let (rc, body, _) = citizen.dispatch(&command(
            "blob.fetch",
            "maild",
            json!({"blob": outcome.reference.to_json()}),
        ));
        assert_eq!(rc, 0, "{body}");
        let reply: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(reply["accepted"], true);
        assert_eq!(reply["blob"], id.as_str());
        assert_eq!(reply["origin"], "A");
        assert_eq!(reply["in_flight"], false);
        assert_eq!(reply["present"], false);

        // Completion: blob.fetched ok from A.
        let event = sink
            .wait(
                TOPIC_FETCHED,
                |v| v["blob"] == id.as_str(),
                Duration::from_secs(60),
            )
            .await
            .expect("blob.fetched ok");
        assert_eq!(event["outcome"], "ok");
        assert_eq!(event["origin_used"], "A");
        assert_eq!(event["size"], bytes.len() as u64);

        // The stat transition, byte equality, the pin, the attrs.
        let stat = store_b.stat(&hash).unwrap();
        assert!(stat.present);
        assert_eq!(stat.pins, vec!["maild".to_string()]);
        assert_eq!(stat.mime.as_deref(), Some("image/png"));
        assert_eq!(stat.origin.as_deref(), Some("A"));
        assert_eq!(blob::get(&store_b.blobs_root(), &hash).unwrap(), bytes);
        assert_eq!(
            blob::hash_bytes(&blob::get(&store_b.blobs_root(), &hash).unwrap()),
            hash
        );

        // Quota accounted for the fetching owner; gauges settled.
        let quota = store_b.quota_report(None).unwrap();
        assert_eq!(quota.owners["maild"].used, bytes.len() as u64);
        assert_eq!(quota.total.used, bytes.len() as u64);
        let gauges = fetcher.gauges();
        assert_eq!(
            (
                gauges.in_flight,
                gauges.queued,
                gauges.completed,
                gauges.failed
            ),
            (0, 0, 1, 0)
        );
        assert!(tmp_is_empty(&store_b));

        // The blob.pinned event rode along (what §4.3's replicate
        // policy would trigger on), retain:false by construction.
        let pinned = sink.bodies(crate::citizen::TOPIC_PINNED);
        assert_eq!(pinned.len(), 1);
        assert_eq!(pinned[0]["owner"], "maild");
    }

    // ---- Single-flight: a second fetch joins, one GET ----

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn second_fetch_of_an_in_flight_hash_joins_it() {
        // A scripted origin that serves one byte, then holds until
        // released — a download slow enough to join deterministically.
        let bytes = pseudo_random(64 * 1024, 0x51E6);
        let hash = blob::hash_bytes(&bytes);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicU64::new(0));
        let got_get = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        {
            let hits = Arc::clone(&hits);
            let got_get = Arc::clone(&got_get);
            let release = Arc::clone(&release);
            tokio::spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    let head = read_head(&mut stream).await;
                    if !head.starts_with("GET") {
                        continue;
                    }
                    hits.fetch_add(1, Ordering::Relaxed);
                    got_get.notify_one();
                    let body = bytes.clone();
                    let release = Arc::clone(&release);
                    tokio::spawn(async move {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\
                             Content-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        stream.write_all(head.as_bytes()).await.unwrap();
                        stream.write_all(&body[..1]).await.unwrap();
                        release.notified().await;
                        stream.write_all(&body[1..]).await.unwrap();
                    });
                }
            });
        }

        let (_dir_b, store_b) = bare_store("B");
        let id = reference::blob_id(&hash);
        let resolver = MapResolver::default().map("A", format!("http://{addr}"));
        let (citizen, fetcher, sink) =
            fetch_setup(Arc::clone(&store_b), None, resolver, ListPeers::default()).await;

        // First fetch starts the download (in_flight: false)…
        let (rc, body, _) = citizen.dispatch(&command(
            "blob.fetch",
            "maild",
            json!({"blob": id, "from": "A"}),
        ));
        assert_eq!(rc, 0, "{body}");
        let reply: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(reply["in_flight"], false);
        assert_eq!(reply["present"], false);

        // …the origin is mid-body when the second fetch joins.
        got_get.notified().await;
        let (rc, body, _) = citizen.dispatch(&command(
            "blob.fetch",
            "filesd",
            json!({"blob": id, "from": "A"}),
        ));
        assert_eq!(rc, 0, "{body}");
        let reply: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(reply["in_flight"], true);
        assert_eq!(reply["present"], false);

        release.notify_one();
        let event = sink
            .wait(
                TOPIC_FETCHED,
                |v| v["blob"] == id.as_str(),
                Duration::from_secs(30),
            )
            .await
            .expect("blob.fetched ok");
        assert_eq!(event["outcome"], "ok");

        // Exactly one GET hit the origin; both joiners pinned.
        assert_eq!(hits.load(Ordering::Relaxed), 1);
        let stat = store_b.stat(&hash).unwrap();
        assert!(stat.present);
        assert!(stat.pins.contains(&"maild".to_string()));
        assert!(stat.pins.contains(&"filesd".to_string()));
        assert_eq!(fetcher.gauges().completed, 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_over_cap_joiner_is_refused_alone_the_submitter_pins() {
        // R1: the submitter fits its cap, a joiner does not. The joiner
        // is named in `refused`; the submitter's pin lands and the
        // outcome stays ok — one over-cap owner never rolls back the
        // others' pins.
        let bytes = pseudo_random(4096, 0x0C4B);
        let hash = blob::hash_bytes(&bytes);
        let (release_tx, release_rx) = tokio::sync::watch::channel(false);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let _ = read_head(&mut stream).await;
                let (body, mut released) = (bytes.clone(), release_rx.clone());
                tokio::spawn(async move {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(&body[..1]).await;
                    while !*released.borrow_and_update() {
                        if released.changed().await.is_err() {
                            return;
                        }
                    }
                    let _ = stream.write_all(&body[1..]).await;
                });
            }
        });

        let dir_b = TempDir::new().unwrap();
        let options = StoreOptions {
            owner_limits: BTreeMap::from([("tiny".to_string(), 1024)]),
            ..options_for("B")
        };
        let store_b = Arc::new(Store::open(dir_b.path(), options).unwrap());
        let resolver = MapResolver::default().map("A", format!("http://{addr}"));
        let (citizen, _fetcher, sink) =
            fetch_setup(Arc::clone(&store_b), None, resolver, ListPeers::default()).await;
        let id = reference::blob_id(&hash);
        for owner in ["maild", "tiny"] {
            let (rc, body, _) = citizen.dispatch(&command(
                "blob.fetch",
                owner,
                json!({"blob": id, "from": "A"}),
            ));
            assert_eq!(rc, 0, "{body}");
        }
        release_tx.send(true).unwrap();
        let event = sink
            .wait(
                TOPIC_FETCHED,
                |v| v["blob"] == id.as_str(),
                Duration::from_secs(30),
            )
            .await
            .expect("blob.fetched");
        assert_eq!(event["outcome"], "ok", "{event}");
        assert_eq!(event["refused"], json!(["tiny"]), "{event}");
        assert_eq!(store_b.stat(&hash).unwrap().pins, vec!["maild".to_string()]);
        let pinned = sink.bodies(crate::citizen::TOPIC_PINNED);
        assert_eq!(pinned, vec![json!({"blob": id, "owner": "maild"})]);
    }

    // ---- Origin unreachable → fan-out finds it on C ----

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn unreachable_origin_falls_back_to_a_peer() {
        // C (a real lane) holds the blob; D is a peer that does not.
        let (dir_c, store_c, addr_c, lane_c) = counted_lane(options_for("C")).await;
        let (_dir_d, store_d) = bare_store("D");
        let bytes = pseudo_random(256 * 1024, 0xF11A);
        let src = dir_c.path().join("data.bin");
        std::fs::write(&src, &bytes).unwrap();
        let outcome = store_c.put(&src, &PutOptions::new("filesd")).unwrap();
        let hash = outcome.reference.hash;
        let id = reference::blob_id(&hash);

        let (_dir_b, store_b) = bare_store("B");
        let resolver = MapResolver::default()
            .unreachable("A")
            .map("C", format!("http://{addr_c}"));
        let peers = ListPeers::default()
            .with_peer("C", Arc::clone(&store_c))
            .with_peer("D", Arc::clone(&store_d));
        let (citizen, _fetcher, sink) =
            fetch_setup(Arc::clone(&store_b), None, resolver, peers).await;

        // The reference says A; A is down; C answers the fan-out.
        let (rc, body, _) = citizen.dispatch(&command(
            "blob.fetch",
            "maild",
            json!({"blob": outcome.reference.to_json()}),
        ));
        assert_eq!(rc, 0, "{body}");
        let event = sink
            .wait(
                TOPIC_FETCHED,
                |v| v["blob"] == id.as_str(),
                Duration::from_secs(30),
            )
            .await
            .expect("blob.fetched ok");
        assert_eq!(event["outcome"], "ok");
        assert_eq!(event["origin_used"], "C");

        assert_eq!(lane_c.gets(), 1);
        let stat = store_b.stat(&hash).unwrap();
        assert!(stat.present);
        assert_eq!(stat.origin.as_deref(), Some("C"));
        assert_eq!(blob::get(&store_b.blobs_root(), &hash).unwrap(), bytes);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn nobody_holds_it_not_found_anywhere() {
        let (_dir_c, store_c) = bare_store("C");
        let (_dir_d, store_d) = bare_store("D");
        let (_dir_b, store_b) = bare_store("B");
        let resolver = MapResolver::default().unreachable("A");
        let peers = ListPeers::default()
            .with_peer("C", store_c)
            .with_peer("D", store_d);
        let (citizen, fetcher, sink) =
            fetch_setup(Arc::clone(&store_b), None, resolver, peers).await;

        let bytes = pseudo_random(4096, 0x0FF);
        let hash = blob::hash_bytes(&bytes);
        let id = reference::blob_id(&hash);
        let (rc, body, _) = citizen.dispatch(&command(
            "blob.fetch",
            "maild",
            json!({"blob": id, "from": "A"}),
        ));
        assert_eq!(rc, 0, "{body}");

        let event = sink
            .wait(
                TOPIC_FETCHED,
                |v| v["blob"] == id.as_str(),
                Duration::from_secs(30),
            )
            .await
            .expect("blob.fetched");
        assert_eq!(event["outcome"], "not_found_anywhere");
        assert_eq!(event["origin_used"], Value::Null);
        assert!(event["error"].as_str().is_some());

        // The CAS is untouched and the counters landed on `failed`.
        assert!(!blob::exists(&store_b.blobs_root(), &hash).unwrap());
        assert!(tmp_is_empty(&store_b));
        let gauges = fetcher.gauges();
        assert_eq!(
            (
                gauges.in_flight,
                gauges.queued,
                gauges.completed,
                gauges.failed
            ),
            (0, 0, 0, 1)
        );

        // Another node asking for a private file held here gets the same.
        let kept = blob::hash_bytes(b"kept private");
        blob::put(&store_b.blobs_root(), b"kept private").unwrap();
        store_b.pin(&kept, "file:person").unwrap();
        let away = CallerId::Remote {
            node: "Z".into(),
            account: Some("operator".into()),
        };
        let ask = json!({"blob": reference::blob_id(&kept), "from": "A"});
        let (rc, reply, _) = citizen.dispatch_from(&command("blob.fetch", "x", ask), &away);
        let reply: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(
            (rc, &reply["accepted"], &reply["present"]),
            (0, &json!(true), &json!(false))
        );
        let hidden = sink
            .wait(
                TOPIC_FETCHED,
                |v| v["blob"] == reference::blob_id(&kept).as_str(),
                Duration::from_secs(30),
            )
            .await
            .expect("blob.fetched");
        for field in ["outcome", "origin_used", "error", "hint"] {
            assert_eq!(hidden[field], event[field], "{field}");
        }
        assert_eq!(store_b.stat(&kept).unwrap().pins, ["file:person"]);
    }

    #[tokio::test]
    async fn a_file_that_turned_private_while_queued_stays_unseen() {
        let (_dir, store) = bare_store("B");
        let (_citizen, fetcher, sink) = fetch_setup(
            Arc::clone(&store),
            None,
            MapResolver::default(),
            ListPeers::default(),
        )
        .await;
        let private = |bytes: &[u8]| {
            blob::put(&store.blobs_root(), bytes).unwrap();
            let hash = blob::hash_bytes(bytes);
            store.pin(&hash, "file:person").unwrap();
            hash
        };
        // One thread: neither fetch starts before the next await.
        let alone = private(b"asked for here");
        fetcher.submit(alone, None, "maild".into(), false);
        let shared = private(b"asked for here and away");
        fetcher.submit(shared, None, "maild".into(), false);
        fetcher.submit(shared, None, "operator@Z".into(), true);

        // With another node in it, the fetch goes as if the file were absent.
        let id = reference::blob_id(&shared);
        let event = sink
            .wait(
                TOPIC_FETCHED,
                |v| v["blob"] == id.as_str(),
                Duration::from_secs(30),
            )
            .await
            .expect("blob.fetched");
        assert_eq!(event["outcome"], "origin_unreachable");
        assert_eq!(store.stat(&shared).unwrap().pins, ["file:person"]);

        // The local caller has its pin, and no event names the file.
        let id = reference::blob_id(&alone);
        let seen = sink
            .wait(
                TOPIC_FETCHED,
                |v| v["blob"] == id.as_str(),
                Duration::from_millis(300),
            )
            .await;
        assert!(seen.is_none(), "{seen:?}");
        assert_eq!(store.stat(&alone).unwrap().pins, ["file:person", "maild"]);
    }

    // ---- Wrong bytes: verify_failed, terminal, no peer retry ----

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn wrong_bytes_verify_failed_is_terminal_and_never_retried() {
        // A hostile origin serves bytes that do not hash to the
        // requested id; peer C holds the real bytes and must never be
        // asked (verify is terminal, never retried).
        let real = pseudo_random(128 * 1024, 0x0BAD);
        let hash = blob::hash_bytes(&real);
        let id = reference::blob_id(&hash);
        let hostile = pseudo_random(128 * 1024, 0xD1CE);
        let hostile_hash = blob::hash_bytes(&hostile);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hostile_addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let _ = read_head(&mut stream).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n",
                    hostile.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(&hostile).await;
            }
        });

        let (dir_c, store_c, addr_c, lane_c) = counted_lane(options_for("C")).await;
        let src = dir_c.path().join("real.bin");
        std::fs::write(&src, &real).unwrap();
        store_c.put(&src, &PutOptions::new("filesd")).unwrap();

        let (_dir_b, store_b) = bare_store("B");
        let resolver = MapResolver::default()
            .map("A", format!("http://{hostile_addr}"))
            .map("C", format!("http://{addr_c}"));
        let peers = ListPeers::default().with_peer("C", Arc::clone(&store_c));
        let (citizen, _fetcher, sink) =
            fetch_setup(Arc::clone(&store_b), None, resolver, peers).await;

        let (rc, body, _) = citizen.dispatch(&command(
            "blob.fetch",
            "maild",
            json!({"blob": id, "from": "A"}),
        ));
        assert_eq!(rc, 0, "{body}");
        let event = sink
            .wait(
                TOPIC_FETCHED,
                |v| v["blob"] == id.as_str(),
                Duration::from_secs(30),
            )
            .await
            .expect("blob.fetched");
        assert_eq!(event["outcome"], "verify_failed");
        assert!(event["error"].as_str().unwrap().contains("hash mismatch"));

        // Terminal: the peer that holds the real bytes was never
        // asked, and neither hash has a CAS entry (put_reader_expect
        // rejected the body before any commit; staging is empty).
        assert_eq!(lane_c.gets(), 0, "verify_failed must not retry a peer");
        assert!(!blob::exists(&store_b.blobs_root(), &hash).unwrap());
        assert!(!blob::exists(&store_b.blobs_root(), &hostile_hash).unwrap());
        assert!(tmp_is_empty(&store_b));
        assert_eq!(store_b.quota_report(None).unwrap().total.used, 0);
    }

    // ---- F2: a failed pin publishes io, never a pinless ok ----

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_failed_record_fetch_publishes_io_never_a_pinless_ok() {
        // The download lands and then record_fetch fails every time:
        // the completion must be outcome io — the old code swallowed
        // the failure (.unwrap_or_default()) and published `ok` for a
        // blob no pin protected, so the first blob.gc swept it.
        let (dir_a, store_a, addr_a, _lane_a) = counted_lane(options_for("A")).await;
        let bytes = pseudo_random(64 * 1024, 0x71A1);
        let src = dir_a.path().join("pinfail.bin");
        std::fs::write(&src, &bytes).unwrap();
        let outcome = store_a.put(&src, &PutOptions::new("filesd")).unwrap();
        let hash = outcome.reference.hash;
        let id = reference::blob_id(&hash);

        let (_dir_b, store_b) = bare_store("B");
        store_b.fail_record_fetch.store(true, Ordering::Relaxed);
        let resolver = MapResolver::default().map("A", format!("http://{addr_a}"));
        let (citizen, fetcher, sink) =
            fetch_setup(Arc::clone(&store_b), None, resolver, ListPeers::default()).await;

        let (rc, body, _) = citizen.dispatch(&command(
            "blob.fetch",
            "maild",
            json!({"blob": id, "from": "A"}),
        ));
        assert_eq!(rc, 0, "{body}");
        let event = sink
            .wait(
                TOPIC_FETCHED,
                |v| v["blob"] == id.as_str(),
                Duration::from_secs(30),
            )
            .await
            .expect("blob.fetched fired");
        assert_eq!(event["outcome"], "io");
        assert!(event["error"].as_str().unwrap().contains("pin"));
        assert_eq!(event["origin_used"], Value::Null);

        // Never an ok, never a pinned event; the bytes sit unpinned
        // (GC's grace covers them) and the counter landed on failed.
        assert!(
            sink.bodies(TOPIC_FETCHED)
                .iter()
                .all(|v| v["outcome"] != "ok")
        );
        assert!(sink.bodies(crate::citizen::TOPIC_PINNED).is_empty());
        assert!(blob::exists(&store_b.blobs_root(), &hash).unwrap());
        assert!(store_b.stat(&hash).unwrap().pins.is_empty());
        let gauges = fetcher.gauges();
        assert_eq!(
            (
                gauges.in_flight,
                gauges.queued,
                gauges.completed,
                gauges.failed
            ),
            (0, 0, 0, 1)
        );

        // Recovery: with the injection off, a re-fetch finds the bytes
        // present and pins them — the reply is the completion.
        store_b.fail_record_fetch.store(false, Ordering::Relaxed);
        let (rc, body, _) = citizen.dispatch(&command("blob.fetch", "maild", json!({"blob": id})));
        assert_eq!(rc, 0, "{body}");
        let reply: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(reply["present"], true);
        assert_eq!(store_b.stat(&hash).unwrap().pins, vec!["maild".to_string()]);
    }

    // ---- F7: events published while disconnected wait for reconnect ----

    #[test]
    fn pending_events_hold_order_and_bound() {
        let pending = PendingEvents::default();
        for i in 0..300 {
            pending.push(domain_event(TOPIC_FETCHED, json!({"i": i})));
        }
        assert_eq!(pending.len(), PendingEvents::CAP, "the backlog is bounded");
        let drained = pending.drain();
        // The oldest 44 dropped; replay order is still publication order.
        assert_eq!(
            drained
                .first()
                .and_then(|e| { serde_json::from_str::<Value>(&e.message.body).ok() }),
            Some(json!({"i": 44}))
        );
        assert_eq!(
            drained
                .last()
                .and_then(|e| { serde_json::from_str::<Value>(&e.message.body).ok() }),
            Some(json!({"i": 299}))
        );
        assert!(pending.drain().is_empty(), "drain empties the backlog");
    }

    #[tokio::test]
    async fn bus_sink_buffers_while_disconnected() {
        // With no connection the event is held for the next
        // set(Some), not dropped; the drain the reconnect performs
        // (ClientSlot::set's replay) picks it up. Publishing it needs
        // a live broker, which a unit test never touches — the live
        // delivery is the hub gate's arms 1/2/3/9.
        let slot = ClientSlot::default();
        let sink = BusSink::new(slot.clone());
        sink.publish(domain_event(TOPIC_FETCHED, json!({"i": 1})))
            .await;
        sink.publish(domain_event(TOPIC_FETCHED, json!({"i": 2})))
            .await;
        assert_eq!(slot.pending_len(), 2);
        let backlog = slot.drain_pending_for_test();
        assert_eq!(backlog.len(), 2);
        assert_eq!(backlog[0].topic, TOPIC_FETCHED);
        assert_eq!(
            serde_json::from_str::<Value>(&backlog[0].message.body).unwrap(),
            json!({"i": 1})
        );
    }

    // ---- Quota: refused from Content-Length before the first byte ----

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn quota_refused_from_content_length_before_any_byte() {
        // The origin declares 1 MiB and never sends a body: a
        // mid-stream implementation would hang on the 30 s idle
        // timeout instead, so a prompt `quota` proves the pre-check.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let _ = read_head(&mut stream).await;
                let head = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\
                            Content-Length: 1048576\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(head.as_bytes()).await;
                // No body, ever.
            }
        });

        let capped = StoreOptions {
            owner_limits: BTreeMap::from([("maild".to_string(), 4 * 1024)]),
            ..options_for("B")
        };
        let dir = TempDir::new().unwrap();
        let store_b = Arc::new(Store::open(dir.path(), capped).unwrap());

        let bytes = pseudo_random(1024, 0x900D);
        let hash = blob::hash_bytes(&bytes);
        let id = reference::blob_id(&hash);
        let resolver = MapResolver::default().map("A", format!("http://{addr}"));
        let (citizen, fetcher, sink) =
            fetch_setup(Arc::clone(&store_b), None, resolver, ListPeers::default()).await;

        let (rc, body, _) = citizen.dispatch(&command(
            "blob.fetch",
            "maild",
            json!({"blob": id, "from": "A"}),
        ));
        assert_eq!(rc, 0, "{body}");
        let event = sink
            .wait(
                TOPIC_FETCHED,
                |v| v["blob"] == id.as_str(),
                // Well under the 30 s idle bound: the refusal must be
                // prompt because no byte is ever read.
                Duration::from_secs(10),
            )
            .await
            .expect("blob.fetched quota");
        assert_eq!(event["outcome"], "quota");
        assert!(event["error"].as_str().unwrap().contains("quota"));

        assert!(!blob::exists(&store_b.blobs_root(), &hash).unwrap());
        assert!(tmp_is_empty(&store_b));
        assert_eq!(store_b.quota_report(None).unwrap().owners["maild"].used, 0);
        assert_eq!(fetcher.gauges().failed, 1);
    }

    // ---- The queue bound: busy, never an unbounded queue ----

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn beyond_the_queue_bound_the_command_answers_busy() {
        // Two slots held by gated downloads, a queue of one, and a
        // fourth fetch refused busy. The release is a watch latch so a
        // download that starts after the release still completes.
        let (release_tx, release_rx) = tokio::sync::watch::channel(false);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        {
            let release_rx = release_rx.clone();
            tokio::spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    let _ = read_head(&mut stream).await;
                    let mut released = release_rx.clone();
                    tokio::spawn(async move {
                        let head = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\
                                    Content-Length: 10\r\nConnection: close\r\n\r\n";
                        let _ = stream.write_all(head.as_bytes()).await;
                        let _ = stream.write_all(b"x").await;
                        while !*released.borrow_and_update() {
                            if released.changed().await.is_err() {
                                return;
                            }
                        }
                        let _ = stream.write_all(b"123456789").await;
                    });
                }
            });
        }

        let (_dir_b, store_b) = bare_store("B");
        let resolver = MapResolver::default().map("A", format!("http://{addr}"));
        let sink = TestSink::default();
        let config = FetchConfig {
            max_concurrent: 2,
            queue_max: 1,
            ..FetchConfig::default()
        };
        let peers = ListPeers::default().covering(&resolver);
        let fetcher = Fetcher::new(
            Arc::clone(&store_b),
            config,
            None,
            "default".into(),
            ClientSlot::default(),
            Arc::new(resolver),
            Arc::new(peers),
            Arc::new(sink.clone()),
        );
        let citizen = Citizen::new(
            Arc::clone(&store_b),
            "blobd".into(),
            "default".into(),
            None,
            Arc::new(fetcher.clone()),
        );
        fetcher.spawn_dispatcher().await;

        let id_of = |seed: u64| reference::blob_id(&blob::hash_bytes(&pseudo_random(64, seed)));
        let mut ids = Vec::new();
        for seed in [0x11, 0x22, 0x33, 0x44] {
            let id = id_of(seed);
            ids.push(id.clone());
            let (rc, body, _) = citizen.dispatch(&command(
                "blob.fetch",
                "maild",
                json!({"blob": id, "from": "A"}),
            ));
            match seed {
                0x11 | 0x22 => {
                    assert_eq!(rc, 0, "{body}");
                    assert_eq!(
                        serde_json::from_str::<Value>(&body).unwrap()["in_flight"],
                        false
                    );
                }
                0x33 => {
                    // Queued behind the two running downloads: a new
                    // fetch (not a join), waiting for a slot.
                    assert_eq!(rc, 0, "{body}");
                    let reply: Value = serde_json::from_str(&body).unwrap();
                    assert_eq!(reply["in_flight"], false, "{body}");
                    assert_eq!(reply["queued"], true, "{body}");
                }
                _ => {
                    // The queue (depth 1) is full: busy, rc 10.
                    assert_eq!(rc, 10, "{body}");
                    assert!(body.contains("busy"), "{body}");
                }
            }
        }

        // Release: all three admitted fetches complete (the queued
        // hash lands too, and no bytes hash to their claimed ids —
        // verify_failed, which is exactly the terminal path).
        release_tx.send(true).unwrap();
        for id in &ids[..3] {
            let event = sink
                .wait(
                    TOPIC_FETCHED,
                    |v| v["blob"] == id.as_str(),
                    Duration::from_secs(30),
                )
                .await
                .expect("blob.fetched for an admitted hash");
            assert_eq!(event["outcome"], "verify_failed");
        }
        let gauges = fetcher.gauges();
        assert_eq!(
            (
                gauges.in_flight,
                gauges.queued,
                gauges.completed,
                gauges.failed
            ),
            (0, 0, 0, 3)
        );
    }

    /// Blocks every publish until `gate` opens, counting the callers
    /// parked in it — each `complete()` parks on its first event.
    struct GatedSink {
        inner: TestSink,
        gate: tokio::sync::watch::Receiver<bool>,
        parked: Arc<AtomicU64>,
    }

    impl EventSink for GatedSink {
        fn publish<'a>(&'a self, event: BusEvent) -> BoxFuture<'a, ()> {
            Box::pin(async move {
                self.parked.fetch_add(1, Ordering::SeqCst);
                let mut gate = self.gate.clone();
                while !*gate.borrow_and_update() {
                    if gate.changed().await.is_err() {
                        break;
                    }
                }
                self.parked.fetch_sub(1, Ordering::SeqCst);
                self.inner.publish(event).await;
            })
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_slot_is_taken_at_submit_and_freed_before_completion() {
        // m5, fetch_max_concurrent 1: the second new fetch replies
        // queued (not a false "started"), the gauge never exceeds the
        // bound, and a finished download frees its slot before
        // complete() publishes — with every publish parked, the queued
        // fetch still gets the slot and runs its download.
        let (release_tx, release_rx) = tokio::sync::watch::channel(false);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let _ = read_head(&mut stream).await;
                let mut released = release_rx.clone();
                tokio::spawn(async move {
                    let head = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\
                                Content-Length: 4\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(b"1").await;
                    while !*released.borrow_and_update() {
                        if released.changed().await.is_err() {
                            return;
                        }
                    }
                    let _ = stream.write_all(b"234").await;
                });
            }
        });

        let (_dir_b, store_b) = bare_store("B");
        let (gate_tx, gate_rx) = tokio::sync::watch::channel(false);
        let sink = TestSink::default();
        let parked = Arc::new(AtomicU64::new(0));
        let fetcher = Fetcher::new(
            Arc::clone(&store_b),
            FetchConfig {
                max_concurrent: 1,
                queue_max: 4,
                ..FetchConfig::default()
            },
            None,
            "default".into(),
            ClientSlot::default(),
            Arc::new(MapResolver::default().map("A", format!("http://{addr}"))),
            Arc::new(ListPeers::default().host("A", addr.ip())),
            Arc::new(GatedSink {
                inner: sink.clone(),
                gate: gate_rx,
                parked: Arc::clone(&parked),
            }),
        );
        let citizen = Citizen::new(
            Arc::clone(&store_b),
            "blobd".into(),
            "default".into(),
            None,
            Arc::new(fetcher.clone()),
        );
        fetcher.spawn_dispatcher().await;

        let peak = Arc::new(AtomicU64::new(0));
        let (sampled_tx, sampled_rx) = tokio::sync::oneshot::channel();
        let sampler = {
            let (fetcher, peak) = (fetcher.clone(), Arc::clone(&peak));
            tokio::spawn(async move {
                let mut sampled_tx = Some(sampled_tx);
                loop {
                    let gauges = fetcher.gauges();
                    peak.fetch_max(gauges.in_flight, Ordering::SeqCst);
                    if gauges.in_flight == 1
                        && gauges.queued == 1
                        && let Some(sampled_tx) = sampled_tx.take()
                    {
                        // The admitted slot held behind `release_rx`: tell the
                        // main task the sampler has seen it, so the release
                        // below cannot finish both downloads first.
                        let _ = sampled_tx.send(());
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
        };

        let ids: Vec<String> = [0x51, 0x52]
            .iter()
            .map(|seed| reference::blob_id(&blob::hash_bytes(&pseudo_random(64, *seed))))
            .collect();
        let fetch = |id: &str| {
            let (rc, body, _) = citizen.dispatch(&command(
                "blob.fetch",
                "maild",
                json!({"blob": id, "from": "A"}),
            ));
            assert_eq!(rc, 0, "{body}");
            serde_json::from_str::<Value>(&body).unwrap()
        };
        let first = fetch(&ids[0]);
        assert_eq!(
            (&first["in_flight"], &first["queued"]),
            (&json!(false), &json!(false))
        );
        let second = fetch(&ids[1]);
        assert_eq!(
            (&second["in_flight"], &second["queued"]),
            (&json!(false), &json!(true))
        );
        // A joiner of the queued fetch: in_flight (joined) and queued.
        let joiner = fetch(&ids[1]);
        assert_eq!(
            (&joiner["in_flight"], &joiner["queued"]),
            (&json!(true), &json!(true))
        );
        let gauges = fetcher.gauges();
        assert_eq!((gauges.in_flight, gauges.queued), (1, 1));

        // The held phase lasts only until the release below: prove the
        // sampler observed it first, or a fast release lets both downloads
        // finish before the sampler's first sample and peak reads 0.
        tokio::time::timeout(Duration::from_secs(10), sampled_rx)
            .await
            .expect("the sampler never observed the admitted held slot")
            .expect("the sampler died before observing the held slot");

        // Release the bytes with every publish parked: both downloads
        // must finish and park in complete(). The second can only run
        // if the first freed its slot before completing.
        release_tx.send(true).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while parked.load(Ordering::SeqCst) < 2 {
            assert!(
                std::time::Instant::now() < deadline,
                "the queued fetch never got the slot the finished one held"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        gate_tx.send(true).unwrap();
        for id in &ids {
            sink.wait(
                TOPIC_FETCHED,
                |v| v["blob"] == id.as_str(),
                Duration::from_secs(10),
            )
            .await
            .expect("blob.fetched for an admitted hash");
        }
        sampler.abort();
        assert_eq!(
            peak.load(Ordering::SeqCst),
            1,
            "in_flight exceeded fetch_max_concurrent"
        );
        let gauges = fetcher.gauges();
        assert_eq!((gauges.in_flight, gauges.queued), (0, 0));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_peer_that_never_answers_frees_the_slot_origin_unreachable() {
        // m6: the origin accepts the connection, reads the request and
        // never sends a response head. Only connect_timeout used to be
        // set, so this held a slot until the kernel gave up; now the
        // head bound (2 s under test) ends it and, with no peer to fall
        // back on, the outcome is origin_unreachable.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((mut stream, _)) = listener.accept().await {
                let _ = read_head(&mut stream).await;
                held.push(stream);
            }
        });

        let (_dir_b, store_b) = bare_store("B");
        let resolver = MapResolver::default().map("A", format!("http://{addr}"));
        let (citizen, fetcher, sink) =
            fetch_setup(Arc::clone(&store_b), None, resolver, ListPeers::default()).await;
        let id = reference::blob_id(&blob::hash_bytes(&pseudo_random(64, 0x61)));
        let (rc, body, _) = citizen.dispatch(&command(
            "blob.fetch",
            "maild",
            json!({"blob": id, "from": "A"}),
        ));
        assert_eq!(rc, 0, "{body}");
        let event = sink
            .wait(
                TOPIC_FETCHED,
                |v| v["blob"] == id.as_str(),
                HEAD_TIMEOUT + Duration::from_secs(8),
            )
            .await
            .expect("a hung origin must end within the head timeout");
        assert_eq!(event["outcome"], "origin_unreachable", "{event}");
        let gauges = fetcher.gauges();
        assert_eq!((gauges.in_flight, gauges.failed), (0, 1));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_drip_feed_origin_passes_the_total_deadline() {
        // m6 residual, the lane's F8 test mirrored: one byte every
        // 200 ms never trips the 30 s idle timeout, so only the total
        // deadline (1 s here) ends it — origin_unreachable naming the
        // deadline, slot freed, staging cleaned, reservation released.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let _ = read_head(&mut stream).await;
                tokio::spawn(async move {
                    let head = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\
                                Content-Length: 64\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(head.as_bytes()).await;
                    for _ in 0..64 {
                        if stream.write_all(b"x").await.is_err() {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                });
            }
        });

        let (_dir_b, store_b) = bare_store("B");
        let sink = TestSink::default();
        let fetcher = Fetcher::new(
            Arc::clone(&store_b),
            FetchConfig {
                deadline: Duration::from_secs(1),
                ..FetchConfig::default()
            },
            None,
            "default".into(),
            ClientSlot::default(),
            Arc::new(MapResolver::default().map("A", format!("http://{addr}"))),
            Arc::new(ListPeers::default().host("A", addr.ip())),
            Arc::new(sink.clone()),
        );
        fetcher.spawn_dispatcher().await;
        let hash = blob::hash_bytes(&pseudo_random(64, 0xD41F));
        let id = reference::blob_id(&hash);
        let started = std::time::Instant::now();
        fetcher.submit(
            hash,
            Some(FetchTarget {
                node: "A".into(),
                instance: None,
            }),
            "maild".into(),
            false,
        );
        let event = sink
            .wait(
                TOPIC_FETCHED,
                |v| v["blob"] == id.as_str(),
                Duration::from_secs(10),
            )
            .await
            .expect("the deadline must end a drip-feed download");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(event["outcome"], "origin_unreachable", "{event}");
        assert!(
            event["error"]
                .as_str()
                .unwrap()
                .contains("fetch_deadline_secs"),
            "{event}"
        );
        assert!(tmp_is_empty(&store_b));
        assert!(!blob::exists(&store_b.blobs_root(), &hash).unwrap());
        assert_eq!(fetcher.gauges().in_flight, 0);
        assert_eq!(store_b.quota_report(None).unwrap().total.reserved, 0);
    }
}
