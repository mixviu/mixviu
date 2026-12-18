// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use props::PropValue;

pub(super) const PATH: &str = "bus.activity";

// On the staging desk, steady background traffic measured 0–2 msg/s and a paced
// noded.ping burst measured about 87 msg/s.
const LOW_MIN: u64 = 5;
const BUSY_MIN: u64 = 50;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Level {
    #[default]
    Idle,
    Low,
    Busy,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Reading {
    level: Level,
    rate: u64,
}

impl Reading {
    pub(super) fn value(self) -> PropValue {
        let level = match self.level {
            Level::Idle => "idle",
            Level::Low => "low",
            Level::Busy => "busy",
        };
        PropValue::Object(
            [
                ("level".into(), PropValue::from(level)),
                ("rate".into(), PropValue::from(self.rate)),
            ]
            .into(),
        )
    }
}

#[derive(Default)]
pub(super) struct Activity {
    routed: AtomicU64,
    sampler: Mutex<Sampler>,
}

impl Activity {
    pub(super) fn count(&self) {
        self.routed.fetch_add(1, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(super) fn routed_count(&self) -> u64 {
        self.routed.load(Ordering::Relaxed)
    }

    pub(super) fn reading(&self) -> Reading {
        self.sampler.lock().unwrap().reading
    }

    pub(super) fn sample(&self, elapsed: Duration) -> Option<(Reading, Reading)> {
        let count = self.routed.swap(0, Ordering::Relaxed);
        let rate = (count as f64 / elapsed.as_secs_f64()).round() as u64;
        self.sampler.lock().unwrap().sample(rate)
    }
}

#[derive(Default)]
struct Sampler {
    reading: Reading,
    pending: Option<Level>,
}

impl Sampler {
    fn sample(&mut self, rate: u64) -> Option<(Reading, Reading)> {
        let level = match rate {
            BUSY_MIN.. => Level::Busy,
            LOW_MIN..BUSY_MIN => Level::Low,
            _ => Level::Idle,
        };
        if level == self.reading.level {
            self.pending = None;
            return None;
        }
        // Two consecutive one-second samples must agree on the new level.
        if self.pending != Some(level) {
            self.pending = Some(level);
            return None;
        }
        self.pending = None;
        let previous = self.reading;
        self.reading = Reading { level, rate };
        Some((previous, self.reading))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hysteresis_restarts_when_the_candidate_changes_or_returns_to_current() {
        let mut sampler = Sampler::default();
        assert_eq!(sampler.sample(4), None);
        assert_eq!(sampler.sample(5), None);
        assert_eq!(sampler.sample(4), None);
        assert_eq!(sampler.sample(49), None);
        assert_eq!(sampler.sample(50), None);
        assert_eq!(sampler.sample(49), None);
        let (_, low) = sampler.sample(5).unwrap();
        assert_eq!(
            low,
            Reading {
                level: Level::Low,
                rate: 5
            }
        );
        assert_eq!(sampler.sample(50), None);
        let (_, busy) = sampler.sample(71).unwrap();
        assert_eq!(
            busy,
            Reading {
                level: Level::Busy,
                rate: 71
            }
        );
        assert_eq!(sampler.sample(0), None);
        assert_eq!(sampler.sample(0), Some((busy, Reading::default())));
    }
}
