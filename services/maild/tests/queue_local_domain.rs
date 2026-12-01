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
    for _ in 0..60 {
        queue::enqueue_submission(
            &db.conn,
            "",
            &["remote@example.net".into()],
            mds::BlobHash([1; 32]),
            uuid::Uuid::new_v4(),
        )
        .await?;
    }
    let local = queue::enqueue_submission(
        &db.conn,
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
            if status == "bounced" {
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
        rows.iter()
            .all(|row| row.attempts == 0 && row.last_error.is_none())
    );
    Ok(())
}

#[tokio::test]
async fn unknown_authoritative_recipient_bounces_without_mx() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let mx = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let cfg = Config {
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
    let hash = built
        .app_state
        .mailstore
        .put_blob(b"From: sender@example.net\r\n\r\nbody")?;
    let id = queue::enqueue_submission(
        &built.app_state.db.conn,
        "",
        &["unknown@example.org".into()],
        hash,
        uuid::Uuid::new_v4(),
    )
    .await?;
    let outcome = async {
        loop {
            let result: (String, Option<String>) =
                built.app_state.db.conn.lock().unwrap().query_row(
                    "SELECT status,last_reply FROM smtp_delivery WHERE queue_id=?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
            if result.0 == "bounced" {
                assert!(result.1.unwrap().contains("550 5.1.1"));
                return anyhow::Ok(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::select! {
        _ = mx.accept() => panic!("authoritative recipient reached MX"),
        result = tokio::time::timeout(Duration::from_secs(45), outcome) => result??,
    }
    assert!(
        queue::pending(&built.app_state.db.conn, id)
            .await?
            .is_empty()
    );
    Ok(())
}
