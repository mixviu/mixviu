// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2027 Mark Constable <mc@mixviu.ai>

use std::time::Duration;

use super::*;

fn ms(utc: &str) -> i64 {
    utc.parse::<datetime::DateTime<datetime::Utc>>()
        .unwrap()
        .timestamp_millis()
}

fn alarm(lines: &str) -> String {
    format!("BEGIN:VALARM\r\nACTION:DISPLAY\r\n{lines}END:VALARM\r\n")
}

fn file(body: &str) -> String {
    format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{body}END:VCALENDAR\r\n")
}

fn event(lines: &str) -> String {
    format!("BEGIN:VEVENT\r\nUID:1\r\n{lines}END:VEVENT\r\n")
}

fn todo(lines: &str) -> String {
    format!("BEGIN:VTODO\r\nUID:1\r\n{lines}END:VTODO\r\n")
}

fn look(raw: &str, now: &str) -> Alarms {
    let deadline = Instant::now() + Duration::from_secs(60);
    alarms(raw, Some("Australia/Sydney"), ms(now), deadline).unwrap()
}

/// The moments that ring, and the next one.
fn times(raw: &str, now: &str) -> (Vec<i64>, Option<i64>) {
    let found = look(raw, now);
    (found.ringing.iter().map(|r| r.due).collect(), found.next)
}

const MEETING: &str = "DTSTART:20270105T000000Z\r\nDTEND:20270105T010000Z\r\n";

#[test]
fn alarm_counts_from_start_end_or_a_moment() {
    for (trigger, due) in [
        ("TRIGGER:-PT10M\r\n", "2027-01-04T23:50:00Z"),
        ("TRIGGER;RELATED=END:-PT10M\r\n", "2027-01-05T00:50:00Z"),
        (
            "TRIGGER;VALUE=DATE-TIME:20270104T120000Z\r\n",
            "2027-01-04T12:00:00Z",
        ),
        // Due after the event: an hour from its own moment.
        ("TRIGGER;RELATED=END:P1D\r\n", "2027-01-06T01:00:00Z"),
    ] {
        let raw = file(&event(&format!("{MEETING}{}", alarm(trigger))));
        let before = look(&raw, "2027-01-04T00:00:00Z");
        assert!(before.ringing.is_empty(), "{trigger}");
        assert_eq!(before.next, Some(ms(due)), "{trigger}");
        assert_eq!(times(&raw, due), (vec![ms(due)], None), "{trigger}");
        let one = &look(&raw, due).ringing[0];
        assert_eq!(one.instant, Some(ms("2027-01-05T00:00:00Z")));
        assert_eq!(one.end, Some(ms("2027-01-05T01:00:00Z")));
        assert_eq!(one.occurrence, None);
    }
    for trigger in ["TRIGGER:soon\r\n", "TRIGGER:20270104T120000\r\n", ""] {
        let raw = file(&event(&format!("{MEETING}{}", alarm(trigger))));
        assert_eq!(times(&raw, "2027-01-01T00:00:00Z"), (vec![], None));
    }
}

#[test]
fn alarm_stops_an_hour_after_the_event() {
    let raw = file(&event(&format!(
        "{MEETING}{}",
        alarm("TRIGGER:-PT10M\r\nDESCRIPTION:Bring\\, all\r\n")
    )));
    let found = look(&raw, "2027-01-05T01:59:00Z");
    assert_eq!(found.ringing[0].text.as_deref(), Some("Bring, all"));
    assert_eq!(found.until, Some(ms("2027-01-05T02:00:00Z")));
    assert!(!found.limited);
    assert_eq!(times(&raw, "2027-01-05T02:01:00Z"), (vec![], None));
    let long = file(&event(&format!(
        "DTSTART:20270105T000000Z\r\nDTEND:20270109T000000Z\r\n{}",
        alarm("TRIGGER:-PT10M\r\n")
    )));
    assert_eq!(
        times(&long, "2027-01-07T00:00:00Z").0,
        [ms("2027-01-04T23:50:00Z")]
    );
}

