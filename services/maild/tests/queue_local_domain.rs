// SPDX-License-Identifier: MIT OR Apache-2.0
//! Real runtime and queue worker: authoritative recipients never reach the MX.
use maild::{
    config::Config,
    mailstore::MailStore,
    runtime::{RuntimeOpts, build_runtime},
    smtp::queue,
};
use props::{Actor, MergeMode, RecordKey, SetOpts, Version};
use std::time::Duration;

#[tokio::test]
async fn remote_off_recovers_terminal_payload_and_preserves_mixed_success() -> anyhow::Result<()> {
    recovery_with_snapshot_failure(false).await
}

#[tokio::test]
async fn list_failure_still_delivers_local_account() -> anyhow::Result<()> {
    recovery_with_snapshot_failure(true).await
}

async fn recovery_with_snapshot_failure(fail_list: bool) -> anyhow::Result<()> {
    use mds::Mds;
    let tmp = tempfile::tempdir()?;
    let cfg = Config {
        remote_delivery: false,
        database_path: tmp.path().join("mail.db").display().to_string(),
        blob_dir: tmp.path().join("blobs").display().to_string(),
        mds_dir: tmp.path().join("mds").display().to_string(),
        spam_db_dir: Some(tmp.path().join("spam").display().to_string()),
        rule_stats_dir: Some(tmp.path().join("rules").display().to_string()),
        smtp_inbound: None,
        smtp_smtps: None,
        imap_imaps: None,
        spam_enabled: Some(false),
        ..Config::default()
    };
    let built = build_runtime(
        &cfg,
        RuntimeOpts {
            enable_bus: false,
            disable_outbound_delivery: false,
            test_mx_overrides: Default::default(),
        },
    )
    .await?;
    built.accounts_runtime().set(
        RecordKey::collection(maild::props::accounts::namespace_name(), "alice@example.org"),
        serde_json::from_value(serde_json::json!({"email":"alice@example.org","password":bcrypt::hash("test-password",4)?,"spam_enabled":false}))?,
        SetOpts { expected_version:Some(Version::zero()),merge:MergeMode::Replace,
            actor:Actor::service("queue-test")?,cause:None,ts_ms:0 },
    ).await?;
    let db = &built.app_state.db;
    let ms = &built.app_state.mailstore;
    let account = maild::db::account::get_by_email(&db.conn, "alice@example.org")
        .await?
        .unwrap()
        .id;
    let retired_hash = ms.put_blob(b"From: sender@example.net\r\n\r\nterminal crash leftover")?;
    let retired = queue::enqueue_submission(
        db,
        "",
        &["old@example.net".into()],
        retired_hash,
        uuid::Uuid::new_v4(),
    )
    .await?;
    queue::recipient_result(
        &db.conn,
        retired,
        "old@example.net",
        "delivered",
        "250 done before crash",
    )
    .await?;
    // No mark_delivered: reproduce a crash after the last terminal receipt.
    built
        .app_state
        .domains_runtime
        .set(
            RecordKey::collection(
                maild::props::domains::namespace_name(),
                "broken.example.org",
            ),
            maild::props::domains::defaults_value("broken.example.org"),
            SetOpts {
                expected_version: Some(Version::zero()),
                merge: MergeMode::Replace,
                actor: Actor::service("queue-test")?,
                cause: None,
                ts_ms: 0,
            },
        )
        .await?;
    let bad_hash = ms.put_blob(b"From: sender@example.net\r\n\r\ncorrupt policy held content")?;
    let bad = queue::enqueue_submission(
        db,
        "",
        &["unknown@broken.example.org".into()],
        bad_hash,
        uuid::Uuid::new_v4(),
    )
    .await?;
    {
        let conn = db.conn.lock().unwrap();
        assert_eq!(conn.execute("UPDATE __props_values SET value_json=json_set(value_json,'$.role',false) WHERE namespace='domains' AND key='broken.example.org'",[])?,1);
        if fail_list {
            conn.execute("UPDATE __props_values SET value_json='invalid-json' WHERE namespace='domains' AND key='broken.example.org'",[])?;
        }
        conn.execute(
            "UPDATE smtp_queue SET next_retry='2000-01-01' WHERE id=?1",
            [bad],
        )?;
    }
    let mixed_hash =
        ms.put_blob(b"From: sender@example.net\r\nSubject: mixed\r\n\r\nlocal success")?;
    let mixed = queue::enqueue_submission(
        db,
        "",
        &[
            "alice@example.org".into(),
            "second@example.org".into(),
            "remote@example.net".into(),
        ],
        mixed_hash,
        uuid::Uuid::new_v4(),
    )
    .await?;
    {
        let conn = db.conn.lock().unwrap();
        conn.execute(
            "UPDATE smtp_queue SET local_account_id=?2 WHERE id=?1",
            rusqlite::params![mixed, account],
        )?;
        conn.execute("UPDATE smtp_delivery SET target='alice@example.org' WHERE queue_id=?1 AND recipient IN ('alice@example.org','second@example.org')",[mixed])?;
    }
    queue::flush(db).await?;
    tokio::time::timeout(Duration::from_secs(45),async {
        loop {
            let done: bool = db.conn.lock().unwrap().query_row("SELECT status='delivered' FROM smtp_delivery WHERE queue_id=?1 AND recipient='alice@example.org'",[mixed],|r|r.get(0))?;
            if done { return anyhow::Ok(()); }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("mixed local success must run through process_queue")?;
    if !fail_list {
        assert!(
            db.conn.lock().unwrap().query_row(
                "SELECT next_retry>datetime('now') AND attempts=0 FROM smtp_queue WHERE id=?1",
                [bad],
                |r| r.get::<_, bool>(0)
            )?,
            "corrupt domain must defer its own row without aborting local delivery"
        );
        let error: String = db.conn.lock().unwrap().query_row(
            "SELECT last_error FROM smtp_queue WHERE id=?1",
            [bad],
            |r| r.get(0),
        )?;
        assert_ne!(error, "remote delivery disabled; held");
        // A pass recovers before it delivers. Rows that arrive in between are
        // delivered by that pass and recovered by the next one, which comes within
        // 30 seconds. The corrupt policy row uses its own payload, so it cannot
        // preserve the terminal row's content by sharing its hash.
        tokio::time::timeout(Duration::from_secs(45), async {
            loop {
                let rows = queue::list(&db.conn, 100).await?;
                if !rows.iter().any(|e| e.id == retired)
                    && ms.mds().get_blob(&retired_hash).is_err()
                {
                    return anyhow::Ok(());
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("terminal recovery must retire stranded row and release its payload")?;
    }
    assert_eq!(
        queue::pending(&db.conn, mixed).await?,
        vec!["remote@example.net"],
        "mixed local success must preserve pending remote receipt"
    );
    assert!(
        queue::list(&db.conn, 100)
            .await?
            .iter()
            .any(|e| e.id == mixed),
        "mixed success must not retire remote work"
    );
    let inbox = ms
        .mailbox_by_role(account, maild::mailstore::MailboxRole::Inbox)?
        .unwrap();
    assert_eq!(
        ms.list_emails_in_mailbox(account, inbox, Default::default())?
            .len(),
        1
    );
    assert!(ms.mds().get_blob(&mixed_hash).is_ok());
    Ok(())
}

#[tokio::test]
async fn remote_off_holds_queue_while_local_retries_run() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let cfg = Config {
        remote_delivery: false,
        database_path: tmp.path().join("mail.db").display().to_string(),
        blob_dir: tmp.path().join("blobs").display().to_string(),
        mds_dir: tmp.path().join("mds").display().to_string(),
        spam_db_dir: Some(tmp.path().join("spam").display().to_string()),
        rule_stats_dir: Some(tmp.path().join("rules").display().to_string()),
        smtp_inbound: None,
        smtp_smtps: None,
        imap_imaps: None,
        spam_enabled: Some(false),
        ..Config::default()
    };
    let db = maild::db::Db::connect(&cfg.database_path, &cfg.blob_dir).await?;
    db.migrate().await?;
    db.conn.lock().unwrap().execute_batch("INSERT INTO smtp_queue_audit(id,queue_id,actor,action) VALUES(1,999,'test','cancel'); INSERT INTO smtp_cancel_payload(audit_id,blob_hash) VALUES(1,'poison');")?;
    for _ in 0..60 {
        queue::enqueue_submission(
            &db,
            "",
            &["remote@example.net".into()],
            mds::BlobHash([1; 32]),
            uuid::Uuid::new_v4(),
        )
        .await?;
    }
    let local = queue::enqueue_submission(
        &db,
        "",
        &["gone@example.org".into()],
        mds::BlobHash([1; 32]),
        uuid::Uuid::new_v4(),
    )
    .await?;
    {
        let conn = db.conn.lock().unwrap();
        conn.execute(
            "UPDATE smtp_queue SET next_retry='2000-01-01' WHERE local_account_id IS NULL",
            [],
        )?;
        conn.execute(
            "UPDATE smtp_queue SET next_retry='2001-01-01',local_account_id=999 WHERE id=?1",
            [local],
        )?;
    }
    db.conn.lock().unwrap().execute(
        "UPDATE smtp_delivery SET target='gone@example.org' WHERE queue_id=?1",
        [local],
    )?;
    let _built = build_runtime(
        &cfg,
        RuntimeOpts {
            enable_bus: false,
            disable_outbound_delivery: false,
            test_mx_overrides: Default::default(),
        },
    )
    .await?;
    // The later local row is a state-based barrier for one complete remote pass.
    tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            let status: String = db.conn.lock().unwrap().query_row(
                "SELECT status FROM smtp_delivery WHERE queue_id=?1",
                [local],
                |r| r.get(0),
            )?;
            let retired: bool = db.conn.lock().unwrap().query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM smtp_queue WHERE id=?1)",
                [local],
                |r| r.get(0),
            )?;
            if status == "bounced" && retired {
                return anyhow::Ok(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("local retries must not starve behind held remote rows")?;
    let rows = queue::list(&db.conn, 100).await?;
    assert_eq!(
        rows.len(),
        60,
        "local retry must drain even with remote delivery disabled"
    );
    assert_eq!(
        rows[0].attempts, 0,
        "remote switch must hold without consuming attempts"
    );
    assert!(rows[0].last_error.is_none());
    assert!(
        queue::fetch_ready_for_delivery(&db.conn, 50, Some(vec![]))
            .await?
            .is_empty(),
        "held remote rows must be excluded from selection"
    );
    assert!(
        rows.iter()
            .all(|row| row.attempts == 0 && row.last_error.is_none())
    );
    Ok(())
}

#[tokio::test]
async fn unknown_authoritative_recipient_bounces_without_mx() -> anyhow::Result<()> {
    unknown_authoritative(true).await
}

#[tokio::test]
async fn remote_off_unknown_local_gets_ndr_while_remote_is_held() -> anyhow::Result<()> {
    unknown_authoritative(false).await
}

async fn unknown_authoritative(remote_delivery: bool) -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let mx = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let cfg = Config {
        remote_delivery,
        hostname: "mail.example.org".into(),
        database_path: tmp.path().join("mail.db").display().to_string(),
        blob_dir: tmp.path().join("blobs").display().to_string(),
        mds_dir: tmp.path().join("mds").display().to_string(),
        spam_db_dir: Some(tmp.path().join("spam").display().to_string()),
        rule_stats_dir: Some(tmp.path().join("rules").display().to_string()),
        smtp_inbound: None,
        smtp_smtps: None,
        imap_imaps: None,
        spam_enabled: Some(false),
        ..Config::default()
    };
    let built = build_runtime(
        &cfg,
        RuntimeOpts {
            enable_bus: false,
            disable_outbound_delivery: false,
            test_mx_overrides: [("example.org".into(), mx.local_addr()?)].into(),
        },
    )
    .await?;
    built
        .app_state
        .domains_runtime
        .set(
            RecordKey::collection(maild::props::domains::namespace_name(), "example.org"),
            maild::props::domains::defaults_value("example.org"),
            SetOpts {
                expected_version: Some(Version::zero()),
                merge: MergeMode::Replace,
                actor: Actor::service("queue-test")?,
                cause: None,
                ts_ms: 0,
            },
        )
        .await?;
    built.accounts_runtime().set(
        RecordKey::collection(maild::props::accounts::namespace_name(), "alice@example.org"),
        serde_json::from_value(serde_json::json!({"email":"alice@example.org","password":bcrypt::hash("test-password",4)?,"spam_enabled":false}))?,
        SetOpts { expected_version: Some(Version::zero()), merge: MergeMode::Replace, actor: Actor::service("queue-test")?, cause: None, ts_ms: 0 },
    ).await?;
    let sender = maild::db::account::get_by_email(&built.app_state.db.conn, "alice@example.org")
        .await?
        .unwrap()
        .id;
    let hash = built
        .app_state
        .mailstore
        .put_blob(b"From: sender@example.net\r\n\r\nbody")?;
    let id = queue::enqueue_submission(
        &built.app_state.db,
        "alice@example.org",
        &["unknown@example.org".into()],
        hash,
        uuid::Uuid::new_v4(),
    )
    .await?;
    let held = if !remote_delivery {
        Some(
            queue::enqueue_submission(
                &built.app_state.db,
                "",
                &[
                    "unknown@example.org".into(),
                    "remote@example.net".into(),
                    "remote@child.example.org".into(),
                    "remote@[192.0.2.1]".into(),
                ],
                hash,
                uuid::Uuid::new_v4(),
            )
            .await?,
        )
    } else {
        None
    };
    let mut invalid = Vec::new();
    if !remote_delivery {
        for recipient in ["unknown@example.org.", "unparseable"] {
            invalid.push(
                queue::enqueue_submission(
                    &built.app_state.db,
                    "alice@example.org",
                    &[recipient.into()],
                    hash,
                    uuid::Uuid::new_v4(),
                )
                .await?,
            );
        }
    }
    let outcome = async {
        loop {
            let result: (String, Option<String>) =
                built.app_state.db.conn.lock().unwrap().query_row(
                    "SELECT status,last_reply FROM smtp_delivery WHERE queue_id=?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
            if result.0 == "bounced" {
                let conn = built.app_state.db.conn.lock().unwrap();
                let finished = invalid.iter().all(|id| {
                    conn.query_row(
                        "SELECT status='bounced' FROM smtp_delivery WHERE queue_id=?1",
                        [id],
                        |r| r.get::<_, bool>(0),
                    )
                    .unwrap_or(false)
                });
                drop(conn);
                if !finished {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    continue;
                }
                assert!(result.1.unwrap().contains("550 5.1.1"));
                let ms = &built.app_state.mailstore;
                let inbox = ms
                    .mailbox_by_role(sender, maild::mailstore::MailboxRole::Inbox)?
                    .unwrap();
                let messages = ms.list_emails_in_mailbox(
                    sender,
                    inbox,
                    maild::mailstore::ListOpts::default(),
                )?;
                if let Some(ndr) = messages.first() {
                    use mds::Mds;
                    let bytes = ms.mds().get_blob(&ndr.blob_hash)?;
                    let text = String::from_utf8_lossy(&bytes);
                    assert!(text.contains("unknown@example.org"));
                    assert!(text.contains("550 5.1.1"));
                    return anyhow::Ok(());
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::select! {
        _ = mx.accept() => panic!("authoritative recipient reached MX"),
        result = tokio::time::timeout(Duration::from_secs(45), outcome) => result.expect("unknown authoritative recipient must receive a local NDR")?,
    }
    if let Some(held) = held {
        // The worker records a bounce first and removes its queue row in a
        // second step, so a bounced delivery can still have its row here. Rows
        // created in the same second have no set order, so also wait until the
        // remaining row has been held.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let rows = loop {
            let rows = queue::list(&built.app_state.db.conn, 100).await?;
            let settled = rows.len() <= 1 && rows.iter().all(|row| row.last_error.is_some());
            if settled || tokio::time::Instant::now() >= deadline {
                break rows;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(
            rows.len(),
            1,
            "only genuinely remote recipients should remain held"
        );
        assert_eq!(rows[0].id, held);
        assert_eq!(rows[0].attempts, 0);
        assert_eq!(
            rows[0].last_error.as_deref(),
            Some("remote delivery disabled; held")
        );
        assert_eq!(
            queue::pending(&built.app_state.db.conn, held).await?,
            [
                "remote@example.net",
                "remote@child.example.org",
                "remote@[192.0.2.1]"
            ]
        );
    }
    assert!(
        queue::pending(&built.app_state.db.conn, id)
            .await?
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn cancel_waits_for_hanging_mx_and_protects_terminal_receipts() -> anyhow::Result<()> {
    use tokio::io::AsyncWriteExt;
    let tmp = tempfile::tempdir()?;
    let mx = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let cfg = Config {
        database_path: tmp.path().join("mail.db").display().to_string(),
        blob_dir: tmp.path().join("blobs").display().to_string(),
        mds_dir: tmp.path().join("mds").display().to_string(),
        spam_db_dir: Some(tmp.path().join("spam").display().to_string()),
        rule_stats_dir: Some(tmp.path().join("rules").display().to_string()),
        smtp_inbound: None,
        smtp_smtps: None,
        imap_imaps: None,
        spam_enabled: Some(false),
        ..Config::default()
    };
    let built = build_runtime(
        &cfg,
        RuntimeOpts {
            enable_bus: false,
            disable_outbound_delivery: false,
            test_mx_overrides: [("example.net".into(), mx.local_addr()?)].into(),
        },
    )
    .await?;
    let db = built.app_state.db.clone();
    let store = built.app_state.mailstore.clone();
    let hash = store.put_blob(b"From: alice@example.org\r\n\r\nnever sent")?;
    let id = queue::enqueue_submission(
        &db,
        "",
        &["remote@example.net".into()],
        hash,
        uuid::Uuid::new_v4(),
    )
    .await?;
    let (mut peer, _) = tokio::time::timeout(Duration::from_secs(45), mx.accept()).await??;
    // Holding the greeting keeps the worker inside the complete-attempt lock.
    let cancel = queue::cancel(&db, &store, id, "operator");
    tokio::pin!(cancel);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut cancel)
            .await
            .is_err(),
        "cancel must wait behind an active SMTP attempt"
    );
    peer.write_all(b"451 4.3.0 Try later\r\n").await?;
    drop(peer);
    assert!(tokio::time::timeout(Duration::from_secs(45), &mut cancel).await??);
    assert!(
        queue::list(&db.conn, 50).await?.is_empty(),
        "cancelled row must not be retried"
    );
    queue::recipient_result(
        &db.conn,
        id,
        "remote@example.net",
        "delivered",
        "250 stale completion",
    )
    .await?;
    let receipt: (String, String) = db.conn.lock().unwrap().query_row(
        "SELECT status,last_reply FROM smtp_delivery WHERE queue_id=?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!(
        receipt,
        ("bounced".into(), "550 5.7.1 Cancelled by operator".into()),
        "late completion must not rewrite a bounced receipt"
    );
    assert!(queue::pending(&db.conn, id).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn transient_local_delivery_exhausts_attempts() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let cfg = Config {
        remote_delivery: false,
        database_path: tmp.path().join("mail.db").display().to_string(),
        blob_dir: tmp.path().join("blobs").display().to_string(),
        mds_dir: tmp.path().join("mds").display().to_string(),
        spam_db_dir: Some(tmp.path().join("spam").display().to_string()),
        rule_stats_dir: Some(tmp.path().join("rules").display().to_string()),
        smtp_inbound: None,
        smtp_smtps: None,
        imap_imaps: None,
        spam_enabled: Some(false),
        ..Config::default()
    };
    let built = build_runtime(
        &cfg,
        RuntimeOpts {
            enable_bus: false,
            disable_outbound_delivery: false,
            test_mx_overrides: Default::default(),
        },
    )
    .await?;
    built.accounts_runtime().set(
        RecordKey::collection(maild::props::accounts::namespace_name(),"retry@example.org"),
        serde_json::from_value(serde_json::json!({"email":"retry@example.org","password":bcrypt::hash("test-password",4)?,"spam_enabled":false}))?,
        SetOpts {expected_version:Some(Version::zero()),merge:MergeMode::Replace,actor:Actor::service("queue-test")?,cause:None,ts_ms:0}).await?;
    let db = &built.app_state.db;
    let account = maild::db::account::get_by_email(&db.conn, "retry@example.org")
        .await?
        .unwrap()
        .id;
    // A real account with a missing CAS payload produces a transient local
    // error, rather than the permanent missing-account refusal.
    let id = queue::enqueue_submission(
        db,
        "",
        &["retry@example.org".into()],
        mds::BlobHash([7; 32]),
        uuid::Uuid::new_v4(),
    )
    .await?;
    {
        let conn = db.conn.lock().unwrap();
        conn.execute(
            "UPDATE smtp_queue SET attempts=8,local_account_id=?2 WHERE id=?1",
            rusqlite::params![id, account],
        )?;
        conn.execute(
            "UPDATE smtp_delivery SET target='retry@example.org' WHERE queue_id=?1",
            [id],
        )?;
    }
    queue::flush(db).await?;
    tokio::time::timeout(Duration::from_secs(75), async {
        loop {
            let rows = queue::list(&db.conn, 10).await?;
            if rows.first().is_some_and(|row| row.attempts == 9) {
                assert!(
                    db.conn.lock().unwrap().query_row(
                        "SELECT next_retry>datetime('now') FROM smtp_queue WHERE id=?1",
                        [id],
                        |r| r.get::<_, bool>(0)
                    )?,
                    "local retry must set backoff"
                );
                queue::flush(db).await?;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        loop {
            if queue::list(&db.conn, 10).await?.is_empty() {
                let status: String = db.conn.lock().unwrap().query_row(
                    "SELECT status FROM smtp_delivery WHERE queue_id=?1",
                    [id],
                    |r| r.get(0),
                )?;
                assert_eq!(
                    status, "bounced",
                    "transient local failure must terminate at exhaustion"
                );
                return anyhow::Ok(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("transient local retries must consume attempts and exhaust")?;
    Ok(())
}
