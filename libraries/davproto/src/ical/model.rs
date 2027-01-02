// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value, json};

use super::document::{Component, Document, Property, Splice};
use super::{
    ItemLimit, MAX_ALARMS, MAX_COMPONENTS, MAX_GUESTS, MAX_RECURRENCE_DATES, Participation,
    ParticipationByItem, WrittenTime, Zones, esc_text, unescape_text,
};

const TEXT: [(&str, &str); 4] = [
    ("title", "SUMMARY"),
    ("text", "DESCRIPTION"),
    ("place", "LOCATION"),
    ("status", "STATUS"),
];
const TIMES: [(&str, &str); 3] = [("start", "DTSTART"), ("due", "DUE"), ("done", "COMPLETED")];
const ALARM_FIELDS: [&str; 8] = [
    "ACTION",
    "TRIGGER",
    "DESCRIPTION",
    "SUMMARY",
    "REPEAT",
    "DURATION",
    "ACKNOWLEDGED",
    "UID",
];

pub struct Schedule {
    pub event: bool,
    pub detached: bool,
    pub kind: &'static str,
    pub zones: Zones,
    pub start: Option<WrittenTime>,
    pub due: Option<WrittenTime>,
    pub finished: bool,
    pub completed_at: Option<i64>,
    pub modified_at: Option<i64>,
    pub stamp: Option<i64>,
    pub duration: Option<String>,
    pub rule: Option<String>,
    pub excluded: Vec<WrittenTime>,
    pub added: Vec<WrittenTime>,
    pub changes: Vec<Change>,
    pub cancelled: bool,
    pub participation: Participation,
    pub unsupported: bool,
    /// A date that is on, but that `changes` can't hold.
    pub unread_change: bool,
    pub unknown_zone: bool,
}

pub struct Change {
    pub original: WrittenTime,
    pub start: Option<WrittenTime>,
    pub duration: Option<String>,
    pub cancelled: bool,
    pub participation: Participation,
    pub finished: bool,
    pub completed_at: Option<i64>,
    pub modified_at: Option<i64>,
    pub due: Option<WrittenTime>,
}

impl Schedule {
    pub fn read(raw: &str, calendar_zone: Option<&str>) -> Result<Self> {
        Self::read_for(raw, calendar_zone, &ParticipationByItem::default())
    }

    pub fn read_for(
        raw: &str,
        calendar_zone: Option<&str>,
        participation: &ParticipationByItem,
    ) -> Result<Self> {
        let doc = Document::parse(raw)?;
        let (master, detached) = doc.schedule_item()?;
        let zones = Zones::from_document(&doc, calendar_zone);
        if detached {
            validate_components(&doc, &zones)?;
        } else {
            validate_item(&doc, master, &zones)?;
        }
        Ok(Self::from_items(
            &doc,
            master,
            zones,
            participation,
            detached,
        ))
    }

    pub(super) fn from_document(doc: &Document<'_>, master: &Component, zones: Zones) -> Self {
        Self::from_items(doc, master, zones, &ParticipationByItem::default(), false)
    }

    fn from_items(
        doc: &Document<'_>,
        master: &Component,
        zones: Zones,
        participation: &ParticipationByItem,
        detached: bool,
    ) -> Self {
        let timestamp = |component, name| {
            time_property(component, name).and_then(|time| zones.instant(&time, false))
        };
        let start = if detached {
            time_property(master, "RECURRENCE-ID")
        } else {
            time_property(master, "DTSTART").or_else(|| time_property(master, "DUE"))
        };
        let rule = (!detached)
            .then(|| master.value("RRULE").map(str::to_owned))
            .flatten();
        let mut unsupported = master
            .properties
            .iter()
            .filter(|p| p.name == "RRULE")
            .count()
            > 1
            || master.property("EXRULE").is_some();
        let mut excluded = Vec::new();
        let mut added = Vec::new();
        for (name, dates) in [("EXDATE", &mut excluded), ("RDATE", &mut added)] {
            if detached {
                break;
            }
            for property in master.properties.iter().filter(|p| p.name == name) {
                for value in property.value.split(',') {
                    match WrittenTime::from_ical(value, property.parameter("TZID")) {
                        Some(time) if dates.len() < MAX_RECURRENCE_DATES => dates.push(time),
                        _ => unsupported = true,
                    }
                }
            }
        }
        let mut changes = Vec::new();
        let mut unread_change = false;
        let unknown_zone = doc.items().any(|component| {
            TIMES
                .into_iter()
                .map(|(_, name)| name)
                .chain(["DTEND", "RECURRENCE-ID"])
                .filter_map(|name| time_property(component, name))
                .any(|time| !zones.zone_known(&time))
        }) || excluded
            .iter()
            .chain(&added)
            .any(|time| !zones.zone_known(time));
        let mut main = Participation::default();
        for (index, component) in doc.items().enumerate() {
            let participation = participation.at(index);
            if std::ptr::eq(component, master) {
                main = participation;
            }
            let Some(id) = component.property("RECURRENCE-ID") else {
                continue;
            };
            let on = !cancelled(component) && !participation.declined;
            if id.parameter("RANGE").is_some() || component.property("RRULE").is_some() {
                unsupported = true;
                unread_change |= on;
                continue;
            }
            if let Some(original) = WrittenTime::property(id) {
                let start = time_property(component, "DTSTART");
                let duration = duration(component, &zones).or_else(|| {
                    (detached && component.property("DTEND").is_none()).then(|| {
                        if matches!(start.as_ref().unwrap_or(&original), WrittenTime::Date(_)) {
                            "P1D".into()
                        } else {
                            "PT0S".into()
                        }
                    })
                });
                changes.push(Change {
                    original,
                    start,
                    duration,
                    cancelled: cancelled(component),
                    participation,
                    finished: finished(component),
                    completed_at: timestamp(component, "COMPLETED"),
                    modified_at: timestamp(component, "LAST-MODIFIED")
                        .or_else(|| timestamp(component, "DTSTAMP")),
                    due: time_property(component, "DUE"),
                });
            } else {
                unsupported = true;
                unread_change |= on;
            }
        }
        Self {
            event: master.kind == "VEVENT",
            detached,
            kind: kind(master),
            start,
            due: time_property(master, "DUE"),
            finished: finished(master),
            completed_at: timestamp(master, "COMPLETED"),
            modified_at: timestamp(master, "LAST-MODIFIED"),
            stamp: timestamp(master, "DTSTAMP"),
            duration: (!detached).then(|| duration(master, &zones)).flatten(),
            zones,
            rule,
            excluded,
            added,
            changes,
            cancelled: !detached && cancelled(master),
            participation: main,
            unsupported,
            unread_change,
            unknown_zone,
        }
    }
}

fn finished(component: &Component) -> bool {
    component.kind == "VTODO"
        && (cancelled(component)
            || component.value("STATUS").map_or_else(
                || time_property(component, "COMPLETED").is_some(),
                |status| status.eq_ignore_ascii_case("COMPLETED"),
            ))
}

pub(super) fn cancelled(component: &Component) -> bool {
    component
        .value("STATUS")
        .is_some_and(|s| s.eq_ignore_ascii_case("CANCELLED"))
}

pub(super) fn time_property(component: &Component, name: &str) -> Option<WrittenTime> {
    component.property(name).and_then(WrittenTime::property)
}

pub(super) fn duration(component: &Component, zones: &Zones) -> Option<String> {
    component
        .value("DURATION")
        .map(str::to_owned)
        .or_else(|| derived_duration(component, zones))
}

