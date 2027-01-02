// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use davproto::ical::invitation::{Answer, read_reply};
use mail_parser::MimeHeaders;
use maild::{db::calendar as db, jmap::calendar as jmap, smtp::queue};
use uuid::Uuid;

const SECOND: &str = "2099-01-02T10:00:00";
const RULE: &str = "RRULE:FREQ=DAILY;COUNT=3\r\n";

struct Guest {
    _dir: tempfile::TempDir,
    built: BuiltMaild,
    account: i32,
    calendar: Uuid,
    mail: mds::ItemId,
}

async fn new_calendar(built: &BuiltMaild, account: i32) -> Result<Uuid> {
    db::create_calendar(
        &built.app_state.db.conn,
        account,
        "Visits",
        None,
        None,
        None,
        &["event"],
    )
    .await
}

async fn message(built: &BuiltMaild, account: i32, subject: &str) -> Result<mds::ItemId> {
    let store = &built.app_state.mailstore;
    let inbox = store.mailbox_by_role(account, MailboxRole::Inbox)?.unwrap();
    for email in store.list_emails_in_mailbox(account, inbox, ListOpts::default())? {
        if store.get_email(account, email.id)?.envelope.subject == subject {
            return Ok(email.id);
        }
    }
    anyhow::bail!("missing mail")
}

async fn set(built: &BuiltMaild, account: i32, args: Value) -> Result<Value> {
    let s = &built.app_state;
    jmap::event_set_with_mail(&s.db, &s.mailstore, &s.aliases_runtime, account, args).await
}

impl Guest {
    async fn new(doc: String) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let (built, tls) = fixture(&dir, None).await?;
        account(&built, "alice@example.com").await?;
        let account = account(&built, PRIMARY).await?;
        let mut io = authenticated(&built, &tls, "alice@example.com").await?;
        let body = format!(
            "Content-Type: text/calendar; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n",
            base64::engine::general_purpose::STANDARD
                .encode(doc)
                .as_bytes()
                .chunks(76)
                .map(|s| std::str::from_utf8(s).unwrap())
                .collect::<Vec<_>>()
                .join("\r\n")
        );
        deliver(&mut io, "Invite", &body).await?;
        let mail = message(&built, account, "Invite").await?;
        let calendar = new_calendar(&built, account).await?;
        Ok(Self {
            _dir: dir,
            built,
            account,
            calendar,
            mail,
        })
    }

    fn create(&self, answer: &str) -> Value {
        json!({"create":{"a":{"calendarId":self.calendar,"invitation":self.mail.0,"answer":answer}}})
    }

    async fn call(&self, args: Value) -> Result<Value> {
        set(&self.built, self.account, args).await
    }

    async fn answer(&self, answer: &str) -> Result<String> {
        let result = self.call(self.create(answer)).await?;
        assert_eq!(
            result["created"]["a"]["calendarId"],
            self.calendar.to_string(),
            "{result}"
        );
        Ok(result["created"]["a"]["id"].as_str().unwrap().to_owned())
    }

    async fn event(&self, id: &str) -> Result<Value> {
        let result =
            jmap::event_get(&self.built.app_state.db, self.account, json!({"ids":[id]})).await?;
        Ok(result["list"][0].clone())
    }

    async fn card(&self) -> Result<Value> {
        card(&self.built, self.account, self.mail).await
    }

    fn counts(&self) -> Result<[i64; 5]> {
        let conn = self.built.app_state.db.conn.lock().unwrap();
        let count = |table: &str| {
            conn.query_row(
                &format!("SELECT count(*) FROM {table} WHERE account_id=?1"),
                [self.account],
                |r| r.get::<_, i64>(0),
            )
        };
        Ok([
            count("calendar_events")?,
            conn.query_row("SELECT count(*) FROM calendar_invitations", [], |r| {
                r.get(0)
            })?,
            count("email_submissions")?,
            conn.query_row("SELECT count(*) FROM smtp_queue", [], |r| r.get(0))?,
            count("submission_rate")?,
        ])
    }

    /// Every body in the mail store, also those that nothing names.
    fn bodies(&self) -> Result<usize> {
        fn count(dir: &std::path::Path) -> Result<usize> {
            let mut n = 0;
            for entry in std::fs::read_dir(dir)? {
                let path = entry?.path();
                n += if path.is_dir() { count(&path)? } else { 1 };
            }
            Ok(n)
        }
        count(&self.built.app_state.mailstore.mds().blobs_root())
    }

    async fn replies(&self) -> Result<Vec<Vec<u8>>> {
        let s = &self.built.app_state;
        let mut bytes = Vec::new();
        for entry in queue::list(&s.db.conn, 20).await? {
            assert_eq!(entry.from_addr, PRIMARY);
            bytes.push(s.mailstore.read_blob(entry.blob_hash.unwrap())?);
        }
        Ok(bytes)
    }

    async fn upload(&self, doc: &str) -> Result<()> {
        let data = davproto::ical::parse_dav_ics(doc, None)?.data;
        db::conditional_upsert_event_by_uid(
            &self.built.app_state.db.conn,
            self.account,
            self.calendar,
            "lunch",
            &data,
            &Default::default(),
        )
        .await?;
        Ok(())
    }
}

