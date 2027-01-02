// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{Calendar, End, HashSet, Schedule, WrittenTime, Zones, duration, time_property};

fn finish(zones: &Zones, time: &WrittenTime, length: Option<&str>) -> Option<i64> {
    let default = if matches!(time, WrittenTime::Date(_)) {
        "P1D"
    } else {
        "PT0S"
    };
    zones.end_after(time, length.unwrap_or(default), false)
}

pub(super) fn last(cal: Calendar<'_>) -> End {
    let main = &cal.doc.components[cal.primary];
    if main.property("RECURRENCE-ID").is_some() {
        return detached(&cal).map_or(End::Unknown, End::At);
    }
    let schedule = Schedule::from_document(&cal.doc, main, cal.zones);
    let Some(start) = schedule.start.as_ref() else {
        return End::Unknown;
    };
    if schedule.unknown_zone {
        End::Unknown
    } else if schedule.rule.is_some() {
        End::Repeats
    } else if schedule.unsupported {
        End::Unknown
    } else {
        explicit(&schedule, start).map_or(End::Unknown, End::At)
    }
}

fn detached(cal: &Calendar<'_>) -> Option<i64> {
    let mut end = None;
    for event in cal.doc.items() {
        let start = time_property(event, "DTSTART")?;
        let length = duration(event, &cal.zones);
        if length.is_none() && event.property("DTEND").is_some() {
            return None;
        }
        end = end.max(Some(finish(&cal.zones, &start, length.as_deref())?));
    }
    end
}

fn explicit(schedule: &Schedule, start: &WrittenTime) -> Option<i64> {
    let zones = &schedule.zones;
    let length = schedule.duration.as_deref();
    let key = |t: &WrittenTime| zones.original_key(t, start);
    let mut skip = HashSet::new();
    for date in &schedule.excluded {
        skip.insert(key(date)?);
    }
    let mut end = None;
    for change in &schedule.changes {
        skip.insert(key(&change.original)?);
        if !change.cancelled {
            let at = change.start.as_ref().unwrap_or(&change.original);
            let duration = change.duration.as_deref().or(length);
            end = end.max(Some(finish(zones, at, duration)?));
        }
    }
    for date in std::iter::once(start).chain(&schedule.added) {
        if !skip.contains(&key(date)?) {
            end = end.max(Some(finish(zones, date, length)?));
        }
    }
    end
}
