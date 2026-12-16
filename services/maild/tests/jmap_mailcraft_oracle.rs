// SPDX-License-Identifier: MIT OR Apache-2.0
//! Independent client and wire-shape oracles. No listeners or deployment.

use std::{cell::RefCell, collections::BTreeMap, sync::atomic::AtomicBool};

use anyhow::{Result, anyhow};
use axum::{Router, body::Body, http::Request};
use mailcraft_jmap::{
    Connection, Credentials, HttpExchange, HttpRequest, HttpResponse, RequestKind, TransportError,
};
use mailcraft_jmap_types as wire;
use maild::mailstore::MailStore;
use maild::{
    config::Config,
    runtime::{RuntimeOpts, build_runtime},
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tower::ServiceExt;

const ALICE: &str = "alice@example.com";
const BOB: &str = "bob@example.com";
const PASSWORD: &str = "oracle-password";
const SESSION: &str = "https://mail.example.com/.well-known/jmap";
const ATTACHMENT: &[u8] = b"attachment bytes\n";

fn decode<T: DeserializeOwned>(value: &Value) -> T {
    serde_path_to_error::deserialize(value.clone()).unwrap_or_else(|error| {
        panic!(
            "{} field {}: {}",
            std::any::type_name::<T>(),
            error.path(),
            error.inner()
        )
    })
}

// Decode both envelopes and the object shapes exercised by the oracle.
fn shapes(kind: RequestKind, body: &[u8], request: Option<&Value>) {
    if !matches!(kind, RequestKind::Session | RequestKind::Api) {
        return;
    }
    let value: Value = serde_json::from_slice(body).expect("JMAP JSON response");
    if kind == RequestKind::Session {
        let session: wire::Session = decode(&value);
        assert_eq!(session.api_url, "https://mail.example.com/jmap");
        assert_eq!(
            session.download_url,
            "https://mail.example.com/jmap/download/{accountId}/{blobId}?name={name}&accept={type}"
        );
        assert_eq!(
            session.upload_url,
            "https://mail.example.com/jmap/upload/{accountId}"
        );
        assert_eq!(
            session.event_source_url,
            "https://mail.example.com/jmap/eventsource?types={types}&closeafter={closeafter}&ping={ping}"
        );
        return;
    }
    let _: wire::Response = decode(&value);
    for call in value["methodResponses"]
        .as_array()
        .expect("methodResponses")
    {
        let args = &call[1];
        match call[0].as_str().expect("method name") {
            "Mailbox/get" => {
                let _: wire::GetResponse<wire::Mailbox> = decode(args);
            }
            "Email/get" => {
                let _: wire::GetResponse<wire::Email> = decode(args);
            }
            "Email/query" => {
                let _: wire::QueryResponse = decode(args);
            }
            "ContactCard/query" => {
                let _: wire::QueryResponse = decode(args);
            }
            "AddressBook/get" | "ContactCard/get" => {
                let request = request.unwrap()["methodCalls"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|request| request[2] == call[2])
                    .unwrap();
                contact_shapes::get(call[0].as_str().unwrap(), args, &request[1]["properties"]);
            }
            "AddressBook/set" | "ContactCard/set" => {
                contact_shapes::set(call[0].as_str().unwrap(), args);
            }
            "AddressBook/changes" | "ContactCard/changes" => {
                let _: wire::ChangesResponse = decode(args);
            }
            "Identity/get" => {
                let _: wire::GetResponse<wire::Identity> = decode(args);
            }
            "Email/import" | "Email/set" => {
                let _: wire::SetResponse<wire::Email> = decode(args);
            }
            "EmailSubmission/set" => {
                let _: wire::SetResponse<wire::EmailSubmission> = decode(args);
            }
            "error" => {
                let _: wire::MethodError = decode(args);
            }
            method => panic!("no independent response decoder for {method}"),
        }
    }
}

struct RouterExchange {
    router: Router,
    emails: RefCell<Vec<wire::Email>>,
    calls: RefCell<Vec<Value>>,
}

impl HttpExchange for RouterExchange {
    async fn exchange(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
        let api_request = (request.kind() == RequestKind::Api)
            .then(|| serde_json::from_slice::<Value>(request.body()).unwrap());
        if let Some(value) = &api_request {
            self.calls
                .borrow_mut()
                .extend(value["methodCalls"].as_array().unwrap().iter().cloned());
        }
        let url: axum::http::Uri = request.url().parse().expect("client URL");
        let mut builder = Request::builder()
            .method(request.method().as_str())
            .uri(url.path_and_query().expect("path").as_str());
        for (name, value) in request.fields() {
            builder = builder.header(name, value);
        }
        let response = self
            .router
            .clone()
            .oneshot(builder.body(Body::from(request.body().to_vec())).unwrap())
            .await
            .expect("infallible router");
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, request.max_response_bytes())
            .await
            .map_err(|_| TransportError::BodyTooLarge)?;
        if parts.status.is_success() {
            shapes(request.kind(), &bytes, api_request.as_ref());
            if request.kind() == RequestKind::Api {
                let value: Value = serde_json::from_slice(&bytes).unwrap();
                for call in value["methodResponses"].as_array().unwrap() {
                    if call[0] == "Email/get" {
                        let got: wire::GetResponse<wire::Email> = decode(&call[1]);
                        self.emails.borrow_mut().extend(got.list);
                    }
                }
            }
        }
        let mut answer = HttpResponse::new(parts.status.as_u16(), bytes.to_vec());
        for name in HttpResponse::FIELDS_READ {
            if let Some(value) = parts.headers.get(name) {
                answer.set_field(name, value.to_str().unwrap());
            }
        }
        Ok(answer)
    }
}