fn reply(bytes: &[u8]) -> Result<davproto::ical::invitation::Reply> {
    let mail = mail_parser::MessageParser::default().parse(bytes).unwrap();
    assert_eq!(mail.parts.len(), 3);
    assert!(mail.parts[0].is_content_type("multipart", "alternative"));
    assert!(mail.parts[1].is_content_type("text", "plain"));
    assert!(mail.parts[2].is_content_type("text", "calendar"));
    assert_eq!(
        mail.parts[2].content_type().unwrap().attribute("method"),
        Some("REPLY")
    );
    read_reply(std::str::from_utf8(mail.parts[2].contents())?)
}

#[tokio::test]
async fn three_changes_have_strictly_increasing_stamps() -> Result<()> {
    let g = Guest::new(document(PRIMARY)).await?;
    let first = g.call(g.create("yes")).await?;
    assert_eq!(first["created"]["a"]["sent"], true, "{first}");
    let id = first["created"]["a"]["id"].as_str().unwrap().to_owned();
    for (answer, sent) in [("yes", false), ("no", true), ("yes", true)] {
        let result = g
            .call(json!({"update":{(id.as_str()):{"answer":answer}}}))
            .await?;
        assert_eq!(result["updated"][&id], json!({"sent":sent}), "{result}");
    }
    assert_eq!(g.counts()?, [1, 1, 3, 3, 3]);
    let mut stamp = 0;
    for (bytes, answer) in g
        .replies()
        .await?
        .iter()
        .zip([Answer::Yes, Answer::No, Answer::Yes])
    {
        let r = reply(bytes)?;
        assert_eq!(r.guest, PRIMARY);
        assert_eq!(r.answer, answer);
        assert_eq!(r.version.sequence, 3);
        let next = r.version.stamp.unwrap();
        assert!(next > stamp);
        stamp = next;
    }
    let card = g.card().await?;
    assert_eq!(card["event"]["told"]["answer"], "yes");
    // 1 January 2099, 10:00 UTC.
    assert_eq!(card["at"], 4_070_944_800_000_i64, "{card}");
    assert_eq!(g.event(&id).await?["told"]["answer"], "yes");
    Ok(())
}

#[tokio::test]
async fn lost_result_and_repeated_create_are_silent() -> Result<()> {
    let g = Guest::new(document(PRIMARY)).await?;
    drop(g.call(g.create("maybe")).await?);
    let id = g.answer("maybe").await?;
    let mut replay = g.create("maybe");
    replay["create"]["a"]["calendarId"] = json!(Uuid::new_v4());
    assert_eq!(g.call(replay).await?["created"]["a"]["id"], id);
    assert_eq!(g.counts()?, [1, 1, 1, 1, 1]);
    g.call(json!({"destroy":[id]})).await?;
    assert_eq!(g.counts()?, [0, 0, 1, 1, 1]);
    assert_ne!(g.answer("maybe").await?, id);
    assert_eq!(g.counts()?, [1, 1, 2, 2, 2]);
    Ok(())
}

#[tokio::test]
async fn concurrent_answers_count_changes_only() -> Result<()> {
    for (other, count) in [("yes", 1), ("no", 2)] {
        let g = Guest::new(document(PRIMARY)).await?;
        let (a, b) = tokio::join!(g.answer("yes"), g.answer(other));
        assert_eq!(a?, b?);
        assert_eq!(g.counts()?, [1, 1, count, count, count]);
    }
    Ok(())
}

