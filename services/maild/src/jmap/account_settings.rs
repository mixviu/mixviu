// SPDX-License-Identifier: MIT OR Apache-2.0

use anyhow::Result;
use serde_json::{Value, json};

use crate::db::{self, Db};

use super::types::JmapMethodError;

pub(super) async fn read_zone(db: &Db, account: i32) -> Result<Option<String>> {
    let conn = db.conn.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        db::account::zone(&conn, account)
    })
    .await?
}

pub(super) async fn call(db: &Db, account: i32, method: &str, args: Value) -> Result<Value> {
    let account_id = account.to_string();
    let invalid = |description: &str| JmapMethodError {
        error_type: "invalidArguments".into(),
        description: Some(description.into()),
    };
    if args.get("accountId").is_some_and(|id| id != &account_id) {
        return Err(invalid("Use the signed-in account ID").into());
    }
    if method == "Account/set" {
        let zone = match args.get("zone") {
            Some(Value::Null) => None,
            Some(Value::String(name)) if davproto::ical::known_zone(name) => Some(name.clone()),
            _ => return Err(invalid("zone must be an IANA time zone or null").into()),
        };
        let conn = db.conn.clone();
        let changed = tokio::task::spawn_blocking(move || -> Result<bool> {
            let conn = conn
                .lock()
                .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
            let changed = conn.execute(
                "UPDATE accounts SET zone=?2 WHERE id=?1 AND zone IS NOT ?2",
                rusqlite::params![account, zone],
            )?;
            Ok(changed != 0)
        })
        .await??;
        if changed {
            db::calendar::refresh(db.conn.clone(), account);
        }
    }
    Ok(json!({"accountId":account_id,"zone":read_zone(db,account).await?}))
}
