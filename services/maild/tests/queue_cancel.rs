// SPDX-License-Identifier: MIT OR Apache-2.0
use maild::{
    db::Db,
    mailstore::{MailStore, SqliteMailStore},
    smtp::queue,
};
use mds::Mds;
use std::sync::Arc;

#[tokio::test]
async fn stale_worker_after_cancel_preserves_terminal_receipts() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Db::connect(
        tmp.path().join("mail.db").to_str().unwrap(),
        tmp.path().to_str().unwrap(),
    )
    .await?;
    db.migrate().await?;
    let store = Arc::new(SqliteMailStore::new(
        Arc::new(mds::SqliteCasMds::open(tmp.path().join("mds"))?),
        "mail.example.org",
    ));
    let hash = store.mds().put_blob(b"cancel before worker lock")?;
    // No submission id: these are exactly the receipts mark_delivered cleans.
    let id = queue::enqueue(
        &db.conn,
        "",
        &["earlier@example.net".into(), "pending@example.net".into()],
        hash,
    )
    .await?;
    queue::recipient_result(
        &db.conn,
        id,
        "earlier@example.net",
        "delivered",
        "250 already sent",
    )
    .await?;
    let snapshot = queue::fetch_ready_for_delivery(&db.conn, 50, None).await?;
    assert_eq!(snapshot.len(), 1);
    assert!(queue::cancel(&db, &store, id, "operator").await?);
    // Deterministically resume the worker's stale-snapshot/empty-pending step
    // after cancel has won DELIVERY_LOCK and committed retirement.
    for entry in snapshot {
        assert!(queue::pending(&db.conn, entry.id).await?.is_empty());
        queue::mark_delivered(&db.conn, entry.id).await?;
        queue::mark_delivered(&db.conn, entry.id).await?;
    }
    let conn = db.conn.lock().unwrap();
    let receipts = conn.prepare("SELECT recipient,status,last_reply FROM smtp_delivery WHERE queue_id=?1 ORDER BY recipient")?
        .query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        receipts,
        vec![
            (
                "earlier@example.net".into(),
                "delivered".into(),
                "250 already sent".into()
            ),
            (
                "pending@example.net".into(),
                "bounced".into(),
                "550 5.7.1 Cancelled by operator".into()
            ),
        ],
        "stale worker must preserve cancelled and previously delivered receipts"
    );
    assert_eq!(conn.query_row("SELECT COUNT(*) FROM smtp_queue_audit WHERE queue_id=?1 AND actor='operator' AND action='cancel'", [id], |r| r.get::<_, i64>(0))?, 1);
    Ok(())
}

#[tokio::test]
async fn corrupt_hash_cancel_is_durable_with_pending_cleanup() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Db::connect(
        tmp.path().join("mail.db").to_str().unwrap(),
        tmp.path().to_str().unwrap(),
    )
    .await?;
    db.migrate().await?;
    let store = Arc::new(SqliteMailStore::new(
        Arc::new(mds::SqliteCasMds::open(tmp.path().join("mds"))?),
        "mail.example.org",
    ));
    let hash = store.mds().put_blob(b"corrupt queue hash")?;
    let id = queue::enqueue(&db.conn, "", &["pending@example.net".into()], hash).await?;
    db.conn.lock().unwrap().execute(
        "UPDATE smtp_queue SET blob_hash='corrupt' WHERE id=?1",
        [id],
    )?;
    assert!(
        queue::cancel(&db, &store, id, "operator").await?,
        "corrupt payload metadata must not prevent durable cancel"
    );
    assert!(queue::fetch_ready(&db.conn, 50).await?.is_empty());
    assert!(!queue::cancel(&db, &store, id, "operator").await?);
    let conn = db.conn.lock().unwrap();
    let payload: (String, Option<String>, i64) = conn.query_row(
        "SELECT blob_hash,cas_path,done FROM smtp_cancel_payload",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    assert_eq!(payload, ("corrupt".into(), None, 0));
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM smtp_queue_audit WHERE queue_id=?1 AND action='cancel'",
            [id],
            |r| r.get::<_, i64>(0)
        )?,
        1
    );
    assert_eq!(
        conn.query_row(
            "SELECT status FROM smtp_delivery WHERE queue_id=?1",
            [id],
            |r| r.get::<_, String>(0)
        )?,
        "bounced"
    );
    assert!(store.mds().get_blob(&hash).is_ok());
    Ok(())
}

