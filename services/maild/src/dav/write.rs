// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! PUT + DELETE on object resources — ETag-guarded writes (RFC 4791 §5.3
//! / RFC 6352 §6.3).
//!
//! Preconditions (`If-None-Match: *` create-only; `If-Match: <etag>`
//! conditional) are parsed here but **evaluated inside the DB lock** by
//! `db::conditional_*` — so the read-check-write is atomic and two
//! concurrent conditional writers can't both pass. A successful write
//! records the changelog and pushes a JMAP `StateChange` so EventSource
//! clients observe DAV-originated changes too.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use uuid::Uuid;

use crate::db::calendar::EventPutOutcome;
use crate::db::contact::{ContactMetadata, MAX_CARD_BYTES};
use crate::db::{self, DavPrecondition, DeleteOutcome, IfClause, UpsertOutcome};
use crate::jmap::{AppState, StateChange};

use super::href::Resource;

// ── precondition parsing (evaluation happens in the DB layer) ────────────

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// Parse one `If-Match`/`If-None-Match` header value into an [`IfClause`].
fn parse_if_clause(v: &str) -> IfClause {
    if v.trim() == "*" {
        IfClause::Star
    } else {
        IfClause::Tags(
            v.split(',')
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .collect(),
        )
    }
}

/// Build a [`DavPrecondition`] from the request headers.
fn parse_precondition(headers: &HeaderMap) -> DavPrecondition {
    DavPrecondition {
        if_match: header_str(headers, "if-match").map(parse_if_clause),
        if_none_match: header_str(headers, "if-none-match").map(parse_if_clause),
    }
}

// ── PUT ─────────────────────────────────────────────────────────────────

pub async fn put(
    state: &Arc<AppState>,
    account: i32,
    resource: &Resource,
    headers: &HeaderMap,
    body: &[u8],
) -> Response {
    match resource {
        Resource::CalendarObject {
            calendar_id, uid, ..
        } => {
            let response = put_event(&state.db, account, calendar_id, uid, headers, body).await;
            if response.status().is_success() {
                notify_state(state, account, "CalendarEvent").await;
            }
            response
        }
        Resource::AddressbookObject { book_id, uid, .. } => {
            put_contact(state, account, book_id, uid, headers, body).await
        }
        _ => super::method_not_allowed(),
    }
}

