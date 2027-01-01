// SPDX-License-Identifier: MIT OR Apache-2.0
//! Incremental WebM player. All backend calls and decoding belong to the caller
//! thread. Send commands between ticks, including while an exact seek rolls.

mod audio;
mod clock;
#[cfg(test)]
mod tests;
mod video;

use crate::{DecodedFrame, MAX_PICTURES, Result, Source, hint};
use audio::Audio;
pub use clock::SoundReading;
use clock::{Change, Clock, MS, RATE, SECOND, due};
use media_play_wire::{
    Event, Layout, PauseReason, Phase, Position, SeekMode, SoundStatus, VERSION,
};
use std::{
    collections::VecDeque,
    io::{Read, Seek},
    sync::Arc,
};
use video::{Kept, Picture, Video, same_picture};

const SEEK_BUDGET: u64 = 4 * SECOND;

pub trait SoundSink {
    /// Return false when sound is disabled or the backend is unavailable.
    fn open(&mut self, channels: usize) -> Result<bool>;
    fn read(&self) -> SoundReading;
    fn write(&mut self, pcm: &[f32]) -> Result<usize>;
    fn pause(&mut self) -> Result<()>;
    fn resume(&mut self) -> Result<()>;
    fn flush(&mut self) -> Result<()>;
    fn disconnect(&mut self);
}

pub trait PictureSink {
    /// Return false if the picture had to be dropped.
    fn present(&mut self, pts_ns: u64, picture: &DecodedFrame) -> Result<bool>;
    fn position(&mut self, position: Position);
    fn event(&mut self, event: Event) -> Result<()>;
}

pub struct Facts {
    pub width: u32,
    pub height: u32,
    pub duration_ns: Option<u64>,
    pub frame_ns: Option<u64>,
    pub has_sound: bool,
    video_track: u64,
    scale_ns: u64,
}

struct Roll {
    id: u64,
    target: u64,
    mode: SeekMode,
    candidate: Option<Picture>,
    started: u64,
    resume: bool,
    back: usize,
    previous: VecDeque<u64>,
    kept: Kept,
}

pub struct Player<R, S, P> {
    pub facts: Facts,
    video: Video<R>,
    audio: Option<Audio<R>>,
    sound: S,
    pictures: P,
    clock: Clock,
    published: Option<Position>,
    phase: Phase,
    sound_status: Option<SoundStatus>,
    sound_enabled: bool,
    held: Option<Picture>,
    /// Straight before `held`; empty while the film plays.
    kept: Kept,
    shown: Option<Arc<DecodedFrame>>,
    /// The held picture found every slot in use and still has to be shown.
    owed: bool,
    roll: Option<Roll>,
    forward: u32,
    dropped: u64,
    stalled: bool,
    fault: bool,
}

impl<R: Read + Seek, S: SoundSink, P: PictureSink> Player<R, S, P> {
    pub fn facts(source: &Source<R>) -> Result<Facts> {
        let facts = source.track_facts()?;
        let audio = facts.tracks.iter().find(|track| track.kind == 2);
        let track = facts
            .tracks
            .iter()
            .find(|track| track.kind == 1)
            .filter(|track| track.codec == "V_AV1")
            .ok_or_else(|| {
                if audio.is_some() && !facts.tracks.iter().any(|track| track.kind == 1) {
                    hint::VideoInputError::SoundOnly
                } else {
                    hint::VideoInputError::NoAv1
                }
            })?;
        let width = u32::try_from(track.width).map_err(|_| hint::VideoInputError::Dimensions)?;
        let height = u32::try_from(track.height).map_err(|_| hint::VideoInputError::Dimensions)?;
        Layout::picture_bytes(width, height).map_err(|_| hint::VideoInputError::Dimensions)?;
        if audio.is_some_and(|track| track.codec != "A_OPUS") {
            return Err(hint::VideoInputError::NoOpus.into());
        }
        let duration_ns = facts
            .duration
            .map(|ticks| ticks * facts.scale_ns as f64)
            .filter(|ns| ns.is_finite() && *ns > 0.0 && *ns < i64::MAX as f64)
            .map(|ns| ns.round() as u64);
        Ok(Facts {
            width,
            height,
            duration_ns,
            frame_ns: (track.default_duration_ns > 0).then_some(track.default_duration_ns),
            has_sound: audio.is_some(),
            video_track: track.number,
            scale_ns: facts.scale_ns,
        })
    }

