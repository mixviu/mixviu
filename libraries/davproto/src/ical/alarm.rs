// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2027 Mark Constable <mc@mixviu.ai>

//! The alarms written in a calendar item, and the mark that one was seen (RFC 9074).

use std::collections::HashSet;

use anyhow::Result;

use super::document::{Component, Document};
use super::model::{duration_span, span_seconds, time_property};
use super::{WrittenTime, Zones, unescape_text, utc_time};

/// When an alarm is due. Days are counted on the clock on the wall, seconds are exact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    Start { days: i64, seconds: i64 },
    End { days: i64, seconds: i64 },
    At(i64),
}

#[derive(Debug, Clone)]
pub struct Alarm {
    /// The changed occurrence it belongs to, in the form of `Zones::original_key`.
    pub original: Option<String>,
    /// The same as long as the alarm is, also after it was seen.
    pub key: String,
    pub trigger: Trigger,
    pub text: Option<String>,
    /// Seconds since 1970. What was due until then was seen.
    pub acknowledged: Option<i64>,
}

/// Every alarm that shows or sounds, and whose trigger can be read.
pub fn alarms(raw: &str, calendar_zone: Option<&str>) -> Result<Vec<Alarm>> {
    let doc = Document::parse(raw)?;
    let found = find(&doc, calendar_zone)?;
    // Thunderbird marks the whole item, and a changed date made since has no mark.
    let (main, detached) = doc.schedule_item()?;
    let all = if detached {
        None
    } else {
        utc(main, "X-MOZ-LASTACK")
    };
    Ok(found
        .into_iter()
        .filter_map(|found| {
            Some(Alarm {
                trigger: trigger(found.alarm)?,
                text: found.alarm.value("DESCRIPTION").map(unescape_text),
                acknowledged: utc(found.alarm, "ACKNOWLEDGED")
                    .max(utc(found.owner, "X-MOZ-LASTACK"))
                    .max(all),
                original: found.original,
                key: found.key,
            })
        })
        .collect())
}

/// Write that what was due until `at` was seen. Nothing if no alarm has this key.
pub fn acknowledge_alarm(
    raw: &str,
    calendar_zone: Option<&str>,
    key: &str,
    at: i64,
) -> Result<Option<String>> {
    let doc = Document::parse(raw)?;
    let mut spans = Vec::new();
    let mut known = false;
    let line = format!("ACKNOWLEDGED:{}", utc_time(at)?.ical_value());
    let alarms = find(&doc, calendar_zone)?;
    let copies = alarms
        .iter()
        .find(|found| found.key == key)
        .and_then(|found| {
            let due @ Trigger::At(_) = trigger(found.alarm)? else {
                return None;
            };
            let (_, identity) = key.split_once('/')?;
            alarms
                .iter()
                .any(|master| {
                    master.key.strip_prefix('/') == Some(identity)
                        && trigger(master.alarm) == Some(due)
                })
                .then_some((identity, due))
        });
    for found in alarms {
        if found.key != key
            && !copies.is_some_and(|(identity, due)| {
                found
                    .key
                    .split_once('/')
                    .is_some_and(|(_, id)| id == identity)
                    && trigger(found.alarm) == Some(due)
            })
        {
            continue;
        }
        known = true;
        if utc(found.alarm, "ACKNOWLEDGED").is_none_or(|seen| seen < at) {
            let edit = [("ACKNOWLEDGED", vec![line.clone()])];
            Document::patch_properties(found.alarm, &edit, &mut spans);
        }
    }
    Ok(known.then(|| doc.splice(spans)))
}

/// The alarms of one component, each as its content lines.
pub(super) fn blocks(doc: &Document<'_>, owner: &Component) -> Vec<Vec<String>> {
    children(doc, owner)
        .map(|alarm| {
            let mut lines = vec!["BEGIN:VALARM".to_owned()];
            lines.extend(content(alarm));
            lines.push("END:VALARM".to_owned());
            lines
        })
        .collect()
}

/// An alarm at a fixed moment belongs to the series, not to each of its dates.
pub(super) fn relative(block: &[String]) -> bool {
    let named = |line: &str| {
        let name = line.split([';', ':']).next().unwrap_or_default();
        name.eq_ignore_ascii_case("TRIGGER")
    };
    !block
        .iter()
        .filter(|line| named(line))
        .filter_map(|line| line.rsplit_once(':'))
        .any(|(_, value)| fixed(value))
}