pub(super) fn duration_span(value: &str) -> Result<super::Span> {
    let span: super::Span = value.parse().context("invalid calendar duration")?;
    ensure!(
        span.get_years() == 0 && span.get_months() == 0,
        "calendar duration cannot contain years or months"
    );
    ensure!(
        !span.is_negative()
            && value
                .bytes()
                .all(|c| c.is_ascii_digit() || b"+PWDTHMS".contains(&c.to_ascii_uppercase())),
        "calendar duration must use whole weeks, days, hours, minutes or seconds"
    );
    ensure!(
        span_seconds(span).is_some_and(|seconds| seconds <= super::MAX_DURATION_SECONDS),
        "calendar duration exceeds 732 days"
    );
    Ok(span)
}

pub(super) fn span_seconds(span: super::Span) -> Option<i64> {
    let days = i64::from(span.get_weeks()) * 7 + i64::from(span.get_days());
    (days * 86_400)
        .checked_add(i64::from(span.get_hours()) * 3600)?
        .checked_add(span.get_minutes().checked_mul(60)?)?
        .checked_add(span.get_seconds())
}

pub(super) fn validate_item(
    document: &Document<'_>,
    master: &Component,
    zones: &Zones,
) -> Result<()> {
    if master.kind == "VEVENT" {
        ensure!(
            time_property(master, "DTSTART").is_some(),
            "an event requires a valid DTSTART"
        );
    }
    validate_components(document, zones)
}

pub(super) fn validate_components(document: &Document<'_>, zones: &Zones) -> Result<()> {
    for component in document.items() {
        if component.kind != "VTODO" {
            ensure!(
                component.property("DUE").is_none() && component.property("COMPLETED").is_none(),
                "due and done are only valid on a to-do"
            );
        }
        for property in component.properties.iter().filter(|p| p.name == "DURATION") {
            duration_span(&property.value)?;
        }
        validate_end(component, zones)?;
    }
    Ok(())
}

pub(super) fn validate_end(component: &Component, zones: &Zones) -> Result<()> {
    if let Some(seconds) = explicit_length(component, zones) {
        ensure!(seconds >= 0, "calendar DTEND precedes DTSTART");
        ensure!(
            seconds <= super::MAX_DURATION_SECONDS,
            "calendar duration exceeds 732 days"
        );
    }
    Ok(())
}

fn explicit_length(component: &Component, zones: &Zones) -> Option<i64> {
    let start = time_property(component, "DTSTART")
        .or_else(|| time_property(component, "RECURRENCE-ID"))?;
    let end = time_property(component, "DTEND")?;
    if matches!((&start, &end), (WrittenTime::Date(_), WrittenTime::Date(_))) {
        Some(start.local().duration_until(end.local()).as_secs())
    } else {
        zones
            .instant(&end, false)?
            .checked_sub(zones.instant(&start, false)?)
    }
}

pub(super) fn preserve_end(
    component: &Component,
    zones: &Zones,
    edits: &mut Vec<(&'static str, Vec<String>)>,
) -> Result<()> {
    if component.property("DTEND").is_some()
        && edits
            .iter()
            .any(|(name, lines)| *name == "DTSTART" && !lines.is_empty())
        && !edits
            .iter()
            .any(|(name, _)| matches!(*name, "DTEND" | "DURATION"))
    {
        let duration = duration(component, zones)
            .context("cannot preserve the event length from DTSTART and DTEND")?;
        edits.push(("DTEND", Vec::new()));
        edits.push(("DURATION", vec![format!("DURATION:{duration}")]));
    }
    Ok(())
}

fn date_length(
    kind: &str,
    patch: &Value,
    start: Option<WrittenTime>,
    previous: impl FnOnce() -> Option<String>,
    edits: &mut Vec<(&'static str, Vec<String>)>,
) -> Result<()> {
    if kind != "VEVENT"
        || !matches!(
            patch
                .get("start")
                .and_then(WrittenTime::from_json)
                .or(start),
            Some(WrittenTime::Date(_))
        )
    {
        return Ok(());
    }
    let current = match patch.get("duration") {
        Some(value) => value.as_str().map(str::to_owned),
        None => previous(),
    };
    let duration = whole_day_duration(current.as_deref())?;
    edits.retain(|(property, _)| !matches!(*property, "DTEND" | "DURATION"));
    edits.push(("DTEND", Vec::new()));
    edits.push(("DURATION", vec![format!("DURATION:{duration}")]));
    Ok(())
}

pub(super) fn whole_day_duration(duration: Option<&str>) -> Result<String> {
    let seconds = duration
        .map(duration_span)
        .transpose()?
        .map_or(Some(0), span_seconds)
        .context("calendar duration is too long")?;
    let days = (seconds / 86_400 + i64::from(seconds % 86_400 > 0)).max(1);
    Ok(format!("P{days}D"))
}

fn validate_patch(kind: &str, patch: &Value) -> Result<()> {
    if kind == "VEVENT" {
        ensure!(
            patch.get("start").is_none_or(|start| !start.is_null()),
            "an event requires a valid DTSTART"
        );
    }
    if kind != "VTODO" {
        ensure!(
            ["due", "done"]
                .into_iter()
                .all(|field| patch.get(field).is_none_or(Value::is_null)),
            "due and done are only valid on a to-do"
        );
    }
    Ok(())
}

fn person(property: &Property) -> Value {
    let mut person = json!({"address": property.value});
    for (key, parameter) in [("name", "CN"), ("role", "ROLE"), ("answer", "PARTSTAT")] {
        if let Some(value) = property.parameter(parameter) {
            person[key] = json!(value);
        }
    }
    person
}

pub fn item_addresses(raw: &str) -> Result<Vec<String>> {
    let doc = Document::parse(raw)?;
    let mut addresses = Vec::new();
    for item in doc.items() {
        for property in item
            .properties
            .iter()
            .filter(|p| matches!(p.name.as_str(), "ORGANIZER" | "ATTENDEE" | "CONTACT"))
        {
            if property.name == "CONTACT" {
                let text = unescape_text(&property.value);
                addresses.extend(contact_address(&text).map(str::to_owned));
            } else {
                addresses.push(property.value.clone());
            }
        }
    }
    Ok(addresses)
}

pub fn contact_address(text: &str) -> Option<&str> {
    let text = text.trim();
    let (local, domain) = text.split_once('@')?;
    (!local.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && !text.contains([':', '<', '>', ',', ';'])
        && !text.chars().any(|c| c.is_whitespace() || c.is_control()))
    .then_some(text)
}

pub(super) fn kind(component: &Component) -> &'static str {
    component_kind(&component.kind).unwrap_or("event")
}

pub fn component_kind(name: &str) -> Option<&'static str> {
    ["event", "todo", "note"].into_iter().find(|kind| {
        dav_component(kind).is_some_and(|component| component.eq_ignore_ascii_case(name))
    })
}

pub fn dav_component(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "event" => "VEVENT",
        "todo" => "VTODO",
        "note" => "VJOURNAL",
        _ => return None,
    })
}

pub fn read_kind(raw: &str) -> Result<&'static str> {
    Ok(kind(Document::parse(raw)?.dav_item()?))
}

pub fn item_model(raw: &str) -> Result<Value> {
    item_model_in(raw, None)
}

pub fn item_model_in(raw: &str, calendar_zone: Option<&str>) -> Result<Value> {
    let document = Document::parse(raw)?;
    let master = document.master()?;
    let zones = Zones::from_document(&document, calendar_zone);
    Ok(project(&document, master, &zones))
}

