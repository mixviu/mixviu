// SPDX-License-Identifier: MIT OR Apache-2.0
use maild::{db::Db, smtp::queue};

#[tokio::test]
async fn cancel_is_durable_audited_and_idempotent() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Db::connect(
        tmp.path().join("mail.db").to_str().unwrap(),
        tmp.path().to_str().unwrap(),
    )
    .await?;
    db.migrate().await?;
    // An audit write failure must leave payload and recipients retryable.
    db.conn.lock().unwrap().execute_batch(
        "CREATE TRIGGER refuse_cancel BEFORE INSERT ON smtp_queue_audit BEGIN SELECT RAISE(ABORT,'audit unavailable'); END;",
    )?;
    let id = queue::enqueue_submission(
        &db.conn,
        "sender@example.org",
        &["remote@example.net".into()],
        mds::BlobHash([1; 32]),
        uuid::Uuid::new_v4(),
    )
    .await?;
    assert!(queue::cancel(&db.conn, id, "operator").await.is_err());
    assert_eq!(queue::pending(&db.conn, id).await?.len(), 1);
    assert_eq!(queue::fetch_ready(&db.conn, 50).await?.len(), 1);
    db.conn
        .lock()
        .unwrap()
        .execute_batch("DROP TRIGGER refuse_cancel")?;
    assert!(queue::cancel(&db.conn, id, "operator").await?);
    assert!(
        queue::fetch_ready(&db.conn, 50).await?.is_empty(),
        "cancelled mail must never be sent"
    );
    assert!(!queue::cancel(&db.conn, id, "operator").await?);
    assert!(queue::pending(&db.conn, id).await?.is_empty());
    let conn = db.conn.lock().unwrap();
    let audit: (i64, String, String) = conn.query_row(
        "SELECT queue_id,actor,action FROM smtp_queue_audit",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    assert_eq!(audit, (id, "operator".into(), "cancel".into()));
    let status: String = conn.query_row(
        "SELECT status FROM smtp_delivery WHERE queue_id=?1",
        [id],
        |r| r.get(0),
    )?;
    assert_eq!(status, "bounced");
    Ok(())
}