#[tokio::test]
async fn cancel_preserves_symlinked_cas_root() -> anyhow::Result<()> {
    cancel_preserves_alias(true).await
}

#[tokio::test]
async fn cancel_preserves_same_inode_payload() -> anyhow::Result<()> {
    cancel_preserves_alias(false).await
}

async fn cancel_preserves_alias(root_alias: bool) -> anyhow::Result<()> {
    use std::os::unix::fs::{MetadataExt, symlink};

    let tmp = tempfile::tempdir()?;
    let store = Arc::new(SqliteMailStore::new(
        Arc::new(mds::SqliteCasMds::open(tmp.path().join("mds"))?),
        "mail.example.org",
    ));
    let legacy_root = tmp.path().join("legacy");
    // Use a symlinked directory alias: unprivileged worker tests do not
    // require mount privileges. The second case covers aliased file identity
    // even when the two roots have different canonical paths and inodes.
    if root_alias {
        symlink(store.mds().blobs_root(), &legacy_root)?;
    }
    let db = Db::connect(
        tmp.path().join("mail.db").to_str().unwrap(),
        legacy_root.to_str().unwrap(),
    )
    .await?;
    db.migrate().await?;
    db.conn.lock().unwrap().execute(
        "INSERT INTO accounts(id,email,password) VALUES(1,'sender@example.org','unused')",
        [],
    )?;
    let bytes = b"referenced aliased content";
    let hash = store.mds().put_blob(bytes)?;
    let cas_path = mds::blob::blob_path(&store.mds().blobs_root(), &hash);
    let legacy_path = mds::blob::blob_path(&legacy_root, &hash);
    if !root_alias {
        std::fs::create_dir_all(legacy_path.parent().unwrap())?;
        std::fs::hard_link(&cas_path, &legacy_path)?;
        assert_ne!(
            legacy_root.canonicalize()?,
            store.mds().blobs_root().canonicalize()?
        );
    }
    let cas_metadata = std::fs::metadata(&cas_path)?;
    let legacy_metadata = std::fs::metadata(&legacy_path)?;
    assert_eq!(
        (legacy_metadata.dev(), legacy_metadata.ino()),
        (cas_metadata.dev(), cas_metadata.ino())
    );
    let blob = uuid::Uuid::new_v4();
    db.conn.lock().unwrap().execute(
        "INSERT INTO blobs(id,account_id,hash,size) VALUES(?1,1,?2,?3)",
        rusqlite::params![blob.to_string(), mds::blob::hex(&hash), bytes.len() as i64],
    )?;
    let set = mds::SetId(uuid::Uuid::new_v4());
    store.mds().create_set(&set)?;
    let inbox = store.mds().create_container(
        &set,
        None,
        "INBOX",
        mds::ContainerAttrs {
            special_use: None,
            subscribed: true,
            extra: serde_json::json!({}),
        },
    )?;
    store.mds().add_item(
        &set,
        &hash,
        &[mds::Membership {
            container: inbox,
            flags: mds::Flags(0),
            added_at: 0,
        }],
    )?;
    let id = queue::enqueue(&db.conn, "", &["remote@example.net".into()], hash).await?;
    db.conn.lock().unwrap().execute(
        "UPDATE smtp_queue SET blob_hash=NULL,blob_id=?2 WHERE id=?1",
        rusqlite::params![id, blob.to_string()],
    )?;
    assert!(queue::cancel(&db, &store, id, "operator").await?);
    assert!(
        legacy_path.exists(),
        "aliased payload must stay under MDS ownership"
    );
    assert_eq!(
        store.mds().get_blob(&hash)?,
        bytes,
        "cancel must keep referenced CAS bytes through aliases"
    );
    let conn = db.conn.lock().unwrap();
    assert_eq!(
        conn.query_row("SELECT done FROM smtp_cancel_payload", [], |r| r
            .get::<_, i64>(0))?,
        1
    );
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM smtp_queue_audit WHERE queue_id=?1",
            [id],
            |r| r.get::<_, i64>(0)
        )?,
        1
    );
    Ok(())
}

