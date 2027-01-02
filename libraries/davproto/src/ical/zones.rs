// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
// Adapted from MailCraft crates/ical/src/zones.rs at
// 93d33b410953a9b64277beb4c0181b31cc4b64a7, copyright 2026 the MailCraft contributors.

use std::collections::HashMap;
use std::sync::LazyLock;

use anyhow::{Context, Result};
use jiff::tz::{Offset, TimeZone, TimeZoneDatabase};
use jiff::{SignedDuration, Timestamp};

use super::document::{Component, Document};
use super::{CivilDate, CivilDateTime, Weekday, WrittenTime};

static ZONES: LazyLock<TimeZoneDatabase> = LazyLock::new(TimeZoneDatabase::bundled);
static SYSTEM: LazyLock<TimeZone> =
    LazyLock::new(|| TimeZone::try_system().unwrap_or(TimeZone::UTC));

/// Data version for the bundled zone catalogue. Custom definitions are part
/// of the item itself and are reindexed with every item write.
pub fn zone_data_version() -> &'static str {
    const LOCK: &str = include_str!("../../../../Cargo.lock");
    LOCK.split_once("name = \"jiff-tzdb\"\nversion = \"")
        .and_then(|(_, rest)| rest.split_once('"'))
        .map_or("unknown", |(version, _)| version)
}

pub fn known_zone(name: &str) -> bool {
    ZONES.get(name).is_ok()
}

pub fn system_zone_name() -> Option<&'static str> {
    SYSTEM.iana_name()
}

pub struct Zones {
    calendar: Option<String>,
    file: HashMap<String, Vec<Part>>,
}

impl Zones {
    pub fn from_ics(raw: &str, calendar: Option<&str>) -> Result<Self> {
        Ok(Self::from_document(&Document::parse(raw)?, calendar))
    }

    pub(super) fn from_document(doc: &Document<'_>, calendar: Option<&str>) -> Self {
        let mut file = HashMap::new();
        for (index, component) in doc.components.iter().enumerate() {
            if component.kind != "VTIMEZONE" || component.parent != Some(0) {
                continue;
            }
            if let Some(name) = component.value("TZID") {
                let parts: Option<Vec<_>> = doc
                    .components
                    .iter()
                    .filter(|c| c.parent == Some(index))
                    .map(Part::parse)
                    .collect();
                if let Some(parts) = parts.filter(|parts| !parts.is_empty()) {
                    file.insert(name.to_ascii_lowercase(), parts);
                }
            }
        }
        Self {
            calendar: calendar.map(str::to_owned),
            file,
        }
    }

    fn name<'a>(&'a self, time: &'a WrittenTime) -> Option<&'a str> {
        match time {
            WrittenTime::Utc(_) => Some("UTC"),
            WrittenTime::Local(_, name) => Some(name),
            _ => self.calendar.as_deref(),
        }
    }

    fn parts(&self, name: Option<&str>) -> Option<&[Part]> {
        self.file
            .get(&name?.to_ascii_lowercase())
            .map(Vec::as_slice)
    }

    fn zone(name: Option<&str>) -> Option<TimeZone> {
        match name {
            Some(name) => ZONES.get(name).ok(),
            None => Some(SYSTEM.clone()),
        }
    }

    /// RFC 5545 chooses the first instant in a fold and the pre-transition
    /// offset in a gap. Generated recurrence candidates in gaps are skipped.
    pub fn instant(&self, time: &WrittenTime, generated: bool) -> Option<i64> {
        let generated = generated && !matches!(time, WrittenTime::Date(_));
        let wall = time.local();
        let name = self.name(time);
        if matches!(time, WrittenTime::Utc(_)) {
            return epoch(wall);
        }
        if let Some(parts) = self.parts(name) {
            let civil = epoch(wall)?;
            let offset = part_offset(parts, civil, wall.year(), true)?;
            let instant = civil.checked_sub(i64::from(offset))?;
            if generated && part_offset(parts, instant, wall.year(), false)? != offset {
                return None;
            }
            return Some(instant);
        }
        let zone = Self::zone(name)?;
        let ambiguous = zone.to_ambiguous_timestamp(wall);
        let instant = ambiguous.compatible().ok()?;
        if generated && zone.to_datetime(instant) != wall {
            return None;
        }
        Some(instant.as_second())
    }

