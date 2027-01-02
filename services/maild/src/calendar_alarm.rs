// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2027 Mark Constable <mc@mixviu.ai>

//! Which alarms of a calendar item ring at a moment, and when the next one is due.
//! Both follow from the document, the account's indexed participation, and the clock.

use std::collections::HashSet;
use std::time::Instant;

use anyhow::Result;
use davproto::ical::{
    Alarm, ParticipationByItem, Schedule, Trigger, WrittenTime, acknowledge_alarm,
};

use crate::calendar_occurrence::{
    self, ExpansionStatus, MAX_OCCURRENCES, expand_until, first_open, written_due,
};

/// In seconds. An event's alarm rings until an hour after the event.
const AFTERWARDS: i64 = 3_600;
const DAY: i64 = 86_400;
/// Further ahead than any rule is followed.
const HORIZON: i64 = 100_000 * DAY;

/// Times are UTC milliseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ringing {
    /// The original local start of one date of a series.
    pub occurrence: Option<String>,
    pub alarm: String,
    pub due: i64,
    /// Empty for a to-do without a date, and for an alarm at a moment in a series.
    pub start: Option<WrittenTime>,
    pub duration: Option<String>,
    pub instant: Option<i64>,
    pub end: Option<i64>,
    pub text: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct Alarms {
    /// The latest first.
    pub ringing: Vec<Ringing>,
    /// The first moment after now at which an alarm is due.
    pub next: Option<i64>,
    /// When all that rings has stopped by itself. A to-do's alarm never does.
    pub until: Option<i64>,
    /// The dates could not be worked out fully.
    pub limited: bool,
    /// The time ran out: `next` and `until` say nothing, look again later.
    pub timed_out: bool,
}

/// One date of an item, in seconds.
#[derive(Default)]
struct Place {
    occurrence: Option<String>,
    start: Option<WrittenTime>,
    duration: Option<String>,
    instant: Option<i64>,
    end: Option<i64>,
    /// When a to-do is due. Days before that are counted on its own clock.
    due: Option<WrittenTime>,
}

#[derive(Default)]
struct Round {
    ringing: Vec<Ringing>,
    next: Option<i64>,
    until: Option<i64>,
}

struct Look<'a> {
    schedule: &'a Schedule,
    now: i64,
}

