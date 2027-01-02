// SPDX-License-Identifier: MIT OR Apache-2.0

// Hand-written after the clients' known forms. No captured mail or MIME headers.
use super::*;
use crate::ical::{self, patch_item};

const FIRST: &str = "DTSTART:20260101T100000Z\r\nDURATION:PT1H\r\n";
const SECOND: &str = "RECURRENCE-ID:20260102T100000Z\r\n";
const ME: &str = "guest@example.org";
const GUEST: &str = "ATTENDEE;CN=\"Lu: Li; Jr\";RSVP=TRUE:MaIlTo:Guest@example.org\r\n";
const OTHER: &str = "ATTENDEE;ROLE=CHAIR:mailto:chair@example.com\r\n";
const HOST: &str = "ORGANIZER;SENT-BY=\"mailto:helper@example.net\":mailto:host@example.org\r\n";
const ALARM: &str = "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT5M\r\nX-LOCAL:a\r\nEND:VALARM\r\n";
const ZONE: &str = concat!(
    "BEGIN:VTIMEZONE\r\nTZID:Eastern Standard Time\r\nX-LIC-LOCATION:Local\r\n",
    "BEGIN:STANDARD\r\nDTSTART:19701101T020000\r\n",
    "TZOFFSETFROM:-0500\r\nTZOFFSETTO:-0500\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n"
);

fn component(body: &str) -> String {
    format!("BEGIN:VEVENT\r\nUID:one\r\n{body}END:VEVENT\r\n")
}

fn calendar(method: &str, items: &str) -> String {
    format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:{method}\r\n{items}END:VCALENDAR\r\n")
}

fn request(body: &str) -> String {
    calendar("REQUEST", &component(body))
}

fn instant(value: &str) -> Option<i64> {
    super::super::zones::utc_seconds(&WrittenTime::from_ical(value, None)?)
}

#[test]
fn google_one_date_without_master() {
    let long = "DESCRIPTION:notes\r\n".to_owned() + &" more notes\r\n".repeat(4000);
    let raw = request(&format!("{SECOND}{FIRST}{OTHER}{GUEST}{long}SUMMARY:Thé\r\n âtre\r\n"));
    let inv = read(&raw, None).unwrap();
    assert_eq!(inv.event.title.as_deref(), Some("Théâtre"));
    assert_eq!(inv.event.guest(&[ME, "chair@example.com"]).unwrap().name.as_deref(), Some("Lu: Li; Jr"));
    assert_eq!(inv.event.original.unwrap().key(), "2026-01-02T10:00:00");
    assert_eq!(inv.last_end, instant("20260101T110000Z"));
    for err in [
        ical::validate_item(&raw).unwrap_err(),
        patch_item(&raw, &serde_json::json!({})).unwrap_err(),
    ] {
        assert_eq!(err.to_string(), "calendar item has no master component");
    }
    let two = calendar("REQUEST", &(component(&format!("{SECOND}{FIRST}"))
        + &component(&format!("RECURRENCE-ID:20260103T100000Z\r\n{FIRST}"))));
    assert_eq!(read(&two, None).unwrap().changes.len(), 1);
}

#[test]
fn exchange_windows_zone_name() {
    let event = component(&format!(
        "{HOST}{GUEST}DTSTART;TZID=Eastern Standard Time:20260101T050000\r\nX-ALT-DESC:{}\r\n",
        "Teams meeting ".repeat(5000)
    ));
    let inv = read(&calendar("REQUEST", &format!("{ZONE}{event}")), None).unwrap();
    assert_eq!(inv.event.start_at, instant("20260101T100000Z"));
    assert_eq!(inv.event.organiser.unwrap().sent_by.as_deref(), Some("helper@example.net"));
}

#[test]
fn apple_all_day_and_directory_address() {
    let raw = request(concat!(
        "ATTENDEE;EMAIL=Guest@example.org:urn:uuid:1234\r\n",
        "DTSTART;VALUE=DATE:20260101\r\nDTEND;VALUE=DATE:20260103\r\n"
    ));
    let inv = read(&raw, Some("UTC")).unwrap();
    assert_eq!(inv.last_end, instant("20260103T000000Z"));
    assert!(inv.event.guest(&[ME]).is_some());
}