    pub fn local_at(&self, instant: i64, template: &WrittenTime) -> Option<WrittenTime> {
        let stamp = Timestamp::from_second(instant).ok()?;
        let name = self.name(template);
        let local = if matches!(template, WrittenTime::Utc(_)) {
            Offset::UTC.to_datetime(stamp)
        } else if let Some(parts) = self.parts(name) {
            let year = Offset::UTC.to_datetime(stamp).year();
            let offset = part_offset(parts, instant, year, false)?;
            Offset::from_seconds(offset).ok()?.to_datetime(stamp)
        } else {
            Self::zone(name)?.to_datetime(stamp)
        };
        Some(template.at(local))
    }

    pub fn zone_known(&self, time: &WrittenTime) -> bool {
        let name = self.name(time);
        self.parts(name).is_some() || name.is_none_or(known_zone)
    }

    pub fn original_key(&self, time: &WrittenTime, series_start: &WrittenTime) -> Option<String> {
        let in_series = series_start.at(time.local());
        if in_series == *time || matches!(time, WrittenTime::Date(_) | WrittenTime::Floating(_)) {
            return Some(in_series.key());
        }
        let instant = self.instant(time, false)?;
        let local = self.local_at(instant, series_start)?;
        if !matches!(series_start, WrittenTime::Date(_))
            && self.instant(&local, false) != Some(instant)
        {
            return Some(format!("{}Z", utc_time(instant).ok()?.key()));
        }
        Some(local.key())
    }

    pub fn end_after(&self, time: &WrittenTime, duration: &str, generated: bool) -> Option<i64> {
        let span = super::model::duration_span(duration).ok()?;
        let days = i64::from(span.get_weeks()) * 7 + i64::from(span.get_days());
        let local = time
            .local()
            .checked_add(SignedDuration::from_secs(days * 86_400))
            .ok()?;
        let start = self.instant(&time.at(local), generated && days == 0)?;
        start.checked_add(super::model::span_seconds(span)?.checked_sub(days * 86_400)?)
    }

    /// Days on the clock on the wall, then exact seconds, from a moment; both may be negative.
    pub fn moved(
        &self,
        instant: i64,
        template: &WrittenTime,
        days: i64,
        seconds: i64,
    ) -> Option<i64> {
        let from = if days == 0 {
            instant
        } else {
            let local = self.local_at(instant, template)?.local();
            let days = SignedDuration::from_secs(days * 86_400);
            self.instant(&template.at(local.checked_add(days).ok()?), false)?
        };
        from.checked_add(seconds)
    }
}

pub(super) fn utc_seconds(time: &WrittenTime) -> Option<i64> {
    epoch(time.local())
}

fn epoch(wall: CivilDateTime) -> Option<i64> {
    Some(Offset::UTC.to_timestamp(wall).ok()?.as_second())
}

struct Part {
    start: CivilDateTime,
    from: i32,
    to: i32,
    dates: Vec<CivilDateTime>,
    yearly: Option<Yearly>,
}

impl Part {
    fn parse(component: &Component) -> Option<Self> {
        if !matches!(component.kind.as_str(), "STANDARD" | "DAYLIGHT") {
            return None;
        }
        let start = WrittenTime::property(component.property("DTSTART")?)?.local();
        let from = offset(component.value("TZOFFSETFROM")?)?;
        let to = offset(component.value("TZOFFSETTO")?)?;
        let mut dates = Vec::new();
        for property in component.properties.iter().filter(|p| p.name == "RDATE") {
            for date in property.value.split(',') {
                if dates.len() == 64 {
                    return None;
                }
                dates.push(WrittenTime::from_ical(date, None)?.local());
            }
        }
        let yearly = match component.value("RRULE") {
            Some(rule) => Some(Yearly::parse(rule, start)?),
            None => None,
        };
        Some(Self {
            start,
            from,
            to,
            dates,
            yearly,
        })
    }
}

struct Yearly {
    month: i8,
    day: i8,
    weekday: Option<(i8, Weekday)>,
    until: Option<i64>,
    count: Option<u32>,
}

