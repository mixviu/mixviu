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
const ALARM: &str =
    "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT5M\r\nX-LOCAL:a\r\nEND:VALARM\r\n";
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
    let raw = request(&format!(
        "{SECOND}{FIRST}{OTHER}{GUEST}{long}SUMMARY:Thé\r\n âtre\r\n"
    ));
    let inv = read(&raw, None).unwrap();
    assert_eq!(item(&raw, None).unwrap()["title"], "Théâtre");
    let saved = prepare(&raw, None).unwrap();
    let held = stored(&saved, None).unwrap();
    assert_eq!(held.dates[KEY].guest(&[ME]).unwrap().address, ME);
    assert_eq!(inv.event.title.as_deref(), Some("Théâtre"));
    assert_eq!(
        inv.event
            .guest(&[ME, "chair@example.com"])
            .unwrap()
            .name
            .as_deref(),
        Some("Lu: Li; Jr")
    );
    assert_eq!(inv.event.original.unwrap().key(), "2026-01-02T10:00:00");
    assert_eq!(inv.last_end, End::At(instant("20260101T110000Z").unwrap()));
    for err in [
        ical::validate_item(&raw).unwrap_err(),
        patch_item(&raw, &serde_json::json!({})).unwrap_err(),
    ] {
        assert_eq!(err.to_string(), "calendar item has no master component");
    }
    let two = calendar(
        "REQUEST",
        &(component(&format!("{SECOND}{FIRST}"))
            + &component(&format!("RECURRENCE-ID:20260103T100000Z\r\n{FIRST}"))),
    );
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
    assert_eq!(
        inv.event.organiser.unwrap().sent_by.as_deref(),
        Some("helper@example.net")
    );
}

#[test]
fn apple_all_day_and_directory_address() {
    let raw = request(concat!(
        "ATTENDEE;EMAIL=Guest@example.org:urn:uuid:1234\r\n",
        "DTSTART;VALUE=DATE:20260101\r\nDTEND;VALUE=DATE:20260103\r\n"
    ));
    let inv = read(&raw, Some("UTC")).unwrap();
    assert_eq!(inv.last_end, End::At(instant("20260103T000000Z").unwrap()));
    assert!(inv.event.guest(&[ME]).is_some());
    let mail = raw.replace("BEGIN:VEVENT\r\n", &format!("BEGIN:VEVENT\r\n{HOST}"));
    let saved = prepare(&mail, Some((ME, Answer::Yes))).unwrap();
    let out = reply(&saved, ME, None, Some("UTC"), 0).unwrap();
    assert!(!out.contains("EMAIL="));
    assert_eq!(read_reply(&out).unwrap().guest, ME);
}

#[test]
fn thunderbird_finite_and_open_series() {
    for rule in [
        "FREQ=DAILY;COUNT=3",
        "FREQ=WEEKLY;UNTIL=20260110T000000Z",
        "FREQ=MONTHLY;BYDAY=1TH;COUNT=2",
        "FREQ=WEEKLY",
        "FREQ=YEARLY;COUNT=1000000",
    ] {
        let raw = request(&format!("{FIRST}RRULE:{rule}\r\n"));
        let inv = read(&raw, None).unwrap();
        assert!(inv.repeats);
        assert_eq!(inv.last_end, End::Repeats);
        let schedule = Schedule::read(&raw, None).unwrap();
        assert_eq!(schedule.rule.as_deref(), Some(rule));
    }
}

#[test]
fn explicit_dates_have_an_end_without_expansion() {
    let dates = format!(
        "{FIRST}RDATE:20260102T100000Z,20260105T100000Z,20260109T100000Z\r\nEXDATE:20260109T100000Z\r\n"
    );
    let inv = read(&request(&dates), None).unwrap();
    assert!(inv.repeats);
    assert_eq!(inv.last_end, End::At(instant("20260105T110000Z").unwrap()));
    let moved = component(&format!("{SECOND}DTSTART:20260107T120000Z\r\n"));
    let raw = calendar("REQUEST", &(component(&dates) + &moved));
    assert_eq!(
        read(&raw, None).unwrap().last_end,
        End::At(instant("20260107T130000Z").unwrap())
    );
    let unknown = request("DTSTART;TZID=Unknown/Zone:20260101T100000\r\n");
    assert_eq!(read(&unknown, None).unwrap().last_end, End::Unknown);
}

#[test]
fn nextcloud_answer_and_sparse_cancel() {
    let raw = calendar(
        "REPLY",
        &component(&format!(
            "{SECOND}DTSTAMP:20250101T000000Z\r\nSEQUENCE:4\r\nATTENDEE;SCHEDULE-STATUS=2.0;PARTSTAT=ACCEPTED:mailto:{ME}\r\n"
        )),
    );
    let reply = read_reply(&raw).unwrap();
    assert_eq!(reply.guest, ME);
    assert_eq!(reply.answer, Answer::Yes);
    assert_eq!(reply.version.sequence, 4);
    assert_eq!(reply.version.stamp, instant("20250101T000000Z"));
    assert!(reply.original.is_some());
    assert!(read_reply(&raw.replace(SECOND, OTHER)).is_err());
    let cancel = calendar("CANCEL", &component(SECOND));
    assert_eq!(read(&cancel, None).unwrap().method, Method::Cancel);
    assert_eq!(read(&cancel, None).unwrap().last_end, End::Unknown);
}

