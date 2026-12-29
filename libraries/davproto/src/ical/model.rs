// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};

use super::document::{Component, Document, Property};
use super::{ItemLimit, MAX_COMPONENTS, MAX_RECURRENCE_DATES, WrittenTime, Zones, esc_text, unescape_text};

const TEXT: [(&str, &str); 4] = [
    ("title", "SUMMARY"), ("text", "DESCRIPTION"), ("place", "LOCATION"), ("status", "STATUS"),
];
const TIMES: [(&str, &str); 3] = [("start", "DTSTART"), ("due", "DUE"), ("done", "COMPLETED")];
const ALARM_FIELDS: [&str; 6] = ["ACTION", "TRIGGER", "DESCRIPTION", "SUMMARY", "REPEAT", "DURATION"];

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
        let mut unsupported = master.properties.iter().filter(|p| p.name == "RRULE").count() > 1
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
        for component in doc.items() {
            let Some(id) = component.property("RECURRENCE-ID") else { continue };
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
            zones, start, duration, rule, excluded, added, changes, cancelled: cancelled(master), unsupported,
        })
    }
}

fn cancelled(component: &Component) -> bool {
    component.value("STATUS").is_some_and(|s| s.eq_ignore_ascii_case("CANCELLED"))
}

fn time_property(component: &Component, name: &str) -> Option<WrittenTime> {
    component.property(name).and_then(WrittenTime::property)
}

