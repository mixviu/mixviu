// SPDX-License-Identifier: MIT OR Apache-2.0
//! Identical Unix request workload for pre-projection, round 3 and round 4.
//! Run alone on one worker in release mode; no active observe subscriptions.
use bus::wire::BusMessage;
use futures_util::{SinkExt, StreamExt};
use std::time::{Duration, Instant};
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};

type Socket = WebSocketStream<tokio::net::UnixStream>;

async fn call(socket: &mut Socket, command: &str, body: &str) {
    let request = BusMessage::new()
        .with_header("type", "request")
        .with_header("id", "example-request")
        .with_header("to", "noded")
        .with_header("command", command)
        .with_body(body);
    socket
        .send(Message::Text(request.to_wire().into()))
        .await
        .unwrap();
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Message::Text(wire) = frame {
            let response = bus::wire::parse(&wire).unwrap();
            if response.get("type") == Some("response")
                && response.get("id") == Some("example-request")
            {
                assert_eq!(response.get("rc"), Some("0"), "{wire}");
                break;
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "worker-only Unix round-trip measurement"]
async fn desk_registry_unix_roundtrips() {
    let root =
        std::env::temp_dir().join(format!("noded-roundtrip-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&root).unwrap();
    let endpoint = root.join("bus.sock");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let listen = listener.local_addr().unwrap().to_string();
    let names: Vec<_> = (0..40).map(|i| format!("example{i}")).collect();
    let mut network = config::node::NodedConfig::default();
    network
        .extra
        .insert("history_allowlist".into(), serde_json::json!(names));
    let (ready, waiting) = tokio::sync::oneshot::channel();
    let broker = tokio::spawn(noded::run_on(
        noded::RunConfig {
            network: Some(network),
            unix_socket: Some(endpoint.clone()),
            pending_grants_per_parent: 32,
            listen,
            node: "alpha".into(),
            mesh_addr: "127.0.0.1".into(),
            mesh_config_path: None,
            spec_dir: None,
            admission_mode: config::node::AdmissionMode::Off,
            frame_policy: config::node::AdmissionMode::Observe,
        },
        listener,
        ready,
    ));
    waiting.await.unwrap();
    let manifest = serde_json::to_string(
        &(0..50)
            .map(|i| format!("example.command{i}"))
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let mut clients = Vec::new();
    for name in &names {
        let stream = tokio::net::UnixStream::connect(&endpoint).await.unwrap();
        let (mut socket, _) = tokio_tungstenite::client_async("ws://localhost/ws", stream)
            .await
            .unwrap();
        let register = BusMessage::new()
            .with_header("type", "request")
            .with_header("id", "example-register")
            .with_header("to", "noded")
            .with_header("from", name)
            .with_header("command", "noded.register");
        socket
            .send(Message::Text(register.to_wire().into()))
            .await
            .unwrap();
        loop {
            if let Message::Text(wire) = socket.next().await.unwrap().unwrap() {
                let response = bus::wire::parse(&wire).unwrap();
                if response.get("id") == Some("example-register") {
                    assert_eq!(response.get("rc"), Some("0"));
                    break;
                }
            }
        }
        call(&mut socket, "noded.commands.set", &manifest).await;
        clients.push(socket);
    }
    for _ in 0..2000 {
        call(&mut clients[0], "noded.ping", "").await;
    }
    let mut samples = Vec::new();
    for round in 0..9 {
        let started = Instant::now();
        for i in 0..10_000 {
            call(&mut clients[i % 40], "noded.ping", "").await;
        }
        let ns = started.elapsed().as_nanos() as f64 / 10_000.0;
        samples.push(ns);
        println!(
            "UNIX_ROUNDTRIP round={round} services=40 commands_per_service=50 requests=10000 ns_per_request={ns:.0}"
        );
    }
    samples.sort_by(f64::total_cmp);
    println!(
        "UNIX_ROUNDTRIP median_ns={:.0} requests_per_second={:.0} subscriptions=0",
        samples[4],
        1e9 / samples[4]
    );
    drop(clients);
    broker.abort();
    let _ = broker.await;
    std::fs::remove_dir_all(root).unwrap();
}