pub(super) fn project(document: &Document<'_>, master: &Component, zones: &Zones) -> Value {
    let mut item = fields(document, master, zones);
    item["kind"] = json!(kind(master));
    item["uid"] = json!(master.value("UID").map(unescape_text));
    item["sequence"] = json!(
        master
            .value("SEQUENCE")
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(0)
    );
    let mut changes = Map::new();
    let master_start =
        time_property(master, "RECURRENCE-ID").or_else(|| time_property(master, "DTSTART"));
    // The calendar's display name says nothing about the item; our own writer adds it.
    if document.components[0].properties.iter().any(|p| {
        !matches!(
            p.name.as_str(),
            "VERSION" | "PRODID" | "CALSCALE" | "NAME" | "X-WR-CALNAME"
        )
    }) || document
        .components
        .iter()
        .any(|c| c.parent == Some(0) && component_kind(&c.kind).is_none())
    {
        item["more"] = json!(true);
    }
    for component in document.items() {
        let Some(original) = component
            .property("RECURRENCE-ID")
            .and_then(WrittenTime::property)
        else {
            continue;
        };
        if component
            .property("RECURRENCE-ID")
            .and_then(|p| p.parameter("RANGE"))
            .is_some()
        {
            item["more"] = json!(true);
        }
        let fields = fields(document, component, zones);
        if fields["more"] == true {
            item["more"] = json!(true);
        }
        let change = if cancelled(component) {
            json!({"cancelled": true})
        } else {
            json!({"patch": fields})
        };
        let key = master_start
            .as_ref()
            .and_then(|start| zones.original_key(&original, start))
            .unwrap_or_else(|| original.key());
        changes.insert(key, change);
    }
    item["changes"] = json!(changes);
    item
}

fn time_model(time: &WrittenTime, zones: &Zones) -> Value {
    let mut value = time.json();
    if !zones.zone_known(time) {
        value["unknownZone"] = json!(true);
    }
    value
}

fn fields(document: &Document<'_>, component: &Component, zones: &Zones) -> Value {
    let mut item = json!({});
    for (key, property) in TEXT {
        if let Some(value) = component.value(property) {
            item[key] = json!(unescape_text(value));
        }
    }
    for (key, property) in TIMES {
        if let Some(time) = component.property(property).and_then(WrittenTime::property) {
            item[key] = time_model(&time, zones);
        }
    }
    if let Some(duration) = component
        .value("DURATION")
        .map(str::to_owned)
        .or_else(|| derived_duration(component, zones))
    {
        item["duration"] = json!(duration);
    }
    if let Some(rule) = component.value("RRULE") {
        item["rule"] = json!(rule);
    }
    let mut more = false;
    for (key, name) in [("excluded", "EXDATE"), ("added", "RDATE")] {
        let mut values = Vec::new();
        for property in component.properties.iter().filter(|p| p.name == name) {
            for value in property.value.split(',') {
                match WrittenTime::from_ical(value, property.parameter("TZID")) {
                    Some(time) => values.push(time_model(&time, zones)),
                    None => more = true,
                }
            }
        }
        if !values.is_empty() {
            item[key] = json!(values);
        }
    }
    if let Some(organiser) = component.property("ORGANIZER") {
        item["organiser"] = person(organiser);
    }
    let guests: Vec<_> = component
        .properties
        .iter()
        .filter(|p| p.name == "ATTENDEE")
        .map(person)
        .collect();
    if !guests.is_empty() {
        item["guests"] = json!(guests);
    }
    for (key, name) in [
        ("contacts", "CONTACT"),
        ("links", "LINK"),
        ("relatedTo", "RELATED-TO"),
    ] {
        let values: Vec<_> = component
            .properties
            .iter()
            .filter(|p| p.name == name && (name != "LINK" || p.uri_link()))
            .map(|p| {
                if name == "LINK" {
                    p.value.clone()
                } else {
                    unescape_text(&p.value)
                }
            })
            .collect();
        if !values.is_empty() {
            item[key] = json!(values);
        }
    }
    let index = document
        .components
        .iter()
        .position(|c| std::ptr::eq(c, component));
    let mut alarms = Vec::new();
    for child in document.components.iter().filter(|c| c.parent == index) {
        if child.kind != "VALARM" {
            more = true;
            continue;
        }
        let mut alarm = Map::new();
        for p in &child.properties {
            if ALARM_FIELDS.contains(&p.name.as_str()) {
                let value = if matches!(p.name.as_str(), "DESCRIPTION" | "SUMMARY") {
                    unescape_text(&p.value)
                } else {
                    p.value.clone()
                };
                more |= alarm
                    .insert(p.name.to_ascii_lowercase(), json!(value))
                    .is_some();
                more |= extra_parameters(
                    p,
                    if p.name == "TRIGGER" {
                        &["RELATED", "VALUE"]
                    } else {
                        &[]
                    },
                );
                if p.name == "TRIGGER"
                    && let Some(related) = p.parameter("RELATED")
                {
                    alarm.insert("related".to_owned(), json!(related.to_ascii_uppercase()));
                }
            } else {
                more = true;
            }
        }
        alarms.push(alarm);
    }
    if !alarms.is_empty() {
        item["alarms"] = json!(alarms);
    }
    let known = [
        "UID",
        "DTSTAMP",
        "LAST-MODIFIED",
        "SEQUENCE",
        "SUMMARY",
        "DESCRIPTION",
        "LOCATION",
        "STATUS",
        "DTSTART",
        "DTEND",
        "DUE",
        "COMPLETED",
        "DURATION",
        "RRULE",
        "EXDATE",
        "RDATE",
        "ORGANIZER",
        "ATTENDEE",
        "CONTACT",
        "LINK",
        "RELATED-TO",
        "RECURRENCE-ID",
    ];
    let mut seen = HashSet::new();
    more |= component.properties.iter().any(|p| {
        let name = p.name.as_str();
        let allowed: &[&str] = match name {
            "DTSTART" | "DTEND" | "DUE" | "COMPLETED" | "EXDATE" | "RDATE" | "RECURRENCE-ID" => {
                &["TZID", "VALUE"]
            }
            "ORGANIZER" | "ATTENDEE" => &["CN", "ROLE", "PARTSTAT"],
            _ => &[],
        };
        // `links` shows a URI whole; its VALUE=URI, which we write, says nothing more.
        let extra = if name == "LINK" {
            !p.uri_link()
                || p.parameters()
                    .any(|(key, _)| !key.eq_ignore_ascii_case("VALUE"))
        } else {
            extra_parameters(p, allowed)
        };
        !known.contains(&name)
            || extra
            || !matches!(
                name,
                "EXDATE" | "RDATE" | "ATTENDEE" | "CONTACT" | "LINK" | "RELATED-TO"
            ) && !seen.insert(name)
    });
    item["more"] = json!(more);
    item
}

fn extra_parameters(property: &Property, allowed: &[&str]) -> bool {
    let mut seen = HashSet::new();
    property.parameters().any(|(key, value)| {
        let key = key.to_ascii_uppercase();
        !allowed.contains(&key.as_str())
            || key == "VALUE"
                && !matches!(value.to_ascii_uppercase().as_str(), "DATE" | "DATE-TIME")
            || !seen.insert(key)
    })
}

fn derived_duration(component: &Component, zones: &Zones) -> Option<String> {
    let start = time_property(component, "DTSTART");
    let start = start.or_else(|| time_property(component, "RECURRENCE-ID"))?;
    let end = component.property("DTEND").and_then(WrittenTime::property);
    if let Some(end) = end {
        let seconds = explicit_length(component, zones)?;
        if !(0..=super::MAX_DURATION_SECONDS).contains(&seconds) {
            return None;
        }
        if matches!((start, end), (WrittenTime::Date(_), WrittenTime::Date(_))) {
            return Some(format!("P{}D", seconds / 86_400));
        }
        return Some(format!("PT{seconds}S"));
    }
    if component.kind != "VEVENT" || component.property("RECURRENCE-ID").is_some() {
        return None;
    }
    Some(
        if matches!(start, WrittenTime::Date(_)) {
            "P1D"
        } else {
            "PT0S"
        }
        .into(),
    )
}

