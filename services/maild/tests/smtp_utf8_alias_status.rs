// SPDX-License-Identifier: MIT OR Apache-2.0

//! Real SMTP sessions, real local storage and the production delivery worker.
use anyhow::{Result, ensure};
use base64::Engine;
use bus::native_client::IncomingCommand;
use maild::{
    config::{Config, ListenSpec},
    mailstore::{ListOpts, MailStore, MailboxRole},
    runtime::{BuiltMaild, RuntimeOpts, build_runtime},
};
use mds::Mds;
use props::{Actor, DeleteOpts, MergeMode, RecordKey, SetOpts, Version, value::PropValue};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    time::timeout,
};

#[path = "smtp_utf8_alias_status/from_line.rs"]
mod from_line;
#[path = "smtp_utf8_alias_status/invitations.rs"]
mod invitations;

async fn fixture(
    tmp: &tempfile::TempDir,
    mx: Option<std::net::SocketAddr>,
) -> Result<(BuiltMaild, tokio_rustls::TlsConnector)> {
    fixture_with_overrides(
        tmp,
        mx.map(|addr| [("remote.example.net".into(), addr)].into())
            .unwrap_or_default(),
    )
    .await
}

async fn fixture_with_overrides(
    tmp: &tempfile::TempDir,
    mx: std::collections::HashMap<String, std::net::SocketAddr>,
) -> Result<(BuiltMaild, tokio_rustls::TlsConnector)> {
    configured_fixture(tmp, mx, |_| {}).await
}

async fn configured_fixture(
    tmp: &tempfile::TempDir,
    mx: std::collections::HashMap<String, std::net::SocketAddr>,
    configure: impl FnOnce(&mut Config),
) -> Result<(BuiltMaild, tokio_rustls::TlsConnector)> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()])?;
    let cert_path = tmp.path().join("cert.pem");
    let key_path = tmp.path().join("key.pem");
    std::fs::write(&cert_path, cert.cert.pem())?;
    std::fs::write(&key_path, cert.key_pair.serialize_pem())?;
    let mut cfg = Config {
        listen: "127.0.0.1:0".into(),
        base_url: "http://127.0.0.1".into(),
        jmap_origins: Vec::new(),
        hostname: "mail.example.com".into(),
        database_path: tmp.path().join("mail.db").to_string_lossy().into_owned(),
        blob_dir: tmp.path().join("blobs").to_string_lossy().into_owned(),
        mds_dir: tmp.path().join("mds").to_string_lossy().into_owned(),
        spam_db_dir: Some(tmp.path().join("spam").to_string_lossy().into_owned()),
        rule_stats_dir: Some(tmp.path().join("rules").to_string_lossy().into_owned()),
        smtp_inbound: Some(ListenSpec::Single("127.0.0.1:0".into())),
        smtp_smtps: Some(ListenSpec::Single("127.0.0.1:0".into())),
        imap_imaps: None,
        tls_cert: Some(cert_path.to_string_lossy().into_owned()),
        tls_key: Some(key_path.to_string_lossy().into_owned()),
        spam_enabled: Some(false),
        inbound_filter: tmp
            .path()
            .join("guard.mix")
            .exists()
            .then(|| tmp.path().join("guard.mix").display().to_string()),
        ..Config::default()
    };
    configure(&mut cfg);
    let opts = RuntimeOpts {
        enable_bus: false,
        disable_outbound_delivery: mx.is_empty(),
        test_mx_overrides: mx,
    };
    let built = build_runtime(&cfg, opts).await?;
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.cert.der().clone())?;
    let client = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok((built, tokio_rustls::TlsConnector::from(Arc::new(client))))
}

#[path = "support/contacts_only.rs"]
mod contacts_only;

async fn guard_props(
    built: &BuiltMaild,
    allowed: Option<Vec<&str>>,
    rate: Option<i64>,
) -> Result<()> {
    set_guard(built, json!(allowed), rate).await
}

async fn set_guard(built: &BuiltMaild, allowed: Value, rate: Option<i64>) -> Result<()> {
    let value = json!({"email":"alice@example.com","allowed_recipients":allowed,"send_rate":rate});
    let version = built
        .accounts_runtime()
        .store()
        .get(&RecordKey::collection(
            maild::props::accounts::namespace_name(),
            "alice@example.com",
        ))
        .await?
        .value
        .version;
    built
        .accounts_runtime()
        .set(
            RecordKey::collection(
                maild::props::accounts::namespace_name(),
                "alice@example.com",
            ),
            serde_json::from_value(value)?,
            SetOpts {
                expected_version: Some(version),
                merge: MergeMode::Patch,
                actor: Actor::service("guard-test")?,
                cause: None,
                ts_ms: 0,
            },
        )
        .await?;
    Ok(())
}

async fn guard_message<S: AsyncRead + AsyncWrite + Unpin>(
    io: &mut BufReader<S>,
    recipients: &[&str],
    expected: &str,
) -> Result<()> {
    command(io, "MAIL FROM:<alice@example.com>", "250").await?;
    for recipient in recipients {
        command(io, &format!("RCPT TO:<{recipient}>"), "250").await?;
    }
    command(io, "DATA", "354").await?;
    command(
        io,
        "From: alice@example.com\r\nSubject: guard\r\n\r\nbody\r\n.",
        expected,
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn queue_attempts_message_added_during_delivery_pass() -> Result<()> {
    use maild::smtp::queue;

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let tmp = tempfile::tempdir()?;
    let (built, _) = fixture(&tmp, Some(listener.local_addr()?)).await?;
    let db = &built.app_state.db;
    let hash = built
        .app_state
        .mailstore
        .put_blob(b"From: sender@example.org\r\n\r\nbody")?;
    let to = ["recipient@remote.example.net".into()];
    queue::enqueue(db, "", &to, hash).await?;
    let (first, _) = timeout(Duration::from_secs(40), listener.accept()).await??;

    // The pass has fetched its batch and is waiting for the peer greeting.
    queue::enqueue(db, "", &to, hash).await?;
    drop(first);
    timeout(Duration::from_secs(1), listener.accept()).await??;
    Ok(())
}

fn submission_fixture(built: &BuiltMaild, owner: i32) -> Result<uuid::Uuid> {
    let id = uuid::Uuid::new_v4();
    built.app_state.db.conn.lock().unwrap().execute(
        "INSERT INTO email_submissions(id,account_id,email_id,envelope_from) VALUES(?1,?2,?1,'sender@example.org')",
        rusqlite::params![id.to_string(), owner],
    )?;
    Ok(id)
}

#[tokio::test]
async fn jmap_submission_delivery_status() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (built, _) = fixture(&tmp, None).await?;
    let owner = account(&built, "owner@example.com").await?;
    let other = account(&built, "other@example.com").await?;
    let id = submission_fixture(&built, owner)?;
    let legacy = submission_fixture(&built, owner)?;
    let db = &built.app_state.db;
    {
        let conn = db.conn.lock().unwrap();
        for (recipient, target, status, reply) in [
            ("queued@example.org", "", "queued", None),
            (
                "deferred@example.org",
                "",
                "deferred",
                Some("451 4.2.0 Try later"),
            ),
            (
                "local@example.org",
                "mailbox@example.org",
                "delivered",
                Some("250 2.0.0 Local delivery completed"),
            ),
            (
                "remote@example.net",
                "",
                "delivered",
                Some("250 2.1.5 Accepted"),
            ),
            (
                "alias@example.org",
                "mailbox@example.org",
                "delivered",
                Some("250 2.0.0 Local delivery completed"),
            ),
            (
                "alias@example.org",
                "absent@example.org",
                "bounced",
                Some("550-5.1.1 Unknown\r\n550 5.1.1 user"),
            ),
            ("alias@example.org", "pending@example.org", "queued", None),
        ] {
            conn.execute(
                "INSERT INTO smtp_delivery(submission_id,recipient,target,status,last_reply) VALUES(?1,?2,?3,?4,?5)",
                rusqlite::params![id.to_string(),recipient,target,status,reply],
            )?;
        }
    }
    let expected = json!({
        "queued@example.org": {"smtpReply":"","delivered":"queued","displayed":"unknown"},
        "deferred@example.org": {"smtpReply":"451 4.2.0 Try later","delivered":"queued","displayed":"unknown"},
        "local@example.org": {"smtpReply":"250 2.0.0 Local delivery completed","delivered":"yes","displayed":"unknown"},
        "remote@example.net": {"smtpReply":"250 2.1.5 Accepted","delivered":"unknown","displayed":"unknown"},
        "alias@example.org": {"smtpReply":"550 5.1.1 Unknown user","delivered":"no","displayed":"unknown"},
    });
    for args in [json!({"ids":[id,legacy]}), json!({})] {
        let response = maild::jmap::submission::get(db, owner, args.clone()).await?;
        let submissions = response["list"].as_array().unwrap();
        assert_eq!(submissions.len(), 2);
        for submission in submissions {
            if submission["id"] == id.to_string() {
                assert_eq!(submission["deliveryStatus"], expected);
            } else {
                assert_eq!(submission["id"], legacy.to_string());
                assert_eq!(submission["deliveryStatus"], Value::Null);
            }
        }
        let refused = maild::jmap::submission::get(db, other, args).await?;
        assert_eq!(refused["list"], json!([]));
    }
    Ok(())
}

#[tokio::test]
async fn submission_status_hides_what_the_recipients_filter_did() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (built, _) = fixture(&tmp, None).await?;
    let alice = account(&built, "alice@example.com").await?;
    let files = account(&built, "files@example.com").await?;
    let discards = account(&built, "discards@example.com").await?;
    let db = &built.app_state.db;
    maild::sieve::store::put(db, discards, "main", "discard;", None).await?;
    maild::sieve::store::activate(db, discards, "main").await?;
    let id = submit_native(
        &built,
        json!({"operation_id":"filter-privacy","account":"alice@example.com",
            "to":["files@example.com","discards@example.com"],"subject":"Same answer","text":"body"}),
    )
    .await?;
    assert_eq!(inbox_count(&built, files)?, 1);
    assert_eq!(inbox_count(&built, discards)?, 0, "the filter ran");

    let response = maild::jmap::submission::get(db, alice, json!({"ids":[id]})).await?;
    let delivery = &response["list"][0]["deliveryStatus"];
    assert_eq!(delivery["files@example.com"]["delivered"], "yes");
    assert_eq!(
        delivery["files@example.com"],
        delivery["discards@example.com"]
    );

    // The Bus reply too, apart from the names.
    let bus = status(&built, id).await?;
    let mut rows = bus["recipients"].as_array().unwrap().clone();
    assert_eq!(rows.len(), 2);
    for row in &mut rows {
        let row = row.as_object_mut().unwrap();
        row.remove("recipient");
        row.remove("target");
        // Two statements write the rows, maybe in different seconds.
        row.remove("updated_at");
    }
    assert_eq!(rows[0], rows[1]);
    Ok(())
}

#[tokio::test]
async fn verified_from_checks_smtp_author_and_survives_redirect_copy_and_move() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (built, tls) = fixture(&tmp, None).await?;
    account(&built, "alice@example.com").await?;
    let bob = account(&built, "bob@example.com").await?;
    let carol = account(&built, "carol@example.com").await?;
    alias(
        &built,
        "team@example.com",
        &["alice@example.com"],
        Version::zero(),
    )
    .await?;
    let state = &built.app_state;
    let ms = &state.mailstore;
    maild::sieve::store::put(
        &state.db,
        bob,
        "forward",
        r#"keep; redirect "carol@example.com";"#,
        None,
    )
    .await?;
    maild::sieve::store::activate(&state.db, bob, "forward").await?;
    let mut io = authenticated(&built, &tls, "alice@example.com").await?;
    for author in [
        "TEAM@EXAMPLE.COM",
        "carol@example.com",
        "alice@example.com, team@example.com",
    ] {
        command(&mut io, "MAIL FROM:<alice@example.com>", "250").await?;
        command(&mut io, "RCPT TO:<bob@example.com>", "250").await?;
        command(&mut io, "DATA", "354").await?;
        command(
            &mut io,
            &format!("From: {author}\r\nTo: bob@example.com\r\nSubject: test\r\n\r\nBody\r\n."),
            "250",
        )
        .await?;
    }
    for account in [bob, carol] {
        let inbox = ms.mailbox_by_role(account, MailboxRole::Inbox)?.unwrap();
        let rows = ms.list_emails_in_mailbox(account, inbox, ListOpts::default())?;
        assert_eq!(rows.len(), 3);
        let mut verified = Vec::new();
        for row in rows {
            let record = ms.get_email(account, row.id)?;
            if let Some(proof) = record.verified_from {
                assert_eq!(proof.address, "team@example.com");
                assert_eq!(proof.how, maild::mailstore::VerificationMethod::Local);
                verified.push((row.id, proof));
            }
        }
        assert_eq!(verified.len(), 1);
        let (id, proof) = verified.pop().unwrap();
        let archive = ms.mailbox_by_role(account, MailboxRole::Archive)?.unwrap();
        let trash = ms.mailbox_by_role(account, MailboxRole::Trash)?.unwrap();
        ms.copy_message(account, id, inbox, archive, "copy", false)?;
        assert_eq!(
            ms.get_email(account, id)?.verified_from.as_ref(),
            Some(&proof)
        );
        ms.move_message(account, id, archive, trash, mds::Flags(0), "move")?;
        assert_eq!(ms.get_email(account, id)?.verified_from, Some(proof));
    }
    Ok(())
}