#[test]
fn alarm_keeps_the_time_on_the_clock_when_it_changes() {
    // Sydney: back one hour on 4 April 2027, forward on 3 October 2027, both at night.
    for (start, day, hours) in [
        (
            "20270404T090000",
            "2027-04-02T22:00:00Z",
            "2027-04-02T23:00:00Z",
        ),
        (
            "20271003T090000",
            "2027-10-01T23:00:00Z",
            "2027-10-01T22:00:00Z",
        ),
    ] {
        for (trigger, due) in [("-P1D", day), ("-PT24H", hours)] {
            let raw = file(&event(&format!(
                "DTSTART;TZID=Australia/Sydney:{start}\r\nDURATION:PT1H\r\n{}",
                alarm(&format!("TRIGGER:{trigger}\r\n"))
            )));
            assert_eq!(
                times(&raw, "2027-01-01T00:00:00Z").1,
                Some(ms(due)),
                "{start} {trigger}"
            );
        }
    }
    // A daily alarm rings once on each of the days around the change.
    let raw = file(&event(&format!(
        "DTSTART;TZID=Australia/Sydney:20270401T090000\r\nDURATION:PT1H\r\nRRULE:FREQ=DAILY\r\n{}",
        alarm("TRIGGER:-PT10M\r\n")
    )));
    let mut at = "2027-04-02T00:00:00Z".to_owned();
    let mut dues = Vec::new();
    for _ in 0..3 {
        let next = times(&raw, &at).1.unwrap();
        dues.push(next);
        at = datetime::DateTime::from_timestamp_millis(next)
            .unwrap()
            .to_rfc3339();
    }
    assert_eq!(
        dues,
        [
            ms("2027-04-02T21:50:00Z"),
            ms("2027-04-03T22:50:00Z"),
            ms("2027-04-04T22:50:00Z")
        ]
    );
}

#[test]
fn alarm_of_a_whole_day_counts_from_midnight_here() {
    let raw = file(&event(&format!(
        "DTSTART;VALUE=DATE:20270105\r\n{}",
        alarm("TRIGGER:-PT15H\r\n")
    )));
    // Midnight in Sydney is 13:00 UTC the day before.
    let due = ms("2027-01-03T22:00:00Z");
    assert_eq!(times(&raw, "2027-01-01T00:00:00Z").1, Some(due));
    assert_eq!(times(&raw, "2027-01-05T13:59:00Z").0, [due]);
    assert!(times(&raw, "2027-01-05T14:01:00Z").0.is_empty());
}

#[test]
fn alarm_of_a_todo_rings_until_it_is_done() {
    let bell = alarm("TRIGGER:-PT10M\r\n");
    let due = "DUE:20270105T000000Z\r\n";
    let raw = file(&todo(&format!("{due}{bell}")));
    let found = look(&raw, "2027-03-01T00:00:00Z");
    assert_eq!(found.ringing[0].due, ms("2027-01-04T23:50:00Z"));
    assert_eq!(found.until, None);
    for state in ["COMPLETED", "CANCELLED"] {
        let raw = file(&todo(&format!("{due}STATUS:{state}\r\n{bell}")));
        assert_eq!(times(&raw, "2027-01-01T00:00:00Z"), (vec![], None));
        assert_eq!(times(&raw, "2027-03-01T00:00:00Z"), (vec![], None));
    }
    // No date: only an alarm at a moment can ring.
    let raw = file(&todo(&bell));
    assert_eq!(times(&raw, "2027-03-01T00:00:00Z"), (vec![], None));
    let raw = file(&todo(&alarm(
        "TRIGGER;VALUE=DATE-TIME:20270104T120000Z\r\n",
    )));
    let found = look(&raw, "2027-03-01T00:00:00Z");
    assert_eq!(found.ringing[0].due, ms("2027-01-04T12:00:00Z"));
    assert_eq!(found.ringing[0].start, None);
    // The end of a to-do is its DUE.
    let raw = file(&todo(&format!(
        "DTSTART:20270103T000000Z\r\n{due}{}",
        alarm("TRIGGER;RELATED=END:-PT10M\r\n")
    )));
    assert_eq!(
        times(&raw, "2027-01-01T00:00:00Z").1,
        Some(ms("2027-01-04T23:50:00Z"))
    );
}

