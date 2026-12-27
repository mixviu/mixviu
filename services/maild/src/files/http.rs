// SPDX-License-Identifier: MIT OR Apache-2.0

//! The HTTP side of files. It has its own router because a file may be larger
//! than any other request that maild takes.

use super::{FileError, blob_id, owner};
use crate::jmap::AppState;
use crate::mailstore::account_id_to_setid;
use axum::{
    Json, Router,
    body::{Body, BodyDataStream},
    extract::{
        DefaultBodyLimit, Path, Query, State,
        rejection::{PathRejection, QueryRejection},
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use rusqlite::OptionalExtension;
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_stream::StreamExt;

const MAX_NAME: usize = 255;
const MAX_TYPE: usize = 255;
/// How much of a refused upload is still read.
pub(super) struct Drain {
    pub bytes: u64,
    /// For the whole of it, however slowly it comes.
    pub time: Duration,
}

/// Someone who may not upload here: enough for a small file's reason.
const STRANGER: Drain = Drain {
    bytes: 64 * 1024 * 1024,
    time: Duration::from_secs(60),
};
/// A known account may be sending a large file, which ends sooner than this
/// at 12 Mbit/s for 5 GiB. It is also blobd's limit for one upload by its lane.
const KNOWN: Drain = Drain {
    bytes: u64::MAX,
    time: Duration::from_secs(3600),
};
const ANY_TYPE: &str = "application/octet-stream";
pub(crate) const CAPABILITY: &str = "https://mixviu.ai/jmap/files";

/// What the session says about files, as URL templates.
pub(crate) fn capability(base_url: &str) -> serde_json::Value {
    json!({
        "uploadUrl": format!("{base_url}/jmap/files/{{accountId}}?name={{name}}"),
        "downloadUrl": format!("{base_url}/jmap/files/{{accountId}}/{{blob}}?name={{name}}"),
        "maxFiles": super::MAX,
    })
}

#[derive(serde::Deserialize)]
struct Named {
    #[serde(default)]
    name: String,
}

pub(crate) fn router() -> Router<Arc<AppState>> {
    let cors = tower_http::cors::CorsLayer::new()
        .allow_origin(tower_http::cors::Any)
        .allow_methods(tower_http::cors::Any)
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            header::RANGE,
            header::IF_RANGE,
        ])
        .expose_headers([
            header::ACCEPT_RANGES,
            header::CONTENT_RANGE,
            header::CONTENT_DISPOSITION,
            header::ETAG,
        ]);
    Router::new()
        .route("/jmap/files/{account}", axum::routing::post(upload))
        // This answers HEAD too.
        .route("/jmap/files/{account}/{blob}", axum::routing::get(download))
        .layer(cors)
        .layer(DefaultBodyLimit::disable())
}

pub(crate) fn name_ok(name: &str) -> bool {
    (1..=MAX_NAME).contains(&name.len()) && !name.chars().any(|c| c.is_control() || c == '/')
}

fn refuse(status: StatusCode, kind: &str, description: &str) -> Response {
    let body = Json(json!({"type": kind, "description": description}));
    (status, body).into_response()
}

/// The one answer for a file that isn't there and for one that isn't yours.
fn not_found() -> Response {
    FileError::Gone.into_response()
}

fn bad_name() -> Response {
    refuse(
        StatusCode::BAD_REQUEST,
        "invalidArguments",
        "Give the file a name of 1 to 255 bytes, without a slash or control characters.",
    )
}

impl IntoResponse for FileError {
    fn into_response(self) -> Response {
        let (status, kind) = match &self {
            Self::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "serverUnavailable"),
            Self::Share => (StatusCode::PAYLOAD_TOO_LARGE, "overQuota"),
            Self::Space => (StatusCode::PAYLOAD_TOO_LARGE, "tooLarge"),
            Self::Incomplete => (StatusCode::BAD_REQUEST, "invalidArguments"),
            Self::Slow => (StatusCode::REQUEST_TIMEOUT, "requestTimeout"),
            Self::Busy => (StatusCode::TOO_MANY_REQUESTS, "rateLimit"),
            Self::Gone => (StatusCode::NOT_FOUND, "notFound"),
            Self::Other(error) => {
                tracing::error!(%error, "a file request failed");
                return refuse(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "serverFail",
                    "The mail server could not handle this file.",
                );
            }
        };
        refuse(status, kind, &self.to_string())
    }
}

