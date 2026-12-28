// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The local socket. Each frame is `{"command": ..., "body": {...}}` and each
//! reply `{"rc": 0|10, "body": {...}}`, NUL-terminated, many per connection.
use crate::{
    caller::{Origin, Peer},
    frame,
    service::{self, Host},
};
use anyhow::Context;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{Read, Write},
    os::{fd::FromRawFd, unix::fs::PermissionsExt},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, BufReader},
    net::{UnixListener, UnixStream, unix::OwnedWriteHalf},
    sync::Semaphore,
};

/// The default socket; the unit's `hostd.socket` listens here.
pub const SOCKET: &str = "/run/mix/hostd/hostd.sock";
/// Requests are small; anything larger is refused before parsing.
const REQUEST_LIMIT: usize = 64 * 1024;
/// A connection idle this long between requests is closed.
const IDLE: Duration = Duration::from_secs(30);
/// A reply the caller doesn't read within this closes the connection.
const WRITE: Duration = Duration::from_secs(5);
/// Callers served at once; more wait in the kernel backlog.
const CONNECTIONS: usize = 32;
/// Connections one uid may hold at once, so one caller can't take every
/// slot and lock others (and the kill switch) out.
const PER_UID: usize = 8;
/// No connection lives longer than this, however busy.
const LIFETIME: Duration = Duration::from_secs(600);
/// Refused callers that may still send their request after the refusal. They
/// hold no service slot. Past this many, only what a caller has already sent
/// is read, and the connection closes straight away.
const REFUSALS: usize = 8;
/// How long a refused caller's request is read for. The reply is already sent.
const REFUSAL: Duration = Duration::from_millis(500);

/// The listener systemd passed (`LISTEN_PID`/`LISTEN_FDS`, fd 3), else a
/// socket bound at `path` for a run without socket activation.
pub fn listener(path: &Path) -> anyhow::Result<UnixListener> {
    let activated = std::env::var("LISTEN_PID").ok() == Some(std::process::id().to_string())
        && std::env::var("LISTEN_FDS").ok().as_deref() == Some("1");
    if activated {
        // SAFETY: systemd hands over exactly one listening socket at fd 3,
        // checked above; nothing else in this process owns that fd.
        let std = unsafe { std::os::unix::net::UnixListener::from_raw_fd(3) };
        std.set_nonblocking(true)?;
        return Ok(UnixListener::from_std(std)?);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if std::fs::symlink_metadata(path).is_ok() {
        // Never take over a socket something is serving: a debug run must
        // not steal the system hostd's callers.
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            anyhow::bail!("{} is in use; another hostd is serving it", path.display());
        }
        std::fs::remove_file(path).with_context(|| format!("remove stale {}", path.display()))?;
    }
    let listener = UnixListener::bind(path).with_context(|| format!("bind {}", path.display()))?;
    // Reads stay open; writes and thaw require uid 0 or group hostd.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))?;
    Ok(listener)
}

pub async fn serve(listener: UnixListener, host: Host) -> anyhow::Result<()> {
    let slots = Arc::new(Semaphore::new(CONNECTIONS));
    let per_uid: Arc<Mutex<HashMap<u32, usize>>> = Arc::default();
    let refusals = Arc::new(Semaphore::new(REFUSALS));
    loop {
        let permit = slots.clone().acquire_owned().await?;
        let (stream, _) = listener.accept().await?;
        let uid = stream.peer_cred().map(|c| c.uid()).unwrap_or(u32::MAX);
        let admitted = {
            let mut held = per_uid.lock().unwrap_or_else(|p| p.into_inner());
            let count = held.entry(uid).or_default();
            let admitted = *count < PER_UID;
            if admitted {
                *count += 1;
            }
            admitted
        };
        if !admitted {
            tracing::warn!(uid, "connection refused: per-uid limit");
            // The service slot frees at once, before the caller is told.
            drop(permit);
            refuse(stream, &refusals);
            continue;
        }
        let (host, per_uid) = (host.clone(), per_uid.clone());
        tokio::spawn(async move {
            match tokio::time::timeout(LIFETIME, connection(stream, &host)).await {
                Ok(Err(error)) => tracing::debug!(%error, "local connection closed"),
                Err(_) => tracing::debug!(uid, "local connection reached its lifetime"),
                Ok(Ok(())) => {}
            }
            let mut held = per_uid.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(count) = held.get_mut(&uid) {
                *count -= 1;
                if *count == 0 {
                    held.remove(&uid);
                }
            }
            drop(permit);
        });
    }
}