fn messages() -> Vec<Vec<u8>> {
    let plain = |subject, from: &str| {
        format!(
        "From: {from}\r\nTo: Alice <{ALICE}>\r\nSubject: {subject}\r\nDate: Tue, 08 Dec 2026 12:00:00 +0000\r\nMessage-ID: <{subject}@example.com>\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nPreview for {subject}.\r\n"
    ).into_bytes()
    };
    vec![
        plain("unicode", "=?UTF-8?B?Wm/DqyBQYXJr?= <zoe@example.com>"),
        format!(concat!(
            "From: Zoe Park <zoe@example.com>\r\nTo: Alice <{0}>\r\nSubject: attachment\r\n",
            "List-Post: <mailto:list@example.com>\r\n",
            "MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=oracle\r\n\r\n",
            "--oracle\r\nContent-Type: multipart/alternative; boundary=alt\r\n\r\n",
            "--alt\r\nContent-Type: text/plain\r\n\r\nAttachment preview.\r\n",
            "--alt\r\nContent-Type: text/html\r\n\r\n<p>HTML preview.</p>\r\n--alt--\r\n",
            "--oracle\r\nContent-Type: application/octet-stream\r\n",
            "Content-Disposition: attachment; filename=sample.bin\r\n",
            "Content-Transfer-Encoding: base64\r\n\r\nYXR0YWNobWVudCBieXRlcwo=\r\n",
            "--oracle\r\nContent-Type: message/rfc822\r\n",
            "Content-Disposition: attachment; filename=forward.eml\r\n\r\n",
            "From: nested@example.com\r\nSubject: nested\r\n\r\nInside.\r\n--oracle--\r\n",
        ), ALICE).into_bytes(),
        // A broken Date and an invalid transfer encoding must not poison a sync.
        b"From: Zoe Park <zoe@example.com>\r\nSubject: malformed\r\nDate: broken\r\nContent-Type: text/plain\r\nContent-Transfer-Encoding: unknown\r\n\r\nMalformed preview.\r\n".to_vec(),
    ]
}

