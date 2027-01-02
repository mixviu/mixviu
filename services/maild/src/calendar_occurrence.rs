// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Query-time identity and bounded expansion of an iCalendar item's schedule.

use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

use davproto::ical::invitation::Answer;
use davproto::ical::{Change, Participation, Rule, Schedule, WrittenTime};
use serde::Serialize;

pub const MAX_OCCURRENCES: usize = 1024;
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
    #[serde(skip)]
    pub answer: Option<Answer>,
    #[serde(skip)]
    pub open_invitation: bool,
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
                .is_none_or(|start| Rule::parse(raw, start).is_none())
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
                   exclude: bool,
                   participation: Participation| {
        if !seen.insert(original.clone())
            || exclude && excluded.contains(&original)
            || participation.declined
        {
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
                    answer: participation.answer,
                    open_invitation: participation.open_invitation,
                },
            );
            if occurrences.len() > MAX_OCCURRENCES + 1 {
                occurrences.pop_last();
            }
            return true;
        }
        false
    };
    if result.status == ExpansionStatus::UnsupportedRule
        && !first_only
        && !schedule.detached
        && !schedule.participation.declined
    {
        let original = start.key();
        if !schedule.changes.iter().any(|change| {
            change.participation.declined
                && key(&change.original).as_deref() == Some(original.as_str())
        }) {
            add(
                original,
                Some(start),
                schedule.duration.as_deref(),
                false,
                true,
                schedule.participation,
            );
        }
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
                change.participation,
            );
        }
        if schedule.detached || schedule.participation.declined {
            return finish(result, occurrences, limit, first_only);
        }
        let anchored = add(
            start.key(),
            Some(start),
            schedule.duration.as_deref(),
            false,
            true,
            schedule.participation,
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
                    schedule.participation,
                );
            }
        }
        if (!first_only || !anchored)
            && let Some(rule) = schedule
                .rule
                .as_deref()
                .and_then(|raw| Rule::parse(raw, start))
        {
            let lookback = schedule
                .duration
                .as_deref()
                .and_then(|d| zones.end_after(start, d, false))
                .map_or(0, |end| end.saturating_sub(first).max(0));
            let earliest = after.saturating_sub(lookback).saturating_sub(172_800);
            let complete = rule.visit(start, zones, earliest, before, deadline, |candidate| {
                add(
                    candidate.key(),
                    Some(candidate),
                    schedule.duration.as_deref(),
                    true,
                    true,
                    schedule.participation,
                ) && first_only
            });
            if !complete {
                result.status = if Instant::now() >= deadline {
                    ExpansionStatus::TimedOut
                } else {
                    ExpansionStatus::Limit
                };
            }
        }
    }
    finish(result, occurrences, limit, first_only)
}

fn finish(
    mut result: Expanded,
    occurrences: BTreeMap<(i64, String), Occurrence>,
    limit: usize,
    first_only: bool,
) -> Expanded {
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