/// Tells a caller over its limit why, without holding up the accept loop:
/// the reply is one write that never waits. The request is read and thrown
/// away, because closing with unread input resets the connection and the
/// caller would see that in place of the reply.
fn refuse(stream: UnixStream, refusals: &Arc<Semaphore>) {
    let reply = json!({"rc": 10, "body": {
        "status": "busy",
        "message": format!(
            "this account already has {PER_UID} connections to hostd, the most it may hold; \
             the request was not run"
        ),
        "hint": "close a connection, or try again in a moment",
    }});
    let mut frame = reply.to_string().into_bytes();
    frame.push(0);
    // The std socket stays non-blocking, and a new one has room for this.
    let Ok(mut stream) = stream.into_std() else {
        return;
    };
    if !matches!(stream.write(&frame), Ok(sent) if sent == frame.len()) {
        return;
    }
    let Ok(permit) = refusals.clone().try_acquire_owned() else {
        return close(stream);
    };
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let Ok(mut stream) = UnixStream::from_std(stream) else {
        return;
    };
    tokio::spawn(async move {
        // One request at most: a caller that keeps sending costs no more.
        let (mut unread, mut left) = ([0; 4096], REQUEST_LIMIT);
        let _ = tokio::time::timeout(REFUSAL, async {
            while left > 0 {
                match stream.read(&mut unread).await {
                    Ok(read) if read > 0 => left = left.saturating_sub(read),
                    _ => break,
                }
            }
        })
        .await;
        if let Ok(stream) = stream.into_std() {
            close(stream);
        }
        drop(permit);
    });
}

/// Closes a refused connection. Nothing more can arrive after the shutdown,
/// and what is there already is read, so the caller sees the reply and the
/// end, not a reset. One read that never waits covers a whole request.
fn close(mut stream: std::os::unix::net::UnixStream) {
    let _ = stream.shutdown(std::net::Shutdown::Both);
    let _ = stream.read(&mut vec![0; REQUEST_LIMIT]);
}

async fn connection(stream: UnixStream, host: &Host) -> anyhow::Result<()> {
    let peer = Arc::new(Peer::of(&stream)?);
    let (read, mut write) = stream.into_split();
    let mut read = BufReader::new(read);
    loop {
        let request = match tokio::time::timeout(IDLE, frame::read(&mut read, REQUEST_LIMIT)).await
        {
            Err(_) | Ok(Ok(None)) => return Ok(()),
            Ok(Err(error)) => {
                let body = json!({"status":"bad_request","message":error.to_string()});
                return send(&mut write, 10, body).await;
            }
            Ok(Ok(Some(request))) => request,
        };
        let reply = match request.get("command").and_then(Value::as_str) {
            Some(command) => {
                let body = request.get("body").cloned().unwrap_or_else(|| json!({}));
                // Identity is read for this request, not once per connection.
                let origin = Origin::Local(peer.caller());
                service::dispatch_from(host, command, &body, &origin, Some(peer.clone())).await
            }
            None => Err(json!({"status":"bad_request","message":"missing command"})),
        };
        let (rc, body) = match reply {
            Ok(body) => (0, body),
            Err(body) => (10, body),
        };
        send(&mut write, rc, body).await?;
    }
}

/// Writes one reply within `WRITE`. A caller that stops reading loses its
/// connection, and its slot, instead of holding it forever.
async fn send(write: &mut OwnedWriteHalf, rc: u8, body: Value) -> anyhow::Result<()> {
    tokio::time::timeout(WRITE, frame::write(write, &json!({"rc": rc, "body": body})))
        .await
        .context("caller stopped reading")?
}

