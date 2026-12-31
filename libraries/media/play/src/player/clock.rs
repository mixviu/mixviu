// SPDX-License-Identifier: MIT OR Apache-2.0
use media_play_wire::Position;

pub(super) const MS: u64 = 1_000_000;
pub(super) const RATE: u64 = 48_000;
pub(super) const SECOND: u64 = 1000 * MS;

#[derive(Clone, Copy, Debug, Default)]
pub struct SoundReading {
    pub epoch: u64,
    /// Frames heard since the most recent flush.
    pub frames: u64,
    /// CLOCK_MONOTONIC at the graph snapshot.
    pub monotonic_ns: u64,
    pub valid: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Lead {
    Wall,
    Waiting,
    Sound,
    Lost,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Change {
    None,
    Lost,
    Returned,
}

pub(super) struct Clock {
    anchor: Position,
    lead: Lead,
    rate: u64,
    epoch: u64,
    origin: u64,
    reading: Option<u64>,
    interval: u64,
    started: u64,
    slew: i64,
}

impl Default for Clock {
    fn default() -> Self {
        Self {
            anchor: Position::default(),
            lead: Lead::Wall,
            rate: RATE,
            epoch: 0,
            origin: 0,
            reading: None,
            interval: 0,
            started: 0,
            slew: 0,
        }
    }
}

impl Clock {
    pub fn set_rate(&mut self, rate: u32) {
        self.rate = u64::from(rate).max(1);
    }
    pub fn position(&self, now: u64) -> u64 {
        let elapsed = if self.anchor.playing {
            now.saturating_sub(self.anchor.monotonic_ns)
        } else {
            0
        };
        let adjustment = self.slew.unsigned_abs().min(elapsed / 20);
        self.anchor
            .position_ns
            .saturating_add(elapsed)
            .saturating_add_signed(if self.slew < 0 {
                -(adjustment as i64)
            } else {
                adjustment as i64
            })
    }

    pub fn snapshot(&self, now: u64) -> Position {
        Position {
            position_ns: self.position(now),
            monotonic_ns: now,
            playing: self.anchor.playing,
        }
    }

    pub fn place(&mut self, now: u64, position_ns: u64, playing: bool) {
        self.anchor = Position {
            position_ns,
            monotonic_ns: now,
            playing,
        };
        self.slew = 0;
    }

    pub fn wall(&mut self, now: u64) {
        self.place(now, self.position(now), true);
        self.lead = Lead::Wall;
    }

    pub fn wait_for_sound(&mut self, now: u64, origin: u64, epoch: u64) {
        if epoch != self.epoch {
            self.reading = None;
        }
        self.place(now, self.position(now), false);
        self.lead = Lead::Waiting;
        self.epoch = epoch;
        self.origin = origin;
        self.started = now;
    }

    pub fn pause(&mut self, now: u64) {
        self.place(now, self.position(now), false);
        self.lead = Lead::Wall;
    }

    pub fn observe(&mut self, now: u64, sample: SoundReading) -> Change {
        if self.lead == Lead::Wall {
            return Change::None;
        }
        let fresh = sample.valid
            && sample.epoch == self.epoch
            && sample.monotonic_ns >= self.started
            && self.reading.is_none_or(|last| sample.monotonic_ns > last);
        if fresh {
            let previous = self.reading.replace(sample.monotonic_ns);
            if self.lead == Lead::Lost {
                return Change::Returned;
            }
            if let Some(last) = previous.filter(|_| self.lead == Lead::Sound) {
                self.interval = sample.monotonic_ns - last;
            }
            let heard = self
                .origin
                .saturating_add(
                    (u128::from(sample.frames) * u128::from(SECOND) / u128::from(self.rate))
                        .min(u128::from(u64::MAX)) as u64,
                )
                .saturating_add(now.saturating_sub(sample.monotonic_ns));
            let predicted = self.position(now);
            if self.lead == Lead::Waiting || predicted.abs_diff(heard) > 100 * MS {
                self.place(now, heard, true);
            } else {
                self.place(now, predicted, true);
                self.slew = heard as i64 - predicted as i64;
            }
            self.lead = Lead::Sound;
        } else if self.lead != Lead::Lost
            && now.saturating_sub(self.reading.unwrap_or(0).max(self.started))
                >= (500 * MS).max(self.interval.saturating_mul(4))
        {
            self.place(now, self.position(now), true);
            self.lead = Lead::Lost;
            return Change::Lost;
        }
        Change::None
    }
}

pub(super) fn due(pts: u64, position: u64) -> bool {
    pts <= position
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(ms: u64, frames: u64, epoch: u64) -> SoundReading {
        SoundReading {
            epoch,
            frames,
            monotonic_ns: ms * MS,
            valid: true,
        }
    }

    #[test]
    fn sound_leads_stalls_returns_and_rejects_old_epoch() {
        let mut clock = Clock::default();
        clock.wait_for_sound(0, 0, 1);
        assert_eq!(clock.position(199 * MS), 0);
        assert_eq!(clock.observe(200 * MS, reading(200, 960, 1)), Change::None);
        assert!(!due(40 * MS, clock.position(219 * MS)));
        assert!(due(40 * MS, clock.position(220 * MS)));
        clock.observe(400 * MS, reading(400, 10_560, 1));
        assert_eq!(
            clock.observe(1199 * MS, reading(400, 10_560, 1)),
            Change::None
        );
        assert_eq!(
            clock.observe(1200 * MS, reading(400, 10_560, 1)),
            Change::Lost
        );
        assert_eq!(clock.position(1300 * MS), 1120 * MS);
        assert_eq!(
            clock.observe(1300 * MS, reading(1300, 123, 1)),
            Change::Returned
        );
        clock.place(1300 * MS, 50 * MS, false);
        clock.wait_for_sound(1300 * MS, 50 * MS, 2);
        clock.observe(1310 * MS, reading(1310, 96_000, 1));
        assert_eq!(clock.position(1310 * MS), 50 * MS);
        clock.observe(1320 * MS, reading(1320, 480, 2));
        assert_eq!(clock.position(1330 * MS), 70 * MS);
    }

    #[test]
    fn wall_clock_and_pause() {
        let mut clock = Clock::default();
        clock.wall(60 * MS);
        clock.pause(95 * MS);
        assert_eq!(clock.position(5000 * MS), 35 * MS);
        clock.wall(5000 * MS);
        assert_eq!(clock.position(6000 * MS), 1035 * MS);
    }
}