async fn sync<H: HttpExchange>(
    connection: &Connection<H>,
    email: &str,
    session: &str,
    sends: Value,
) -> Vec<Value> {
    let request = serde_json::from_value(json!({"account":1,"email":email,"session":session,
        "window":100,"listFolders":true,"scope":"all","sends":sends}))
    .expect("client sync request");
    let mut pieces = Vec::new();
    mailcraft_jmap::sync_mail(
        connection,
        &request,
        &AtomicBool::new(false),
        &mut |piece| {
            pieces.push(serde_json::to_value(piece).unwrap());
        },
    )
    .await;
    let last = pieces.last().expect("sync completion");
    assert_eq!(last["whole"], true, "sync completion: {last}");
    assert!(
        last["errors"]
            .as_array()
            .is_none_or(|errors| errors.is_empty()),
        "{last}"
    );
    pieces
}

fn assert_seeded(pieces: &[Value]) {
    let messages: Vec<&Value> = pieces
        .iter()
        .flat_map(|p| p["pages"].as_array().into_iter().flatten())
        .flat_map(|p| p["messages"].as_array().into_iter().flatten())
        .collect();
    assert_eq!(messages.len(), 3, "all seeds arrive once: {pieces:?}");
    for (subject, name) in [
        ("unicode", "Zoë Park"),
        ("attachment", "Zoe Park"),
        ("malformed", "Zoe Park"),
    ] {
        let message = messages
            .iter()
            .find(|m| m["subject"] == subject)
            .expect(subject);
        assert_eq!(message["from"]["name"], name, "{subject}: from.name");
        assert_eq!(
            message["from"]["email"], "zoe@example.com",
            "{subject}: from.email"
        );
        assert!(
            !message["preview"].as_str().unwrap_or_default().is_empty(),
            "{subject}: preview"
        );
    }
}

#[tokio::test]
async fn stand_in_session_and_sync_control() -> Result<()> {
    use mailcraft_jmap::standin::{SESSION, StandIn, TOKEN};
    let server = StandIn::new();
    server.with(|data| {
        let inbox = data.mailbox("Inbox", None, Some("inbox"));
        for raw in messages() {
            data.deliver(&inbox, &raw, &[], "2026-12-08T12:00:00Z");
        }
    });
    let connection = Connection::connect(server, SESSION, Credentials::bearer(TOKEN)?).await?;
    assert_seeded(&sync(&connection, ALICE, SESSION, json!([])).await);
    Ok(())
}

