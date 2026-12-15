// Lifted from src/main.rs so the mixd engine can run mixtrayd as an argv[0]
// personality (mixviu engine-split lab). src/main.rs is now a wrapper.
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! mixtrayd: the MixViu tray's data service. It registers on the noded Bus as
//! `mixtrayd` and answers `mixtrayd.snapshot` with the four popup tabs (COS,
//! BUS, MIX, SSH), `mixtrayd.wait` with the next snapshot once a COS unit
//! changes, and `mixtrayd.control` with start, stop or restart for the COS
//! units hostd grants it, and `mixtrayd.ssh` with the SSH tab's host actions.
//! `mixtrayd snapshot`, `mixtrayd wait`, `mixtrayd control` and
//! `mixtrayd ssh` are the one-shot clients the popup runs, so nothing polls.

mod control;
mod snapshot;
mod ssh;
mod units;
mod watch;

use std::sync::Arc;
use std::time::Duration;

use bus::client_helpers::connect_anonymous_default;
use bus::native_client::{IncomingCommand, NodedClient};
use bus::{RC_ERROR, RC_SUCCESS};
use serde_json::{Value, json};
use tokio::sync::watch as revision;

use crate::ssh::Ssh;

const SERVICE: &str = "mixtrayd";
const COMMAND_SNAPSHOT: &str = "mixtrayd.snapshot";
const COMMAND_WAIT: &str = "mixtrayd.wait";
const COMMAND_CONTROL: &str = "mixtrayd.control";
const COMMAND_SSH: &str = "mixtrayd.ssh";
const COMMAND_PING: &str = "mixtrayd.ping";
const SSH_USAGE: &str = "usage: mixtrayd ssh probe [ID...] | create NAME HOSTNAME PORT USER KEY | trash ID | restore ID | purge ID";
/// The longest one `mixtrayd.wait` blocks. The Bus client gives up on a call
/// after 60 s, so a wait answers well inside that and the popup asks again.
const WAIT: Duration = Duration::from_secs(45);

pub fn main() -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async_main());
    runtime.shutdown_timeout(CLOSE_TIMEOUT);
    result
}

async fn async_main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        None | Some("serve") => serve().await,
        Some("snapshot") => snapshot_client().await,
        Some("wait") => match args.get(2).map(|r| r.parse::<u64>()) {
            Some(Ok(rev)) => wait_client(rev).await,
            _ => anyhow::bail!("usage: mixtrayd wait REVISION"),
        },
        Some("control") => match (args.get(2), args.get(3)) {
            (Some(unit), Some(action)) => control_client(unit, action).await,
            _ => anyhow::bail!("usage: mixtrayd control UNIT start|stop|restart"),
        },
        Some("ssh") => match ssh_request(&args[2..]) {
            Some(request) => command_client(COMMAND_SSH, request).await,
            None => anyhow::bail!(SSH_USAGE),
        },
        Some("--version") => {
            println!("mixtrayd {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some(other) => anyhow::bail!(
            "unknown argument {other:?}; usage: mixtrayd [serve|snapshot|wait REV|control UNIT ACTION|ssh ACTION ...]"
        ),
    }
}

/// The `mixtrayd.ssh` request for `mixtrayd ssh ACTION ARGS...`.
fn ssh_request(args: &[String]) -> Option<Value> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["probe", ids @ ..] => Some(json!({ "action": "probe", "ids": ids })),
        ["create", name, hostname, port, user, key] => Some(json!({
            "action": "create", "name": name, "hostname": hostname,
            "port": port.parse::<u64>().ok()?, "user": user, "key": key,
        })),
        [action @ ("trash" | "restore" | "purge"), id] => {
            Some(json!({ "action": action, "id": id }))
        }
        _ => None,
    }
}

