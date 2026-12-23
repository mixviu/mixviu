// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Ports for brokers a test starts as separate processes.
//!
//! The test must know a broker's port before the broker binds it, because the
//! signed inventory names it, so the port is free for a moment in between.
//! Port 0 answers from the kernel's ephemeral range, where any outgoing
//! connection may take it in that moment. These come from below the range.
use std::{collections::BTreeSet, io::ErrorKind, net::SocketAddr, sync::Mutex};
use tokio::net::TcpSocket;

const FIRST: u16 = 10_000;
/// Linux starts its ephemeral range at 32768.
const END: u16 = 32_000;

static HANDED_OUT: Mutex<BTreeSet<u16>> = Mutex::new(BTreeSet::new());

/// Hold a free port on `ip`. No two calls in one process share a number.
///
/// The socket is bound but does not listen, so a broker that dials it early is
/// refused at once, as on a free port. `TcpSocket` leaves `SO_REUSEADDR` off,
/// without which the port would not be held. Another test process may take it
/// once the socket is dropped, so drop it right before the broker starts.
pub fn reserve(ip: &str) -> TcpSocket {
    for _ in 0..200 {
        let port = FIRST + rand::random::<u16>() % (END - FIRST);
        if !HANDED_OUT.lock().unwrap().insert(port) {
            continue;
        }
        let address = SocketAddr::new(ip.parse().unwrap(), port);
        let socket = TcpSocket::new_v4().unwrap();
        match socket.bind(address) {
            Ok(()) => return socket,
            Err(error) if error.kind() == ErrorKind::AddrInUse => {}
            Err(error) => panic!("cannot bind {address}: {error}"),
        }
    }
    panic!("no free port on {ip} from {FIRST} and below {END}");
}