/// One request from a client, for `hostd call` and tests.
pub async fn call(path: &Path, command: &str, body: Value) -> anyhow::Result<(u8, Value)> {
    let stream = UnixStream::connect(path)
        .await
        .with_context(|| format!("connect {}", path.display()))?;
    let (read, mut write) = stream.into_split();
    frame::write(&mut write, &json!({"command": command, "body": body})).await?;
    let reply = frame::read(&mut BufReader::new(read), 8 * 1024 * 1024)
        .await?
        .context("hostd closed without a reply")?;
    let rc = reply.get("rc").and_then(Value::as_u64).unwrap_or(10) as u8;
    Ok((rc, reply.get("body").cloned().unwrap_or(Value::Null)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn local_round_trip_and_refusals() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("run/hostd.sock");
        let root = dir.path().join("root");
        std::fs::create_dir_all(root.join("proc/sys/kernel")).unwrap();
        std::fs::write(root.join("proc/sys/kernel/hostname"), "example\n").unwrap();
        let uid = unsafe { libc::getuid() };
        let gid = unsafe { libc::getgid() };
        std::fs::create_dir(root.join("etc")).unwrap();
        std::fs::write(
            root.join("etc/passwd"),
            format!("tester:x:{uid}:{gid}::/:/bin/false\n"),
        )
        .unwrap();
        std::fs::write(root.join("etc/group"), "hostd:x:123:tester\n").unwrap();
        let bound = listener(&socket).unwrap();
        let mode = std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o666);
        tokio::spawn(serve(bound, Host::fixture(&root)));

        let (rc, body) = call(&socket, "host.info", json!({})).await.unwrap();
        assert_eq!((rc, &body["hostname"]), (0, &json!("example")));
        let (rc, body) = call(&socket, "net.exec", json!({"cmd":"id"}))
            .await
            .unwrap();
        assert_eq!((rc, &body["error_code"]), (10, &json!("UNKNOWN_COMMAND")));

        // The fixture grants this test account listed membership.
        let (rc, _) = call(&socket, "hostd.freeze", json!({"reason":"test"}))
            .await
            .unwrap();
        assert_eq!(rc, 0);
        let (rc, body) = call(&socket, "hostd.thaw", json!({})).await.unwrap();
        assert_eq!(rc, 0);
        assert_eq!(body["thawed"], true);

        // A separate fixture grants nobody. Root is always authorised, so
        // run the socket probe as an unprivileged child even on root workers.
        let denied_root = dir.path().join("denied");
        std::fs::create_dir_all(denied_root.join("etc")).unwrap();
        std::fs::write(denied_root.join("etc/passwd"), "").unwrap();
        std::fs::write(denied_root.join("etc/group"), "hostd:x:123:\n").unwrap();
        let denied_socket = dir.path().join("denied.sock");
        tokio::spawn(serve(
            listener(&denied_socket).unwrap(),
            Host::fixture(&denied_root),
        ));
        if uid == 0 {
            use std::os::unix::process::CommandExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", "local::tests::ungranted_socket_probe"])
                .env("HOSTD_DENIED_SOCKET", &denied_socket)
                .uid(65534)
                .gid(65534);
            let status = tokio::task::spawn_blocking(move || child.status().unwrap())
                .await
                .unwrap();
            assert!(status.success());
        } else {
            let (rc, body) = call(&denied_socket, "hostd.thaw", json!({})).await.unwrap();
            assert_eq!((rc, &body["status"]), (10, &json!("not_authorised")));
        }
    }

    #[tokio::test]
    async fn ungranted_socket_probe() {
        let Some(socket) = std::env::var_os("HOSTD_DENIED_SOCKET") else {
            return;
        };
        let (rc, body) = call(Path::new(&socket), "hostd.thaw", json!({}))
            .await
            .unwrap();
        assert_eq!((rc, &body["status"]), (10, &json!("not_authorised")));
    }

    /// Callers that pipeline requests and never read the replies take
    /// every slot; the write deadline frees them for a legitimate caller.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stalled_readers_release_their_slots() {
        use tokio::io::AsyncWriteExt;
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("hostd.sock");
        tokio::spawn(serve(listener(&socket).unwrap(), Host::fixture(dir.path())));

        let mut frames = Vec::new();
        for _ in 0..2000 {
            frames.extend_from_slice(b"{\"command\":\"HELP\"}\0");
        }
        let mut stalled = Vec::new();
        for _ in 0..CONNECTIONS {
            let mut stream = UnixStream::connect(&socket).await.unwrap();
            // The server may stop reading once its replies back up, so a
            // short write here is expected; the stream is kept, never read.
            let _ =
                tokio::time::timeout(Duration::from_millis(200), stream.write_all(&frames)).await;
            stalled.push(stream);
        }
        // The stalled callers share this test's uid, so the per-uid limit
        // also refuses the next one until the write deadline frees a slot.
        let reply = tokio::time::timeout(WRITE + Duration::from_secs(10), async {
            loop {
                match call(&socket, "HELP", json!({})).await {
                    Ok((10, body)) if body["status"] == "busy" => {}
                    Ok(reply) => break reply,
                    Err(_) => {}
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })
        .await
        .expect("a legitimate caller was starved");
        assert_eq!(reply.0, 0);
        drop(stalled);
    }

    /// Calls until hostd has room again: it frees a slot only once it has seen
    /// the earlier connection close.
    async fn served_again(socket: &Path) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !matches!(call(socket, "HELP", json!({})).await, Ok((0, _))) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the freed slot was never given out");
    }

    /// One uid can hold at most PER_UID connections; the next is told so
    /// at once instead of waiting for a slot.
    #[tokio::test]
    async fn one_uid_cannot_take_every_slot() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("hostd.sock");
        tokio::spawn(serve(listener(&socket).unwrap(), Host::fixture(dir.path())));
        let mut held = Vec::new();
        for _ in 0..PER_UID {
            held.push(UnixStream::connect(&socket).await.unwrap());
        }
        // Give the server time to account for every held connection.
        tokio::time::sleep(Duration::from_millis(200)).await;
        // No more than there are permits, so a slow worker changes nothing.
        for _ in 0..REFUSALS {
            let (rc, body) = call(&socket, "HELP", json!({})).await.unwrap();
            assert_eq!((rc, &body["status"]), (10, &json!("busy")));
            assert!(body["hint"].is_string());
        }
        drop(held.pop());
        served_again(&socket).await;
    }

    /// A request sent before hostd accepts the connection is still unread
    /// when the caller is refused. Each caller must get the reply, not a reset,
    /// and also those for whom no permit is left, whatever the request's size.
    #[tokio::test]
    async fn refused_callers_that_already_sent_get_the_reply() {
        use tokio::io::AsyncWriteExt;
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("hostd.sock");
        let bound = listener(&socket).unwrap();
        let mut callers = Vec::new();
        for caller in 0..PER_UID + REFUSALS * 2 {
            let mut stream = UnixStream::connect(&socket).await.unwrap();
            // Every other refused caller sends close to the largest request.
            let pad = if caller >= PER_UID && caller % 2 == 0 {
                REQUEST_LIMIT - 1024
            } else {
                0
            };
            let request = json!({"command": "HELP", "pad": "x".repeat(pad)});
            let mut request = request.to_string().into_bytes();
            request.push(0);
            stream.write_all(&request).await.unwrap();
            callers.push(stream);
        }
        tokio::spawn(serve(bound, Host::fixture(dir.path())));
        // The first callers keep their connections open, so the rest are over.
        let refused = callers.split_off(PER_UID);
        // Give the server time to close them, reply and all, before reading.
        tokio::time::sleep(REFUSAL + Duration::from_millis(200)).await;
        for stream in refused {
            let mut stream = BufReader::new(stream);
            let reply = frame::read(&mut stream, REQUEST_LIMIT)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(reply["rc"], 10);
            assert_eq!(reply["body"]["status"], "busy");
            let end = frame::read(&mut stream, REQUEST_LIMIT).await.unwrap();
            assert!(end.is_none());
        }
        drop(callers);
    }

    /// Without a permit there is one read, and it takes a request of any size.
    #[tokio::test]
    async fn a_refusal_without_a_permit_reads_the_whole_request() {
        use tokio::io::AsyncWriteExt;
        let (mut caller, server) = UnixStream::pair().unwrap();
        let mut request = vec![b'x'; REQUEST_LIMIT - 1];
        request.push(0);
        caller.write_all(&request).await.unwrap();
        refuse(server, &Arc::new(Semaphore::new(0)));
        let mut caller = BufReader::new(caller);
        let reply = frame::read(&mut caller, REQUEST_LIMIT).await.unwrap();
        assert_eq!(reply.unwrap()["rc"], 10);
        let end = frame::read(&mut caller, REQUEST_LIMIT).await.unwrap();
        assert!(end.is_none());
    }

    /// Refused callers that send nothing and never hang up don't hold up the
    /// accept loop: each is answered at once.
    #[tokio::test]
    async fn silent_refused_callers_hold_nothing_up() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("hostd.sock");
        tokio::spawn(serve(listener(&socket).unwrap(), Host::fixture(dir.path())));
        let mut held = Vec::new();
        for _ in 0..PER_UID {
            held.push(UnixStream::connect(&socket).await.unwrap());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut silent = Vec::new();
        for _ in 0..CONNECTIONS + REFUSALS {
            silent.push(BufReader::new(UnixStream::connect(&socket).await.unwrap()));
        }
        // Waiting for each in turn would take 20 s.
        tokio::time::timeout(Duration::from_secs(5), async {
            for caller in &mut silent {
                let reply = frame::read(caller, REQUEST_LIMIT).await.unwrap().unwrap();
                assert_eq!(reply["body"]["status"], "busy");
            }
        })
        .await
        .expect("a refusal waited");
        drop(held.pop());
        served_again(&socket).await;
        drop(silent);
    }

    #[test]
    fn a_live_socket_is_never_taken_over() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("hostd.sock");
        let _live = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        assert!(listener(&socket).is_err());
        drop(_live);
        // Another test in this binary may fork at any moment, and until its
        // child execs it holds every fd, the listener included (CLOEXEC acts
        // only at exec). Wait until nothing accepts, so the socket is stale.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::os::unix::net::UnixStream::connect(&socket).is_ok() {
            assert!(
                std::time::Instant::now() < deadline,
                "dropped listener still accepts"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        // Now stale: replaced.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            listener(&socket).unwrap_or_else(|e| panic!("stale socket was not replaced: {e:#}"));
        });
    }
}
