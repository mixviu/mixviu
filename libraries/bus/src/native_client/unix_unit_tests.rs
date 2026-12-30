// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::*;
use crate::{
    ConnState, SupervisedClient,
    client_helpers::tests::{TestDir, options},
    unit_peer::{peer_pidfd, verify_peer_unit},
};
use std::{
    io::{Read, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::{UnixListener, UnixStream},
    },
    process::{Command, Stdio},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const LIMIT: Duration = Duration::from_secs(10);

#[tokio::test]
async fn inherited_listener_reports_the_process_that_called_listen() {
    // Re-exec to pass the actual listening descriptor via stdin. The
    // original listener holds a separate control channel to the test.
    const ROLE: &str = "BUS_TEST_LISTENER";
    let mut helper = Command::new(std::env::current_exe().unwrap());
    let path = module_path!().split_once("::").unwrap().1;
    let test = format!("{path}::inherited_listener_reports_the_process_that_called_listen");
    helper.args(["--exact", &test]).stdout(Stdio::null());
    match std::env::var_os(ROLE) {
        Some(role) if role == "acceptor" => {
            let fd = std::io::stdin().as_fd().try_clone_to_owned().unwrap();
            let listener = UnixListener::from(fd);
            listener.set_nonblocking(true).unwrap();
            let listener = tokio::net::UnixListener::from_std(listener).unwrap();
            for _ in 0..2 {
                let (mut stream, _) = tokio::time::timeout(LIMIT, listener.accept())
                    .await
                    .unwrap()
                    .unwrap();
                stream
                    .write_all(&std::process::id().to_ne_bytes())
                    .await
                    .unwrap();
            }
            return;
        }
        Some(path) => {
            let listener = UnixListener::bind(path).unwrap();
            let fd = std::io::stdin().as_fd().try_clone_to_owned().unwrap();
            let mut control = UnixStream::from(fd);
            control.set_read_timeout(Some(LIMIT)).unwrap();
            #[expect(
                clippy::zombie_processes,
                reason = "the listener must exit before the acceptor, which init reaps"
            )]
            let acceptor = helper
                .env(ROLE, "acceptor")
                .stdin(OwnedFd::from(listener))
                .spawn()
                .unwrap();
            control.write_all(&acceptor.id().to_ne_bytes()).unwrap();
            control.read_exact(&mut [0]).unwrap();
            return;
        }
        None => {}
    }

    let dir = TestDir::new();
    let endpoint = dir.0.join("passed.sock");
    let (mut control, child) = UnixStream::pair().unwrap();
    control.set_read_timeout(Some(LIMIT)).unwrap();
    let mut listener = helper
        .env(ROLE, &endpoint)
        .stdin(OwnedFd::from(child))
        .spawn()
        .unwrap();
    let read_pid = |stream: &mut UnixStream| {
        let mut bytes = [0; 4];
        stream.read_exact(&mut bytes).unwrap();
        u32::from_ne_bytes(bytes)
    };
    let acceptor = read_pid(&mut control);
    let pid = listener.id();
    assert_ne!(pid, acceptor);
    let connect = || {
        let stream = UnixStream::connect(&endpoint).unwrap();
        stream.set_read_timeout(Some(LIMIT)).unwrap();
        stream.set_nonblocking(true).unwrap();
        let stream = tokio::net::UnixStream::from_std(stream).unwrap();
        assert_eq!(stream.peer_cred().unwrap().pid(), Some(pid as i32));
        let stream = stream.into_std().unwrap();
        stream.set_nonblocking(false).unwrap();
        stream
    };

    let mut stream = connect();
    let pidfd = peer_pidfd(&stream).unwrap();
    assert_eq!(read_pid(&mut stream), acceptor);
    let error = verify_peer_unit(pid, &pidfd, "noded", "broker-unit-test").unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);

    control.write_all(b"x").unwrap();
    assert!(listener.wait().unwrap().success());
    let error = verify_peer_unit(pid, &pidfd, "noded", "broker-unit-test").unwrap_err();
    assert_eq!(error.to_string(), "original Unix peer has exited");

    let mut stream = connect();
    assert_eq!(read_pid(&mut stream), acceptor);
    let error = verify_broker_unit(&stream, Some(pid), "broker-unit-test").unwrap_err();
    let message = error.to_string();
    assert!(
        message == "original Unix peer has exited" || message.starts_with("SO_PEERPIDFD failed: "),
        "{error}"
    );
}

#[tokio::test]
async fn broker_unit_refuses_before_handshake_and_on_supervised_retries() {
    let dir = TestDir::new();
    let endpoint = dir.0.join("wrong.sock");
    let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
    let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    tcp.set_nonblocking(true).unwrap();
    let url = format!("ws://{}/ws", tcp.local_addr().unwrap());
    let mut options = options(&[endpoint]);
    options.required_broker_instance = Some("broker-unit-test".into());
    options.allow_unverified_tcp_fallback = true;
    options.require_native_session = false;
    options.discover_by_ping = true;
    let error = NodedClient::connect_unix("secret", &url, &options, None)
        .await
        .err()
        .unwrap();
    assert!(matches!(
        error.endpoint_cause(),
        ConnectError::ServerUnit { .. }
    ));
    let check_no_bytes = async || {
        let (mut stream, _) = tokio::time::timeout(LIMIT, listener.accept())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            tokio::time::timeout(LIMIT, stream.read(&mut [0]))
                .await
                .unwrap()
                .unwrap(),
            0
        );
    };
    check_no_bytes().await;

    let client = SupervisedClient::connect_options("secret", &url)
        .verified_unix(options.clone())
        .bounded_incoming_rpc(32)
        .fatal_on_registration_rejection(true)
        .start();
    for _ in 0..2 {
        check_no_bytes().await;
        assert_eq!(client.state(), ConnState::Connecting);
        assert_eq!(client.connection_generation(), 0);
    }
    drop(client);

    options.endpoint = None;
    let error = tokio::time::timeout(
        Duration::from_secs(1),
        NodedClient::connect_unix("secret", &url, &options, None),
    )
    .await
    .expect("a unit check must suppress TCP discovery and fallback")
    .err()
    .unwrap();
    assert!(matches!(error, ConnectError::CandidatesMissing(_)));
    assert!(matches!(tcp.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock));
}