impl Look<'_> {
    /// `fixed`: the moment of the alarm counts, not a date of the series.
    fn at(&self, alarm: &Alarm, place: &Place, fixed: bool, round: &mut Round) {
        let (start, end) = (&place.start, place.due.as_ref().or(place.start.as_ref()));
        let moved = |from: Option<i64>, clock: Option<&WrittenTime>, days, seconds| {
            let zones = &self.schedule.zones;
            zones.moved(from?, clock?, days, seconds)
        };
        let due = match alarm.trigger {
            Trigger::Start { days, seconds } => moved(place.instant, start.as_ref(), days, seconds),
            Trigger::End { days, seconds } => moved(place.end, end, days, seconds),
            Trigger::At(at) => Some(at),
        };
        let Some(due) = due else { return };
        if alarm.acknowledged.is_some_and(|seen| seen >= due) {
            return;
        }
        if due > self.now {
            round.next = Some(round.next.map_or(due, |next| next.min(due)));
            return;
        }
        if self.schedule.event {
            // An alarm may be due after its event.
            let end = place.end.filter(|_| !fixed).map_or(due, |end| end.max(due));
            let stop = end.saturating_add(AFTERWARDS);
            if stop <= self.now {
                return;
            }
            round.until = round.until.max(Some(stop));
        }
        let none = Place::default();
        let place = if fixed { &none } else { place };
        round.ringing.push(Ringing {
            occurrence: place.occurrence.clone(),
            alarm: alarm.key.clone(),
            due: due * 1000,
            start: place.start.clone(),
            duration: place.duration.clone(),
            instant: place.instant.map(|at| at * 1000),
            end: place.end.map(|at| at * 1000),
            text: alarm.text.clone(),
        });
    }

    fn event(&self, alarms: &[Alarm], deadline: Instant) -> (Round, ExpansionStatus) {
        let mut round = Round::default();
        let schedule = self.schedule;
        let zones = &schedule.zones;
        let status = calendar_occurrence::status(schedule);
        let Some(start) = schedule.start.as_ref() else {
            return (round, status);
        };
        if status == ExpansionStatus::UnknownZone {
            return (round, status);
        }
        let place = |occurrence, start: &WrittenTime, duration: Option<&String>| {
            let instant = zones.instant(start, false)?;
            let end = duration
                .and_then(|duration| zones.end_after(start, duration, false))
                .map_or(instant, |end| end.max(instant));
            Some(Place {
                occurrence,
                start: Some(start.clone()),
                duration: duration.cloned(),
                instant: Some(instant),
                end: Some(end),
                due: None,
            })
        };
        let fixed = |alarm: &Alarm| matches!(alarm.trigger, Trigger::At(_));
        let mut own: Vec<&Alarm> = alarms.iter().filter(|a| a.original.is_none()).collect();

        let mut changed = HashSet::new();
        let mut copied_fixed = HashSet::new();
        for change in &schedule.changes {
            let Some(original) = zones.original_key(&change.original, start) else {
                continue;
            };
            if !changed.insert(original.clone())
                || change.cancelled
                || change.participation.declined
            {
                continue;
            }
            let its: Vec<_> = alarms
                .iter()
                .filter(|alarm| alarm.original.as_ref() == Some(&original))
                // A copy of the series' alarm at a fixed moment.
                .filter(|alarm| {
                    schedule.participation.declined
                        || !(fixed(alarm) && own.iter().any(|a| a.trigger == alarm.trigger))
                })
                .collect();
            let start = change.start.as_ref().unwrap_or(&change.original);
            let duration = change.duration.as_ref().or(schedule.duration.as_ref());
            if !its.is_empty()
                && let Some(place) = place(Some(original), start, duration)
            {
                for alarm in its {
                    let count = round.ringing.len();
                    self.at(alarm, &place, false, &mut round);
                    if round.ringing.len() > count
                        && fixed(alarm)
                        && let Some((_, identity)) = alarm.key.split_once('/')
                        && own.iter().any(|master| {
                            master.trigger == alarm.trigger
                                && master.key.strip_prefix('/') == Some(identity)
                        })
                        && !copied_fixed.insert((round.ringing[count].due, identity))
                    {
                        round.ringing.pop();
                    }
                }
            }
        }

        if schedule.detached || schedule.participation.declined {
            return (round, status);
        }
        let repeated = repeated(schedule);
        if repeated {
            if let Some(place) = place(None, start, schedule.duration.as_ref()) {
                for alarm in own.iter().filter(|alarm| fixed(alarm)) {
                    self.at(alarm, &place, true, &mut round);
                }
            }
            own.retain(|alarm| !fixed(alarm));
        }
        if own.is_empty() {
            return (round, status);
        }
        let leads = || {
            own.iter().map(|alarm| match alarm.trigger {
                Trigger::Start { days, seconds } | Trigger::End { days, seconds } => {
                    days * DAY + seconds
                }
                Trigger::At(_) => 0,
            })
        };
        let first = leads().min().unwrap_or(0);
        let last = leads().max().unwrap_or(0);
        // Dates whose alarms are over are left out. A day of room for changes of the clock.
        let (after, mut before) = if schedule.rule.is_some() {
            (
                self.now - AFTERWARDS - last.max(0) - DAY,
                self.now - first + 8 * DAY,
            )
        } else {
            (i64::MIN, i64::MAX)
        };
        loop {
            let expanded = expand_until(schedule, after, before, MAX_OCCURRENCES, deadline);
            let mut dates = Round::default();
            for date in expanded.occurrences {
                if changed.contains(&date.original_local_start) {
                    continue;
                }
                let place = Place {
                    occurrence: repeated.then_some(date.original_local_start),
                    start: Some(date.start),
                    duration: date.duration,
                    instant: Some(date.instant),
                    end: Some(date.end),
                    due: None,
                };
                for alarm in &own {
                    self.at(alarm, &place, false, &mut dates);
                }
            }
            // No date from `before` on has an alarm due earlier than this.
            let settled = before.saturating_add(first).saturating_sub(DAY);
            let done = expanded.status != ExpansionStatus::Complete
                || before.saturating_sub(after) > HORIZON
                || dates.next.is_some_and(|next| next <= settled);
            if done {
                round.ringing.append(&mut dates.ringing);
                round.next = round.next.into_iter().chain(dates.next).min();
                round.until = round.until.max(dates.until);
                return (round, expanded.status);
            }
            before = match dates.next {
                Some(next) => next - first + DAY,
                None => after + (before - after) * 4,
            };
        }
    }

    fn todo(&self, alarms: &[Alarm], deadline: Instant) -> (Round, ExpansionStatus) {
        let mut round = Round::default();
        let schedule = self.schedule;
        let zones = &schedule.zones;
        let expanded = first_open(schedule, deadline);
        let status = expanded.status;
        let open = expanded.occurrences.into_iter().next();
        if open.is_none()
            && status == ExpansionStatus::Complete
            && schedule.changes.iter().any(|change| change.finished)
        {
            // Every date of the series is done.
            return (round, status);
        }
        let repeated = repeated(schedule);
        let mut changed = None;
        let place = if let Some(open) = open {
            let change = schedule.start.as_ref().and_then(|start| {
                schedule.changes.iter().find(|change| {
                    zones.original_key(&change.original, start).as_ref()
                        == Some(&open.original_local_start)
                })
            });
            changed = change.map(|_| open.original_local_start.clone());
            let due = written_due(schedule, change, &open.start, open.duration.as_deref());
            Place {
                end: due.as_ref().and_then(|due| zones.instant(due, false)),
                due,
                occurrence: repeated.then_some(open.original_local_start),
                instant: Some(open.instant),
                duration: open.duration,
                start: Some(open.start),
            }
        } else if let Some(start) = &schedule.start {
            // Its own written date, as the list shows it.
            let due = written_due(schedule, None, start, schedule.duration.as_deref());
            let known = |time: &WrittenTime| {
                if zones.instant(time, false).is_some() {
                    time.clone()
                } else {
                    WrittenTime::Utc(time.local())
                }
            };
            let start = known(start);
            let due = due.as_ref().map(known);
            Place {
                occurrence: None,
                instant: zones.instant(&start, false),
                end: due.as_ref().and_then(|due| zones.instant(due, false)),
                due,
                duration: schedule.duration.clone(),
                start: Some(start),
            }
        } else {
            Place::default()
        };
        for alarm in alarms {
            let fixed =
                repeated && alarm.original.is_none() && matches!(alarm.trigger, Trigger::At(_));
            let copied = alarm.original.is_some()
                && matches!(alarm.trigger, Trigger::At(_))
                && alarms
                    .iter()
                    .any(|a| a.original.is_none() && a.trigger == alarm.trigger);
            if fixed || alarm.original == changed && !copied {
                self.at(alarm, &place, fixed, &mut round);
            }
        }
        (round, status)
    }
}

