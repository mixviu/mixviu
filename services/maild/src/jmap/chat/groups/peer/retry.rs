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
    lists: bool,
    proposals: HashSet<(i32, String)>,
    withdrawals: HashSet<(i32, String)>,
    routes: HashSet<Route>,
    repeat: HashSet<Route>,
}

impl Home {
    pub(in crate::jmap::chat::groups) async fn peer_slot(
        &self,
        node: &str,
    ) -> tokio::sync::OwnedSemaphorePermit {
        let semaphore = {
            let mut slots = self.store.groups.peers.slots.lock().unwrap();
            slots.retain(|_, sem| sem.strong_count() > 0);
            let slot = slots.entry(node.into()).or_default();
            slot.upgrade().unwrap_or_else(|| {
                let semaphore = Arc::new(tokio::sync::Semaphore::new(8));
                *slot = Arc::downgrade(&semaphore);
                semaphore
            })
        };
        semaphore
            .acquire_owned()
            .await
            .expect("peer semaphore stays open")
    }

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
        // Check under the same lock as removal so a stale rule cannot park
        // a copy after the watcher has already released this node.
        let mut clocks = self.store.groups.peers.clocks.lock().unwrap();
        let rule = self.rule();
        let Some(node) = rule
            .node(domain(&route.2))
            .filter(|n| rule.neighbours.contains(*n))
        else {
            return false;
        };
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

    // Clocks outlive a Bus session. Include the gap between a probe taking
    // its timer and rearming it, when only the parked routes remain.
    pub(super) fn release_removed(&self, rule: &Rule) {
        let removed: Vec<_> = self
            .store
            .groups
            .peers
            .clocks
            .lock()
            .unwrap()
            .keys()
            .filter(|node| !rule.neighbours.contains(*node))
            .cloned()
            .collect();
        for node in removed {
            self.online(&node);
        }
    }

    pub(super) fn park_lists(&self, n: &str) -> bool {
        let mut clocks = self.store.groups.peers.clocks.lock().unwrap();
        if let Some(clock) = clocks.get_mut(n) {
            clock.lists = true;
            return true;
        }
        false
    }
    pub(super) fn park_withdrawal(&self, n: &str, account: i32, id: &str) -> bool {
        let mut clocks = self.store.groups.peers.clocks.lock().unwrap();
        if let Some(clock) = clocks.get_mut(n) {
            clock.withdrawals.insert((account, id.into()));
            return true;
        }
        false
    }
    pub(super) fn park_proposal(&self, n: &str, account: i32, id: &str) -> bool {
        let mut clocks = self.store.groups.peers.clocks.lock().unwrap();
        let rule = self.rule();
        if !rule.unreadable && !rule.neighbours.contains(n) {
            return false;
        }
        if let Some(clock) = clocks.get_mut(n) {
            clock.proposals.insert((account, id.into()));
            return true;
        }
        false
    }
    pub(super) fn online(&self, node: &str) {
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
        }
        if self.greeting_pending(node) && self.rule().neighbours.contains(node) {
            self.hello(node);
        }
        if clock.lists {
            self.sync_work()
        }
        for (account, id) in clock.proposals {
            let home = self.clone();
            tokio::task::spawn_blocking(move || {
                home.finish_proposals(account, &id);
                home.wake(account, &id);
            });
        }
        for (account, id) in clock.withdrawals {
            let home = self.clone();
            tokio::task::spawn_blocking(move || {
                let _ = home.withdraw_pending(account, &id);
            });
        }
        for route in clock.routes {
            self.signal(route, None);
        }
    }

    pub(super) fn hello(&self, node: &str) {
        if !self.begin_hello(node) {
            return;
        }
        let home = self.clone();
        let node = node.to_owned();
        tokio::spawn(async move {
            let permit = home.peer_slot(&node).await;
            let _ = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let _ = home.call_peer(&node, "maild.peer.hello", json!({}));
            })
            .await;
        });
    }

    pub(super) fn away(&self, node: &str) {
        let since = self.conn().ok().and_then(|db| {
            db.query_row(
                "SELECT away_since FROM chat_nodes WHERE node=?1",
                [node],
                |r| r.get::<_, Option<i64>>(0),
            )
            .optional()
            .ok()
            .flatten()
            .flatten()
        });
        let mut clocks = self.store.groups.peers.clocks.lock().unwrap();
        if !self.rule().neighbours.contains(node) {
            return;
        }
        let clock = clocks.entry(node.into()).or_default();
        if clock.timer.is_some() {
            return;
        }
        let now = now_ms();
        let since = clock.since.get_or_insert(since.unwrap_or(now));
        let cap = if now - *since >= 86_400_000 {
            3600
        } else {
            300
        };
        let delay = if clock.delay == 0 && cap == 3600 {
            cap
        } else {
            (clock.delay * 2).clamp(1, cap)
        };
        clock.delay = delay;
        clock.due = now + (delay as i64) * 1000;
        let cancel = Arc::new(Notify::new());
        clock.timer = Some(cancel.clone());
        let node = node.to_owned();
        let home = self.clone();
        tokio::spawn(async move {
            let wait = Duration::from_secs(delay);
            #[cfg(test)]
            let wait = if std::env::var_os("MAILD_TEST_ROOT")
                .is_some_and(|r| std::path::Path::new(&r).join("fast-clock").exists())
            {
                wait / 50
            } else {
                wait
            };
            tokio::select! {
                ()=cancel.notified()=>{},
                ()=tokio::time::sleep(wait)=>{}
            }
            let permit = home.peer_slot(&node).await;
            if !home
                .store
                .groups
                .peers
                .clocks
                .lock()
                .unwrap()
                .get(&node)
                .and_then(|clock| clock.timer.as_ref())
                .is_some_and(|timer| Arc::ptr_eq(timer, &cancel))
            {
                return;
            }
            let answer = home.exchange(&node, "maild.peer.hello", json!({})).await;
            drop(permit);
            let routes = {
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
                if matches!(answer, Err("away" | "unreadable")) {
                    Vec::new()
                } else {
                    clock.routes.drain().collect()
                }
            };
            let home = home.clone();
            let _ = tokio::task::spawn_blocking(move || {
                #[cfg(test)]
                hold_once("rearm");
                home.record_answer(&node, "maild.peer.hello", &answer);
                for route in routes {
                    home.signal(route, None);
                }
            })
            .await;
        });
    }
}