/// The account that signed in, if the path names it, and its owner in blobd.
#[allow(clippy::result_large_err)]
async fn caller(
    state: &AppState,
    headers: &HeaderMap,
    account: &str,
) -> Result<(i32, String), Response> {
    let Some(id) = crate::auth::authenticate(&state.db, headers).await else {
        return Err(refuse(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Sign in to use files.",
        ));
    };
    if account != id.to_string() {
        return Err(not_found());
    }
    let key = chat_key(state.db.conn.clone(), id).await.map_err(other)?;
    let key = key.ok_or_else(not_found)?;
    Ok((id, owner(&key)))
}

/// None also for an account that has no key yet.
pub(super) async fn chat_key(
    conn: Arc<Mutex<rusqlite::Connection>>,
    account: i32,
) -> anyhow::Result<Option<String>> {
    tokio::task::spawn_blocking(move || {
        let db = conn.lock();
        let db = db.map_err(|_| anyhow::anyhow!("the account database lock is poisoned"))?;
        let key = db.query_row(
            "SELECT chat_key FROM accounts WHERE id=?1",
            [account],
            |row| row.get::<_, Option<String>>(0),
        );
        Ok(key.optional()?.flatten())
    })
    .await?
}

fn other(err: impl std::fmt::Display) -> Response {
    FileError::Other(anyhow::anyhow!("{err}")).into_response()
}

/// Answer now, and throw away what the client still sends. Some clients read
/// the answer only after their last byte, and would otherwise see a broken
/// connection instead of the reason.
///
/// The connection breaks at the first limit. maild has no other limit on how
/// long a connection may last.
pub(super) fn refuse_upload(answer: Response, mut rest: BodyDataStream, limits: Drain) -> Response {
    let Drain { mut bytes, time } = limits;
    tokio::spawn(tokio::time::timeout(time, async move {
        while bytes > 0
            && let Ok(Some(Ok(piece))) =
                tokio::time::timeout(Duration::from_secs(60), rest.next()).await
        {
            bytes = bytes.saturating_sub(piece.len() as u64);
        }
    }));
    answer
}

/// The part of a file that a `Range` asks for, as start and length. None for
/// the whole file, which is also the answer to a range that makes no sense or
/// asks for several parts. An error when it starts past the end.
fn range(headers: &HeaderMap, etag: &str, size: u64) -> Result<Option<(u64, u64)>, ()> {
    let text = |name| headers.get(name).and_then(|value| value.to_str().ok());
    let number = |text: &str| {
        let digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
        digits.then(|| text.parse::<u64>().ok()).flatten()
    };
    // A half that belongs to another file is no use.
    if headers.contains_key(header::IF_RANGE) && text(header::IF_RANGE) != Some(etag) {
        return Ok(None);
    }
    let asked = text(header::RANGE)
        .and_then(|value| value.trim().split_once('='))
        .filter(|(unit, _)| unit.eq_ignore_ascii_case("bytes"))
        .and_then(|(_, value)| value.split_once('-'));
    let (start, end) = match asked {
        Some(("", last)) => match number(last) {
            Some(last) => (size.saturating_sub(last), size),
            None => return Ok(None),
        },
        Some((start, "")) => match number(start) {
            Some(start) => (start, size),
            None => return Ok(None),
        },
        Some((start, end)) => match (number(start), number(end)) {
            (Some(start), Some(end)) if start <= end => (start, size.min(end.saturating_add(1))),
            _ => return Ok(None),
        },
        None => return Ok(None),
    };
    if start >= size {
        return Err(());
    }
    Ok(Some((start, end - start)))
}