fn repeated(schedule: &Schedule) -> bool {
    schedule.rule.is_some() || !schedule.added.is_empty() || !schedule.changes.is_empty()
}

/// What rings at `now`, and when to look again. `zone` is the account's.
#[cfg(test)]
pub(crate) fn alarms(raw: &str, zone: Option<&str>, now: i64, deadline: Instant) -> Result<Alarms> {
    alarms_for(raw, zone, &ParticipationByItem::default(), now, deadline)
}

pub(crate) fn alarms_for(
    raw: &str,
    zone: Option<&str>,
    participation: &ParticipationByItem,
    now: i64,
    deadline: Instant,
) -> Result<Alarms> {
    let written = davproto::ical::alarms(raw, zone)?;
    if written.is_empty() {
        return Ok(Alarms::default());
    }
    let schedule = Schedule::read_for(raw, zone, participation)?;
    if schedule.cancelled || schedule.finished {
        return Ok(Alarms::default());
    }
    let look = Look {
        schedule: &schedule,
        now: now.div_euclid(1000),
    };
    let (mut round, status) = if schedule.event {
        look.event(&written, deadline)
    } else {
        look.todo(&written, deadline)
    };
    round
        .ringing
        .sort_by(|a, b| (b.due, b.instant, &b.alarm).cmp(&(a.due, a.instant, &a.alarm)));
    // The same alarm written twice.
    round
        .ringing
        .dedup_by(|a, b| (a.due, &a.occurrence, &a.alarm) == (b.due, &b.occurrence, &b.alarm));
    Ok(Alarms {
        ringing: round.ringing,
        next: round.next.map(|at| at * 1000),
        until: round.until.map(|at| at * 1000),
        limited: status != ExpansionStatus::Complete,
        timed_out: status == ExpansionStatus::TimedOut,
    })
}

/// The document with "seen" written on one alarm, or nothing if it has no such alarm.
pub(crate) fn acknowledge(
    raw: &str,
    zone: Option<&str>,
    alarm: &str,
    due: i64,
    now: i64,
) -> Result<Option<String>> {
    // Alarms are due on whole seconds: what comes after `now` still rings.
    acknowledge_alarm(raw, zone, alarm, due.max(now).div_euclid(1000))
}

#[cfg(test)]
#[path = "calendar_alarm/tests.rs"]
mod tests;