#[tokio::test]
async fn cancel_is_durable_audited_and_idempotent() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Db::connect(
        tmp.path().join("mail.db").to_str().unwrap(),
        tmp.path().to_str().unwrap(),
    )
    .await?;
    db.migrate().await?;
    let store = Arc::new(SqliteMailStore::new(
        Arc::new(mds::SqliteCasMds::open(tmp.path().join("mds"))?),
        "mail.example.org",
    ));
    let hash = store.mds().put_blob(b"cancel private content")?;
    // An audit write failure must leave payload and recipients retryable.
    db.conn.lock().unwrap().execute_batch(
        "CREATE TRIGGER refuse_cancel BEFORE INSERT ON smtp_queue_audit BEGIN SELECT RAISE(ABORT,'audit unavailable'); END;",
    )?;
    let id = queue::enqueue_submission(
        &db.conn,
        "sender@example.org",
        &["remote@example.net".into()],
        hash,
        uuid::Uuid::new_v4(),
    )
    .await?;
    assert!(queue::cancel(&db, &store, id, "operator").await.is_err());
    assert_eq!(queue::pending(&db.conn, id).await?.len(), 1);
    assert!(store.mds().get_blob(&hash).is_ok());
    assert_eq!(queue::fetch_ready(&db.conn, 50).await?.len(), 1);
    db.conn
        .lock()
        .unwrap()
        .execute_batch("DROP TRIGGER refuse_cancel")?;
    assert!(queue::cancel(&db, &store, id, "operator").await?);
    assert!(
        queue::fetch_ready(&db.conn, 50).await?.is_empty(),
        "cancelled mail must never be sent"
    );
    assert!(
        store.mds().get_blob(&hash).is_err(),
        "cancel must remove unshared payload"
    );
    assert!(
        queue::enqueue(&db.conn, "", &["other@example.net".into()], hash)
            .await
            .is_err(),
        "a producer must not enqueue content cancelled after its put"
    );
    store.ensure_account_set(1)?;
    assert!(
        store.create_blob_ref(1, hash, 22, i64::MAX).is_err(),
        "an upload must not reference content cancelled after its put"
    );
    assert!(!queue::cancel(&db, &store, id, "operator").await?);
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

#[tokio::test]
async fn cancel_preserves_queue_and_stored_message_references() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Db::connect(
        tmp.path().join("mail.db").to_str().unwrap(),
        tmp.path().to_str().unwrap(),
    )
    .await?;
    db.migrate().await?;
    let store = Arc::new(SqliteMailStore::new(
        Arc::new(mds::SqliteCasMds::open(tmp.path().join("mds"))?),
        "mail.example.org",
    ));
    let hash = store.mds().put_blob(b"shared queue content")?;
    let first = queue::enqueue(&db.conn, "", &["one@example.net".into()], hash).await?;
    let second = queue::enqueue(&db.conn, "", &["two@example.net".into()], hash).await?;
    queue::cancel(&db, &store, first, "operator").await?;
    assert!(
        store.mds().get_blob(&hash).is_ok(),
        "another queue row still owns payload"
    );
    queue::cancel(&db, &store, second, "operator").await?;
    assert!(store.mds().get_blob(&hash).is_err());
    // Republishing identical bytes after cancellation is allowed.
    assert_eq!(store.mds().put_blob(b"shared queue content")?, hash);
    let third = queue::enqueue(&db.conn, "", &["three@example.net".into()], hash).await?;
    let set = mds::SetId(uuid::Uuid::new_v4());
    store.mds().create_set(&set)?;
    let inbox = store.mds().create_container(
        &set,
        None,
        "INBOX",
        mds::ContainerAttrs {
            special_use: None,
            subscribed: true,
            extra: serde_json::json!({}),
        },
    )?;
    store.mds().add_item(
        &set,
        &hash,
        &[mds::Membership {
            container: inbox,
            flags: mds::Flags(0),
            added_at: 0,
        }],
    )?;
    queue::cancel(&db, &store, third, "operator").await?;
    assert!(
        store.mds().get_blob(&hash).is_ok(),
        "stored message still owns payload"
    );
    Ok(())
}

