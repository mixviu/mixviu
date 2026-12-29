// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
// Time zone cases adapted from MailCraft crates/ical/src/zone_tests.rs
// at 93d33b410953a9b64277beb4c0181b31cc4b64a7, copyright 2026 the MailCraft contributors.

use super::super::{item_model_in, parse_ics_in};
use super::*;

fn instant(value: &str) -> i64 {
    value.parse::<Timestamp>().unwrap().as_second()
}

fn event(start: &str, zones: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\n{zones}BEGIN:VEVENT\r\nUID:event\r\n{start}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

#[test]
fn calendar_zone_gaps_and_folds() {
    for (zone, local, utc, gap) in [
        (
            "Australia/Sydney",
            "20261004T023000",
            "2026-10-03T16:30:00Z",
            true,
        ),
        (
            "Australia/Sydney",
            "20260405T023000",
            "2026-04-04T15:30:00Z",
            false,
        ),
        (
            "Australia/Lord_Howe",
            "20261004T021500",
            "2026-10-03T15:45:00Z",
            true,
        ),
        (
            "Australia/Lord_Howe",
            "20260405T014500",
            "2026-04-04T14:45:00Z",
            false,
        ),
        (
            "Australia/Brisbane",
            "20260115T090000",
            "2026-01-14T23:00:00Z",
            false,
        ),
        (
            "Australia/Sydney",
            "20260115T090000",
            "2026-01-14T22:00:00Z",
            false,
        ),
    ] {
        let raw = event(&format!("DTSTART;TZID={zone}:{local}"), "");
        let start = parse_ics_in(&raw, None).unwrap().start.unwrap();
        assert_eq!(start.timestamp(), instant(utc), "{zone} {local}");
        let zones = Zones::from_ics(&raw, None).unwrap();
        let time = WrittenTime::from_ical(local, Some(zone)).unwrap();
        assert_eq!(zones.instant(&time, true), (!gap).then(|| instant(utc)));
    }
}

#[test]
fn calendar_file_zone_precedes_the_named_zone() {
    let zones = concat!(
        "BEGIN:VTIMEZONE\r\nTZID:Australia/Brisbane\r\n",
        "BEGIN:STANDARD\r\nDTSTART:20000402T030000\r\n",
        "TZOFFSETFROM:+1130\r\nTZOFFSETTO:+1100\r\nRRULE:FREQ=YEARLY;BYMONTH=4;BYDAY=1SU\r\nEND:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\nDTSTART:20001001T020000\r\n",
        "TZOFFSETFROM:+1100\r\nTZOFFSETTO:+1130\r\nRRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=1SU\r\nEND:DAYLIGHT\r\n",
        "END:VTIMEZONE\r\n"
    );
    let raw = event("DTSTART;TZID=Australia/Brisbane:20260115T090000", zones);
    assert_eq!(
        parse_ics_in(&raw, None).unwrap().start.unwrap().timestamp(),
        instant("2026-01-14T21:30:00Z")
    );
}

#[test]
fn calendar_file_zone_falls_back_to_iana_only_when_unusable() {
    for (suffix, utc) in [
        (";WKST=SU", "2026-01-14T20:00:00Z"),
        (";BYHOUR=2", "2026-01-14T22:00:00Z"),
    ] {
        let definition = format!(
            concat!(
                "BEGIN:VTIMEZONE\r\nTZID:Australia/Sydney\r\nBEGIN:STANDARD\r\n",
                "DTSTART:20000101T000000\r\nTZOFFSETFROM:+1300\r\nTZOFFSETTO:+1300\r\n",
                "RRULE:FREQ=YEARLY{}\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n"
            ),
            suffix
        );
        let raw = event("DTSTART;TZID=Australia/Sydney:20260115T090000", &definition);
        assert_eq!(
            parse_ics_in(&raw, None).unwrap().start.unwrap().timestamp(),
            instant(utc)
        );
    }
}

#[test]
fn calendar_date_written_form_survives_two_zones_and_unknown_tzid() {
    let raw = event("DTSTART;VALUE=DATE:20260115", "");
    for (zone, utc) in [
        ("Australia/Brisbane", "2026-01-14T14:00:00Z"),
        ("Australia/Sydney", "2026-01-14T13:00:00Z"),
    ] {
        assert_eq!(
            parse_ics_in(&raw, Some(zone))
                .unwrap()
                .start
                .unwrap()
                .timestamp(),
            instant(utc)
        );
        assert_eq!(
            item_model_in(&raw, Some(zone)).unwrap()["start"]["date"],
            "2026-01-15"
        );
    }
    let raw = event("DTSTART;TZID=Unknown/Place:20260115T090000", "");
    let parsed = parse_ics_in(&raw, None).unwrap();
    assert!(parsed.start.is_none());
    assert_eq!(parsed.data[super::super::RAW_ICAL_KEY], raw);
    let model = item_model_in(&raw, None).unwrap();
    assert_eq!(model["start"]["zone"], "Unknown/Place");
    assert_eq!(model["start"]["unknownZone"], true);
}