#[test]
fn alarm_of_a_repeated_todo_rings_for_its_open_date() {
    let series = |more: &str| {
        file(&format!(
            "{}{more}",
            todo(&format!(
                "DUE:20270105T000000Z\r\nRRULE:FREQ=DAILY;COUNT=3\r\n{}",
                alarm("TRIGGER:-PT10M\r\n")
            ))
        ))
    };
    let found = look(&series(""), "2027-02-01T00:00:00Z");
    assert_eq!(found.ringing.len(), 1);
    assert_eq!(found.ringing[0].due, ms("2027-01-04T23:50:00Z"));
    assert_eq!(
        found.ringing[0].occurrence.as_deref(),
        Some("2027-01-05T00:00:00")
    );
    let done = |day: &str| {
        todo(&format!(
            "RECURRENCE-ID:202701{day}T000000Z\r\nDUE:202701{day}T000000Z\r\nSTATUS:COMPLETED\r\n"
        ))
    };
    let one = look(&series(&done("05")), "2027-02-01T00:00:00Z");
    assert_eq!(one.ringing.len(), 1);
    assert_eq!(one.ringing[0].due, ms("2027-01-05T23:50:00Z"));
    let all = series(&[done("05"), done("06"), done("07")].concat());
    assert_eq!(times(&all, "2027-02-01T00:00:00Z"), (vec![], None));
}

#[test]
fn alarm_of_a_todo_without_usable_dates_uses_the_written_one() {
    let bell = alarm("TRIGGER:-P1D\r\n");
    let lost = "DUE;TZID=Nowhere/Lost:20270105T000000\r\n";
    let found = look(
        &file(&todo(&format!("{lost}{bell}"))),
        "2027-01-04T00:00:00Z",
    );
    assert_eq!(found.ringing[0].due, ms("2027-01-04T00:00:00Z"));
    assert!(found.limited);
    let lost = "DTSTART;TZID=Nowhere/Lost:20270105T000000\r\n";
    let found = look(
        &file(&event(&format!("{lost}{bell}"))),
        "2027-01-04T00:00:00Z",
    );
    assert!(found.ringing.is_empty() && found.next.is_none() && found.limited);
}

fn daily(from: &str, more: &str, others: &str) -> String {
    file(&format!(
        "{}{others}",
        event(&format!(
            "DTSTART:{from}T000000Z\r\nDTEND:{from}T010000Z\r\nRRULE:FREQ=DAILY\r\n{more}"
        ))
    ))
}

#[test]
fn alarm_of_an_old_series_has_a_next() {
    let raw = daily("20150101", &alarm("TRIGGER:-PT10M\r\n"), "");
    let found = look(&raw, "2027-01-05T00:00:00Z");
    assert_eq!(found.ringing.len(), 1);
    assert_eq!(found.ringing[0].due, ms("2027-01-04T23:50:00Z"));
    assert_eq!(
        found.ringing[0].occurrence.as_deref(),
        Some("2027-01-05T00:00:00")
    );
    assert_eq!(found.next, Some(ms("2027-01-05T23:50:00Z")));
    assert!(!found.limited);

    let key = &found.ringing[0].alarm;
    let now = ms("2027-01-05T00:00:00Z");
    let seen = acknowledge(&raw, None, key, found.ringing[0].due, now)
        .unwrap()
        .unwrap();
    assert_eq!(
        times(&seen, "2027-01-05T00:00:01Z"),
        (vec![], Some(ms("2027-01-05T23:50:00Z")))
    );
    assert_eq!(
        times(&seen, "2027-01-05T23:50:00Z").0,
        [ms("2027-01-05T23:50:00Z")]
    );
}

