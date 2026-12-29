// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
// Adapted from MailCraft crates/ical/src/rrule.rs at
// 93d33b410953a9b64277beb4c0181b31cc4b64a7, copyright 2026 the MailCraft contributors.

use std::collections::HashSet;

use davproto::ical::{CivilDate, Weekday, WrittenTime, Zones, weekday};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Frequency { Daily, Weekly, Monthly, Yearly }

pub(super) struct Rule {
    frequency: Frequency,
    interval: i64,
    pub count: Option<u32>,
    until: Option<WrittenTime>,
    week_start: Weekday,
    months: Vec<i8>,
    monthdays: Vec<i8>,
    weekdays: Vec<(Option<i8>, Weekday)>,
}

impl Rule {
    pub(super) fn parse(raw: &str, start: &WrittenTime) -> Option<Self> {
        if raw.len() > 2048 {
            return None;
        }
        let mut rule = Self {
            frequency: Frequency::Daily,
            interval: 1,
            count: None,
            until: None,
            week_start: Weekday::Monday,
            months: Vec::new(),
            monthdays: Vec::new(),
            weekdays: Vec::new(),
        };
        let mut seen = HashSet::new();
        for part in raw.split(';') {
            let (field, value) = part.split_once('=')?;
            let field = field.to_ascii_uppercase();
            if !seen.insert(field.clone()) {
                return None;
            }
            match field.as_str() {
                "FREQ" => rule.frequency = match value.to_ascii_uppercase().as_str() {
                    "DAILY" => Frequency::Daily,
                    "WEEKLY" => Frequency::Weekly,
                    "MONTHLY" => Frequency::Monthly,
                    "YEARLY" => Frequency::Yearly,
                    _ => return None,
                },
                "INTERVAL" => rule.interval = positive(value)?.into(),
                "COUNT" => rule.count = Some(positive(value)?),
                "UNTIL" => rule.until = Some(WrittenTime::from_ical(value, None)?),
                "WKST" => rule.week_start = weekday(value)?,
                "BYMONTH" => rule.months = numbers(value, 1, 12)?,
                "BYMONTHDAY" => rule.monthdays = numbers(value, -31, 31)?,
                "BYDAY" => {
                    for value in value.split(',') {
                        let split = value.len().checked_sub(2)?;
                        let day = weekday(value.get(split..)?)?;
                        let prefix = value.get(..split)?;
                        let ordinal = if prefix.is_empty() { None } else {
                            Some(prefix.parse::<i8>().ok().filter(|n| *n != 0 && (-5..=5).contains(n))?)
                        };
                        rule.weekdays.push((ordinal, day));
                    }
                }
                _ => return None,
            }
        }
        let ordinal = rule.weekdays.iter().any(|(n, _)| n.is_some());
        if !seen.contains("FREQ") || rule.count.is_some() && rule.until.is_some()
            || rule.frequency == Frequency::Weekly && !rule.monthdays.is_empty()
            || ordinal && (matches!(rule.frequency, Frequency::Daily | Frequency::Weekly)
                || rule.frequency == Frequency::Yearly && rule.months.is_empty())
            || !rule.matches(start.local().date(), start.local().date())
        {
            return None;
        }
        Some(rule)
    }

    pub(super) fn past_until(&self, time: &WrittenTime, zones: &Zones) -> bool {
        match &self.until {
            Some(WrittenTime::Date(date)) => time.local().date() > *date,
            Some(until @ WrittenTime::Utc(_)) => zones.instant(time, false)
                .zip(zones.instant(until, false)).is_some_and(|(time, until)| time > until),
            Some(until) => time.local() > until.local(),
            None => false,
        }
    }

    pub(super) fn matches(&self, day: CivilDate, start: CivilDate) -> bool {
        let days = start.duration_until(day).as_secs() / 86_400;
        let years = i64::from(day.year()) - i64::from(start.year());
        let months = years * 12 + i64::from(day.month()) - i64::from(start.month());
        let ordinal = |weekday: Weekday| i64::from(weekday.to_monday_zero_offset());
        let step = match self.frequency {
            Frequency::Daily => days,
            Frequency::Weekly => (days + (ordinal(start.weekday()) - ordinal(self.week_start)).rem_euclid(7)) / 7,
            Frequency::Monthly => months,
            Frequency::Yearly => years,
        };
        if step.rem_euclid(self.interval) != 0 || !self.months.is_empty() && !self.months.contains(&day.month()) {
            return false;
        }
        if !self.monthdays.is_empty() && !self.monthdays.contains(&day.day())
            && !self.monthdays.contains(&(day.day() - day.days_in_month() - 1))
        {
            return false;
        }
        if !self.weekdays.is_empty() && !self.weekdays.iter().any(|(ordinal, weekday)| {
            *weekday == day.weekday() && ordinal.is_none_or(|n| {
                day.nth_weekday_of_month(n, *weekday).ok() == Some(day)
            })
        }) {
            return false;
        }
        match self.frequency {
            Frequency::Daily => true,
            Frequency::Weekly => !self.weekdays.is_empty() || day.weekday() == start.weekday(),
            Frequency::Monthly => !self.monthdays.is_empty() || !self.weekdays.is_empty() || day.day() == start.day(),
            Frequency::Yearly => {
                if !self.monthdays.is_empty() || !self.weekdays.is_empty() {
                    true
                } else {
                    day.day() == start.day() && (!self.months.is_empty() || day.month() == start.month())
                }
            }
        }
    }
}

fn positive(value: &str) -> Option<u32> {
    value.parse::<u32>().ok().filter(|n| *n > 0)
}

fn numbers(value: &str, min: i8, max: i8) -> Option<Vec<i8>> {
    value.split(',').map(|value| value.parse::<i8>().ok().filter(|n| *n != 0 && (min..=max).contains(n))).collect()
}