#[tokio::test]
async fn held_version_and_ownership_refusals_are_silent() -> Result<()> {
    let doc = document(PRIMARY);
    let g = Guest::new(doc.clone()).await?;
    let saved = davproto::ical::invitation::prepare(&doc, None)?;
    for (change, state, kind, conflict) in [
        (
            saved.replace("SEQUENCE:3", "SEQUENCE:2"),
            "changed",
            "invitationChanged",
            None,
        ),
        (
            saved.replace("SEQUENCE:3", "SEQUENCE:4"),
            "old",
            "invalidProperties",
            None,
        ),
        (
            saved.replace("T100000", "T110000"),
            "view",
            "invalidProperties",
            None,
        ),
        (
            saved.replace(HOST, PRIMARY),
            "view",
            "invalidProperties",
            Some("own"),
        ),
        (
            saved.replace(HOST, "other@example.org"),
            "view",
            "invalidProperties",
            Some("organiser"),
        ),
        (
            saved.replace("SUMMARY:", "STATUS:CANCELLED\r\nSUMMARY:"),
            "cancelled",
            "invalidProperties",
            None,
        ),
    ] {
        g.upload(&change).await?;
        let card = g.card().await?;
        assert_eq!(card["state"], state, "{card}");
        assert_eq!(card["conflict"], json!(conflict));
        assert_eq!(card["can"], json!([]));
        for answer in ["add", "yes"] {
            let result = g.call(g.create(answer)).await?;
            assert_eq!(result["notCreated"]["a"]["type"], kind, "{result}");
            assert_eq!(g.counts()?, [1, 0, 0, 0, 0]);
        }
    }
    Ok(())
}

#[tokio::test]
async fn mixed_fields_reserved_keys_and_open_resend_are_refused() -> Result<()> {
    let g = Guest::new(document(PRIMARY)).await?;
    let mut args = g.create("yes");
    args["create"]["a"]["title"] = json!("Changed");
    let result = g.call(args).await?;
    let error = &result["notCreated"]["a"];
    assert_eq!(error["type"], "invalidProperties");
    assert!(
        error["properties"]
            .as_array()
            .unwrap()
            .contains(&json!("title"))
    );
    let s = &g.built.app_state;
    let result=maild::jmap::submission::set(&s.db,&s.mailstore,&s.aliases_runtime,g.account,
        json!({"create":{"a":{"emailId":g.mail.0,"https://mixviu.ai/jmap/mail:key":"invitation:client"}}})).await?;
    assert_eq!(result["notCreated"]["a"]["type"], "invalidProperties");
    assert_eq!(g.counts()?, [0; 5]);
    let id = g.answer("add").await?;
    for patch in [json!({"resend":true}), json!({"answer":"no","item":{}})] {
        let result = g.call(json!({"update":{(id.as_str()):patch}})).await?;
        assert_eq!(result["notUpdated"][&id]["type"], "invalidProperties");
    }
    assert_eq!(g.counts()?, [1, 1, 0, 0, 0]);
    Ok(())
}

#[tokio::test]
async fn failure_after_enqueue_rolls_back_mail_and_reservation() -> Result<()> {
    let g = Guest::new(document(PRIMARY)).await?;
    g.built.app_state.db.conn.lock().unwrap().execute_batch(
        "CREATE TRIGGER fail_answer BEFORE INSERT ON calendar_invitations BEGIN SELECT RAISE(ABORT,'stop'); END;"
    )?;
    let result = g.call(g.create("yes")).await?;
    assert_eq!(result["notCreated"]["a"]["type"], "serverFail");
    assert_eq!(g.counts()?, [0; 5]);
    Ok(())
}

#[tokio::test]
async fn detached_invitation_joins_only_the_missing_date() -> Result<()> {
    let doc = document(PRIMARY).replace("DTSTART:", "RECURRENCE-ID:20990102T100000Z\r\nDTSTART:");
    let g = Guest::new(doc.clone()).await?;
    let first = doc.replace("0102T", "0101T");
    g.upload(&davproto::ical::invitation::prepare(
        &first,
        Some((PRIMARY, Answer::No)),
    )?)
    .await?;
    let card = g.card().await?;
    assert_eq!(card["state"], "ask");
    assert!(card["event"].is_null());
    let id = g.answer("yes").await?;
    assert_eq!(g.answer("yes").await?, id);
    let event = g.event(&id).await?;
    assert_eq!(
        event["item"]["changes"][SECOND]["told"]["answer"], "yes",
        "{event}"
    );
    assert!(
        event["data"]["mix:rawICalendar"]
            .as_str()
            .unwrap()
            .contains("PARTSTAT=DECLINED")
    );
    assert_eq!(g.counts()?, [1, 1, 1, 1, 1]);
    Ok(())
}

