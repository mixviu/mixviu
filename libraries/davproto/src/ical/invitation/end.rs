// SPDX-License-Identifier: MIT OR Apache-2.0

use super::rule::{PeriodSelection, Rule};
use super::{Calendar, HashSet, Schedule, WrittenTime, Zones, duration, time_property};
use anyhow::{Context, Result, ensure};

fn finish(zones: &Zones, time: &WrittenTime, length: Option<&str>) -> Option<i64> {
    let default = if matches!(time, WrittenTime::Date(_)) {
        "P1D"
    } else {
        "PT0S"
    };
    zones.end_after(time, length.unwrap_or(default), false)
}

pub(super) fn last(cal: Calendar<'_>) -> Result<Option<i64>> {
    let main = &cal.doc.components[cal.primary];
    if main.property("RECURRENCE-ID").is_some() {
        let mut end = None;
        for event in cal.doc.items() {
            let Some(start) = time_property(event, "DTSTART") else {
                return Ok(None);
            };
            let length = duration(event, &cal.zones);
            let Some(at) = finish(&cal.zones, &start, length.as_deref()) else {
                return Ok(None);
            };
            end = end.max(Some(at));
        }
        return Ok(end);
    }
    let schedule = Schedule::from_document(&cal.doc, main, cal.zones);
    let Some(start) = schedule.start.as_ref() else {
        return Ok(None);
    };
    if schedule.unsupported || schedule.unknown_zone {
        return Ok(None);
    }
    let zones = &schedule.zones;
    let length = schedule.duration.as_deref();
    let key = |t: &WrittenTime| zones.original_key(t, start);
    let mut skip: HashSet<_> = schedule.excluded.iter().filter_map(key).collect();
    let mut end = None;
    for change in &schedule.changes {
        skip.extend(key(&change.original));
        if !change.cancelled {
            let at = change.start.as_ref().unwrap_or(&change.original);
            let duration = change.duration.as_deref().or(length);
            end = end.max(finish(zones, at, duration));
        }
    }
    for date in std::iter::once(start).chain(&schedule.added) {
        if key(date).is_some_and(|k| !skip.contains(&k)) {
            end = end.max(finish(zones, date, length));
        }
    }
    let Some(raw) = schedule.rule.as_deref() else {
        return Ok(end);
    };
    let Some(rule) = Rule::parse(raw, start) else {
        return Ok(None);
    };
    if rule.count.is_none() && rule.until.is_none() {
        return Ok(None);
    }

    // Bound work even for impossible rules and expensive custom zone tables.
    let cost = cal.doc.components.len()
        + cal
            .doc
            .components
            .iter()
            .flat_map(|c| &c.properties)
            .filter(|p| p.name == "RDATE")
            .map(|p| p.value.split(',').count())
            .sum::<usize>();
    let limit = 100_000.min(2_000_000 / cost);
    let mut day = start.local().date();
    let mut counted = 1;
    let mut selection = PeriodSelection::default();
    let mut last = None;
    for n in 0..=limit {
        if rule.count == Some(counted) {
            break;
        }
        ensure!(n < limit, "invitation recurrence expansion limit");
        day = day
            .tomorrow()
            .context("recurrence outside calendar range")?;
        let next = start.at(day.to_datetime(start.local().time()));
        if rule.past_until(&next, zones) {
            break;
        }
        if rule
            .selected(day, start, zones, &mut selection)
            .context("invalid recurrence selection")?
            && zones.instant(&next, true).is_some()
        {
            counted += 1;
            if !skip.contains(&next.key()) {
                last = Some(next);
            }
        }
    }
    Ok(end.max(last.and_then(|t| finish(zones, &t, length))))
}
