// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

const HOST: &str = "ORGANIZER:mailto:host@example.org\r\n";
const ME: &str = "guest@example.org";
const START: &str = "DTSTART:20300101T100000Z\r\n";
const DATE: &str = "RECURRENCE-ID:20300102T100000Z\r\n";

fn mail(extra: &str) -> Summary {
    let raw = format!(
        "Content-Type: text/calendar\r\n\r\nBEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\n\
         BEGIN:VEVENT\r\nUID:one\r\n{START}{HOST}ATTENDEE:mailto:{ME}\r\n{extra}\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    let parsed = mail_parser::MessageParser::default().parse(&raw).unwrap();
    let mut incoming = read(&parsed, || None).unwrap();
    incoming.summary.me = Some(ME.into());
    incoming.summary
}

fn calendar(host: &str, fields: &str) -> Events {
    let raw = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:one\r\n{START}{host}{fields}\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    let event = itip::stored(&raw, None).unwrap();
    let held = Held {
        id: "event".into(),
        calendar: "calendar".into(),
        event,
    };
    HashMap::from([("one".into(), Some(held))])
}

fn check(mail: &Summary, events: &Events, expected: &str) {
    let (actual, event) = state(mail, events, &[ME.into()], 1);
    assert_eq!(actual, expected);
    if expected == "view" || expected == "ask" {
        assert!(event.is_null());
    } else {
        assert_eq!(event["id"], "event");
        assert_eq!(event["calendarId"], "calendar");
    }
}

#[test]
fn request_for_me() {
    check(&mail(""), &Events::new(), "ask");
}

#[test]
fn absent_without_an_open_request() {
    let mut invite = mail("");
    for method in ["PUBLISH", "CANCEL", "REPLY"] {
        invite.method = method.into();
        check(&invite, &Events::new(), "view");
    }
    invite.method = "REQUEST".into();
    invite.end = Some(1);
    check(&invite, &Events::new(), "view");
    invite.end = Some(2);
    invite.me = None;
    check(&invite, &Events::new(), "view");
}

#[test]
fn conflicting_or_uncertain_ownership() {
    let invite = mail("");
    for host in [
        "",
        "ORGANIZER:mailto:other@example.org\r\n",
        "ORGANIZER:mailto:guest@example.org\r\n",
    ] {
        check(&invite, &calendar(host, ""), "view");
    }
    check(&invite, &HashMap::from([("one".into(), None)]), "view");
    let events = calendar(HOST, "");
    assert_eq!(
        state(&invite, &events, &["host@example.org".into()], 1).0,
        "view"
    );
}

#[test]
fn old_versions() {
    let events = calendar(HOST, "SEQUENCE:1\r\nDTSTAMP:20260102T000000Z\r\n");
    check(&mail(""), &events, "old");
    check(
        &mail("SEQUENCE:1\r\nDTSTAMP:20260101T000000Z\r\n"),
        &events,
        "old",
    );
    check(&mail("SEQUENCE:1\r\n"), &events, "added");
}

#[test]
fn cancelled_series_or_one_date() {
    check(
        &mail(""),
        &calendar(HOST, "STATUS:CANCELLED\r\n"),
        "cancelled",
    );
    let dates = calendar(
        HOST,
        &format!(
            "RRULE:FREQ=DAILY;COUNT=3\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:one\r\n\
             {DATE}STATUS:CANCELLED\r\n"
        ),
    );
    check(&mail(DATE), &dates, "cancelled");
    check(&mail(""), &dates, "added");
}

#[test]
fn guest_answers_include_aliases() {
    for (partstat, expected) in [
        ("ACCEPTED", "yes"),
        ("TENTATIVE", "maybe"),
        ("DECLINED", "no"),
    ] {
        let guests = format!("ATTENDEE;PARTSTAT={partstat}:mailto:{ME}\r\n");
        let events = calendar(HOST, &guests);
        check(&mail(""), &events, expected);
        let addresses = ["primary@example.org".into(), ME.into()];
        assert_eq!(
            state(&mail(""), &events, &addresses, 1).1["answer"],
            expected
        );
    }
}

#[test]
fn held_without_answer() {
    for line in [
        "",
        "ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:guest@example.org\r\n",
    ] {
        check(&mail(""), &calendar(HOST, line), "added");
    }
}

#[test]
fn repeat_expiry_requires_complete_expansion() {
    let past = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:one\r\n\
        DTSTART:20000101T100000Z\r\nRRULE:FREQ=DAILY;COUNT=2\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let end = last_end(past, None, itip::End::Repeats).unwrap();
    assert!(end <= datetime::Utc::now().timestamp());
    let future = mail("RRULE:FREQ=DAILY;COUNT=3\r\n");
    assert_eq!(future.end.unwrap() - mail("").end.unwrap(), 2 * 86400);
    assert!(mail("RRULE:FREQ=DAILY\r\n").end.is_none());
}
