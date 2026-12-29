// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
// Cases adapted from MailCraft crates/ical/src/repeat_tests.rs at
// 93d33b410953a9b64277beb4c0181b31cc4b64a7, copyright 2026 the MailCraft contributors.

use super::*;

fn sec(utc: &str) -> i64 {
    utc.parse::<datetime::DateTime<datetime::Utc>>()
        .unwrap()
        .timestamp()
}

fn event(properties: &str, exceptions: &str) -> Schedule {
    let raw = format!(
        "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:1\r\n{properties}END:VEVENT\r\n{exceptions}END:VCALENDAR\r\n"
    );
    Schedule::read(&raw, Some("Australia/Brisbane")).unwrap()
}

fn keys(result: &Expanded) -> Vec<&str> {
    result
        .occurrences
        .iter()
        .map(|o| o.original_local_start.as_str())
        .collect()
}

#[test]
fn calendar_repeats_skip_short_months_and_non_leap_years() {
    let month = event(
        "DTSTART;VALUE=DATE:20260131\r\nRRULE:FREQ=MONTHLY;COUNT=4\r\n",
        "",
    );
    let result = expand(
        &month,
        sec("2026-01-01T00:00:00Z"),
        sec("2027-01-01T00:00:00Z"),
        10,
    );
    assert_eq!(
        keys(&result),
        ["2026-01-31", "2026-03-31", "2026-05-31", "2026-07-31"]
    );
    let year = event(
        "DTSTART;VALUE=DATE:20240229\r\nRRULE:FREQ=YEARLY;COUNT=3\r\n",
        "",
    );
    let result = expand(
        &year,
        sec("2024-01-01T00:00:00Z"),
        sec("2033-01-01T00:00:00Z"),
        10,
    );
    assert_eq!(keys(&result), ["2024-02-29", "2028-02-29", "2032-02-29"]);
}

#[test]
fn calendar_week_start_and_count_include_excluded_anchor() {
    let schedule = event(
        concat!(
            "DTSTART;VALUE=DATE:20260104\r\n",
            "RRULE:FREQ=WEEKLY;INTERVAL=2;WKST=SU;BYDAY=MO,SU;COUNT=4\r\n",
            "EXDATE;VALUE=DATE:20260104\r\n"
        ),
        "",
    );
    let result = expand(
        &schedule,
        sec("2026-01-01T00:00:00Z"),
        sec("2026-02-01T00:00:00Z"),
        10,
    );
    assert_eq!(keys(&result), ["2026-01-05", "2026-01-18", "2026-01-19"]);
}

#[test]
fn calendar_until_is_inclusive_in_date_and_utc_forms() {
    for (start, until, expected) in [
        ("DTSTART;VALUE=DATE:20260101", "20260102", "2026-01-02"),
        (
            "DTSTART;TZID=Australia/Brisbane:20260101T090000",
            "20260101T230000Z",
            "2026-01-02T09:00:00",
        ),
    ] {
        let schedule = event(
            &format!("{start}\r\nRRULE:FREQ=DAILY;UNTIL={until}\r\n"),
            "",
        );
        let result = expand(
            &schedule,
            sec("2025-12-31T00:00:00Z"),
            sec("2026-02-01T00:00:00Z"),
            10,
        );
        assert_eq!(result.occurrences.len(), 2);
        assert_eq!(result.occurrences[1].original_local_start, expected);
    }
}

#[test]
fn calendar_moved_cancelled_and_added_use_original_identity() {
    let schedule = event(
        concat!(
            "DTSTART:20260101T100000Z\r\nRRULE:FREQ=DAILY;COUNT=3\r\n",
            "RDATE:20260102T100000Z,20260103T100000Z,20260105T100000Z,20260105T100000Z\r\n"
        ),
        concat!(
            "BEGIN:VEVENT\r\nUID:1\r\nRECURRENCE-ID:20260102T100000Z\r\n",
            "DTSTART:20260106T110000Z\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:1\r\nRECURRENCE-ID:20260103T100000Z\r\nSTATUS:CANCELLED\r\nEND:VEVENT\r\n"
        ),
    );
    let result = expand(
        &schedule,
        sec("2026-01-01T00:00:00Z"),
        sec("2026-02-01T00:00:00Z"),
        10,
    );
    assert_eq!(
        keys(&result),
        [
            "2026-01-01T10:00:00",
            "2026-01-05T10:00:00",
            "2026-01-02T10:00:00"
        ]
    );
    assert_eq!(result.occurrences[2].instant, sec("2026-01-06T11:00:00Z"));
}

#[test]
fn calendar_reports_unexpanded_rules_and_truncation() {
    let schedule = event("DTSTART:20260101T100000Z\r\nRRULE:FREQ=SECONDLY\r\n", "");
    let after = sec("2026-01-01T00:00:00Z");
    let before = sec("2026-02-01T00:00:00Z");
    let result = expand(&schedule, after, before, 10);
    assert_eq!(keys(&result), ["2026-01-01T10:00:00"]);
    assert_eq!(result.status, ExpansionStatus::UnsupportedRule);
    let schedule = event("DTSTART:20260101T100000Z\r\nRRULE:FREQ=DAILY\r\n", "");
    let result = expand(&schedule, after, before, 2);
    assert_eq!(result.occurrences.len(), 2);
    assert_eq!(result.status, ExpansionStatus::Limit);
}