#[tokio::test]
async fn an_answer_needs_a_calendar_that_takes_events() -> Result<()> {
    let g = Guest::new(document(PRIMARY)).await?;
    // Neither calendar has a time zone of its own.
    let conn = &g.built.app_state.db.conn;
    let todos = db::create_calendar(conn, g.account, "To do", None, None, None, &["todo"]).await?;
    for calendar in [todos, Uuid::new_v4()] {
        let mut args = g.create("yes");
        args["create"]["a"]["calendarId"] = json!(calendar);
        let error = g.call(args).await?["notCreated"]["a"].clone();
        assert_eq!(error["type"], "invalidProperties", "{error}");
        assert_eq!(error["properties"], json!(["calendarId"]));
        assert_eq!(g.counts()?, [0; 5]);
    }
    Ok(())
}

#[tokio::test]
async fn a_single_date_says_what_was_told() -> Result<()> {
    let doc = document(PRIMARY).replace("DTSTART:", "RECURRENCE-ID:20990102T100000Z\r\nDTSTART:");
    let g = Guest::new(doc).await?;
    let id = g.answer("maybe").await?;
    let event = g.event(&id).await?;
    assert_eq!(event["answer"], "maybe", "{event}");
    assert_eq!(event["told"]["answer"], "maybe", "{event}");
    assert_eq!(g.card().await?["event"]["told"]["answer"], "maybe");
    Ok(())
}

#[tokio::test]
async fn only_an_invitation_to_the_account_names_a_trusted_sender() -> Result<()> {
    for (guest, trusted) in [(HOST, false), (PRIMARY, true)] {
        let g = Guest::new(document(guest)).await?;
        let id = g.answer("add").await?;
        let data: String = g.built.app_state.db.conn.lock().unwrap().query_row(
            "SELECT data FROM calendar_invitations WHERE event_id=?1",
            [id],
            |r| r.get(0),
        )?;
        let data: Value = serde_json::from_str(&data)?;
        assert_eq!(data["sender"] == "alice@example.com", trusted, "{data}");
        assert_eq!(data["mail"].is_string(), trusted, "{data}");
    }
    Ok(())
}

#[tokio::test]
async fn a_broken_history_stops_answers_but_not_reading() -> Result<()> {
    let g = Guest::new(document(PRIMARY)).await?;
    let id = g.answer("maybe").await?;
    g.built.app_state.db.conn.lock().unwrap().execute(
        "UPDATE calendar_invitations SET data='{'",
        [],
    )?;
    let counts = g.counts()?;
    let event = g.event(&id).await?;
    assert_eq!(event["answer"], "maybe", "{event}");
    let result = g
        .call(json!({"update":{(id.as_str()):{"answer":"yes"}}}))
        .await;
    assert!(
        result.as_ref().map_or(true, |r| r["updated"][&id].is_null()),
        "{result:?}"
    );
    assert_eq!(g.counts()?, counts);
    Ok(())
}

#[tokio::test]
async fn an_answer_by_id_uses_a_guest_line_that_is_still_ours() -> Result<()> {
    let second = format!("ATTENDEE:mailto:{PRIMARY}\r\nSUMMARY:");
    let g = Guest::new(document(PRIMARY)).await?;
    let id = g.answer("add").await?;
    g.upload(
        &davproto::ical::invitation::prepare(&document("gone@example.com"), None)?
            .replace("SUMMARY:", &second),
    )
    .await?;
    g.built.app_state.db.conn.lock().unwrap().execute(
        "UPDATE calendar_invitations SET data=json_set(data,'$.me','gone@example.com')",
        [],
    )?;
    let result = g
        .call(json!({"update":{(id.as_str()):{"answer":"yes"}}}))
        .await?;
    assert_eq!(result["updated"][&id]["sent"], true, "{result}");
    assert_eq!(reply(&g.replies().await?[0])?.guest, PRIMARY);
    Ok(())
}

