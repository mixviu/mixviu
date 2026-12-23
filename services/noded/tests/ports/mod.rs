// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Ports for brokers a test starts as separate processes.
//!
//! The test must know a broker's port before the broker binds it, because the
//! signed inventory names it, so the port is free for a moment in between.
//! Port 0 answers from the kernel's ephemeral range, where any outgoing
//! connection may take it in that moment. These come from below the range.
use std::{collections::BTreeSet, io::ErrorKind, net::TcpListener, sync::Mutex};

const FIRST: u16 = 10_000;
/// Linux starts its ephemeral range at 32768.
const END: u16 = 32_000;

static HANDED_OUT: Mutex<BTreeSet<u16>> = Mutex::new(BTreeSet::new());

/// Hold a free port on `ip`. No two calls in one process share a number.
/// Another test process may take it once the listener is dropped, so drop it
/// right before the broker starts.
pub fn reserve(ip: &str) -> TcpListener {
    for _ in 0..200 {
        let port = FIRST + rand::random::<u16>() % (END - FIRST);
        if !HANDED_OUT.lock().unwrap().insert(port) {
            continue;
        }
        match TcpListener::bind((ip, port)) {
            Ok(listener) => return listener,
            Err(error) if error.kind() == ErrorKind::AddrInUse => {}
            Err(error) => panic!("cannot bind {ip}:{port}: {error}"),
        }
    }
    panic!("no free port on {ip} from {FIRST} to {END}");
}