#[test]
fn order_needs_a_later_stamp_to_break_a_tie() {
    let version = |s: &str| {
        read(&request(&format!("{FIRST}{s}")), None)
            .unwrap()
            .event
            .version
    };
    let old = version("DTSTAMP:20250101T000000Z\r\n");
    assert_eq!(version("").compare(old), Ordering::Equal);
    assert_eq!(version("DTSTAMP:bad\r\n").compare(old), Ordering::Equal);
    assert_eq!(
        version("DTSTAMP:20250102T000000Z\r\n").compare(old),
        Ordering::Greater
    );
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
        good.replace("BEGIN:VEVENT", "UID:two\r\nBEGIN:VEVENT"),
        good.replace("REQUEST", "COUNTER"),
        good.replace("END:VEVENT", "END:VTODO"),
        calendar(
            "REQUEST",
            &(component(FIRST) + &component(SECOND).replace("one", "two")),
        ),
        request(&format!("{FIRST}{}", GUEST.repeat(MAX_GUESTS + 1))),
        request(&format!("{FIRST}{}", ALARM.repeat(MAX_ALARMS + 1))),
        request(&format!("{FIRST}{}", "X-A:1\r\n".repeat(MAX_LINES))),
        request(&format!("{FIRST}X-A:{}\r\n", "a".repeat(MAX_ITEM_BYTES))),
        request(&format!(
            "{FIRST}RDATE:{}\r\n",
            "20260101,".repeat(MAX_RECURRENCE_DATES)
        )),
        request(&format!(
            "{FIRST}{}",
            "BEGIN:A\r\nEND:A\r\n".repeat(MAX_COMPONENTS)
        )),
        request(&format!(
            "{FIRST}{}{}",
            "BEGIN:A\r\n".repeat(7),
            "END:A\r\n".repeat(7)
        )),
        request("DTSTART:20260101T100000Z\r\nDURATION:P733D\r\n"),
        request("DTSTART:20260101T100000Z\r\nDURATION:secret\r\n"),
        request(&format!(
            "{FIRST}SUMMARY;alt=1;TZID={}:test\r\n",
            "a".repeat(256)
        )),
    ] {
        let err = read(&raw, None).unwrap_err();
        assert!(!format!("{err:#}").contains("secret"));
    }
}

const KEY: &str = "2026-01-02T10:00:00";
const YES: &str = "ATTENDEE;CN=\"Lu: Li; Jr\";PARTSTAT=ACCEPTED:MaIlTo:Guest@example.org\r\n";
const RULE: &str = "RRULE:FREQ=DAILY;COUNT=3\r\n";
const STAMP: &str = "DTSTAMP:20251201T000000Z\r\n";
const TEXT: &str = "SUMMARY:Meet\r\n ing\r\nDESCRIPTION:private\r\n";

fn series() -> String {
    let raw = request(&format!("{STAMP}{FIRST}{RULE}{HOST}{GUEST}{OTHER}{TEXT}"));
    let saved = prepare(&raw, Some((ME, Answer::Yes))).unwrap();
    saved.replace("END:VEVENT", &format!("{ALARM}END:VEVENT"))
}

#[test]
fn strip_only_sender_extensions_and_alarms() {
    let body = format!("{FIRST}{OTHER}{GUEST}{TEXT}{ALARM}X-ALT-DESC:html\r\n more\r\n");
    let raw = calendar("REQUEST", &format!("X-CAL:a\r\n{ZONE}{}", component(&body)));
    let clean = raw
        .replace("METHOD:REQUEST\r\n", "")
        .replace("X-CAL:a\r\n", "")
        .replace("X-LIC-LOCATION:Local\r\n", "")
        .replace(ALARM, "")
        .replace("X-ALT-DESC:html\r\n more\r\n", "");
    assert_eq!(prepare(&raw, None).unwrap(), clean);
    assert_eq!(
        prepare(&raw, Some((ME, Answer::Yes))).unwrap(),
        clean.replace(GUEST, YES)
    );
    assert_eq!(
        set_answer(&clean, ME, Answer::Yes, None, None, 0).unwrap(),
        clean.replace(GUEST, YES)
    );
    assert!(set_answer(&clean, "absent@example.net", Answer::No, None, None, 0).is_err());
}

#[test]
fn nextcloud_schedule_status_and_folded_reply() {
    let name = "é".repeat(46);
    let raw = request(&format!(
        "{STAMP}{FIRST}{HOST}{OTHER}ATTENDEE;CN=\"{name}\";SCHEDULE-STATUS=2.0;rsvp=true;partstat=NEEDS-ACTION:mailto:{ME}\r\n{TEXT}"
    ));
    let saved = prepare(&raw, Some((ME, Answer::Maybe))).unwrap();
    let response = reply(&saved, ME, None, None, 0).unwrap();
    let unfolded = response.replace("\r\n ", "");
    assert!(unfolded.contains(&format!("CN=\"{name}\";PARTSTAT=TENTATIVE")));
    assert!(!unfolded.contains("SCHEDULE-"));
    assert!(unfolded.contains("SUMMARY:Meeting\r\n"));
    assert!(unfolded.contains("DURATION:PT1H\r\n"));
    for absent in ["DESCRIPTION", "chair@", "RSVP", "NEEDS-ACTION"] {
        assert!(!unfolded.contains(absent));
    }
    let answer = read_reply(&response).unwrap();
    assert_eq!(answer.version.stamp, Some(0));
    assert_eq!(answer.answer, Answer::Maybe);
    assert!(response.lines().all(|line| line.len() <= 75));
}