pub(super) fn fixed(value: &str) -> bool {
    fixed_moment(value).is_some()
}

struct Found<'a> {
    owner: &'a Component,
    alarm: &'a Component,
    original: Option<String>,
    key: String,
}

fn find<'a>(doc: &'a Document<'_>, calendar_zone: Option<&str>) -> Result<Vec<Found<'a>>> {
    let (master, detached) = doc.schedule_item()?;
    let zones = Zones::from_document(doc, calendar_zone);
    let start = if detached {
        time_property(master, "RECURRENCE-ID")
    } else {
        time_property(master, "DTSTART").or_else(|| time_property(master, "DUE"))
    };
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for owner in doc.items() {
        let original = if let Some(id) = owner.property("RECURRENCE-ID") {
            // The same components as `Schedule::read` takes, the first of each date.
            if id.parameter("RANGE").is_some() || owner.property("RRULE").is_some() {
                continue;
            }
            let key = WrittenTime::property(id)
                .zip(start.as_ref())
                .and_then(|(id, start)| zones.original_key(&id, start));
            match key {
                Some(key) if seen.insert(key.clone()) => Some(key),
                _ => continue,
            }
        } else {
            None
        };
        for alarm in children(doc, owner) {
            let action = alarm.value("ACTION").unwrap_or_default();
            if !["DISPLAY", "AUDIO"]
                .iter()
                .any(|known| action.eq_ignore_ascii_case(known))
            {
                continue;
            }
            found.push(Found {
                owner,
                alarm,
                key: format!(
                    "{}/{}",
                    original.as_deref().unwrap_or_default(),
                    identity(alarm)
                ),
                original: original.clone(),
            });
        }
    }
    Ok(found)
}

fn children<'a>(
    doc: &'a Document<'_>,
    owner: &'a Component,
) -> impl Iterator<Item = &'a Component> {
    let index = doc.components.iter().position(|c| std::ptr::eq(c, owner));
    doc.components
        .iter()
        .filter(move |c| c.parent == index && c.kind == "VALARM")
}

fn content(alarm: &Component) -> impl Iterator<Item = String> {
    alarm
        .properties
        .iter()
        .map(|property| format!("{}:{}", property.head, property.value))
}

fn identity(alarm: &Component) -> String {
    let text = match alarm.value("UID").filter(|uid| !uid.is_empty()) {
        Some(uid) => format!("UID:{uid}"),
        None => {
            let mut lines: Vec<_> = alarm
                .properties
                .iter()
                .filter(|property| property.name != "ACKNOWLEDGED")
                .map(|property| format!("{}:{}", property.head, property.value))
                .collect();
            lines.sort();
            lines.join("\n")
        }
    };
    blake3::hash(text.as_bytes()).to_hex()[..32].to_owned()
}

fn utc(component: &Component, name: &str) -> Option<i64> {
    component
        .properties
        .iter()
        .filter(|property| property.name == name)
        .filter_map(|property| fixed_moment(&property.value))
        .max()
}

fn fixed_moment(value: &str) -> Option<i64> {
    match WrittenTime::from_ical(value, None)? {
        time @ WrittenTime::Utc(_) => super::zones::utc_seconds(&time),
        _ => None,
    }
}

/// Days and seconds from the start or the end.
fn distance(value: &str) -> Option<(i64, i64)> {
    let (sign, length) = match value.strip_prefix('-') {
        Some(length) => (-1, length),
        None => (1, value),
    };
    let span = duration_span(length).ok()?;
    let days = i64::from(span.get_weeks()) * 7 + i64::from(span.get_days());
    Some((sign * days, sign * (span_seconds(span)? - days * 86_400)))
}

/// Whether an alarm with this trigger can ring at all.
pub(super) fn can_ring(value: &str) -> bool {
    fixed(value) || distance(value).is_some()
}

fn trigger(alarm: &Component) -> Option<Trigger> {
    let property = alarm.property("TRIGGER")?;
    if let Some(at) = fixed_moment(&property.value) {
        return Some(Trigger::At(at));
    }
    let (days, seconds) = distance(&property.value)?;
    let end = property
        .parameter("RELATED")
        .is_some_and(|related| related.eq_ignore_ascii_case("END"));
    Some(if end {
        Trigger::End { days, seconds }
    } else {
        Trigger::Start { days, seconds }
    })
}
