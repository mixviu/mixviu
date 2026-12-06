// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! Tests-only embedding of the real noded, with no broker source refactor.
//! Keep module paths pointed at production sources: no simulated session RPCs.
//! Fixture clients omit environment/system candidates when their socket is absent.
// The library disables unit tests ([lib] test = false), but
// `cargo build --all-targets` still builds its lib-test target. Under cfg(test)
// the embedded noded and session_fd sources compile their own test modules,
// which need noded's dev-dependencies. Build that target as an empty crate.
#![cfg(not(test))]
#![allow(dead_code)]

// Compile the real handoff as library code, without pulling Term's desktop
// teletypewriter tests into the main workspace's Mix integration target.
#[path = "session_fd.rs"]
pub mod session_fd;

#[path = "../../../services/noded/src/admission.rs"]
mod admission;
#[path = "../../../services/noded/src/authority.rs"]
mod authority;
#[path = "../../../services/noded/src/discovery.rs"]
mod discovery;
#[path = "../../../services/noded/src/native_ingress.rs"]
mod native_ingress;
#[path = "../../../services/noded/src/noded.rs"]
mod noded;
#[path = "../../../services/noded/src/observe.rs"]
mod observe;
#[path = "../../../services/noded/src/props.rs"]
mod props;
#[path = "../../../services/noded/src/props_reservation.rs"]
mod props_reservation;
#[path = "../../../services/noded/src/protection.rs"]
mod protection;
#[path = "../../../services/noded/src/routing.rs"]
mod routing;
#[path = "../../../services/noded/src/spec.rs"]
mod spec;
#[path = "../../../services/noded/src/spec_release.rs"]
mod spec_release;
#[path = "../../../services/noded/src/subscription.rs"]
mod subscription;
#[path = "../../../services/noded/src/tls_ingress.rs"]
mod tls_ingress;

use std::path::PathBuf;
use std::time::Duration;

/// Used only in an isolated acceptance subprocess so actual broker diagnostic
/// logging is included in the parent's stdout/stderr confidentiality check.
pub fn trace_to_stderr() {
    use tracing_subscriber::prelude::*;
    let targets = tracing_subscriber::filter::Targets::new()
        .with_target("test_broker", tracing::Level::TRACE)
        .with_target("::bus::native_client", tracing::Level::TRACE)
        .with_target("term", tracing::Level::TRACE);
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_filter(targets),
        )
        .try_init()
        .unwrap();
}

pub struct Broker {
    pub endpoint: PathBuf,
    pub url: String,
    root: FixtureDirectory,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    worker: Option<std::thread::JoinHandle<()>>,
    pause: Option<tokio::sync::mpsc::UnboundedSender<PauseRequest>>,
    grant_limit: usize,
    /// Fixed loopback TCP port for bounce-stable restarts (the serve-reload
    /// fixture needs the citizen's cached broker URL to come back at the
    /// SAME address). `None` binds an ephemeral port — the race-free default.
    tcp_port: Option<u16>,
}

/// Own cleanup from the moment mkdir succeeds, including constructor unwinds.
struct FixtureDirectory(PathBuf);
impl Drop for FixtureDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

type PauseRequest = (
    std::sync::mpsc::SyncSender<()>,
    std::sync::mpsc::Receiver<()>,
);
pub struct Paused(std::sync::mpsc::SyncSender<()>);
impl Drop for Paused {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

impl Default for Broker {
    fn default() -> Self {
        Self::start()
    }
}

impl Broker {
    pub fn start() -> Self {
        Self::with_grant_limit(32)
    }

    pub fn with_grant_limit(grant_limit: usize) -> Self {
        Self::new(grant_limit, false)
    }

    /// Choose and own an ephemeral loopback listener atomically, then reuse its
    /// port on every bounce. No caller-side port probe or initial rebind.
    pub fn bounce_stable() -> Self {
        Self::new(32, true)
    }

    pub fn tcp_port(&self) -> u16 {
        self.url
            .strip_prefix("ws://127.0.0.1:")
            .unwrap()
            .strip_suffix("/ws")
            .unwrap()
            .parse()
            .unwrap()
    }

    fn new(grant_limit: usize, bounce_stable: bool) -> Self {
        use std::os::unix::fs::DirBuilderExt;
        use std::os::unix::fs::PermissionsExt;
        // This is shared Unix ingress, not private scratch space. TMPDIR may
        // have 0700 ancestors, symlinks or a path longer than sockaddr_un.
        // BUS-013 deliberately rejects private ancestors; never widen a job's
        // directory. Keep this short endpoint under the system sticky root,
        // independently of TMPDIR. Other test scratch files still honour it.
        let root =
            PathBuf::from("/tmp").join(format!("term-native-{:032x}", rand::random::<u128>()));
        // Start private even with umask 000; only publish traversal once owned.
        // create (not create_dir_all) fails closed on an existing path.
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .unwrap_or_else(|error| {
                panic!(
                    "create native fixture directory {}: {error}",
                    root.display()
                )
            });
        let root = FixtureDirectory(root);
        // BUS-013 requires user-traversable, broker-owned ancestors. A 0700
        // directory deliberately disables noded's native profile; TCP readiness
        // alone cannot establish that a native-session fixture is usable.
        std::fs::set_permissions(&root.0, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut broker = Self {
            endpoint: root.0.join("bus.sock"),
            root,
            url: String::new(),
            stop: None,
            worker: None,
            pause: None,
            grant_limit,
            tcp_port: None,
        };
        let tcp = Self::bind_tcp(0);
        if bounce_stable {
            broker.tcp_port = Some(tcp.local_addr().unwrap().port());
        }
        broker.boot(tcp);
        broker
    }

    pub fn options(&self) -> ::bus::native_client::UnixConnectOptions {
        let mut options =
            ::bus::native_client::UnixConnectOptions::new(::bus::native_client::BrokerAccount {
                // Real kernel credentials of the embedded broker, not a wire claim.
                uid: unsafe { libc::geteuid() },
                gid: unsafe { libc::getegid() },
            });
        options.endpoint = Some(self.endpoint.clone());
        options.default_endpoints = Vec::new();
        options.require_native_session = true;
        options
    }

    fn bind_tcp(port: u16) -> std::net::TcpListener {
        // Bound here and handed to noded as-is. Probing `:0`, dropping the
        // socket and passing only the number let another socket (a parallel
        // test's outbound connection, say) take the port first; noded's bind
        // then failed, `run` returned before readiness, and the whole test
        // binary aborted on the fallout — 3 first runs in 8 on cbc2/cbc3.
        // Both the first listener and its replacement need REUSEADDR:
        // closed connections may retain this address in TIME_WAIT during
        // a bounce. Live listeners still exclude another broker's bind.
        let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None)
            .expect("test-broker TCP socket");
        socket
            .set_reuse_address(true)
            .expect("test-broker reuseaddr");
        socket
            .bind(&std::net::SocketAddr::from(([127, 0, 0, 1], port)).into())
            .expect("test-broker TCP port was taken by another process");
        socket.listen(128).expect("test-broker TCP listen");
        let tcp = std::net::TcpListener::from(socket);
        tcp.set_nonblocking(true).unwrap();
        tcp
    }

