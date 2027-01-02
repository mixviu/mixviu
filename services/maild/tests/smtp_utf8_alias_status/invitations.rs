// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

const PROPERTY: &str = "https://mixviu.ai/jmap/mail:invitation";
const PRIMARY: &str = "bob@example.com";
const ALIAS: &str = "team@example.com";
const HOST: &str = "host@example.org";

fn document(guest: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\n\
         UID:lunch\r\nSEQUENCE:3\r\nDTSTAMP:20260101T000000Z\r\nDTSTART:20990101T100000Z\r\n\
         ORGANIZER;SENT-BY=\"mailto:desk@example.org\":mailto:{HOST}\r\n\
         ATTENDEE:mailto:{guest}\r\nSUMMARY:Lunch\r\nDESCRIPTION:<b>plain</b>\r\n\
         LINK;VALUE=URI:https://example.org/\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

fn calendar(doc: &str) -> String {
    format!("Content-Type: text/calendar; method=CANCEL; charset=utf-8\r\n\r\n{doc}")
}

fn mixed(parts: &[String]) -> String {
    format!(
        "Content-Type: multipart/mixed; boundary=part\r\n\r\n--part\r\n{}--part--\r\n",
        parts.join("--part\r\n")
    )
}

async fn deliver<S: AsyncRead + AsyncWrite + Unpin>(
    io: &mut BufReader<S>,
    subject: &str,
    body: &str,
) -> Result<()> {
    command(io, "MAIL FROM:<alice@example.com>", "250").await?;
    command(io, "RCPT TO:<bob@example.com>", "250").await?;
    command(io, "DATA", "354").await?;
    let data = format!(
        "From: alice@example.com\r\nTo: {PRIMARY}\r\nSubject: {subject}\r\nMIME-Version: 1.0\r\n{body}."
    );
    command(io, &data, "250").await?;
    Ok(())
}

async fn card(built: &BuiltMaild, account: i32, id: mds::ItemId) -> Result<Value> {
    let state = &built.app_state;
    let result = maild::jmap::email::get(
        &state.db,
        &state.mailstore,
        account,
        json!({"ids":[id.0],"properties":[PROPERTY]}),
    )
    .await?;
    assert_eq!(result["list"][0]["id"], id.0.to_string());
    Ok(result["list"][0][PROPERTY].clone())
}

fn empty_calendar(built: &BuiltMaild) -> Result<()> {
    let conn = built.app_state.db.conn.lock().unwrap();
    let count: i64 = conn.query_row("SELECT count(*) FROM calendar_events", [], |r| r.get(0))?;
    assert_eq!(count, 0);
    Ok(())
}

#[tokio::test]
async fn invitation_parts_never_gate_delivery_or_fill_a_calendar() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (built, tls) = fixture(&tmp, None).await?;
    account(&built, "alice@example.com").await?;
    let bob = account(&built, PRIMARY).await?;
    alias(&built, ALIAS, &[PRIMARY], Version::zero()).await?;
    let mut io = authenticated(&built, &tls, "alice@example.com").await?;
    let doc = document(PRIMARY);
    let part = calendar(&doc);
    let encoded = base64::engine::general_purpose::STANDARD.encode(&doc);
    let mut parts = vec!["Content-Type: text/plain\r\n\r\nBody\r\n".to_owned(); 19];
    parts.push(part.clone());
    let twentieth = mixed(&parts);
    parts.insert(0, "Content-Type: text/plain\r\n\r\nMore\r\n".into());
    let too_many = doc.replace(
        "SUMMARY:",
        &format!(
            "{}SUMMARY:",
            "ATTENDEE:mailto:x@example.org\r\n".repeat(129)
        ),
    );
    let duplicate = doc.replace(
        "END:VCALENDAR",
        "BEGIN:VEVENT\r\nUID:other\r\nDTSTART:20990101T100000Z\r\nEND:VEVENT\r\nEND:VCALENDAR",
    );
    let cases = [
        ("primary", part.clone(), Some(PRIMARY)),
        (
            "alias",
            calendar(&document("TEAM@EXAMPLE.COM")),
            Some(ALIAS),
        ),
        (
            "forward",
            calendar(&document("someone@example.net")),
            Some(""),
        ),
        ("twice", mixed(&[part.clone(), part.clone()]), Some(PRIMARY)),
        (
            "named",
            format!("Content-Disposition: attachment; filename=Lunch.ICS\r\n\r\n{doc}"),
            Some(PRIMARY),
        ),
        (
            "base64",
            format!(
                "Content-Type: application/ics\r\nContent-Transfer-Encoding: base64\r\n\r\n{encoded}\r\n"
            ),
            Some(PRIMARY),
        ),
        (
            "quoted",
            format!(
                "Content-Transfer-Encoding: quoted-printable\r\n{}",
                calendar(&doc.replace('=', "=3D").replace("Lunch", "L=75nch"))
            ),
            Some(PRIMARY),
        ),
        (
            "attached",
            mixed(&[format!(
                "Content-Type: message/rfc822\r\n\r\nFrom: {HOST}\r\n{part}"
            )]),
            None,
        ),
        ("twentieth", twentieth, Some(PRIMARY)),
        ("late", mixed(&parts), None),
        ("uids", calendar(&duplicate), None),
        ("todo", calendar(&doc.replace("VEVENT", "VTODO")), None),
        ("limit", calendar(&too_many), None),
        ("charset", part.replace("utf-8", "unknown-test"), None),
        ("broken", calendar("BEGIN:VCALENDAR\r\n"), None),
        (
            "no method",
            calendar(&doc.replace("METHOD:REQUEST\r\n", "")),
            None,
        ),
        (
            "ordinary",
            "Content-Type: text/plain\r\n\r\nBody\r\n".into(),
            None,
        ),
    ];
    for (subject, body, _) in &cases {
        deliver(&mut io, subject, body).await?;
        empty_calendar(&built)?;
    }
    let state = &built.app_state;
    let ms = &state.mailstore;
    let inbox = ms.mailbox_by_role(bob, MailboxRole::Inbox)?.unwrap();
    let rows = ms.list_emails_in_mailbox(bob, inbox, ListOpts::default())?;
    assert_eq!(rows.len(), cases.len());
    let mut seen = std::collections::HashSet::new();
    for row in rows {
        let record = ms.get_email(bob, row.id)?;
        let subject = &record.envelope.subject;
        assert!(seen.insert(subject.clone()));
        let (_, _, expected) = cases.iter().find(|(name, _, _)| name == subject).unwrap();
        let mut value = card(&built, bob, row.id).await?;
        let Some(me) = expected else {
            assert!(value.is_null(), "{subject}: {value}");
            continue;
        };
        let item = value
            .as_object_mut()
            .unwrap_or_else(|| panic!("{subject}"))
            .remove("item")
            .unwrap();
        assert_eq!(item["title"], "Lunch");
        assert_eq!(item["text"], "<b>plain</b>");
        assert!(item.get("links").is_none());
        let me = (!me.is_empty()).then_some(*me);
        assert_eq!(
            value,
            json!({
                "uid":"lunch","method":"REQUEST","sequence":3,"stamp":1767225600,
                "occurrence":null,"organiser":HOST,"sentBy":"desk@example.org","me":me,
                "title":"Lunch","start":{"local":"2099-01-01T10:00:00","zone":"UTC"},
                "at":4_070_944_800_000_i64,"over":false,
                "state":if me.is_some() {"ask"} else {"view"},"event":null,"conflict":null,
                "can":if me.is_some() {json!(["yes","maybe","no","add"])} else {json!(["add"])}
            }),
            "{subject}"
        );
        if subject == "primary" {
            let default =
                maild::jmap::email::get(&state.db, ms, bob, json!({"ids":[row.id.0]})).await?;
            assert!(default["list"][0].get(PROPERTY).is_none());
            let appended = ms.append_emails(
                bob,
                inbox,
                vec![maild::mailstore::EmailImport {
                    blob: record.blob_hash,
                    envelope: record.envelope,
                    in_reply_to: vec![],
                    flags: mds::Flags(0),
                    tags: mds::Tags::new(),
                    received_at: record.received_at,
                }],
            )?;
            assert!(card(&built, bob, appended[0].0).await?.is_null());
        }
    }
    empty_calendar(&built)
}

