// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! GET on a calendar/contact object resource — emit iCalendar / vCard.

use std::sync::Arc;

use davproto::{etag, ical, vcard};

use axum::body::Body;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use uuid::Uuid;

use crate::db;
use crate::jmap::AppState;

use super::href::Resource;
use super::parse_stored_dt as parse_dt;

/// Dispatch GET for an object resource (collections/discovery resources
/// have no GET → 405 is handled by the caller). Returns 404 for a missing
/// object, 200 + ETag + body otherwise.
pub async fn handle(
    state: &Arc<AppState>,
    account: i32,
    resource: &Resource,
    headers: &HeaderMap,
) -> Response {
    let result = match resource {
        Resource::CalendarObject {
            calendar_id, uid, ..
        } => calendar_object(state, account, calendar_id, uid).await,
        Resource::AddressbookObject { book_id, uid, .. } => {
            addressbook_object(state, account, book_id, uid, headers).await
        }
        // GET on a collection/principal/home is not meaningful here.
        _ => Ok(super::method_not_allowed_get()),
    };
    result.unwrap_or_else(|error| {
        tracing::warn!(target: "maild::dav", %error, "GET representation failed");
        (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response()
    })
}

async fn calendar_object(
    state: &Arc<AppState>,
    account: i32,
    calendar_id: &str,
    uid: &str,
) -> anyhow::Result<Response> {
    let Ok(cal_uuid) = calendar_id.parse::<Uuid>() else {
        return Ok(super::not_found());
    };
    match db::calendar::get_event_by_uid(&state.db.conn, account, cal_uuid, uid).await {
        Ok(Some(ev)) => {
            let start = ev.start_dt.as_deref().and_then(parse_dt);
            let end = ev.end_dt.as_deref().and_then(parse_dt);
            let updated = ev.updated_at.as_deref().and_then(parse_dt);
            let ics =
                ical::event_to_ics(&ev.uid, ev.title.as_deref(), start, end, updated, &ev.data)?;
            let etag = etag::for_event(
                &ev.uid,
                ev.title.as_deref(),
                ev.start_dt.as_deref(),
                ev.end_dt.as_deref(),
                ev.updated_at.as_deref(),
                &ev.data,
            );
            Ok(body_response(
                ics.into_bytes(),
                "text/calendar; charset=utf-8",
                &etag,
            ))
        }
        Ok(None) => Ok(super::not_found()),
        Err(e) => {
            tracing::warn!(target: "maild::dav", error = %e, "GET calendar object failed");
            Err(e)
        }
    }
}

async fn addressbook_object(
    state: &Arc<AppState>,
    account: i32,
    book_id: &str,
    uid: &str,
    headers: &HeaderMap,
) -> anyhow::Result<Response> {
    let Ok(book_uuid) = book_id.parse::<Uuid>() else {
        return Ok(super::not_found());
    };
    match db::contact::get_contact_by_uid(&state.db.conn, account, book_uuid, uid).await {
        Ok(Some(c)) => {
            let Some(version) = accepted_vcard(headers) else {
                return Ok(super::xml::address_data_error(
                    StatusCode::NOT_ACCEPTABLE,
                    "supported-address-data-conversion",
                ));
            };
            let vcf = vcard::contact_to_vcf(
                &c.uid,
                c.full_name.as_deref(),
                c.email.as_deref(),
                c.company.as_deref(),
                &c.data,
            )?;
            let etag = etag::for_vcard(&vcf, &c.data);
            Ok(body_response(
                vcard::convert_version(&vcf, version).as_bytes().to_vec(),
                match version {
                    vcard::Version::V3 => "text/vcard; version=3.0; charset=utf-8",
                    vcard::Version::V4 => "text/vcard; version=4.0; charset=utf-8",
                },
                &etag,
            ))
        }
        Ok(None) => Ok(super::not_found()),
        Err(e) => {
            tracing::warn!(target: "maild::dav", error = %e, "GET addressbook object failed");
            Err(e)
        }
    }
}

fn accepted_vcard(headers: &HeaderMap) -> Option<vcard::Version> {
    use vcard::Version::{V3, V4};
    if !headers.contains_key(header::ACCEPT) {
        return Some(V3);
    }
    let mut preferences = [None, None];
    for range in headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
    {
        let mut parts = range.split(';');
        let specificity = match parts.next()?.trim().to_ascii_lowercase().as_str() {
            "*/*" => 0,
            "text/*" => 1,
            "text/vcard" => 2,
            _ => continue,
        };
        let mut version = V3;
        let mut quality = 1.0_f32;
        let mut valid = true;
        for parameter in parts {
            let Some((name, value)) = parameter.split_once('=') else {
                valid = false;
                break;
            };
            let value = value.trim().trim_matches('"');
            match name.trim().to_ascii_lowercase().as_str() {
                "version" if value == "3.0" && specificity == 2 => version = V3,
                "version" if value == "4.0" && specificity == 2 => version = V4,
                "charset" if value.eq_ignore_ascii_case("utf-8") => {}
                "q" => quality = value.parse().unwrap_or(-1.0),
                _ => valid = false,
            }
        }
        if valid && (0.0..=1.0).contains(&quality) {
            let slot = &mut preferences[usize::from(version == V4)];
            let rank = (specificity, quality);
            if slot.is_none_or(|previous| rank > previous) {
                *slot = Some(rank);
            }
        }
    }
    preferences
        .into_iter()
        .zip([V3, V4])
        .filter_map(|(rank, version)| Some((rank?.1, version)))
        .filter(|(quality, _)| *quality > 0.0)
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, version)| version)
}

/// `200 OK` with the resource body, content type, and strong ETag.
fn body_response(body: Vec<u8>, content_type: &str, etag: &str) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::ETAG, etag)
        .body(Body::from(body))
        .unwrap_or_else(|_| super::server_error())
}