    pub fn new(source: Source<R>, audio: Option<Source<R>>, sound: S, pictures: P) -> Result<Self> {
        let facts = Self::facts(&source)?;
        let sound_enabled = audio.is_some();
        let audio = audio.map(Audio::new).transpose()?;
        Ok(Self {
            facts,
            video: Video::new(source)?,
            audio,
            sound,
            pictures,
            clock: Clock::default(),
            published: None,
            phase: Phase::Ready,
            sound_status: None,
            sound_enabled,
            held: None,
            kept: Kept::default(),
            shown: None,
            owed: false,
            roll: None,
            forward: 0,
            dropped: 0,
            stalled: false,
            fault: false,
        })
    }

    pub fn ready(&mut self, now: u64) -> Result<()> {
        self.pictures.event(Event::Ready {
            version: VERSION,
            width: self.facts.width,
            height: self.facts.height,
            duration_ms: self.facts.duration_ns.map(|ns| ns / MS),
            fps: self.facts.frame_ns.map(|ns| SECOND as f64 / ns as f64),
            has_sound: self.facts.has_sound,
        })?;
        if !self.sound_enabled {
            self.set_sound(now, SoundStatus::None, None)?;
        }
        self.publish_position(now);
        Ok(())
    }

    pub fn play(&mut self, now: u64) -> Result<()> {
        if let Some(roll) = self.roll.as_mut() {
            roll.resume = true;
            return Ok(());
        }
        if self.fault {
            return self.error(now, "Seek before resuming after a decode error".into());
        }
        if self.phase == Phase::Ended {
            self.seek(now, 0, SeekMode::Exact, 0)?;
            if let Some(roll) = self.roll.as_mut() {
                roll.resume = true;
            }
            return Ok(());
        }
        if self.phase == Phase::Playing
            && self
                .audio
                .as_ref()
                .is_none_or(|audio| audio.active && !audio.lost)
        {
            return Ok(());
        }
        self.forward = 0;
        if self
            .audio
            .as_ref()
            .is_none_or(|audio| !audio.active || audio.lost)
        {
            let at = self.clock.position(now);
            self.prepare_sound(now, at, true)?;
        }
        self.start_clock(now);
        self.state(now, Phase::Playing, None)
    }

    fn start_clock(&mut self, now: u64) {
        self.kept.clear();
        if self.held.is_none() || self.audio.as_ref().is_some_and(|audio| audio.active) {
            // A paused wall anchor becomes live only after prefill/resume and a
            // valid graph reading. This keeps the first picture on screen.
            self.clock.pause(now);
        } else {
            self.clock.wall(now);
        }
    }

    pub fn pause(&mut self, now: u64, reason: PauseReason) -> Result<()> {
        if let Some(roll) = self.roll.as_mut() {
            roll.resume = false;
            return Ok(());
        }
        self.freeze(now)?;
        if self.phase == Phase::Playing {
            // A picture may have come due since the last tick.
            let at = self.clock.position(now);
            let next = self.video.pending.as_ref();
            let is_due = next.is_some_and(|next| due(next.pts, at));
            if is_due && let Some(picture) = self.video.take() {
                self.show(picture)?;
            }
        }
        self.forward = 0;
        self.stalled = false;
        if self.phase != Phase::Ended {
            self.state(now, Phase::Paused, Some(reason))?;
        }
        Ok(())
    }

    fn freeze(&mut self, now: u64) -> Result<()> {
        self.clock.pause(now);
        if let Some(audio) = self.audio.as_mut().filter(|audio| audio.running) {
            audio.running = false;
            if let Err(error) = self.sound.pause() {
                self.sound_failed(now, error)?;
                // That starts the wall clock for a film that goes on; this one stops.
                self.clock.pause(now);
            }
        }
        self.publish_position(now);
        Ok(())
    }