#[tokio::test]
async fn admission_failures_leave_every_table_untouched() -> Result<()> {
    let g = Guest::new(document(PRIMARY)).await?;
    let baseline = g.counts()?;
    assert_eq!(baseline, [0; 5]);
    let bodies = g.bodies()?;
    assert!(bodies > 0);
    for (policy, kind) in [
        ("password='!locked'", "forbiddenToSend"),
        ("password='x',send_rate=0", "tooManyRequests"),
        ("send_rate=NULL,allowed_recipients='[]'", "forbiddenToSend"),
        ("allowed_recipients='\"contacts\"'", "forbiddenToSend"),
    ] {
        g.built.app_state.db.conn.lock().unwrap().execute(
            &format!("UPDATE accounts SET {policy} WHERE id=?1"),
            [g.account],
        )?;
        assert_eq!(g.card().await?["can"], json!(["add"]));
        let result = g.call(g.create("yes")).await?;
        let error = &result["notCreated"]["a"];
        assert_eq!(error["type"], kind, "{result}");
        if policy.contains("contacts") {
            assert_eq!(error["missingContacts"], json!([HOST]));
        }
        assert_eq!(g.counts()?, baseline);
        assert_eq!(g.bodies()?, bodies);
    }
    g.built.app_state.db.conn.lock().unwrap().execute(
        "UPDATE accounts SET allowed_recipients=NULL WHERE id=?1",
        [g.account],
    )?;
    let mut stale = g.create("yes");
    stale["ifInState"] = json!("stale");
    assert!(g.call(stale).await.is_err());
    assert_eq!((g.counts()?, g.bodies()?), (baseline, bodies));
    let id = g.answer("add").await?;
    assert_eq!(g.card().await?["state"], "added");
    assert!(g.event(&id).await?["told"].is_null());
    assert_eq!(g.counts()?, [1, 1, 0, 0, 0]);
    Ok(())
}

#[tokio::test]
async fn over_or_forwarded_only_allows_add() -> Result<()> {
    for (doc, kind) in [
        (document(PRIMARY).replace("2099", "2020"), "eventOver"),
        (document(HOST), "invalidProperties"),
        (
            document(PRIMARY).replace("REQUEST", "PUBLISH"),
            "invalidProperties",
        ),
    ] {
        let g = Guest::new(doc).await?;
        let card = g.card().await?;
        assert_eq!(card["can"], json!(["add"]));
        assert_eq!(card["over"], kind == "eventOver", "{card}");
        assert_eq!(
            g.call(g.create("yes")).await?["notCreated"]["a"]["type"],
            kind
        );
        assert_eq!(g.counts()?, [0; 5]);
        g.answer("add").await?;
        assert_eq!(g.counts()?, [1, 1, 0, 0, 0]);
    }
    Ok(())
}

#[tokio::test]
async fn one_date_stays_independent_even_when_series_agrees() -> Result<()> {
    let g = Guest::new(document(PRIMARY).replace("SUMMARY:", &format!("{RULE}SUMMARY:"))).await?;
    let mut args = g.create("no");
    args["create"]["a"]["occurrence"] = json!("2099-01-20T10:00:00");
    assert_eq!(
        g.call(args.clone()).await?["notCreated"]["a"]["properties"],
        json!(["occurrence"])
    );
    assert_eq!(g.counts()?, [0; 5]);
    args["create"]["a"]["occurrence"] = json!(SECOND);
    let result = g.call(args).await?;
    let id = result["created"]["a"]["id"].as_str().unwrap();
    assert_eq!(
        reply(&g.replies().await?[0])?.original.unwrap().key(),
        SECOND
    );
    for answer in ["maybe", "no", "yes", "yes"] {
        g.answer(answer).await?;
        let event = g.event(id).await?;
        assert_eq!(event["answer"], answer);
        assert_eq!(event["item"]["changes"][SECOND]["told"]["answer"], "no");
        assert!(
            event["data"]["mix:rawICalendar"]
                .as_str()
                .unwrap()
                .contains("PARTSTAT=DECLINED")
        );
    }
    assert_eq!(g.counts()?, [1, 1, 4, 4, 4]);
    Ok(())
}

