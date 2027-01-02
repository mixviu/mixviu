// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! iCalendar documents, scoped edits and projections for CalDAV and JMAP.

use datetime::{DateTime, Utc};
use icalendar::{Calendar, Component, Event, EventLike};

mod alarm;
mod document;
pub mod invitation;
mod participation;
pub use participation::{Participation, ParticipationByItem};
mod model;
mod rule;
mod time;
mod zones;

pub use alarm::{Alarm, Trigger, acknowledge_alarm, alarms};
pub use model::{
    Change, Schedule, component_kind, contact_address, create_item, dav_component, item_addresses,
    item_model, item_model_in, patch_item, patch_item_in, read_kind,
};
pub use rule::Rule;
pub use time::{CivilDate, CivilDateTime, Span, Weekday, WrittenTime};
pub use zones::{Zones, known_zone, system_zone_name, utc_time, weekday, zone_data_version};

pub const MAX_ITEM_BYTES: usize = 1024 * 1024;
pub const MAX_COMPONENTS: usize = 256;
pub const MAX_GUESTS: usize = 128;
pub const MAX_ALARMS: usize = 32;
pub const MAX_RECURRENCE_DATES: usize = 1024;
pub const MAX_DURATION_SECONDS: i64 = 732 * 86_400;
const MAX_LINES: usize = 16_384;

#[derive(Debug)]
pub struct ItemLimit(pub &'static str);

impl std::fmt::Display for ItemLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "calendar item exceeds the {} limit", self.0)
    }
}

impl std::error::Error for ItemLimit {}

pub fn check_size(bytes: usize) -> anyhow::Result<()> {
    anyhow::ensure!(bytes <= MAX_ITEM_BYTES, ItemLimit("size"));
    Ok(())
}

fn check_text(value: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        value
            .match_indices('\r')
            .all(|(offset, _)| value.as_bytes().get(offset + 1) == Some(&b'\n')),
        "calendar text contains a bare carriage return"
    );
    Ok(())
}