#[tokio::test]
async fn maild_session_sync_download_and_submission() -> Result<()> {
    let tmp = tempfile::TempDir::new()?;
    let cfg = Config {
        database_path: tmp.path().join("mail.db").display().to_string(),
        blob_dir: tmp.path().join("blobs").display().to_string(),
        mds_dir: tmp.path().join("mds").display().to_string(),
        spam_db_dir: Some(tmp.path().join("spam").display().to_string()),
        rule_stats_dir: Some(tmp.path().join("rules").display().to_string()),
        base_url: "https://mail.example.com".into(),
        hostname: "example.com".into(),
        smtp_inbound: None,
        spam_enabled: Some(false),
        ..Default::default()
    };
    let built = build_runtime(
        &cfg,
        RuntimeOpts {
            enable_bus: false,
            disable_outbound_delivery: true,
            ..Default::default()
        },
    )
    .await?;
    for email in [ALICE, BOB] {
        create_account(&built, email).await?;
    }
    let account = maild::db::account::get_by_email(&built.app_state.db.conn, ALICE)
        .await?
        .unwrap();
    let store = &built.app_state.mailstore;
    let inbox = store
        .list_mailboxes(account.id)?
        .into_iter()
        .find(|m| m.name == "INBOX" || m.name == "Inbox")
        .expect("Inbox");
    for (index, raw) in messages().iter().enumerate() {
        let parsed = mail_parser::MessageParser::default()
            .parse(raw)
            .expect("parse seed");
        let blob = store.put_blob(raw)?;
        store.create_email(
            account.id,
            inbox.id,
            blob,
            maild::mailstore::EmailEnvelope {
                from: "zoe@example.com".into(),
                to: vec![ALICE.into()],
                cc: vec![],
                bcc: vec![],
                reply_to: vec![],
                subject: parsed.subject().unwrap().into(),
                date: 1796731200,
                message_id: parsed.message_id().map(str::to_owned),
            },
            &[],
            mds::Flags(0),
            Default::default(),
            1796731200000 + index as i64,
        )?;
    }
    let http = RouterExchange {
        router: built.router.clone(),
        emails: RefCell::new(Vec::new()),
        calls: RefCell::new(Vec::new()),
    };
    let connection =
        Connection::connect(http, SESSION, Credentials::basic(ALICE, PASSWORD)?).await?;
    assert_seeded(&sync(&connection, ALICE, SESSION, json!([])).await);

    let client = connection.client();
    let account_id = client.account_id().as_str();
    let upload = client.upload_request("text/plain", Vec::new())?;
    assert_eq!(
        upload.url(),
        format!("https://mail.example.com/jmap/upload/{account_id}")
    );
    let event_source = client
        .event_source_request("Email", true, 30)?
        .expect("usable eventSourceUrl");
    assert_eq!(
        event_source.url(),
        "https://mail.example.com/jmap/eventsource?types=Email&closeafter=state&ping=30"
    );

    connection.http().emails.borrow_mut().clear();
    let mut request = mailcraft_jmap::ApiRequest::new();
    request
        .using(mailcraft_jmap::CAPABILITY_MAIL)
        .expect("mail capability");
    request
        .add_call(
            "Email/get",
            json!({
                "accountId": account_id,
            })
            .as_object()
            .unwrap()
            .clone(),
        )
        .expect("default Email/get call");
    client.call(connection.http(), &request).await?;
    let emails = connection.http().emails.take();
    let find = |subject| {
        emails
            .iter()
            .find(|e| e.subject.as_deref() == Some(subject))
            .expect("default Email/get seed")
    };
    let default = find("attachment");
    assert!(default.headers.is_none());
    assert!(default.body_structure.is_none());
    assert!(default.text_body.is_some());
    assert!(default.html_body.is_some());
    assert!(default.body_values.as_ref().unwrap().is_empty());
    assert!(!default.extra.contains_key("undecodable"));
    assert!(default.sent_at.is_none(), "missing Date");
    assert!(find("malformed").sent_at.is_none(), "invalid Date");

    let mut request = mailcraft_jmap::ApiRequest::new();
    request
        .using(mailcraft_jmap::CAPABILITY_MAIL)
        .expect("mail capability");
    request
        .add_call(
            "Email/get",
            json!({
                "accountId": account_id,
                "ids": [default.id.as_ref().unwrap()],
                "properties": [
                    "id", "blobId", "threadId", "mailboxIds", "keywords", "size", "receivedAt",
                    "messageId", "inReplyTo", "references", "sender", "from", "to", "cc", "bcc",
                    "replyTo", "subject", "sentAt", "hasAttachment", "preview", "headers",
                    "bodyStructure", "textBody", "htmlBody", "bodyValues", "attachments",
                    "header:List-Post:asURLs"
                ],
                "fetchTextBodyValues": true,
                "fetchHTMLBodyValues": true,
            })
            .as_object()
            .unwrap()
            .clone(),
        )
        .expect("MIME Email/get call");
    client.call(connection.http(), &request).await?;
    let emails = connection.http().emails.take();
    assert_eq!(emails.len(), 1);
    let email = &emails[0];
    let list_post: Vec<String> = decode(&email.extra["header:List-Post:asURLs"]);
    assert_eq!(list_post, ["mailto:list@example.com"]);
    let headers = email.headers.as_ref().expect("Email headers");
    assert_eq!(headers[2].name, "Subject");
    assert_eq!(headers[2].value, " attachment");
    let tree = email.body_structure.as_ref().expect("bodyStructure");
    assert_eq!(tree.kind.as_deref(), Some("multipart/mixed"));
    let children = tree.sub_parts.as_ref().expect("mixed parts");
    let alternatives = children[0].sub_parts.as_ref().expect("alternative parts");
    for (part, display, expected) in [
        (&alternatives[0], &email.text_body, "Attachment preview."),
        (&alternatives[1], &email.html_body, "<p>HTML preview.</p>"),
    ] {
        let display_part = &display.as_ref().expect("display parts")[0];
        assert_eq!(part.part_id, display_part.part_id);
        assert_eq!(part.blob_id, display_part.blob_id);
        let values = email.body_values.as_ref().expect("bodyValues");
        assert_eq!(
            values[part.part_id.as_ref().unwrap()].value.trim_end(),
            expected
        );
    }
    let embedded = &children[2];
    assert_eq!(embedded.kind.as_deref(), Some("message/rfc822"));
    assert!(embedded.sub_parts.is_none());
    let part = email
        .attachments
        .as_ref()
        .expect("attachments")
        .iter()
        .find(|part| part.name.as_deref() == Some("sample.bin"))
        .expect("attachment part");
    let blob = mailcraft_jmap::Id::new(part.blob_id.as_deref().expect("attachment blobId"))?;
    let bytes = connection
        .client()
        .download(
            connection.http(),
            &blob,
            "application/octet-stream",
            "sample.bin",
            Some(1024),
        )
        .await?;
    assert_eq!(bytes, ATTACHMENT, "expanded downloadUrl bytes");

    let sent = sync(
        &connection,
        ALICE,
        SESSION,
        json!([{"message":42,"mime":{
            "from":{"name":"Alice","email":ALICE},"to":[{"name":"Bob","email":BOB}],
            "subject":"client submission","messageId":"oracle-send@example.com","date":1796731200,
            "body":{"text":"Sent by the independent client."}
        }}]),
    )
    .await;
    assert!(
        sent.iter()
            .any(|p| p["sent"].as_array().is_some_and(|items| items
                .iter()
                .any(|s| s["message"] == 42 && s["outcome"] == "sent"))),
        "submission result: {sent:?}"
    );
    let recipient = Connection::connect(
        RouterExchange {
            router: built.router.clone(),
            emails: RefCell::new(Vec::new()),
            calls: RefCell::new(Vec::new()),
        },
        SESSION,
        Credentials::basic(BOB, PASSWORD)?,
    )
    .await?;
    let received = sync(&recipient, BOB, SESSION, json!([])).await;
    assert!(
        received
            .iter()
            .flat_map(|p| p["pages"].as_array().into_iter().flatten())
            .flat_map(|p| p["messages"].as_array().into_iter().flatten())
            .any(|m| m["subject"] == "client submission"),
        "recipient sync: {received:?}"
    );
    Ok(())
}

#[path = "support/mailcraft_contacts.rs"]
mod contacts;

#[path = "support/mailcraft_contact_shapes.rs"]
mod contact_shapes;

async fn create_account(built: &maild::runtime::BuiltMaild, email: &str) -> Result<()> {
    use props::{
        record::{Actor, RecordKey, Version},
        runtime::SetOpts,
        store::MergeMode,
        value::PropValue,
    };
    let value = PropValue::Object(BTreeMap::from([
        ("email".into(), PropValue::String(email.into())),
        (
            "password".into(),
            PropValue::String(bcrypt::hash(PASSWORD, 4)?),
        ),
        ("name".into(), PropValue::String("Oracle".into())),
        ("quota".into(), PropValue::Int(0)),
        ("spam_enabled".into(), PropValue::Bool(false)),
    ]));
    built
        .accounts_runtime()
        .set(
            RecordKey::collection(maild::props::accounts::namespace_name(), email),
            value,
            SetOpts {
                expected_version: Some(Version::zero()),
                merge: MergeMode::Replace,
                actor: Actor::operator("oracle")?,
                cause: Some("seed oracle".into()),
                ts_ms: 0,
            },
        )
        .await
        .map_err(|error| anyhow!("create_account: {error}"))?;
    Ok(())
}