    pub fn gain(&mut self, now: u64, level: f32) -> Result<()> {
        if !(0.0..=1.0).contains(&level) {
            return self.error(now, "gain must be between 0 and 1".into());
        }
        if let Some(audio) = self.audio.as_mut() {
            audio.gain(level);
        }
        Ok(())
    }

    pub fn seek(&mut self, now: u64, target: u64, mode: SeekMode, id: u64) -> Result<()> {
        self.start_seek(now, target, mode, id, 0)
    }

    fn start_seek(
        &mut self,
        now: u64,
        target: u64,
        mode: SeekMode,
        id: u64,
        back: usize,
    ) -> Result<()> {
        let resume = self
            .roll
            .as_ref()
            .map_or(self.phase == Phase::Playing, |roll| roll.resume);
        self.freeze(now)?;
        self.forward = 0;
        self.stalled = false;
        self.fault = false;
        self.kept.clear();
        let target = self
            .facts
            .duration_ns
            .map_or(target, |duration| target.min(duration));
        self.state(now, Phase::Seeking, None)?;
        if back > 1 {
            self.video.rewind()?;
        } else {
            self.video.restart(target)?;
        }
        self.roll = Some(Roll {
            id,
            target,
            mode,
            candidate: None,
            started: now,
            resume,
            back,
            previous: VecDeque::new(),
            kept: Kept::default(),
        });
        Ok(())
    }

    pub fn step(&mut self, now: u64, frames: i32) -> Result<()> {
        if frames == 0 || u64::from(frames.unsigned_abs()) > MAX_PICTURES {
            return self.error(now, "step requires a valid count".into());
        }
        // The caller sees a phase late, so a step can arrive during a seek or
        // while playing (a held key does that). It is dropped, not an error:
        // an error ends the player on the other side.
        if self.fault || !matches!(self.phase, Phase::Ready | Phase::Paused | Phase::Ended) {
            return Ok(());
        }
        if frames > 0 {
            // Before the first picture there is nothing to step from, and after
            // the end nothing to step to: there, play still starts from 0.
            if self.held.is_some() && self.phase != Phase::Ended {
                self.forward = frames as u32;
            }
            return Ok(());
        }
        let back = frames.unsigned_abs() as usize;
        if back <= self.kept.len() {
            return self.step_back_kept(now, back);
        }
        if let Some(pts) = self.held.as_ref().map(|p| p.pts).filter(|&pts| pts > 0) {
            self.start_seek(
                now,
                pts - 1,
                SeekMode::Exact,
                0,
                back,
            )?;
        }
        Ok(())
    }

    /// Step back among the kept pictures. Those passed come next again, so
    /// nothing has to be decoded for the way forward either.
    fn step_back_kept(&mut self, now: u64, back: usize) -> Result<()> {
        self.forward = 0;
        for _ in 0..back {
            let earlier = self.kept.pop().ok_or("no earlier picture")?;
            if let Some(passed) = self.held.replace(earlier) {
                self.video.put_back(passed);
            }
        }
        let picture = self.held.clone().ok_or("no earlier picture")?;
        let at = picture.pts;
        self.show(picture)?;
        self.clock.place(now, at, false);
        self.publish_position(now);
        self.prepare_sound(now, at, false)?;
        self.state(now, Phase::Paused, None)
    }