impl Yearly {
    fn parse(rule: &str, start: CivilDateTime) -> Option<Self> {
        if rule.len() > 512 {
            return None;
        }
        let mut yearly = false;
        let mut result = Self {
            month: start.month(),
            day: start.day(),
            weekday: None,
            until: None,
            count: None,
        };
        for part in rule.split(';') {
            let (key, value) = part.split_once('=')?;
            match key.to_ascii_uppercase().as_str() {
                "FREQ" => yearly = value.eq_ignore_ascii_case("YEARLY"),
                "INTERVAL" if value == "1" => {}
                "BYMONTH" => result.month = value.parse().ok()?,
                "BYMONTHDAY" => result.day = value.parse().ok()?,
                "BYDAY" => {
                    let split = value.len().checked_sub(2)?;
                    result.weekday = Some((
                        value.get(..split)?.parse().ok()?,
                        weekday(value.get(split..)?)?,
                    ));
                }
                "UNTIL" => result.until = epoch(WrittenTime::from_ical(value, None)?.local()),
                "COUNT" => result.count = Some(value.parse().ok()?),
                "WKST" if weekday(value).is_some() => {}
                _ => return None,
            }
        }
        (yearly
            && (1..=12).contains(&result.month)
            && (1..=31).contains(&result.day)
            && result
                .weekday
                .is_none_or(|(n, _)| n != 0 && (-5..=5).contains(&n)))
        .then_some(result)
    }

    fn at(&self, part: &Part, year: i16) -> Option<CivilDateTime> {
        let elapsed = i32::from(year) - i32::from(part.start.year());
        if elapsed < 0 || self.count.is_some_and(|count| elapsed as u32 >= count) {
            return None;
        }
        let date = match self.weekday {
            Some((n, weekday)) => CivilDate::new(year, self.month, 1)
                .ok()?
                .nth_weekday_of_month(n, weekday)
                .ok()?,
            None => CivilDate::new(year, self.month, self.day).ok()?,
        };
        let at = date.to_datetime(part.start.time());
        (at >= part.start
            && self.until.is_none_or(|end| {
                epoch(at).is_some_and(|instant| instant - i64::from(part.from) <= end)
            }))
        .then_some(at)
    }
}

fn part_offset(parts: &[Part], limit: i64, year: i16, wall: bool) -> Option<i32> {
    let mut best = None;
    let mut first = None;
    for part in parts {
        let key = |at| {
            let base = epoch(at)?;
            Some(
                base + if wall {
                    i64::from((part.to - part.from).max(0))
                } else {
                    -i64::from(part.from)
                },
            )
        };
        let mut take = |at| {
            if let Some(at) = key(at) {
                if first.is_none_or(|(have, _)| at < have) {
                    first = Some((at, part.from));
                }
                if at <= limit && best.is_none_or(|(have, _)| at >= have) {
                    best = Some((at, part.to));
                }
            }
        };
        take(part.start);
        part.dates.iter().copied().for_each(&mut take);
        if let Some(rule) = &part.yearly {
            let last = rule
                .until
                .and_then(|end| Timestamp::from_second(end).ok())
                .map(|end| Offset::UTC.to_datetime(end).year());
            let counted = rule
                .count
                .and_then(|n| i16::try_from(n).ok())
                .map(|n| part.start.year().saturating_add(n.saturating_sub(1)));
            for year in [
                Some(year),
                Some(year.saturating_sub(1)),
                Some(year.saturating_add(1)),
                last,
                last.map(|y| y.saturating_sub(1)),
                counted,
                counted.map(|y| y.saturating_sub(1)),
            ]
            .into_iter()
            .flatten()
            {
                if let Some(at) = rule.at(part, year) {
                    take(at);
                }
            }
        }
    }
    best.or(first).map(|(_, offset)| offset)
}

fn offset(text: &str) -> Option<i32> {
    let sign = match text.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let digits = text.get(1..)?;
    if !matches!(digits.len(), 4 | 6) || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let part = |at| digits.get(at..at + 2)?.parse::<i32>().ok();
    let (hour, minute, second) = (
        part(0)?,
        part(2)?,
        if digits.len() == 6 { part(4)? } else { 0 },
    );
    let total = hour * 3600 + minute * 60 + second;
    (minute < 60 && second < 60 && total <= 18 * 3600).then_some(sign * total)
}

pub fn weekday(value: &str) -> Option<Weekday> {
    Some(match value.to_ascii_uppercase().as_str() {
        "MO" => Weekday::Monday,
        "TU" => Weekday::Tuesday,
        "WE" => Weekday::Wednesday,
        "TH" => Weekday::Thursday,
        "FR" => Weekday::Friday,
        "SA" => Weekday::Saturday,
        "SU" => Weekday::Sunday,
        _ => return None,
    })
}

pub fn utc_time(seconds: i64) -> Result<WrittenTime> {
    let stamp = Timestamp::from_second(seconds).context("instant outside calendar range")?;
    Ok(WrittenTime::Utc(Offset::UTC.to_datetime(stamp)))
}

#[cfg(test)]
#[path = "zone_tests.rs"]
mod tests;
