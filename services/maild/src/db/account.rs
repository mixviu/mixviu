// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Account storage operations.

use std::sync::{Arc, Mutex};

use anyhow::Result;
use rusqlite::{Connection, params};

pub(crate) fn migrate_zone(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    if !tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('accounts') WHERE name='zone')",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        tx.execute_batch("ALTER TABLE accounts ADD COLUMN zone TEXT;
            INSERT INTO changelog(account_id,object_type,object_id,change_type)
                SELECT account_id,'Calendar',id,'updated' FROM calendars WHERE timezone='UTC';
            UPDATE calendars SET timezone=NULL WHERE timezone='UTC';
            UPDATE calendar_item_window SET generation=generation+1, scan_after='', ready=0, max_duration=0;")?;
    }
    tx.execute_batch("CREATE TRIGGER IF NOT EXISTS accounts_calendar_zone_changed
        AFTER UPDATE OF zone ON accounts WHEN NEW.zone IS NOT OLD.zone BEGIN
            UPDATE calendar_item_window SET generation=generation+1, scan_after='', ready=0, max_duration=0
              WHERE account_id=NEW.id;
        END;")?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
#[test]
fn zone_migration_records_only_the_calendars_it_clears() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(crate::db::SCHEMA).unwrap();
    db.execute_batch(
        "ALTER TABLE accounts DROP COLUMN zone;
         INSERT INTO accounts(id,email,password) VALUES(1,'one@example.org','unused');
         INSERT INTO calendars(id,account_id,name,timezone) VALUES
             ('utc',1,'UTC','UTC'),('named',1,'Named','Australia/Brisbane'),('absent',1,'Absent',NULL);",
    ).unwrap();
    migrate_zone(&mut db).unwrap();
    migrate_zone(&mut db).unwrap();
    let object: String = db.query_row(
        "SELECT group_concat(object_id) FROM changelog WHERE account_id=1 AND object_type='Calendar' AND change_type='updated'",
        [], |row| row.get(0),
    ).unwrap();
    assert_eq!(object, "utc");
    let count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM calendars WHERE account_id=1 AND timezone IS NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 2);
}

pub(crate) fn zone(conn: &Connection, account: i32) -> Result<Option<String>> {
    Ok(
        conn.query_row("SELECT zone FROM accounts WHERE id=?1", [account], |row| {
            row.get(0)
        })?,
    )
}

pub(crate) fn migrate_chat_keys(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let has_column: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('accounts') WHERE name='chat_key')",
        [],
        |row| row.get(0),
    )?;
    if !has_column {
        tx.execute("ALTER TABLE accounts ADD COLUMN chat_key TEXT", [])?;
    }

    // SQLite generates the key even if an older maild inserts the row after a rollback.
    // The version nibble is 4 and the variant nibble is one of 8, 9, a, b.
    let uuid = "lower(hex(randomblob(4)) || '-' || hex(randomblob(2)) || '-4' ||
        substr(hex(randomblob(2)), 2) || '-' || substr('89ab', (random() & 3) + 1, 1) ||
        substr(hex(randomblob(2)), 2) || '-' || hex(randomblob(6)))";
    tx.execute_batch(&format!(
        "CREATE UNIQUE INDEX IF NOT EXISTS accounts_chat_key ON accounts(chat_key);
         UPDATE accounts SET chat_key = {uuid} WHERE chat_key IS NULL;
         CREATE TRIGGER IF NOT EXISTS accounts_new_chat_key AFTER INSERT ON accounts
         WHEN NEW.chat_key IS NULL BEGIN
             UPDATE accounts SET chat_key = {uuid} WHERE id = NEW.id;
         END;
         -- What a removed account kept elsewhere is given back only on this
         -- record. A key that is just not there may mean a wrong database.
         CREATE TABLE IF NOT EXISTS chat_groups (
             chat_id TEXT PRIMARY KEY, revision INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS chat_group_members (
             chat_id TEXT NOT NULL REFERENCES chat_groups(chat_id),
             member_key TEXT NOT NULL, address TEXT NOT NULL,
             joined INTEGER NOT NULL, left_at INTEGER,
             PRIMARY KEY(chat_id,member_key)
         );
         CREATE TABLE IF NOT EXISTS chat_group_changes (
             chat_id TEXT NOT NULL, revision INTEGER NOT NULL,
             actor TEXT NOT NULL, line_id TEXT NOT NULL,
             -- A rejoin overwrites joined. Recovery needs the original audience.
             recipients TEXT NOT NULL DEFAULT '[]',
             PRIMARY KEY(chat_id,revision), UNIQUE(chat_id,actor,line_id)
         );
         CREATE INDEX IF NOT EXISTS chat_group_active_member
             ON chat_group_members(member_key,chat_id) WHERE left_at IS NULL;
         CREATE TABLE IF NOT EXISTS removed_chat_keys (chat_key TEXT PRIMARY KEY);
         CREATE TABLE IF NOT EXISTS chat_people (
             full_key TEXT PRIMARY KEY, domain TEXT NOT NULL, address TEXT NOT NULL,
             name TEXT, last_answer TEXT, answered_at INTEGER
         );
         CREATE INDEX IF NOT EXISTS chat_people_address ON chat_people(address);
         CREATE INDEX IF NOT EXISTS chat_people_domain ON chat_people(domain);
         CREATE TABLE IF NOT EXISTS chat_peer_rate (
             sender TEXT NOT NULL, received INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS chat_peer_rate_time ON chat_peer_rate(received);
         CREATE INDEX IF NOT EXISTS chat_peer_rate_sender ON chat_peer_rate(sender,received);
         CREATE TABLE IF NOT EXISTS chat_peer_history (
             at INTEGER NOT NULL, node TEXT, action TEXT NOT NULL, reason TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS chat_nodes (
             node TEXT PRIMARY KEY, away_since INTEGER, last_answer INTEGER,
             reason TEXT, incoming TEXT, outgoing INTEGER
         );"
    ))?;
    if !tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('removed_chat_keys') WHERE name='domain')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        tx.execute_batch(
            "ALTER TABLE removed_chat_keys ADD COLUMN domain TEXT;
                          DROP TRIGGER IF EXISTS accounts_removed_chat_key;",
        )?;
    }
    // The file worker also uses the key migration on an ID-only table.
    let domain = if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('accounts') WHERE name='email')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        "lower(substr(OLD.email,instr(OLD.email,'@')+1))"
    } else {
        "NULL"
    };
    tx.execute_batch(&format!(
        "CREATE TRIGGER IF NOT EXISTS accounts_removed_chat_key AFTER DELETE ON accounts
         WHEN OLD.chat_key IS NOT NULL BEGIN
             INSERT OR IGNORE INTO removed_chat_keys(chat_key,domain)
             VALUES (OLD.chat_key,{domain});
         END;"
    ))?;
    tx.commit()?;
    Ok(())
}