async fn download(
    State(state): State<Arc<AppState>>,
    path: Result<Path<(String, String)>, PathRejection>,
    query: Result<Query<Named>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    // A path that can't be read names no account, and so no file.
    let (account, blob) = path.map(|Path(path)| path).unwrap_or_default();
    let account = match caller(&state, &headers, &account).await {
        Ok((account, _)) => account,
        Err(answer) => return answer,
    };
    let Ok(Query(Named { name })) = query else {
        return bad_name();
    };
    let Some(files) = state.mailstore.files() else {
        return FileError::Unavailable.into_response();
    };
    let blob = serde_json::Value::from(blob);
    let Ok(hash) = crate::blob_lane::blob_hex(&blob) else {
        return not_found();
    };
    let found = files.find(account_id_to_setid(account), hash.into()).await;
    let (kind, size) = match found {
        Ok(Some(found)) => found,
        Ok(None) => return not_found(),
        Err(err) => return err.into_response(),
    };
    let etag = format!("\"{hash}\"");
    let part = range(&headers, &etag, size);
    let Ok(part) = part else {
        let mut answer = refuse(
            StatusCode::RANGE_NOT_SATISFIABLE,
            "invalidArguments",
            "The file ends before this range.",
        );
        let whole = HeaderValue::try_from(format!("bytes */{size}")).expect("ASCII");
        answer.headers_mut().insert(header::CONTENT_RANGE, whole);
        return answer;
    };
    let (start, length) = part.unwrap_or((0, size));
    let body = match files.open(hash, size).await {
        Ok(opened) => opened.stream(start, length).await,
        Err(err) => return err.into_response(),
    };
    let body = match body {
        Ok(body) => Body::from_stream(body),
        Err(err) => return other(err),
    };
    let mut answer = body.into_response();
    let headers = answer.headers_mut();
    let name = if name_ok(&name) { &name } else { "download" };
    crate::jmap::attachment_headers(headers, name, Some(&kind));
    let mut set = |name, value: String| {
        headers.insert(name, HeaderValue::try_from(value).expect("ASCII"));
    };
    set(header::ACCEPT_RANGES, "bytes".into());
    set(header::CACHE_CONTROL, "private, no-store".into());
    set(header::CONTENT_LENGTH, length.to_string());
    set(header::ETAG, etag);
    if part.is_some() {
        let end = start + length - 1;
        set(header::CONTENT_RANGE, format!("bytes {start}-{end}/{size}"));
        *answer.status_mut() = StatusCode::PARTIAL_CONTENT;
    }
    answer
}

async fn upload(
    State(state): State<Arc<AppState>>,
    path: Result<Path<String>, PathRejection>,
    query: Result<Query<Named>, QueryRejection>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let mut body = body.into_data_stream();
    // A path that can't be read names no account. A query like that has no
    // name, which is refused below.
    let account = path.map(|Path(path)| path).unwrap_or_default();
    let name = query.map(|Query(named)| named.name).unwrap_or_default();
    let (account, owner) = match caller(&state, &headers, &account).await {
        Ok(caller) => caller,
        Err(answer) => return refuse_upload(answer, body, STRANGER),
    };
    let length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    let Some(length) = length else {
        let answer = refuse(
            StatusCode::LENGTH_REQUIRED,
            "lengthRequired",
            "An upload must say how long it is. Send Content-Length.",
        );
        return refuse_upload(answer, body, KNOWN);
    };
    if !name_ok(&name) {
        return refuse_upload(bad_name(), body, KNOWN);
    }
    let Some(files) = state.mailstore.files() else {
        return refuse_upload(FileError::Unavailable.into_response(), body, KNOWN);
    };
    let kind = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .filter(|value| value.len() <= MAX_TYPE)
        .and_then(crate::jmap::parse_media_type)
        .and_then(|value| value.to_str().map(str::to_owned).ok())
        .unwrap_or_else(|| ANY_TYPE.into());

    let store = state.mailstore.clone();
    let set = tokio::task::spawn_blocking(move || store.account_set(account));
    let set = match set.await {
        Ok(Ok(set)) => set,
        Ok(Err(err)) => return refuse_upload(FileError::Other(err).into_response(), body, KNOWN),
        Err(err) => {
            return refuse_upload(FileError::Other(err.into()).into_response(), body, KNOWN);
        }
    };
    match files
        .upload(set, owner, name, kind, length, &mut body)
        .await
    {
        Ok((file, expires)) => {
            let answer = json!({
                "blob": blob_id(&file.hash), "name": file.name, "type": file.kind,
                "size": file.size, "expires": crate::mailstore::chat::utc_date(expires),
            });
            (StatusCode::CREATED, Json(answer)).into_response()
        }
        Err(err) => {
            let rest = match err {
                // On purpose also for a known account: it had all the time that
                // an upload may take, and gets no hour more to read why.
                FileError::Slow => STRANGER,
                _ => KNOWN,
            };
            refuse_upload(err.into_response(), body, rest)
        }
    }
}
