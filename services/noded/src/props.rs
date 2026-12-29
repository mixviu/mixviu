// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! SPEC 07 §2 property surface for noded (L1 conformance).
//!
//! Exposes config, lifecycle, services, and topics as a uniform
//! `PropTree`. Wired into the broker dispatch via `handle_props_command`.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use props::{PropDescribe, PropPath, PropTree, PropType, PropValue, tree::build_snapshot};
use serde_json::Value as Json;
use tokio::sync::{Mutex, mpsc};
use tokio::time::Instant;

use crate::subscription::SubscriptionBroker;

#[path = "props/activity.rs"]
mod activity;

/// The roster leaf. Each of its notices carries `reregistered`.
const REGISTERED: &str = "services.registered";

/// SPEC 07 §7.1 — at most 10 events per second per path.
const CHANGE_CAP_INTERVAL: Duration = Duration::from_millis(100);

/// SPEC 07 §7.1 — `world.<daemon>` retained republishes capped at 1 Hz.
const WORLD_REPUBLISH_MIN: Duration = Duration::from_millis(1000);

/// Topic carrying noded property change events (SPEC 07 §3).
pub const PROPS_CHANGED_TOPIC: &str = "noded.props.changed";

/// Retained topic carrying the full noded property snapshot (SPEC 07 §3 L3).
pub const WORLD_NODED_TOPIC: &str = "world.noded";

/// Snapshot data the props tree reads from. Captured at construction
/// time so the trait impl can be `&self` without holding async locks.
///
/// For L1 the impl rebuilds the snapshot per `props.get` from a fresh
/// `NodedPropsSource::collect` call. L2/L3 will cache + invalidate on
/// `props.changed` events.
pub struct NodedPropsSnapshot {
    pub bind: String,
    pub node_name: String,
    pub log_level: String,
    pub started_at: String,
    pub uptime_s: u64,
    pub services_registered: Vec<String>,
    /// Each registered name's `noded.registration_id`, else the attachment a
    /// session's name was installed under (empty for an entry that neither
    /// registered nor attached), read under the same registry lock as
    /// `services_registered`. Never part of the property tree: a
    /// `services.registered` notice says which names changed id
    /// (`reregistered`) and never the ids themselves.
    pub(crate) registration_ids: BTreeMap<String, String>,
    pub topics_active: u64,
    pub topics_snapshot_bytes: u64,
    pub(crate) activity: activity::Reading,
}

impl NodedPropsSnapshot {
    pub fn snapshot_value(&self) -> PropValue {
        let mut snapshot = self.base_snapshot_value();
        insert_activity(&mut snapshot, self.activity);
        snapshot
    }

    fn base_snapshot_value(&self) -> PropValue {
        build_snapshot([
            (
                PropPath::new("config.bind").unwrap(),
                PropValue::from(self.bind.clone()),
            ),
            (
                PropPath::new("config.node_name").unwrap(),
                PropValue::from(self.node_name.clone()),
            ),
            (
                PropPath::new("config.log_level").unwrap(),
                PropValue::from(self.log_level.clone()),
            ),
            (
                PropPath::new("lifecycle.started_at").unwrap(),
                PropValue::from(self.started_at.clone()),
            ),
            (
                PropPath::new("lifecycle.uptime_s").unwrap(),
                PropValue::from(self.uptime_s),
            ),
            (
                PropPath::new("lifecycle.health").unwrap(),
                PropValue::from("ok"),
            ),
            (
                PropPath::new("lifecycle.props_level").unwrap(),
                PropValue::from("L3"),
            ),
            (
                PropPath::new("services.registered").unwrap(),
                PropValue::List(
                    self.services_registered
                        .iter()
                        .map(|s| PropValue::from(s.clone()))
                        .collect(),
                ),
            ),
            (
                PropPath::new("services.count").unwrap(),
                PropValue::from(self.services_registered.len() as u64),
            ),
            (
                PropPath::new("topics.active").unwrap(),
                PropValue::from(self.topics_active),
            ),
            (
                PropPath::new("topics.snapshot_bytes").unwrap(),
                PropValue::from(self.topics_snapshot_bytes),
            ),
        ])
    }
}

fn insert_activity(snapshot: &mut PropValue, reading: activity::Reading) {
    if let PropValue::Object(root) = snapshot {
        root.insert(
            "bus".into(),
            PropValue::Object([("activity".into(), reading.value())].into()),
        );
    }
}

impl PropTree for NodedPropsSnapshot {
    fn snapshot(&self) -> PropValue {
        self.snapshot_value()
    }

    fn list(&self) -> Vec<PropPath> {
        all_paths()
    }