#[derive(Debug)]
pub struct Account {
    pub id: i32,
    pub email: String,
    pub password: String,
    pub name: Option<String>,
    #[allow(dead_code)]
    pub quota: i64,
    pub spam_enabled: bool,
    pub spam_threshold: f64,
}

fn row_to_account(row: &rusqlite::Row<'_>) -> rusqlite::Result<Account> {
    Ok(Account {
        id: row.get(0)?,
        email: row.get(1)?,
        password: row.get(2)?,
        name: row.get(3)?,
        quota: row.get(4)?,
        spam_enabled: row.get::<_, i32>(5)? != 0,
        spam_threshold: row.get(6)?,
    })
}

pub async fn get_by_email(conn: &Arc<Mutex<Connection>>, email: &str) -> Result<Option<Account>> {
    let conn = conn.clone();
    let email = email.to_string();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let mut stmt = conn.prepare(
            "SELECT id, email, password, name, quota, \
             COALESCE(spam_enabled, 1) as spam_enabled, \
             COALESCE(spam_threshold, 0.5) as spam_threshold \
             FROM accounts WHERE email = ?1",
        )?;
        let mut rows = stmt.query_map(params![email], row_to_account)?;
        match rows.next() {
            Some(Ok(account)) => Ok(Some(account)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    })
    .await?
}

pub async fn list(conn: &Arc<Mutex<Connection>>) -> Result<Vec<Account>> {
    let conn = conn.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let mut stmt = conn.prepare(
            "SELECT id, email, password, name, quota, \
             COALESCE(spam_enabled, 1) as spam_enabled, \
             COALESCE(spam_threshold, 0.5) as spam_threshold \
             FROM accounts ORDER BY id",
        )?;
        let rows = stmt.query_map([], row_to_account)?;
        let mut accounts = Vec::new();
        for row in rows {
            accounts.push(row?);
        }
        Ok(accounts)
    })
    .await?
}

/// Get an account by ID (for Identity/get).
pub async fn get_by_id(conn: &Arc<Mutex<Connection>>, account_id: i32) -> Result<Option<Account>> {
    let conn = conn.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|e| anyhow::anyhow!("lock error: {e}"))?;
        let mut stmt = conn.prepare(
            "SELECT id, email, password, name, quota, \
             COALESCE(spam_enabled, 1) as spam_enabled, \
             COALESCE(spam_threshold, 0.5) as spam_threshold \
             FROM accounts WHERE id = ?1",
        )?;
        let mut rows = stmt.query_map(params![account_id], row_to_account)?;
        match rows.next() {
            Some(Ok(account)) => Ok(Some(account)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    })
    .await?
}