#[test]
fn alarm_far_from_its_date_and_rare_dates_are_found() {
    // Two alarms far apart: the early one of a later date comes first.
    let bells = [alarm("TRIGGER:-P30D\r\n"), alarm("TRIGGER:PT0S\r\n")].concat();
    let raw = file(&event(&format!(
        "DTSTART:20270201T000000Z\r\nRRULE:FREQ=WEEKLY\r\n{bells}"
    )));
    let found = look(&raw, "2027-02-02T00:00:00Z");
    assert_eq!(found.next, Some(ms("2027-02-06T00:00:00Z")));
    assert_eq!(found.ringing.len(), 4);
    // 29 February, four years from one to the next.
    let raw = file(&event(&format!(
        "DTSTART:20240229T000000Z\r\nRRULE:FREQ=YEARLY\r\n{}",
        alarm("TRIGGER:-PT10M\r\n")
    )));
    let found = look(&raw, "2024-03-01T12:00:00Z");
    assert_eq!(found.next, Some(ms("2028-02-28T23:50:00Z")));
    // A series that is over has none.
    let raw = file(&event(&format!(
        "DTSTART:20240229T000000Z\r\nRRULE:FREQ=DAILY;UNTIL=20240310T000000Z\r\n{}",
        alarm("TRIGGER:-PT10M\r\n")
    )));
    let found = look(&raw, "2024-03-11T12:00:00Z");
    assert!(found.next.is_none() && found.ringing.is_empty() && !found.limited);
}

#[test]
fn alarm_of_a_changed_date_is_its_own() {
    let bell = alarm("TRIGGER:-PT10M\r\n");
    let changed = |more: &str| {
        event(&format!(
            "RECURRENCE-ID:20270106T000000Z\r\nDTSTART:20270106T050000Z\r\nDURATION:PT1H\r\n{more}"
        ))
    };
    let now = "2027-01-05T12:00:00Z";
    let moved = daily("20270104", &bell, &changed(&alarm("TRIGGER:-PT30M\r\n")));
    assert_eq!(times(&moved, now).1, Some(ms("2027-01-06T04:30:00Z")));
    let found = look(&moved, "2027-01-06T05:00:00Z");
    assert_eq!(found.ringing.len(), 1);
    assert_eq!(
        found.ringing[0].occurrence.as_deref(),
        Some("2027-01-06T00:00:00")
    );
    let day_after = Some(ms("2027-01-06T23:50:00Z"));
    let silent = daily("20270104", &bell, &changed(""));
    assert_eq!(times(&silent, now).1, day_after);
    let cancelled = daily(
        "20270104",
        &bell,
        &changed(&format!("STATUS:CANCELLED\r\n{bell}")),
    );
    assert_eq!(times(&cancelled, now).1, day_after);
    let excluded = daily(
        "20270104",
        &format!("EXDATE:20270106T000000Z\r\n{bell}"),
        "",
    );
    assert_eq!(times(&excluded, now).1, day_after);
    let off = daily("20270104", &format!("STATUS:CANCELLED\r\n{bell}"), "");
    assert_eq!(times(&off, now), (vec![], None));
}

#[test]
fn alarm_by_mail_never_rings() {
    for (action, rings) in [("EMAIL", 0), ("PROCEDURE", 0), ("audio", 1)] {
        let raw = file(&event(&format!(
            "{MEETING}{}",
            alarm("TRIGGER:-PT10M\r\n").replace("DISPLAY", action)
        )));
        assert_eq!(
            look(&raw, "2027-01-05T00:00:00Z").ringing.len(),
            rings,
            "{action}"
        );
    }
}