    fn describe(&self, path: &PropPath) -> Option<PropDescribe> {
        describe_path(path)
    }
}

/// All defined leaf paths for noded's L1 surface.
fn all_paths() -> Vec<PropPath> {
    [
        activity::PATH,
        "config.bind",
        "config.node_name",
        "config.log_level",
        "lifecycle.started_at",
        "lifecycle.uptime_s",
        "lifecycle.health",
        "lifecycle.props_level",
        "services.registered",
        "services.count",
        "topics.active",
        "topics.snapshot_bytes",
    ]
    .into_iter()
    .map(|s| PropPath::new(s).unwrap())
    .collect()
}

fn describe_path(path: &PropPath) -> Option<PropDescribe> {
    use PropType::*;
    match path.as_str() {
        activity::PATH => Some(PropDescribe::leaf(
            path.clone(),
            Object,
            "Bus activity level and rounded messages per second at the last level change.",
        )),
        "config.bind" => Some(
            PropDescribe::leaf(
                path.clone(),
                String,
                "WireGuard interface address and port the broker binds to.",
            )
            .with_format("host:port"),
        ),
        "config.node_name" => Some(PropDescribe::leaf(
            path.clone(),
            String,
            "This node's mesh-visible name.",
        )),
        "config.log_level" => Some(PropDescribe::leaf(
            path.clone(),
            String,
            "Tracing log level (info, debug, trace, warn, error).",
        )),
        "lifecycle.started_at" => Some(
            PropDescribe::leaf(path.clone(), String, "RFC 3339 timestamp of process start.")
                .with_format("rfc3339"),
        ),
        "lifecycle.uptime_s" => Some(
            PropDescribe::leaf(path.clone(), Number, "Seconds since process start.")
                .with_transient(true),
        ),
        "lifecycle.health" => Some(PropDescribe::leaf(
            path.clone(),
            String,
            "Coarse health classification (ok | degraded | failing).",
        )),
        "lifecycle.props_level" => Some(PropDescribe::leaf(
            path.clone(),
            String,
            "SPEC 07 conformance level (L0 | L1 | L2 | L3).",
        )),
        "services.registered" => Some(PropDescribe::leaf(
            path.clone(),
            List,
            "Service names currently registered on this node.",
        )),
        "services.count" => Some(PropDescribe::leaf(
            path.clone(),
            Number,
            "Length of services.registered.",
        )),
        "topics.active" => Some(PropDescribe::leaf(
            path.clone(),
            Number,
            "Topic count currently retained or actively subscribed.",
        )),
        "topics.snapshot_bytes" => Some(PropDescribe::leaf(
            path.clone(),
            Number,
            "Total bytes of retained topic snapshots in memory.",
        )),
        _ => None,
    }
}

/// Collect a fresh snapshot from live AppState.
pub async fn collect(
    started: std::time::Instant,
    started_iso: &str,
    bind: &str,
    node_name: &str,
    log_level: &str,
    registry: &crate::noded::Registry,
    broker: &Arc<SubscriptionBroker>,
) -> NodedPropsSnapshot {
    // Names and ids under one lock: a `reregistered` list is judged against
    // the roster it ships with.
    let (services_registered, registration_ids) = {
        let r = registry.read().await;
        let mut names: Vec<&String> = r.keys().collect();
        names.sort();
        (
            names.iter().map(|name| (*name).clone()).collect(),
            names
                .iter()
                .map(|name| {
                    let id = r[*name].registration_id();
                    ((*name).clone(), id.to_owned())
                })
                .collect(),
        )
    };

    let (topics_active, topics_snapshot_bytes) = broker.props_summary().await;

    NodedPropsSnapshot {
        bind: bind.to_string(),
        node_name: node_name.to_string(),
        log_level: log_level.to_string(),
        started_at: started_iso.to_string(),
        uptime_s: started.elapsed().as_secs(),
        services_registered,
        registration_ids,
        topics_active,
        topics_snapshot_bytes,
        activity: Default::default(),
    }
}