/// Registers on the Bus, starts the unit and SSH watchers, and answers each
/// command in its own task, so a long `mixtrayd.wait` never holds up another
/// command.
async fn serve() -> anyhow::Result<()> {
    let shutdown = shutdown_signal()?;
    let (rev_tx, rev_rx) = revision::channel(0u64);
    let ssh = Ssh::new(rev_tx.clone());
    ssh.watch();
    let watchers = watch::spawn(rev_tx);
    serve_until(
        &bus::client_helpers::resolve_noded_url(),
        shutdown,
        ssh.clone(),
        rev_rx,
        || {
            for watcher in &watchers {
                watcher.abort();
            }
            ssh.stop_watch();
        },
    )
    .await;
    Ok(())
}

const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
const RECONNECT_FIRST: Duration = Duration::from_millis(250);
const RECONNECT_CAP: Duration = Duration::from_secs(30);

fn shutdown_signal() -> std::io::Result<impl std::future::Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = term.recv() => {},
            _ = interrupt.recv() => {},
        }
    })
}

async fn serve_until(
    url: &str,
    shutdown: impl std::future::Future<Output = ()>,
    ssh: Arc<Ssh>,
    rev_rx: revision::Receiver<u64>,
    stop_watchers: impl FnOnce(),
) {
    tokio::pin!(shutdown);
    let mut stop_watchers = Some(stop_watchers);
    let mut delay = RECONNECT_FIRST;
    loop {
        let connection = tokio::select! {
            biased;
            _ = &mut shutdown => break,
            connection = NodedClient::connect(SERVICE, url) => connection,
        };
        let registered = match connection {
            Ok(client) => {
                let client = Arc::new(client);
                let mut tasks = tokio::task::JoinSet::new();
                let session = async {
                    if let Some(mut incoming) = client.incoming_async().await {
                        while let Some(cmd) = incoming.recv().await {
                            while tasks.try_join_next().is_some() {}
                            if cmd.command.is_empty() {
                                continue;
                            }
                            let (client, ssh, rev) = (client.clone(), ssh.clone(), rev_rx.clone());
                            tasks.spawn(async move { handle(&client, &ssh, rev, &cmd).await });
                        }
                    }
                };
                let mut stopped = {
                    tokio::pin!(session);
                    tokio::select! {
                        biased;
                        _ = &mut shutdown => true,
                        _ = &mut session => false,
                    }
                };
                if stopped {
                    stop_watchers.take().unwrap()();
                }
                // Long polls may outlive the drain; JoinSet aborts them at the bound.
                {
                    let drain = tokio::time::timeout(DRAIN_TIMEOUT, async {
                        while tasks.join_next().await.is_some() {}
                    });
                    tokio::pin!(drain);
                    tokio::select! {
                        biased;
                        _ = &mut shutdown, if !stopped => {
                            stopped = true;
                            stop_watchers.take().unwrap()();
                            let _ = drain.await;
                        }
                        _ = &mut drain => {},
                    }
                }
                tasks.shutdown().await;
                let _ = tokio::time::timeout(CLOSE_TIMEOUT, client.close()).await;
                if stopped {
                    return;
                }
                true
            }
            Err(error) => {
                eprintln!("mixtrayd: broker unavailable: {error}");
                false
            }
        };
        if registered {
            delay = RECONNECT_FIRST;
        }
        tokio::select! {
            biased;
            _ = &mut shutdown => break,
            _ = tokio::time::sleep(delay) => {},
        }
        if !registered {
            delay = delay.saturating_mul(2).min(RECONNECT_CAP);
        }
    }
    stop_watchers.take().unwrap()();
}

