//! Shared, durable submission admission. Reservations are deliberately not
//! refunded: failures and retries consume quota, so crashes cannot reopen it.
use crate::{bus::accounts::LOCK_PREFIX, db::Db};
use anyhow::{Context, Result};

pub(crate) const CONTACTS: &str = r#""contacts""#;

#[derive(Debug)]
pub(crate) struct ContactsUnavailable;

impl std::fmt::Display for ContactsUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Contact lookup temporarily unavailable")
    }
}

#[derive(Debug)]
pub(crate) struct MissingContacts(pub Vec<String>);

impl MissingContacts {
    pub(crate) fn hint(&self) -> String {
        format!("Ask a person to add {} in Contacts.", self.0.join(", "))
    }
}

impl std::fmt::Display for MissingContacts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "recipientNotAllowed. {}", self.hint())
    }
}

#[derive(Debug)]
pub enum Refusal {
    Locked,
    Recipient,
    Rate,
}
impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Locked => "Account is locked",
            Self::Recipient => "recipientNotAllowed",
            Self::Rate => "sendRateExceeded",
        })
    }
}
impl std::error::Error for Refusal {}

// Glob literals, * and ?, ASCII case-insensitive, anchored at both ends.
fn matches(pattern: &str, address: &str) -> bool {
    let p = pattern.to_ascii_lowercase();
    let a = address.to_ascii_lowercase();
    let (p, a) = (p.as_bytes(), a.as_bytes());
    let (mut i, mut j, mut star, mut retry) = (0, 0, None, 0);
    while j < a.len() {
        if i < p.len() && (p[i] == b'?' || p[i] == a[j]) {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == b'*' {
            star = Some(i);
            i += 1;
            retry = j;
        } else if let Some(s) = star {
            retry += 1;
            j = retry;
            i = s + 1;
        } else {
            return false;
        }
    }
    while i < p.len() && p[i] == b'*' {
        i += 1;
    }
    i == p.len()
}

#[cfg(test)]
fn reserve(
    conn: &mut rusqlite::Connection,
    account: i32,
    recipients: &[String],
    now: i64,
) -> Result<()> {
    reserve_messages(conn, account, recipients, now, 1)
}

fn reserve_messages(
    conn: &mut rusqlite::Connection,
    account: i32,
    recipients: &[String],
    now: i64,
    messages: usize,
) -> Result<()> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    refuse_locked(&tx, account)?;
    reserve_on(&tx, account, recipients, now, messages)?;
    tx.commit()?;
    Ok(())
}

/// Caller holds an IMMEDIATE transaction, shared with reply suppression/queueing.
pub(crate) fn reserve_on(
    tx: &rusqlite::Connection,
    account: i32,
    recipients: &[String],
    now: i64,
    messages: usize,
) -> Result<()> {
    check_on(tx, account, recipients, now, messages)?;
    tx.execute(
        "DELETE FROM submission_rate WHERE account_id=?1 AND reserved_at<=?2",
        rusqlite::params![account, now - 3600],
    )?;
    for _ in 0..messages {
        tx.execute(
            "INSERT INTO submission_rate(account_id,reserved_at) VALUES (?1,?2)",
            rusqlite::params![account, now],
        )?;
    }
    Ok(())
}

