// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! When a native consumer reads `settings.get`, counted at the broker: once
//! at bootstrap, gap and reconnect, never for an ordinary delivered revision.
#![cfg(feature = "native")]

use bus::native_client::{ConnState, IncomingCommand};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use settings::{
    Binding, Desktop, Revision, Snapshot,
    consumer::{Consumer, Work, WorkKind},
    native, topics,
};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

fn binding() -> Binding {
    Binding {
        instance: "fixture".into(),
        profile: "default".into(),
    }
}

fn snapshot(revision: u64, incarnation: &str, text_scale: f64) -> Snapshot {
    let values =
        settings::registry::Values::from([("accessibility.text_scale".into(), json!(text_scale))]);
    let authored = Snapshot {
        schema: settings::SCHEMA,
        interpretation_revision: design::INTERPRETATION_REVISION,
        binding: binding(),
        incarnation: incarnation.into(),
        revision: Revision(revision),
        design_revision: Revision(1),
        source_digest: settings::source_digest(settings::EMBEDDED_DEFAULT_SOURCE),
        effective: settings::resolve::values::resolve(&values, settings::EMBEDDED_DEFAULT_SOURCE)
            .unwrap(),
        desktop: Desktop::default(),
        values,
    };
    // The wire form carries values and the decoder derives the rest, so the
    // fixture is what a consumer sees.
    settings::compact::decode(compact(&authored)).unwrap()
}

fn compact(snapshot: &Snapshot) -> Value {
    serde_json::to_value(settings::compact::encode_values(snapshot, &snapshot.values).unwrap())
        .unwrap()
}

/// The topic frame as noded delivers it, owner stamp included.
fn delivery(snapshot: &Snapshot) -> String {
    let topic = topics::snapshot_topic("default");
    let mut frame = bus::BusMessage::new()
        .with_header("from", "noded")
        .with_header("command", &topic)
        .with_header("topic", &topic)
        .with_header("broker_service", "settingsd");
    frame.body = compact(snapshot).to_string();
    frame.to_wire()
}

enum Push {
    Frame(String),
    Disconnect,
}

#[derive(Default)]
struct Counters {
    reads: AtomicUsize,
    read_bytes: AtomicUsize,
}

/// A broker that retains the authority's snapshot, delivers it on subscribe
/// and answers `settings.get` from it.
async fn broker(
    listener: tokio::net::TcpListener,
    authority: Arc<Mutex<Snapshot>>,
    counters: Arc<Counters>,
    mut push: mpsc::UnboundedReceiver<Push>,
) {
    loop {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        loop {
            let frame = tokio::select! {
                frame = ws.next() => frame,
                push = push.recv() => {
                    match push {
                        Some(Push::Frame(frame)) => {
                            ws.send(Message::Text(frame.into())).await.unwrap();
                            continue;
                        }
                        Some(Push::Disconnect) => break,
                        None => return,
                    }
                }
            };
            let Some(Ok(Message::Text(text))) = frame else {
                break;
            };
            let request = bus::parse(&text).unwrap();
            let command = request.get("command").unwrap_or("");
            let Some(id) = request.get("id") else {
                continue;
            };
            let mut reply = bus::BusMessage::new()
                .with_header("type", "response")
                .with_header("from", "settingsd")
                .with_header("command", command)
                .with_header("id", id)
                .with_header("rc", "0");
            reply.body = "{}".into();
            if command == "settings.get" {
                let current = authority.lock().unwrap().clone();
                reply.body = json!({"status":"current", "snapshot": compact(&current)}).to_string();
            }
            let wire = reply.to_wire();
            if command == "settings.get" {
                counters.reads.fetch_add(1, Ordering::SeqCst);
                counters.read_bytes.fetch_add(wire.len(), Ordering::SeqCst);
            }
            ws.send(Message::Text(wire.into())).await.unwrap();
            if command == "topic.subscribe"
                && request.get("name") == Some(topics::snapshot_topic("default").as_str())
            {
                let retained = delivery(&authority.lock().unwrap().clone());
                ws.send(Message::Text(retained.into())).await.unwrap();
            }
        }
    }
}

/// Run returned work to completion, as the compositor's chrome task does.
async fn drive(consumer: &mut Consumer, client: &native::Client, mut work: Option<Work>) {
    while let Some(current) = work.take() {
        let result = native::execute(client, &current).await;
        work = consumer.complete(&current, result);
    }
}

async fn next(incoming: &mut mpsc::UnboundedReceiver<IncomingCommand>) -> IncomingCommand {
    tokio::time::timeout(Duration::from_secs(5), incoming.recv())
        .await
        .expect("delivery")
        .expect("open")
}

