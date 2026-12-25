// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! What a subscriber sees after its full queue lost records.

use super::*;

const TOPIC: &str = "mixed.props.changed";

fn record(namespace: &str) -> String {
    BusMessage::new()
        .with_header("command", "props.changed")
        .with_header("type", "event")
        .with_body(&serde_json::json!({ "namespace": namespace }).to_string())
        .to_wire()
}

async fn publish(broker: &SubscriptionBroker, topic: &str, namespace: &str) -> PublishResult {
    let (publisher, _rx) = mpsc::channel(1);
    broker
        .publish_with_principal(
            topic,
            &record(namespace),
            "producer",
            publisher,
            BrokerOrigin::Local,
            false,
            None,
        )
        .await
        .unwrap()
}

async fn next(rx: &mut mpsc::Receiver<String>) -> BusMessage {
    let wire = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("a delivery")
        .expect("an open queue");
    bus::parse(&wire).unwrap()
}

fn seq(message: &BusMessage) -> u64 {
    message.get("topic_seq").unwrap().parse().unwrap()
}

#[track_caller]
fn assert_marker(message: &BusMessage, at: u64, lost: u64) {
    assert_eq!(message.get("gap"), Some("true"), "{message:?}");
    assert_eq!(seq(message), at);
    assert_eq!(
        message.body.trim_end(),
        format!(r#"{{"gap":true,"lost_count":{lost}}}"#)
    );
}

#[tokio::test]
async fn a_dropped_tail_is_announced_once_the_queue_drains() {
    let broker = SubscriptionBroker::new();
    let (tx, mut rx) = mpsc::channel(256);
    broker.subscribe_topic(TOPIC, "slow", tx).await;
    for _ in 0..256 {
        assert_eq!(publish(&broker, TOPIC, "a").await.delivered, 1);
    }
    for _ in 0..5 {
        assert_eq!(publish(&broker, TOPIC, "a").await.dropped, 1);
    }

    // Nothing more is published. One free slot is all the marker needs.
    assert_eq!(seq(&next(&mut rx).await), 1);
    for expected in 2..=256 {
        assert_eq!(seq(&next(&mut rx).await), expected);
    }
    assert_marker(&next(&mut rx).await, 261, 5);
}

/// Let the waiter task run until it blocks or finishes.
async fn settle() {
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
}

fn waiters(broker: &SubscriptionBroker) -> usize {
    broker.waiting.lock().unwrap().len()
}

#[tokio::test]
async fn nothing_later_goes_in_front_of_a_pending_marker() {
    let broker = SubscriptionBroker::new();
    let (tx, mut rx) = mpsc::channel(2);
    broker.subscribe_topic(TOPIC, "slow", tx).await;
    for _ in 0..5 {
        publish(&broker, TOPIC, "a").await;
    }
    settle().await;

    // A slot is free here, and on this runtime the next publish runs before
    // the waiter does. The record is not queued first.
    assert_eq!(seq(&next(&mut rx).await), 1);
    assert_eq!(publish(&broker, TOPIC, "a").await.dropped, 1);
    assert_eq!(seq(&next(&mut rx).await), 2);
    // Four records, one marker, then the next record follows its number.
    assert_marker(&next(&mut rx).await, 6, 4);
    assert_eq!(publish(&broker, TOPIC, "a").await.delivered, 1);
    assert_eq!(seq(&next(&mut rx).await), 7);
    settle().await;
    assert!(rx.try_recv().is_err());
    assert_eq!(waiters(&broker), 0);
}

#[tokio::test]
async fn a_free_slot_before_the_waiter_runs_is_not_taken_by_a_later_record() {
    let broker = SubscriptionBroker::new();
    let (tx, mut rx) = mpsc::channel(1);
    broker.subscribe_topic(TOPIC, "slow", tx).await;
    publish(&broker, TOPIC, "a").await;
    publish(&broker, TOPIC, "a").await;
    // No yield since the drop: the waiter has not been polled.
    assert_eq!(seq(&bus::parse(&rx.try_recv().unwrap()).unwrap()), 1);
    assert_eq!(publish(&broker, TOPIC, "a").await.dropped, 1);
    assert!(rx.try_recv().is_err(), "record 3 went ahead of the marker");
    assert_marker(&next(&mut rx).await, 3, 2);
}

#[tokio::test]
async fn one_waiter_serves_a_connections_markers_oldest_first() {
    let broker = SubscriptionBroker::new();
    let (tx, mut rx) = mpsc::channel(1);
    broker
        .subscribe_topic("first.changed", "slow", tx.clone())
        .await;
    broker.subscribe_topic("second.changed", "slow", tx).await;
    publish(&broker, "first.changed", "a").await;
    publish(&broker, "second.changed", "a").await;
    publish(&broker, "first.changed", "a").await;
    assert_eq!(waiters(&broker), 1);

    assert_eq!(next(&mut rx).await.get("topic"), Some("first.changed"));
    let marker = next(&mut rx).await;
    assert_eq!(marker.get("topic"), Some("second.changed"));
    assert_marker(&marker, 1, 1);
    let marker = next(&mut rx).await;
    assert_eq!(marker.get("topic"), Some("first.changed"));
    assert_marker(&marker, 2, 1);
    settle().await;
    assert_eq!(waiters(&broker), 0);
}

#[tokio::test]
async fn a_closed_peer_gets_no_marker_and_leaves_no_state() {
    let broker = SubscriptionBroker::new();
    let (tx, rx) = mpsc::channel(1);
    broker.subscribe_topic(TOPIC, "gone", tx).await;
    publish(&broker, TOPIC, "a").await;
    publish(&broker, TOPIC, "a").await;
    settle().await;
    assert_eq!(waiters(&broker), 1);

    drop(rx);
    settle().await;
    assert_eq!(waiters(&broker), 0);
    broker.janitor_tick().await;
    assert!(broker.inner.read().await.subscriptions.is_empty());
}

#[tokio::test]
async fn a_new_subscription_gets_no_old_marker() {
    let broker = SubscriptionBroker::new();
    let (tx, mut rx) = mpsc::channel(1);
    broker.subscribe_topic(TOPIC, "slow", tx.clone()).await;
    publish(&broker, TOPIC, "a").await;
    publish(&broker, TOPIC, "a").await;
    broker.unsubscribe_topic(TOPIC, "slow").await;
    broker.subscribe_topic(TOPIC, "slow", tx).await;

    assert_eq!(seq(&next(&mut rx).await), 1);
    settle().await;
    assert!(rx.try_recv().is_err());
    assert_eq!(waiters(&broker), 0);

    // A replacement connection under the same id starts clean too.
    let (old, old_rx) = mpsc::channel(1);
    broker
        .subscribe_topic("replaced.changed", "slow", old)
        .await;
    publish(&broker, "replaced.changed", "a").await;
    publish(&broker, "replaced.changed", "a").await;
    drop(old_rx);
    let (new, mut new_rx) = mpsc::channel(4);
    broker
        .subscribe_topic("replaced.changed", "slow", new)
        .await;
    settle().await;
    assert!(new_rx.try_recv().is_err());
}

#[tokio::test]
async fn only_records_that_passed_the_filter_are_counted() {
    let broker = SubscriptionBroker::new();
    let (tx, mut rx) = mpsc::channel(1);
    let filter = BodyFilter {
        namespace: "mine".into(),
    };
    broker
        .subscribe_topic_filtered(TOPIC, "slow", tx, Some(filter))
        .await;
    publish(&broker, TOPIC, "mine").await;
    for _ in 0..3 {
        assert_eq!(publish(&broker, TOPIC, "other").await.dropped, 0);
    }
    assert_eq!(seq(&next(&mut rx).await), 1);
    settle().await;
    assert!(rx.try_recv().is_err(), "nothing of ours was lost");

    publish(&broker, TOPIC, "mine").await;
    publish(&broker, TOPIC, "mine").await;
    publish(&broker, TOPIC, "other").await;
    assert_eq!(seq(&next(&mut rx).await), 5);
    // The newest number on the topic, and no namespace in the body.
    assert_marker(&next(&mut rx).await, 7, 1);
}

#[tokio::test]
async fn another_subscriber_sees_no_hole() {
    let broker = SubscriptionBroker::new();
    let (slow, mut slow_rx) = mpsc::channel(1);
    let (fast, mut fast_rx) = mpsc::channel(16);
    broker.subscribe_topic(TOPIC, "slow", slow).await;
    broker.subscribe_topic(TOPIC, "fast", fast).await;
    for _ in 0..3 {
        publish(&broker, TOPIC, "a").await;
    }
    next(&mut slow_rx).await;
    assert_marker(&next(&mut slow_rx).await, 3, 2);
    publish(&broker, TOPIC, "a").await;
    for expected in 1..=4 {
        let message = next(&mut fast_rx).await;
        assert_eq!(seq(&message), expected);
        assert_eq!(message.get("gap"), None);
    }
}

#[tokio::test]
async fn a_marker_keeps_the_command_and_owner_of_the_lost_records() {
    let broker = SubscriptionBroker::new();
    let (tx, mut rx) = mpsc::channel(1);
    broker
        .subscribe_topic("noded.props.changed", "slow", tx)
        .await;
    let (publisher, _publisher_rx) = mpsc::channel(1);
    for _ in 0..2 {
        broker
            .publish_with_context(
                "noded.props.changed",
                &record("a"),
                "noded",
                publisher.clone(),
                BrokerOrigin::Mesh,
                false,
                None,
                Some("connection-1"),
            )
            .await
            .unwrap();
    }
    let first = next(&mut rx).await;
    assert_eq!(first.get("broker_service"), Some("noded"));
    let marker = next(&mut rx).await;
    assert_eq!(marker.get("command"), Some("props.changed"));
    assert_eq!(marker.get("topic"), Some("noded.props.changed"));
    assert_eq!(marker.get("type"), Some("event"));
    assert_eq!(marker.get("id"), None);
    assert_eq!(marker.get("from"), None);
    // The broker's own statement: not the publisher's origin or identity.
    assert_eq!(marker.get("broker_origin"), Some("local"));
    assert_eq!(marker.get("broker_service"), Some("noded"));
    assert_eq!(marker.get("broker_connection"), None);
    assert_eq!(marker.get("broker_principal"), None);
    assert_marker(&marker, 2, 1);
}

#[tokio::test]
async fn a_publisher_cannot_write_a_marker() {
    let broker = SubscriptionBroker::new();
    let (publisher, _publisher_rx) = mpsc::channel(1);
    let forged = BusMessage::new()
        .with_header("command", "props.changed")
        .with_header("type", "event")
        .with_header("gap", "true")
        .with_header("Gap", "true")
        .with_body(r#"{"gap":true,"lost_count":9}"#)
        .to_wire();
    let (tx, mut live) = mpsc::channel(1);
    broker.subscribe_topic(TOPIC, "live", tx).await;
    broker
        .publish(TOPIC, &forged, "producer", publisher, true)
        .await
        .unwrap();
    let (tx, mut replay) = mpsc::channel(1);
    broker.subscribe_topic(TOPIC, "later", tx).await;
    for rx in [&mut live, &mut replay] {
        let record = next(rx).await;
        assert_eq!(seq(&record), 1);
        assert!(
            !record
                .headers
                .keys()
                .any(|name| name.eq_ignore_ascii_case("gap")),
            "{record:?}"
        );
    }
}

#[tokio::test]
async fn a_marker_names_the_latest_lost_command_unless_it_is_too_long() {
    let broker = SubscriptionBroker::new();
    let (tx, mut rx) = mpsc::channel(1);
    broker.subscribe_topic(TOPIC, "slow", tx).await;
    let too_long = "x".repeat(129);
    for command in ["queued", "first.lost", "second.lost", &too_long] {
        let (publisher, _publisher_rx) = mpsc::channel(1);
        let wire = BusMessage::new()
            .with_header("command", command)
            .with_header("type", "event")
            .to_wire();
        broker
            .publish(TOPIC, &wire, "producer", publisher, command == "queued")
            .await
            .unwrap();
    }
    broker.clear(TOPIC, true).await;
    assert_eq!(next(&mut rx).await.get("command"), Some("queued"));
    let marker = next(&mut rx).await;
    // Neither the delete notice nor a name that is too long takes its place.
    assert_eq!(marker.get("command"), Some("second.lost"));
    assert_marker(&marker, 4, 4);
}

#[tokio::test]
async fn a_dropped_delete_notice_and_a_dropped_replay_are_marked() {
    let broker = SubscriptionBroker::new();
    let (publisher, _publisher_rx) = mpsc::channel(8);
    broker
        .publish(TOPIC, &record("a"), "producer", publisher, true)
        .await
        .unwrap();

    let (tx, mut rx) = mpsc::channel(1);
    tx.try_send("occupied".into()).unwrap();
    broker.subscribe_topic(TOPIC, "slow", tx).await;
    assert_eq!(rx.recv().await.unwrap(), "occupied");
    let marker = next(&mut rx).await;
    assert_eq!(marker.get("command"), Some("props.changed"));
    assert_marker(&marker, 1, 1);

    publish(&broker, TOPIC, "a").await;
    let (delivered, _) = broker.clear(TOPIC, true).await;
    assert_eq!(delivered, 0);
    assert_eq!(seq(&next(&mut rx).await), 2);
    assert_marker(&next(&mut rx).await, 2, 1);
}

fn principal() -> bus::native_session::BrokerPrincipal {
    use bus::native_session::{Assurance, BrokerPrincipal, HexBytes, PrincipalVersion};
    BrokerPrincipal {
        version: PrincipalVersion::V1,
        assurance: Assurance::LocalUnix,
        owner_node: "node-a".into(),
        unix_uid: 1000,
        unix_gid: 1000,
        peer_pid: 10,
        broker_epoch: HexBytes([1; 16]),
        connection_id: HexBytes([2; 16]),
        session: None,
    }
}

/// Publish one protected record: it carries a principal, so its traffic class
/// is `NativeSession`.
async fn publish_protected(broker: &SubscriptionBroker) -> PublishResult {
    let (publisher, _rx) = mpsc::channel(1);
    broker
        .publish_with_context(
            TOPIC,
            &record("PRIVATE"),
            "producer",
            publisher,
            BrokerOrigin::Local,
            false,
            Some(&principal()),
            Some("connection-1"),
        )
        .await
        .unwrap()
}

/// The marker for protected records names no publisher, and an observer sees
/// its metadata only, as it does for the records themselves.
#[tokio::test]
async fn a_protected_marker_has_no_principal_and_is_observed_without_its_body() {
    let observe = crate::observe::ObserveManager::new();
    observe.spawn_drainer();
    let (observer, mut observed) = mpsc::channel(32);
    observe
        .start(&observer, Some("start"), r#"{"body":"redacted"}"#)
        .unwrap();
    observed.recv().await.unwrap();
    let broker = SubscriptionBroker::with_observe(observe);
    let (tx, mut rx) = mpsc::channel(1);
    broker
        .subscribe_topic_verified(TOPIC, "slow", tx, None, true)
        .await;
    assert_eq!(publish_protected(&broker).await.delivered, 1);
    assert_eq!(publish_protected(&broker).await.dropped, 1);

    let first = next(&mut rx).await;
    assert_eq!(
        bus::native_session::read_principal(&first).unwrap(),
        Some(principal())
    );
    let marker = next(&mut rx).await;
    assert_marker(&marker, 2, 1);
    assert_eq!(bus::native_session::read_principal(&marker).unwrap(), None);
    assert_eq!(marker.get("broker_connection"), None);

    // Two records and the marker, in that order.
    let mut sizes = Vec::new();
    for _ in 0..3 {
        let event = next(&mut observed).await;
        let wire = event.to_wire();
        assert!(!wire.contains("PRIVATE"), "{wire}");
        assert!(!wire.contains("lost_count"), "{wire}");
        let body: serde_json::Value = serde_json::from_str(&event.body).unwrap();
        assert_eq!(body["payload_omitted"], "native_session_protected");
        assert!(body["payload"].is_null());
        sizes.push(body["size"].as_u64().unwrap() as usize);
    }
    assert_eq!(sizes[2], marker.to_wire().len(), "the third is the marker");
}

/// A destination that is not verified gets the same marker as one that is.
/// Neither the records nor the marker name the publisher to it.
#[tokio::test]
async fn an_unverified_destination_gets_the_marker_and_no_principal() {
    let broker = SubscriptionBroker::new();
    let (tx, mut rx) = mpsc::channel(1);
    broker.subscribe_topic(TOPIC, "tcp", tx).await;
    let (verified, mut verified_rx) = mpsc::channel(1);
    broker
        .subscribe_topic_verified(TOPIC, "unix", verified, None, true)
        .await;
    publish_protected(&broker).await;
    publish_protected(&broker).await;

    let first = next(&mut rx).await;
    assert_eq!(seq(&first), 1);
    assert_eq!(first.get("broker_principal"), None);
    let marker = next(&mut rx).await;
    assert_marker(&marker, 2, 1);
    assert_eq!(marker.get("broker_principal"), None);
    next(&mut verified_rx).await;
    assert_eq!(
        next(&mut verified_rx).await.to_wire(),
        marker.to_wire(),
        "one marker for both kinds of destination"
    );
}

/// A reader that never catches up, while the publisher goes on. A marker takes
/// the slot each read frees, so it is sent a run of them: at most one for each
/// message it reads. Every record is either delivered or counted.
#[tokio::test]
async fn a_reader_that_stays_behind_is_told_of_every_loss() {
    const PUBLISHED: u64 = 20_000;
    const PER_READ: u64 = 10;
    let broker = SubscriptionBroker::new();
    let (tx, mut rx) = mpsc::channel(8);
    broker.subscribe_topic(TOPIC, "slow", tx).await;

    let (mut records, mut markers, mut lost, mut at) = (0u64, 0u64, 0u64, 0u64);
    let mut take = |message: BusMessage| {
        if message.get("gap") == Some("true") {
            let body: serde_json::Value = serde_json::from_str(&message.body).unwrap();
            let count = body["lost_count"].as_u64().unwrap();
            assert_eq!(seq(&message), at + count, "a marker ends its own gap");
            lost += count;
            markers += 1;
        } else {
            assert_eq!(seq(&message), at + 1, "a hole with no marker");
            records += 1;
        }
        at = seq(&message);
    };

    let started = Instant::now();
    for n in 1..=PUBLISHED {
        publish(&broker, TOPIC, "a").await;
        if n % PER_READ == 0 {
            take(next(&mut rx).await);
            settle().await;
        }
    }
    let elapsed = started.elapsed();
    while let Ok(wire) = rx.try_recv() {
        take(bus::parse(&wire).unwrap());
        settle().await;
    }

    assert_eq!(at, PUBLISHED);
    assert_eq!(records + lost, PUBLISHED);
    assert_eq!(waiters(&broker), 0);
    // One per read, and what the queue still held at the end.
    assert!(markers <= PUBLISHED / PER_READ + 9, "{markers} markers");
    println!(
        "{PUBLISHED} records, one read for every {PER_READ}: {records} delivered, \
         {lost} lost, {markers} markers, {:.0} markers/s",
        markers as f64 / elapsed.as_secs_f64()
    );
}

/// Publishers on several threads against readers that keep falling behind. A
/// marker's number is only true if no fan-out is still running below it, so
/// nothing at or below it may follow, and every record is still accounted for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_marker_is_never_followed_by_a_record_it_already_covers() {
    const PUBLISHERS: u64 = 4;
    const EACH: u64 = 2_000;
    let broker = Arc::new(SubscriptionBroker::new());
    let mut readers = Vec::new();
    for reader in 0..3 {
        let (tx, mut rx) = mpsc::channel(4);
        broker
            .subscribe_topic(TOPIC, &format!("slow-{reader}"), tx)
            .await;
        readers.push(tokio::spawn(async move {
            let (mut accounted, mut markers, mut covered) = (0u64, 0u64, 0u64);
            while accounted < PUBLISHERS * EACH {
                let message = next(&mut rx).await;
                if message.get("gap") == Some("true") {
                    let body: serde_json::Value = serde_json::from_str(&message.body).unwrap();
                    accounted += body["lost_count"].as_u64().unwrap();
                    markers += 1;
                    assert!(seq(&message) > covered, "markers go forward");
                    covered = seq(&message);
                } else {
                    accounted += 1;
                    assert!(
                        seq(&message) > covered,
                        "record {} came after a marker for {covered}",
                        seq(&message)
                    );
                }
                tokio::task::yield_now().await;
            }
            (accounted, markers)
        }));
    }
    let publishers: Vec<_> = (0..PUBLISHERS)
        .map(|_| {
            let broker = broker.clone();
            tokio::spawn(async move {
                for _ in 0..EACH {
                    publish(&broker, TOPIC, "a").await;
                }
            })
        })
        .collect();
    for publisher in publishers {
        publisher.await.unwrap();
    }
    let mut markers = 0;
    for reader in readers {
        let (accounted, seen) = reader.await.unwrap();
        assert_eq!(accounted, PUBLISHERS * EACH);
        markers += seen;
    }
    assert!(markers > 0, "no reader fell behind, so nothing was tested");
}

#[tokio::test]
async fn a_million_drops_hold_one_count_and_one_waiter() {
    let broker = SubscriptionBroker::new();
    let (tx, mut rx) = mpsc::channel(4);
    let (id, ..) = broker
        .subscribe_topic_verified(TOPIC, "stuck", tx, None, true)
        .await;
    let wire = record("a");
    let message = bus::parse(&wire).unwrap();
    let lost = gap::Record::of(&message, Default::default());
    let inner = broker.inner.read().await;
    let sub = &inner.subscriptions[&id];
    for _ in 0..1_000_004 {
        let _ = broker.offer(sub, &wire, lost);
    }
    assert_eq!(rx.len(), 4);
    assert_eq!(waiters(&broker), 1);
    assert_eq!(sub.gap.lock().unwrap().lost, 1_000_000);

    // The count stops at the top instead of wrapping to "nothing pending".
    sub.gap.lock().unwrap().lost = u64::MAX - 1;
    for _ in 0..2 {
        let _ = broker.offer(sub, &wire, lost);
    }
    assert_eq!(sub.gap.lock().unwrap().lost, u64::MAX);
    drop(inner);

    for _ in 0..4 {
        next(&mut rx).await;
    }
    assert_eq!(
        next(&mut rx).await.body.trim_end(),
        format!(r#"{{"gap":true,"lost_count":{}}}"#, u64::MAX)
    );
}