#[test]
fn exchange_detached_change_replies_in_series_zone() {
    let local = "DTSTART;TZID=Eastern Standard Time:20260101T050000\r\n";
    let master = component(&format!("{STAMP}{local}{RULE}{HOST}{GUEST}"));
    let raw = calendar("REQUEST", &format!("{ZONE}{master}"));
    let saved = prepare(&raw, Some((ME, Answer::Yes))).unwrap();
    let moved = request(&format!(
        "{HOST}{GUEST}{SECOND}SEQUENCE:3\r\nDTSTART:20260102T120000Z\r\n"
    ));
    let changed = apply(&saved, &moved, Some(ME), None).unwrap();
    let key = Some("2026-01-02T05:00:00");
    let answered = set_answer(&changed, ME, Answer::No, key, None, 0).unwrap();
    assert_eq!(answered, changed.replace("NEEDS-ACTION", "DECLINED"));
    let out = reply(&answered, ME, key, None, 1).unwrap();
    assert!(out.contains("RECURRENCE-ID;TZID=\"Eastern Standard Time\":20260102T050000"));
    assert!(out.contains("BEGIN:VTIMEZONE"));
    assert!(out.contains("DTSTART:20260102T120000Z"));
    assert_eq!(read_reply(&out).unwrap().version.sequence, 3);
}

#[test]
fn apple_new_all_day_date_and_google_detached_reply() {
    let body =
        format!("DTSTART;VALUE=DATE:20260101\r\nDTEND;VALUE=DATE:20260103\r\n{RULE}{GUEST}{HOST}");
    let stored = prepare(&request(&body), None).unwrap();
    let key = Some("2026-01-02");
    let saved = set_answer(&stored, ME, Answer::Yes, key, None, 0).unwrap();
    assert!(saved.contains(&component(&body)));
    let answer = reply(&saved, ME, key, None, 1).unwrap();
    assert!(answer.contains("RECURRENCE-ID;VALUE=DATE:20260102\r\n"));
    assert!(answer.contains("DURATION:P2D\r\n"));
    assert!(!answer.contains("RRULE"));
    let only = request(&format!("{SECOND}{FIRST}{HOST}{GUEST}"));
    let saved = prepare(&only, Some((ME, Answer::No))).unwrap();
    let out = reply(&saved, ME, Some(KEY), None, 3).unwrap();
    assert!(out.contains(SECOND));
    assert_eq!(read_reply(&out).unwrap().answer, Answer::No);
}

#[test]
fn new_date_keeps_master_and_inherits_relative_alarm() {
    let stored = series();
    let saved = set_answer(&stored, ME, Answer::Maybe, Some(KEY), None, 2).unwrap();
    assert!(saved.starts_with(stored.strip_suffix("END:VCALENDAR\r\n").unwrap()));
    assert_eq!(saved.matches(ALARM).count(), 2);
    let again = set_answer(&saved, ME, Answer::No, Some(KEY), None, 2).unwrap();
    assert_eq!(again, saved.replace("TENTATIVE", "DECLINED"));
    let out = reply(&again, ME, Some(KEY), None, 2).unwrap();
    assert!(out.contains(SECOND));
    assert!(!out.contains("VALARM"));
    assert!(out.contains("DTSTART:20260102T100000Z"));
}

#[test]
fn full_change_keeps_local_alarm_and_only_sequence_reopens_answer() {
    let stored = series();
    let later = "DTSTAMP:20251202T000000Z\r\n";
    let change = request(&format!(
        "{later}{FIRST}{RULE}{HOST}{GUEST}{OTHER}SUMMARY:New\r\n{ALARM}"
    ));
    let saved = apply(&stored, &change, Some(ME), None).unwrap();
    assert_eq!(
        saved,
        stored
            .replace(STAMP, later)
            .replace(TEXT, "SUMMARY:New\r\n")
    );
    let newer = change.replace(later, "SEQUENCE:2\r\n");
    let reset = apply(&saved, &newer, Some(ME), None).unwrap();
    assert_eq!(
        reset,
        saved
            .replace(later, "SEQUENCE:2\r\n")
            .replace("ACCEPTED", "NEEDS-ACTION")
    );
    assert_eq!(apply(&reset, &change, Some(ME), None).unwrap(), reset);
    let cancel = calendar("CANCEL", &component("SEQUENCE:3\r\n"));
    let cancelled = apply(&reset, &cancel, Some(ME), None).unwrap();
    assert_eq!(
        cancelled,
        reset
            .replace("SEQUENCE:2", "SEQUENCE:3")
            .replace(ALARM, &format!("STATUS:CANCELLED\r\n{ALARM}"))
    );
}

#[test]
fn series_cancel_covers_older_moves_and_leaves_newer_moves_alone() {
    let older = component(&format!(
        "{SECOND}{STAMP}SEQUENCE:1\r\nDTSTART:20260102T110000Z\r\nSTATUS:CONFIRMED\r\n{ALARM}"
    ));
    let newer = component(concat!(
        "RECURRENCE-ID:20260103T100000Z\r\nDTSTART:20260103T120000Z\r\n",
        "SEQUENCE:2\r\nDTSTAMP:20251203T000000Z\r\nSTATUS:TENTATIVE\r\n"
    ));
    let append = |raw: &str, date: &str| {
        raw.replace("END:VCALENDAR", &format!("{date}{newer}END:VCALENDAR"))
    };
    let stored = append(&series(), &older);
    let stamp = "DTSTAMP:20251202T000000Z\r\n";
    let cancel = calendar("CANCEL", &component(&format!("{stamp}SEQUENCE:2\r\n")));
    let result = apply(&stored, &cancel, Some(ME), None).unwrap();
    let master = series()
        .replace(STAMP, stamp)
        .replace(ALARM, &format!("STATUS:CANCELLED\r\nSEQUENCE:2\r\n{ALARM}"));
    let cancelled = older
        .replace(STAMP, stamp)
        .replace("SEQUENCE:1", "SEQUENCE:2")
        .replace("CONFIRMED", "CANCELLED");
    assert_eq!(result, append(&master, &cancelled));
    assert_eq!(apply(&result, &cancel, Some(ME), None).unwrap(), result);

    let date = component(&format!("{SECOND}SEQUENCE:1\r\n"));
    let both = cancel.replace("BEGIN:VEVENT", &format!("{date}BEGIN:VEVENT"));
    let result = apply(&series(), &both, Some(ME), None).unwrap();
    assert_eq!(result.matches("STATUS:CANCELLED").count(), 2);
    assert_eq!(result.matches("SEQUENCE:2").count(), 2);
}