fn token(value: &Value) -> Result<&str> {
    let value = value.as_str().context("expected calendar string")?;
    ensure!(
        !value.contains(['\r', '\n', '\0']),
        "invalid calendar string"
    );
    Ok(value)
}

fn person_line(name: &str, person: &Value) -> Result<String> {
    let mut head = name.to_owned();
    for (key, parameter) in [("name", "CN"), ("role", "ROLE"), ("answer", "PARTSTAT")] {
        if let Some(value) = person.get(key) {
            let value = token(value)?;
            ensure!(!value.contains('"'), "invalid calendar parameter");
            head.push_str(&format!(";{parameter}=\"{value}\""));
        }
    }
    let address = token(&person["address"])?;
    ensure!(!address.is_empty(), "empty calendar address");
    Ok(format!("{head}:{address}"))
}

fn edit_fields(
    patch: &Value,
    component: Option<&Component>,
) -> Result<Vec<(&'static str, Vec<String>)>> {
    let fields = patch.as_object().context("expected calendar item object")?;
    let recurrence_dates = ["excluded", "added"]
        .into_iter()
        .filter_map(|key| patch[key].as_array())
        .map(Vec::len)
        .sum::<usize>();
    ensure!(
        recurrence_dates <= MAX_RECURRENCE_DATES,
        ItemLimit("recurrence date")
    );
    let mut edits = Vec::new();
    for (key, value) in fields {
        let property = match key.as_str() {
            "duration" => "DURATION",
            "sequence" => "SEQUENCE",
            "rule" => "RRULE",
            "excluded" => "EXDATE",
            "added" => "RDATE",
            "organiser" => "ORGANIZER",
            "guests" => "ATTENDEE",
            "contacts" => "CONTACT",
            "links" => "LINK",
            "relatedTo" => "RELATED-TO",
            "kind" | "uid" | "more" | "changes" | "alarms" | "recurrenceStatus" => continue,
            key => TEXT
                .iter()
                .chain(TIMES.iter())
                .find(|(field, _)| *field == key)
                .map(|(_, property)| *property)
                .with_context(|| format!("unknown calendar item property {key}"))?,
        };
        let mut lines = Vec::new();
        if !value.is_null() {
            match key.as_str() {
                "start" | "done" | "due" => lines.push(
                    WrittenTime::from_json(value)
                        .context("invalid calendar time")?
                        .line(property),
                ),
                "duration" => {
                    let duration = token(value)?;
                    duration_span(duration)?;
                    lines.push(format!("{property}:{duration}"));
                }
                "rule" => lines.push(format!("{property}:{}", token(value)?)),
                "sequence" => lines.push(format!(
                    "{property}:{}",
                    value
                        .as_u64()
                        .filter(|n| u32::try_from(*n).is_ok())
                        .context("invalid sequence")?
                )),
                "excluded" | "added" => {
                    for value in value.as_array().context("expected calendar dates")? {
                        lines.push(
                            WrittenTime::from_json(value)
                                .context("invalid calendar date")?
                                .line(property),
                        );
                    }
                }
                "organiser" => lines.push(person_line(property, value)?),
                "guests" => {
                    let guests = value.as_array().context("expected calendar guests")?;
                    if guests.len() > MAX_GUESTS {
                        let previous = component.map_or(0, |component| {
                            component
                                .properties
                                .iter()
                                .filter(|p| p.name == "ATTENDEE")
                                .count()
                        });
                        ensure!(guests.len() <= previous, ItemLimit("guest"));
                    }
                    for value in guests {
                        lines.push(person_line(property, value)?);
                    }
                }
                "contacts" | "links" | "relatedTo" => {
                    let saved_contacts: HashSet<_> = component
                        .into_iter()
                        .flat_map(|component| &component.properties)
                        .filter(|p| key == "contacts" && p.name == "CONTACT")
                        .map(|p| unescape_text(&p.value))
                        .collect();
                    for entry in value
                        .as_array()
                        .context("expected calendar property list")?
                    {
                        let entry = entry.as_str().context("expected calendar string")?;
                        ensure!(!entry.is_empty(), "empty calendar property");
                        ensure!(!entry.contains('\0'), "invalid calendar property");
                        if key == "contacts" {
                            ensure!(
                                contact_address(entry) == Some(entry)
                                    || saved_contacts.contains(entry),
                                "expected a contact address"
                            );
                        }
                        if key == "links" {
                            ensure!(!entry.contains(['\r', '\n']), "invalid calendar URI");
                            lines.push(format!("LINK;VALUE=URI:{entry}"));
                        } else {
                            lines.push(format!("{property}:{}", esc_text(entry)));
                        }
                    }
                }
                _ => lines.push(format!(
                    "{property}:{}",
                    esc_text(value.as_str().context("expected calendar text")?)
                )),
            }
        }
        edits.push((property, lines));
        if key == "duration" {
            edits.push(("DTEND", Vec::new()));
        }
    }
    Ok(edits)
}

pub fn patch_item(raw: &str, patch: &Value) -> Result<String> {
    patch_item_in(raw, patch, None)
}

fn check_start_form_change(doc: &Document<'_>, master: &Component, patch: &Value) -> Result<()> {
    let (Some(old), Some(new)) = (
        time_property(master, "DTSTART"),
        patch.get("start").and_then(WrittenTime::from_json),
    ) else {
        return Ok(());
    };
    let new_is_date = matches!(new, WrittenTime::Date(_));
    if matches!(old, WrittenTime::Date(_)) == new_is_date {
        return Ok(());
    }
    let has_until = |rule: &str| {
        rule.split(';').any(|part| {
            part.split_once('=')
                .is_some_and(|(name, _)| name.eq_ignore_ascii_case("UNTIL"))
        })
    };
    // What this patch replaces or clears is not left in the result.
    let kept = |field| patch.get(field).is_none();
    let has_dates = master
        .properties
        .iter()
        .any(|property| match property.name.as_str() {
            "RRULE" => kept("rule") && has_until(&property.value),
            "RDATE" => kept("added"),
            "EXDATE" => kept("excluded"),
            _ => false,
        })
        || patch
            .get("rule")
            .and_then(Value::as_str)
            .is_some_and(has_until)
        || ["added", "excluded"].into_iter().any(|field| {
            patch
                .get(field)
                .and_then(Value::as_array)
                .is_some_and(|dates| !dates.is_empty())
        });
    let incompatible = |time| matches!(time, WrittenTime::Date(_)) != new_is_date;
    let has_exceptions = doc.items().any(|component| {
        component.property("RECURRENCE-ID").is_some()
            && ["RECURRENCE-ID", "DTSTART"]
                .into_iter()
                .any(|name| time_property(component, name).is_some_and(incompatible))
    }) || patch.get("changes").and_then(Value::as_object).is_some_and(
        |changes| {
            changes
                .values()
                .filter_map(|change| WrittenTime::from_json(change.get("patch")?.get("start")?))
                .any(incompatible)
        },
    );
    ensure!(
        !has_dates && !has_exceptions,
        "cannot switch a series between timed and all-day with recurrence dates, UNTIL or incompatible exceptions. End the series and make a new one"
    );
    Ok(())
}

