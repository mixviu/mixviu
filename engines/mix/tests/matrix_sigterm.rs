// SPDX-License-Identifier: MIT OR Apache-2.0
//! The real Matrix citizen, a private broker and a held HTTP /sync. No units.
#![cfg(target_os = "linux")]
use serde_json::json;
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

struct Server {
    origin: String,
    held: mpsc::Receiver<String>,
    stop: Arc<AtomicBool>,
    body_hold: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let (tx, held) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let body_hold = Arc::new(AtomicBool::new(false));
        let partial = body_hold.clone();
        let thread = std::thread::spawn(move || {
            let mut connections: Vec<TcpStream> = Vec::new();
            while !stopped.load(Ordering::Relaxed) {
                let (mut socket, _) = match listener.accept() {
                    Ok(socket) => socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    Err(error) => panic!("fixture accept: {error}"),
                };
                socket
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    if socket.read(&mut byte).unwrap() == 0 {
                        break;
                    }
                    request.push(byte[0]);
                    assert!(request.len() < 16384);
                }
                let request = String::from_utf8(request).unwrap();
                let path = request.split_whitespace().nth(1).unwrap();
                let body = if path.ends_with("/account/whoami") {
                    json!({"user_id":"@agent:example.org"})
                } else if path.starts_with("/_matrix/client/v3/sync?") || path == "/held" {
                    if path.contains("since=") || path == "/held" {
                        if partial.load(Ordering::Relaxed) {
                            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{").unwrap();
                        }
                        tx.send(path.to_owned()).unwrap();
                        connections.push(socket);
                        continue;
                    }
                    json!({"next_batch":"checkpoint-1"})
                } else {
                    panic!("unexpected Matrix request {path}");
                };
                let body = body.to_string();
                write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        Self {
            origin,
            held,
            stop,
            body_hold,
            thread: Some(thread),
        }
    }
}

#[test]
fn every_serve_http_wait_stops_on_sigterm() {
    let started = Instant::now();
    let dir = tempfile::tempdir().unwrap();
    let broker = test_broker::Broker::start();
    let server = Server::start();
    let node = dir.path().join("node.conf.mix");
    std::fs::write(
        &node,
        format!("noded: {{unix_socket: {:?}}}\n", broker.endpoint),
    )
    .unwrap();
    let url = format!("{}/held", server.origin);
    for (kind, call) in [
        ("get", format!("http_get({url:?}, {{timeout:40}})")),
        (
            "post",
            format!("http_post({url:?}, \"payload\", {{timeout:40}})"),
        ),
        (
            "request",
            format!("http_request(\"GET\", {url:?}, {{timeout:40}})"),
        ),
        (
            "idle",
            format!("http_get({url:?}, {{timeout:40,idle_timeout:30}})"),
        ),
        (
            "stream",
            format!("http_stream(\"GET\", {url:?}, fn($line)=true)"),
        ),
    ] {
        for asynchronous in [false, true] {
            server.body_hold.store(asynchronous, Ordering::Relaxed);
            let script = dir.path().join("http.mix");
            let source = format!(
                "$fetch=fn()={call}\n{}\n",
                if asynchronous {
                    "on bus.connected async\n $response=$fetch()\nend"
                } else {
                    "$response=$fetch()"
                }
            );
            std::fs::write(&script, source).unwrap();
            let log = dir.path().join("http.log");
            let mut citizen = Citizen(
                Command::new(env!("CARGO_BIN_EXE_mix"))
                    .args(["--no-prelude", "--serve"])
                    .arg(&script)
                    .args(["--name", "http-stop"])
                    .env("MIX_NODE_CONFIG", &node)
                    .env("MIX_ETC", dir.path())
                    .env("MIX_STATS", "off")
                    .env_remove("MIX_NODED_URL")
                    .env_remove("MIX_BUS_SOCKET")
                    .env_remove("MIX_SESSION_FD")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(std::fs::File::create(&log).unwrap())
                    .spawn()
                    .unwrap(),
            );
            server
                .held
                .recv_timeout(Duration::from_secs(2))
                .unwrap_or_else(|error| {
                    panic!(
                        "{kind} async={asynchronous} did not enter HTTP: {error}; {}",
                        std::fs::read_to_string(&log).unwrap()
                    );
                });
            let stopped = Instant::now();
            assert_eq!(
                unsafe { libc::kill(citizen.0.id() as i32, libc::SIGTERM) },
                0
            );
            let status = loop {
                if let Some(status) = citizen.0.try_wait().unwrap() {
                    break status;
                }
                assert!(
                    stopped.elapsed() < Duration::from_secs(2),
                    "{kind} async={asynchronous} did not stop"
                );
                std::thread::sleep(Duration::from_millis(2));
            };
            assert!(
                status.success(),
                "{kind} async={asynchronous}: {status}; {}",
                std::fs::read_to_string(&log).unwrap()
            );
            println!(
                "{kind} async={asynchronous}: clean stop in {:?}",
                stopped.elapsed()
            );
        }
    }
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "standalone service-test budget"
    );
}
impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}
struct Citizen(Child);
impl Drop for Citizen {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn matrix_sigterm_cancels_held_sync_and_preserves_checkpoint() {
    let started = Instant::now();
    let dir = tempfile::tempdir().unwrap();
    let broker = test_broker::Broker::start();
    let server = Server::start();
    let config = dir.path().join("config/mix");
    std::fs::create_dir_all(&config).unwrap();
    let token = dir.path().join("token");
    std::fs::write(&token, "fixture-token").unwrap();
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(
        config.join("matrix.conf.mix"),
        json!({"homeserver":server.origin,"user_id":"@agent:example.org","token_file":token})
            .to_string(),
    )
    .unwrap();
    let node = dir.path().join("node.conf.mix");
    std::fs::write(
        &node,
        format!("noded: {{unix_socket: {:?}}}\n", broker.endpoint),
    )
    .unwrap();
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../services/matrix/scripts/matrix.mix");
    let checkpoint = dir.path().join("state/mix/matrix/state.json");
    let mut saved = None;
    for launch in 0..2 {
        server.body_hold.store(launch == 1, Ordering::Relaxed);
        let log = dir.path().join(format!("citizen-{launch}.log"));
        let mut citizen = Citizen(
            Command::new(env!("CARGO_BIN_EXE_mix"))
                .args(["--no-prelude", "--serve"])
                .arg(&script)
                .args(["--name", "matrix"])
                .env("XDG_CONFIG_HOME", dir.path().join("config"))
                .env("XDG_STATE_HOME", dir.path().join("state"))
                .env("MIX_NODE_CONFIG", &node)
                .env("MIX_ETC", dir.path())
                .env("MIX_STATS", "off")
                .env_remove("MIX_NODED_URL")
                .env_remove("MIX_BUS_SOCKET")
                .env_remove("MIX_SESSION_FD")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(std::fs::File::create(&log).unwrap())
                .spawn()
                .unwrap(),
        );
        let path = server
            .held
            .recv_timeout(Duration::from_secs(2))
            .unwrap_or_else(|error| {
                panic!(
                    "held /sync not reached: {error}; {}",
                    std::fs::read_to_string(&log).unwrap()
                );
            });
        assert!(path.contains("since=checkpoint-1"), "{path}");
        let bytes = std::fs::read(&checkpoint).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["since"],
            "checkpoint-1"
        );
        if let Some(saved) = &saved {
            assert_eq!(&bytes, saved, "restart changed committed checkpoint");
        }
        let stopped = Instant::now();
        assert_eq!(
            unsafe { libc::kill(citizen.0.id() as i32, libc::SIGTERM) },
            0
        );
        let status = loop {
            if let Some(status) = citizen.0.try_wait().unwrap() {
                break status;
            }
            assert!(
                stopped.elapsed() < Duration::from_secs(2),
                "SIGTERM exceeded 2 s during held /sync; {}",
                std::fs::read_to_string(&log).unwrap()
            );
            std::thread::sleep(Duration::from_millis(2));
        };
        assert!(
            status.success(),
            "systemd stop must be clean: {status}; {}",
            std::fs::read_to_string(&log).unwrap()
        );
        assert_eq!(
            std::fs::read(&checkpoint).unwrap(),
            bytes,
            "cancelled poll changed checkpoint"
        );
        assert!(
            server.held.try_recv().is_err(),
            "shutdown started another HTTP poll"
        );
        println!(
            "Matrix launch {launch}: held /sync SIGTERM -> clean exit in {:?}; checkpoint intact",
            stopped.elapsed()
        );
        saved = Some(bytes);
    }
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "standalone service-test budget"
    );
}
