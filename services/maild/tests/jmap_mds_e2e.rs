// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! JMAP→MDS Phase 7 end-to-end smoke test (plan –7.3).
//!
//! Stands up an in-process maild via `maild::runtime::build_runtime`
//! against an ephemeral tempdir + random localhost ports, creates the
//! `e2e@e2e.test` account through the substrate so the production
//! `after_set` hook seeds the default mailboxes, then walks the 8-step
//! smoke flow from
//! (SMTP DATA → Email/query → Email/get → Email/set seen →
//! Email/changes → Mailbox/get → Email/set destroy → Email/get notFound).
//!
//! pre-impl consult additions baked in:
//! - SMTP DATA → JMAP visibility is asserted via bounded poll (2s/25ms,
//!   timeout-as-failure), not a fixed `sleep`. The `250` reply already
//!   means `with_set_tx` committed; the poll asserts that the JMAP
//!   read path observes the commit promptly.
//! - After destroy: `Email/changes` includes the id in `destroyed`,
//!   `Mailbox/get` Inbox is `totalEmails: 0` *and* `unreadEmails: 0`.
//! - Bus broker is disabled (`enable_bus = false`) — the broker is
//!   absent in the test env and a failing connect would otherwise
//!   spam logs.
//!
//! Run: `cargo test --release -p maild --test jmap_mds_e2e`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ::props::record::{Actor, RecordKey, Version};
use ::props::runtime::SetOpts;
use ::props::store::MergeMode;
use ::props::value::PropValue;
use anyhow::{Result, anyhow};
use base64::Engine;
use maild::config::{Config, ListenSpec};
use maild::runtime::{RuntimeOpts, build_runtime};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

const ACCOUNT_EMAIL: &str = "e2e@e2e.test";
const ACCOUNT_PASSWORD: &str = "e2epw1234";

#[tokio::test]
async fn https_reload_changes_certificate_without_rebinding() -> Result<()> {
    let tmp = TempDir::new()?;
    let mut cfg = make_config(tmp.path());
    let cert_path = tmp.path().join("cert.pem");
    let key_path = tmp.path().join("key.pem");
    cfg.tls_cert = Some(cert_path.display().to_string());
    cfg.tls_key = Some(key_path.display().to_string());
    let mut roots = rustls::RootCertStore::empty();
    let mut certs = Vec::new();
    for _ in 0..2 {
        let cert = rcgen::generate_simple_self_signed(vec!["mail.example.com".into()])?;
        roots.add(cert.cert.der().clone())?;
        certs.push(cert);
    }
    std::fs::write(&cert_path, certs[0].cert.pem())?;
    std::fs::write(&key_path, certs[0].key_pair.serialize_pem())?;
    let built = build_runtime(
        &cfg,
        RuntimeOpts {
            enable_bus: false,
            disable_outbound_delivery: true,
            ..Default::default()
        },
    )
    .await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let task = tokio::spawn(maild::serve_jmap(
        listener,
        built.router.clone(),
        built.tls_state().clone(),
    ));
    let mut client_config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    client_config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let connector = tokio_rustls::TlsConnector::from(Arc::new(client_config));
    for index in 0..3 {
        let cert = &certs[index.min(1)];
        if index > 0 {
            std::fs::write(
                &cert_path,
                if index == 2 {
                    "invalid PEM".into()
                } else {
                    cert.cert.pem()
                },
            )?;
            std::fs::write(&key_path, cert.key_pair.serialize_pem())?;
            let cmd = bus::native_client::IncomingCommand {
                generation: 0,
                from: String::new(),
                command: "maild.tls.reload".into(),
                id: None,
                args: Value::Null,
                body: String::new(),
                headers: BTreeMap::new(),
            };
            let (rc, body) = maild::bus::tls::dispatch("reload", &cmd, built.tls_state()).await;
            if index == 2 {
                assert_ne!(rc, 0, "invalid reload must report failure: {body}");
            } else {
                assert_eq!(rc, 0, "{body}");
            }
        }
        let tcp = TcpStream::connect(addr).await?;
        let handshake = tokio::time::timeout(
            Duration::from_secs(10),
            connector.connect("mail.example.com".try_into()?, tcp),
        )
        .await?;
        assert!(
            handshake.is_ok(),
            "HTTPS handshake must retain certificate after failed reload"
        );
        let mut stream = handshake?;
        assert_eq!(
            stream.get_ref().1.peer_certificates().unwrap()[0],
            *cert.cert.der(),
            "HTTPS must present the current certificate after reload"
        );
        // The shared SMTP/IMAP TLS config advertises no ALPN; HTTP/1.1
        // must still work when offered by an HTTPS client.
        assert_eq!(stream.get_ref().1.alpn_protocol(), None);
        stream.write_all(b"GET /.well-known/jmap HTTP/1.1\r\nHost: mail.example.com\r\nConnection: close\r\n\r\n").await?;
        let mut response = String::new();
        tokio::time::timeout(
            Duration::from_secs(10),
            BufReader::new(stream).read_line(&mut response),
        )
        .await??;
        assert!(response.starts_with("HTTP/1.1 401"), "{response}");
    }
    task.abort();
    let tls = built.tls_state().clone();
    tls.tls_slot.store(Arc::new(None));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let refused = tokio::time::timeout(
        Duration::from_secs(2),
        maild::serve_jmap(listener, built.router.clone(), tls),
    )
    .await;
    assert!(
        refused.is_ok(),
        "configured HTTPS must not start without a certificate"
    );
    let refused = refused.unwrap();
    assert!(
        refused.is_err(),
        "configured HTTPS must not start without a certificate"
    );
    let error = refused.unwrap_err();
    assert_eq!(
        error.to_string(),
        "JMAP TLS configured but no certificate available"
    );
    Ok(())
}