pub fn patch_item_in(raw: &str, patch: &Value, zone: Option<&str>) -> Result<String> {
    super::check_item_text(patch)?;
    let doc = Document::parse(raw)?;
    let master = doc.master()?;
    validate_patch(&master.kind, patch)?;
    if let Some(value) = patch.get("kind") {
        ensure!(value == kind(master), "calendar item kind cannot change");
    }
    if let Some(value) = patch.get("uid") {
        ensure!(
            value.as_str() == master.value("UID").map(unescape_text).as_deref(),
            "calendar item UID cannot change"
        );
    }
    let mut edits = edit_fields(patch, Some(master))?;
    if patch.get("start").is_some() {
        check_start_form_change(&doc, master, patch)?;
    }
    let zones = Zones::from_document(&doc, zone);
    preserve_end(master, &zones, &mut edits)?;
    if patch.get("start").is_some() || patch.get("duration").is_some() {
        date_length(
            &master.kind,
            patch,
            time_property(master, "DTSTART"),
            || duration(master, &zones),
            &mut edits,
        )?;
    }
    let mut spans = Vec::new();
    Document::patch_properties(master, &edits, &mut spans);
    let alarms = if let Some(alarms) = patch.get("alarms") {
        let alarms = alarms.as_array().context("expected calendar alarms")?;
        ensure!(alarms.len() <= MAX_ALARMS, ItemLimit("alarm"));
        let mut blocks = Vec::new();
        for alarm in alarms {
            let fields = alarm.as_object().context("expected calendar alarm")?;
            let mut block = vec!["BEGIN:VALARM".to_owned()];
            for (name, value) in fields {
                if name == "related" {
                    continue;
                }
                let name = name.to_ascii_uppercase();
                ensure!(
                    ALARM_FIELDS.contains(&name.as_str()),
                    "unknown alarm property"
                );
                ensure!(
                    name != "TRIGGER" || super::alarm::can_ring(token(value)?),
                    "an alarm needs a length of time such as -PT10M or -P1D, or a UTC moment such as 20270105T090000Z"
                );
                if matches!(name.as_str(), "DESCRIPTION" | "SUMMARY") {
                    block.push(format!(
                        "{name}:{}",
                        esc_text(value.as_str().context("expected alarm text")?)
                    ));
                } else if name == "TRIGGER" && super::alarm::fixed(token(value)?) {
                    block.push(format!("{name};VALUE=DATE-TIME:{}", token(value)?));
                } else if name == "TRIGGER"
                    && let Some(related) = alarm.get("related")
                {
                    let related = token(related)?;
                    ensure!(matches!(related, "START" | "END"), "invalid alarm relation");
                    block.push(format!("{name};RELATED={related}:{}", token(value)?));
                } else {
                    block.push(format!("{name}:{}", token(value)?));
                }
            }
            block.push("END:VALARM".to_owned());
            blocks.push(block);
        }
        doc.replace_children(master, "VALARM", blocks.concat(), &mut spans);
        blocks
    } else {
        super::alarm::blocks(&doc, master)
    };
    if patch.get("changes").is_some() {
        // A new changed occurrence rings like the others.
        let alarms: Vec<_> = alarms
            .into_iter()
            .filter(|alarm| super::alarm::relative(alarm))
            .flatten()
            .collect();
        patch_changes(&doc, master, &zones, patch, &edits, &alarms, &mut spans)?;
    }
    let result = doc.splice(spans);
    Document::parse(&result)?.master()?;
    Ok(result)
}

pub fn create_item(
    uid: &str,
    item: &Value,
    now: datetime::DateTime<datetime::Utc>,
) -> Result<String> {
    super::check_text(uid)?;
    let kind = dav_component(item.get("kind").and_then(Value::as_str).unwrap_or("event"))
        .context("unknown calendar item kind")?;
    let uid = esc_text(uid);
    let stamp = now.format("%Y%m%dT%H%M%SZ");
    let blank = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//MixViu//maild//EN\r\nBEGIN:{kind}\r\nUID:{uid}\r\nDTSTAMP:{stamp}\r\nEND:{kind}\r\nEND:VCALENDAR\r\n"
    );
    let raw = patch_item(&blank, item)?;
    super::validate_item(&raw)?;
    Ok(raw)
}