#[test]
fn calendar_expansion_bounds_a_far_window_with_count() {
    let schedule = event(
        "DTSTART:20260101T100000Z\r\nRRULE:FREQ=DAILY;COUNT=1000000\r\n",
        "",
    );
    let result = expand(
        &schedule,
        sec("6000-01-01T00:00:00Z"),
        sec("6000-02-01T00:00:00Z"),
        100,
    );
    assert_eq!(result.status, ExpansionStatus::Limit);
    assert!(result.occurrences.is_empty());
}

#[test]
fn calendar_unknown_zone_in_any_schedule_field_is_reported() {
    let before = sec("2026-01-03T00:00:00Z");
    let after = sec("2025-12-31T00:00:00Z");
    let start = "DTSTART:20260101T100000Z\r\nRRULE:FREQ=DAILY;COUNT=2\r\n";
    for property in ["DTEND", "EXDATE", "RDATE"] {
        let schedule = event(
            &format!("{start}{property};TZID=X/Unknown:20260102T100000\r\n"),
            "",
        );
        let expanded = expand(&schedule, after, before, 10);
        assert_eq!(expanded.status, ExpansionStatus::UnknownZone, "{property}");
        assert!(expanded.occurrences.is_empty());
    }
    let schedule = event(
        start,
        concat!(
            "BEGIN:VEVENT\r\nUID:1\r\nRECURRENCE-ID;TZID=X/Unknown:20260102T100000\r\n",
            "STATUS:CANCELLED\r\nEND:VEVENT\r\n"
        ),
    );
    assert_eq!(
        expand(&schedule, after, before, 10).status,
        ExpansionStatus::UnknownZone
    );
}

#[test]
fn calendar_all_day_repeats_on_a_date_without_midnight() {
    let schedule = Schedule::read(
        concat!(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:1\r\nDTSTART;VALUE=DATE:20260905\r\n",
            "RRULE:FREQ=DAILY;COUNT=2\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        ),
        Some("America/Santiago"),
    )
    .unwrap();
    let result = expand(
        &schedule,
        sec("2026-09-06T04:00:00Z"),
        sec("2026-09-07T04:00:00Z"),
        10,
    );
    assert_eq!(keys(&result), ["2026-09-06"]);
    assert_eq!(result.occurrences[0].instant, sec("2026-09-06T04:00:00Z"));
    assert_eq!(result.occurrences[0].end, sec("2026-09-07T03:00:00Z"));
}

#[test]
fn calendar_fold_references_distinguish_the_two_instants() {
    let start = "DTSTART;TZID=Australia/Sydney:20260405T023000\r\n";
    let first = sec("2026-04-04T15:30:00Z");
    let second = sec("2026-04-04T16:30:00Z");
    for (property, exception, expected) in [
        ("EXDATE:20260404T163000Z\r\n", "", vec![first]),
        (
            "RDATE;TZID=Australia/Brisbane:20260405T023000\r\n",
            "",
            vec![first, second],
        ),
        (
            "RDATE:20260404T163000Z\r\n",
            concat!(
                "BEGIN:VEVENT\r\nUID:1\r\nRECURRENCE-ID:20260404T163000Z\r\nSTATUS:CANCELLED\r\nEND:VEVENT\r\n"
            ),
            vec![first],
        ),
    ] {
        let result = expand(
            &event(&format!("{start}{property}"), exception),
            first,
            second + 3600,
            10,
        );
        assert_eq!(
            result
                .occurrences
                .iter()
                .map(|item| item.instant)
                .collect::<Vec<_>>(),
            expected
        );
        if expected.len() == 2 {
            assert_ne!(
                result.occurrences[0].original_local_start,
                result.occurrences[1].original_local_start
            );
        }
    }
}

#[test]
fn calendar_monthly_and_yearly_bysetpos() {
    for (properties, expected) in [
        (
            concat!(
                "DTSTART;VALUE=DATE:20270129\r\n",
                "RRULE:FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1;COUNT=3\r\n"
            ),
            ["2027-01-29", "2027-02-26", "2027-03-31"],
        ),
        (
            concat!(
                "DTSTART;VALUE=DATE:20270228\r\n",
                "RRULE:FREQ=YEARLY;BYMONTH=1,2;BYMONTHDAY=28,29,30;BYSETPOS=-1;COUNT=3\r\n"
            ),
            ["2027-02-28", "2028-02-29", "2029-02-28"],
        ),
    ] {
        let result = expand(
            &event(properties, ""),
            sec("2027-01-01T00:00:00Z"),
            sec("2030-01-01T00:00:00Z"),
            10,
        );
        assert_eq!(keys(&result), expected);
        assert_eq!(result.status, ExpansionStatus::Complete);
    }
}