    pub fn tick(&mut self, now: u64) -> Result<()> {
        if self.fault {
            return Ok(());
        }
        if self.owed
            && let Some(held) = self.held.clone()
            && self.pictures.present(held.pts, &held.pixels)?
        {
            self.shown = Some(held.pixels);
            self.owed = false;
            self.dropped -= 1;
        }
        if let Some(roll) = self.roll.take() {
            return self.roll_tick(now, roll);
        }
        if self.held.is_none() {
            self.video.pump(&self.facts)?;
            if let Some(first) = self.video.take() {
                self.show(first)?;
                if self.phase == Phase::Playing {
                    self.start_clock(now);
                    self.publish_position(now);
                }
            } else if self.video.eof.is_some() {
                return Err("WebM contains no decodable pictures".into());
            }
            return Ok(());
        }
        if self.forward > 0 {
            return self.forward_tick(now);
        }
        if self.phase != Phase::Playing {
            return Ok(());
        }
        if !self.stalled {
            self.sound_tick(now)?;
        }
        if !self.clock.snapshot(now).playing && !self.stalled {
            return Ok(());
        }
        let position = self.clock.position(now);
        let mut due_picture = None;
        for _ in 0..8 {
            self.video.pump(&self.facts)?;
            match self.video.pending.as_ref() {
                Some(picture) if due(picture.pts, position) => {
                    if due_picture
                        .replace(self.video.take().unwrap())
                        .is_some()
                    {
                        self.dropped += 1;
                    }
                }
                Some(_) => break,
                None if self.video.eof.is_some() => break,
                None => {}
            }
        }
        if let Some(picture) = due_picture {
            self.show(picture)?;
        }
        if let Some(end) = self
            .video
            .eof
            .filter(|&end| position >= end && self.video.pending.is_none())
        {
            self.stalled = false;
            self.freeze(now)?;
            self.clock.place(now, end, false);
            self.publish_position(now);
            self.phase = Phase::Ended;
            return self.pictures.event(Event::Ended {
                position_ms: end / MS,
                message: self.video.truncated.then(|| {
                    format!(
                        "Ends early at {}:{:02}",
                        end / (60 * SECOND),
                        (end / SECOND) % 60
                    )
                }),
            });
        }
        let caught_up = self.video.pending.is_some() || self.video.eof.is_some();
        if self.stalled && caught_up {
            self.stalled = false;
            self.start_clock(now);
            self.state(now, Phase::Playing, None)?;
        } else if !self.stalled
            && !caught_up
            && self
                .audio
                .as_ref()
                .is_some_and(|audio| audio.running && !audio.lost)
            && self
                .held
                .as_ref()
                .is_some_and(|held| position.saturating_sub(held.pts) > 500 * MS)
        {
            self.stalled = true;
            self.freeze(now)?;
            self.emit_state(now, Phase::Paused, Some(PauseReason::Stall))?;
        }
        self.publish_position(now);
        Ok(())
    }

    fn roll_tick(&mut self, now: u64, mut roll: Roll) -> Result<()> {
        let bounded = roll.mode == SeekMode::Auto;
        let timed_out = bounded && now.saturating_sub(roll.started) >= SEEK_BUDGET;
        if timed_out && let Some(picture) = roll.candidate.take() {
            let pts = picture.pts;
            return self.finish_seek(now, roll, picture, pts, false);
        }
        self.video.pump(&self.facts)?;
        if roll.candidate.is_none()
            && let Some(picture) = self.video.take()
        {
            if picture.pts > roll.target {
                if roll.previous.is_empty() {
                    // The film starts later than the target. No earlier picture
                    // exists, so this holds for every kind of seek.
                    let pts = picture.pts;
                    return self.finish_seek(now, roll, picture, pts, false);
                }
                return Err("no picture at or before the seek target".into());
            }
            if roll.back <= 1 {
                self.show(picture.clone())?;
            }
            roll.previous.push_back(picture.pts);
            if roll.mode == SeekMode::Keyframe || (picture.pts == roll.target && roll.back == 0) {
                let exact = picture.pts == roll.target;
                let pts = picture.pts;
                return self.finish_seek(now, roll, picture, pts, exact);
            }
            if timed_out {
                let pts = picture.pts;
                return self.finish_seek(now, roll, picture, pts, false);
            }
            roll.candidate = Some(picture);
        }
        if let Some(picture) = self.video.pending.as_ref() {
            if picture.pts == roll.target && roll.back == 0 {
                let picture = self.video.take().unwrap();
                let pts = picture.pts;
                return self.finish_seek(now, roll, picture, pts, true);
            }
            if picture.pts <= roll.target {
                let picture = self.video.take().unwrap();
                if roll.back > 1 && roll.previous.back() != Some(&picture.pts) {
                    if roll.previous.len() == roll.back {
                        roll.previous.pop_front();
                    }
                    roll.previous.push_back(picture.pts);
                }
                if let Some(passed) = roll.candidate.replace(picture) {
                    roll.kept.push(passed);
                }
            }
        }
        if roll.candidate.is_none() && self.video.eof.is_some() {
            return Err("no picture at seek target".into());
        }
        if self.video.pending.is_some() || self.video.eof.is_some() {
            if roll.back > 1 {
                let at = *roll.previous.front().ok_or("no earlier picture")?;
                self.start_seek(now, at, SeekMode::Exact, roll.id, 0)?;
                if let Some(next) = self.roll.as_mut() {
                    // Play may have been pressed on the way back.
                    next.resume = roll.resume;
                }
                return Ok(());
            }
            let picture = roll.candidate.take().ok_or("no picture at seek target")?;
            let at = if roll.back == 1 {
                picture.pts
            } else {
                self.video
                    .eof
                    .map_or(roll.target, |end| roll.target.min(end))
            };
            return self.finish_seek(now, roll, picture, at, true);
        }
        self.roll = Some(roll);
        Ok(())
    }