#[test]
fn full_request_replaces_one_detached_date_without_spreading_its_alarm() {
    let only = request(&format!("{SECOND}{STAMP}{FIRST}{GUEST}{HOST}"));
    let stored = prepare(&only, Some((ME, Answer::Yes)))
        .unwrap()
        .replace("END:VEVENT", &format!("{ALARM}END:VEVENT"));
    // The answer was to this date, never to the series.
    for (version, answers) in [("DTSTAMP:20251202T000000Z", 1), ("SEQUENCE:1", 0)] {
        let full = request(&format!("{version}\r\n{FIRST}{RULE}{HOST}{GUEST}"));
        assert_eq!(compare(&stored, &full, None).unwrap(), Ordering::Greater);
        let result = apply(&stored, &full, Some(ME), None).unwrap();
        assert_eq!(result.matches("PARTSTAT=ACCEPTED").count(), answers);
        let master = prepare(&full, Some((ME, Answer::Unanswered))).unwrap();
        assert!(result.starts_with(master.strip_suffix("END:VCALENDAR\r\n").unwrap()));
        let alarms = ical::alarms(&result, None).unwrap();
        assert_eq!(alarms.len(), 1);
        assert_eq!(alarms[0].original.as_deref(), Some(KEY));
        let schedule = Schedule::read(&result, None).unwrap();
        assert_eq!(schedule.changes.len(), 1);
        assert_eq!(schedule.changes[0].start.as_ref().unwrap().key(), KEY);
    }
    let stale = request(&format!("{STAMP}{FIRST}{RULE}{HOST}{GUEST}"));
    assert_eq!(apply(&stored, &stale, Some(ME), None).unwrap(), stored);
}

#[test]
fn detached_date_after_the_last_repeat_is_an_explicit_change() {
    let stored = series();
    let extra = request(concat!(
        "SEQUENCE:1\r\nRECURRENCE-ID:20260201T100000Z\r\n",
        "DTSTART:20260201T140000Z\r\nATTENDEE:mailto:guest@example.org\r\n"
    ));
    let result = apply(&stored, &extra, Some(ME), None).unwrap();
    assert!(result.starts_with(stored.strip_suffix("END:VCALENDAR\r\n").unwrap()));
    let schedule = Schedule::read(&result, None).unwrap();
    assert_eq!(schedule.rule.as_deref(), Some("FREQ=DAILY;COUNT=3"));
    assert_eq!(schedule.changes.len(), 1);
    let change = &schedule.changes[0];
    assert_eq!(change.original.key(), "2026-02-01T10:00:00");
    assert_eq!(change.start.as_ref().unwrap().key(), "2026-02-01T14:00:00");
    assert_eq!(apply(&result, &extra, Some(ME), None).unwrap(), result);
}

#[test]
fn thunderbird_cancel_then_newer_change_of_same_date() {
    let stored = series();
    let cancel = calendar("CANCEL", &component(&format!("{SECOND}SEQUENCE:1\r\n")));
    let cancelled = apply(&stored, &cancel, Some(ME), None).unwrap();
    assert_eq!(compare(&cancelled, &cancel, None).unwrap(), Ordering::Equal);
    assert!(cancelled.contains("STATUS:CANCELLED"));
    assert_eq!(
        apply(&cancelled, &cancel, Some(ME), None).unwrap(),
        cancelled
    );
    let body =
        format!("{SECOND}SEQUENCE:2\r\nDTSTART:20260104T110000Z\r\n{HOST}{OTHER}{GUEST}{TEXT}");
    let moved = request(&body);
    let saved = apply(&cancelled, &moved, Some(ME), None).unwrap();
    let change =
        component(&(body.replace(GUEST, &YES.replace("ACCEPTED", "NEEDS-ACTION")) + ALARM));
    assert_eq!(
        saved,
        stored.replace("END:VCALENDAR", &format!("{change}END:VCALENDAR"))
    );
    assert_eq!(compare(&saved, &cancel, None).unwrap(), Ordering::Less);
    assert_eq!(apply(&saved, &cancel, Some(ME), None).unwrap(), saved);
}

#[test]
fn malformed_text_never_panics() {
    let raw = request(&format!(
        "{STAMP}{FIRST}{RULE}{HOST}{OTHER}{GUEST}{TEXT}{ALARM}"
    ));
    let stored = series();
    for (i, _) in raw.char_indices() {
        let mut sample = raw.clone();
        sample.replace_range(i..i + 1, "☂");
        let _ = read(&sample, None);
        let _ = prepare(&sample, Some((ME, Answer::No)));
        let _ = apply(&stored, &sample, Some(ME), None);
        let _ = read_reply(&sample);
        let _ = reply(&sample, ME, Some(KEY), None, i64::MIN);
        let _ = set_answer(&sample, ME, Answer::Maybe, None, None, i64::MAX);
    }
}