pub(crate) async fn put_event(
    db: &db::Db,
    account: i32,
    calendar_id: &str,
    uid: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> Response {
    let Ok(cal_uuid) = calendar_id.parse::<Uuid>() else {
        return super::not_found();
    };
    if davproto::ical::check_size(body.len()).is_err() {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(body_str) = std::str::from_utf8(body) else {
        return unprocessable();
    };
    let parsed = match davproto::ical::parse_dav_ics(body_str, None) {
        Ok(p) => p,
        Err(e) if e.is::<davproto::ical::ItemLimit>() => {
            return StatusCode::PAYLOAD_TOO_LARGE.into_response();
        }
        Err(e) => {
            tracing::debug!(target: "maild::dav", error = %e, "PUT: invalid iCalendar");
            return unprocessable();
        }
    };
    let precond = parse_precondition(headers);
    let outcome = db::calendar::conditional_upsert_event_by_uid(
        &db.conn,
        account,
        cal_uuid,
        uid,
        &parsed.data,
        &precond,
    )
    .await;
    match outcome {
        Ok(EventPutOutcome::Stored { created, etag, .. }) => write_ok(created, &etag),
        Ok(EventPutOutcome::PreconditionFailed) => precondition_failed(),
        Ok(EventPutOutcome::CollectionMissing) => super::not_found(),
        Err(e) if e.is::<db::calendar::KindNotAllowed>() => (
            StatusCode::FORBIDDEN,
            [(header::CONTENT_TYPE, "application/xml; charset=utf-8")],
            r#"<D:error xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><C:supported-calendar-component/></D:error>"#,
        ).into_response(),
        Err(e) => {
            tracing::warn!(target: "maild::dav", error = %e, "PUT: upsert failed");
            super::server_error()
        }
    }
}

async fn put_contact(
    state: &Arc<AppState>,
    account: i32,
    book_id: &str,
    uid: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> Response {
    let Ok(book_uuid) = book_id.parse::<Uuid>() else {
        return super::not_found();
    };
    if body.len() > MAX_CARD_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let parsed = match davproto::vcard::parse_vcf_bytes(body) {
        Ok(p) => p,
        Err(e) => {
            tracing::debug!(target: "maild::dav", error = %e, "PUT: invalid vCard");
            return unprocessable();
        }
    };
    let precond = parse_precondition(headers);
    let meta = ContactMetadata {
        full_name: parsed.full_name.as_deref(),
        email: parsed.email.as_deref(),
        company: parsed.company.as_deref(),
    };
    let outcome = db::contact::conditional_upsert_contact_by_uid(
        &state.db.conn,
        account,
        book_uuid,
        uid,
        &parsed.data,
        meta,
        &precond,
    )
    .await;
    match outcome {
        Ok(UpsertOutcome::Created(_)) => {
            notify_state(state, account, "ContactCard").await;
            let etag = contact_etag(state, account, book_uuid, uid).await;
            write_ok(true, &etag)
        }
        Ok(UpsertOutcome::Updated(_)) => {
            notify_state(state, account, "ContactCard").await;
            let etag = contact_etag(state, account, book_uuid, uid).await;
            write_ok(false, &etag)
        }
        Ok(UpsertOutcome::Unchanged) => {
            write_ok(false, &contact_etag(state, account, book_uuid, uid).await)
        }
        Ok(UpsertOutcome::PreconditionFailed) => precondition_failed(),
        Ok(UpsertOutcome::CollectionMissing) => super::not_found(),
        Ok(UpsertOutcome::ContactUidConflict) => StatusCode::CONFLICT.into_response(),
        Ok(UpsertOutcome::PayloadTooLarge) => StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Err(e) => {
            tracing::warn!(target: "maild::dav", error = %e, "PUT: upsert failed");
            super::server_error()
        }
    }
}

// ── DELETE ──────────────────────────────────────────────────────────────

pub async fn delete(
    state: &Arc<AppState>,
    account: i32,
    resource: &Resource,
    headers: &HeaderMap,
) -> Response {
    let precond = parse_precondition(headers);
    match resource {
        Resource::CalendarObject {
            calendar_id, uid, ..
        } => {
            let Ok(cal_uuid) = calendar_id.parse::<Uuid>() else {
                return super::not_found();
            };
            let outcome = db::calendar::conditional_delete_event_by_uid(
                &state.db.conn,
                account,
                cal_uuid,
                uid,
                &precond,
            )
            .await;
            map_delete(state, account, "CalendarEvent", outcome).await
        }
        Resource::AddressbookObject { book_id, uid, .. } => {
            let Ok(book_uuid) = book_id.parse::<Uuid>() else {
                return super::not_found();
            };
            let outcome = db::contact::conditional_delete_contact_by_uid(
                &state.db.conn,
                account,
                book_uuid,
                uid,
                &precond,
            )
            .await;
            map_delete(state, account, "ContactCard", outcome).await
        }
        _ => super::method_not_allowed(),
    }
}

async fn map_delete(
    state: &Arc<AppState>,
    account: i32,
    object_type: &str,
    outcome: anyhow::Result<DeleteOutcome>,
) -> Response {
    match outcome {
        Ok(DeleteOutcome::Deleted(_)) => {
            notify_state(state, account, object_type).await;
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(DeleteOutcome::NotFound) => super::not_found(),
        Ok(DeleteOutcome::PreconditionFailed) => precondition_failed(),
        Err(e) => {
            tracing::warn!(target: "maild::dav", error = %e, "DELETE failed");
            super::server_error()
        }
    }
}

// ── shared ──────────────────────────────────────────────────────────────

async fn contact_etag(state: &Arc<AppState>, account: i32, book: Uuid, uid: &str) -> String {
    match db::contact::get_contact_by_uid(&state.db.conn, account, book, uid).await {
        Ok(Some(c)) => davproto::etag::for_contact(
            &c.uid,
            c.full_name.as_deref(),
            c.email.as_deref(),
            c.company.as_deref(),
            &c.data,
        ),
        _ => String::new(),
    }
}

/// Push a JMAP `StateChange` so EventSource clients observe a DAV-
/// originated change. The changelog row was already written **inside the
/// DB transaction** by the `conditional_*` helper, so this only reads the
/// new state and notifies — best-effort (a notify failure must not fail
/// the committed write).
async fn notify_state(state: &Arc<AppState>, account: i32, object_type: &str) {
    if let Ok(new_state) = db::changelog::current_state(&state.db.conn, account, object_type).await
    {
        // `send` errs only when there are no subscribers — ignore.
        let _ = state.state_tx.send(StateChange::single(
            account,
            object_type.to_string(),
            new_state,
        ));
    }
}

/// `201 Created` (new) or `204 No Content` (replaced), carrying the new
/// strong ETag.
fn write_ok(created: bool, etag: &str) -> Response {
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::NO_CONTENT
    };
    let mut builder = Response::builder().status(status);
    if !etag.is_empty()
        && let Ok(v) = header::HeaderValue::from_str(etag)
    {
        builder = builder.header(header::ETAG, v);
    }
    builder
        .body(Body::empty())
        .unwrap_or_else(|_| super::server_error())
}

/// `412 Precondition Failed`.
fn precondition_failed() -> Response {
    StatusCode::PRECONDITION_FAILED.into_response()
}

/// `422 Unprocessable Entity` — the body wasn't valid UTF-8 / iCal / vCard.
fn unprocessable() -> Response {
    StatusCode::UNPROCESSABLE_ENTITY.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn calendar_dav_put_indexes_all_guests_and_preserves_the_document() {
        use std::fmt::Write;

        let dir = tempfile::tempdir().unwrap();
        let db = db::Db::connect(
            dir.path().join("accounts.sqlite").to_str().unwrap(),
            dir.path().join("blobs").to_str().unwrap(),
        )
        .await
        .unwrap();
        db.migrate().await.unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO accounts(id,email,password) VALUES(1,'user@example.org','unused')",
                [],
            )
            .unwrap();
        let calendar =
            db::calendar::create_calendar(&db.conn, 1, "Phone", None, None, None, &["event"])
                .await
                .unwrap()
                .to_string();
        let mut raw = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:many\r\nDTSTART:20270102T100000Z\r\nSUMMARY:Before\r\n".to_owned();
        for guest in 1..=300 {
            writeln!(raw, "ATTENDEE:mailto:guest{guest}@example.org\r").unwrap();
        }
        raw.push_str("END:VEVENT\r\nEND:VCALENDAR\r\n");
        let created = put_event(&db, 1, &calendar, "many", &HeaderMap::new(), raw.as_bytes()).await;
        assert_eq!(created.status(), StatusCode::CREATED);
        let tag = created.headers()[header::ETAG].clone();
        let read = super::super::get::calendar_object(&db, 1, &calendar, "many")
            .await
            .unwrap();
        assert_eq!(read.status(), StatusCode::OK);
        let body = axum::body::to_bytes(read.into_body(), davproto::ical::MAX_ITEM_BYTES)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), raw.as_bytes());

        let args = serde_json::json!({"filter":{"person":"guest300@example.org"}});
        let found = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let page = crate::jmap::calendar::event_query(&db, 1, args.clone())
                    .await
                    .unwrap();
                if page["indexPending"] == false {
                    break page;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(found["total"], 1);
        let row = db::calendar::get_event_by_uid(&db.conn, 1, calendar.parse().unwrap(), "many")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found["ids"], serde_json::json!([row.id]));

        let mut headers = HeaderMap::new();
        headers.insert(header::IF_MATCH, tag);
        let edited = raw.replace("SUMMARY:Before", "SUMMARY:After");
        let updated = put_event(&db, 1, &calendar, "many", &headers, edited.as_bytes()).await;
        assert_eq!(updated.status(), StatusCode::NO_CONTENT);
        let read = super::super::get::calendar_object(&db, 1, &calendar, "many")
            .await
            .unwrap();
        let body = axum::body::to_bytes(read.into_body(), davproto::ical::MAX_ITEM_BYTES)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), edited.as_bytes());
        assert!(
            davproto::ical::validate_item(&edited)
                .unwrap_err()
                .is::<davproto::ical::ItemLimit>()
        );

        let id = row.id.as_str();
        let title = crate::jmap::calendar::event_set(
            &db,
            1,
            serde_json::json!({"update":{(id):{"title":"Web edit"}}}),
        )
        .await
        .unwrap();
        assert!(title["updated"].get(id).is_some(), "{title}");
        let expected = edited.replace("SUMMARY:After", "SUMMARY:Web edit");
        let titled = crate::jmap::calendar::event_get(&db, 1, serde_json::json!({"ids":[id]}))
            .await
            .unwrap();
        assert_eq!(
            titled["list"][0]["data"][davproto::ical::RAW_ICAL_KEY],
            expected
        );
        let mut guests = (1..=300)
            .map(|guest| {
                serde_json::json!({
                    "address": format!("mailto:guest{guest}@example.org")
                })
            })
            .collect::<Vec<_>>();
        let same_count = crate::jmap::calendar::event_set(
            &db,
            1,
            serde_json::json!({"update":{(id):{"item":{"guests":guests}}}}),
        )
        .await
        .unwrap();
        assert!(same_count["updated"].get(id).is_some(), "{same_count}");
        guests.push(serde_json::json!({"address":"mailto:guest301@example.org"}));
        let extra_guest = crate::jmap::calendar::event_set(
            &db,
            1,
            serde_json::json!({"update":{(id):{"item":{"guests":guests}}}}),
        )
        .await
        .unwrap();
        assert_eq!(extra_guest["notUpdated"][id]["type"], "tooLarge");
        let read = super::super::get::calendar_object(&db, 1, &calendar, "many")
            .await
            .unwrap();
        let body = axum::body::to_bytes(read.into_body(), davproto::ical::MAX_ITEM_BYTES)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), expected.as_bytes());
    }

    #[tokio::test]
    async fn calendar_put_preserves_phone_documents_and_reports_index_support() {
        let dir = tempfile::tempdir().unwrap();
        let db = db::Db::connect(
            dir.path().join("accounts.sqlite").to_str().unwrap(),
            dir.path().join("blobs").to_str().unwrap(),
        )
        .await
        .unwrap();
        db.migrate().await.unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO accounts(id,email,password) VALUES(1,'user@example.org','unused')",
                [],
            )
            .unwrap();
        let calendar =
            db::calendar::create_calendar(&db.conn, 1, "Phone", None, None, None, &["event"])
                .await
                .unwrap();
        for (name, fields, expected_status, expected_index) in [
            (
                "master",
                "DTSTART:20270102T100000Z\r\n",
                StatusCode::CREATED,
                Some("complete"),
            ),
            (
                "detached",
                "RECURRENCE-ID;TZID=Australia/Sydney:20270101T100000\r\nDTSTART;TZID=Australia/Sydney:20270102T100000\r\n",
                StatusCode::CREATED,
                Some("unsupportedRule"),
            ),
            (
                "long-duration",
                "DTSTART:20270102T100000Z\r\nDURATION:P733D\r\n",
                StatusCode::CREATED,
                Some("unsupportedRule"),
            ),
            (
                "long-end",
                "DTSTART:20270102T100000Z\r\nDTEND:20300102T100000Z\r\n",
                StatusCode::CREATED,
                Some("unsupportedRule"),
            ),
            (
                "reversed",
                "DTSTART:20270102T100000Z\r\nDTEND:20270102T090000Z\r\n",
                StatusCode::CREATED,
                Some("unsupportedRule"),
            ),
            ("no-start", "", StatusCode::CREATED, Some("unsupportedRule")),
            (
                "event-due",
                "DTSTART:20270102T100000Z\r\nDUE:20270102T110000Z\r\n",
                StatusCode::CREATED,
                Some("unsupportedRule"),
            ),
            (
                "event-completed",
                "DTSTART:20270102T100000Z\r\nCOMPLETED:20270102T110000Z\r\n",
                StatusCode::CREATED,
                Some("unsupportedRule"),
            ),
            (
                "no-colon",
                "DTSTART:20270102T100000Z\r\nBROKEN\r\n",
                StatusCode::UNPROCESSABLE_ENTITY,
                None,
            ),
            (
                "control",
                "SUMMARY:bad\u{0001}text\r\n",
                StatusCode::UNPROCESSABLE_ENTITY,
                None,
            ),
            (
                "bad-nesting",
                "BEGIN:VALARM\r\nDTSTART:20270102T100000Z\r\n",
                StatusCode::UNPROCESSABLE_ENTITY,
                None,
            ),
        ] {
            let raw = format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:{name}\r\nSUMMARY:{name}\r\nATTENDEE:mailto:guest@example.org\r\n{fields}END:VEVENT\r\nEND:VCALENDAR\r\n"
            );
            let response = put_event(
                &db,
                1,
                &calendar.to_string(),
                name,
                &HeaderMap::new(),
                raw.as_bytes(),
            )
            .await;
            assert_eq!(response.status(), expected_status, "{name}");
            let event = db::calendar::get_event_by_uid(&db.conn, 1, calendar, name)
                .await
                .unwrap();
            let Some(status) = expected_index else {
                assert!(event.is_none(), "{name}");
                continue;
            };
            let event = event.unwrap();
            assert_eq!(event.document().unwrap(), raw, "{name}");
            if name == "detached" {
                assert_eq!(event.start_dt.as_deref(), Some("2027-01-02T10:00:00+00:00"));
                assert_eq!(event.title.as_deref(), Some("detached"));
            }
            let statuses = db::calendar::recurrence_statuses(&db.conn, 1, vec![event.id.clone()])
                .await
                .unwrap();
            assert_eq!(statuses[&event.id], status, "{name}");
            assert!(db.conn.lock().unwrap().query_row(
                "SELECT EXISTS(SELECT 1 FROM calendar_item_person WHERE event_id=?1 AND address='guest@example.org')",
                [&event.id], |row| row.get::<_, bool>(0),
            ).unwrap());
            let found =
                crate::jmap::calendar::event_get(&db, 1, serde_json::json!({"ids":[event.id]}))
                    .await
                    .unwrap();
            assert_eq!(found["list"][0]["data"][davproto::ical::RAW_ICAL_KEY], raw);
            assert_eq!(found["list"][0]["item"]["recurrenceStatus"], status);
        }
        let over_size = vec![b' '; davproto::ical::MAX_ITEM_BYTES + 1];
        let response = put_event(
            &db,
            1,
            &calendar.to_string(),
            "oversize",
            &HeaderMap::new(),
            &over_size,
        )
        .await;
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[test]
    fn parse_if_clause_star_and_tags() {
        assert!(matches!(parse_if_clause("*"), IfClause::Star));
        match parse_if_clause("\"a\", W/\"b\"") {
            IfClause::Tags(t) => assert_eq!(t, vec!["\"a\"".to_string(), "W/\"b\"".to_string()]),
            _ => panic!("expected tags"),
        }
    }

    #[test]
    fn if_none_match_star_blocks_overwrite() {
        let p = DavPrecondition {
            if_none_match: Some(IfClause::Star),
            ..Default::default()
        };
        assert!(!p.allows(Some("\"e\""), true)); // exists → blocked
        assert!(p.allows(None, false)); // absent → ok
    }

    #[test]
    fn if_match_uses_strong_comparison() {
        let p = DavPrecondition {
            if_match: Some(IfClause::Tags(vec!["\"good\"".into()])),
            ..Default::default()
        };
        assert!(p.allows(Some("\"good\""), true));
        assert!(!p.allows(Some("\"stale\""), true));
        assert!(!p.allows(None, false)); // absent → fails

        // A weak request tag must NOT strong-match (RFC 7232 §3.1).
        let weak = DavPrecondition {
            if_match: Some(IfClause::Tags(vec!["W/\"good\"".into()])),
            ..Default::default()
        };
        assert!(!weak.allows(Some("\"good\""), true));
    }

    #[test]
    fn no_preconditions_allows() {
        let p = DavPrecondition::default();
        assert!(p.allows(Some("\"e\""), true));
        assert!(p.allows(None, false));
    }
}