#[test]
fn thunderbird_finite_and_open_series() {
    for (rule, end) in [
        ("FREQ=DAILY;COUNT=3", Some("20260103T110000Z")),
        ("FREQ=WEEKLY;UNTIL=20260110T000000Z", Some("20260108T110000Z")),
        ("FREQ=MONTHLY;BYDAY=1TH;COUNT=2", Some("20260205T110000Z")),
        ("FREQ=WEEKLY", None),
    ] {
        let inv = read(&request(&format!("{FIRST}RRULE:{rule}\r\n")), None).unwrap();
        assert!(inv.repeats);
        assert_eq!(inv.last_end, end.and_then(instant));
    }
    let dates = format!(
        "{FIRST}RRULE:FREQ=DAILY;COUNT=3\r\nEXDATE:20260103T100000Z\r\nRDATE:20260105T100000Z\r\n"
    );
    let moved = component(&format!("{SECOND}DTSTART:20260107T120000Z\r\n"));
    let raw = calendar("REQUEST", &(component(&dates) + &moved));
    assert_eq!(read(&raw, None).unwrap().last_end, instant("20260107T130000Z"));
}

#[test]
fn nextcloud_answer_and_sparse_cancel() {
    let raw = calendar("REPLY", &component(&format!(
        "{SECOND}DTSTAMP:20250101T000000Z\r\nSEQUENCE:4\r\nATTENDEE;SCHEDULE-STATUS=2.0;PARTSTAT=ACCEPTED:mailto:{ME}\r\n"
    )));
    let reply = read_reply(&raw).unwrap();
    assert_eq!(reply.guest, ME);
    assert_eq!(reply.answer, Answer::Yes);
    assert_eq!(reply.version.sequence, 4);
    assert_eq!(reply.version.stamp, instant("20250101T000000Z"));
    assert!(reply.original.is_some());
    assert!(read_reply(&raw.replace(SECOND, OTHER)).is_err());
    let cancel = calendar("CANCEL", &component(SECOND));
    assert_eq!(read(&cancel, None).unwrap().method, Method::Cancel);
}

#[test]
fn order_needs_a_later_stamp_to_break_a_tie() {
    let version = |s: &str| read(&request(&format!("{FIRST}{s}")), None).unwrap().event.version;
    let old = version("DTSTAMP:20250101T000000Z\r\n");
    assert_eq!(version("").compare(old), Ordering::Equal);
    assert_eq!(version("DTSTAMP:bad\r\n").compare(old), Ordering::Equal);
    assert_eq!(version("DTSTAMP:20250102T000000Z\r\n").compare(old), Ordering::Greater);
    assert_eq!(old.compare(version("SEQUENCE:1\r\n")), Ordering::Less);
}

#[test]
fn attachments_and_limits() {
    use crate::ical::*;
    let good = request(FIRST);
    for raw in [
        good.replace("VEVENT", "VTODO"),
        good.replace("METHOD:", "METHOD:CANCEL\r\nMETHOD:"),
        good.replace("UID:", "UID:two\r\nUID:"),
        good.replace("REQUEST", "COUNTER"),
        good.replace("END:VEVENT", "END:VTODO"),
        calendar("REQUEST", &(component(FIRST) + &component(SECOND).replace("one", "two"))),
        request(&format!("{FIRST}{}", GUEST.repeat(MAX_GUESTS + 1))),
        request(&format!("{FIRST}{}", ALARM.repeat(MAX_ALARMS + 1))),
        request(&format!("{FIRST}{}", "X-A:1\r\n".repeat(MAX_LINES))),
        request(&format!("{FIRST}X-A:{}\r\n", "a".repeat(MAX_ITEM_BYTES))),
        request(&format!("{FIRST}RDATE:{}\r\n", "20260101,".repeat(MAX_RECURRENCE_DATES))),
        request(&format!("{FIRST}{}", "BEGIN:A\r\nEND:A\r\n".repeat(MAX_COMPONENTS))),
        request(&format!("{FIRST}{}{}", "BEGIN:A\r\n".repeat(7), "END:A\r\n".repeat(7))),
        request("DTSTART:20260101T100000Z\r\nDURATION:P733D\r\n"),
        request("DTSTART:20260101T100000Z\r\nDURATION:secret\r\n"),
        request(&format!("{FIRST}SUMMARY;alt=1;TZID={}:test\r\n", "a".repeat(256))),
    ] {
        let err = read(&raw, None).unwrap_err();
        assert!(!format!("{err:#}").contains("secret"));
    }
}