#[test]
fn alarm_seen_in_thunderbird_is_seen() {
    for (seen, rings) in [("20270104T235000Z", 0), ("20270104T234959Z", 1)] {
        let raw = file(&event(&format!(
            "{MEETING}X-MOZ-LASTACK:{seen}\r\n{}",
            alarm("TRIGGER:-PT10M\r\n")
        )));
        assert_eq!(look(&raw, "2027-01-05T00:00:00Z").ringing.len(), rings);
        // The mark of a series counts for a date changed since.
        let bell = alarm("TRIGGER:-PT10M\r\n");
        let moved = event(&format!(
            "RECURRENCE-ID:20270105T000000Z\r\nDTSTART:20270105T000000Z\r\n{bell}"
        ));
        let raw = daily(
            "20270104",
            &format!("X-MOZ-LASTACK:{seen}\r\n{bell}"),
            &moved,
        );
        assert_eq!(look(&raw, "2027-01-05T00:00:00Z").ringing.len(), rings);
    }
}

#[test]
fn alarm_before_a_due_date_uses_its_clock() {
    // Sydney puts the clock back on 4 April 2027, between alarm and due date.
    let raw = file(&todo(&format!(
        "DTSTART:20270401T000000Z\r\nDUE;TZID=Australia/Sydney:20270404T090000\r\n{}",
        alarm("TRIGGER;RELATED=END:-P1D\r\n")
    )));
    let due = ms("2027-04-02T22:00:00Z");
    assert_eq!(times(&raw, "2027-04-01T12:00:00Z"), (vec![], Some(due)));
}

#[test]
fn alarm_written_twice_rings_once() {
    let bell = alarm("TRIGGER:-PT10M\r\n");
    let raw = file(&event(&format!("{MEETING}{bell}{bell}")));
    assert_eq!(look(&raw, "2027-01-05T00:00:00Z").ringing.len(), 1);
}

#[test]
fn fixed_alarm_copied_from_a_declined_series_rings_once_and_stays_seen() {
    let bell = alarm("TRIGGER;VALUE=DATE-TIME:20270106T000000Z\r\n");
    let host = "ORGANIZER:mailto:host@example.org\r\n";
    let main = event(&format!(
        "{MEETING}{host}RRULE:FREQ=DAILY;COUNT=3\r\nATTENDEE;PARTSTAT=DECLINED:mailto:me@example.org\r\n{bell}"
    ));
    let date = |day| {
        event(&format!(
            "RECURRENCE-ID:2027010{day}T000000Z\r\nDTSTART:2027010{day}T000000Z\r\n\
         ATTENDEE;PARTSTAT=ACCEPTED:mailto:me@example.org\r\n{bell}"
        ))
    };
    let raw = file(&format!("{main}{}{}", date(6), date(7)));
    let now = ms("2027-01-06T00:00:00Z");
    let read = |raw| {
        let participation = ParticipationByItem::read(raw, |_| {
            Ok(std::collections::HashMap::from([(
                "me@example.org".into(),
                0,
            )]))
        })
        .unwrap();
        alarms_for(
            raw,
            None,
            &participation,
            now,
            Instant::now() + Duration::from_secs(10),
        )
        .unwrap()
    };
    let found = read(&raw);
    assert_eq!(found.ringing.len(), 1);
    let ring = &found.ringing[0];
    let marked = acknowledge(&raw, None, &ring.alarm, ring.due, now)
        .unwrap()
        .unwrap();
    assert!(read(&marked).ringing.is_empty());
}

#[test]
fn alarm_says_when_the_time_ran_out() {
    let raw = daily("20270104", &alarm("TRIGGER:-PT10M\r\n"), "");
    let now = ms("2027-01-10T00:00:00Z");
    let late = alarms(&raw, None, now, Instant::now()).unwrap();
    assert!(late.timed_out && late.limited);
    assert!(!look(&raw, "2027-01-10T00:00:00Z").timed_out);
}