/// The string names of a `services.registered` value.
fn names(value: &PropValue) -> Vec<&str> {
    match value {
        PropValue::List(items) => items
            .iter()
            .filter_map(|item| match item {
                PropValue::String(name) => Some(name.as_str()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Parse the optional `args` JSON header into a `serde_json::Value`.
pub fn parse_args(s: Option<&str>) -> Option<Json> {
    s.and_then(|raw| serde_json::from_str(raw).ok())
}

/// SPEC 07 §3 — props change bus.
///
/// Holds the last-emitted snapshot and per-path emit timestamps so that
/// callers can drop a fresh snapshot in and have the diff fan out as
/// `props.changed` events on `noded.props.changed`. Per-path 10 Hz cap
/// per §7.1; transient leaves (`describe().transient`) are always
/// suppressed because they would otherwise flood the topic.
///
/// A change the cap suppresses is not dropped: it arms a trailing emit
/// for that path, fired once the cap interval expires, so the last value
/// of a burst always reaches watchers. Registry changes also invalidate
/// snapshots read mid-burst, even when the burst returns to its first value.
///
/// A `services.registered` notice also carries `reregistered`: the names in
/// `new` whose registration id differs from the one in the last notice sent
/// (`published`). A restart that lands inside the cap leaves both lists
/// alike; only the field shows it. See [`ChangeBus::publish_registered`].
pub struct ChangeBus {
    me: Weak<ChangeBus>,
    broker: Arc<SubscriptionBroker>,
    sink_tx: mpsc::Sender<String>,
    activity: activity::Activity,
    /// Lock order: `turn` → `last` → `last_ids` → `last_emit` → `trailing` →
    /// `published`, everywhere (a caller may skip a lock but never take
    /// them out of order).
    /// `observe` holds `last` across swap, diff and emit so concurrent
    /// observations apply in cache order; otherwise a stale diff could
    /// overwrite a newer pending trailer.
    last: Mutex<Option<PropValue>>,
    /// Held from reading the registry to observing it, so that two changes
    /// at once are observed in the order they were read. Otherwise the last
    /// notice could name the older roster, and nothing would follow it.
    turn: Mutex<()>,
    /// The ids of the last observed roster, so a name that registers again
    /// under an unchanged roster still publishes.
    last_ids: Mutex<BTreeMap<String, String>>,
    last_emit: Mutex<HashMap<String, Instant>>,
    /// Per-path trailing emit armed by a cap-suppressed change. At most
    /// one per path; later suppressed changes overwrite `new`.
    trailing: Mutex<HashMap<String, Trailer>>,
    trailer_gen: AtomicU64,
    last_world_publish: Mutex<Option<Instant>>,
    /// Pre-redacted snapshot stashed when `publish_world` is blocked by
    /// the 1 Hz cap. The drainer publishes it at the next allowed tick.
    pending_world: Mutex<Option<PropValue>>,
    /// `{name: id}` as of the last `services.registered` notice sent, the
    /// ids captured with that notice's `new`. Only `publish_registered`
    /// touches it, and its callers hold `last_emit`, so no two notices
    /// interleave. Never held across an await.
    published: std::sync::Mutex<BTreeMap<String, String>>,
    /// Test only: a gate the next capture stops at between its read and its
    /// notice, so a test can race two of them through `emit_props_change`.
    #[cfg(test)]
    capture_gate: std::sync::Mutex<Option<Arc<tokio::sync::Notify>>>,
}

/// A deferred `props.changed` for one path. `old` is the value watchers
/// last received, `new` the latest suppressed value. `generation` ties
/// the entry to the one timer allowed to fire it. `ids` are the
/// registration ids captured with `new`, for `services.registered` only.
struct Trailer {
    generation: u64,
    path: PropPath,
    old: PropValue,
    new: PropValue,
    cause: String,
    ids: BTreeMap<String, String>,
}

impl ChangeBus {
    pub fn new(broker: Arc<SubscriptionBroker>) -> Arc<Self> {
        let (sink_tx, mut sink_rx) = mpsc::channel::<String>(8);
        tokio::spawn(async move { while sink_rx.recv().await.is_some() {} });
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            broker,
            sink_tx,
            activity: Default::default(),
            last: Mutex::new(None),
            turn: Mutex::new(()),
            last_ids: Mutex::new(BTreeMap::new()),
            last_emit: Mutex::new(HashMap::new()),
            trailing: Mutex::new(HashMap::new()),
            trailer_gen: AtomicU64::new(0),
            last_world_publish: Mutex::new(None),
            pending_world: Mutex::new(None),
            published: std::sync::Mutex::new(BTreeMap::new()),
            #[cfg(test)]
            capture_gate: std::sync::Mutex::new(None),
        })
    }

    /// Taken before a snapshot that `observe` will get, held until it has.
    /// First in the lock order.
    pub(crate) async fn turn(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.turn.lock().await
    }

    /// Test only: the next capture to reach `captured` stops between its
    /// read and its notice until the returned gate is notified. A capture
    /// after that passes.
    #[cfg(test)]
    pub(crate) fn hold_next_capture(&self) -> Arc<tokio::sync::Notify> {
        let gate = Arc::new(tokio::sync::Notify::new());
        *self.capture_gate.lock().unwrap_or_else(|g| g.into_inner()) = Some(gate.clone());
        gate
    }

    /// Test only: the stop `hold_next_capture` armed, for the first capture
    /// to get here.
    #[cfg(test)]
    pub(crate) async fn captured(&self) {
        let gate = self
            .capture_gate
            .lock()
            .unwrap_or_else(|g| g.into_inner())
            .take();
        if let Some(gate) = gate {
            gate.notified().await;
        }
    }

    /// Seed the cache without emitting events. Call once after the props
    /// surface is fully constructed but before any mutations. The first
    /// notice diffes against this roster, so `published` starts here too.
    pub async fn seed(&self, snapshot: &NodedPropsSnapshot) {
        *self.last.lock().await = Some(snapshot.base_snapshot_value());
        *self.last_ids.lock().await = snapshot.registration_ids.clone();
        *self.published.lock().unwrap_or_else(|p| p.into_inner()) =
            snapshot.registration_ids.clone();
    }

    /// Count incoming routed messages once. Broker-originated notifications,
    /// including this property's own event, go directly to subscribers.
    pub(crate) fn count_routed_message(&self) {
        self.activity.count();
    }

    #[cfg(test)]
    pub(crate) fn routed_count(&self) -> u64 {
        self.activity.routed_count()
    }

    pub(crate) fn activity_reading(&self) -> activity::Reading {
        self.activity.reading()
    }

    pub(crate) async fn sample_activity(&self, elapsed: Duration) -> bool {
        let Some((old, new)) = self.activity.sample(elapsed) else {
            return false;
        };
        // Publish the object atomically. The generic snapshot diff would split
        // it into two leaf events.
        self.publish_changed(
            &PropPath::new(activity::PATH).unwrap(),
            &old.value(),
            &new.value(),
            "activity",
        )
        .await;
        true
    }

    /// SPEC 07 §3 (L3) — publish the full redacted snapshot as a retained
    /// `world.noded` message. Capped at 1 Hz per §7.1; mutations beyond
    /// the cap stash the latest snapshot for the drainer to publish on
    /// the next allowed tick (coalescing semantics, not drop-on-overflow).
    pub async fn publish_world(&self, snapshot: &NodedPropsSnapshot) {
        let val = snapshot.redacted_snapshot();
        let now = Instant::now();
        let mut g = self.last_world_publish.lock().await;
        if let Some(prev) = *g
            && now.duration_since(prev) < WORLD_REPUBLISH_MIN
        {
            *self.pending_world.lock().await = Some(val);
            return;
        }
        *g = Some(now);
        drop(g);
        self.publish_world_value(val).await;
    }

    /// Cap-bypassing publish for the startup seed. The first call must
    /// always succeed so a peer that subscribes before any mutation
    /// receives a real snapshot rather than nothing. Does not stamp the
    /// cap clock, so the next mutation can still publish freely.
    pub async fn publish_world_unchecked(&self, snapshot: &NodedPropsSnapshot) {
        let val = snapshot.redacted_snapshot();
        self.publish_world_value(val).await;
    }

    /// Drainer tick: if a publish was deferred because of the cap,
    /// publish the latest pending snapshot now. Run from a 1 Hz interval
    /// task; the mutex makes the read+take atomic.
    pub async fn drain_pending(&self) {
        let val = self.pending_world.lock().await.take();
        if let Some(val) = val {
            *self.last_world_publish.lock().await = Some(Instant::now());
            self.publish_world_value(val).await;
        }
    }

    async fn publish_world_value(&self, mut val: PropValue) {
        insert_activity(&mut val, self.activity_reading());
        let event = props::publish::build_world_message("noded", &val);

        match self
            .broker
            .publish(
                WORLD_NODED_TOPIC,
                &event.to_wire(),
                "noded",
                self.sink_tx.clone(),
                true,
            )
            .await
        {
            Ok((_seq, _delivered, notices)) => {
                // SPEC 12 C10b — dead-tx prune in the publish hot loop
                // may emit `topic.idle` if it drives the count to zero.
                for n in notices {
                    let _ = n.target_tx.try_send(n.wire);
                }
            }
            Err(e) => {
                tracing::warn!(error = ?e, "world.noded publish failed");
            }
        }
    }

    /// Diff `new` against the cached snapshot, emit one `props.changed`
    /// event per leaf change (subject to the 10 Hz cap), and update the
    /// cache. `cause` is logged in the event body. After all events fire,
    /// republish `world.noded` (capped at 1 Hz) so the retained snapshot
    /// stays fresh.
    ///
    /// A name that registers again keeps its name and takes a new id, so
    /// the roster diffs clean. It still publishes, as a burst that
    /// reverted does: holders of its state must read again.
    pub async fn observe(&self, snapshot: &NodedPropsSnapshot, cause: &str) {
        let new_val = snapshot.base_snapshot_value();
        // Held to the end of the emit loop: see the lock order on the struct.
        let mut last = self.last.lock().await;
        let old_val = last.replace(new_val.clone());
        let Some(old_val) = old_val else { return };
        let mut previous_ids = self.last_ids.lock().await;
        let ids_moved = *previous_ids != snapshot.registration_ids;
        *previous_ids = snapshot.registration_ids.clone();
        drop(previous_ids);
        let mut diffs = props::diff(&old_val, &new_val);
        if ids_moved && !diffs.iter().any(|(path, _, _)| path.as_str() == REGISTERED) {
            let path = PropPath::new(REGISTERED).unwrap();
            let names = snapshot.get(&path).unwrap();
            diffs.push((path, names.clone(), names));
        }
        if diffs.is_empty() {
            return;
        }

        let now = Instant::now();
        let mut last_emit = self.last_emit.lock().await;
        let mut trailing = self.trailing.lock().await;
        // Ids travel only with the roster they were captured with.
        let captured = |path: &PropPath| {
            if path.as_str() == REGISTERED {
                snapshot.registration_ids.clone()
            } else {
                BTreeMap::new()
            }
        };
        for (path, old, new) in diffs {
            if snapshot
                .describe(&path)
                .map(|d| d.transient)
                .unwrap_or(false)
            {
                continue;
            }
            if let Some(prev_t) = last_emit.get(path.as_str())
                && now.duration_since(*prev_t) < CHANGE_CAP_INTERVAL
            {
                // Suppressed: arm (or refresh) the path's trailing emit
                // so the final value of the burst is not lost.
                if let Some(t) = trailing.get_mut(path.as_str()) {
                    t.new = new;
                    t.cause = cause.to_string();
                    t.ids = captured(&path);
                } else {
                    let generation = self.trailer_gen.fetch_add(1, Ordering::Relaxed);
                    let key = path.as_str().to_string();
                    self.arm_trailer(key.clone(), generation, *prev_t + CHANGE_CAP_INTERVAL);
                    let ids = captured(&path);
                    trailing.insert(
                        key,
                        Trailer {
                            generation,
                            path,
                            old,
                            new,
                            cause: cause.to_string(),
                            ids,
                        },
                    );
                }
                continue;
            }
            // A normal emit supersedes any pending trailer; its `old` is
            // what watchers last saw, not the suppressed intermediate.
            let old = match trailing.remove(path.as_str()) {
                Some(t) => t.old,
                None => old,
            };
            // A registry snapshot read during the burst may contain an
            // intermediate value, even if the final value equals `old`.
            if old == new && !path.as_str().starts_with("services.") {
                continue;
            }
            last_emit.insert(path.as_str().to_string(), now);
            if path.as_str() == REGISTERED {
                self.publish_registered(&old, &new, cause, &snapshot.registration_ids)
                    .await;
            } else {
                self.publish_changed(&path, &old, &new, cause).await;
            }
        }
        drop(trailing);
        drop(last_emit);
        drop(last);

        self.publish_world(snapshot).await;
    }

    /// One-shot timer for a trailing emit. Holds only a weak ref so a
    /// dropped bus does not stay alive for a pending trailer.
    fn arm_trailer(&self, key: String, generation: u64, deadline: Instant) {
        let me = self.me.clone();
        tokio::spawn(async move {
            tokio::time::sleep_until(deadline).await;
            if let Some(bus) = me.upgrade() {
                bus.fire_trailer(&key, generation).await;
            }
        });
    }

    /// Fire the trailer for `key` if it is still the one this timer armed.
    /// A normal emit that got there first removed it; a later re-arm
    /// carries a different generation. Registry watchers may have subscribed
    /// and read a snapshot mid-burst, so even a reverted services.* burst
    /// must invalidate their snapshot. Other reverted paths emit nothing.
    async fn fire_trailer(&self, key: &str, generation: u64) {
        let mut last_emit = self.last_emit.lock().await;
        let mut trailing = self.trailing.lock().await;
        if trailing.get(key).map(|t| t.generation) != Some(generation) {
            return;
        }
        let Some(t) = trailing.remove(key) else {
            return;
        };
        drop(trailing);
        if t.old == t.new && !t.path.as_str().starts_with("services.") {
            return;
        }
        last_emit.insert(key.to_string(), Instant::now());
        if t.path.as_str() == REGISTERED {
            self.publish_registered(&t.old, &t.new, &t.cause, &t.ids)
                .await;
        } else {
            self.publish_changed(&t.path, &t.old, &t.new, &t.cause)
                .await;
        }
    }

    async fn publish_changed(
        &self,
        path: &PropPath,
        old: &PropValue,
        new: &PropValue,
        cause: &str,
    ) {
        self.publish_event(
            path,
            old,
            new,
            cause,
            props::publish::build_props_changed_message(path, old, new, cause),
        )
        .await;
    }

    /// A `services.registered` notice carries top-level `reregistered`:
    /// every name in `new`, sorted, whose id in `ids` differs from the one
    /// in the last notice sent, and `[]` when none. Once the notice is out,
    /// `published` becomes `ids`, so the next one repeats no name; a notice
    /// that could not be sent leaves its names to the next. A name absent
    /// from `published` is listed too: it may have registered twice since,
    /// and a reader that read in between knows only the first. One absent
    /// from `new` left. `ids` were captured with `new` (in the same registry read, or
    /// held by the trailer that fires), never read live here.
    async fn publish_registered(
        &self,
        old: &PropValue,
        new: &PropValue,
        cause: &str,
        ids: &BTreeMap<String, String>,
    ) {
        let mut again: Vec<String> = {
            let published = self.published.lock().unwrap_or_else(|p| p.into_inner());
            let mut again = Vec::new();
            for name in names(new) {
                if published.get(name) != ids.get(name) {
                    again.push(name.to_owned());
                }
            }
            again
        };
        again.sort();
        let path = PropPath::new(REGISTERED).unwrap();
        let event = props::publish::build_props_changed_message_with(
            &path,
            old,
            new,
            cause,
            &[(
                "reregistered",
                Json::Array(again.into_iter().map(Json::String).collect()),
            )],
        );
        if self.publish_event(&path, old, new, cause, event).await {
            *self.published.lock().unwrap_or_else(|p| p.into_inner()) = ids.clone();
        }
    }

    /// Whether the broker took the event.
    async fn publish_event(
        &self,
        path: &PropPath,
        old: &PropValue,
        new: &PropValue,
        cause: &str,
        event: bus::wire::BusMessage,
    ) -> bool {
        if path.as_str().starts_with("services.") {
            tracing::debug!(
                %path,
                cause,
                reverted = old == new,
                "publishing registry invalidation"
            );
        }

        match self
            .broker
            .publish(
                PROPS_CHANGED_TOPIC,
                &event.to_wire(),
                "noded",
                self.sink_tx.clone(),
                false,
            )
            .await
        {
            Ok((_seq, _delivered, notices)) => {
                for n in notices {
                    let _ = n.target_tx.try_send(n.wire);
                }
                true
            }
            Err(e) => {
                tracing::warn!(path = %path, error = ?e, "props.changed publish failed");
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(log_level: &str) -> NodedPropsSnapshot {
        NodedPropsSnapshot {
            bind: "127.0.0.1:0".to_string(),
            node_name: "alpha".to_string(),
            log_level: log_level.to_string(),
            started_at: "2026-01-01T00:00:00Z".to_string(),
            uptime_s: 0,
            services_registered: Vec::new(),
            registration_ids: BTreeMap::new(),
            topics_active: 0,
            topics_snapshot_bytes: 0,
            activity: Default::default(),
        }
    }

    /// Bus seeded at `info`, with a watcher on `noded.props.changed`.
    async fn setup() -> (Arc<ChangeBus>, mpsc::Receiver<String>) {
        let broker = Arc::new(SubscriptionBroker::new());
        let (tx, rx) = mpsc::channel(64);
        broker
            .subscribe_topic(PROPS_CHANGED_TOPIC, "watcher", tx)
            .await;
        let bus = ChangeBus::new(broker);
        bus.seed(&snap("info")).await;
        (bus, rx)
    }

    /// `(path, old, new)` of the next event, or `None` if nothing arrives
    /// within 5 s of (paused, auto-advancing) time.
    async fn next_event(rx: &mut mpsc::Receiver<String>) -> Option<(String, Json, Json)> {
        let wire = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .ok()??;
        let msg = bus::parse(&wire).unwrap();
        let body: Json = serde_json::from_str(&msg.body).unwrap();
        Some((
            body["path"].as_str().unwrap().to_string(),
            body["old"].clone(),
            body["new"].clone(),
        ))
    }

    fn ev(old: &str, new: &str) -> Option<(String, Json, Json)> {
        Some((
            "config.log_level".to_string(),
            Json::from(old),
            Json::from(new),
        ))
    }

    #[tokio::test(start_paused = true)]
    async fn activity_prop_changes_once_per_level_and_holds_its_rate() {
        let (bus, mut rx) = setup().await;
        let sample = |count, elapsed| {
            let bus = &bus;
            async move {
                for _ in 0..count {
                    bus.count_routed_message();
                }
                bus.sample_activity(elapsed).await
            }
        };
        let sec = Duration::from_secs(1);
        assert!(!sample(50, sec).await);
        assert!(sample(100, Duration::from_millis(1900)).await);
        let busy = serde_json::json!({"level": "busy", "rate": 53});
        let idle = serde_json::json!({"level": "idle", "rate": 0});
        assert_eq!(
            next_event(&mut rx).await,
            Some((activity::PATH.into(), idle.clone(), busy.clone())),
        );
        for rate in [51, 60, 120] {
            assert!(!sample(rate, sec).await);
        }
        let mut snapshot = snap("info");
        snapshot.activity = bus.activity_reading();
        let value = snapshot
            .get(&PropPath::new(activity::PATH).unwrap())
            .unwrap();
        assert_eq!(serde_json::to_value(value).unwrap(), busy);
        assert!(!sample(0, sec).await);
        assert!(sample(0, sec).await);
        assert_eq!(
            next_event(&mut rx).await,
            Some((activity::PATH.into(), busy, idle)),
        );
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn burst_inside_cap_ends_with_final_value() {
        let (bus, mut rx) = setup().await;
        bus.observe(&snap("debug"), "t").await;
        assert_eq!(next_event(&mut rx).await, ev("info", "debug"));

        tokio::time::advance(Duration::from_millis(30)).await;
        bus.observe(&snap("warn"), "t").await;
        tokio::time::advance(Duration::from_millis(30)).await;
        bus.observe(&snap("error"), "t").await;
        assert!(
            rx.try_recv().is_err(),
            "suppressed changes must not emit early"
        );

        let t0 = Instant::now();
        assert_eq!(next_event(&mut rx).await, ev("debug", "error"));
        assert!(t0.elapsed() <= CHANGE_CAP_INTERVAL);
        assert_eq!(next_event(&mut rx).await, None);
    }

    #[tokio::test(start_paused = true)]
    async fn normal_emit_beats_trailer_without_duplicate() {
        let (bus, mut rx) = setup().await;
        bus.observe(&snap("debug"), "t").await;
        assert_eq!(next_event(&mut rx).await, ev("info", "debug"));

        tokio::time::advance(Duration::from_millis(30)).await;
        bus.observe(&snap("warn"), "t").await;
        assert!(bus.trailing.lock().await.contains_key("config.log_level"));

        // Race: the cap window has lapsed for `observe` but the trailer's
        // timer has not run yet. Backdate the stamp rather than advance
        // the clock, which would let the timer win.
        bus.last_emit.lock().await.insert(
            "config.log_level".to_string(),
            Instant::now() - Duration::from_millis(200),
        );
        bus.observe(&snap("error"), "t").await;
        assert_eq!(next_event(&mut rx).await, ev("debug", "error"));
        assert_eq!(next_event(&mut rx).await, None);
    }

    #[tokio::test(start_paused = true)]
    async fn burst_that_reverts_emits_nothing() {
        let (bus, mut rx) = setup().await;
        bus.observe(&snap("debug"), "t").await;
        assert_eq!(next_event(&mut rx).await, ev("info", "debug"));

        tokio::time::advance(Duration::from_millis(30)).await;
        bus.observe(&snap("warn"), "t").await;
        tokio::time::advance(Duration::from_millis(30)).await;
        bus.observe(&snap("debug"), "t").await;
        assert_eq!(next_event(&mut rx).await, None);
        assert!(bus.trailing.lock().await.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn registry_reverted_burst_invalidates_snapshot_read_by_late_subscriber() {
        for normal_emit_wins in [false, true] {
            let (bus, mut original) = setup().await;
            let mut stable = snap("info");
            stable.services_registered = vec!["shell".into()];
            bus.observe(&stable, "register:shell").await;
            assert_eq!(next_event(&mut original).await.unwrap().0, "services.count");
            assert_eq!(
                next_event(&mut original).await.unwrap().0,
                "services.registered"
            );

            // prefs arrives inside the cap. A new host subscribes then reads
            // that intermediate registry before the deferred events fire.
            let mut intermediate = snap("info");
            intermediate.services_registered = vec!["prefs".into(), "shell".into()];
            bus.observe(&intermediate, "register:prefs").await;
            let (tx, mut late) = mpsc::channel(8);
            bus.broker
                .subscribe_topic(PROPS_CHANGED_TOPIC, "restarted-shell", tx)
                .await;
            assert_eq!(
                *bus.last.lock().await,
                Some(intermediate.base_snapshot_value())
            );
            assert!(late.try_recv().is_err());

            // Cover both the timer and an observe that beats its timer after
            // the cap expires. In either case old == new after coalescing.
            if normal_emit_wins {
                let mut stamps = bus.last_emit.lock().await;
                for path in ["services.count", "services.registered"] {
                    stamps.insert(path.into(), Instant::now() - CHANGE_CAP_INTERVAL);
                }
            }
            bus.observe(&stable, "disconnect:prefs").await;
            let mut events = std::collections::BTreeMap::new();
            for _ in 0..2 {
                let (path, old, new) = next_event(&mut late)
                    .await
                    .expect("departure must invalidate the intermediate registry snapshot");
                assert_eq!(old, new, "this regression requires a reverted burst");
                events.insert(path, new);
            }
            assert_eq!(events["services.count"], serde_json::json!(1));
            assert_eq!(events["services.registered"], serde_json::json!(["shell"]));
            assert_eq!(next_event(&mut late).await, None);
            assert!(bus.trailing.lock().await.is_empty());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_observes_apply_in_cache_order() {
        let (bus, mut rx) = setup().await;
        bus.observe(&snap("debug"), "t").await;
        assert_eq!(next_event(&mut rx).await, ev("info", "debug"));
        tokio::time::advance(Duration::from_millis(30)).await;

        // Stall both observers at the emit locks. The swap of `last` must
        // not run ahead of them: if A could cache `warn` and then apply
        // its diff after B, it would overwrite B's trailer with a stale
        // value and the burst would end at `warn` while the cache says
        // `error`.
        let gate = bus.last_emit.lock().await;
        let a = tokio::spawn({
            let bus = bus.clone();
            async move { bus.observe(&snap("warn"), "a").await }
        });
        let b = tokio::spawn({
            let bus = bus.clone();
            async move { bus.observe(&snap("error"), "b").await }
        });
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(
            bus.last.try_lock().is_err(),
            "the cache swap must stay inside the emit critical section"
        );
        drop(gate);
        a.await.unwrap();
        b.await.unwrap();

        assert_eq!(next_event(&mut rx).await, ev("debug", "error"));
        assert_eq!(next_event(&mut rx).await, None);
    }

    #[tokio::test(start_paused = true)]
    async fn stale_timer_does_not_consume_rearmed_trailer() {
        let (bus, mut rx) = setup().await;
        bus.observe(&snap("debug"), "t").await;
        assert_eq!(next_event(&mut rx).await, ev("info", "debug"));

        // Trailer #1, timer due at t=100.
        tokio::time::advance(Duration::from_millis(30)).await;
        bus.observe(&snap("warn"), "t").await;
        // A normal emit supersedes it at t=30 (see the race test)...
        bus.last_emit.lock().await.insert(
            "config.log_level".to_string(),
            Instant::now() - Duration::from_millis(200),
        );
        bus.observe(&snap("error"), "t").await;
        assert_eq!(next_event(&mut rx).await, ev("debug", "error"));
        // ...and trailer #2 is armed at once, its timer due at t=130.
        bus.observe(&snap("trace"), "t").await;

        // Run past the stale timer only.
        tokio::time::advance(Duration::from_millis(75)).await;
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(
            rx.try_recv().is_err(),
            "stale timer must not fire trailer #2"
        );
        assert!(bus.trailing.lock().await.contains_key("config.log_level"));

        assert_eq!(next_event(&mut rx).await, ev("error", "trace"));
        assert_eq!(next_event(&mut rx).await, None);
    }

    #[tokio::test(start_paused = true)]
    async fn change_after_trailer_continues_from_its_value() {
        let (bus, mut rx) = setup().await;
        bus.observe(&snap("debug"), "t").await;
        assert_eq!(next_event(&mut rx).await, ev("info", "debug"));
        tokio::time::advance(Duration::from_millis(30)).await;
        bus.observe(&snap("warn"), "t").await;
        assert_eq!(next_event(&mut rx).await, ev("debug", "warn"));

        tokio::time::advance(Duration::from_millis(500)).await;
        bus.observe(&snap("error"), "t").await;
        assert_eq!(next_event(&mut rx).await, ev("warn", "error"));
        assert_eq!(next_event(&mut rx).await, None);
    }
}