#[path = "invitations/answers.rs"]
mod answers;

#[tokio::test]
async fn invitation_follows_filings_and_redirect_rechecks_the_guest() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (built, tls) = fixture(&tmp, None).await?;
    account(&built, "alice@example.com").await?;
    let bob = account(&built, PRIMARY).await?;
    let carol = account(&built, "carol@example.com").await?;
    let state = &built.app_state;
    let ms = &state.mailstore;
    maild::sieve::store::put(
        &state.db,
        bob,
        "file",
        r#"require ["copy","fileinto"]; keep; fileinto :copy "Archive"; redirect "carol@example.com";"#,
        None,
    )
    .await?;
    maild::sieve::store::activate(&state.db, bob, "file").await?;
    let mut io = authenticated(&built, &tls, "alice@example.com").await?;
    let raw =
        document(PRIMARY).replace("SUMMARY:", "ATTENDEE:mailto:carol@example.com\r\nSUMMARY:");
    deliver(&mut io, "filings", &calendar(&raw)).await?;
    for (owner, role, me) in [
        (bob, MailboxRole::Inbox, PRIMARY),
        (bob, MailboxRole::Archive, PRIMARY),
        (carol, MailboxRole::Inbox, "carol@example.com"),
    ] {
        let folder = ms.mailbox_by_role(owner, role)?.unwrap();
        let rows = ms.list_emails_in_mailbox(owner, folder, ListOpts::default())?;
        assert_eq!(rows.len(), 1);
        let id = rows[0].id;
        assert_eq!(card(&built, owner, id).await?["me"], me);
        if owner == carol {
            let archive = ms.mailbox_by_role(owner, MailboxRole::Archive)?.unwrap();
            let junk = ms.mailbox_by_role(owner, MailboxRole::Junk)?.unwrap();
            let trash = ms.mailbox_by_role(owner, MailboxRole::Trash)?.unwrap();
            ms.copy_message(owner, id, folder, archive, "copy", false)?;
            assert_eq!(card(&built, owner, id).await?["me"], me);
            for (from, to) in [(archive, junk), (junk, trash), (trash, archive)] {
                ms.move_message(owner, id, from, to, mds::Flags(0), "move")?;
                let value = card(&built, owner, id).await?;
                assert_eq!(value.is_null(), to != archive);
            }
        }
    }
    empty_calendar(&built)
}
