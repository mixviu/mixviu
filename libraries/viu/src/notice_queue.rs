// SPDX-License-Identifier: MIT OR Apache-2.0
//! What the Bus tells an app that wants no reply, kept until the app has time.
//!
//! The queue is bounded in number and in bytes, but for word of the connection
//! and of a loss. A notice that finds it full is
//! lost, and the app is told: one `bus.overflow` stands where the loss was, so
//! the app first handles what came before, then knows that it has to read
//! again, then goes on with what came after. It then takes nothing until it is
//! half empty, or a steady flood would leave a loss, and a reading, every frame.
use crate::native_bus::Notice;
use serde_json::json;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Mutex,
};

/// Room for a burst that arrives while the app draws or its script runs.
pub(crate) const MAX_NOTICES: usize = 1024;
const MAX_BYTES: usize = 4 * 1024 * 1024;

/// The most notices the app takes in one frame.
pub(crate) const PER_FRAME: usize = 32;

enum Entry {
    /// `bytes` is none for a notice of the connection's own, outside the limit.
    Notice {
        notice: Notice,
        bytes: Option<usize>,
    },
    Lost(u64),
}

#[derive(Default)]
struct State {
    entries: VecDeque<Entry>,
    /// Notices that count towards the limit, and their bytes.
    notices: usize,
    bytes: usize,
    /// A notice was lost and the queue is not half empty yet.
    closed: bool,
    lost: u64,
    most: usize,
}

#[derive(Default)]
pub struct NoticeQueue(Mutex<State>);

impl NoticeQueue {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Take a notice of `bytes` on the wire, or count it as lost. One that is
    /// larger than the whole limit is taken when no other counts.
    pub(crate) fn push(&self, notice: Notice, bytes: usize) {
        let mut state = self.state();
        if state.closed && state.notices <= MAX_NOTICES / 2 && state.bytes <= MAX_BYTES / 2 {
            state.closed = false;
        }
        let full = state.notices >= MAX_NOTICES
            || (state.notices > 0 && state.bytes.saturating_add(bytes) > MAX_BYTES);
        if state.closed || full {
            state.closed = true;
            state.lose(1);
            return;
        }
        state.notices += 1;
        state.bytes += bytes;
        state.most = state.most.max(state.notices);
        state.entries.push_back(Entry::Notice {
            notice,
            bytes: Some(bytes),
        });
    }

    /// Take a notice of the connection's own. There are few of them, and an
    /// app that misses one keeps a wrong idea of its connection: always taken.
    pub(crate) fn push_own(&self, notice: Notice) {
        self.state().entries.push_back(Entry::Notice {
            notice,
            bytes: None,
        });
    }

    /// Messages lost before they came here, or refused after.
    pub(crate) fn lost(&self, count: u64) {
        let mut state = self.state();
        state.closed |= count > 0;
        state.lose(count);
    }