#[tokio::test]
async fn deferred_local_delivery_keeps_its_cause_from_the_sender() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    // A test MX enables the queue worker, including its local retry pass.
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let (built, _) = fixture(&tmp, Some(listener.local_addr()?)).await?;
    let alice = account(&built, "alice@example.com").await?;
    let bob = account(&built, "bob@example.com").await?;
    // Without an inbox the delivery fails with an internal error.
    let ms = &built.app_state.mailstore;
    let inbox = ms.mailbox_by_role(bob, MailboxRole::Inbox)?.unwrap();
    ms.update_mailbox(bob, inbox, None, None, Some(None), None, None)?;
    let id = submit_native(
        &built,
        json!({"operation_id":"deferred-cause","account":"alice@example.com",
            "to":["bob@example.com"],"subject":"Deferred","text":"body"}),
    )
    .await?;
    let reply = "451 4.3.0 Local delivery deferred";
    let args = json!({"ids":[id]});
    let response = maild::jmap::submission::get(&built.app_state.db, alice, args).await?;
    assert_eq!(
        response["list"][0]["deliveryStatus"]["bob@example.com"],
        json!({"smtpReply":reply,"delivered":"queued","displayed":"unknown"})
    );
    let bus = status(&built, id).await?;
    assert_eq!(bus["recipients"][0]["last_smtp_reply"], reply);
    ms.update_mailbox(
        bob,
        inbox,
        None,
        None,
        Some(Some(MailboxRole::Inbox)),
        None,
        None,
    )?;
    maild::smtp::queue::flush(&built.app_state.db).await?;
    wait_delivered(&built, id).await?;
    let copies = ms.list_emails_in_mailbox(bob, inbox, ListOpts::default())?;
    assert_eq!(copies.len(), 1);
    assert_eq!(ms.get_email(bob, copies[0].id)?.verified_from, None);
    ms.delete_email(bob, copies[0].id)?;

    // A JMAP submission of the same source message retains signed-in
    // provenance after taking the same deferred delivery path.
    let db = &built.app_state.db;
    let email_id: String = db.conn.lock().unwrap().query_row(
        "SELECT email_id FROM email_submissions WHERE id=?1",
        [id.to_string()],
        |row| row.get(0),
    )?;
    ms.update_mailbox(bob, inbox, None, None, Some(None), None, None)?;
    let created = maild::jmap::submission::set(
        db,
        ms,
        &built.app_state.aliases_runtime,
        alice,
        json!({"create":{"x":{"emailId":email_id,"envelope":{"mailFrom":{"email":"alice@example.com"},
            "rcptTo":[{"email":"bob@example.com"}]}}}}),
    )
    .await?;
    let id = created["created"]["x"]["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("expected a JMAP submission: {created}"))?
        .parse()?;
    assert_eq!(
        status(&built, id).await?["recipients"][0]["status"],
        "deferred"
    );
    ms.update_mailbox(
        bob,
        inbox,
        None,
        None,
        Some(Some(MailboxRole::Inbox)),
        None,
        None,
    )?;
    maild::smtp::queue::flush(db).await?;
    wait_delivered(&built, id).await?;
    let copies = ms.list_emails_in_mailbox(bob, inbox, ListOpts::default())?;
    assert_eq!(copies.len(), 1);
    assert_eq!(
        ms.get_email(bob, copies[0].id)?.verified_from,
        Some(maild::mailstore::VerifiedFrom {
            address: "alice@example.com".into(),
            how: maild::mailstore::VerificationMethod::Local,
        })
    );
    Ok(())
}

#[tokio::test]
async fn chat_off_mailbox_still_receives_and_submits_mail() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (built, tls) = fixture(&tmp, None).await?;
    let alice = account(&built, "alice@example.com").await?;
    let bob = account(&built, "bob@example.com").await?;
    built
        .app_state
        .domains_runtime
        .set(
            RecordKey::collection(maild::props::domains::namespace_name(), "example.com"),
            maild::props::domains::defaults_value("example.com"),
            opts(Version::zero()),
        )
        .await?;
    built
        .app_state
        .db
        .conn
        .lock()
        .unwrap()
        .execute("UPDATE accounts SET chat=0 WHERE id=?1", [alice])?;
    send(&built, "alice@example.com").await?;
    assert_eq!(inbox_count(&built, alice)?, 1);
    let mut io = authenticated(&built, &tls, "alice@example.com").await?;
    command(&mut io, "MAIL FROM:<alice@example.com>", "250").await?;
    command(&mut io, "RCPT TO:<bob@example.com>", "250").await?;
    command(&mut io, "DATA", "354").await?;
    command(
        &mut io,
        "From: alice@example.com\r\nTo: bob@example.com\r\nSubject: still mail\r\n\r\nHello\r\n.",
        "250",
    )
    .await?;
    assert_eq!(inbox_count(&built, bob)?, 1);
    Ok(())
}