fn duration(component: &Component, zones: &Zones) -> Option<String> {
    component.value("DURATION").map(str::to_owned).or_else(|| derived_duration(component, zones))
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
        for property in item.properties.iter().filter(|p| matches!(p.name.as_str(), "ORGANIZER" | "ATTENDEE")) {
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
    item["sequence"] = json!(master.value("SEQUENCE").and_then(|v| v.parse::<u32>().ok()).unwrap_or(0));
    let mut changes = Map::new();
    let master_start = time_property(master, "DTSTART");
    if document.components[0].properties.iter().any(|p| !matches!(p.name.as_str(), "VERSION" | "PRODID" | "CALSCALE"))
        || document.components.iter().any(|c| c.parent == Some(0) && component_kind(&c.kind).is_none())
    {
        item["more"] = json!(true);
    }
    for component in document.items() {
        let Some(original) = component.property("RECURRENCE-ID").and_then(WrittenTime::property) else {
            continue;
        };
        if component.property("RECURRENCE-ID").and_then(|p| p.parameter("RANGE")).is_some() {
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
        let key = master_start.as_ref().and_then(|start| zones.original_key(&original, start))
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
    if let Some(duration) = component.value("DURATION").map(str::to_owned)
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
    let guests: Vec<_> = component.properties.iter().filter(|p| p.name == "ATTENDEE").map(person).collect();
    if !guests.is_empty() {
        item["guests"] = json!(guests);
    }
    let index = document.components.iter().position(|c| std::ptr::eq(c, component));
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
                alarm.insert(p.name.to_ascii_lowercase(), json!(value));
                if p.name == "TRIGGER" && let Some(related) = p.parameter("RELATED") {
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
        "UID", "DTSTAMP", "LAST-MODIFIED", "SEQUENCE", "SUMMARY", "DESCRIPTION", "LOCATION",
        "STATUS", "DTSTART", "DTEND", "DUE", "COMPLETED", "DURATION", "RRULE", "EXDATE", "RDATE",
        "ORGANIZER", "ATTENDEE", "RECURRENCE-ID",
    ];
    more |= component.properties.iter().any(|p| {
        !known.contains(&p.name.as_str()) || p.head.contains(';') && !matches!(
            p.name.as_str(), "DTSTART" | "DTEND" | "DUE" | "COMPLETED" | "EXDATE" | "RDATE" |
            "ORGANIZER" | "ATTENDEE" | "RECURRENCE-ID"
        )
    });
    item["more"] = json!(more);
    item
}

fn derived_duration(component: &Component, zones: &Zones) -> Option<String> {
    let start = component.property("DTSTART").and_then(WrittenTime::property)?;
    let end = component.property("DTEND").and_then(WrittenTime::property);
    if let Some(end) = end {
        let seconds = if matches!(start, WrittenTime::Date(_)) && matches!(end, WrittenTime::Date(_)) {
            return Some(format!("P{}D", start.local().duration_until(end.local()).as_secs() / 86_400));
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
    Some(if matches!(start, WrittenTime::Date(_)) { "P1D" } else { "PT0S" }.into())
}

fn token(value: &Value) -> Result<&str> {
    let value = value.as_str().context("expected calendar string")?;
    ensure!(!value.contains(['\r', '\n', '\0']), "invalid calendar string");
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
            key => TEXT.iter().chain(TIMES.iter())
                .find(|(field, _)| *field == key).map(|(_, property)| *property)
                .with_context(|| format!("unknown calendar item property {key}"))?,
        };
        let mut lines = Vec::new();
        if !value.is_null() {
            match key.as_str() {
                "start" | "done" | "due" => lines.push(WrittenTime::from_json(value)
                    .context("invalid calendar time")?.line(property)),
                "duration" => {
                    let duration = token(value)?;
                    ensure!(duration.parse::<super::Span>().is_ok(), "invalid calendar duration");
                    lines.push(format!("{property}:{duration}"));
                }
                "rule" => lines.push(format!("{property}:{}", token(value)?)),
                "sequence" => lines.push(format!("{property}:{}", value.as_u64()
                    .filter(|n| u32::try_from(*n).is_ok()).context("invalid sequence")?)),
                "excluded" | "added" => {
                    for value in value.as_array().context("expected calendar dates")? {
                        lines.push(WrittenTime::from_json(value).context("invalid calendar date")?.line(property));
                    }
                }
                "organiser" => lines.push(person_line(property, value)?),
                "guests" => {
                    for value in value.as_array().context("expected calendar guests")? {
                        lines.push(person_line(property, value)?);
                    }
                }
                _ => lines.push(format!("{property}:{}", esc_text(value.as_str().context("expected calendar text")?))),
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
    let doc = Document::parse(raw)?;
    let master = doc.master()?;
    if let Some(value) = patch.get("kind") {
        ensure!(value == kind(master), "calendar item kind cannot change");
    }
    if let Some(value) = patch.get("uid") {
        ensure!(value.as_str() == master.value("UID").map(unescape_text).as_deref(), "calendar item UID cannot change");
    }
    let mut result = doc.patch(master, &edit_fields(patch)?);
    if let Some(alarms) = patch.get("alarms") {
        let doc = Document::parse(&result)?;
        let master = doc.master()?;
        let mut blocks = Vec::new();
        for alarm in alarms.as_array().context("expected calendar alarms")? {
            let fields = alarm.as_object().context("expected calendar alarm")?;
            let mut block = vec!["BEGIN:VALARM".to_owned()];
            for (name, value) in fields {
                if name == "related" {
                    continue;
                }
                let name = name.to_ascii_uppercase();
                ensure!(ALARM_FIELDS.contains(&name.as_str()), "unknown alarm property");
                if matches!(name.as_str(), "DESCRIPTION" | "SUMMARY") {
                    block.push(format!("{name}:{}", esc_text(value.as_str().context("expected alarm text")?)));
                } else if name == "TRIGGER" && let Some(related) = alarm.get("related") {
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

pub fn create_item(uid: &str, item: &Value, now: datetime::DateTime<datetime::Utc>) -> Result<String> {
    let kind = dav_component(item.get("kind").and_then(Value::as_str).unwrap_or("event"))
        .context("unknown calendar item kind")?;
    let uid = esc_text(uid);
    let stamp = now.format("%Y%m%dT%H%M%SZ");
    let blank = format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//MixViu//maild//EN\r\nBEGIN:{kind}\r\nUID:{uid}\r\nDTSTAMP:{stamp}\r\nEND:{kind}\r\nEND:VCALENDAR\r\n");
    patch_item(&blank, item)
}

fn patch_change(raw: &str, key: &str, change: &Value, zone: Option<&str>) -> Result<String> {
    let doc = Document::parse(raw)?;
    let master = doc.master()?;
    let original = master.property("DTSTART").and_then(WrittenTime::property).context("recurrence requires a start")?;
    let original = if matches!(original, WrittenTime::Date(_)) {
        let date: super::CivilDate = key.parse()?;
        WrittenTime::Date(date)
    } else {
        original.at(key.parse()?)
    };
    let zones = Zones::from_document(&doc, zone);
    let existing = doc.items().find(|item| item.property("RECURRENCE-ID")
        .and_then(WrittenTime::property)
        .and_then(|id| zones.original_key(&id, &original))
        .is_some_and(|id| id == original.key()));
    if change.is_null() {
        return Ok(existing.map_or_else(|| raw.to_owned(), |component| doc.remove(component)));
    }
    let mut edits = if change["cancelled"] == true {
        vec![("STATUS", vec!["STATUS:CANCELLED".to_owned()])]
    } else if let Some(patch) = change.get("patch") {
        edit_fields(patch)?
    } else {
        bail!("expected recurrence patch or cancellation");
    };
    if let Some(component) = existing {
        if change["cancelled"] != true && cancelled(component)
            && !edits.iter().any(|(name, _)| *name == "STATUS")
        {
            edits.push(("STATUS", Vec::new()));
        }
        return Ok(doc.patch(component, &edits));
    }
    let uid = master.value("UID").context("recurrence requires UID")?;
    let mut block = vec![format!("BEGIN:{}", master.kind), format!("UID:{uid}"), original.line("RECURRENCE-ID")];
    if let Some(stamp) = master.value("DTSTAMP") {
        block.push(format!("DTSTAMP:{stamp}"));
    }
    if !edits.iter().any(|(name, _)| *name == "DTSTART") && change["cancelled"] != true {
        block.push(original.line("DTSTART"));
    }
    block.extend(edits.drain(..).flat_map(|(_, lines)| lines));
    block.push(format!("END:{}", master.kind));
    Ok(doc.append(&doc.components[0], &block))
}