pub(crate) fn check_on(
    tx: &rusqlite::Connection,
    account: i32,
    recipients: &[String],
    now: i64,
    messages: usize,
) -> Result<()> {
    let messages = i64::try_from(messages)?;
    anyhow::ensure!(
        messages > 0,
        "reservation must contain at least one message"
    );
    let (allowed, rate): (Option<String>, Option<i64>) = tx.query_row(
        "SELECT allowed_recipients, send_rate FROM accounts WHERE id=?1",
        [account],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    check_recipients(tx, account, allowed.as_deref(), recipients)?;
    // Keep future timestamps counted too (clock rollback fails closed).
    if let Some(rate) = rate {
        let used: i64 = tx.query_row(
            "SELECT COUNT(*) FROM submission_rate WHERE account_id=?1 AND reserved_at>?2",
            rusqlite::params![account, now - 3600],
            |r| r.get(0),
        )?;
        if used.checked_add(messages).is_none_or(|total| total > rate) {
            return Err(Refusal::Rate.into());
        }
    }
    Ok(())
}

pub(crate) fn check_recipients(
    conn: &rusqlite::Connection,
    account: i32,
    allowed: Option<&str>,
    recipients: &[String],
) -> Result<()> {
    let Some(allowed) = allowed else {
        return Ok(());
    };
    if allowed == CONTACTS {
        let missing = missing_contacts(conn, account, recipients).context(ContactsUnavailable)?;
        if !missing.is_empty() {
            return Err(anyhow::Error::new(Refusal::Recipient).context(MissingContacts(missing)));
        }
    } else {
        let patterns: Vec<String> = serde_json::from_str(allowed)?;
        if !recipients
            .iter()
            .all(|address| patterns.iter().any(|pattern| matches(pattern, address)))
        {
            return Err(Refusal::Recipient.into());
        }
    }
    Ok(())
}

fn missing_contacts(
    conn: &rusqlite::Connection,
    account: i32,
    recipients: &[String],
) -> Result<Vec<String>> {
    use crate::db::contact::mailbox_key;
    use rusqlite::OptionalExtension;
    let owner: String =
        conn.query_row("SELECT email FROM accounts WHERE id=?1", [account], |r| {
            r.get(0)
        })?;
    let own = mailbox_key(&owner);
    let mut lookup = conn.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM contact_emails e
         JOIN contacts c ON c.id=e.card AND c.account_id=e.account_id
         JOIN addressbooks b ON b.id=c.addressbook_id AND b.account_id=c.account_id
         WHERE e.account_id=?1 AND e.address=?2)",
    )?;
    let mut contains =
        |key: &str| lookup.query_row(rusqlite::params![account, key], |r| r.get::<_, bool>(0));
    let mut missing = Vec::new();
    for address in recipients {
        if let Some(key) = mailbox_key(address)
            && (Some(&key) == own.as_ref()
                || contains(&key)?
                || crate::props::aliases::own_alias(conn, address, &owner)?)
        {
            continue;
        }
        missing.push(address.clone());
    }
    // A card that can't be read may hold one of them, so this is no refusal yet.
    if !missing.is_empty() {
        let damaged: Option<String> = conn
            .query_row(
                "SELECT card FROM contact_emails WHERE account_id=?1 AND address='' LIMIT 1",
                [account],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(card) = damaged {
            tracing::warn!(account, %card, "Contact card can't be read; mail to addresses outside the other cards waits");
            anyhow::bail!("Contact card {card} can't be read");
        }
    }
    Ok(missing)
}

pub async fn admit(db: &Db, account: i32, recipients: &[String]) -> Result<()> {
    admit_messages(db, account, recipients, 1).await
}

pub(crate) fn locked_on(conn: &rusqlite::Connection, account: i32) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT instr(password,?2)=1 FROM accounts WHERE id=?1",
        rusqlite::params![account, LOCK_PREFIX],
        |r| r.get(0),
    )?)
}

/// For mail its owner submits. A locked mailbox still receives, so its
/// forwarding and automatic replies go on.
pub(crate) fn refuse_locked(conn: &rusqlite::Connection, account: i32) -> Result<()> {
    if locked_on(conn, account)? {
        return Err(Refusal::Locked.into());
    }
    Ok(())
}

pub(crate) fn guarded_on(conn: &rusqlite::Connection, account: i32) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT allowed_recipients IS NOT NULL OR send_rate IS NOT NULL FROM accounts WHERE id=?1",
        [account],
        |r| r.get(0),
    )?)
}

pub(crate) async fn is_guarded(db: &Db, account: i32) -> Result<bool> {
    let conn = db.conn.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|_| anyhow::anyhow!("submission DB lock poisoned"))?;
        guarded_on(&conn, account)
    })
    .await?
}

pub(crate) async fn redirects_allowed(
    db: &Db,
    account: i32,
    targets: Vec<(String, bool)>,
) -> Result<bool> {
    let conn = db.conn.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<()> {
        let mut conn = conn
            .lock()
            .map_err(|_| anyhow::anyhow!("submission DB lock poisoned"))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let guarded = guarded_on(&tx, account)?;
        let recipients: Vec<String> = targets
            .into_iter()
            .filter(|(_, local)| guarded || !local)
            .map(|(target, _)| target)
            .collect();
        if !recipients.is_empty() {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs() as i64;
            reserve_on(&tx, account, &recipients, now, recipients.len())?;
        }
        tx.commit()?;
        Ok(())
    })
    .await;
    match result {
        Ok(Ok(())) => Ok(true),
        Ok(Err(error)) if error.is::<ContactsUnavailable>() => Err(error),
        error => {
            tracing::warn!(
                account,
                ?error,
                "Account redirect batch suppressed by submission guard"
            );
            Ok(false)
        }
    }
}