#[tokio::test]
async fn invalid_startup_pem_fails_runtime() -> Result<()> {
    let tmp = TempDir::new()?;
    let mut cfg = make_config(tmp.path());
    let cert = tmp.path().join("invalid.cert.pem");
    let key = tmp.path().join("invalid.key.pem");
    std::fs::write(&cert, "invalid PEM")?;
    std::fs::write(&key, "invalid PEM")?;
    cfg.tls_cert = Some(cert.display().to_string());
    cfg.tls_key = Some(key.display().to_string());
    let result = build_runtime(
        &cfg,
        RuntimeOpts {
            enable_bus: false,
            disable_outbound_delivery: true,
            ..Default::default()
        },
    )
    .await;
    assert!(result.is_err(), "invalid startup PEM must fail runtime");
    let error = result.err().unwrap();
    let cause = format!("{error:#}");
    assert!(
        cause.contains("parsing cert") && cause.contains("reading PEM block from cert"),
        "wrong startup failure: {cause}"
    );
    Ok(())
}

#[tokio::test]
async fn account_boundary_and_body_value_creation() -> Result<()> {
    let tmp = TempDir::new()?;
    let cfg = make_config(tmp.path());
    let built = build_runtime(
        &cfg,
        RuntimeOpts {
            enable_bus: false,
            disable_outbound_delivery: true,
            ..Default::default()
        },
    )
    .await?;
    create_account(&built, "alice@example.com", ACCOUNT_PASSWORD).await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let router = built.router.clone();
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = reqwest::Client::new();
    let session: Value = client
        .get(format!("{base}/.well-known/jmap"))
        .basic_auth("alice@example.com", Some(ACCOUNT_PASSWORD))
        .send()
        .await?
        .json()
        .await?;
    let account = session["primaryAccounts"]["urn:ietf:params:jmap:mail"]
        .as_str()
        .unwrap();
    for method in [
        "Email/get",
        "Mailbox/get",
        "Email/set",
        "EmailSubmission/set",
        "Identity/get",
        "Thread/get",
    ] {
        let response:Value = client.post(format!("{base}/jmap")).basic_auth("alice@example.com",Some(ACCOUNT_PASSWORD))
            .json(&json!({"using":["urn:ietf:params:jmap:core","urn:ietf:params:jmap:mail"],"methodCalls":[[method,{"accountId":"foreign"},"a"]]})).send().await?.json().await?;
        assert_eq!(
            response["methodResponses"][0][1]["type"], "accountNotFound",
            "{method}: {response}"
        );
    }
    let boxes = jmap_call(
        &client,
        &base,
        "alice@example.com",
        ACCOUNT_PASSWORD,
        "Mailbox/get",
        json!({"accountId":account}),
    )
    .await?;
    let mailbox = boxes["list"][0]["id"].as_str().unwrap();
    let created = jmap_call(&client,&base,"alice@example.com",ACCOUNT_PASSWORD,"Email/set",json!({"accountId":account,"create":{"draft":{
        "mailboxIds":{mailbox:true},"keywords":{"$draft":true},"receivedAt":"2026-12-01T02:03:04Z","from":[{"email":"alice@example.com"}],"subject":"body values",
        "inReplyTo":["<parent@example.com>"],"references":["<root@example.com>","<parent@example.com>"],
        "textBody":[{"partId":"text","type":"text/plain"}],"bodyValues":{"text":{"value":"hello body values"}}
    }}})).await?;
    let id = created["created"]["draft"]["id"]
        .as_str()
        .ok_or_else(|| anyhow!("{created}"))?;
    let got = jmap_call(
        &client,
        &base,
        "alice@example.com",
        ACCOUNT_PASSWORD,
        "Email/get",
        json!({"accountId":account,"ids":[id],"fetchTextBodyValues":true}),
    )
    .await?;
    assert_eq!(got["list"][0]["from"][0]["email"], "alice@example.com");
    assert_eq!(got["list"][0]["keywords"]["$draft"], true);
    assert_eq!(got["list"][0]["mailboxIds"][mailbox], true);
    assert_eq!(got["list"][0]["receivedAt"], "2026-12-01T02:03:04.000Z");
    assert_eq!(
        got["list"][0]["inReplyTo"],
        json!(["<parent@example.com>"]),
        "reply headers must round trip"
    );
    assert_eq!(
        got["list"][0]["references"],
        json!(["<root@example.com>", "<parent@example.com>"]),
        "reply headers must round trip"
    );
    let headers_only = jmap_call(
        &client,
        &base,
        "alice@example.com",
        ACCOUNT_PASSWORD,
        "Email/get",
        json!({"accountId":account,"ids":[id],"properties":["inReplyTo","references"]}),
    )
    .await?;
    assert_eq!(
        headers_only["list"][0]["references"],
        got["list"][0]["references"]
    );
    let invalid_reply = jmap_call(&client,&base,"alice@example.com",ACCOUNT_PASSWORD,"Email/set",json!({"accountId":account,"create":{"bad":{
        "mailboxIds":{mailbox:true},"references":["not-an-id"],"textBody":[{"partId":"p","type":"text/plain"}],"bodyValues":{"p":{"value":"body"}}
    }}})).await?;
    assert_eq!(
        invalid_reply["notCreated"]["bad"]["type"],
        "invalidProperties"
    );
    assert_eq!(
        invalid_reply["notCreated"]["bad"]["properties"],
        json!(["references"])
    );
    let part = got["list"][0]["textBody"][0]["partId"].as_str().unwrap();
    assert!(
        got["list"][0]["bodyValues"][part]["value"]
            .as_str()
            .unwrap()
            .contains("hello body values")
    );
    let conflict = jmap_call(&client, &base, "alice@example.com", ACCOUNT_PASSWORD, "Email/set", json!({"accountId":account,"create":{"bad":{
        "mailboxIds":{mailbox:true},"blobId":got["list"][0]["blobId"],"bodyValues":{"p":{"value":"replacement"}}
    }}})).await?;
    assert_eq!(
        conflict["notCreated"]["bad"]["type"], "invalidProperties",
        "{conflict}"
    );
    assert_eq!(
        conflict["notCreated"]["bad"]["properties"],
        json!(["bodyValues"])
    );
    // Exercise both body-value composition and blob import. Every refused
    // property must survive to the wire, independently of the error wording.
    let body_entry = json!({"mailboxIds":{mailbox:true},"textBody":[{"partId":"p","type":"text/plain"}],"bodyValues":{"p":{"value":"body"}}});
    let blob_entry = json!({"mailboxIds":{mailbox:true},"blobId":got["list"][0]["blobId"]});
    for template in [&body_entry, &blob_entry] {
        for (property, value) in [
            ("mailboxIds", json!(null)),
            ("mailboxIds", json!({})),
            ("mailboxIds", json!({"not-an-id":true})),
            ("mailboxIds", json!({uuid::Uuid::nil().to_string():true})),
            ("mailboxIds", json!({mailbox:false})),
            ("keywords", json!([])),
            ("keywords", json!({"$seen":false})),
            ("keywords", json!({"invalid keyword":true})),
            ("receivedAt", json!(42)),
            ("receivedAt", json!("not-a-dateZ")),
            ("receivedAt", json!("2026-12-01T00:00:00+10:00")),
        ] {
            let mut entry = template.clone();
            entry[property] = value;
            let response = jmap_call(
                &client,
                &base,
                "alice@example.com",
                ACCOUNT_PASSWORD,
                "Email/set",
                json!({"accountId":account,"create":{"bad":entry}}),
            )
            .await?;
            assert_eq!(
                response["notCreated"]["bad"]["type"], "invalidProperties",
                "{response}"
            );
            assert_eq!(
                response["notCreated"]["bad"]["properties"],
                json!([property]),
                "{response}"
            );
        }
    }
    for property in [
        "textBody",
        "htmlBody",
        "bodyStructure",
        "bodyValues",
        "subject",
        "inReplyTo",
        "references",
        "from",
        "to",
        "cc",
        "bcc",
        "replyTo",
        "sentAt",
        "messageId",
        "unknown",
    ] {
        for method in ["Email/set", "Email/import"] {
            let mut entry = blob_entry.clone();
            entry[property] = if property == "bodyValues" {
                json!({})
            } else {
                json!([])
            };
            let args = if method == "Email/set" {
                json!({"accountId":account,"create":{"bad":entry}})
            } else {
                json!({"accountId":account,"emails":{"bad":entry}})
            };
            let response = jmap_call(
                &client,
                &base,
                "alice@example.com",
                ACCOUNT_PASSWORD,
                method,
                args,
            )
            .await?;
            assert_eq!(
                response["notCreated"]["bad"]["type"], "invalidProperties",
                "{response}"
            );
            assert_eq!(
                response["notCreated"]["bad"]["properties"],
                json!([property]),
                "{response}"
            );
        }
    }
    task.abort();
    Ok(())
}