pub fn check_item_text(value: &serde_json::Value) -> anyhow::Result<()> {
    match value {
        serde_json::Value::String(value) => check_text(value)?,
        serde_json::Value::Array(list) => {
            for value in list {
                check_item_text(value)?;
            }
        }
        serde_json::Value::Object(object) => {
            for (key, value) in object {
                check_text(key)?;
                check_item_text(value)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Key for the authoritative document, written by DAV PUT and JMAP set.
pub const RAW_ICAL_KEY: &str = "mix:rawICalendar";
/// Previous storage spelling, accepted by readers during the rename.
pub const LEGACY_ICAL_KEY: &str = "mixos:rawICalendar";

/// Retired wire key, used only to reject data that needs migration.
// Legacy key name, kept verbatim: stored objects written under it are refused
// rather than read. Renaming it would make old data look current.
pub const RETIRED_ICAL_KEY: &str = "cosmix:rawICalendar";

/// Read the verbatim representation, rejecting retired keys before any fallback.
pub fn raw_ical(data: &serde_json::Value) -> anyhow::Result<Option<&str>> {
    crate::validate_raw_keys(data)?;
    Ok(data
        .get(RAW_ICAL_KEY)
        .or_else(|| data.get(LEGACY_ICAL_KEY))
        .and_then(|v| v.as_str()))
}

/// Read the authoritative document or render a legacy row that predates it.
pub fn event_to_ics(
    uid: &str,
    title: Option<&str>,
    start: Option<DateTime<Utc>>,
    end: Option<DateTime<Utc>>,
    updated: Option<DateTime<Utc>>,
    data: &serde_json::Value,
) -> anyhow::Result<String> {
    if let Some(raw) = raw_ical(data)? {
        return Ok(raw.to_string());
    }
    let mut ev = Event::new();
    ev.uid(uid);
    // DTSTAMP is REQUIRED on a VEVENT (RFC 5545 §3.6.1); `icalendar`
    // does not set it for us, and clients (Apple) reject events without
    // it. It MUST be a pure function of the stored inputs — using
    // `Utc::now()` would emit a different DTSTAMP on every read while the
    // (input-derived) ETag stayed constant, breaking the ETag⇔body
    // invariant. Resolve deterministically: last-modified → start → a
    // fixed epoch sentinel.
    let dtstamp = updated
        .or(start)
        .unwrap_or_else(|| DateTime::<Utc>::from_timestamp(0, 0).expect("epoch is valid"));
    ev.add_property("DTSTAMP", dtstamp.format("%Y%m%dT%H%M%SZ").to_string());
    if let Some(t) = title {
        ev.summary(t);
    }
    if let Some(s) = start {
        ev.add_property("DTSTART", s.format("%Y%m%dT%H%M%SZ").to_string());
    }
    if let Some(e) = end {
        ev.add_property("DTEND", e.format("%Y%m%dT%H%M%SZ").to_string());
    }
    if let Some(u) = updated {
        ev.add_property("LAST-MODIFIED", u.format("%Y%m%dT%H%M%SZ").to_string());
    }
    if let Some(d) = data.get("description").and_then(|v| v.as_str()) {
        ev.description(d);
    }
    if let Some(loc) = first_location(data) {
        ev.location(&loc);
    }
    let event = ev.done();

    let mut cal = Calendar::new();
    cal.push(event);
    cal.name("Mix");
    Ok(cal.done().to_string())
}

/// Document kind, identity, compatibility fields, and indexed instants.
pub struct ParsedEvent {
    pub kind: &'static str,
    pub uid: Option<String>,
    pub title: Option<String>,
    pub start: Option<DateTime<Utc>>,
    pub end: Option<DateTime<Utc>>,
    pub data: serde_json::Value,
}

/// Extract the master component and retain the complete original document.
pub fn parse_ics(ics: &str) -> anyhow::Result<ParsedEvent> {
    parse_ics_in(ics, None)
}

pub fn validate_item(ics: &str) -> anyhow::Result<()> {
    let document = document::Document::parse(ics)?;
    document.validate_guest_limits()?;
    let zones = Zones::from_document(&document, None);
    model::validate_item(&document, document.master()?, &zones)
}

pub fn validate_duration(duration: &serde_json::Value) -> anyhow::Result<()> {
    if let Some(duration) = duration.as_str() {
        model::duration_span(duration)?;
    } else {
        anyhow::ensure!(duration.is_null(), "expected calendar duration");
    }
    Ok(())
}

pub fn parse_ics_in(ics: &str, calendar_zone: Option<&str>) -> anyhow::Result<ParsedEvent> {
    let document = document::Document::parse(ics)?;
    let master = document.master()?;
    let zones = Zones::from_document(&document, calendar_zone);
    Ok(extract_event(ics, master, Some(&zones)))
}

/// Keep DAV resources that cannot be represented as a single series. Their
/// columns use the old first-component interpretation, including local times.
pub fn parse_dav_ics(ics: &str, calendar_zone: Option<&str>) -> anyhow::Result<ParsedEvent> {
    let document = document::Document::parse(ics)?;
    let component = document.dav_item()?;
    let zones = document
        .master()
        .ok()
        .map(|_| Zones::from_document(&document, calendar_zone));
    Ok(extract_event(ics, component, zones.as_ref()))
}

fn extract_event(ics: &str, master: &document::Component, zones: Option<&Zones>) -> ParsedEvent {
    let kind = model::kind(master);
    let uid = master.value("UID").map(unescape_text);
    let title = master.value("SUMMARY").map(unescape_text);
    let indexed = |name| {
        let time = WrittenTime::property(master.property(name)?)?;
        let instant = match zones {
            Some(zones) => zones.instant(&time, false)?,
            None => jiff::tz::Offset::UTC
                .to_timestamp(time.local())
                .ok()?
                .as_second(),
        };
        DateTime::from_timestamp(instant, 0)
    };
    let start = indexed("DTSTART");
    let end = if master.property("DTEND").is_some() {
        indexed("DTEND")
    } else {
        let duration_end = || {
            let written = WrittenTime::property(master.property("DTSTART")?)?;
            DateTime::from_timestamp(
                zones?.end_after(&written, master.value("DURATION")?, false)?,
                0,
            )
        };
        duration_end()
    };
    let mut data = serde_json::json!({ RAW_ICAL_KEY: ics });
    if let Some(u) = &uid {
        data["uid"] = serde_json::json!(u);
    }
    if let Some(t) = &title {
        data["title"] = serde_json::json!(t);
    }
    if let Some(d) = master.value("DESCRIPTION") {
        data["description"] = serde_json::json!(unescape_text(d));
    }
    ParsedEvent {
        kind,
        uid,
        title,
        start,
        end,
        data,
    }
}

pub fn new_legacy_document(
    raw: &str,
    data: &serde_json::Value,
    calendar_zone: Option<&str>,
) -> anyhow::Result<String> {
    let timezone = data.get("timeZone").and_then(|value| value.as_str());
    let all_day = data
        .get("showWithoutTime")
        .and_then(|value| value.as_bool())
        == Some(true);
    let duration = data.get("duration").filter(|value| !value.is_null());
    if duration.is_none() && timezone.is_none() && !all_day {
        return Ok(raw.to_owned());
    }
    let doc = document::Document::parse(raw)?;
    let component = doc.master()?;
    let zones = Zones::from_document(&doc, timezone.or(calendar_zone));
    let mut edits = Vec::new();
    if let Some(duration) = duration {
        validate_duration(duration)?;
        if component.property("DTEND").is_none() {
            let duration = if all_day {
                model::whole_day_duration(duration.as_str())?
            } else {
                duration.as_str().unwrap_or_default().to_owned()
            };
            edits.push(("DURATION", vec![format!("DURATION:{duration}")]));
        }
    }
    let mut start_date = None;
    for name in ["DTSTART", "DTEND"] {
        let Some(time) = component.property(name).and_then(WrittenTime::property) else {
            continue;
        };
        let local = time.local();
        let template = if all_day {
            WrittenTime::Date(local.date())
        } else if let Some(timezone) = timezone {
            WrittenTime::Local(local, timezone.to_owned())
        } else {
            continue;
        };
        let time = zones
            .instant(&time, false)
            .and_then(|instant| zones.local_at(instant, &template))
            .unwrap_or(template);
        let mut time = WrittenTime::from_json(&time.json())
            .ok_or_else(|| anyhow::anyhow!("invalid calendar zone"))?;
        if let WrittenTime::Date(date) = time {
            if name == "DTSTART" {
                start_date = Some(date);
            } else if start_date == Some(date) {
                model::validate_end(component, &zones)?;
                time = WrittenTime::Date(date.tomorrow()?);
            }
        }
        edits.push((name, vec![time.line(name)]));
    }
    Ok(doc.patch(component, &edits))
}

fn unescape_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n' | 'N') => out.push('\n'),
                Some(escaped @ ('\\' | ';' | ',')) => out.push(escaped),
                Some(other) => {
                    out.push(ch);
                    out.push(other);
                }
                None => out.push(ch),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Patch the master without reserialising the calendar.
pub fn patch_ics(
    raw: &str,
    summary: Option<&str>,
    start: Option<DateTime<Utc>>,
    end: Option<DateTime<Utc>>,
) -> anyhow::Result<String> {
    patch_ics_in(raw, summary, start, end, None)
}

pub fn patch_ics_in(
    raw: &str,
    summary: Option<&str>,
    start: Option<DateTime<Utc>>,
    end: Option<DateTime<Utc>>,
    calendar_zone: Option<&str>,
) -> anyhow::Result<String> {
    let doc = document::Document::parse(raw)?;
    let master = doc.master()?;
    let zones = Zones::from_document(&doc, calendar_zone);
    let mut edits = Vec::new();
    if let Some(summary) = summary {
        check_text(summary)?;
        edits.push(("SUMMARY", vec![format!("SUMMARY:{}", esc_text(summary))]));
    }
    for (name, instant) in [("DTSTART", start), ("DTEND", end)] {
        let Some(instant) = instant else { continue };
        let template = master.property(name).or_else(|| master.property("DTSTART"));
        let value = if let Some(written) = template.and_then(WrittenTime::property) {
            zones
                .local_at(instant.timestamp(), &written)
                .ok_or_else(|| anyhow::anyhow!("cannot edit a time in an unknown calendar zone"))?
        } else {
            utc_time(instant.timestamp())?
        };
        let line = if let Some(template) = template {
            let suffix = template.head.get(template.name.len()..).unwrap_or_default();
            format!("{name}{suffix}:{}", value.ical_value())
        } else {
            value.line(name)
        };
        edits.push((name, vec![line]));
    }
    if end.is_some() && master.property("DURATION").is_some() {
        edits.push(("DURATION", Vec::new()));
    }
    model::preserve_end(master, &zones, &mut edits)?;
    let patched = doc.patch(master, &edits);
    if end.is_some() {
        let updated = document::Document::parse(&patched)?;
        model::validate_end(updated.master()?, &zones)?;
    }
    Ok(patched)
}

pub fn stamp_item_edit(
    previous: &str,
    updated: String,
    now: DateTime<Utc>,
) -> anyhow::Result<String> {
    if previous == updated {
        return Ok(updated);
    }
    let doc = document::Document::parse(&updated)?;
    let master = doc.master()?;
    let status = master.value("STATUS");
    if master.kind == "VJOURNAL"
        || master.kind == "VTODO"
            && status
                != document::Document::parse(previous)?
                    .master()?
                    .value("STATUS")
    {
        let stamp = now.format("%Y%m%dT%H%M%SZ");
        return Ok(doc.patch(
            master,
            &[("LAST-MODIFIED", vec![format!("LAST-MODIFIED:{stamp}")])],
        ));
    }
    Ok(updated)
}

pub fn legacy_text_patch(data: &serde_json::Value) -> serde_json::Value {
    let mut patch = serde_json::json!({});
    for (legacy, field) in [
        ("title", "title"),
        ("description", "text"),
        ("locations", "place"),
    ] {
        if let Some(value) = data.get(legacy) {
            patch[field] = if legacy == "locations" {
                serde_json::json!(first_location(data))
            } else {
                value.clone()
            };
        }
    }
    patch
}

/// Escape iCalendar TEXT values (RFC 5545 §3.3.11): backslash, semicolon,
/// comma, and newline.
fn esc_text(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            ';' => o.push_str("\\;"),
            ',' => o.push_str("\\,"),
            '\n' => o.push_str("\\n"),
            '\r' => {}
            _ => o.push(c),
        }
    }
    o
}

/// Extract a display location from JSCalendar `locations` — a map of
/// id → `{ name, ... }`. Returns the first location's `name`.
fn first_location(data: &serde_json::Value) -> Option<String> {
    data.get("locations")
        .and_then(|v| v.as_object())
        .and_then(|m| m.values().next())
        .and_then(|loc| loc.get("name"))
        .and_then(|n| n.as_str())
        .map(|s| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retired_ical_key_errors_before_raw_or_field_fallback() {
        let expected = format!(
            "retired wire key {RETIRED_ICAL_KEY:?} present: migrate the stored object to {RAW_ICAL_KEY:?}"
        );
        for retired_value in [serde_json::json!("old body"), serde_json::Value::Null] {
            let mut data = serde_json::json!({ "title": "Field fallback" });
            data[RETIRED_ICAL_KEY] = retired_value;
            for current_value in [None, Some("current body")] {
                if let Some(raw) = current_value {
                    data[RAW_ICAL_KEY] = serde_json::json!(raw);
                }
                assert_eq!(raw_ical(&data).unwrap_err().to_string(), expected);
                assert_eq!(
                    event_to_ics("u", Some("Field fallback"), None, None, None, &data)
                        .unwrap_err()
                        .to_string(),
                    expected
                );
            }
        }
    }

    #[test]
    fn emits_valid_vevent() {
        let start = Utc.with_ymd_and_hms(2026, 6, 9, 10, 0, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 6, 9, 11, 0, 0).unwrap();
        let data = serde_json::json!({
            "description": "Sprint sync",
            "locations": { "1": { "name": "Room A" } }
        });
        let ics = event_to_ics(
            "evt-1",
            Some("Standup"),
            Some(start),
            Some(end),
            None,
            &data,
        )
        .unwrap();
        assert!(ics.contains("BEGIN:VCALENDAR"));
        assert!(ics.contains("BEGIN:VEVENT"));
        assert!(ics.contains("UID:evt-1"));
        assert!(ics.contains("SUMMARY:Standup"));
        assert!(ics.contains("DESCRIPTION:Sprint sync"));
        assert!(ics.contains("LOCATION:Room A"));
        assert!(ics.contains("DTSTART:20260609T100000Z"));
        assert!(ics.contains("DTSTAMP:")); // RFC 5545 required
        assert!(ics.contains("END:VCALENDAR"));
    }

    #[test]
    fn parse_extracts_fields_and_stashes_raw() {
        let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:abc-123\r\n\
                   SUMMARY:Lunch\r\nDTSTART:20260609T120000Z\r\nDTEND:20260609T130000Z\r\n\
                   DESCRIPTION:Catch up\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let p = parse_ics(ics).unwrap();
        assert_eq!(p.uid.as_deref(), Some("abc-123"));
        assert_eq!(p.title.as_deref(), Some("Lunch"));
        assert_eq!(p.data["description"], "Catch up");
        // Verbatim body stashed → GET round-trips losslessly.
        assert_eq!(p.data[RAW_ICAL_KEY], ics);
    }

    #[test]
    fn raw_stash_round_trips_through_emit() {
        let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:x\r\nSUMMARY:S\r\n\
                   DTSTART:20260609T120000Z\r\nRRULE:FREQ=WEEKLY\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let p = parse_ics(ics).unwrap();
        // event_to_ics must return the verbatim body (incl. the RRULE the
        // v1 mapper doesn't model), not a re-emitted projection.
        let out = event_to_ics("x", Some("S"), None, None, None, &p.data).unwrap();
        assert_eq!(out, ics);
        assert!(out.contains("RRULE:FREQ=WEEKLY"));
    }

    #[test]
    fn parse_rejects_non_event() {
        assert!(parse_ics("not an ical").is_err());
    }

    #[test]
    fn calendar_refuses_different_uids() {
        let raw = concat!(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:a\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:b\r\nRECURRENCE-ID:20260101T100000Z\r\n",
            "END:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        assert!(parse_ics(raw).is_err());
    }

    #[test]
    fn calendar_patch_keeps_time_form() {
        for (old, new) in [
            (
                "DTSTART;TZID=Australia/Sydney:20260101T100000",
                "DTSTART;TZID=Australia/Sydney:20260701T190000",
            ),
            ("DTSTART;VALUE=DATE:20260101", "DTSTART;VALUE=DATE:20260701"),
        ] {
            let raw = format!(
                "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:x\r\n{old}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            );
            let start = Utc.with_ymd_and_hms(2026, 7, 1, 9, 0, 0).unwrap();
            assert_eq!(
                patch_ics(&raw, None, Some(start), None).unwrap(),
                raw.replace(old, new)
            );
        }
    }

    #[test]
    fn patch_ics_updates_and_preserves() {
        let start = Utc.with_ymd_and_hms(2026, 7, 1, 9, 0, 0).unwrap();
        // SUMMARY is folded across two physical lines; RRULE must survive.
        let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:x\r\n\
                   SUMMARY:Old\r\n  Title\r\nDTSTART:20260615T100000Z\r\nRRULE:FREQ=WEEKLY\r\n\
                   END:VEVENT\r\nEND:VCALENDAR\r\n";
        let out = patch_ics(ics, Some("New, Title"), Some(start), None).unwrap();
        assert!(out.contains("SUMMARY:New\\, Title\r\n")); // updated + escaped comma
        assert!(!out.contains("Old")); // old folded summary gone, no orphan
        assert!(out.contains("DTSTART:20260701T090000Z\r\n")); // start changed
        assert!(out.contains("RRULE:FREQ=WEEKLY\r\n")); // preserved
        assert!(out.contains("UID:x\r\n"));
    }

    #[test]
    fn patch_ics_only_touches_vevent_not_vtimezone() {
        let start = Utc.with_ymd_and_hms(2026, 7, 1, 9, 0, 0).unwrap();
        let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n\
                   BEGIN:VTIMEZONE\r\nTZID:X\r\nBEGIN:STANDARD\r\nDTSTART:19701025T030000\r\n\
                   END:STANDARD\r\nEND:VTIMEZONE\r\n\
                   BEGIN:VEVENT\r\nUID:z\r\nDTSTART:20260615T100000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let out = patch_ics(ics, None, Some(start), None).unwrap();
        assert!(out.contains("DTSTART:19701025T030000\r\n")); // VTIMEZONE untouched
        assert!(out.contains("DTSTART:20260701T090000Z\r\n")); // VEVENT updated
    }

    #[test]
    fn patch_ics_adds_missing_before_end() {
        let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:y\r\n\
                   DTSTART:20260615T100000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let out = patch_ics(ics, Some("Added"), None, None).unwrap();
        assert!(out.contains("SUMMARY:Added\r\n")); // inserted (was absent)
    }
}
