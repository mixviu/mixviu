// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! noded module — WebSocket message broker for the mix appmesh.
//!
//! Routes Bus messages between local services and bridges to remote
//! mesh nodes over WireGuard.
//!
//! Per-peer outbound channels are **bounded** (see `PEER_OUTBOUND_BUFFER`).
//! A slow consumer whose WebSocket cannot drain at publish rate causes
//! subsequent messages to that peer to be dropped rather than buffered
//! without bound — this prevents topic broadcast (Phase A of the topic
//! pub/sub rollout) from exposing the broker to OOM via a single stalled
//! subscriber. See `src/_doc/2026-04-10-topic-pubsub-v1.md` § 4.4.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use arc_swap::ArcSwap;
use axum::Router;
use axum::extract::ConnectInfo;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::IntoResponse;
use base64::Engine as _;
use bus::native_session::{
    AgentMarker, AssertedAccount, AssertedSession, Assurance, BrokerPrincipal,
    DELIVERY_IDENTITY_ADVERTISEMENT, DELIVERY_IDENTITY_EXTENSION, DELIVERY_IDENTITY_VERSION,
    DeliveryAssurance, DeliveryIdentity, DeliveryLink, HexBytes, MeshTransport,
    ORIGIN_ASSERTION_HEADER, OriginAssertion, PRINCIPAL_HEADER, PeerIdentity, PrincipalVersion,
    TransportIdentity, stamp_principal, strip_identity_headers, strip_principal,
};
use bus::wire::{BusMessage, BusTarget};
use config::node::AdmissionMode;
use config::node::valid_service_name;
use futures_util::{FutureExt, SinkExt, StreamExt, stream::SplitStream};
use mesh::{MeshConfig, MeshInbound, MeshPeers, PeerConfig, ReconcileReport};
use tokio::sync::{RwLock, mpsc, oneshot};

use crate::observe::{
    Direction as ObserveDirection, Observation, ObserveError, ObserveManager,
    Outcome as ObserveOutcome,
};
use crate::protection::TrafficClass;

#[path = "frame_policy.rs"]
mod frame_policy;

#[path = "allows.rs"]
mod allows;
#[path = "commands.rs"]
mod commands;
#[path = "control.rs"]
pub(crate) mod control;
#[path = "delivery_identity.rs"]
mod delivery_identity;
#[path = "history_projection.rs"]
pub(crate) mod history_projection;
#[path = "remote_gate.rs"]
mod remote_gate;
#[path = "unit_names.rs"]
mod unit_names;

type FrameRefusalLogs = HashMap<(String, &'static str), mesh::DiagnosticLog>;
const UNADVERTISED_ORIGIN: &str = "unadvertised-origin-assertion";
const INVALID_ORIGIN: &str = "invalid-origin-assertion";
static FRAME_REFUSALS: std::sync::LazyLock<std::sync::Mutex<FrameRefusalLogs>> =
    std::sync::LazyLock::new(Default::default);
fn refusal_totals(
    mesh: &MeshPeers,
    frames: &FrameRefusalLogs,
    operator: bool,
) -> serde_json::Value {
    let mut totals = serde_json::json!({
        "frame_refusals": frames.iter()
            .filter(|((_, reason), _)| operator || *reason != INVALID_ORIGIN)
            .map(|(_, log)| log.total())
            .sum::<u64>(),
        "challenge_refusals": mesh::challenge_refusal_total(),
        "unauthenticated_frames": mesh::unauthenticated_frame_total(),
    });
    let malformed = mesh.malformed_verdict_total();
    if operator && malformed != 0 {
        totals["malformed_remote_verdicts"] = malformed.into();
    }
    totals
}

/// Startup-only operator policy; independent of D2 admission. Noded owns this
/// key in NodedConfig's extension map so older config readers retain it.
pub fn frame_policy_config(
    config: &config::node::NodedConfig,
    env: Option<&str>,
) -> Result<AdmissionMode> {
    let value = env
        .filter(|value| !value.is_empty())
        .map(|value| serde_json::Value::String(value.to_owned()))
        .or_else(|| config.extra.get("frame_policy").cloned());
    value
        .map(serde_json::from_value)
        .transpose()
        .map(|mode| mode.unwrap_or(AdmissionMode::Observe))
        .map_err(|_| {
            anyhow::anyhow!(
                "noded.frame_policy / MIX_NODED_FRAME_POLICY must be off, observe or enforce"
            )
        })
}

/// Shared by unsolicited mesh ingress and solicited replies. Off preserves
/// legacy delivery; observe reports every violation without dropping traffic.
fn mesh_frame_allowed(
    msg: &BusMessage,
    peer: &str,
    own: &str,
    address: &str,
    mode: AdmissionMode,
) -> bool {
    if mode == AdmissionMode::Off || msg.is_empty_message() {
        return true;
    }
    let reason = if frame_policy::wrong_node(msg, own) {
        Some("wrong-node-ingress")
    } else if !frame_policy::from_peer(msg, peer) {
        Some("from-node-mismatch")
    } else {
        None
    };
    if let Some(reason) = reason {
        frame_refused(reason, peer, address, mode);
        return mode != AdmissionMode::Enforce;
    }
    true
}

/// Every violation has a structured audit event; human-facing logs coalesce.
fn frame_refused(reason: &'static str, peer: &str, address: &str, posture: AdmissionMode) {
    frame_refused_at(reason, peer, address, posture, Instant::now());
}

fn frame_refused_at(
    reason: &'static str,
    peer: &str,
    address: &str,
    posture: AdmissionMode,
    now: Instant,
) {
    tracing::debug!(
        event = "frame.refused",
        reason,
        peer,
        peer_address = address,
        posture = admission_mode_str(posture),
        "Inter-node frame policy"
    );
    let count = {
        let mut reasons = FRAME_REFUSALS
            .lock()
            .expect("frame refusal counters poisoned");
        reasons
            .entry((peer.to_owned(), reason))
            .or_default()
            .record(now)
    };
    if let Some((count, total)) = count {
        match reason {
            UNADVERTISED_ORIGIN if posture == AdmissionMode::Off => {}
            UNADVERTISED_ORIGIN => tracing::warn!(
                event = "frame.refused",
                reason,
                peer,
                peer_address = address,
                posture = admission_mode_str(posture),
                count,
                total,
                "Stripped origin assertion from an unadvertised link (coalesced)"
            ),
            INVALID_ORIGIN if posture == AdmissionMode::Observe => tracing::info!(
                event = "frame.refused",
                reason,
                peer,
                peer_address = address,
                posture = admission_mode_str(posture),
                count,
                total,
                verdict = "would-refuse",
                "Stripped invalid origin assertion in observe (coalesced)"
            ),
            _ => tracing::info!(
                event = "frame.refused",
                reason,
                peer,
                peer_address = address,
                posture = admission_mode_str(posture),
                count,
                total,
                "Inter-node frame refusals (coalesced)"
            ),
        }
    }
}

#[cfg(test)]
#[path = "native_session_tests.rs"]
mod native_session_tests;
#[path = "session.rs"]
pub(crate) mod session;
use crate::subscription::{
    self, BrokerOrigin, JANITOR_INTERVAL, Notification, SubscriptionBroker, TopicInfo,
    stamp_broker_origin, strip_broker_origin,
};

// ── Constants ──

/// Per-peer outbound channel capacity. Bounded to prevent unbounded memory
/// growth when a WebSocket peer cannot keep up with message delivery rate.
/// Messages exceeding this depth are dropped with a tracing warning; the
/// peer remains connected. 256 is generous for typical routing (1–10 msg/s)
/// and leaves plenty of headroom for bursty topic fan-out in Phase A.
const PEER_OUTBOUND_BUFFER: usize = 256;
/// Max size of a single inbound WebSocket message (the mesh Bus ingress
/// path) before tungstenite rejects it — bounding the buffer+parse a
/// mesh peer can force. 16 MiB is generous over the ~1 MiB norm for the
/// largest legitimate Bus bodies (`subscription::MAX_SNAPSHOT_BYTES`);
/// axum's default is 64 MiB. Mirrors `bus::wire::MAX_MESSAGE_BYTES` so
/// neither the native-socket nor the WebSocket ingress is unbounded.
const WS_MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// Coalescing window for backpressure-drop warnings. A flood of dropped
/// messages produces at most one tracing event per window per call site,
/// with a rolling drop count. Prevents 14k WARN/sec scenarios that crash
/// observability tooling and consume tracing-appender RAM.
const WARN_COALESCE_MS: u64 = 1000;

// Per-call-site rate-limiting state for drop warnings. Each pair tracks
// (last_warn_unix_ms, dropped_since_last_warn). Static so the limiter is
// process-wide; granularity is per-call-site, not per-target — under a
// flood you see one combined warn per second per site, not one per
// affected service.
static ROUTE_DROP_LAST_MS: AtomicU64 = AtomicU64::new(0);
static ROUTE_DROP_COUNT: AtomicU64 = AtomicU64::new(0);
static TAP_DROP_LAST_MS: AtomicU64 = AtomicU64::new(0);
static TAP_DROP_COUNT: AtomicU64 = AtomicU64::new(0);

/// Emit a tracing warning at most once per `WARN_COALESCE_MS` window.
/// `dropped` is incremented every call; the warn message receives the
/// rolling count and resets it. `mk` builds the message string lazily so
/// we don't pay format cost on the suppressed path.
fn warn_drop(last_at_ms: &AtomicU64, dropped: &AtomicU64, mk: impl FnOnce(u64) -> String) {
    dropped.fetch_add(1, Ordering::Relaxed);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let prev = last_at_ms.load(Ordering::Relaxed);
    if now.saturating_sub(prev) >= WARN_COALESCE_MS
        && last_at_ms
            .compare_exchange(prev, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        let n = dropped.swap(0, Ordering::Relaxed);
        tracing::warn!("{}", mk(n));
    }
}

// ── State ──

#[path = "task_identity.rs"]
pub(crate) mod task_identity;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    Client,
    Logger,
    Monitor,
    Session,
    Bridge,
}

/// One registered service: its outbound delivery channel plus the build
/// provenance + binding metadata it supplied at `noded.register`
/// (SPEC 02 §4.1; `bus::service_info`).
/// `info.name` mirrors the registry key.
#[derive(Clone)]
pub(crate) struct ServiceEntry {
    pub(crate) origin: Origin,
    commands: commands::Manifest,
    protected_responses: Arc<AtomicBool>,
    traffic_class: TrafficClass,
    tx: mpsc::Sender<String>,
    info: bus::ServiceInfo,
    /// A session's name has no registration: what changes when it attaches
    /// again is the attachment, its record id, incarnation and binding
    /// generation as `session::Sessions::install` wrote them. `None` for
    /// every other entry, whose incarnation is `noded.registration_id`.
    /// Never published: a `services.registered` notice names, never shows it.
    attachment: Option<String>,
}

impl ServiceEntry {
    /// True iff this entry's delivery channel is `other`. Used by the
    /// SPEC 12 §15.5 same-channel registration/dereg guards so a stale
    /// socket can't strip a newer owner's registration.
    fn same_channel(&self, other: &mpsc::Sender<String>) -> bool {
        self.tx.same_channel(other)
    }

    /// What makes this entry a new arrival under an unchanged name: the
    /// broker-owned incarnation set at `noded.register`, else the attachment
    /// a session's name was installed under. Empty for an entry that never
    /// registered nor attached.
    pub(crate) fn registration_id(&self) -> &str {
        self.info
            .meta
            .get("noded.registration_id")
            .and_then(|id| id.as_str())
            .or(self.attachment.as_deref())
            .unwrap_or_default()
    }
}

pub(crate) type Registry = Arc<history_projection::HistoryRegistry>;
type FencedRegistryRead<'a> = (
    std::sync::RwLockReadGuard<'a, ()>,
    tokio::sync::RwLockReadGuard<'a, HashMap<String, ServiceEntry>>,
);
type FencedRegistryWrite<'a> = (
    std::sync::RwLockReadGuard<'a, ()>,
    history_projection::Write<'a>,
);
type FencedDeliveryRead<'a> = (
    std::sync::RwLockReadGuard<'a, ()>,
    tokio::sync::RwLockReadGuard<'a, HashMap<String, ServiceEntry>>,
    Option<tokio::sync::MutexGuard<'a, session::Sessions>>,
);
type PendingResponses = Arc<PendingResponseTable>;
type TapSubscribers = Arc<RwLock<Vec<mpsc::Sender<String>>>>;

/// One in-flight request awaiting its response. The broker re-keys every
/// inbound request by a broker-local id (see [`PendingResponseTable`])
/// because caller-supplied request ids are local to the caller process —
/// two anonymous clients (e.g. two `mix -c` shells, two MCP one-shots)
/// both start their `NodedClient::next_id` atomic at 1 and collide on
/// `id=1`. Pre-fix the second caller's `caller_tx` overwrote the first
/// and the first's reply was logged as "Dropping orphan response (no
/// pending caller)"; with the rewrite the broker maps `broker_id ↔
/// (caller_tx, caller_id)` and restores the caller's original id on the
/// response wire before delivering it back. SPEC 18 Phase 2 WS5
/// uncovered this against concurrent `mix -c` fan-outs.
struct PendingResponse {
    remote_verdict: Option<Arc<std::sync::OnceLock<bus::native_session::RemoteVerdict>>>,
    caller_verified: bool,
    traffic_class: TrafficClass,
    caller_tx: mpsc::Sender<String>,
    /// Exact recipient connection; a reused service name is not reply authority.
    responder_tx: mpsc::Sender<String>,
    caller_id: String,
    caller_request_id: Option<String>,
    /// Original caller correlation captured before the broker rewrites `id`.
    /// Kept as an explicit observation field so a future correlation surface
    /// can diverge from the transport reply id without mining rewritten wire.
    observer_correlation_id: String,
    /// Registered caller identity at dispatch time, if any.
    caller_service: Option<String>,
    /// The §14 message class of the registered request (`rpc`/`event`/`stream`),
    /// captured from the Bus `type` at register so the `delivery.inflight_fate`
    /// telemetry labels an abandoned request by its real class, not a guess.
    class: &'static str,
}

/// Broker-local correlation table for pending request → response
/// dispatch. Keyed by `broker_id` (a `noded-<u64>` prefix so taps and
/// debug logs can distinguish broker-rewritten ids from caller ids at
/// a glance), value is the caller's `Sender` plus the caller's
/// original id for wire restoration. See [`PendingResponse`] for the
/// historical bug this fixes.
///
/// `RwLock` rather than `Mutex` because the response path is the hot
/// reader; insert/remove are bursty but short. Removal is always done
/// under the write lock in a single step ([`Self::take`]); the prior
/// shape's get-then-write split was race-prone under duplicate ids.
struct PendingResponseTable {
    protection: std::sync::Mutex<crate::protection::ResponseProtection>,
    next_id: AtomicU64,
    map: RwLock<HashMap<String, PendingResponse>>,
}

impl PendingResponseTable {
    fn new() -> Self {
        Self {
            protection: Default::default(),
            next_id: AtomicU64::new(1),
            map: RwLock::new(HashMap::new()),
        }
    }

    /// Register a pending request and rewrite `msg`'s `id` header in
    /// place to a broker-local id. Returns `Some(broker_id)` if the
    /// message carried an id (insertion done), `None` if the message
    /// was id-less (fire-and-forget — no reply correlation needed).
    /// Caller must re-serialise `msg` *after* calling this if the
    /// previous wire bytes are still in use.
    #[cfg(test)]
    async fn register(
        &self,
        msg: &mut BusMessage,
        caller_tx: &mpsc::Sender<String>,
        caller_service: Option<&str>,
        responder_tx: &mpsc::Sender<String>,
    ) -> Option<String> {
        self.register_classified(
            msg,
            caller_tx,
            caller_service,
            responder_tx,
            TrafficClass::Legacy,
            false,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn register_classified(
        &self,
        msg: &mut BusMessage,
        caller_tx: &mpsc::Sender<String>,
        caller_service: Option<&str>,
        responder_tx: &mpsc::Sender<String>,
        traffic_class: TrafficClass,
        caller_verified: bool,
        remote_verdict: Option<Arc<std::sync::OnceLock<bus::native_session::RemoteVerdict>>>,
    ) -> Option<String> {
        let caller_id = msg.get("id")?.to_string();
        // §14 class from the Bus `type` (request/unset → rpc; the table only
        // ever holds id-bearing messages, so id-less fire-and-forget `control`
        // frames never enter it). Captured here so churn telemetry is honest
        // even though `register` does not itself enforce request-only.
        let class = match msg.message_type() {
            Some("event") => "event",
            Some("stream") => "stream",
            _ => "rpc",
        };
        // Wrap after 2^64 routed requests per broker process is
        // structurally unreachable (≈10^9 req/s for 580 years); the id
        // is process-local and not stable API, so a hypothetical wrap
        // collides only with an entry already long-removed. No special
        // handling beyond `Relaxed` ordering on a u64 counter.
        let n = self.next_id.fetch_add(1, Ordering::Relaxed);
        let broker_id = format!("noded-{n}");
        self.map.write().await.insert(
            broker_id.clone(),
            PendingResponse {
                remote_verdict,
                caller_verified,
                traffic_class,
                caller_tx: caller_tx.clone(),
                responder_tx: responder_tx.clone(),
                observer_correlation_id: caller_id.clone(),
                caller_id,
                caller_request_id: msg.get("request_id").map(str::to_owned),
                caller_service: caller_service.map(ToString::to_string),
                class,
            },
        );
        msg.set("id", &broker_id);
        Some(broker_id)
    }

    /// Atomically take and remove a pending entry by broker_id. Returns
    /// `None` if the id was not in the table (orphan response, or
    /// already taken by a peer cleanup path). Single write-lock
    /// acquisition — there is no read-then-write split, so duplicate
    /// take attempts behave as last-writer-wins exactly once.
    async fn take(&self, broker_id: &str) -> Option<PendingResponse> {
        let mut map = self.map.write().await;
        let entry = map.remove(broker_id);
        if let Some(entry) = &entry {
            self.protection
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .retain(broker_id, entry.traffic_class);
        }
        entry
    }

    /// An incorrect responder must neither complete nor consume the request.
    async fn take_response(
        &self,
        broker_id: &str,
        responder_tx: &mpsc::Sender<String>,
    ) -> Option<PendingResponse> {
        let mut pending = self.map.write().await;
        if pending
            .get(broker_id)
            .is_some_and(|entry| entry.responder_tx.same_channel(responder_tx))
        {
            let entry = pending.remove(broker_id);
            if let Some(entry) = &entry {
                self.protection
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .retain(broker_id, entry.traffic_class);
            }
            entry
        } else {
            None
        }
    }

    async fn response_class(&self, id: &str, protected_responder: bool) -> TrafficClass {
        if protected_responder {
            return TrafficClass::NativeSession;
        }
        let map = self.map.read().await;
        map.get(id)
            .map(|entry| entry.traffic_class)
            .unwrap_or_else(|| {
                self.protection
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .class(id)
            })
    }

    /// Remove and return every pending entry whose caller is `caller_tx`
    /// (channel identity, not name), as `(broker_id, entry)` pairs. Used at
    /// session drop to enumerate the requests this session had in flight —
    /// each is an abandoned reply (the caller's `rx` dies with the connection),
    /// so the SPEC 13 §14 / §7.8 B3 churn instrumentation records one
    /// `delivery.inflight_fate` per pair. Single write-lock acquisition,
    /// mirroring [`Self::take`]; O(n) over the (small) pending set, on the cold
    /// disconnect path only.
    async fn drain_for_channel(
        &self,
        caller_tx: &mpsc::Sender<String>,
    ) -> Vec<(String, PendingResponse)> {
        let mut map = self.map.write().await;
        let ids: Vec<String> = map
            .iter()
            .filter(|(_, p)| p.caller_tx.same_channel(caller_tx))
            .map(|(bid, _)| bid.clone())
            .collect();
        ids.into_iter()
            .filter_map(|bid| {
                map.remove(&bid).map(|p| {
                    self.protection
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .retain(&bid, p.traffic_class);
                    (bid, p)
                })
            })
            .collect()
    }

    /// Diagnostic census for `noded.info`: every pending entry, and those
    /// whose responder's outbound channel has closed. That channel closes
    /// when the responder connection's writer ends, so the second figure
    /// approximates requests that can no longer be answered: close to
    /// exact, but a reply already read from a connection whose writer just
    /// failed can still complete one. One pass under the read lock (cost
    /// follows the map's capacity), on request only.
    async fn census(&self) -> (usize, usize) {
        let map = self.map.read().await;
        let closed = map.values().filter(|p| p.responder_tx.is_closed()).count();
        (map.len(), closed)
    }
}

#[derive(Clone)]
struct AppState {
    name_owners: Arc<HashMap<String, u32>>,
    unit_names: unit_names::UnitNames,
    peer_pidfd: Option<Arc<std::os::fd::OwnedFd>>,
    #[cfg(test)]
    assert_legacy_promotion: bool,
    task_identities: task_identity::TaskIdentities,
    tls: Option<Arc<mesh::TlsRuntime>>,
    tls_peer: Option<crate::tls_ingress::TlsPeer>,
    tls_refusals: Arc<crate::tls_ingress::Refusals>,
    reload_to_drop_ms: Arc<std::sync::Mutex<Option<u64>>>,
    d2_seed: Option<mesh::seed::D2Seed>,
    peer_context: bus::native_session::PeerContext,
    identity_accounts: Option<Arc<delivery_identity::AccountCache>>,
    remote_identity_mode: AdmissionMode,
    remote_gate: Option<Arc<remote_gate::Gate>>,
    remote_config: Option<Arc<serde_json::Value>>,
    origin_account: Option<AssertedAccount>,
    identity_connection: Option<HexBytes<16>>,
    manifest_channel: Option<String>,
    sessions: Arc<tokio::sync::Mutex<session::Sessions>>,
    protected_responses: Arc<AtomicBool>,
    native_session_endpoint: Option<PathBuf>,
    broker_epoch: HexBytes<16>,
    principal: Option<BrokerPrincipal>,
    session_admission: SessionAdmission,
    registry: Registry,
    pending_responses: PendingResponses,
    tap_subscribers: TapSubscribers,
    observe: Arc<ObserveManager>,
    mesh: Arc<MeshPeers>,
    node_name: String,
    broker: Arc<SubscriptionBroker>,
    /// SPEC 07 props surface — captured at broker startup, immutable for L1.
    bind: String,
    log_level: String,
    started_at: String,
    started: Instant,
    /// Resolved `_spec/` directory; `None` if not located at startup —
    /// `spec.get` returns an error, `world.specs.*` topics aren't seeded.
    spec_dir: Option<Arc<PathBuf>>,
    spec_release: Option<Arc<crate::spec_release::SpecRelease>>,
    /// SPEC 07 §3 props change bus: cached snapshot + per-path emit caps.
    change_bus: Arc<crate::props::ChangeBus>,
    /// SPEC 13 authority + D1.4 routing plane. Posture and the route table are
    /// one lock-free snapshot so admission, dispatch, `noded.inventory`, and
    /// `noded.peers` cannot observe different epochs. `#[derive(Clone)]` shares
    /// the one cell via the outer `Arc`.
    authority: Arc<ArcSwap<crate::routing::RoutingAuthority>>,
    /// Serialises authorised delivery with authority publication. Never held
    /// across an await; already enqueued work is outside revocation's boundary.
    delivery_fence: Arc<std::sync::RwLock<()>>,
    /// Start-immutable `/etc` roster used only when no Verified posture has
    /// ever been accepted since boot.
    etc_roster: Arc<Vec<PeerConfig>>,
    /// Start-immutable configured local mesh address. It is warning-only for a
    /// signed self-address mismatch; §9a `mesh_bound` owns bind enforcement.
    mesh_addr: String,
    /// Actual start-immutable broker listener port, read back from the bound
    /// socket. Compared with signed self membership as a warning-only
    /// consistency check.
    listener_port: u16,
    /// Tracks whether the last signed self endpoint diverged from the bound
    /// listener, so convergence is emitted only after a real divergence.
    listener_endpoint_diverged: Arc<AtomicBool>,
    /// SPEC 13 §9a D2 admission posture (2-c-1). Per-node operator policy; `off`
    /// (default) sends no challenge — behaviour-neutral. `observe` challenges +
    /// verdicts + logs but never refuses. Start-immutable.
    admission_mode: AdmissionMode,
    frame_policy: AdmissionMode,
    /// SPEC 13 §9a B1 self-check (2-c-2b). The legacy listener must bind to
    /// this node's configured mesh IP. The bind is fixed at startup. Under
    /// `enforce`, a mismatch refuses every inter-node legacy session.
    mesh_bound: bool,
    /// SPEC 13 §9a (2-c-1b) — the per-session outstanding-challenge table for
    /// broker-side D2 admission.
    challenge_table: Arc<crate::admission::ChallengeTable>,
    /// SPEC 13 §9a (2-c-2c) — live ENFORCE-admitted inter-node sessions, keyed
    /// by session_id, so an inventory reload that revokes a member can close
    /// exactly that member's session (the §5.5 membership-recheck teardown).
    /// Populated on successful proof in every posture, before registration.
    /// Unix and unauthenticated sessions need no key revocation tracking.
    manifest_budgets: Arc<std::sync::Mutex<commands::Budgets>>,
    live_sessions: Arc<RwLock<HashMap<String, GatedSession>>>,
}

struct PendingMeshObservation {
    manager: Arc<ObserveManager>,
    request: BusMessage,
    canonical_wire: String,
    correlation_id: Option<String>,
    peer: String,
}

impl PendingMeshObservation {
    fn observe_egress(&self, outcome: ObserveOutcome, caller: Option<&serde_json::Value>) {
        let fields = caller.map(|caller| serde_json::json!({"caller":caller}));
        self.manager.observe(
            Observation::from_message(
                ObserveDirection::MeshOut,
                outcome,
                &self.request,
                &self.canonical_wire,
                self.correlation_id.as_deref(),
            )
            .with_peer(&self.peer)
            .with_operator_fields(fields.as_ref()),
        );
    }
}

impl AppState {
    #[cfg(test)]
    fn honours_manifest(&self, name: &str) -> bool {
        self.registry.allowlist.contains(name)
    }

    /// PR A's history projection query. Only live, honoured registrations vouch.
    #[cfg(test)]
    pub(crate) async fn vouched_command(&self, name: &str) -> bool {
        self.registry.names.load().vouched_command(name)
    }
}

/// SPEC 13 §9a (2-c-2c) — a live enforce-admitted inter-node session, tracked so
/// a revocation reload can tear it down. `close` is the lever: the read loop
/// `select!`s on it, so `notify_one()` breaks the loop and drops the socket.
#[derive(Clone)]
struct GatedSession {
    transport: Option<TransportIdentity>,
    identity: bus::native_session::PeerIdentity,
    /// The cryptographically-proven member name established at admission — the
    /// key re-checked against the new inventory snapshot on reload.
    claimed_source_node: String,
    delivery_identity: Arc<AtomicBool>,
    /// The peer's source address, for the §17 `admission.refused{reload:true}`
    /// correlator on teardown (the watcher has no per-session socket).
    source_ip: String,
    /// The session's outbound channel — used to drain its in-flight rpcs for the
    /// `delivery.inflight_fate{cause:reload-teardown}` records (draining here
    /// claims them, so the natural-drop path emits no duplicate session-churn).
    tx: mpsc::Sender<String>,
    /// Triggered by the reload watcher to break the session's read loop.
    close: Arc<tokio::sync::Notify>,
}

/// SPEC 13 §9a (2-c-2b) — the per-session admission record built from the admit
/// response(s) on one socket, consulted by the register-time enforce gate. NOT a
/// bool (a Codex BLOCKER): storing the proven NODE NAME binds the registered
/// `bridge-<node>` identity to the proven one, closing prove-as-X /
/// register-as-Y; storing the detail refuses with the REAL reason; `response_seen`
/// separates "no proof received" from "a bad proof received".
#[derive(Debug, Default, Clone)]
struct SessionAdmission {
    /// `Some(claimed_source_node)` iff the most recent admit response verified
    /// would-admit; `None` otherwise (no/bad/mismatched proof).
    admitted_node: Option<String>,
    /// Shared with the link census so it reads the same flag as ingress.
    delivery_identity: Arc<AtomicBool>,
    /// The §17 detail of the most recent would-refuse response, so the gate can
    /// refuse with the real reason (e.g. `bad-credential-signature`) not a
    /// blanket `no-proof`.
    last_detail: Option<&'static str>,
    /// Whether ANY admit response was processed on this socket.
    response_seen: bool,
}

impl From<&bus::native_session::MeshAdmission> for SessionAdmission {
    fn from(admission: &bus::native_session::MeshAdmission) -> Self {
        Self {
            admitted_node: admission.admitted_node.clone(),
            delivery_identity: Arc::new(AtomicBool::new(admission.delivery_identity)),
            last_detail: admission.last_detail,
            response_seen: admission.response_seen,
        }
    }
}

impl SessionAdmission {
    /// Fold one admit-response outcome into the record. A would-admit sets the
    /// proven node; a would-refuse clears it and records the detail. (With one
    /// challenge per socket there is normally one response; a pathological extra
    /// response can only DOWNGRADE the record — fail-safe.)
    fn apply(&mut self, outcome: AdmitOutcome) {
        self.response_seen = true;
        match outcome {
            AdmitOutcome::Admit(node, _, delivery_identity) => {
                self.admitted_node = Some(node);
                self.delivery_identity
                    .store(delivery_identity, Ordering::Relaxed);
            }
            AdmitOutcome::Refuse(detail) => {
                self.admitted_node = None;
                self.delivery_identity.store(false, Ordering::Relaxed);
                self.last_detail = Some(detail);
            }
        }
    }
}

/// The verdict of one `noded.admit.response` — returned by
/// [`process_admit_response`] and folded into [`SessionAdmission`].
enum AdmitOutcome {
    /// would-admit: the proof verified for this (proven) member name.
    Admit(String, bus::native_session::PeerIdentity, bool),
    /// would-refuse: the §17 detail of why.
    Refuse(&'static str),
}

// ── Entry point ──

pub struct RunConfig {
    pub network: Option<config::node::NodedConfig>,
    #[cfg(test)]
    pub session_probe: Option<oneshot::Sender<Arc<tokio::sync::Mutex<session::Sessions>>>>,
    /// None disables native ingress for isolated legacy test brokers.
    pub unix_socket: Option<PathBuf>,
    pub pending_grants_per_parent: usize,
    pub listen: String,
    pub node: String,
    pub mesh_addr: String,
    pub mesh_config_path: Option<String>,
    pub spec_dir: Option<PathBuf>,
    pub admission_mode: AdmissionMode,
    pub frame_policy: AdmissionMode,
}

type ListenerFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<()>> + Send>>;

#[allow(dead_code)] // Public embedding path; main also supplies task identities.
pub async fn run(config: RunConfig, ready_tx: oneshot::Sender<()>) -> Result<()> {
    run_with_tasks(config, ready_tx, Default::default()).await
}

pub(crate) async fn run_with_tasks(
    config: RunConfig,
    ready_tx: oneshot::Sender<()>,
    tasks: task_identity::TaskIdentities,
) -> Result<()> {
    serve(config, None, ready_tx, tasks).await
}

/// [`run`] on a listener the caller already bound; `config.listen` must name
/// its address. Test brokers use this to own an ephemeral port from the start
/// — binding `:0`, dropping it and handing noded the number lets another
/// socket take the port in between.
// The noded binary never calls it; term-core's test broker compiles this
// file by path and does.
#[allow(dead_code)]
pub async fn run_on(
    config: RunConfig,
    listener: tokio::net::TcpListener,
    ready_tx: oneshot::Sender<()>,
) -> Result<()> {
    // `listen` labels the log line and feeds the mesh-address bind check, so a
    // mismatch would misdescribe the socket actually being served.
    let bound = listener.local_addr()?;
    let named: std::net::SocketAddr = config.listen.parse().map_err(|error| {
        anyhow::anyhow!(
            "run_on: config.listen {:?} is not a socket address: {error}",
            config.listen
        )
    })?;
    anyhow::ensure!(
        named == bound,
        "run_on: config.listen {} does not name the listener's address {bound}",
        config.listen
    );
    serve(config, Some(listener), ready_tx, Default::default()).await
}

async fn mesh_incoming_loop(
    mut mesh_incoming_rx: mpsc::UnboundedReceiver<MeshInbound>,
    state: AppState,
) {
    let AppState {
        mesh: ref mesh_for_incoming,
        authority: ref authority_for_mesh,
        registry: ref registry_for_mesh,
        observe: ref observe_for_mesh,
        node_name: ref node_for_mesh,
        frame_policy,
        ref change_bus,
        ..
    } = state;
    while let Some(inbound) = mesh_incoming_rx.recv().await {
        if !mesh_for_incoming
            .inbound_generation_is_current(&inbound.peer, inbound.connection_generation)
            .await
        {
            tracing::debug!(
                peer = %inbound.peer,
                connection_generation = %inbound.connection_generation,
                "Dropping inbound frame from retired mesh connection"
            );
            continue;
        }
        if inbound.message.is_empty_message() {
            continue;
        }
        // PR 3/4: retain the generation fence; account for queued retired frames.
        let authenticated_peer = inbound.context.mesh_peer().map(|(node, _)| node.to_owned());
        if authenticated_peer.is_none() {
            frame_refused(
                if matches!(
                    authority_for_mesh.load().posture,
                    crate::authority::Posture::Verified(_)
                ) {
                    "peer-not-admitted"
                } else {
                    "no-identity-source"
                },
                "",
                &format!("{:?}", inbound.context.address),
                frame_policy,
            );
            if frame_policy == AdmissionMode::Enforce {
                continue;
            }
        }
        let peer = inbound.peer;
        let connection_generation = inbound.connection_generation;
        let mut msg = inbound.message;
        let peer_address = inbound
            .context
            .address
            .map(|address| address.to_string())
            .unwrap_or_default();
        if !mesh_frame_allowed(
            &msg,
            authenticated_peer.as_deref().unwrap_or(""),
            node_for_mesh,
            &peer_address,
            frame_policy,
        ) {
            continue;
        }
        strip_identity_headers(&mut msg);
        if broker_only_session_event(&msg) {
            continue;
        }
        change_bus.count_routed_message();
        // Load once before any observation-only allocation. When false,
        // mesh ingress still canonicalises and serialises exactly what
        // delivery requires, but retains no correlation string or second
        // wire copy for observation.
        let observing = observe_for_mesh.is_active();
        let target = msg.to_addr().unwrap_or("").to_string();
        // Mesh ingress has no authenticated remote-service identity yet.
        // Canonicalise before route classification so both accepted and
        // route-rejected observations describe the broker-owned envelope.
        msg.headers.remove("from");
        let connection = msg.get("broker_connection").map(str::to_owned);
        let protected = msg.get("broker_protected") == Some("true");
        if let Some(authenticated) = &authenticated_peer {
            stamp_mesh_connection(&mut msg, authenticated, connection.as_deref());
        } else {
            stamp_broker_origin(&mut msg, BrokerOrigin::Mesh);
            msg.headers.remove("broker_peer");
            msg.headers.remove("broker_connection");
        }
        let observe_for_mesh = observe_for_mesh.for_class(if protected {
            TrafficClass::NativeSession
        } else {
            TrafficClass::Legacy
        });
        if msg.is_uncorrelated_reply() {
            if observing {
                observe_for_mesh.observe(
                    Observation::canonical(
                        ObserveDirection::MeshIn,
                        ObserveOutcome::Rejected,
                        &msg,
                        None,
                    )
                    .with_peer(&peer),
                );
            }
            continue;
        }
        if msg.message_type() == Some("event") {
            msg.headers.remove("id");
        }
        let correlation_id = if observing {
            msg.get("id").map(ToString::to_string)
        } else {
            None
        };
        // SPEC 01 §4 cross-mesh routing is reserved-but-refused at the
        // parser until federation transport exists; if a remote hub
        // attempts to relay a `to: <local>@<fqdn>` address through this
        // node, drop it here rather than dispatching the local half.
        let parsed = BusTarget::parse(&target);
        if matches!(parsed, Some(BusTarget::CrossMesh { .. })) {
            tracing::warn!(
                name_len = target.len(),
                "Mesh ingress refused: cross-mesh routing not implemented"
            );
            if observing {
                observe_for_mesh.observe(
                    Observation::canonical(
                        ObserveDirection::MeshIn,
                        ObserveOutcome::Rejected,
                        &msg,
                        correlation_id.as_deref(),
                    )
                    .with_peer(&peer),
                );
            }
            continue;
        }
        let service = match parsed {
            // `<node>.bus` is the broker form per SPEC 01 §4.1 — the
            // service is implicit `noded`. Without this default the
            // dispatch would try to deliver to a local service named
            // after the node, which is never registered.
            Some(BusTarget::Local(addr)) => {
                addr.service.clone().unwrap_or_else(|| "noded".to_string())
            }
            None => {
                // Mirror the egress malformed-address logic: a parser
                // rejection on a target that *looks* like an Bus
                // address (contains `.` or `@`) must not fall through
                // to local-service lookup — otherwise a remote (or
                // older) broker relaying a SPEC-01-removed shape like
                // `a.b.c.d.bus` or `maild@delta` could deliver to a
                // locally-registered service with that literal name.
                // We drop/log on ingress rather than synthesizing an
                // error reply because the message originated on a
                // remote noded — the local service isn't the right
                // entity to send error responses back to that remote
                // and there is no authenticated remote-service
                // identity for one yet (SPEC 10 territory).
                if target.contains('.') || target.contains('@') {
                    tracing::warn!(
                        name_len = target.len(),
                        "Mesh ingress refused: malformed Bus target"
                    );
                    if observing {
                        observe_for_mesh.observe(
                            Observation::canonical(
                                ObserveDirection::MeshIn,
                                ObserveOutcome::Rejected,
                                &msg,
                                correlation_id.as_deref(),
                            )
                            .with_peer(&peer),
                        );
                    }
                    continue;
                }
                target.clone()
            }
            // `BusTarget::CrossMesh` is already drained by the
            // earlier `matches!` above; this arm is unreachable but
            // satisfies the matcher exhaustiveness check.
            Some(BusTarget::CrossMesh { .. }) => {
                unreachable!("cross-mesh ingress already short-circuited above")
            }
        };

        let (target_tx, target_class) = {
            let registry = registry_for_mesh.read().await;
            (
                registry.get(&service).map(|entry| entry.tx.clone()),
                registry
                    .get(&service)
                    .map(|entry| entry.traffic_class)
                    .unwrap_or_default(),
            )
        };
        let target_class = if protected {
            TrafficClass::NativeSession
        } else {
            target_class
        };
        let observe_for_mesh = observe_for_mesh.for_class(target_class);
        let mut observed_wire = None;
        let mut audit = None;
        let outcome = if let Some(target_tx) = target_tx {
            let canonical_wire = msg.to_wire();
            let delivery_wire = if observing {
                observed_wire = Some(canonical_wire.clone());
                canonical_wire
            } else {
                canonical_wire
            };
            let Some(_inbound_fence) = mesh_for_incoming
                .validate_inbound(&peer, connection_generation)
                .await
            else {
                tracing::debug!(
                    peer = %peer,
                    connection_generation = %connection_generation,
                    "Dropping inbound frame retired before final delivery"
                );
                continue;
            };
            let _delivery_fence = state
                .delivery_fence
                .read()
                .expect("delivery fence poisoned");
            if let (Some(gate), Some(node)) = (&state.remote_gate, authenticated_peer.as_deref()) {
                let current = state.authority.load();
                if mesh_trust::identity::link_refusal(
                    &inbound.context,
                    &current.keys,
                    &current.tls_keys,
                )
                .is_some()
                {
                    continue;
                }
                // Correlated replies are consumed by MeshPeers. Anything
                // reaching this lane has neither a verified assertion nor
                // a broker-held subscription record.
                let decision = gate.evaluate(
                    state.remote_identity_mode,
                    node,
                    remote_gate::transport(&inbound.context),
                    None,
                    &service,
                    None,
                    None,
                    &msg,
                );
                audit = Some(gate_audit(&state, node, None, None, &decision));
                if decision.refusal.is_some() {
                    if let Some(audit) = &audit
                        && audit.record
                        && observing
                    {
                        observe_for_mesh.observe(
                            Observation::canonical(
                                ObserveDirection::MeshIn,
                                ObserveOutcome::Rejected,
                                &msg,
                                None,
                            )
                            .with_peer(node)
                            .with_operator_fields(audit.fields.as_ref()),
                        );
                    }
                    continue;
                }
            }
            match target_tx.try_send(delivery_wire) {
                Ok(()) => ObserveOutcome::Delivered,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    tracing::warn!(
                        target = %service,
                        "Mesh→local delivery dropped: peer outbound full"
                    );
                    ObserveOutcome::Dropped
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    tracing::debug!(
                        target = %service,
                        "Mesh→local delivery failed: peer disconnected"
                    );
                    ObserveOutcome::Rejected
                }
            }
        } else {
            tracing::debug!(
                name_len = service.len(),
                "No local service for incoming mesh message"
            );
            ObserveOutcome::Rejected
        };
        if observing && !audit.as_ref().is_some_and(|audit| !audit.record) {
            if let Some(canonical_wire) = observed_wire.as_deref() {
                observe_for_mesh.observe(
                    Observation::from_message(
                        ObserveDirection::MeshIn,
                        outcome,
                        &msg,
                        canonical_wire,
                        correlation_id.as_deref(),
                    )
                    .with_peer(&peer)
                    .with_operator_fields(audit.as_ref().and_then(|audit| audit.fields.as_ref())),
                );
            } else {
                observe_for_mesh.observe(
                    Observation::canonical(
                        ObserveDirection::MeshIn,
                        outcome,
                        &msg,
                        correlation_id.as_deref(),
                    )
                    .with_peer(&peer)
                    .with_operator_fields(audit.as_ref().and_then(|audit| audit.fields.as_ref())),
                );
            }
        }
    }
}

fn validate_configured_legacy_listeners(
    legacy: config::node::LegacyTransport,
    listen: &str,
    configured: Option<&[config::node::NodedListener]>,
) -> Result<()> {
    let addresses = match configured {
        Some(entries) => entries.iter().map(|e| (e.addr, e.tls)).collect(),
        // Host names are resolved at bind time and checked again afterwards.
        None => listen
            .parse()
            .ok()
            .map(|addr| vec![(addr, false)])
            .unwrap_or_default(),
    };
    validate_legacy_listeners(legacy, &addresses)
}

fn validate_legacy_listeners(
    legacy: config::node::LegacyTransport,
    listeners: &[(std::net::SocketAddr, bool)],
) -> Result<()> {
    let plain_address = listeners
        .iter()
        .find_map(|(addr, encrypted)| (!encrypted && !addr.ip().is_loopback()).then_some(addr));
    anyhow::ensure!(
        legacy != config::node::LegacyTransport::Refuse || plain_address.is_none(),
        "noded.legacy_transport=refuse disallows non-TLS listener {}",
        plain_address.map(|a| a.to_string()).unwrap_or_default()
    );
    Ok(())
}

#[cfg(test)]
mod legacy_listener_tests {
    use super::*;
    #[test]
    fn refuse_rejects_only_plain_non_loopback_listeners() {
        use config::node::LegacyTransport::{Allow, Refuse};
        let public = "192.0.2.1:4200".parse().unwrap();
        let error = validate_legacy_listeners(Refuse, &[(public, false)])
            .unwrap_err()
            .to_string();
        assert!(error.contains("noded.legacy_transport") && error.contains("192.0.2.1:4200"));
        assert!(validate_legacy_listeners(Refuse, &[(public, true)]).is_ok());
        assert!(validate_legacy_listeners(Allow, &[(public, false)]).is_ok());
        assert!(
            validate_configured_legacy_listeners(Refuse, "192.0.2.1:4200", None)
                .unwrap_err()
                .to_string()
                .contains("noded.legacy_transport")
        );
        let entries = [config::node::NodedListener {
            addr: public,
            tls: false,
        }];
        assert!(
            validate_configured_legacy_listeners(Refuse, "127.0.0.1:0", Some(&entries)).is_err()
        );
        assert!(validate_configured_legacy_listeners(Allow, "127.0.0.1:0", Some(&entries)).is_ok());
        assert!(
            validate_legacy_listeners(
                Refuse,
                &[
                    ("127.0.0.1:4200".parse().unwrap(), false),
                    ("[::1]:4200".parse().unwrap(), false)
                ]
            )
            .is_ok()
        );
    }
}

async fn bind_tcp_listeners(
    legacy: &str,
    configured: Option<&[config::node::NodedListener]>,
    mut bound: Option<tokio::net::TcpListener>,
) -> Result<Vec<(tokio::net::TcpListener, bool)>> {
    let entries = match configured {
        Some(entries) => entries
            .iter()
            .map(|entry| (entry.addr.to_string(), entry.tls))
            .collect(),
        None => vec![(legacy.to_owned(), false)],
    };
    let mut listeners = Vec::new();
    for (address, encrypted) in entries {
        let tcp = if bound.as_ref().is_some_and(|tcp| {
            configured.is_none() || prebound_matches(tcp.local_addr().ok(), address.parse().ok())
        }) {
            bound.take().expect("prebound listener")
        } else {
            tokio::net::TcpListener::bind(&address).await?
        };
        listeners.push((tcp, encrypted));
    }
    anyhow::ensure!(
        bound.is_none(),
        "prebound listener absent from explicit listen list"
    );
    Ok(listeners)
}

fn prebound_matches(
    actual: Option<std::net::SocketAddr>,
    requested: Option<std::net::SocketAddr>,
) -> bool {
    matches!((actual, requested), (Some(actual), Some(requested))
        if actual == requested || (requested.port() == 0 && actual.ip() == requested.ip()))
}

fn legacy_listener_posture(
    legacy: &str,
    explicit: bool,
    listeners: &[(tokio::net::TcpListener, bool)],
    mesh_addr: &str,
) -> Result<(String, u16, bool)> {
    let address = listeners
        .iter()
        .find(|(_, tls)| !tls)
        .map(|(tcp, _)| tcp.local_addr())
        .transpose()?;
    let listen = if explicit {
        address.map(|a| a.to_string()).unwrap_or_default()
    } else {
        legacy.to_owned()
    };
    let mesh_bound = address.is_some() && bind_is_mesh_addr(&listen, mesh_addr);
    Ok((listen, address.map(|a| a.port()).unwrap_or(0), mesh_bound))
}

async fn serve(
    config: RunConfig,
    bound: Option<tokio::net::TcpListener>,
    ready_tx: oneshot::Sender<()>,
    task_identities: task_identity::TaskIdentities,
) -> Result<()> {
    let RunConfig {
        network,
        #[cfg(test)]
        session_probe,
        unix_socket,
        pending_grants_per_parent,
        listen,
        node,
        mesh_addr,
        mesh_config_path,
        spec_dir,
        admission_mode,
        frame_policy,
    } = config;
    let name_owners = Arc::new(resolve_name_owners(network.as_ref())?);
    let unit_names = unit_names::UnitNames::detect()?;
    tracing::info!(
        event = "frame.policy",
        posture = admission_mode_str(frame_policy),
        admission = admission_mode_str(admission_mode),
        "Inter-node frame policy (startup configuration)"
    );
    anyhow::ensure!(
        pending_grants_per_parent <= 32,
        "noded.pending_grants_per_parent must be at most 32"
    );
    // Validate before listener/readiness or background work. A configured but
    // invalid public release must never fall back to legacy directory discovery.
    let spec_release = crate::spec_release::SpecRelease::from_env()?.map(Arc::new);
    let spec_dir = if spec_release.is_some() {
        None
    } else {
        spec_dir
    };
    let mut mesh_config = if let Some(ref path) = mesh_config_path {
        MeshConfig::load(path)?
    } else {
        MeshConfig::load_default(&node)
    };
    crate::routing::validate_node_name(&mesh_config.node_name, &node)?;
    let etc_roster = Arc::new(mesh_config.peers.clone());
    // SPEC 13 §9a (2-c-1c) — inject this node's d2 admission seed so the bridge
    // prover can sign. `None` (no seed file yet — ceremony Part B) ⇒ the bridge
    // registers without proving (the broker logs `unproven:no-proof`).
    mesh_config.d2_seed = load_d2_seed(&d2_seed_path());

    tracing::info!(
        node = %mesh_config.node_name,
        peers = mesh_config.peers.len(),
        "Mesh config loaded"
    );

    // SPEC 13 1b-c/2-c-0b — load + verify the cached signed inventory against
    // the provisioned genesis key (fail-closed). Emit the §17 authority-plane
    // accept/reject event, then atomically pair the posture with its D1.4 route
    // table so the §7.7 reload watcher can hot-swap one coherent snapshot.
    let initial_posture =
        crate::authority::load_and_verify(&crate::authority::AuthorityPaths::default());
    emit_posture_event(&initial_posture, false, false);
    let (admit_verified, admit_epoch) = match &initial_posture {
        crate::authority::Posture::Verified(a) => (true, a.epoch),
        crate::authority::Posture::Unverified { .. } => (false, 0),
    };
    let mut network = network.unwrap_or_default();
    let remote_identity_mode =
        delivery_identity::configured_mode(&network, admission_mode, frame_policy)?;
    let identity_accounts = (remote_identity_mode != AdmissionMode::Off)
        .then(|| Arc::new(delivery_identity::AccountCache::default()));
    network.discovery_domain = crate::discovery::validate_domain(network.discovery_domain)?;
    validate_configured_legacy_listeners(
        network.legacy_transport.unwrap_or_default(),
        &listen,
        network.listen.as_deref(),
    )?;
    let explicit_listen = network.listen.is_some();
    let tls_configured = network
        .listen
        .as_ref()
        .is_some_and(|entries| entries.iter().any(|entry| entry.tls));
    let tls = if tls_configured {
        Some(Arc::new(crate::tls_ingress::prepare(
            &initial_posture,
            &node,
            &network.tls,
        )?))
    } else {
        None
    };
    let tls_refusals = Arc::new(crate::tls_ingress::Refusals::default());
    let listeners = bind_tcp_listeners(&listen, network.listen.as_deref(), bound).await?;
    let legacy = network.legacy_transport.unwrap_or_default();
    validate_legacy_listeners(
        legacy,
        &listeners
            .iter()
            .map(|(tcp, encrypted)| Ok((tcp.local_addr()?, *encrypted)))
            .collect::<std::io::Result<Vec<_>>>()?,
    )?;
    tracing::info!(
        event = "transport.legacy",
        legacy_transport = if legacy == config::node::LegacyTransport::Allow {
            "allow"
        } else {
            "refuse"
        },
        source = if network.legacy_transport.is_some() {
            "configured"
        } else {
            "default"
        },
        tls_capable = tls.is_some()
    );
    let (listen, listener_port, mesh_bound) =
        legacy_listener_posture(&listen, explicit_listen, &listeners, &mesh_addr)?;
    if admission_mode == AdmissionMode::Enforce && !mesh_bound && !listen.is_empty() {
        tracing::warn!(
            reason = NON_MESH_BIND,
            hint = %mesh_bind_hint(&listen, &mesh_addr),
            "D2 admission will refuse inter-node legacy sessions"
        );
    }
    let mut unix_listener = match unix_socket.as_deref() {
        Some(path) => match crate::native_ingress::bind(path).await {
            Ok(listener) => Some(listener),
            Err(error) => {
                tracing::error!(endpoint = %path.display(), error = %format!("{error:#}"), "native-session unavailable; continuing with TCP only");
                None
            }
        },
        None => None,
    };
    // The expiry timer is part of native profile readiness, not background
    // best-effort work. Drop the socket/guard before advertising on failure.
    let session_timer = if unix_listener.is_some() {
        match session::deadline_timer() {
            Ok(timer) => Some(timer),
            Err(error) => {
                tracing::error!(%error, "native-session expiry timer unavailable; continuing with TCP only");
                unix_listener = None;
                None
            }
        }
    } else {
        None
    };
    // SPEC 13 §9a B1 self-check — is the listener bound to our own WG IP?
    // Start-immutable; computed once and shared with the reload watcher.
    let mut initial_authority = crate::routing::RoutingAuthority::new(
        initial_posture,
        &node,
        &mesh_addr,
        listener_port,
        etc_roster.as_ref(),
    );
    initial_authority.select_config(tls.is_some(), &network);
    initial_authority.discovery_domain = network.discovery_domain.clone();
    initial_authority.discover().await;
    let remote_gate = if remote_identity_mode != AdmissionMode::Off {
        let options = remote_gate::Options::load(&network, |node| {
            configured_transport(&initial_authority, node)
        })?;
        let directory = config::path(config::Dir::Var)
            .join("noded/remote-policy")
            .join(&node);
        let store = allows::Store::open(&directory, &options.allow, |node| {
            configured_transport(&initial_authority, node)
        })?;
        store.maintain(None, |node| {
            inventory_member_deleted(&initial_authority, node)
        })?;
        Some(Arc::new(remote_gate::Gate::new(store, options)))
    } else {
        None
    };
    anyhow::ensure!(
        frame_policy != AdmissionMode::Enforce || admit_verified,
        "frame_policy enforce: no identity source (accepted inventory required)"
    );
    let listener_endpoint_diverged = Arc::new(AtomicBool::new(false));
    emit_listener_endpoint_state(
        &initial_authority,
        &node,
        listener_port,
        &listener_endpoint_diverged,
        false,
    );

    let (mesh_incoming_tx, mesh_incoming_rx) = mpsc::unbounded_channel::<MeshInbound>();
    let d2_seed = mesh_config.d2_seed.clone();
    let mesh = Arc::new(MeshPeers::new(mesh_config, mesh_incoming_tx));
    mesh.set_legacy_transport(legacy);
    mesh.set_count_malformed_verdicts(remote_identity_mode != AdmissionMode::Off);
    mesh.set_advertise_delivery_identity(remote_identity_mode != AdmissionMode::Off)
        .await;
    if let Some(tls) = &tls {
        mesh.set_tls(tls.clone()).await;
    }
    mesh.set_frame_enforce(frame_policy == AdmissionMode::Enforce)
        .await;
    reconcile_transport_authority(&mesh, &initial_authority).await;
    let authority = Arc::new(ArcSwap::from_pointee(initial_authority));

    // SPEC 13 §9a (slice 2-c-1a) — emit the D2 admission posture so the
    // configured mode, the fail-closed-bind self-check, the trust root, and the
    // prover-incapable flag (no d2 seed yet — ceremony Part B) are observable
    // before any challenge is wired. No wire change: 2-c-1a is behaviour-neutral.
    emit_admission_posture_event(
        admission_mode,
        &listen,
        mesh_bound,
        admit_verified,
        d2_seed.is_none(),
        admit_epoch,
        false,
    );

    let registry: Registry = Arc::new(history_projection::HistoryRegistry::new(
        HashMap::new(),
        commands::allowlist(Some(&network))?,
    ));
    let observe = ObserveManager::new();
    observe.spawn_drainer();

    let pending_responses: PendingResponses = Arc::new(PendingResponseTable::new());
    let tap_subscribers: TapSubscribers = Arc::new(RwLock::new(Vec::new()));
    let broker = Arc::new(SubscriptionBroker::with_observe(observe.clone()));

    // Janitor: periodically purge stale topic snapshots past the orphan timeout
    // grace period. See src/_doc/2026-04-10-topic-pubsub-v1.md § 10.3.1.
    //
    // SPEC 12 C10b — janitor also reaps dead-tx subscriptions and may
    // emit `topic.idle` notifications when its sweep drives a topic's
    // count from N>0 to 0. Each `Notification` carries the target
    // peer's `Sender` directly (captured at notification-build time),
    // so we deliver inline without needing the registry.
    let broker_for_janitor = broker.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(JANITOR_INTERVAL);
        interval.tick().await; // skip the immediate first tick
        loop {
            interval.tick().await;
            for notice in broker_for_janitor.janitor_tick().await {
                let _ = notice.target_tx.try_send(notice.wire);
            }
        }
    });

    let started = Instant::now();
    let started_at = datetime::Utc::now().to_rfc3339_opts(datetime::SecondsFormat::Secs, true);
    let log_level = std::env::var("RUST_LOG").unwrap_or_else(|_| "mix_noded=info".to_string());

    let spec_dir_arc = spec_dir.map(Arc::new);
    let change_bus = crate::props::ChangeBus::new(broker.clone());

    let state = AppState {
        name_owners,
        unit_names,
        peer_pidfd: None,
        #[cfg(test)]
        assert_legacy_promotion: false,
        task_identities,
        tls,
        tls_peer: None,
        tls_refusals,
        reload_to_drop_ms: Default::default(),
        d2_seed,
        peer_context: Default::default(),
        identity_accounts,
        remote_identity_mode,
        remote_gate,
        remote_config: network.extra.get("remote").cloned().map(Arc::new),
        origin_account: None,
        identity_connection: None,
        manifest_channel: None,
        session_admission: SessionAdmission::default(),
        sessions: Arc::new(tokio::sync::Mutex::new(
            session::Sessions::with_grant_limit(pending_grants_per_parent),
        )),
        protected_responses: Default::default(),
        broker_epoch: HexBytes(rand::random()),
        principal: None,
        native_session_endpoint: unix_listener
            .as_ref()
            .map(|(_, guard)| guard.endpoint().to_owned()),
        registry,
        pending_responses,
        tap_subscribers,
        observe,
        mesh,
        node_name: node.clone(),
        broker: broker.clone(),
        bind: listen.to_string(),
        log_level,
        started_at: started_at.clone(),
        started,
        spec_dir: spec_dir_arc.clone(),
        spec_release,
        change_bus: change_bus.clone(),
        authority: authority.clone(),
        delivery_fence: Arc::new(std::sync::RwLock::new(())),
        etc_roster,
        mesh_addr,
        listener_port,
        listener_endpoint_diverged,
        admission_mode,
        frame_policy,
        mesh_bound,
        challenge_table: Arc::new(crate::admission::ChallengeTable::new()),
        manifest_budgets: Default::default(),
        live_sessions: Arc::new(RwLock::new(HashMap::new())),
    };
    state.observe.set_projector(history_projection::Projector {
        registry: state.registry.clone(),
        authority: state.authority.clone(),
        node: state.node_name.clone(),
    });
    broker.set_native_sessions(state.sessions.clone());
    let _session_maintenance = session_timer.map(|timer| {
        session::spawn_maintenance(state.registry.clone(), state.sessions.clone(), timer)
    });
    #[cfg(test)]
    if let Some(probe) = session_probe {
        let _ = probe.send(state.sessions.clone());
    }

    // Seed the change bus with the L1 snapshot so the first mutation
    // produces a diff against real state, not against `None`. Also seed
    // the retained `world.noded` topic so the first subscriber to attach
    // (even before any mutation) receives a snapshot.
    let initial = collect_props(&state).await;
    change_bus.seed(&initial).await;
    change_bus.publish_world_unchecked(&initial).await;

    tokio::spawn(mesh_incoming_loop(mesh_incoming_rx, state.clone()));
    if state.remote_gate.is_some() {
        tokio::spawn(remote_allow_maintenance(state.clone()));
    }

    // Share the one-second window with the retained world snapshot drainer.
    let props_state = state.clone();
    tokio::spawn(async move {
        let mut last = tokio::time::Instant::now();
        loop {
            tokio::time::sleep_until(last + Duration::from_secs(1)).await;
            let now = tokio::time::Instant::now();
            let changed = props_state.change_bus.sample_activity(now - last).await;
            last = now;
            props_state.change_bus.drain_pending().await;
            if changed {
                let snapshot = collect_props(&props_state).await;
                props_state.change_bus.publish_world(&snapshot).await;
            }
        }
    });

    // Reconcile exact-key transport generations on every accepted reload,
    // independently of frame and registration postures.
    spawn_inventory_reload_watcher(state.clone());

    // SPEC 07 §5.2 — seed `world.specs.<n>` retained topics at startup.
    if let Some(dir) = spec_dir_arc.as_deref() {
        seed_world_specs(&broker, dir).await;
    }

    let mut servers: Vec<ListenerFuture> = Vec::new();
    for (tcp, encrypted) in listeners {
        tracing::info!(node = %node, "Broker listening on {}://{}", if encrypted { "wss" } else { "ws" }, tcp.local_addr()?);
        if encrypted {
            let tls = state.tls.as_ref().expect("TLS startup validated");
            let listener = crate::tls_ingress::TlsListener::new(
                tcp,
                tls,
                &network.tls,
                state.tls_refusals.clone(),
            )?;
            let app = Router::new()
                .route("/ws", axum::routing::get(tls_ws_handler))
                .with_state(state.clone());
            servers.push(Box::pin(async move {
                axum::serve(
                    listener,
                    app.into_make_service_with_connect_info::<crate::tls_ingress::TlsPeer>(),
                )
                .await
            }));
        } else {
            let tcp = axum::serve::ListenerExt::tap_io(tcp, |tcp| {
                if let Err(error) = tcp.set_nodelay(true) {
                    tracing::debug!(%error, "TCP_NODELAY not set on an accepted socket");
                }
            });
            let app = Router::new()
                .route("/ws", axum::routing::get(ws_handler))
                .with_state(state.clone());
            servers.push(Box::pin(async move {
                axum::serve(
                    tcp,
                    app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
                )
                .await
            }));
        }
    }
    if let Some((listener, guard)) = unix_listener {
        let app = Router::new()
            .route("/ws", axum::routing::get(unix_ws_handler))
            .with_state(state);
        servers.push(Box::pin(async move {
            let _guard = guard;
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<crate::native_ingress::UnixPeer>(),
            )
            .await
        }));
    }
    let _ = ready_tx.send(());
    futures_util::future::try_join_all(servers).await?;

    Ok(())
}

/// SPEC 07 §5.2 — at startup, scan `_spec/` and publish each chapter as a
/// retained `world.specs.NN` topic. Frontmatter scalars become headers,
/// the prose is the body. File-watch is deferred (out of scope per plan).
async fn seed_world_specs(broker: &Arc<SubscriptionBroker>, spec_dir: &std::path::Path) {
    let chapters = crate::spec::available_chapters(spec_dir);
    if chapters.is_empty() {
        tracing::warn!(
            ?spec_dir,
            "No spec chapters found; world.specs.* not seeded"
        );
        return;
    }
    // Broker-internal publisher: synthesize an outbound channel and absorb it.
    // The broker stores `last_publisher_tx` for `topic.idle` push-back, but
    // the broker itself never disconnects, so the channel just discards.
    let (sink_tx, mut sink_rx) = mpsc::channel::<String>(8);
    tokio::spawn(async move {
        while sink_rx.recv().await.is_some() {
            // discard
        }
    });

    let mut seeded = 0usize;
    for n in &chapters {
        let path = match crate::spec::find_chapter(spec_dir, *n) {
            Some(p) => p,
            None => continue,
        };
        let msg = match crate::spec::load_spec_file(&path) {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!(?path, error = %e, "spec load failed; skipping");
                continue;
            }
        };
        let topic = format!("world.specs.{:02}", n);
        let wire = msg.to_wire();
        match broker
            .publish(&topic, &wire, "noded", sink_tx.clone(), true)
            .await
        {
            Ok((_, _, notices)) => {
                // SPEC 12 C10b — propagate any dead-tx-pair idle notices.
                for n in notices {
                    let _ = n.target_tx.try_send(n.wire);
                }
                seeded += 1;
            }
            Err(e) => {
                tracing::warn!(topic = %topic, error = ?e, "spec topic publish failed");
            }
        }
    }
    tracing::info!(
        seeded,
        total = chapters.len(),
        "world.specs.* retained topics"
    );
}

// ── WebSocket handler ──

/// Emit the §17 authority-plane accept/reject event for a posture. Shared by
/// startup (§7.1) and reload (§7.7) so both speak one event shape. `reload`
/// flags the reload path; `kept_last_good` marks a rejected reload that was
/// NOT applied (the don't-downgrade case).
fn emit_posture_event(posture: &crate::authority::Posture, reload: bool, kept_last_good: bool) {
    match posture {
        crate::authority::Posture::Verified(a) => tracing::info!(
            event = "inventory.accepted",
            epoch = a.epoch,
            recovery_generation = a.recovery_generation,
            via_recovery = a.via_recovery,
            hash = %a.hash,
            members = a.members.len(),
            verified_by = ?a.verified_by,
            reload = reload,
            "signed inventory accepted as trust root (§7.1/§7.7)"
        ),
        crate::authority::Posture::Unverified { reason } => tracing::warn!(
            event = "inventory.rejected",
            reason = %reason,
            reload = reload,
            kept_last_good = kept_last_good,
            "no verified trust root from this load — fail-closed authority posture (§7.7)"
        ),
    }
}

/// Emit the structured §9 listener/signed-self endpoint consistency state.
/// The listener is start-immutable; this is a truthful state transition event,
/// not an implicit promise to rebind it during reload.
fn emit_listener_endpoint_state(
    authority: &crate::routing::RoutingAuthority,
    node: &str,
    listener_port: u16,
    diverged: &AtomicBool,
    reload: bool,
) {
    let Some(signed_port) = authority.signed_self_noded_port() else {
        return;
    };
    if signed_port != listener_port {
        diverged.store(true, Ordering::Release);
        tracing::warn!(
            event = "listener.endpoint_diverged",
            node,
            signed_noded_port = signed_port,
            listener_noded_port = listener_port,
            epoch = authority.revision().epoch,
            reload,
            "signed self endpoint differs from the bound listener; routing remains enabled"
        );
    } else if diverged.swap(false, Ordering::AcqRel) {
        tracing::info!(
            event = "listener.endpoint_converged",
            node,
            signed_noded_port = signed_port,
            listener_noded_port = listener_port,
            epoch = authority.revision().epoch,
            reload,
            "signed self endpoint has converged with the bound listener"
        );
    }
}

/// The §9a runtime read contract for this node's d2 admission seed.
fn d2_seed_path() -> std::path::PathBuf {
    config::path(config::Dir::Etc).join("noded/d2.seed")
}

/// The outcome of reading the d2 admission seed file (SPEC 13 §9a, 2-c-2a). The
/// point of the type is to distinguish the **normal** pre-ceremony "absent"
/// state from a **present-but-unreadable** file — the misconfiguration that
/// silently disabled proving until the observe-flip surfaced it (a root-only
/// `0600` seed is unreadable by the unprivileged `noded` user). Absent
/// is silent; unreadable/malformed are LOUD.
#[derive(PartialEq, Eq)]
enum SeedRead {
    Loaded(mesh::seed::D2Seed),
    /// `NotFound` — the seed has not been provisioned yet (ceremony Part B).
    Absent,
    /// Present but not readable (e.g. `PermissionDenied`). Carries the io
    /// error detail for the warning, including descriptor-policy refusals.
    Unreadable(String),
    /// Readable but not a base64 32-byte seed.
    Malformed,
}

impl std::fmt::Debug for SeedRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Loaded(_) => f.write_str("Loaded(<redacted>)"),
            Self::Absent => f.write_str("Absent"),
            Self::Unreadable(kind) => f.debug_tuple("Unreadable").field(kind).finish(),
            Self::Malformed => f.write_str("Malformed"),
        }
    }
}

/// Pure classifier (testable without root or the filesystem): map a read result
/// to a [`SeedRead`]. `NotFound` → `Absent` (silent, normal pre-ceremony); any
/// other IO error (notably `PermissionDenied`) → `Unreadable` (loud); a
/// readable-but-non-base64-32 body → `Malformed` (loud).
fn classify_seed_read(raw: std::io::Result<Option<zeroize::Zeroizing<Vec<u8>>>>) -> SeedRead {
    match raw {
        Ok(Some(source)) => {
            let Ok(text) = std::str::from_utf8(&source) else {
                return SeedRead::Malformed;
            };
            // Both successful and partially decoded error bytes belong to this
            // erasing buffer. base64 never allocates a secret output Vec.
            let mut decoded = zeroize::Zeroizing::new([0; 33]);
            match base64::engine::general_purpose::STANDARD
                .decode_slice(text.trim(), decoded.as_mut())
            {
                Ok(32) => {
                    let mut seed = zeroize::Zeroizing::new([0; 32]);
                    seed.copy_from_slice(&decoded[..32]);
                    SeedRead::Loaded(mesh::seed::D2Seed::new(*seed))
                }
                _ => SeedRead::Malformed,
            }
        }
        Ok(None) => SeedRead::Malformed,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => SeedRead::Absent,
        Err(e) => SeedRead::Unreadable(e.to_string()),
    }
}

fn read_d2_seed(path: &std::path::Path) -> std::io::Result<Option<zeroize::Zeroizing<Vec<u8>>>> {
    read_d2_seed_with(path, |path, mode, owner| {
        tracing::warn!(
            path = %path.display(), mode = format_args!("{mode:o}"), owner,
            "INSECURE d2 seed permissions or owner; expected root:noded 0640; loading during rollout"
        );
    })
}

/// Report descriptor-policy findings independently of tracing's global filters.
fn read_d2_seed_with(
    path: &std::path::Path,
    on_insecure: impl FnOnce(&std::path::Path, u32, u32),
) -> std::io::Result<Option<zeroize::Zeroizing<Vec<u8>>>> {
    let mut opened = mesh::seed::open_seed(path).map_err(|error| match error {
        mesh::seed::SeedFileError::Io(error) => error,
        other => std::io::Error::other(other),
    })?;
    // Rollout policy: warn once per load, but continue with this same fd.
    if !opened.secure {
        on_insecure(path, opened.mode, opened.owner);
    }
    opened.read_bounded(128)
}

/// Read this node's `kind:"d2"` admission seed (SPEC 13 §9a, slice 2-c-1) —
/// base64 32-byte at `mix:etc/noded/d2.seed`. The corrected perms are
/// **`root:noded 0640`** (NOT root-only `0600`): noded runs as the
/// unprivileged `noded` user, so a root-only seed is unreadable and the
/// node is silently prover-incapable. Returns `None` on missing/unreadable/
/// malformed: the node then cannot PROVE itself to a peer (the prover-incapable
/// state), which is NOT an error — the seed is provisioned by the d2 key
/// ceremony Part B, which may not have run. Distinct from the wg key (D0/D2
/// decoupling). **2-c-2a:** a present-but-unreadable seed is now LOUD (a
/// `tracing::warn!` naming the fix) instead of a silent `None`, closing the
/// legibility gap that hid the perms bug.
fn load_d2_seed(path: &std::path::Path) -> Option<mesh::seed::D2Seed> {
    match classify_seed_read(read_d2_seed(path)) {
        SeedRead::Loaded(seed) => Some(seed),
        // Normal pre-ceremony state — the seed simply isn't provisioned yet.
        SeedRead::Absent => None,
        SeedRead::Malformed => {
            tracing::warn!(
                path = %path.display(),
                "d2 admission seed present but malformed (expected base64 32-byte) — node cannot prove itself (§9a)"
            );
            None
        }
        SeedRead::Unreadable(kind) => {
            tracing::warn!(
                path = %path.display(),
                error = %kind,
                "d2 admission seed present but UNREADABLE — noded runs as the unprivileged noded user; the seed must be root:noded 0640 (§9a). Node is prover-incapable until fixed."
            );
            None
        }
    }
}

/// SPEC 13 §9a fail-closed bind (B1 self-check). The legacy listen IP must
/// equal this node's configured `mesh_addr`. Wildcard binds and unparseable
/// addresses fail closed.
fn bind_is_mesh_addr(bind: &str, mesh_addr: &str) -> bool {
    let bind_ip = match bind.parse::<std::net::SocketAddr>() {
        Ok(addr) => addr.ip(),
        Err(_) => return false,
    };
    if bind_ip.is_unspecified() {
        return false;
    }
    match mesh_addr.parse::<std::net::IpAddr>() {
        Ok(mesh_ip) => bind_ip == mesh_ip,
        Err(_) => false,
    }
}

const NON_MESH_BIND: &str = "non-mesh-bind";

fn mesh_bind_hint(bind: &str, mesh_addr: &str) -> String {
    format!(
        "Legacy TCP listen address {bind:?} and configured mesh address {mesh_addr:?} must match by IP. \
         Set node.conf.mix mesh_addr to the listen IP if it is this node's mesh IP, \
         or listen on the configured mesh address."
    )
}

fn admission_mode_str(m: AdmissionMode) -> &'static str {
    match m {
        AdmissionMode::Off => "off",
        AdmissionMode::Observe => "observe",
        AdmissionMode::Enforce => "enforce",
    }
}

/// SPEC 13 §9a fail-closed predicate (2-c-2b). Under `enforce`, check the
/// verified trust root before the mesh-address bind and return the §17 reason
/// that refuses every inter-node legacy session. Off and observe return `None`.
fn enforce_refuses_all(
    configured: AdmissionMode,
    mesh_bound: bool,
    verified: bool,
) -> Option<&'static str> {
    if configured != AdmissionMode::Enforce {
        return None;
    }
    if !verified {
        return Some("no-verified-trust-root");
    }
    if !mesh_bound {
        return Some(NON_MESH_BIND);
    }
    None
}

/// Effective posture + reason from the configured mode and the two §9a
/// fail-closed conditions. `off`/`observe` are unaffected (observe never
/// refuses); `enforce` degrades to `refuse-all` when the node cannot hold the
/// trust boundary (no verified trust root, or a legacy bind that fails the
/// mesh-address check).
fn admission_effective(
    configured: AdmissionMode,
    mesh_bound: bool,
    verified: bool,
) -> (&'static str, &'static str) {
    match configured {
        AdmissionMode::Off => ("off", ""),
        AdmissionMode::Observe => ("observe", ""),
        AdmissionMode::Enforce => match enforce_refuses_all(configured, mesh_bound, verified) {
            Some(reason) => ("refuse-all", reason),
            None => ("enforce", ""),
        },
    }
}

/// The register-time enforce decision (SPEC 13 §9a, 2-c-2b) for one
/// `noded.register` under `mesh.admission=enforce`. Pure over its inputs so the
/// entire security matrix is unit-testable — a loopback test client would
/// otherwise always classify same-node and never exercise the gated path.
#[derive(Debug, PartialEq, Eq)]
enum RegisterGate {
    /// Same-node origin (local citizen) — proceed, emit no admission event.
    Ungated,
    /// Inter-node with a proof bound to the registered identity — emit
    /// `admission.admitted` and proceed. Carries the PROVEN node name.
    Admit(String),
    /// Inter-node, refused — emit `admission.refused`; send rc=10; do NOT
    /// register. `synth_observed` requests a synthetic `admission.observed` to
    /// cover a session that never answered (only set when no admit response was
    /// processed, since `process_admit_response` already emitted one otherwise —
    /// avoids a double observed).
    Refuse {
        detail: &'static str,
        source_node: String,
        synth_observed: bool,
    },
}

/// The pure §9a register-time enforce gate (2-c-2b). Order: same-node → ungated;
/// then inter-node fail-closed ([`enforce_refuses_all`]); then the
/// identity-binding check — a plain service name (no `bridge-` prefix) is a
/// remote dodge (§4 → `no-proof`), else the registered `bridge-<node>` identity
/// MUST equal the PROVEN one (closing prove-as-X / register-as-Y). Detail
/// vocabulary is the ratified §17 set only.
#[allow(clippy::too_many_arguments)]
fn register_gate_decision(
    local_unix: bool,
    _bind: &str,
    configured: AdmissionMode,
    mesh_bound: bool,
    verified: bool,
    from: &str,
    adm: &SessionAdmission,
) -> RegisterGate {
    // Off/observe never reach the gate (the caller guards on Enforce), but be
    // explicit: only enforce gates.
    if configured != AdmissionMode::Enforce {
        return RegisterGate::Ungated;
    }
    // §4 same-node citizens are ungated (a service has no d2 identity).
    if local_unix {
        return RegisterGate::Ungated;
    }
    // Inter-node → gated. Emit the synthetic observed only when no admit
    // response was processed (else process_admit_response already emitted one).
    let synth = !adm.response_seen;
    let claimed = from.strip_prefix("bridge-");
    // source_node for the §17 events: the claimed bare name, else the raw from.
    let source_node = claimed.unwrap_or(from).to_string();

    // Apply the fail-closed checks before checking the claimed identity.
    if let Some(reason) = enforce_refuses_all(configured, mesh_bound, verified) {
        return RegisterGate::Refuse {
            detail: reason,
            source_node,
            synth_observed: synth,
        };
    }

    match claimed {
        // A remote peer registering a PLAIN service name to dodge the gate (§4).
        None => RegisterGate::Refuse {
            detail: "no-proof",
            source_node,
            synth_observed: synth,
        },
        // The registered identity matches the PROVEN one → admit.
        Some(c) if adm.admitted_node.as_deref() == Some(c) => RegisterGate::Admit(c.to_string()),
        // No admit response was ever processed → no-proof.
        Some(_) if !adm.response_seen => RegisterGate::Refuse {
            detail: "no-proof",
            source_node,
            synth_observed: synth,
        },
        // A response proved a DIFFERENT member (prove-as-X / register-as-Y — the
        // Codex BLOCKER the identity-binding closes).
        Some(_) if adm.admitted_node.is_some() => RegisterGate::Refuse {
            detail: "name-mismatch",
            source_node,
            synth_observed: synth,
        },
        // A response was seen and would-refused — surface its real reason.
        Some(_) => RegisterGate::Refuse {
            detail: adm.last_detail.unwrap_or("no-proof"),
            source_node,
            synth_observed: synth,
        },
    }
}

/// Emit the §17 `admission.posture` authority-plane event — the operator's
/// single source of truth for "is this node challenging, refusing, or
/// prover-blocked, and why" (SPEC 13 §9a/§17). `prover_incapable` = the node
/// cannot prove ITSELF to a peer (no d2 seed) — distinct from its verifier role,
/// which runs regardless of the seed.
#[allow(clippy::too_many_arguments)]
fn emit_admission_posture_event(
    configured: AdmissionMode,
    bind: &str,
    mesh_bound: bool,
    verified: bool,
    prover_incapable: bool,
    epoch: u64,
    reload: bool,
) {
    let (effective, reason) = admission_effective(configured, mesh_bound, verified);
    tracing::info!(
        event = "admission.posture",
        configured = admission_mode_str(configured),
        effective = effective,
        reason = reason,
        bind = %bind,
        mesh_bound = mesh_bound,
        trust_root = if verified { "verified" } else { "unverified" },
        prover_incapable = prover_incapable,
        epoch = epoch,
        reload = reload,
        "D2 admission posture (§9a)"
    );
}

/// Emit the §17 `admission.observed` verdict for one session (SPEC 13 §9a,
/// 2-c-1b). OBSERVE-only — the verdict is logged, never enforced. `source_node`
/// is the CLAIMED (cryptographically unverified on a `would-refuse`) name;
/// `canon_digest` lets an operator tell a transcript-divergence bug (uniform
/// bad-credential-signature with a stable digest) from "no d2 keys yet".
#[allow(clippy::too_many_arguments)]
fn emit_admission_observed(
    state: &AppState,
    verdict: &str,
    detail: &str,
    source_node: &str,
    source_ip: &str,
    session_id: &str,
    epoch: u64,
    canon_digest: &str,
) {
    tracing::info!(
        event = "admission.observed",
        verdict = verdict,
        detail = detail,
        source_node = source_node,
        source_ip = source_ip,
        session_id = session_id,
        posture = admission_mode_str(state.admission_mode),
        epoch = epoch,
        canon_digest = canon_digest,
        "D2 admission verdict (observe; §9a)"
    );
}

/// Emit the §17 `admission.admitted` event (SPEC 13 §9a, 2-c-2b) — the positive
/// audit trail for an ENFORCE accept. Unlike `admission.observed`, `source_node`
/// here is the cryptographically PROVEN member name (bound to the registered
/// `bridge-<node>` identity).
fn emit_admission_admitted(
    state: &AppState,
    source_node: &str,
    source_ip: &str,
    epoch: u64,
    session_id: &str,
) {
    tracing::info!(
        event = "admission.admitted",
        source_node = source_node,
        source_ip = source_ip,
        session_id = session_id,
        posture = admission_mode_str(state.admission_mode),
        epoch = epoch,
        "D2 admission admitted (enforce; §9a)"
    );
}

/// Emit the §17 `admission.refused` event (SPEC 13 §9a, 2-c-2b/2-c-2c). `detail`
/// carries the reason code and `hint` explains how to fix a mesh bind failure.
/// `source_node` is the CLAIMED (unverified) name —
/// `source_ip` is the trustworthy correlator. `reload=true` marks a teardown of
/// an already-admitted session whose member was revoked on inventory reload
/// (2-c-2c, §5.5); `reload=false` is a register-time refusal (2-c-2b).
#[allow(clippy::too_many_arguments)]
fn emit_admission_refused(
    state: &AppState,
    detail: &str,
    source_node: &str,
    source_ip: &str,
    epoch: u64,
    session_id: &str,
    reload: bool,
) {
    let hint = (detail == NON_MESH_BIND).then(|| mesh_bind_hint(&state.bind, &state.mesh_addr));
    tracing::info!(
        event = "admission.refused",
        detail = detail,
        hint = hint.as_deref(),
        source_node = source_node,
        source_ip = source_ip,
        session_id = session_id,
        posture = admission_mode_str(state.admission_mode),
        epoch = epoch,
        reload = reload,
        "D2 admission refused (enforce; §9a)"
    );
}

/// SPEC 13 §9a (2-c-1b/2-c-2b) — handle a `noded.admit.response`: verify the id
/// answers THIS socket's challenge, take the single-use outstanding challenge,
/// reconstruct the transcript from its stored raw bytes and the response wire,
/// run `admit()` against the claimed member from the SAME authority snapshot, and
/// emit the §17 `admission.observed` verdict. ALWAYS emits the observed event and
/// returns the [`AdmitOutcome`] the caller folds into the per-session record
/// (2-c-2b) — `None` only for an uncorrelatable (no-id) frame, which is ignored.
/// This still never refuses the session itself; the enforce refusal is applied at
/// the register-time gate from the folded record.
async fn process_admit_response(
    state: &AppState,
    msg: &BusMessage,
    session_id: &str,
    source_ip: &str,
    own_challenge_id: Option<&str>,
) -> Option<AdmitOutcome> {
    let id = match msg.get("id") {
        // A `noded.admit.response` with no `id` is uncorrelatable garbage —
        // ignore it silently (HEAD behaviour), touching neither the verdict
        // stream nor the per-session record.
        None => return None,
        Some(i) => i.to_string(),
    };
    // Defence-in-depth: a response MUST answer the challenge issued on ITS OWN
    // socket, not some other session's. The challenge table is keyed by the Bus
    // `id` globally; without this bind, a response quoting another socket's id
    // would `take` that entry and populate THIS session's record from it. The
    // crypto still requires the member's d2 signature over the stored nonce, so
    // this is not the sole defence — but it keeps the "prove against your own
    // challenge" invariant from resting on the no-relay assumption. A mismatch
    // (incl. no challenge issued on this socket) is stale-or-replayed.
    if own_challenge_id != Some(id.as_str()) {
        emit_admission_observed(
            state,
            "would-refuse",
            "stale-or-replayed-challenge",
            "?",
            source_ip,
            session_id,
            0,
            "",
        );
        return Some(AdmitOutcome::Refuse("stale-or-replayed-challenge"));
    }
    // Single-use: take the challenge (also the replay / no-entry defence).
    let challenge = match state.challenge_table.take(&id).await {
        Some(c) => c,
        None => {
            emit_admission_observed(
                state,
                "would-refuse",
                "stale-or-replayed-challenge",
                "?",
                source_ip,
                session_id,
                0,
                "",
            );
            return Some(AdmitOutcome::Refuse("stale-or-replayed-challenge"));
        }
    };
    // One authority snapshot for mesh / epoch / member (design §5.4).
    let snap = state.authority.load();
    let a = match &snap.posture {
        crate::authority::Posture::Verified(a) => a,
        crate::authority::Posture::Unverified { .. } => {
            emit_admission_observed(
                state,
                "would-refuse",
                "no-verified-trust-root",
                "?",
                source_ip,
                session_id,
                0,
                "",
            );
            return Some(AdmitOutcome::Refuse("no-verified-trust-root"));
        }
    };
    let body: serde_json::Value =
        serde_json::from_str(&msg.body).unwrap_or(serde_json::Value::Null);
    let proof = match crate::admission::reconstruct_bound_proof(
        &challenge,
        &body,
        &a.mesh,
        &state.node_name,
        state.tls_peer.as_ref().map(|p| &p.binding),
    ) {
        Ok(p) => p,
        Err(e) => {
            emit_admission_observed(
                state,
                "would-refuse",
                e.detail(),
                "?",
                source_ip,
                session_id,
                a.epoch,
                "",
            );
            return Some(AdmitOutcome::Refuse(e.detail()));
        }
    };
    let digest = crate::admission::canon_digest(&proof.transcript);
    let identity = snap.keys.prove(&proof.transcript, &proof.signature);
    if state
        .tls_peer
        .as_ref()
        .is_some_and(|peer| peer.member.member != proof.claimed_source_node)
    {
        return Some(AdmitOutcome::Refuse("tls-d2-member-mismatch"));
    }
    let (verdict, detail) = match a.members_full.get(&proof.claimed_source_node) {
        None => ("would-refuse", "no-current-d2-credential"),
        Some(member) => {
            match mesh_trust::admission::admit(member, &proof.transcript, &proof.signature, a.epoch)
            {
                Ok(()) if identity.is_some() => ("would-admit", ""),
                Ok(()) => ("would-refuse", "no-current-d2-credential"),
                Err(e) => ("would-refuse", crate::admission::verdict_detail(&e)),
            }
        }
    };
    emit_admission_observed(
        state,
        verdict,
        detail,
        &proof.claimed_source_node,
        source_ip,
        session_id,
        a.epoch,
        &digest,
    );
    Some(if verdict == "would-admit" {
        match identity {
            Some(identity) => AdmitOutcome::Admit(
                proof.claimed_source_node,
                identity,
                state.remote_identity_mode != AdmissionMode::Off
                    && body
                        .get(DELIVERY_IDENTITY_ADVERTISEMENT)
                        .and_then(serde_json::Value::as_u64)
                        == Some(u64::from(DELIVERY_IDENTITY_VERSION)),
            ),
            None => AdmitOutcome::Refuse("no-current-d2-credential"),
        }
    } else {
        AdmitOutcome::Refuse(detail)
    })
}

/// The §7.7 don't-downgrade rule: a freshly-loaded `Unverified` posture MUST
/// NOT replace a live `Verified` one — a bad/partial push keeps last-known-good.
/// Every other transition (a verified advance, or recovering from Unverified)
/// is applied.
fn reload_keeps_last_good(
    new: &crate::authority::Posture,
    current: &crate::authority::Posture,
) -> bool {
    matches!(new, crate::authority::Posture::Unverified { .. })
        && matches!(current, crate::authority::Posture::Verified(_))
}

/// SPEC 13 §7.7 (slice 2-c-0b) — watch the local `inventory.signed` cache and
/// hot-reload the authority posture + route table on change, reusing the SAME
/// [`crate::authority::load_and_verify`] (no second verify path) and **never
/// downgrading** a `Verified` posture to `Unverified` on a bad/partial push.
/// Outbound transports are reconciled before publication; inbound exact-key
/// teardown follows it in every posture. Watch failures are non-fatal: the node keeps
/// the start-time posture and logs a warning. **Known limitation:** if the
/// watched parent dir is *removed and recreated*, the inotify watch is not
/// re-established and reload goes quiet until the daemon restarts (the error is
/// logged). `mix:var/noded` is stable system state, so this is an
/// operational anomaly, not a steady-state concern; the file being replaced
/// in place (the `install`/scp writer) is handled by watching the dir.
fn spawn_inventory_reload_watcher(state: AppState) {
    use notify::{EventKind, RecursiveMode, Watcher};

    let paths = crate::authority::AuthorityPaths::default();
    let Some(dir) = paths.signed.parent().map(|p| p.to_path_buf()) else {
        tracing::warn!("inventory.signed has no parent dir; reload watcher disabled");
        return;
    };
    // The cache filename, to filter dir events down to OUR file.
    let target = paths.signed.file_name().map(|n| n.to_os_string());

    // notify runs its callback on its own (sync) thread; bridge a coalesced
    // unit signal to the async task (we re-read `paths` on fire, so the event
    // payload is not needed). The unbounded tokio sender is safe to call from
    // the non-runtime watcher thread.
    let (sig_tx, mut sig_rx) = mpsc::unbounded_channel::<()>();
    let target_cb = target.clone();
    let mut watcher = match notify::recommended_watcher(
        move |res: notify::Result<notify::Event>| {
            let ev = match res {
                Ok(ev) => ev,
                // Surface a watch error (incl. the kernel dropping the watch if the
                // parent dir is removed) rather than swallow it — reload may be
                // degraded until the daemon restarts.
                Err(e) => {
                    tracing::warn!(error = %e, "inventory reload watch error — reload may be degraded until restart");
                    return;
                }
            };
            // The `install`/scp writer produces Create/Modify on the target name; a
            // future temp+rename writer produces a Create of the same name in the
            // dir. Other kinds (access/remove) are ignored. We watch the PARENT dir
            // so an inode-replacing writer is still caught.
            let touches_target = match &target_cb {
                Some(t) => ev
                    .paths
                    .iter()
                    .any(|p| p.file_name() == Some(t.as_os_str())),
                None => true,
            };
            if touches_target && matches!(ev.kind, EventKind::Create(_) | EventKind::Modify(_)) {
                let _ = sig_tx.send(());
            }
        },
    ) {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!(error = %e, "inventory reload watcher init failed; reload disabled");
            return;
        }
    };
    if let Err(e) = watcher.watch(&dir, RecursiveMode::NonRecursive) {
        tracing::warn!(dir = %dir.display(), error = %e, "inventory reload watch failed; reload disabled");
        return;
    }

    tokio::spawn(async move {
        // Hold the watcher for the task's life (dropping it stops watching).
        let _watcher = watcher;
        while sig_rx.recv().await.is_some() {
            // Debounce: coalesce the create+modify+chmod burst AND let an
            // in-place write finish before we read (half-write protection — a
            // truncated read fails closed to Unverified and is kept-last-good
            // anyway, so this is belt-and-braces).
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            while sig_rx.try_recv().is_ok() {}

            apply_observed_inventory_reload(&state, crate::authority::load_and_verify(&paths))
                .await;
        }
    });
}

/// Only verified authority enables reverse proof; unverified routing stays legacy.
async fn reconcile_transport_authority(
    mesh: &MeshPeers,
    authority: &crate::routing::RoutingAuthority,
) -> ReconcileReport {
    let keys = match &authority.posture {
        crate::authority::Posture::Verified(a) => Some((authority.keys.clone(), a.mesh.clone())),
        _ => None,
    };
    mesh.reconcile_selected(
        authority
            .routes
            .peers()
            .cloned()
            .map(|p| {
                let candidates = p.dial_candidates();
                (p.into_peer(), candidates)
            })
            .collect(),
        authority.revision(),
        keys,
        authority.tls_keys.clone(),
    )
    .await
}

const RELOAD_TEARDOWN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Observation only: expiry must never roll back the applied authority.
async fn observe_reload_teardown(
    closing: Vec<mpsc::Sender<String>>,
    outbound: Vec<mesh::peer::TeardownWatch>,
    deadline: tokio::time::Instant,
) -> (usize, usize) {
    let mut inbound_unsettled = 0;
    let mut outbound_unsettled = 0;
    for tx in closing {
        if tokio::time::timeout_at(deadline, tx.closed())
            .await
            .is_err()
        {
            inbound_unsettled += 1;
        }
    }
    for transport in outbound {
        if tokio::time::timeout_at(deadline, transport.wait_if_retired())
            .await
            .is_err()
        {
            outbound_unsettled += 1;
        }
    }
    if inbound_unsettled + outbound_unsettled > 0 {
        tracing::warn!(
            inbound_unsettled,
            outbound_unsettled,
            "Reload teardown observation timed out; authority remains applied"
        );
    }
    (inbound_unsettled, outbound_unsettled)
}

/// Measure accepted reload application, excluding debounce and rejected loads.
/// Keep this wrapper separate from the authority transaction owned by PR 4a.
async fn apply_observed_inventory_reload(state: &AppState, new: crate::authority::Posture) {
    let verified = matches!(new, crate::authority::Posture::Verified(_));
    let previous = state.authority.load_full();
    let started = Instant::now();
    let deadline = tokio::time::Instant::now() + RELOAD_TEARDOWN_TIMEOUT;
    let before = if state.tls.is_some() {
        state.live_sessions.read().await.clone()
    } else {
        Default::default()
    };
    let outbound = state.mesh.teardown_watches().await;
    apply_inventory_reload(state, new).await;
    if verified && !Arc::ptr_eq(&previous, &state.authority.load_full()) {
        let after = state.live_sessions.read().await;
        let closing: Vec<_> = before
            .into_iter()
            .filter(|(id, _)| !after.contains_key(id))
            .map(|(_, s)| s.tx)
            .collect();
        drop(after);
        observe_reload_teardown(closing, outbound, deadline).await;
        *state
            .reload_to_drop_ms
            .lock()
            .expect("reload metric poisoned") =
            Some(started.elapsed().as_millis().min(u64::MAX as u128) as u64);
    }
}

/// Apply one verified reload as a transport-and-authority transaction. The
/// transport fence precedes authority publication; inbound enforce teardown
/// completes before the §17 applied events make the new state externally
/// legible. A kept-last-good load returns before touching transport state.
async fn apply_inventory_reload(state: &AppState, new: crate::authority::Posture) {
    // Compare, reconcile and publish against one accepted snapshot: concurrent
    // reloads must never validate against an authority another reload replaces.
    static RELOAD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _reload = RELOAD.lock().await;
    let current = state.authority.load();
    if let (
        crate::authority::Posture::Verified(old),
        crate::authority::Posture::Verified(candidate),
    ) = (&current.posture, &new)
        && let Err(reason) = crate::authority::validate_reload_keys(old, candidate)
    {
        tracing::warn!(event = "inventory.rejected", %reason, kept_last_good = true, "inventory reload refused");
        return;
    }
    let keep = reload_keeps_last_good(&new, &current.posture);
    let discovery_domain = current.discovery_domain.clone();
    drop(current);
    if keep {
        emit_posture_event(&new, true, true);
        return;
    }

    let mut next = crate::routing::RoutingAuthority::new(
        new,
        &state.node_name,
        &state.mesh_addr,
        state.listener_port,
        state.etc_roster.as_ref(),
    );
    let (tls_capable, legacy) = state.mesh.selection_policy().await;
    next.select(tls_capable, legacy);
    next.discovery_domain = discovery_domain;
    next.discover().await;
    let next = Arc::new(next);
    let (verified, epoch) = match &next.posture {
        crate::authority::Posture::Verified(accepted) => (true, accepted.epoch),
        crate::authority::Posture::Unverified { .. } => (false, 0),
    };

    // D1.4 §7.7 ordering fence: transport first, then the coherent authority
    // snapshot, then inbound session teardown, then observable applied events.
    let report = reconcile_transport_authority(&state.mesh, &next).await;
    let removed = {
        let _fence = state
            .delivery_fence
            .write()
            .expect("delivery fence poisoned");
        state.authority.store(next.clone());
        if let Some(tls) = &state.tls {
            *tls.authority.write().expect("TLS authority poisoned") = next.tls_keys.clone();
        }
        state.remote_gate.as_ref().map_or_else(Vec::new, |gate| {
            gate.store
                .maintain(None, |node| inventory_member_deleted(&next, node))
                .unwrap_or_else(|error| {
                    tracing::error!(%error, "Cannot persist member allow changes");
                    Vec::new()
                })
        })
    };
    for (operation, entry) in removed {
        emit_allow_change(state, operation, &entry).await;
    }
    if let crate::authority::Posture::Verified(accepted) = &next.posture {
        reload_revocation_teardown(state, accepted).await;
    }

    emit_posture_event(&next.posture, true, false);
    emit_routing_reload_applied(&report, next.revision());
    emit_admission_posture_event(
        state.admission_mode,
        &state.bind,
        state.mesh_bound,
        verified,
        state.d2_seed.is_none(),
        epoch,
        true,
    );
    emit_listener_endpoint_state(
        &next,
        &state.node_name,
        state.listener_port,
        &state.listener_endpoint_diverged,
        true,
    );
}

fn emit_routing_reload_applied(report: &ReconcileReport, revision: mesh::AuthorityRevision) {
    tracing::info!(
        event = "routing.reload_applied",
        epoch = revision.epoch,
        recovery_generation = revision.recovery_generation,
        added = report.added,
        removed = report.removed,
        endpoint_changed = report.endpoint_changed,
        connections_retired = report.connections_retired.len(),
        connections_retained = report.connections_retained,
        "signed routing reload applied after transport fencing"
    );
    for retired in &report.connections_retired {
        tracing::info!(
            event = "mesh.connection.retired",
            peer = %retired.peer,
            endpoint = %retired.endpoint,
            connection_generation = %retired.connection_generation,
            reason = retired.reason.as_str(),
            epoch = revision.epoch,
            "outbound mesh connection retired by routing reload"
        );
    }
    for inflight in &report.inflight_failed {
        tracing::info!(
            event = "delivery.inflight_fate",
            direction = "outbound",
            class = %inflight.class,
            reason = inflight.reason.as_str(),
            cause = "reload-teardown",
            fate = "fail-fast",
            id = %inflight.message_id,
            peer = %inflight.peer,
            session_id = %inflight.connection_generation,
            epoch = revision.epoch,
            "outbound in-flight request failed by routing reload"
        );
    }
}

/// SPEC 13 §5.5/§9a (2-c-2c) — the membership re-check for an already-admitted
/// session on inventory reload. The session's `claimed_source_node` was
/// cryptographically established at admission; this is NOT a stored-signature
/// re-verify (every inventory change bumps the epoch, so `admit()` would
/// spuriously `EpochMismatch` every session — §5.5). Instead it asks: is the
/// proven member still `active` + `bus:true` + present + holding a current `d2`
/// credential at the NEW epoch? Returns the §17 revoke detail if the session
/// must close, or `None` if the member is still admissible (incl. a key-rotation
/// overlap where `select_d2_pubkeys` returns both keys, and a plain epoch bump
/// with the credential still valid — both grandfather). A removed member maps to
/// `source-tombstoned` (no §17 "removed" value exists; it is no longer a member).
#[cfg(test)]
fn reload_revoke_detail(
    member: Option<&serde_json::Value>,
    new_epoch: u64,
) -> Option<&'static str> {
    let Some(m) = member else {
        // No longer in the inventory at all — treat as tombstoned for audit.
        return Some("source-tombstoned");
    };
    if m.get("status").and_then(serde_json::Value::as_str) != Some("active") {
        return Some("source-tombstoned");
    }
    if m.get("bus").and_then(serde_json::Value::as_bool) != Some(true) {
        return Some("source-bus-false");
    }
    if mesh_trust::admission::select_d2_pubkeys(m, new_epoch).is_empty() {
        return Some("no-current-d2-credential");
    }
    None
}

/// Recheck exact-key authority under the delivery fence at both tracking sites.
async fn track_mesh_session(
    state: &AppState,
    id: &str,
    address: &str,
    tx: &mpsc::Sender<String>,
    close: &Arc<tokio::sync::Notify>,
) -> bool {
    let Some((node, key)) = state.peer_context.mesh_peer() else {
        return true;
    };
    let mut live = state.live_sessions.write().await;
    let _fence = state
        .delivery_fence
        .read()
        .expect("delivery fence poisoned");
    let authority = state.authority.load();
    let _ = key;
    if mesh_trust::identity::link_refusal(&state.peer_context, &authority.keys, &authority.tls_keys)
        .is_some()
    {
        return false;
    }
    live.insert(
        id.to_owned(),
        GatedSession {
            transport: state.peer_context.transport.clone(),
            identity: state.peer_context.identity.clone(),
            claimed_source_node: node.to_owned(),
            delivery_identity: state.session_admission.delivery_identity.clone(),
            source_ip: address.to_owned(),
            tx: tx.clone(),
            close: close.clone(),
        },
    );
    true
}

/// SPEC 13 §5.5 (2-c-2c) — close every live enforce-admitted session whose
/// member failed the [`reload_revoke_detail`] re-check against the new snapshot
/// `a`. For each: drain its in-flight rpcs and emit one
/// `delivery.inflight_fate{cause:reload-teardown}` each (draining here CLAIMS
/// the entries, so the natural session-drop path emits no duplicate
/// session-churn), emit `admission.refused{reload:true}`, then notify the
/// session's close lever (the read loop breaks → the socket drops). A
/// still-admissible member is untouched (grandfather).
async fn reload_revocation_teardown(state: &AppState, a: &crate::authority::Accepted) {
    // Snapshot the victims under the read lock, then release it before the
    // awaited drains/emits/closes (don't hold the lock across awaits, and a
    // closing session's own cleanup also wants the write lock).
    let victims: Vec<(String, GatedSession, &'static str)> = {
        let live = state.live_sessions.read().await;
        live.iter()
            .filter_map(|(sid, s)| {
                let authority = state.authority.load();
                let context = bus::native_session::PeerContext {
                    identity: s.identity.clone(),
                    transport: s.transport.clone(),
                    address: None,
                };
                mesh_trust::identity::link_refusal(&context, &authority.keys, &authority.tls_keys)
                    .map(|reason| (sid.clone(), s.clone(), reason))
            })
            .collect()
    };
    for (sid, s, detail) in victims {
        // Drain THIS session's in-flight rpcs first (claims them so the
        // natural-drop drain finds none → no double session-churn emit).
        for (broker_id, p) in state.pending_responses.drain_for_channel(&s.tx).await {
            tracing::info!(
                event = "delivery.inflight_fate",
                class = p.class,
                cause = "reload-teardown",
                id = %broker_id,
                caller_id = %p.caller_id,
                fate = "silent-drop",
                duplicate_suppressed = false,
                peer = %s.claimed_source_node,
                session_id = %sid,
                epoch = a.epoch,
                "in-flight request dropped on enforce revocation teardown (§14/§5.5)"
            );
        }
        emit_admission_refused(
            state,
            detail,
            &s.claimed_source_node,
            &s.source_ip,
            a.epoch,
            &sid,
            true,
        );
        // Break the session's read loop; its own cleanup removes the registry
        // entry + the live_sessions entry. Remove here too so a second reload
        // before the loop wakes doesn't re-process it.
        s.close.notify_one();
        state.live_sessions.write().await.remove(&sid);
    }
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    State(mut state): State<AppState>,
) -> impl IntoResponse {
    state.peer_context.address = Some(peer);
    let source_ip = peer.ip();
    // Bound the per-message / per-frame size a mesh peer can send before
    // we buffer + parse it. axum's defaults (64 MiB message / 16 MiB
    // frame) are far larger than any legitimate Bus control frame; the
    // ~1 MiB norm (MAX_SNAPSHOT_BYTES) leaves generous headroom at 16/8
    // MiB. Mirrors the native-transport cap (bus
    // MAX_MESSAGE_BYTES) so neither ingress path is unbounded.
    ws.max_message_size(WS_MAX_MESSAGE_BYTES)
        .max_frame_size(bus::WS_MAX_FRAME_BYTES)
        .on_upgrade(move |socket| {
            handle_socket(socket, state, TransportIdentity::LegacyTcp { source_ip })
        })
}

async fn tls_ws_handler(
    ws: WebSocketUpgrade,
    ConnectInfo(peer): ConnectInfo<crate::tls_ingress::TlsPeer>,
    State(mut state): State<AppState>,
) -> impl IntoResponse {
    state.peer_context.address = Some(peer.address);
    state.tls_peer = Some(peer.clone());
    // TLS always requires both proofs and bypasses the legacy mesh bind check.
    state.admission_mode = AdmissionMode::Enforce;
    state.mesh_bound = true;
    ws.max_message_size(WS_MAX_MESSAGE_BYTES)
        .max_frame_size(bus::WS_MAX_FRAME_BYTES)
        .on_upgrade(move |socket| {
            handle_socket(
                socket,
                state,
                TransportIdentity::LegacyTcp {
                    source_ip: peer.address.ip(),
                },
            )
        })
}

async fn unix_ws_handler(
    ws: WebSocketUpgrade,
    ConnectInfo(peer): ConnectInfo<crate::native_ingress::UnixPeer>,
    State(mut state): State<AppState>,
) -> axum::response::Response {
    let Some(transport) = peer.transport else {
        return axum::http::StatusCode::FORBIDDEN.into_response();
    };
    // Unbound brokers never consult the pidfd. Release it at upgrade so
    // long-lived connections there keep their original descriptor budget.
    if state.unit_names.active() {
        state.peer_pidfd = peer.pidfd;
    }
    if let TransportIdentity::LocalUnix { uid, gid, peer_pid } = &transport {
        let principal = BrokerPrincipal {
            version: PrincipalVersion::V1,
            assurance: Assurance::LocalUnix,
            owner_node: state.node_name.clone(),
            unix_uid: *uid,
            unix_gid: *gid,
            peer_pid: *peer_pid,
            broker_epoch: state.broker_epoch,
            connection_id: HexBytes(rand::random()),
            session: None,
        };
        // Prove field validity AND the serialized header-size bound before
        // delivery may rely on the immutable connection principal.
        if let Err(error) = stamp_principal(&mut BusMessage::new(), Some(&principal)) {
            tracing::error!(%error, "refusing Unix upgrade: invalid broker principal");
            return axum::http::StatusCode::FORBIDDEN.into_response();
        }
        state.principal = Some(principal);
        if let Some(accounts) = &state.identity_accounts {
            state.origin_account = Some(accounts.resolve(*uid).await);
        }
    }
    ws.max_message_size(WS_MAX_MESSAGE_BYTES)
        .max_frame_size(bus::WS_MAX_FRAME_BYTES)
        .on_upgrade(move |socket| handle_socket(socket, state, transport))
}

fn broker_only_session_event(msg: &BusMessage) -> bool {
    matches!(
        msg.command_name(),
        Some("noded.session.lifecycle" | "noded.session.lifecycle.gap")
    )
}

/// Identify bootstrap before the compatibility parser can allocate/copy its
/// body or discard duplicate evidence. No body is scanned or allocated here.
fn raw_session_command(text: &str) -> Option<&str> {
    text.strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))?
        .lines()
        .take_while(|line| *line != "---")
        .filter_map(|line| line.split_once(':'))
        .find_map(|(key, value)| {
            (key.trim().eq_ignore_ascii_case("command")
                && value.trim().starts_with("noded.session."))
            .then_some(value.trim())
        })
}

/// Bounded correlation-only envelope for an invalid bootstrap request. A
/// duplicate ID is not usable correlation; no caller payload survives here.
fn invalid_bootstrap_envelope(text: &str, command: &str) -> BusMessage {
    let mut message = BusMessage::new().with_header(
        "command",
        if command.len() <= 128 {
            command
        } else {
            "noded.session.invalid"
        },
    );
    let mut ids = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
        .unwrap_or("")
        .lines()
        .take_while(|line| *line != "---")
        .filter_map(|line| line.split_once(':'))
        .filter(|(key, _)| key.trim().eq_ignore_ascii_case("id"));
    if let Some((_, id)) = ids.next() {
        let id = id.trim();
        if ids.next().is_none()
            && !id.is_empty()
            && id.len() <= 128
            && id.bytes().all(|b| (0x21..=0x7e).contains(&b))
        {
            message.set("id", id);
        }
    }
    message
}

fn reverse_identity_answer(
    state: &AppState,
    message: &BusMessage,
    registered: bool,
    answered: &mut bool,
) -> Option<String> {
    if *answered || registered {
        return None;
    }
    let authority = state.authority.load_full();
    let crate::authority::Posture::Verified(a) = &authority.posture else {
        return None;
    };
    let (node, key) = state.peer_context.mesh_peer()?;
    let _ = key;
    if mesh_trust::identity::link_refusal(&state.peer_context, &authority.keys, &authority.tls_keys)
        .is_some()
    {
        return None;
    }
    // The admitted peer owns the reverse challenge and verifies its epoch.
    // Keep verifier/mesh binding in the shared signer, accepting publish skew.
    let (wire, _) = mesh::build_bound_admit_response(
        message,
        &state.node_name,
        &state.d2_seed,
        node,
        &a.mesh,
        a.epoch,
        state
            .tls_peer
            .as_ref()
            .map(|p| &p.binding)
            .unwrap_or(&[0; 32]),
        false,
    )?;
    let mut response = bus::parse(&wire).ok()?;
    response.set("command", "noded.identity.response");
    *answered = true;
    Some(response.to_wire())
}

async fn queue_identity_answer(
    tx: &mpsc::Sender<String>,
    wire: String,
    close: &tokio::sync::Notify,
) -> bool {
    tokio::select! {
        biased;
        _ = close.notified() => false,
        result = tokio::time::timeout(std::time::Duration::from_secs(1), tx.send(wire)) => matches!(result, Ok(Ok(()))),
    }
}

async fn handle_socket(socket: WebSocket, mut state: AppState, transport: TransportIdentity) {
    // Shared with every alias registered on this connection, never with a
    // successor connection. No clock or correlation cleanup clears this bit.
    state.protected_responses = Default::default();
    state.peer_context.identity = match &transport {
        TransportIdentity::LocalUnix { uid, peer_pid, .. } => {
            bus::native_session::PeerIdentity::UnixPeer {
                uid: *uid,
                pid: *peer_pid,
            }
        }
        TransportIdentity::Mesh { admission, .. } => admission.identity.clone(),
        TransportIdentity::MeshTls {
            member,
            d2_key,
            epoch,
            revision,
            ..
        } => bus::native_session::PeerIdentity::MeshAdmitted {
            node: member.clone(),
            key: *d2_key,
            fingerprint: blake3::hash(d2_key).to_hex().to_string(),
            epoch: *epoch,
            revision: *revision,
        },
        _ => bus::native_session::PeerIdentity::Unauthenticated,
    };
    state.peer_context.transport = Some(transport.clone());
    if matches!(&transport, TransportIdentity::LocalUnix { .. }) {
        state.observe = state.observe.for_class(TrafficClass::NativeSession);
    }
    // Source addresses are diagnostics only. Identity lives in peer_context.
    let source_ip = match &transport {
        TransportIdentity::LegacyTcp { source_ip } | TransportIdentity::Mesh { source_ip, .. } => {
            *source_ip
        }
        TransportIdentity::MeshTls { source, .. } => source.ip(),
        TransportIdentity::LocalUnix { .. } => std::net::Ipv4Addr::LOCALHOST.into(),
    };
    let (mut ws_sink, mut ws_stream) = socket.split();

    let (tx, mut rx) = mpsc::channel::<String>(PEER_OUTBOUND_BUFFER);
    let channel_id = state
        .principal
        .as_ref()
        .map(|p| p.connection_id)
        .unwrap_or_else(|| HexBytes(rand::random()));
    state.identity_connection =
        (state.remote_identity_mode == AdmissionMode::Enforce).then_some(channel_id);
    let notice_wake = Arc::new(tokio::sync::Notify::new());
    state
        .sessions
        .lock()
        .await
        .open_outbox(channel_id, &tx, notice_wake.clone());
    let writer_sessions = state.sessions.clone();
    let writer_epoch = state.broker_epoch;
    // A legacy unauthenticated client receives no broker mesh assertion.
    // This flag must follow admission, which completes after the writer starts.
    // PR 3/4: stamps remain valid only until revocation teardown completes.
    let writer_admitted = Arc::new(AtomicBool::new(state.peer_context.mesh_peer().is_some()));
    let writer_context = writer_admitted.clone();
    let writer_node = state.node_name.clone();
    let send_task = tokio::spawn(async move {
        loop {
            let msg = tokio::select! {
                biased;
                _ = notice_wake.notified() => {
                    loop {
                        let notice = writer_sessions.lock().await.next_notice(channel_id, writer_epoch);
                        let Some((gap, notice)) = notice else { break; };
                        if ws_sink.send(Message::Text(notice.into())).await.is_err() {
                            if gap { writer_sessions.lock().await.restore_gap(channel_id); }
                            return;
                        }
                    }
                    continue;
                },
                msg = rx.recv() => match msg { Some(msg) => msg, None => break },
            };
            let msg = if writer_context.load(Ordering::Acquire) {
                if let Ok(mut frame) = bus::parse(&msg) {
                    frame.originate_mesh(&writer_node);
                    frame.to_wire()
                } else {
                    msg
                }
            } else {
                msg
            };
            if ws_sink.send(Message::Text(msg.into())).await.is_err() {
                break;
            }
        }
    });

    // Synthesized connection-scoped identity for anonymous publishers
    // (§ 3.11.1 of the topic pub/sub delta). Used as the publisher identity
    // for topic operations when the peer has not called `noded.register`.
    // Dies with the connection; not federated.
    let anon_id = subscription::synth_anon_id();
    let broker_connection = next_broker_connection(state.broker_epoch);
    state.manifest_channel = Some(broker_connection.clone());
    let _manifest_budget = commands::ConnectionBudget {
        budgets: state.manifest_budgets.clone(),
        channel: broker_connection.clone(),
    };
    let mut service_name: Option<String> = None;

    // SPEC 13 §9a (2-c-2b) — the per-session admission record, folded from each
    // admit response and consulted by the register-time enforce gate below.
    state.session_admission = match &transport {
        TransportIdentity::Mesh { admission, .. } => SessionAdmission::from(admission),
        _ => SessionAdmission::default(),
    };

    // SPEC 13 §9a (2-c-2c) — the close lever for the enforce revocation
    // teardown. The read loop `select!`s on it; the reload watcher calls
    // `notify_one()` to break the loop and drop a revoked member's session.
    let close_signal = Arc::new(tokio::sync::Notify::new());
    if let Some(p) = &state.principal {
        state.sessions.lock().await.connect(
            p,
            &tx,
            close_signal.clone(),
            state.protected_responses.clone(),
        );
    }

    // SPEC 13 §9a (2-c-1b) — broker-speaks-first: when admission is enabled the
    // broker's FIRST frame is a D2 challenge. Non-blocking + additive — an
    // un-upgraded peer ignores the unknown `noded.admit.challenge` request and
    // registers as before; the read loop never awaits a response. The challenge
    // rides the per-session `tx`, so it serialises ahead of any later reply.
    // `challenge_id` is held only to reap the entry on socket close.
    let mut challenge_id: Option<String> = None;
    if !state.peer_context.is_local() {
        // Snapshot the epoch + mesh, then DROP the authority guard before the
        // awaited `issue()` (don't pin the Arc across the await).
        let inputs = match &state.authority.load().posture {
            crate::authority::Posture::Verified(a) => Some((a.epoch, a.mesh.clone())),
            crate::authority::Posture::Unverified { .. } => None,
        };
        if let Some((epoch, mesh)) = inputs
            && let Some(issued) = state
                .challenge_table
                .issue(epoch, &mesh, &state.node_name)
                .await
        {
            let mut frame = BusMessage::new()
                .with_header("command", "noded.admit.challenge")
                .with_header("type", "request")
                .with_header("from", &state.node_name)
                .with_header("id", &issued.id);
            frame.body = issued.body;
            if state.remote_identity_mode != AdmissionMode::Off {
                let mut body: serde_json::Value =
                    serde_json::from_str(&frame.body).expect("built admission challenge");
                body[DELIVERY_IDENTITY_ADVERTISEMENT] = DELIVERY_IDENTITY_VERSION.into();
                frame.body = body.to_string();
            }
            let _ = tx.try_send(frame.to_wire());
            challenge_id = Some(issued.id);
        }
    }

    // A panic while a frame is served ends this connection only, through the
    // same clean-up as a closed one. Otherwise the writer task and the registry
    // entry keep each other alive: the socket stays open and the name is taken
    // until the broker restarts. Unwinding has released the guards held by then.
    let served = std::panic::AssertUnwindSafe(serve_frames(
        &mut ws_stream,
        state.clone(),
        &transport,
        source_ip,
        tx.clone(),
        close_signal,
        &writer_admitted,
        anon_id.clone(),
        broker_connection,
        challenge_id.clone(),
        &mut service_name,
    ))
    .catch_unwind()
    .await;
    if served.is_err() {
        // The panic hook has logged the place. A frame's text stays out.
        tracing::error!(
            peer = service_name.as_deref().unwrap_or(&anon_id),
            session_id = %anon_id,
            "connection handler panicked; closing this connection"
        );
    }
    end_connection(
        state,
        tx,
        channel_id,
        anon_id,
        service_name,
        challenge_id,
        send_task,
    )
    .await;
}

/// Serve one connection's frames until it closes or is refused.
/// `service_name` belongs to the caller, which needs it after a panic here.
#[allow(clippy::too_many_arguments)]
async fn serve_frames(
    ws_stream: &mut SplitStream<WebSocket>,
    mut state: AppState,
    transport: &TransportIdentity,
    source_ip: std::net::IpAddr,
    tx: mpsc::Sender<String>,
    close_signal: Arc<tokio::sync::Notify>,
    writer_admitted: &AtomicBool,
    anon_id: String,
    broker_connection: String,
    challenge_id: Option<String>,
    service_name: &mut Option<String>,
) {
    // The source address as a string for §17 event fields (2-c-2a) — the
    // audit correlator on a would-refuse, never an authentication input.
    let source_ip_str = source_ip.to_string();
    let mut reverse_answered = false;
    let connection_observe = state.observe.clone();
    loop {
        // SPEC 13 §9a (2-c-2c) — read the next frame OR honour a reload-teardown
        // close. `biased` checks the close first so a pending teardown wins
        // promptly. A fresh `notified()` future each iteration is safe: a
        // `notify_one()` that lands between iterations stores one permit the next
        // `notified()` consumes immediately (no missed close).
        let msg = tokio::select! {
            biased;
            _ = close_signal.notified() => break,
            next = ws_stream.next() => match next {
                Some(Ok(m)) => m,
                // Stream closed or errored — same as the old `while let` exit.
                _ => break,
            },
        };
        let text = match msg {
            Message::Text(t) => t.to_string(),
            Message::Binary(_) if state.principal.is_some() => break,
            Message::Close(_) => break,
            _ => continue,
        };
        // The legacy framing diagnostic includes raw input. Native failures
        // must never copy those bytes into diagnostics (or slice UTF-8 there).
        if state.principal.is_some() && !text.starts_with("---\n") {
            break;
        }
        let mut bus_msg = if let Some(command) = raw_session_command(&text) {
            match bus::native_session::parse_bootstrap(text.as_bytes()) {
                Ok(request) => request.message,
                Err(_) => match bus::parse(&text) {
                    Ok(message)
                        if message.is_uncorrelated_reply()
                            || message.message_type() == Some("event") =>
                    {
                        message
                    }
                    _ => invalid_bootstrap_envelope(&text, command),
                },
            }
        } else {
            match bus::parse(&text) {
                Ok(m) => m,
                Err(e) => {
                    // ParseError contains raw input, including arbitrary payload
                    // bytes when the opening fence is missing.
                    tracing::debug!("Invalid Bus message (invalid envelope)");
                    let err = BusMessage::new()
                        .with_header("rc", "10")
                        .with_header("error", &format!("Invalid Bus message: {e}"));
                    let _ = tx.try_send(err.to_wire());
                    continue;
                }
            }
        };

        if bus_msg.is_empty_message() {
            continue;
        }
        let orphan_reply = bus_msg.is_uncorrelated_reply();
        let one_way_event = bus_msg.message_type() == Some("event");
        let assertion = if !orphan_reply && bus_msg.message_type() != Some("response") {
            match state.peer_context.mesh_peer() {
                Some((peer, _))
                    if state.remote_identity_mode != AdmissionMode::Off
                        && state
                            .session_admission
                            .delivery_identity
                            .load(Ordering::Relaxed) =>
                {
                    OriginAssertion::take(&mut bus_msg, &text, peer)
                }
                Some((peer, _))
                    if bus_msg
                        .headers
                        .keys()
                        .any(|key| key.eq_ignore_ascii_case(ORIGIN_ASSERTION_HEADER)) =>
                {
                    frame_refused(
                        UNADVERTISED_ORIGIN,
                        peer,
                        &source_ip_str,
                        state.remote_identity_mode,
                    );
                    Ok(None)
                }
                _ => Ok(None),
            }
        } else {
            Ok(None)
        };
        strip_identity_headers(&mut bus_msg);
        if !orphan_reply
            && !one_way_event
            && bus_msg.command_name() == Some("noded.identity.challenge")
        {
            if let Some(wire) = reverse_identity_answer(
                &state,
                &bus_msg,
                service_name.is_some(),
                &mut reverse_answered,
            ) && !queue_identity_answer(&tx, wire, &close_signal).await
            {
                tracing::warn!("reverse identity answer could not be queued; closing session");
                break;
            }
            continue;
        }
        let admission_bootstrap = !one_way_event
            && bus_msg.command_name() == Some("noded.admit.response")
            && service_name.is_none()
            && !state.session_admission.response_seen
            && state.session_admission.admitted_node.is_none();

        // Gate before native commands, response correlation, subscriptions or
        // any other delivery side effect. Only the admission proof itself is
        // permitted before registration (it is consumed below).
        if !state.peer_context.is_local()
            && state.frame_policy != AdmissionMode::Off
            && !admission_bootstrap
        {
            let peer = admitted_delivery_peer(&state, source_ip);
            let no_source = !matches!(
                state.authority.load().posture,
                crate::authority::Posture::Verified(_)
            );
            if let Some(reason) =
                frame_policy::session_refusal(&bus_msg, peer.as_deref(), service_name.as_deref())
                    .or_else(|| {
                        frame_policy::wrong_node(&bus_msg, &state.node_name)
                            .then_some("wrong-node-ingress")
                    })
            {
                frame_refused(
                    if no_source && peer.is_none() {
                        "no-identity-source"
                    } else {
                        reason
                    },
                    peer.as_deref().unwrap_or(""),
                    &source_ip_str,
                    state.frame_policy,
                );
                if state.frame_policy == AdmissionMode::Enforce {
                    break;
                }
            }
        }
        let assertion = match assertion {
            Ok(assertion) => assertion,
            Err(_) => {
                frame_refused(
                    INVALID_ORIGIN,
                    state.peer_context.mesh_peer().map_or("", |(node, _)| node),
                    &source_ip_str,
                    state.remote_identity_mode,
                );
                if state.remote_identity_mode == AdmissionMode::Enforce {
                    if !one_way_event && let Some(id) = bus_msg.get("id") {
                        let reply = identity_refusal(id, "invalid_origin_assertion");
                        let _ = tx.try_send(reply.to_wire());
                    }
                    continue;
                }
                None
            }
        };
        let response_class = if orphan_reply {
            if state.protected_responses.load(Ordering::Acquire) {
                TrafficClass::NativeSession
            } else {
                TrafficClass::Legacy
            }
        } else if bus_msg.message_type() == Some("response") {
            if let Some(id) = bus_msg.get("id") {
                state
                    .pending_responses
                    .response_class(id, state.protected_responses.load(Ordering::Acquire))
                    .await
            } else {
                TrafficClass::Legacy
            }
        } else {
            TrafficClass::Legacy
        };
        state.observe =
            connection_observe.for_class(TrafficClass::command(&bus_msg).merge(response_class));
        if orphan_reply {
            // Older citizens may answer id-less deliveries. Drop their
            // orphan replies before any command dispatch or mesh forwarding.
            observe_rejected_local_route(&state.observe, &mut bus_msg, service_name.as_deref());
            continue;
        }
        if broker_only_session_event(&bus_msg) {
            let mut reply = BusMessage::new()
                .with_header("type", "response")
                .with_header("rc", "10");
            if let Some(id) = bus_msg.get("id") {
                reply.set("id", id);
            }
            if let Some(command) = bus_msg.command_name() {
                reply.set("command", command);
            }
            reply.body = r#"{"error":"reserved_name"}"#.into();
            let _ = tx.try_send(reply.to_wire());
            continue;
        }
        if one_way_event
            && bus_msg.command_name().is_some_and(|command| {
                matches!(command, "noded.identity.challenge" | "noded.admit.response")
                    || command.starts_with("noded.session.")
            })
        {
            refuse_broker_event(&state.observe, &tx, &mut bus_msg, service_name.as_deref());
            continue;
        }
        // The strict raw parser remains ahead of all lifecycle mutation.
        if bus_msg
            .command_name()
            .is_some_and(|c| c.starts_with("noded.session."))
            && bus_msg.message_type() != Some("response")
        {
            let validation = bus::native_session::parse_bootstrap(text.as_bytes());
            let Some(id) = bus_msg.get("id").filter(|id| {
                !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| (0x21..=0x7e).contains(&b))
            }) else {
                break;
            };
            if validation.is_err()
                && bus_msg.command_name() == Some("noded.session.prove")
                && let Some(p) = &state.principal
            {
                state
                    .sessions
                    .lock()
                    .await
                    .consume_malformed(p.connection_id);
            }
            let result = match (&state.principal, validation) {
                (Some(p), Ok(request)) => {
                    let mut reg = state.registry.write().await;
                    let mut sessions = state.sessions.lock().await;
                    let result = sessions.execute(p, &request, &mut reg);
                    if let Some(name) = sessions.name(p.connection_id) {
                        *service_name = Some(name);
                    }
                    result
                }
                (None, Ok(_)) => Err(bus::native_session::SessionError::forbidden()),
                (_, Err(_)) => Err(bus::native_session::SessionError {
                    error_code: bus::native_session::ErrorCode::InvalidArgument,
                    message: "invalid session request".into(),
                    details: Default::default(),
                }),
            };
            let (rc, body) = match result {
                Ok(body) => (0, body),
                Err(mut error) => {
                    let wake = error.details.remove("wake_error");
                    let rc = error.rc();
                    let mut body = serde_json::to_value(error).expect("session error");
                    if let Some(wake) = wake {
                        body["wake_error"] = wake;
                    }
                    (rc, body)
                }
            };
            let reply = BusMessage::new()
                .with_header("bus", "1")
                .with_header("native-session", "1")
                .with_header("type", "response")
                .with_header("rc", &rc.to_string())
                .with_header("id", id)
                .with_header("command", bus_msg.command_name().unwrap_or("noded.session"))
                .with_body(&body.to_string());
            canonicalize_connection_from(&mut bus_msg, service_name.as_deref());
            state.observe.observe(Observation::canonical(
                ObserveDirection::Local,
                if rc == 0 {
                    ObserveOutcome::BrokerHandled
                } else {
                    ObserveOutcome::Rejected
                },
                &bus_msg,
                bus_msg.get("id"),
            ));
            deliver_observed_response(
                &state.observe,
                &tx,
                &reply,
                ObserveDirection::Local,
                reply.get("id"),
            );
            continue;
        }

        if let Some(p) = &state.principal {
            let mut reg = state.registry.write().await.unchanged();
            let mut sessions = state.sessions.lock().await;
            let Ok(now) = reg.maintain_now(&mut sessions) else {
                break;
            };
            let Some(principal) = sessions.principal(p.connection_id, now) else {
                break;
            };
            state.principal = Some(principal);
        }

        // SPEC 13 §9a (2-c-1b) — the D2 admission response. It carries
        // `type:response`, so it MUST be intercepted by command HERE, before the
        // pending-response orphan path below would `take()`-and-drop it.
        if bus_msg.command_name() == Some("noded.admit.response") {
            // A late proof is never allowed to reset established admission.
            if !admission_bootstrap {
                canonicalize_connection_from(&mut bus_msg, service_name.as_deref());
                state.observe.observe(Observation::canonical(
                    ObserveDirection::Local,
                    ObserveOutcome::Rejected,
                    &bus_msg,
                    bus_msg.get("id"),
                ));
                continue;
            }
            let outcome = process_admit_response(
                &state,
                &bus_msg,
                &anon_id,
                &source_ip_str,
                challenge_id.as_deref(),
            )
            .await;
            let observing = state.observe.is_active();
            let observed_outcome = if observing {
                Some(if matches!(outcome, Some(AdmitOutcome::Admit(..))) {
                    ObserveOutcome::BrokerHandled
                } else {
                    ObserveOutcome::Rejected
                })
            } else {
                None
            };
            if let Some(outcome) = outcome {
                if state.tls_peer.is_some() && !matches!(&outcome, AdmitOutcome::Admit(..)) {
                    break;
                }
                if let AdmitOutcome::Admit(_, identity, delivery_identity) = &outcome {
                    state.peer_context.identity = identity.clone();
                    if let Some(peer) = &state.tls_peer {
                        let Some((node, d2_key)) = state.peer_context.mesh_peer() else {
                            break;
                        };
                        if node != peer.member.member {
                            break;
                        }
                        state.peer_context.transport = Some(TransportIdentity::MeshTls {
                            member: peer.member.member.clone(),
                            tls_key: peer.member.key,
                            d2_key: *d2_key,
                            epoch: peer.member.epoch,
                            revision: peer.member.revision,
                            source: peer.address,
                        });
                    } else {
                        // The socket becomes a mesh transport only after its
                        // own D2 challenge has authenticated this identity.
                        let bus::native_session::PeerIdentity::MeshAdmitted { node, .. } = identity
                        else {
                            break;
                        };
                        state.peer_context.transport = Some(TransportIdentity::Mesh {
                            source_ip,
                            admission: bus::native_session::MeshAdmission {
                                identity: identity.clone(),
                                admitted_node: Some(node.clone()),
                                delivery_identity: *delivery_identity,
                                response_seen: true,
                                last_detail: None,
                            },
                        });
                        #[cfg(test)]
                        if state.assert_legacy_promotion {
                            assert_eq!(
                                authenticated_registration_peer(&state, &state.peer_context),
                                Some(node.clone())
                            );
                        }
                    }
                } else {
                    state.peer_context.identity =
                        bus::native_session::PeerIdentity::Unauthenticated;
                    state.peer_context.transport = Some(transport.clone());
                }
                state.session_admission.apply(outcome);
                writer_admitted.store(state.peer_context.mesh_peer().is_some(), Ordering::Release);
                if !track_mesh_session(&state, &anon_id, &source_ip_str, &tx, &close_signal).await {
                    break;
                }
            }
            if let Some(observed_outcome) = observed_outcome {
                canonicalize_connection_from(&mut bus_msg, service_name.as_deref());
                state.observe.observe(Observation::canonical(
                    ObserveDirection::Local,
                    observed_outcome,
                    &bus_msg,
                    bus_msg.get("id"),
                ));
            }
            continue;
        }

        state.change_bus.count_routed_message();

        // Check if this is a response to a pending request. Responses MUST be
        // correlated by id AND recipient connection — never fall through to the command dispatcher,
        // because a `type=response` whose `command` matches a broker command (e.g.
        // `topic.publish`) would otherwise be re-dispatched as a fresh request,
        // closing a feedback loop with the original publisher (observed
        // indexd↔noded amplification fixed 2026-05-04).
        //
        // The `id` on the response wire is the broker-local `noded-<u64>`
        // rewritten by `route_local` on the forward leg. We `take()` the
        // pending entry (single-step under the write lock), then restore the
        // caller's original id on the message before forwarding so the caller
        // correlates against the id it issued — not the broker's internal one.
        if bus_msg.message_type() == Some("response") {
            if let Some(id) = bus_msg.get("id").map(|s| s.to_string()) {
                if let Some(pending) = state.pending_responses.take_response(&id, &tx).await {
                    let observe = state.observe.for_class(pending.traffic_class);
                    let _reg = state.registry.read().await;
                    let mut sessions = state.sessions.lock().await;
                    let principal = if let Some(p) = &state.principal {
                        match sessions.delivery_now(p, &pending.caller_tx) {
                            Ok(p) => p,
                            Err(error) => {
                                let reply = session_delivery_error(
                                    &error,
                                    pending.caller_verified,
                                    Some(&pending.caller_id),
                                    bus_msg.command_name(),
                                );
                                let _ = pending.caller_tx.try_send(reply.to_wire());
                                continue;
                            }
                        }
                    } else {
                        None
                    };
                    if let Some(request_id) = &pending.caller_request_id {
                        bus_msg.set("request_id", request_id);
                    }
                    let mut wire = canonicalize_correlated_response(
                        &mut bus_msg,
                        &pending.caller_id,
                        service_name.as_deref(),
                        pending.caller_service.as_deref(),
                        broker_origin_from_context(&state.peer_context),
                        principal.as_ref().filter(|_| pending.caller_verified),
                    );
                    if let Some(verdict) = pending
                        .remote_verdict
                        .as_deref()
                        .and_then(std::sync::OnceLock::get)
                    {
                        attach_remote_verdict(&mut bus_msg, Some(verdict));
                        wire = bus_msg.to_wire();
                    }
                    if observe.is_active() {
                        let outcome = match pending.caller_tx.try_send(wire.clone()) {
                            Ok(()) => ObserveOutcome::Delivered,
                            Err(mpsc::error::TrySendError::Full(_)) => ObserveOutcome::Dropped,
                            Err(mpsc::error::TrySendError::Closed(_)) => ObserveOutcome::Rejected,
                        };
                        observe.observe(Observation::from_message(
                            ObserveDirection::Local,
                            outcome,
                            &bus_msg,
                            &wire,
                            Some(&pending.observer_correlation_id),
                        ));
                    } else {
                        let _ = pending.caller_tx.try_send(wire);
                    }
                    continue;
                }
                tracing::debug!(
                    id = %id,
                    command_len = bus_msg.command_name().map(str::len),
                    from_len = bus_msg.from_addr().map(str::len),
                    "Dropping orphan response (no pending caller)"
                );
            } else {
                tracing::debug!(
                    command_len = bus_msg.command_name().map(str::len),
                    from_len = bus_msg.from_addr().map(str::len),
                    "Dropping orphan response (no id)"
                );
            }
            if state.observe.is_active() {
                canonicalize_connection_from(&mut bus_msg, service_name.as_deref());
                state.observe.observe(Observation::canonical(
                    ObserveDirection::Local,
                    ObserveOutcome::Rejected,
                    &bus_msg,
                    bus_msg.get("id"),
                ));
            }
            continue;
        }

        let target = bus_msg.to_addr().unwrap_or("noded").to_string();

        // Resolve target shape BEFORE deciding whether to canonicalise
        // `from`. `noded.*` admin commands (notably `noded.register`)
        // read the caller-supplied `from` header as their parameter
        // payload — rewriting it before `handle_noded_command` would
        // (a) break anonymous registration (strips the requested name)
        // and (b) prevent a registered connection from re-registering
        // under a different alias (overwrites the requested name with
        // the current registration). Codex C10c-pre rev-2 MAJOR. Both
        // the plain `to: noded` spelling and the Bus-address spelling
        // `to: noded.<node>.bus` resolve to local noded; the only
        // difference is whether `BusTarget::parse` matches. So we
        // walk the address resolution once, then dispatch.
        enum Route<'a> {
            LocalNoded,
            LocalService(&'a str),
            RemoteMesh { target: crate::routing::RouteTarget },
            UnknownMeshNode { node: String },
            CrossMeshRefused { addr: String },
            MalformedAddress { addr: String },
        }
        let parsed = BusTarget::parse(&target);
        let route: Route<'_> = if target == "noded" {
            Route::LocalNoded
        } else {
            match &parsed {
                Some(BusTarget::CrossMesh { .. }) => Route::CrossMeshRefused {
                    addr: target.clone(),
                },
                Some(BusTarget::Local(addr)) => {
                    if !addr.is_for_node(&state.node_name) {
                        let node = addr.node.clone();
                        let resolved = state.authority.load().routes.resolve(&node);
                        if let Some(target) = resolved {
                            Route::RemoteMesh { target }
                        } else {
                            Route::UnknownMeshNode { node }
                        }
                    } else {
                        // `<node>.bus` is the broker form per SPEC 01
                        // §4.1: implicit service is `noded`. Without
                        // this default the broker form would dispatch
                        // to a (never-registered) service literally
                        // named after the node.
                        let local_service = addr.service.as_deref().unwrap_or("noded");
                        if local_service == "noded" {
                            Route::LocalNoded
                        } else {
                            Route::LocalService(local_service)
                        }
                    }
                }
                None => {
                    // Per SPEC 01 §4.1, a bare label (no `.` and no `@`)
                    // is local-broker registry shorthand. Anything else
                    // that fails to parse is a malformed Bus address —
                    // refuse rather than falling back to local-service
                    // lookup, which would let an arbitrarily-named
                    // service (e.g. one that registered as `a.b.c.d.bus`
                    // or the legacy `maild@delta`) collect mis-shaped
                    // traffic that the parser already rejected.
                    if target.contains('.') || target.contains('@') {
                        Route::MalformedAddress {
                            addr: target.clone(),
                        }
                    } else {
                        Route::LocalService(&target)
                    }
                }
            }
        };

        // Canonicalise `from` ONLY for paths that hand the message off
        // to another service. SPEC 12 §15.5 / C10c BLOCKER: the wire
        // `from` is caller-supplied; the broker-authenticated identity
        // is `service_name` (set under noded.register's collision
        // gate, noded.rs:748) for registered peers, else absent. A
        // peer "alice" could otherwise send `from: webd` and trigger
        // any `service_name`-keyed auth policy (e.g. SPEC 12 property
        // caps) to authorise as webd, or have noded grant webd a live
        // subscription the real webd never asked for. Registered
        // connections get `from: <service_name>`; anonymous
        // connections have the header removed entirely so the
        // receiving service's `service_name` resolves to `None`.
        //
        // SPEC 13 §9a (2-c-2d) — set when the enforce gate refuses an inter-node
        // register; the session is then fully CLOSED below (not merely denied a
        // name), so a non-member/tombstoned peer can't keep an open socket to hit
        // un-authed builtins or route as anonymous.
        let mut close_after_refuse = false;
        // Private native events address a verified connection, including an
        // ambient owner with no registered name. The guard is a constraint,
        // never a principal assertion; the session engine checks source role,
        // live lease, target epoch/connection and same UID under its lock.
        if let Some(value) = bus_msg.get("recipient_connection").map(str::to_owned) {
            let result = if let (Some(principal), Ok(guard)) = (
                &state.principal,
                serde_json::from_str::<session::RecipientGuard>(&value),
            ) {
                let mut sessions = state.sessions.lock().await;
                let _fence = state
                    .delivery_fence
                    .read()
                    .expect("delivery fence poisoned");
                canonicalize_routed_from_in_place(&mut bus_msg, service_name.as_deref());
                stamp_broker_origin(&mut bus_msg, BrokerOrigin::Local);
                bus_msg.set("broker_connection", &broker_connection);
                sessions.private_event(principal, &guard, &mut bus_msg)
            } else {
                Err(bus::native_session::SessionError::forbidden())
            };
            let observe = state.observe.for_class(TrafficClass::NativeSession);
            if observe.is_active() {
                observe.observe(
                    Observation::from_message(
                        ObserveDirection::Local,
                        if result.is_ok() {
                            ObserveOutcome::Delivered
                        } else {
                            ObserveOutcome::Rejected
                        },
                        &bus_msg,
                        &bus_msg.to_wire(),
                        None,
                    )
                    .with_class(TrafficClass::NativeSession),
                );
            }
            if let Err(error) = result {
                let reply = session_delivery_error(
                    &error,
                    state.principal.is_some(),
                    None,
                    bus_msg.command_name(),
                );
                deliver_observed_response(&observe, &tx, &reply, ObserveDirection::Local, None);
            }
            // Omit before enqueue to tap; never copy these private payloads
            // into the general local/mesh/retention paths.
            continue;
        }
        if one_way_event {
            // Old clients used to attach a request ID to explicit events.
            bus_msg.headers.remove("id");
            if matches!(route, Route::LocalNoded)
                || matches!(&parsed, Some(BusTarget::Local(addr))
                    if addr.service.as_deref().unwrap_or("noded") == "noded")
            {
                if let Some(gate) = &state.remote_gate
                    && state.remote_identity_mode == AdmissionMode::Enforce
                    && state.peer_context.mesh_peer().is_some()
                {
                    let _fence = state
                        .delivery_fence
                        .read()
                        .expect("delivery fence poisoned");
                    if let Some(node) = admitted_delivery_peer(&state, source_ip) {
                        let decision = gate.evaluate(
                            state.remote_identity_mode,
                            &node,
                            remote_gate::transport(&state.peer_context),
                            assertion.as_ref(),
                            "noded",
                            None,
                            None,
                            &bus_msg,
                        );
                        let audit = gate_audit(&state, &node, assertion.as_ref(), None, &decision);
                        if audit.record {
                            state.observe.observe(
                                Observation::canonical(
                                    ObserveDirection::MeshIn,
                                    ObserveOutcome::Rejected,
                                    &bus_msg,
                                    None,
                                )
                                .with_peer(&node)
                                .with_operator_fields(audit.fields.as_ref()),
                            );
                        }
                    }
                    continue;
                }
                refuse_broker_event(&state.observe, &tx, &mut bus_msg, service_name.as_deref());
                continue;
            }
        }
        match route {
            Route::LocalNoded => {
                let command = bus_msg.command_name().unwrap_or_default();
                let gate_evaluation = if let Some(gate) = &state.remote_gate
                    && state.peer_context.mesh_peer().is_some()
                    && !remote_gate::EXEMPT.contains(&command)
                {
                    let (_fence, registry) = fenced_registry_read(&state).await;
                    let peer = admitted_delivery_peer(&state, source_ip).filter(|peer| {
                        service_name.as_deref() == Some(format!("bridge-{peer}").as_str())
                            && service_name
                                .as_deref()
                                .and_then(|name| registry.get(name))
                                .is_some_and(|entry| entry.same_channel(&tx))
                    });
                    if let Some(peer) = peer {
                        let decision = gate.evaluate(
                            state.remote_identity_mode,
                            &peer,
                            remote_gate::transport(&state.peer_context),
                            assertion.as_ref(),
                            "noded",
                            None,
                            None,
                            &bus_msg,
                        );
                        let audit = gate_audit(&state, &peer, assertion.as_ref(), None, &decision);
                        let verdict = bus_msg.get("id").map(|id| decision.verdict(id));
                        Some((decision, audit, verdict))
                    } else if state.remote_identity_mode == AdmissionMode::Enforce {
                        continue;
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some((decision, audit, verdict)) = &gate_evaluation
                    && let Some(refusal) = &decision.refusal
                {
                    if let Some(id) = bus_msg.get("id") {
                        let mut reply = remote_refusal(id, refusal);
                        attach_remote_verdict(&mut reply, verdict.as_ref());
                        let _ = tx.try_send(reply.to_wire());
                    }
                    if audit.record && state.observe.is_active() {
                        state.observe.observe(
                            Observation::canonical(
                                ObserveDirection::MeshIn,
                                ObserveOutcome::Rejected,
                                &bus_msg,
                                bus_msg.get("id"),
                            )
                            .with_peer(&audit.node)
                            .with_operator_fields(audit.fields.as_ref()),
                        );
                    }
                    continue;
                }
                // SPEC 13 §9a (2-c-2b) — the register-time enforce gate. Per
                // register (a connection can re-register / alias), and ONLY
                // under `enforce`: off/observe never refuse. The gate lives HERE
                // (not in handle_noded_command) because the source_ip + the
                // per-session admission record are session-scoped. Same-node
                // citizens are ungated; an inter-node bridge must have proved
                // the member it now registers as.
                let mut refused = false;
                if state.admission_mode == AdmissionMode::Enforce
                    && bus_msg.command_name() == Some("noded.register")
                    // Fixed names use stricter local checks below, with their
                    // own refusal even for an admitted mesh peer.
                    && !state.name_owners.contains_key(bus_msg.from_addr().unwrap_or(""))
                    && state
                        .unit_names
                        .required_instance(bus_msg.from_addr().unwrap_or(""))
                        .is_none()
                {
                    let from = bus_msg.from_addr().unwrap_or("").to_string();
                    let (verified, epoch) = match &state.authority.load().posture {
                        crate::authority::Posture::Verified(a) => (true, a.epoch),
                        crate::authority::Posture::Unverified { .. } => (false, 0),
                    };
                    let mut current_admission = state.session_admission.clone();
                    current_admission.admitted_node = admitted_delivery_peer(&state, source_ip);
                    match register_gate_decision(
                        state.peer_context.is_local(),
                        &state.bind,
                        state.admission_mode,
                        state.mesh_bound,
                        verified,
                        &from,
                        &current_admission,
                    ) {
                        RegisterGate::Ungated => {
                            tracing::debug!(
                                from = %from,
                                "enforce: same-node register, ungated (§4 local citizen)"
                            );
                        }
                        RegisterGate::Admit(node) => {
                            if !track_mesh_session(
                                &state,
                                &anon_id,
                                &source_ip_str,
                                &tx,
                                &close_signal,
                            )
                            .await
                            {
                                break;
                            }
                            emit_admission_admitted(&state, &node, &source_ip_str, epoch, &anon_id);
                        }
                        RegisterGate::Refuse {
                            detail,
                            source_node,
                            synth_observed,
                        } => {
                            // A session that never answered gets its observed
                            // record HERE (process_admit_response only fires on
                            // a response). unproven = no proof; would-refuse =
                            // a proof was seen but rejected.
                            if synth_observed {
                                let verdict = if detail == "no-proof" {
                                    "unproven"
                                } else {
                                    "would-refuse"
                                };
                                emit_admission_observed(
                                    &state,
                                    verdict,
                                    detail,
                                    &source_node,
                                    &source_ip_str,
                                    &anon_id,
                                    epoch,
                                    "",
                                );
                            }
                            emit_admission_refused(
                                &state,
                                detail,
                                &source_node,
                                &source_ip_str,
                                epoch,
                                &anon_id,
                                false,
                            );
                            let mut resp = BusMessage::new()
                                .with_header("type", "response")
                                .with_header("from", "noded")
                                .with_header("rc", "10")
                                .with_header("command", "noded.register")
                                .with_header("error", &format!("admission refused: {detail}"));
                            if let Some(id) = bus_msg.get("id") {
                                resp.set("id", id);
                            }
                            if let Some(service) = service_name.as_deref() {
                                resp.set("to", service);
                            }
                            let observing = state.observe.is_active();
                            if observing {
                                canonicalize_connection_from(&mut bus_msg, service_name.as_deref());
                                state.observe.observe(Observation::canonical(
                                    ObserveDirection::Local,
                                    ObserveOutcome::Rejected,
                                    &bus_msg,
                                    bus_msg.get("id"),
                                ));
                            }
                            let response_wire = resp.to_wire();
                            if observing {
                                let response_outcome = match tx.try_send(response_wire.clone()) {
                                    Ok(()) => ObserveOutcome::Delivered,
                                    Err(mpsc::error::TrySendError::Full(_)) => {
                                        ObserveOutcome::Dropped
                                    }
                                    Err(mpsc::error::TrySendError::Closed(_)) => {
                                        ObserveOutcome::Rejected
                                    }
                                };
                                state.observe.observe(Observation::from_message(
                                    ObserveDirection::Local,
                                    response_outcome,
                                    &resp,
                                    &response_wire,
                                    bus_msg.get("id"),
                                ));
                            } else {
                                let _ = tx.try_send(response_wire);
                            }
                            refused = true;
                            // 2-c-2d: full isolation — close the session, don't
                            // just deny the name (the §9a finding).
                            close_after_refuse = true;
                        }
                    }
                }
                if !refused {
                    let mesh_connection = bus_msg.get("broker_connection").map(str::to_owned);
                    let admitted_peer = {
                        let (_fence, registry) = fenced_registry_read(&state).await;
                        admitted_delivery_peer(&state, source_ip).filter(|peer| {
                            service_name
                                .as_deref()
                                .and_then(|name| registry.get(name))
                                .is_some_and(|entry| entry.same_channel(&tx))
                                && (state.admission_mode != AdmissionMode::Enforce
                                    || service_name.as_deref()
                                        == Some(format!("bridge-{peer}").as_str()))
                        })
                    };
                    stamp_broker_origin(
                        &mut bus_msg,
                        broker_origin_from_context(&state.peer_context),
                    );
                    bus_msg.set("broker_connection", &broker_connection);
                    if let Some(peer) = admitted_peer {
                        bus_msg.set("broker_peer", &peer);
                        if let Some(id) = mesh_connection
                            .as_deref()
                            .filter(|id| valid_connection_stamp(id))
                        {
                            bus_msg.set("broker_connection", &format!("{peer}/{id}"));
                        }
                    }
                    let mut command_outcome = ObserveOutcome::BrokerHandled;
                    let mut builtin_input;
                    let input = if let Some((_, _, Some(verdict))) = &gate_evaluation {
                        builtin_input = bus_msg.clone();
                        attach_remote_verdict(&mut builtin_input, Some(verdict));
                        &builtin_input
                    } else {
                        &bus_msg
                    };
                    handle_noded_command(
                        input,
                        &tx,
                        &state,
                        service_name,
                        &anon_id,
                        &state.peer_context,
                        &mut command_outcome,
                    )
                    .await;
                    // The command handler consumes the caller's original
                    // `from` (notably for register). Rewriting it afterwards
                    // exists only to produce canonical observation metadata,
                    // so zero-subscriber command handling stops at this one
                    // relaxed load.
                    let audit = gate_evaluation.as_ref().map(|(_, audit, _)| audit);
                    if state.observe.is_active() && !audit.is_some_and(|audit| !audit.record) {
                        match service_name.as_deref() {
                            Some(service) => bus_msg.set("from", service),
                            None => {
                                bus_msg.headers.remove("from");
                            }
                        }
                        state.observe.observe(
                            Observation::canonical(
                                if audit.is_some() {
                                    ObserveDirection::MeshIn
                                } else {
                                    ObserveDirection::Local
                                },
                                command_outcome,
                                &bus_msg,
                                bus_msg.get("id"),
                            )
                            .with_optional_peer(audit.map(|audit| audit.node.as_str()))
                            .with_operator_fields(audit.and_then(|audit| audit.fields.as_ref())),
                        );
                    }
                }
            }
            Route::LocalService(local_service) => {
                let mesh_connection = bus_msg.get("broker_connection").map(str::to_owned);
                let mesh_protected = bus_msg.get("broker_protected") == Some("true");
                let mesh_from = bus_msg
                    .get(crate::subscription::MESH_FROM_HEADER)
                    .map(str::to_owned);
                let observing = state.observe.is_active();
                let correlation_id = if observing {
                    bus_msg.get("id").map(ToString::to_string)
                } else {
                    None
                };
                canonicalize_routed_from_in_place(&mut bus_msg, service_name.as_deref());
                let origin = broker_origin_from_context(&state.peer_context);
                stamp_broker_origin(&mut bus_msg, origin);
                bus_msg.set("broker_connection", &broker_connection);
                let canonical_text = bus_msg.to_wire();
                let canonical_message = observing.then(|| bus_msg.clone());
                // `route_local` mutates `bus_msg`'s `id` to the broker-local
                // rewrite. Use the wire bytes it returns (id-rewritten) for
                // the tap so observers see exactly what the target service
                // saw — not the caller's pre-rewrite id, which would
                // disagree with the response wire the broker emits.
                let route_result = route_local(
                    &state,
                    local_service,
                    &mut bus_msg,
                    &tx,
                    service_name.as_deref(),
                    source_ip,
                    mesh_from.as_deref(),
                    mesh_connection.as_deref(),
                    mesh_protected,
                    assertion,
                )
                .await;
                let observed_wire = route_result
                    .forwarded_wire
                    .as_deref()
                    .unwrap_or(&canonical_text);
                let observation = (observing
                    && !route_result
                        .audit
                        .as_ref()
                        .is_some_and(|audit| !audit.record))
                .then(|| {
                    let audit = route_result.audit.as_ref();
                    Observation::from_message(
                        if audit.is_some() {
                            ObserveDirection::MeshIn
                        } else {
                            ObserveDirection::Local
                        },
                        route_result.outcome,
                        canonical_message
                            .as_ref()
                            .filter(|_| route_result.forwarded_wire.is_none())
                            .unwrap_or(&bus_msg),
                        observed_wire,
                        correlation_id.as_deref(),
                    )
                    .with_class(route_result.traffic_class)
                    .with_optional_peer(audit.map(|audit| audit.node.as_str()))
                    .with_operator_fields(audit.and_then(|audit| audit.fields.as_ref()))
                });
                observe_routed_frame(
                    &state,
                    observed_wire,
                    route_result.target_tx.as_ref(),
                    route_result.traffic_class,
                    observation,
                )
                .await;
            }
            Route::RemoteMesh { target } => {
                if !state.peer_context.is_local() && state.frame_policy != AdmissionMode::Off {
                    frame_refused(
                        "remote-origin-relay",
                        state
                            .peer_context
                            .mesh_peer()
                            .map(|(node, _)| node)
                            .unwrap_or(""),
                        &source_ip_str,
                        state.frame_policy,
                    );
                    if state.frame_policy == AdmissionMode::Enforce {
                        break;
                    }
                }
                // Check only; MeshPeers::call/send owns the single decrement.
                if let Err(reason) = bus_msg.check_mesh_forward() {
                    frame_refused(reason, target.name(), &source_ip_str, state.frame_policy);
                    continue;
                }
                canonicalize_routed_from_in_place(&mut bus_msg, service_name.as_deref());
                bus_msg.set("broker_connection", &broker_connection);
                if state.observe.traffic_class().protected()
                    || state.protected_responses.load(Ordering::Acquire)
                {
                    bus_msg.set("broker_protected", "true");
                }
                // Only a local registered source acquires a direct-hop service
                // assertion. A relay cannot borrow this node's clipboard grant.
                if state.peer_context.is_local()
                    && let Some(service) = service_name.as_deref()
                    && valid_service_name(service)
                    && state
                        .registry
                        .read()
                        .await
                        .get(service)
                        .is_some_and(|entry| entry.same_channel(&tx))
                {
                    bus_msg.set(crate::subscription::MESH_FROM_HEADER, service);
                }
                // The request clone and canonical wire have no delivery
                // consumer: retain them only while observation is active.
                // With no subscribers this relaxed load is the complete
                // observation cost of mesh egress.
                let pending_observation = if state.observe.is_active() {
                    Some(PendingMeshObservation {
                        manager: state.observe.clone(),
                        request: bus_msg.clone(),
                        canonical_wire: bus_msg.to_wire(),
                        correlation_id: bus_msg.get("id").map(ToString::to_string),
                        peer: target.name().to_owned(),
                    })
                } else {
                    None
                };
                // The assertion consumed at ingress is never forwarded. Only
                // a Unix connection on this broker can create a new assertion.
                let mut origin_assertion = None;
                if let Some(account) = &state.origin_account
                    && !bus_msg.command_name().is_some_and(|command| {
                        if state.remote_identity_mode == AdmissionMode::Off {
                            // Preserve the original exemptions even for discovery
                            // calls addressed to ordinary services.
                            !matches!(command, "HELP" | "app.describe")
                                && !command.starts_with("noded.allow.")
                                && commands::BROKER_CONTROL_VERBS.contains(&command)
                        } else {
                            remote_gate::EXEMPT.contains(&command)
                        }
                    })
                {
                    let mut agent = AgentMarker::Unclassified;
                    if let Some(service) = service_name.as_deref()
                        && let Some(entry) = state.registry.read().await.get(service)
                        && entry.same_channel(&tx)
                        && entry
                            .info
                            .meta
                            .get(bus::native_session::DECLARED_AGENT)
                            .and_then(serde_json::Value::as_bool)
                            == Some(true)
                    {
                        agent = AgentMarker::Agent;
                    }
                    let claim = OriginAssertion {
                        origin_node: state.node_name.clone(),
                        broker_epoch: state.broker_epoch,
                        account: account.clone(),
                        session: state
                            .principal
                            .as_ref()
                            .and_then(|p| p.session.as_ref())
                            .map(|session| AssertedSession {
                                id: session.instance_id,
                                role: session.role,
                            }),
                        agent,
                    };
                    match claim.encode() {
                        Ok(encoded) => {
                            bus_msg.set(ORIGIN_ASSERTION_HEADER, &encoded);
                            origin_assertion = Some(claim);
                        }
                        Err(error) => {
                            tracing::error!(%error, "Cannot encode origin assertion");
                            if !one_way_event && let Some(id) = bus_msg.get("id") {
                                let reply = identity_refusal(id, "origin_assertion_unavailable");
                                let _ = tx.try_send(reply.to_wire());
                            }
                            continue;
                        }
                    }
                }
                let mesh = state.mesh.clone();
                let peer = target.into_peer();
                let caller_history = state.remote_gate.is_some() && state.peer_context.is_local();
                let caller_registry = state.registry.clone();
                let caller_node = state.node_name.clone();
                if one_way_event {
                    tokio::spawn(async move {
                        let result = mesh.send(peer, bus_msg).await;
                        if let Some(observation) = pending_observation {
                            let caller = caller_history.then(|| {
                                remote_gate::caller(
                                    &caller_registry,
                                    &caller_node,
                                    origin_assertion.as_ref(),
                                    None,
                                    Some("local-unix"),
                                    None,
                                )
                            });
                            observation.observe_egress(
                                if result.is_ok() {
                                    ObserveOutcome::Delivered
                                } else {
                                    ObserveOutcome::Rejected
                                },
                                caller.as_ref(),
                            );
                        }
                    });
                    continue;
                }
                let tx_clone = tx.clone();
                let response_peer = peer.name.clone();
                let response_address = peer.noded_addr().to_string();
                let response_mode = state.frame_policy;
                let response_node = state.node_name.clone();
                let msg_id = bus_msg.get("id").map(|s| s.to_string());
                tokio::spawn(async move {
                    match mesh.call_with_verdict(peer, bus_msg).await {
                        Ok(mesh::MeshReply {
                            message: mut resp,
                            verdict,
                        }) => {
                            let permitted = mesh_frame_allowed(
                                &resp,
                                &response_peer,
                                &response_node,
                                &response_address,
                                response_mode,
                            );
                            if let Some(observation) = pending_observation.as_ref()
                                && (permitted || caller_history)
                            {
                                let verdict = verdict
                                    .as_ref()
                                    .ok()
                                    .and_then(Option::as_ref)
                                    .filter(|_| permitted);
                                let caller = caller_history.then(|| {
                                    remote_gate::caller(
                                        &caller_registry,
                                        &caller_node,
                                        origin_assertion.as_ref(),
                                        None,
                                        Some("local-unix"),
                                        verdict,
                                    )
                                });
                                observation.observe_egress(
                                    if permitted {
                                        ObserveOutcome::Delivered
                                    } else {
                                        ObserveOutcome::Rejected
                                    },
                                    caller.as_ref(),
                                );
                            }
                            if !permitted {
                                return;
                            }
                            stamp_broker_origin(&mut resp, BrokerOrigin::Mesh);
                            strip_identity_headers(&mut resp);
                            if broker_only_session_event(&resp) {
                                return;
                            }
                            let response_wire = resp.to_wire();
                            if let Some(observation) = pending_observation.as_ref() {
                                let outcome = match tx_clone.try_send(response_wire.clone()) {
                                    Ok(()) => ObserveOutcome::Delivered,
                                    Err(mpsc::error::TrySendError::Full(_)) => {
                                        ObserveOutcome::Dropped
                                    }
                                    Err(mpsc::error::TrySendError::Closed(_)) => {
                                        ObserveOutcome::Rejected
                                    }
                                };
                                observation.manager.observe(
                                    Observation::from_message(
                                        ObserveDirection::MeshIn,
                                        outcome,
                                        &resp,
                                        &response_wire,
                                        observation.correlation_id.as_deref(),
                                    )
                                    .with_peer(&observation.peer),
                                );
                            } else {
                                let _ = tx_clone.try_send(response_wire);
                            }
                        }
                        Err(e) => {
                            if let Some(observation) = pending_observation.as_ref() {
                                let caller = caller_history.then(|| {
                                    remote_gate::caller(
                                        &caller_registry,
                                        &caller_node,
                                        origin_assertion.as_ref(),
                                        None,
                                        Some("local-unix"),
                                        None,
                                    )
                                });
                                observation
                                    .observe_egress(ObserveOutcome::Rejected, caller.as_ref());
                            }
                            let mut err = BusMessage::new()
                                .with_header("rc", "10")
                                .with_header("type", "response")
                                .with_header("error", &format!("Mesh bridge error: {e}"));
                            if let Some(ref id) = msg_id {
                                err.set("id", id);
                            }
                            if let Some(observation) = pending_observation.as_ref() {
                                deliver_observed_peer_response(
                                    &observation.manager,
                                    &tx_clone,
                                    &err,
                                    ObserveDirection::MeshIn,
                                    msg_id.as_deref(),
                                    Some(&observation.peer),
                                );
                            } else {
                                let _ = tx_clone.try_send(err.to_wire());
                            }
                        }
                    }
                });
            }
            Route::UnknownMeshNode { .. }
            | Route::CrossMeshRefused { .. }
            | Route::MalformedAddress { .. }
                if one_way_event =>
            {
                observe_rejected_local_route(&state.observe, &mut bus_msg, service_name.as_deref());
            }
            Route::UnknownMeshNode { node } => {
                let mut err = BusMessage::new()
                    .with_header("rc", "10")
                    .with_header("type", "response")
                    .with_header("error", &format!("Unknown mesh node: '{node}'"));
                if let Some(id) = bus_msg.get("id") {
                    err.set("id", id);
                }
                observe_rejected_local_route(&state.observe, &mut bus_msg, service_name.as_deref());
                deliver_observed_response(
                    &state.observe,
                    &tx,
                    &err,
                    ObserveDirection::Local,
                    bus_msg.get("id"),
                );
            }
            Route::CrossMeshRefused { addr } => {
                // SPEC 01 §4.2 cross-mesh routing is reserved-but-refused at
                // both ends until federation transport (and the SPEC 10
                // remote-service identity model) is designed. Refuse at the
                // egress router with a clear error so callers don't silently
                // get fallback delivery to a same-named local service.
                let mut err = BusMessage::new()
                    .with_header("rc", "10")
                    .with_header("type", "response")
                    .with_header(
                        "error",
                        &format!("cross-mesh routing not implemented: '{addr}'"),
                    );
                if let Some(id) = bus_msg.get("id") {
                    err.set("id", id);
                }
                observe_rejected_local_route(&state.observe, &mut bus_msg, service_name.as_deref());
                deliver_observed_response(
                    &state.observe,
                    &tx,
                    &err,
                    ObserveDirection::Local,
                    bus_msg.get("id"),
                );
            }
            Route::MalformedAddress { addr } => {
                // The target *looks* like an Bus address (it contains
                // `.` or `@`) but the parser rejected it. Refuse rather
                // than falling back to local-service lookup — see the
                // route-resolution comment above.
                let mut err = BusMessage::new()
                    .with_header("rc", "10")
                    .with_header("type", "response")
                    .with_header("error", &format!("Invalid Bus target: '{addr}'"));
                if let Some(id) = bus_msg.get("id") {
                    err.set("id", id);
                }
                observe_rejected_local_route(&state.observe, &mut bus_msg, service_name.as_deref());
                deliver_observed_response(
                    &state.observe,
                    &tx,
                    &err,
                    ObserveDirection::Local,
                    bus_msg.get("id"),
                );
            }
        }
        // SPEC 13 §9a (2-c-2d) — a refused inter-node register fully isolates the
        // session: close the socket (break the read loop → cleanup below) instead
        // of leaving it open to un-authed builtins / anonymous routing. The rc=10
        // was already queued on `tx`; the awaits in cleanup let `send_task` flush
        // it before the socket drops (best-effort, as for any close).
        if close_after_refuse {
            tracing::debug!("enforce: closing refused inter-node session (§9a 2-c-2d)");
            break;
        }
    }
}

/// Release everything a connection holds, whichever way it ended.
async fn end_connection(
    state: AppState,
    tx: mpsc::Sender<String>,
    channel_id: HexBytes<16>,
    anon_id: String,
    service_name: Option<String>,
    challenge_id: Option<String>,
    send_task: tokio::task::JoinHandle<()>,
) {
    if let Some(p) = &state.principal {
        let mut reg = state.registry.write().await;
        state
            .sessions
            .lock()
            .await
            .disconnect(p.connection_id, &mut reg);
    }
    state.sessions.lock().await.close_outbox(channel_id);

    // SPEC 13 §5.5 (2-c-2c) — drop this session from the live gated set. A
    // reload teardown that selected this session already drained its pending +
    // removed it (so the §14 drain below finds none → no duplicate fate emit);
    // a natural disconnect removes it here. Harmless no-op for an untracked
    // (Unix / never-admitted) session.
    state.live_sessions.write().await.remove(&anon_id);

    // SPEC 13 §14 / §7.8 B3 — delivery-on-reconnect instrumentation (slice
    // 2-c-0, posture `off`). Any request this session had in flight to a local
    // service is abandoned on drop: its reply will never reach the now-dead
    // caller (silent-drop). Record one `delivery.inflight_fate{cause:session-churn}`
    // per abandoned request so the §14 natural-churn delivery contract is
    // characterised before B3 closes. The per-entry `class` (captured at
    // register) is reported as-is — the table holds only id-bearing messages
    // (id-less fire-and-forget `control` frames never enter it). `cause` is
    // session-churn only (no admission-refused / reload-teardown until enforce,
    // §14); `id` is the broker-local `noded-<u64>` correlator; idempotency is
    // unsupported in 2-c-0, so the schema's `idempotency_key` is omitted.
    //
    // Known bounded undercount: if a reply `take()`s an entry in the narrow
    // window between this session's read loop exiting and this drain running,
    // that entry is gone from the table and not counted here — its reply is
    // discarded when `send_task` is aborted below, but the caller's receiver is
    // still alive in that window so the responder cannot reliably distinguish it
    // (a `TrySendError::Closed` only appears after the abort). Detecting it would
    // need an explicit per-session closed flag in every pending entry — outsized
    // for a microsecond race in best-effort characterisation telemetry, so it is
    // documented rather than chased. The dominant population (an rpc in flight
    // when the caller drops, reply not yet arrived) is captured reliably here.
    let peer_label = service_name.as_deref().unwrap_or(&anon_id);
    let drop_epoch = match &state.authority.load().posture {
        crate::authority::Posture::Verified(a) => a.epoch,
        crate::authority::Posture::Unverified { .. } => 0,
    };
    for (broker_id, p) in state.pending_responses.drain_for_channel(&tx).await {
        tracing::info!(
            event = "delivery.inflight_fate",
            class = p.class,
            cause = "session-churn",
            id = %broker_id,
            caller_id = %p.caller_id,
            fate = "silent-drop",
            duplicate_suppressed = false,
            peer = %peer_label,
            session_id = %anon_id,
            epoch = drop_epoch,
            "in-flight request abandoned on session drop (§14 B3 churn instrumentation)"
        );
    }

    // SPEC 02 §4.2: observation is connection-owned, never retained across a
    // reconnect. This also purges every queued event before the socket writer
    // is aborted below.
    state.observe.remove_owner(&tx);

    // Broker cleanup: use the peer's stable identity (registered service name
    // if any, else the synthesized anon id) so subscription removal matches
    // what was used on registration, AND scope teardown to THIS connection's
    // channel (`&tx`) so a name a newer connection re-registered (after a
    // route_local prune or citizen restart) is not collaterally torn down —
    // the SPEC 12 §15.5 impersonation window on the subscription side.
    // Dispatch any topic.idle notifications that fire as a result.
    let peer_id = service_name.as_deref().unwrap_or(&anon_id);
    let idle_notices = state.broker.remove_peer(peer_id, &tx).await;
    dispatch_notifications(&state, &idle_notices).await;

    if let Some(name) = &service_name {
        // Same-channel guard: a new connection may already have taken
        // over this name (after the prior route_local cleanup removed
        // our stale entry and another peer legitimately re-registered).
        // Removing by name alone would silently strip the new owner —
        // reopening the SPEC 12 §15.5 impersonation window.
        let mut reg_w = state.registry.write().await;
        let removed = if reg_w
            .get(name)
            .map(|cur| cur.same_channel(&tx))
            .unwrap_or(false)
        {
            reg_w.remove(name).is_some()
        } else {
            false
        };
        drop(reg_w);
        if removed {
            tracing::info!("Service '{}' disconnected", name);
            emit_props_change(&state, &format!("disconnect:{name}")).await;
        }
    }

    // SPEC 13 §9a (2-c-1b) — free this session's outstanding challenge if it
    // was never answered (a no-op if already taken). Bounds the table.
    if let Some(id) = &challenge_id {
        state.challenge_table.reap(id).await;
    }

    send_task.abort();
    let _ = send_task.await;
}

/// SPEC 07 §3 — re-collect the noded props snapshot and let the change bus
/// emit `props.changed` events for any leaves that moved since the last
/// observation. Called at every known mutation site (register, disconnect).
async fn emit_props_change(state: &AppState, cause: &str) {
    let _turn = state.change_bus.turn().await;
    let snap = collect_props(state).await;
    #[cfg(test)]
    state.change_bus.captured().await;
    state.change_bus.observe(&snap, cause).await;
}

/// Every full snapshot carries the sampled Bus activity reading, so no
/// reader can see the idle default by accident.
async fn collect_props(state: &AppState) -> crate::props::NodedPropsSnapshot {
    let mut snapshot = crate::props::collect(
        state.started,
        &state.started_at,
        &state.bind,
        &state.node_name,
        &state.log_level,
        &state.registry,
        &state.broker,
    )
    .await;
    snapshot.activity = state.change_bus.activity_reading();
    snapshot
}

/// Route broker-emitted notifications (topic.active / topic.idle) to their
/// target peers. Looks up each target in the registry; for anonymous
/// publishers the target_peer is their synthesized anon id, which will NOT
/// be in the registry (anonymous peers aren't registered) — those
/// notifications are dropped silently, which is correct because the anon
/// peer's connection is addressed by the tx handle the broker already holds
/// via last_publisher_tx, not via the registry. Registered publishers hit
/// the registry path.
async fn dispatch_notifications(_state: &AppState, notices: &[Notification]) {
    if notices.is_empty() {
        return;
    }
    // Deliver directly via the notification's captured Sender. This works
    // uniformly for registered services AND anonymous publishers — both
    // have their outbound channel captured in `target_tx` at the moment
    // the notification was built by the broker, so no registry lookup is
    // needed. The previous implementation used `registry.get(target_peer)`
    // which silently dropped notifications for anonymous publishers (they
    // are never in the registered-services map), breaking topic.idle and
    // topic.active delivery for the entire anonymous-publisher use case.
    //
    // `try_send` may fail on slow-consumer (channel full) or closed-peer;
    // both are logged but non-fatal. The sender is an unbounded/bounded
    // mpsc::Sender and a failure here means the target peer is either
    // dropped or wedged — in either case there's nothing more this path
    // can do, and the peer will be cleaned up on its next disconnect.
    for notice in notices {
        if let Err(e) = notice.target_tx.try_send(notice.wire.clone()) {
            tracing::warn!(
                target_peer = %notice.target_peer,
                error = ?e,
                "Failed to dispatch notification to peer"
            );
        }
    }
}

/// SPEC 12 §15.5 / C10c BLOCKER — defense-in-depth wire-trust gate.
///
/// Rewrites the `from` header to the broker-authenticated connection
/// identity before the message is forwarded to another service:
///
/// - `Some(peer)`: connection registered via `noded.register`; the
///   wire `from` (whatever the caller put there) is replaced with
///   `peer`. The receiving service can then trust
///   `IncomingCommand.from` as the authenticated identity.
/// - `None`: anonymous connection (no `noded.register`); the `from`
///   header is **removed entirely** rather than rewritten to the
///   synthesised `anon-*` id. Two reasons:
///   1. The receiving service's `PeerIdentity::service_name` is set
///      from `IncomingCommand.from` (e.g. `mix-maild::bus::mod`'s
///      `dispatch_props`); leaving an `anon-*` string there would
///      look like a registered service to `service_name`-keyed auth
///      policies and to the C10c granter's `target_peer` derivation.
///   2. The right primitive for "give me a not-empty identity for
///      this anonymous connection" is the connection-scoped `anon_id`
///      already used by broker-internal operations
///      (`subscription::synth_anon_id`); rewriting `from` to that
///      would conflate transport identity with application identity.
///
/// Re-serialises `msg` to a fresh wire string so `route_local`'s raw
/// forward and `broadcast_tap`'s observers all see the canonical
/// `from`. The original `text` is returned only when the message
/// already lacked a `from` header and we're in the anonymous case —
/// avoids a redundant round-trip through `to_wire` for the common
/// well-formed-anonymous case.
#[cfg(test)]
fn canonicalize_routed_from(
    msg: &mut BusMessage,
    peer_id: Option<&str>,
    original_text: &str,
) -> String {
    let origin_removed = strip_broker_origin(msg);
    match peer_id {
        Some(reg) => {
            msg.set("from", reg);
            msg.to_wire()
        }
        None => {
            if msg.headers.remove("from").is_some() || origin_removed {
                msg.to_wire()
            } else {
                original_text.to_string()
            }
        }
    }
}

/// Canonicalise routed identity without serialising. Mesh routing consumes an
/// [`BusMessage`] rather than wire text, so serialising here would exist solely
/// to feed observation. Callers that need observation serialise only after
/// their [`ObserveManager::is_active`] gate.
fn canonicalize_routed_from_in_place(msg: &mut BusMessage, peer_id: Option<&str>) {
    strip_broker_origin(msg);
    strip_principal(msg);
    match peer_id {
        Some(service) => msg.set("from", service),
        None => {
            msg.headers.remove("from");
        }
    }
}

fn canonicalize_connection_from(message: &mut BusMessage, service_name: Option<&str>) {
    strip_broker_origin(message);
    strip_principal(message);
    match service_name {
        Some(service) => message.set("from", service),
        None => {
            message.headers.remove("from");
        }
    }
}

fn next_broker_connection(epoch: HexBytes<16>) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let counter = NEXT
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .expect("connection counter exhausted");
    let epoch = epoch
        .0
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!("{epoch}-{counter}")
}

fn broker_origin_from_context(context: &bus::native_session::PeerContext) -> BrokerOrigin {
    if context.is_local() {
        BrokerOrigin::Local
    } else {
        BrokerOrigin::Mesh
    }
}

fn valid_connection_stamp(id: &str) -> bool {
    !id.is_empty() && id.len() <= 192 && id.bytes().all(|b| b.is_ascii_graphic())
}

// Called only for frames received through a current admitted mesh link.
fn stamp_mesh_connection(message: &mut BusMessage, peer: &str, connection: Option<&str>) {
    stamp_broker_origin(message, BrokerOrigin::Mesh);
    message.set("broker_peer", peer);
    if let Some(id) = connection.filter(|id| valid_connection_stamp(id)) {
        message.set("broker_connection", &format!("{peer}/{id}"));
    }
}

/// Caller holds delivery_fence through enqueue and the registry read lock
/// proving that the registered bridge still belongs to this connection.
fn admitted_delivery_peer(state: &AppState, _source_ip: std::net::IpAddr) -> Option<String> {
    let (node, _) = state.peer_context.mesh_peer()?;
    let authority = state.authority.load();
    mesh_trust::identity::link_refusal(&state.peer_context, &authority.keys, &authority.tls_keys)
        .is_none()
        .then(|| node.to_owned())
}

fn authenticated_registration_peer(
    state: &AppState,
    connection: &bus::native_session::PeerContext,
) -> Option<String> {
    let (node, key) = connection.mesh_peer()?;
    let authenticated = match &connection.transport {
        Some(TransportIdentity::Mesh { admission, .. }) => {
            admission.response_seen
                && admission.last_detail.is_none()
                && admission.admitted_node.as_deref() == Some(node)
                && admission.identity == connection.identity
        }
        Some(TransportIdentity::MeshTls { member, d2_key, .. }) => member == node && d2_key == key,
        _ => false,
    };
    let authority = state.authority.load();
    (authenticated
        && mesh_trust::identity::link_refusal(connection, &authority.keys, &authority.tls_keys)
            .is_none())
    .then(|| node.to_owned())
}

fn reserved_name_refusal(mut response: BusMessage) -> BusMessage {
    response.set("rc", "10");
    response.set("error", "reserved_name");
    response.body = r#"{"error":"reserved_name"}"#.into();
    response
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RegistrationRefusal {
    name: String,
    uid: Option<u32>,
    pid: Option<u32>,
    transport: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

fn name_owner_refusal(
    owners: &HashMap<String, u32>,
    name: &str,
    peer: &bus::native_session::PeerContext,
) -> Option<RegistrationRefusal> {
    let owner = owners.get(name)?;
    if let bus::native_session::PeerIdentity::UnixPeer { uid, .. } = &peer.identity
        && (*uid == 0 || uid == owner)
    {
        return None;
    }
    Some(registration_refusal(name, peer, None))
}

fn registration_refusal(
    name: &str,
    peer: &bus::native_session::PeerContext,
    reason: Option<String>,
) -> RegistrationRefusal {
    let (uid, pid, transport) = match &peer.identity {
        bus::native_session::PeerIdentity::UnixPeer { uid, pid } => {
            (Some(*uid), Some(*pid), "unix")
        }
        _ => (
            None,
            None,
            match &peer.transport {
                Some(TransportIdentity::LegacyTcp { .. }) => "tcp-websocket",
                Some(TransportIdentity::Mesh { .. }) => "mesh-websocket",
                Some(TransportIdentity::MeshTls { .. }) => "mesh-tls",
                _ => "non-unix",
            },
        ),
    };
    RegistrationRefusal {
        name: name.into(),
        uid,
        pid,
        transport: transport.into(),
        reason,
    }
}

fn resolve_name_owners(
    network: Option<&config::node::NodedConfig>,
) -> Result<HashMap<String, u32>> {
    network.into_iter().flat_map(|n| &n.name_owners).map(|(name, account)| {
        let account_c = std::ffi::CString::new(account.as_str())?;
        // Reentrant NSS lookup: no process-global passwd storage or /etc/passwd-only assumption.
        let mut size = 16384;
        loop {
            let mut buffer = vec![0u8; size];
            let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
            let mut result = std::ptr::null_mut();
            let rc = unsafe { libc::getpwnam_r(account_c.as_ptr(), entry.as_mut_ptr(),
                buffer.as_mut_ptr().cast(), buffer.len(), &mut result) };
            if rc == libc::ERANGE && size < 1024 * 1024 { size *= 2; continue; }
            anyhow::ensure!(rc == 0 && !result.is_null(),
                "noded.name_owners: cannot resolve account {account:?} for {name:?} (NSS rc {rc})");
            return Ok((name.clone(), unsafe { entry.assume_init() }.pw_uid));
        }
    }).collect()
}

// Fence writers hold no async registry or session lock, so a fence reader
// blocking while holding one cannot deadlock with a writer. Never await an
// async lock while fenced. Registry writers retain their FIFO turn and only
// TRY the fence while holding it, releasing the registry before waiting so
// other registry users can progress during a reload.
async fn fenced_registry_read(state: &AppState) -> FencedRegistryRead<'_> {
    loop {
        {
            let fence = state
                .delivery_fence
                .read()
                .expect("delivery fence poisoned");
            if let Ok(registry) = state.registry.try_read() {
                return (fence, registry);
            }
        }
        drop(state.registry.read().await);
    }
}

async fn fenced_registry_write(state: &AppState) -> FencedRegistryWrite<'_> {
    loop {
        // Retain our FIFO turn. Dropping the awaited guard and retrying
        // try_write lets two queued writers hand the lock back and forth
        // forever: each try_write loses to the other queued writer.
        let registry = state.registry.write().await.unchanged();
        if let Ok(fence) = state.delivery_fence.try_read() {
            return (fence, registry);
        }
        // Release the registry before waiting so other registry users can
        // progress while a reload holds the fence.
        drop(registry);
        drop(
            state
                .delivery_fence
                .read()
                .expect("delivery fence poisoned"),
        );
    }
}

async fn fenced_delivery_read<'a>(
    state: &'a AppState,
    service: &str,
    protected: bool,
) -> FencedDeliveryRead<'a> {
    loop {
        {
            let fence = state
                .delivery_fence
                .read()
                .expect("delivery fence poisoned");
            if let Ok(registry) = state.registry.try_read() {
                let needs_sessions = state.principal.is_some()
                    || protected
                    || registry
                        .get(service)
                        .is_some_and(|e| e.traffic_class.protected());
                if !needs_sessions {
                    return (fence, registry, None);
                }
                if let Ok(sessions) = state.sessions.try_lock() {
                    return (fence, registry, Some(sessions));
                }
            }
        }
        drop(state.registry.read().await);
        drop(state.sessions.lock().await);
    }
}

fn observe_rejected_local_route(
    observe: &ObserveManager,
    message: &mut BusMessage,
    service_name: Option<&str>,
) {
    if !observe.is_active() {
        return;
    }
    canonicalize_connection_from(message, service_name);
    observe.observe(Observation::canonical(
        ObserveDirection::Local,
        ObserveOutcome::Rejected,
        message,
        message.get("id"),
    ));
}

fn refuse_broker_event(
    observe: &ObserveManager,
    tx: &mpsc::Sender<String>,
    event: &mut BusMessage,
    service_name: Option<&str>,
) {
    event.headers.remove("id");
    observe_rejected_local_route(observe, event, service_name);
    let mut reply = BusMessage::new()
        .with_header("type", "response")
        .with_header("from", "noded")
        .with_header("rc", "10")
        .with_header("error_code", "REQUEST_REQUIRED")
        .with_header(
            "error",
            "Broker commands require send. Emit targets citizen events.",
        );
    if let Some(command) = event.command_name() {
        reply.set("command", command);
    }
    deliver_observed_response(observe, tx, &reply, ObserveDirection::Local, None);
}

fn canonicalize_correlated_response(
    message: &mut BusMessage,
    caller_id: &str,
    responder_service: Option<&str>,
    caller_service: Option<&str>,
    responder_origin: BrokerOrigin,
    principal: Option<&BrokerPrincipal>,
) -> String {
    message.set("id", caller_id);
    match responder_service {
        Some(service) => message.set("from", service),
        None => {
            message.headers.remove("from");
        }
    }
    match caller_service {
        Some(service) => message.set("to", service),
        None => {
            message.headers.remove("to");
        }
    }
    stamp_broker_origin(message, responder_origin);
    // Only broker-built context enters this helper. Strip even on failure.
    if stamp_principal(message, principal).is_err() {
        strip_principal(message);
    }
    message.to_wire()
}

fn deliver_observed_response(
    observe: &ObserveManager,
    target: &mpsc::Sender<String>,
    response: &BusMessage,
    direction: ObserveDirection,
    correlation_id: Option<&str>,
) -> ObserveOutcome {
    deliver_observed_peer_response(observe, target, response, direction, correlation_id, None)
}

/// [`deliver_observed_response`] for a response that crossed the mesh, so its
/// observation names the peer.
fn deliver_observed_peer_response(
    observe: &ObserveManager,
    target: &mpsc::Sender<String>,
    response: &BusMessage,
    direction: ObserveDirection,
    correlation_id: Option<&str>,
    peer: Option<&str>,
) -> ObserveOutcome {
    let observing = observe.is_active();
    let wire = response.to_wire();
    if observing {
        let outcome = match target.try_send(wire.clone()) {
            Ok(()) => ObserveOutcome::Delivered,
            Err(mpsc::error::TrySendError::Full(_)) => ObserveOutcome::Dropped,
            Err(mpsc::error::TrySendError::Closed(_)) => ObserveOutcome::Rejected,
        };
        let observation =
            Observation::from_message(direction, outcome, response, &wire, correlation_id);
        observe.observe(match peer {
            Some(peer) => observation.with_peer(peer),
            None => observation,
        });
        outcome
    } else {
        match target.try_send(wire) {
            Ok(()) => ObserveOutcome::Delivered,
            Err(mpsc::error::TrySendError::Full(_)) => ObserveOutcome::Dropped,
            Err(mpsc::error::TrySendError::Closed(_)) => ObserveOutcome::Rejected,
        }
    }
}

/// Route a message to a registered local service. Returns the `Sender` the
/// broker tried to deliver to (whether `Ok` or `Full` — both reference the same
/// peer's channel) so the caller can pass it to `broadcast_tap` as a
/// dedup-exclude, plus the wire bytes actually delivered (id-rewritten when
/// the message carried an `id`, identical to the caller's wire otherwise) so
/// the tap observes what the target observed. The wire is only returned on
/// successful delivery (`Ok`); on `Full`/`Closed` the target did *not* receive
/// these bytes, so the wire is `None` and the caller falls back to the
/// canonical pre-route wire for the tap — observers must never see bytes the
/// target didn't. Returns `(None, None)` when the service is unknown or just
/// disconnected.
///
/// `msg` is mutated in place: a successful registry lookup with an `id`
/// rewrites `id` to a broker-local `noded-<u64>`. The response path
/// (`handle_socket`'s response branch) takes the entry by that broker id and
/// restores the caller's original id on the reply wire before forwarding —
/// so multiple anonymous callers (each starting `NodedClient::next_id` at 1)
/// don't collide on the broker's pending-response map. See
/// [`PendingResponse`] for the SPEC 18 Phase 2 WS5 incident that uncovered
/// this.
struct LocalRouteResult {
    traffic_class: TrafficClass,
    target_tx: Option<mpsc::Sender<String>>,
    forwarded_wire: Option<String>,
    outcome: ObserveOutcome,
    audit: Option<GateAudit>,
}

struct GateAudit {
    node: String,
    record: bool,
    fields: Option<serde_json::Value>,
}

fn gate_audit(
    state: &AppState,
    node: &str,
    assertion: Option<&OriginAssertion>,
    from: Option<&str>,
    decision: &remote_gate::Decision,
) -> GateAudit {
    let fields = (decision.record && state.observe.is_active()).then(|| {
        let mut caller = remote_gate::caller(
            &state.registry,
            node,
            assertion,
            from,
            (state.remote_identity_mode == AdmissionMode::Enforce && decision.refusal.is_none())
                .then_some("peer-admitted"),
            Some(&decision.verdict("")),
        );
        if decision.work_limited {
            caller["limit"] = "work".into();
        }
        serde_json::json!({"caller":caller})
    });
    GateAudit {
        node: node.into(),
        record: decision.record,
        fields,
    }
}

fn attach_remote_verdict(
    reply: &mut BusMessage,
    verdict: Option<&bus::native_session::RemoteVerdict>,
) {
    if let Some(encoded) = verdict.and_then(|verdict| verdict.encode().ok()) {
        reply.set(bus::native_session::REMOTE_VERDICT_HEADER, &encoded);
    }
}

fn remote_refusal(id: &str, refusal: &serde_json::Value) -> BusMessage {
    identity_refusal(
        id,
        refusal["error"].as_str().unwrap_or("remote_not_allowed"),
    )
    .with_body(&refusal.to_string())
}

fn configured_transport(
    authority: &crate::routing::RoutingAuthority,
    node: &str,
) -> Option<MeshTransport> {
    let route = authority.routes.resolve(node)?;
    let mut candidates = route
        .dial_candidates()
        .into_iter()
        .map(|endpoint| endpoint.transport);
    let first = candidates.next()?;
    candidates
        .all(|transport| transport == first)
        .then_some(match first {
            mesh_trust::routing::EndpointTransport::Tls => MeshTransport::Tls,
            mesh_trust::routing::EndpointTransport::WsWg => MeshTransport::WsD2,
        })
}

fn active_member(accepted: &crate::authority::Accepted, node: &str) -> bool {
    accepted
        .members_full
        .get(node)
        .is_some_and(|member| member["status"] == "active" && member["bus"] == true)
}

fn inventory_member_deleted(
    authority: &crate::routing::RoutingAuthority,
    node: &str,
) -> Option<bool> {
    let crate::authority::Posture::Verified(accepted) = &authority.posture else {
        return None;
    };
    Some(
        accepted
            .members_full
            .get(node)
            .is_none_or(|member| member["status"] == "tombstoned"),
    )
}

async fn emit_allow_change(state: &AppState, operation: &str, entry: &allows::Entry) {
    let body = serde_json::json!({"operation": operation, "allow": entry.wire()});
    let event = BusMessage::new()
        .with_header("from", "noded")
        .with_header("command", remote_gate::ALLOW_CHANGED)
        .with_header("type", "event")
        .with_body(&body.to_string());
    let fields = serde_json::json!({"allow_change":body});
    state.observe.observe(
        Observation::canonical(
            ObserveDirection::Local,
            ObserveOutcome::BrokerHandled,
            &event,
            None,
        )
        .with_operator_fields(Some(&fields)),
    );
    let (sink, _rx) = mpsc::channel(1);
    match state
        .broker
        .publish(
            remote_gate::ALLOW_CHANGED,
            &event.to_wire(),
            "noded",
            sink,
            false,
        )
        .await
    {
        Ok((_, _, notices)) => dispatch_notifications(state, &notices).await,
        Err(error) => tracing::warn!(?error, operation, "Cannot publish remote allow change"),
    }
}

async fn remote_allow_maintenance(state: AppState) {
    let mut timer = tokio::time::interval(Duration::from_secs(1));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        timer.tick().await;
        let state_io = state.clone();
        let result = tokio::task::spawn_blocking(move || {
            let gate = state_io
                .remote_gate
                .as_ref()
                .expect("timer requires allow store");
            let now = Some(datetime::Utc::now());
            let authority = state_io.authority.load();
            if !gate
                .store
                .maintenance_due(now, |node| inventory_member_deleted(&authority, node))
            {
                return Ok(Vec::new());
            }
            let _fence = state_io
                .delivery_fence
                .write()
                .expect("delivery fence poisoned");
            // Catch inside the fence so a failed sweep cannot poison delivery.
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let authority = state_io.authority.load();
                gate.store
                    .maintain(now, |node| inventory_member_deleted(&authority, node))
            }))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("allow sweep panicked")))
        })
        .await;
        match result {
            Ok(Ok(changes)) if !changes.is_empty() => {
                let state = state.clone();
                let notice = tokio::spawn(async move {
                    for (operation, entry) in changes {
                        emit_allow_change(&state, operation, &entry).await;
                    }
                });
                if let Err(error) = notice.await {
                    tracing::error!(%error, "Remote allow change notification task failed");
                }
            }
            Ok(Ok(_)) => {}
            Ok(Err(error)) => tracing::error!(%error, "Cannot maintain remote allows"),
            Err(error) => tracing::error!(%error, "Remote allow maintenance task failed"),
        }
    }
}

type AllowCommandResult = (
    Result<serde_json::Value, &'static str>,
    Option<(&'static str, allows::Entry)>,
);

fn allow_actions(enabled: bool) -> serde_json::Value {
    let actions = [
        ("allow.list", "List remote allows", "query", serde_json::json!({})),
        ("allow.show", "Show a remote allow", "query", serde_json::json!({"id": "Allow id"})),
        ("allow.revoke", "Revoke a runtime allow", "intent", serde_json::json!({"id": "Runtime allow id"})),
        ("allow.grant", "Grant a runtime allow", "intent", serde_json::json!({
            "node": "Caller node",
            "account": "Caller account",
            "service": "Target service",
            "commands": "Exact commands",
            "ids?": "Action ids",
            "agent?": "deny, allow or require. agent scope is declaration-based, unbound, until session binding",
            "transport?": "tls or ws-d2. Defaults to the active link transport",
            "seconds?": "Lifetime in seconds",
            "note?": "Operator note"
        })),
    ].into_iter().map(|(id, label, class, args)| serde_json::json!({
        "id": id, "label": label, "class": class, "args": args,
        "menu": null, "shortcut": null, "checked": null, "schema": null,
        "enabled": enabled, "reason": (!enabled).then_some("Remote policy is off")
    })).collect::<Vec<_>>();
    serde_json::json!({"actions": actions})
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AllowId {
    id: String,
}

async fn execute_allow_action(
    state: &AppState,
    connection: &bus::native_session::PeerContext,
    body: &str,
) -> AllowCommandResult {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Execute {
        id: String,
        #[serde(default = "empty_params")]
        params: serde_json::Value,
    }
    fn empty_params() -> serde_json::Value {
        serde_json::json!({})
    }
    if !identity_map_readable(connection) {
        return (Err("local_only"), None);
    }
    if body.len() > 64 * 1024 {
        return (Err("invalid_execute"), None);
    }
    let Ok(action) = serde_json::from_str::<Execute>(body) else {
        return (Err("invalid_execute"), None);
    };
    let Some(params) = action.params.as_object() else {
        return (Err("invalid_execute"), None);
    };
    match action.id.as_str() {
        "allow.grant" | "allow.revoke" => {
            let command = format!("noded.{}", action.id);
            operator_allow_command(state, connection, &command, &action.params.to_string()).await
        }
        "allow.list" if params.is_empty() => {
            operator_allow_command(state, connection, "noded.allow.list", "").await
        }
        "allow.list" => (Err("invalid_execute"), None),
        "allow.show" => {
            let Ok(selector) = serde_json::from_value::<AllowId>(action.params) else {
                return (Err("invalid_execute"), None);
            };
            let Some(gate) = &state.remote_gate else {
                return (Err("remote_policy_off"), None);
            };
            let found = gate
                .store
                .list()
                .into_iter()
                .find(|row| row["id"] == selector.id);
            (found.ok_or("unknown_allow"), None)
        }
        _ => (Err("unknown_action"), None),
    }
}

async fn operator_allow_command(
    state: &AppState,
    connection: &bus::native_session::PeerContext,
    command: &str,
    body: &str,
) -> AllowCommandResult {
    if !identity_map_readable(connection) {
        return (Err("local_only"), None);
    }
    let Some(gate) = &state.remote_gate else {
        return (Err("remote_policy_off"), None);
    };
    if command == "noded.allow.list" {
        return (Ok(serde_json::json!(gate.store.list())), None);
    }
    if body.len() > 64 * 1024 {
        return (Err("invalid_allow"), None);
    }
    let state = state.clone();
    let command = command.to_owned();
    let body = body.to_owned();
    let live = state.live_sessions.read().await;
    let sessions = live
        .values()
        .filter(|session| !session.tx.is_closed())
        .map(|session| bus::native_session::PeerContext {
            identity: session.identity.clone(),
            transport: session.transport.clone(),
            address: None,
        })
        .collect::<Vec<_>>();
    drop(live);
    tokio::task::spawn_blocking(move || {
        let _fence = state
            .delivery_fence
            .write()
            .expect("delivery fence poisoned");
        let store = &state
            .remote_gate
            .as_ref()
            .expect("operator requires gate")
            .store;
        if command == "noded.allow.grant" {
            let Ok(mut grant) = serde_json::from_str::<allows::Grant>(&body) else {
                return (Err("invalid_grant"), None);
            };
            if let Err(error) = grant.validate_named_account() {
                return (Err(error), None);
            }
            if !grant.valid() {
                return (Err("invalid_grant"), None);
            }
            let authority = state.authority.load();
            if !matches!(&authority.posture, crate::authority::Posture::Verified(accepted)
                if active_member(accepted, &grant.node))
            {
                return (Err("unknown_member"), None);
            }
            if grant.transport.is_none() {
                let mut transports = sessions
                    .iter()
                    .filter(|context| {
                        context
                            .mesh_peer()
                            .is_some_and(|(node, _)| node == grant.node)
                            && mesh_trust::identity::link_refusal(
                                context,
                                &authority.keys,
                                &authority.tls_keys,
                            )
                            .is_none()
                    })
                    .map(remote_gate::transport);
                grant.transport = transports
                    .next()
                    .filter(|first| transports.all(|other| other == *first));
                if grant.transport.is_none() {
                    return (Err("transport_required"), None);
                }
            }
            let account = state
                .origin_account
                .as_ref()
                .map_or("invalid-account", |account| account.name.as_str());
            match store.grant(grant, account.into()) {
                Ok(entry) => (Ok(entry.wire()), Some(("granted", entry))),
                Err(error) => {
                    tracing::error!(%error, "Cannot persist remote grant");
                    (Err("allow_store_failure"), None)
                }
            }
        } else {
            let Ok(revoke) = serde_json::from_str::<AllowId>(&body) else {
                return (Err("invalid_revoke"), None);
            };
            match store.remove(|entry| entry.expires_utc.is_some() && entry.id == revoke.id) {
                Ok(mut removed) => match removed.pop() {
                    Some(entry) => (
                        Ok(serde_json::json!({"id":entry.id})),
                        Some(("revoked", entry)),
                    ),
                    None => (Err("unknown_runtime_allow"), None),
                },
                Err(error) => {
                    tracing::error!(%error, "Cannot persist remote revocation");
                    (Err("allow_store_failure"), None)
                }
            }
        }
    })
    .await
    .unwrap_or((Err("allow_store_failure"), None))
}

fn identity_refusal(id: &str, error: &str) -> BusMessage {
    BusMessage::new()
        .with_header("type", "response")
        .with_header("from", "noded")
        .with_header("id", id)
        .with_header("rc", "10")
        .with_header("error", error)
        .with_body(&serde_json::json!({"error": error}).to_string())
}

fn delivery_identity_error(message: &str) -> bus::native_session::SessionError {
    bus::native_session::SessionError {
        error_code: bus::native_session::ErrorCode::Unavailable,
        message: message.into(),
        details: Default::default(),
    }
}

fn session_delivery_error(
    error: &bus::native_session::SessionError,
    verified: bool,
    id: Option<&str>,
    command: Option<&str>,
) -> BusMessage {
    let mut body = serde_json::to_value(error).expect("session error");
    let code = body["error_code"].as_str().expect("error code").to_owned();
    let mut reply = BusMessage::new()
        .with_header("type", "response")
        .with_header("rc", &error.rc().to_string())
        .with_header("error", &code);
    if verified {
        reply.set("bus", "1");
        reply.set("native-session", "1");
    } else {
        body["error"] = code.into();
    }
    if let Some(id) = id {
        reply.set("id", id);
    }
    if let Some(command) = command {
        reply.set("command", command);
    }
    reply.body = body.to_string();
    reply
}

// Keep the historic empty body and error message unless the caller explicitly
// requests structured route errors. Mix send has no response-header binding.
fn unavailable_service_reply(
    msg: &BusMessage,
    service: &str,
    code: &str,
    status: &str,
) -> BusMessage {
    let message = format!("Service '{service}' {status}");
    let mut reply = BusMessage::new()
        .with_header("rc", "10")
        .with_header("type", "response")
        .with_header("error", &message)
        .with_header("error_code", code);
    if msg.get("error_format") == Some("json") {
        reply.body = serde_json::json!({
            "error_code": code,
            "message": message,
            "service": service,
        })
        .to_string();
    }
    reply
}

#[allow(clippy::too_many_arguments)]
async fn route_local(
    state: &AppState,
    service: &str,
    msg: &mut BusMessage,
    caller_tx: &mpsc::Sender<String>,
    caller_service: Option<&str>,
    source_ip: std::net::IpAddr,
    mesh_from: Option<&str>,
    mesh_connection: Option<&str>,
    mesh_protected: bool,
    assertion: Option<OriginAssertion>,
) -> LocalRouteResult {
    let one_way_event = msg.message_type() == Some("event");
    let caller_id = msg.get("id").map(str::to_owned);
    let mut audit = None;
    let mut refusal = None;
    let remote_verdict = (state.remote_gate.is_some() && state.peer_context.mesh_peer().is_some())
        .then(|| Arc::new(std::sync::OnceLock::new()));
    let reply_to_caller = |observe: &ObserveManager, reply: &BusMessage| {
        if !one_way_event {
            let mut reply = reply.clone();
            let verdict = remote_verdict.as_deref().and_then(std::sync::OnceLock::get);
            attach_remote_verdict(&mut reply, verdict);
            if verdict.is_some_and(|verdict| {
                verdict.decision == bus::native_session::RemoteDecision::Refused
            }) {
                let _ = caller_tx.try_send(reply.to_wire());
                return;
            }
            deliver_observed_response(
                observe,
                caller_tx,
                &reply,
                ObserveDirection::Local,
                reply.get("id"),
            );
        }
    };
    let registry = &state.registry;
    let pending_responses = &state.pending_responses;
    let reg = registry.read().await;
    let admitted_peer = admitted_delivery_peer(state, source_ip).filter(|peer| {
        caller_service
            .and_then(|name| reg.get(name))
            .is_some_and(|e| e.same_channel(caller_tx))
            && (state.admission_mode != AdmissionMode::Enforce
                || caller_service == Some(format!("bridge-{peer}").as_str()))
    });
    let source_class = if admitted_peer.is_some()
        && (mesh_protected || (assertion.is_some() && state.identity_connection.is_some()))
    {
        TrafficClass::NativeSession
    } else {
        state.observe.traffic_class()
    };
    let traffic_class = source_class.merge(
        reg.get(service)
            .map(|e| e.traffic_class)
            .unwrap_or_default(),
    );
    let scoped_observe = state.observe.for_class(traffic_class);
    let observe = &scoped_observe;
    // Sessions are broker-issued client identities and retain mesh forwarding.
    // Only infrastructure identities are forbidden as forwarded callers.
    if admitted_peer.is_some() && mesh_from.is_some_and(is_reserved_infrastructure_name) {
        drop(reg);
        let mut reply = reserved_name_refusal(
            BusMessage::new()
                .with_header("type", "response")
                .with_header("from", "noded"),
        );
        if let Some(id) = msg.get("id") {
            reply.set("id", id);
        }
        reply_to_caller(observe, &reply);
        return LocalRouteResult {
            traffic_class,
            target_tx: None,
            forwarded_wire: None,
            outcome: ObserveOutcome::Rejected,
            audit,
        };
    }
    if let Some(target_tx) = reg.get(service).map(|e| e.tx.clone()) {
        // Pending registration may contend across a lease deadline. Hold no
        // registry/session guard until it completes, then revalidate the route.
        drop(reg);
        // Register pending BEFORE rewriting the wire bytes so the
        // broker_id we insert under matches the id we serialise into the
        // forwarded wire. `register` is a no-op (returns `None`) for
        // id-less messages — fire-and-forget skips the correlation table
        // entirely.
        let broker_id = pending_responses
            .register_classified(
                msg,
                caller_tx,
                caller_service,
                &target_tx,
                traffic_class,
                state.principal.is_some(),
                remote_verdict.clone(),
            )
            .await;
        let (traffic_class, attempt) = {
            let (_fence, reg, mut sessions) =
                fenced_delivery_read(state, service, traffic_class.protected()).await;
            // An entry may become protected on the same channel while pending
            // registration waits. Preserve old protection and include its new class.
            let traffic_class = traffic_class.merge(
                reg.get(service)
                    .map(|e| e.traffic_class)
                    .unwrap_or_default(),
            );
            let attempt = (|| {
                if !reg
                    .get(service)
                    .is_some_and(|entry| entry.same_channel(&target_tx))
                {
                    return Err(bus::native_session::SessionError {
                        error_code: bus::native_session::ErrorCode::Unavailable,
                        message: "recipient changed before delivery".into(),
                        details: Default::default(),
                    });
                }
                let owns_registration = caller_service
                    .and_then(|name| reg.get(name))
                    .is_some_and(|entry| entry.same_channel(caller_tx));
                let admitted_peer = admitted_delivery_peer(state, source_ip).filter(|peer| {
                    owns_registration
                        && (state.admission_mode != AdmissionMode::Enforce
                            || caller_service == Some(format!("bridge-{peer}").as_str()))
                });
                let recipient = reg.get(service).expect("recipient remains locked");
                let decision = if let Some(gate) = &state.remote_gate
                    && state.peer_context.mesh_peer().is_some()
                {
                    let Some(peer) = admitted_peer.as_deref() else {
                        return Err(delivery_identity_error("admission_changed_before_delivery"));
                    };
                    let permission = msg
                        .command_name()
                        .and_then(|name| recipient.commands.permissions.get(name).copied());
                    let decision = gate.evaluate(
                        state.remote_identity_mode,
                        peer,
                        remote_gate::transport(&state.peer_context),
                        assertion.as_ref(),
                        service,
                        Some(recipient.commands.principal_versions.negotiated()),
                        permission,
                        msg,
                    );
                    if let (Some(slot), Some(id)) = (&remote_verdict, caller_id.as_deref()) {
                        let _ = slot.set(decision.verdict(id));
                    }
                    audit = Some(gate_audit(
                        state,
                        peer,
                        assertion.as_ref(),
                        mesh_from,
                        &decision,
                    ));
                    if decision.refusal.is_some() {
                        refusal = decision.refusal;
                        return Err(delivery_identity_error("remote_not_allowed"));
                    }
                    Some(decision)
                } else {
                    None
                };
                if let Some(peer) = &admitted_peer {
                    msg.set(crate::subscription::BROKER_PEER_HEADER, peer);
                    if let Some(connection) =
                        mesh_connection.filter(|id| valid_connection_stamp(id))
                    {
                        msg.set("broker_connection", &format!("{peer}/{connection}"));
                    }
                }
                if owns_registration
                    && let Some(origin_service) = mesh_from.filter(|name| valid_service_name(name))
                    && admitted_peer.is_some()
                {
                    msg.set(crate::subscription::BROKER_SERVICE_HEADER, origin_service);
                }
                // Recompute immediately before serialisation/enqueue, after every
                // awaited lock and the delivery fence. Revocation shares this lock.
                if let Some(sessions) = sessions.as_mut() {
                    sessions.validate_route(service)?;
                }
                let fresh_principal = match (&state.principal, sessions.as_mut()) {
                    (Some(p), Some(sessions)) => sessions.delivery_now(p, &target_tx)?,
                    _ => None,
                };
                let principal = fresh_principal.as_ref().filter(|_| {
                    reg.get(service)
                        .is_some_and(|e| e.traffic_class.protected())
                });
                if principal.is_some() && !recipient.commands.principal_versions.v1 {
                    return Err(delivery_identity_error("unsupported_principal_version"));
                }
                stamp_principal(msg, principal).map_err(|_| bus::native_session::SessionError {
                    error_code: bus::native_session::ErrorCode::Unavailable,
                    message: "broker principal cannot be encoded".into(),
                    details: Default::default(),
                })?;
                if let (Some(peer), Some(assertion), Some(connection_id)) = (
                    admitted_peer.as_deref(),
                    assertion.as_ref(),
                    state.identity_connection,
                ) && let PeerIdentity::MeshAdmitted { epoch, key, .. } =
                    &state.peer_context.identity
                    && recipient.commands.principal_versions.v2
                {
                    let key_fp = HexBytes(*blake3::hash(key).as_bytes());
                    let identity = DeliveryIdentity {
                        version: DELIVERY_IDENTITY_VERSION,
                        assurance: DeliveryAssurance::PeerAdmitted,
                        node: peer.into(),
                        link: DeliveryLink {
                            transport: remote_gate::transport(&state.peer_context),
                            epoch: *epoch,
                            key_fp,
                        },
                        account: assertion.account.clone(),
                        service: msg
                            .get(crate::subscription::BROKER_SERVICE_HEADER)
                            .map(str::to_owned),
                        session: assertion.session.clone(),
                        agent: assertion.agent,
                        kind: decision.as_ref().map(|decision| decision.kind),
                        allow: decision.and_then(|decision| decision.allow),
                        connection_id,
                        broker_epoch: state.broker_epoch,
                    };
                    let encoded = identity
                        .encode(peer)
                        .map_err(|_| delivery_identity_error("delivery_identity_unavailable"))?;
                    msg.set(PRINCIPAL_HEADER, &encoded);
                }
                let wire = msg.to_wire();
                // Mark before enqueue: a fast recipient may respond immediately.
                // Failed enqueue may conservatively protect this connection too.
                if traffic_class.protected() {
                    reg.get(service)
                        .expect("recipient remains locked")
                        .protected_responses
                        .store(true, Ordering::Release);
                }
                let delivery = target_tx.try_send(wire.clone());
                Ok((wire, delivery))
            })();
            (traffic_class, attempt)
        };
        let scoped_observe = state.observe.for_class(traffic_class);
        let observe = &scoped_observe;
        let (wire, delivery) = match attempt {
            Ok(delivery) => delivery,
            Err(error) => {
                let caller_id = match broker_id {
                    Some(ref bid) => pending_responses.take(bid).await.map(|p| p.caller_id),
                    None => None,
                };
                if let (Some(refusal), Some(id)) = (&refusal, &caller_id) {
                    reply_to_caller(observe, &remote_refusal(id, refusal));
                } else if error.message == "unsupported_principal_version" {
                    if let Some(id) = &caller_id {
                        reply_to_caller(
                            observe,
                            &identity_refusal(id, "unsupported_principal_version"),
                        );
                    }
                } else {
                    let reply = session_delivery_error(
                        &error,
                        state.principal.is_some(),
                        caller_id.as_deref(),
                        msg.command_name(),
                    );
                    reply_to_caller(observe, &reply);
                }
                return LocalRouteResult {
                    traffic_class,
                    target_tx: Some(target_tx),
                    forwarded_wire: None,
                    outcome: ObserveOutcome::Rejected,
                    audit,
                };
            }
        };
        match delivery {
            Ok(()) => LocalRouteResult {
                traffic_class,
                target_tx: Some(target_tx),
                forwarded_wire: Some(wire),
                outcome: ObserveOutcome::Delivered,
                audit,
            },
            Err(mpsc::error::TrySendError::Full(_)) => {
                // Slow consumer — keep the peer registered, drop this message.
                // Coalesced warn (1/sec/call-site) prevents the warn itself
                // from becoming a flood when the queue stays saturated.
                let svc = service.to_string();
                warn_drop(&ROUTE_DROP_LAST_MS, &ROUTE_DROP_COUNT, |n| {
                    format!(
                        "route_local: outbound full; dropped {n} messages in last 1s (latest target='{svc}')"
                    )
                });
                // Take the pending entry back so its `caller_id` is the
                // only authoritative source for the synthesised reply —
                // `msg`'s `id` is now the broker-local rewrite. If
                // registration didn't insert anything (id-less message)
                // there's nothing to take and no reply id to attach.
                let caller_id = match broker_id {
                    Some(ref bid) => pending_responses.take(bid).await.map(|p| p.caller_id),
                    None => None,
                };
                let mut err = BusMessage::new()
                    .with_header("rc", "20")
                    .with_header("type", "response")
                    .with_header(
                        "error",
                        &format!("Service '{service}' overloaded (outbound buffer full)"),
                    );
                if let Some(id) = caller_id {
                    err.set("id", &id);
                }
                reply_to_caller(observe, &err);
                // Target didn't receive the wire — tap should fall back to the
                // canonical pre-route bytes, not these undelivered ones.
                LocalRouteResult {
                    traffic_class,
                    target_tx: Some(target_tx),
                    forwarded_wire: None,
                    outcome: ObserveOutcome::Dropped,
                    audit,
                }
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                // Peer disconnected — unregister and report to caller.
                // Only remove if the entry STILL points at the channel we
                // just observed closed; otherwise a newer registration may
                // have replaced it (e.g. the old peer reconnected and
                // re-registered under the same name), and removing by name
                // alone would silently strip the new owner — reopening the
                // SPEC 12 §15.5 impersonation window the registration gate
                // is meant to close.
                {
                    let (_fence, mut reg_w) = fenced_registry_write(state).await;
                    if reg_w
                        .get(service)
                        .map(|cur| cur.same_channel(&target_tx))
                        .unwrap_or(false)
                    {
                        reg_w.remove(service);
                    }
                }
                let caller_id = match broker_id {
                    Some(ref bid) => pending_responses.take(bid).await.map(|p| p.caller_id),
                    None => None,
                };
                let mut err =
                    unavailable_service_reply(msg, service, "SERVICE_DISCONNECTED", "disconnected");
                if let Some(id) = caller_id {
                    err.set("id", &id);
                }
                reply_to_caller(observe, &err);
                LocalRouteResult {
                    traffic_class,
                    target_tx: None,
                    forwarded_wire: None,
                    outcome: ObserveOutcome::Rejected,
                    audit,
                }
            }
        }
    } else {
        drop(reg);
        let decision = if let Some(gate) = &state.remote_gate {
            let _fence = state
                .delivery_fence
                .read()
                .expect("delivery fence poisoned");
            admitted_delivery_peer(state, source_ip).map(|peer| {
                let decision = gate.evaluate(
                    state.remote_identity_mode,
                    &peer,
                    remote_gate::transport(&state.peer_context),
                    assertion.as_ref(),
                    service,
                    None,
                    None,
                    msg,
                );
                if let (Some(slot), Some(id)) = (&remote_verdict, caller_id.as_deref()) {
                    let _ = slot.set(decision.verdict(id));
                }
                audit = Some(gate_audit(
                    state,
                    &peer,
                    assertion.as_ref(),
                    mesh_from,
                    &decision,
                ));
                decision
            })
        } else {
            None
        };
        let mut err = if let Some(refusal) = decision
            .as_ref()
            .and_then(|decision| decision.refusal.as_ref())
        {
            remote_refusal(caller_id.as_deref().unwrap_or_default(), refusal)
        } else {
            unavailable_service_reply(msg, service, "SERVICE_NOT_FOUND", "not found")
        };
        if let Some(id) = msg.get("id") {
            err.set("id", id);
        }
        reply_to_caller(observe, &err);
        LocalRouteResult {
            traffic_class,
            target_tx: None,
            forwarded_wire: None,
            outcome: ObserveOutcome::Rejected,
            audit,
        }
    }
}

const MAX_TAP_SUBSCRIBERS: usize = 64;

fn add_tap(taps: &mut Vec<mpsc::Sender<String>>, tx: &mpsc::Sender<String>) -> bool {
    taps.retain(|tap| !tap.is_closed());
    if taps.iter().any(|tap| tap.same_channel(tx)) {
        return true;
    }
    if taps.len() >= MAX_TAP_SUBSCRIBERS {
        return false;
    }
    taps.push(tx.clone());
    true
}

async fn observe_routed_frame(
    state: &AppState,
    wire: &str,
    target: Option<&mpsc::Sender<String>>,
    class: TrafficClass,
    observation: Option<Observation<'_>>,
) {
    broadcast_tap(&state.tap_subscribers, wire, target, class).await;
    if let Some(observation) = observation {
        state.observe.observe(observation);
    }
}

/// Broadcast `raw` to every tap subscriber, except `exclude` if its channel
/// matches one of the subscribers — that peer is the routed-to target and
/// already received the message via `route_local`. The dedup avoids the
/// double-enqueue pattern that crashed the box on 2026-04-28: when the
/// `log` peer registered as a service AND subscribed to `noded.tap`, the
/// same bounded mpsc(256) saw two `try_send` attempts per `to: log`
/// message, halving its effective capacity and producing paired
/// drop-warnings at thousands per second when the queue stalled.
async fn broadcast_tap(
    tap_subscribers: &TapSubscribers,
    raw: &str,
    exclude: Option<&mpsc::Sender<String>>,
    traffic_class: TrafficClass,
) {
    if traffic_class.protected() {
        return;
    }
    let taps = tap_subscribers.read().await;
    if taps.is_empty() {
        return;
    }
    let sanitized = bus::parse(raw)
        .ok()
        .filter(|m| m.command_name() == Some("noded.register"))
        .map(|mut m| {
            if let Ok(mut body) = serde_json::from_str::<serde_json::Value>(&m.body) {
                if let Some(fields) = body.as_object_mut() {
                    fields.remove("broker_task_token");
                }
                m.body = body.to_string();
            } else {
                m.body.clear();
            }
            m.to_wire()
        });
    let raw = sanitized.as_deref().unwrap_or(raw);
    let mut disconnected = false;
    for tap_tx in taps.iter() {
        if let Some(ex) = exclude
            && tap_tx.same_channel(ex)
        {
            continue;
        }
        match tap_tx.try_send(raw.to_string()) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                // Slow tap subscriber — drop this frame, keep the subscription.
                // Taps are observability; losing frames is acceptable. Coalesce
                // warns to 1/sec/call-site to bound tracing overhead under flood.
                warn_drop(&TAP_DROP_LAST_MS, &TAP_DROP_COUNT, |n| {
                    format!("broadcast_tap: outbound full; dropped {n} frames in last 1s")
                });
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                disconnected = true;
            }
        }
    }
    drop(taps);
    if disconnected {
        let mut taps = tap_subscribers.write().await;
        taps.retain(|tap| !tap.is_closed());
    }
}

// ── Hub internal commands ──

/// Build `noded.peers` from the exact active routing snapshot. Verified posture
/// reports signed ActiveBus members; an Unverified boot reports the immutable
/// `/etc` compatibility fallback. The per-peer JSON shape remains unchanged.
fn noded_peers_body(
    node_name: &str,
    bind: &str,
    listener_port: u16,
    authority: &crate::routing::RoutingAuthority,
) -> serde_json::Value {
    let peers: Vec<serde_json::Value> = authority
        .routes
        .peers()
        .map(|p| {
            serde_json::json!({
                "name": p.name(),
                "mesh_addr": p.mesh_ip(),
                "wg_ip": p.mesh_ip(),
                "port": p.noded_port(),
                "challenge_epoch": mesh::peer_challenge_epoch(p.name()),
                "selected_endpoint": p.endpoint_info(),
            })
        })
        .collect();
    let self_addr = bind.parse::<std::net::SocketAddr>().ok();
    let self_mesh_addr = match self_addr {
        Some(sa) => Some(sa.ip().to_string()),
        None => bind.rsplit_once(':').map(|(h, _)| h.to_string()),
    };
    let mut body = serde_json::json!({
        "node": node_name,
        "mesh_addr": self_mesh_addr,
        "wg_ip": self_mesh_addr,
        "port": listener_port,
        "peers": peers,
        "source": authority.routes.source_label(),
    });
    if let crate::authority::Posture::Verified(a) = &authority.posture {
        body["authority"] = serde_json::json!({
            "epoch": a.epoch,
            "hash": a.hash,
            "self": authority.self_eligibility_label(),
            "routing_view": a.routing_view.iter().map(crate::authority::RoutingMember::to_json).collect::<Vec<_>>(),
        });
    }
    body
}

async fn handle_noded_command(
    msg: &BusMessage,
    tx: &mpsc::Sender<String>,
    state: &AppState,
    service_name: &mut Option<String>,
    anon_id: &str,
    connection: &bus::native_session::PeerContext,
    observed_outcome: &mut ObserveOutcome,
) {
    struct OutcomeGuard<'a> {
        rejected: std::sync::atomic::AtomicBool,
        output: &'a mut ObserveOutcome,
    }
    impl Drop for OutcomeGuard<'_> {
        fn drop(&mut self) {
            *self.output = if self.rejected.load(std::sync::atomic::Ordering::Relaxed) {
                ObserveOutcome::Rejected
            } else {
                ObserveOutcome::BrokerHandled
            };
        }
    }
    let outcome = OutcomeGuard {
        rejected: std::sync::atomic::AtomicBool::new(false),
        output: observed_outcome,
    };
    // Peer identity for broker operations: registered service name if any,
    // else the connection-scoped synthesized anon id (§ 3.11.1).
    let peer_id: String = service_name.as_deref().unwrap_or(anon_id).to_string();

    let command = msg.command_name().unwrap_or("");
    let msg_id = msg.get("id");

    let respond = |rc: &str| -> BusMessage {
        if rc != "0" {
            outcome
                .rejected
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let mut resp = BusMessage::new()
            .with_header("type", "response")
            .with_header("from", "noded")
            .with_header("rc", rc);
        if let Some(id) = msg_id {
            resp.set("id", id);
        }
        if let Some(request_id) = msg.get("request_id") {
            resp.set("request_id", request_id);
        }
        // Ingress strips this header. Only the fenced builtin dispatch above
        // can add it to the handler input.
        if let Some(verdict) = msg.get(bus::native_session::REMOTE_VERDICT_HEADER) {
            resp.set(bus::native_session::REMOTE_VERDICT_HEADER, verdict);
        }
        resp
    };

    match command {
        "HELP" | "app.describe" => {
            let mut reply = respond("0");
            reply.set("command", command);
            reply.body = control::describe(control::Surface::Broker);
            let _ = tx.try_send(reply.to_wire());
        }
        "noded.remote.status" => {
            let mut reply = if identity_map_readable(connection) {
                let authority = state.authority.load();
                let mut accepted = HashMap::<String, std::collections::BTreeSet<_>>::new();
                for session in state
                    .live_sessions
                    .read()
                    .await
                    .values()
                    .filter(|session| !session.tx.is_closed())
                {
                    if let PeerIdentity::MeshAdmitted { node, .. } = &session.identity {
                        accepted.entry(node.clone()).or_default().insert(
                            if matches!(session.transport, Some(TransportIdentity::MeshTls { .. }))
                            {
                                "tls"
                            } else {
                                "ws-d2"
                            },
                        );
                    }
                }
                let mut links = Vec::new();
                for peer in authority.routes.peers() {
                    let node = peer.name();
                    let configured = peer
                        .dial_candidates()
                        .into_iter()
                        .map(|endpoint| match endpoint.transport {
                            mesh_trust::routing::EndpointTransport::Tls => "tls",
                            mesh_trust::routing::EndpointTransport::WsWg => "ws-d2",
                        })
                        .collect::<std::collections::BTreeSet<_>>();
                    let mut admitted = accepted.remove(node).unwrap_or_default();
                    if let Some(context) = state.mesh.peer_context(node).await
                        && context.mesh_peer().is_some()
                    {
                        admitted.insert(match remote_gate::transport(&context) {
                            MeshTransport::Tls => "tls",
                            MeshTransport::WsD2 => "ws-d2",
                        });
                    }
                    links.push(serde_json::json!({"node":node,"configured":configured,"admitted":admitted}));
                }
                let (standing, runtime) = match &state.remote_gate {
                    Some(gate) => {
                        let (standing, runtime): (Vec<_>, Vec<_>) = gate
                            .store
                            .list()
                            .into_iter()
                            .partition(|entry| entry["expires_utc"].is_null());
                        (serde_json::json!(standing), serde_json::json!(runtime))
                    }
                    None => (
                        state
                            .remote_config
                            .as_deref()
                            .and_then(|config| config.get("allow"))
                            .cloned()
                            .unwrap_or_else(|| serde_json::json!([])),
                        serde_json::json!([]),
                    ),
                };
                let trusted = state.remote_gate.as_ref().map_or_else(
                    || {
                        state
                            .remote_config
                            .as_deref()
                            .and_then(|config| config.get("trusted"))
                            .cloned()
                            .unwrap_or_else(|| serde_json::json!([]))
                    },
                    |gate| serde_json::json!(gate.trusted_entries()),
                );
                respond("0").with_body(
                    &serde_json::json!({
                        "node": state.node_name,
                        "admission": state.admission_mode,
                        "frame_policy": state.frame_policy,
                        "remote_policy": state.remote_identity_mode,
                        "links": links,
                        "standing_allows": standing,
                        "runtime_allows": runtime,
                        "trusted": trusted,
                        "git_sha": buildinfo::build_info!().git_sha,
                    })
                    .to_string(),
                )
            } else {
                respond("10").with_body(r#"{"error":"local_only"}"#)
            };
            reply.set("command", command);
            let _ = tx.try_send(reply.to_wire());
        }
        "noded.actions" => {
            let (rc, body) = if identity_map_readable(connection) {
                ("0", allow_actions(state.remote_gate.is_some()))
            } else {
                (
                    "10",
                    serde_json::json!({"error_code": "UNAVAILABLE", "message": "Use the local broker operator account", "error": "local_only"}),
                )
            };
            let mut reply = respond(rc);
            reply.set("command", command);
            reply.body = body.to_string();
            let _ = tx.try_send(reply.to_wire());
        }
        "noded.execute" | "noded.allow.grant" | "noded.allow.revoke" | "noded.allow.list" => {
            let (answer, change) = if command == "noded.execute" {
                execute_allow_action(state, connection, &msg.body).await
            } else {
                operator_allow_command(state, connection, command, &msg.body).await
            };
            let mut reply = respond(if answer.is_ok() { "0" } else { "10" });
            reply.set("command", command);
            reply.body = match answer {
                Ok(value) => value.to_string(),
                Err(error) if command == "noded.execute" => {
                    let (code, message) = match error {
                        "local_only" => ("UNAVAILABLE", "Use the local broker operator account"),
                        "remote_policy_off" => ("DISABLED", "Remote policy is off"),
                        "unknown_action" => ("UNKNOWN_ACTION", "Choose an id from noded.actions"),
                        "unknown_allow" | "unknown_runtime_allow" => {
                            ("ARGUMENT", "Allow id does not match an active entry")
                        }
                        "unknown_member" => ("ARGUMENT", "Caller node is not an active member"),
                        "transport_required" => ("ARGUMENT", "Specify the link transport"),
                        "allow_store_failure" => {
                            ("UNAVAILABLE", "Could not persist the remote allow change")
                        }
                        _ => ("ARGUMENT", "Check the parameters in noded.actions"),
                    };
                    serde_json::json!({"error_code":code,"message":message,"error":error})
                        .to_string()
                }
                Err(error) => serde_json::json!({"error":error}).to_string(),
            };
            let _ = tx.try_send(reply.to_wire());
            if let Some((operation, entry)) = change {
                emit_allow_change(state, operation, &entry).await;
            }
        }
        "noded.register" => {
            // Every answer, refusals included, names its command: a mesh
            // link registers without an ID, so the command is how the link
            // tells the answer to its own registration from ingress traffic.
            let respond = |rc: &str| -> BusMessage {
                let mut resp = respond(rc);
                resp.set("command", "noded.register");
                resp
            };
            if state
                .principal
                .as_ref()
                .is_some_and(|p| p.session.is_some())
            {
                let mut resp = respond("10");
                resp.body = r#"{"error_code":"CONFLICT","message":"attached identity cannot be renamed","details":{}}"#.into();
                let _ = tx.try_send(resp.to_wire());
                return;
            }
            let from = match msg.from_addr() {
                Some(f) => f.to_string(),
                None => {
                    let mut resp = respond("10");
                    resp.set("error", "noded.register requires 'from' header");
                    let _ = tx.try_send(resp.to_wire());
                    return;
                }
            };
            if !valid_service_name(&from) {
                let mut resp = respond("10");
                resp.set(
                    "error",
                    "noded.register 'from' must match ^[a-z][a-z0-9-]{1,30}$",
                );
                let _ = tx.try_send(resp.to_wire());
                return;
            }
            // BROKER-017 reserves the SHAPE, including unissued names and
            // non-canonical UID lookalikes. This precedes provenance parsing
            // and registry mutation on every ingress, even without Unix.
            // The broker's own identity is reserved the same way: consumers
            // trust `from: noded` as the broker, so no client may hold it.
            let body: serde_json::Value = serde_json::from_str(&msg.body).unwrap_or_default();
            let token = &body["broker_task_token"];
            let origin = if (from == "log" || from.starts_with("log-observe-"))
                && state
                    .task_identities
                    .logger
                    .as_ref()
                    .is_some_and(|t| t.matches(token))
            {
                Origin::Logger
            } else if from == "mon"
                && state
                    .task_identities
                    .monitor
                    .as_ref()
                    .is_some_and(|t| t.matches(token))
            {
                Origin::Monitor
            } else if from.starts_with("bridge-")
                && authenticated_registration_peer(state, connection)
                    .is_some_and(|peer| from == format!("bridge-{peer}"))
            {
                Origin::Bridge
            } else {
                Origin::Client
            };
            let refusal = if state.unit_names.refuses(
                &from,
                connection.transport.as_ref(),
                state.peer_pidfd.as_deref(),
            ) {
                Some(registration_refusal(
                    &from,
                    connection,
                    Some("unit_required".into()),
                ))
            } else {
                name_owner_refusal(&state.name_owners, &from, connection)
            };
            if let Some(refusal) = refusal {
                // No caller payload or claimed provenance enters the audit event.
                let reason = refusal.reason.as_deref().unwrap_or("reserved_name");
                tracing::warn!(event = "registration.refused", name = %refusal.name,
                    uid = ?refusal.uid, pid = ?refusal.pid, transport = %refusal.transport,
                    "{reason}");
                let audit = BusMessage::new()
                    .with_header("command", "noded.register")
                    .with_header("from", "noded")
                    .with_header("to", "noded");
                state.observe.observe(
                    Observation::canonical(
                        ObserveDirection::Local,
                        ObserveOutcome::Rejected,
                        &audit,
                        None,
                    )
                    .with_registration_refusal(&refusal),
                );
                let mut reply = respond("10");
                reply.set("error", reason);
                reply.body = serde_json::json!({"error": reason}).to_string();
                let _ = tx.try_send(reply.to_wire());
                return;
            }

            if is_reserved_service_name(&from)
                && !matches!(origin, Origin::Logger | Origin::Monitor | Origin::Bridge)
            {
                let resp = reserved_name_refusal(respond("10"));
                let _ = tx.try_send(resp.to_wire());
                return;
            }

            let versions = delivery_identity::declared_versions(state.remote_identity_mode, msg);
            let principal_versions = match versions {
                Ok(versions) => versions.unwrap_or_default(),
                Err(error) => {
                    let mut response = respond("10");
                    response.set("error", error);
                    let _ = tx.try_send(response.to_wire());
                    return;
                }
            };
            // Build the registry record from the provenance the citizen
            // supplied in the register body (all optional — absent for an
            // old citizen) plus the broker-stamped binding time.
            let prov: bus::RegisterProvenance = if msg.body.trim().is_empty() {
                bus::RegisterProvenance::default()
            } else {
                let mut provenance = body;
                if let Some(fields) = provenance.as_object_mut() {
                    fields.remove("broker_task_token");
                }
                serde_json::from_value(provenance).inspect(|_provenance: &bus::RegisterProvenance| {
                    // Test-only trace after stripping and validating provenance;
                    // production transport logging remains metadata-only.
                    #[cfg(test)]
                    tracing::trace!(registration_body = %serde_json::to_string(_provenance).expect("provenance serializes"), "sanitized registration body");
                }).unwrap_or_else(|_| {
                    // A new citizen sent a non-empty but malformed body —
                    // register anyway (name-only) but don't lose it silently.
                    tracing::warn!(
                        service = %from,
                        "noded.register: malformed provenance body, registering without it"
                    );
                    bus::RegisterProvenance::default()
                })
            };
            let mut info = bus::ServiceInfo {
                native_session: None,
                name: from.clone(),
                binary: prov.binary,
                version: prov.version,
                git_sha: prov.git_sha,
                git_dirty: prov.git_dirty,
                build_time: prov.build_time,
                pid: prov.pid,
                started_at: prov.started_at,
                registered_at: Some(
                    datetime::Utc::now().to_rfc3339_opts(datetime::SecondsFormat::Secs, true),
                ),
                schema_version: bus::SCHEMA_VERSION,
                meta: prov.meta,
            };
            // Broker-owned incarnation, stable until this name registers
            // again. Names and second-resolution timestamps cannot reveal a
            // restart hidden in a coalesced services.registered delivery;
            // that notice's `reregistered` list can, and carries no id.
            info.meta.insert(
                "noded.registration_id".into(),
                serde_json::json!(format!("{:032x}", rand::random::<u128>())),
            );

            // Atomic check-collision / remove-old / insert-new under a
            // single write lock. The collision check happens BEFORE
            // removing any prior name this connection held, so a
            // rejection leaves both the registry and `service_name`
            // unchanged — otherwise a failed re-register would silently
            // strip the connection's registered owner while
            // `service_name` (the value the reserved-topic gates read)
            // still points at the dropped name, defeating SPEC 12 §15.5.
            let alias_changed = service_name
                .as_ref()
                .is_some_and(|old_name| old_name != &from);
            {
                let (_fence, mut reg) = fenced_registry_write(state).await;
                if origin == Origin::Bridge
                    && authenticated_registration_peer(state, connection).is_none()
                {
                    let _ = tx.try_send(reserved_name_refusal(respond("10")).to_wire());
                    return;
                }
                // Reject if some OTHER connection holds the target name.
                // The same-name-same-connection refresh case is a no-op
                // (same_channel == true) and permitted; we fall through
                // and re-insert our own tx below.
                if let Some(existing) = reg.get(&from)
                    && !existing.same_channel(tx)
                {
                    drop(reg);
                    let mut resp = respond("10");
                    resp.set(
                        "error",
                        &format!("service name '{from}' is already registered"),
                    );
                    // Additive structured rejection body: the rc and error
                    // header above are unchanged, so legacy text-matchers
                    // keep working, while clients classify the refusal from
                    // this body instead of the wording.
                    resp.body = serde_json::json!({
                        "schema": bus::REGISTRATION_REJECTION_SCHEMA,
                        "error_code": bus::REGISTRATION_REJECTION_NAME_TAKEN,
                        "message": format!("service name '{from}' is already registered"),
                    })
                    .to_string();
                    let _ = tx.try_send(resp.to_wire());
                    return;
                }
                // Collision check passed. Now drop any prior name this
                // connection held under a different alias, then install
                // the new one.
                if let Some(old_name) = service_name.as_ref()
                    && old_name != &from
                {
                    // Same-channel guard (SPEC 12 §15.5): only drop our
                    // prior name if the registry entry STILL points at
                    // THIS connection. A stale connection whose old entry
                    // was already pruned (e.g. route_local closed-channel
                    // removal) and re-owned by a NEW connection must not
                    // strip that new owner — that would reopen the
                    // impersonation window the dereg/disconnect/closed
                    // paths close (Codex P1 BLOCKER).
                    if reg
                        .get(old_name)
                        .map(|cur| cur.same_channel(tx))
                        .unwrap_or(false)
                    {
                        reg.remove(old_name);
                    }
                }
                reg.insert(
                    from.clone(),
                    ServiceEntry {
                        origin,
                        commands: commands::Manifest {
                            principal_versions,
                            ..Default::default()
                        },
                        protected_responses: state.protected_responses.clone(),
                        traffic_class: if state.principal.is_some() {
                            TrafficClass::NativeSession
                        } else {
                            TrafficClass::Legacy
                        },
                        tx: tx.clone(),
                        info,
                        attachment: None,
                    },
                );
            }
            if alias_changed {
                // Observe authority is bound to the allowlisted registered
                // name. Re-registering under an alias cannot retain it.
                state.observe.remove_owner(tx);
            }
            *service_name = Some(from.clone());
            if history_projection::unlisted_identity(&from, origin, &state.registry.allowlist) {
                tracing::warn!(
                    "Registered identity is outside history_allowlist; history uses an opaque handle"
                );
            }
            tracing::info!("Service '{}' registered", from);

            let mut resp = respond("0");
            resp.body = format!(r#"{{"registered": "{}"}}"#, from);
            if state.remote_identity_mode != AdmissionMode::Off {
                let version = principal_versions.negotiated();
                resp.body = serde_json::json!({"registered": from, "principal_version": version})
                    .to_string();
            }
            let _ = tx.try_send(resp.to_wire());

            emit_props_change(state, &format!("register:{from}")).await;
        }

        "noded.commands.set" => {
            debug_assert!(state.manifest_channel.is_some());
            let decoded = commands::decode(&msg.body);
            let principal_versions =
                delivery_identity::declared_versions(state.remote_identity_mode, msg);
            let mut registry = state.registry.write().await;
            let entry = service_name
                .as_deref()
                .and_then(|name| registry.get_mut(name))
                .filter(|entry| entry.same_channel(tx));
            let mut negotiated = None;
            let rc = match (entry, state.manifest_channel.as_deref()) {
                // Decode outside the lock, but report ownership then budget then decode errors.
                (Some(entry), Some(channel)) => {
                    if state
                        .manifest_budgets
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .admit(channel)
                    {
                        match principal_versions {
                            Ok(versions) => {
                                let rc = entry.commands.replace_decoded(decoded);
                                if rc == "0"
                                    && let Some(versions) = versions
                                {
                                    entry.commands.principal_versions = versions;
                                    negotiated = Some(versions.negotiated());
                                }
                                rc
                            }
                            Err(_) => {
                                entry.commands.names.clear();
                                entry.commands.permissions.clear();
                                "20"
                            }
                        }
                    } else {
                        entry.commands.names.clear();
                        entry.commands.permissions.clear();
                        "25"
                    }
                }
                (Some(entry), None) => {
                    entry.commands.names.clear();
                    entry.commands.permissions.clear();
                    "26"
                }
                (None, _) => "26",
            };
            let mut response = respond(rc);
            response.set("command", "noded.commands.set");
            if let Some(version) = negotiated {
                response.body = serde_json::json!({"principal_version": version}).to_string();
            }
            let _ = tx.try_send(response.to_wire());
        }

        "noded.commands.owner" => {
            let command = serde_json::from_str::<serde_json::Value>(&msg.body)
                .ok()
                .and_then(|body| body["command"].as_str().map(str::to_owned));
            let local = matches!(
                connection.transport,
                Some(TransportIdentity::LocalUnix { .. })
            );
            let (rc, body) = match command {
                _ if !local => (
                    "10",
                    serde_json::json!({
                        "error_code": "LOCAL_ONLY",
                        "message": "Only a program on this machine may ask which service serves a command",
                        "hint": "Connect to the Unix socket of the local broker",
                    }),
                ),
                Some(command) => {
                    // Several services can declare one command, so the caller judges.
                    let registry = state.registry.read().await;
                    let mut services: Vec<_> = registry
                        .iter()
                        .filter(|(_, entry)| entry.commands.names.contains(&command))
                        .map(|(name, _)| name.as_str())
                        .collect();
                    services.sort_unstable();
                    (
                        "0",
                        serde_json::json!({"command": command, "services": services}),
                    )
                }
                None => (
                    "10",
                    serde_json::json!({
                        "error_code": "ARGUMENT",
                        "message": "The body must name a command",
                        "hint": "noded.commands.owner {\"command\":\"settings.get\"}",
                    }),
                ),
            };
            let mut response = respond(rc);
            response.set("command", "noded.commands.owner");
            response.body = body.to_string();
            let _ = tx.try_send(response.to_wire());
        }

        "noded.deregister" => {
            if state
                .principal
                .as_ref()
                .is_some_and(|p| p.session.is_some())
            {
                let mut resp = respond("10");
                resp.body = r#"{"error_code":"CONFLICT","message":"attached identity requires session revoke","details":{}}"#.into();
                let _ = tx.try_send(resp.to_wire());
                return;
            }
            // SPEC 18 §3.5 graceful shutdown: a citizen removes its own
            // registered name and awaits this response BEFORE exiting, so
            // the broker never routes a request to a dead name in the race
            // window between process exit and WS-close detection (the
            // implicit dereg at ~L820 is too late for that guarantee).
            // Operates solely on the name THIS connection registered under
            // (`service_name`) — it cannot target another connection's name.
            // Idempotent: deregistering when unregistered, or when the name
            // was already reclaimed by another connection, is RC 0 — the
            // caller's intent ("my name must not be bound to my connection")
            // holds either way.
            //
            // Correctness rests on `remove_peer` being CHANNEL-SCOPED (it
            // takes our `tx` and only touches subscriptions/last-publisher
            // state on that exact channel — see its doc). That is what makes
            // a stale dereg from an old half-alive socket safe even if a new
            // connection has already re-registered `name` (route_local prune
            // or citizen restart, e.g. statecache under systemd): our
            // teardown removes only OUR subs; the new owner's are untouched.
            // The registry removal is independently same-channel guarded
            // (SPEC 12 §15.5). Clearing `service_name` last leaves the
            // name to the connection's clean-up if anything here panics.
            // The eventual WS-close is then a clean no-op under the
            // anon id — and even if it weren't cleared, the channel-scoped
            // remove_peer at WS-close could not collaterally tear down a
            // newer owner. remove_peer-before-registry-removal ordering is
            // retained as defence-in-depth, not as the load-bearing
            // mechanism (channel scoping is).
            match service_name.clone() {
                Some(name) => {
                    state.observe.remove_owner(tx);
                    // Authoritative channel-scoped teardown of OUR subs,
                    // mirroring the disconnect path (~L635).
                    let idle_notices = state.broker.remove_peer(&name, tx).await;
                    dispatch_notifications(state, &idle_notices).await;
                    {
                        let mut reg = state.registry.write().await;
                        if reg
                            .get(&name)
                            .map(|cur| cur.same_channel(tx))
                            .unwrap_or(false)
                        {
                            reg.remove(&name);
                        }
                    }
                    *service_name = None;
                    tracing::info!("Service '{}' deregistered", name);
                    let mut resp = respond("0");
                    resp.set("command", "noded.deregister");
                    resp.body = format!(r#"{{"deregistered": "{name}"}}"#);
                    let _ = tx.try_send(resp.to_wire());
                    emit_props_change(state, &format!("deregister:{name}")).await;
                }
                None => {
                    state.observe.remove_owner(tx);
                    let mut resp = respond("0");
                    resp.set("command", "noded.deregister");
                    resp.body = r#"{"deregistered": null}"#.to_string();
                    let _ = tx.try_send(resp.to_wire());
                }
            }
        }

        "noded.list" => {
            // Version-discovery contract: returns [ServiceInfo] objects
            // (was [name] strings before the 2026-06-01 reshape). Sorted
            // by name for stable, legible output. New clients dual-parse
            // (bus::ServiceInfo tolerates both shapes) so a new
            // client tolerates an old broker during the client-first
            // rollout (§9).
            let services: Vec<serde_json::Value> = {
                let mut reg = state.registry.write().await.unchanged();
                let mut sessions = state.sessions.lock().await;
                #[cfg(test)]
                if msg.get("id") == Some("test-panic-while-listing") {
                    panic!("test-only list failure");
                }
                let now = match reg.maintain_now(&mut sessions) {
                    Ok(now) => now,
                    Err(error) => {
                        let reply = session_delivery_error(
                            &error,
                            state.principal.is_some(),
                            msg.get("id"),
                            msg.command_name(),
                        );
                        let _ = tx.try_send(reply.to_wire());
                        return;
                    }
                };
                let mut entries: Vec<_> = reg
                    .keys()
                    .map(String::as_str)
                    .chain(sessions.discovery_names())
                    .collect();
                entries.sort_unstable();
                entries.dedup();
                entries
                    .into_iter()
                    .map(|name| {
                        let mut service = sessions
                            .discovery(name, state.principal.as_ref().map(|p| p.unix_uid), now)
                            .unwrap_or_else(|| {
                                serde_json::to_value(&reg[name].info).expect("service info")
                            });
                        // Other users' native sessions are name-only strings.
                        if service.is_object() {
                            let entry = reg.get(name);
                            if let Some(entry) = entry {
                                service["meta"]["noded.commands"] =
                                    entry.commands.names.len().into();
                            }
                            if state.remote_identity_mode != AdmissionMode::Off {
                                let version = entry.map_or(1, |entry| {
                                    entry.commands.principal_versions.negotiated()
                                });
                                service["meta"]["noded.principal_version"] = version.into();
                            }
                        }
                        service
                    })
                    .collect()
            };
            let body = serde_json::to_string(&services).unwrap_or_else(|_| "[]".to_string());

            let mut resp = respond("0");
            resp.set("command", "noded.list");
            resp.body = body;
            let _ = tx.try_send(resp.to_wire());
        }

        "noded.info" => {
            // Version-discovery contract: node identity + the local
            // broker's own build, COMPUTED ON READ (so uptime_s /
            // service_count are live, not a stored snapshot).
            let service_count = { state.registry.read().await.len() as u16 };
            let bi = buildinfo::build_info!();
            let noded_self = bus::ServiceInfo {
                native_session: None,
                name: "noded".to_string(),
                binary: Some(bi.pkg.to_string()),
                version: Some(bi.version.to_string()),
                git_sha: Some(bi.git_sha.to_string()),
                git_dirty: Some(bi.git_dirty),
                build_time: Some(bi.build_time.to_string()),
                pid: Some(std::process::id()),
                started_at: Some(state.started_at.clone()),
                registered_at: None,
                schema_version: bus::SCHEMA_VERSION,
                meta: Default::default(),
            };
            // Additive diagnostics in the existing `meta` extension map.
            let (pending, responder_closed) = state.pending_responses.census().await;
            let mut meta = serde_json::Map::new();
            meta.insert("unit_name_binding".into(), state.unit_names.active().into());
            meta.insert("pending_responses".into(), pending.into());
            meta.insert("pending_responder_closed".into(), responder_closed.into());
            // Diagnostics that depend on negotiated identity are for operators.
            let operator = identity_map_readable(connection);
            {
                let frames = FRAME_REFUSALS
                    .lock()
                    .expect("frame refusal counters poisoned");
                let total = |reason| {
                    frames
                        .iter()
                        .filter(|((_, key), _)| *key == reason)
                        .map(|(_, log)| log.total())
                        .sum::<u64>()
                };
                meta.insert(
                    "refusal_totals".into(),
                    refusal_totals(&state.mesh, &frames, operator),
                );
                meta.insert(
                    "unadvertised_origin_assertion_total".into(),
                    total(UNADVERTISED_ORIGIN).into(),
                );
                if operator && state.remote_identity_mode != AdmissionMode::Off {
                    meta.insert(
                        "invalid_origin_assertion_total".into(),
                        total(INVALID_ORIGIN).into(),
                    );
                }
            }
            if operator && state.remote_identity_mode != AdmissionMode::Off {
                if let Some(gate) = &state.remote_gate {
                    meta.insert("remote_decision_totals".into(), gate.decision_totals());
                }
                let mut links: Vec<_> = state
                    .mesh
                    .delivery_identity_links()
                    .await
                    .into_iter()
                    .map(|(peer, advertised)| (peer, "outbound", advertised))
                    .collect();
                links.extend(state.live_sessions.read().await.values().map(|link| {
                    (
                        link.claimed_source_node.clone(),
                        "inbound",
                        link.delivery_identity.load(Ordering::Relaxed),
                    )
                }));
                links.sort();
                meta.insert("delivery_identity_links".into(), serde_json::json!(
                    links.into_iter().map(|(peer, direction, advertised)| {
                        serde_json::json!({"peer": peer, "direction": direction, "advertised": advertised})
                    }).collect::<Vec<_>>()
                ));
            }
            meta.insert("tls_inbound".into(), state.tls_refusals.snapshot());
            meta.insert("tls_dial".into(), mesh::tls::DIAL_REFUSALS.snapshot());
            meta.insert("peers".into(), serde_json::Value::Array(state.authority.load().routes.peers().map(|peer| serde_json::json!({ "name": peer.name(), "selected_endpoint": peer.endpoint_info() })).collect()));
            meta.insert(
                "tls_sessions_per_member".into(),
                serde_json::json!(
                    state
                        .tls
                        .as_ref()
                        .map(|tls| tls.sessions.snapshot())
                        .unwrap_or_default()
                ),
            );
            meta.insert(
                "reload_to_drop_ms".into(),
                serde_json::json!(
                    *state
                        .reload_to_drop_ms
                        .lock()
                        .expect("reload metric poisoned")
                ),
            );
            // Combined refusal and timeout attempts, including dial connect timeouts.
            meta.insert(
                "tls_refusals".into(),
                serde_json::json!(state.tls_refusals.total() + mesh::tls::DIAL_REFUSALS.total()),
            );
            meta.insert(
                "tls_refusal_overflow".into(),
                serde_json::json!(
                    state.tls_refusals.overflow_total() + mesh::tls::DIAL_REFUSALS.overflow_total()
                ),
            );
            let mut info = bus::NodeInfo {
                wg_ip: None,
                node: state.node_name.clone(),
                // `bind` is `<host>:<port>`; the host is the WG IP. Parse
                // as SocketAddr so IPv6 (`[fd00::1]:p`) yields `fd00::1`,
                // not `[fd00::1]`; fall back to rsplit for any non-addr
                // bind string.
                mesh_addr: state
                    .bind
                    .parse::<std::net::SocketAddr>()
                    .map(|sa| sa.ip().to_string())
                    .ok()
                    .or_else(|| state.bind.rsplit_once(':').map(|(h, _)| h.to_string())),
                mesh: None,
                noded: Some(noded_self),
                uptime_s: Some(state.started.elapsed().as_secs()),
                service_count: Some(service_count),
                schema_version: bus::SCHEMA_VERSION,
                meta,
            };
            info.wg_ip = info.mesh_addr.clone();
            let body = serde_json::to_string(&info).unwrap_or_else(|_| "{}".to_string());

            let mut resp = respond("0");
            resp.set("command", "noded.info");
            resp.body = body;
            let _ = tx.try_send(resp.to_wire());
        }

        "noded.ping" => {
            // Extensions map advertises broker availability per
            // 2026-04-10-topic-pubsub-v1.md § 2.6. Clients detect broker
            // support by reading `extensions.topic` from the ping response
            // rather than probing `topic.list` and checking for RC 10.
            let mut resp = respond("0");
            resp.set("command", "noded.ping");
            resp.body =
                r#"{"pong": true, "extensions": {"core": "1.0", "topic": "1.0", "observe": "1.0"}}"#.to_string();
            if state.remote_identity_mode != AdmissionMode::Off {
                let mut body: serde_json::Value =
                    serde_json::from_str(&resp.body).expect("static ping JSON");
                body["extensions"][DELIVERY_IDENTITY_EXTENSION] = DELIVERY_IDENTITY_VERSION.into();
                body["meta"]["remote_policy"] = serde_json::json!(state.remote_identity_mode);
                resp.body = body.to_string();
            }
            if let Some(endpoint) = &state.native_session_endpoint {
                let mut body: serde_json::Value =
                    serde_json::from_str(&resp.body).expect("static ping JSON");
                body["extensions"]["native-session"] = "1".into();
                body["extensions"]["native-session-endpoint"] =
                    endpoint.to_string_lossy().into_owned().into();
                body["native_session_limits"] = serde_json::json!({
                    "issued_names_per_epoch": session::MAX_ISSUED.to_string(),
                    "terms_per_uid":"64",
                    "pending_grants_per_parent":state.sessions.lock().await.pending_grants_per_parent().to_string(),
                    "pending_grants_global":"1024",
                    "challenges_per_uid":"128","key_interests_per_uid":"256",
                    "recipient_dependencies_per_connection":"256","recipient_dependencies_global":"8192",
                    "lifecycle_notices_per_connection":"256","lifecycle_notices_global":"4096"
                });
                resp.body = body.to_string();
            }
            let _ = tx.try_send(resp.to_wire());
        }

        "noded.peers" => {
            // One snapshot supplies both the active peers and their authority
            // provenance, so an inventory reload cannot mix epochs in one reply.
            let authority = state.authority.load();
            let body = noded_peers_body(
                &state.node_name,
                &state.bind,
                state.listener_port,
                authority.as_ref(),
            );

            let mut resp = respond("0");
            resp.set("command", "noded.peers");
            resp.body = serde_json::to_string(&body).unwrap_or_else(|_| "{}".to_string());
            let _ = tx.try_send(resp.to_wire());
        }

        "noded.inventory" => {
            // SPEC 13 1b-c authority plane: report the verified signed
            // inventory (epoch, hash, verify_keys, member set) or the
            // fail-closed `unverified` posture + cause. This is the
            // authoritative membership view (§7.1). The same atomically-loaded
            // runtime snapshot also owns the active D1.4 route table.
            let mut resp = respond("0");
            resp.set("command", "noded.inventory");
            resp.body = serde_json::to_string(&state.authority.load().posture.to_json())
                .unwrap_or_else(|_| "{}".to_string());
            let _ = tx.try_send(resp.to_wire());
        }

        "noded.history.identities" => {
            let allowed = identity_map_readable(connection);
            let mut resp = respond(if allowed { "0" } else { "10" });
            resp.set("command", "noded.history.identities");
            if allowed {
                resp.body = serde_json::to_string(&state.registry.identity_map())
                    .expect("identity map serializes");
            }
            let _ = tx.try_send(resp.to_wire());
        }

        "noded.observe.start" => {
            // No wire field grants history status. The token-verified origin
            // and channel ownership are both broker-stored registration facts.
            let registry = state.registry.read().await;
            let history = state.observe.has_projector()
                && service_name
                    .as_deref()
                    .and_then(|name| registry.get(name))
                    .is_some_and(|entry| entry.origin == Origin::Logger && entry.same_channel(tx));
            drop(registry);
            let result = if history {
                state.observe.start_history(tx, msg_id, &msg.body)
            } else {
                state.observe.start(tx, msg_id, &msg.body)
            };
            if let Err(error) = result {
                outcome
                    .rejected
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                let body = format!(r#"{{"error":"{}"}}"#, error.code());
                let wire = crate::observe::response_wire(
                    "noded.observe.start",
                    msg_id,
                    error.rc(),
                    Some(error.code()),
                    &body,
                );
                let _ = tx.try_send(wire);
            }
        }

        "noded.observe.stop" => {
            let subscription_id = serde_json::from_str::<serde_json::Value>(&msg.body)
                .ok()
                .and_then(|body| {
                    body.get("subscription_id")
                        .and_then(serde_json::Value::as_str)
                        .map(ToString::to_string)
                });
            if let Some(subscription_id) = subscription_id {
                state.observe.stop(tx, msg_id, &subscription_id).await;
            } else {
                let error = ObserveError::InvalidArgs;
                outcome
                    .rejected
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                let body = format!(r#"{{"error":"{}"}}"#, error.code());
                let wire = crate::observe::response_wire(
                    "noded.observe.stop",
                    msg_id,
                    error.rc(),
                    Some(error.code()),
                    &body,
                );
                let _ = tx.try_send(wire);
            }
        }

        "noded.tap" => {
            if !add_tap(&mut *state.tap_subscribers.write().await, tx) {
                outcome.rejected.store(true, Ordering::Relaxed);
                let mut resp = respond("10");
                resp.set("command", "noded.tap");
                resp.body =
                    r#"{"error":"RESOURCE_LIMIT","message":"tap subscriber capacity exhausted"}"#
                        .into();
                let _ = tx.try_send(resp.to_wire());
                return;
            }
            tracing::info!(peer = ?connection.address, "Tap subscriber added");

            let mut resp = respond("0");
            resp.set("command", "noded.tap");
            resp.body = r#"{"tapping": true}"#.to_string();
            let _ = tx.try_send(resp.to_wire());
        }

        // ── Topic pub/sub (see 2026-04-10-topic-pubsub-v1.md § 3.11) ──
        "topic.publish" => {
            let name = match msg.get("name") {
                Some(n) if !n.is_empty() => n.to_string(),
                _ => {
                    let mut resp = respond("10");
                    resp.set("command", "topic.publish");
                    resp.set("error", "topic.publish requires 'name' header");
                    let _ = tx.try_send(resp.to_wire());
                    return;
                }
            };
            // SPEC 12 §15.5: reserved property-substrate topics
            // accept publishes only from the owning service.
            if (state.remote_gate.is_some() && name == remote_gate::ALLOW_CHANGED)
                || !crate::props_reservation::may_publish(&name, &peer_id)
            {
                let mut resp = respond("10");
                resp.set("command", "topic.publish");
                resp.set(
                    "error",
                    "topic_reserved: only the registered owning service may publish to reserved pointer, titlebar, props, audit or settings snapshot topics",
                );
                let _ = tx.try_send(resp.to_wire());
                return;
            }
            // retain defaults to true per § 3.11.2
            let retain = msg.get("retain").map(|v| v != "false").unwrap_or(true);
            if !msg.body.starts_with("---\n") {
                let mut resp = respond("10");
                resp.set("command", "topic.publish");
                resp.body = subscription::PublishError::MalformedPayload.error_body();
                let _ = tx.try_send(resp.to_wire());
                return;
            }
            // Check before reserved-property canonicalisation can erase command.
            if bus::parse(&msg.body).is_ok_and(|inner| broker_only_session_event(&inner)) {
                let mut resp = respond("10");
                resp.set("command", "topic.publish");
                resp.body = r#"{"error":"reserved_name"}"#.into();
                let _ = tx.try_send(resp.to_wire());
                return;
            }
            // SPEC 12 §15.5 defense-in-depth (Codex C10b BLOCKER fix):
            // for reserved topics, strip every caller-supplied Bus
            // routing header from the inner so granted subscribers
            // can't be tricked into dispatching the fan-out frame as
            // an arbitrary command from a forged `from`. The
            // legitimate publisher already emits this shape; we
            // enforce it broker-side instead of trusting publishers.
            let canonical_body =
                crate::props_reservation::canonicalize_reserved_inner(&name, &msg.body);
            let body_ref: &str = canonical_body.as_deref().unwrap_or(&msg.body);
            match state
                .broker
                .publish_with_context(
                    &name,
                    body_ref,
                    &peer_id,
                    tx.clone(),
                    broker_origin_from_context(&state.peer_context),
                    retain,
                    state.principal.as_ref(),
                    msg.get("broker_connection"),
                )
                .await
            {
                Ok(outcome) => {
                    let mut resp = respond("0");
                    resp.set("command", "topic.publish");
                    resp.body = outcome.body().to_string();
                    let _ = tx.try_send(resp.to_wire());
                    dispatch_notifications(state, &outcome.notifications).await;
                }
                Err(e) => {
                    let mut resp = match e.session_error() {
                        Some(error) => session_delivery_error(
                            error,
                            state.principal.is_some(),
                            msg.get("id"),
                            Some("topic.publish"),
                        ),
                        None => respond(&e.rc().to_string()),
                    };
                    resp.set("command", "topic.publish");
                    resp.body = e.error_body();
                    let _ = tx.try_send(resp.to_wire());
                    dispatch_notifications(state, e.notifications()).await;
                }
            }
        }

        "topic.subscribe" => {
            let name = match msg.get("name") {
                Some(n) if !n.is_empty() => n.to_string(),
                _ => {
                    let mut resp = respond("10");
                    resp.set("command", "topic.subscribe");
                    resp.set("error", "topic.subscribe requires 'name' header");
                    let _ = tx.try_send(resp.to_wire());
                    return;
                }
            };
            // SPEC 12 §15.5: reserved property-substrate topics
            // refuse subscribe from every peer — including the
            // owning service. Subscribers go through
            // <svc>.props.watch / <svc>.props.audit.watch where
            // capability is re-checked.
            if (state.remote_gate.is_some()
                && name == remote_gate::ALLOW_CHANGED
                && !identity_map_readable(connection))
                || !crate::props_reservation::may_subscribe(&name)
            {
                let mut resp = respond("10");
                resp.set("command", "topic.subscribe");
                resp.set(
                    "error",
                    "topic_reserved: <svc>.props.records.changed and <svc>.props.audit are not directly subscribable; use <svc>.props.watch / <svc>.props.audit.watch (SPEC 12 §15.5)",
                );
                let _ = tx.try_send(resp.to_wire());
                return;
            }
            let (sub_id, replayed, seq, notices) = state
                .broker
                .subscribe_topic_verified(
                    &name,
                    &peer_id,
                    tx.clone(),
                    None,
                    state.principal.is_some(),
                )
                .await;
            let mut resp = respond("0");
            resp.set("command", "topic.subscribe");
            resp.body = format!(
                r#"{{"subscription_id": "{sub_id}", "replayed": {replayed}, "seq": {seq}}}"#
            );
            let _ = tx.try_send(resp.to_wire());
            dispatch_notifications(state, &notices).await;
        }

        "topic.unsubscribe" => {
            let name = match msg.get("name") {
                Some(n) if !n.is_empty() => n.to_string(),
                _ => {
                    let mut resp = respond("10");
                    resp.set("command", "topic.unsubscribe");
                    resp.set("error", "topic.unsubscribe requires 'name' header");
                    let _ = tx.try_send(resp.to_wire());
                    return;
                }
            };
            let notices = state.broker.unsubscribe_topic(&name, &peer_id).await;
            let mut resp = respond("0");
            resp.set("command", "topic.unsubscribe");
            resp.body = "{}".to_string();
            let _ = tx.try_send(resp.to_wire());
            dispatch_notifications(state, &notices).await;
        }

        "topic.subscriber_count" => {
            let name = match msg.get("name") {
                Some(n) if !n.is_empty() => n.to_string(),
                _ => {
                    let mut resp = respond("10");
                    resp.set("command", "topic.subscriber_count");
                    resp.set("error", "topic.subscriber_count requires 'name' header");
                    let _ = tx.try_send(resp.to_wire());
                    return;
                }
            };
            // SPEC 12 §15.5: only the owning service may read the
            // count for a reserved topic — subscriber cardinality is
            // a side channel non-owners must not observe.
            if !crate::props_reservation::may_read_count(&name, &peer_id) {
                let mut resp = respond("10");
                resp.set("command", "topic.subscriber_count");
                resp.set(
                    "error",
                    "topic_reserved: only the owning service may read subscriber_count for <svc>.props.records.changed or <svc>.props.audit (SPEC 12 §15.5)",
                );
                let _ = tx.try_send(resp.to_wire());
                return;
            }
            let count = state.broker.subscriber_count(&name).await;
            let mut resp = respond("0");
            resp.set("command", "topic.subscriber_count");
            resp.body = format!(r#"{{"count": {count}}}"#);
            let _ = tx.try_send(resp.to_wire());
        }

        "topic.list" => {
            let prefix = msg.get("prefix").filter(|s| !s.is_empty());
            let infos = state.broker.list(prefix).await;
            // SPEC 12 §15.5: reserved topics are visible only to
            // their owning service. The broker returns everything;
            // the handler filters here so the rule lives next to
            // the other reservation gates rather than leaking into
            // the broker.
            let visible: Vec<_> = infos
                .into_iter()
                .filter(|i| crate::props_reservation::visible_in_list(&i.name, &peer_id))
                .collect();
            let body = format_topic_list(&visible);
            let mut resp = respond("0");
            resp.set("command", "topic.list");
            resp.body = body;
            let _ = tx.try_send(resp.to_wire());
        }

        "topic.clear" => {
            let name = match msg.get("name") {
                Some(n) if !n.is_empty() => n.to_string(),
                _ => {
                    let mut resp = respond("10");
                    resp.set("command", "topic.clear");
                    resp.set("error", "topic.clear requires 'name' header");
                    let _ = tx.try_send(resp.to_wire());
                    return;
                }
            };
            // SPEC 12 §15.5: only the owning service may clear a
            // reserved topic's retained snapshot.
            if (state.remote_gate.is_some() && name == remote_gate::ALLOW_CHANGED)
                || !crate::props_reservation::may_clear(&name, &peer_id)
            {
                let mut resp = respond("10");
                resp.set("command", "topic.clear");
                resp.set(
                    "error",
                    "topic_reserved: only the owning service may clear <svc>.props.records.changed or <svc>.props.audit (SPEC 12 §15.5)",
                );
                let _ = tx.try_send(resp.to_wire());
                return;
            }
            let notify = msg.get("notify").map(|v| v != "false").unwrap_or(true);
            let (delivered, idle_notices) = state.broker.clear(&name, notify).await;
            let mut resp = respond("0");
            resp.set("command", "topic.clear");
            resp.body = format!(r#"{{"delivered": {delivered}}}"#);
            let _ = tx.try_send(resp.to_wire());
            // SPEC 12 C10b — clear-prune may have driven the topic to
            // zero subscribers (only dead txs remained); dispatch the
            // paired topic.idle so the publisher's view doesn't get
            // stuck in "active".
            dispatch_notifications(state, &idle_notices).await;
        }

        // ── UI event subscribe stubs (§ 6 Phase A — registered but not routed) ──
        //
        // These land in the shared subscription registry so the "one registry
        // under the hood" claim from the delta is honored, but no ui.event
        // routing is wired in v1. We return RC 5 (warning) with a body noting
        // the subscription was accepted but event delivery is pending.
        "ui.subscribe" => {
            // Parse "source: ..." and optional "action: ..." from the body's
            // key:value shape per spec § 3.9.
            let (source, action) = parse_ui_sub_body(&msg.body);
            let source = match source {
                Some(s) => s,
                None => {
                    let mut resp = respond("10");
                    resp.set("command", "ui.subscribe");
                    resp.set("error", "ui.subscribe requires 'source' in body");
                    let _ = tx.try_send(resp.to_wire());
                    return;
                }
            };
            let sub_id = state
                .broker
                .subscribe_ui_event(&peer_id, &source, action.as_deref(), tx.clone())
                .await;
            let mut resp = respond("5");
            resp.set("command", "ui.subscribe");
            resp.body = format!(
                r#"{{"subscription_id": "{sub_id}", "warning": "registered_but_not_routed"}}"#
            );
            let _ = tx.try_send(resp.to_wire());
        }

        "ui.unsubscribe" => {
            let (source, action) = parse_ui_sub_body(&msg.body);
            let source = match source {
                Some(s) => s,
                None => {
                    let mut resp = respond("10");
                    resp.set("command", "ui.unsubscribe");
                    resp.set("error", "ui.unsubscribe requires 'source' in body");
                    let _ = tx.try_send(resp.to_wire());
                    return;
                }
            };
            state
                .broker
                .unsubscribe_ui_event(&peer_id, &source, action.as_deref())
                .await;
            let mut resp = respond("0");
            resp.set("command", "ui.unsubscribe");
            resp.body = "{}".to_string();
            let _ = tx.try_send(resp.to_wire());
        }

        // SPEC 12 §15.5 / C10 — privileged subscribe-on-behalf command.
        //
        // The owning service of a reserved props topic (per
        // `props_reservation::reserved_owner`) uses this to subscribe
        // a third-party peer to a per-namespace slice of its
        // `<svc>.props.records.changed` or `<svc>.props.audit` topic.
        // The lower-level `topic.subscribe` is reservation-gated and
        // rejects every peer; the watch commands in `props`
        // call this command after their own capability re-check so the
        // live-fan-out wire becomes reachable from
        // `<svc>.props.watch` / `<svc>.props.audit.watch`.
        //
        // Auth model — confused-deputy guard:
        //   * Granter identity is the connection-state `peer_id`
        //     (registered service name set by `noded.register`, else
        //     synthesised anon id). NEVER the caller-supplied `from`
        //     header — `from` is the Bus routing field, the registry
        //     gate on `noded.register` is what binds a name to this
        //     specific tx channel.
        //   * `target_peer` is caller-supplied but is only used as a
        //     lookup key into the registry. The actual mpsc::Sender
        //     the broker fans out to is the one the target peer
        //     itself registered. A malicious owner can therefore
        //     cause unsolicited fan-out to *some other registered
        //     service* (DoS on target), but cannot impersonate the
        //     target or read their traffic. The scope of damage is
        //     bounded to the owner's own reserved topics.
        //   * Anonymous peers can't be `target_peer` — they aren't
        //     in the registry (no `noded.register`), so the lookup
        //     fails with `target_peer_not_connected` (rev-2 Q4).
        "noded.props.subscribe_grant" => {
            let topic = match msg.get("topic") {
                Some(t) if !t.is_empty() => t.to_string(),
                _ => {
                    let mut resp = respond("10");
                    resp.set("command", "noded.props.subscribe_grant");
                    resp.set("error", "subscribe_grant requires 'topic' header");
                    let _ = tx.try_send(resp.to_wire());
                    return;
                }
            };
            let target_peer = match msg.get("target_peer") {
                Some(p) if !p.is_empty() => p.to_string(),
                _ => {
                    let mut resp = respond("10");
                    resp.set("command", "noded.props.subscribe_grant");
                    resp.set("error", "subscribe_grant requires 'target_peer' header");
                    let _ = tx.try_send(resp.to_wire());
                    return;
                }
            };
            let namespace = match msg.get("namespace") {
                Some(n) if !n.is_empty() => n.to_string(),
                _ => {
                    let mut resp = respond("10");
                    resp.set("command", "noded.props.subscribe_grant");
                    resp.set(
                        "error",
                        "subscribe_grant requires 'namespace' header (no wildcard in v1)",
                    );
                    let _ = tx.try_send(resp.to_wire());
                    return;
                }
            };
            // Authorization: caller must be the topic's reserved
            // owner. Non-reserved topics are not grantable through
            // this command — peers can `topic.subscribe` them directly.
            let owner = match crate::props_reservation::reserved_owner(&topic) {
                Some(o) => o,
                None => {
                    let mut resp = respond("10");
                    resp.set("command", "noded.props.subscribe_grant");
                    resp.set(
                        "error",
                        "subscribe_grant is only valid for reserved \
                         <svc>.props.records.changed or <svc>.props.audit topics",
                    );
                    let _ = tx.try_send(resp.to_wire());
                    return;
                }
            };
            if owner != peer_id {
                let mut resp = respond("10");
                resp.set("command", "noded.props.subscribe_grant");
                resp.set(
                    "error",
                    "subscribe_grant denied: only the topic's owning service may grant",
                );
                let _ = tx.try_send(resp.to_wire());
                return;
            }
            // Look up the target's authenticated outbound channel.
            // Clone the Sender out of the registry under a read lock
            // so we don't hold it across the broker call. We then
            // explicitly reject a closed sender — the registry's
            // disconnect cleanup is itself eventual (a peer drop runs
            // `remove_peer` which only fires after the connection task
            // notices closure), so a window exists where the registry
            // still holds a Sender whose receiver has been dropped.
            // Returning the grant without the close-check would insert
            // a dead subscription that the broker can never deliver
            // through, and idempotency would resurrect it on every
            // re-grant. Fail loudly here so the caller re-grants after
            // the target reconnects (the registry refresh) instead.
            let target_tx = {
                let reg = state.registry.read().await;
                reg.get(&target_peer)
                    .map(|e| (e.tx.clone(), e.traffic_class.protected()))
            };
            let (target_tx, target_verified) = match target_tx {
                Some((t, verified)) if !t.is_closed() => (t, verified),
                _ => {
                    let mut resp = respond("10");
                    resp.set("command", "noded.props.subscribe_grant");
                    resp.set("error", "target_peer_not_connected");
                    let _ = tx.try_send(resp.to_wire());
                    return;
                }
            };
            let filter = subscription::BodyFilter {
                namespace: namespace.clone(),
            };
            let (sub_id, _replayed, _seq, notices) = state
                .broker
                .subscribe_topic_verified(
                    &topic,
                    &target_peer,
                    target_tx,
                    Some(filter),
                    target_verified,
                )
                .await;
            let mut resp = respond("0");
            resp.set("command", "noded.props.subscribe_grant");
            resp.body = format!(
                r#"{{"subscription_id":"{}","namespace":"{}"}}"#,
                escape_json_string(&sub_id),
                escape_json_string(&namespace),
            );
            let _ = tx.try_send(resp.to_wire());
            dispatch_notifications(state, &notices).await;
        }

        // SPEC 07 §2 — uniform property surface (L1).
        // `noded.props.{get,list,describe}` against the consolidated
        // node daemon's observable state.
        "noded.props.get" | "noded.props.list" | "noded.props.describe" => {
            let suffix = &command["noded.props.".len()..];
            let snapshot = collect_props(state).await;
            // Accept args as either an `args` header (string-encoded JSON,
            // per SPEC 07 §2 examples) or as the message body (RPC-style
            // call from Mix/bus::native_client, which puts named args in the
            // body). Header takes precedence.
            let args_json = crate::props::parse_args(msg.get("args")).or_else(|| {
                if msg.body.is_empty() {
                    None
                } else {
                    serde_json::from_str(&msg.body).ok()
                }
            });
            // L1: no in-mesh trust check yet → always honour `sensitive: true`
            // by redacting. Broker-level reveal-from-mesh enforcement lands in
            // SPEC 07 §7.2 follow-up work.
            let resp_inner = props::bus::dispatch_props(
                &snapshot,
                suffix,
                args_json.as_ref(),
                /* redact_sensitive = */ true,
            );
            let mut resp = respond(&resp_inner.rc.to_string());
            resp.set("command", command);
            resp.body = resp_inner.body;
            let _ = tx.try_send(resp.to_wire());
        }

        // SPEC 07 §3 — subscribe to property change events. Sugar over
        // `topic.subscribe name=noded.props.changed` so callers don't have
        // to know the topic name.
        "props.watch" | "noded.props.watch" => {
            let topic = crate::props::PROPS_CHANGED_TOPIC;
            let (sub_id, replayed, seq, notices) = state
                .broker
                .subscribe_topic_verified(
                    topic,
                    &peer_id,
                    tx.clone(),
                    None,
                    state.principal.is_some(),
                )
                .await;
            let mut resp = respond("0");
            resp.set("command", command);
            resp.body = format!(
                r#"{{"subscription_id": "{sub_id}", "topic": "{topic}", "replayed": {replayed}, "seq": {seq}}}"#
            );
            let _ = tx.try_send(resp.to_wire());
            dispatch_notifications(state, &notices).await;
        }

        // SPEC 07 §5.1 — spec distribution.
        "spec.get" | "spec.v2.get" => {
            let args_json = crate::props::parse_args(msg.get("args")).or_else(|| {
                if msg.body.is_empty() {
                    None
                } else {
                    serde_json::from_str(&msg.body).ok()
                }
            });
            let dir = state.spec_dir.as_deref().map(|p| p.as_path());
            let result = match (state.spec_release.as_deref(), command) {
                (Some(release), "spec.v2.get") => release.get_v2(args_json.as_ref()),
                (Some(release), _) => release.get_legacy(args_json.as_ref()),
                (None, "spec.v2.get") => crate::spec_release::error("release_unavailable"),
                (None, _) => crate::spec::dispatch_spec_get(dir, args_json.as_ref()),
            };
            let mut resp = respond(&result.rc.to_string());
            resp.set("command", command);
            for (k, v) in &result.headers {
                resp.set(k, v);
            }
            if let Some(err) = &result.error {
                resp.set("error", err);
            }
            resp.body = result.body;
            let _ = tx.try_send(resp.to_wire());
        }

        _ => {
            let mut resp = respond("10");
            resp.set("error", &format!("Unknown noded command: '{command}'"));
            resp.body = control::unknown("noded", command);
            let _ = tx.try_send(resp.to_wire());
        }
    }
}

/// BROKER-017: deliberately does not decode the UID. Leading-zero and
/// overflowing encodings are reserved just like canonically issued names.
fn reserved_session_name(name: &str) -> bool {
    let Some((prefix, suffix)) = name.split_once('-') else {
        return false;
    };
    let bytes = prefix.as_bytes();
    (2..=8).contains(&bytes.len())
        && matches!(bytes[0], b't' | b'c')
        && bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && suffix.len() == 22
        && suffix
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || (b'2'..=b'7').contains(&byte))
}

/// The broker publishes and answers as `noded`, and mints `noded-<n>`
/// correlators; consumers treat `from: noded` as the broker itself, so the
/// name and its whole `noded-` namespace are never a client's to register.
fn reserved_broker_name(name: &str) -> bool {
    name == "noded" || name.starts_with("noded-")
}

fn reserved_task_name(name: &str) -> bool {
    name == "log"
        || name == "mon"
        || name.starts_with("log-observe-")
        || name.starts_with("anon-")
        || name.starts_with("bridge-")
}

pub(crate) fn is_reserved_service_name(name: &str) -> bool {
    reserved_broker_name(name)
        || reserved_task_name(name)
        || reserved_session_name(name)
        || reserved_history_handle(name)
}

fn identity_map_readable(connection: &bus::native_session::PeerContext) -> bool {
    // PeerContext.transport is the broker-owned listener snapshot: require
    // Some(LocalUnix), not a missing snapshot or any mesh/TCP/TLS transport.
    matches!(
        connection.transport,
        Some(TransportIdentity::LocalUnix { .. })
    ) && matches!(connection.identity,
            bus::native_session::PeerIdentity::UnixPeer { uid, .. }
                if uid == 0 || uid == unsafe { libc::geteuid() })
}

fn reserved_history_handle(name: &str) -> bool {
    name == "svc-overflow"
        || name
            .strip_prefix("svc-")
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

fn is_reserved_infrastructure_name(name: &str) -> bool {
    reserved_broker_name(name) || reserved_task_name(name) || reserved_history_handle(name)
}

/// Parse a `ui.subscribe` body (`key: value` lines per § 3.9). Returns
/// `(source, action)`.
fn parse_ui_sub_body(body: &str) -> (Option<String>, Option<String>) {
    let mut source = None;
    let mut action = None;
    for line in body.lines() {
        let line = line.trim();
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim();
            let v = v.trim().to_string();
            match k {
                "source" => source = Some(v),
                "action" => action = Some(v),
                _ => {}
            }
        }
    }
    (source, action)
}

/// Format `TopicInfo` entries as a JSON array for `topic.list` responses.
fn format_topic_list(infos: &[TopicInfo]) -> String {
    let parts: Vec<String> = infos
        .iter()
        .map(|info| {
            let last_pub = match &info.last_publisher {
                Some(p) => format!(r#""{}""#, escape_json_string(p)),
                None => "null".to_string(),
            };
            format!(
                r#"{{"name":"{}","subscribers":{},"has_snapshot":{},"snapshot_seq":{},"snapshot_size":{},"last_publisher":{},"stale":{}}}"#,
                escape_json_string(&info.name),
                info.subscribers,
                info.has_snapshot,
                info.snapshot_seq,
                info.snapshot_size,
                last_pub,
                info.stale,
            )
        })
        .collect();
    format!("[{}]", parts.join(","))
}

fn escape_json_string(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
pub(crate) mod tests {
    //! Broker regression tests, including bounded diagnostic emission.
    #[tokio::test]
    async fn reload_observation_bounds_receivers_that_never_drop() {
        let (tx, rx) = tokio::sync::mpsc::channel::<String>(1);
        let (settled_tx, settled_rx) = tokio::sync::mpsc::channel::<String>(1);
        drop(settled_rx);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(20);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            super::observe_reload_teardown(vec![tx.clone(), tx, settled_tx], vec![], deadline),
        )
        .await
        .expect("teardown observation wedged");
        assert_eq!(result, (2, 0));
        drop(rx);
        // A later observation can proceed after the first one expires.
        assert_eq!(
            super::observe_reload_teardown(vec![], vec![], deadline).await,
            (0, 0)
        );
    }
    // A thread-local subscriber cannot isolate process-wide callsite interest.
    fn log_capture_subprocess(test: &str) -> bool {
        let test = format!("{}::{test}", module_path!().split_once("::").unwrap().1);
        if std::env::var("MIXVIU_LOG_CAPTURE_TEST").as_deref() == Ok(test.as_str()) {
            return false;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test, "--nocapture"])
            .env("MIXVIU_LOG_CAPTURE_TEST", &test)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{test}:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        true
    }

    #[tokio::test]
    async fn refusal_totals_are_live_in_info() {
        let state = mesh_delivery_test_state().await;
        let before = super::refusal_totals(
            &state.mesh,
            &super::FRAME_REFUSALS.lock().unwrap(),
            false,
        )["frame_refusals"]
            .as_u64()
            .unwrap();
        super::frame_refused(
            "test-info",
            "info-peer",
            "192.0.2.1",
            config::node::AdmissionMode::Observe,
        );
        let mut challenge = bus::wire::BusMessage::new().with_header("id", "info-challenge");
        challenge.body =
            serde_json::json!({"verifying_broker_node": "wrong", "mesh_fqdn": "example.test"})
                .to_string();
        assert!(
            mesh::build_admit_response(
                &challenge,
                "local",
                &Some(mesh::seed::D2Seed::new([9; 32])),
                "info-peer",
                "example.test",
                1
            )
            .is_none()
        );
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let request = bus::wire::BusMessage::new().with_header("command", "noded.info");
        super::handle_noded_command(
            &request,
            &tx,
            &state,
            &mut None,
            "probe-test",
            &state.peer_context,
            &mut crate::observe::Outcome::BrokerHandled,
        )
        .await;
        let reply = bus::wire::parse(&rx.recv().await.unwrap()).unwrap();
        let info: serde_json::Value = serde_json::from_str(&reply.body).unwrap();
        assert!(
            info["meta"]["refusal_totals"]["frame_refusals"]
                .as_u64()
                .unwrap()
                > before
        );
        assert!(
            info["meta"]["refusal_totals"]["challenge_refusals"]
                .as_u64()
                .unwrap()
                <= mesh::challenge_refusal_total()
        );
        assert!(
            info["meta"]["refusal_totals"]["challenge_refusals"]
                .as_u64()
                .unwrap()
                > 0
        );
    }

    #[test]
    fn listener_refusals_coalesce_per_peer_and_reason_for_a_minute() {
        if log_capture_subprocess("listener_refusals_coalesce_per_peer_and_reason_for_a_minute") {
            return;
        }
        #[derive(Clone, Default)]
        struct Capture(Arc<StdMutex<Vec<u8>>>);
        impl std::io::Write for Capture {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let output = Capture::default();
        let writer = output.clone();
        let _guard = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .with_writer(move || writer.clone())
            .set_default();
        // Refresh callsites that parallel tests may have hit without a subscriber.
        tracing::callsite::rebuild_interest_cache();
        let reasons = [
            "test-reason-one",
            super::UNADVERTISED_ORIGIN,
            super::INVALID_ORIGIN,
        ];
        {
            let mut logs = super::FRAME_REFUSALS.lock().unwrap();
            for peer in ["coalesce-alpha", "coalesce-beta"] {
                for reason in reasons {
                    logs.remove(&(peer.to_owned(), reason));
                }
            }
        }
        let now = std::time::Instant::now();
        super::frame_refused_at(
            super::UNADVERTISED_ORIGIN,
            "identity-off",
            "192.0.2.1",
            config::node::AdmissionMode::Off,
            now,
        );
        for second in 0..180 {
            for peer in ["coalesce-alpha", "coalesce-beta"] {
                for reason in reasons {
                    super::frame_refused_at(
                        reason,
                        peer,
                        "192.0.2.1",
                        config::node::AdmissionMode::Observe,
                        now + std::time::Duration::from_secs(second),
                    );
                }
            }
        }
        let logs = super::FRAME_REFUSALS.lock().unwrap();
        assert_eq!(
            logs[&("identity-off".into(), super::UNADVERTISED_ORIGIN)].total(),
            1
        );
        let text = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
        assert_eq!(text.lines().count(), 18, "{text}");
        for line in text.lines() {
            assert!(line.contains(r#"event="frame.refused""#), "{line}");
            assert!(line.contains(r#"posture="observe""#), "{line}");
        }
        for peer in ["coalesce-alpha", "coalesce-beta"] {
            for reason in reasons {
                assert_eq!(logs[&(peer.to_owned(), reason)].total(), 180);
                assert_eq!(
                    text.lines()
                        .filter(|line| line.contains(peer) && line.contains(reason))
                        .count(),
                    3
                );
            }
        }
        assert!(
            text.lines()
                .any(|line| { line.contains(super::UNADVERTISED_ORIGIN) && line.contains("WARN") })
        );
        assert!(
            text.lines().any(|line| {
                line.contains(super::INVALID_ORIGIN) && line.contains("would-refuse")
            })
        );
    }
    // The 2026-04-28 log-feedback regression below floods a service subscribed
    // to its own tap. Drops are deduped and warnings coalesced per call site.

    include!("frame_policy_tests.rs");
    include!("identity_tests.rs");
    include!("tls_tests.rs");
    mod manifest_tests {
        include!("manifest_tests.rs");
    }
    mod projection_tests {
        include!("projection_tests.rs");
    }
    mod registry_notice_tests {
        include!("registry_notice_tests.rs");
    }
    use std::collections::HashMap;
    use std::net::{Ipv4Addr, TcpListener};
    use std::sync::Arc;
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use arc_swap::ArcSwap;
    use config::node::AdmissionMode;
    use mesh::{DEFAULT_NODED_PORT, MeshConfig, MeshInbound, MeshPeers, PeerConfig};
    use tokio::sync::{RwLock, mpsc, oneshot};
    use tracing_subscriber::Layer;
    use tracing_subscriber::layer::{Context, SubscriberExt};
    use tracing_subscriber::util::SubscriberInitExt;

    use super::{
        AppState, PendingResponseTable, SessionAdmission, apply_inventory_reload,
        emit_listener_endpoint_state,
    };
    use crate::observe::ObserveManager;
    use crate::subscription::SubscriptionBroker;

    #[test]
    fn unavailable_service_reply_keeps_legacy_body_unless_requested() {
        for (code, status) in [
            ("SERVICE_NOT_FOUND", "not found"),
            ("SERVICE_DISCONNECTED", "disconnected"),
        ] {
            for format in [None, Some("text"), Some("json")] {
                let mut request = super::BusMessage::new();
                if let Some(format) = format {
                    request.set("error_format", format);
                }
                let reply = super::unavailable_service_reply(&request, "ghost", code, status);
                let message = format!("Service 'ghost' {status}");
                assert_eq!(reply.get("rc"), Some("10"));
                assert_eq!(reply.get("error"), Some(message.as_str()));
                assert_eq!(reply.get("error_code"), Some(code));
                if format == Some("json") {
                    let body: serde_json::Value = serde_json::from_str(&reply.body).unwrap();
                    assert_eq!(body["error_code"], code);
                    assert_eq!(body["message"], message);
                    assert_eq!(body["service"], "ghost");
                } else {
                    assert!(reply.body.is_empty());
                }
            }
        }
    }

    #[derive(Default)]
    struct EventNameVisitor {
        name: Option<String>,
    }

    impl tracing::field::Visit for EventNameVisitor {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if field.name() == "event" {
                self.name = Some(format!("{value:?}").trim_matches('"').to_string());
            }
        }

        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            if field.name() == "event" {
                self.name = Some(value.to_string());
            }
        }
    }

    struct RecordEventNames(Arc<StdMutex<Vec<String>>>);

    impl<S: tracing::Subscriber> Layer<S> for RecordEventNames {
        fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
            let mut visitor = EventNameVisitor::default();
            event.record(&mut visitor);
            if let Some(name) = visitor.name {
                self.0.lock().unwrap().push(name);
            }
        }
    }

    struct CountWarns(Arc<AtomicU64>);

    impl<S: tracing::Subscriber> Layer<S> for CountWarns {
        fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
            if *event.metadata().level() == tracing::Level::WARN {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Bind an ephemeral loopback listener for a test broker and return it
    /// with its `host:port`, for [`super::run_on`]. The listener is held from
    /// bind to serve: probing a port, dropping it and letting noded rebind
    /// lets an outbound ephemeral connection take the port in between.
    /// Returns `None` when the test environment can't bind to localhost
    /// (sandboxed CI seen in the wild rejects with `PermissionDenied`);
    /// callers should `return` rather than panic.
    fn pick_listener() -> Option<(tokio::net::TcpListener, String)> {
        let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, 0)) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("pick_listener: bind to 127.0.0.1:0 failed ({e}); skipping test");
                return None;
            }
        };
        let listen = listener.local_addr().ok()?.to_string();
        listener.set_nonblocking(true).ok()?;
        Some((tokio::net::TcpListener::from_std(listener).ok()?, listen))
    }

    #[test]
    fn noded_peers_reports_active_signed_table_or_complete_etc_fallback() {
        use super::noded_peers_body;
        use crate::authority::{Accepted, Posture, RoutingMember};
        use crate::routing::RoutingAuthority;
        use mesh::PeerConfig;

        // Epoch diagnostics are process-wide. Own this peer key and seed it
        // through the real admission path before taking the peers snapshot.
        const PEER: &str = "peers-report-epoch-fixture";
        let mut challenge = bus::wire::BusMessage::new().with_header("id", "peers-report");
        challenge.body = serde_json::json!({
            "verifying_broker_node": PEER,
            "mesh_fqdn": "example.internal",
            "inventory_epoch": 7,
            "session_id": "AQEBAQEBAQEBAQEBAQEBAQ==",
            "server_nonce": "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI=",
        })
        .to_string();
        assert!(
            mesh::build_admit_response(
                &challenge,
                "alpha",
                &Some(mesh::seed::D2Seed::new([9; 32])),
                PEER,
                "example.internal",
                7,
            )
            .is_some()
        );

        let etc_roster = vec![PeerConfig {
            transport: None,
            name: PEER.into(),
            mesh_ip: "192.0.2.99".parse().unwrap(),
            noded_port: 4300,
        }];
        let verified_posture = Posture::Verified(Accepted {
            epoch: 7,
            recovery_generation: 0,
            via_recovery: false,
            mesh: "example.internal".into(),
            hash: "authority-hash".into(),
            verified_by: vec![],
            verify_keys: vec![],
            members: vec![],
            routing_view: vec![
                RoutingMember::ActiveBus {
                    name: "alpha".into(),
                    mesh_ip: "192.0.2.5".parse().unwrap(),
                    noded_port: 4200,
                    endpoints: None,
                },
                RoutingMember::ActiveBus {
                    name: PEER.into(),
                    mesh_ip: "192.0.2.6".parse().unwrap(),
                    noded_port: 4300,
                    endpoints: None,
                },
            ],
            members_full: std::collections::BTreeMap::new(),
        });
        let verified =
            RoutingAuthority::new(verified_posture, "alpha", "192.0.2.5", 4200, &etc_roster);

        let body = noded_peers_body("alpha", "192.0.2.5:0", 4200, &verified);
        // Existing fields and per-peer shape remain byte-semantically compatible.
        assert_eq!(body["node"], "alpha");
        assert_eq!(body["mesh_addr"], "192.0.2.5");
        assert_eq!(body["wg_ip"], body["mesh_addr"]);
        assert_eq!(body["port"], 4200);
        assert_eq!(body["peers"][0]["name"], PEER);
        assert_eq!(body["peers"][0]["mesh_addr"], "192.0.2.6");
        assert_eq!(body["peers"][0]["wg_ip"], body["peers"][0]["mesh_addr"]);
        assert_eq!(body["peers"][0]["port"], 4300);
        assert_eq!(body["peers"][0]["challenge_epoch"], serde_json::json!(7));
        assert_eq!(body["source"], "signed-inventory");
        assert_eq!(body["authority"]["epoch"], 7);
        assert_eq!(body["authority"]["hash"], "authority-hash");
        assert_eq!(body["authority"]["self"], "active-bus");
        assert_eq!(body["authority"]["routing_view"][0]["class"], "active-bus");
        assert_eq!(body["authority"]["routing_view"][0]["noded_port"], 4200);

        let removed_self = RoutingAuthority::new(
            Posture::Verified(Accepted {
                epoch: 8,
                recovery_generation: 0,
                via_recovery: false,
                mesh: "example.internal".into(),
                hash: "removed-self-hash".into(),
                verified_by: vec![],
                verify_keys: vec![],
                members: vec![],
                routing_view: vec![RoutingMember::ActiveBus {
                    name: PEER.into(),
                    mesh_ip: "192.0.2.6".parse().unwrap(),
                    noded_port: 4300,
                    endpoints: None,
                }],
                members_full: std::collections::BTreeMap::new(),
            }),
            "alpha",
            "192.0.2.5",
            4200,
            &etc_roster,
        );
        let removed_body = noded_peers_body("alpha", "192.0.2.5:0", 4200, &removed_self);
        assert_eq!(removed_body["peers"], serde_json::json!([]));
        assert_eq!(removed_body["authority"]["self"], "missing");

        let unverified = RoutingAuthority::new(
            Posture::Unverified {
                reason: "migration".into(),
            },
            "alpha",
            "192.0.2.5",
            4200,
            &etc_roster,
        );
        let fallback = noded_peers_body("alpha", "192.0.2.5:0", 4200, &unverified);
        assert_eq!(fallback["source"], "etc-roster-fallback");
        assert_eq!(fallback["peers"][0]["mesh_addr"], "192.0.2.99");
        assert_eq!(fallback["peers"][0]["port"], 4300);
        assert_eq!(fallback["peers"][0]["name"], PEER);
        assert_eq!(fallback["peers"][0]["challenge_epoch"], 7);
        assert!(fallback.get("authority").is_none());
    }

    /// SPEC 13 §14 / §7.8 B3 (slice 2-c-0): `drain_for_channel` enumerates +
    /// removes only the calling session's in-flight entries, leaving other
    /// sessions' entries intact, and preserves each entry's captured §14
    /// `class` + caller identity — the population the `delivery.inflight_fate`
    /// churn instrumentation records at session drop.
    #[tokio::test]
    async fn drain_for_channel_scopes_to_one_session() {
        use super::PendingResponseTable;
        use bus::wire::BusMessage;
        use tokio::sync::mpsc;

        let table = PendingResponseTable::new();
        let (tx_a, _rx_a) = mpsc::channel::<String>(4);
        let (tx_b, _rx_b) = mpsc::channel::<String>(4);

        // Two rpc requests (no `type` header → class `rpc`) from session A.
        for id in ["a1", "a2"] {
            let mut m = BusMessage::new();
            m.set("id", id);
            assert!(
                table
                    .register(&mut m, &tx_a, Some("caller-a"), &tx_a)
                    .await
                    .is_some()
            );
        }
        // An id-bearing `event` from session B — class must be captured as
        // `event`, not assumed `rpc` (register does not enforce request-only).
        let mut mb = BusMessage::new();
        mb.set("type", "event");
        mb.set("id", "b1");
        assert!(
            table
                .register(&mut mb, &tx_b, Some("caller-b"), &tx_b)
                .await
                .is_some()
        );

        // Draining A returns A's two entries — caller ids preserved, class
        // `rpc` — and leaves B untouched.
        let drained_a = table.drain_for_channel(&tx_a).await;
        assert_eq!(drained_a.len(), 2);
        assert!(drained_a.iter().all(|(_, p)| p.class == "rpc"));
        let mut a_ids: Vec<String> = drained_a.iter().map(|(_, p)| p.caller_id.clone()).collect();
        a_ids.sort();
        assert_eq!(a_ids, vec!["a1".to_string(), "a2".to_string()]);

        // B's entry survived A's drain; its captured class is `event`.
        let drained_b = table.drain_for_channel(&tx_b).await;
        assert_eq!(drained_b.len(), 1);
        assert_eq!(drained_b[0].1.caller_id, "b1");
        assert_eq!(drained_b[0].1.class, "event");

        // Table is now empty; a re-drain of a drained channel is a no-op.
        assert!(table.drain_for_channel(&tx_a).await.is_empty());
    }

    /// `census` counts every entry and, separately, those whose responder
    /// has gone, without changing the table.
    #[tokio::test]
    async fn census_counts_entries_with_a_closed_responder() {
        use super::PendingResponseTable;
        use bus::wire::BusMessage;
        use tokio::sync::mpsc;

        let table = PendingResponseTable::new();
        let (caller, _caller_rx) = mpsc::channel::<String>(4);
        let (gone, gone_rx) = mpsc::channel::<String>(4);
        let (live, _live_rx) = mpsc::channel::<String>(4);
        for (index, responder) in [&gone, &gone, &live].into_iter().enumerate() {
            let mut m = BusMessage::new();
            m.set("id", &format!("c{index}"));
            table
                .register(&mut m, &caller, Some("caller"), responder)
                .await
                .unwrap();
        }
        assert_eq!(table.census().await, (3, 0));
        drop(gone_rx);
        assert_eq!(table.census().await, (3, 2));
        assert_eq!(table.census().await, (3, 2));
    }

    /// SPEC 13 §9a B1 self-check (2-c-1a). Only a concrete bind to the
    /// configured mesh IP passes.
    #[test]
    fn bind_is_mesh_addr_requires_own_mesh_addr() {
        use super::bind_is_mesh_addr;
        let mesh_addr = "192.0.2.5";
        assert!(
            bind_is_mesh_addr("192.0.2.5:4200", mesh_addr),
            "bound to own mesh_addr"
        );
        assert!(
            !bind_is_mesh_addr("0.0.0.0:4200", mesh_addr),
            "0.0.0.0 exposes off-mesh"
        );
        assert!(
            !bind_is_mesh_addr("[::]:4200", mesh_addr),
            ":: exposes off-mesh"
        );
        assert!(
            !bind_is_mesh_addr("127.0.0.1:4200", mesh_addr),
            "loopback differs from mesh_addr"
        );
        assert!(
            !bind_is_mesh_addr("198.51.100.5:4200", mesh_addr),
            "a different IP fails closed"
        );
        assert!(
            !bind_is_mesh_addr("not-an-addr", mesh_addr),
            "unparseable fails closed"
        );
        assert!(
            !bind_is_mesh_addr("192.0.2.5:4200", "bad-ip"),
            "bad mesh_addr fails closed"
        );
    }

    /// SPEC 13 §9a (2-c-1a): the d2-seed read returns `None` (prover-incapable,
    /// not an error) on missing/short/non-base64, `Some` on a valid 32-byte seed.
    #[test]
    fn load_d2_seed_none_on_missing_or_malformed() {
        use super::load_d2_seed;
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD;
        assert!(load_d2_seed(std::path::Path::new("/nonexistent/d2.seed")).is_none());
        let dir = std::env::temp_dir();
        let good = dir.join("mix_test_d2_good.seed");
        std::fs::write(&good, b64.encode([7u8; 32])).unwrap();
        assert_eq!(
            load_d2_seed(&good),
            Some(mesh::seed::D2Seed::new([7u8; 32]))
        );
        std::fs::remove_file(&good).ok();
        let short = dir.join("mix_test_d2_short.seed");
        std::fs::write(&short, b64.encode([7u8; 16])).unwrap();
        assert!(load_d2_seed(&short).is_none());
        std::fs::remove_file(&short).ok();
        let bad = dir.join("mix_test_d2_bad.seed");
        std::fs::write(&bad, "!!! not base64 !!!").unwrap();
        assert!(load_d2_seed(&bad).is_none());
        std::fs::remove_file(&bad).ok();
    }

    /// SPEC 13 §9a (2-c-2a): the seed-read classifier distinguishes the normal
    /// pre-ceremony **absent** state (silent `None`) from a present-but-
    /// **unreadable** file (the perms bug — LOUD) and a malformed body. Tested
    /// purely (no root / no filesystem) so the `PermissionDenied` arm is
    /// covered regardless of the test user.
    #[test]
    fn classify_seed_read_distinguishes_absent_from_unreadable() {
        use super::{SeedRead, classify_seed_read};
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD;
        // NotFound → Absent (silent — normal before the d2 ceremony).
        assert_eq!(
            classify_seed_read(Err(std::io::Error::from(std::io::ErrorKind::NotFound))),
            SeedRead::Absent
        );
        // Any other IO error (esp. PermissionDenied) → Unreadable (LOUD).
        match classify_seed_read(Err(std::io::Error::from(
            std::io::ErrorKind::PermissionDenied,
        ))) {
            SeedRead::Unreadable(_) => {}
            other => panic!("expected Unreadable, got {other:?}"),
        }
        // Readable + valid base64-32 → Loaded.
        assert_eq!(
            classify_seed_read(Ok(Some(zeroize::Zeroizing::new(
                b64.encode([7u8; 32]).into_bytes()
            )))),
            SeedRead::Loaded(mesh::seed::D2Seed::new([7u8; 32]))
        );
        // Readable but wrong length / not base64 → Malformed (LOUD).
        assert_eq!(
            classify_seed_read(Ok(Some(zeroize::Zeroizing::new(
                b64.encode([7u8; 16]).into_bytes()
            )))),
            SeedRead::Malformed
        );
        assert_eq!(
            classify_seed_read(Ok(Some(zeroize::Zeroizing::new(
                b"!!! not base64 !!!".to_vec()
            )))),
            SeedRead::Malformed
        );
    }

    #[test]
    fn d2_seed_debug_and_malformed_buffers() {
        let read = super::SeedRead::Loaded(mesh::seed::D2Seed::new([173; 32]));
        let debug = format!("{read:?}");
        assert_eq!(debug, "Loaded(<redacted>)");
        assert!(!debug.contains("173"));
        assert_eq!(format!("{:?}", super::SeedRead::Absent), "Absent");
        assert_eq!(format!("{:?}", super::SeedRead::Malformed), "Malformed");
        assert_eq!(
            format!(
                "{:?}",
                super::SeedRead::Unreadable("PermissionDenied".into())
            ),
            "Unreadable(\"PermissionDenied\")"
        );
        for source in [
            vec![0xff; 44],
            b"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA!".to_vec(),
        ] {
            assert_eq!(
                super::classify_seed_read(Ok(Some(zeroize::Zeroizing::new(source)))),
                super::SeedRead::Malformed
            );
        }
    }

    #[test]
    fn d2_seed_oversize_file_is_malformed_not_a_valid_prefix() {
        use base64::Engine as _;
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!("d2-size-{}", rand::random::<u64>()));
        let mut source = base64::engine::general_purpose::STANDARD
            .encode([173; 32])
            .into_bytes();
        source.resize(128, b' ');
        std::fs::write(&path, &source).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        assert!(super::load_d2_seed(&path).is_some());
        source.resize(4096, b' ');
        std::fs::write(&path, &source).unwrap();
        assert!(super::read_d2_seed(&path).unwrap().is_none());
        assert_eq!(
            super::classify_seed_read(super::read_d2_seed(&path)),
            super::SeedRead::Malformed
        );
        assert!(super::load_d2_seed(&path).is_none());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn d2_seed_file_policy_warns_once_and_never_follows_or_blocks() {
        use base64::Engine as _;
        use std::os::unix::fs::{PermissionsExt, symlink};
        let directory = std::env::temp_dir().join(format!("d2-policy-{}", rand::random::<u64>()));
        std::fs::create_dir(&directory).unwrap();
        let target = directory.join("seed");
        let b64 = base64::engine::general_purpose::STANDARD;
        std::fs::write(&target, b64.encode([173; 32])).unwrap();
        // This fixture is owned by the euid, so group read warns even when
        // the tests run as root. Root-owned 0640 is for a different euid.
        for mode in [0o600, 0o640, 0o660, 0o644] {
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(mode)).unwrap();
            let mut findings = Vec::new();
            assert_eq!(
                super::classify_seed_read(super::read_d2_seed_with(
                    &target,
                    |path, mode, owner| findings.push((path.to_path_buf(), mode, owner)),
                )),
                super::SeedRead::Loaded(mesh::seed::D2Seed::new([173; 32]))
            );
            if mode == 0o600 {
                assert!(findings.is_empty(), "{findings:?}");
            } else {
                // SAFETY: geteuid has no preconditions.
                let owner = unsafe { libc::geteuid() };
                assert_eq!(findings, vec![(target.clone(), mode, owner)]);
            }
        }
        let link = directory.join("link");
        symlink(&target, &link).unwrap();
        assert!(matches!(
            super::classify_seed_read(super::read_d2_seed_with(&link, |_, _, _| {
                panic!("symlink must be refused before checking permissions")
            })),
            super::SeedRead::Unreadable(_)
        ));
        let fifo = directory.join("fifo");
        let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: name is a live NUL-terminated path, and mode is valid.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(super::classify_seed_read(super::read_d2_seed_with(
                &fifo,
                |_, _, _| panic!("FIFO must be refused before checking permissions"),
            )));
        });
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(1)).unwrap(),
            super::SeedRead::Unreadable("seed is not a regular file".into())
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    /// SPEC 13 §9a (2-c-1a): observe never refuses; enforce degrades to
    /// `refuse-all` (fail closed) without a verified trust root or mesh bind.
    #[test]
    fn admission_effective_fail_closed() {
        use super::admission_effective;
        use config::node::AdmissionMode::{Enforce, Observe, Off};
        assert_eq!(admission_effective(Off, true, true), ("off", ""));
        assert_eq!(admission_effective(Observe, false, false), ("observe", ""));
        assert_eq!(admission_effective(Enforce, true, true), ("enforce", ""));
        assert_eq!(
            admission_effective(Enforce, true, false),
            ("refuse-all", "no-verified-trust-root")
        );
        assert_eq!(
            admission_effective(Enforce, false, true),
            ("refuse-all", "non-mesh-bind")
        );
    }

    /// SPEC 13 §9a (2-c-2b): the fail-closed predicate — `None` for off/observe
    /// and a healthy enforce; the §17 reason (trust-root before bind) otherwise.
    #[test]
    fn enforce_refuses_all_predicate() {
        use super::enforce_refuses_all;
        use config::node::AdmissionMode::{Enforce, Observe, Off};
        assert_eq!(enforce_refuses_all(Off, false, false), None);
        assert_eq!(enforce_refuses_all(Observe, false, false), None);
        assert_eq!(enforce_refuses_all(Enforce, true, true), None);
        assert_eq!(
            enforce_refuses_all(Enforce, true, false),
            Some("no-verified-trust-root")
        );
        assert_eq!(
            enforce_refuses_all(Enforce, false, true),
            Some("non-mesh-bind")
        );
        // Trust-root is checked before bind (same order as admission_effective).
        assert_eq!(
            enforce_refuses_all(Enforce, false, false),
            Some("no-verified-trust-root")
        );
    }

    /// SPEC 13 §9a (2-c-2b) — THE security matrix as a pure-function test (a
    /// loopback integration client would always classify same-node and never
    /// reach the gated path). Covers every row of the design's enforce table.
    #[test]
    fn register_gate_security_matrix() {
        use super::{RegisterGate, SessionAdmission, register_gate_decision};
        use config::node::AdmissionMode::{Enforce, Observe, Off};

        let bind = "192.0.2.5:4200";
        let loopback = true; // Only Unix SO_PEERCRED grants local privilege.
        let inter = false;
        let none = SessionAdmission::default(); // no proof seen
        let proved = |n: &str| SessionAdmission {
            admitted_node: Some(n.to_string()),
            last_detail: None,
            response_seen: true,
            ..Default::default()
        };
        let refused = |d: &'static str| SessionAdmission {
            admitted_node: None,
            last_detail: Some(d),
            response_seen: true,
            ..Default::default()
        };

        // off/observe never gate (caller also guards, but the fn is explicit).
        assert_eq!(
            register_gate_decision(inter, bind, Off, true, true, "bridge-delta", &none),
            RegisterGate::Ungated
        );
        assert_eq!(
            register_gate_decision(inter, bind, Observe, true, true, "bridge-delta", &none),
            RegisterGate::Ungated
        );

        // same-node (loopback / own bind) + NO proof → ungated (local citizen).
        assert_eq!(
            register_gate_decision(loopback, bind, Enforce, true, true, "webd", &none),
            RegisterGate::Ungated
        );
        assert_eq!(
            register_gate_decision(true, bind, Enforce, true, true, "webd", &none),
            RegisterGate::Ungated
        );

        // inter-node + no proof → refused no-proof, with a synthetic observed.
        assert_eq!(
            register_gate_decision(inter, bind, Enforce, true, true, "bridge-delta", &none),
            RegisterGate::Refuse {
                detail: "no-proof",
                source_node: "delta".into(),
                synth_observed: true
            }
        );

        // inter-node + a bad-sig response → refused with the REAL reason, no
        // synthetic observed (process_admit_response already emitted one).
        assert_eq!(
            register_gate_decision(
                inter,
                bind,
                Enforce,
                true,
                true,
                "bridge-delta",
                &refused("bad-credential-signature")
            ),
            RegisterGate::Refuse {
                detail: "bad-credential-signature",
                source_node: "delta".into(),
                synth_observed: false
            }
        );

        // inter-node + valid proof for the registered node → admit (proven name).
        assert_eq!(
            register_gate_decision(
                inter,
                bind,
                Enforce,
                true,
                true,
                "bridge-delta",
                &proved("delta")
            ),
            RegisterGate::Admit("delta".into())
        );

        // prove-as-delta / register-as-bridge-beta → name-mismatch (the BLOCKER).
        assert_eq!(
            register_gate_decision(
                inter,
                bind,
                Enforce,
                true,
                true,
                "bridge-beta",
                &proved("delta")
            ),
            RegisterGate::Refuse {
                detail: "name-mismatch",
                source_node: "beta".into(),
                synth_observed: false
            }
        );

        // inter-node registering a PLAIN service name (no bridge- prefix) →
        // no-proof (a remote dodge, §4).
        assert_eq!(
            register_gate_decision(inter, bind, Enforce, true, true, "webd", &none),
            RegisterGate::Refuse {
                detail: "no-proof",
                source_node: "webd".into(),
                synth_observed: true
            }
        );

        // fail-closed: Unverified trust root → refuse-all every inter-node.
        assert_eq!(
            register_gate_decision(
                inter,
                bind,
                Enforce,
                true,
                false,
                "bridge-delta",
                &proved("delta")
            ),
            RegisterGate::Refuse {
                detail: "no-verified-trust-root",
                source_node: "delta".into(),
                synth_observed: false
            }
        );
        // A failed mesh bind check refuses every inter-node legacy session.
        assert_eq!(
            register_gate_decision(
                inter,
                bind,
                Enforce,
                false,
                true,
                "bridge-delta",
                &proved("delta")
            ),
            RegisterGate::Refuse {
                detail: "non-mesh-bind",
                source_node: "delta".into(),
                synth_observed: false
            }
        );
    }

    /// SPEC 13 §7.7 (slice 2-c-0b): the reload swap rule keeps last-known-good
    /// ONLY when a fresh `Unverified` would replace a live `Verified` — every
    /// other transition (verified advance, or recovery from Unverified) applies.
    #[test]
    fn reload_keeps_last_good_only_on_downgrade() {
        use super::reload_keeps_last_good;
        use crate::authority::{Accepted, Posture};

        let verified = || {
            Posture::Verified(Accepted {
                epoch: 1,
                recovery_generation: 0,
                via_recovery: false,
                mesh: "bus".into(),
                hash: "h".into(),
                verified_by: vec![],
                verify_keys: vec![],
                members: vec![],
                routing_view: vec![],
                members_full: std::collections::BTreeMap::new(),
            })
        };
        let unverified = || Posture::Unverified {
            reason: "bad push".into(),
        };

        // The one keep-last-good case: a bad push over a live trust root.
        assert!(reload_keeps_last_good(&unverified(), &verified()));
        // A valid (re-)load over a verified root is applied (monotonicity in
        // load_and_verify guards a real rollback).
        assert!(!reload_keeps_last_good(&verified(), &verified()));
        // No good to keep — apply (stays fail-closed).
        assert!(!reload_keeps_last_good(&unverified(), &unverified()));
        // Recovery from a fail-closed boot is applied.
        assert!(!reload_keeps_last_good(&verified(), &unverified()));
    }

    fn reload_posture(
        epoch: u64,
        routing_view: Vec<crate::authority::RoutingMember>,
    ) -> crate::authority::Posture {
        crate::authority::Posture::Verified(crate::authority::Accepted {
            epoch,
            recovery_generation: 0,
            via_recovery: false,
            mesh: "bus".into(),
            hash: format!("hash-{epoch}"),
            verified_by: vec![],
            verify_keys: vec![],
            members: vec![],
            routing_view,
            members_full: std::collections::BTreeMap::new(),
        })
    }

    fn active_route(
        name: &str,
        mesh_ip: std::net::IpAddr,
        noded_port: u16,
    ) -> crate::authority::RoutingMember {
        crate::authority::RoutingMember::ActiveBus {
            name: name.into(),
            mesh_ip,
            noded_port,
            endpoints: None,
        }
    }

    // Revoke the fixture peer without discarding R1's accepted key history.
    fn revoked_delivery_posture(state: &AppState) -> crate::authority::Posture {
        let mut posture = state.authority.load().posture.clone();
        if let crate::authority::Posture::Verified(a) = &mut posture {
            a.epoch += 1;
            a.routing_view.clear();
            for member in a.members_full.values_mut() {
                member["status"] = serde_json::json!("tombstoned");
            }
        }
        posture
    }

    async fn reload_test_state(
        posture: crate::authority::Posture,
        etc_roster: Vec<PeerConfig>,
    ) -> AppState {
        let listener_port = DEFAULT_NODED_PORT;
        let authority_value = crate::routing::RoutingAuthority::new(
            posture,
            "alpha",
            "127.0.0.1",
            listener_port,
            &etc_roster,
        );
        let (mesh_tx, _mesh_rx) = mpsc::unbounded_channel();
        let mesh = Arc::new(MeshPeers::new(
            MeshConfig {
                node_name: "alpha".into(),
                peers: etc_roster.clone(),
                d2_seed: None,
            },
            mesh_tx,
        ));
        mesh.reconcile_endpoints(
            authority_value.routes.desired_endpoints(),
            authority_value.revision(),
        )
        .await;
        let broker = Arc::new(SubscriptionBroker::new());
        let started = Instant::now();
        AppState {
            name_owners: Default::default(),
            unit_names: Default::default(),
            peer_pidfd: None,
            assert_legacy_promotion: false,
            task_identities: Default::default(),
            tls: None,
            tls_peer: None,
            tls_refusals: Default::default(),
            reload_to_drop_ms: Default::default(),
            d2_seed: None,
            peer_context: Default::default(),
            identity_accounts: None,
            remote_identity_mode: AdmissionMode::Off,
            remote_gate: None,
            remote_config: None,
            origin_account: None,
            identity_connection: None,
            manifest_channel: Some(super::next_broker_connection(super::HexBytes([1; 16]))),
            session_admission: SessionAdmission::default(),
            sessions: Default::default(),
            protected_responses: Default::default(),
            broker_epoch: super::HexBytes([1; 16]),
            principal: None,
            native_session_endpoint: None,
            registry: Arc::new(super::history_projection::HistoryRegistry::new(
                HashMap::new(),
                super::commands::allowlist(None).unwrap(),
            )),
            pending_responses: Arc::new(PendingResponseTable::new()),
            tap_subscribers: Arc::new(RwLock::new(Vec::new())),
            observe: ObserveManager::new(),
            mesh,
            node_name: "alpha".into(),
            broker: broker.clone(),
            bind: format!("127.0.0.1:{listener_port}"),
            log_level: "info".into(),
            started_at: datetime::Utc::now().to_rfc3339(),
            started,
            spec_dir: None,
            spec_release: None,
            change_bus: crate::props::ChangeBus::new(broker),
            authority: Arc::new(ArcSwap::from_pointee(authority_value)),
            delivery_fence: Arc::new(std::sync::RwLock::new(())),
            etc_roster: Arc::new(etc_roster),
            mesh_addr: "127.0.0.1".into(),
            listener_port,
            listener_endpoint_diverged: Arc::new(AtomicBool::new(false)),
            admission_mode: AdmissionMode::Off,
            frame_policy: config::node::AdmissionMode::Observe,
            mesh_bound: true,
            challenge_table: Arc::new(crate::admission::ChallengeTable::new()),
            manifest_budgets: Default::default(),
            live_sessions: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    #[tokio::test]
    async fn spec_release_dispatch_preserves_wire_correlation() {
        let ip = "127.0.0.1".parse().unwrap();
        let mut state = reload_test_state(
            reload_posture(1, vec![active_route("alpha", ip, DEFAULT_NODED_PORT)]),
            vec![],
        )
        .await;
        let fixture = crate::spec_release::tests::Fixture::new();
        state.spec_release = Some(Arc::new(fixture.load().unwrap()));
        for (command, args, rc) in [
            ("spec.get", serde_json::json!({"name":"04-wire"}), "0"),
            ("spec.get", serde_json::json!({"chapter":1.9}), "10"),
            ("spec.v2.get", serde_json::json!({"document":"wire"}), "0"),
        ] {
            let mut request = BusMessage::new()
                .with_header("command", command)
                .with_header("id", "request-123");
            request.body = args.to_string();
            let (tx, mut rx) = mpsc::channel(1);
            let mut service = None;
            let mut outcome = super::ObserveOutcome::BrokerHandled;
            super::handle_noded_command(
                &request,
                &tx,
                &state,
                &mut service,
                "anon",
                &state.peer_context,
                &mut outcome,
            )
            .await;
            let wire = rx.recv().await.unwrap();
            let response = bus::wire::parse(&wire).unwrap();
            assert_eq!(response.get("id"), Some("request-123"));
            assert_eq!(response.get("type"), Some("response"));
            assert_eq!(response.get("from"), Some("noded"));
            assert_eq!(response.get("command"), Some(command));
            assert_eq!(response.get("rc"), Some(rc));
            if command == "spec.get" && rc == "0" {
                assert!(wire.ends_with("---\n# Wire\n"));
                // Existing Bus parsing trims trailing prose whitespace. V2
                // protects the original bytes inside a JSON string instead.
                assert_eq!(response.body, "# Wire");
            }
        }
    }

    #[tokio::test]
    async fn reload_publishes_before_accepted_and_applied_events() {
        let ip: std::net::IpAddr = "127.0.0.1".parse().unwrap();
        let state = reload_test_state(
            reload_posture(1, vec![active_route("alpha", ip, DEFAULT_NODED_PORT)]),
            vec![],
        )
        .await;
        let names = Arc::new(StdMutex::new(Vec::new()));
        let subscriber = tracing_subscriber::registry().with(RecordEventNames(names.clone()));
        let _guard = tracing::subscriber::set_default(subscriber);
        tracing::callsite::rebuild_interest_cache();

        apply_inventory_reload(
            &state,
            reload_posture(2, vec![active_route("alpha", ip, DEFAULT_NODED_PORT)]),
        )
        .await;

        assert_eq!(state.authority.load().revision().epoch, 2);
        let names = names.lock().unwrap();
        let accepted = names
            .iter()
            .position(|name| name == "inventory.accepted")
            .expect("inventory.accepted event");
        let applied = names
            .iter()
            .position(|name| name == "routing.reload_applied")
            .expect("routing.reload_applied event");
        assert!(accepted < applied, "events: {names:?}");
    }

    #[tokio::test]
    async fn kept_last_good_performs_zero_transport_reconciliation() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let accepted_server = accepted.clone();
        let (messages_tx, mut messages_rx) = mpsc::unbounded_channel();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            accepted_server.fetch_add(1, Ordering::SeqCst);
            let mut websocket = tokio_tungstenite::accept_async(stream).await.unwrap();
            websocket
                .send(tokio_tungstenite::tungstenite::Message::Ping(
                    Vec::new().into(),
                ))
                .await
                .unwrap();
            assert!(websocket.next().await.is_some(), "registration frame");
            while let Some(Ok(_)) = websocket.next().await {
                let _ = messages_tx.send(());
            }
        });
        let self_ip: std::net::IpAddr = "127.0.0.1".parse().unwrap();
        let beta = PeerConfig {
            transport: None,
            name: "beta".into(),
            mesh_ip: endpoint.ip(),
            noded_port: endpoint.port(),
        };
        let state = reload_test_state(
            reload_posture(
                1,
                vec![
                    active_route("alpha", self_ip, DEFAULT_NODED_PORT),
                    active_route("beta", endpoint.ip(), endpoint.port()),
                ],
            ),
            vec![],
        )
        .await;
        state
            .mesh
            .send(beta.clone(), BusMessage::new())
            .await
            .unwrap();
        messages_rx.recv().await.expect("first message");

        apply_inventory_reload(
            &state,
            crate::authority::Posture::Unverified {
                reason: "bad push".into(),
            },
        )
        .await;

        state.mesh.send(beta, BusMessage::new()).await.unwrap();
        messages_rx.recv().await.expect("second message");
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
        assert_eq!(state.authority.load().revision().epoch, 1);
        server.abort();
    }

    #[test]
    fn listener_divergence_and_convergence_are_stateful_events() {
        let ip: std::net::IpAddr = "127.0.0.1".parse().unwrap();
        let diverged_authority = crate::routing::RoutingAuthority::new(
            reload_posture(1, vec![active_route("alpha", ip, 4300)]),
            "alpha",
            "127.0.0.1",
            DEFAULT_NODED_PORT,
            &[],
        );
        let converged_authority = crate::routing::RoutingAuthority::new(
            reload_posture(2, vec![active_route("alpha", ip, DEFAULT_NODED_PORT)]),
            "alpha",
            "127.0.0.1",
            DEFAULT_NODED_PORT,
            &[],
        );
        let state = AtomicBool::new(false);
        let names = Arc::new(StdMutex::new(Vec::new()));
        let subscriber = tracing_subscriber::registry().with(RecordEventNames(names.clone()));
        let _guard = tracing::subscriber::set_default(subscriber);
        tracing::callsite::rebuild_interest_cache();

        emit_listener_endpoint_state(
            &diverged_authority,
            "alpha",
            DEFAULT_NODED_PORT,
            &state,
            false,
        );
        emit_listener_endpoint_state(
            &diverged_authority,
            "alpha",
            DEFAULT_NODED_PORT,
            &state,
            true,
        );
        emit_listener_endpoint_state(
            &converged_authority,
            "alpha",
            DEFAULT_NODED_PORT,
            &state,
            true,
        );
        emit_listener_endpoint_state(
            &converged_authority,
            "alpha",
            DEFAULT_NODED_PORT,
            &state,
            true,
        );

        let names = names.lock().unwrap();
        assert_eq!(
            names
                .iter()
                .filter(|name| *name == "listener.endpoint_diverged")
                .count(),
            2
        );
        assert_eq!(
            names
                .iter()
                .filter(|name| *name == "listener.endpoint_converged")
                .count(),
            1
        );
    }

    /// SPEC 13 §5.5 (2-c-2c) — the reload membership-recheck matrix. A live
    /// session closes iff its proven member is no longer admissible at the NEW
    /// epoch (tombstoned / bus:false / removed / d2 credential lapsed); a
    /// still-valid member — including a key-rotation overlap and a plain epoch
    /// bump with the credential still in-window — grandfathers (returns None).
    #[test]
    fn reload_revoke_detail_recheck_matrix() {
        use super::reload_revoke_detail;
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD;
        let pk = b64.encode([3u8; 32]);
        let d2 = |from: u64, until: serde_json::Value| serde_json::json!({ "kind": "d2", "pubkey": pk, "from_epoch": from, "until_epoch": until });
        let member = |status: &str, bus: bool, creds: serde_json::Value| serde_json::json!({ "name": "delta", "status": status, "bus": bus, "credentials": creds });
        let open = || serde_json::json!([d2(1, serde_json::Value::Null)]);

        // Removed entirely (absent from the new inventory) → tombstoned.
        assert_eq!(reload_revoke_detail(None, 5), Some("source-tombstoned"));
        // Status revoked (tombstone) → source-tombstoned.
        assert_eq!(
            reload_revoke_detail(Some(&member("revoked", true, open())), 5),
            Some("source-tombstoned")
        );
        // bus:false → source-bus-false.
        assert_eq!(
            reload_revoke_detail(Some(&member("active", false, open())), 5),
            Some("source-bus-false")
        );
        // Credential window lapsed ([1,4), new epoch 5) → no-current-d2-credential.
        assert_eq!(
            reload_revoke_detail(
                Some(&member(
                    "active",
                    true,
                    serde_json::json!([d2(1, serde_json::json!(4))])
                )),
                5
            ),
            Some("no-current-d2-credential")
        );
        // Still valid (open-ended cred) → grandfather (None).
        assert_eq!(
            reload_revoke_detail(Some(&member("active", true, open())), 5),
            None
        );
        // Epoch bump, credential STILL valid ([1,9), epoch 5) → grandfather.
        assert_eq!(
            reload_revoke_detail(
                Some(&member(
                    "active",
                    true,
                    serde_json::json!([d2(1, serde_json::json!(9))])
                )),
                5
            ),
            None
        );
        // Key-rotation overlap: outgoing [1,6) + incoming [5,∞), epoch 5 — both
        // cover it → untouched (the §5.5/§6.1 grandfather, NOT a close).
        assert_eq!(
            reload_revoke_detail(
                Some(&member(
                    "active",
                    true,
                    serde_json::json!([
                        d2(1, serde_json::json!(6)),
                        d2(5, serde_json::Value::Null)
                    ])
                )),
                5
            ),
            None
        );
    }

    /// run_on refuses a config whose `listen` names some other address than
    /// the listener it was handed, before readiness or any serving.
    #[tokio::test]
    async fn run_on_refuses_a_listen_that_is_not_the_listener() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bound = listener.local_addr().unwrap();
        let other = if bound.port() == 1 { 2 } else { 1 };
        let config = |listen: String| super::RunConfig {
            network: None,
            session_probe: None,
            unix_socket: None,
            pending_grants_per_parent: 32,
            listen,
            node: "test-node".into(),
            mesh_addr: "127.0.0.1".into(),
            mesh_config_path: None,
            spec_dir: None,
            admission_mode: config::node::AdmissionMode::Off,
            frame_policy: config::node::AdmissionMode::Observe,
        };
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let error = super::run_on(config(format!("127.0.0.1:{other}")), listener, ready_tx)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("does not name the listener's address"),
            "{error}"
        );
        assert!(ready_rx.await.is_err(), "readiness must not be signalled");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (ready_tx, _ready_rx) = tokio::sync::oneshot::channel();
        let error = super::run_on(config("not-an-address".into()), listener, ready_tx)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("is not a socket address"), "{error}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn flood_to_self_subscribed_peer_is_bounded() {
        let warns = Arc::new(AtomicU64::new(0));
        let _guard = tracing_subscriber::registry()
            .with(CountWarns(warns.clone()))
            .set_default();
        tracing::callsite::rebuild_interest_cache();

        let Some((listener, listen)) = pick_listener() else {
            return;
        };
        let url = format!("ws://{listen}/ws");

        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let listen_for_run = listen.clone();
        tokio::spawn(async move {
            let _ = super::run_on(
                super::RunConfig {
                    network: None,
                    session_probe: None,
                    unix_socket: None,
                    pending_grants_per_parent: 32,
                    listen: listen_for_run,
                    node: "test-node".into(),
                    mesh_addr: "127.0.0.1".into(),
                    mesh_config_path: None,
                    spec_dir: None,
                    admission_mode: config::node::AdmissionMode::Off,
                    frame_policy: config::node::AdmissionMode::Observe,
                },
                listener,
                ready_tx,
            )
            .await;
        });
        ready_rx.await.expect("broker failed to bind");

        // Mimic the pre-fix logger: one connection that is BOTH a registered
        // service and a noded.tap subscriber. Crucially we never drain its
        // incoming queue, so its outbound mpsc(256) saturates almost
        // immediately under flood.
        let victim = bus::native_client::NodedClient::connect("victim", &url)
            .await
            .expect("victim connect");
        victim
            .call("noded", "noded.tap", serde_json::Value::Null)
            .await
            .expect("noded.tap subscribe");

        let flooder = bus::native_client::NodedClient::connect_anonymous(&url)
            .await
            .expect("flooder connect");

        // Fire-and-forget flood; we don't care about responses.
        for _ in 0..10_000 {
            let _ = flooder
                .send("victim", "noop", serde_json::Value::Null)
                .await;
        }

        // Allow the broker to drain queued work and the WARN_COALESCE_MS
        // window (1s) to flush its trailing summary line.
        tokio::time::sleep(Duration::from_millis(2500)).await;

        // Pre-fix this hit thousands. Post-fix the broker emits at most a
        // handful: one route_local-drop summary per second (≤3) and zero
        // tap-drop summaries (deduped against the routed peer). Also tolerate
        // a few unrelated info/debug-adjacent warns from startup.
        let n = warns.load(Ordering::Relaxed);
        assert!(
            n < 50,
            "expected coalesced WARNs, got {n} — drop dedup or rate-limit regressed"
        );

        // Broker still routes for fresh callers — proves the props/control
        // plane wasn't starved by the flood.
        let probe = bus::native_client::NodedClient::connect_anonymous(&url)
            .await
            .expect("probe connect");
        let pong = tokio::time::timeout(
            Duration::from_secs(2),
            probe.call("noded", "noded.ping", serde_json::Value::Null),
        )
        .await
        .expect("noded.ping timed out — broker starved")
        .expect("noded.ping failed");
        assert!(pong.get("pong").is_some(), "missing pong: {pong:?}");
    }

    /// SPEC 13 §9a (2-c-1b) — broker-speaks-first old-client interop (design §8
    /// MAJOR). An `observe` broker sends a `noded.admit.challenge` as its first
    /// frame; a client that does not know the command MUST ignore it and still
    /// function (the challenge is fire-and-forget; the read loop never awaits a
    /// response). On a host with a verified inventory the challenge is actually
    /// sent (exercising the path); otherwise the broker is Unverified and this
    /// is a baseline — either way the session must work.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn observe_mode_does_not_break_an_old_client() {
        let Some((listener, listen)) = pick_listener() else {
            return;
        };
        let url = format!("ws://{listen}/ws");

        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let listen_for_run = listen.clone();
        tokio::spawn(async move {
            let _ = super::run_on(
                super::RunConfig {
                    network: None,
                    session_probe: None,
                    unix_socket: None,
                    pending_grants_per_parent: 32,
                    listen: listen_for_run,
                    node: "test-node".into(),
                    mesh_addr: "127.0.0.1".into(),
                    mesh_config_path: None,
                    spec_dir: None,
                    admission_mode: config::node::AdmissionMode::Observe,
                    frame_policy: config::node::AdmissionMode::Observe,
                },
                listener,
                ready_tx,
            )
            .await;
        });
        ready_rx.await.expect("broker failed to bind");

        // An "old" client: connects + registers, never handles the challenge.
        let client = bus::native_client::NodedClient::connect("oldclient", &url)
            .await
            .expect("old client connect");
        let pong = tokio::time::timeout(
            Duration::from_secs(2),
            client.call("noded", "noded.ping", serde_json::Value::Null),
        )
        .await
        .expect("noded.ping timed out — broker-speaks-first broke the session")
        .expect("noded.ping failed");
        assert!(pong.get("pong").is_some(), "missing pong: {pong:?}");
    }

    // ─────────────────────────────────────────────────────────────
    // SPEC 12 / C10b — `noded.props.subscribe_grant` command tests
    //
    // These exercise the command's parsing, auth gate, and broker call
    // via a raw WebSocket round-trip. `bus::native_client::call()`
    // can't be used directly because the command requires custom Bus
    // headers (`topic`, `target_peer`, `namespace`) and inspecting
    // the response body's `subscription_id`/`namespace` payload.
    // ─────────────────────────────────────────────────────────────

    use bus::wire::{self as bus_mod, BusMessage};
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message as WsMessage;

    trait TestIo: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
    impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> TestIo for T {}

    /// Open a raw WebSocket to the broker, return the sink/stream pair.
    async fn raw_connect(
        url: &str,
    ) -> (
        futures_util::stream::SplitSink<
            tokio_tungstenite::WebSocketStream<Box<dyn TestIo>>,
            WsMessage,
        >,
        futures_util::stream::SplitStream<tokio_tungstenite::WebSocketStream<Box<dyn TestIo>>>,
    ) {
        let (socket, handshake): (Box<dyn TestIo>, &str) =
            if let Some(path) = url.strip_prefix("unix://") {
                (
                    Box::new(tokio::net::UnixStream::connect(path).await.unwrap()),
                    "ws://localhost/ws",
                )
            } else {
                let address = url
                    .strip_prefix("ws://")
                    .unwrap()
                    .split('/')
                    .next()
                    .unwrap();
                (
                    Box::new(tokio::net::TcpStream::connect(address).await.unwrap()),
                    url,
                )
            };
        let (ws, _resp) = tokio_tungstenite::client_async(handshake, socket)
            .await
            .expect("raw ws connect");
        ws.split()
    }

    /// Send a raw Bus message and wait for a response with the matching
    /// id. Anything else (orphan or unrelated traffic) is skipped.
    async fn raw_call(
        sink: &mut futures_util::stream::SplitSink<
            tokio_tungstenite::WebSocketStream<Box<dyn TestIo>>,
            WsMessage,
        >,
        stream: &mut futures_util::stream::SplitStream<
            tokio_tungstenite::WebSocketStream<Box<dyn TestIo>>,
        >,
        req: BusMessage,
        id: &str,
    ) -> BusMessage {
        sink.send(WsMessage::Text(req.to_wire().into()))
            .await
            .expect("ws send");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let frame = tokio::time::timeout(remaining, stream.next())
                .await
                .expect("raw_call response timeout")
                .expect("stream closed")
                .expect("ws frame");
            if let WsMessage::Text(text) = frame {
                let parsed = match bus_mod::parse(&text) {
                    Ok(m) => m,
                    Err(_) => continue,
                };
                if parsed.message_type() == Some("response")
                    && parsed.get("id").map(|i| i == id).unwrap_or(false)
                {
                    return parsed;
                }
            }
        }
    }

    /// Register a service name on a raw connection by issuing
    /// `noded.register` and awaiting rc=0.
    async fn raw_register(
        sink: &mut futures_util::stream::SplitSink<
            tokio_tungstenite::WebSocketStream<Box<dyn TestIo>>,
            WsMessage,
        >,
        stream: &mut futures_util::stream::SplitStream<
            tokio_tungstenite::WebSocketStream<Box<dyn TestIo>>,
        >,
        name: &str,
    ) {
        let id = format!("reg-{name}");
        let req = BusMessage::new()
            .with_header("command", "noded.register")
            .with_header("from", name)
            .with_header("to", "noded")
            .with_header("type", "request")
            .with_header("id", &id);
        let resp = raw_call(sink, stream, req, &id).await;
        assert_eq!(
            resp.get("rc"),
            Some("0"),
            "register {name} failed: {:?}",
            resp.get("error")
        );
    }

    #[tokio::test]
    async fn panicked_connection_program() {
        check_panicked_connection("example", "local").await;
    }

    #[tokio::test]
    async fn panicked_connection_bridge() {
        check_panicked_connection("bridge-beta", "mesh").await;
    }

    async fn check_panicked_connection(name: &str, path: &str) {
        use axum::extract::{Path, WebSocketUpgrade};

        let state = mesh_delivery_test_state().await;
        let shared = state.clone();
        let app = axum::Router::new().route(
            "/{path}",
            axum::routing::get(move |Path(path): Path<String>, upgrade: WebSocketUpgrade| {
                let state = shared.clone();
                async move {
                    let transport = if path == "mesh" {
                        state.peer_context.transport.clone().unwrap()
                    } else {
                        super::TransportIdentity::LocalUnix {
                            uid: 1000,
                            gid: 1000,
                            peer_pid: 1,
                        }
                    };
                    upgrade.on_upgrade(move |socket| super::handle_socket(socket, state, transport))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("ws://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let (mut other, mut replies) = raw_connect(&format!("{base}/local")).await;
        raw_register(&mut other, &mut replies, "observer").await;
        let url = format!("{base}/{path}");
        let (mut sink, mut stream) = raw_connect(&url).await;
        raw_register(&mut sink, &mut stream, name).await;
        let request = |command: &str, id: &str| {
            BusMessage::new()
                .with_header("type", "request")
                .with_header("to", "noded")
                .with_header("command", command)
                .with_header("id", id)
        };
        let topic = "example.changed";
        let subscribe = request("topic.subscribe", "sub").with_header("name", topic);
        let reply = raw_call(&mut sink, &mut stream, subscribe, "sub").await;
        assert_eq!(reply.rc(), Some(0), "{reply:?}");
        assert_eq!(state.broker.subscriber_count(topic).await, 1);
        assert_eq!(
            state.live_sessions.read().await.len(),
            usize::from(path == "mesh")
        );

        let fail = request("noded.list", "test-panic-while-listing");
        sink.send(WsMessage::Text(fail.to_wire().into()))
            .await
            .unwrap();
        let end = tokio::time::timeout(Duration::from_secs(3), stream.next())
            .await
            .expect("panicked handler left the socket open");
        assert!(
            matches!(end, None | Some(Err(_) | Ok(WsMessage::Close(_)))),
            "{end:?}"
        );

        let list = request("noded.list", "list");
        let reply = raw_call(&mut other, &mut replies, list, "list").await;
        assert_eq!(reply.rc(), Some(0));
        let services: Vec<bus::ServiceInfo> = serde_json::from_str(&reply.body).unwrap();
        assert!(services.iter().any(|s| s.name == "observer"));
        assert!(!services.iter().any(|s| s.name == name));
        assert_eq!(state.broker.subscriber_count(topic).await, 0);
        assert!(state.live_sessions.read().await.is_empty());
        let (mut replacement, mut responses) = raw_connect(&url).await;
        raw_register(&mut replacement, &mut responses, name).await;
        server.abort();
    }

    /// Spawn the broker on a free loopback port and return the ws URL.
    async fn spawn_broker() -> Option<String> {
        spawn_task_broker(Default::default()).await
    }

    pub(crate) async fn spawn_task_broker(
        tasks: super::task_identity::TaskIdentities,
    ) -> Option<String> {
        let (listener, listen) = pick_listener()?;
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let listen_for_run = listen.clone();
        tokio::spawn(async move {
            let _ = super::serve(
                super::RunConfig {
                    network: None,
                    session_probe: None,
                    unix_socket: None,
                    pending_grants_per_parent: 32,
                    listen: listen_for_run,
                    node: "test-node".into(),
                    mesh_addr: "127.0.0.1".into(),
                    mesh_config_path: None,
                    spec_dir: None,
                    admission_mode: config::node::AdmissionMode::Off,
                    frame_policy: config::node::AdmissionMode::Observe,
                },
                Some(listener),
                ready_tx,
                tasks,
            )
            .await;
        });
        ready_rx.await.expect("broker bind");
        Some(format!("ws://{listen}/ws"))
    }

    #[tokio::test]
    async fn standing_allow_survives_bus_down_and_returns_after_inventory_readd() {
        let directory =
            std::env::temp_dir().join(format!("noded-standing-{:032x}", rand::random::<u128>()));
        let grant = serde_json::from_value(serde_json::json!({
            "node":"beta","account":"alice","service":"probe","commands":["probe.poke"],"note":"example flow",
            "transport":"ws-d2",
        })).unwrap();
        let standing = [grant];
        let open = || super::allows::Store::open(&directory, &standing, |_| None).unwrap();
        let store = open();
        let entry = store.list().pop().unwrap();
        let mut posture = reload_posture(
            1,
            vec![active_route("beta", "192.0.2.2".parse().unwrap(), 4200)],
        );
        let crate::authority::Posture::Verified(accepted) = &mut posture else {
            unreachable!()
        };
        let member = serde_json::json!({"name":"beta","status":"active","bus":true});
        accepted.members_full.insert("beta".into(), member.clone());
        let mut state = reload_test_state(posture.clone(), vec![]).await;
        let reconcile = |store: &super::allows::Store, posture| {
            let mut authority = state.authority.load().as_ref().clone();
            authority.posture = posture;
            store
                .maintain(None, |node| {
                    super::inventory_member_deleted(&authority, node)
                })
                .unwrap()
        };
        let mut offline = posture.clone();
        if let crate::authority::Posture::Verified(accepted) = &mut offline {
            accepted.members_full.get_mut("beta").unwrap()["bus"] = false.into();
        }
        assert!(reconcile(&store, offline).is_empty());
        assert_eq!(store.list()[0]["id"], entry["id"]);
        assert!(reconcile(&store, posture.clone()).is_empty());
        assert_eq!(store.list()[0]["id"], entry["id"]);

        let mut deleted = posture.clone();
        if let crate::authority::Posture::Verified(accepted) = &mut deleted {
            accepted.members_full.remove("beta");
        }
        assert_eq!(reconcile(&store, deleted)[0].0, "member_removed");
        assert!(store.list().is_empty());
        drop(store);
        let store = open();
        assert!(store.list().is_empty());

        let (audit, mut changes) = mpsc::channel(4);
        let topic = super::remote_gate::ALLOW_CHANGED;
        state.broker.subscribe_topic(topic, "operator", audit).await;
        state.remote_gate = Some(Arc::new(super::remote_gate::Gate::new(
            store,
            Default::default(),
        )));
        let maintenance = tokio::spawn(super::remote_allow_maintenance(state.clone()));
        let change = tokio::time::timeout(Duration::from_secs(5), changes.recv())
            .await
            .expect("standing allow restoration must publish an audit event")
            .unwrap();
        maintenance.abort();
        assert!(maintenance.await.unwrap_err().is_cancelled());
        let event = bus::parse(&change).unwrap();
        assert_eq!(event.command_name(), Some(topic));
        let body: serde_json::Value = serde_json::from_str(&event.body).unwrap();
        assert_eq!(body["operation"], "restored");
        assert_eq!(body["allow"]["id"], entry["id"]);
        assert_eq!(open().list()[0]["id"], entry["id"]);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn non_operator_observer_and_tap_receive_no_operator_fields() {
        let state = reload_test_state(reload_posture(1, vec![]), vec![]).await;
        state
            .observe
            .set_projector(super::history_projection::Projector {
                registry: state.registry.clone(),
                authority: state.authority.clone(),
                node: state.node_name.clone(),
            });
        let (history, mut audit) = mpsc::channel(8);
        state.observe.start_history(&history, None, "{}").unwrap();
        audit.try_recv().unwrap();
        let (observer, mut rows) = mpsc::channel(8);
        state
            .observe
            .start(&observer, None, r#"{"body":"redacted"}"#)
            .unwrap();
        rows.try_recv().unwrap();
        let (tap, mut frames) = mpsc::channel(8);
        assert!(super::add_tap(
            &mut *state.tap_subscribers.write().await,
            &tap
        ));
        let fields = serde_json::json!({"caller":{"account":"operator-only"}});
        for (kind, outcome) in [
            ("request", super::ObserveOutcome::Delivered),
            ("response", super::ObserveOutcome::Delivered),
            ("event", super::ObserveOutcome::Delivered),
            ("request", super::ObserveOutcome::Rejected),
        ] {
            let message = BusMessage::new()
                .with_header("type", kind)
                .with_header("command", "probe.audit")
                .with_header("id", "audit");
            super::observe_routed_frame(
                &state,
                &message.to_wire(),
                None,
                Default::default(),
                Some(
                    super::Observation::canonical(
                        super::ObserveDirection::MeshIn,
                        outcome,
                        &message,
                        None,
                    )
                    .with_operator_fields(Some(&fields)),
                ),
            )
            .await;
            state.observe.drain_once();
            let operator_row = bus::parse(&audit.try_recv().unwrap()).unwrap();
            let operator_body: serde_json::Value =
                serde_json::from_str(&operator_row.body).unwrap();
            assert_eq!(operator_body["operator_fields"], fields);
            let row = rows.try_recv().unwrap();
            assert!(!row.contains("operator_fields") && !row.contains("operator-only"));
            let frame = frames.try_recv().unwrap();
            assert!(!frame.contains("operator_fields") && !frame.contains("operator-only"));
        }
    }

    #[tokio::test]
    async fn tap_and_observe_accept_anonymous_mesh_connections() {
        let state = reload_test_state(reload_posture(1, vec![]), vec![]).await;
        for command in ["noded.tap", "noded.observe.start"] {
            let request = BusMessage::new()
                .with_header("command", command)
                .with_header("id", "remote-request")
                .with_body(r#"{"body":"none"}"#);
            let (tx, mut rx) = mpsc::channel(4);
            let mut service = None;
            let mut outcome = super::ObserveOutcome::BrokerHandled;
            super::handle_noded_command(
                &request,
                &tx,
                &state,
                &mut service,
                "remote-probe",
                &state.peer_context,
                &mut outcome,
            )
            .await;
            let response = bus::wire::parse(&rx.recv().await.unwrap()).unwrap();
            assert_eq!(response.get("rc"), Some("0"), "{command}");
            assert_eq!(outcome, super::ObserveOutcome::BrokerHandled);
            if command == "noded.tap" {
                assert!(
                    state
                        .tap_subscribers
                        .read()
                        .await
                        .iter()
                        .any(|subscriber| subscriber.same_channel(&tx))
                );
            } else {
                assert!(state.observe.is_active());
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn observe_wire_accepts_anonymous_and_arbitrary_registered_callers() {
        let Some(url) = spawn_broker().await else {
            return;
        };

        let anonymous = bus::native_client::NodedClient::connect_anonymous(&url)
            .await
            .expect("anonymous connect");
        let started = anonymous
            .call(
                "noded",
                "noded.observe.start",
                serde_json::json!({"body":"none"}),
            )
            .await
            .expect("every caller may observe");
        assert!(started["subscription_id"].is_string());

        let studio = bus::native_client::NodedClient::connect("studio-bevy-7", &url)
            .await
            .expect("studio register");
        let started = studio
            .call(
                "noded",
                "noded.observe.start",
                serde_json::json!({"body":"none"}),
            )
            .await
            .expect("every caller may observe");
        assert!(started["subscription_id"].is_string());

        let logger = bus::native_client::NodedClient::connect("tower-bevy-7", &url)
            .await
            .expect("tower register");
        let started = logger
            .call(
                "noded",
                "noded.observe.start",
                serde_json::json!({
                    "filter":{"commands":["noded.list"],"directions":["local"]},
                    "body":"none",
                    "capacity":64
                }),
            )
            .await
            .expect("observe start");
        let subscription_id = started["subscription_id"]
            .as_str()
            .expect("subscription id")
            .to_string();
        let mut incoming = logger.incoming_async().await.expect("observer incoming");

        let sender = bus::native_client::NodedClient::connect("sender", &url)
            .await
            .expect("sender register");
        let ping = sender
            .call("noded", "noded.ping", serde_json::Value::Null)
            .await
            .expect("noded ping");
        assert_eq!(ping["extensions"]["observe"], "1.0");
        sender
            .call("noded", "noded.list", serde_json::Value::Null)
            .await
            .expect("generate observed command");
        let event = tokio::time::timeout(Duration::from_secs(2), incoming.recv())
            .await
            .expect("observe event timeout")
            .expect("observe event");
        assert_eq!(event.command, "noded.observe.event");
        assert_eq!(
            event.header("subscription_id"),
            Some(subscription_id.as_str())
        );
        let body: serde_json::Value = serde_json::from_str(&event.body).unwrap();
        assert_eq!(body["command"], "noded.list");
        assert_eq!(body["outcome"], "broker_handled");

        let stopped = logger
            .call(
                "noded",
                "noded.observe.stop",
                serde_json::json!({"subscription_id":subscription_id}),
            )
            .await
            .expect("observe stop");
        assert_eq!(stopped["stopped"], true);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unknown_noded_verb_returns_rc_and_keeps_registered_connection() {
        let Some(url) = spawn_broker().await else {
            panic!("broker did not start");
        };
        let (mut sink, mut stream) = raw_connect(&url).await;
        raw_register(&mut sink, &mut stream, "example").await;
        for (id, command, rc) in [
            ("unknown-1", "noded.no_such_command", "10"),
            ("ping-1", "noded.ping", "0"),
            ("unknown-2", "noded.future_verb", "10"),
            ("ping-2", "noded.ping", "0"),
        ] {
            let request = BusMessage::new()
                .with_header("command", command)
                .with_header("from", "example")
                .with_header("to", "noded")
                .with_header("type", "request")
                .with_header("id", id);
            assert_eq!(
                raw_call(&mut sink, &mut stream, request, id)
                    .await
                    .get("rc"),
                Some(rc)
            );
        }
    }

    #[tokio::test]
    async fn non_operator_citizen_cannot_read_off_policy() {
        use bus::native_session::{PeerContext, TransportIdentity};
        let state = reload_test_state(reload_posture(1, vec![]), vec![]).await;
        let connection = PeerContext {
            transport: Some(TransportIdentity::LegacyTcp {
                source_ip: std::net::Ipv4Addr::LOCALHOST.into(),
            }),
            ..Default::default()
        };
        let (tx, mut rx) = mpsc::channel(8);
        let mut service = None;
        for (command, rc) in [
            ("noded.register", "0"),
            ("noded.allow.grant", "10"),
            ("noded.allow.revoke", "10"),
            ("noded.allow.list", "10"),
        ] {
            let request = BusMessage::new()
                .with_header("command", command)
                .with_header("from", "citizen");
            super::handle_noded_command(
                &request,
                &tx,
                &state,
                &mut service,
                "anon-citizen",
                &connection,
                &mut super::ObserveOutcome::BrokerHandled,
            )
            .await;
            let reply = bus::parse(&rx.recv().await.unwrap()).unwrap();
            assert_eq!(reply.get("rc"), Some(rc), "{command}");
            if rc == "10" {
                let body: serde_json::Value = serde_json::from_str(&reply.body).unwrap();
                assert_eq!(body["error"], "local_only", "{command}");
            }
        }
    }

    #[tokio::test]
    async fn a_local_program_can_ask_who_serves_a_command() {
        use bus::native_session::{PeerContext, TransportIdentity};
        let state = reload_test_state(reload_posture(1, vec![]), vec![]).await;
        // The broker has to tell a program of another user too: only the socket counts.
        let local = PeerContext {
            transport: Some(TransportIdentity::LocalUnix {
                uid: u32::MAX - 1,
                gid: 0,
                peer_pid: 1,
            }),
            ..Default::default()
        };
        let tcp = PeerContext {
            transport: Some(TransportIdentity::LegacyTcp {
                source_ip: std::net::Ipv4Addr::LOCALHOST.into(),
            }),
            ..Default::default()
        };
        let (tx, mut rx) = mpsc::channel(8);
        let mut names = [None, None];
        let mut ask = async |who: usize, connection: &PeerContext, command: &str, body: &str| {
            let request = BusMessage::new()
                .with_header("command", command)
                .with_header("from", ["zeta", "alpha"][who])
                .with_body(body);
            super::handle_noded_command(
                &request,
                &tx,
                &state,
                &mut names[who],
                "anon-example",
                connection,
                &mut super::ObserveOutcome::BrokerHandled,
            )
            .await;
            let reply = bus::parse(&rx.recv().await.unwrap()).unwrap();
            let body = serde_json::from_str::<serde_json::Value>(&reply.body);
            (
                reply.get("rc").unwrap().to_owned(),
                body.unwrap_or_default(),
            )
        };
        for who in [0, 1] {
            assert_eq!(ask(who, &local, "noded.register", "").await.0, "0");
        }
        let set = "noded.commands.set";
        ask(0, &local, set, r#"["zeta.read","shared.read"]"#).await;
        ask(1, &local, set, r#"["shared.read"]"#).await;

        let owner = "noded.commands.owner";
        for (command, services) in [
            ("zeta.read", vec!["zeta"]),
            ("shared.read", vec!["alpha", "zeta"]),
            ("zeta", vec![]),
        ] {
            let body = serde_json::json!({"command": command}).to_string();
            let (rc, reply) = ask(0, &local, owner, &body).await;
            assert_eq!(rc, "0");
            assert_eq!(
                reply,
                serde_json::json!({"command": command, "services": services})
            );
        }
        for body in ["", "[]", r#"{"command":1}"#] {
            let (rc, reply) = ask(0, &local, owner, body).await;
            assert_eq!(
                (rc.as_str(), &reply["error_code"]),
                ("10", &"ARGUMENT".into())
            );
        }
        let (rc, reply) = ask(0, &tcp, owner, r#"{"command":"zeta.read"}"#).await;
        assert_eq!(
            (rc.as_str(), &reply["error_code"]),
            ("10", &"LOCAL_ONLY".into())
        );
        assert!(reply["services"].is_null());

        // A service that goes takes its commands with it.
        assert_eq!(ask(0, &local, "noded.deregister", "").await.0, "0");
        let (_, reply) = ask(1, &local, owner, r#"{"command":"shared.read"}"#).await;
        assert_eq!(reply["services"], serde_json::json!(["alpha"]));
    }

    #[tokio::test]
    async fn manifests_follow_honoured_registration_lifetime() {
        let state = reload_test_state(reload_posture(1, vec![]), vec![]).await;
        for (identity, honoured) in [("maild", true), ("example", false)] {
            let (tx, mut rx) = mpsc::channel(32);
            let mut service = None;
            for (command, body, expected_rc) in [
                ("noded.register", "", "0"),
                ("noded.commands.set", r#"["example.read"]"#, "0"),
                ("noded.commands.set", r#"["example.write"]"#, "0"),
                ("noded.commands.set", r#"["bad@name"]"#, "24"),
                ("noded.commands.set", r#"["example.read"]"#, "0"),
                ("noded.deregister", "", "0"),
                ("noded.register", "", "0"),
                ("noded.commands.set", r#"["example.read"]"#, "0"),
            ] {
                let request = BusMessage::new()
                    .with_header("command", command)
                    .with_header("from", identity)
                    .with_body(body);
                super::handle_noded_command(
                    &request,
                    &tx,
                    &state,
                    &mut service,
                    "anon-example",
                    &state.peer_context,
                    &mut super::ObserveOutcome::BrokerHandled,
                )
                .await;
                let response = bus::parse(&rx.recv().await.unwrap()).unwrap();
                assert_eq!(response.get("rc"), Some(expected_rc));
                if command == "noded.register" {
                    let registry = state.registry.read().await;
                    let manifest = &registry.get(identity).unwrap().commands;
                    assert!(manifest.names.is_empty());
                    assert!(manifest.permissions.is_empty());
                }
                let read = honoured
                    && command == "noded.commands.set"
                    && expected_rc == "0"
                    && body.contains("example.read");
                let write = honoured
                    && command == "noded.commands.set"
                    && expected_rc == "0"
                    && body.contains("example.write");
                assert_eq!(state.vouched_command("example.read").await, read);
                assert_eq!(state.vouched_command("example.write").await, write);
            }
            drop(rx);
            assert!(!state.vouched_command("example.read").await);
            state.registry.write().await.remove(identity);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn observe_covers_rejected_broker_response_and_route_outcomes_truthfully() {
        let token = super::task_identity::Token::new();
        let Some(url) = spawn_task_broker(super::task_identity::TaskIdentities {
            logger: Some(token.clone()),
            monitor: None,
        })
        .await
        else {
            return;
        };

        let _bob = bus::native_client::NodedClient::connect("bob", &url)
            .await
            .expect("bob register");
        let (mut alice_sink, mut alice_stream) = raw_connect(&url).await;
        raw_register(&mut alice_sink, &mut alice_stream, "alice").await;

        let logger = token
            .connect("log-observe-123", &url)
            .await
            .expect("logger register");
        logger
            .call(
                "noded",
                "noded.observe.start",
                serde_json::json!({"body":"none","capacity":64}),
            )
            .await
            .expect("observe start");
        let mut incoming = logger.incoming_async().await.expect("observer incoming");

        // Collision: the request's claimed `from:bob` must never become its
        // observed identity; this socket is canonically `alice`.
        let collision = BusMessage::new()
            .with_header("command", "noded.register")
            .with_header("from", "bob")
            .with_header("to", "noded")
            .with_header("type", "request")
            .with_header("id", "collision-1");
        assert_eq!(
            raw_call(&mut alice_sink, &mut alice_stream, collision, "collision-1")
                .await
                .get("rc"),
            Some("10")
        );

        let unknown_command = BusMessage::new()
            .with_header("command", "noded.no_such_command")
            .with_header("from", "alice")
            .with_header("to", "noded")
            .with_header("type", "request")
            .with_header("id", "unknown-command-1");
        assert_eq!(
            raw_call(
                &mut alice_sink,
                &mut alice_stream,
                unknown_command,
                "unknown-command-1"
            )
            .await
            .get("rc"),
            Some("10")
        );

        // Both response-only branches are broker outcomes, even though
        // neither has a live caller correlation.
        for response in [
            BusMessage::new()
                .with_header("command", "citizen.orphan")
                .with_header("from", "alice")
                .with_header("type", "response")
                .with_header("id", "orphan-1"),
            BusMessage::new()
                .with_header("command", "noded.admit.response")
                .with_header("from", "alice")
                .with_header("type", "response")
                .with_header("id", "admit-orphan-1"),
        ] {
            alice_sink
                .send(WsMessage::Text(response.to_wire().into()))
                .await
                .expect("send orphan response");
        }

        let missing_route = BusMessage::new()
            .with_header("command", "ghost.read")
            .with_header("from", "alice")
            .with_header("to", "ghost")
            .with_header("type", "request")
            .with_header("id", "missing-route-1");
        let missing = raw_call(
            &mut alice_sink,
            &mut alice_stream,
            missing_route,
            "missing-route-1",
        )
        .await;
        assert_eq!(missing.get("rc"), Some("10"));
        assert_eq!(missing.get("error_code"), Some("SERVICE_NOT_FOUND"));
        assert_eq!(missing.get("error"), Some("Service 'ghost' not found"));
        assert!(missing.body.is_empty());
        let structured_route = BusMessage::new()
            .with_header("command", "ghost.read")
            .with_header("from", "alice")
            .with_header("to", "ghost")
            .with_header("type", "request")
            .with_header("error_format", "json")
            .with_header("id", "structured-route-1");
        let structured = raw_call(
            &mut alice_sink,
            &mut alice_stream,
            structured_route,
            "structured-route-1",
        )
        .await;
        assert_eq!(structured.get("rc"), Some("10"));
        let body: serde_json::Value = serde_json::from_str(&structured.body).unwrap();
        assert_eq!(body["error_code"], "SERVICE_NOT_FOUND");
        assert_eq!(body["service"], "ghost");
        let missing_event = BusMessage::new()
            .with_header("command", "ghost.changed")
            .with_header("to", "ghost")
            .with_header("type", "event");
        alice_sink
            .send(WsMessage::Text(missing_event.to_wire().into()))
            .await
            .unwrap();

        let mut collision_canonical = false;
        let mut failed_command_rejected = false;
        let mut orphan_rejected = false;
        let mut admit_rejected = false;
        let mut route_request_rejected = false;
        let mut route_response_delivered = false;
        let mut event_route_rejected = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let Ok(Some(event)) = tokio::time::timeout(remaining, incoming.recv()).await else {
                break;
            };
            if event.command != "noded.observe.event" {
                continue;
            }
            let body: serde_json::Value = serde_json::from_str(&event.body).unwrap();
            let command_name = body["command"].as_str();
            let correlation = body["correlation_id"].as_str();
            collision_canonical |= command_name == Some("noded.register")
                && correlation == Some("collision-1")
                && body["outcome"] == "rejected"
                // Bob registered first; Alice owns the second boot handle.
                && body["from"] == "svc-2"
                && body["class"] == "unlisted-identity";
            failed_command_rejected |= correlation == Some("unknown-command-1")
                && command_name == Some("unknown")
                && body["reason"] == "unknown-verb"
                && body["name_len"] == "noded.no_such_command".len()
                && body["outcome"] == "rejected";
            orphan_rejected |= correlation == Some("orphan-1")
                && command_name == Some("unknown")
                && body["message_type"] == "response"
                && body["outcome"] == "rejected";
            admit_rejected |= correlation == Some("admit-orphan-1")
                && command_name == Some("noded.admit.response")
                && body["message_type"] == "response"
                && body["outcome"] == "rejected";
            route_request_rejected |= correlation == Some("missing-route-1")
                && body["message_type"] == "request"
                && body["outcome"] == "rejected";
            route_response_delivered |= correlation == Some("missing-route-1")
                && body["message_type"] == "response"
                && body["outcome"] == "delivered";
            event_route_rejected |= correlation.is_none()
                && body["message_type"] == "event"
                && body["outcome"] == "rejected";
            if collision_canonical
                && failed_command_rejected
                && orphan_rejected
                && admit_rejected
                && route_request_rejected
                && route_response_delivered
                && event_route_rejected
            {
                break;
            }
        }
        assert!(
            collision_canonical,
            "collision used caller-claimed identity"
        );
        assert!(
            failed_command_rejected,
            "failed broker command looked handled"
        );
        assert!(orphan_rejected, "orphan response was not observed");
        assert!(admit_rejected, "admit response was not observed");
        assert!(route_request_rejected, "rejected route request was omitted");
        assert!(event_route_rejected, "rejected one-way event was omitted");
        assert!(
            route_response_delivered,
            "synthetic rejected-route response was omitted"
        );
    }

    fn grant_msg(
        id: &str,
        from: &str,
        topic: &str,
        target_peer: Option<&str>,
        namespace: Option<&str>,
    ) -> BusMessage {
        let mut m = BusMessage::new()
            .with_header("command", "noded.props.subscribe_grant")
            .with_header("from", from)
            .with_header("to", "noded")
            .with_header("type", "request")
            .with_header("id", id)
            .with_header("topic", topic);
        if let Some(p) = target_peer {
            m = m.with_header("target_peer", p);
        }
        if let Some(n) = namespace {
            m = m.with_header("namespace", n);
        }
        m
    }

    fn props_changed_publish(id: &str, from: &str, topic: &str) -> BusMessage {
        let mut inner = BusMessage::new();
        inner.set("command", "props.changed");
        inner.body =
            r#"{"path":"notifications.n1.state","old":"queued","new":"shown"}"#.to_string();
        let mut outer = BusMessage::new()
            .with_header("command", "topic.publish")
            .with_header("from", from)
            .with_header("to", "noded")
            .with_header("type", "request")
            .with_header("id", id)
            .with_header("name", topic)
            .with_header("retain", "false");
        outer.body = inner.to_wire();
        outer
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn props_changed_publish_requires_registered_topic_owner() {
        let Some(url) = spawn_broker().await else {
            return;
        };
        let (mut owner_sink, mut owner_stream) = raw_connect(&url).await;
        raw_register(&mut owner_sink, &mut owner_stream, "interact").await;
        let (mut foreign_sink, mut foreign_stream) = raw_connect(&url).await;
        raw_register(&mut foreign_sink, &mut foreign_stream, "musicd").await;

        let denied = raw_call(
            &mut foreign_sink,
            &mut foreign_stream,
            props_changed_publish("foreign-publish", "interact", "interact.props.changed"),
            "foreign-publish",
        )
        .await;
        assert_eq!(denied.get("rc"), Some("10"));
        assert!(denied.get("error").unwrap_or("").contains("topic_reserved"));

        let accepted = raw_call(
            &mut owner_sink,
            &mut owner_stream,
            props_changed_publish("owner-publish", "musicd", "interact.props.changed"),
            "owner-publish",
        )
        .await;
        assert_eq!(accepted.get("rc"), Some("0"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn operation_publish_requires_registered_owner_and_stamps_delivery() {
        let url = spawn_broker().await.expect("private broker");
        let (mut owner, mut owner_rx) = raw_connect(&url).await;
        raw_register(&mut owner, &mut owner_rx, "agent").await;
        let (mut watcher, mut watcher_rx) = raw_connect(&url).await;
        raw_register(&mut watcher, &mut watcher_rx, "watcher").await;
        let (mut anon, mut anon_rx) = raw_connect(&url).await;
        for (sink, stream, id) in [
            (&mut watcher, &mut watcher_rx, "foreign"),
            (&mut anon, &mut anon_rx, "anonymous"),
        ] {
            let denied = raw_call(
                sink,
                stream,
                props_changed_publish(id, "agent", "agent.op.done"),
                id,
            )
            .await;
            assert_eq!(denied.get("rc"), Some("10"));
        }
        let subscribe = BusMessage::new()
            .with_header("command", "topic.subscribe")
            .with_header("to", "noded")
            .with_header("type", "request")
            .with_header("id", "watch")
            .with_header("name", "agent.op.done");
        assert_eq!(
            raw_call(&mut watcher, &mut watcher_rx, subscribe, "watch")
                .await
                .get("rc"),
            Some("0")
        );
        let accepted = raw_call(
            &mut owner,
            &mut owner_rx,
            props_changed_publish("owner", "forged", "agent.op.done"),
            "owner",
        )
        .await;
        assert_eq!(accepted.get("rc"), Some("0"));
        let frame = tokio::time::timeout(Duration::from_secs(3), watcher_rx.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let WsMessage::Text(text) = frame else {
            panic!("expected publication")
        };
        let delivery = bus_mod::parse(&text).unwrap();
        assert_eq!(delivery.get("broker_service"), Some("agent"));
        assert_eq!(delivery.get("topic"), Some("agent.op.done"));
        // A directed command cannot invent authenticated publication identity.
        let mut forged = BusMessage::new()
            .with_header("command", "agent.op.done")
            .with_header("to", "watcher")
            .with_header("broker_service", "agent")
            .with_header("from", "agent");
        forged.body = "{}".into();
        anon.send(WsMessage::Text(forged.to_wire().into()))
            .await
            .unwrap();
        let frame = tokio::time::timeout(Duration::from_secs(3), watcher_rx.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let WsMessage::Text(text) = frame else {
            panic!("expected directed message")
        };
        assert_eq!(bus_mod::parse(&text).unwrap().get("broker_service"), None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn subscribe_grant_rejects_non_owner() {
        let Some(url) = spawn_broker().await else {
            return;
        };
        let (mut s_webd, mut r_webd) = raw_connect(&url).await;
        raw_register(&mut s_webd, &mut r_webd, "webd").await;
        // Pre-register target so the registry-lookup gate isn't what
        // rejects us — we want the auth gate to fire.
        let (mut s_tgt, mut r_tgt) = raw_connect(&url).await;
        raw_register(&mut s_tgt, &mut r_tgt, "client-x").await;

        let id = "g-1";
        let req = grant_msg(
            id,
            "webd",
            "maild.props.records.changed",
            Some("client-x"),
            Some("accounts"),
        );
        let resp = raw_call(&mut s_webd, &mut r_webd, req, id).await;
        assert_eq!(resp.get("rc"), Some("10"));
        let err = resp.get("error").unwrap_or("");
        assert!(
            err.contains("only the topic's owning service"),
            "wrong error for non-owner: {err}",
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn subscribe_grant_rejects_unknown_target() {
        let Some(url) = spawn_broker().await else {
            return;
        };
        let (mut s, mut r) = raw_connect(&url).await;
        raw_register(&mut s, &mut r, "maild").await;

        let id = "g-2";
        let req = grant_msg(
            id,
            "maild",
            "maild.props.records.changed",
            Some("ghost-peer"),
            Some("accounts"),
        );
        let resp = raw_call(&mut s, &mut r, req, id).await;
        assert_eq!(resp.get("rc"), Some("10"));
        assert_eq!(resp.get("error"), Some("target_peer_not_connected"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn subscribe_grant_requires_namespace() {
        let Some(url) = spawn_broker().await else {
            return;
        };
        let (mut s_maild, mut r_maild) = raw_connect(&url).await;
        raw_register(&mut s_maild, &mut r_maild, "maild").await;
        let (mut s_tgt, mut r_tgt) = raw_connect(&url).await;
        raw_register(&mut s_tgt, &mut r_tgt, "client-y").await;

        let id = "g-3";
        let req = grant_msg(
            id,
            "maild",
            "maild.props.records.changed",
            Some("client-y"),
            None,
        );
        let resp = raw_call(&mut s_maild, &mut r_maild, req, id).await;
        assert_eq!(resp.get("rc"), Some("10"));
        let err = resp.get("error").unwrap_or("");
        assert!(err.contains("namespace"), "wrong error: {err}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn subscribe_grant_rejects_non_reserved_topic() {
        let Some(url) = spawn_broker().await else {
            return;
        };
        let (mut s, mut r) = raw_connect(&url).await;
        raw_register(&mut s, &mut r, "maild").await;
        let (mut s_tgt, mut r_tgt) = raw_connect(&url).await;
        raw_register(&mut s_tgt, &mut r_tgt, "client-z").await;

        let id = "g-4";
        let req = grant_msg(
            id,
            "maild",
            // Plain topic — not a reserved <svc>.props.{audit,records.changed}.
            "maild.heartbeat",
            Some("client-z"),
            Some("anything"),
        );
        let resp = raw_call(&mut s, &mut r, req, id).await;
        assert_eq!(resp.get("rc"), Some("10"));
        let err = resp.get("error").unwrap_or("");
        assert!(err.contains("reserved"), "wrong error: {err}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn subscribe_grant_happy_path_delivers_filtered_events() {
        let Some(url) = spawn_broker().await else {
            return;
        };
        // Owner connection — both grants AND publishes.
        let (mut s_owner, mut r_owner) = raw_connect(&url).await;
        raw_register(&mut s_owner, &mut r_owner, "maild").await;
        // Target connection — receives fan-out frames.
        let (mut s_tgt, mut r_tgt) = raw_connect(&url).await;
        raw_register(&mut s_tgt, &mut r_tgt, "client-w").await;

        // Grant.
        let id = "g-5";
        let req = grant_msg(
            id,
            "maild",
            "maild.props.records.changed",
            Some("client-w"),
            Some("accounts"),
        );
        let resp = raw_call(&mut s_owner, &mut r_owner, req, id).await;
        assert_eq!(
            resp.get("rc"),
            Some("0"),
            "grant failed: {:?}",
            resp.get("error")
        );
        let body: serde_json::Value = serde_json::from_str(&resp.body).expect("json body");
        assert!(body.get("subscription_id").is_some());
        assert_eq!(
            body.get("namespace").and_then(|v| v.as_str()),
            Some("accounts")
        );

        // Publish — matching namespace. Broker expects the publish
        // payload to be a wire-encoded inner BusMessage (matching
        // C9 `NodedPropsPublisher` shape), not raw JSON. Inner MUST
        // carry at least one header (here `command`) — `to_wire` of a
        // header-less message produces `---\n---\n<body>\n` which
        // `bus::parse` cannot split (no `\n---\n` separator), so the
        // body would be silently dropped and the body-namespace
        // filter would never match.
        let pub_id = "p-1";
        let mut inner = BusMessage::new();
        inner.set("command", "maild.props.records.changed");
        inner.body = r#"{"namespace":"accounts","records":[{"key":"alice","nseq":1}]}"#.to_string();
        let mut pub_req = BusMessage::new()
            .with_header("command", "topic.publish")
            .with_header("from", "maild")
            .with_header("to", "noded")
            .with_header("type", "request")
            .with_header("id", pub_id)
            .with_header("name", "maild.props.records.changed")
            .with_header("retain", "false");
        pub_req.body = inner.to_wire();
        let pub_resp = raw_call(&mut s_owner, &mut r_owner, pub_req, pub_id).await;
        assert_eq!(pub_resp.get("rc"), Some("0"));

        // Target should receive a non-response frame carrying the
        // published body. Drain frames briefly until we see one.
        let mut got_event = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let frame = match tokio::time::timeout(remaining, r_tgt.next()).await {
                Ok(Some(Ok(WsMessage::Text(t)))) => t,
                _ => break,
            };
            let parsed = match bus_mod::parse(&frame) {
                Ok(m) => m,
                Err(_) => continue,
            };
            // Fan-out delivers the publish BusMessage body verbatim;
            // the request type stays "request", not "response".
            if parsed.body.contains(r#""namespace":"accounts""#) {
                got_event = true;
                break;
            }
        }
        assert!(
            got_event,
            "target_peer did not receive matching-namespace fan-out",
        );

        // Publish — non-matching namespace; target must NOT receive.
        let pub2_id = "p-2";
        let mut inner2 = BusMessage::new();
        inner2.set("command", "maild.props.records.changed");
        inner2.body = r#"{"namespace":"themes","records":[{"key":"dark","nseq":2}]}"#.to_string();
        let mut pub2_req = BusMessage::new()
            .with_header("command", "topic.publish")
            .with_header("from", "maild")
            .with_header("to", "noded")
            .with_header("type", "request")
            .with_header("id", pub2_id)
            .with_header("name", "maild.props.records.changed")
            .with_header("retain", "false");
        pub2_req.body = inner2.to_wire();
        let pub2_resp = raw_call(&mut s_owner, &mut r_owner, pub2_req, pub2_id).await;
        assert_eq!(pub2_resp.get("rc"), Some("0"));

        // Brief wait — if the broker were going to leak the cross-
        // namespace event, it would arrive within the fan-out tick.
        let leak_window = tokio::time::sleep(Duration::from_millis(150));
        tokio::pin!(leak_window);
        loop {
            tokio::select! {
                _ = &mut leak_window => break,
                frame = r_tgt.next() => {
                    let frame = match frame {
                        Some(Ok(WsMessage::Text(t))) => t,
                        _ => break,
                    };
                    let parsed = match bus_mod::parse(&frame) {
                        Ok(m) => m,
                        Err(_) => continue,
                    };
                    assert!(
                        !parsed.body.contains(r#""namespace":"themes""#),
                        "cross-namespace leak: target received themes event",
                    );
                }
            }
        }
    }

    // ── SPEC 12 §15.5 / C10c-pre wire-trust gate ──────────────────────────
    // The router rewrites every routed message's `from` to the
    // broker-authenticated connection identity (or strips it for
    // anonymous connections). The unit tests below cover the pure
    // canonicaliser; the wire-level regression below proves the
    // canonicaliser is on the routing hot path before any service
    // sees the message.

    #[test]
    fn secret_caller_cannot_forge_or_omit_registered_from() {
        for caller in ["mcp-123-1234", "mcp-s-example-1234", "portald-secrets"] {
            for claimed in [None, Some("other")] {
                let mut msg = BusMessage::new()
                    .with_header("to", "secret")
                    .with_header("command", "secret.item.get");
                if let Some(name) = claimed {
                    msg.set("from", name);
                }
                msg.set("broker_origin", "mesh");
                msg.set("Broker_Origin", "mesh");
                super::canonicalize_routed_from_in_place(&mut msg, Some(caller));
                assert!(msg.get("broker_origin").is_none());
                assert!(msg.get("Broker_Origin").is_none());
                super::stamp_broker_origin(&mut msg, super::BrokerOrigin::Local);
                let delivered = bus_mod::parse(&msg.to_wire()).unwrap();
                assert_eq!(delivered.get("from"), Some(caller));
                assert_eq!(delivered.get("broker_origin"), Some("local"));
                assert!(delivered.get("Broker_Origin").is_none());
                msg.set("Broker_Origin", "local");
                super::stamp_broker_origin(&mut msg, super::BrokerOrigin::Mesh);
                let forwarded = bus_mod::parse(&msg.to_wire()).unwrap();
                assert_eq!(forwarded.get("broker_origin"), Some("mesh"));
                assert!(forwarded.get("Broker_Origin").is_none());
            }
        }
    }

    #[test]
    fn canonicalize_from_registered_overwrites_spoofed_header() {
        // Connection registered as "alice" tries to send `from: webd`.
        // The canonicaliser must overwrite to the authenticated identity.
        let mut msg = BusMessage::new();
        msg.set("from", "webd");
        msg.set("to", "maild");
        msg.set("command", "maild.props.watch");
        let original = msg.to_wire();

        let canonical = super::canonicalize_routed_from(&mut msg, Some("alice"), &original);
        assert_eq!(msg.get("from"), Some("alice"));

        let reparsed = bus_mod::parse(&canonical).expect("canonical reparses");
        assert_eq!(reparsed.get("from"), Some("alice"));
        assert_eq!(reparsed.get("to"), Some("maild"));
        assert_eq!(reparsed.get("command"), Some("maild.props.watch"));
    }

    #[test]
    fn broker_origin_stamp_overwrites_every_client_spelling() {
        let mut msg = BusMessage::new();
        msg.set("broker_origin", "local");
        msg.set("Broker_Origin", "local");
        super::stamp_broker_origin(&mut msg, super::BrokerOrigin::Mesh);
        assert_eq!(msg.get("broker_origin"), Some("mesh"));
        assert_eq!(
            msg.headers
                .keys()
                .filter(|name| name.eq_ignore_ascii_case("broker_origin"))
                .count(),
            1
        );
    }

    #[test]
    fn mesh_connection_stamps_are_prefixed_and_client_variants_removed() {
        let a = super::next_broker_connection(super::HexBytes([1; 16]));
        let b = super::next_broker_connection(super::HexBytes([1; 16]));
        assert!(super::valid_connection_stamp(&a));
        assert_ne!(a, b);
        let mut msg = BusMessage::new()
            .with_header("Broker_Connection", "forged")
            .with_header("broker_peer", "forged");
        super::stamp_mesh_connection(&mut msg, "beta", Some("epoch-3"));
        assert_eq!(msg.get("broker_connection"), Some("beta/epoch-3"));
        assert_eq!(msg.get("Broker_Connection"), None);
        assert_eq!(msg.get("broker_peer"), Some("beta"));
        super::stamp_mesh_connection(&mut msg, "beta", Some("bad\nstamp"));
        assert_eq!(msg.get("broker_connection"), None);
    }

    #[tokio::test]
    async fn tap_capacity_deduplicates_and_reclaims_closed_subscribers() {
        let mut taps = Vec::new();
        let mut receivers = Vec::new();
        for _ in 0..super::MAX_TAP_SUBSCRIBERS {
            let (tx, rx) = mpsc::channel(2);
            assert!(super::add_tap(&mut taps, &tx));
            assert!(super::add_tap(&mut taps, &tx));
            receivers.push(rx);
        }
        let (extra, mut received) = mpsc::channel(2);
        assert!(!super::add_tap(&mut taps, &extra));
        receivers.pop();
        assert!(super::add_tap(&mut taps, &extra));
        assert_eq!(taps.len(), super::MAX_TAP_SUBSCRIBERS);
        let taps = Arc::new(RwLock::new(taps));
        super::broadcast_tap(&taps, "secret", None, super::TrafficClass::NativeSession).await;
        assert!(received.try_recv().is_err());
        super::broadcast_tap(&taps, "unredacted", None, super::TrafficClass::Legacy).await;
        assert_eq!(received.try_recv().unwrap(), "unredacted");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn anonymous_connections_receive_distinct_unforgeable_stamps() {
        let Some(url) = spawn_broker().await else {
            return;
        };
        let (mut target, mut incoming) = raw_connect(&url).await;
        raw_register(&mut target, &mut incoming, "recipient").await;
        let (mut a, _a_rx) = raw_connect(&url).await;
        let (mut b, _b_rx) = raw_connect(&url).await;
        let mut stamps = Vec::new();
        for index in 0..3 {
            let caller = if index == 1 { &mut b } else { &mut a };
            let msg = BusMessage::new()
                .with_header("to", "recipient")
                .with_header("command", "probe")
                .with_header("Broker_Connection", "forged")
                .with_header("broker_connection", "also-forged");
            caller
                .send(WsMessage::Text(msg.to_wire().into()))
                .await
                .unwrap();
            let frame = tokio::time::timeout(Duration::from_secs(3), incoming.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let WsMessage::Text(text) = frame else {
                panic!("expected request")
            };
            let delivered = bus_mod::parse(&text).unwrap();
            let id = delivered.get("broker_connection").unwrap();
            assert_ne!(id, "forged");
            assert_ne!(id, "also-forged");
            assert_eq!(
                delivered
                    .headers
                    .keys()
                    .filter(|key| key.eq_ignore_ascii_case("broker_connection"))
                    .count(),
                1
            );
            stamps.push(id.to_owned());
        }
        assert_ne!(stamps[0], stamps[1]);
        assert_eq!(stamps[0], stamps[2]);
    }

    #[test]
    fn only_kernel_unix_identity_grants_local_origin_in_every_posture() {
        use bus::native_session::{PeerContext, PeerIdentity};
        for mode in [
            AdmissionMode::Off,
            AdmissionMode::Observe,
            AdmissionMode::Enforce,
        ] {
            for address in ["127.0.0.1:4200", "[::1]:4200", "192.0.2.5:4200"] {
                let remote = PeerContext {
                    transport: None,
                    identity: PeerIdentity::Unauthenticated,
                    address: Some(address.parse().unwrap()),
                };
                assert!(!remote.is_local(), "{mode:?} {address}");
                assert_eq!(
                    super::broker_origin_from_context(&remote),
                    super::BrokerOrigin::Mesh
                );
                let local = PeerContext {
                    transport: None,
                    identity: PeerIdentity::UnixPeer { uid: 1000, pid: 1 },
                    address: None,
                };
                assert!(local.is_local());
                assert_eq!(
                    super::broker_origin_from_context(&local),
                    super::BrokerOrigin::Local
                );
            }
        }
    }

    #[test]
    fn correlated_response_overwrites_hostile_origin_from_responder_socket() {
        let mut response = BusMessage::new()
            .with_header("type", "response")
            .with_header("id", "noded-7")
            .with_header("broker_origin", "local")
            .with_header("Broker_Origin", "local");
        let wire = super::canonicalize_correlated_response(
            &mut response,
            "caller-9",
            Some("responder"),
            Some("caller"),
            super::BrokerOrigin::Mesh,
            None,
        );
        let delivered = bus_mod::parse(&wire).unwrap();
        assert_eq!(delivered.get("id"), Some("caller-9"));
        assert_eq!(delivered.get("from"), Some("responder"));
        assert_eq!(delivered.get("to"), Some("caller"));
        assert_eq!(delivered.get("broker_origin"), Some("mesh"));
        assert_eq!(
            delivered
                .headers
                .keys()
                .filter(|name| name.eq_ignore_ascii_case("broker_origin"))
                .count(),
            1
        );
    }

    #[test]
    fn canonicalize_from_registered_same_name_is_noop_shape() {
        // Common case: registered service "webd" sending `from: webd`.
        // The header value doesn't change; the to_wire round-trip still
        // produces an equivalent message (header order is BTreeMap-stable).
        let mut msg = BusMessage::new();
        msg.set("from", "webd");
        msg.set("to", "maild");
        msg.set("command", "maild.props.set");
        let original = msg.to_wire();
        let canonical = super::canonicalize_routed_from(&mut msg, Some("webd"), &original);
        assert_eq!(msg.get("from"), Some("webd"));
        let reparsed = bus_mod::parse(&canonical).expect("reparse");
        assert_eq!(reparsed.get("from"), Some("webd"));
    }

    #[test]
    fn canonicalize_from_anonymous_strips_spoofed_header() {
        // Unregistered (anonymous) connection sends `from: webd`. The
        // canonicaliser MUST remove the header entirely — leaving an
        // anon-* placeholder there would look like a registered service
        // to downstream auth-policy resolvers keyed on service_name.
        let mut msg = BusMessage::new();
        msg.set("from", "webd");
        msg.set("to", "maild");
        msg.set("command", "maild.props.watch");
        let original = msg.to_wire();
        let canonical = super::canonicalize_routed_from(&mut msg, None, &original);
        assert_eq!(msg.get("from"), None, "from header must be removed");
        let reparsed = bus_mod::parse(&canonical).expect("reparse");
        assert_eq!(reparsed.get("from"), None);
        assert_eq!(reparsed.get("to"), Some("maild"));
    }

    #[test]
    fn canonicalize_from_anonymous_without_header_short_circuits() {
        // Well-formed anonymous client that didn't set `from` at all —
        // the canonicaliser short-circuits to the original text rather
        // than paying for a redundant to_wire round-trip.
        let mut msg = BusMessage::new();
        msg.set("to", "maild");
        msg.set("command", "maild.props.list");
        let original = msg.to_wire();
        let canonical = super::canonicalize_routed_from(&mut msg, None, &original);
        assert_eq!(canonical, original, "short-circuit returns original text");
        assert_eq!(msg.get("from"), None);
    }

    #[tokio::test]
    async fn contending_fenced_registry_writers_keep_their_fifo_turn() {
        let state = reload_test_state(reload_posture(1, vec![]), vec![]).await;
        let reader = state.registry.read().await;
        let first = super::fenced_registry_write(&state);
        let second = super::fenced_registry_write(&state);
        tokio::pin!(first, second);
        assert!(futures_util::poll!(&mut first).is_pending());
        assert!(futures_util::poll!(&mut second).is_pending());
        drop(reader);
        // Both writers are queued before the read lock is released. Drive
        // their actual futures in FIFO order, without a scheduling lottery.
        // The old acquire/drop/retry loop leaves BOTH pending indefinitely.
        let mut first_done = false;
        let mut second_done = false;
        for _ in 0..32 {
            if !first_done && let std::task::Poll::Ready(guards) = futures_util::poll!(&mut first) {
                drop(guards);
                first_done = true;
            }
            if !second_done && let std::task::Poll::Ready(guards) = futures_util::poll!(&mut second)
            {
                drop(guards);
                second_done = true;
            }
            if first_done && second_done {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(
            first_done && second_done,
            "queued writers must finish, not exchange FIFO turns forever"
        );
    }

    #[test]
    fn registration_retries_after_delivery_fence_contention() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let state = runtime.block_on(reload_test_state(reload_posture(1, vec![]), vec![]));
        let limit = std::time::Duration::from_secs(5);
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let delivery_fence = state.delivery_fence.clone();
        let reloader = std::thread::spawn(move || {
            let fence = delivery_fence.write().unwrap();
            held_tx.send(()).unwrap();
            // Disconnect also releases the fence if the controller panics.
            let released = release_rx.recv_timeout(std::time::Duration::from_secs(30));
            drop(fence);
            assert!(!matches!(
                released,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ));
        });
        held_rx
            .recv_timeout(limit)
            .expect("reload did not take fence");
        let initial_reader = runtime.block_on(state.registry.read());
        let (queued_tx, queued_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let (tx, mut replies) = mpsc::channel(8);
        let expected_tx = tx.clone();
        let worker_state = state.clone();
        let worker = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let request = BusMessage::new()
                    .with_header("command", "noded.register")
                    .with_header("from", "fence-test")
                    .with_header("id", "fence-registration");
                let mut name = None;
                let connection = Default::default();
                let mut outcome = super::ObserveOutcome::BrokerHandled;
                {
                    let registration = super::handle_noded_command(
                        &request,
                        &tx,
                        &worker_state,
                        &mut name,
                        "anon-fence",
                        &connection,
                        &mut outcome,
                    );
                    tokio::pin!(registration);
                    assert!(futures_util::poll!(&mut registration).is_pending());
                    queued_tx.send(()).unwrap();
                    registration.await;
                }
                done_tx.send(name).unwrap();
            });
        });
        // Queue a reader AFTER the registration's writer, before releasing
        // the initial reader. Tokio's FIFO ordering makes its acquisition
        // prove the registration acquired and then dropped the write guard.
        let queued = queued_rx.recv_timeout(limit);
        let progress = runtime.block_on(async {
            let reader = state.registry.read();
            tokio::pin!(reader);
            assert!(futures_util::poll!(&mut reader).is_pending());
            drop(initial_reader);
            tokio::time::timeout(limit, reader).await.map(|registry| {
                assert!(
                    registry.is_empty(),
                    "registration wrote before fence release"
                );
            })
        });
        let waiting = matches!(
            done_rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        );
        let no_reply = matches!(replies.try_recv(), Err(mpsc::error::TryRecvError::Empty));
        // Release even on a failed progress check, so a blocked worker can
        // unwind. Completion is bounded before joining the OS thread.
        drop(release_tx);
        let completed = done_rx.recv_timeout(limit);
        reloader.join().unwrap();
        assert!(queued.is_ok(), "registration did not queue");
        assert!(
            progress.is_ok(),
            "waiting registration blocked registry readers"
        );
        assert!(waiting && no_reply, "registration completed while fenced");
        assert_eq!(completed.unwrap().as_deref(), Some("fence-test"));
        worker.join().unwrap();
        let reply = bus_mod::parse(&replies.try_recv().unwrap()).unwrap();
        assert_eq!(reply.get("id"), Some("fence-registration"));
        assert_eq!(reply.get("rc"), Some("0"));
        assert!(
            replies.try_recv().is_err(),
            "registration replied more than once"
        );
        runtime.block_on(async {
            let registry = tokio::time::timeout(limit, state.registry.read())
                .await
                .unwrap();
            assert_eq!(registry.len(), 1);
            assert!(registry["fence-test"].same_channel(&expected_tx));
        });
    }

    #[tokio::test]
    async fn oversized_principal_refuses_without_poisoning_delivery_fence() {
        let mut state = reload_test_state(reload_posture(1, vec![]), vec![]).await;
        let (mut sessions, _, mut principal, _) =
            super::session::queue_tests::allocated_at(super::session::now_ms().unwrap());
        let (caller, mut replies) = mpsc::channel(8);
        principal.owner_node = "x".repeat(5000);
        sessions.connect(&principal, &caller, Default::default(), Default::default());
        state.principal = Some(principal);
        state.sessions = Arc::new(tokio::sync::Mutex::new(sessions));
        let (target, mut received) = mpsc::channel(8);
        state.registry.write().await.insert(
            "recipient".into(),
            super::ServiceEntry {
                origin: super::Origin::Client,
                commands: Default::default(),
                tx: target,
                traffic_class: super::TrafficClass::NativeSession,
                protected_responses: Default::default(),
                info: Default::default(),
                attachment: None,
            },
        );
        let mut request = BusMessage::new().with_header("id", "oversized");
        let result = super::route_local(
            &state,
            "recipient",
            &mut request,
            &caller,
            None,
            "127.0.0.1".parse().unwrap(),
            None,
            None,
            false,
            None,
        )
        .await;
        assert_eq!(result.outcome, super::ObserveOutcome::Rejected);
        assert!(received.try_recv().is_err());
        assert_eq!(
            bus_mod::parse(&replies.try_recv().unwrap())
                .unwrap()
                .get("rc"),
            Some("20")
        );
        assert!(!state.delivery_fence.is_poisoned());
        assert!(state.pending_responses.map.read().await.is_empty());
        state.principal = None;
        let result = super::route_local(
            &state,
            "recipient",
            &mut BusMessage::new(),
            &caller,
            None,
            "127.0.0.1".parse().unwrap(),
            None,
            None,
            false,
            None,
        )
        .await;
        assert_eq!(result.outcome, super::ObserveOutcome::Delivered);
    }

    #[tokio::test]
    async fn pending_wait_reclassifies_a_newly_protected_expired_target() {
        let mut state = reload_test_state(reload_posture(1, vec![]), vec![]).await;
        let (sessions, mut registry, _, _) = super::session::queue_tests::allocated_at(
            super::session::now_ms().unwrap().saturating_sub(15_000),
        );
        let name = registry.keys().next().unwrap().clone();
        let (target, mut received) = mpsc::channel(8);
        let entry = registry.get_mut(&name).unwrap();
        entry.tx = target;
        entry.traffic_class = super::TrafficClass::Legacy;
        *state.registry.write().await = registry;
        state.sessions = Arc::new(tokio::sync::Mutex::new(sessions));
        let (caller, mut replies) = mpsc::channel(8);
        let mut request = BusMessage::new().with_header("id", "reclassify");
        let pending = state.pending_responses.map.write().await;
        let route = super::route_local(
            &state,
            &name,
            &mut request,
            &caller,
            None,
            "127.0.0.1".parse().unwrap(),
            None,
            None,
            false,
            None,
        );
        tokio::pin!(route);
        assert!(futures_util::poll!(&mut route).is_pending());
        state
            .registry
            .write()
            .await
            .get_mut(&name)
            .unwrap()
            .traffic_class = super::TrafficClass::NativeSession;
        drop(pending);
        let result = route.await;
        assert_eq!(result.outcome, super::ObserveOutcome::Rejected);
        assert!(result.traffic_class.protected());
        assert!(received.try_recv().is_err());
        assert_eq!(
            bus_mod::parse(&replies.try_recv().unwrap())
                .unwrap()
                .get("error"),
            Some("EXPIRED")
        );
    }

    #[tokio::test]
    async fn pending_contention_releases_authority_locks_and_rechecks_delivery() {
        let mut state = reload_test_state(reload_posture(1, vec![]), vec![]).await;
        let now = super::session::now_ms().unwrap();
        let (sessions, registry, principal, _) = super::session::queue_tests::allocated_at(now);
        state.principal = sessions.principal(principal.connection_id, now);
        state.sessions = Arc::new(tokio::sync::Mutex::new(sessions));
        *state.registry.write().await = registry;
        let (target, mut received) = mpsc::channel(8);
        state.registry.write().await.insert(
            "recipient".into(),
            super::ServiceEntry {
                origin: super::Origin::Client,
                commands: Default::default(),
                protected_responses: Default::default(),
                traffic_class: super::TrafficClass::NativeSession,
                tx: target,
                info: Default::default(),
                attachment: None,
            },
        );
        let (caller, mut replies) = mpsc::channel(8);
        let mut request = BusMessage::new()
            .with_header("id", "original")
            .with_header("command", "probe.echo");
        let pending_guard = state.pending_responses.map.write().await;
        let route = super::route_local(
            &state,
            "recipient",
            &mut request,
            &caller,
            None,
            "127.0.0.1".parse().unwrap(),
            None,
            None,
            false,
            None,
        );
        tokio::pin!(route);
        assert!(futures_util::poll!(&mut route).is_pending());
        let mut registry =
            tokio::time::timeout(std::time::Duration::from_secs(1), state.registry.write())
                .await
                .unwrap();
        state
            .sessions
            .lock()
            .await
            .maintain(&mut registry, now + 15_000);
        drop(registry);
        drop(pending_guard);
        assert_eq!(route.await.outcome, super::ObserveOutcome::Rejected);
        assert!(received.try_recv().is_err());
        assert!(state.pending_responses.map.read().await.is_empty());
        let reply = bus::wire::parse(&replies.recv().await.unwrap()).unwrap();
        assert_eq!(reply.get("id"), Some("original"));
        assert_eq!(reply.get("error"), Some("EXPIRED"));
    }

    async fn mesh_delivery_test_state() -> AppState {
        use base64::Engine as _;
        let mut posture = reload_posture(
            1,
            vec![active_route(
                "beta",
                "192.0.2.2".parse().unwrap(),
                DEFAULT_NODED_PORT,
            )],
        );
        let crate::authority::Posture::Verified(accepted) = &mut posture else {
            unreachable!()
        };
        accepted.members_full.insert("beta".into(), serde_json::json!({
            "name":"beta", "status":"active", "bus":true,
            "credentials":[{"kind":"d2", "pubkey":base64::engine::general_purpose::STANDARD.encode([3u8;32]),
                "from_epoch":1, "until_epoch":null}]
        }));
        let mut state = reload_test_state(posture, vec![]).await;
        state.peer_context.identity = bus::native_session::PeerIdentity::MeshAdmitted {
            node: "beta".into(),
            key: [3; 32],
            fingerprint: String::new(),
            epoch: 1,
            revision: 0,
        };
        state.admission_mode = AdmissionMode::Enforce;
        state.session_admission = super::SessionAdmission {
            admitted_node: Some("beta".into()),
            response_seen: true,
            last_detail: None,
            ..Default::default()
        };
        state.peer_context.transport = Some(super::TransportIdentity::Mesh {
            source_ip: "192.0.2.2".parse().unwrap(),
            admission: bus::native_session::MeshAdmission {
                identity: state.peer_context.identity.clone(),
                admitted_node: Some("beta".into()),
                delivery_identity: false,
                response_seen: true,
                last_detail: None,
            },
        });
        state
    }

    #[tokio::test]
    async fn identity_link_info_reads_live_carried_advertisement() {
        let mut state = mesh_delivery_test_state().await;
        state.remote_identity_mode = AdmissionMode::Enforce;
        let Some(super::TransportIdentity::Mesh { admission, .. }) =
            &mut state.peer_context.transport
        else {
            unreachable!();
        };
        admission.delivery_identity = true;
        state.session_admission = SessionAdmission::from(&*admission);
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let close = tokio::sync::Notify::new().into();
        assert!(super::track_mesh_session(&state, "link", "192.0.2.2", &tx, &close).await);

        let info = super::BusMessage::new().with_header("command", "noded.info");
        let operator = bus::native_session::PeerContext {
            identity: bus::native_session::PeerIdentity::UnixPeer { uid: 0, pid: 1 },
            transport: Some(super::TransportIdentity::LocalUnix {
                uid: 0,
                gid: 0,
                peer_pid: 1,
            }),
            address: None,
        };
        for advertised in [true, false] {
            super::handle_noded_command(
                &info,
                &tx,
                &state,
                &mut None,
                "diagnostics",
                &operator,
                &mut super::ObserveOutcome::BrokerHandled,
            )
            .await;
            let wire = rx.recv().await.unwrap();
            let response = bus_mod::parse(&wire).unwrap();
            let body: serde_json::Value = serde_json::from_str(&response.body).unwrap();
            assert_eq!(
                body["meta"]["delivery_identity_links"],
                serde_json::json!([{"peer":"beta","direction":"inbound","advertised":advertised}])
            );
            state
                .session_admission
                .apply(super::AdmitOutcome::Refuse("malformed-response"));
        }
    }

    #[tokio::test]
    async fn trusted_route_requires_v2_and_reports_decision_in_history_and_status() {
        use bus::native_session::{
            AgentMarker, AssertedAccount, DeliveryIdentity, HexBytes, OriginAssertion,
        };
        use serde_json::{Value, json};

        let mut state = mesh_delivery_test_state().await;
        state.remote_identity_mode = AdmissionMode::Enforce;
        state.identity_connection = Some(HexBytes([1; 16]));
        let entry = json!({
            "node":"beta", "account":"operator", "agent":"allow", "sensitive":false,
            "transport":"ws-d2", "note":"example operator"
        });
        let mut config = config::node::NodedConfig::default();
        config
            .extra
            .insert("remote".into(), json!({"trusted":[entry]}));
        let options = super::remote_gate::Options::load(&config, |_| None).unwrap();
        let directory = std::env::temp_dir().join(format!(
            "noded-trusted-audit-{:032x}",
            rand::random::<u128>()
        ));
        let store = super::allows::Store::open(&directory, &[], |_| None).unwrap();
        std::fs::remove_dir(directory).unwrap();
        state.remote_gate = Some(Arc::new(super::remote_gate::Gate::new(store, options)));
        state
            .observe
            .set_projector(super::history_projection::Projector {
                registry: state.registry.clone(),
                authority: state.authority.clone(),
                node: state.node_name.clone(),
            });
        let (history, mut rows) = mpsc::channel(8);
        state.observe.start_history(&history, None, "{}").unwrap();
        rows.try_recv().unwrap();

        let (caller, mut replies) = mpsc::channel(1);
        let (recipient, mut received) = mpsc::channel(1);
        for (name, tx) in [("bridge-beta", caller.clone()), ("probe", recipient)] {
            state.registry.write().await.insert(
                name.into(),
                super::ServiceEntry {
                    origin: super::Origin::Client,
                    commands: Default::default(),
                    tx,
                    info: Default::default(),
                    attachment: None,
                    traffic_class: Default::default(),
                    protected_responses: Default::default(),
                },
            );
        }
        let claim = OriginAssertion {
            origin_node: "beta".into(),
            broker_epoch: HexBytes([2; 16]),
            account: AssertedAccount {
                name: "operator".into(),
                uid: 1000,
                name_resolved: true,
            },
            session: None,
            agent: AgentMarker::Agent,
        };
        for v2 in [false, true] {
            state
                .registry
                .write()
                .await
                .get_mut("probe")
                .unwrap()
                .commands
                .principal_versions
                .v2 = v2;
            let mut message = BusMessage::new()
                .with_header("command", "probe.poke")
                .with_header("type", "request")
                .with_header("id", "probe-request");
            let routed = super::route_local(
                &state,
                "probe",
                &mut message,
                &caller,
                Some("bridge-beta"),
                "192.0.2.2".parse().unwrap(),
                Some("probe"),
                None,
                false,
                Some(claim.clone()),
            )
            .await;
            if v2 {
                assert_eq!(routed.outcome, super::ObserveOutcome::Delivered);
                let delivered = bus_mod::parse(&received.try_recv().unwrap()).unwrap();
                let identity = DeliveryIdentity::read(&delivered).unwrap().unwrap();
                assert_eq!(identity.account.name, "operator");
            } else {
                assert_eq!(routed.outcome, super::ObserveOutcome::Rejected);
                assert!(received.try_recv().is_err());
                let reply = bus_mod::parse(&replies.try_recv().unwrap()).unwrap();
                let body: Value = serde_json::from_str(&reply.body).unwrap();
                assert_eq!(body["error"], "remote_not_allowed");
                assert!(
                    body["hint"]["reason"]
                        .as_str()
                        .unwrap()
                        .contains("principal v1 to v2")
                );
            }
            let audit = routed.audit.unwrap();
            state.observe.observe(
                super::Observation::canonical(
                    super::ObserveDirection::MeshIn,
                    routed.outcome,
                    &message,
                    None,
                )
                .with_peer(&audit.node)
                .with_operator_fields(audit.fields.as_ref()),
            );
            state.observe.drain_once();
            let row = bus_mod::parse(&rows.try_recv().unwrap()).unwrap();
            let body: Value = serde_json::from_str(&row.body).unwrap();
            assert_eq!(
                body["operator_fields"]["caller"]["decision"],
                if v2 { "trusted" } else { "refused" }
            );
        }

        let operator = bus::native_session::PeerContext {
            identity: bus::native_session::PeerIdentity::UnixPeer { uid: 0, pid: 1 },
            transport: Some(super::TransportIdentity::LocalUnix {
                uid: 0,
                gid: 0,
                peer_pid: 1,
            }),
            address: None,
        };
        for command in ["noded.remote.status", "noded.info"] {
            super::handle_noded_command(
                &BusMessage::new().with_header("command", command),
                &caller,
                &state,
                &mut None,
                "probe",
                &operator,
                &mut super::ObserveOutcome::BrokerHandled,
            )
            .await;
            let reply = bus_mod::parse(&replies.try_recv().unwrap()).unwrap();
            let body: Value = serde_json::from_str(&reply.body).unwrap();
            if command == "noded.remote.status" {
                assert_eq!(body["trusted"], json!([entry]));
            } else {
                let totals = &body["meta"]["remote_decision_totals"];
                assert_eq!(totals["trusted"], 1);
                assert_eq!(totals["allowed"], 0);
                assert_eq!(totals["refused"], 1);
            }
        }
    }

    #[tokio::test]
    async fn inter_node_wire_postures_gate_before_dispatch() {
        use tracing::instrument::WithSubscriber;
        #[derive(Clone)]
        struct Audit(Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Audit {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        for (mode, register, from, refused) in [
            (AdmissionMode::Enforce, false, "hostd.beta.bus", true),
            (AdmissionMode::Observe, false, "hostd.beta.bus", false),
            (AdmissionMode::Off, false, "hostd.beta.bus", false),
            (AdmissionMode::Enforce, true, "hostd.gamma.bus", true),
            (AdmissionMode::Observe, true, "hostd.gamma.bus", false),
            (AdmissionMode::Off, true, "hostd.gamma.bus", false),
            (AdmissionMode::Enforce, true, "hostd.beta.bus", false),
            (AdmissionMode::Observe, true, "hostd", false),
            (AdmissionMode::Enforce, true, "hostd", true),
            (AdmissionMode::Enforce, true, "late", true),
            (AdmissionMode::Observe, true, "late", false),
            (AdmissionMode::Enforce, true, "wrong-node", true),
            (AdmissionMode::Observe, true, "wrong-node", false),
        ] {
            let mut state = mesh_delivery_test_state().await;
            let mut posture = state.authority.load().posture.clone();
            if let crate::authority::Posture::Verified(accepted) = &mut posture {
                accepted.routing_view.push(active_route(
                    "alpha",
                    "127.0.0.1".parse().unwrap(),
                    DEFAULT_NODED_PORT,
                ));
            }
            state
                .authority
                .store(Arc::new(crate::routing::RoutingAuthority::new(
                    posture,
                    "alpha",
                    "127.0.0.1",
                    DEFAULT_NODED_PORT,
                    &[],
                )));
            state.frame_policy = mode;
            let audit = Audit(Arc::new(std::sync::Mutex::new(Vec::new())));
            let output = audit.0.clone();
            let subscriber = tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_max_level(tracing::Level::DEBUG)
                .with_writer(move || audit.clone())
                .finish();
            let dispatch = tracing::Dispatch::new(subscriber);
            let app = axum::Router::new().route(
                "/ws",
                axum::routing::get(move |upgrade: axum::extract::ws::WebSocketUpgrade| {
                    let state = state.clone();
                    let dispatch = dispatch.clone();
                    async move {
                        upgrade.on_upgrade(move |socket| {
                            super::handle_socket(
                                socket,
                                state.clone(),
                                bus::native_session::TransportIdentity::Mesh {
                                    source_ip: "192.0.2.2".parse().unwrap(),
                                    admission: bus::native_session::MeshAdmission {
                                        identity: state.peer_context.identity.clone(),
                                        admitted_node: Some("beta".into()),
                                        delivery_identity: false,
                                        response_seen: true,
                                        last_detail: None,
                                    },
                                },
                            )
                            .with_subscriber(dispatch)
                        })
                    }
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("ws://{}/ws", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            let (mut sink, mut stream) = raw_connect(&url).await;
            if register {
                raw_register(&mut sink, &mut stream, "bridge-beta").await;
            }
            // Empty frames are no-ops even after registration. A correctly
            // sourced late proof is ignored without resetting admission.
            if register {
                sink.send(WsMessage::Text(bus::wire::EMPTY_MESSAGE.into()))
                    .await
                    .unwrap();
                let late = BusMessage::new()
                    .with_header("to", "noded")
                    .with_header("from", "hostd.beta.bus")
                    .with_header("command", "noded.admit.response");
                sink.send(WsMessage::Text(late.to_wire().into()))
                    .await
                    .unwrap();
            }
            let mut request = BusMessage::new()
                .with_header("type", "request")
                .with_header(
                    "command",
                    if from == "late" {
                        "noded.admit.response"
                    } else {
                        "noded.ping"
                    },
                )
                .with_header(
                    "to",
                    if from == "wrong-node" {
                        "noded.gamma.bus"
                    } else {
                        "noded"
                    },
                )
                .with_header("id", "policy-probe")
                .with_header("request_id", "policy-request")
                .with_header(
                    "from",
                    match from {
                        "late" => "hostd.gamma.bus",
                        "wrong-node" => "hostd.beta.bus",
                        _ => from,
                    },
                );
            if refused {
                sink.send(WsMessage::Text(request.to_wire().into()))
                    .await
                    .unwrap();
                tokio::time::timeout(Duration::from_secs(2), async {
                    while let Some(Ok(frame)) = stream.next().await {
                        if let WsMessage::Text(text) = frame {
                            assert_ne!(
                                bus_mod::parse(&text).unwrap().get("id"),
                                Some("policy-probe")
                            );
                        }
                    }
                })
                .await
                .expect("enforce must close the refused connection");
            } else {
                if from == "late" {
                    sink.send(WsMessage::Text(request.to_wire().into()))
                        .await
                        .unwrap();
                    request.set("command", "noded.ping");
                    request.set("from", "hostd.beta.bus");
                }
                let response = raw_call(&mut sink, &mut stream, request, "policy-probe").await;
                assert_eq!(
                    response.rc(),
                    Some(if from == "wrong-node" { 10 } else { 0 })
                );
                if from != "wrong-node" {
                    assert_eq!(response.get("request_id"), Some("policy-request"));
                }
                assert!(super::frame_policy::from_peer(&response, "alpha"));
            }
            let logs = String::from_utf8(output.lock().unwrap().clone()).unwrap();
            let violation = !register || from != "hostd.beta.bus";
            assert_eq!(
                logs.contains("event=\"frame.refused\""),
                violation && mode != AdmissionMode::Off,
                "{logs}"
            );
            if from == "wrong-node" {
                assert!(logs.contains("wrong-node-ingress"), "{logs}");
            }
            if violation && mode == AdmissionMode::Observe {
                assert!(logs.contains("posture=\"observe\""), "{logs}");
                assert!(logs.contains("192.0.2.2"), "{logs}");
            }
            server.abort();
        }
    }

    #[tokio::test]
    async fn late_response_stays_protected_after_tombstone_expiry() {
        let mut state = reload_test_state(reload_posture(1, vec![]), vec![]).await;
        let observe = crate::observe::ObserveManager::new();
        observe.spawn_drainer();
        let (observer, mut observed) = mpsc::channel(8);
        observe
            .start(&observer, Some("start"), r#"{"body":"redacted"}"#)
            .unwrap();
        observed.recv().await.unwrap();
        state.observe = observe.for_class(super::TrafficClass::NativeSession);
        let sticky = Arc::new(AtomicBool::new(false));
        let (target, mut received) = mpsc::channel(8);
        state.registry.write().await.insert(
            "responder".into(),
            super::ServiceEntry {
                origin: super::Origin::Client,
                commands: Default::default(),
                protected_responses: sticky.clone(),
                traffic_class: super::TrafficClass::Legacy,
                tx: target.clone(),
                info: Default::default(),
                attachment: None,
            },
        );
        let (caller, _caller_rx) = mpsc::channel(8);
        let mut request = BusMessage::new()
            .with_header("id", "request")
            .with_header("command", "probe.echo")
            .with_header("to", "responder");
        super::route_local(
            &state,
            "responder",
            &mut request,
            &caller,
            None,
            "127.0.0.1".parse().unwrap(),
            None,
            None,
            false,
            None,
        )
        .await;
        received.recv().await.unwrap();
        assert!(
            sticky.load(Ordering::Acquire),
            "real delivery sets connection protection"
        );
        let id = request.get("id").unwrap();
        state
            .pending_responses
            .take_response(id, &target)
            .await
            .unwrap();
        state
            .pending_responses
            .protection
            .lock()
            .unwrap()
            .expire_for_test();
        assert_eq!(
            state.pending_responses.response_class(id, false).await,
            super::TrafficClass::Legacy,
            "cache has expired; a fresh legacy connection has no sticky authority"
        );
        let class = state
            .pending_responses
            .response_class(id, sticky.load(Ordering::Acquire))
            .await;
        assert!(class.protected());
        let late = BusMessage::new()
            .with_header("type", "response")
            .with_header("id", id)
            .with_header("command", "probe.echo")
            .with_body("POST-EXPIRY-SECRET");
        observe
            .for_class(class)
            .observe(crate::observe::Observation::canonical(
                crate::observe::Direction::Local,
                crate::observe::Outcome::Rejected,
                &late,
                Some(id),
            ));
        let event = tokio::time::timeout(std::time::Duration::from_secs(3), observed.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(!event.contains("POST-EXPIRY-SECRET"));
        assert!(event.contains("native_session_protected"));
    }

    #[tokio::test]
    async fn mesh_delivery_identity_requires_membership_owner_and_direct_source() {
        for case in [
            "valid",
            "off",
            "observe",
            "local",
            "wrong-owner",
            "relay",
            "bad-source",
            "non-mesh-bind",
            "no-proof",
            "wrong-proof",
            "revoked",
        ] {
            let mut state = mesh_delivery_test_state().await;
            let (caller, _caller_rx) = mpsc::channel(4);
            let (other, _other_rx) = mpsc::channel(4);
            let (target, mut target_rx) = mpsc::channel(4);
            match case {
                "off" => state.admission_mode = AdmissionMode::Off,
                "observe" => state.admission_mode = AdmissionMode::Observe,
                "non-mesh-bind" => state.mesh_bound = false,
                "no-proof" => state.peer_context.identity = Default::default(),
                "wrong-proof" => state.peer_context.identity = Default::default(),
                "local" => {
                    state.peer_context.identity =
                        bus::native_session::PeerIdentity::UnixPeer { uid: 1000, pid: 1 }
                }
                "revoked" => apply_inventory_reload(&state, revoked_delivery_posture(&state)).await,
                _ => {}
            }
            {
                let mut registry = state.registry.write().await;
                registry.insert(
                    "bridge-beta".into(),
                    super::ServiceEntry {
                        origin: super::Origin::Client,
                        commands: Default::default(),
                        protected_responses: Default::default(),
                        traffic_class: super::TrafficClass::Legacy,
                        tx: if case == "wrong-owner" {
                            other
                        } else {
                            caller.clone()
                        },
                        info: Default::default(),
                        attachment: None,
                    },
                );
                registry.insert(
                    "desktop".into(),
                    super::ServiceEntry {
                        origin: super::Origin::Client,
                        commands: Default::default(),
                        protected_responses: Default::default(),
                        traffic_class: super::TrafficClass::Legacy,
                        tx: target,
                        info: Default::default(),
                        attachment: None,
                    },
                );
            }
            let mut request = BusMessage::new()
                .with_header("id", "original")
                .with_header("from", "bridge-beta")
                .with_header("broker_origin", "mesh");
            let source = if case == "local" {
                "127.0.0.1"
            } else {
                "192.0.2.2"
            }
            .parse()
            .unwrap();
            let origin_service = match case {
                "relay" => None,
                "bad-source" => Some("nested.beta.bus"),
                _ => Some("desktopctl"),
            };
            super::route_local(
                &state,
                "desktop",
                &mut request,
                &caller,
                Some("bridge-beta"),
                source,
                origin_service,
                Some("epoch-1"),
                false,
                None,
            )
            .await;
            let delivered = bus_mod::parse(&target_rx.recv().await.unwrap()).unwrap();
            assert_eq!(
                delivered.get("broker_peer"),
                if matches!(
                    case,
                    "valid" | "off" | "observe" | "relay" | "bad-source" | "non-mesh-bind"
                ) {
                    Some("beta")
                } else {
                    None
                },
                "{case}"
            );
            assert_eq!(
                delivered.get("broker_connection"),
                if matches!(
                    case,
                    "valid" | "off" | "observe" | "relay" | "bad-source" | "non-mesh-bind"
                ) {
                    Some("beta/epoch-1")
                } else {
                    None
                },
                "{case}"
            );
            assert_eq!(
                delivered.get("broker_service"),
                if matches!(case, "valid" | "off" | "observe" | "non-mesh-bind") {
                    Some("desktopctl")
                } else {
                    None
                },
                "{case}"
            );
        }
    }

    #[tokio::test]
    async fn admitted_mesh_protection_survives_a_legacy_destination() {
        for admitted in [true, false] {
            let mut state = mesh_delivery_test_state().await;
            if !admitted {
                state.peer_context.identity = Default::default();
            }
            let (caller, _caller_rx) = mpsc::channel(4);
            let (target, mut target_rx) = mpsc::channel(4);
            {
                let mut registry = state.registry.write().await;
                for (name, tx) in [("bridge-beta", caller.clone()), ("recipient", target)] {
                    registry.insert(
                        name.into(),
                        super::ServiceEntry {
                            origin: super::Origin::Client,
                            commands: Default::default(),
                            tx,
                            protected_responses: Default::default(),
                            traffic_class: super::TrafficClass::Legacy,
                            info: Default::default(),
                            attachment: None,
                        },
                    );
                }
            }
            let mut msg = BusMessage::new()
                .with_header("id", "protected-mesh")
                .with_header("command", "probe.echo")
                .with_body("private payload");
            let result = super::route_local(
                &state,
                "recipient",
                &mut msg,
                &caller,
                Some("bridge-beta"),
                "192.0.2.2".parse().unwrap(),
                Some("desktop"),
                Some("epoch-1"),
                true,
                None,
            )
            .await;
            assert_eq!(result.outcome, super::ObserveOutcome::Delivered);
            assert_eq!(result.traffic_class.protected(), admitted);
            let wire = target_rx.recv().await.unwrap();
            let (tap, mut tapped) = mpsc::channel(4);
            let taps = Arc::new(RwLock::new(vec![tap]));
            super::broadcast_tap(&taps, &wire, None, result.traffic_class).await;
            assert_eq!(tapped.try_recv().is_err(), admitted);
            let response_class = state
                .pending_responses
                .response_class(msg.get("id").unwrap(), false)
                .await;
            assert_eq!(response_class.protected(), admitted);
        }
    }

    #[tokio::test]
    async fn reload_while_delivery_waits_cannot_stamp_old_authority() {
        let state = mesh_delivery_test_state().await;
        let (caller, _caller_rx) = mpsc::channel(4);
        let (target, mut target_rx) = mpsc::channel(4);
        {
            let mut registry = state.registry.write().await;
            registry.insert(
                "bridge-beta".into(),
                super::ServiceEntry {
                    origin: super::Origin::Client,
                    commands: Default::default(),
                    protected_responses: Default::default(),
                    traffic_class: super::TrafficClass::Legacy,
                    tx: caller.clone(),
                    info: Default::default(),
                    attachment: None,
                },
            );
            registry.insert(
                "desktop".into(),
                super::ServiceEntry {
                    origin: super::Origin::Client,
                    commands: Default::default(),
                    protected_responses: Default::default(),
                    traffic_class: super::TrafficClass::Legacy,
                    tx: target,
                    info: Default::default(),
                    attachment: None,
                },
            );
        }
        let pending_guard = state.pending_responses.map.write().await;
        let mut request = BusMessage::new()
            .with_header("id", "original")
            .with_header("broker_origin", "mesh");
        let source = "192.0.2.2".parse().unwrap();
        assert_eq!(
            super::admitted_delivery_peer(&state, source),
            Some("beta".into()),
            "the old authority must permit the stamp before the reload"
        );
        let next_id = state.pending_responses.next_id.load(Ordering::Relaxed);
        let route = super::route_local(
            &state,
            "desktop",
            &mut request,
            &caller,
            Some("bridge-beta"),
            source,
            Some("desktopctl"),
            Some("epoch-1"),
            false,
            None,
        );
        tokio::pin!(route);
        // Poll directly to the held pending lock. Registry ownership is no
        // longer a wait signal: M1 deliberately releases it before this await.
        assert!(futures_util::poll!(&mut route).is_pending());
        assert_eq!(
            state.pending_responses.next_id.load(Ordering::Relaxed),
            next_id + 1
        );
        assert!(state.registry.try_write().is_ok());
        assert!(target_rx.try_recv().is_err());
        tokio::time::timeout(
            Duration::from_secs(3),
            apply_inventory_reload(&state, revoked_delivery_posture(&state)),
        )
        .await
        .unwrap();
        drop(pending_guard);
        let result = tokio::time::timeout(Duration::from_secs(3), route)
            .await
            .unwrap();
        assert_eq!(result.outcome, super::ObserveOutcome::Delivered);
        let delivered = bus_mod::parse(&target_rx.try_recv().unwrap()).unwrap();
        assert_eq!(delivered.get("broker_peer"), None);
        assert_eq!(delivered.get("broker_service"), None);
        assert_eq!(delivered.get("broker_connection"), None);
    }

    #[test]
    fn reserved_mesh_identity_is_stripped_case_insensitively() {
        let mut msg = BusMessage::new();
        for name in [
            "broker_peer",
            "BROKER_PEER",
            "broker_service",
            "Broker_Service",
            "mesh_from",
            "Mesh_From",
            "broker_connection",
            "Broker_Connection",
            "broker_protected",
            "Broker_Protected",
        ] {
            msg.headers.insert(name.into(), "forged".into());
        }
        super::stamp_broker_origin(&mut msg, super::BrokerOrigin::Local);
        assert_eq!(msg.headers.len(), 1);
        assert_eq!(msg.get("broker_origin"), Some("local"));
    }

    #[tokio::test]
    async fn pending_reply_requires_exact_recipient_connection() {
        let table = PendingResponseTable::new();
        let (caller, _caller_rx) = mpsc::channel(4);
        let (recipient, _recipient_rx) = mpsc::channel(4);
        let (replacement, _replacement_rx) = mpsc::channel(4);
        let mut message = BusMessage::new().with_header("id", "original");
        let id = table
            .register(&mut message, &caller, Some("caller"), &recipient)
            .await
            .unwrap();
        assert!(table.take_response(&id, &caller).await.is_none());
        assert!(table.take_response(&id, &replacement).await.is_none());
        let accepted = table.take_response(&id, &recipient.clone()).await.unwrap();
        assert_eq!(accepted.caller_id, "original");
        assert!(table.take_response(&id, &recipient).await.is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn forged_wire_response_cannot_consume_another_services_request() {
        let url = spawn_broker().await.expect("live broker required");
        let (mut caller, mut caller_rx) = raw_connect(&url).await;
        let (mut owner, mut owner_rx) = raw_connect(&url).await;
        let (mut intruder, mut intruder_rx) = raw_connect(&url).await;
        raw_register(&mut owner, &mut owner_rx, "clipboard").await;
        raw_register(&mut intruder, &mut intruder_rx, "intruder").await;
        let request = BusMessage::new()
            .with_header("to", "clipboard")
            .with_header("command", "desktop.capabilities")
            .with_header("id", "caller-id");
        caller
            .send(WsMessage::Text(request.to_wire().into()))
            .await
            .unwrap();
        let frame = tokio::time::timeout(Duration::from_secs(3), owner_rx.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let WsMessage::Text(text) = frame else {
            panic!("expected routed request")
        };
        let routed = bus_mod::parse(&text).unwrap();
        let response = BusMessage::new()
            .with_header("type", "response")
            .with_header("id", routed.get("id").unwrap())
            .with_header("rc", "0");
        intruder
            .send(WsMessage::Text(response.to_wire().into()))
            .await
            .unwrap();
        // An ordered ping proves the forged response was processed first.
        let barrier = raw_call(
            &mut intruder,
            &mut intruder_rx,
            BusMessage::new()
                .with_header("to", "noded")
                .with_header("command", "noded.ping")
                .with_header("id", "barrier"),
            "barrier",
        )
        .await;
        assert_eq!(barrier.get("rc"), Some("0"));
        assert!(
            tokio::time::timeout(Duration::from_millis(50), caller_rx.next())
                .await
                .is_err()
        );
        owner
            .send(WsMessage::Text(response.to_wire().into()))
            .await
            .unwrap();
        let frame = tokio::time::timeout(Duration::from_secs(3), caller_rx.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let WsMessage::Text(text) = frame else {
            panic!("expected legitimate reply")
        };
        let reply = bus_mod::parse(&text).unwrap();
        assert_eq!(reply.get("id"), Some("caller-id"));
        assert_eq!(reply.get("from"), Some("clipboard"));
    }

    /// SPEC 12 §15.5 wire-trust regression — a peer "alice" sending
    /// `from: webd` to maild's reserved address must NOT reach maild
    /// with a spoofed identity. The receiving connection (acting as
    /// maild) checks the `from` header to assert it matches the
    /// authenticated origin ("alice"), not the spoofed value ("webd").
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn routed_from_is_canonicalised_to_authenticated_peer_id() {
        let Some(url) = spawn_broker().await else {
            return;
        };

        // Peer A: registers as "alice".
        let (mut s_alice, mut r_alice) = raw_connect(&url).await;
        raw_register(&mut s_alice, &mut r_alice, "alice").await;

        // Peer B: registers as "maild" so it is reachable by name and
        // can observe incoming routed messages.
        let (mut s_maild, mut r_maild) = raw_connect(&url).await;
        raw_register(&mut s_maild, &mut r_maild, "maild").await;

        // Alice tries to impersonate webd to maild.
        let mut spoof = BusMessage::new();
        spoof.set("from", "webd");
        spoof.set("to", "maild");
        spoof.set("command", "maild.props.watch");
        spoof.set("id", "spoof-1");
        spoof.set("type", "request");
        spoof.set("namespace", "accounts");

        s_alice
            .send(WsMessage::Text(spoof.to_wire().into()))
            .await
            .expect("alice send");

        // maild observes the routed inbound. Expect `from: alice`,
        // never `from: webd`. Match the inbound by `command` +
        // `namespace` rather than the caller's original `id`: the
        // broker rewrites `id` to `noded-<n>` on the forward leg (and
        // restores the caller's id on the response leg) to keep
        // multiple anonymous callers' requests from colliding on the
        // pending-response table — see `PendingResponseTable`.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let frame = tokio::time::timeout(remaining, r_maild.next())
                .await
                .expect("inbound timeout at maild");
            let text = match frame {
                Some(Ok(WsMessage::Text(t))) => t.to_string(),
                Some(Ok(_)) => continue,
                Some(Err(e)) => panic!("ws error: {e}"),
                None => panic!("stream closed before inbound"),
            };
            let parsed = match bus_mod::parse(&text) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if parsed.get("command") != Some("maild.props.watch")
                || parsed.get("namespace") != Some("accounts")
            {
                continue;
            }
            assert_eq!(
                parsed.get("from"),
                Some("alice"),
                "spoofed from=webd must be rewritten to authenticated identity",
            );
            assert_eq!(
                parsed.get("broker_origin"),
                Some("mesh"),
                "TCP loopback must never receive the local origin marker",
            );
            // Belt-and-braces: pin the broker-rewrite format directly.
            // The wire id on the forward leg must be `noded-<n>`; the
            // caller's original id (`spoof-1`) is restored only on the
            // response leg. Checking `starts_with("noded-")` is a
            // stronger assertion than `assert_ne!(.., "spoof-1")` —
            // the latter would silently pass if the rewrite produced
            // any other distinct id (e.g. accidentally dropped, set
            // to empty, etc).
            let observed_id = parsed.get("id").expect("forwarded id");
            assert!(
                observed_id.starts_with("noded-"),
                "forwarded id must be broker-rewritten as `noded-<n>`, got {observed_id:?}",
            );
            return;
        }
    }

    /// C10c-pre rev-2 MAJOR — the Bus-address spelling of `to: noded`
    /// (`to: noded.<node>.bus`) is a valid alias for the plain
    /// `to: noded` and MUST also bypass `from`-canonicalisation so
    /// `noded.register` can read the requested name from the wire
    /// header. Without the fix, anonymous registration via this
    /// spelling lost the requested name and registered as "" or
    /// failed; registered connections re-registering under a new
    /// alias had their wire `from` overwritten with the current
    /// registration. This test pins both spellings.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn noded_register_works_via_bus_address_spelling() {
        let Some(url) = spawn_broker().await else {
            return;
        };

        // Anonymous connection issues noded.register via the
        // Bus-address spelling rather than the plain `to: noded`.
        let (mut sink, mut stream) = raw_connect(&url).await;
        let id = "reg-bus-1";
        let req = BusMessage::new()
            .with_header("command", "noded.register")
            .with_header("from", "newcomer")
            .with_header("to", "noded.test-node.bus")
            .with_header("type", "request")
            .with_header("id", id);
        let resp = raw_call(&mut sink, &mut stream, req, id).await;
        assert_eq!(
            resp.get("rc"),
            Some("0"),
            "Bus-address noded.register failed: {:?}",
            resp.get("error"),
        );
        assert!(
            resp.body.contains(r#""registered": "newcomer""#),
            "registration did not echo the requested name: body={}",
            resp.body,
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn noded_register_rejects_names_outside_spec_10_grammar() {
        let Some(url) = spawn_broker().await else {
            return;
        };
        let (mut sink, mut stream) = raw_connect(&url).await;
        let id = "invalid-reg-1";
        let request = BusMessage::new()
            .with_header("command", "noded.register")
            .with_header("from", "Invalid_Name")
            .with_header("to", "noded")
            .with_header("type", "request")
            .with_header("id", id);
        let response = raw_call(&mut sink, &mut stream, request, id).await;
        assert_eq!(response.get("rc"), Some("10"));
        assert_eq!(
            response.get("error"),
            Some("noded.register 'from' must match ^[a-z][a-z0-9-]{1,30}$")
        );
        assert!(
            response.body.is_empty(),
            "a grammar refusal must not carry a structured rejection body: {}",
            response.body
        );

        raw_register(&mut sink, &mut stream, "valid-after-refusal").await;
    }

    /// A genuine different-channel collision is the only register refusal
    /// that carries the structured v1 rejection body, so a client can
    /// classify `NAME_TAKEN` without matching diagnostic text. Non-collision
    /// refusals (reserved names here; grammar above) keep their legacy
    /// shapes and must never carry that body. The same live broker also
    /// pins the real native client decoder: a `NodedClient` collision
    /// classifies `NameTaken` and a reserved-name refusal classifies
    /// `Unknown`, straight from the broker's actual reply.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn noded_register_collision_sends_structured_rejection_body() {
        let url = spawn_broker().await.expect("live broker required");
        let (mut s_owner, mut r_owner) = raw_connect(&url).await;
        raw_register(&mut s_owner, &mut r_owner, "contested").await;

        let (mut s_second, mut r_second) = raw_connect(&url).await;
        let id = "collision-1";
        let request = BusMessage::new()
            .with_header("command", "noded.register")
            .with_header("from", "contested")
            .with_header("to", "noded")
            .with_header("type", "request")
            .with_header("id", id);
        let response = raw_call(&mut s_second, &mut r_second, request, id).await;
        assert_eq!(response.get("rc"), Some("10"));
        assert_eq!(
            response.get("error"),
            Some("service name 'contested' is already registered")
        );
        let body: serde_json::Value =
            serde_json::from_str(&response.body).expect("structured rejection body");
        assert_eq!(body["schema"], bus::REGISTRATION_REJECTION_SCHEMA);
        assert_eq!(body["error_code"], bus::REGISTRATION_REJECTION_NAME_TAKEN);
        assert_eq!(
            body["message"],
            "service name 'contested' is already registered"
        );

        // A reserved-name refusal on the same connection is a different
        // refusal class: rc 10 but no rejection schema to misread.
        let reserved_id = "reserved-1";
        let reserved = BusMessage::new()
            .with_header("command", "noded.register")
            .with_header("from", "noded")
            .with_header("to", "noded")
            .with_header("type", "request")
            .with_header("id", reserved_id);
        let response = raw_call(&mut s_second, &mut r_second, reserved, reserved_id).await;
        assert_eq!(response.get("rc"), Some("10"));
        assert!(
            !response.body.contains("registration-rejection"),
            "a non-collision refusal must not carry the rejection schema: {}",
            response.body
        );

        // The real native register decoder against the live broker: a
        // duplicate register classifies NameTaken from the actual body.
        let collision = match bus::native_client::NodedClient::connect("contested", &url).await {
            Ok(_) => panic!("duplicate registration must fail"),
            Err(error) => error,
        };
        let rejection = bus::native_client::NodedClient::registration_rejection_typed(&collision)
            .expect("a real broker collision is a typed rejection");
        assert_eq!(rejection.kind(), bus::RegistrationRejectionKind::NameTaken);
        assert_eq!(rejection.rc, 10);

        // And a reserved-name refusal through the same decoder is Unknown:
        // it carries a body but no rejection schema.
        let reserved = match bus::native_client::NodedClient::connect("noded", &url).await {
            Ok(_) => panic!("the broker name is reserved"),
            Err(error) => error,
        };
        let rejection = bus::native_client::NodedClient::registration_rejection_typed(&reserved)
            .expect("a reserved-name refusal is a typed rejection");
        assert_eq!(rejection.kind(), bus::RegistrationRejectionKind::Unknown);

        // The collision left this connection's identity untouched, so a
        // fresh name still registers.
        raw_register(&mut s_second, &mut r_second, "contested-2").await;
    }

    /// Consumers treat `from: noded` as the broker (comp's port gates
    /// props.changed publishing on its topic notices), so a client that could
    /// register `noded` could impersonate it. The name and the `noded-`
    /// namespace are refused like session-shaped names, a refused connection's
    /// routed `from` is never `noded`, and a prior registration survives.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn noded_register_refuses_broker_name() {
        let Some(url) = spawn_broker().await else {
            return;
        };
        let (mut s_recv, mut r_recv) = raw_connect(&url).await;
        raw_register(&mut s_recv, &mut r_recv, "receiver").await;

        // `anon` never holds a name; `held` is registered before its attempt.
        let (mut s_anon, mut r_anon) = raw_connect(&url).await;
        let (mut s_held, mut r_held) = raw_connect(&url).await;
        raw_register(&mut s_held, &mut r_held, "held-name").await;

        for (sink, stream, who) in [
            (&mut s_anon, &mut r_anon, "anon"),
            (&mut s_held, &mut r_held, "held"),
        ] {
            for name in [
                "noded",
                "noded-7",
                "noded-anything",
                "log",
                "log-observe-123",
                "anon-x",
                "bridge-example",
                "mon",
                "svc-1",
                "svc-overflow",
            ] {
                let id = format!("reserved-{who}-{name}");
                let request = BusMessage::new()
                    .with_header("command", "noded.register")
                    .with_header("from", name)
                    .with_header("to", "noded")
                    .with_header("type", "request")
                    .with_header("id", &id);
                let response = raw_call(sink, stream, request, &id).await;
                assert_eq!(response.get("rc"), Some("10"), "{who} took {name}");
                assert_eq!(response.get("error"), Some("reserved_name"), "{who} {name}");
                // A refusal names its command, as a mesh link needs it to.
                assert_eq!(response.command_name(), Some("noded.register"));
            }
        }

        // Neighbouring names are still ordinary service names.
        let (mut s_near, mut r_near) = raw_connect(&url).await;
        raw_register(&mut s_near, &mut r_near, "noded2").await;
        raw_register(&mut s_near, &mut r_near, "my-noded").await;
        raw_register(&mut s_near, &mut r_near, "t0-x").await;
        raw_register(&mut s_near, &mut r_near, "c0-x").await;

        for (sink, expected, tag) in [
            (&mut s_anon, None, "anon"),
            (&mut s_held, Some("held-name"), "held"),
        ] {
            let claim = BusMessage::new()
                .with_header("command", "receiver.probe")
                .with_header("from", "noded")
                .with_header("to", "receiver")
                .with_header("type", "request")
                .with_header("id", "claim")
                .with_header("tag", tag);
            sink.send(WsMessage::Text(claim.to_wire().into()))
                .await
                .expect("send claim");
            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            loop {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                let frame = tokio::time::timeout(remaining, r_recv.next())
                    .await
                    .expect("inbound timeout at receiver");
                let text = match frame {
                    Some(Ok(WsMessage::Text(t))) => t.to_string(),
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => panic!("ws error: {e}"),
                    None => panic!("stream closed before inbound"),
                };
                let Ok(parsed) = bus_mod::parse(&text) else {
                    continue;
                };
                if parsed.get("command") != Some("receiver.probe") || parsed.get("tag") != Some(tag)
                {
                    continue;
                }
                assert_eq!(parsed.get("from"), expected, "{tag} routed as the broker");
                break;
            }
        }
    }

    #[test]
    fn reserved_broker_name_covers_the_broker_namespace_only() {
        for name in ["noded", "noded-", "noded-1", "noded-x"] {
            assert!(super::reserved_broker_name(name), "{name}");
        }
        for name in ["noded2", "nodedx", "my-noded", "mix-noded-1", "node"] {
            assert!(!super::reserved_broker_name(name), "{name}");
        }
    }

    #[derive(Clone, Default)]
    struct RegistrationLogs(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for RegistrationLogs {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn legacy_cgroup_layouts_warn_once_without_binding() {
        if log_capture_subprocess("legacy_cgroup_layouts_warn_once_without_binding") {
            return;
        }
        let capture = RegistrationLogs::default();
        let writer = capture.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let system_unit = "/system.slice/system-noded.slice/noded@5.service";
        let legacy = format!("1:name=systemd:{system_unit}\n2:memory:{system_unit}\n");
        let hybrid = format!("0::/\n{legacy}");
        let hybrid_init = format!("0::/init.scope\n{legacy}");
        for (text, reason) in [
            (legacy.as_str(), "cgroup v1 has no unified entry"),
            (
                &hybrid,
                "hybrid cgroup layout puts noded at the unified root",
            ),
            (
                &hybrid_init,
                "hybrid cgroup layout has no matching unified noded unit",
            ),
        ] {
            let names = super::unit_names::UnitNames::from_cgroups(text);
            assert!(!names.active());
            assert!(names.required_instance("secret").is_none());
            let mut output = capture.0.lock().unwrap();
            let logs = std::str::from_utf8(&output).unwrap();
            assert_eq!(logs.lines().count(), 1, "{logs}");
            assert!(logs.contains("secret and portald-secrets are unprotected"));
            assert!(logs.contains(reason));
            output.clear();
        }
        let names =
            super::unit_names::UnitNames::from_cgroups(&format!("0::{system_unit}\n{legacy}"));
        assert!(names.active());
        let names = super::unit_names::UnitNames::from_cgroups("0::/\n1:name=systemd:/\n");
        assert!(!names.active());
        assert!(capture.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn unix_websocket_keeps_the_pidfd_for_bound_registration() {
        let mut state = mesh_delivery_test_state().await;
        state.unit_names = super::unit_names::UnitNames::for_test("5");
        // CBC runs outside the service unit. Supply only the peer cgroup
        // path so registration still requires the real connector's pidfd.
        state.unit_names.peer_cgroup_fixture =
            Some("/system.slice/system-secret.slice/secret@5.service");

        let root = std::env::temp_dir().join(format!("noded-pidfd-{:016x}", rand::random::<u64>()));
        let (listener, guard) = crate::native_ingress::bind(&root.join("bus.sock"))
            .await
            .unwrap();
        let endpoint = format!("unix://{}", guard.endpoint().display());
        let app = axum::Router::new()
            .route("/ws", axum::routing::get(super::unix_ws_handler))
            .with_state(state);
        let server = tokio::spawn(async move {
            let _guard = guard;
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<crate::native_ingress::UnixPeer>(),
            )
            .await
            .unwrap();
        });
        let (mut sink, mut stream) = raw_connect(&endpoint).await;
        let request = BusMessage::new()
            .with_header("command", "noded.register")
            .with_header("from", "secret")
            .with_header("to", "noded")
            .with_header("type", "request")
            .with_header("id", "register");
        let reply = raw_call(&mut sink, &mut stream, request, "register").await;
        server.abort();
        assert!(server.await.unwrap_err().is_cancelled());
        std::fs::remove_dir(root).unwrap();
        assert_eq!(reply.rc(), Some(0), "{reply:?}");
    }

    #[tokio::test]
    async fn unit_binding_precedes_collisions_and_preserves_both_names() {
        use bus::native_session::{PeerContext, TransportIdentity};
        if log_capture_subprocess("unit_binding_precedes_collisions_and_preserves_both_names") {
            return;
        }
        let capture = RegistrationLogs::default();
        let writer = capture.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let mut state = mesh_delivery_test_state().await;
        let (holder, mut held) = mpsc::channel(8);
        let mut current = None;
        let register = |name: &str| {
            BusMessage::new()
                .with_header("command", "noded.register")
                .with_header("from", name)
                .with_body(r#"{"pid":1,"binary":"never logged"}"#)
        };
        // Seed a holder on an unbound broker, then test the same registry
        // under binding, including a same-channel refresh.
        for active in [false, true] {
            if active {
                state.unit_names = super::unit_names::UnitNames::for_test("5");
            }
            for request in [
                register("secret"),
                BusMessage::new().with_header("command", "noded.info"),
            ] {
                super::handle_noded_command(
                    &request,
                    &holder,
                    &state,
                    &mut current,
                    "probe-test",
                    &state.peer_context,
                    &mut super::ObserveOutcome::BrokerHandled,
                )
                .await;
                let reply = bus::parse(&held.recv().await.unwrap()).unwrap();
                if request.command_name() == Some("noded.info") {
                    let info: serde_json::Value = serde_json::from_str(&reply.body).unwrap();
                    assert_eq!(info["meta"]["unit_name_binding"], active);
                } else if active {
                    assert_eq!(reply.get("error"), Some("unit_required"));
                } else {
                    assert_eq!(reply.rc(), Some(0));
                }
            }
        }
        for transport in [
            state.peer_context.transport.clone(),
            Some(TransportIdentity::MeshTls {
                member: "beta".into(),
                tls_key: [2; 32],
                d2_key: [3; 32],
                epoch: 1,
                revision: 0,
                source: "192.0.2.2:1234".parse().unwrap(),
            }),
            Some(TransportIdentity::LegacyTcp {
                source_ip: "127.0.0.1".parse().unwrap(),
            }),
            Some(TransportIdentity::LocalUnix {
                uid: 0,
                gid: 0,
                peer_pid: std::process::id(),
            }),
        ] {
            let peer = PeerContext {
                transport,
                ..Default::default()
            };
            let (tx, mut rx) = mpsc::channel(8);
            let mut prior = None;
            for name in ["portald-secrets", "portald", "secret", "portald-secrets"] {
                super::handle_noded_command(
                    &register(name),
                    &tx,
                    &state,
                    &mut prior,
                    "probe-test",
                    &peer,
                    &mut super::ObserveOutcome::BrokerHandled,
                )
                .await;
                let reply = bus::parse(&rx.recv().await.unwrap()).unwrap();
                if name == "portald" {
                    assert_eq!(reply.rc(), Some(0));
                } else {
                    assert_eq!(reply.rc(), Some(10));
                    assert_eq!(reply.get("error"), Some("unit_required"));
                    assert_eq!(reply.body, r#"{"error":"unit_required"}"#);
                }
            }
            assert_eq!(prior.as_deref(), Some("portald"));
            let mut reg = state.registry.write().await;
            assert!(reg["secret"].same_channel(&holder));
            assert!(reg["portald"].same_channel(&tx));
            assert!(!reg.contains_key("portald-secrets"));
            reg.remove("portald");
        }
        let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
        assert!(logs.contains("unit_required"));
        assert!(!logs.contains("never logged"));
    }

    #[tokio::test]
    async fn configured_name_owners_gate_every_registration_without_mutation() {
        use bus::native_session::{PeerContext, PeerIdentity};
        let mut state = mesh_delivery_test_state().await;
        state.name_owners = Arc::new(HashMap::from([("maild".into(), 1234)]));
        for (uid, name, accepted) in [
            (Some(1234), "maild", true),
            (Some(0), "maild", true),
            (Some(1235), "maild", false),
            (None, "maild", false),
            (Some(1235), "other", true),
        ] {
            let peer = PeerContext {
                identity: uid.map_or(PeerIdentity::Unauthenticated, |uid| {
                    PeerIdentity::UnixPeer { uid, pid: 77 }
                }),
                ..Default::default()
            };
            let (tx, mut rx) = mpsc::channel(16);
            let mut prior = None;
            for target in [name, "prior", name, name] {
                let request = BusMessage::new()
                    .with_header("command", "noded.register")
                    .with_header("from", target)
                    .with_body("secret payload");
                super::handle_noded_command(
                    &request,
                    &tx,
                    &state,
                    &mut prior,
                    "probe-test",
                    &peer,
                    &mut super::ObserveOutcome::BrokerHandled,
                )
                .await;
                let response = bus::parse(&rx.recv().await.unwrap()).unwrap();
                if target == name {
                    assert_eq!(response.get("rc"), Some(if accepted { "0" } else { "10" }));
                    if !accepted {
                        assert_eq!(response.get("error"), Some("reserved_name"));
                    }
                }
            }
            assert_eq!(
                prior.as_deref(),
                Some(if accepted { name } else { "prior" })
            );
            let reg = state.registry.read().await;
            assert_eq!(reg.contains_key("prior"), !accepted || name == "prior");
            assert_eq!(reg.contains_key(name), accepted);
            drop(reg);
            state.registry.write().await.clear();
        }
        let peer = PeerContext::default();
        assert!(super::name_owner_refusal(&HashMap::new(), "maild", &peer).is_none());
        let mut network = config::node::NodedConfig::default();
        network
            .name_owners
            .insert("maild".into(), "mixviu-no-such-account-7296".into());
        assert!(
            super::resolve_name_owners(Some(&network))
                .unwrap_err()
                .to_string()
                .contains("mixviu-no-such-account-7296")
        );
        network.name_owners.insert("maild".into(), "root".into());
        assert_eq!(
            super::resolve_name_owners(Some(&network)).unwrap()["maild"],
            0
        );
        let peer = PeerContext {
            identity: PeerIdentity::UnixPeer { uid: 1235, pid: 77 },
            ..Default::default()
        };
        let refusal = super::name_owner_refusal(&state.name_owners, "maild", &peer).unwrap();
        assert_eq!(
            serde_json::to_value(refusal).unwrap(),
            serde_json::json!({
                "name": "maild", "uid": 1235, "pid": 77, "transport": "unix"
            })
        );
    }

    #[tokio::test]
    async fn task_registration_origins_and_mesh_reservations() {
        use super::{
            Origin,
            task_identity::{TaskIdentities, Token},
        };
        let capture = RegistrationLogs::default();
        let writer = capture.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let mut state = mesh_delivery_test_state().await;
        let logger = Token::new();
        let monitor = Token::new();
        state.task_identities = TaskIdentities {
            logger: Some(logger.clone()),
            monitor: Some(monitor.clone()),
        };
        for (name, token, expected) in [
            ("log", Some(&logger), Some(Origin::Logger)),
            ("log-observe-123", Some(&logger), Some(Origin::Logger)),
            ("mon", Some(&monitor), Some(Origin::Monitor)),
            ("log", Some(&monitor), None),
            ("mon", Some(&logger), None),
            ("log", None, None),
            ("mon", None, None),
            ("anon-x", Some(&logger), None),
            ("bridge-example", Some(&logger), None),
            ("bridge-beta", None, Some(Origin::Bridge)),
            ("t0-x", None, Some(Origin::Client)),
            ("c0-x", None, Some(Origin::Client)),
        ] {
            state.registry.write().await.clear();
            let (tx, mut rx) = mpsc::channel(8);
            let body = token
                .map(|t| t.registration_body())
                .unwrap_or_else(|| "{}".into());
            // A provenance type error must not quote the capability in logs.
            let mut body: serde_json::Value = serde_json::from_str(&body).unwrap();
            body["pid"] = body["broker_task_token"].clone();
            let body = body.to_string();
            let request = BusMessage::new()
                .with_header("command", "noded.register")
                .with_header("from", name)
                .with_body(&body);
            super::handle_noded_command(
                &request,
                &tx,
                &state,
                &mut None,
                "probe-test",
                &state.peer_context,
                &mut super::ObserveOutcome::BrokerHandled,
            )
            .await;
            let response = bus_mod::parse(&rx.recv().await.unwrap()).unwrap();
            assert_eq!(
                response.get("rc"),
                Some(if expected.is_some() { "0" } else { "10" }),
                "{name}"
            );
            assert_eq!(
                state.registry.read().await.get(name).map(|e| e.origin),
                expected
            );
            let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
            if let Some(token) = token {
                let secret: serde_json::Value =
                    serde_json::from_str(&token.registration_body()).unwrap();
                assert!(!logs.contains(secret["broker_task_token"].as_str().unwrap()));
            }
        }
        state.task_identities = Default::default();
        for name in [
            "log",
            "log-observe-123",
            "mon",
            "anon-x",
            "bridge-example",
            "noded",
            "noded-7",
        ] {
            let (tx, mut rx) = mpsc::channel(8);
            let request = BusMessage::new()
                .with_header("command", "noded.register")
                .with_header("from", name)
                .with_body(&logger.registration_body());
            super::handle_noded_command(
                &request,
                &tx,
                &state,
                &mut None,
                "probe-test",
                &state.peer_context,
                &mut super::ObserveOutcome::BrokerHandled,
            )
            .await;
            assert_eq!(
                bus_mod::parse(&rx.recv().await.unwrap())
                    .unwrap()
                    .get("error"),
                Some("reserved_name")
            );
        }
    }

    #[tokio::test]
    async fn admitted_bridge_cannot_forward_reserved_service_identity() {
        let state = mesh_delivery_test_state().await;
        let (caller, mut replies) = mpsc::channel(8);
        let (target, mut delivered) = mpsc::channel(8);
        for (name, tx, origin) in [
            ("bridge-beta", caller.clone(), super::Origin::Bridge),
            ("recipient", target, super::Origin::Client),
        ] {
            state.registry.write().await.insert(
                name.into(),
                super::ServiceEntry {
                    origin,
                    commands: Default::default(),
                    protected_responses: Default::default(),
                    traffic_class: super::TrafficClass::Legacy,
                    tx,
                    info: Default::default(),
                    attachment: None,
                },
            );
        }
        for name in [
            "noded",
            "noded-example",
            "log",
            "log-observe-123",
            "mon",
            "anon-x",
            "bridge-example",
        ] {
            let mut request = BusMessage::new()
                .with_header("id", "request")
                .with_header("command", "probe");
            let result = super::route_local(
                &state,
                "recipient",
                &mut request,
                &caller,
                Some("bridge-beta"),
                "192.0.2.2".parse().unwrap(),
                Some(name),
                None,
                false,
                None,
            )
            .await;
            assert_eq!(result.outcome, super::ObserveOutcome::Rejected);
            assert_eq!(
                bus_mod::parse(&replies.recv().await.unwrap())
                    .unwrap()
                    .get("error"),
                Some("reserved_name")
            );
            assert!(delivered.try_recv().is_err());
        }
        // A child session keeps its asserted service name across the admitted
        // bridge, without becoming a local trusted principal.
        let name = "c1000-aaaaaaaaaaaaaaaaaaaaaa";
        let mut request = BusMessage::new().with_header("command", "probe");
        let result = super::route_local(
            &state,
            "recipient",
            &mut request,
            &caller,
            Some("bridge-beta"),
            "192.0.2.2".parse().unwrap(),
            Some(name),
            None,
            false,
            None,
        )
        .await;
        assert_eq!(result.outcome, super::ObserveOutcome::Delivered);
        let wire = delivered.recv().await.unwrap();
        let message = bus_mod::parse(&wire).unwrap();
        assert_eq!(message.get("broker_service"), Some(name));
        assert_eq!(message.get("broker_peer"), Some("beta"));
        assert_eq!(message.get("principal"), None);
        assert!(replies.try_recv().is_err());
    }

    #[test]
    fn forwarded_session_shapes_are_not_infrastructure_names() {
        for name in [
            "t1000-aaaaaaaaaaaaaaaaaaaaaa",
            "c1000-aaaaaaaaaaaaaaaaaaaaaa",
        ] {
            assert!(super::reserved_session_name(name), "{name}");
            assert!(super::is_reserved_service_name(name), "{name}");
            assert!(!super::is_reserved_infrastructure_name(name), "{name}");
        }
    }

    #[tokio::test]
    async fn register_capabilities_never_reach_taps() {
        let (tx, mut rx) = mpsc::channel(8);
        let taps = Arc::new(RwLock::new(vec![tx]));
        for (body, valid) in [
            (
                r#"{"broker_task_token":"private-capability","binary":"example","version":"1"}"#,
                true,
            ),
            (r#"{"binary":"example","version":"1"}"#, true),
            (r#"{"broker_task_token":"private-capability" broken"#, false),
        ] {
            let request = BusMessage::new()
                .with_header("command", "noded.register")
                .with_body(body);
            super::broadcast_tap(&taps, &request.to_wire(), None, super::TrafficClass::Legacy)
                .await;
            let wire = rx.recv().await.unwrap();
            assert!(!wire.contains("private-capability"));
            let body = bus_mod::parse(&wire).unwrap().body;
            if valid {
                let value: serde_json::Value = serde_json::from_str(&body).unwrap();
                assert_eq!(value["binary"], "example");
                assert_eq!(value["version"], "1");
                assert!(value.get("broker_task_token").is_none());
            } else {
                assert!(body.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn bridge_registration_requires_authenticated_current_mesh_transport() {
        use bus::native_session::{PeerContext, TransportIdentity};
        let state = mesh_delivery_test_state().await;
        let admitted = state.peer_context.clone();
        let mut cases = vec![(admitted.clone(), true)];
        for address in ["192.0.2.2", "192.0.2.99"] {
            cases.push((
                PeerContext {
                    address: Some(format!("{address}:1234").parse().unwrap()),
                    transport: Some(TransportIdentity::LegacyTcp {
                        source_ip: address.parse().unwrap(),
                    }),
                    ..Default::default()
                },
                false,
            ));
        }
        for transport in [
            None,
            Some(TransportIdentity::LocalUnix {
                uid: 0,
                gid: 0,
                peer_pid: 1,
            }),
            Some(TransportIdentity::LegacyTcp {
                source_ip: "192.0.2.2".parse().unwrap(),
            }),
        ] {
            let mut connection = admitted.clone();
            connection.transport = transport;
            cases.push((connection, false));
        }
        let mut mismatch = admitted.clone();
        if let Some(TransportIdentity::Mesh { admission, .. }) = &mut mismatch.transport {
            admission.admitted_node = Some("gamma".into());
        }
        cases.push((mismatch, false));
        for (connection, accepted) in cases {
            state.registry.write().await.clear();
            let (tx, mut rx) = mpsc::channel(8);
            let request = BusMessage::new()
                .with_header("command", "noded.register")
                .with_header("from", "bridge-beta");
            super::handle_noded_command(
                &request,
                &tx,
                &state,
                &mut None,
                "probe",
                &connection,
                &mut super::ObserveOutcome::BrokerHandled,
            )
            .await;
            let response = bus_mod::parse(&rx.recv().await.unwrap()).unwrap();
            assert_eq!(response.get("rc"), Some(if accepted { "0" } else { "10" }));
            if accepted {
                assert_eq!(
                    state.registry.read().await["bridge-beta"].origin,
                    super::Origin::Bridge
                );
            } else {
                assert_eq!(response.body, r#"{"error":"reserved_name"}"#);
                assert!(state.registry.read().await.is_empty());
            }
        }
        state
            .authority
            .store(Arc::new(crate::routing::RoutingAuthority::new(
                reload_posture(2, vec![]),
                "alpha",
                "127.0.0.1",
                DEFAULT_NODED_PORT,
                &[],
            )));
        assert!(super::authenticated_registration_peer(&state, &admitted).is_none());
    }

    /// Anonymous connections must NOT be able to set ANY `from`
    /// header on routed traffic — the canonicaliser strips it
    /// entirely so the receiving service sees `from` absent and
    /// resolves `PeerIdentity::service_name` to `None`. This is the
    /// guard that lets C10c's `<svc>.props.watch` reject anonymous
    /// callers before reaching the granter.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn routed_from_is_stripped_for_anonymous_peer() {
        let Some(url) = spawn_broker().await else {
            return;
        };

        // Peer A: NEVER calls noded.register.
        let (mut s_anon, _r_anon) = raw_connect(&url).await;

        // Peer B: registers as "maild".
        let (mut s_maild, mut r_maild) = raw_connect(&url).await;
        raw_register(&mut s_maild, &mut r_maild, "maild").await;

        let mut spoof = BusMessage::new();
        spoof.set("from", "webd");
        spoof.set("to", "maild");
        spoof.set("command", "maild.props.watch");
        spoof.set("id", "anon-spoof-1");
        spoof.set("type", "request");
        spoof.set("namespace", "accounts");

        s_anon
            .send(WsMessage::Text(spoof.to_wire().into()))
            .await
            .expect("anon send");

        // Match by command + namespace, not the caller's `id`: the
        // broker rewrites `id` on the forward leg to avoid the
        // pending-response collision across multiple anonymous callers
        // (see `PendingResponseTable`).
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let frame = tokio::time::timeout(remaining, r_maild.next())
                .await
                .expect("inbound timeout at maild");
            let text = match frame {
                Some(Ok(WsMessage::Text(t))) => t.to_string(),
                Some(Ok(_)) => continue,
                Some(Err(e)) => panic!("ws error: {e}"),
                None => panic!("stream closed before inbound"),
            };
            let parsed = match bus_mod::parse(&text) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if parsed.get("command") != Some("maild.props.watch")
                || parsed.get("namespace") != Some("accounts")
            {
                continue;
            }
            assert_eq!(
                parsed.get("from"),
                None,
                "anonymous peer's spoofed from must be stripped entirely",
            );
            // Pin the broker-rewrite format directly (see the
            // `routed_from_is_canonicalised_to_authenticated_peer_id`
            // test for the rationale — `assert_ne!` would silently
            // pass on a dropped or empty id).
            let observed_id = parsed.get("id").expect("forwarded id");
            assert!(
                observed_id.starts_with("noded-"),
                "forwarded id must be broker-rewritten as `noded-<n>`, got {observed_id:?}",
            );
            return;
        }
    }
}
