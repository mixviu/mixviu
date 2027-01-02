// SPDX-License-Identifier: MIT OR Apache-2.0

use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::db::Db;

pub(super) const PROPERTY: &str = "https://mixviu.ai/jmap/mail:key";

#[derive(Debug)]
pub(super) enum InvalidKey {
    Malformed,
    /// The key already belongs to this submission, made with another content.
    Taken(String),
}

impl std::fmt::Display for InvalidKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Malformed => "Use 1 to 128 visible ASCII characters",
            Self::Taken(_) => {
                "This key belongs to another submission. Repeat with the same emailId, identityId, envelope and sendAt, or use a new key"
            }
        })
    }
}

impl std::error::Error for InvalidKey {}

impl InvalidKey {
    pub(super) fn response(&self) -> Value {
        let description = self.to_string();
        match self {
            Self::Malformed => {
                json!({"type":"invalidProperties","properties":[PROPERTY],"description":description})
            }
            Self::Taken(id) => {
                json!({"type":"alreadyExists","existingId":id,"description":description})
            }
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Key {
    pub value: Option<String>,
    pub hash: Option<String>,
}

pub(super) enum Creation<T> {
    Fresh(T),
    Replay(Value),
}

pub(super) async fn create<T, F: Future<Output = Result<T>>>(
    db: &Db,
    account: i32,
    obj: &Value,
    submit: impl FnOnce(Key) -> F,
) -> Result<Creation<T>> {
    let key = Key::parse(obj)?;
    if let Some(answer) = key.lookup(db, account).await? {
        return Ok(Creation::Replay(answer));
    }
    match submit(key.clone()).await {
        Ok(result) => Ok(Creation::Fresh(result)),
        // The unique index arbitrates races. The loser's whole transaction
        // rolls back, including any rate reservation or replacement cancel.
        // A winner may also have used the last slot or destroyed the draft
        // while we were preparing, so check again on any failure.
        Err(error) => match key.lookup(db, account).await? {
            Some(answer) => Ok(Creation::Replay(answer)),
            None => Err(error),
        },
    }
}

impl Key {
    pub(super) fn parse(obj: &Value) -> Result<Self> {
        let Some(value) = obj.get(PROPERTY) else {
            return Ok(Self::default());
        };
        let value = value
            .as_str()
            .filter(|s| !s.starts_with("invitation:"))
            .filter(|s| (1..=128).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_graphic()))
            .ok_or(InvalidKey::Malformed)?;
        // Hash the request, including relative hold parameters, before looking
        // at the draft or the clock. serde_json sorts object keys.
        let payload = (
            &obj["emailId"],
            &obj["identityId"],
            &obj["envelope"],
            &obj["sendAt"],
        );
        let digest = blake3::hash(&serde_json::to_vec(&payload)?);
        Ok(Self {
            value: Some(value.to_owned()),
            hash: Some(digest.to_hex().to_string()),
        })
    }

    pub(super) async fn lookup(&self, db: &Db, account: i32) -> Result<Option<Value>> {
        let Some(key) = self.value.clone() else {
            return Ok(None);
        };
        let conn = db.conn.clone();
        let hash = self.hash.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
            let row = conn
                .query_row(
                    "SELECT s.id,s.send_at,s.payload_hash,h.thread_id
                 FROM email_submissions s LEFT JOIN scheduled_submissions h USING(id)
                 WHERE s.account_id=?1 AND s.submission_key=?2",
                    params![account, key],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, Option<String>>(3)?,
                        ))
                    },
                )
                .optional()?;
            let Some((id, send_at, saved, thread)) = row else {
                return Ok(None);
            };
            if hash != saved {
                return Err(InvalidKey::Taken(id).into());
            }
            let mut created = json!({"id":id,"sendAt":send_at});
            if let Some(thread) = thread {
                // A replay returns the original create, even after release or cancellation.
                created["undoStatus"] = "pending".into();
                created["threadId"] = thread.into();
            }
            Ok(Some(created))
        })
        .await?
    }
}