async fn handle(
    client: &NodedClient,
    ssh: &Arc<Ssh>,
    rev: revision::Receiver<u64>,
    cmd: &IncomingCommand,
) {
    let (rc, body) = match cmd.command.as_str() {
        COMMAND_SNAPSHOT => {
            let current = *rev.borrow();
            (
                RC_SUCCESS,
                snapshot_at(client, ssh, current).await.to_string(),
            )
        }
        COMMAND_WAIT => (
            RC_SUCCESS,
            wait_reply(client, ssh, rev, &cmd.args).await.to_string(),
        ),
        COMMAND_CONTROL => control_reply(&cmd.args).await,
        COMMAND_SSH => match ssh.act(&cmd.args).await {
            Ok(reply) => (RC_SUCCESS, reply.to_string()),
            Err(error) => (RC_ERROR, json!({ "error": error }).to_string()),
        },
        COMMAND_PING => (RC_SUCCESS, json!({ "service": SERVICE }).to_string()),
        other => (
            RC_ERROR,
            json!({ "error": format!("unknown command {other}") }).to_string(),
        ),
    };
    if let Err(error) = client.respond(cmd, rc, &body).await {
        eprintln!("mixtrayd: reply to {} failed: {error}", cmd.command);
    }
}

/// A snapshot labelled with the revision it was read at. The revision is
/// taken before the read, so a change during the read shows up as a newer
/// revision on the caller's next wait.
async fn snapshot_at(client: &NodedClient, ssh: &Arc<Ssh>, rev: u64) -> Value {
    let mut snap = snapshot::build(client, ssh).await;
    snap["rev"] = json!(rev);
    snap
}

/// Waits until the revision moves past the caller's, or `WAIT` passes, then
/// answers with a fresh snapshot either way.
async fn wait_reply(
    client: &NodedClient,
    ssh: &Arc<Ssh>,
    mut rev: revision::Receiver<u64>,
    args: &Value,
) -> Value {
    let since = args.get("since").and_then(Value::as_u64);
    let current = *rev.borrow_and_update();
    if watch::must_wait(since, current) {
        let _ = tokio::time::timeout(WAIT, rev.changed()).await;
    }
    let current = *rev.borrow();
    snapshot_at(client, ssh, current).await
}

/// Checks one control request, runs it through hostd, and shapes the reply.
async fn control_reply(args: &Value) -> (u8, String) {
    let request = match control::check(args) {
        Ok(request) => request,
        Err(message) => {
            return (
                RC_ERROR,
                json!({ "status": "refused", "message": message }).to_string(),
            );
        }
    };
    match control::run(&request).await {
        Ok(hostd) => (
            RC_SUCCESS,
            json!({ "unit": request.unit, "action": request.action, "hostd": hostd }).to_string(),
        ),
        Err(error) => (
            RC_ERROR,
            json!({ "unit": request.unit, "action": request.action, "error": error }).to_string(),
        ),
    }
}

/// `mixtrayd snapshot`: asks the running daemon for a snapshot, prints it.
async fn snapshot_client() -> anyhow::Result<()> {
    let client = connect_anonymous_default().await?;
    let value = client.call(SERVICE, COMMAND_SNAPSHOT, Value::Null).await?;
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(())
}

/// `mixtrayd wait REV`: blocks until a COS unit changes after revision REV
/// (or the daemon's wait limit passes), then prints the new snapshot.
async fn wait_client(rev: u64) -> anyhow::Result<()> {
    let client = connect_anonymous_default().await?;
    let value = client
        .call(SERVICE, COMMAND_WAIT, json!({ "since": rev }))
        .await?;
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(())
}

/// `mixtrayd control UNIT ACTION`: asks the running daemon to act on one unit.
async fn control_client(unit: &str, action: &str) -> anyhow::Result<()> {
    command_client(COMMAND_CONTROL, json!({ "unit": unit, "action": action })).await
}

