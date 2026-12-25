// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! The drop marker: how a subscriber learns that its full queue lost records.
//!
//! A topic record that finds the queue full is not kept. Its subscription only
//! notes that something went missing ([`Gap`]: a flag and a saturating count)
//! and one waiter for the connection waits for the queue to drain. It then
//! sends one record on the topic, body `{"gap":true,"lost_count":n}`, carrying
//! the newest `topic_seq` already assigned. Until that marker is queued,
//! nothing later on the subscription goes in front of it: later records are
//! counted into it.
//!
//! A subscriber gets markers and no records for as long as something is
//! published to the subscription between every two of its reads: the marker
//! takes the slot a read frees, and the next record finds the queue full again.
//! With a queue of 8 and one read for every 10 of 20,000 records, 8 records
//! arrive and 2,000 markers count the other 19,992. Two reads with nothing
//! published between them let the next record in.
//!
//! Only a full queue makes a gap. A record that the filter left out, or that was
//! refused to this subscriber, is a hole in `topic_seq` with no marker.
//!
//! The marker is the broker's own statement: no `from`, publisher principal
//! or connection. It keeps the lost records' `command`, so it reaches the same
//! handler, and their `broker_service` attestation on reserved topics, so a
//! follower that trusts only the owner's records still sees it. Its
//! `broker_origin` describes the marker, not the records it stands for. A
//! publisher cannot set the `gap` header: `publish` strips it.
//!
//! Every place that can open or extend a gap holds `inner.read`. The waiter
//! works under `inner.write`, so no fan-out is half done when it reads the
//! sequence number, and it cannot retire while a gap is being opened.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use bus::wire::BusMessage;
use tokio::sync::{RwLock, mpsc};

use super::{
    BROKER_SERVICE_HEADER, BrokerInner, BrokerOrigin, Slot, SubKind, Subscription,
    SubscriptionBroker, TopicState, dispatch, stamp_broker_origin,
};
use crate::protection::TrafficClass;

/// The inner command of `topic.clear`'s delete notice. It names no handler, so
/// it never replaces the command of a real record in a marker.
pub(super) const PLACEHOLDER_COMMAND: &str = "ui.noop";

/// Least time between two "dropped" warnings for one subscription.
const WARN_EVERY: Duration = Duration::from_secs(10);

/// What a marker has to remember about a record it stands for.
#[derive(Clone, Copy)]
pub(super) struct Record<'a> {
    pub command: &'a str,
    pub class: TrafficClass,
    /// The record carried the broker's `broker_service` attestation.
    pub owner_stamped: bool,
}

impl<'a> Record<'a> {
    pub(super) fn of(message: &'a BusMessage, class: TrafficClass) -> Self {
        Self {
            command: message.get("command").unwrap_or_default(),
            class,
            owner_stamped: message.get(BROKER_SERVICE_HEADER).is_some(),
        }
    }
}

/// One subscription's pending marker. It lives and dies with the entry.
#[derive(Debug, Default)]
pub(super) struct Gap {
    /// Records lost since the last marker. Zero: no marker is pending.
    pub(super) lost: u64,
    /// The strictest class among them.
    class: TrafficClass,
    /// Reused between gaps, so a lost record allocates nothing.
    command: String,
    owner_stamped: bool,
    /// Opening order, so one connection's markers go oldest first.
    opened: u64,
    warned: Option<Instant>,
}

impl Gap {
    pub(super) fn pending(&self) -> bool {
        self.lost != 0
    }

    /// Count one lost record. True if this opened the gap.
    fn lose(&mut self, record: Record<'_>) -> bool {
        static OPENED: AtomicU64 = AtomicU64::new(0);
        let opened = !self.pending();
        if opened {
            self.opened = OPENED.fetch_add(1, Ordering::Relaxed);
            self.class = record.class;
            self.command.clear();
            self.owner_stamped = false;
        }
        self.lost = self.lost.saturating_add(1);
        self.class = self.class.merge(record.class);
        self.owner_stamped |= record.owner_stamped;
        // A publisher chooses the name, and this buffer lives as long as the
        // subscription, so a name too long for any manifest is left out.
        if self.command != record.command
            && record.command.len() <= bus::MAX_MANIFEST_NAME_BYTES
            && (record.command != PLACEHOLDER_COMMAND || self.command.is_empty())
        {
            self.command.clear();
            self.command.push_str(record.command);
        }
        opened
    }

