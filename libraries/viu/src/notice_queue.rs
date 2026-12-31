// SPDX-License-Identifier: MIT OR Apache-2.0
//! What the Bus tells an app that wants no reply, kept until the app has time.
//!
//! The queue is bounded in number and in bytes. A notice that finds it full is
//! lost, and the app is told: one `bus.overflow` stands where the loss was, so
//! the app first handles what came before, then knows that it has to read
//! again, then goes on with what came after.
use crate::native_bus::Notice;
use serde_json::json;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Mutex,
};

/// Room for a burst that arrives while the app draws or its script runs.
const MAX_NOTICES: usize = 1024;
const MAX_BYTES: usize = 4 * 1024 * 1024;

enum Entry {
    Notice { notice: Notice, bytes: usize },
    Lost(u64),
}

#[derive(Default)]
struct State {
    entries: VecDeque<Entry>,
    /// Notices that count towards the limit, and their bytes.
    notices: usize,
    bytes: usize,
}

#[derive(Default)]
pub struct NoticeQueue(Mutex<State>);

impl NoticeQueue {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Take a notice of `bytes` on the wire, or count it as lost. One that is
    /// larger than the whole limit is taken when nothing else waits.
    pub(crate) fn push(&self, notice: Notice, bytes: usize) {
        let mut state = self.state();
        let full = state.notices >= MAX_NOTICES
            || (state.notices > 0 && state.bytes.saturating_add(bytes) > MAX_BYTES);
        if full {
            state.lose(1);
            return;
        }
        state.notices += 1;
        state.bytes += bytes;
        state.entries.push_back(Entry::Notice { notice, bytes });
    }

    /// Take a notice of the connection's own. There are few of them, and an
    /// app that misses one keeps a wrong idea of its connection: never lost.
    pub(crate) fn push_own(&self, notice: Notice) {
        let mut state = self.state();
        state.notices += 1;
        state.entries.push_back(Entry::Notice { notice, bytes: 0 });
    }

    /// Messages lost before they came here.
    pub(crate) fn lost(&self, count: u64) {
        self.state().lose(count);
    }

    pub fn try_recv(&self) -> Option<Notice> {
        let mut state = self.state();
        match state.entries.pop_front()? {
            Entry::Notice { notice, bytes } => {
                state.notices -= 1;
                state.bytes -= bytes;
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
}

impl State {
    fn lose(&mut self, count: u64) {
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
        // Room again, then a second loss after what was admitted.
        assert_eq!(queue.try_recv().unwrap().command, "before");
        queue.push(notice("after"), 1);
        queue.push(notice("after"), 1);
        queue.lost(3);
        let told = drain(&queue);
        assert_eq!(told.len(), MAX_NOTICES + 2);
        assert!(
            told[..MAX_NOTICES - 1]
                .iter()
                .all(|(command, _)| command == "before")
        );
        assert_eq!(told[MAX_NOTICES - 1], ("bus.overflow".into(), Some(5)));
        assert_eq!(told[MAX_NOTICES], ("after".into(), None));
        assert_eq!(told[MAX_NOTICES + 1], ("bus.overflow".into(), Some(4)));
        assert!(queue.is_empty());
    }

    #[test]
    fn a_full_queue_still_takes_word_of_the_connection() {
        let queue = NoticeQueue::default();
        for _ in 0..MAX_NOTICES + 1 {
            queue.push(notice("event"), 1);
        }
        queue.push_own(notice("bus.disconnected"));
        queue.push_own(notice("bus.connected"));
        let told = drain(&queue);
        let last: Vec<_> = told[MAX_NOTICES..]
            .iter()
            .map(|(command, _)| command.as_str())
            .collect();
        assert_eq!(last, ["bus.overflow", "bus.disconnected", "bus.connected"]);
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
        assert_eq!(
            drain(&queue),
            [
                ("half".into(), None),
                ("half".into(), None),
                ("bus.overflow".into(), Some(1))
            ]
        );
    }
}
