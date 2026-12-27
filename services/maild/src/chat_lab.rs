// SPDX-License-Identifier: MIT OR Apache-2.0
//! One-node Messages specimen. Enabled only by the disposable lab launcher.
use crate::{db, mailstore::SqliteMailStore};
use anyhow::{Result, anyhow, ensure};
use rusqlite::params;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::{Arc, LazyLock}};
use tokio::sync::broadcast;
use uuid::Uuid;

pub(crate) const VENDOR: &str = "https://mixviu.ai/jmap/chat";
static PAIR: LazyLock<[String; 2]> = LazyLock::new(|| {
    let set = std::env::var("MESSAGES_PANE_PAIR").unwrap_or_default();
    match set.split_once(',') {
        Some((a, b)) => [a.to_string(), b.to_string()],
        None => ["alex@example.test".into(), "sam@example.test".into()],
    }
});

#[derive(Clone)]
pub(crate) struct Change {
    pub account: i32,
    pub chat: String,
    pub seq: i64,
    pub filed: f64,
}

pub(crate) static CHANGES: LazyLock<broadcast::Sender<Change>> =
    LazyLock::new(|| broadcast::channel(128).0);

pub(crate) fn root() -> Option<PathBuf> {
    std::env::var_os("MESSAGES_PANE_FIXTURE").map(PathBuf::from)
}

pub(crate) fn clock() -> f64 {
    let mut stamp = libc::timespec {tv_sec: 0, tv_nsec: 0};
    // Same clock as Mix monotonic().
    assert_eq!(unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut stamp) }, 0);
    stamp.tv_sec as f64 + stamp.tv_nsec as f64 / 1e9
}

fn fault(name: &str) -> bool {
    root().is_some_and(|dir| std::fs::remove_file(dir.join(name)).is_ok())
}

pub(crate) fn fixture_member(db: &db::Db, account: i32) -> Result<bool> {
    let Some(root) = root() else { return Ok(false) };
    let conn = db.conn.lock().map_err(|e| anyhow!("{e}"))?;
    let path: String = conn.query_row("SELECT file FROM pragma_database_list WHERE name='main'", [], |r| r.get(0))?;
    if PathBuf::from(path) != root.join("mail.db") {
        return Ok(false);
    }
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM accounts WHERE id=?1 AND email IN (?2,?3))",
        params![account, PAIR[0], PAIR[1]], |r| r.get(0),
    )?)
}

struct Member {
    id: i32,
    email: String,
    key: String,
}

fn pair(db: &db::Db, account: i32) -> Result<(Member, Member, String)> {
    ensure!(fixture_member(db, account)?, "chat fixture unavailable");
    let mut conn = db.conn.lock().map_err(|e| anyhow!("{e}"))?;
    let tx = conn.transaction()?;
    let has_key: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('accounts') WHERE name='chat_key')",
        [], |r| r.get(0),
    )?;
    if !has_key {
        tx.execute_batch("ALTER TABLE accounts ADD COLUMN chat_key TEXT")?;
    }
    let member = |email: &str| -> Result<Member> {
        let (id, key): (i32, Option<String>) = tx.query_row(
            "SELECT id,chat_key FROM accounts WHERE email=?1", [email],
            |r| Ok((r.get(0)?,r.get(1)?)),
        )?;
        let key = match key {
            Some(key) => key,
            None => {
                let key = Uuid::new_v4().to_string();
                tx.execute("UPDATE accounts SET chat_key=?2 WHERE id=?1", params![id,key])?;
                key
            }
        };
        Ok(Member {id, email: email.into(), key})
    };
    let a = member(&PAIR[0])?;
    let b = member(&PAIR[1])?;
    tx.commit()?;
    let mut keys = [&a.key, &b.key];
    keys.sort_unstable();
    let id = Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{}:{}", keys[0], keys[1]).as_bytes()).to_string();
    Ok(if a.id == account {(a,b,id)} else {(b,a,id)})
}

pub(crate) async fn lines(db: &db::Db, store: &Arc<SqliteMailStore>, account: i32, args: Value) -> Result<Value> {
    let db = db.clone();
    let store = store.clone();
    tokio::task::spawn_blocking(move || {
        let (_, peer, chat) = pair(&db, account)?;
        ensure!(args["id"].is_null() || args["id"] == chat, "chat refused");
        let after = args["after"].as_i64();
        let before = args["before"].as_i64();
        ensure!(after.is_none() || before.is_none(), "only one cursor");
        let limit = args["limit"].as_i64().unwrap_or(100).clamp(1, 5100);
        let lines = store.chat_lines(account, &chat, after, before, limit)?;
        eprintln!("CHAT_READ account={account} count={}",lines.len());
        Ok(json!({"id":chat,"peer":peer.email,"lines":lines}))
    }).await?
}

pub(crate) async fn create(db: &db::Db, store: &Arc<SqliteMailStore>, account: i32, entry: &Value) -> Result<Value> {
    ensure!(entry.as_object().is_some_and(|m| m.len() == 1), "chat create must contain only the vendor property");
    let args = entry[VENDOR].clone();
    let db = db.clone();
    let store = store.clone();
    let result = tokio::task::spawn_blocking(move || {
        let (sender, peer, chat) = pair(&db, account)?;
        ensure!(args["id"] == chat && args.as_object().is_some_and(|m| m.len() == 3), "chat refused");
        let line_id = args["lineId"].as_str().ok_or_else(|| anyhow!("lineId required"))?
            .parse::<Uuid>()?.to_string();
        let text = args["text"].as_str().filter(|text| !text.trim().is_empty())
            .ok_or_else(|| anyhow!("text required"))?;
        let (mut own, _) = store.file_chat_line(account, &peer.key, &chat, &line_id, &sender.email, &peer.email, text, true)?;
        if own.state == "delivered" {
            return Ok(serde_json::to_value(own)?);
        }
        if fault("kill-between") {
            std::fs::write(root().unwrap().join("between"), &line_id)?;
            // Park at the committed sender copy until the harness kills maild.
            std::thread::sleep(std::time::Duration::from_secs(30));
        }
        let delivery = if fault("fail-peer") {
            Err(anyhow!("fixture refused peer filing"))
        } else {
            store.file_chat_line(peer.id, &sender.key, &chat, &line_id, &sender.email, &peer.email, &own.text, false)
        };
        let filed = clock();
        if let Ok((line, true)) = &delivery
            && !fault("drop-event")
        {
            let _ = CHANGES.send(Change {account: peer.id, chat: chat.clone(), seq: line.seq, filed});
        }
        own.state = store.set_chat_state(account, &chat, own.seq, if delivery.is_ok() {"delivered"} else {"failed"})?;
        Ok::<_, anyhow::Error>(serde_json::to_value(own)?)
    }).await??;
    if fault("drop-answer") {
        // Let the client deadline elapse after both commits.
        std::future::pending::<()>().await;
    }
    Ok(result)
}