    fn boot(&mut self, tcp: std::net::TcpListener) {
        let listen = tcp.local_addr().unwrap().to_string();
        self.url = format!("ws://{listen}/ws");
        let endpoint = self.endpoint.clone();
        let options = self.options();
        let url = self.url.clone();
        let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel();
        let (pause_tx, mut pause_rx) = tokio::sync::mpsc::unbounded_channel::<PauseRequest>();
        self.pause = Some(pause_tx);
        let grant_limit = self.grant_limit;
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
        self.stop = Some(stop_tx);
        self.worker = Some(std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let (tx, rx) = tokio::sync::oneshot::channel();
                let tcp = tokio::net::TcpListener::from_std(tcp).unwrap();
                let broker = tokio::spawn(noded::run_on(
                    noded::RunConfig {
                        network: None,
                        unix_socket: Some(endpoint),
                        pending_grants_per_parent: grant_limit,
                        listen,
                        node: "test-node".into(),
                        mesh_addr: "127.0.0.1".into(),
                        mesh_config_path: None,
                        spec_dir: None,
                        admission_mode: config::node::AdmissionMode::Off,
                        frame_policy: config::node::AdmissionMode::Observe,
                    },
                    tcp,
                    tx,
                ));
                match tokio::time::timeout(Duration::from_secs(5), rx).await {
                    Ok(Ok(())) => {}
                    // run() returned before readiness: say why, instead of
                    // leaving boot() to report only a closed channel.
                    Ok(Err(_)) => {
                        let reason = match broker.await {
                            Ok(Err(error)) => format!("{error:#}"),
                            Ok(Ok(())) => "returned Ok before readiness".into(),
                            Err(error) => format!("task failed: {error}"),
                        };
                        let _ = ready_tx.send(Err(format!("embedded noded exited: {reason}")));
                        return;
                    }
                    Err(_) => {
                        broker.abort();
                        let _ = ready_tx.send(Err("embedded noded not ready within 5s".into()));
                        return;
                    }
                }
                let probe = tokio::time::timeout(
                    Duration::from_secs(5),
                    ::bus::native_client::NodedClient::connect_unix("", &url, &options, None),
                )
                .await
                .expect("native fixture profile negotiation deadline")
                .expect("native fixture must provide verified Unix ingress");
                let ::bus::native_client::UnixConnectOutcome::VerifiedUnix(probe) = probe else {
                    panic!("native fixture must not fall back to TCP");
                };
                probe.client().close().await;
                let _ = ready_tx.send(Ok(()));
                loop {
                    tokio::select! {
                        _ = &mut stop_rx => break,
                        Some((entered, release)) = pause_rx.recv() => {
                            // Deliberately stall the real single-thread broker
                            // runtime, including accepted UDS sockets. Drop of
                            // Paused releases it even if a test assertion panics.
                            let _ = entered.send(());
                            let _ = release.recv_timeout(Duration::from_secs(15));
                        }
                    }
                }
                broker.abort();
                let _ = broker.await;
            });
            // Dropping the whole runtime also closes accepted sockets, timers
            // and spawned routing tasks. Aborting only run() is not a bounce.
        }));
        match ready_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => {}
            Ok(Err(reason)) => panic!("test broker failed to start: {reason}"),
            Err(error) => panic!("test broker failed to start: worker gave no readiness ({error})"),
        }
    }

    /// Never panics: `Drop` calls it, and a destructor panic while a failing
    /// test is already unwinding aborts the whole test binary. A worker panic
    /// has printed its own message by the time it is joined here.
    pub fn stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            eprintln!("test broker worker panicked; its message is above");
        }
    }

    pub fn pause(&self) -> Paused {
        let (entered, ack) = std::sync::mpsc::sync_channel(1);
        let (release, resumed) = std::sync::mpsc::sync_channel(1);
        self.pause
            .as_ref()
            .unwrap()
            .send((entered, resumed))
            .unwrap();
        ack.recv_timeout(Duration::from_secs(3)).unwrap();
        Paused(release)
    }

    pub fn bounce(&mut self) {
        self.stop();
        self.boot(Self::bind_tcp(self.tcp_port.unwrap_or(0)));
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        self.stop();
        // The directory guard drops after the worker and sockets stop.
    }
}
