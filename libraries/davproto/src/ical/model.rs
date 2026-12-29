// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::collections::HashSet;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};

use super::document::{Component, Document, Property};
use super::{
    ItemLimit, MAX_ALARMS, MAX_COMPONENTS, MAX_GUESTS, MAX_RECURRENCE_DATES, WrittenTime, Zones,
    esc_text, unescape_text,
};

const TEXT: [(&str, &str); 4] = [
    ("title", "SUMMARY"),
    ("text", "DESCRIPTION"),
    ("place", "LOCATION"),
    ("status", "STATUS"),
];
const TIMES: [(&str, &str); 3] = [("start", "DTSTART"), ("due", "DUE"), ("done", "COMPLETED")];
const ALARM_FIELDS: [&str; 6] = [
    "ACTION",
    "TRIGGER",
    "DESCRIPTION",
    "SUMMARY",
    "REPEAT",
    "DURATION",
];

pub struct Schedule {
    pub zones: Zones,
    pub start: Option<WrittenTime>,
    pub duration: Option<String>,
    pub rule: Option<String>,
    pub excluded: Vec<WrittenTime>,
    pub added: Vec<WrittenTime>,
    pub changes: Vec<Change>,
    pub cancelled: bool,
    pub unsupported: bool,
    pub unknown_zone: bool,
}

pub struct Change {
    pub original: WrittenTime,
    pub start: Option<WrittenTime>,
    pub duration: Option<String>,
    pub cancelled: bool,
}

impl Schedule {
    pub fn read(raw: &str, calendar_zone: Option<&str>) -> Result<Self> {
        let doc = Document::parse(raw)?;
        let master = doc.master()?;
        let zones = Zones::from_document(&doc, calendar_zone);
        let start = time_property(master, "DTSTART").or_else(|| time_property(master, "DUE"));
        let rule = master.value("RRULE").map(str::to_owned);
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
        for component in doc.items() {
            let Some(id) = component.property("RECURRENCE-ID") else {
                continue;
            };
            if id.parameter("RANGE").is_some() || component.property("RRULE").is_some() {
                unsupported = true;
                continue;
            }
            if let Some(original) = WrittenTime::property(id) {
                changes.push(Change {
                    original,
                    start: time_property(component, "DTSTART"),
                    duration: duration(component, &zones),
                    cancelled: cancelled(component),
                });
            } else {
                unsupported = true;
            }
        }
        let duration = duration(master, &zones);
        Ok(Self {
            zones,
            start,
            duration,
            rule,
            excluded,
            added,
            changes,
            cancelled: cancelled(master),
            unsupported,
            unknown_zone,
        })
    }
}

fn cancelled(component: &Component) -> bool {
    component
        .value("STATUS")
        .is_some_and(|s| s.eq_ignore_ascii_case("CANCELLED"))
}

fn time_property(component: &Component, name: &str) -> Option<WrittenTime> {
    component.property(name).and_then(WrittenTime::property)
}

fn duration(component: &Component, zones: &Zones) -> Option<String> {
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
    Ok(span)
}

fn span_seconds(span: super::Span) -> Option<i64> {
    let days = i64::from(span.get_weeks()) * 7 + i64::from(span.get_days());
    (days * 86_400)
        .checked_add(i64::from(span.get_hours()) * 3600)?
        .checked_add(span.get_minutes().checked_mul(60)?)?
        .checked_add(span.get_seconds())
}

pub(super) fn validate_item(document: &Document<'_>, master: &Component) -> Result<()> {
    if master.kind == "VEVENT" {
        ensure!(
            time_property(master, "DTSTART").is_some(),
            "an event requires a valid DTSTART"
        );
    }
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
    }
    Ok(())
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
    component: &Component,
    patch: &Value,
    zones: &Zones,
    inherited: Option<String>,
    edits: &mut Vec<(&'static str, Vec<String>)>,
) -> Result<()> {
    if component.kind != "VEVENT"
        || !matches!(patch.get("start").and_then(WrittenTime::from_json), Some(WrittenTime::Date(_)))
    {
        return Ok(());
    }
    let current = patch.get("duration").and_then(Value::as_str).map(str::to_owned)
        .or_else(|| duration(component, zones)).or(inherited);
    let seconds = current.as_deref().map(duration_span).transpose()?
        .map_or(Some(0), span_seconds).context("calendar duration is too long")?;
    let days = (seconds / 86_400 + i64::from(seconds % 86_400 > 0)).max(1);
    edits.retain(|(property, _)| !matches!(*property, "DTEND" | "DURATION"));
    edits.push(("DTEND", Vec::new()));
    edits.push(("DURATION", vec![format!("DURATION:P{days}D")]));
    Ok(())
}