#[tokio::test]
async fn interrupted_cleanup_keeps_audited_retry_intent() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Db::connect(
        tmp.path().join("mail.db").to_str().unwrap(),
        tmp.path().to_str().unwrap(),
    )
    .await?;
    db.migrate().await?;
    let store = Arc::new(SqliteMailStore::new(
        Arc::new(mds::SqliteCasMds::open(tmp.path().join("mds"))?),
        "mail.example.org",
    ));
    let hash = store.mds().put_blob(b"recover cleanup")?;
    let id = queue::enqueue(&db.conn, "", &["one@example.net".into()], hash).await?;
    db.conn.lock().unwrap().execute_batch("CREATE TRIGGER interrupt_cleanup BEFORE UPDATE OF done ON smtp_cancel_payload BEGIN SELECT RAISE(ABORT,'crash after unlink'); END;")?;
    assert!(queue::cancel(&db, &store, id, "operator").await?);
    {
        let conn = db.conn.lock().unwrap();
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM smtp_queue_audit", [], |r| r
                .get::<_, i64>(0))?,
            1
        );
        assert_eq!(
            conn.query_row("SELECT done FROM smtp_cancel_payload", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
        conn.execute_batch("DROP TRIGGER interrupt_cleanup")?;
    }
    assert!(!queue::cancel(&db, &store, id, "operator").await?);
    assert!(store.mds().get_blob(&hash).is_err());
    assert_eq!(
        db.conn
            .lock()
            .unwrap()
            .query_row("SELECT done FROM smtp_cancel_payload", [], |r| r
                .get::<_, i64>(0))?,
        1
    );
    Ok(())
}

#[tokio::test]
async fn cancel_removes_legacy_payload_after_its_last_queue_reference() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Db::connect(
        tmp.path().join("mail.db").to_str().unwrap(),
        tmp.path().join("legacy").to_str().unwrap(),
    )
    .await?;
    db.migrate().await?;
    let store = Arc::new(SqliteMailStore::new(
        Arc::new(mds::SqliteCasMds::open(tmp.path().join("mds"))?),
        "mail.example.org",
    ));
    db.conn.lock().unwrap().execute(
        "INSERT INTO accounts(id,email,password) VALUES(1,'sender@example.org','unused')",
        [],
    )?;
    let bytes = b"legacy private content";
    let blob = maild::db::blob::store(&db.conn, &db.blob_dir, 1, bytes).await?;
    let hash = mds::blob::hash_bytes(bytes);
    let first = queue::enqueue(&db.conn, "", &["one@example.net".into()], hash).await?;
    let second = queue::enqueue(&db.conn, "", &["two@example.net".into()], hash).await?;
    db.conn.lock().unwrap().execute(
        "UPDATE smtp_queue SET blob_hash=NULL,blob_id=?1",
        [blob.to_string()],
    )?;
    queue::cancel(&db, &store, first, "operator").await?;
    assert_eq!(
        maild::db::blob::load(&db.conn, &db.blob_dir, blob)
            .await?
            .as_deref(),
        Some(bytes.as_slice())
    );
    // The CAS copy has an independent stored-message reference. It must not
    // prevent removal of the last unused legacy copy at a different root.
    assert_eq!(store.mds().put_blob(bytes)?, hash);
    let set = mds::SetId(uuid::Uuid::new_v4());
    store.mds().create_set(&set)?;
    let inbox = store.mds().create_container(
        &set,
        None,
        "INBOX",
        mds::ContainerAttrs {
            special_use: None,
            subscribed: true,
            extra: serde_json::json!({}),
        },
    )?;
    store.mds().add_item(
        &set,
        &hash,
        &[mds::Membership {
            container: inbox,
            flags: mds::Flags(0),
            added_at: 0,
        }],
    )?;
    queue::cancel(&db, &store, second, "operator").await?;
    assert!(
        !mds::blob::blob_path(&db.blob_dir, &hash).exists(),
        "cancel must remove unshared legacy payload"
    );
    assert_eq!(store.mds().get_blob(&hash)?, bytes);
    // cas_path guards CAS enqueue, deliberately not the legacy unlink path.
    assert_eq!(store.mds().put_blob(bytes)?, hash);
    let new = queue::enqueue(&db.conn, "", &["again@example.net".into()], hash).await?;
    assert_eq!(
        queue::pending(&db.conn, new).await?,
        vec!["again@example.net"]
    );
    Ok(())
}