    fn finish_seek(
        &mut self,
        now: u64,
        mut roll: Roll,
        picture: Picture,
        position: u64,
        exact: bool,
    ) -> Result<()> {
        if let Some(passed) = roll.candidate.take() {
            roll.kept.push(passed);
        }
        self.kept = roll.kept;
        self.show(picture)?;
        self.clock.place(now, position, false);
        self.prepare_sound(now, position, true)?;
        self.publish_position(now);
        self.pictures.event(Event::Seeked {
            id: roll.id,
            position_ms: position / MS,
            exact,
        })?;
        if roll.resume {
            self.start_clock(now);
            self.state(now, Phase::Playing, None)
        } else {
            self.state(now, Phase::Paused, None)
        }
    }

    fn forward_tick(&mut self, now: u64) -> Result<()> {
        self.video.pump(&self.facts)?;
        if let Some(picture) = self.video.take() {
            self.forward -= 1;
            let pts = picture.pts;
            if let Some(passed) = self.held.take() {
                self.kept.push(passed);
            }
            self.show(picture)?;
            self.clock.place(now, pts, false);
            self.publish_position(now);
        } else if self.video.eof.is_some() {
            self.forward = 0;
        }
        if self.forward == 0 {
            self.prepare_sound(now, self.clock.position(now), false)?;
            self.state(now, Phase::Paused, None)?;
        }
        Ok(())
    }

    fn show(&mut self, picture: Picture) -> Result<()> {
        self.owed = false;
        if self.shown.as_ref().is_none_or(|last| {
            !Arc::ptr_eq(last, &picture.pixels) && !same_picture(last, &picture.pixels)
        }) {
            if self.pictures.present(picture.pts, &picture.pixels)? {
                self.shown = Some(picture.pixels.clone());
            } else {
                self.owed = true;
                self.dropped += 1;
            }
        }
        self.held = Some(picture);
        Ok(())
    }

    fn prepare_sound(&mut self, now: u64, position: u64, reopen: bool) -> Result<()> {
        let Some(audio) = self.audio.as_mut() else {
            return Ok(());
        };
        let result = (|| {
            if audio.active
                && let Err(error) = self.sound.flush()
            {
                if !audio.lost || !reopen {
                    return Err(error);
                }
                self.sound.disconnect();
                audio.active = false;
            }
            if !audio.active && reopen {
                audio.active = self.sound.open(audio.channels)?;
                if audio.active {
                    self.sound.flush()?;
                }
            }
            if audio.active {
                audio.reset(position, position)?;
            }
            Ok(audio.active)
        })();
        match result {
            Ok(true) => self.set_sound(now, SoundStatus::Ok, None),
            Ok(false) if reopen => self.set_sound(
                now,
                SoundStatus::Unavailable,
                Some("No sound: PipeWire is not running".into()),
            ),
            Ok(false) => Ok(()),
            Err(error) => self.sound_failed(now, error),
        }
    }