#[test]
fn alarm_at_a_moment_rings_once_for_a_series() {
    let bell = alarm("TRIGGER;VALUE=DATE-TIME:20270105T120000Z\r\n");
    // Another client copied the alarm into a changed date.
    let copy = event(&format!(
        "RECURRENCE-ID:20270106T000000Z\r\nDTSTART:20270106T050000Z\r\n{bell}"
    ));
    let raw = daily("20270104", &bell, &copy);
    let due = ms("2027-01-05T12:00:00Z");
    assert_eq!(times(&raw, "2027-01-01T00:00:00Z").1, Some(due));
    let found = look(&raw, "2027-01-05T12:30:00Z");
    assert_eq!(found.ringing.len(), 1);
    // It belongs to none of the dates.
    let one = &found.ringing[0];
    assert_eq!((&one.occurrence, &one.start), (&None, &None));
    assert_eq!((one.instant, one.end), (None, None));
    assert_eq!(found.until, Some(ms("2027-01-05T13:00:00Z")));
    assert_eq!(times(&raw, "2027-01-05T13:00:00Z"), (vec![], None));
}

#[test]
fn alarm_acknowledged_changes_one_line() {
    let first = concat!(
        "BEGIN:VALARM\nACTION:DISPLAY\nTRIGGER:-PT10M\nX-NOTE:a line that an\n",
        " other client folded\nEND:VALARM\n"
    );
    let raw = file(&event(&format!(
        "{MEETING}{first}{}",
        alarm("TRIGGER:-PT5M\r\n")
    )));
    let now = ms("2027-01-05T00:00:00.250Z");
    let found = look(&raw, "2027-01-05T00:00:00.250Z");
    assert_eq!(found.ringing.len(), 2);
    let one = &found.ringing[1];
    assert_eq!(one.due, ms("2027-01-04T23:50:00Z"));
    let seen = acknowledge(&raw, None, &one.alarm, one.due, now)
        .unwrap()
        .unwrap();
    assert_eq!(
        seen,
        raw.replace(
            "folded\nEND",
            "folded\nACKNOWLEDGED:20270105T000000Z\r\nEND"
        )
    );
    let left = look(&seen, "2027-01-05T00:00:02Z");
    assert_eq!(left.ringing.len(), 1);
    assert_eq!(left.ringing[0].alarm, found.ringing[0].alarm);
    // The key holds, and the mark never goes back.
    let earlier = acknowledge(&seen, None, &one.alarm, one.due, one.due).unwrap();
    assert_eq!(earlier.as_deref(), Some(seen.as_str()));
    let later = acknowledge(&seen, None, &one.alarm, one.due, now + 60_000).unwrap();
    assert!(later.unwrap().contains("ACKNOWLEDGED:20270105T000100Z\r\n"));
    assert_eq!(acknowledge(&raw, None, "/none", 0, now).unwrap(), None);
}

#[test]
fn alarm_due_a_second_later_still_rings() {
    let raw = file(&event(&format!(
        "{MEETING}{}{}",
        alarm("UID:bell\r\nTRIGGER:-PT10M\r\n"),
        alarm("UID:bell\r\nTRIGGER:-PT9M59S\r\n")
    )));
    let now = "2027-01-04T23:50:00.250Z";
    let found = look(&raw, now);
    let one = &found.ringing[0];
    assert_eq!(found.ringing.len(), 1);
    let seen = acknowledge(&raw, None, &one.alarm, one.due, ms(now)).unwrap();
    let left = times(&seen.unwrap(), "2027-01-04T23:50:01Z");
    assert_eq!(left.0, [ms("2027-01-04T23:50:01Z")]);
}

#[test]
fn alarm_with_a_uid_keeps_its_key_when_it_changes() {
    let key = |lines: &str| {
        let raw = file(&event(&format!("{MEETING}{}", alarm(lines))));
        look(&raw, "2027-01-05T00:30:00Z").ringing[0].alarm.clone()
    };
    assert_eq!(
        key("UID:bell\r\nTRIGGER:-PT10M\r\n"),
        key("UID:bell\r\nTRIGGER:-PT5M\r\n")
    );
    assert_ne!(key("TRIGGER:-PT10M\r\n"), key("TRIGGER:-PT5M\r\n"));
}
