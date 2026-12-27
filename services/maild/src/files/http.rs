// SPDX-License-Identifier: MIT OR Apache-2.0

//! The HTTP side of files. It has its own router because a file may be larger
//! than any other request that maild takes.

use super::{FileError, blob_id, owner};
use crate::jmap::AppState;
use crate::mailstore::account_id_to_setid;
use axum::{
    Json, Router,
    body::{Body, BodyDataStream},
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use rusqlite::OptionalExtension;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio_stream::StreamExt;

const MAX_NAME: usize = 255;
const MAX_TYPE: usize = 255;
const ANY_TYPE: &str = "application/octet-stream";

#[derive(serde::Deserialize)]
struct Named {
    #[serde(default)]
    name: String,
}

pub(crate) fn router() -> Router<Arc<AppState>> {
    let cors = tower_http::cors::CorsLayer::new()
        .allow_origin(tower_http::cors::Any)
        .allow_methods(tower_http::cors::Any)
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE, header::RANGE])
        .expose_headers([
            header::ACCEPT_RANGES,
            header::CONTENT_RANGE,
            header::CONTENT_DISPOSITION,
            header::ETAG,
        ]);
    Router::new()
        .route("/jmap/files/{account}", axum::routing::post(upload))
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
    refuse(
        StatusCode::NOT_FOUND,
        "notFound",
        "This file is no longer available.",
    )
}

impl IntoResponse for FileError {
    fn into_response(self) -> Response {
        let (status, kind) = match &self {
            Self::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "serverUnavailable"),
            Self::Share => (StatusCode::PAYLOAD_TOO_LARGE, "overQuota"),
            Self::Space => (StatusCode::PAYLOAD_TOO_LARGE, "tooLarge"),
            Self::Incomplete => (StatusCode::BAD_REQUEST, "invalidArguments"),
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
    let key: Option<String> = {
        let db = state.db.conn.lock();
        let db = db.map_err(|_| other("the account database lock is poisoned"))?;
        db.query_row("SELECT chat_key FROM accounts WHERE id=?1", [id], |row| {
            row.get(0)
        })
        .optional()
        .map_err(other)?
    };
    let key = key.ok_or_else(not_found)?;
    Ok((id, owner(&key)))
}

fn other(err: impl std::fmt::Display) -> Response {
    FileError::Other(anyhow::anyhow!("{err}")).into_response()
}

/// Answer now, and throw away what the client still sends. Some clients read
/// the answer only after their last byte, and would otherwise see a broken
/// connection instead of the reason.
fn refuse_upload(answer: Response, mut rest: BodyDataStream) -> Response {
    tokio::spawn(async move {
        while let Ok(Some(Ok(_))) =
            tokio::time::timeout(Duration::from_secs(60), rest.next()).await
        {}
    });
    answer
}

async fn upload(
    State(state): State<Arc<AppState>>,
    Path(account): Path<String>,
    Query(Named { name }): Query<Named>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let (account, owner) = match caller(&state, &headers, &account).await {
        Ok(caller) => caller,
        Err(answer) => return answer,
    };
    let length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    let Some(length) = length else {
        return refuse(
            StatusCode::LENGTH_REQUIRED,
            "lengthRequired",
            "An upload must say how long it is. Send Content-Length.",
        );
    };
    let mut body = body.into_data_stream();
    if !name_ok(&name) {
        let answer = refuse(
            StatusCode::BAD_REQUEST,
            "invalidArguments",
            "Give the file a name of 1 to 255 bytes, without a slash or control characters.",
        );
        return refuse_upload(answer, body);
    }
    let Some(files) = state.mailstore.files() else {
        return refuse_upload(FileError::Unavailable.into_response(), body);
    };
    let kind = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .filter(|value| value.len() <= MAX_TYPE)
        .and_then(crate::jmap::parse_media_type)
        .and_then(|value| value.to_str().map(str::to_owned).ok())
        .unwrap_or_else(|| ANY_TYPE.into());

    let store = state.mailstore.clone();
    let set = tokio::task::spawn_blocking(move || match store.ensure_account_set(account) {
        // Another request made it a moment ago.
        Err(err) if matches!(err.downcast_ref(), Some(mds::Error::SetAlreadyExists { .. })) => {
            Ok(account_id_to_setid(account))
        }
        set => set,
    });
    let set = match set.await {
        Ok(Ok(set)) => set,
        Ok(Err(err)) => return refuse_upload(FileError::Other(err).into_response(), body),
        Err(err) => return refuse_upload(FileError::Other(err.into()).into_response(), body),
    };
    match files.upload(set, owner, name, kind, length, &mut body).await {
        Ok((file, expires)) => {
            let answer = json!({
                "blob": blob_id(&file.hash), "name": file.name, "type": file.kind,
                "size": file.size, "expires": crate::mailstore::chat::utc_date(expires),
            });
            (StatusCode::CREATED, Json(answer)).into_response()
        }
        Err(err) => refuse_upload(err.into_response(), body),
    }
}