#[tokio::test]
async fn a_date_answered_like_its_series_keeps_that_answer() -> Result<()> {
    for own_line in ["", "ATTENDEE;PARTSTAT=ACCEPTED:mailto:GUEST\r\n"] {
        let series = document(PRIMARY).replace("SUMMARY:", &format!("{RULE}SUMMARY:"));
        let g = Guest::new(series.clone()).await?;
        let id = g.answer("yes").await?;
        let accepted = davproto::ical::invitation::prepare(&series, Some((PRIMARY, Answer::Yes)))?;
        let moved = format!(
            "END:VEVENT\r\nBEGIN:VEVENT\r\nUID:lunch\r\nSEQUENCE:3\r\n\
             DTSTAMP:20260101T000000Z\r\nRECURRENCE-ID:20990102T100000Z\r\n\
             DTSTART:20990102T110000Z\r\n{}SUMMARY:Later lunch\r\nEND:VEVENT\r\nEND:VCALENDAR",
            own_line.replace("GUEST", PRIMARY)
        );
        g.upload(&accepted.replace("END:VEVENT\r\nEND:VCALENDAR", &moved))
            .await?;
        let one = json!({"update":{(id.as_str()):{"answer":"yes","occurrence":SECOND}}});
        assert_eq!(g.call(one.clone()).await?["updated"][&id]["sent"], true);
        let counts = g.counts()?;
        g.call(one).await?;
        assert_eq!(g.counts()?, counts, "told once");
        g.call(json!({"update":{(id.as_str()):{"answer":"no"}}}))
            .await?;
        let event = g.event(&id).await?;
        assert_eq!(event["answer"], "no");
        let raw = event["data"]["mix:rawICalendar"].as_str().unwrap();
        let (main, date) = raw.split_once("RECURRENCE-ID").unwrap();
        assert!(main.contains("PARTSTAT=DECLINED"), "{raw}");
        assert!(date.contains("PARTSTAT=ACCEPTED"), "{raw}");
        assert!(!date.contains("PARTSTAT=DECLINED"), "{raw}");
    }
    Ok(())
}

#[tokio::test]
async fn a_cancelled_date_says_so() -> Result<()> {
    let series = document(PRIMARY).replace("SUMMARY:", &format!("{RULE}SUMMARY:"));
    let g = Guest::new(series.clone()).await?;
    let id = g.answer("yes").await?;
    let accepted = davproto::ical::invitation::prepare(&series, Some((PRIMARY, Answer::Yes)))?;
    let one = accepted.replace(
        "END:VEVENT\r\nEND:VCALENDAR",
        "END:VEVENT\r\nBEGIN:VEVENT\r\nUID:lunch\r\nDTSTAMP:20260101T000000Z\r\n\
         RECURRENCE-ID:20990102T100000Z\r\nDTSTART:20990102T100000Z\r\n\
         STATUS:CANCELLED\r\nEND:VEVENT\r\nEND:VCALENDAR",
    );
    let all = accepted.replace("SUMMARY:", "STATUS:CANCELLED\r\nSUMMARY:");
    for doc in [one, all] {
        g.upload(&doc).await?;
        let counts = g.counts()?;
        let result = g
            .call(json!({"update":{(id.as_str()):{"answer":"no","occurrence":SECOND}}}))
            .await?;
        let refused = &result["notUpdated"][&id];
        assert_eq!(refused["properties"], json!(["answer"]), "{result}");
        assert!(
            refused["description"]
                .as_str()
                .unwrap()
                .contains("cancelled")
        );
        assert_eq!(g.counts()?, counts);
    }
    Ok(())
}

#[tokio::test]
async fn an_answer_to_one_date_keeps_the_quiet_add_of_the_series() -> Result<()> {
    let g = Guest::new(document(PRIMARY).replace("SUMMARY:", &format!("{RULE}SUMMARY:"))).await?;
    let id = g.answer("add").await?;
    let result = g
        .call(json!({"update":{(id.as_str()):{"answer":"no","occurrence":SECOND}}}))
        .await?;
    assert_eq!(result["updated"][&id]["sent"], true, "{result}");
    assert_eq!(g.card().await?["state"], "added");
    g.answer("yes").await?;
    assert_eq!(g.card().await?["state"], "yes");
    Ok(())
}