#[test]
fn hand_written_client_sequences() {
    // Each row supplies a request, full update, detached update, cancel and reply.
    let google = "ATTENDEE;CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;RSVP=TRUE";
    let apple = "ATTENDEE;EMAIL=guest@example.org";
    let exchange = "ATTENDEE;CN=\"Lee; Jo\";ROLE=REQ-PARTICIPANT";
    let nextcloud = "ATTENDEE;SCHEDULE-STATUS=1.2";
    let thunderbird = "ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE";
    for head in [google, apple, exchange, nextcloud, thunderbird] {
        let (zone, start, id, moved) = match head {
            h if h == apple => (
                "",
                "DTSTART;VALUE=DATE:20260101",
                "RECURRENCE-ID;VALUE=DATE:20260102",
                "DTSTART;VALUE=DATE:20260104",
            ),
            h if h == exchange => (
                ZONE,
                "DTSTART;TZID=Eastern Standard Time:20260101T050000",
                "RECURRENCE-ID:20260102T100000Z",
                "DTSTART;TZID=Eastern Standard Time:20260102T080000",
            ),
            _ => (
                "",
                "DTSTART:20260101T100000Z",
                "RECURRENCE-ID:20260102T100000Z",
                "DTSTART:20260102T130000Z",
            ),
        };
        let mail = |method: &str, sequence: u32, body: &str| {
            let event = component(&format!("{STAMP}SEQUENCE:{sequence}\r\n{HOST}{body}"));
            calendar(method, &format!("{zone}{event}"))
        };
        let guest = format!("{head}:mailto:{ME}\r\n");
        let series = format!("{start}\r\n{RULE}{guest}");
        let original = mail("REQUEST", 0, &series);
        let changed = mail("REQUEST", 1, &format!("{series}SUMMARY:Change\r\n"));
        let detached = mail("REQUEST", 2, &format!("{id}\r\n{moved}\r\n{guest}"));
        let cancel = mail("CANCEL", 3, &format!("{id}\r\nSTATUS:CANCELLED\r\n"));
        let answer_head = head
            .replace(";PARTSTAT=NEEDS-ACTION", "")
            .replace(";RSVP=TRUE", "");
        let answer = mail(
            "REPLY",
            2,
            &format!("{id}\r\n{answer_head};PARTSTAT=ACCEPTED:mailto:{ME}\r\n"),
        );
        let saved = prepare(&original, Some((ME, Answer::Yes))).unwrap();
        let updated = apply(&saved, &changed, Some(ME), None).unwrap();
        assert!(updated.contains("PARTSTAT=NEEDS-ACTION"));
        let merged = apply(&updated, &detached, Some(ME), None).unwrap();
        assert!(merged.contains(moved));
        let cancelled = apply(&merged, &cancel, Some(ME), None).unwrap();
        assert!(cancelled.contains("STATUS:CANCELLED"));
        assert!(cancelled.contains(moved));
        let reply = read_reply(&answer).unwrap();
        assert_eq!(reply.answer, Answer::Yes);
        assert_eq!(reply.guest, ME);
        assert!(reply.original.is_some());
    }
}

#[test]
fn publish_is_add_only_and_changes_cannot_cross_uids() {
    let raw = calendar("PUBLISH", &component(FIRST));
    let stored = prepare(&raw, None).unwrap();
    assert_eq!(stored, raw.replace("METHOD:PUBLISH\r\n", ""));
    assert!(prepare(&raw, Some((ME, Answer::No))).is_err());
    let wrong = request(&format!("SEQUENCE:4\r\n{FIRST}")).replace("UID:one", "UID:two");
    assert!(apply(&stored, &wrong, None, None).is_err());
}

#[test]
fn one_date_alarms_survive_a_full_update_and_another_move() {
    let saved = set_answer(&series(), ME, Answer::Maybe, Some(KEY), None, 0).unwrap();
    let later = "DTSTAMP:20251202T000000Z\r\n";
    let new = request(&format!("{later}{FIRST}{RULE}{HOST}{GUEST}{TEXT}"));
    let updated = apply(&saved, &new, Some(ME), None).unwrap();
    assert_eq!(updated.matches(ALARM).count(), 2);
    assert_eq!(updated.matches("TENTATIVE").count(), 1);
    let moved = request(&format!(
        "{SECOND}SEQUENCE:2\r\n{FIRST}{HOST}{GUEST}{ALARM}"
    ));
    let merged = apply(&updated, &moved, Some(ME), None).unwrap();
    assert_eq!(merged.matches(ALARM).count(), 2);
    assert!(!merged.contains("TENTATIVE"));
}

const LATER: &str = "DTSTAMP:20251203T000000Z\r\n";
const MOVED: &str = "DTSTART:20260102T150000Z\r\n";

fn with_date(stored: &str, body: &str) -> String {
    stored.replace(
        "END:VCALENDAR",
        &format!("{}END:VCALENDAR", component(body)),
    )
}

fn full(sequence: u32) -> String {
    request(&format!(
        "SEQUENCE:{sequence}\r\n{FIRST}{RULE}{HOST}{GUEST}"
    ))
}

#[test]
fn late_master_keeps_newer_move_and_answer() {
    let date = format!("{SECOND}{MOVED}SEQUENCE:2\r\n{YES}");
    let stored = with_date(&series(), &date);
    let saved = apply(&stored, &full(1), Some(ME), None).unwrap();
    assert!(saved.contains("SEQUENCE:1\r\n"));
    assert!(saved.contains("PARTSTAT=NEEDS-ACTION"));
    assert!(saved.contains(&component(&date)));
    assert_eq!(apply(&saved, &full(1), Some(ME), None).unwrap(), saved);
}

#[test]
fn newer_master_with_older_explicit_date_keeps_move() {
    let master = prepare(&full(1), None).unwrap();
    let date = format!("{SECOND}{MOVED}SEQUENCE:3\r\n{YES}");
    let stored = with_date(&master, &date);
    let mail = with_date(&full(2), &format!("{SECOND}{FIRST}SEQUENCE:1\r\n"));
    let saved = apply(&stored, &mail, Some(ME), None).unwrap();
    assert!(saved.contains("SEQUENCE:2\r\n"));
    assert!(saved.contains(&component(&date)));
    assert_eq!(saved.matches(SECOND).count(), 1);
}

