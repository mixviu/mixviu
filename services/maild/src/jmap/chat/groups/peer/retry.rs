// SPDX-License-Identifier: MIT OR Apache-2.0

use super::super::queue::Route;
use super::*;
use std::collections::HashSet;
use tokio::sync::Notify;

#[derive(Default)]
pub(super) struct Clock {
    since: Option<i64>,
    due: i64,
    delay: u64,
    timer: Option<Arc<Notify>>,
    hello: bool,
    routes: HashSet<Route>,
    repeat: HashSet<Route>,
}

impl Home {
    pub(in crate::jmap::chat::groups) fn repeat(&self, account: i32, id: &str) {
        let mut clocks = self.store.groups.peers.clocks.lock().unwrap();
        for clock in clocks.values_mut() {
            for route in &clock.routes {
                if route.0 == account && route.1 == id {
                    clock.repeat.insert(route.clone());
                    break;
                }
            }
        }
    }
    pub(in crate::jmap::chat::groups) fn park(&self, route: &Route) -> bool {
        let rule = self.rule();
        let Some(node) = rule
            .node(domain(&route.2))
            .filter(|n| rule.neighbours.contains(*n))
        else {
            return false;
        };
        let mut clocks = self.store.groups.peers.clocks.lock().unwrap();
        let Some(clock) = clocks.get_mut(node).filter(|c| c.timer.is_some()) else {
            return false;
        };
        if clock.repeat.remove(route) {
            return false;
        }
        clock.routes.insert(route.clone());
        #[cfg(test)]
        if now_ms() >= clock.due {
            clock.timer.as_ref().unwrap().notify_one();
        }
        true
    }

    // Incoming traffic wakes pending copies. It cannot acknowledge our
    // hello, since the two directions can have different permissions.
    pub(super) fn reachable(&self, node: &str) {
        self.wake_node(node, true);
    }

    pub(super) fn online(&self, node: &str) {
        self.wake_node(node, false);
    }

    fn wake_node(&self, node: &str, resume_hello: bool) {
        let mut clock = self
            .store
            .groups
            .peers
            .clocks
            .lock()
            .unwrap()
            .remove(node)
            .unwrap_or_default();
        if let Some(timer) = clock.timer.take() {
            timer.notify_one();
            if resume_hello && clock.hello {
                self.hello(node);
            }
        }
        for route in clock.routes {
            self.signal(route, None);
        }
    }

    pub(super) fn hello(&self, node: &str) {
        let home = self.clone();
        let node = node.to_owned();
        tokio::task::spawn_blocking(move || {
            let _ = home.call_peer(&node, "maild.peer.hello", json!({}));
        });
    }

    pub(super) fn away(&self, node: &str, hello: bool) {
        if !self.rule().neighbours.contains(node) {
            return;
        }
        let mut clocks = self.store.groups.peers.clocks.lock().unwrap();
        let clock = clocks.entry(node.into()).or_default();
        clock.hello |= hello;
        if clock.timer.is_some() {
            return;
        }
        let now = now_ms();
        let since = clock.since.get_or_insert(now);
        let cap = if now - *since >= 86400000 { 3600 } else { 300 };
        let delay = (clock.delay * 2).clamp(1, cap);
        clock.delay = delay;
        clock.due = now + (delay as i64) * 1000;
        let cancel = Arc::new(Notify::new());
        clock.timer = Some(cancel.clone());
        let node = node.to_owned();
        let home = self.clone();
        tokio::spawn(async move {
            tokio::select! {
                ()=cancel.notified()=>{},
                ()=tokio::time::sleep(Duration::from_secs(delay))=>{}
            }
            let (hello, routes) = {
                let mut clocks = home.store.groups.peers.clocks.lock().unwrap();
                let Some(clock) = clocks.get_mut(&node) else {
                    return;
                };
                if !clock
                    .timer
                    .as_ref()
                    .is_some_and(|t| Arc::ptr_eq(t, &cancel))
                {
                    return;
                }
                clock.timer = None;
                let hello = std::mem::take(&mut clock.hello);
                (hello, std::mem::take(&mut clock.routes))
            };
            if hello {
                home.hello(&node);
            }
            for route in routes {
                home.signal(route, None);
            }
        });
    }
}