/// Sends one command to the running daemon and prints its reply.
async fn command_client(command_name: &str, args: Value) -> anyhow::Result<()> {
    let client = connect_anonymous_default().await?;
    let value = client.call(SERVICE, command_name, args).await?;
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn broker_drop_reconnects_then_shutdown_closes_connected_session() {
        use bus::bus::BusMessage;
        use futures::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let (ready_tx, mut ready_rx) = tokio::sync::mpsc::channel(2);
        let broker = tokio::spawn(async move {
            for session in 0..2 {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = tokio_tungstenite::accept_async(socket).await.unwrap();
                let wire = socket.next().await.unwrap().unwrap().into_text().unwrap();
                let request = bus::parse(&wire).unwrap();
                assert_eq!(request.get("command"), Some("noded.register"));
                let reply = BusMessage::new()
                    .with_header("type", "response")
                    .with_header("id", request.get("id").unwrap())
                    .with_header("rc", "0");
                socket
                    .send(Message::Text(reply.to_wire().into()))
                    .await
                    .unwrap();
                let ping = BusMessage::new()
                    .with_header("type", "request")
                    .with_header("command", COMMAND_PING)
                    .with_header("from", "tester")
                    .with_header("to", SERVICE)
                    .with_header("id", "ready");
                socket
                    .send(Message::Text(ping.to_wire().into()))
                    .await
                    .unwrap();
                loop {
                    let wire = socket.next().await.unwrap().unwrap().into_text().unwrap();
                    let response = bus::parse(&wire).unwrap();
                    if response.get("id") == Some("ready") {
                        break;
                    }
                    let reply = BusMessage::new()
                        .with_header("type", "response")
                        .with_header("id", response.get("id").unwrap())
                        .with_header("rc", "0");
                    socket
                        .send(Message::Text(reply.to_wire().into()))
                        .await
                        .unwrap();
                }
                ready_tx.send(session).await.unwrap();
                if session == 0 {
                    drop(socket);
                    continue;
                }
                while let Some(message) = socket.next().await {
                    if matches!(message.unwrap(), Message::Close(_)) {
                        return;
                    }
                }
                panic!("expected clean Bus close");
            }
        });
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        let (rev_tx, rev_rx) = revision::channel(0);
        let ssh = Ssh::at(std::path::PathBuf::from("/nonexistent-test-ssh"), rev_tx);
        let service = tokio::spawn(async move {
            serve_until(
                &url,
                async {
                    let _ = stop_rx.await;
                },
                ssh,
                rev_rx,
                || {},
            )
            .await;
        });
        for expected in 0..2 {
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(3), ready_rx.recv())
                    .await
                    .unwrap(),
                Some(expected)
            );
            assert!(!service.is_finished());
        }
        stop_tx.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(2), service)
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), broker)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn shutdown_interrupts_unavailable_broker() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let (tx, rx) = tokio::sync::oneshot::channel();
        let (rev_tx, rev_rx) = revision::channel(0);
        let ssh = Ssh::at("/nonexistent-test-ssh".into(), rev_tx);
        let service = tokio::spawn(async move {
            serve_until(
                &url,
                async {
                    let _ = rx.await;
                },
                ssh,
                rev_rx,
                || {},
            )
            .await;
        });
        let _socket = listener.accept().await.unwrap();
        tx.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(1), service)
            .await
            .unwrap()
            .unwrap();
    }

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn ssh_request_maps_each_action() {
        assert_eq!(
            ssh_request(&words("probe")).unwrap(),
            json!({ "action": "probe", "ids": [] })
        );
        assert_eq!(
            ssh_request(&words("probe alpha beta")).unwrap()["ids"],
            json!(["alpha", "beta"])
        );
        assert_eq!(
            ssh_request(&words("create alpha 192.0.2.10 2222 root k")).unwrap(),
            json!({ "action": "create", "name": "alpha", "hostname": "192.0.2.10",
                    "port": 2222, "user": "root", "key": "k" })
        );
        assert_eq!(
            ssh_request(&words("purge alpha")).unwrap(),
            json!({ "action": "purge", "id": "alpha" })
        );
        assert!(ssh_request(&words("create alpha 192.0.2.10 x root k")).is_none());
        assert!(ssh_request(&words("trash")).is_none());
        assert!(ssh_request(&words("connect alpha")).is_none());
    }
}

/// Component version, listed by the mixd engine's `--personalities`.
pub const COMPONENT_VERSION: &str = env!("CARGO_PKG_VERSION");