#[test]
fn newer_master_brings_a_date_moved_before_ours() {
    // Moved at sequence 1, never sent to us. Our copy of the series is at 2.
    let stored = prepare(&full(2), None).unwrap();
    let date = format!("{SECOND}{MOVED}SEQUENCE:1\r\n{GUEST}");
    let saved = apply(&stored, &with_date(&full(3), &date), Some(ME), None).unwrap();
    assert!(saved.contains("SEQUENCE:3\r\n"));
    assert!(saved.contains(MOVED));
    assert_eq!(saved.matches(SECOND).count(), 1);
}

#[test]
fn first_change_of_a_date_goes_by_its_stamp() {
    let mail = request(&format!("{STAMP}SEQUENCE:4\r\n{FIRST}{RULE}{HOST}{GUEST}"));
    let stored = prepare(&mail, None).unwrap();
    let moved = |stamp: &str| request(&format!("{SECOND}{MOVED}{stamp}SEQUENCE:1\r\n{GUEST}"));
    let saved = apply(&stored, &moved(LATER), Some(ME), None).unwrap();
    assert!(saved.contains(MOVED));
    assert_eq!(
        compare(&stored, &moved(LATER), None).unwrap(),
        Ordering::Greater
    );
    let same = moved(STAMP);
    assert_eq!(compare(&stored, &same, None).unwrap(), Ordering::Less);
    let same = same.replace("SEQUENCE:1", "SEQUENCE:5");
    assert_eq!(compare(&stored, &same, None).unwrap(), Ordering::Greater);
    let early = "DTSTAMP:20251130T000000Z\r\n";
    assert_eq!(
        apply(&stored, &moved(early), Some(ME), None).unwrap(),
        stored
    );
    let gone = calendar(
        "CANCEL",
        &component(&format!("{SECOND}{LATER}SEQUENCE:1\r\n")),
    );
    let saved = apply(&stored, &gone, Some(ME), None).unwrap();
    assert_eq!(saved.matches("STATUS:CANCELLED").count(), 1);
}

#[test]
fn an_answer_to_one_date_never_answers_the_series() {
    let no = YES.replace("ACCEPTED", "DECLINED");
    let other = SECOND.replace("0102", "0103");
    let stored = calendar(
        "REQUEST",
        &format!(
            "{}{}",
            component(&format!("{SECOND}{MOVED}SEQUENCE:5\r\n{no}")),
            component(&format!("{other}{MOVED}SEQUENCE:0\r\n{GUEST}"))
        ),
    )
    .replace("METHOD:REQUEST\r\n", "");
    let once = request(&format!("{STAMP}SEQUENCE:1\r\n{FIRST}{HOST}{GUEST}"));
    for mail in [full(1), once] {
        let saved = apply(&stored, &mail, Some(ME), None).unwrap();
        let main = Calendar::parse(&saved, None, false).unwrap();
        let guest = main.event(main.find(None).unwrap()).unwrap();
        assert_eq!(guest.guest(&[ME]).unwrap().answer, Some(Answer::Unanswered));
        assert_eq!(saved.matches("PARTSTAT=DECLINED").count(), 1);
    }
}

#[test]
fn an_answer_to_the_series_reaches_the_dates_that_follow_it() {
    let third = SECOND.replace("0102", "0103");
    let no = YES.replace("ACCEPTED", "DECLINED");
    let mut stored = prepare(&full(1), None).unwrap();
    stored = with_date(&stored, &format!("{SECOND}{MOVED}{GUEST}{ALARM}"));
    stored = with_date(&stored, &format!("{third}{MOVED}{no}"));
    let saved = set_answer(&stored, ME, Answer::Yes, None, None, 0).unwrap();
    assert_eq!(saved.matches("PARTSTAT=ACCEPTED").count(), 2);
    assert_eq!(saved.matches("PARTSTAT=DECLINED").count(), 1);
    assert!(has_date(&saved, None, KEY).unwrap());
    assert!(!has_date(&saved, None, "2099-12-31T00:00:00Z").unwrap());
    let kept = set_answer_except(&saved, ME, Answer::Maybe, None, None, 0, |k| k == KEY).unwrap();
    assert_eq!(kept.matches("PARTSTAT=ACCEPTED").count(), 1);
    // Changed later: the open date went with the series and still does.
    let maybe = set_answer(&saved, ME, Answer::Maybe, None, None, 0).unwrap();
    assert_eq!(maybe.matches("PARTSTAT=TENTATIVE").count(), 2);
    assert_eq!(maybe.matches("PARTSTAT=DECLINED").count(), 1);
    let one = set_answer(&stored, ME, Answer::Yes, Some(KEY), None, 0).unwrap();
    assert_eq!(one.matches("PARTSTAT=ACCEPTED").count(), 1);
    let gone = stored.replace(MOVED, &format!("{MOVED}STATUS:CANCELLED\r\n"));
    let saved = set_answer(&gone, ME, Answer::Yes, None, None, 0).unwrap();
    assert_eq!(saved.matches("PARTSTAT=ACCEPTED").count(), 1);
}

#[test]
fn an_open_date_follows_the_series_that_arrives_later() {
    let open = YES.replace("ACCEPTED", "NEEDS-ACTION");
    for guest in [GUEST, &open] {
        let only = request(&format!("{SECOND}{STAMP}{MOVED}{HOST}{guest}"));
        let stored = prepare(&only, None).unwrap();
        let mail = request(&format!("{LATER}{FIRST}{RULE}{HOST}{GUEST}"));
        let saved = apply(&stored, &mail, Some(ME), None).unwrap();
        assert!(saved.contains(RULE) && !saved.contains("RECURRENCE-ID"));
    }
}