    fn marker(&self, topic: &str, seq: u64) -> BusMessage {
        let mut marker = BusMessage::new();
        if !self.command.is_empty() {
            marker.set("command", &self.command);
        }
        marker.set("type", "event");
        stamp_broker_origin(&mut marker, BrokerOrigin::Local);
        if self.owner_stamped
            && let Some(owner) = crate::props_reservation::publisher_owner(topic)
        {
            marker.set(BROKER_SERVICE_HEADER, owner);
        }
        marker.set("topic", topic);
        marker.set("topic_seq", &seq.to_string());
        marker.set("gap", "true");
        marker.body = format!(r#"{{"gap":true,"lost_count":{}}}"#, self.lost);
        marker
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Nothing under these locks can leave the data half written.
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Connections that have a marker waiter running.
pub(super) type Waiting = Arc<Mutex<Vec<mpsc::Sender<String>>>>;

fn retire(waiting: &Waiting, tx: &mpsc::Sender<String>) {
    lock(waiting).retain(|other| !other.same_channel(tx));
}

impl SubscriptionBroker {
    /// Hand one topic record to a subscription: queue it, or count it into the
    /// subscription's marker. The caller holds `inner.read` and has already
    /// applied the filter and any recipient refusal.
    pub(super) fn offer(
        &self,
        sub: &Subscription,
        wire: &str,
        record: Record<'_>,
    ) -> Result<(), mpsc::error::TrySendError<String>> {
        let mut gap = lock(&sub.gap);
        let slot = if gap.pending() {
            Slot::BehindMarker
        } else {
            Slot::Next
        };
        let result = dispatch(
            self.observe.as_deref(),
            &sub.tx,
            wire,
            record.class,
            sub.verified_destination,
            slot,
        );
        if matches!(result, Err(mpsc::error::TrySendError::Full(_))) && gap.lose(record) {
            if gap.warned.is_none_or(|at| at.elapsed() >= WARN_EVERY) {
                gap.warned = Some(Instant::now());
                if let SubKind::Topic { name } = &sub.kind {
                    tracing::warn!(
                        peer = %sub.peer,
                        topic = %name,
                        "Topic delivery dropped: subscriber outbound full"
                    );
                }
            }
            drop(gap);
            self.wait_for_room(&sub.tx);
        }
        result
    }

    /// Start the connection's marker waiter unless it is already running.
    fn wait_for_room(&self, tx: &mpsc::Sender<String>) {
        let mut waiting = lock(&self.waiting);
        if waiting.iter().any(|other| other.same_channel(tx)) {
            return;
        }
        waiting.push(tx.clone());
        tokio::spawn(send_markers(
            Markers {
                inner: self.inner.clone(),
                topics: self.topics.clone(),
                waiting: self.waiting.clone(),
                observe: self.observe.clone(),
            },
            tx.clone(),
        ));
    }
}

/// The parts of the broker a waiter needs.
struct Markers {
    inner: Arc<RwLock<BrokerInner>>,
    topics: Arc<RwLock<std::collections::HashMap<String, TopicState>>>,
    waiting: Waiting,
    observe: Option<Arc<crate::observe::ObserveManager>>,
}

/// One connection's waiter: a marker for each free queue slot, until none of
/// its subscriptions has one pending or the connection is gone.
async fn send_markers(broker: Markers, tx: mpsc::Sender<String>) {
    loop {
        let Ok(permit) = tx.reserve().await else {
            break;
        };
        let inner = broker.inner.write().await;
        // Only entries that still hold this channel: a removed or replaced
        // subscription took its gap with it.
        let mine = || {
            inner
                .subscriptions
                .values()
                .filter(|sub| sub.tx.same_channel(&tx) && lock(&sub.gap).pending())
        };
        let Some(sub) = mine().min_by_key(|sub| lock(&sub.gap).opened) else {
            retire(&broker.waiting, &tx);
            return;
        };
        let SubKind::Topic { name } = &sub.kind else {
            unreachable!("only topic records are offered");
        };
        let seq = broker
            .topics
            .read()
            .await
            .get(name)
            .map_or(0, |state| state.next_seq);
        {
            let mut gap = lock(&sub.gap);
            let marker = gap.marker(name, seq);
            tracing::debug!(
                peer = %sub.peer,
                topic = %name,
                lost_count = gap.lost,
                "Topic drop marker queued"
            );
            let _ = dispatch(
                broker.observe.as_deref(),
                &tx,
                &marker.to_wire(),
                gap.class,
                sub.verified_destination,
                Slot::Reserved(permit),
            );
            gap.lost = 0;
        }
        if mine().next().is_none() {
            retire(&broker.waiting, &tx);
            return;
        }
    }
    retire(&broker.waiting, &tx);
}
