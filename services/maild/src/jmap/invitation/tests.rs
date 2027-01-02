// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

const HOST: &str = "ORGANIZER:mailto:host@example.org\r\n";
const ME: &str = "guest@example.org";
const START: &str = "DTSTART:20300101T100000Z\r\n";
const OPEN: &str = "ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:guest@example.org\r\n";
const YES: &str = "ATTENDEE;PARTSTAT=ACCEPTED:mailto:guest@example.org\r\n";
const DATE: &str = "RECURRENCE-ID:20300102T100000Z\r\n";

fn mail(extra: &str) -> Summary {
    mail_with_start(&format!("{START}{extra}"))
}

fn mail_with_start(fields: &str) -> Summary {
    let raw = format!(
        "Content-Type: text/calendar\r\n\r\nBEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\n\
         BEGIN:VEVENT\r\nUID:one\r\n{HOST}ATTENDEE:mailto:{ME}\r\n{fields}\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    let parsed = mail_parser::MessageParser::default().parse(&raw).unwrap();
    let mut incoming = read(&parsed, || Ok(None)).unwrap();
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
        history: History::default(),
        event,
    };
    HashMap::from([("one".into(), Some(held))])
}

fn check(mail: &Summary, events: &Events, expected: &str) {
    let (actual, event) = state(mail, events, &[ME.into()], 1);
    assert_eq!(actual, expected);
    if expected == "view" {
        // Named only when the mail is about the event we hold.
        let same = events.values().flatten().any(|held| {
            let host = held.event.main.organiser.as_ref();
            host.map(|p| &p.address) == mail.organiser.as_ref()
        });
        assert_eq!(event.is_object(), same);
    } else if events.is_empty() {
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
fn guest_and_organiser_addresses_match_across_case() {
    let mixed = "ORGANIZER:MAILTO:HOST@Example.ORG\r\n";
    let guest = "ATTENDEE;PARTSTAT=ACCEPTED:MaIlTo:GuEsT@Example.ORG\r\n";
    check(&mail(""), &calendar(mixed, guest), "yes");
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
    check(&invite, &Events::new(), "ask");
    for host in [Some(ME.to_owned()), None] {
        let mine = Summary {
            organiser: host,
            ..invite.clone()
        };
        check(&mine, &Events::new(), "view");
    }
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
    check(&mail("SEQUENCE:1\r\n"), &events, "added");
}

#[test]
fn an_answer_on_a_phone_never_makes_its_mail_old() {
    // The phone wrote the event with a stamp of its own.
    let held = calendar(
        HOST,
        &format!("SEQUENCE:1\r\nDTSTAMP:20260109T000000Z\r\n{YES}"),
    );
    let sent = "SEQUENCE:1\r\nDTSTAMP:20260101T000000Z\r\n";
    check(&mail(sent), &held, "yes");
    // One date changed before the phone answered: not in the calendar yet.
    check(&mail(&format!("{DATE}{sent}")), &held, "changed");
}

#[test]
fn another_time_at_the_same_version_is_not_what_was_answered() {
    let held = calendar(HOST, YES);
    let mut other = mail("");
    let at = |local: &str, zone: &str| Some(json!({"local":local,"zone":zone}));
    other.start = at("2030-01-01T05:00:00", "America/New_York");
    check(&other, &held, "yes");
    other.start = at("2030-01-01T11:00:00", "UTC");
    check(&other, &held, "view");
}

#[test]
fn sender_text_is_bounded() {
    let long = "x".repeat(300);
    assert_eq!(
        mail(&format!("SUMMARY:{long}\r\n")).title.unwrap().len(),
        200
    );
    let raw = format!(
        "Content-Type: text/calendar\r\n\r\nBEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\n\
         BEGIN:VEVENT\r\nUID:{long}\r\n{START}{HOST}END:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    let parsed = mail_parser::MessageParser::default().parse(&raw).unwrap();
    assert!(read(&parsed, || Ok(None)).is_none());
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
fn a_cancelled_date_without_a_series_leaves_the_others() {
    let dates = calendar(
        HOST,
        &format!(
            "{DATE}STATUS:CANCELLED\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:one\r\n\
             DTSTART:20300103T100000Z\r\nRECURRENCE-ID:20300103T100000Z\r\n{HOST}{OPEN}"
        ),
    );
    check(&mail(DATE), &dates, "cancelled");
    let raw = "RECURRENCE-ID:20300103T100000Z\r\nDTSTART:20300103T100000Z\r\n";
    let other = mail_with_start(raw);
    check(&other, &dates, "ask");
    assert!(answer::offer(&other, &dates, &[ME.into()], 1).would_send());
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
fn another_guest_line_of_ours_can_answer_when_the_invited_alias_is_gone() {
    let mut invite = mail("");
    invite.me = Some("gone@example.org".into());
    let gone = "ATTENDEE:mailto:gone@example.org\r\n";
    let send = |fields: &str| {
        answer::offer(&invite, &calendar(HOST, fields), &[ME.into()], 1).would_send()
    };
    assert!(send(&format!("{gone}{OPEN}")));
    assert!(send(OPEN));
    assert!(!send(gone));
}

#[test]
fn held_without_answer() {
    check(&mail(""), &calendar(HOST, ""), "added");
    let open = calendar(HOST, OPEN);
    let mut invite = mail("");
    check(&invite, &open, "ask");
    invite.end = Some(1);
    check(&invite, &open, "view");
    invite.method = "REPLY".into();
    check(&invite, &calendar(HOST, YES), "view");
}

#[test]
fn a_date_we_do_not_hold_is_a_new_invitation() {
    let held = calendar(HOST, &format!("{DATE}{YES}"));
    check(&mail(DATE), &held, "yes");
    let mut same = mail(DATE);
    same.original = Some(json!({"local":"2030-01-02T05:00:00","zone":"America/New_York"}));
    check(&same, &held, "yes");
    let mut other = mail("RECURRENCE-ID:20300103T100000Z\r\n");
    for (method, expected) in [("REQUEST", "ask"), ("CANCEL", "view")] {
        other.method = method.into();
        let (actual, event) = state(&other, &held, &[ME.into()], 1);
        assert_eq!(actual, expected);
        assert!(event.is_null());
    }
    // The whole series, or a date in a zone nobody described: can't be told.
    for mut mail in [mail(""), mail(DATE)] {
        if mail.original.is_some() {
            mail.original = Some(json!("2030-01-03T10:00:00[Nowhere/Known]"));
        }
        assert_eq!(state(&mail, &held, &[ME.into()], 1), ("view", Value::Null));
    }
}

#[test]
fn a_newer_mail_never_shows_the_answer_to_the_older_one() {
    let held = calendar(HOST, YES);
    let mut moved = mail("SEQUENCE:1\r\n");
    check(&moved, &held, "changed");
    moved.end = Some(1);
    check(&moved, &held, "view");
    // A cancellation counts at the held version too, and until it is applied.
    let mut cancel = mail("");
    cancel.method = "CANCEL".into();
    check(&cancel, &held, "changed");
    let gone = calendar(HOST, "STATUS:CANCELLED\r\n");
    check(&cancel, &gone, "cancelled");
    check(&mail("SEQUENCE:1\r\n"), &gone, "changed");
}

#[test]
fn first_change_of_a_date_goes_by_its_stamp() {
    let series =
        format!("RRULE:FREQ=DAILY;COUNT=3\r\nSEQUENCE:4\r\nDTSTAMP:20260102T000000Z\r\n{YES}");
    let held = calendar(HOST, &series);
    for (stamp, expected) in [("20260103", "changed"), ("20260101", "old")] {
        let date = format!("{DATE}SEQUENCE:1\r\nDTSTAMP:{stamp}T000000Z\r\n");
        check(&mail(&date), &held, expected);
    }
    let same = format!("{DATE}SEQUENCE:4\r\nDTSTAMP:20260102T000000Z\r\n");
    check(&mail(&same), &held, "changed");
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

#[tokio::test]
async fn upgrade_creates_history_without_changing_existing_events() -> Result<()> {
    let (_dir, built) = crate::jmap::submission::scheduled::tests::fixture().await;
    let db = &built.app_state.db;
    db.conn.lock().unwrap().execute_batch(
        "DROP TABLE calendar_invitations;
         DROP INDEX idx_events_uid;
         INSERT INTO calendars(id,account_id,name) VALUES('one',1,'Visits');
         INSERT INTO calendar_events(id,calendar_id,account_id,uid,data) VALUES('event','one',1,'uid','{}');"
    )?;
    db.migrate().await?;
    let n: i64 = db.conn.lock().unwrap().query_row(
        "SELECT count(*) FROM calendar_events e INDEXED BY idx_events_uid
         LEFT JOIN calendar_invitations h ON h.event_id=e.id
         WHERE e.account_id=1 AND e.uid='uid' AND h.event_id IS NULL",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(n, 1);
    Ok(())
}

#[test]
fn organiser_stamp_and_phone_sequence() {
    let mut events = calendar(
        HOST,
        &format!("{YES}SEQUENCE:1\r\nDTSTAMP:20300101T000000Z\r\n"),
    );
    events
        .get_mut("one")
        .unwrap()
        .as_mut()
        .unwrap()
        .history
        .versions
        .insert(
            String::new(),
            crate::db::calendar::invitation::Version {
                sequence: 1,
                stamp: Some(100),
            },
        );
    let mut invite = mail("SEQUENCE:1\r\n");
    for (stamp, expected) in [(99, "old"), (100, "yes"), (101, "changed")] {
        invite.stamp = Some(stamp);
        check(&invite, &events, expected);
    }
    events
        .get_mut("one")
        .unwrap()
        .as_mut()
        .unwrap()
        .event
        .main
        .version
        .sequence = 2;
    check(&invite, &events, "old");
    invite.sequence = 2;
    check(&invite, &events, "yes");
}