fn validate_patch(kind: &str, patch: &Value) -> Result<()> {
    if kind == "VEVENT" {
        ensure!(patch.get("start").is_none_or(|start| !start.is_null()), "an event requires a valid DTSTART");
    }
    if kind != "VTODO" {
        ensure!(["due", "done"].into_iter().all(|field| patch.get(field).is_none_or(Value::is_null)),
            "due and done are only valid on a to-do");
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
            .filter(|p| matches!(p.name.as_str(), "ORGANIZER" | "ATTENDEE"))
        {
            addresses.push(property.value.clone());
        }
    }
    Ok(addresses)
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
    Ok(kind(Document::parse(raw)?.master()?))
}

pub fn item_model(raw: &str) -> Result<Value> {
    item_model_in(raw, None)
}

pub fn item_model_in(raw: &str, calendar_zone: Option<&str>) -> Result<Value> {
    let document = Document::parse(raw)?;
    let master = document.master()?;
    let zones = Zones::from_document(&document, calendar_zone);
    let mut item = fields(&document, master, &zones);
    item["kind"] = json!(kind(master));
    item["uid"] = json!(master.value("UID").map(unescape_text));
    item["sequence"] = json!(
        master
            .value("SEQUENCE")
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(0)
    );
    let mut changes = Map::new();
    let master_start = time_property(master, "DTSTART");
    if document.components[0]
        .properties
        .iter()
        .any(|p| !matches!(p.name.as_str(), "VERSION" | "PRODID" | "CALSCALE"))
        || document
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
        let fields = fields(&document, component, &zones);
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
    Ok(item)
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
                        &["RELATED"]
                    } else {
                        &[]
                    },
                );
                if p.name == "TRIGGER"
                    && let Some(related) = p.parameter("RELATED")
                {
                    alarm.insert("related".to_owned(), json!(related));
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
        !known.contains(&name)
            || extra_parameters(p, allowed)
            || !matches!(name, "EXDATE" | "RDATE" | "ATTENDEE") && !seen.insert(name)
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
        let seconds =
            if matches!(start, WrittenTime::Date(_)) && matches!(end, WrittenTime::Date(_)) {
                return Some(format!(
                    "P{}D",
                    start.local().duration_until(end.local()).as_secs() / 86_400
                ));
            } else {
                zones.instant(&end, false)? - zones.instant(&start, false)?
            };
        if seconds < 0 {
            return None;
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

fn edit_fields(patch: &Value) -> Result<Vec<(&'static str, Vec<String>)>> {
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
                    ensure!(guests.len() <= MAX_GUESTS, ItemLimit("guest"));
                    for value in guests {
                        lines.push(person_line(property, value)?);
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
    let zones = Zones::from_document(&doc, zone);
    let mut edits = edit_fields(patch)?;
    preserve_end(master, &zones, &mut edits)?;
    date_length(master, patch, &zones, None, &mut edits)?;
    let mut result = doc.patch(master, &edits);
    if let Some(alarms) = patch.get("alarms") {
        let alarms = alarms.as_array().context("expected calendar alarms")?;
        ensure!(alarms.len() <= MAX_ALARMS, ItemLimit("alarm"));
        let doc = Document::parse(&result)?;
        let master = doc.master()?;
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
                if matches!(name.as_str(), "DESCRIPTION" | "SUMMARY") {
                    block.push(format!(
                        "{name}:{}",
                        esc_text(value.as_str().context("expected alarm text")?)
                    ));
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
            blocks.extend(block);
        }
        result = doc.replace_children(master, "VALARM", &blocks);
    }
    if let Some(changes) = patch.get("changes") {
        let changes = changes.as_object().context("expected calendar changes")?;
        ensure!(changes.len() < MAX_COMPONENTS, ItemLimit("component"));
        for (key, change) in changes {
            result = patch_change(&result, key, change, zone)?;
        }
    }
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

fn patch_change(raw: &str, key: &str, change: &Value, zone: Option<&str>) -> Result<String> {
    let doc = Document::parse(raw)?;
    let master = doc.master()?;
    let series_start = master
        .property("DTSTART")
        .and_then(WrittenTime::property)
        .context("recurrence requires a start")?;
    let original = if matches!(series_start, WrittenTime::Date(_)) {
        let date: super::CivilDate = key.parse()?;
        WrittenTime::Date(date)
    } else if let Some(utc) = key.strip_suffix('Z') {
        WrittenTime::Utc(utc.parse()?)
    } else {
        series_start.at(key.parse()?)
    };
    let zones = Zones::from_document(&doc, zone);
    let key = zones
        .original_key(&original, &series_start)
        .context("unknown recurrence time zone")?;
    let existing = doc.items().find(|item| {
        item.property("RECURRENCE-ID")
            .and_then(WrittenTime::property)
            .and_then(|id| zones.original_key(&id, &series_start))
            .is_some_and(|id| id == key)
    });
    if change.is_null() {
        return Ok(existing.map_or_else(|| raw.to_owned(), |component| doc.remove(component)));
    }
    ensure!(
        change.get("alarms").is_none()
            && change
                .get("patch")
                .and_then(|patch| patch.get("alarms"))
                .is_none(),
        "editing alarms on one occurrence is unsupported"
    );
    if let Some(patch) = change.get("patch") {
        ensure!(patch.get("start").is_none_or(|start| !start.is_null()), "an occurrence requires DTSTART");
        validate_patch(&master.kind, patch)?;
    }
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
    let mut edits = if change["cancelled"] == true {
        vec![("STATUS", vec!["STATUS:CANCELLED".to_owned()])]
    } else if let Some(patch) = change.get("patch") {
        edit_fields(patch)?
    } else {
        bail!("expected recurrence patch or cancellation");
    };
    if let Some(component) = existing {
        preserve_end(component, &zones, &mut edits)?;
        if change["cancelled"] != true && let Some(patch) = change.get("patch") {
            date_length(component, patch, &zones, duration(master, &zones), &mut edits)?;
        }
        if change["cancelled"] == true {
            if time_property(component, "DTSTART").is_none() {
                edits.push(("DTSTART", vec![original.line("DTSTART")]));
            }
            if !matches!(
                time_property(component, "DTSTAMP"),
                Some(WrittenTime::Utc(_))
            ) {
                edits.push(("DTSTAMP", vec![format!("DTSTAMP:{stamp}")]));
            }
        }
        if change["cancelled"] != true
            && cancelled(component)
            && !edits.iter().any(|(name, _)| *name == "STATUS")
        {
            edits.push(("STATUS", Vec::new()));
        }
        return Ok(doc.patch(component, &edits));
    }
    let uid = master.value("UID").context("recurrence requires UID")?;
    if change["cancelled"] != true && let Some(patch) = change.get("patch") {
        date_length(master, patch, &zones, None, &mut edits)?;
    }
    let mut block = vec![
        format!("BEGIN:{}", master.kind),
        format!("UID:{uid}"),
        original.line("RECURRENCE-ID"),
    ];
    block.push(format!("DTSTAMP:{stamp}"));
    if !edits.iter().any(|(name, _)| *name == "DTSTART") {
        block.push(original.line("DTSTART"));
    }
    if master.kind == "VEVENT"
        && change["cancelled"] != true
        && !edits.iter().any(|(name, _)| *name == "DURATION")
        && let Some(duration) = duration(master, &zones)
    {
        block.push(format!("DURATION:{duration}"));
    }
    block.extend(edits.drain(..).flat_map(|(_, lines)| lines));
    block.push(format!("END:{}", master.kind));
    Ok(doc.append(&doc.components[0], &block))
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn calendar_occurrence_alarms_are_explicitly_refused() {
        let patch = json!({"changes":{"2026-01-02T09:00:00":{"patch":{
            "alarms":[{"action":"DISPLAY","trigger":"-PT5M"}]
        }}}});
        let error = patch_item(&series(""), &patch).unwrap_err();
        assert!(error.to_string().contains("alarms on one occurrence"));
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
        for zone in ["x".repeat(256), "x\ty".into(), "x\"y".into(), "x\u{0085}y".into()] {
            let raw = series("").replace("Australia/Sydney", &format!("\"{zone}\""));
            assert!(Document::parse(&raw).is_err());
            let time = json!({"local":"2026-01-01T10:00:00","zone":zone});
            assert!(WrittenTime::from_json(&time).is_none());
        }
        let legal = "é".repeat(255);
        let raw = series("").replace("Australia/Sydney", &legal);
        assert!(Document::parse(&raw).is_ok());
        assert!(WrittenTime::from_json(&json!({"local":"2026-01-01T10:00:00","zone":legal})).is_some());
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
        let moved = patch_item(&raw, &json!({"changes":{
            "2026-01-02T09:00:00":{"patch":{"start":{"date":"2026-01-03"}}}
        }})).unwrap();
        assert_eq!(item_model(&moved).unwrap()["changes"]["2026-01-02T09:00:00"]["patch"]["duration"], "P2D");
    }
}
