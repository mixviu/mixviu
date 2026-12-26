// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Ports for daemons a test starts as separate processes.
//!
//! A daemon's port is often needed in its config before it starts, so the
//! port is free for a moment between dropping the reservation and binding.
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
    net::{SocketAddr, UdpSocket},
    process::{Child, Command, Output, Stdio},
    sync::{Mutex, MutexGuard, PoisonError},
};
use tokio::net::TcpSocket;

const FIRST: u16 = 10_000;
/// Keep the original ceiling when the kernel's range starts higher.
const END: u16 = 32_000;

static HANDED_OUT: Mutex<BTreeSet<u16>> = Mutex::new(BTreeSet::new());
static STARTING: Mutex<()> = Mutex::new(());

fn starting() -> MutexGuard<'static, ()> {
    STARTING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Hold a free port on `ip`. No two calls in one process share a number.
///
/// Another test process may take the port once it is released, so release it
/// right before the daemon starts.
#[allow(dead_code, reason = "the DNS prober reserves both protocols")]
pub fn reserve(ip: &str) -> TcpSocket {
    reserve_with(ip, hold)
}

/// Hold the same number for TCP and UDP until the daemon is ready to start.
#[allow(dead_code, reason = "most callers only need TCP")]
pub fn reserve_tcp_udp(ip: &str) -> (TcpSocket, UdpSocket) {
    reserve_with(ip, |address| {
        Ok((hold(address)?, UdpSocket::bind(address)?))
    })
}

/// Try another number if any bind in the reservation finds it in use.
pub fn reserve_with<T>(ip: &str, bind: impl Fn(SocketAddr) -> io::Result<T>) -> T {
    let ip = ip.parse().unwrap();
    let end = if cfg!(target_os = "linux") {
        std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range")
            .expect("read ephemeral port range")
            .split_whitespace()
            .next()
            .expect("ephemeral port range start")
            .parse::<u16>()
            .expect("numeric ephemeral port range start")
            .min(END)
    } else {
        END
    };
    assert!(
        end > FIRST,
        "no test port range from {FIRST} and below {end}"
    );
    for _ in 0..200 {
        let port = FIRST + rand::random::<u16>() % (end - FIRST);
        if !HANDED_OUT.lock().unwrap().insert(port) {
            continue;
        }
        let address = SocketAddr::new(ip, port);
        match bind(address) {
            Ok(socket) => return socket,
            Err(error) if error.kind() == ErrorKind::AddrInUse => {}
            Err(error) => panic!("cannot bind {address}: {error}"),
        }
    }
    panic!("no free port on {ip} from {FIRST} and below {end}");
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
pub fn release<T>(held: T) {
    let _none_starting = starting();
    drop(held);
}

/// Start a child so that [`release`] can wait for it. `spawn` returns once the
/// child runs its program, and by then its copies of our sockets are closed.
pub trait Start {
    fn start(&mut self) -> io::Result<Child>;
    #[allow(dead_code, reason = "some callers only spawn without capturing output")]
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
