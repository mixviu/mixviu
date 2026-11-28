// SPDX-License-Identifier: MIT OR Apache-2.0
//! Identical Unix request workload for pre-projection, round 3 and round 4.
//! Run alone on one worker in release mode; no active observe subscriptions.
//! Command: cargo test --release --locked -p noded --test history_roundtrip -- --ignored --nocapture
//! Client and broker runtimes both use four workers; CPU affinity is unpinned.
//! The client is pinned by the tokio::test worker_threads attribute below.
use bus::wire::BusMessage;
use futures_util::{SinkExt, StreamExt};
use std::time::{Duration, Instant};
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};

type Socket = WebSocketStream<tokio::net::UnixStream>;

struct Broker {
    child: std::process::Child,
    root: std::path::PathBuf,
}

impl Drop for Broker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if std::thread::panicking() {
            eprintln!(
                "round-trip broker log: {}",
                self.root.join("broker.log").display()
            );
        } else {
            std::fs::remove_dir_all(&self.root).unwrap();
        }
    }
}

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
    for dir in ["etc", "var", "run", "home"] {
        std::fs::create_dir(root.join(dir)).unwrap();
    }
    let endpoint = root.join("run/bus.sock");
    let names: Vec<_> = (0..40).map(|i| format!("example{i}")).collect();
    let config = root.join("etc/node.conf.mix");
    std::fs::write(
        &config,
        serde_json::to_vec(&serde_json::json!({
            "node":"alpha", "wg_ip":"127.0.0.1",
            "noded":{"port":0,"unix_socket":endpoint,"admission":"off",
                "frame_policy":"observe","history_allowlist":names}
        }))
        .unwrap(),
    )
    .unwrap();
    let log = std::fs::File::create(root.join("broker.log")).unwrap();
    let child = std::process::Command::new(env!("CARGO_BIN_EXE_noded"))
        .args(["serve", "--no-monitor", "--no-log"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TOKIO_WORKER_THREADS", "4")
        .env("HOME", root.join("home"))
        .env("MIX_ETC", root.join("etc"))
        .env("MIX_VAR", root.join("var"))
        .env("MIX_RUN", root.join("run"))
        .env("MIX_NODE_CONFIG", config)
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .unwrap();
    let mut broker = Broker { child, root };
    let deadline = Instant::now() + Duration::from_secs(10);
    while !endpoint.exists() {
        assert!(broker.child.try_wait().unwrap().is_none(), "broker exited");
        assert!(Instant::now() < deadline, "broker readiness timeout");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let manifest = serde_json::to_string(
        &(0..50)
            .map(|i| format!("example.command{i}"))
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let mut clients = Vec::new();
    for name in &names {
        let connect_deadline = Instant::now() + Duration::from_secs(2);
        let stream = loop {
            match tokio::net::UnixStream::connect(&endpoint).await {
                Ok(stream) => break stream,
                Err(error)
                    if error.kind() == std::io::ErrorKind::ConnectionRefused
                        && Instant::now() < connect_deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(error) => panic!("Unix connect failed: {error}"),
            }
        };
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
        "UNIX_ROUNDTRIP median_ns={:.0} requests_per_second={:.0} subscriptions=0 min_ns={:.0} max_ns={:.0} broker_workers=4 client_workers=4 cpu_affinity=unpinned",
        samples[4],
        1e9 / samples[4],
        samples[0],
        samples[8]
    );
    drop(clients);
    drop(broker);
}