#[tokio::test]
async fn jmap_submission_settled_changes() -> Result<()> {
    use maild::{db::changelog, jmap::submission, smtp::queue};

    let tmp = tempfile::tempdir()?;
    let (built, _) = fixture(&tmp, None).await?;
    let owner = account(&built, "owner@example.com").await?;
    let id = submission_fixture(&built, owner)?;
    let db = &built.app_state.db;
    let start = changelog::record(&db.conn, owner, "EmailSubmission", id, "created").await?;
    let to = ["first@example.net".into(), "second@example.net".into()];
    let hash = built
        .app_state
        .mailstore
        .put_blob(b"From: sender@example.org\r\n\r\nbody")?;
    let queued = queue::enqueue_submission(db, "", &to, hash, id).await?;
    queue::recipient_result(&db.conn, queued, &to[0], "delivered", "250 Accepted").await?;
    let response = submission::changes(db, owner, json!({"sinceState":start.to_string()})).await?;
    assert_eq!(response["updated"], json!([id]));
    let first_state = response["newState"].as_str().unwrap();
    assert_eq!(first_state, (start + 1).to_string());
    queue::recipient_result(&db.conn, queued, &to[0], "delivered", "250 Accepted").await?;
    queue::retry_pending(&db.conn, queued).await?;
    let response = submission::changes(db, owner, json!({"sinceState":first_state})).await?;
    assert_eq!(response["newState"], first_state);
    assert_eq!(response["updated"], json!([]));
    queue::mark_permanent_failure(&db.conn, queued, "550 Failed").await?;
    let response = submission::changes(db, owner, json!({"sinceState":first_state})).await?;
    assert_eq!(response["updated"], json!([id]));
    assert_eq!(response["newState"], (start + 2).to_string());
    let response = submission::changes(db, owner, json!({"sinceState":"0"})).await?;
    assert_eq!(response["created"], json!([id]));
    assert_eq!(response["updated"], json!([]));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mailbox_chat_setting_defaults_on_and_survives_password_replace() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (built, _) = fixture(&tmp, None).await?;
    account(&built, "alice@example.com").await?;
    let runtime = built.accounts_runtime();
    let key = RecordKey::collection(
        maild::props::accounts::namespace_name(),
        "alice@example.com",
    );
    let prior = runtime.store().get(&key).await?.value;
    assert_eq!(
        prior.value.as_object().unwrap()["chat"],
        PropValue::Bool(true)
    );
    runtime
        .set(
            key.clone(),
            serde_json::from_value(json!({"chat":false}))?,
            SetOpts {
                merge: MergeMode::Patch,
                ..opts(prior.version)
            },
        )
        .await?;
    let off = runtime.store().get(&key).await?.value;
    assert_eq!(
        off.value.as_object().unwrap()["chat"],
        PropValue::Bool(false)
    );
    runtime
        .set(
            key.clone(),
            serde_json::from_value(json!({
                "email":"alice@example.com", "password":bcrypt::hash("rotated-password", 4)?
            }))?,
            opts(off.version),
        )
        .await?;
    let after = runtime.store().get(&key).await?.value;
    assert_eq!(
        after.value.as_object().unwrap()["chat"],
        PropValue::Bool(false)
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn doorway_replace_preserves_omitted_guards_and_explicit_null_clears() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (built, _) = fixture(&tmp, None).await?;
    let alice = account(&built, "alice@example.com").await?;
    guard_props(&built, Some(vec!["bob@example.com"]), Some(1)).await?;
    let runtime = built.accounts_runtime();
    let key = RecordKey::collection(
        maild::props::accounts::namespace_name(),
        "alice@example.com",
    );
    let prior = runtime.store().get(&key).await?.value;
    let replacement: PropValue = serde_json::from_value(json!({
        "email":"alice@example.com", "password":bcrypt::hash("rotated-password", 4)?
    }))?;
    let outcome = runtime
        .set(key.clone(), replacement.clone(), opts(prior.version))
        .await?;
    assert!(
        !outcome
            .set_event
            .fields_changed
            .iter()
            .any(|f| f == "allowed_recipients" || f == "send_rate")
    );
    let after = runtime.store().get(&key).await?.value;
    assert_eq!(
        after.value.as_object().unwrap().get("allowed_recipients"),
        prior.value.as_object().unwrap().get("allowed_recipients")
    );
    assert_eq!(
        after.value.as_object().unwrap().get("send_rate"),
        Some(&PropValue::Int(1))
    );
    let bad =
        maild::submission_guard::admit(&built.app_state.db, alice, &["outside@example.net".into()])
            .await
            .unwrap_err();
    assert!(matches!(
        bad.downcast_ref(),
        Some(maild::submission_guard::Refusal::Recipient)
    ));
    maild::submission_guard::admit(&built.app_state.db, alice, &["bob@example.com".into()]).await?;
    assert!(matches!(
        maild::submission_guard::admit(&built.app_state.db, alice, &["bob@example.com".into()])
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(maild::submission_guard::Refusal::Rate)
    ));
    // A stale full Replace must not restore old guards over a newer policy.
    assert!(
        runtime
            .set(key.clone(), replacement, opts(prior.version))
            .await
            .is_err()
    );
    let clear: PropValue = serde_json::from_value(json!({
        "email":"alice@example.com", "password":"new-hash",
        "allowed_recipients":null, "send_rate":null
    }))?;
    runtime.set(key.clone(), clear, opts(after.version)).await?;
    let cleared = runtime.store().get(&key).await?.value;
    assert!(
        !cleared
            .value
            .as_object()
            .unwrap()
            .contains_key("allowed_recipients")
    );
    assert!(!cleared.value.as_object().unwrap().contains_key("send_rate"));
    maild::submission_guard::admit(&built.app_state.db, alice, &["outside@example.net".into()])
        .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn doorway_guards_whole_smtp_and_jmap_envelopes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (built, tls) = fixture(&tmp, None).await?;
    let alice = account(&built, "alice@example.com").await?;
    let bob = account(&built, "bob@example.com").await?;
    account(&built, "carol@example.com").await?;
    guard_props(&built, Some(vec!["bob@example.com"]), Some(2)).await?;
    assert!(
        alias(
            &built,
            "door@example.com",
            &["remote@example.net"],
            Version::zero()
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("off-site forwarding")
    );
    let tcp = TcpStream::connect(built.smtp_handle.smtps_addrs[0]).await?;
    let stream = tls
        .connect(rustls::pki_types::ServerName::try_from("localhost")?, tcp)
        .await?;
    let mut io = BufReader::new(stream);
    reply(&mut io).await?;
    command(&mut io, "EHLO localhost", "250").await?;
    command(&mut io, "BDAT 0 LAST", "502").await?;
    command(
        &mut io,
        &format!(
            "AUTH PLAIN {}",
            base64::engine::general_purpose::STANDARD.encode(b"\0alice@example.com\0test-password")
        ),
        "235",
    )
    .await?;
    guard_message(
        &mut io,
        &["bob@example.com", "carol@example.com"],
        "550 5.7.1 recipientNotAllowed",
    )
    .await?;
    assert_eq!(inbox_count(&built, bob)?, 0);
    guard_message(&mut io, &["bob@example.com"], "250").await?;

    let ms = &built.app_state.mailstore;
    let drafts = ms.mailbox_by_role(alice, MailboxRole::Drafts)?.unwrap();
    let hash = ms.put_blob(
        b"From: alice@example.com\r\nTo: bob@example.com\r\nBcc: carol@example.com\r\nResent-Bcc: hidden@example.net\r\n\r\nbody",
    )?;
    let (item, _) = ms.create_email(
        alice,
        drafts,
        hash,
        maild::mailstore::EmailEnvelope {
            from: "alice@example.com".into(),
            to: vec!["bob@example.com".into()],
            cc: vec![],
            bcc: vec!["carol@example.com".into()],
            reply_to: vec![],
            subject: "guard".into(),
            date: 0,
            message_id: None,
        },
        &[],
        mds::Flags(0),
        mds::Tags::new(),
        datetime::Utc::now().timestamp_millis(),
    )?;
    let args = json!({"create":{"s":{"emailId":item.0.to_string()}}});
    let result = maild::jmap::submission::set(
        &built.app_state.db,
        ms,
        &built.app_state.aliases_runtime,
        alice,
        args.clone(),
    )
    .await?;
    assert_eq!(
        result["notCreated"]["s"]["type"], "forbiddenToSend",
        "{result}"
    );
    assert_eq!(inbox_count(&built, bob)?, 1);
    guard_props(&built, Some(vec!["*@example.com"]), Some(2)).await?;
    let result = maild::jmap::submission::set(
        &built.app_state.db,
        ms,
        &built.app_state.aliases_runtime,
        alice,
        args.clone(),
    )
    .await?;
    assert!(result["created"]["s"]["id"].is_string(), "{result}");
    guard_message(&mut io, &["bob@example.com"], "451 4.7.0 sendRateExceeded").await?;
    let result = maild::jmap::submission::set(
        &built.app_state.db,
        ms,
        &built.app_state.aliases_runtime,
        alice,
        args,
    )
    .await?;
    assert_eq!(
        result["notCreated"]["s"]["type"], "tooManyRequests",
        "{result}"
    );
    let bob_inbox = ms.mailbox_by_role(bob, MailboxRole::Inbox)?.unwrap();
    for record in ms.list_emails_in_mailbox(bob, bob_inbox, ListOpts::default())? {
        assert!(!String::from_utf8_lossy(&ms.read_blob(record.blob_hash)?).contains("Bcc:"));
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn doorway_filter_trusts_session_and_missing_target_is_opt_in() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let filter = tmp.path().join("guard.mix");
    std::fs::write(
        &filter,
        "if $AUTH == \"local-auth\" and $AUTH_USER == \"alice@example.com\" then return \"Inbox\" end\nreturn \"junk-if-missing:GuardQuarantine\"\n",
    )?;
    let (built, tls) = fixture(&tmp, None).await?;
    account(&built, "alice@example.com").await?;
    let bob = account(&built, "bob@example.com").await?;
    let tcp = TcpStream::connect(built.smtp_handle.smtps_addrs[0]).await?;
    let stream = tls
        .connect(rustls::pki_types::ServerName::try_from("localhost")?, tcp)
        .await?;
    let mut io = BufReader::new(stream);
    reply(&mut io).await?;
    command(&mut io, "EHLO localhost", "250").await?;
    command(
        &mut io,
        &format!(
            "AUTH PLAIN {}",
            base64::engine::general_purpose::STANDARD.encode(b"\0alice@example.com\0test-password")
        ),
        "235",
    )
    .await?;
    guard_message(&mut io, &["bob@example.com"], "250").await?;
    let mut external =
        BufReader::new(TcpStream::connect(built.smtp_handle.inbound_addrs[0]).await?);
    reply(&mut external).await?;
    command(&mut external, "EHLO forged.example", "250").await?;
    guard_message(&mut external, &["bob@example.com"], "250").await?;
    assert_eq!(inbox_count(&built, bob)?, 1);
    let ms = &built.app_state.mailstore;
    let junk = ms.mailbox_by_role(bob, MailboxRole::Junk)?.unwrap();
    assert_eq!(
        ms.list_emails_in_mailbox(bob, junk, ListOpts::default())?
            .len(),
        1
    );
    std::fs::write(filter, "return \"GuardQuarantine\"\n")?;
    guard_message(&mut external, &["bob@example.com"], "250").await?;
    assert_eq!(inbox_count(&built, bob)?, 2);
    Ok(())
}

#[tokio::test]
async fn legacy_vacation_uses_null_sender_and_fixed_guarded_day_handle() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (built, tls) = fixture(&tmp, None).await?;
    account(&built, "alice@example.com").await?;
    let bob = account(&built, "bob@example.com").await?;
    let db = &built.app_state.db;
    db.conn.lock().unwrap().execute(
        "UPDATE accounts SET allowed_recipients='[\"alice@example.com\"]' WHERE id=?1",
        [bob],
    )?;
    let mut vacation = maild::db::vacation::VacationResponse {
        is_enabled: true,
        text_body: Some("Away".into()),
        ..Default::default()
    };
    maild::db::vacation::upsert(&db.conn, bob, &vacation).await?;
    let mut io = authenticated(&built, &tls, "alice@example.com").await?;
    guard_message(&mut io, &["bob@example.com"], "250").await?;
    vacation.text_body = Some("Changed content".into());
    maild::db::vacation::upsert(&db.conn, bob, &vacation).await?;
    guard_message(&mut io, &["bob@example.com"], "250").await?;
    let queued = maild::smtp::queue::list(&db.conn, 10).await?;
    assert_eq!(
        queued.len(),
        1,
        "content changes must not reset the legacy handle"
    );
    assert_eq!(queued[0].from_addr, "", "legacy vacation uses MAIL FROM:<>");
    let bytes = built
        .app_state
        .mailstore
        .mds()
        .get_blob(&queued[0].blob_hash.unwrap())?;
    assert!(String::from_utf8_lossy(&bytes).contains("From: <bob@example.com>"));
    db.conn.lock().unwrap().execute(
        "UPDATE sieve_replies SET sent_at=unixepoch()-86401 WHERE account_id=?1",
        [bob],
    )?;
    guard_message(&mut io, &["bob@example.com"], "250").await?;
    assert_eq!(
        maild::smtp::queue::list(&db.conn, 10).await?.len(),
        2,
        "guarded legacy vacation becomes due after one day"
    );
    Ok(())
}

fn opts(version: Version) -> SetOpts {
    SetOpts {
        expected_version: Some(version),
        merge: MergeMode::Replace,
        actor: Actor::service("smtp-test").unwrap(),
        cause: None,
        ts_ms: 0,
    }
}

async fn account(built: &BuiltMaild, email: &str) -> Result<i32> {
    let body = PropValue::Object(BTreeMap::from([
        ("email".into(), PropValue::String(email.into())),
        (
            "password".into(),
            PropValue::String(bcrypt::hash("test-password", 4)?),
        ),
        ("spam_enabled".into(), PropValue::Bool(false)),
    ]));
    built
        .accounts_runtime()
        .set(
            RecordKey::collection(maild::props::accounts::namespace_name(), email),
            body,
            opts(Version::zero()),
        )
        .await?;
    Ok(
        maild::db::account::get_by_email(&built.app_state.db.conn, email)
            .await?
            .unwrap()
            .id,
    )
}

async fn alias(
    built: &BuiltMaild,
    address: &str,
    targets: &[&str],
    version: Version,
) -> Result<Version> {
    set_alias(built, address, targets, version, true).await
}

async fn set_alias(
    built: &BuiltMaild,
    address: &str,
    targets: &[&str],
    version: Version,
    enabled: bool,
) -> Result<Version> {
    let value = PropValue::Object(BTreeMap::from([
        ("address".into(), PropValue::String(address.into())),
        ("target".into(), PropValue::String(targets[0].into())),
        (
            "targets".into(),
            PropValue::List(
                targets
                    .iter()
                    .map(|s| PropValue::String((*s).into()))
                    .collect(),
            ),
        ),
        ("enabled".into(), PropValue::Bool(enabled)),
    ]));
    let rt = &built.app_state.aliases_runtime;
    rt.set(
        RecordKey::collection(maild::props::aliases::namespace_name(), address),
        value,
        opts(version),
    )
    .await?;
    Ok(rt
        .store()
        .get(&RecordKey::collection(
            maild::props::aliases::namespace_name(),
            address,
        ))
        .await?
        .value
        .version)
}

async fn reply<S: AsyncRead + Unpin>(io: &mut BufReader<S>) -> Result<String> {
    let mut response = String::new();
    loop {
        let mut line = String::new();
        ensure!(
            timeout(Duration::from_secs(10), io.read_line(&mut line)).await?? > 0,
            "SMTP EOF: {response}"
        );
        let more = line.as_bytes().get(3) == Some(&b'-');
        response.push_str(&line);
        if !more {
            return Ok(response);
        }
    }
}

async fn command<S: AsyncRead + AsyncWrite + Unpin>(
    io: &mut BufReader<S>,
    line: &str,
    code: &str,
) -> Result<String> {
    io.get_mut()
        .write_all(format!("{line}\r\n").as_bytes())
        .await?;
    let response = reply(io).await?;
    ensure!(response.starts_with(code), "{line}: {response}");
    Ok(response)
}

async fn send(built: &BuiltMaild, to: &str) -> Result<()> {
    let mut io = BufReader::new(TcpStream::connect(built.smtp_handle.inbound_addrs[0]).await?);
    reply(&mut io).await?;
    command(&mut io, "EHLO sender.example.org", "250").await?;
    command(
        &mut io,
        "MAIL FROM:<sender@example.org> SMTPUTF8 BODY=8BITMIME",
        "250",
    )
    .await?;
    command(&mut io, &format!("RCPT TO:<{to}>"), "250").await?;
    command(&mut io, "DATA", "354").await?;
    command(&mut io,"From: sender@example.org\r\nTo: recipient@example.com\r\nSubject: café\r\n\r\nUTF-8 body ✓\r\n.","250").await?;
    Ok(())
}

fn inbox_count(built: &BuiltMaild, id: i32) -> Result<usize> {
    let ms = &built.app_state.mailstore;
    let inbox = ms.mailbox_by_role(id, MailboxRole::Inbox)?.unwrap();
    Ok(ms
        .list_emails_in_mailbox(id, inbox, ListOpts::default())?
        .len())
}

async fn capture_smtp(listener: TcpListener, count: usize) -> Result<Vec<(String, String)>> {
    let mut messages = Vec::new();
    for _ in 0..count {
        let (stream, _) = listener.accept().await?;
        let mut io = BufReader::new(stream);
        io.get_mut().write_all(b"220 mx.example.net\r\n").await?;
        let mut data = false;
        let mut envelope = String::new();
        let mut message = String::new();
        loop {
            let mut line = String::new();
            ensure!(io.read_line(&mut line).await? != 0, "unexpected SMTP EOF");
            let response = if data {
                if line == ".\r\n" {
                    data = false;
                    "250 2.0.0 stored\r\n"
                } else {
                    message.push_str(&line);
                    continue;
                }
            } else if line.starts_with("EHLO") {
                "250-mx.example.net\r\n250-8BITMIME\r\n250 SMTPUTF8\r\n"
            } else if line.starts_with("DATA") {
                data = true;
                "354 send\r\n"
            } else if line.starts_with("QUIT") {
                break;
            } else {
                envelope.push_str(&line);
                "250 ok\r\n"
            };
            io.get_mut().write_all(response.as_bytes()).await?;
        }
        messages.push((envelope, message));
    }
    Ok(messages)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn body_value_bcc_is_stripped_before_smtp_delivery() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let peer = tokio::spawn(capture_smtp(listener, 1));
    let tmp = tempfile::tempdir()?;
    let (built, _) = fixture(&tmp, Some(address)).await?;
    let alice = account(&built, "alice@example.com").await?;
    let ms = &built.app_state.mailstore;
    let drafts = ms.mailbox_by_role(alice, MailboxRole::Drafts)?.unwrap();
    let created = maild::jmap::email::set(&built.app_state.db, ms, &built.app_state.domains_runtime, alice,
        json!({"create":{"draft":{
            "mailboxIds":{drafts.0.to_string():true},"keywords":{"$draft":true},
            "from":[{"email":"alice@example.com"}],"bcc":[{"name":"Hidden","email":"hidden@remote.example.net"}],
            "subject":"private recipient","textBody":[{"partId":"p","type":"text/plain"}],
            "bodyValues":{"p":{"value":"private recipient body"}}
        }}}), &built.app_state.classifier).await?;
    let id = created["created"]["draft"]["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("{created}"))?;
    let draft = ms.get_email(alice, mds::ItemId(id.parse()?))?;
    let original = ms.read_blob(draft.blob_hash)?;
    assert!(
        mail_parser::MessageParser::default()
            .parse(&original)
            .unwrap()
            .bcc()
            .is_some()
    );
    let submitted = maild::jmap::submission::set(
        &built.app_state.db,
        ms,
        &built.app_state.aliases_runtime,
        alice,
        json!({"create":{"s":{"emailId":id}}}),
    )
    .await?;
    assert!(submitted["created"]["s"]["id"].is_string(), "{submitted}");
    let messages = wait_peer(&built, peer).await??;
    assert!(
        messages[0]
            .0
            .contains("RCPT TO:<hidden@remote.example.net>")
    );
    let wire = mail_parser::MessageParser::default()
        .parse(messages[0].1.as_bytes())
        .unwrap();
    assert!(wire.bcc().is_none(), "Bcc must not reach the SMTP wire");
    assert!(
        !messages[0]
            .1
            .to_ascii_lowercase()
            .contains("hidden@remote.example.net")
    );
    assert!(messages[0].1.contains("private recipient body"));
    assert_eq!(
        ms.read_blob(draft.blob_hash)?,
        original,
        "draft must retain its Bcc"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn round2_alias_fanout_reject_keeps_committed_copy_and_sends_one_dsn() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mx = [("example.com".into(), listener.local_addr()?)].into();
    let peer = tokio::spawn(capture_smtp(listener, 1));
    let tmp = tempfile::tempdir()?;
    let (built, tls) = fixture_with_overrides(&tmp, mx).await?;
    let alice = account(&built, "alice@example.com").await?;
    let bob = account(&built, "bob@example.com").await?;
    account(&built, "carol@example.com").await?;
    alias(
        &built,
        "team@example.com",
        &["alice@example.com", "bob@example.com"],
        Version::zero(),
    )
    .await?;
    maild::sieve::store::put(
        &built.app_state.db,
        bob,
        "reject",
        r#"require "reject"; reject "bob@example.com denied this message";"#,
        None,
    )
    .await?;
    maild::sieve::store::activate(&built.app_state.db, bob, "reject").await?;
    let mut io = authenticated(&built, &tls, "carol@example.com").await?;
    command(&mut io, "MAIL FROM:<carol@example.com>", "250").await?;
    command(&mut io, "RCPT TO:<team@example.com>", "250").await?;
    command(&mut io, "DATA", "354").await?;
    let response = command(&mut io, "From: carol@example.com\r\nTo: team@example.com\r\nSubject: fanout reject\r\n\r\nbody\r\n.", "").await?;
    assert_eq!(inbox_count(&built, alice)?, 1);
    assert_eq!(inbox_count(&built, bob)?, 0);
    assert!(
        response.starts_with("250"),
        "copy already committed: {response}"
    );
    let messages = timeout(Duration::from_secs(70), peer).await???;
    assert_eq!(messages.len(), 1);
    assert!(
        messages[0].0.contains("MAIL FROM:<>")
            && messages[0].0.contains("RCPT TO:<carol@example.com>")
    );
    assert!(
        messages[0]
            .1
            .contains("bob@example.com denied this message")
    );
    assert!(messages[0].1.contains("Action: failed\r\nStatus: 5.7.1"));
    wait_queue_empty(&built).await?;
    assert_eq!(inbox_count(&built, alice)?, 1);
    assert_eq!(inbox_count(&built, bob)?, 0);
    Ok(())
}

#[derive(Clone, Default)]
struct RejectLog(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl tracing::Subscriber for RejectLog {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.is_event()
            && (metadata.target() == "maild::maillog"
                || (metadata.target() == "maild::from_line"
                    && *metadata.level() == tracing::Level::WARN))
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        struct Message(String);
        impl tracing::field::Visit for Message {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.push_str(&format!(" {}={value:?}", field.name()));
            }
        }
        let mut message = Message(String::new());
        event.record(&mut message);
        self.0.lock().unwrap().push(message.0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn round2_sieve_single_target_550_is_logged_on_wire() -> Result<()> {
    let logs = RejectLog::default();
    tracing::subscriber::set_global_default(logs.clone())?;
    let tmp = tempfile::tempdir()?;
    let (built, tls) = fixture(&tmp, None).await?;
    account(&built, "carol@example.com").await?;
    let bob = account(&built, "bob@example.com").await?;
    maild::sieve::store::put(
        &built.app_state.db,
        bob,
        "reject",
        r#"require "reject"; reject "Single-target refusal marker";"#,
        None,
    )
    .await?;
    maild::sieve::store::activate(&built.app_state.db, bob, "reject").await?;
    let mut io = authenticated(&built, &tls, "carol@example.com").await?;
    command(&mut io, "MAIL FROM:<carol@example.com>", "250").await?;
    command(&mut io, "RCPT TO:<bob@example.com>", "250").await?;
    command(&mut io, "DATA", "354").await?;
    let response = command(
        &mut io,
        "From: carol@example.com\r\nSubject: rejected\r\n\r\nbody\r\n.",
        "550",
    )
    .await?;
    assert!(response.contains("Single-target refusal marker"));
    assert_eq!(inbox_count(&built, bob)?, 0);
    assert!(logs.0.lock().unwrap().iter().any(
        |line| line.contains("NOQUEUE: reject: end-of-data")
            && line.contains("550 5.7.1 Single-target refusal marker")
            && line.contains("to=<bob@example.com>")
    ));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn round2_literal_submission_and_sieve_dsns_transmit_without_mx_lookup() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let listener_v6 = TcpListener::bind("[::1]:0").await?;
    // Bare IP keys can only be reached by parsing the address literal first.
    let mx = [
        ("192.0.2.1".into(), listener.local_addr()?),
        ("2001:db8::1".into(), listener_v6.local_addr()?),
    ]
    .into();
    let peer = tokio::spawn(capture_smtp(listener, 2));
    let peer_v6 = tokio::spawn(capture_smtp(listener_v6, 2));
    let tmp = tempfile::tempdir()?;
    let (built, tls) = fixture_with_overrides(&tmp, mx).await?;
    account(&built, "alice@example.com").await?;
    let bob = account(&built, "bob@example.com").await?;
    let mut io = authenticated(&built, &tls, "alice@example.com").await?;
    command(&mut io, "MAIL FROM:<alice@example.com>", "250").await?;
    for domain in ["[192.0.2.1]", "[IPv6:2001:db8::1]"] {
        command(&mut io, &format!("RCPT TO:<user@{domain}>"), "250").await?;
    }
    command(&mut io, "DATA", "354").await?;
    command(
        &mut io,
        "From: alice@example.com\r\nSubject: Literal submission\r\n\r\nbody\r\n.",
        "250",
    )
    .await?;
    maild::sieve::store::put(
        &built.app_state.db,
        bob,
        "reject",
        r#"require "reject"; reject "Literal sender rejection";"#,
        None,
    )
    .await?;
    maild::sieve::store::activate(&built.app_state.db, bob, "reject").await?;
    let account = maild::db::account::get_by_id(&built.app_state.db.conn, bob)
        .await?
        .unwrap();
    for domain in ["[192.0.2.1]", "[IPv6:2001:db8::1]"] {
        // Authentication is already verified here; exercise the actual Sieve
        // DSN producer and its native queue, rather than enqueueing fake DSNs.
        maild::sieve::delivery::deliver(
            &built.app_state.db,
            &built.app_state.mailstore,
            maild::sieve::delivery::Delivery {
                account: &account,
                from: &format!("sender@{domain}"),
                to: "bob@example.com",
                data: b"From: sender@example.org\r\nSubject: DSN source\r\n\r\nbody\r\n",
                default_mailbox: built
                    .app_state
                    .mailstore
                    .mailbox_by_role(bob, MailboxRole::Inbox)?
                    .unwrap(),
                default_tags: mds::Tags::new(),
                external_domains: &[],
                sender_verified: true,
                spam: false,
                smtp_reject: false,
                routing: None,
            },
        )
        .await?;
    }
    let mut messages = timeout(Duration::from_secs(70), peer).await???;
    messages.extend(timeout(Duration::from_secs(70), peer_v6).await???);
    for domain in ["[192.0.2.1]", "[IPv6:2001:db8::1]"] {
        let recipient = format!("RCPT TO:<user@{domain}>");
        let submissions: Vec<_> = messages
            .iter()
            .filter(|(e, _)| e.lines().any(|line| line.eq_ignore_ascii_case(&recipient)))
            .collect();
        assert_eq!(submissions.len(), 1, "{messages:?}");
        assert!(submissions[0].1.contains("Literal submission"));
        let recipient = format!("RCPT TO:<sender@{domain}>");
        let dsns: Vec<_> = messages
            .iter()
            .filter(|(e, _)| e.lines().any(|line| line.eq_ignore_ascii_case(&recipient)))
            .collect();
        assert_eq!(dsns.len(), 1, "{messages:?}");
        assert!(
            dsns[0].0.contains("MAIL FROM:<>") && dsns[0].1.contains("Literal sender rejection")
        );
    }
    wait_queue_empty(&built).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn round2_retention_uses_created_index_and_expires_pre_receipt_submissions() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (built, _) = fixture(&tmp, None).await?;
    let alice = account(&built, "alice@example.com").await?;
    built
        .app_state
        .db
        .conn
        .lock()
        .unwrap()
        .execute_batch("DROP INDEX IF EXISTS idx_submissions_created")?;
    built.app_state.db.migrate().await?;
    let old = uuid::Uuid::new_v4();
    let recent = uuid::Uuid::new_v4();
    {
        let conn = built.app_state.db.conn.lock().unwrap();
        let plan = conn.prepare("EXPLAIN QUERY PLAN SELECT id,account_id FROM email_submissions WHERE created_at < datetime('now','-30 days') AND undo_status='final' AND NOT EXISTS(SELECT 1 FROM smtp_delivery d WHERE d.submission_id=email_submissions.id) AND NOT EXISTS(SELECT 1 FROM smtp_queue q WHERE q.id=email_submissions.queue_id)")?.query_map([], |row| row.get::<_, String>(3))?.collect::<rusqlite::Result<Vec<_>>>()?;
        assert!(
            plan.iter().any(|step| step
                .contains("SEARCH email_submissions USING INDEX idx_submissions_created")),
            "{plan:?}"
        );
        for (id, days) in [(old, "-31 days"), (recent, "-29 days")] {
            conn.execute("INSERT INTO email_submissions(id,account_id,email_id,envelope_from,created_at) VALUES(?1,?2,?3,'alice@example.com',datetime('now',?4))", rusqlite::params![id.to_string(),alice,uuid::Uuid::new_v4().to_string(),days])?;
        }
    }
    let before =
        maild::db::changelog::current_state(&built.app_state.db.conn, alice, "EmailSubmission")
            .await?;
    maild::smtp::queue::sweep_receipts(&built.app_state.db.conn, 30).await?;
    let changes =
        maild::jmap::submission::changes(&built.app_state.db, alice, json!({"sinceState":before}))
            .await?;
    assert_eq!(changes["destroyed"], json!([old]));
    let conn = built.app_state.db.conn.lock().unwrap();
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM email_submissions WHERE id=?1",
            [recent.to_string()],
            |row| row.get::<_, i64>(0)
        )?,
        1
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn utf8_inbound_and_authenticated_submission_store_mail() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (built, tls) = fixture(&tmp, None).await?;
    let address = "élise@例子.example.com";
    let id = account(&built, address).await?;
    account(&built, "alice@example.com").await?;
    // A hosted IDN is configured using its DNS A-label. The envelope and
    // mailbox retain the U-label and must pass the authoritative RCPT gate.
    for domain in ["xn--fsqu00a.example.com", "example.com"] {
        built
            .app_state
            .domains_runtime
            .set(
                RecordKey::collection(maild::props::domains::namespace_name(), domain),
                maild::props::domains::defaults_value(domain),
                opts(Version::zero()),
            )
            .await?;
    }
    let mut io = BufReader::new(TcpStream::connect(built.smtp_handle.inbound_addrs[0]).await?);
    reply(&mut io).await?;
    let ehlo = command(&mut io, "EHLO sender.example.org", "250").await?;
    assert!(ehlo.contains("SMTPUTF8") && ehlo.contains("8BITMIME"));
    command(&mut io, "MAIL FROM:<élise@example.org>", "553").await?;
    command(
        &mut io,
        "MAIL FROM:<sender@example.org> SMTPUTF8=yes",
        "555",
    )
    .await?;
    for parameter in ["AUTH=<>", "AUTH=sender+2Btag@example.org"] {
        command(
            &mut io,
            &format!("MAIL FROM:<sender@example.org> {parameter}"),
            "250",
        )
        .await?;
        command(&mut io, "RSET", "250").await?;
    }
    for parameter in ["AUTH=", "AUTH=not-an-address", "AUTH=sender+ZZ@example.org"] {
        command(
            &mut io,
            &format!("MAIL FROM:<sender@example.org> {parameter}"),
            "555",
        )
        .await?;
    }
    command(&mut io, "MAIL FROM:<sender@example.org>", "250").await?;
    command(&mut io, &format!("RCPT TO:<{address}>"), "553").await?;
    command(&mut io, "RCPT TO:<alice@example.com>", "250").await?;
    command(&mut io, "DATA", "354").await?;
    command(
        &mut io,
        "From: sender@example.org\r\nSubject: café\r\n\r\nbody\r\n.",
        "250",
    )
    .await?;
    command(
        &mut io,
        "MAIL FROM:<sender@example.org> BODY=8BITMIME",
        "250",
    )
    .await?;
    command(&mut io, "RCPT TO:<alice@example.com>", "250").await?;
    command(&mut io, "DATA", "354").await?;
    command(&mut io, "MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: text/plain\r\nContent-Disposition: inline; filename=\"café.txt\"\r\n\r\nbody\r\n--x--\r\n.", "250").await?;
    send(&built, address).await?;
    assert_eq!(inbox_count(&built, id)?, 1);
    let ms = &built.app_state.mailstore;
    let inbox = ms.mailbox_by_role(id, MailboxRole::Inbox)?.unwrap();
    let stored = ms.list_emails_in_mailbox(id, inbox, ListOpts::default())?;
    let bytes = ms.mds().get_blob(&stored[0].blob_hash)?;
    assert!(String::from_utf8_lossy(&bytes).contains("Subject: café"));
    assert!(String::from_utf8_lossy(&bytes).contains("UTF-8 body ✓"));
    let (rc, body) = maild::bus::accounts::dispatch(
        "lookup",
        &bus_cmd("maild.accounts.lookup", json!({"email":address})),
        &built.app_state.db,
        &built.app_state.mailstore,
        &built.accounts_runtime(),
    )
    .await;
    ensure!(rc == 0, "stats: {body}");
    assert_eq!(serde_json::from_str::<Value>(&body)?["account_id"], id);
    // A legacy row has no MDS account set; numeric inspection must still work.
    built.app_state.db.conn.lock().unwrap().execute(
        "INSERT INTO accounts(id,email,password) VALUES(100,'legacy@example.com','test-hash')",
        [],
    )?;
    let (rc, body) = maild::bus::accounts::dispatch(
        "lookup",
        &bus_cmd(
            "maild.accounts.lookup",
            json!({"email":"legacy@example.com"}),
        ),
        &built.app_state.db,
        &built.app_state.mailstore,
        &built.accounts_runtime(),
    )
    .await;
    ensure!(rc == 0, "legacy identity: {body}");
    assert_eq!(serde_json::from_str::<Value>(&body)?["account_id"], 100);
    let stream = tls
        .connect(
            rustls::pki_types::ServerName::try_from("localhost")?,
            TcpStream::connect(built.smtp_handle.smtps_addrs[0]).await?,
        )
        .await?;
    let mut io = BufReader::new(stream);
    reply(&mut io).await?;
    let ehlo = command(&mut io, "EHLO localhost", "250").await?;
    assert!(ehlo.contains("SMTPUTF8"));
    assert!(!ehlo.contains("FUTURERELEASE"));
    let auth =
        base64::engine::general_purpose::STANDARD.encode(format!("\0{address}\0test-password"));
    command(&mut io, &format!("AUTH PLAIN {auth}"), "235").await?;
    command(
        &mut io,
        &format!("MAIL FROM:<{address}> AUTH=<> SMTPUTF8 BODY=8BITMIME"),
        "250",
    )
    .await?;
    command(&mut io, &format!("RCPT TO:<{address}>"), "250").await?;
    command(&mut io, "DATA", "354").await?;
    command(
        &mut io,
        &format!("From: {address}\r\nTo: {address}\r\nSubject: UTF-8 ✓\r\n\r\ncafé\r\n."),
        "250",
    )
    .await?;
    assert_eq!(inbox_count(&built, id)?, 2);
    command(
        &mut io,
        "MAIL FROM:<élise@例子.example.com> SMTPUTF8",
        "250",
    )
    .await?;
    command(&mut io, "RCPT TO:<alice@example.com>", "250").await?;
    command(&mut io, "RSET", "250").await?;
    command(
        &mut io,
        "MAIL FROM:<élise@xn--fsqu00a.example.com> SMTPUTF8",
        "250",
    )
    .await?;
    command(&mut io, "RSET", "250").await?;
    command(&mut io, "MAIL FROM:<élise@例子.example.com>", "553").await?;
    send(&built, "élise@xn--fsqu00a.example.com").await?;
    assert_eq!(inbox_count(&built, id)?, 3);
    let ascii_domain = account(&built, "marie@xn--fsqu00a.example.com").await?;
    send(&built, "marie@例子.example.com").await?;
    assert_eq!(inbox_count(&built, ascii_domain)?, 1);
    alias(
        &built,
        "postmaster@例子.example.com",
        &["élise@xn--fsqu00a.example.com"],
        Version::zero(),
    )
    .await?;
    send(&built, "postmaster@xn--fsqu00a.example.com").await?;
    assert_eq!(inbox_count(&built, id)?, 4);
    assert!(
        maild::props::aliases::sender_authorized(
            &built.app_state.aliases_runtime,
            "postmaster@xn--fsqu00a.example.com",
            address
        )
        .await
    );
    let quoted = account(&built, "\"élise\"@example.com").await?;
    send(&built, "\"élise\"@example.com").await?;
    assert_eq!(inbox_count(&built, quoted)?, 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn aliases_resurrect_repoint_fanout_and_mailbox_precedence_on_wire() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (built, _) = fixture(&tmp, None).await?;
    let alice = account(&built, "alice@example.com").await?;
    let bob = account(&built, "bob@example.com").await?;
    let version = alias(
        &built,
        "sales@example.com",
        &["alice@example.com"],
        Version::zero(),
    )
    .await?;
    let rt = &built.app_state.aliases_runtime;
    let key = RecordKey::collection(maild::props::aliases::namespace_name(), "sales@example.com");
    rt.delete(
        key.clone(),
        DeleteOpts {
            expected_version: Some(version),
            actor: Actor::service("smtp-test")?,
            cause: None,
            ts_ms: 0,
        },
    )
    .await?;
    assert!(
        alias(
            &built,
            "sales@example.com",
            &["alice@example.com"],
            Version::zero()
        )
        .await
        .is_err()
    );
    let anchor = rt.store().version_anchor(&key).await?.unwrap();
    let version = alias(&built, "sales@example.com", &["alice@example.com"], anchor).await?;
    send(&built, "sales@example.com").await?;
    alias(&built, "sales@example.com", &["bob@example.com"], version).await?;
    send(&built, "sales@example.com").await?;
    assert_eq!(
        (inbox_count(&built, alice)?, inbox_count(&built, bob)?),
        (1, 1)
    );
    alias(
        &built,
        "@example.com",
        &["alice@example.com", "bob@example.com"],
        Version::zero(),
    )
    .await?;
    send(&built, "missing@example.com").await?;
    send(&built, "alice@example.com").await?;
    send(&built, "sales@example.com").await?;
    assert_eq!(
        (inbox_count(&built, alice)?, inbox_count(&built, bob)?),
        (3, 3)
    );
    assert!(
        alias(
            &built,
            "outside@example.com",
            &["remote@example.net"],
            Version::zero()
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("off-site forwarding")
    );
    assert!(
        !maild::props::aliases::sender_authorized(rt, "missing@example.com", "alice@example.com")
            .await
    );
    alias(
        &built,
        "team@example.com",
        &["alice@example.com", "bob@example.com"],
        Version::zero(),
    )
    .await?;
    assert!(
        maild::props::aliases::sender_authorized(rt, "team@example.com", "alice@example.com").await
    );
    assert!(
        maild::props::aliases::sender_authorized(rt, "team@example.com", "bob@example.com").await
    );
    let identities = maild::jmap::submission::identity_get(
        &built.app_state.db,
        built.app_state.domains_runtime.clone(),
        rt,
        bob,
        json!({}),
    )
    .await?;
    let identities = identities["list"].as_array().unwrap();
    assert!(
        identities
            .iter()
            .any(|identity| identity["email"] == "team@example.com")
    );
    assert!(
        !identities
            .iter()
            .any(|identity| identity["email"] == "@example.com")
    );
    let submission = bus_cmd(
        "maild.submit",
        json!({"operation_id":"aliases-local-1","account":"alice@example.com",
        "to":["team@example.com","bob@example.com"],"subject":"fanout","text":"local fanout"}),
    );
    let (rc, body) = maild::bus::submission::dispatch(
        &submission,
        "operator",
        &built.app_state.db,
        &built.app_state.mailstore,
        rt,
        1024 * 1024,
    )
    .await;
    ensure!(rc == 0, "local fanout: {body}");
    let receipt: Value = serde_json::from_str(&body)?;
    let query = bus_cmd(
        "maild.submission.status",
        json!({"id":receipt["submission_id"]}),
    );
    let (rc, body) = maild::bus::submission::status(&query, &built.app_state.db).await;
    ensure!(rc == 0, "local status: {body}");
    let status: Value = serde_json::from_str(&body)?;
    assert_eq!(status["delivery_confirmed"], true);
    assert_eq!(status["recipients"].as_array().unwrap().len(), 3);
    assert_eq!(
        (inbox_count(&built, alice)?, inbox_count(&built, bob)?),
        (4, 4)
    );
    Ok(())
}

fn bus_cmd(command: &str, body: Value) -> IncomingCommand {
    IncomingCommand {
        generation: 0,
        command: command.into(),
        from: "smtp-test".into(),
        id: None,
        args: Value::Null,
        headers: BTreeMap::new(),
        body: body.to_string(),
    }
}

async fn submit_native(built: &BuiltMaild, body: Value) -> Result<uuid::Uuid> {
    let (rc, body) = maild::bus::submission::dispatch(
        &bus_cmd("maild.submit", body),
        "operator",
        &built.app_state.db,
        &built.app_state.mailstore,
        &built.app_state.aliases_runtime,
        1024 * 1024,
    )
    .await;
    ensure!(rc == 0, "submit: {body}");
    Ok(serde_json::from_str::<Value>(&body)?["submission_id"]
        .as_str()
        .unwrap()
        .parse()?)
}

async fn status(built: &BuiltMaild, id: uuid::Uuid) -> Result<Value> {
    let (rc, body) = maild::bus::submission::status(
        &bus_cmd("maild.submission.status", json!({"id":id})),
        &built.app_state.db,
    )
    .await;
    ensure!(rc == 0, "status: {body}");
    Ok(serde_json::from_str(&body)?)
}

async fn wait_delivered(built: &BuiltMaild, id: uuid::Uuid) -> Result<Value> {
    timeout(Duration::from_secs(65), async {
        loop {
            let result = status(built, id).await?;
            if result["delivery_confirmed"] == true
                && maild::smtp::queue::list(&built.app_state.db.conn, 10)
                    .await?
                    .is_empty()
            {
                return Ok(result);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "slow: nightly"]
async fn slow_nightly_legacy_queue_ids_migrate_and_second_message_transmits_without_retagging_first()
-> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let peer_addr = listener.local_addr()?;
    let peer = tokio::spawn(async move {
        let mut messages = Vec::new();
        for _ in 0..2 {
            let (stream, _) = listener.accept().await.unwrap();
            let mut io = BufReader::new(stream);
            io.get_mut()
                .write_all(b"220 mx.example.net\r\n")
                .await
                .unwrap();
            let mut data = false;
            let mut message = String::new();
            loop {
                let mut line = String::new();
                if io.read_line(&mut line).await.unwrap() == 0 {
                    break;
                }
                let reply = if data {
                    if line == ".\r\n" {
                        data = false;
                        "250 2.0.0 stored\r\n"
                    } else {
                        message.push_str(&line);
                        continue;
                    }
                } else if line.starts_with("EHLO") {
                    "250-mx.example.net\r\n250 8BITMIME\r\n"
                } else if line.starts_with("DATA") {
                    data = true;
                    "354 send\r\n"
                } else if line.starts_with("QUIT") {
                    break;
                } else {
                    "250 ok\r\n"
                };
                io.get_mut().write_all(reply.as_bytes()).await.unwrap();
            }
            messages.push(message);
        }
        messages
    });
    let tmp = tempfile::tempdir()?;
    let (built, _) = fixture(&tmp, Some(peer_addr)).await?;
    account(&built, "alice@example.com").await?;
    {
        let conn = built.app_state.db.conn.lock().unwrap();
        let sql: String = conn.query_row(
            "SELECT sql FROM sqlite_master WHERE name='smtp_queue'",
            [],
            |r| r.get(0),
        )?;
        conn.execute_batch("DROP TABLE smtp_queue")?;
        conn.execute_batch(&sql.replace("AUTOINCREMENT", ""))?;
    }
    let first = submit_native(&built,json!({"operation_id":"reuse-1","account":"alice@example.com","to":["same@remote.example.net"],"subject":"M1","text":"first payload"})).await?;
    let first_queue_id: i64 = built.app_state.db.conn.lock().unwrap().query_row(
        "SELECT queue_id FROM smtp_delivery WHERE submission_id=?1",
        [first.to_string()],
        |r| r.get(0),
    )?;
    let original = wait_delivered(&built, first).await?;
    wait_queue_empty(&built).await?;
    // Upgrade the legacy database after its last queue row has disappeared.
    built.app_state.db.migrate().await?;
    built.app_state.db.migrate().await?;
    let second = submit_native(&built,json!({"operation_id":"reuse-2","account":"alice@example.com","to":["same@remote.example.net"],"subject":"M2","text":"second payload"})).await?;
    let second_queue_id: i64 = built.app_state.db.conn.lock().unwrap().query_row(
        "SELECT queue_id FROM smtp_delivery WHERE submission_id=?1",
        [second.to_string()],
        |r| r.get(0),
    )?;
    assert!(second_queue_id > first_queue_id);
    wait_delivered(&built, second).await?;
    assert_eq!(status(&built, first).await?, original);
    let messages = timeout(Duration::from_secs(5), peer).await??;
    assert!(messages[0].contains("first payload"));
    assert!(messages[1].contains("second payload"));
    Ok(())
}

async fn authenticated(
    built: &BuiltMaild,
    tls: &tokio_rustls::TlsConnector,
    email: &str,
) -> Result<BufReader<tokio_rustls::client::TlsStream<TcpStream>>> {
    let stream = tls
        .connect(
            rustls::pki_types::ServerName::try_from("localhost")?,
            TcpStream::connect(built.smtp_handle.smtps_addrs[0]).await?,
        )
        .await?;
    let mut io = BufReader::new(stream);
    reply(&mut io).await?;
    command(&mut io, "EHLO client.example.org", "250").await?;
    let auth =
        base64::engine::general_purpose::STANDARD.encode(format!("\0{email}\0test-password"));
    command(&mut io, &format!("AUTH PLAIN {auth}"), "235").await?;
    Ok(io)
}

async fn raw_header_mail<S: AsyncRead + AsyncWrite + Unpin>(io: &mut BufReader<S>) -> Result<()> {
    command(io, "MAIL FROM:<alice@example.com> BODY=8BITMIME", "250").await?;
    command(io, "RCPT TO:<alice@example.com>", "250").await?;
    command(io, "DATA", "354").await?;
    command(
        io,
        "From: alice@example.com\r\nSubject: café\r\n\r\nASCII body\r\n.",
        "250",
    )
    .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_raw_headers_are_accepted_on_inbound_and_submission() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (built, tls) = fixture(&tmp, None).await?;
    let alice = account(&built, "alice@example.com").await?;
    let mut io = BufReader::new(TcpStream::connect(built.smtp_handle.inbound_addrs[0]).await?);
    reply(&mut io).await?;
    command(&mut io, "EHLO client.example.org", "250").await?;
    raw_header_mail(&mut io).await?;
    let mut io = authenticated(&built, &tls, "alice@example.com").await?;
    raw_header_mail(&mut io).await?;
    assert_eq!(inbox_count(&built, alice)?, 2);
    let ms = &built.app_state.mailstore;
    for message in ms.list_emails_in_mailbox(
        alice,
        ms.mailbox_by_role(alice, MailboxRole::Inbox)?.unwrap(),
        ListOpts::default(),
    )? {
        assert!(
            String::from_utf8(ms.mds().get_blob(&message.blob_hash)?)?.contains("Subject: café")
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rejected_mail_preserves_accepted_transaction_in_both_protocols() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (built, tls) = fixture(&tmp, None).await?;
    let alice = account(&built, "alice@example.com").await?;
    let mut io = BufReader::new(TcpStream::connect(built.smtp_handle.inbound_addrs[0]).await?);
    reply(&mut io).await?;
    command(&mut io, "EHLO client.example.org", "250").await?;
    command(&mut io, "MAIL FROM:<élise@example.org> SMTPUTF8", "250").await?;
    command(&mut io, "RCPT TO:<alice@example.com>", "250").await?;
    command(&mut io, "MAIL FROM:<bad>", "501").await?;
    command(&mut io, "MAIL FROM:<other@example.org> SMTPUTF8=yes", "555").await?;
    command(&mut io, "MAIL FROM:<élise@example.org>", "553").await?;
    command(&mut io, "DATA", "354").await?;
    command(
        &mut io,
        "From: élise@example.org\r\nSubject: preserved\r\n\r\nfirst\r\n.",
        "250",
    )
    .await?;
    let mut io = authenticated(&built, &tls, "alice@example.com").await?;
    command(&mut io, "MAIL FROM:<alice@example.com>", "250").await?;
    command(&mut io, "RCPT TO:<alice@example.com>", "250").await?;
    command(&mut io, "MAIL FROM:<other@example.org>", "530").await?;
    command(&mut io, "DATA", "354").await?;
    command(
        &mut io,
        "From: alice@example.com\r\nSubject: preserved\r\n\r\nsecond\r\n.",
        "250",
    )
    .await?;
    assert_eq!(inbox_count(&built, alice)?, 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn smtp_data_refuses_excess_mime_parts_with_resend_hint() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (built, _) = fixture(&tmp, None).await?;
    let alice = account(&built, "alice@example.com").await?;
    let mut io = BufReader::new(TcpStream::connect(built.smtp_handle.inbound_addrs[0]).await?);
    reply(&mut io).await?;
    command(&mut io, "EHLO client.example.org", "250").await?;
    command(&mut io, "MAIL FROM:<sender@example.org>", "250").await?;
    command(&mut io, "RCPT TO:<alice@example.com>", "250").await?;
    command(&mut io, "DATA", "354").await?;
    let parts = "--wide\r\nContent-Type: text/plain\r\n\r\nhello\r\n"
        .repeat(mail_parser::parsers::message::MAX_MIME_PARTS);
    let raw = format!(
        "From: sender@example.org\r\nSubject: Too many parts\r\n\
         Content-Type: multipart/mixed; boundary=wide\r\n\r\n{parts}--wide--\r\n."
    );
    let refusal = command(&mut io, &raw, "554 5.6.0 ").await?;
    assert!(refusal.contains("nests too deeply or has too many MIME parts"));
    assert!(refusal.contains("Resend") && refusal.contains("single archive attachment"));
    assert_eq!(inbox_count(&built, alice)?, 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn address_literals_reach_delivery_policy_after_syntax_validation() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (built, tls) = fixture(&tmp, None).await?;
    account(&built, "alice@example.com").await?;
    let mut io = BufReader::new(TcpStream::connect(built.smtp_handle.inbound_addrs[0]).await?);
    reply(&mut io).await?;
    command(&mut io, "EHLO client.example.org", "250").await?;
    for domain in ["[192.0.2.1]", "[IPv6:2001:db8::1]"] {
        command(&mut io, &format!("MAIL FROM:<user@{domain}>"), "250").await?;
        command(&mut io, &format!("RCPT TO:<user@{domain}>"), "550").await?;
        command(&mut io, "RSET", "250").await?;
    }
    for domain in ["[999.0.2.1]", "[IPv6:invalid]", "[2001:db8::1]"] {
        command(&mut io, &format!("MAIL FROM:<user@{domain}>"), "501").await?;
    }
    let mut io = authenticated(&built, &tls, "alice@example.com").await?;
    for domain in ["[192.0.2.1]", "[IPv6:2001:db8::1]"] {
        command(&mut io, "MAIL FROM:<alice@example.com>", "250").await?;
        command(&mut io, &format!("RCPT TO:<user@{domain}>"), "250").await?;
        command(&mut io, "RSET", "250").await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idn_alias_spelling_cannot_be_shadowed_by_account_creation() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (built, _) = fixture(&tmp, None).await?;
    account(&built, "alice@example.com").await?;
    for (alias_addr, mailbox) in [
        ("team@xn--fsqu00a.example.com", "team@例子.example.com"),
        ("staff@例子.example.com", "staff@xn--fsqu00a.example.com"),
    ] {
        alias(&built, alias_addr, &["alice@example.com"], Version::zero()).await?;
        let error = account(&built, mailbox).await.unwrap_err().to_string();
        assert!(error.contains("already a maild.aliases alias"), "{error}");
        assert!(
            maild::db::account::get_by_email(&built.app_state.db.conn, mailbox)
                .await?
                .is_none()
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "slow: nightly"]
async fn slow_nightly_local_fanout_defers_only_failed_targets_and_retries_without_duplicates()
-> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let tmp = tempfile::tempdir()?;
    let (built, _) = fixture(&tmp, Some(listener.local_addr()?)).await?;
    let alice = account(&built, "alice@example.com").await?;
    let bob = account(&built, "bob@example.com").await?;
    alias(
        &built,
        "team@example.com",
        &["alice@example.com", "bob@example.com"],
        Version::zero(),
    )
    .await?;
    let ms = &built.app_state.mailstore;
    let bob_inbox = ms.mailbox_by_role(bob, MailboxRole::Inbox)?.unwrap();
    let first = submit_native(&built,json!({"operation_id":"local-seed","account":"alice@example.com","to":["alice@example.com"],"subject":"seed","text":"seed"})).await?;
    let email_id: String = built.app_state.db.conn.lock().unwrap().query_row(
        "SELECT email_id FROM email_submissions WHERE id=?1",
        [first.to_string()],
        |r| r.get(0),
    )?;
    for native in [true, false] {
        ms.update_mailbox(bob, bob_inbox, None, None, Some(None), None, None)?;
        let before_alice = inbox_count(&built, alice)?;
        let id = if native {
            submit_native(&built,json!({"operation_id":"local-partial","account":"alice@example.com","to":["team@example.com","bob@example.com"],"subject":"partial","text":"fanout"})).await?
        } else {
            let created = maild::jmap::submission::set(&built.app_state.db,ms,&built.app_state.aliases_runtime,alice,
                json!({"create":{"x":{"emailId":email_id,"envelope":{"mailFrom":{"email":"alice@example.com"},"rcptTo":[{"email":"team@example.com"},{"email":"bob@example.com"}]}}}})).await?;
            created["created"]["x"]["id"].as_str().unwrap().parse()?
        };
        let partial = status(&built, id).await?;
        let results = partial["recipients"].as_array().unwrap();
        assert_eq!(results.len(), 3);
        assert_eq!(
            results
                .iter()
                .filter(|r| r["status"] == "deferred" && r["target"] == "bob@example.com")
                .count(),
            2
        );
        assert!(
            results
                .iter()
                .any(|r| r["status"] == "delivered" && r["target"] == "alice@example.com")
        );
        assert_eq!(inbox_count(&built, alice)?, before_alice + 1);
        let queued = maild::smtp::queue::list(&built.app_state.db.conn, 10).await?;
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].local_account_id, Some(bob));
        assert_eq!(
            queued[0].attempts, 1,
            "the initial failed local attempt must be counted"
        );
        ms.update_mailbox(
            bob,
            bob_inbox,
            None,
            None,
            Some(Some(MailboxRole::Inbox)),
            None,
            None,
        )?;
        maild::smtp::queue::flush(&built.app_state.db).await?;
        wait_delivered(&built, id).await?;
        assert_eq!(inbox_count(&built, alice)?, before_alice + 1);
        assert_eq!(inbox_count(&built, bob)?, if native { 1 } else { 2 });
        if native {
            // Recreate the durable state at a crash between the delivered receipt
            // commit and queue removal, after a real successful worker delivery.
            wait_queue_empty(&built).await?;
            built.app_state.db.conn.lock().unwrap().execute(
                "INSERT INTO smtp_queue(id,from_addr,to_addrs,blob_hash,local_account_id,attempts) VALUES(?1,?2,?3,?4,?5,?6)",
                rusqlite::params![queued[0].id,queued[0].from_addr,serde_json::to_string(&queued[0].to_addrs)?,mds::blob::hex(&queued[0].blob_hash.unwrap()),bob,queued[0].attempts],
            )?;
            wait_queue_empty(&built).await?;
            assert_eq!(
                inbox_count(&built, bob)?,
                1,
                "a terminal local receipt must not be delivered twice after recovery"
            );
            assert_eq!(inbox_count(&built, alice)?, before_alice + 1);
        }
    }
    // Deleting an account must not deliver a retry into its orphaned MDS set.
    ms.update_mailbox(bob, bob_inbox, None, None, Some(None), None, None)?;
    let deleted = submit_native(&built,json!({"operation_id":"local-deleted","account":"alice@example.com","to":["team@example.com"],"subject":"deleted target","text":"fanout"})).await?;
    ms.update_mailbox(
        bob,
        bob_inbox,
        None,
        None,
        Some(Some(MailboxRole::Inbox)),
        None,
        None,
    )?;
    built
        .app_state
        .db
        .conn
        .lock()
        .unwrap()
        .execute("DELETE FROM accounts WHERE id=?1", [bob])?;
    maild::smtp::queue::flush(&built.app_state.db).await?;
    timeout(Duration::from_secs(65), async {
        loop {
            let results = status(&built, deleted).await?;
            if results["recipients"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["target"] == "bob@example.com" && r["status"] == "bounced")
            {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await??;
    assert_eq!(inbox_count(&built, bob)?, 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "slow: nightly"]
async fn slow_nightly_local_alias_retry_runs_sieve_and_transmits_vacation() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let peer_addr = listener.local_addr()?;
    let peer = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        let mut io = BufReader::new(stream);
        io.get_mut().write_all(b"220 mx.example.net\r\n").await?;
        let mut data = false;
        let mut message = String::new();
        let mut envelope = String::new();
        loop {
            let mut line = String::new();
            if io.read_line(&mut line).await? == 0 {
                break;
            }
            let response = if data {
                if line == ".\r\n" {
                    data = false;
                    "250 2.0.0 stored\r\n"
                } else {
                    message.push_str(&line);
                    continue;
                }
            } else if line.starts_with("EHLO") {
                "250-mx.example.net\r\n250 8BITMIME\r\n"
            } else if line.starts_with("DATA") {
                data = true;
                "354 send\r\n"
            } else if line.starts_with("QUIT") {
                break;
            } else {
                envelope.push_str(&line);
                "250 ok\r\n"
            };
            io.get_mut().write_all(response.as_bytes()).await?;
        }
        Ok::<_, anyhow::Error>((envelope, message))
    });
    let tmp = tempfile::tempdir()?;
    let (built, _) = fixture(&tmp, Some(peer_addr)).await?;
    account(&built, "alice@remote.example.net").await?;
    let bob = account(&built, "bob@example.com").await?;
    alias(
        &built,
        "team@example.com",
        &["bob@example.com"],
        Version::zero(),
    )
    .await?;
    let db = &built.app_state.db;
    maild::sieve::store::put(db, bob, "main",
        r#"require ["fileinto","mailbox","vacation"]; fileinto :create "Filed"; vacation :days 1 :handle "receipt-integration" "Away";"#, None).await?;
    maild::sieve::store::activate(db, bob, "main").await?;
    let ms = &built.app_state.mailstore;
    let inbox = ms.mailbox_by_role(bob, MailboxRole::Inbox)?.unwrap();
    ms.update_mailbox(bob, inbox, None, None, Some(None), None, None)?;
    let request = json!({"operation_id":"sieve-retry","account":"alice@remote.example.net",
        "to":["team@example.com","bob@example.com"],"subject":"Sieve retry","text":"retry body"});
    let first = submit_native(&built, request).await?;
    let deferred = status(&built, first).await?;
    let rows = deferred["recipients"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| r["status"] == "deferred"));
    ms.update_mailbox(
        bob,
        inbox,
        None,
        None,
        Some(Some(MailboxRole::Inbox)),
        None,
        None,
    )?;
    maild::smtp::queue::flush(db).await?;
    wait_delivered(&built, first).await?;
    let filed = ms
        .mailbox_by_name(bob, "Filed")?
        .expect("retry must run Sieve");
    assert_eq!(
        ms.list_emails_in_mailbox(bob, filed, ListOpts::default())?
            .len(),
        1
    );
    assert_eq!(inbox_count(&built, bob)?, 0);
    let (envelope, message) = wait_peer(&built, peer).await??;
    assert!(
        envelope.contains("RCPT TO:<alice@remote.example.net>"),
        "{envelope}"
    );
    assert!(
        message
            .to_ascii_lowercase()
            .contains("auto-submitted: auto-replied"),
        "{message}"
    );
    assert!(message.contains("Away"), "{message}");
    wait_queue_empty(&built).await?;
    let second = submit_native(&built, json!({"operation_id":"sieve-initial","account":"alice@remote.example.net",
        "to":["team@example.com","bob@example.com"],"subject":"Sieve initial","text":"initial body"})).await?;
    let rows = status(&built, second).await?;
    let rows = rows["recipients"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| r["status"] == "delivered"));
    assert_eq!(
        ms.list_emails_in_mailbox(bob, filed, ListOpts::default())?
            .len(),
        2
    );
    assert_eq!(inbox_count(&built, bob)?, 0);
    assert!(
        maild::smtp::queue::list(&db.conn, 10).await?.is_empty(),
        "vacation suppression must survive retry"
    );
    Ok(())
}

// Allow time for persisted delivery transitions, including maintenance.
async fn wait_peer<T>(built: &BuiltMaild, mut peer: tokio::task::JoinHandle<T>) -> Result<T> {
    let mut previous = Vec::new();
    let absolute_deadline = tokio::time::Instant::now() + Duration::from_secs(300);
    let mut deadline = tokio::time::Instant::now() + Duration::from_secs(65);
    loop {
        tokio::select! {
            result = &mut peer => return Ok(result?),
            _ = tokio::time::sleep(Duration::from_millis(25)) => {}
        }
        let current = {
            let conn = built.app_state.db.conn.lock().unwrap();
            let mut stmt = conn.prepare("SELECT recipient,status,COALESCE(last_reply,'') FROM smtp_delivery ORDER BY queue_id,recipient")?;
            stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?
        };
        if current != previous {
            previous = current;
            deadline = tokio::time::Instant::now() + Duration::from_secs(65);
        }
        if tokio::time::Instant::now() >= deadline
            || tokio::time::Instant::now() >= absolute_deadline
        {
            peer.abort();
            anyhow::bail!("SMTP peer stalled without delivery progress: {previous:?}");
        }
    }
}

async fn wait_queue_empty(built: &BuiltMaild) -> Result<()> {
    // Allow one maintenance interval plus a scheduling margin. A local retry
    // can enqueue a vacation reply for the next pass.
    // A terminal receipt (and even a stored DSN) precedes mark_delivered, so
    // neither is a barrier for retiring the queue payload.
    timeout(Duration::from_secs(65), async {
        loop {
            if maild::smtp::queue::list(&built.app_state.db.conn, 10)
                .await?
                .is_empty()
            {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("delivery worker did not retire the queue within 65 seconds"))??;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dangling_alias_targets_do_not_block_inbound_submission_or_bounces() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let peer_addr = listener.local_addr()?;
    let peer = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut io = BufReader::new(stream);
        io.get_mut()
            .write_all(b"220 mx.example.net\r\n")
            .await
            .unwrap();
        let mut line = String::new();
        io.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("EHLO"));
        io.get_mut()
            .write_all(b"250-mx.example.net\r\n250 8BITMIME\r\n")
            .await
            .unwrap();
        line.clear();
        assert_eq!(io.read_line(&mut line).await.unwrap(), 0);
    });
    let tmp = tempfile::tempdir()?;
    let (built, _) = fixture(&tmp, Some(peer_addr)).await?;
    let alice = account(&built, "alice@example.com").await?;
    let bob = account(&built, "bob@example.com").await?;
    for address in ["tëam@example.com", "@example.com"] {
        alias(
            &built,
            address,
            &["alice@example.com", "bob@example.com"],
            Version::zero(),
        )
        .await?;
    }
    built
        .app_state
        .db
        .conn
        .lock()
        .unwrap()
        .execute("DELETE FROM accounts WHERE id=?1", [bob])?;
    send(&built, "tëam@example.com").await?;
    send(&built, "missing@example.com").await?;
    let id = submit_native(&built,json!({"operation_id":"dangling-local","account":"alice@example.com","to":["tëam@example.com","unknown@example.com"],"subject":"local","text":"body"})).await?;
    assert_eq!(status(&built, id).await?["delivery_confirmed"], true);
    assert_eq!(inbox_count(&built, alice)?, 3);
    let bounce = submit_native(&built,json!({"operation_id":"dangling-bounce","account":"alice@example.com","from":"tëam@example.com","to":["x@remote.example.net"],"subject":"café","text":"body"})).await?;
    wait_peer(&built, peer).await?;
    timeout(Duration::from_secs(10), async {
        loop {
            if status(&built, bounce).await?["recipients"][0]["status"] == "bounced"
                && inbox_count(&built, alice)? == 4
            {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await??;
    wait_queue_empty(&built).await?;
    built
        .app_state
        .db
        .conn
        .lock()
        .unwrap()
        .execute("DELETE FROM accounts WHERE id=?1", [alice])?;
    let error = maild::props::aliases::recipient_accounts(
        &built.app_state.aliases_runtime,
        &built.app_state.db.conn,
        "tëam@example.com",
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(error.contains("no remaining local targets"), "{error}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receipt_retention_expires_terminal_submissions_and_cleans_unlinked_outcomes() -> Result<()>
{
    let tmp = tempfile::tempdir()?;
    let (built, _) = fixture(&tmp, None).await?;
    let alice = account(&built, "alice@example.com").await?;
    assert_eq!(
        maild::smtp::SmtpConfig::default().delivery_retention_days,
        30
    );
    let configured: Config = config::from_conf_mix_str("delivery_retention_days: 7\n")?;
    assert_eq!(configured.delivery_retention_days, Some(7));
    let mut ids = Vec::new();
    for operation in ["expired", "recent", "pending", "mixed"] {
        ids.push(submit_native(&built,json!({"operation_id":operation,"account":"alice@example.com",
            "to":if operation=="mixed" {vec!["x@remote.example.net","later@remote.example.net"]} else {vec!["x@remote.example.net"]},"subject":operation,"text":"body"})).await?);
    }
    let entries = maild::smtp::queue::list(&built.app_state.db.conn, 10).await?;
    let hash = entries[0].blob_hash.unwrap();
    for entry in &entries[..2] {
        maild::smtp::queue::recipient_result(
            &built.app_state.db.conn,
            entry.id,
            "x@remote.example.net",
            "delivered",
            "250 stored",
        )
        .await?;
        maild::smtp::queue::mark_delivered(&built.app_state.db.conn, entry.id).await?;
    }
    maild::smtp::queue::recipient_result(
        &built.app_state.db.conn,
        entries[3].id,
        "x@remote.example.net",
        "delivered",
        "250 stored",
    )
    .await?;
    {
        let conn = built.app_state.db.conn.lock().unwrap();
        conn.execute(
            "UPDATE email_submissions SET created_at=datetime('now','-31 days')",
            [],
        )?;
        conn.execute("UPDATE smtp_delivery SET updated_at=datetime('now','-31 days') WHERE submission_id<>?1",[ids[1].to_string()])?;
        conn.execute(
            "UPDATE smtp_delivery SET updated_at=datetime('now','-29 days') WHERE submission_id=?1",
            [ids[1].to_string()],
        )?;
    }
    for permanent in [false, true] {
        let id = maild::smtp::queue::enqueue(
            &built.app_state.db,
            "alice@example.com",
            &["x@remote.example.net".into()],
            hash,
        )
        .await?;
        if permanent {
            maild::smtp::queue::mark_permanent_failure(&built.app_state.db.conn, id, "550 refused")
                .await?;
        } else {
            maild::smtp::queue::mark_delivered(&built.app_state.db.conn, id).await?;
        }
        let count: i64 = built.app_state.db.conn.lock().unwrap().query_row(
            "SELECT COUNT(*) FROM smtp_delivery WHERE queue_id=?1",
            [id],
            |r| r.get(0),
        )?;
        assert_eq!(count, 0, "unlinked SMTP receipt outlived its queue payload");
    }
    let before =
        maild::db::changelog::current_state(&built.app_state.db.conn, alice, "EmailSubmission")
            .await?;
    maild::smtp::queue::sweep_receipts(&built.app_state.db.conn, 30).await?;
    let changes =
        maild::jmap::submission::changes(&built.app_state.db, alice, json!({"sinceState":before}))
            .await?;
    assert_eq!(changes["destroyed"], json!([ids[0]]));
    assert_ne!(changes["newState"], json!(before));
    let (rc, _) = maild::bus::submission::status(
        &bus_cmd("maild.submission.status", json!({"id":ids[0]})),
        &built.app_state.db,
    )
    .await;
    assert_eq!(rc, 10);
    assert_eq!(status(&built, ids[1]).await?["delivery_confirmed"], true);
    assert_eq!(
        status(&built, ids[2]).await?["recipients"][0]["status"],
        "queued"
    );
    assert_eq!(
        status(&built, ids[3]).await?["recipients"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    maild::smtp::queue::sweep_receipts(&built.app_state.db.conn, 7).await?;
    let count: i64 = built.app_state.db.conn.lock().unwrap().query_row(
        "SELECT COUNT(*) FROM email_submissions WHERE id=?1",
        [ids[1].to_string()],
        |r| r.get(0),
    )?;
    assert_eq!(count, 0);
    assert_eq!(
        status(&built, ids[2]).await?["recipients"][0]["status"],
        "queued"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_queue_and_receipt_schema_upgrade_preserves_pending_payload_and_status() -> Result<()>
{
    let tmp = tempfile::tempdir()?;
    let (built, _) = fixture(&tmp, None).await?;
    account(&built, "alice@example.com").await?;
    let id = submit_native(&built,json!({"operation_id":"upgrade-pending","account":"alice@example.com","to":["x@remote.example.net"],"subject":"migration","text":"pending payload"})).await?;
    let conn = &built.app_state.db.conn;
    let queue_id = maild::smtp::queue::list(conn, 10).await?[0].id;
    maild::smtp::queue::mark_failed(conn, queue_id, "451 stored diagnostic").await?;
    let original = status(&built, id).await?;
    let hash = maild::smtp::queue::list(conn, 10).await?[0].blob_hash;
    {
        let conn = conn.lock().unwrap();
        let sql: String = conn.query_row(
            "SELECT sql FROM sqlite_master WHERE name='smtp_queue'",
            [],
            |r| r.get(0),
        )?;
        let legacy = sql.replace("AUTOINCREMENT", "");
        conn.execute_batch("ALTER TABLE smtp_queue RENAME TO old_queue")?;
        conn.execute_batch(&legacy)?;
        conn.execute_batch("INSERT INTO smtp_queue SELECT * FROM old_queue; DROP TABLE old_queue;
            ALTER TABLE smtp_delivery RENAME TO old_delivery;
            CREATE TABLE smtp_delivery(queue_id INTEGER,submission_id TEXT,recipient TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'queued',last_reply TEXT,updated_at TEXT NOT NULL DEFAULT(datetime('now')),
                UNIQUE(queue_id,recipient),UNIQUE(submission_id,recipient));
            INSERT INTO smtp_delivery SELECT queue_id,submission_id,recipient,status,last_reply,updated_at FROM old_delivery;
            DROP TABLE old_delivery;")?;
    }
    built.app_state.db.migrate().await?;
    built.app_state.db.migrate().await?;
    let entries = maild::smtp::queue::list(conn, 10).await?;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, queue_id);
    assert_eq!(entries[0].attempts, 1);
    assert_eq!(entries[0].blob_hash, hash);
    assert_eq!(
        entries[0].last_error.as_deref(),
        Some("451 stored diagnostic")
    );
    assert_eq!(status(&built, id).await?, original);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unsupported_smtputf8_peer_bounces_through_real_queue() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mx = listener.local_addr()?;
    let peer = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut io = BufReader::new(stream);
        io.get_mut()
            .write_all(b"220 mx.example.net\r\n")
            .await
            .unwrap();
        let mut line = String::new();
        io.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("EHLO"));
        io.get_mut()
            .write_all(b"250-mx.example.net\r\n250 8BITMIME\r\n")
            .await
            .unwrap();
        line.clear();
        assert_eq!(
            io.read_line(&mut line).await.unwrap(),
            0,
            "unsupported mail must not be offered"
        );
    });
    let tmp = tempfile::tempdir()?;
    let (built, _) = fixture(&tmp, Some(mx)).await?;
    let sender = account(&built, "élise@example.com").await?;
    let request = bus_cmd(
        "maild.submit",
        json!({"operation_id":"no-utf8-1","account":"élise@example.com",
        "to":["remote@remote.example.net"],"subject":"international sender","text":"body"}),
    );
    let db = &built.app_state.db;
    let (rc, body) = maild::bus::submission::dispatch(
        &request,
        "operator",
        db,
        &built.app_state.mailstore,
        &built.app_state.aliases_runtime,
        1024 * 1024,
    )
    .await;
    ensure!(rc == 0, "submit: {body}");
    let receipt: Value = serde_json::from_str(&body)?;
    let query = bus_cmd(
        "maild.submission.status",
        json!({"id":receipt["submission_id"]}),
    );
    wait_peer(&built, peer).await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let status: Value =
            serde_json::from_str(&maild::bus::submission::status(&query, db).await.1)?;
        if status["recipients"][0]["status"] == "bounced" && inbox_count(&built, sender)? == 1 {
            assert!(
                status["recipients"][0]["last_smtp_reply"]
                    .as_str()
                    .unwrap()
                    .contains("5.6.7")
            );
            assert_eq!(status["delivery_confirmed"], false);
            break;
        }
        ensure!(
            tokio::time::Instant::now() < deadline,
            "missing bounce/DSN: {status}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    wait_queue_empty(&built).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn submission_status_tracks_real_smtp_replies_and_terminal_receipts() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mx = listener.local_addr()?;
    let (release, ready) = tokio::sync::oneshot::channel();
    let peer = tokio::spawn(async move {
        ready.await.unwrap();
        let mut mails = Vec::new();
        for _ in 0..3 {
            let (stream, _) = listener.accept().await.unwrap();
            let mut io = BufReader::new(stream);
            io.get_mut()
                .write_all(b"220 mx.example.net\r\n")
                .await
                .unwrap();
            let mut data = false;
            loop {
                let mut line = String::new();
                if io.read_line(&mut line).await.unwrap() == 0 {
                    break;
                }
                let response = if data {
                    if line == ".\r\n" {
                        data = false;
                        "250 2.0.0 receiver stored message\r\n"
                    } else {
                        continue;
                    }
                } else if line.starts_with("EHLO") {
                    "250-mx.example.net\r\n250-8BITMIME\r\n250 SMTPUTF8\r\n"
                } else if line.starts_with("MAIL") {
                    mails.push(line.clone());
                    "250 sender ok\r\n"
                } else if line.contains("<bounce@") {
                    "550 5.1.1 recipient gone\r\n"
                } else if line.contains("<later@") {
                    "451 4.7.1 try later\r\n"
                } else if line.starts_with("DATA") {
                    data = true;
                    "354 send data\r\n"
                } else if line.starts_with("QUIT") {
                    break;
                } else {
                    "250 ok\r\n"
                };
                io.get_mut().write_all(response.as_bytes()).await.unwrap();
            }
        }
        mails
    });
    let tmp = tempfile::tempdir()?;
    let (built, _) = fixture(&tmp, Some(mx)).await?;
    let owner = account(&built, "élise@example.com").await?;
    let db = &built.app_state.db;
    let request = bus_cmd(
        "maild.submit",
        json!({"operation_id":"wire-status-1","account":"élise@example.com",
        "to":["ok@remote.example.net","bounce@remote.example.net","later@remote.example.net"],"subject":"status","text":"body"}),
    );
    let (rc, body) = maild::bus::submission::dispatch(
        &request,
        "operator",
        db,
        &built.app_state.mailstore,
        &built.app_state.aliases_runtime,
        1024 * 1024,
    )
    .await;
    ensure!(rc == 0, "submit: {body}");
    let receipt: Value = serde_json::from_str(&body)?;
    let query = bus_cmd(
        "maild.submission.status",
        json!({"id":receipt["submission_id"]}),
    );
    let initial: Value = serde_json::from_str(&maild::bus::submission::status(&query, db).await.1)?;
    assert!(
        initial["recipients"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["status"] == "queued")
    );
    release.send(()).unwrap();
    let mails = wait_peer(&built, peer).await?;
    assert_eq!(mails.len(), 3);
    assert!(mails.iter().all(|mail| mail.contains("SMTPUTF8")));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let final_status = loop {
        let (rc, body) = maild::bus::submission::status(&query, db).await;
        ensure!(rc == 0, "status: {body}");
        let value: Value = serde_json::from_str(&body)?;
        if value["recipients"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["status"] != "queued")
        {
            break value;
        }
        ensure!(
            tokio::time::Instant::now() < deadline,
            "status not persisted"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let results = final_status["recipients"].as_array().unwrap();
    assert_eq!(
        results
            .iter()
            .map(|r| r["status"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["bounced", "deferred", "delivered"]
    );
    assert!(
        results[0]["last_smtp_reply"]
            .as_str()
            .unwrap()
            .contains("550 5.1.1")
    );
    assert!(
        results[1]["last_smtp_reply"]
            .as_str()
            .unwrap()
            .contains("451 4.7.1")
    );
    assert!(
        results[2]["last_smtp_reply"]
            .as_str()
            .unwrap()
            .contains("250 2.0.0 receiver stored")
    );
    let args = json!({"ids":[receipt["submission_id"]]});
    let jmap = maild::jmap::submission::get(db, owner, args).await?;
    assert_eq!(
        jmap["list"][0]["deliveryStatus"]["ok@remote.example.net"],
        json!({"smtpReply":"250 ok","delivered":"unknown","displayed":"unknown"}),
    );
    assert_eq!(
        maild::smtp::queue::pending(&db.conn, 1).await?,
        vec!["later@remote.example.net"]
    );
    let reopened = maild::db::Db::connect(
        tmp.path().join("mail.db").to_str().unwrap(),
        tmp.path().join("blobs").to_str().unwrap(),
    )
    .await?;
    reopened.migrate().await?;
    assert_eq!(
        serde_json::from_str::<Value>(&maild::bus::submission::status(&query, &reopened).await.1)?,
        final_status
    );
    let wrong = bus_cmd(
        "maild.submission.status",
        json!({"id":uuid::Uuid::new_v4()}),
    );
    assert_eq!(maild::bus::submission::status(&wrong, db).await.0, 10);
    Ok(())
}

/// A message over the size cap for token addresses.
fn large_message(from: &str) -> String {
    let line = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcde\r\n";
    format!(
        "From: {from}\r\nSubject: large\r\n\r\n{}.",
        line.repeat(300 * 1024 / line.len())
    )
}

/// Give out a token of blog@example.com that alice@example.com may write to.
async fn mint_token(tmp: &tempfile::TempDir) -> Result<String> {
    let tokens = maild::vtoken::VtokenStore::open(tmp.path().join("vtokens.db")).await?;
    let minted = tokens
        .mint_opaque(
            "example.com",
            "blog@example.com",
            "alice@example.com",
            "alice@example.com",
            "local-auth",
            "posts",
            true,
            |_| async { Ok(false) },
        )
        .await?;
    Ok(format!("{}@example.com", minted.token))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mailbox_or_alias_named_like_a_token_gets_its_mail() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (built, _) = fixture(&tmp, None).await?;
    let agent = account(&built, "agent1@example.com").await?;
    alias(
        &built,
        "andrew@example.com",
        &["agent1@example.com"],
        Version::zero(),
    )
    .await?;

    let mut io = BufReader::new(TcpStream::connect(built.smtp_handle.inbound_addrs[0]).await?);
    reply(&mut io).await?;
    command(&mut io, "EHLO sender.example.org", "250").await?;
    command(&mut io, "MAIL FROM:<sender@example.org>", "250").await?;
    // Until the domain has a token, a mistyped name is refused like any other.
    command(&mut io, "RCPT TO:<agent9@example.com>", "550").await?;
    mint_token(&tmp).await?;
    // 70 unknown names use up the 60 that one sender gets in a minute.
    for n in 0..70 {
        command(&mut io, &format!("RCPT TO:<tkn{n:03}@example.com>"), "250").await?;
    }
    command(&mut io, "RCPT TO:<agent1@example.com>", "250").await?;
    command(&mut io, "DATA", "354").await?;
    let hello = "From: sender@example.org\r\nSubject: hello\r\n\r\nhello\r\n.";
    command(&mut io, hello, "250").await?;
    assert_eq!(inbox_count(&built, agent)?, 1);

    for (n, to) in ["agent1@example.com", "andrew@example.com"]
        .iter()
        .enumerate()
    {
        command(&mut io, "MAIL FROM:<sender@example.org>", "250").await?;
        command(&mut io, &format!("RCPT TO:<{to}>"), "250").await?;
        command(&mut io, "DATA", "354").await?;
        command(&mut io, &large_message("sender@example.org"), "250").await?;
        assert_eq!(inbox_count(&built, agent)?, n + 2, "{to}");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tokens_still_work_and_never_catch_mail_for_another_domain() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let peer = tokio::spawn(capture_smtp(listener, 1));
    let tmp = tempfile::tempdir()?;
    let (built, tls) = fixture(&tmp, Some(address)).await?;
    account(&built, "alice@example.com").await?;
    let blog = account(&built, "blog@example.com").await?;
    let token = mint_token(&tmp).await?;
    let error = account(&built, &token).await.unwrap_err().to_string();
    assert!(error.contains("already a private token address"), "{error}");

    let mut io = authenticated(&built, &tls, "alice@example.com").await?;
    command(&mut io, "MAIL FROM:<alice@example.com>", "250").await?;
    command(&mut io, "RCPT TO:<andrew@remote.example.net>", "250").await?;
    command(&mut io, "DATA", "354").await?;
    command(&mut io, &large_message("alice@example.com"), "250").await?;
    let messages = wait_peer(&built, peer).await??;
    assert!(
        messages[0]
            .0
            .contains("RCPT TO:<andrew@remote.example.net>")
    );
    assert!(messages[0].1.len() > 256 * 1024);

    command(&mut io, "MAIL FROM:<alice@example.com>", "250").await?;
    command(&mut io, &format!("RCPT TO:<{token}>"), "250").await?;
    command(&mut io, "DATA", "354").await?;
    let post = "From: alice@example.com\r\nSubject: post\r\n\r\npost\r\n.";
    command(&mut io, post, "250").await?;
    timeout(Duration::from_secs(10), async {
        while inbox_count(&built, blog)? == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    Ok(())
}