async fn admit_messages(
    db: &Db,
    account: i32,
    recipients: &[String],
    messages: usize,
) -> Result<()> {
    let conn = db.conn.clone();
    let recipients = recipients.to_vec();
    tokio::task::spawn_blocking(move || {
        let mut conn = conn
            .lock()
            .map_err(|_| anyhow::anyhow!("submission DB lock poisoned"))?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs() as i64;
        reserve_messages(&mut conn, account, &recipients, now, messages)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn contacts_only_ten_thousand_cards() -> Result<()> {
        let root = tempfile::tempdir()?;
        let db = Db::connect(
            root.path().join("mail.db").to_str().unwrap(),
            root.path().to_str().unwrap(),
        )
        .await?;
        db.migrate().await?;
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO accounts(id,email,password) VALUES(1,'me@example.com','x');
             INSERT INTO addressbooks(id,account_id,name) VALUES('a',1,'Work');
             WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<10000)
             INSERT INTO contacts(id,account_id,addressbook_id,uid,data)
             SELECT n,1,'a',n,json_object('emails',json_object('a',json_object('address',n||'@example.com'))) FROM seq;",
        )?;
        let recipients = ["10000@example.com".to_owned()];
        let mut times = Vec::new();
        for mode in [None, Some(CONTACTS)] {
            conn.execute("UPDATE accounts SET allowed_recipients=?1", [mode])?;
            check_on(&conn, 1, &recipients, 0, 1)?;
            let start = std::time::Instant::now();
            for _ in 0..200 {
                check_on(&conn, 1, &recipients, 0, 1)?;
            }
            times.push(start.elapsed() / 200);
        }
        let added = times[1].saturating_sub(times[0]);
        eprintln!(
            "10k cards: unrestricted {:?}, contacts {:?}, added {added:?}",
            times[0], times[1]
        );
        assert!(added <= std::time::Duration::from_millis(5));
        Ok(())
    }

    /// The property store deletes accounts on its own connection, which has
    /// no `card_emails`.
    #[tokio::test]
    async fn contacts_only_account_deletion_on_another_connection() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("mail.db");
        let db = Db::connect(path.to_str().unwrap(), root.path().to_str().unwrap()).await?;
        db.migrate().await?;
        let addresses = |conn: &rusqlite::Connection| {
            conn.query_row("SELECT count(*) FROM contact_emails", [], |r| {
                r.get::<_, i64>(0)
            })
        };
        db.conn.lock().unwrap().execute_batch(
            r#"INSERT INTO accounts(id,email,password) VALUES(1,'me@example.com','x');
               INSERT INTO addressbooks(id,account_id,name) VALUES('a',1,'Work');
               INSERT INTO contacts(id,account_id,addressbook_id,uid,data)
               VALUES('b',1,'a','b','{"emails":{"a":{"address":"you@example.org"}}}');"#,
        )?;
        let other = rusqlite::Connection::open(&path)?;
        other.execute_batch("PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000;")?;
        assert_eq!(addresses(&other)?, 1);
        other.execute("DELETE FROM accounts WHERE id=1", [])?;
        assert_eq!(addresses(&other)?, 0);
        Ok(())
    }

    #[test]
    fn whole_envelope_and_durable_window() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let mut c = rusqlite::Connection::open(tmp.path()).unwrap();
        c.execute_batch(crate::db::SCHEMA).unwrap();
        c.execute("INSERT INTO accounts(id,email,password,allowed_recipients,send_rate) VALUES (1,'cast@example.com','x','[\"mc@*.example\"]',1)", []).unwrap();
        let good = vec!["mc@door.example".into()];
        assert!(
            reserve(
                &mut c,
                1,
                &["mc@door.example".into(), "other@example.com".into()],
                10000
            )
            .unwrap_err()
            .is::<Refusal>()
        );
        reserve(&mut c, 1, &good, 10000).unwrap();
        drop(c);
        let mut c = rusqlite::Connection::open(tmp.path()).unwrap();
        assert!(
            reserve(&mut c, 1, &good, 13599)
                .unwrap_err()
                .is::<Refusal>()
        );
        reserve(&mut c, 1, &good, 13600).unwrap();
    }
}