    fn sound_tick(&mut self, now: u64) -> Result<()> {
        let Some(audio) = self.audio.as_mut().filter(|audio| audio.active) else {
            return Ok(());
        };
        let reading = self.sound.read();
        match self.clock.observe(now, reading) {
            Change::Lost => {
                audio.lost = true;
                return self.set_sound(now, SoundStatus::Lost, Some("Sound clock stopped".into()));
            }
            Change::Returned => {
                let at = self.clock.position(now);
                self.clock.pause(now);
                self.publish_position(now);
                return self.prepare_sound(now, at, false);
            }
            Change::None => {}
        }
        if audio.lost {
            return Ok(());
        }
        let result = (|| {
            if audio.pump(&mut self.sound, reading)? && !audio.running {
                self.sound.resume()?;
                audio.running = true;
                self.clock
                    .wait_for_sound(now, audio.origin_ns, reading.epoch);
            }
            Ok(())
        })();
        if let Err(error) = result {
            self.sound_failed(now, error)?;
        }
        Ok(())
    }

    fn sound_failed(&mut self, now: u64, error: Box<dyn std::error::Error>) -> Result<()> {
        if let Some(audio) = self.audio.as_mut() {
            audio.active = false;
            audio.running = false;
            audio.lost = false;
        }
        self.sound.disconnect();
        if self.phase == Phase::Playing && !self.stalled {
            self.clock.wall(now);
        }
        self.set_sound(now, SoundStatus::Lost, Some(error.to_string()))
    }

    fn set_sound(&mut self, now: u64, status: SoundStatus, message: Option<String>) -> Result<()> {
        if self.sound_status.replace(status) != Some(status) {
            self.pictures.event(Event::Sound {
                status,
                position_ms: self.clock.position(now) / MS,
                message,
            })?;
        }
        Ok(())
    }

    pub fn fail(&mut self, now: u64, message: String, hint: Option<String>) -> Result<()> {
        self.freeze(now)?;
        self.roll = None;
        self.fault = true;
        self.state(now, Phase::Paused, None)?;
        self.pictures.event(Event::Error {
            position_ms: self.clock.position(now) / MS,
            message,
            hint,
        })
    }

    pub fn error(&mut self, now: u64, message: String) -> Result<()> {
        self.pictures.event(Event::Error {
            position_ms: self.clock.position(now) / MS,
            message,
            hint: None,
        })
    }

    fn state(&mut self, now: u64, phase: Phase, reason: Option<PauseReason>) -> Result<()> {
        self.phase = phase;
        self.publish_position(now);
        self.emit_state(now, phase, reason)
    }

    fn emit_state(&mut self, now: u64, phase: Phase, reason: Option<PauseReason>) -> Result<()> {
        self.pictures.event(Event::State {
            phase,
            position_ms: self.clock.position(now) / MS,
            reason,
            dropped_frames: self.dropped,
        })
    }

    fn publish_position(&mut self, now: u64) {
        let position = self.clock.snapshot(now);
        if self.published.is_none_or(|last| {
            last.playing != position.playing
                || last
                    .position_ns
                    .saturating_add(if last.playing {
                        now.saturating_sub(last.monotonic_ns)
                    } else {
                        0
                    })
                    .abs_diff(position.position_ns)
                    >= 20 * MS
                || !position.playing && last.position_ns != position.position_ns
        }) {
            self.pictures.position(position);
            self.published = Some(position);
        }
    }

    pub fn pictures_mut(&mut self) -> &mut P {
        &mut self.pictures
    }

    /// Whether the next tick has work that should not wait. The caller ticks
    /// either way, every 2 ms when this is false; that is soon enough for a
    /// picture that waits for a free slot, and leaves the core idle.
    pub fn busy(&self) -> bool {
        !self.fault
            && (self.roll.is_some() || self.forward > 0 || self.held.is_none() || self.stalled)
    }
}
