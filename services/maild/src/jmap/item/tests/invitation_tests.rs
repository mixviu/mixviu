// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::mailstore::{DeliveryMetadata, EmailImport, MailStore};
use rusqlite::ffi;
use std::ffi::{CStr, c_void};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Reads<'a>(&'a Db, Box<AtomicUsize>);

impl<'a> Reads<'a> {
    fn trace(db: &'a Db) -> Self {
        unsafe extern "C" fn record(
            _: std::ffi::c_uint,
            context: *mut c_void,
            statement: *mut c_void,
            _: *mut c_void,
        ) -> std::ffi::c_int {
            // SAFETY: SQLite owns the live statement. Reads owns the counter.
            let sql = unsafe { ffi::sqlite3_sql(statement.cast()) };
            if !sql.is_null()
                && unsafe { CStr::from_ptr(sql) }
                    .to_bytes()
                    .starts_with(b"SELECT")
            {
                unsafe { &*context.cast::<AtomicUsize>() }.fetch_add(1, Ordering::Relaxed);
            }
            0
        }
        let mut reads = Box::new(AtomicUsize::new(0));
        let conn = db.conn.lock().unwrap();
        // SAFETY: keep the boxed counter alive until the callback is removed.
        let rc = unsafe {
            ffi::sqlite3_trace_v2(
                conn.handle(),
                ffi::SQLITE_TRACE_STMT,
                Some(record),
                std::ptr::from_mut(&mut *reads).cast(),
            )
        };
        assert_eq!(rc, ffi::SQLITE_OK);
        Self(db, reads)
    }
}

impl Drop for Reads<'_> {
    fn drop(&mut self) {
        let conn = self.0.conn.lock().unwrap();
        // SAFETY: remove the callback under the same lock before freeing its data.
        unsafe { ffi::sqlite3_trace_v2(conn.handle(), 0, None, std::ptr::null_mut()) };
    }
}

#[tokio::test]
async fn fifty_invitations_share_one_lookup_and_calendar_changes_refresh_the_page() -> Result<()> {
    let (_dir, db, store, calendar) = event_fixture().await;
    let inbox = store.create_mailbox(
        1,
        "Inbox",
        None,
        mds::ContainerAttrs {
            special_use: Some("\\Inbox".into()),
            subscribed: false,
            extra: json!({}),
        },
    )?;
    let doc = |i| {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:u{i}\r\n\
         DTSTART:20990101T100000Z\r\nORGANIZER:mailto:host@example.org\r\n\
         ATTENDEE;PARTSTAT=ACCEPTED:mailto:owner@example.org\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    };
    for i in 0..50 {
        let raw = format!(
            "Content-Type: text/calendar\r\n\r\n{}",
            doc(i).replace("BEGIN:VEVENT", "METHOD:REQUEST\r\nBEGIN:VEVENT")
        );
        let message = mail_parser::MessageParser::default().parse(&raw).unwrap();
        let invitation = crate::jmap::invitation::read(&message, || Ok(None))
            .unwrap()
            .for_mailbox(&db, "owner@example.org")
            .await;
        store.append_delivery(
            1,
            inbox,
            EmailImport {
                blob: store.put_blob(raw.as_bytes())?,
                envelope: crate::jmap::email::build_envelope(&message),
                in_reply_to: vec![],
                flags: mds::Flags(mds::Flags::SEEN),
                tags: mds::Tags::new(),
                received_at: i,
            },
            None,
            Some(&DeliveryMetadata {
                verified_from: None,
                invitation,
            }),
        )?;
    }
    let page = |limit| {
        query(
            &db,
            &store,
            1,
            json!({"sides":["past"],"show":["mail"],"limit":limit}),
        )
    };
    // The first query starts an asynchronous index build on this connection.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while page(1).await?["indexPending"] == true {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    let reads = Reads::trace(&db);
    let single = page(1).await?;
    let one = reads.1.swap(0, Ordering::Relaxed);
    let before = page(50).await?;
    assert!(one > 0);
    assert_eq!(reads.1.load(Ordering::Relaxed), one);
    drop(reads);
    let rows = before["past"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 50);
    assert_eq!(single["past"]["rows"][0], rows[0]);
    assert!(
        rows.iter()
            .all(|row| row["invitation"]["state"] == "ask" && row["unread"] == false)
    );

    crate::db::calendar::conditional_upsert_event_by_uid(
        &db.conn,
        1,
        calendar,
        "u49",
        &json!({(davproto::ical::RAW_ICAL_KEY):doc(49)}),
        &Default::default(),
    )
    .await?;
    let after = page(50).await?;
    assert_eq!(before["states"]["Email"], after["states"]["Email"]);
    assert_ne!(
        before["states"]["CalendarEvent"],
        after["states"]["CalendarEvent"]
    );
    assert_eq!(after["past"]["rows"][0]["invitation"]["state"], "yes");
    assert_eq!(after["past"]["rows"][0]["unread"], false);
    let get = crate::jmap::calendar::event_get(&db, 1, json!({})).await?;
    assert_eq!(get["list"][0]["item"]["organiser"]["me"], false);
    assert_eq!(get["list"][0]["answer"], "yes");
    let prop = crate::jmap::invitation::PROPERTY;
    let mail = crate::jmap::email::get(
        &db,
        &store,
        1,
        json!({"ids":[rows[0]["id"]],"properties":[prop]}),
    )
    .await?;
    let card = &mail["list"][0][prop];
    assert_eq!(card["state"], "yes");
    assert_eq!(card["event"]["id"], get["list"][0]["id"]);
    assert_eq!(card["event"]["answer"], "yes");

    // Both forms of an international domain are the same guest.
    let forms = ["owner@b\u{fc}cher.example", "owner@xn--bcher-kva.example"];
    for (guest, mailbox) in [(forms[0], forms[1]), (forms[1], forms[0])] {
        let raw = format!(
            "Content-Type: text/calendar; charset=utf-8\r\n\r\n{}",
            doc(60)
                .replace("BEGIN:VEVENT", "METHOD:REQUEST\r\nBEGIN:VEVENT")
                .replace("owner@example.org", guest)
        );
        let message = mail_parser::MessageParser::default().parse(&raw).unwrap();
        let read = crate::jmap::invitation::read(&message, || Ok(None)).unwrap();
        let summary = read.for_mailbox(&db, mailbox).await.unwrap();
        let summary: Value = serde_json::from_str(&summary)?;
        assert_eq!(summary["me"], guest);
    }

    // Without the account's addresses every state would be wrong: fail instead.
    let conn = rusqlite::Connection::open_in_memory()?;
    let broken = ::props::sqlite::SqliteStore::new("maild", conn)?;
    assert!(db.aliases.set(std::sync::Arc::new(broken)).is_ok());
    assert!(page(50).await.is_err());
    assert!(
        crate::jmap::calendar::event_get(&db, 1, json!({}))
            .await
            .is_err()
    );
    Ok(())
}