#[test]
fn a_cancellation_without_a_stamp_keeps_the_stored_one() {
    let mail = request(&format!("{STAMP}SEQUENCE:1\r\n{FIRST}{RULE}{HOST}{GUEST}"));
    let stored = prepare(&mail, None).unwrap();
    let cancel = calendar("CANCEL", &component("SEQUENCE:2\r\n"));
    let saved = apply(&stored, &cancel, Some(ME), None).unwrap();
    assert!(saved.contains("STATUS:CANCELLED\r\n") && saved.contains("SEQUENCE:2\r\n"));
    assert!(saved.contains(STAMP));
}

#[test]
fn equal_master_still_delivers_newer_date() {
    let stored = with_date(&series(), &format!("{SECOND}{FIRST}SEQUENCE:1\r\n"));
    let date = format!("{SECOND}{MOVED}SEQUENCE:2\r\n");
    let mail = with_date(&full(0), &date);
    assert_eq!(compare(&stored, &mail, None).unwrap(), Ordering::Equal);
    let saved = apply(&stored, &mail, None, None).unwrap();
    assert_eq!(saved, with_date(&series(), &date));
    assert_eq!(apply(&saved, &mail, None, None).unwrap(), saved);
    let lf = saved.replace("\r\n", "\n");
    assert_eq!(apply(&lf, &mail, Some(ME), None).unwrap(), lf);
}

#[test]
fn older_full_request_cannot_revive_cancelled_date() {
    let cancel = calendar("CANCEL", &component(&format!("{SECOND}SEQUENCE:3\r\n")));
    let stored = apply(&series(), &cancel, Some(ME), None).unwrap();
    for mail in [
        full(2),
        with_date(&full(2), &format!("{SECOND}{MOVED}SEQUENCE:2\r\n")),
    ] {
        let saved = apply(&stored, &mail, Some(ME), None).unwrap();
        assert!(saved.contains("STATUS:CANCELLED"));
        assert!(saved.contains("SEQUENCE:3"));
        assert!(!saved.contains(MOVED));
    }
}

#[test]
fn newer_master_reverts_move_but_keeps_alarm_and_answer() {
    let no = YES.replace("ACCEPTED", "DECLINED");
    let stored = with_date(&series(), &format!("{SECOND}{STAMP}{MOVED}{no}{ALARM}"));
    let mail = request(&format!("{LATER}{FIRST}{RULE}{GUEST}"));
    let saved = apply(&stored, &mail, Some(ME), None).unwrap();
    assert!(!saved.contains(MOVED));
    assert!(saved.contains("DTSTART:20260102T100000Z"));
    assert!(saved.contains(&no));
    assert_eq!(saved.matches(ALARM).count(), 2);
}

#[test]
fn removed_and_unproven_dates_do_not_return() {
    let stored = set_answer(&series(), ME, Answer::No, Some(KEY), None, 0).unwrap();
    for rule in [
        "RRULE:FREQ=DAILY\r\nEXDATE:20260102T100000Z",
        "RRULE:FREQ=DAILY;COUNT=1",
        "RRULE:FREQ=DAILY;UNTIL=20260101T235959Z",
        "RRULE:FREQ=WEEKLY",
        "RDATE:20260103T100000Z",
        "RRULE:FREQ=SECONDLY",
    ] {
        let mail = request(&format!("{LATER}{FIRST}{GUEST}{rule}\r\n"));
        let saved = apply(&stored, &mail, Some(ME), None).unwrap();
        assert!(!saved.contains("RECURRENCE-ID"), "{rule}");
        assert_eq!(saved.matches(ALARM).count(), 1);
    }
    let far = stored.replace("20260102", "60000102");
    let mail = request(&format!(
        "{LATER}{FIRST}{GUEST}RRULE:FREQ=DAILY;COUNT=2000000\r\n"
    ));
    let saved = apply(&far, &mail, Some(ME), None).unwrap();
    assert!(!saved.contains("RECURRENCE-ID"));
}

#[test]
fn unstamped_series_cancel_cannot_win_a_date_tie() {
    let date = format!("{SECOND}{MOVED}{LATER}SEQUENCE:2\r\n");
    let stored = with_date(&series(), &date);
    let cancel = calendar("CANCEL", &component("SEQUENCE:2\r\n"));
    let saved = apply(&stored, &cancel, None, None).unwrap();
    assert_eq!(saved.matches("STATUS:CANCELLED").count(), 1);
    assert!(saved.contains(&component(&date)));
    assert_eq!(apply(&saved, &cancel, None, None).unwrap(), saved);
    let late = request(&format!("{FIRST}{RULE}{STAMP}SEQUENCE:2\r\n"));
    assert_eq!(apply(&saved, &late, None, None).unwrap(), saved);
}

#[test]
fn combined_cancel_keeps_known_stamp_on_existing_and_new_dates() {
    for (whole, date) in [(LATER, ""), ("", LATER)] {
        let mail = calendar("CANCEL", &component(&format!("{whole}SEQUENCE:2\r\n")));
        let mail = with_date(&mail, &format!("{SECOND}{date}SEQUENCE:2\r\n"));
        let late = request(&format!(
            "{SECOND}{MOVED}SEQUENCE:2\r\nDTSTAMP:20251202T000000Z\r\n"
        ));
        for stored in [
            series(),
            with_date(&series(), &format!("{SECOND}{FIRST}{STAMP}")),
        ] {
            let saved = apply(&stored, &mail, None, None).unwrap();
            assert_eq!(saved.matches("STATUS:CANCELLED").count(), 2);
            assert_eq!(apply(&saved, &late, None, None).unwrap(), saved);
        }
    }
}