/// Feed every retained delivery still on its way; none may ask for work.
async fn settle(consumer: &mut Consumer, incoming: &mut mpsc::UnboundedReceiver<IncomingCommand>) {
    while let Ok(Some(command)) =
        tokio::time::timeout(Duration::from_millis(500), incoming.recv()).await
    {
        assert!(consumer.native_delivery(&command).is_none());
    }
}

fn activate(consumer: &mut Consumer) {
    let update = consumer.pending().expect("staged").clone();
    assert!(consumer.acknowledge(&update));
}

#[tokio::test]
async fn a_delivered_revision_is_applied_without_a_read() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/ws", listener.local_addr().unwrap());
        let authority = Arc::new(Mutex::new(snapshot(1, "a", 1.1)));
        let counters = Arc::new(Counters::default());
        let (push, pushed) = mpsc::unbounded_channel();
        let broker = tokio::spawn(broker(
            listener,
            authority.clone(),
            counters.clone(),
            pushed,
        ));
        let reads = || counters.reads.load(Ordering::SeqCst);

        let client = native::Client::connect("fixture", &url).await.unwrap();
        let mut incoming = client.incoming().unwrap();
        let mut states = client.subscribe_state();
        let mut consumer = Consumer::for_shell(binding()).unwrap();

        // Bootstrap: the retained delivery alone confirms nothing, so one read.
        let work = consumer.connected(client.connection_generation());
        drive(&mut consumer, &client, work).await;
        let retained = next(&mut incoming).await;
        assert!(consumer.native_delivery(&retained).is_none());
        assert_eq!(reads(), 1, "bootstrap");
        assert!(consumer.is_confirmed());
        activate(&mut consumer);

        // An ordinary revision is installed from the delivery itself.
        let second = snapshot(2, "a", 1.2);
        *authority.lock().unwrap() = second.clone();
        let frame = delivery(&second);
        let delivery_bytes = frame.len();
        push.send(Push::Frame(frame)).ok().unwrap();
        let command = next(&mut incoming).await;
        assert!(
            consumer.native_delivery(&command).is_none(),
            "no read asked"
        );
        activate(&mut consumer);
        assert_eq!(consumer.applied().unwrap(), &second);
        assert_eq!(reads(), 1, "a delivered revision is not re-read");

        // An older or repeated delivery changes nothing and asks for nothing.
        for old in [snapshot(1, "a", 1.1), second.clone()] {
            push.send(Push::Frame(delivery(&old))).ok().unwrap();
            let command = next(&mut incoming).await;
            assert!(consumer.native_delivery(&command).is_none());
            assert_eq!(consumer.current().unwrap(), &second);
        }
        assert_eq!(reads(), 1, "stale and duplicate");

        // A reported gap is one read.
        let work = consumer.lost();
        assert_eq!(work.as_ref().map(Work::kind), Some(WorkKind::Read));
        drive(&mut consumer, &client, work).await;
        assert_eq!(reads(), 2, "gap");
        assert!(consumer.is_confirmed());

        // A reconnect is one read, however many retained frames the replayed
        // and fresh subscriptions bring.
        let generation = client.connection_generation();
        push.send(Push::Disconnect).ok().unwrap();
        while client.connection_generation() == generation
            || *states.borrow_and_update() != ConnState::Connected
        {
            states.changed().await.unwrap();
        }
        consumer.disconnected();
        let work = consumer.connected(client.connection_generation());
        drive(&mut consumer, &client, work).await;
        settle(&mut consumer, &mut incoming).await;
        assert_eq!(reads(), 3, "reconnect");
        assert!(consumer.is_confirmed());

        // What the read guards: a frame from another store's history is not
        // taken on the topic's word. The authority decides.
        push.send(Push::Frame(delivery(&snapshot(9, "retired", 1.5))))
            .ok()
            .unwrap();
        let command = next(&mut incoming).await;
        let work = consumer.native_delivery(&command);
        assert_eq!(consumer.current().unwrap(), &second, "not installed");
        assert_eq!(work.as_ref().map(Work::kind), Some(WorkKind::Read));
        drive(&mut consumer, &client, work).await;
        assert_eq!(consumer.current().unwrap(), &second);
        assert_eq!(reads(), 4, "unknown incarnation");

        let read_bytes = counters.read_bytes.load(Ordering::SeqCst) / reads();
        println!(
            "MEASURE delivery_bytes={delivery_bytes} read_reply_bytes={read_bytes} \
             per_revision={delivery_bytes} per_start_or_reconnect={}",
            delivery_bytes + read_bytes
        );
        client.shutdown().await;
        broker.abort();
    })
    .await
    .unwrap();
}
