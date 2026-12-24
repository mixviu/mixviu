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