#[test]
fn date_inheriting_guests_keeps_its_own_answer() {
    let stored = set_answer(&series(), ME, Answer::No, Some(KEY), None, 0).unwrap();
    let body = format!("{SECOND}{MOVED}{LATER}");
    let full = request(&format!("{LATER}{FIRST}{RULE}{HOST}{GUEST}"));
    for mail in [request(&body), with_date(&full, &body)] {
        let saved = apply(&stored, &mail, Some(ME), None).unwrap();
        let out = reply(&saved, ME, Some(KEY), None, 1).unwrap();
        assert_eq!(read_reply(&out).unwrap().answer, Answer::No);
        assert!(out.contains(MOVED));
    }
}

#[test]
fn full_mail_after_two_detached_dates() {
    let raw = request(&format!("{SECOND}{MOVED}"));
    let raw = with_date(&raw, &format!("RECURRENCE-ID:20260103T100000Z\r\n{FIRST}"));
    let stored = prepare(&raw, None).unwrap();
    let cancel = calendar("CANCEL", &component("SEQUENCE:1\r\n"));
    let saved = apply(&stored, &cancel, None, None).unwrap();
    assert_eq!(saved.matches("STATUS:CANCELLED").count(), 2);
    assert_eq!(compare(&stored, &full(1), None).unwrap(), Ordering::Greater);
    let saved = apply(&stored, &full(1), None, None).unwrap();
    assert_eq!(saved, prepare(&full(1), None).unwrap());
}

#[test]
fn cancelled_request_date_inherits_no_alarm() {
    let mail = request(&format!(
        "{SECOND}{MOVED}SEQUENCE:1\r\nSTATUS:CANCELLED\r\n"
    ));
    let saved = apply(&series(), &mail, None, None).unwrap();
    assert!(saved.contains("STATUS:CANCELLED"));
    assert_eq!(saved.matches(ALARM).count(), 1);
}

#[test]
fn unsupported_rule_set_has_unknown_end() {
    for extra in [RULE, "EXRULE:FREQ=MONTHLY\r\n"] {
        let mail = request(&format!("{FIRST}{RULE}{extra}"));
        assert_eq!(read(&mail, None).unwrap().last_end, End::Unknown);
    }
}

#[test]
fn inserted_properties_precede_alarms() {
    let stored = with_date(&series(), &format!("{SECOND}{MOVED}{ALARM}"));
    let saved = set_answer(&stored, ME, Answer::Yes, Some(KEY), None, 0).unwrap();
    assert!(saved.contains(&format!("{MOVED}{YES}{ALARM}")));
    let cancel = calendar("CANCEL", &component(&format!("{LATER}SEQUENCE:1\r\n")));
    let saved = apply(&saved, &cancel, None, None).unwrap();
    assert_eq!(saved.matches("END:VALARM\r\nEND:VEVENT").count(), 2);
    assert!(saved.contains(&format!("STATUS:CANCELLED\r\nSEQUENCE:1\r\n{LATER}{ALARM}")));
}

#[test]
fn reply_only_sends_allowed_guest_parameters() {
    let allowed = concat!(
        "CN=\"A; B\";CUTYPE=INDIVIDUAL;ROLE=CHAIR;MEMBER=\"mailto:m@example.org\";",
        "DELEGATED-TO=\"mailto:t@example.org\";DELEGATED-FROM=\"mailto:f@example.org\";",
        "SENT-BY=\"mailto:s@example.org\";DIR=\"https://example.org/d\";LANGUAGE=en"
    );
    let guest = format!(
        "ATTENDEE;{allowed};SCHEDULE-AGENT=SERVER;X-LOCAL=1;EMAIL={ME};RSVP=TRUE:mailto:{ME}\r\n"
    );
    let raw = request(&format!("{FIRST}{HOST}{guest}{TEXT}"));
    let saved = prepare(&raw, Some((ME, Answer::Yes))).unwrap();
    let out = reply(&saved, ME, None, None, 0)
        .unwrap()
        .replace("\r\n ", "");
    assert!(out.contains(&format!(
        "ATTENDEE;{allowed};PARTSTAT=ACCEPTED:mailto:{ME}\r\n"
    )));
    assert!(out.contains("SUMMARY:Meeting\r\n"));
}

#[test]
fn detached_dates_match_across_zones_and_refuse_unknown_instants() {
    let local = "RECURRENCE-ID;TZID=Eastern Standard Time:20260102T050000\r\n";
    let body = component(&format!("{local}{MOVED}SEQUENCE:1\r\n"));
    let mail = calendar("REQUEST", &format!("{ZONE}{body}"));
    let only = prepare(&request(&format!("{SECOND}{FIRST}")), None).unwrap();
    for stored in [only, with_date(&series(), &format!("{SECOND}{FIRST}"))] {
        assert_eq!(compare(&stored, &mail, None).unwrap(), Ordering::Greater);
        let saved = apply(&stored, &mail, None, None).unwrap();
        assert_eq!(saved.matches("RECURRENCE-ID").count(), 1);
        assert!(saved.contains(local));
        assert!(saved.contains("BEGIN:VTIMEZONE"));
        let back = request(&format!("{SECOND}{FIRST}SEQUENCE:2\r\n"));
        let saved = apply(&saved, &back, None, None).unwrap();
        assert_eq!(saved.matches("RECURRENCE-ID").count(), 1);
        assert!(saved.contains(SECOND));
        assert!(apply(&stored, &mail.replace(ZONE, ""), None, None).is_err());
    }
    let duplicate = with_date(&mail, &format!("{SECOND}{FIRST}"));
    assert!(read(&duplicate, None).is_err());
}