#[tokio::test]
async fn phone_and_changed_organiser() -> Result<()> {
    let doc = document(PRIMARY);
    let g = Guest::new(doc.clone()).await?;
    let accepted = davproto::ical::invitation::prepare(&doc, Some((PRIMARY, Answer::Yes)))?;
    g.upload(&accepted).await?;
    let id = g.answer("yes").await?;
    assert_eq!(g.counts()?, [1, 1, 0, 0, 0]);
    assert!(g.event(&id).await?["told"].is_null());
    g.call(json!({"update":{(id.as_str()):{"resend":true}}}))
        .await?;
    assert_eq!(g.counts()?, [1, 1, 1, 1, 1]);
    let declined = accepted
        .replace("ACCEPTED", "DECLINED")
        .replace("20260101", "20980101");
    g.upload(&declined).await?;
    assert_eq!(g.card().await?["state"], "no");
    assert!(g.event(&id).await?["told"].is_null());
    g.answer("no").await?;
    assert_eq!(g.counts()?, [1, 1, 1, 1, 1]);
    g.upload(&declined.replace(HOST, "new@example.net")).await?;
    assert_eq!(g.card().await?["conflict"], "organiser");
    assert!(g.card().await?["can"].as_array().unwrap().is_empty());
    let result = g
        .call(json!({"update":{(id.as_str()):{"answer":"maybe"}}}))
        .await?;
    assert!(result["updated"].get(&id).is_some(), "{result}");
    assert_eq!(g.counts()?, [1, 1, 2, 2, 2]);
    let rows = queue::list(&g.built.app_state.db.conn, 3).await?;
    assert_eq!(rows[1].to_addrs, ["new@example.net"]);
    Ok(())
}

#[tokio::test]
async fn reply_bounds_untrusted_headers_and_round_trips_international_domain() -> Result<()> {
    let host = "host@bücher.example.org";
    let title = format!("Café \"Hi\"\\nBcc: x@example.org {}", "é".repeat(2000));
    let doc = document(PRIMARY)
        .replace(HOST, host)
        .replace("Lunch", &title);
    let g = Guest::new(doc).await?;
    g.answer("maybe").await?;
    let bytes = g.replies().await?.remove(0);
    let mail = mail_parser::MessageParser::default().parse(&bytes).unwrap();
    assert!(mail.bcc().is_none());
    assert!(mail.message_id().is_some() && mail.date().is_some());
    assert!(mail.subject().unwrap().starts_with("Tentative: Café"));
    assert!(mail.subject().unwrap().chars().count() <= 220);
    assert_eq!(
        mail.from().unwrap().first().unwrap().address(),
        Some(PRIMARY)
    );
    assert_eq!(mail.to().unwrap().first().unwrap().address(), Some(host));
    assert_eq!(reply(&bytes)?.answer, Answer::Maybe);
    Ok(())
}

#[tokio::test]
async fn shared_alias_answers_independently_and_is_verified_on_local_delivery() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let (built, tls) = fixture(&tmp, Some(listener.local_addr()?)).await?;
    let alice = account(&built, "alice@example.com").await?;
    let bob = account(&built, PRIMARY).await?;
    let carol = account(&built, "carol@example.com").await?;
    alias(
        &built,
        ALIAS,
        &[PRIMARY, "carol@example.com"],
        Version::zero(),
    )
    .await?;
    let mut io = authenticated(&built, &tls, "alice@example.com").await?;
    let doc = document(ALIAS).replace(HOST, "alice@example.com");
    command(&mut io, "MAIL FROM:<alice@example.com>", "250").await?;
    command(&mut io, "RCPT TO:<team@example.com>", "250").await?;
    command(&mut io, "DATA", "354").await?;
    command(
        &mut io,
        &format!(
            "From: alice@example.com\r\nTo: {ALIAS}\r\nSubject: Invite\r\nMIME-Version: 1.0\r\n{}.",
            calendar(&doc)
        ),
        "250",
    )
    .await?;
    for (owner, answer) in [(bob, "yes"), (carol, "no")] {
        let mail = message(&built, owner, "Invite").await?;
        let value = card(&built, owner, mail).await?;
        assert_eq!(value["state"], "ask");
        assert_eq!(value["me"], ALIAS);
        let calendar = new_calendar(&built, owner).await?;
        let result = set(
            &built,
            owner,
            json!({"create":{"a":{"calendarId":calendar,"invitation":mail.0,"answer":answer}}}),
        )
        .await?;
        assert!(result["created"]["a"]["id"].is_string(), "{result}");
        let subject = if answer == "yes" {
            "Accepted: Lunch"
        } else {
            "Declined: Lunch"
        };
        let received = timeout(Duration::from_secs(30), async {
            loop {
                if let Ok(id) = message(&built, alice, subject).await {
                    break id;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
        let record = built.app_state.mailstore.get_email(alice, received)?;
        assert_eq!(record.verified_from.unwrap().address, ALIAS);
    }
    Ok(())
}
