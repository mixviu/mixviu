// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Ports for brokers a test starts as separate processes.
//!
//! The test must know a broker's port before the broker binds it, because the
//! signed inventory names it, so the port is free for a moment in between.
//! Port 0 answers from the kernel's ephemeral range, where any outgoing
//! connection may take it in that moment. These come from below the range.
//!
//! Tests run in parallel threads, and a child process holds a copy of every
//! socket here until it runs its program. A port let go while another test is
//! starting a child therefore stays in use. So every child starts through
//! [`Start`], and [`release`] waits until none is part-way.
use std::{
    collections::BTreeSet,
    io::{self, ErrorKind},
    net::SocketAddr,
    process::{Child, Command, Output, Stdio},
    sync::{Mutex, MutexGuard, PoisonError},
};
use tokio::net::TcpSocket;

const FIRST: u16 = 10_000;
/// Linux starts its ephemeral range at 32768.
const END: u16 = 32_000;

static HANDED_OUT: Mutex<BTreeSet<u16>> = Mutex::new(BTreeSet::new());
static STARTING: Mutex<()> = Mutex::new(());

fn starting() -> MutexGuard<'static, ()> {
    STARTING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Hold a free port on `ip`. No two calls in one process share a number.
///
/// Another test process may take the port once it is released, so release it
/// right before the broker starts.
pub fn reserve(ip: &str) -> TcpSocket {
    for _ in 0..200 {
        let port = FIRST + rand::random::<u16>() % (END - FIRST);
        if !HANDED_OUT.lock().unwrap().insert(port) {
            continue;
        }
        let address = SocketAddr::new(ip.parse().unwrap(), port);
        match hold(address) {
            Ok(socket) => return socket,
            Err(error) if error.kind() == ErrorKind::AddrInUse => {}
            Err(error) => panic!("cannot bind {address}: {error}"),
        }
    }
    panic!("no free port on {ip} from {FIRST} and below {END}");
}

/// Bind `address` without listening, so a broker that dials it early is
/// refused at once, as on a free port. With `SO_REUSEADDR` on, another socket
/// that sets it too could bind the same port.
pub fn hold(address: SocketAddr) -> io::Result<TcpSocket> {
    let socket = TcpSocket::new_v4()?;
    socket.set_reuseaddr(false)?;
    socket.bind(address)?;
    Ok(socket)
}

/// Let go of a held port. It is free when this returns.
pub fn release(held: TcpSocket) {
    let _none_starting = starting();
    drop(held);
}

/// Start a child so that [`release`] can wait for it. `spawn` returns once the
/// child runs its program, and by then its copies of our sockets are closed.
pub trait Start {
    fn start(&mut self) -> io::Result<Child>;
    #[allow(dead_code, reason = "`efficiency` captures no output")]
    fn start_for_output(&mut self) -> io::Result<Output>;
}

impl Start for Command {
    fn start(&mut self) -> io::Result<Child> {
        let _starting = starting();
        self.spawn()
    }

    fn start_for_output(&mut self) -> io::Result<Output> {
        self.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .start()?
            .wait_with_output()
    }
}