fn patch_changes(
    doc: &Document<'_>,
    master: &Component,
    zones: &Zones,
    patch: &Value,
    master_edits: &[(&str, Vec<String>)],
    alarms: &[String],
    spans: &mut Vec<Splice>,
) -> Result<()> {
    let changes = patch["changes"]
        .as_object()
        .context("expected calendar changes")?;
    ensure!(changes.len() < MAX_COMPONENTS, ItemLimit("component"));
    if changes.is_empty() {
        return Ok(());
    }
    let start = patch
        .get("start")
        .and_then(WrittenTime::from_json)
        .or_else(|| time_property(master, "DTSTART"))
        .context("recurrence requires a start")?;
    let duration =
        if let Some((_, lines)) = master_edits.iter().find(|(name, _)| *name == "DURATION") {
            lines
                .first()
                .and_then(|line| line.strip_prefix("DURATION:"))
                .map(str::to_owned)
        } else {
            duration(master, zones)
        };
    let stamp = master
        .value("DTSTAMP")
        .filter(|stamp| {
            matches!(
                WrittenTime::from_ical(stamp, None),
                Some(WrittenTime::Utc(_))
            )
        })
        .map(str::to_owned)
        .unwrap_or_else(|| datetime::Utc::now().format("%Y%m%dT%H%M%SZ").to_string());
    let mut existing = HashMap::new();
    for component in doc.items() {
        if let Some(key) =
            time_property(component, "RECURRENCE-ID").and_then(|id| zones.original_key(&id, &start))
        {
            existing.entry(key).or_insert(component);
        }
    }

    let mut seen = HashSet::new();
    let mut appended = Vec::<String>::new();
    let mut size = 0;
    for (key, change) in changes {
        let original = if matches!(start, WrittenTime::Date(_)) {
            WrittenTime::Date(key.parse()?)
        } else if let Some(utc) = key.strip_suffix('Z') {
            WrittenTime::Utc(utc.parse()?)
        } else {
            start.at(key.parse()?)
        };
        let key = zones
            .original_key(&original, &start)
            .context("unknown recurrence time zone")?;
        ensure!(
            seen.insert(key.clone()),
            "multiple changes name the same occurrence"
        );
        let component = existing.get(&key).copied();
        if change.is_null() {
            if let Some(component) = component {
                Document::remove(component, spans);
            }
            continue;
        }

        let patch = change.get("patch");
        ensure!(
            change.get("alarms").is_none() && patch.and_then(|patch| patch.get("alarms")).is_none(),
            "editing alarms on one occurrence is unsupported"
        );
        if let Some(patch) = patch {
            ensure!(
                patch.get("start").is_none_or(|start| !start.is_null()),
                "an occurrence requires DTSTART"
            );
            validate_patch(&master.kind, patch)?;
        }

        let cancel = change["cancelled"] == true;
        let mut edits = if cancel {
            vec![("STATUS", vec!["STATUS:CANCELLED".to_owned()])]
        } else {
            edit_fields(
                patch.context("expected recurrence patch or cancellation")?,
                component,
            )?
        };
        if let Some(component) = component {
            preserve_end(component, zones, &mut edits)?;
            if cancel {
                if time_property(component, "DTSTART").is_none() {
                    edits.push(("DTSTART", vec![original.line("DTSTART")]));
                }
                if !matches!(
                    time_property(component, "DTSTAMP"),
                    Some(WrittenTime::Utc(_))
                ) {
                    edits.push(("DTSTAMP", vec![format!("DTSTAMP:{stamp}")]));
                }
            } else {
                if let Some(patch) = patch
                    && (patch.get("start").is_some() || patch.get("duration").is_some())
                {
                    date_length(
                        &component.kind,
                        patch,
                        time_property(component, "DTSTART").or(Some(original)),
                        || self::duration(component, zones).or_else(|| duration.clone()),
                        &mut edits,
                    )?;
                }
                if cancelled(component) && !edits.iter().any(|(name, _)| *name == "STATUS") {
                    edits.push(("STATUS", Vec::new()));
                }
            }
            Document::patch_properties(component, &edits, spans);
            continue;
        }

        let uid = master.value("UID").context("recurrence requires UID")?;
        if !cancel && let Some(patch) = patch {
            date_length(
                &master.kind,
                patch,
                Some(original.clone()),
                || duration.clone(),
                &mut edits,
            )?;
        }
        let from = appended.len();
        appended.extend([
            format!("BEGIN:{}", master.kind),
            format!("UID:{uid}"),
            original.line("RECURRENCE-ID"),
            format!("DTSTAMP:{stamp}"),
        ]);
        if !edits.iter().any(|(name, _)| *name == "DTSTART") {
            appended.push(original.line("DTSTART"));
        }
        if master.kind == "VEVENT"
            && !cancel
            && !edits.iter().any(|(name, _)| *name == "DURATION")
            && let Some(duration) = &duration
        {
            appended.push(format!("DURATION:{duration}"));
        }
        appended.extend(edits.into_iter().flat_map(|(_, lines)| lines));
        if !cancel {
            appended.extend_from_slice(alarms);
        }
        appended.push(format!("END:{}", master.kind));
        // Each new date copies the alarms: stop before they fill the memory.
        size += appended[from..].iter().map(String::len).sum::<usize>();
        super::check_size(size)?;
    }
    if !appended.is_empty() {
        Document::append_lines(&doc.components[0], appended, spans);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_list_edits_preserve_retained_lines_and_emit_uri_links() {
        let kept = concat!(
            "contact;X-CLIENT=Phone:friend@example.org\r\n",
            "RELATED-TO;RELTYPE=CHILD:child\r\n",
            "LINK;LINKREL=RELATED;LABEL=Mail;FMTTYPE=message/rfc822:mid:old@exam\r\n ple.org\r\n",
            "LINK;VALUE=UID:calendar-uid\r\n",
            "LINK;VALUE=XML-REFERENCE:https://example.org/doc#ref\r\n",
        );
        let raw = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VJOURNAL\r\nUID:note\r\n{kept}LINK:mid:removed@example.org\r\nEND:VJOURNAL\r\nEND:VCALENDAR\r\n"
        );
        let patched = patch_item(
            &raw,
            &json!({
                "contacts":["friend@example.org","new@example.org"],
                "relatedTo":["child","another"],
                "links":["mid:old@example.org","mid:new@example.org"]
            }),
        )
        .unwrap();
        assert!(patched.contains(kept), "{patched}");
        assert!(!patched.contains("removed@example.org"));
        assert!(patched.contains("LINK;VALUE=URI:mid:new@example.org\r\n"));
        assert_eq!(
            item_model(&patched).unwrap()["links"],
            json!(["mid:old@example.org", "mid:new@example.org"])
        );
        assert_eq!(item_model(&patched).unwrap()["more"], true);
        assert!(patch_item(&raw, &json!({"contacts":[" new@example.org"]})).is_err());
        let ours = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:todo\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        let ours = patch_item(
            ours,
            &json!({"links":["mid:new@example.org"],"contacts":["new@example.org"]}),
        )
        .unwrap();
        assert!(ours.contains("LINK;VALUE=URI:"));
        assert_eq!(item_model(&ours).unwrap()["more"], false);
        let cleared = patch_item(&patched, &json!({"links":null})).unwrap();
        assert!(cleared.contains("LINK;VALUE=UID:calendar-uid\r\n"));
        assert!(cleared.contains("LINK;VALUE=XML-REFERENCE:"));
        assert!(item_model(&cleared).unwrap()["links"].is_null());
    }

    fn series(exception: &str) -> String {
        format!(
            concat!(
                "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:a\r\n",
                "DTSTART;TZID=Australia/Sydney:20260101T090000\r\n",
                "DTEND;TZID=Australia/Sydney:20260101T100000\r\n",
                "RRULE:FREQ=DAILY\r\nEND:VEVENT\r\n",
                "{}END:VCALENDAR\r\n"
            ),
            exception
        )
    }

    #[test]
    fn calendar_override_may_shrink_its_oversized_guest_list() {
        let raw = series(&format!(
            "BEGIN:VEVENT\r\nUID:a\r\nRECURRENCE-ID;TZID=Australia/Sydney:20260102T090000\r\n{}END:VEVENT\r\n",
            "ATTENDEE:mailto:guest@example.org\r\n".repeat(MAX_GUESTS + 2)
        ));
        let key = "2026-01-02T09:00:00";
        let edit = |number| json!({"changes":{(key):{"patch":{"guests":vec![json!({"address":"mailto:guest@example.org"}); number]}}}});
        let reduced = patch_item(&raw, &edit(MAX_GUESTS + 1)).unwrap();
        let item = item_model(&reduced).unwrap();
        assert_eq!(
            item["changes"][key]["patch"]["guests"]
                .as_array()
                .unwrap()
                .len(),
            MAX_GUESTS + 1
        );
        let error = patch_item(&reduced, &edit(MAX_GUESTS + 2)).unwrap_err();
        assert_eq!(error.downcast_ref::<ItemLimit>().unwrap().0, "guest");
    }

    #[test]
    fn calendar_moving_start_preserves_master_and_override_length() {
        let raw = series(concat!(
            "BEGIN:VEVENT\r\nUID:a\r\nRECURRENCE-ID;TZID=Australia/Sydney:20260102T090000\r\n",
            "DTSTART;TZID=Australia/Sydney:20260102T120000\r\n",
            "DTEND;TZID=Australia/Sydney:20260102T133000\r\nEND:VEVENT\r\n"
        ));
        let patch = json!({
            "start":{"local":"2026-01-01T11:00:00","zone":"Australia/Sydney"},
            "changes":{"2026-01-02T09:00:00":{"patch":{
                "start":{"local":"2026-01-02T15:00:00","zone":"Australia/Sydney"}
            }}}
        });
        let patched = patch_item(&raw, &patch).unwrap();
        let item = item_model(&patched).unwrap();
        assert_eq!(item["duration"], "PT3600S");
        assert_eq!(
            item["changes"]["2026-01-02T09:00:00"]["patch"]["duration"],
            "PT5400S"
        );
        let created = patch_item(&series(""), &patch).unwrap();
        assert_eq!(
            item_model(&created).unwrap()["changes"]["2026-01-02T09:00:00"]["patch"]["duration"],
            "PT3600S"
        );
        let start = "2026-01-01T01:00:00Z".parse().unwrap();
        let legacy = super::super::patch_ics(&raw, None, Some(start), None).unwrap();
        assert_eq!(item_model(&legacy).unwrap()["duration"], "PT3600S");
    }

    #[test]
    fn calendar_cancellation_supplies_start_and_stamp() {
        let patch = json!({"changes":{"2026-01-02T09:00:00":{"cancelled":true}}});
        let existing = concat!(
            "BEGIN:VEVENT\r\nUID:a\r\nRECURRENCE-ID;TZID=Australia/Sydney:20260102T090000\r\n",
            "END:VEVENT\r\n"
        );
        for exception in ["", existing] {
            let patched = patch_item(&series(exception), &patch).unwrap();
            let doc = Document::parse(&patched).unwrap();
            let cancelled = doc
                .items()
                .find(|component| super::cancelled(component))
                .unwrap();
            assert_eq!(cancelled.value("DTSTART"), Some("20260102T090000"));
            assert!(matches!(
                time_property(cancelled, "DTSTAMP"),
                Some(WrittenTime::Utc(_))
            ));
        }
    }

    #[test]
    fn calendar_alarm_edit_keeps_its_uid_and_seen_mark() {
        let alarm = concat!(
            "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER;VALUE=DATE-TIME:20260101T000000Z\r\n",
            "UID:bell\r\nACKNOWLEDGED:20260101T000100Z\r\nEND:VALARM\r\n"
        );
        let raw = series("").replacen("END:VEVENT", &format!("{alarm}END:VEVENT"), 1);
        let item = item_model(&raw).unwrap();
        assert_eq!(item["more"], false);
        let mut alarms = item["alarms"].clone();
        alarms[0]["description"] = json!("New");
        let patched = patch_item(&raw, &json!({"alarms": alarms})).unwrap();
        for line in [
            "UID:bell\r\n",
            "ACKNOWLEDGED:20260101T000100Z\r\n",
            "TRIGGER;VALUE=DATE-TIME:20260101T000000Z\r\n",
            "DESCRIPTION:New\r\n",
        ] {
            assert!(patched.contains(line), "{patched}");
        }
    }

    #[test]
    fn calendar_alarm_trigger_is_written_as_what_it_is() {
        let raw = series("");
        for (alarm, line) in [
            (
                json!({"trigger":"20260101T000000Z","related":"START"}),
                "TRIGGER;VALUE=DATE-TIME:20260101T000000Z\r\n",
            ),
            (json!({"trigger":"-P1D"}), "TRIGGER:-P1D\r\n"),
            (
                json!({"trigger":"-PT5M","related":"END"}),
                "TRIGGER;RELATED=END:-PT5M\r\n",
            ),
        ] {
            let mut alarm = alarm;
            alarm["action"] = json!("DISPLAY");
            let patched = patch_item(&raw, &json!({"alarms":[alarm]})).unwrap();
            assert!(patched.contains(line), "{patched}");
        }
        // These never ring: a date, a time without a zone, something else.
        for trigger in ["20260101", "20260101T090000", "tomorrow", "-P1M"] {
            let alarm = json!({"action":"DISPLAY","trigger":trigger});
            let error = patch_item(&raw, &json!({"alarms":[alarm]})).unwrap_err();
            assert!(error.to_string().contains("-PT10M"), "{error}");
        }
        // Another client may write the name in small letters.
        let small = concat!(
            "BEGIN:VALARM\r\nACTION:DISPLAY\r\n",
            "trigger;VALUE=DATE-TIME:20260101T000000Z\r\nEND:VALARM\r\n"
        );
        let raw = series("").replacen("END:VEVENT", &format!("{small}END:VEVENT"), 1);
        let moved = json!({"changes":{"2026-01-02T09:00:00":{"patch":{"title":"Moved"}}}});
        let patched = patch_item(&raw, &moved).unwrap();
        assert!(patched.contains("RECURRENCE-ID"), "{patched}");
        assert_eq!(patched.matches("BEGIN:VALARM").count(), 1, "{patched}");
    }

    #[test]
    fn calendar_moved_occurrence_keeps_the_alarms_of_its_series() {
        let alarms = concat!(
            "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT10M\r\nX-NOTE:kept\r\n",
            "ACKNOWLEDGED:20260101T000100Z\r\nEND:VALARM\r\n",
            "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER;VALUE=DATE-TIME:20260101T000000Z\r\nEND:VALARM\r\n"
        );
        let raw = series("").replacen("END:VEVENT", &format!("{alarms}END:VEVENT"), 1);
        let key = "2026-01-02T09:00:00";
        let moved = json!({"changes":{(key):{"patch":{
            "start":{"local":"2026-01-02T15:00:00","zone":"Australia/Sydney"}
        }}}});
        let its = |raw: &str| item_model(raw).unwrap()["changes"][key]["patch"]["alarms"].clone();
        let patched = patch_item(&raw, &moved).unwrap();
        // The alarm at a fixed moment stays with the series.
        assert_eq!(
            its(&patched),
            json!([{"action":"DISPLAY","trigger":"-PT10M","acknowledged":"20260101T000100Z"}])
        );
        assert_eq!(patched.matches("X-NOTE:kept\r\n").count(), 2);
        // Moved again, it keeps what it has.
        let again = patch_item(&patched, &moved).unwrap();
        assert_eq!(its(&again), its(&patched));
        // Alarms set in the same edit are the ones it gets.
        let mut both = moved.clone();
        both["alarms"] = json!([{"action":"DISPLAY","trigger":"-PT5M"}]);
        let patched = patch_item(&raw, &both).unwrap();
        assert_eq!(
            its(&patched),
            json!([{"action":"DISPLAY","trigger":"-PT5M"}])
        );
        let cancelled = json!({"changes":{(key):{"cancelled":true}}});
        let patched = patch_item(&raw, &cancelled).unwrap();
        assert_eq!(patched.matches("BEGIN:VALARM").count(), 2);
    }

    #[test]
    fn calendar_occurrence_alarms_are_explicitly_refused() {
        let patch = json!({"changes":{"2026-01-02T09:00:00":{"patch":{
            "alarms":[{"action":"DISPLAY","trigger":"-PT5M"}]
        }}}});
        let error = patch_item(&series(""), &patch).unwrap_err();
        assert!(error.to_string().contains("alarms on one occurrence"));
    }

    #[test]
    fn calendar_more_is_false_for_an_event_we_wrote() {
        let at = |hour: i64| datetime::DateTime::from_timestamp(1_799_107_200 + hour * 3600, 0);
        let raw = crate::ical::event_to_ics("meet", Some("Meet"), at(0), at(1), None, &json!({}))
            .unwrap();
        assert!(raw.contains("X-WR-CALNAME:"));
        assert_eq!(item_model(&raw).unwrap()["more"], false);
        let raw = raw.replacen("BEGIN:VEVENT", "X-WR-CALDESC:Team\r\nBEGIN:VEVENT", 1);
        assert_eq!(item_model(&raw).unwrap()["more"], true);
    }

    #[test]
    fn calendar_more_flags_hidden_parameters_and_repeated_scalar_properties() {
        for property in [
            "ATTENDEE;CN=Guest;RSVP=TRUE:mailto:guest@example.org\r\n",
            "SUMMARY:First\r\nSUMMARY:Second\r\n",
        ] {
            let raw = series("").replacen("END:VEVENT", &format!("{property}END:VEVENT"), 1);
            let item = item_model(&raw).unwrap();
            assert_eq!(item["more"], true, "{property}");
        }
    }

    #[test]
    fn calendar_structured_lists_refuse_overflow_before_parsing_entries() {
        for (field, max, label) in [
            ("guests", MAX_GUESTS, "guest"),
            ("added", MAX_RECURRENCE_DATES, "recurrence date"),
            ("alarms", MAX_ALARMS, "alarm"),
        ] {
            let patch = json!({field: vec![Value::Null; max + 1]});
            let error = patch_item(&series(""), &patch).unwrap_err();
            assert_eq!(error.downcast_ref::<ItemLimit>().unwrap().0, label);
        }
    }

    #[test]
    fn calendar_guest_and_alarm_limits_apply_to_each_occurrence() {
        fn component(guests: usize, alarms: usize, exception: bool) -> String {
            let original = if exception {
                "RECURRENCE-ID:20270102T100000Z\r\n"
            } else {
                ""
            };
            format!(
                "BEGIN:VEVENT\r\nUID:series\r\n{original}DTSTART:20270102T100000Z\r\n{}{}END:VEVENT\r\n",
                "ATTENDEE:mailto:guest@example.org\r\n".repeat(guests),
                "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT1M\r\nEND:VALARM\r\n".repeat(alarms)
            )
        }
        let master = component(MAX_GUESTS, MAX_ALARMS, false);
        let with_exception = |guests, alarms| {
            format!(
                "BEGIN:VCALENDAR\r\n{master}{}END:VCALENDAR\r\n",
                component(guests, alarms, true)
            )
        };
        assert!(super::super::validate_item(&with_exception(MAX_GUESTS, MAX_ALARMS)).is_ok());
        for (guests, alarms, field) in [(MAX_GUESTS + 1, 0, "guest"), (0, MAX_ALARMS + 1, "alarm")]
        {
            let error = super::super::validate_item(&with_exception(guests, alarms)).unwrap_err();
            assert_eq!(error.downcast_ref::<ItemLimit>().unwrap().0, field);
        }
    }

    #[test]
    fn calendar_refuses_bare_carriage_returns_in_documents_and_edits() {
        let raw = series("");
        let invalid = raw.replace("UID:a", "UID:a\rSUMMARY:injected");
        assert!(Document::parse(&invalid).is_err());
        assert!(patch_item(&raw, &json!({"title":"left\rright"})).is_err());
        let patched = patch_item(&raw, &json!({"title":"left\r\nright"})).unwrap();
        assert!(patched.contains("SUMMARY:left\\nright\r\n"));
        assert_eq!(super::super::esc_text("a\rb"), "ab");
    }

    #[test]
    fn calendar_tzid_has_equal_limits_in_ical_and_json() {
        for zone in [
            "x".repeat(256),
            "x\ty".into(),
            "x\"y".into(),
            "x\u{0085}y".into(),
        ] {
            let raw = series("").replace("Australia/Sydney", &format!("\"{zone}\""));
            assert!(Document::parse(&raw).is_err());
            let time = json!({"local":"2026-01-01T10:00:00","zone":zone});
            assert!(WrittenTime::from_json(&time).is_none());
        }
        let legal = "é".repeat(255);
        let raw = series("").replace("Australia/Sydney", &legal);
        assert!(Document::parse(&raw).is_ok());
        assert!(
            WrittenTime::from_json(&json!({"local":"2026-01-01T10:00:00","zone":legal})).is_some()
        );
    }

    #[test]
    fn calendar_override_start_cannot_be_removed() {
        let patch = json!({"changes":{"2026-01-02T09:00:00":{"patch":{"start":null}}}});
        let error = patch_item(&series(""), &patch).unwrap_err();
        assert!(error.to_string().contains("occurrence requires DTSTART"));
    }

    #[test]
    fn calendar_switching_to_date_writes_a_whole_day_duration() {
        let patch = json!({
            "start":{"local":"2026-01-01T09:00:00","zone":"Australia/Sydney"},
            "duration":"PT25H",
        });
        let raw = patch_item(&series(""), &patch).unwrap();
        let new = patch_item(&raw, &json!({"start":{"date":"2026-01-01"}})).unwrap();
        let item = item_model(&new).unwrap();
        assert_eq!(item["start"], json!({"date":"2026-01-01"}));
        assert_eq!(item["duration"], "P2D");
        let new = patch_item(&series(""), &json!({"start":{"date":"2026-01-01"}})).unwrap();
        assert_eq!(item_model(&new).unwrap()["duration"], "P1D");
        let moved = patch_item(
            &raw,
            &json!({"changes":{
                "2026-01-02T09:00:00":{"patch":{"start":{"date":"2026-01-03"}}}
            }}),
        )
        .unwrap();
        assert_eq!(
            item_model(&moved).unwrap()["changes"]["2026-01-02T09:00:00"]["patch"]["duration"],
            "P2D"
        );
    }

    #[test]
    fn calendar_all_day_duration_uses_the_effective_start_on_create_and_edit() {
        let raw = create_item(
            "all-day",
            &json!({"start":{"date":"2026-01-01"},"duration":"PT1H","rule":"FREQ=DAILY"}),
            datetime::Utc::now(),
        )
        .unwrap();
        assert_eq!(item_model(&raw).unwrap()["duration"], "P1D");
        let patch = json!({
            "duration":"P1DT1H",
            "changes":{"2026-01-02":{"patch":{"duration":"PT1H"}}}
        });
        let edited = patch_item(&raw, &patch).unwrap();
        let item = item_model(&edited).unwrap();
        assert_eq!(item["duration"], "P2D");
        assert_eq!(item["changes"]["2026-01-02"]["patch"]["duration"], "P1D");
        let edited = patch_item(&edited, &patch).unwrap();
        assert_eq!(item_model(&edited).unwrap(), item);

        let timed_override = patch_item(
            &raw,
            &json!({"changes":{"2026-01-02":{"patch":{
                "start":{"local":"2026-01-02T10:00:00"},"duration":"PT1H"
            }}}}),
        )
        .unwrap();
        let edited = patch_item(&timed_override, &patch).unwrap();
        assert_eq!(
            item_model(&edited).unwrap()["changes"]["2026-01-02"]["patch"]["duration"],
            "PT1H"
        );
    }

    #[test]
    fn calendar_span_seconds_handles_jiffs_largest_components() {
        let span = super::super::Span::new()
            .weeks(1_043_497)
            .days(7_304_484)
            .hours(175_307_616)
            .minutes(10_518_456_960_i64)
            .seconds(631_107_417_600_i64);
        assert_eq!(span_seconds(span), Some(3_155_536_656_000));
        assert_eq!(span_seconds(-span), Some(-3_155_536_656_000));
    }

    #[test]
    fn calendar_batch_edits_parse_input_once_for_many_occurrences() {
        let raw = series(concat!(
            "BEGIN:VEVENT\r\nUID:a\r\nRECURRENCE-ID;TZID=Australia/Sydney:20260102T090000\r\n",
            "DTSTART;TZID=Australia/Sydney:20260102T090000\r\nSUMMARY:Old\r\nEND:VEVENT\r\n"
        ));
        let mut changes = Map::new();
        for day in 2..=15 {
            changes.insert(
                format!("2026-01-{day:02}T09:00:00"),
                json!({"patch":{"title":format!("Day {day}")}}),
            );
        }
        let start = super::super::document::PARSES.get();
        let updated = patch_item(&raw, &json!({"changes":changes})).unwrap();
        assert_eq!(
            super::super::document::PARSES.get() - start,
            2,
            "input and final limit validation"
        );
        let item = item_model(&updated).unwrap();
        assert_eq!(item["changes"].as_object().unwrap().len(), 14);
        assert_eq!(
            item["changes"]["2026-01-02T09:00:00"]["patch"]["title"],
            "Day 2"
        );
        assert_eq!(
            item["changes"]["2026-01-15T09:00:00"]["patch"]["title"],
            "Day 15"
        );
    }

    #[test]
    fn calendar_lengths_are_bounded_before_calculating_an_end() {
        assert!(duration_span("P732D").is_ok());
        assert!(duration_span("P733D").is_err());
        assert!(duration_span("PT9223372036854775807M").is_err());
        let raw = series("").replace("20260101T100000", "20360101T100000");
        assert!(
            super::super::validate_item(&raw)
                .unwrap_err()
                .to_string()
                .contains("732 days")
        );
    }
}
