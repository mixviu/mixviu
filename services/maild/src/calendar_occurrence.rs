// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Query-time identity and bounded expansion of an iCalendar item's schedule.

use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

use davproto::ical::{Change, Schedule, WrittenTime};
use serde::Serialize;

mod rule;

pub const MAX_OCCURRENCES: usize = 1024;
const MAX_DAYS: usize = 100_000;
const EXPANSION_TIME: Duration = if cfg!(test) {
    Duration::from_secs(60)
} else {
    Duration::from_millis(20)
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Occurrence {
    pub original_local_start: String,
    pub instant: i64,
    pub end: i64,
    #[serde(skip)]
    pub start: WrittenTime,
    #[serde(skip)]
    pub duration: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ExpansionStatus {
    Complete,
    UnsupportedRule,
    UnknownZone,
    Limit,
    TimedOut,
}

#[derive(Debug)]
pub struct Expanded {
    pub occurrences: Vec<Occurrence>,
    pub status: ExpansionStatus,
}

pub fn status(schedule: &Schedule) -> ExpansionStatus {
    if schedule.unknown_zone {
        return ExpansionStatus::UnknownZone;
    }
    if schedule.unsupported
        || schedule.rule.as_deref().is_some_and(|raw| {
            schedule
                .start
                .as_ref()
                .is_none_or(|start| rule::Rule::parse(raw, start).is_none())
        })
    {
        return ExpansionStatus::UnsupportedRule;
    }
    ExpansionStatus::Complete
}

pub fn expand(schedule: &Schedule, after: i64, before: i64, limit: usize) -> Expanded {
    expand_until(
        schedule,
        after,
        before,
        limit,
        Instant::now() + EXPANSION_TIME,
    )
}

pub fn expand_until(
    schedule: &Schedule,
    after: i64,
    before: i64,
    limit: usize,
    deadline: Instant,
) -> Expanded {
    expand_schedule(schedule, after, before, limit, deadline, false)
}

pub(crate) fn first_open(schedule: &Schedule, deadline: Instant) -> Expanded {
    expand_schedule(schedule, i64::MIN, i64::MAX, 1, deadline, true)
}

/// When one date of a to-do is due, as written.
pub(crate) fn written_due(
    schedule: &Schedule,
    change: Option<&Change>,
    start: &WrittenTime,
    duration: Option<&str>,
) -> Option<WrittenTime> {
    let zones = &schedule.zones;
    if let Some(due) = change.and_then(|change| change.due.clone()) {
        return Some(due);
    }
    if let Some((due, anchor)) = schedule.due.as_ref().zip(schedule.start.as_ref()) {
        // Carry the written offset so DATE and local DUE keep their wall time across DST.
        let offset = due.local().duration_since(anchor.local());
        return start
            .local()
            .checked_add(offset)
            .ok()
            .map(|local| due.at(local));
    }
    zones.local_at(zones.end_after(start, duration?, false)?, start)
}

fn expand_schedule(
    schedule: &Schedule,
    after: i64,
    before: i64,
    limit: usize,
    deadline: Instant,
    first_only: bool,
) -> Expanded {
    let mut result = Expanded {
        occurrences: Vec::new(),
        status: status(schedule),
    };
    let Some(start) = schedule.start.as_ref() else {
        return result;
    };
    if after >= before || schedule.cancelled || result.status == ExpansionStatus::UnknownZone {
        return result;
    }
    if Instant::now() >= deadline {
        result.status = ExpansionStatus::TimedOut;
        return result;
    }
    let zones = &schedule.zones;
    let Some(first) = zones.instant(start, false) else {
        return result;
    };
    let key = |time: &WrittenTime| zones.original_key(time, start);
    let mut excluded = HashSet::new();
    for time in &schedule.excluded {
        if Instant::now() >= deadline {
            result.status = ExpansionStatus::TimedOut;
            return result;
        }
        excluded.extend(key(time));
    }
    let mut seen = HashSet::new();
    let mut occurrences = BTreeMap::new();
    let mut add = |original: String,
                   time: Option<&WrittenTime>,
                   duration: Option<&str>,
                   generated: bool,
                   exclude: bool| {
        if !seen.insert(original.clone()) || exclude && excluded.contains(&original) {
            return false;
        }
        let Some(time) = time else { return false };
        let Some(instant) = zones.instant(time, generated) else {
            return false;
        };
        let end = duration
            .and_then(|duration| zones.end_after(time, duration, generated))
            .unwrap_or(instant)
            .max(instant);
        if instant < before && (end > after || instant == end && instant >= after) {
            occurrences.insert(
                (instant, original.clone()),
                Occurrence {
                    original_local_start: original,
                    instant,
                    end,
                    start: time.clone(),
                    duration: duration.map(str::to_owned),
                },
            );
            if occurrences.len() > MAX_OCCURRENCES + 1 {
                occurrences.pop_last();
            }
            return true;
        }
        false
    };
    if result.status == ExpansionStatus::UnsupportedRule && !first_only {
        add(
            start.key(),
            Some(start),
            schedule.duration.as_deref(),
            false,
            true,
        );
    } else {
        for change in &schedule.changes {
            if Instant::now() >= deadline {
                result.status = ExpansionStatus::TimedOut;
                break;
            }
            let Some(original) = key(&change.original) else {
                continue;
            };
            let time = change.start.as_ref().unwrap_or(&change.original);
            // Terminal overrides reserve their identity so the rule and any
            // RDATE cannot offer them again as open occurrences.
            add(
                original,
                (!(change.cancelled || first_only && change.finished)).then_some(time),
                change.duration.as_deref().or(schedule.duration.as_deref()),
                false,
                false,
            );
        }
        let anchored = add(
            start.key(),
            Some(start),
            schedule.duration.as_deref(),
            false,
            true,
        );
        for time in &schedule.added {
            if Instant::now() >= deadline {
                result.status = ExpansionStatus::TimedOut;
                break;
            }
            if let Some(original) = key(time) {
                add(
                    original,
                    Some(time),
                    schedule.duration.as_deref(),
                    false,
                    true,
                );
            }
        }
        if (!first_only || !anchored)
            && let Some(rule) = schedule
                .rule
                .as_deref()
                .and_then(|raw| rule::Rule::parse(raw, start))
        {
            let first_day = start.local().date();
            let lookback = schedule
                .duration
                .as_deref()
                .and_then(|d| zones.end_after(start, d, false))
                .map_or(0, |end| end.saturating_sub(first).max(0));
            let earliest = after.saturating_sub(lookback).saturating_sub(172_800);
            let mut day = if rule.count.is_none() {
                zones
                    .local_at(earliest, start)
                    .map_or(first_day, |time| time.local().date().max(first_day))
            } else {
                first_day
            };
            let mut counted = 1;
            let mut completed = false;
            let mut selection = rule::PeriodSelection::default();
            for _ in 0..MAX_DAYS {
                if Instant::now() >= deadline {
                    result.status = ExpansionStatus::TimedOut;
                    break;
                }
                if rule.count.is_some_and(|count| counted >= count) {
                    completed = true;
                    break;
                }
                let local = day.to_datetime(start.local().time());
                let candidate = start.at(local);
                if rule.past_until(&candidate, zones)
                    || zones
                        .instant(&candidate, false)
                        .is_some_and(|instant| instant >= before)
                {
                    completed = true;
                    break;
                }
                if day > first_day {
                    let Some(selected) = rule.selected(day, start, zones, &mut selection, deadline)
                    else {
                        if Instant::now() >= deadline {
                            result.status = ExpansionStatus::TimedOut;
                        }
                        break;
                    };
                    if selected && zones.instant(&candidate, true).is_some() {
                        counted += 1;
                        let added = add(
                            candidate.key(),
                            Some(&candidate),
                            schedule.duration.as_deref(),
                            true,
                            true,
                        );
                        if first_only && added {
                            completed = true;
                            break;
                        }
                    }
                }
                let Ok(next) = day.tomorrow() else {
                    completed = true;
                    break;
                };
                day = next;
            }
            if !completed && result.status != ExpansionStatus::TimedOut {
                result.status = ExpansionStatus::Limit;
            }
        }
    }
    let limit = limit.min(MAX_OCCURRENCES);
    if !first_only && occurrences.len() > limit && result.status != ExpansionStatus::TimedOut {
        result.status = ExpansionStatus::Limit;
    }
    result.occurrences = occurrences.into_values().take(limit).collect();
    result
}

#[cfg(test)]
#[path = "calendar_occurrence/tests.rs"]
mod tests;