    pub fn try_recv(&self) -> Option<Notice> {
        let mut state = self.state();
        match state.entries.pop_front()? {
            Entry::Notice { notice, bytes } => {
                if let Some(bytes) = bytes {
                    state.notices -= 1;
                    state.bytes -= bytes;
                }
                Some(notice)
            }
            Entry::Lost(count) => Some(Notice {
                command: "bus.overflow".into(),
                args: json!({ "dropped": count }),
                headers: BTreeMap::new(),
                generation: 0,
            }),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.state().entries.is_empty()
    }

    /// The last thing told: what a test waits for.
    #[cfg(test)]
    pub(crate) fn last(&self) -> Option<String> {
        Some(match self.state().entries.back()? {
            Entry::Notice { notice, .. } => notice.command.clone(),
            Entry::Lost(_) => "bus.overflow".into(),
        })
    }

    /// Events that came here or are known to be lost, while nobody takes any.
    #[cfg(test)]
    pub(crate) fn accounted(&self) -> u64 {
        let state = self.state();
        state.notices as u64 + state.lost
    }

    /// Since the start: how many were lost, and the most that ever waited.
    pub(crate) fn stats(&self) -> serde_json::Value {
        let state = self.state();
        json!({ "lost": state.lost, "most_waiting": state.most })
    }
}

impl State {
    fn lose(&mut self, count: u64) {
        self.lost = self.lost.saturating_add(count);
        if let Some(Entry::Lost(lost)) = self.entries.back_mut() {
            *lost = lost.saturating_add(count);
        } else if count > 0 {
            self.entries.push_back(Entry::Lost(count));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice(command: &str) -> Notice {
        Notice {
            command: command.into(),
            args: json!({}),
            headers: BTreeMap::new(),
            generation: 1,
        }
    }

    fn drain(queue: &NoticeQueue) -> Vec<(String, Option<u64>)> {
        std::iter::from_fn(|| queue.try_recv())
            .map(|n| (n.command, n.args["dropped"].as_u64()))
            .collect()
    }

    #[test]
    fn a_loss_is_told_once_and_where_it_was() {
        let queue = NoticeQueue::default();
        for _ in 0..MAX_NOTICES + 5 {
            queue.push(notice("before"), 1);
        }
        // Nothing more until it is half empty; then what comes is taken again,
        // and a loss after it, here one of the transport, is told after it.
        for _ in 0..MAX_NOTICES / 2 - 1 {
            assert_eq!(queue.try_recv().unwrap().command, "before");
        }
        queue.push(notice("too soon"), 1);
        assert_eq!(queue.try_recv().unwrap().command, "before");
        queue.push(notice("after"), 1);
        queue.lost(3);
        queue.lost(1);
        let told = drain(&queue);
        let half = MAX_NOTICES / 2;
        assert_eq!(told.len(), half + 3);
        assert!(told[..half].iter().all(|(command, _)| command == "before"));
        assert_eq!(told[half], ("bus.overflow".into(), Some(6)));
        assert_eq!(told[half + 1], ("after".into(), None));
        assert_eq!(told[half + 2], ("bus.overflow".into(), Some(4)));
        assert!(queue.is_empty());
        assert_eq!(
            queue.stats(),
            json!({ "lost": 10, "most_waiting": MAX_NOTICES })
        );
    }

    #[test]
    fn a_flood_leaves_one_loss_for_each_half() {
        let queue = NoticeQueue::default();
        let (mut sent, mut taken, mut markers, mut lost) = (0_u64, 0_u64, 0_u64, 0_u64);
        // Each frame takes its share while twice as many arrive.
        while sent < 5000 {
            for _ in 0..PER_FRAME * 2 {
                queue.push(notice("event"), 1);
                sent += 1;
            }
            for _ in 0..PER_FRAME {
                match queue.try_recv() {
                    Some(n) if n.command == "bus.overflow" => {
                        markers += 1;
                        lost += n.args["dropped"].as_u64().unwrap();
                    }
                    Some(_) => taken += 1,
                    None => break,
                }
            }
        }
        for (command, dropped) in drain(&queue) {
            if command == "bus.overflow" {
                markers += 1;
                lost += dropped.unwrap();
            } else {
                taken += 1;
            }
        }
        assert_eq!(taken + lost, sent, "every loss is told");
        assert!(taken > 2 * MAX_NOTICES as u64, "it opens again: {taken}");
        assert!(markers > 0 && markers <= sent.div_ceil(MAX_NOTICES as u64 / 2));
    }

    #[test]
    fn a_full_queue_still_takes_word_of_the_connection() {
        let queue = NoticeQueue::default();
        for _ in 0..MAX_NOTICES + 1 {
            queue.push(notice("event"), 1);
        }
        queue.push_own(notice("bus.disconnected"));
        queue.push(notice("event"), 1);
        queue.push_own(notice("bus.connected"));
        let told = drain(&queue);
        let last: Vec<_> = told[MAX_NOTICES..]
            .iter()
            .map(|(command, _)| command.as_str())
            .collect();
        assert_eq!(
            last,
            [
                "bus.overflow",
                "bus.disconnected",
                "bus.overflow",
                "bus.connected"
            ]
        );
    }

    #[test]
    fn bytes_are_bounded_and_given_back() {
        let queue = NoticeQueue::default();
        // Larger than the limit, but nothing else waits.
        queue.push(notice("large"), MAX_BYTES * 2);
        queue.push(notice("small"), 1);
        assert_eq!(
            drain(&queue),
            [("large".into(), None), ("bus.overflow".into(), Some(1))]
        );
        for _ in 0..3 {
            queue.push(notice("half"), MAX_BYTES / 2);
        }
        // The bytes of the one that leaves are given back: just half is open.
        assert_eq!(queue.try_recv().unwrap().command, "half");
        queue.push(notice("again"), MAX_BYTES / 2);
        assert_eq!(
            drain(&queue),
            [
                ("half".into(), None),
                ("bus.overflow".into(), Some(1)),
                ("again".into(), None)
            ]
        );
    }
}