#[tokio::test]
async fn session_urls_follow_only_allowed_forwarded_hosts() -> Result<()> {
    for origins in [
        vec![
            "https://mail.example.com".into(),
            "https://mail.example.com:8443".into(),
        ],
        vec![],
    ] {
        let tmp = TempDir::new()?;
        let mut cfg = make_config(tmp.path());
        cfg.jmap_origins = origins;
        let built = build_runtime(
            &cfg,
            RuntimeOpts {
                enable_bus: false,
                disable_outbound_delivery: true,
                ..Default::default()
            },
        )
        .await?;
        create_account(&built, ACCOUNT_EMAIL, ACCOUNT_PASSWORD).await?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/.well-known/jmap", listener.local_addr()?);
        let api_url = format!("http://{}/jmap", listener.local_addr()?);
        let router = built.router.clone();
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let client = reqwest::Client::new();
        for host in [
            None,
            Some("MAIL.EXAMPLE.COM"),
            Some("mail.example.com:443"),
            Some("mail.example.com:8443"),
            Some("other.example.com"),
            Some("mail.example.com/path"),
        ] {
            let mut req = client
                .get(&url)
                .basic_auth(ACCOUNT_EMAIL, Some(ACCOUNT_PASSWORD))
                .header("host", "mail.example.com")
                .header("x-forwarded-proto", "http")
                .header("forwarded", "host=mail.example.com");
            if let Some(host) = host {
                req = req.header("x-forwarded-host", host);
            }
            let session: Value = req.send().await?.error_for_status()?.json().await?;
            let mut api = client.post(&api_url).basic_auth(ACCOUNT_EMAIL, Some(ACCOUNT_PASSWORD))
                .json(&json!({"using":["urn:ietf:params:jmap:core"],"methodCalls":[["Core/echo",{},"echo"]]}));
            if let Some(host) = host {
                api = api.header("x-forwarded-host", host);
            }
            let response: Value = api.send().await?.error_for_status()?.json().await?;
            assert_eq!(session["state"], response["sessionState"]);
            let base = if cfg.jmap_origins.is_empty() {
                cfg.base_url.as_str()
            } else {
                match host {
                    Some("MAIL.EXAMPLE.COM" | "mail.example.com:443") => "https://mail.example.com",
                    Some("mail.example.com:8443") => "https://mail.example.com:8443",
                    _ => &cfg.base_url,
                }
            };
            for (key, suffix) in [
                ("apiUrl", "/jmap"),
                (
                    "downloadUrl",
                    "/jmap/download/{accountId}/{blobId}?name={name}&accept={type}",
                ),
                ("uploadUrl", "/jmap/upload/{accountId}"),
                (
                    "eventSourceUrl",
                    "/jmap/eventsource?types={types}&closeafter={closeafter}&ping={ping}",
                ),
            ] {
                assert_eq!(session[key], format!("{base}{suffix}"), "{host:?} {key}");
            }
        }
        task.abort();
        drop(built);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn jmap_mds_e2e_smoke() -> Result<()> {
    let tmp = TempDir::new()?;
    let root = tmp.path();
    let cfg = make_config(root);

    // Bring up the full daemon (DB, MDS, mailstore, props substrate,
    // SMTP listener) sans Bus broker. SMTP binds to 127.0.0.1:0; the
    // resolved port comes back in `smtp_handle.inbound_addrs[0]`.
    let built = build_runtime(
        &cfg,
        RuntimeOpts {
            enable_bus: false,
            disable_outbound_delivery: false,
            ..Default::default()
        },
    )
    .await?;
    let smtp_addr = built
        .smtp_handle
        .inbound_addrs
        .first()
        .copied()
        .ok_or_else(|| anyhow!("smtp inbound did not bind"))?;

    // JMAP HTTP listener on 127.0.0.1:0; we drive `axum::serve` in a
    // detached task so the test thread can speak both SMTP and JMAP.
    let jmap_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let jmap_addr = jmap_listener.local_addr()?;
    let router = built.router.clone();
    let _serve_task = tokio::spawn(async move {
        let _ = axum::serve(jmap_listener, router).await;
    });
    let base_url = format!("http://{jmap_addr}");

    // Create the account via the production substrate path. `after_set`
    // creates the MDS set and seeds the default mailboxes synchronously
    // before the call returns, so the JMAP surface sees a fully-formed
    // account when `set` resolves Ok.
    create_account(&built, ACCOUNT_EMAIL, ACCOUNT_PASSWORD).await?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;

    // (1) Initial state + Inbox id via Mailbox/get.
    let (inbox_id, initial_email_state) =
        resolve_inbox_and_state(&client, &base_url, ACCOUNT_EMAIL, ACCOUNT_PASSWORD).await?;

    // (1) SMTP DATA injection. `mail_send_raw` returns when the server
    // replies 250 to `.<CRLF>`; per maild's `inbound::deliver`, that
    // 250 is sent only after `mailstore.create_email` has committed
    // through `with_set_tx`. No fixed sleep needed for sync.
    let subject = "Phase 7 e2e smoke";
    let body = "hello from the e2e smoke test\r\nsecond line\r\n";
    mail_send_raw(
        smtp_addr,
        "sender@external.test",
        ACCOUNT_EMAIL,
        subject,
        body,
    )
    .await?;

    // (2) Bounded poll of Email/query inMailbox:Inbox. 250
    // means the commit is durable, so this should resolve on the
    // first iteration in the steady-state — the poll loop is the
    // SLA (250 → visible within 2s) being asserted, not a workaround
    // for known async lag.
    let email_id = wait_for_email_id(
        &client,
        &base_url,
        ACCOUNT_EMAIL,
        ACCOUNT_PASSWORD,
        &inbox_id,
        Duration::from_secs(2),
        Duration::from_millis(25),
    )
    .await?;

    // (3) Email/get with fetchTextBodyValues.
    let got = jmap_call(
        &client,
        &base_url,
        ACCOUNT_EMAIL,
        ACCOUNT_PASSWORD,
        "Email/get",
        json!({
            "accountId": "1",
            "ids": [email_id],
            "properties": ["subject", "from", "to", "textBody", "bodyValues", "keywords"],
            "fetchTextBodyValues": true,
        }),
    )
    .await?;
    let got_list = got["list"]
        .as_array()
        .ok_or_else(|| anyhow!("Email/get response missing list: {got}"))?;
    let email = got_list
        .first()
        .ok_or_else(|| anyhow!("Email/get list empty: {got}"))?;
    assert_eq!(
        email["subject"].as_str(),
        Some(subject),
        "Email/get subject mismatch: {email}",
    );
    let body_values = email["bodyValues"]
        .as_object()
        .ok_or_else(|| anyhow!("Email/get response missing bodyValues: {email}"))?;
    let first_body_value = body_values
        .values()
        .next()
        .ok_or_else(|| anyhow!("Email/get bodyValues empty: {email}"))?;
    let body_str = first_body_value["value"]
        .as_str()
        .ok_or_else(|| anyhow!("Email/get bodyValues.value not a string: {first_body_value}"))?;
    assert!(
        body_str.contains("hello from the e2e smoke test"),
        "Email/get textBody mismatch: {body_str:?}",
    );
    assert!(
        !email["keywords"]
            .as_object()
            .map(|m| m.contains_key("$seen"))
            .unwrap_or(false),
        "expected $seen absent at pre-update time: {email}",
    );

    // (4) Email/set update keywords/$seen:true. JMAP keyword update
    // pointer syntax is `keywords/$seen` per RFC 8621 §4.1.2.
    let pre_seen_state = email_state(&client, &base_url, ACCOUNT_EMAIL, ACCOUNT_PASSWORD).await?;
    let set_seen = jmap_call(
        &client,
        &base_url,
        ACCOUNT_EMAIL,
        ACCOUNT_PASSWORD,
        "Email/set",
        json!({
            "accountId": "1",
            "update": {
                email_id.as_str(): { "keywords/$seen": true }
            }
        }),
    )
    .await?;
    let updated = set_seen["updated"]
        .as_object()
        .ok_or_else(|| anyhow!("Email/set response missing updated: {set_seen}"))?;
    assert!(
        updated.contains_key(&email_id),
        "Email/set updated map missing id {email_id}: {set_seen}",
    );

    // (5) Email/changes since pre-update state — id must appear in `updated`.
    let changes_after_seen = jmap_call(
        &client,
        &base_url,
        ACCOUNT_EMAIL,
        ACCOUNT_PASSWORD,
        "Email/changes",
        json!({ "accountId": "1", "sinceState": pre_seen_state }),
    )
    .await?;
    let updated_ids = changes_after_seen["updated"]
        .as_array()
        .ok_or_else(|| anyhow!("Email/changes response missing updated: {changes_after_seen}"))?;
    assert!(
        updated_ids.iter().any(|v| v.as_str() == Some(&email_id)),
        "Email/changes updated did not contain id {email_id}: {changes_after_seen}",
    );

    // (6) Mailbox/get → unreadEmails:0 (also assert totalEmails:1 here as
    // a guard against false-positive counts).
    let mbox_get = jmap_call(
        &client,
        &base_url,
        ACCOUNT_EMAIL,
        ACCOUNT_PASSWORD,
        "Mailbox/get",
        json!({ "accountId": "1", "ids": [inbox_id] }),
    )
    .await?;
    let inbox = mbox_get["list"][0].clone();
    assert_eq!(
        inbox["unreadEmails"].as_u64(),
        Some(0),
        "Inbox unread count after $seen=true: {inbox}",
    );
    assert_eq!(
        inbox["totalEmails"].as_u64(),
        Some(1),
        "Inbox total count after seen update: {inbox}",
    );

    // (7) Email/set destroy.
    let pre_destroy_state =
        email_state(&client, &base_url, ACCOUNT_EMAIL, ACCOUNT_PASSWORD).await?;
    let destroyed = jmap_call(
        &client,
        &base_url,
        ACCOUNT_EMAIL,
        ACCOUNT_PASSWORD,
        "Email/set",
        json!({ "accountId": "1", "destroy": [email_id] }),
    )
    .await?;
    let destroyed_ids = destroyed["destroyed"]
        .as_array()
        .ok_or_else(|| anyhow!("Email/set destroy response missing destroyed: {destroyed}"))?;
    assert!(
        destroyed_ids.iter().any(|v| v.as_str() == Some(&email_id)),
        "Email/set destroyed list did not contain id {email_id}: {destroyed}",
    );

    // (8) Email/get → notFound.
    let post_destroy_get = jmap_call(
        &client,
        &base_url,
        ACCOUNT_EMAIL,
        ACCOUNT_PASSWORD,
        "Email/get",
        json!({ "accountId": "1", "ids": [email_id] }),
    )
    .await?;
    assert!(
        post_destroy_get["list"]
            .as_array()
            .map(|a| a.is_empty())
            .unwrap_or(false),
        "Email/get list after destroy expected empty: {post_destroy_get}",
    );
    let not_found = post_destroy_get["notFound"]
        .as_array()
        .ok_or_else(|| anyhow!("Email/get response missing notFound: {post_destroy_get}"))?;
    assert!(
        not_found.iter().any(|v| v.as_str() == Some(&email_id)),
        "Email/get notFound missing id {email_id}: {post_destroy_get}",
    );

    // Email/changes after destroy must show the id in
    // `destroyed`. Email/get → notFound proves lookup, but does not
    // prove the change stream observed the deletion.
    let changes_after_destroy = jmap_call(
        &client,
        &base_url,
        ACCOUNT_EMAIL,
        ACCOUNT_PASSWORD,
        "Email/changes",
        json!({ "accountId": "1", "sinceState": pre_destroy_state }),
    )
    .await?;
    let destroyed_in_changes = changes_after_destroy["destroyed"]
        .as_array()
        .ok_or_else(|| anyhow!("Email/changes destroyed missing: {changes_after_destroy}"))?;
    assert!(
        destroyed_in_changes
            .iter()
            .any(|v| v.as_str() == Some(&email_id)),
        "Email/changes destroyed did not contain id {email_id}: {changes_after_destroy}",
    );

    // Mailbox/get post-destroy must show totalEmails:0
    // AND unreadEmails:0. A destroy that fails to decrement totals is
    // a real failure mode worth catching.
    let mbox_after = jmap_call(
        &client,
        &base_url,
        ACCOUNT_EMAIL,
        ACCOUNT_PASSWORD,
        "Mailbox/get",
        json!({ "accountId": "1", "ids": [inbox_id] }),
    )
    .await?;
    let inbox_after = mbox_after["list"][0].clone();
    assert_eq!(
        inbox_after["totalEmails"].as_u64(),
        Some(0),
        "Inbox totalEmails after destroy: {inbox_after}",
    );
    assert_eq!(
        inbox_after["unreadEmails"].as_u64(),
        Some(0),
        "Inbox unreadEmails after destroy: {inbox_after}",
    );

    let _ = initial_email_state;
    Ok(())
}

type ImapReader = BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>;
type ImapWriter = tokio::io::WriteHalf<tokio::io::DuplexStream>;

async fn visibility_imap(built: &maild::runtime::BuiltMaild) -> Result<(ImapReader, ImapWriter)> {
    let (client, server) = tokio::io::duplex(64 * 1024);
    let db = built.app_state.db.clone();
    let store: Arc<dyn maild::mailstore::MailStore> = built.app_state.mailstore.clone();
    tokio::spawn(async move {
        maild::imap::session::handle_connection(
            server,
            "127.0.0.1:0".parse().unwrap(),
            None,
            Arc::new(maild::imap::config::ImapConfig::default()),
            db,
            store,
            maild::imap::session::AccountSlots::new(),
            "mail.example.com".into(),
        )
        .await
    });
    let (r, w) = tokio::io::split(client);
    let mut r = BufReader::new(r);
    let mut greeting = String::new();
    r.read_line(&mut greeting).await?;
    let mut wire = (r, w);
    assert!(
        visibility_command(&mut wire, "l", "LOGIN alice@example.com hunter2")
            .await?
            .contains("l OK")
    );
    Ok(wire)
}

async fn visibility_command(
    wire: &mut (ImapReader, ImapWriter),
    tag: &str,
    command: &str,
) -> Result<String> {
    wire.1
        .write_all(format!("{tag} {command}\r\n").as_bytes())
        .await?;
    let mut response = String::new();
    loop {
        let mut line = String::new();
        let n =
            tokio::time::timeout(Duration::from_secs(10), wire.0.read_line(&mut line)).await??;
        anyhow::ensure!(n != 0, "IMAP connection closed: {response}");
        let done = line.starts_with(&format!("{tag} "));
        response.push_str(&line);
        if done {
            return Ok(response);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn selected_imap_view_observes_cross_session_jmap_smtp_and_sieve_changes() -> Result<()> {
    use maild::mailstore::{ListOpts, MailStore, MailboxRole};
    let tmp = TempDir::new()?;
    let built = build_runtime(
        &make_config(tmp.path()),
        RuntimeOpts {
            enable_bus: false,
            disable_outbound_delivery: true,
            ..Default::default()
        },
    )
    .await?;
    create_account(&built, "alice@example.com", "hunter2").await?;
    let ms = &built.app_state.mailstore;
    let db = &built.app_state.db;
    let mut writer = visibility_imap(&built).await?;
    let message = "Subject: visibility\r\n\r\nbody";
    for _ in 0..2 {
        assert!(
            visibility_command(
                &mut writer,
                "a",
                &format!("APPEND INBOX {{{}+}}\r\n{message}", message.len())
            )
            .await?
            .contains("a OK")
        );
    }
    let mut observer = visibility_imap(&built).await?;
    assert!(
        visibility_command(&mut observer, "s", "SELECT INBOX")
            .await?
            .contains("* 2 EXISTS")
    );
    assert!(
        visibility_command(&mut observer, "f", "FETCH 1 UID")
            .await?
            .contains("UID 1")
    );
    assert!(
        visibility_command(
            &mut writer,
            "a",
            &format!("APPEND INBOX {{{}+}}\r\n{message}", message.len())
        )
        .await?
        .contains("a OK")
    );
    let mut expunger = visibility_imap(&built).await?;
    visibility_command(&mut expunger, "s", "SELECT INBOX").await?;
    visibility_command(&mut expunger, "d", "STORE 1 +FLAGS (\\Deleted)").await?;
    assert!(
        visibility_command(&mut expunger, "x", "EXPUNGE")
            .await?
            .contains("* 1 EXPUNGE")
    );
    let response = visibility_command(&mut observer, "n", "NOOP").await?;
    assert!(
        response.contains("* 1 EXPUNGE") && response.contains("* 2 EXISTS"),
        "{response}"
    );
    visibility_command(&mut observer, "f", "FETCH 1 UID").await?;
    mail_send_raw(
        built.smtp_handle.inbound_addrs[0],
        "sender@example.org",
        "alice@example.com",
        "SMTP visibility",
        "body",
    )
    .await?;
    let response = visibility_command(&mut observer, "n", "NOOP").await?;
    assert!(response.contains("* 3 EXISTS"), "{response}");

    // Use the real HTTP Email/set path to add a previously unselected
    // membership, then destroy it, exercising additions and removals.
    visibility_command(&mut writer, "c", "CREATE Other").await?;
    visibility_command(
        &mut writer,
        "a",
        &format!("APPEND Other {{{}+}}\r\n{message}", message.len()),
    )
    .await?;
    let other = ms.mailbox_by_name(1, "Other")?.unwrap();
    let item = ms.list_emails_in_mailbox(1, other, ListOpts::default())?[0]
        .id
        .0
        .to_string();
    let inbox = ms
        .mailbox_by_role(1, MailboxRole::Inbox)?
        .unwrap()
        .0
        .to_string();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let router = built.router.clone();
    let http = tokio::spawn(async move { axum::serve(listener, router).await });
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;
    visibility_command(&mut observer, "f", "FETCH 1 UID").await?;
    let response = jmap_call(
        &client,
        &base,
        "alice@example.com",
        "hunter2",
        "Email/set",
        json!({"accountId":"1","update":{(item.clone()):{"mailboxIds":{(inbox):true}}}}),
    )
    .await?;
    assert!(response["updated"].get(&item).is_some(), "{response}");
    let response = visibility_command(&mut observer, "n", "NOOP").await?;
    assert!(response.contains("* 4 EXISTS"), "{response}");
    visibility_command(&mut observer, "f", "FETCH 1 UID").await?;
    let response = jmap_call(
        &client,
        &base,
        "alice@example.com",
        "hunter2",
        "Email/set",
        json!({"accountId":"1","destroy":[item]}),
    )
    .await?;
    assert_eq!(
        response["destroyed"].as_array().unwrap().len(),
        1,
        "{response}"
    );
    let response = visibility_command(&mut observer, "n", "NOOP").await?;
    assert!(response.contains("* 4 EXPUNGE"), "{response}");

    visibility_command(&mut writer, "c", "CREATE Filed").await?;
    visibility_command(&mut observer, "s", "SELECT Filed").await?;
    visibility_command(&mut observer, "f", "FETCH 1 UID").await?;
    maild::sieve::store::put(
        db,
        1,
        "visibility",
        r#"require ["fileinto"]; fileinto "Filed";"#,
        None,
    )
    .await?;
    maild::sieve::store::activate(db, 1, "visibility").await?;
    mail_send_raw(
        built.smtp_handle.inbound_addrs[0],
        "sender@example.org",
        "alice@example.com",
        "Sieve visibility",
        "body",
    )
    .await?;
    let response = visibility_command(&mut observer, "n", "NOOP").await?;
    assert!(response.contains("* 1 EXISTS"), "{response}");
    assert!(
        visibility_command(&mut observer, "f", "FETCH 1 UID")
            .await?
            .contains("UID 1")
    );
    assert!(
        visibility_command(&mut writer, "s", "STATUS INBOX (MESSAGES)")
            .await?
            .contains("MESSAGES 3")
    );
    http.abort();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_deletion_cascades_sieve_rows_on_application_and_props_connections() -> Result<()> {
    let tmp = TempDir::new()?;
    let built = build_runtime(
        &make_config(tmp.path()),
        RuntimeOpts {
            enable_bus: false,
            disable_outbound_delivery: true,
            ..Default::default()
        },
    )
    .await?;
    create_account(&built, "alice@example.com", "hunter2").await?;
    create_account(&built, "bob@example.com", "hunter2").await?;
    let db = &built.app_state.db;
    for account in [1, 2] {
        maild::sieve::store::put(db, account, "main", "keep;", None).await?;
        maild::sieve::store::activate(db, account, "main").await?;
        db.conn.lock().unwrap().execute("INSERT INTO sieve_replies(account_id,sender,handle,sent_at) VALUES(?1,'sender@example.org','vacation',1)", [account])?;
    }
    {
        let conn = db.conn.lock().unwrap();
        assert_eq!(
            conn.query_row("PRAGMA foreign_keys", [], |r| r.get::<_, i64>(0))?,
            1
        );
        conn.execute("DELETE FROM accounts WHERE id=1", [])?;
        for table in ["sieve_scripts", "sieve_versions", "sieve_replies"] {
            assert_eq!(
                conn.query_row(
                    &format!("SELECT count(*) FROM {table} WHERE account_id=1"),
                    [],
                    |r| r.get::<_, i64>(0)
                )?,
                0,
                "{table}"
            );
            assert_eq!(
                conn.query_row(
                    &format!("SELECT count(*) FROM {table} WHERE account_id=2"),
                    [],
                    |r| r.get::<_, i64>(0)
                )?,
                1,
                "{table}"
            );
        }
    }
    // Account mutations in production use a second SQLite connection. Its
    // foreign-key enforcement must cascade even though this reader stays open.
    built
        .accounts_runtime()
        .delete(
            RecordKey::collection(maild::props::accounts::namespace_name(), "bob@example.com"),
            ::props::runtime::DeleteOpts {
                expected_version: None,
                actor: Actor::operator("cascade-test").expect("valid actor"),
                cause: None,
                ts_ms: 0,
            },
        )
        .await
        .map_err(|error| anyhow!("delete account: {error}"))?;
    let conn = db.conn.lock().unwrap();
    for table in ["sieve_scripts", "sieve_versions", "sieve_replies"] {
        assert_eq!(
            conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                .get::<_, i64>(0))?,
            0,
            "{table}"
        );
    }
    Ok(())
}

fn make_config(root: &std::path::Path) -> Config {
    let database_path = root.join("mail.db").to_string_lossy().into_owned();
    let blob_dir = root.join("blobs").to_string_lossy().into_owned();
    let mds_dir = root.join("mds").to_string_lossy().into_owned();
    let spam_db_dir = root.join("spam").to_string_lossy().into_owned();
    let rule_stats_dir = root.join("rules").to_string_lossy().into_owned();
    std::fs::create_dir_all(&blob_dir).expect("blob dir");
    std::fs::create_dir_all(&mds_dir).expect("mds dir");
    std::fs::create_dir_all(&spam_db_dir).expect("spam dir");

    Config {
        listen: "127.0.0.1:0".into(),
        base_url: "http://127.0.0.1".into(),
        jmap_origins: Vec::new(),
        database_path,
        blob_dir,
        mds_dir,
        hostname: "e2e.test".into(),
        smtp_inbound_defaulted: false,
        smtp_inbound: Some(ListenSpec::Single("127.0.0.1:0".into())),
        require_starttls_inbound: Vec::new(),
        smtp_smtps: None,
        sieve_listen: None,
        sieve_implicit_tls: false,
        sieve_external_domains: Vec::new(),
        sieve_vacation_external: true,
        smtp_outbound_bind: Vec::new(),
        remote_delivery: true,
        from_line: Default::default(),
        files: false,
        max_message_size: None,
        delivery_retention_days: None,
        dkim_selector: None,
        dkim_private_key: None,
        dkim: Default::default(),
        tls_cert: None,
        tls_key: None,
        tls: Default::default(),
        tls_key_root: None,
        imap_imaps: None,
        imap_max_literal_bytes: None,
        imap_idle_status_interval_secs: None,
        imap_pre_auth_timeout_secs: None,
        imap_max_auth_failures: None,
        imap_max_bad_commands_pre_auth: None,
        imap_max_bad_commands_post_auth: None,
        imap_max_concurrent_per_account: None,
        imap_advertise_capabilities: None,
        inbound_filter: None,
        spam_enabled: Some(false),
        spam_db_dir: Some(spam_db_dir),
        spam_baseline_db: None,
        spam_base_rate_prior: None,
        spam_base_rate_pseudocount: None,
        spam_base_rate_min: None,
        spam_base_rate_max: None,
        rules_pack_path: None,
        rule_stats_flush_interval_secs: None,
        rule_stats_dir: Some(rule_stats_dir),
    }
}

async fn create_account(
    built: &maild::runtime::BuiltMaild,
    email: &str,
    password: &str,
) -> Result<()> {
    let runtime = built.accounts_runtime();
    let hash = bcrypt::hash(password, 4).map_err(|e| anyhow!("bcrypt: {e}"))?;

    let mut m = BTreeMap::new();
    m.insert("email".into(), PropValue::String(email.into()));
    m.insert("password".into(), PropValue::String(hash));
    m.insert("name".into(), PropValue::String("E2E Test".into()));
    m.insert("quota".into(), PropValue::Int(0));
    m.insert("spam_enabled".into(), PropValue::Bool(false));
    m.insert("spam_threshold".into(), PropValue::Float(0.5));
    let value = PropValue::Object(m);

    let key = RecordKey::collection(maild::props::accounts::namespace_name(), email);
    let opts = SetOpts {
        expected_version: Some(Version::zero()),
        merge: MergeMode::Replace,
        actor: Actor::operator("e2e-test").expect("valid actor"),
        cause: Some("create test account".into()),
        ts_ms: 0,
    };
    runtime
        .set(key, value, opts)
        .await
        .map_err(|e| anyhow!("create_account: {e}"))?;
    Ok(())
}

fn auth_header(email: &str, password: &str) -> String {
    let raw = format!("{email}:{password}");
    let enc = base64::engine::general_purpose::STANDARD.encode(raw.as_bytes());
    format!("Basic {enc}")
}

async fn jmap_call(
    client: &reqwest::Client,
    base_url: &str,
    email: &str,
    password: &str,
    method: &str,
    args: Value,
) -> Result<Value> {
    let body = json!({
        "using": [
            "urn:ietf:params:jmap:core",
            "urn:ietf:params:jmap:mail",
        ],
        "methodCalls": [[method, args, "c0"]],
    });
    let resp = client
        .post(format!("{base_url}/jmap"))
        .header("Authorization", auth_header(email, password))
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .send()
        .await?;
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        return Err(anyhow!("JMAP {method} HTTP {status}: {text}"));
    }
    let v: Value =
        serde_json::from_str(&text).map_err(|e| anyhow!("JMAP {method} parse: {e} body={text}"))?;
    let calls = v["methodResponses"]
        .as_array()
        .ok_or_else(|| anyhow!("JMAP {method}: methodResponses missing: {v}"))?;
    let first = calls
        .first()
        .ok_or_else(|| anyhow!("JMAP {method}: methodResponses empty: {v}"))?;
    let arr = first
        .as_array()
        .ok_or_else(|| anyhow!("JMAP {method}: response not a triple: {first}"))?;
    let name = arr
        .first()
        .and_then(|n| n.as_str())
        .ok_or_else(|| anyhow!("JMAP {method}: missing method name in response: {first}"))?;
    if name == "error" {
        return Err(anyhow!("JMAP {method} returned error: {first}"));
    }
    Ok(arr[1].clone())
}

async fn resolve_inbox_and_state(
    client: &reqwest::Client,
    base_url: &str,
    email: &str,
    password: &str,
) -> Result<(String, String)> {
    let mbox = jmap_call(
        client,
        base_url,
        email,
        password,
        "Mailbox/get",
        json!({ "accountId": "1" }),
    )
    .await?;
    let list = mbox["list"]
        .as_array()
        .ok_or_else(|| anyhow!("Mailbox/get list missing: {mbox}"))?;
    let inbox = list
        .iter()
        .find(|m| m["role"].as_str() == Some("inbox"))
        .ok_or_else(|| anyhow!("no inbox role mailbox: {mbox}"))?;
    let inbox_id = inbox["id"]
        .as_str()
        .ok_or_else(|| anyhow!("inbox id not a string: {inbox}"))?
        .to_string();
    let state = email_state(client, base_url, email, password).await?;
    Ok((inbox_id, state))
}

async fn email_state(
    client: &reqwest::Client,
    base_url: &str,
    email: &str,
    password: &str,
) -> Result<String> {
    let q = jmap_call(
        client,
        base_url,
        email,
        password,
        "Email/query",
        json!({ "accountId": "1", "limit": 0 }),
    )
    .await?;
    Ok(q["queryState"]
        .as_str()
        .or_else(|| q["state"].as_str())
        .ok_or_else(|| anyhow!("Email/query state missing: {q}"))?
        .to_string())
}

async fn wait_for_email_id(
    client: &reqwest::Client,
    base_url: &str,
    email: &str,
    password: &str,
    inbox_id: &str,
    timeout: Duration,
    poll: Duration,
) -> Result<String> {
    let started = Instant::now();
    loop {
        let resp = jmap_call(
            client,
            base_url,
            email,
            password,
            "Email/query",
            json!({
                "accountId": "1",
                "filter": { "inMailbox": inbox_id },
                "limit": 10,
            }),
        )
        .await?;
        let ids = resp["ids"].as_array().cloned().unwrap_or_default();
        if let Some(first) = ids.first().and_then(|v| v.as_str()) {
            return Ok(first.to_string());
        }
        if started.elapsed() >= timeout {
            return Err(anyhow!(
                "Email/query did not surface inbox message within {:?}; last response: {}",
                timeout,
                resp,
            ));
        }
        tokio::time::sleep(poll).await;
    }
}

/// Minimal raw-SMTP inbound delivery. Returns when the server replies
/// `250` to the DATA terminator (`.<CRLF>`); `inbound::deliver` only
/// sends that line after `mailstore.create_email` has returned Ok, so
/// the caller can immediately ask JMAP about the message.
async fn mail_send_raw(
    addr: std::net::SocketAddr,
    from: &str,
    to: &str,
    subject: &str,
    body: &str,
) -> Result<()> {
    let stream = TcpStream::connect(addr).await?;
    let (rd, mut wr) = stream.into_split();
    let mut rd = BufReader::new(rd);

    expect_smtp_code(&mut rd, b"220").await?;
    wr.write_all(b"EHLO e2e.test\r\n").await?;
    // EHLO replies are multi-line (250-...\r\n then a final 250...\r\n).
    consume_smtp_multiline(&mut rd, b"250").await?;
    wr.write_all(format!("MAIL FROM:<{from}>\r\n").as_bytes())
        .await?;
    expect_smtp_code(&mut rd, b"250").await?;
    wr.write_all(format!("RCPT TO:<{to}>\r\n").as_bytes())
        .await?;
    expect_smtp_code(&mut rd, b"250").await?;
    wr.write_all(b"DATA\r\n").await?;
    expect_smtp_code(&mut rd, b"354").await?;
    let payload = format!(
        "From: <{from}>\r\nTo: <{to}>\r\nSubject: {subject}\r\nMessage-ID: <e2e-{ts}@e2e.test>\r\n\
         Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n\
         {body}\r\n.\r\n",
        ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0),
    );
    wr.write_all(payload.as_bytes()).await?;
    expect_smtp_code(&mut rd, b"250").await?;
    wr.write_all(b"QUIT\r\n").await?;
    let _ = expect_smtp_code(&mut rd, b"221").await;
    Ok(())
}

async fn expect_smtp_code<R: AsyncBufReadExt + Unpin>(rd: &mut R, code: &[u8]) -> Result<()> {
    let mut line = String::new();
    rd.read_line(&mut line).await?;
    if !line.as_bytes().starts_with(code) {
        return Err(anyhow!(
            "SMTP expected {} got {:?}",
            String::from_utf8_lossy(code),
            line
        ));
    }
    Ok(())
}

async fn consume_smtp_multiline<R: AsyncBufReadExt + Unpin>(rd: &mut R, code: &[u8]) -> Result<()> {
    loop {
        let mut line = String::new();
        rd.read_line(&mut line).await?;
        let bytes = line.as_bytes();
        if !bytes.starts_with(code) {
            return Err(anyhow!(
                "SMTP expected {} got {:?}",
                String::from_utf8_lossy(code),
                line
            ));
        }
        // SMTP multiline: `<code>-` means continuation, `<code> ` means final line.
        match bytes.get(code.len()) {
            Some(b' ') => return Ok(()),
            Some(b'-') => continue,
            _ => {
                return Err(anyhow!(
                    "SMTP malformed reply for {}: {:?}",
                    String::from_utf8_lossy(code),
                    line
                ));
            }
        }
    }
}
