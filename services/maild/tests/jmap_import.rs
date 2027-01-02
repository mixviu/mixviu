// SPDX-License-Identifier: MIT OR Apache-2.0
//! RFC 8620/8621 contracts through the production authenticated HTTP router.
use maild::{
    config::Config,
    mailstore::MailStore,
    runtime::{BuiltMaild, RuntimeOpts, build_runtime},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

const MIME_LIMITS_CAPABILITY: &str = "https://mixviu.ai/jmap/mime-limits";

#[path = "support/carddav_contacts.rs"]
mod carddav_contacts;
#[path = "support/carddav_sync_bench.rs"]
mod carddav_sync_bench;
#[path = "support/contact_card_contract.rs"]
mod contact_card_contract;

struct Fixture {
    _dir: tempfile::TempDir,
    built: BuiltMaild,
    server: tokio::task::JoinHandle<()>,
    client: reqwest::Client,
    url: String,
    inbox: String,
    archive: String,
}

#[tokio::test]
async fn dav_route_challenges_bad_credentials() {
    let f = Fixture::new().await;
    let response = f
        .client
        .request(
            reqwest::Method::from_bytes(b"PROPFIND").unwrap(),
            format!("{}/dav/", f.url),
        )
        .basic_auth("alice@example.com", Some("wrong-password"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 401);
    assert_eq!(
        response.headers()["www-authenticate"],
        "Basic realm=\"maild\""
    );
    assert_eq!(
        response.headers()["dav"],
        "1, 3, calendar-access, addressbook"
    );
}

#[tokio::test]
async fn dav_report_rejects_future_sync_tokens_and_accepts_issued_states() {
    use maild::db::changelog::record;

    let f = Fixture::new().await;
    for (method, collection, object_type) in [
        ("Calendar/set", "calendars", "CalendarEvent"),
        ("AddressBook/set", "addressbooks", "ContactCard"),
    ] {
        let created = f
            .call(method, json!({"create":{"a":{"name":"Sync"}}}))
            .await;
        let id = created["created"]["a"]["id"].as_str().unwrap();
        let url = format!("{}/dav/{collection}/1/{id}/", f.url);
        let report = |token: String| {
            f.client
                .request(reqwest::Method::from_bytes(b"REPORT").unwrap(), &url)
                .basic_auth("alice@example.com", Some("password"))
                .body(format!(
                    r#"<D:sync-collection xmlns:D="DAV:"><D:sync-token>{token}</D:sync-token><D:sync-level>1</D:sync-level><D:prop><D:getetag/></D:prop></D:sync-collection>"#
                ))
                .send()
        };
        let conn = &f.built.app_state.db.conn;
        let object = uuid::Uuid::new_v4();
        let older = record(conn, 1, object_type, object, "created")
            .await
            .unwrap();
        let response = report(String::new()).await.unwrap();
        assert_eq!(response.status(), 207);
        assert!(response.text().await.unwrap().contains(&format!(
            "<D:sync-token>https://mix.invalid/ns/sync/{older}</D:sync-token>"
        )));

        let current = record(conn, 1, object_type, object, "updated")
            .await
            .unwrap();
        let future = current + 1;
        for token in [
            future.to_string(),
            format!("https://mixos.invalid/ns/sync/{future}"),
            format!("https://mix.invalid/ns/sync/{future}"),
        ] {
            let response = report(token).await.unwrap();
            assert_eq!(response.status(), 403);
            assert!(
                response
                    .text()
                    .await
                    .unwrap()
                    .contains(r#"<D:error xmlns:D="DAV:"><D:valid-sync-token/></D:error>"#)
            );
        }
        for token in [
            format!("https://mixos.invalid/ns/sync/{older}"),
            format!("https://mix.invalid/ns/sync/{current}"),
        ] {
            let response = report(token).await.unwrap();
            assert_eq!(response.status(), 207);
            assert!(response.text().await.unwrap().contains(&format!(
                "<D:sync-token>https://mix.invalid/ns/sync/{current}</D:sync-token>"
            )));
        }
    }
}

struct Events {
    response: reqwest::Response,
    buffer: String,
}

#[tokio::test]
async fn calendar_allowed_kinds_sync_and_read_over_jmap() {
    let f = Fixture::new().await;
    let calendars = f
        .call(
            "Calendar/set",
            json!({"create":{
                "legacy":{"name":"Existing events"},
                "mixed":{"name":"Items","allowedKinds":["event","todo","note"]}
            }}),
        )
        .await;
    let legacy = calendars["created"]["legacy"]["id"].as_str().unwrap();
    let mixed = calendars["created"]["mixed"]["id"].as_str().unwrap();
    let request = |method: &str, calendar: &str, path: &str| {
        f.client
            .request(
                reqwest::Method::from_bytes(method.as_bytes()).unwrap(),
                format!("{}/dav/calendars/1/{calendar}/{path}", f.url),
            )
            .basic_auth("alice@example.com", Some("password"))
    };
    for (calendar, accepts_todos) in [(legacy, false), (mixed, true)] {
        let props = request("PROPFIND", calendar, "")
            .header("Depth", "0")
            .send()
            .await
            .unwrap();
        assert_eq!(props.status(), 207);
        let props = props.text().await.unwrap();
        assert!(props.contains(r#"<C:comp name="VEVENT"/>"#));
        assert_eq!(props.contains(r#"<C:comp name="VTODO"/>"#), accepts_todos);
        assert_eq!(
            props.contains(r#"<C:comp name="VJOURNAL"/>"#),
            accepts_todos
        );
    }
    for (component, kind, extra) in [
        (
            "VTODO",
            "todo",
            "DUE;VALUE=DATE:20270104\r\nCOMPLETED:20270104T100000Z\r\n",
        ),
        ("VJOURNAL", "note", "DTSTART;VALUE=DATE:20270104\r\n"),
    ] {
        let path = format!("{kind}.ics");
        let raw = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:{component}\r\nUID:{kind}\r\nDTSTAMP:20261229T100000Z\r\nSUMMARY:Test\r\n{extra}END:{component}\r\nEND:VCALENDAR\r\n"
        );
        let denied = request("PUT", legacy, &path)
            .body(raw.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), 403);
        let put = request("PUT", mixed, &path)
            .body(raw.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(put.status(), 201);
        let get = request("GET", mixed, &path).send().await.unwrap();
        assert_eq!(get.status(), 200);
        assert_eq!(get.text().await.unwrap(), raw);
    }
    let sync = request("REPORT", mixed, "").body(r#"<D:sync-collection xmlns:D="DAV:"><D:sync-token/><D:sync-level>1</D:sync-level><D:prop><D:getetag/></D:prop></D:sync-collection>"#).send().await.unwrap();
    assert_eq!(sync.status(), 207);
    let sync = sync.text().await.unwrap();
    assert!(sync.contains("/todo.ics") && sync.contains("/note.ics"));
    let report = request("REPORT", mixed, "").body(r#"<C:calendar-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><C:calendar-data/></D:prop><C:filter><C:comp-filter name="VCALENDAR"><C:comp-filter name="VTODO"/></C:comp-filter></C:filter></C:calendar-query>"#).send().await.unwrap();
    assert_eq!(report.status(), 207);
    let report = report.text().await.unwrap();
    assert!(report.contains("/todo.ics") && !report.contains("/note.ics"));
    let events = f.call("CalendarEvent/get", json!({})).await;
    let list = events["list"].as_array().unwrap();
    let todo = list.iter().find(|item| item["kind"] == "todo").unwrap();
    assert_eq!(todo["item"]["due"]["date"], "2027-01-04");
    assert_eq!(todo["item"]["done"]["local"], "2027-01-04T10:00:00");
    assert!(list.iter().any(|item| item["kind"] == "note"));
}

#[tokio::test]
async fn calendar_limits_apply_to_dav_and_jmap() {
    use davproto::ical::{
        MAX_ALARMS, MAX_COMPONENTS, MAX_GUESTS, MAX_ITEM_BYTES, MAX_RECURRENCE_DATES, RAW_ICAL_KEY,
    };

    let f = Fixture::new().await;
    let calendars = f
        .call(
            "Calendar/set",
            json!({"create":{"limit":{"name":"Limits"}}}),
        )
        .await;
    let id = calendars["created"]["limit"]["id"].as_str().unwrap();
    let url = format!("{}/dav/calendars/1/{id}/limits.ics", f.url);
    let valid = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:limits\r\nDTSTART:20270101T100000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let put = |raw: String| {
        f.client
            .put(&url)
            .basic_auth("alice@example.com", Some("password"))
            .body(raw)
            .send()
    };
    assert_eq!(put(valid.to_owned()).await.unwrap().status(), 201);
    let mut stored = valid.to_owned();
    for (name, expected_dav_status, property) in [
        (
            "size",
            413,
            format!("DESCRIPTION:{}\r\n", "x".repeat(MAX_ITEM_BYTES)),
        ),
        (
            "guest",
            204,
            "ATTENDEE:mailto:guest@example.org\r\n".repeat(MAX_GUESTS + 1),
        ),
        (
            "alarm",
            413,
            "BEGIN:VALARM\r\nACTION:DISPLAY\r\nEND:VALARM\r\n".repeat(MAX_ALARMS + 1),
        ),
        (
            "component",
            413,
            "BEGIN:X-OTHER\r\nEND:X-OTHER\r\n".repeat(MAX_COMPONENTS),
        ),
        (
            "recurrence date",
            413,
            format!(
                "RDATE:{}20270102T100000Z\r\n",
                "20270102T100000Z,".repeat(MAX_RECURRENCE_DATES)
            ),
        ),
    ] {
        let raw = valid.replace("END:VEVENT", &format!("{property}END:VEVENT"));
        assert_eq!(
            put(raw.clone()).await.unwrap().status(),
            expected_dav_status,
            "{name}"
        );
        if expected_dav_status == 204 {
            stored.clone_from(&raw);
        }
        let result = f
            .call(
                "CalendarEvent/set",
                json!({"create":{"bad":{
                    "calendarId":id, "uid":"limits", RAW_ICAL_KEY:raw,
                }}}),
            )
            .await;
        assert_eq!(result["notCreated"]["bad"]["type"], "tooLarge", "{result}");
        assert!(
            result["notCreated"]["bad"]["description"]
                .as_str()
                .unwrap()
                .contains(name)
        );
    }
    let get = f
        .client
        .get(&url)
        .basic_auth("alice@example.com", Some("password"))
        .send()
        .await
        .unwrap();
    assert_eq!(get.text().await.unwrap(), stored);
}

#[tokio::test]
async fn eventsource_ninth_stream_returns_jmap_limit_problem() {
    let f = Fixture::new().await;
    let mut streams = Vec::new();
    for _ in 0..8 {
        streams.push(f.events("types=*&ping=0").await);
    }
    let response = f
        .client
        .get(format!("{}/jmap/eventsource?types=*&ping=0", f.url))
        .basic_auth("alice@example.com", Some("password"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 429);
    assert_eq!(
        response.headers()["content-type"],
        "application/problem+json"
    );
    let problem: Value = response.json().await.unwrap();
    assert_eq!(problem["type"], "urn:ietf:params:jmap:error:limit");
    assert_eq!(problem["limit"], "streams");
    assert_eq!(streams.len(), 8);
}
impl Events {
    async fn next(&mut self) -> Option<(String, Value)> {
        loop {
            if let Some(end) = self.buffer.find("\n\n") {
                let event = self.buffer[..end].to_owned();
                self.buffer.drain(..end + 2);
                let kind = event
                    .lines()
                    .find_map(|l| l.strip_prefix("event: "))
                    .unwrap()
                    .to_owned();
                let data = event
                    .lines()
                    .find_map(|l| l.strip_prefix("data: "))
                    .unwrap();
                if kind == "state" {
                    assert!(event.lines().any(|l| l.starts_with("id: ")));
                }
                return Some((kind, serde_json::from_str(data).unwrap()));
            }
            let chunk = self.response.chunk().await.unwrap()?;
            self.buffer.push_str(std::str::from_utf8(&chunk).unwrap());
        }
    }
    async fn state(&mut self) -> Value {
        let (kind, value) = tokio::time::timeout(Duration::from_secs(5), self.next())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(kind, "state");
        value["changed"]["1"].clone()
    }
    async fn quiet(&mut self) {
        assert!(
            tokio::time::timeout(Duration::from_millis(550), self.next())
                .await
                .is_err()
        );
    }
}
impl Fixture {
    async fn events(&self, query: &str) -> Events {
        let response = reqwest::Client::new()
            .get(format!("{}/jmap/eventsource?{query}", self.url))
            .basic_auth("alice@example.com", Some("password"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        Events {
            response,
            buffer: String::new(),
        }
    }
    async fn smtp_delivery(&self) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let socket = tokio::net::TcpStream::connect(self.built.smtp_handle.inbound_addrs[0])
            .await
            .unwrap();
        let mut io = BufReader::new(socket);
        async fn reply(io: &mut BufReader<tokio::net::TcpStream>, code: &str) {
            loop {
                let mut line = String::new();
                assert!(io.read_line(&mut line).await.unwrap() > 0);
                assert!(line.starts_with(code), "{line}");
                if line.as_bytes()[3] == b' ' {
                    break;
                }
            }
        }
        reply(&mut io, "220").await;
        for (command, code) in [
            ("EHLO example.org\r\n", "250"),
            ("MAIL FROM:<sender@example.org>\r\n", "250"),
            ("RCPT TO:<alice@example.com>\r\n", "250"),
            ("DATA\r\n", "354"),
            (
                "From: sender@example.org\r\nTo: alice@example.com\r\nSubject: push\r\nMessage-ID: <push@example.org>\r\n\r\nBody\r\n.\r\n",
                "250",
            ),
        ] {
            io.get_mut().write_all(command.as_bytes()).await.unwrap();
            tokio::time::timeout(Duration::from_secs(30), reply(&mut io, code))
                .await
                .unwrap();
        }
    }
}

#[tokio::test]
async fn push_smtp_imap_jmap_states_and_no_duplicates() {
    let f = Fixture::new().await;
    let mut events = f.events("types=*&ping=0").await;
    f.smtp_delivery().await;
    let delivered = events.state().await;
    let emails = f.call("Email/get", json!({})).await;
    let mailboxes = f.call("Mailbox/get", json!({})).await;
    assert_eq!(delivered["Email"], emails["state"]);
    assert_eq!(delivered["EmailDelivery"], emails["state"]);
    assert_eq!(delivered["Mailbox"], mailboxes["state"]);
    let inbox = mailboxes["list"]
        .as_array()
        .unwrap()
        .iter()
        .find(|mailbox| mailbox["id"] == f.inbox)
        .unwrap();
    assert_eq!(inbox["unreadEmails"], 1);
    assert!(delivered.get("Thread").is_none());
    events.quiet().await;
    let id = emails["list"][0]["id"].as_str().unwrap();
    // The exact per-mailbox store operation used by IMAP STORE.
    f.built
        .app_state
        .mailstore
        .set_keywords_in_mailbox(
            1,
            mds::ItemId(id.parse().unwrap()),
            mds::ContainerId(f.inbox.parse().unwrap()),
            mds::Flags(mds::Flags::SEEN),
            mds::Tags::default(),
        )
        .unwrap();
    let flags = events.state().await;
    assert!(flags.get("EmailDelivery").is_none());
    assert!(flags.get("Thread").is_none());
    let seen_mailboxes = f.call("Mailbox/get", json!({"ids": [&f.inbox]})).await;
    assert_eq!(seen_mailboxes["list"][0]["unreadEmails"], 0);
    assert_ne!(seen_mailboxes["state"], mailboxes["state"]);
    assert_eq!(flags["Mailbox"], seen_mailboxes["state"]);
    assert_eq!(
        flags["Email"],
        f.call("Email/get", json!({})).await["state"]
    );
    f.call(
        "Email/set",
        json!({"update": {id: {"keywords": {"$flagged":true}}}}),
    )
    .await;
    let changed = events.state().await;
    assert!(changed.get("EmailDelivery").is_none());
    events.quiet().await;
}

#[tokio::test]
async fn push_imap_wire_append_copy_move_expunge() {
    use rustls::pki_types::pem::PemObject;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let f = Fixture::configured(true).await;
    let mut roots = rustls::RootCertStore::empty();
    let pem = std::fs::read(f._dir.path().join("cert.pem")).unwrap();
    for cert in rustls::pki_types::CertificateDer::pem_slice_iter(&pem) {
        roots.add(cert.unwrap()).unwrap();
    }
    let config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config));
    let tcp = tokio::net::TcpStream::connect(f.built.imap_handle.imaps_addrs[0])
        .await
        .unwrap();
    let tls = connector
        .connect(
            rustls::pki_types::ServerName::try_from("localhost").unwrap(),
            tcp,
        )
        .await
        .unwrap();
    let mut io = BufReader::new(tls);
    async fn line<R: tokio::io::AsyncRead + Unpin>(io: &mut BufReader<R>) -> String {
        let mut line = String::new();
        assert!(
            tokio::time::timeout(Duration::from_secs(5), io.read_line(&mut line))
                .await
                .unwrap()
                .unwrap()
                > 0
        );
        line
    }
    async fn command<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
        io: &mut BufReader<S>,
        command: &str,
    ) {
        io.get_mut()
            .write_all(format!("a {command}\r\n").as_bytes())
            .await
            .unwrap();
        loop {
            let response = line(io).await;
            if response.starts_with("a ") {
                assert!(response.starts_with("a OK"), "{command}: {response}");
                break;
            }
        }
    }
    assert!(line(&mut io).await.starts_with("* OK"));
    command(&mut io, "LOGIN alice@example.com password").await;
    command(&mut io, "CREATE Moved").await;
    command(&mut io, "SELECT INBOX").await;
    let mut events = f.events("types=*&ping=0").await;
    let body = "Authentication-Results: localhost; auth=pass smtp.auth=sender@example.org\r\nFrom: sender@example.org\r\nTo: alice@example.com\r\nSubject: wire push\r\n\r\nBody\r\n";
    io.get_mut()
        .write_all(format!("a APPEND INBOX {{{}}}\r\n", body.len()).as_bytes())
        .await
        .unwrap();
    assert!(line(&mut io).await.starts_with('+'));
    io.get_mut()
        .write_all(format!("{body}\r\n").as_bytes())
        .await
        .unwrap();
    loop {
        let response = line(&mut io).await;
        if response.starts_with("a ") {
            assert!(response.starts_with("a OK"), "{response}");
            break;
        }
    }
    let changed = events.state().await;
    assert_eq!(
        changed["EmailDelivery"],
        f.call("Email/get", json!({})).await["state"]
    );
    assert_eq!(changed["Email"], changed["EmailDelivery"]);
    events.quiet().await;
    let appended = f
        .call("Email/get", json!({"properties":[VERIFIED_FROM]}))
        .await;
    assert_eq!(appended["list"][0].get(VERIFIED_FROM), Some(&Value::Null));
    // COPY preserves item identity; MOVE needs a destination that does not
    // already contain that item, so exercise the two commits separately.
    for cmd in ["COPY 1 Archive", "MOVE 1 Moved"] {
        command(&mut io, cmd).await;
        let changed = events.state().await;
        assert!(changed.get("EmailDelivery").is_none(), "{cmd}");
        assert_eq!(
            changed["Email"],
            f.call("Email/get", json!({})).await["state"]
        );
        assert_eq!(
            changed["Mailbox"],
            f.call("Mailbox/get", json!({})).await["state"]
        );
        events.quiet().await;
    }
    command(&mut io, "SELECT Archive").await;
    command(&mut io, "STORE 1 +FLAGS (\\Deleted)").await;
    let changed = events.state().await;
    assert!(changed.get("EmailDelivery").is_none());
    events.quiet().await;
    command(&mut io, "EXPUNGE").await;
    let changed = events.state().await;
    assert!(changed.get("EmailDelivery").is_none());
    assert_eq!(
        changed["Email"],
        f.call("Email/get", json!({})).await["state"]
    );
    assert_eq!(
        changed["Mailbox"],
        f.call("Mailbox/get", json!({})).await["state"]
    );
    events.quiet().await;
    command(&mut io, "LOGOUT").await;
    f.built.imap_handle.shutdown().await;
}

#[tokio::test]
async fn push_email_import_has_one_delivery_event() {
    let f = Fixture::new().await;
    let mut events = f.events("types=*&ping=0").await;
    let imported = f.import("push-import").await;
    let created = &imported["created"]["a"];
    assert!(created["id"].is_string());
    assert_ne!(imported["oldState"], imported["newState"]);
    let changed = events.state().await;
    let email_state = f.call("Email/get", json!({})).await["state"].clone();
    assert_eq!(changed["Email"], imported["newState"]);
    assert_eq!(changed["Email"], email_state);
    assert_eq!(changed["EmailDelivery"], email_state);
    assert!(changed.get("Thread").is_none());

    let threads = f
        .call("Thread/get", json!({"ids": [created["threadId"]]}))
        .await;
    assert_eq!(threads["list"][0]["emailIds"], json!([created["id"]]));
    events.quiet().await;
}

#[tokio::test]
async fn push_calendar_set_has_one_legacy_event() {
    let f = Fixture::new().await;
    let mut events = f.events("types=*&ping=0").await;
    let created = f
        .call(
            "Calendar/set",
            json!({"create": {"calendar": {"name": "Push calendar"}}}),
        )
        .await;
    assert!(created["created"]["calendar"]["id"].is_string());
    assert_ne!(created["oldState"], created["newState"]);
    let state = f.call("Calendar/get", json!({})).await["state"].clone();
    assert_eq!(state, created["newState"]);
    assert_eq!(events.state().await, json!({"Calendar": state}));
    events.quiet().await;
}

#[tokio::test]
async fn push_burst_filter_close_and_account_isolation() {
    let f = Fixture::new().await;
    let mut events = f.events("types=*&ping=0").await;
    let blob = f.upload("burst").await;
    let mut notifications = f.built.app_state.state_tx.subscribe(1).unwrap();
    // Hold the burst inside one coalescing window regardless of CBC speed.
    // A runnable task prevents paused time auto-advancing during HTTP I/O.
    tokio::time::pause();
    let hold_clock = tokio::spawn(async {
        loop {
            tokio::task::yield_now().await;
        }
    });
    let mut sent = 0;
    for _ in 0..100 {
        let result = f
            .call(
                "Email/set",
                json!({"create": {"one": {
                    "blobId": blob, "mailboxIds": {&f.inbox:true}
                }}}),
            )
            .await;
        assert_eq!(result["created"].as_object().unwrap().len(), 1);
        let change = notifications
            .try_recv()
            .expect("one store notification per commit");
        assert_eq!(change.account_id, 1);
        assert!(change.changed.contains_key("Email"));
        sent += 1;
        assert!(matches!(
            notifications.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
    }
    hold_clock.abort();
    tokio::time::resume();
    assert_eq!(sent, 100);
    let mut count = 0;
    while let Ok(Some((kind, _))) =
        tokio::time::timeout(Duration::from_millis(600), events.next()).await
    {
        assert_eq!(kind, "state");
        count += 1;
    }
    eprintln!("PUSH_BURST commits=100 notifications={sent} events={count}");
    assert!((1..=2).contains(&count));

    let mut filtered = f
        .events("types=Mailbox,Unknown&ping=0&closeafter=state")
        .await;
    // Email-only changes must not leak through a Mailbox subscription.
    let tx = &f.built.app_state.state_tx;
    let send = |account, kind: &str| {
        tx.send(maild::jmap::StateChange::single(
            account,
            kind.into(),
            "test".into(),
        ))
        .unwrap();
    };
    send(2, "Mailbox");
    send(1, "Unknown");
    send(1, "Email");
    filtered.quiet().await;
    let created = f
        .call(
            "Mailbox/set",
            json!({"create":{"push":{"name":"Push folder"}}}),
        )
        .await;
    let value = filtered.state().await;
    assert_eq!(value, json!({"Mailbox":created["newState"]}));
    assert!(filtered.next().await.is_none());
}

#[tokio::test]
async fn push_dav_put_has_one_contact_event() {
    let f = Fixture::new().await;
    let books = f.call("AddressBook/get", json!({})).await;
    let book = books["list"][0]["id"].as_str().unwrap();
    let mut events = f.events("types=ContactCard&ping=0").await;
    f.client
        .put(format!("{}/dav/addressbooks/1/{book}/push.vcf", f.url))
        .basic_auth("alice@example.com", Some("password"))
        .header("Content-Type", "text/vcard")
        .body("BEGIN:VCARD\r\nVERSION:3.0\r\nUID:push\r\nFN:Push Test\r\nEND:VCARD\r\n")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let changed = events.state().await;
    assert_eq!(
        changed["ContactCard"],
        f.call("ContactCard/get", json!({})).await["state"]
    );
    assert_eq!(changed.as_object().unwrap().len(), 1);
    events.quiet().await;
}

#[tokio::test]
async fn chat_off_omits_the_session_capability() {
    let f = Fixture::new().await;
    let session = || async {
        f.client
            .get(format!("{}/.well-known/jmap", f.url))
            .basic_auth("alice@example.com", Some("password"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    let capability = "https://mixviu.ai/jmap/chat";
    let before = session().await;
    assert!(before["capabilities"][capability].is_object());
    f.built
        .app_state
        .db
        .conn
        .lock()
        .unwrap()
        .execute("UPDATE accounts SET chat=0 WHERE id=1", [])
        .unwrap();
    let after = session().await;
    assert!(
        !after["capabilities"]
            .as_object()
            .unwrap()
            .contains_key(capability)
    );
    assert!(
        !after["accounts"]["1"]["accountCapabilities"]
            .as_object()
            .unwrap()
            .contains_key(capability)
    );
    assert_ne!(before["state"], after["state"]);
}

#[tokio::test]
async fn chat_setting_takes_effect_on_the_next_authenticated_request() {
    use props::{Actor, MergeMode, RecordKey, SetOpts};

    let f = Fixture::new().await;
    let capability = "https://mixviu.ai/jmap/chat";
    let send = || async {
        f.request_with_capability(
            json!([["Email/set",{"accountId":"1","create":{"a":{(capability):{
                "to":"bob@example.com","lineId":uuid::Uuid::new_v4(),"text":"hello"
            }}}},"a"]]),
            Some(capability),
        )
        .await["methodResponses"][0][1]
            .clone()
    };
    let first = send().await;
    assert_eq!(first["created"]["a"]["state"], "delivered", "{first}");
    let runtime = f.built.accounts_runtime();
    let key = RecordKey::collection(maild::props::accounts::namespace_name(), "bob@example.com");
    let prior = runtime.store().get(&key).await.unwrap().value;
    runtime
        .set(
            key,
            serde_json::from_value(json!({"chat":false})).unwrap(),
            SetOpts {
                expected_version: Some(prior.version),
                merge: MergeMode::Patch,
                actor: Actor::operator("jmap-test").unwrap(),
                cause: None,
                ts_ms: 0,
            },
        )
        .await
        .unwrap();
    let after = send().await;
    assert_eq!(
        after["notCreated"]["a"]["type"], "forbiddenToSend",
        "{after}"
    );
    assert_eq!(after["notCreated"]["a"]["reason"]["code"], "chatDisabled");
}

#[tokio::test]
async fn session_and_download_contract() {
    let f = Fixture::new().await;
    let session = || {
        f.client
            .get(format!("{}/.well-known/jmap", f.url))
            .basic_auth("alice@example.com", Some("password"))
    };
    let s: Value = session()
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    for key in [
        "capabilities",
        "accounts",
        "primaryAccounts",
        "username",
        "apiUrl",
        "downloadUrl",
        "uploadUrl",
        "eventSourceUrl",
        "state",
    ] {
        assert!(!s[key].is_null(), "{key}");
    }
    assert_eq!(s["username"], "alice@example.com");
    let account = &s["accounts"]["1"];
    assert_eq!(account["name"], s["username"]);
    assert_eq!(account["isPersonal"], true);
    assert_eq!(account["isReadOnly"], false);
    let core = &s["capabilities"]["urn:ietf:params:jmap:core"];
    for key in [
        "maxSizeUpload",
        "maxConcurrentUpload",
        "maxSizeRequest",
        "maxConcurrentRequests",
        "maxCallsInRequest",
        "maxObjectsInGet",
        "maxObjectsInSet",
    ] {
        assert!(core[key].as_u64().unwrap() > 0, "{key}");
    }
    assert_eq!(core["collationAlgorithms"], json!([]));
    let caps = &account["accountCapabilities"];
    let mail = &caps["urn:ietf:params:jmap:mail"];
    for key in [
        "maxMailboxesPerEmail",
        "maxMailboxDepth",
        "maxSizeMailboxName",
        "maxSizeAttachmentsPerEmail",
        "emailQuerySortOptions",
        "mayCreateTopLevelMailbox",
    ] {
        assert!(mail.as_object().unwrap().contains_key(key), "{key}");
    }
    assert_eq!(
        mail["emailQuerySortOptions"],
        json!(["receivedAt", "subject", "from"])
    );
    let submission = &caps["urn:ietf:params:jmap:submission"];
    assert_eq!(submission["maxDelayedSend"], 31_536_000);
    let future = &submission["submissionExtensions"]["FUTURERELEASE"];
    assert_eq!(future[0], "31536000");
    assert!(future[1].as_str().unwrap().ends_with('Z'));
    for level in [&s["capabilities"], caps] {
        assert!(level.get("urn:ietf:params:jmap:calendars").is_none());
    }
    let pim = "https://mixviu.ai/jmap/pim";
    assert_eq!(s["capabilities"][pim], json!({}));
    assert_eq!(caps[pim]["maxSizeContactCard"], 2 * 1024 * 1024);
    assert_eq!(caps[pim]["maxSizeContactMedia"], 1024 * 1024);
    assert_eq!(s["capabilities"][MIME_LIMITS_CAPABILITY], json!({}));
    assert_eq!(caps[MIME_LIMITS_CAPABILITY], json!({}));
    let contacts = "urn:ietf:params:jmap:contacts";
    assert_eq!(s["capabilities"][contacts], json!({}));
    assert_eq!(
        caps[contacts],
        json!({"maxAddressBooksPerCard": 1, "mayCreateAddressBook": true})
    );
    assert_eq!(s["primaryAccounts"][contacts], "1");
    assert!(
        s["downloadUrl"]
            .as_str()
            .unwrap()
            .ends_with("/jmap/download/{accountId}/{blobId}?name={name}&accept={type}")
    );
    assert!(
        s["eventSourceUrl"]
            .as_str()
            .unwrap()
            .ends_with("?types={types}&closeafter={closeafter}&ping={ping}")
    );
    let using: Vec<_> = s["capabilities"].as_object().unwrap().keys().collect();
    let response: Value = f
        .client
        .post(format!("{}/jmap", f.url))
        .basic_auth("alice@example.com", Some("password"))
        .json(&json!({"using":using,"methodCalls":[["Contact/get",{"accountId":"1"},"a"]]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response["methodResponses"][0][0], "Contact/get");
    assert_eq!(response["sessionState"], s["state"]);
    let blob = f.upload("download").await;
    let request = |path: String| {
        f.client
            .get(format!("{}{path}", f.url))
            .basic_auth("alice@example.com", Some("password"))
    };
    let old = request(format!("/jmap/blob/{blob}")).send().await.unwrap();
    assert_eq!(old.status(), 200);
    assert_eq!(old.headers()["content-type"], "application/octet-stream");
    let bytes = old.bytes().await.unwrap();
    let new = request(format!("/jmap/download/1/{blob}"))
        .query(&[
            ("name", "café.txt"),
            ("accept", "text/plain; charset=utf-8"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(new.status(), 200);
    assert_eq!(new.headers()["content-type"], "text/plain; charset=utf-8");
    assert_eq!(
        new.headers()["content-disposition"],
        "attachment; filename*=UTF-8''caf%C3%A9.txt"
    );
    assert_eq!(new.headers()["x-content-type-options"], "nosniff");
    assert_eq!(new.headers()["content-security-policy"], "sandbox");
    assert_eq!(new.bytes().await.unwrap(), bytes);
    let imported = f
        .call(
            "Email/import",
            json!({"emails":{"a":{"blobId":blob,"mailboxIds":{&f.inbox:true}}}}),
        )
        .await;
    let got = f
        .call(
            "Email/get",
            json!({"ids":[imported["created"]["a"]["id"]],"properties":["blobId"]}),
        )
        .await;
    let hash = got["list"][0]["blobId"].as_str().unwrap();
    for id in [blob.as_str(), hash] {
        let html = request(format!("/jmap/download/1/{id}?accept=text%2Fhtml"))
            .send()
            .await
            .unwrap();
        assert_eq!(html.status(), 200);
        assert_eq!(html.headers()["content-type"], "text/html");
        assert_eq!(html.headers()["x-content-type-options"], "nosniff");
        assert_eq!(html.headers()["content-security-policy"], "sandbox");
        assert!(
            html.headers()["content-disposition"]
                .to_str()
                .unwrap()
                .starts_with("attachment;")
        );
    }
    for (accept, expected) in [
        ("invalid", "application/octet-stream"),
        ("text%2Fplain%20", "text/plain"),
        ("text%2Fplain%09", "text/plain"),
    ] {
        let response = request(format!("/jmap/download/1/{blob}?accept={accept}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["content-type"], expected);
    }
    let foreign = request(format!("/jmap/download/2/{blob}"))
        .send()
        .await
        .unwrap();
    let unknown = request(format!("/jmap/download/1/{}", uuid::Uuid::nil()))
        .send()
        .await
        .unwrap();
    assert_eq!(foreign.status(), 404);
    assert_eq!(foreign.status(), unknown.status());
    assert_eq!(foreign.text().await.unwrap(), unknown.text().await.unwrap());
    for id in [blob.as_str(), hash] {
        for path in [format!("/jmap/blob/{id}"), format!("/jmap/download/2/{id}")] {
            let bob = f
                .client
                .get(format!("{}{path}", f.url))
                .basic_auth("bob@example.com", Some("password"))
                .send()
                .await
                .unwrap();
            assert_eq!(bob.status(), 404, "{path}");
            assert_eq!(bob.text().await.unwrap(), "blob not found");
        }
    }
    f.import("state-stability").await;
    let after: Value = session().send().await.unwrap().json().await.unwrap();
    assert_eq!(s["state"], after["state"]);
}

#[tokio::test]
async fn legacy_using_and_eventsource_ping_contract() {
    let f = Fixture::new().await;
    let response: Value = f.client.post(format!("{}/jmap", f.url))
        .basic_auth("alice@example.com", Some("password"))
        .json(&json!({"using":["urn:ietf:params:jmap:core","urn:ietf:params:jmap:mail","urn:ietf:params:jmap:contacts","urn:ietf:params:jmap:calendars"],"methodCalls":[["Mailbox/get",{"accountId":"1"},"a"]]}))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(response["methodResponses"][0][0], "Mailbox/get");
    assert!(!response["sessionState"].as_str().unwrap().is_empty());
    for ping in ["0", "", "1"] {
        let mut response = f
            .client
            .get(format!(
                "{}/jmap/eventsource?types=*&closeafter=state&ping={ping}",
                f.url
            ))
            .basic_auth("alice@example.com", Some("password"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200, "ping={ping}");
        let chunk = tokio::time::timeout(Duration::from_millis(1300), response.chunk()).await;
        // Push clamps positive intervals to 30 seconds. Its paused-clock
        // test checks the effective interval and the named event.
        assert!(chunk.is_err(), "ping={ping} must not ping after one second");
    }
}

#[tokio::test]
async fn mailbox_names_enforce_advertised_octet_limit() {
    let f = Fixture::new().await;
    let boundary = format!("{}a", "é".repeat(127));
    let long = "é".repeat(128);
    let created = f
        .call(
            "Mailbox/set",
            json!({"create":{"ok":{"name":boundary},"long":{"name":long}}}),
        )
        .await;
    let id = created["created"]["ok"]["id"]
        .as_str()
        .expect("255-octet name accepted");
    assert_eq!(created["notCreated"]["long"]["type"], "invalidProperties");
    let update = f
        .call("Mailbox/set", json!({"update":{id:{"name":long}}}))
        .await;
    assert_eq!(update["notUpdated"][id]["type"], "invalidProperties");
    let update = f
        .call(
            "Mailbox/set",
            json!({"update":{id:{"name":"x".repeat(255)}}}),
        )
        .await;
    assert!(update["updated"].as_object().unwrap().contains_key(id));
}

#[tokio::test]
async fn email_get_accepts_every_rfc_email_property_and_serves_body_structure() {
    let f = Fixture::new().await;
    // RFC 8621 sections 4.1.1, 4.1.3 and 4.1.4: all fixed Email properties.
    let properties = [
        "id",
        "blobId",
        "threadId",
        "mailboxIds",
        "keywords",
        "size",
        "receivedAt",
        "headers",
        "messageId",
        "inReplyTo",
        "references",
        "sender",
        "from",
        "to",
        "cc",
        "bcc",
        "replyTo",
        "subject",
        "sentAt",
        "bodyStructure",
        "bodyValues",
        "textBody",
        "htmlBody",
        "attachments",
        "hasAttachment",
        "preview",
    ];
    let raw = "From: Alice <alice@example.com>\r\nTo: Bob <bob@example.net>\r\nSubject: tree\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=outer\r\n\r\n--outer\r\nContent-Type: multipart/alternative; boundary=alt\r\n\r\n--alt\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Language: en\r\nContent-Location: https://example.com/plain\r\n\r\nhello\r\n--alt\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>hello</p>\r\n--alt--\r\n--outer\r\nContent-Type: message/rfc822\r\nContent-Disposition: attachment; filename=forward.eml\r\n\r\nFrom: nested@example.com\r\nSubject: nested\r\n\r\ninside\r\n--outer--\r\n";
    let blob = f.upload_message(raw).await;
    let imported = f
        .call(
            "Email/import",
            json!({"emails":{"a":{"blobId":blob,"mailboxIds":{&f.inbox:true}}}}),
        )
        .await;
    let id = &imported["created"]["a"]["id"];
    assert!(id.is_string(), "{imported}");
    let got = f
        .call(
            "Email/get",
            json!({"ids":[id],"properties":properties,
        "fetchTextBodyValues":true,"fetchHTMLBodyValues":true}),
        )
        .await;
    let row = &got["list"][0];
    for property in properties {
        assert!(
            row.as_object().unwrap().contains_key(property),
            "missing {property}: {row}"
        );
    }
    let tree = &row["bodyStructure"];
    assert_eq!(tree["type"], "multipart/mixed");
    assert!(tree["partId"].is_null());
    assert!(tree["blobId"].is_null());
    assert_eq!(tree["subParts"].as_array().unwrap().len(), 2);
    let alternative = &tree["subParts"][0];
    assert_eq!(alternative["type"], "multipart/alternative");
    assert!(alternative["partId"].is_null());
    assert!(tree["size"].as_u64().unwrap() > alternative["size"].as_u64().unwrap());
    assert!(alternative["size"].as_u64().unwrap() > 5);
    let plain = &alternative["subParts"][0];
    assert_eq!(plain["partId"], row["textBody"][0]["partId"]);
    assert_eq!(plain["blobId"], row["textBody"][0]["blobId"]);
    assert_eq!(plain["size"], row["textBody"][0]["size"]);
    assert_eq!(plain["charset"], "utf-8");
    assert_eq!(plain["language"], json!(["en"]));
    assert_eq!(plain["location"], "https://example.com/plain");
    assert_eq!(plain["headers"][0]["value"], " text/plain; charset=utf-8");
    let html = &alternative["subParts"][1];
    assert_eq!(html["partId"], row["htmlBody"][0]["partId"]);
    for part in [plain, html] {
        assert!(row["bodyValues"][part["partId"].as_str().unwrap()]["value"].is_string());
        for field in [
            "partId",
            "blobId",
            "size",
            "headers",
            "name",
            "type",
            "charset",
            "disposition",
            "cid",
            "language",
            "location",
            "subParts",
        ] {
            assert!(
                part.as_object().unwrap().contains_key(field),
                "missing {field}"
            );
        }
    }
    let embedded = &tree["subParts"][1];
    assert_eq!(embedded["type"], "message/rfc822");
    assert!(
        embedded["subParts"].is_null(),
        "embedded message must remain opaque"
    );
    assert_eq!(embedded["blobId"], row["attachments"][0]["blobId"]);
    assert_eq!(row["hasAttachment"], true);
    let only_tree = f
        .call(
            "Email/get",
            json!({"ids":[id],"properties":["id","bodyStructure"]}),
        )
        .await;
    assert_eq!(only_tree["list"][0].as_object().unwrap().len(), 2);
    assert_eq!(only_tree["list"][0]["bodyStructure"], *tree);
}

#[tokio::test]
async fn email_get_caps_multipart_body_structure_and_values_depth() {
    use maild::attachments::MAX_DEPTH;

    let f = Fixture::new().await;
    for (depth, undecodable_outer) in [
        (MAX_DEPTH, false),
        (MAX_DEPTH + 1, false),
        (MAX_DEPTH + 1, true),
    ] {
        let mut raw = "Content-Type: text/plain\r\n\r\nhello\r\n".to_owned();
        for n in 1..depth {
            let extra_headers = if undecodable_outer && n == depth - 1 {
                "Content-Disposition: attachment\r\nContent-Transfer-Encoding: invalid\r\n"
            } else {
                ""
            };
            raw = format!(
                "Content-Type: multipart/mixed; boundary=b{n}\r\n{extra_headers}\r\n--b{n}\r\n{raw}--b{n}--\r\n"
            );
        }
        raw.insert_str(0, "Subject: Nested message\r\nMIME-Version: 1.0\r\n");
        let blob = f.upload_message(&raw).await;
        let imported = f
            .call(
                "Email/import",
                json!({"emails":{"a":{"blobId":blob,"mailboxIds":{&f.inbox:true}}}}),
            )
            .await;
        let id = if depth == MAX_DEPTH {
            imported["created"]["a"]["id"]
                .as_str()
                .expect("message imported")
                .to_owned()
        } else {
            let refusal = &imported["notCreated"]["a"];
            assert_eq!(refusal["type"], "invalidEmail", "{imported}");
            assert!(
                refusal["description"]
                    .as_str()
                    .unwrap()
                    .contains("MIME parser limit")
            );
            assert_eq!(imported["oldState"], imported["newState"]);

            // Seed a message stored before this parser limit was introduced.
            let store = &f.built.app_state.mailstore;
            let hash = store.put_blob(raw.as_bytes()).unwrap();
            let (id, _) = store
                .create_email(
                    1,
                    mds::ContainerId(f.inbox.parse().unwrap()),
                    hash,
                    maild::mailstore::EmailEnvelope {
                        from: String::new(),
                        to: vec![],
                        cc: vec![],
                        bcc: vec![],
                        reply_to: vec![],
                        subject: "Nested message".into(),
                        date: 0,
                        message_id: None,
                    },
                    &[],
                    mds::Flags(0),
                    Default::default(),
                    0,
                )
                .unwrap();
            id.0.to_string()
        };
        for property in ["bodyStructure", "bodyValues"] {
            let response = f
                .request_with_capability(
                    json!([["Email/get", {
                        "accountId":"1", "ids":[id], "properties":[property], "fetchTextBodyValues":true
                    }, "a"]]),
                    Some(MIME_LIMITS_CAPABILITY),
                )
                .await;
            let result = &response["methodResponses"][0];
            if depth == MAX_DEPTH {
                assert_eq!(result[0], "Email/get", "{response}");
                let body = &result[1]["list"][0][property];
                if property == "bodyStructure" {
                    let mut leaf = body;
                    for _ in 1..depth {
                        leaf = &leaf["subParts"][0];
                    }
                    assert_eq!(leaf["type"], "text/plain");
                } else {
                    let path = format!("1{}", ".1".repeat(depth - 1));
                    assert_eq!(body[path]["value"].as_str().unwrap().trim(), "hello");
                }
            } else {
                assert_eq!(result[0], "Email/get", "{response}");
                let row = &result[1]["list"][0];
                assert_eq!(row["id"], id);
                if property == "bodyStructure" {
                    assert_eq!(row[property]["type"], "message/rfc822");
                    assert_eq!(row[property]["size"], raw.len());
                } else {
                    assert_eq!(row[property], json!({}));
                }
                let notice = &result[1]["maildMimeLimits"][&id];
                let description = notice["description"].as_str().unwrap();
                assert!(description.contains("MIME parser limit (depth 32, parts 1000)"));
                assert!(description.contains("download the raw message"));
            }
        }
        let envelope = f
            .call("Email/get", json!({"ids":[id],"properties":["subject"]}))
            .await;
        assert_eq!(envelope["list"][0]["subject"], "Nested message");
    }
}

#[tokio::test]
async fn email_get_projects_legacy_over_limit_mail_per_row() {
    let f = Fixture::new().await;
    let before = f.import("Before").await;
    let after = f.import("After").await;
    let nested = "Content-Type: message/rfc822\r\n\r\n"
        .repeat(mail_parser::parsers::message::MAX_MIME_DEPTH);
    let raw = format!(
        "From: Alice <alice@example.com>\r\nTo: Bob <bob@example.net>\r\n\
         Subject: Legacy\r\nDate: Mon, 1 Jan 2024 10:00:00 +1000\r\n\
         Message-ID: <legacy@example.com>\r\n{nested}Subject: Leaf\r\n\r\nhello\r\n"
    );
    // Seed mail through storage to simulate a message accepted before the limit.
    let store = &f.built.app_state.mailstore;
    let hash = store.put_blob(raw.as_bytes()).unwrap();
    let (legacy, _) = store
        .create_email(
            1,
            mds::ContainerId(f.inbox.parse().unwrap()),
            hash,
            maild::mailstore::EmailEnvelope {
                from: String::new(),
                to: vec![],
                cc: vec![],
                bcc: vec![],
                reply_to: vec![],
                subject: String::new(),
                date: 0,
                message_id: None,
            },
            &[],
            mds::Flags(0),
            Default::default(),
            0,
        )
        .unwrap();
    let legacy = legacy.0.to_string();
    let before = &before["created"]["a"]["id"];
    let after = &after["created"]["a"]["id"];
    let mime_properties = [
        "bodyStructure",
        "bodyValues",
        "textBody",
        "htmlBody",
        "attachments",
        "preview",
        "hasAttachment",
    ];
    let properties = [
        "blobId",
        "size",
        "from",
        "to",
        "subject",
        "sentAt",
        "messageId",
        "header:Subject:asText",
    ]
    .into_iter()
    .chain(mime_properties)
    .collect::<Vec<_>>();
    let response = f
        .request_with_capability(
            json!([["Email/get", {
                "accountId":"1", "ids":[before, legacy, after],
                "properties":properties, "fetchTextBodyValues":true
            }, "a"]]),
            Some(MIME_LIMITS_CAPABILITY),
        )
        .await;
    assert_eq!(response["methodResponses"][0][0], "Email/get");
    let got = &response["methodResponses"][0][1];
    assert_eq!(got["notFound"], json!([]));
    let rows = got["list"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    for (row, id, subject) in [(&rows[0], before, "Before"), (&rows[2], after, "After")] {
        assert_eq!(&row["id"], id);
        assert_eq!(row["subject"], subject);
        for property in mime_properties {
            assert!(!row[property].is_null(), "{property}: {row}");
        }
        let part = row["textBody"][0]["partId"].as_str().unwrap();
        assert!(
            !row["bodyValues"][part]["value"]
                .as_str()
                .unwrap()
                .is_empty()
        );
    }
    let row = &rows[1];
    assert_eq!(row["id"], legacy);
    assert_eq!(
        row["from"],
        json!([{"name":"Alice","email":"alice@example.com"}])
    );
    assert_eq!(row["to"], json!([{"name":"Bob","email":"bob@example.net"}]));
    assert_eq!(row["subject"], "Legacy");
    assert_eq!(row["header:Subject:asText"], "Legacy");
    assert_eq!(row["sentAt"], "2024-01-01T00:00:00Z");
    assert_eq!(row["messageId"], json!(["legacy@example.com"]));
    assert_eq!(row["preview"], "");
    assert_eq!(row["hasAttachment"], false);
    assert_eq!(row["bodyValues"], json!({}));
    for property in ["textBody", "htmlBody", "attachments"] {
        assert_eq!(row[property], json!([]), "{property}: {row}");
    }
    assert_eq!(row["size"], raw.len());
    let notices = got["maildMimeLimits"].as_object().unwrap();
    assert_eq!(notices.len(), 1);
    let notice = &notices[&legacy];
    assert_eq!(notice["type"], "mimeLimit");
    let blob = row["blobId"].as_str().unwrap();
    assert_eq!(notice["blobId"], blob);
    assert_eq!(
        row["bodyStructure"],
        json!({
            "partId": "1", "blobId": blob, "size": raw.len(), "type": "message/rfc822",
            "headers": [], "name": null, "charset": null, "disposition": null, "cid": null,
            "language": null, "location": null, "subParts": null,
        })
    );
    let description = notice["description"].as_str().unwrap();
    assert!(
        description.contains("MIME parser limit")
            && description.contains("download the raw message")
    );
    let downloaded = f
        .client
        .get(format!("{}/jmap/download/1/{blob}", f.url))
        .basic_auth("alice@example.com", Some("password"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(downloaded.as_ref(), raw.as_bytes());

    let default = f.call("Email/get", json!({"ids":[legacy]})).await;
    assert!(default.get("maildMimeLimits").is_none());
    let default_row = &default["list"][0];
    assert!(default_row.get("bodyStructure").is_none());
    for property in [
        "preview",
        "hasAttachment",
        "bodyValues",
        "textBody",
        "htmlBody",
        "attachments",
        "blobId",
        "size",
    ] {
        assert_eq!(default_row.get(property), row.get(property), "{property}");
    }
}

#[tokio::test]
async fn email_get_header_contract() {
    let f = Fixture::new().await;
    let raw = "Date: Mon, 1 Jan 2024 10:00:00 +1000\r\nFrom: Alice Example <alice@example.com>\r\nTo: Bob <bob@example.net>\r\nCc: Carol <carol@example.net>\r\nBcc: Dan <dan@example.net>\r\nReply-To: Reply <reply@example.net>\r\nSender: Agent <agent@example.net>\r\nX-Repeat: first\r\nX-Repeat: second\r\nSubject: Header contract\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHello café\r\n";
    let blob = f.upload_message(raw).await;
    let created = f
        .call(
            "Email/import",
            json!({"emails":{"a":{"blobId":blob,"mailboxIds":{&f.inbox:true}}}}),
        )
        .await;
    let id = &created["created"]["a"]["id"];
    let got = f.call("Email/get", json!({"ids":[id]})).await;
    let email = &got["list"][0];
    assert!(email.get("headers").is_none(), "headers are opt-in");
    assert!(
        email.get("bodyStructure").is_none(),
        "bodyStructure is opt-in"
    );
    let selected = f
        .call("Email/get", json!({"ids":[id],"properties":["headers"]}))
        .await;
    let headers = selected["list"][0]["headers"].as_array().unwrap();
    assert_eq!(headers[0]["name"], "Date");
    let repeat: Vec<_> = headers
        .iter()
        .filter(|h| h["name"] == "X-Repeat")
        .map(|h| h["value"].clone())
        .collect();
    assert_eq!(repeat, vec![json!(" first"), json!(" second")]);
    for (property, name, address) in [
        ("from", "Alice Example", "alice@example.com"),
        ("to", "Bob", "bob@example.net"),
        ("cc", "Carol", "carol@example.net"),
        ("bcc", "Dan", "dan@example.net"),
        ("replyTo", "Reply", "reply@example.net"),
        ("sender", "Agent", "agent@example.net"),
    ] {
        assert_eq!(
            email[property],
            json!([{"name":name,"email":address}]),
            "{property}"
        );
        let subset = f
            .call("Email/get", json!({"ids":[id],"properties":[property]}))
            .await;
        assert_eq!(subset["list"][0][property], email[property]);
    }
    assert_eq!(email["sentAt"], "2024-01-01T00:00:00Z");
    assert!(email["date"].is_string());
    assert_eq!(email["preview"], "Hello café");
    assert_eq!(email["hasAttachment"], false);
    let extras = f
        .call(
            "Email/get",
            json!({"ids":[id],"properties":["date","spamScore","spamVerdict"]}),
        )
        .await;
    for key in ["date", "spamScore", "spamVerdict"] {
        assert!(
            extras["list"][0].as_object().unwrap().contains_key(key),
            "{key}"
        );
    }
    let bad = f
        .request(json!([["Email/get",{"accountId":"1","ids":[id],"properties":["bogus","subject"]},"a"]]))
        .await;
    let call = &bad["methodResponses"][0];
    assert_eq!(call[0], "error");
    assert_eq!(call[1]["type"], "invalidArguments");
    assert_eq!(call[1]["description"], "unknown properties entry: bogus");
    assert_eq!(call[2], "a");
}

#[tokio::test]
async fn email_get_projects_individual_headers_in_rfc_forms() {
    let f = Fixture::new().await;
    let mut raw = concat!(
        "From: Alice <alice@example.com>\r\n",
        "To: Bob <bob@example.net>, Friends: =?UTF-8?Q?Zo=C3=AB?= <zoe@example.net>;\r\n",
        "Subject: \tExample  \r\n",
        "Date: Mon, 1 Jan 2024 10:00:00 +1000\r\n",
        "List-Id: =?UTF-8?B?Q2FmZcyB?= =?UTF-8?Q?_news?=\r\n",
        "\t<news.example.com>\r\n",
        "List-Post: (news (with \\) escapes)) <mailto:news@example.com>, <https://example.com/\r\n\tnews>\r\n",
        "References: (thread) <one@example.com>\r\n\t<two@[IPv6:2001:db8::1]>\r\n",
        "X-Repeat: first\r\n",
        "X-REPEAT: middle\r\n",
        "x-repeat: last\r\n",
        "X-Text: prefix=?UTF-8?Q?word?= =?UTF-8?Q?good=00word?=\r\n",
        "X-Bad-Date: yesterday\r\n",
        "X-Bad-Id: missing-brackets@example.com\r\n",
        "X-Bad-Atom: <bad..id@example.com>\r\n",
        "X-Bad-Separator: <bad@id@example.com>\r\n",
        "X-Obsolete-Id: <\"old.id\" (comment) @ example.com>\r\n",
        "X-Folded-Obsolete-Id: <\"old\r\n local\"@[example\r\n\tliteral]>\r\n",
        "X-Unclosed-Comment: (unterminated <one@example.com>\r\n",
        "X-Empty-Addresses: \r\n",
        "X-Unknown-Charset: =?unknown-charset?Q?value?=\r\n",
        "X-Bad-Base64: =?UTF-8?B?@@@@?=\r\n",
        "List-Archive: (unterminated <https://example.com/archive>\r\n",
    ).as_bytes().to_vec();
    raw.extend_from_slice(b"X-Invalid-Utf8: \xff\x00\r\nX-Many-Ids:");
    for _ in 0..101 {
        raw.extend_from_slice(b"\r\n <one@example.com>");
    }
    raw.extend_from_slice(b"\r\n\r\nHello\r\n");
    let blob = f.upload_message(raw).await;
    let created = f
        .call(
            "Email/import",
            json!({"emails":{"a":{"blobId":blob,"mailboxIds":{&f.inbox:true}}}}),
        )
        .await;
    let id = &created["created"]["a"]["id"];
    let cases = [
        ("header:sUbJeCt", json!(" \tExample  ")),
        ("header:Subject:asText", json!("\tExample  ")),
        (
            "header:List-Id:asRaw",
            json!(" =?UTF-8?B?Q2FmZcyB?= =?UTF-8?Q?_news?=\r\n\t<news.example.com>"),
        ),
        (
            "header:List-Id:asText",
            json!("Café news\t<news.example.com>"),
        ),
        (
            "header:TO:asAddresses",
            json!([
                {"name":"Bob","email":"bob@example.net"},
                {"name":"Zoë","email":"zoe@example.net"}
            ]),
        ),
        (
            "header:To:asGroupedAddresses",
            json!([
                {"name":null,"addresses":[{"name":"Bob","email":"bob@example.net"}]},
                {"name":"Friends","addresses":[{"name":"Zoë","email":"zoe@example.net"}]}
            ]),
        ),
        (
            "header:References:asMessageIds",
            json!(["one@example.com", "two@[IPv6:2001:db8::1]"]),
        ),
        ("header:Date:asDate", json!("2024-01-01T10:00:00+10:00")),
        (
            "header:List-Post:asURLs",
            json!(["mailto:news@example.com", "https://example.com/news"]),
        ),
        ("header:X-Repeat", json!(" last")),
        (
            "header:X-Repeat:asRaw:all",
            json!([" first", " middle", " last"]),
        ),
        ("header:x-REPEAT:all", json!([" first", " middle", " last"])),
        (
            "header:X-Text:asText",
            json!("prefix=?UTF-8?Q?word?= goodword"),
        ),
        ("header:X-Missing:asText", Value::Null),
        ("header:X-Missing:all", json!([])),
        ("header:X-Bad-Date:asDate", Value::Null),
        ("header:X-Bad-Id:asMessageIds", Value::Null),
        ("header:X-Bad-Atom:asMessageIds", Value::Null),
        ("header:X-Bad-Separator:asMessageIds", Value::Null),
        (
            "header:X-Obsolete-Id:asMessageIds",
            json!(["\"old.id\"@example.com"]),
        ),
        (
            "header:X-Folded-Obsolete-Id:asMessageIds",
            json!(["\"old local\"@[example\tliteral]"]),
        ),
        ("header:X-Unclosed-Comment:asMessageIds", Value::Null),
        ("header:X-Many-Ids:asMessageIds", Value::Null),
        ("header:X-Empty-Addresses:asAddresses", json!([])),
        ("header:X-Empty-Addresses:asGroupedAddresses", json!([])),
        (
            "header:X-Unknown-Charset:asText",
            json!("=?unknown-charset?Q?value?="),
        ),
        ("header:X-Bad-Base64:asText", json!("=?UTF-8?B?@@@@?=")),
        ("header:X-Invalid-Utf8:asRaw", json!(" �")),
        ("header:List-Archive:asURLs", Value::Null),
    ];
    let mut properties: Vec<_> = cases.iter().map(|&(name, _)| name).collect();
    properties.extend(std::iter::repeat_n("header:X-Repeat:asRaw:all", 1000));
    let got = f
        .call("Email/get", json!({"ids":[id],"properties":properties}))
        .await;
    let row = got["list"][0].as_object().unwrap();
    assert_eq!(&row["id"], id);
    assert_eq!(row.len(), cases.len() + 1);
    for (key, expected) in cases {
        assert_eq!(row.get(key), Some(&expected), "{key}");
    }

    for property in [
        "header::asRaw",
        "header:Bad Name",
        "header:Date:asdate",
        "header:Date:all:asDate",
        "header:Date:asDate:all:all",
        "header:Date:asText",
        "header:From:asDate",
        "header:Received:asDate",
        "header:List-Post:asAddresses",
        "bodyValues.textBody",
        "bodyValues.1",
        "previewLocation",
        "previewTextType",
    ] {
        let got = f
            .request(
                json!([["Email/get",{"accountId":"1","ids":[id],"properties":[property]},"a"]]),
            )
            .await;
        let call = &got["methodResponses"][0];
        assert_eq!(call[0], "error", "{property}");
        assert_eq!(call[1]["type"], "invalidArguments", "{property}");
    }
    let omitted = f.call("Email/get", json!({"ids":[id]})).await;
    let explicit_null = f
        .call("Email/get", json!({"ids":[id],"properties":null}))
        .await;
    assert_eq!(omitted, explicit_null);
    assert!(omitted["list"][0].get("bodyStructure").is_none());
    assert!(omitted["list"][0].get("headers").is_none());
}

#[tokio::test]
async fn email_get_limits_distinct_header_properties() {
    let f = Fixture::new().await;
    let properties: Vec<_> = (0..65).map(|i| format!("header:X-Test-{i}")).collect();
    let got = f
        .call(
            "Email/get",
            json!({"ids":[],"properties":&properties[..64]}),
        )
        .await;
    assert_eq!(got["list"], json!([]));

    let got = f
        .request(json!([["Email/get",{"accountId":"1","ids":[],"properties":properties},"a"]]))
        .await;
    let call = &got["methodResponses"][0];
    assert_eq!(call[0], "error");
    assert_eq!(call[1]["type"], "requestTooLarge");
    assert!(call[1]["description"].as_str().unwrap().contains("64"));
}

#[tokio::test]
async fn email_get_limits_header_projection_bytes() {
    let f = Fixture::new().await;
    let headers = format!("X-Repeat: {}\r\n", "x".repeat(512)).repeat(280);
    let mut ids = Vec::new();
    for subject in ["First", "Second"] {
        let raw = format!("Subject: {subject}\r\n{headers}\r\nHello\r\n");
        let blob = f.upload_message(raw).await;
        let created = f
            .call(
                "Email/import",
                json!({"emails":{"a":{"blobId":blob,"mailboxIds":{&f.inbox:true}}}}),
            )
            .await;
        ids.push(created["created"]["a"]["id"].as_str().unwrap().to_owned());
    }

    let names: Vec<String> = (0..64)
        .map(|mask| {
            b"repeat"
                .iter()
                .enumerate()
                .map(|(bit, &byte)| {
                    if mask & (1 << bit) == 0 {
                        byte as char
                    } else {
                        byte.to_ascii_uppercase() as char
                    }
                })
                .collect()
        })
        .collect();
    let last_only: Vec<_> = names
        .iter()
        .map(|name| format!("header:X-{name}"))
        .collect();
    let got = f
        .call("Email/get", json!({"ids":ids,"properties":last_only}))
        .await;
    assert_eq!(got["list"].as_array().unwrap().len(), 2);

    let all: Vec<_> = names
        .iter()
        .map(|name| format!("header:X-{name}:asRaw:all"))
        .collect();
    // The repeated headers project over 8 MiB for either selection. With
    // 32 keys neither message exceeds the budget on its own.
    for (ids, properties) in [(&ids[..1], &all[..]), (&ids[..], &all[..32])] {
        let got = f
            .request(json!([["Email/get",{"accountId":"1","ids":ids,"properties":properties},"a"]]))
            .await;
        let call = &got["methodResponses"][0];
        assert_eq!(call[0], "error");
        assert_eq!(call[1]["type"], "requestTooLarge");
        assert!(call[1]["description"].as_str().unwrap().contains("8 MiB"));
    }
}

#[tokio::test]
async fn composed_utf8_parts_are_stored_with_charset_and_round_trip() {
    use mail_parser::MimeHeaders;
    let f = Fixture::new().await;
    let result = f.call("Email/set", json!({"create":{"a":{
        "mailboxIds":{&f.inbox:true},"textBody":[{"partId":"p","type":"text/plain","charset":"UTF-8"}],
        "htmlBody":[{"partId":"h","type":"text/html"}],
        "bodyValues":{"p":{"value":"café"},"h":{"value":"<p>café</p>"}}
    }}})).await;
    let got = f.call("Email/get",json!({"ids":[result["created"]["a"]["id"]],"fetchTextBodyValues":true,"fetchHTMLBodyValues":true})).await;
    let email = &got["list"][0];
    let record = f
        .built
        .app_state
        .mailstore
        .get_email(
            1,
            mds::ItemId(email["id"].as_str().unwrap().parse().unwrap()),
        )
        .unwrap();
    let bytes = f
        .built
        .app_state
        .mailstore
        .read_blob(record.blob_hash)
        .unwrap();
    let message = mail_parser::MessageParser::default().parse(&bytes).unwrap();
    for index in message.text_body.iter().chain(message.html_body.iter()) {
        assert_eq!(
            message.parts[*index as usize]
                .content_type()
                .unwrap()
                .attribute("charset"),
            Some("utf-8"),
            "composed text must declare UTF-8"
        );
    }
    assert_eq!(message.text_body.len(), 1);
    assert_eq!(message.html_body.len(), 1);
    for property in ["textBody", "htmlBody"] {
        let id = email[property][0]["partId"].as_str().unwrap();
        assert!(
            email["bodyValues"][id]["value"]
                .as_str()
                .unwrap()
                .contains("café")
        );
    }
}

#[tokio::test]
async fn missing_create_blobs_name_blob_id_on_both_methods() {
    let f = Fixture::new().await;
    for blob in [uuid::Uuid::nil().to_string(), "0".repeat(64)] {
        for method in ["Email/set", "Email/import"] {
            let entry = json!({"blobId":blob,"mailboxIds":{&f.inbox:true}});
            let args = if method == "Email/set" {
                json!({"create":{"a":entry}})
            } else {
                json!({"emails":{"a":entry}})
            };
            let result = f.call(method, args).await;
            assert_eq!(result["notCreated"]["a"]["properties"], json!(["blobId"]));
            assert_eq!(
                result["notCreated"]["a"]["type"],
                if method == "Email/set" {
                    "blobNotFound"
                } else {
                    "invalidProperties"
                }
            );
        }
    }
}

#[tokio::test]
async fn oversized_reply_headers_do_not_hide_body() {
    let f = Fixture::new().await;
    let refs = (0..101)
        .map(|n| format!("<r{n}@example.com>"))
        .collect::<Vec<_>>()
        .join(" ");
    let raw = format!(
        "From: alice@example.com\r\nReferences: {refs}\r\nContent-Type: multipart/mixed; boundary=parts\r\n\r\n--parts\r\nContent-Type: text/plain\r\n\r\nstill readable\r\n--parts\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=test.bin\r\n\r\nattachment\r\n--parts--\r\n"
    );
    let blob = f.upload_message(&raw).await;
    let result = f
        .call(
            "Email/import",
            json!({"emails":{"a":{"blobId":blob,"mailboxIds":{&f.inbox:true}}}}),
        )
        .await;
    assert!(result["created"]["a"]["id"].is_string(), "{result}");
    let got = f
        .call(
            "Email/get",
            json!({"ids":[result["created"]["a"]["id"]],"fetchTextBodyValues":true}),
        )
        .await;
    let email = &got["list"][0];
    assert!(email["references"].is_null());
    let part = email["textBody"][0]["partId"]
        .as_str()
        .expect("long reply list must keep body available");
    assert!(
        email["bodyValues"][part]["value"]
            .as_str()
            .unwrap()
            .contains("still readable")
    );
    assert_eq!(email["attachments"].as_array().unwrap().len(), 1);
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

#[cfg(target_os = "linux")]
#[test]
fn fixture_releases_file_descriptors() {
    // Isolate process-wide FD counts from other tests and their runtimes.
    const CHILD: &str = "MAILD_JMAP_FD_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "fixture_releases_file_descriptors",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        return;
    }

    fn snapshot() -> BTreeMap<String, std::path::PathBuf> {
        std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (
                    entry.file_name().into_string().unwrap(),
                    std::fs::read_link(entry.path()).unwrap(),
                )
            })
            .collect()
    }

    let new_runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    };
    // The first Tokio runtime initialises a process-wide signal socket pair.
    drop(new_runtime());
    let before = snapshot();
    let runtime = new_runtime();
    runtime.block_on(async { drop(Fixture::new().await) });
    drop(runtime);
    let after = snapshot();
    assert_eq!(
        before.len(),
        after.len(),
        "FDs before fixture: {before:#?}\nFDs after teardown: {after:#?}"
    );
}

impl Fixture {
    async fn new() -> Self {
        Self::configured(false).await
    }

    async fn configured(imap: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = |name| dir.path().join(name).to_str().unwrap().to_owned();
        if imap {
            let _ = rustls::crypto::ring::default_provider().install_default();
            let key = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
            std::fs::write(path("cert.pem"), key.cert.pem()).unwrap();
            std::fs::write(path("key.pem"), key.key_pair.serialize_pem()).unwrap();
        }
        let cfg = Config {
            database_path: path("mail.db"),
            blob_dir: path("blobs"),
            mds_dir: path("mds"),
            spam_db_dir: Some(path("spam")),
            rule_stats_dir: Some(path("rules")),
            smtp_inbound: Some(maild::config::ListenSpec::Single("127.0.0.1:0".into())),
            imap_imaps: imap.then(|| maild::config::ListenSpec::Single("127.0.0.1:0".into())),
            tls_cert: imap.then(|| path("cert.pem")),
            tls_key: imap.then(|| path("key.pem")),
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
        .await
        .unwrap();
        use ::props::{
            record::{Actor, RecordKey, Version},
            runtime::SetOpts,
            store::MergeMode,
            value::PropValue,
        };
        for email in ["alice@example.com", "bob@example.com"] {
            let value = PropValue::Object(BTreeMap::from([
                ("email".into(), PropValue::String(email.into())),
                (
                    "password".into(),
                    PropValue::String(bcrypt::hash("password", 4).unwrap()),
                ),
                ("name".into(), PropValue::String("Sender".into())),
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
                        actor: Actor::operator("jmap-test").unwrap(),
                        cause: None,
                        ts_ms: 0,
                    },
                )
                .await
                .unwrap();
        }
        let mailboxes = built.app_state.mailstore.list_mailboxes(1).unwrap();
        let inbox = mailboxes
            .iter()
            .find(|m| m.role == Some(maild::mailstore::MailboxRole::Inbox))
            .unwrap()
            .id
            .0
            .to_string();
        let archive = mailboxes
            .iter()
            .find(|m| m.role == Some(maild::mailstore::MailboxRole::Archive))
            .unwrap()
            .id
            .0
            .to_string();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = built.router.clone();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            _dir: dir,
            built,
            server,
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap(),
            url,
            inbox,
            archive,
        }
    }

    async fn request(&self, calls: Value) -> Value {
        self.request_with_capability(calls, None).await
    }

    async fn request_with_capability(&self, calls: Value, capability: Option<&str>) -> Value {
        let mut using = vec![
            "urn:ietf:params:jmap:core",
            "urn:ietf:params:jmap:mail",
            "urn:ietf:params:jmap:submission",
        ];
        using.extend(capability);
        let response = self
            .client
            .post(format!("{}/jmap", self.url))
            .basic_auth("alice@example.com", Some("password"))
            .header("Content-Type", "application/json")
            .body(json!({"using": using, "createdIds": {}, "methodCalls": calls}).to_string())
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        serde_json::from_str(&response.text().await.unwrap()).unwrap()
    }

    async fn call(&self, method: &str, mut args: Value) -> Value {
        args["accountId"] = "1".into();
        let response = self.request(json!([[method, args, "a"]])).await;
        assert_eq!(response["methodResponses"][0][0], method, "{response}");
        response["methodResponses"][0][1].clone()
    }

    async fn upload(&self, subject: &str) -> String {
        let raw = format!(
            "Received: from example.org by example.com; Mon, 1 Jan 2024 00:00:00 +0000\r\nDate: Mon, 1 Jan 2024 00:00:00 +0000\r\nFrom: alice@example.com\r\nTo: recipient@example.net\r\nSubject: {subject}\r\nMessage-ID: <{subject}@example.com>\r\n\r\nHello\r\n"
        );
        self.upload_message(&raw).await
    }

    async fn upload_message(&self, raw: impl AsRef<[u8]>) -> String {
        let response = self
            .client
            .post(format!("{}/jmap/upload/1", self.url))
            .basic_auth("alice@example.com", Some("password"))
            .header("Content-Type", "message/rfc822")
            .body(raw.as_ref().to_vec())
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let value: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
        value["blobId"].as_str().unwrap().into()
    }

    async fn import(&self, subject: &str) -> Value {
        let blob = self.upload(subject).await;
        self.call(
            "Email/import",
            json!({"emails": {"a": {"blobId": blob, "mailboxIds": {&self.inbox: true}}}}),
        )
        .await
    }

    async fn get(&self, id: &Value) -> Value {
        self.call("Email/get", json!({"ids": [id]})).await["list"][0].clone()
    }
}

#[tokio::test]
async fn email_set_contract_create_honours_multi_mailbox_ids() {
    let f = Fixture::new().await;
    let blob = f.upload("multi").await;
    // blobId is maild's retained legacy Email/set extension. Mailbox
    // membership and atomic failure semantics are the RFC contract here.
    let response = f.call("Email/set", json!({"create": {
        "a": {"blobId": blob, "mailboxIds": {&f.inbox: true, &f.archive: true}},
        "b": {"blobId": blob, "mailboxIds": {&f.inbox: true, uuid::Uuid::nil().to_string(): true}}
    }})).await;
    let email = f.get(&response["created"]["a"]["id"]).await;
    assert_eq!(
        email["mailboxIds"],
        json!({&f.inbox: true, &f.archive: true})
    );
    assert_eq!(response["notCreated"]["b"]["type"], "invalidProperties");
    let query = f.call("Email/query", json!({})).await;
    assert_eq!(query["ids"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn email_set_contract_create_rejects_empty_mailbox_ids() {
    let f = Fixture::new().await;
    let blob = f.upload("empty").await;
    let response = f
        .call(
            "Email/set",
            json!({"create": {"a": {"blobId": blob, "mailboxIds": {}}}}),
        )
        .await;
    assert_eq!(response["notCreated"]["a"]["type"], "invalidProperties");
    assert!(
        response["notCreated"]["a"]["description"]
            .as_str()
            .unwrap()
            .contains("mailboxIds")
    );
    assert_eq!(response["oldState"], response["newState"]);
    assert_eq!(f.call("Email/query", json!({})).await["ids"], json!([]));
}

#[tokio::test]
async fn email_set_contract_update_partial_success_per_id() {
    let f = Fixture::new().await;
    let a = f.import("partial-a").await["created"]["a"]["id"].clone();
    let c = f.import("partial-c").await["created"]["a"]["id"].clone();
    // Sort the unknown id between both real ids so an early exit would
    // leave the later valid update unapplied.
    let mut ids = [a.as_str().unwrap(), c.as_str().unwrap()];
    ids.sort();
    let mut missing = ids[0].to_owned();
    missing.replace_range(24..36, "ffffffffffff");
    assert!(ids[0] < missing.as_str() && missing.as_str() < ids[1]);
    let response = f.call("Email/set", json!({"update": {
        ids[0]: {"keywords/$seen": true}, missing.clone(): {"keywords/$seen": true}, ids[1]: {"keywords/$flagged": true}
    }})).await;
    assert_eq!(response["notUpdated"][&missing]["type"], "notFound");
    assert_eq!(response["updated"].as_object().unwrap().len(), 2);
    assert_eq!(f.get(&json!(ids[0])).await["keywords"]["$seen"], true);
    assert_eq!(f.get(&json!(ids[1])).await["keywords"]["$flagged"], true);
}

#[tokio::test]
async fn email_set_contract_destroy_runs_after_update() {
    let f = Fixture::new().await;
    let id = f.import("ordering").await["created"]["a"]["id"].clone();
    let response = f
        .call(
            "Email/set",
            json!({"update": {id.as_str().unwrap(): {"keywords/$seen": true}}, "destroy": [id]}),
        )
        .await;
    assert_eq!(response["updated"], json!({id.as_str().unwrap(): null}));
    assert_eq!(response["destroyed"], json!([id]));
    let changes = f
        .call("Email/changes", json!({"sinceState": response["oldState"]}))
        .await;
    assert_eq!(changes["destroyed"], json!([id]));
    assert_eq!(changes["updated"], json!([]));
    assert_eq!(
        f.call("Email/get", json!({"ids": [id]})).await["notFound"],
        json!([id])
    );
}

#[tokio::test]
async fn email_set_contract_import_is_idempotent_on_blob_hash() {
    let f = Fixture::new().await;
    let first = f.import("duplicate").await;
    let id = &first["created"]["a"]["id"];
    // Upload the same bytes again to get a different alias for the same hash.
    let second = f.import("duplicate").await;
    assert_eq!(
        second["notCreated"]["a"],
        json!({"type": "alreadyExists", "existingId": id})
    );
    assert!(second["created"].is_null());
    assert_eq!(second["oldState"], second["newState"]);
    let got = f.get(id).await;
    assert_eq!(got["receivedAt"], "2024-01-01T00:00:00.000Z");
    assert_eq!(first["created"]["a"]["blobId"], got["blobId"]);
    assert!(first["created"]["a"]["threadId"].is_string());
    assert_eq!(first["created"]["a"]["threadId"], got["threadId"]);
    let changes = f
        .call("Email/changes", json!({"sinceState": first["oldState"]}))
        .await;
    assert_eq!(changes["created"], json!([id]));
}

#[tokio::test]
async fn email_import_validation_state_and_partial_success() {
    let f = Fixture::new().await;
    let blob = f.upload("validation").await;
    let response = f.call("Email/import", json!({"emails": {
        "a": {"blobId": blob, "mailboxIds": {&f.inbox: true}, "keywords": {"$draft": true}, "receivedAt": "2024-02-01T00:00:00Z"},
        "empty": {"blobId": blob, "mailboxIds": {}},
        "missing": {"blobId": uuid::Uuid::nil().to_string(), "mailboxIds": {&f.inbox: true}},
        "mailbox": {"blobId": blob, "mailboxIds": {uuid::Uuid::nil().to_string(): true}},
        "duplicate": {"blobId": blob, "mailboxIds": {&f.inbox: true, f.inbox.replace('-', ""): true}},
        "keywords": {"blobId": blob, "mailboxIds": {&f.inbox: true}, "keywords": {"$seen": false}},
        "date": {"blobId": blob, "mailboxIds": {&f.inbox: true}, "receivedAt": "2024-01-01T10:00:00+10:00"}
    }})).await;
    for key in [
        "empty",
        "missing",
        "mailbox",
        "duplicate",
        "keywords",
        "date",
    ] {
        assert_eq!(
            response["notCreated"][key]["type"], "invalidProperties",
            "{response}"
        );
    }
    let got = f.get(&response["created"]["a"]["id"]).await;
    assert_eq!(got["keywords"]["$draft"], true);
    assert_eq!(got["receivedAt"], "2024-02-01T00:00:00.000Z");
    let stale = f.request(json!([["Email/import", {"accountId": "1", "ifInState": response["oldState"], "emails": {}}, "x"]])).await;
    assert_eq!(stale["methodResponses"][0][0], "error");
    assert_eq!(stale["methodResponses"][0][1]["type"], "stateMismatch");
    for args in [
        json!({"accountId": "1"}),
        json!({"accountId": "1", "emails": []}),
        json!({"accountId": "1", "ifInState": 7, "emails": {}}),
    ] {
        assert_eq!(
            f.request(json!([["Email/import", args, "x"]])).await["methodResponses"][0][1]["type"],
            "invalidArguments"
        );
    }
    // Valid CAS ids are account-owned blob references too; a repeat produces
    // alreadyExists, while a foreign account's CAS bytes stay inaccessible.
    let cas = f.call("Email/import", json!({"ifInState": response["newState"], "emails": {"a": {"blobId": got["blobId"], "mailboxIds": {&f.inbox: true}}}})).await;
    assert_eq!(cas["notCreated"]["a"]["type"], "alreadyExists");
    let unknown = f
        .call(
            "Email/import",
            json!({"emails": {"a": {"blobId": "0".repeat(64), "mailboxIds": {&f.inbox: true}}}}),
        )
        .await;
    assert_eq!(unknown["notCreated"]["a"]["type"], "invalidProperties");
    let _ = &f.built;
}

#[tokio::test]
async fn uploaded_calendar_mail_has_no_invitation_and_cannot_supply_one() {
    let f = Fixture::new().await;
    let raw = "From: host@example.org\r\nSubject: Invite\r\nContent-Type: text/calendar\r\n\r\n\
               BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\n\
               UID:test\r\nDTSTART:20990101T100000Z\r\nORGANIZER:mailto:host@example.org\r\n\
               ATTENDEE:mailto:alice@example.com\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let blob = f.upload_message(raw).await;
    let prop = "https://mixviu.ai/jmap/mail:invitation";
    let entry = json!({"blobId":blob,"mailboxIds":{&f.inbox:true}});
    let mut forged = entry.clone();
    forged[prop] = json!({"state":"ask"});
    for (method, key) in [("Email/set", "create"), ("Email/import", "emails")] {
        let result = f.call(method, json!({(key):{"a":forged}})).await;
        assert_eq!(result["notCreated"]["a"]["type"], "invalidProperties");
    }
    let result = f.call("Email/import", json!({"emails":{"a":entry}})).await;
    let id = result["created"]["a"]["id"].as_str().unwrap();
    let patch = format!("{}/me", prop.replace('/', "~1"));
    let result = f
        .call("Email/set", json!({"update":{(id):{(patch):null}}}))
        .await;
    assert_eq!(result["notUpdated"][id]["type"], "invalidProperties");
    let result = f
        .call("Email/get", json!({"ids":[id],"properties":[prop]}))
        .await;
    assert_eq!(result["list"][0].get(prop), Some(&Value::Null));
}

const VERIFIED_FROM: &str = "https://mixviu.ai/jmap/mail:verifiedFrom";

#[tokio::test]
async fn verified_from_is_read_only_and_import_cannot_supply_evidence() {
    let f = Fixture::new().await;
    let blob = f.upload_message("Authentication-Results: localhost; auth=pass smtp.auth=alice@example.com\r\nFrom: alice@example.com\r\nSubject: forged\r\n\r\nBody\r\n").await;
    let entry = json!({"blobId":blob, "mailboxIds":{&f.inbox:true}});
    let mut forged = entry.clone();
    forged[VERIFIED_FROM] = json!({"address":"alice@example.com","how":"local"});
    for (method, key) in [("Email/set", "create"), ("Email/import", "emails")] {
        let result = f.call(method, json!({(key):{"a":forged}})).await;
        assert_eq!(
            result["notCreated"]["a"]["type"], "invalidProperties",
            "{result}"
        );
        assert_eq!(
            result["notCreated"]["a"]["properties"],
            json!([VERIFIED_FROM])
        );
    }
    let result = f.call("Email/import", json!({"emails":{"a":entry}})).await;
    let id = &result["created"]["a"]["id"];
    assert!(id.is_string(), "{result}");
    assert_eq!(f.get(id).await.get(VERIFIED_FROM), Some(&Value::Null));
    for key in [
        VERIFIED_FROM.to_owned(),
        format!("{}/address", VERIFIED_FROM.replace('/', "~1")),
    ] {
        let patch = json!({"update":{(id.as_str().unwrap()):{(key):null,"keywords/$seen":true}}});
        let result = f.call("Email/set", patch).await;
        assert_eq!(
            result["notUpdated"][id.as_str().unwrap()]["type"],
            "invalidProperties",
            "{result}"
        );
        assert!(f.get(id).await["keywords"].get("$seen").is_none());
    }
}

#[tokio::test]
async fn verified_from_on_immediate_jmap_delivery_uses_the_header_author() {
    let f = Fixture::new().await;
    for (author, expected) in [
        (
            "ALICE@example.com",
            json!({"address":"alice@example.com","how":"local"}),
        ),
        ("bob@example.com", Value::Null),
    ] {
        let raw =
            format!("From: {author}\r\nTo: alice@example.com\r\nSubject: {author}\r\n\r\nBody\r\n");
        let blob = f.upload_message(raw).await;
        let imported = f
            .call(
                "Email/import",
                json!({"emails":{"d":{"blobId":blob,"mailboxIds":{&f.archive:true}}}}),
            )
            .await;
        let id = &imported["created"]["d"]["id"];
        let submission = f.call("EmailSubmission/set", json!({"create":{"s":{
            "emailId":id,"identityId":"1","envelope":{"mailFrom":{"email":"alice@example.com"},
            "rcptTo":[{"email":"alice@example.com"}]}
        }}})).await;
        assert!(submission["created"]["s"]["id"].is_string(), "{submission}");
        let rows = f
            .call(
                "Email/get",
                json!({"properties":["subject","mailboxIds",VERIFIED_FROM]}),
            )
            .await;
        let copy = rows["list"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["subject"] == author && row["mailboxIds"][&f.inbox] == true)
            .expect("delivered to inbox");
        assert_eq!(copy.get(VERIFIED_FROM), Some(&expected));
        assert_eq!(f.get(&copy["id"]).await.get(VERIFIED_FROM), Some(&expected));
    }
}

#[tokio::test]
async fn email_import_concurrent_duplicate_and_standard_submission() {
    let f = Fixture::new().await;
    let blob = f.upload("sending").await;
    let args = json!({"emails": {"a": {"blobId": blob, "mailboxIds": {&f.inbox: true}, "keywords": {"$draft": true}}}});
    let (a, b) = tokio::join!(
        f.call("Email/import", args.clone()),
        f.call("Email/import", args)
    );
    let (created, duplicate) = if a["created"].is_null() {
        (b, a)
    } else {
        (a, b)
    };
    let id = &created["created"]["a"]["id"];
    assert_eq!(duplicate["notCreated"]["a"]["existingId"], *id);
    let identities = f.call("Identity/get", json!({})).await;
    let submission = f.call("EmailSubmission/set", json!({"create": {"s": {
        "emailId": id, "identityId": identities["list"][0]["id"],
        "envelope": {"mailFrom": {"email": "alice@example.com"}, "rcptTo": [{"email": "recipient@example.net"}]}
    }}})).await;
    assert!(submission["created"]["s"]["id"].is_string(), "{submission}");
}

#[tokio::test]
async fn held_submission_wire_state_and_atomic_move() {
    let f = Fixture::new().await;
    let blob = f.upload("held").await;
    let draft = f
        .call(
            "Email/import",
            json!({"emails":{"a":{"blobId":blob,
        "mailboxIds":{&f.inbox:true},"keywords":{"$draft":true}}}}),
        )
        .await;
    let email = &draft["created"]["a"]["id"];
    let create = |parameters: Value| {
        json!({"s":{"emailId":email,"identityId":"1","envelope":{
        "mailFrom":{"email":"alice@example.com","parameters":parameters},
        "rcptTo":[{"email":"alice@example.com"},{"email":"remote@example.net"}]}}})
    };
    let initial = f
        .call(
            "EmailSubmission/set",
            json!({"create":create(json!({"HOLDFOR":"300"}))}),
        )
        .await;
    let id = initial["created"]["s"]["id"].clone();
    let due = initial["created"]["s"]["sendAt"].clone();
    assert!(id.is_string(), "{initial}");
    assert_eq!(initial["created"]["s"]["undoStatus"], "pending");
    let fetched = f.call("EmailSubmission/get", json!({"ids":[id]})).await;
    assert_eq!(fetched["list"][0]["sendAt"], due);
    assert_eq!(
        fetched["list"][0]["envelope"]["mailFrom"]["parameters"]["HOLDFOR"],
        "300"
    );
    assert_eq!(fetched["list"][0]["deliveryStatus"], json!({}));
    let found = f
        .call(
            "EmailSubmission/query",
            json!({"filter":{"undoStatus":"pending","after":due}}),
        )
        .await;
    assert_eq!(found["ids"], json!([id]));
    let before = f
        .call("EmailSubmission/query", json!({"filter":{"before":due}}))
        .await;
    assert_eq!(before["ids"], json!([]));
    let key = id.as_str().unwrap();
    let failed = f
        .call(
            "EmailSubmission/set",
            json!({"update":{key:{"undoStatus":"canceled"}},
        "create":create(json!({"HOLDFOR":"31536001"}))}),
        )
        .await;
    assert_eq!(failed["notCreated"]["s"]["type"], "invalidProperties");
    assert!(failed["notUpdated"][key].is_object());
    assert_eq!(failed["oldState"], failed["newState"]);
    let new_due = datetime::DateTime::parse_from_rfc3339(due.as_str().unwrap())
        .unwrap()
        .with_timezone(&datetime::Utc)
        + datetime::Duration::seconds(60);
    let new_due = new_due.to_rfc3339_opts(datetime::SecondsFormat::AutoSi, true);
    f.built
        .app_state
        .db
        .conn
        .lock()
        .unwrap()
        .execute("UPDATE accounts SET allowed_recipients='[]' WHERE id=1", [])
        .unwrap();
    let failed = f
        .call(
            "EmailSubmission/set",
            json!({"update":{key:{"undoStatus":"canceled"}},
        "create":create(json!({"HOLDUNTIL":new_due}))}),
        )
        .await;
    assert_eq!(failed["notCreated"]["s"]["type"], "forbiddenToSend");
    assert_eq!(failed["oldState"], failed["newState"]);
    f.built
        .app_state
        .db
        .conn
        .lock()
        .unwrap()
        .execute("UPDATE accounts SET allowed_recipients=NULL WHERE id=1", [])
        .unwrap();
    let mut push = f.built.app_state.state_tx.subscribe(1).unwrap();
    let moved = f
        .call(
            "EmailSubmission/set",
            json!({"update":{key:{"undoStatus":"canceled"}},
        "create":create(json!({"HOLDUNTIL":new_due}))}),
        )
        .await;
    assert_eq!(moved["updated"][key]["undoStatus"], "canceled", "{moved}");
    let new_id = &moved["created"]["s"]["id"];
    assert_eq!(moved["created"]["s"]["sendAt"], new_due);
    assert!(new_id.is_string());
    assert_ne!(new_id, &id);
    let event = tokio::time::timeout(Duration::from_secs(2), push.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        event.changed["EmailSubmission"],
        moved["newState"].as_str().unwrap()
    );
    let changes = f
        .call(
            "EmailSubmission/changes",
            json!({"sinceState":initial["newState"]}),
        )
        .await;
    assert_eq!(changes["created"], json!([new_id]));
    assert_eq!(changes["updated"], json!([id]));
    let canceled = f
        .call(
            "EmailSubmission/set",
            json!({"update":{new_id.as_str().unwrap():{"undoStatus":"canceled"}}}),
        )
        .await;
    assert_eq!(
        canceled["updated"][new_id.as_str().unwrap()]["undoStatus"],
        "canceled"
    );
    let conn = f.built.app_state.db.conn.lock().unwrap();
    assert_eq!(
        conn.query_row("SELECT count(*) FROM smtp_queue", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn submission_batch_pairs_only_matching_emails_and_keeps_item_results() {
    let f = Fixture::new().await;
    let mut emails = Vec::new();
    for subject in ["move", "stop", "new1", "new2"] {
        let blob = f.upload(subject).await;
        let imported = f
            .call(
                "Email/import",
                json!({"emails":{"a":{"blobId":blob,"mailboxIds":{&f.inbox:true}}}}),
            )
            .await;
        emails.push(imported["created"]["a"]["id"].clone());
    }
    let create = |email: &Value, seconds: &str| {
        json!({"emailId":email,"identityId":"1","envelope":{
            "mailFrom":{"email":"alice@example.com","parameters":{"HOLDFOR":seconds}},
            "rcptTo":[{"email":"remote@example.net"}]}})
    };
    let held = f
        .call(
            "EmailSubmission/set",
            json!({"create":{"a":create(&emails[0],"600"),"b":create(&emails[1],"600")}}),
        )
        .await;
    let moving = held["created"]["a"]["id"].as_str().unwrap();
    let stopping = held["created"]["b"]["id"].as_str().unwrap();
    let result = f
        .call(
            "EmailSubmission/set",
            json!({
                "create":{
                    "move":create(&emails[0],"31536001"),
                    "hold1":create(&emails[2],"900"),
                    "hold2":create(&emails[3],"900"),
                    "badref":create(&json!("#missingEmail"),"900")
                },
                "update":{
                    moving:{"undoStatus":"canceled"},
                    stopping:{"undoStatus":"canceled"},
                    "#missingSubmission":{"undoStatus":"canceled"}
                }
            }),
        )
        .await;
    assert_eq!(result["notCreated"]["move"]["type"], "invalidProperties");
    assert_eq!(result["notCreated"]["badref"]["type"], "invalidProperties");
    assert_eq!(result["notUpdated"][moving]["type"], "forbiddenToSend");
    assert_eq!(
        result["notUpdated"]["#missingSubmission"]["type"],
        "notFound"
    );
    assert_eq!(result["updated"][stopping]["undoStatus"], "canceled");
    assert_eq!(result["created"]["hold1"]["undoStatus"], "pending");
    assert_eq!(result["created"]["hold2"]["undoStatus"], "pending");
    let fetched = f
        .call("EmailSubmission/get", json!({"ids":[moving,stopping]}))
        .await;
    assert_eq!(fetched["list"][0]["undoStatus"], "pending");
    assert_eq!(fetched["list"][1]["undoStatus"], "canceled");
}

#[tokio::test]
async fn move_prefers_pending_and_ignores_previously_canceled_submissions() {
    let f = Fixture::new().await;
    let blob = f.upload("move-priority").await;
    let imported = f
        .call(
            "Email/import",
            json!({"emails":{"a":{"blobId":blob,
        "mailboxIds":{&f.inbox:true}}}}),
        )
        .await;
    let email = imported["created"]["a"]["id"].as_str().unwrap();
    let create = json!({"hold":{"emailId":email,"identityId":"1","envelope":{
        "mailFrom":{"email":"alice@example.com","parameters":{"HOLDFOR":"600"}},
        "rcptTo":[{"email":"remote@example.net"}]}}});
    let result = f
        .call("EmailSubmission/set", json!({"create":create}))
        .await;
    let pending = result["created"]["hold"]["id"].as_str().unwrap();
    let canceled = "00000000-0000-0000-0000-000000000001";
    let final_id = "00000000-0000-0000-0000-000000000002";
    for (id, status) in [(canceled, "canceled"), (final_id, "final")] {
        f.built
            .app_state
            .db
            .conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO email_submissions(id,account_id,email_id,envelope_from,undo_status)
             VALUES(?1,1,?2,'alice@example.com',?3)",
                rusqlite::params![id, email, status],
            )
            .unwrap();
    }
    let stop = json!({"undoStatus":"canceled"});
    let moved = f
        .call(
            "EmailSubmission/set",
            json!({
                "update":{final_id:stop,pending:stop,canceled:stop},"create":create
            }),
        )
        .await;
    assert_eq!(moved["created"]["hold"]["undoStatus"], "pending");
    assert_eq!(moved["updated"][pending]["undoStatus"], "canceled");
    assert_eq!(moved["notUpdated"][final_id]["type"], "cannotUnsend");
    let unrelated = f
        .call(
            "EmailSubmission/set",
            json!({
                "update":{canceled:stop},"create":create
            }),
        )
        .await;
    assert_eq!(unrelated["created"]["hold"]["undoStatus"], "pending");
    assert_eq!(unrelated["updated"][canceled]["undoStatus"], "canceled");
}

#[tokio::test]
async fn cannot_stop_a_hold_using_its_creation_reference_in_the_same_call() {
    let f = Fixture::new().await;
    let blob = f.upload("stop-new-hold").await;
    let imported = f
        .call(
            "Email/import",
            json!({"emails":{"a":{"blobId":blob,
        "mailboxIds":{&f.inbox:true}}}}),
        )
        .await;
    let email = &imported["created"]["a"]["id"];
    let result = f
        .call(
            "EmailSubmission/set",
            json!({
                "create":{"hold":{"emailId":email,"identityId":"1","envelope":{
                    "mailFrom":{"email":"alice@example.com","parameters":{"HOLDFOR":"600"}},
                    "rcptTo":[{"email":"remote@example.net"}]}}},
                "update":{"#hold":{"undoStatus":"canceled"}}
            }),
        )
        .await;
    let id = result["created"]["hold"]["id"].as_str().unwrap();
    assert_eq!(result["notUpdated"][id]["type"], "forbidden");
    assert!(
        result["notUpdated"][id]["description"]
            .as_str()
            .unwrap()
            .contains("separate")
    );
    let fetched = f.call("EmailSubmission/get", json!({"ids":[id]})).await;
    assert_eq!(fetched["list"][0]["undoStatus"], "pending");
    let stopped = f
        .call(
            "EmailSubmission/set",
            json!({"update":{id:{"undoStatus":"canceled"}}}),
        )
        .await;
    assert_eq!(stopped["updated"][id]["undoStatus"], "canceled");
}

#[tokio::test]
async fn submission_query_caps_sort_fields_and_total_filter_terms() {
    let f = Fixture::new().await;
    let condition = json!({"undoStatus":"pending"});
    let terms = |n| vec![condition.clone(); n];
    let sort = |n| vec![json!({"property":"sendAt"}); n];
    let valid = f
        .call(
            "EmailSubmission/query",
            json!({
                "sort":sort(3),"filter":{"operator":"OR","conditions":terms(63)}
            }),
        )
        .await;
    assert_eq!(valid["ids"], json!([]));
    let errors = f
        .request(json!([
            ["EmailSubmission/query", {"accountId":"1","sort":sort(4)}, "sort"],
            ["EmailSubmission/query", {"accountId":"1","filter":{"operator":"AND","conditions":[
                {"operator":"OR","conditions":terms(32)},
                {"operator":"OR","conditions":terms(32)}
            ]}}, "filter"]
        ]))
        .await;
    assert_eq!(errors["methodResponses"][0][0], "error");
    assert_eq!(errors["methodResponses"][0][1]["type"], "unsupportedSort");
    assert_eq!(errors["methodResponses"][1][0], "error");
    assert_eq!(errors["methodResponses"][1][1]["type"], "unsupportedFilter");
}

#[tokio::test]
async fn email_import_quota_is_atomic_and_does_not_count_upload_staging() {
    let f = Fixture::new().await;
    let a = f.upload("quota-a").await;
    let b = f.upload("quota-b").await;
    let maild::mailstore::BlobRefLookup::Found(hash) = f
        .built
        .app_state
        .mailstore
        .resolve_blob_ref(1, maild::mailstore::BlobId(a.parse().unwrap()))
        .unwrap()
    else {
        panic!("uploaded blob missing");
    };
    let size = f.built.app_state.mailstore.read_blob(hash).unwrap().len();
    f.built
        .app_state
        .db
        .conn
        .lock()
        .unwrap()
        .execute("UPDATE accounts SET quota = ?1 WHERE id = 1", [size as i64])
        .unwrap();
    let args =
        |blob: &str| json!({"emails": {"a": {"blobId": blob, "mailboxIds": {&f.inbox: true}}}});
    let (first, second) = tokio::join!(
        f.call("Email/import", args(&a)),
        f.call("Email/import", args(&b))
    );
    let (created, refused) = if first["created"].is_null() {
        (second, first)
    } else {
        (first, second)
    };
    assert!(created["created"]["a"]["id"].is_string(), "{created}");
    assert_eq!(refused["notCreated"]["a"]["type"], "overQuota", "{refused}");
    assert_eq!(
        f.call("Email/query", json!({})).await["ids"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn email_import_eai_and_foreign_blobs() {
    let f = Fixture::new().await;
    let raw = "From: Δοκιμή <δοκιμή@example.org>\r\nTo: recipient@example.net\r\nSubject: Unicode café\r\n\r\nΚαλημέρα\r\n";
    let blob = f.upload_message(raw).await;
    let response = f
        .call(
            "Email/import",
            json!({"emails": {"a": {"blobId": blob, "mailboxIds": {&f.inbox: true}}}}),
        )
        .await;
    let created = &response["created"]["a"];
    assert_eq!(created["size"], raw.len());
    let email = f.get(&created["id"]).await;
    assert_eq!(email["subject"], "Unicode café");
    let download = f
        .client
        .get(format!(
            "{}/jmap/blob/{}",
            f.url,
            created["blobId"].as_str().unwrap()
        ))
        .basic_auth("alice@example.com", Some("password"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(download, raw);
    let ms = &f.built.app_state.mailstore;
    ms.ensure_account_set(2).unwrap();
    let bytes = b"From: foreign@example.org\r\nSubject: foreign\r\n\r\nprivate";
    let hash = ms.put_blob(bytes).unwrap();
    let alias = ms
        .create_blob_ref(
            2,
            hash,
            bytes.len() as u64,
            datetime::Utc::now().timestamp_millis() + 3_600_000,
        )
        .unwrap();
    for id in [alias.0.to_string(), mds::blob::hex(&hash)] {
        let response = f
            .call(
                "Email/import",
                json!({"emails": {"a": {"blobId": id, "mailboxIds": {&f.inbox: true}}}}),
            )
            .await;
        assert_eq!(
            response["notCreated"]["a"]["type"], "invalidProperties",
            "{response}"
        );
        assert_eq!(response["oldState"], response["newState"]);
    }
    let empty = f.upload_message("").await;
    let invalid = f
        .call(
            "Email/import",
            json!({"emails": {"a": {"blobId": empty, "mailboxIds": {&f.inbox: true}}}}),
        )
        .await;
    assert_eq!(invalid["notCreated"]["a"]["type"], "invalidEmail");
}

#[tokio::test]
async fn email_import_and_submission_resolve_creation_ids_in_one_request() {
    let f = Fixture::new().await;
    let blob = f.upload("chain").await;
    let identities = f.call("Identity/get", json!({})).await;
    let response = f.request(json!([
        ["Mailbox/set", {"accountId": "1", "create": {"box": {"name": "Imported"}}}, "m"],
        ["Email/import", {"accountId": "1", "emails": {"draft": {"blobId": blob, "mailboxIds": {"#box": true}, "keywords": {"$draft": true}}}}, "i"],
        ["EmailSubmission/set", {"accountId": "1", "create": {"sent": {"emailId": "#draft", "identityId": identities["list"][0]["id"],
            "envelope": {"mailFrom": {"email": "alice@example.com"}, "rcptTo": [{"email": "recipient@example.net"}]}}}}, "s"]
    ])).await;
    let calls = &response["methodResponses"];
    assert!(
        calls[1][1]["created"]["draft"]["id"].is_string(),
        "{response}"
    );
    assert!(
        calls[2][1]["created"]["sent"]["id"].is_string(),
        "{response}"
    );
    assert_eq!(
        response["createdIds"]["draft"],
        calls[1][1]["created"]["draft"]["id"]
    );
    assert_eq!(
        response["createdIds"]["box"],
        calls[0][1]["created"]["box"]["id"]
    );
}

#[tokio::test]
async fn email_import_storage_failure_is_server_fail_and_rolls_back() {
    let f = Fixture::new().await;
    let blob = f.upload("storage-failure").await;
    let set = maild::mailstore::account_id_to_setid(1);
    let ms = &f.built.app_state.mailstore;
    ms.mds()
        .with_set_tx(&set, |tx| {
            tx.tx()
                .execute_batch(
                    "CREATE TRIGGER fail_import BEFORE INSERT ON mail_envelopes BEGIN SELECT RAISE(ABORT, 'fixture storage fault'); END;",
                )
                .map_err(|error| mds::Error::Other(error.to_string()))?;
            Ok(())
        })
        .unwrap();
    let response = f
        .call(
            "Email/import",
            json!({"emails": {"a": {"blobId": blob, "mailboxIds": {&f.inbox: true}}}}),
        )
        .await;
    assert_eq!(
        response["notCreated"]["a"]["type"], "serverFail",
        "{response}"
    );
    assert!(response["created"].is_null());
    assert_eq!(response["oldState"], response["newState"]);
    assert_eq!(f.call("Email/query", json!({})).await["ids"], json!([]));
}

#[cfg(debug_assertions)]
#[tokio::test]
async fn email_import_parser_panic_is_invalid_email_and_service_survives() {
    let f = Fixture::new().await;
    // This existing attachment regression triggers mail-parser's debug-only
    // "Invalid part ID" assertion. Release builds parse the same bytes.
    let raw = "Content-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: message/rfc822\r\n\r\nContent-Type: message/rfc822\r\n\r\nContent-Type: application/octet-stream\r\nContent-Transfer-Encoding: base64\r\n\r\nAP8=\r\n--x--\r\n";
    let blob = f.upload_message(raw).await;
    let response = f
        .call(
            "Email/import",
            json!({"emails": {"a": {"blobId": blob, "mailboxIds": {&f.inbox: true}}}}),
        )
        .await;
    assert_eq!(
        response["notCreated"]["a"]["type"], "invalidEmail",
        "{response}"
    );
    assert!(response["created"].is_null());
    assert_eq!(response["oldState"], response["newState"]);
    assert!(f.import("after-parser-panic").await["created"]["a"]["id"].is_string());
}

#[tokio::test]
async fn email_set_invalid_mime_is_a_property_error() {
    let f = Fixture::new().await;
    let blob = f.upload_message("").await;
    let response = f
        .call(
            "Email/set",
            json!({"create": {"bad": {"blobId": blob, "mailboxIds": {&f.inbox: true}}}}),
        )
        .await;
    assert_eq!(
        response["notCreated"]["bad"]["type"], "invalidProperties",
        "{response}"
    );
    assert_eq!(
        response["notCreated"]["bad"]["properties"],
        json!(["blobId"])
    );
    assert_eq!(response["oldState"], response["newState"]);
}

#[tokio::test]
async fn email_import_null_received_at_uses_received_header_or_server_time() {
    let f = Fixture::new().await;
    let header = f.upload("null-date").await;
    let no_header = f
        .upload_message("Date: Mon, 1 Jan 2024 00:00:00 +0000\r\nFrom: alice@example.com\r\nSubject: no-received\r\n\r\nHello")
        .await;
    let before = datetime::Utc::now().timestamp_millis();
    let response = f.call("Email/import", json!({"emails": {
        "header": {"blobId": header, "mailboxIds": {&f.inbox: true}, "receivedAt": null},
        "clock": {"blobId": no_header, "mailboxIds": {&f.inbox: true}, "receivedAt": null},
        "offset": {"blobId": header, "mailboxIds": {&f.inbox: true}, "receivedAt": "2024-01-01T00:00:00+00:00"}
    }})).await;
    assert_eq!(
        f.get(&response["created"]["header"]["id"]).await["receivedAt"],
        "2024-01-01T00:00:00.000Z"
    );
    let clock = f.get(&response["created"]["clock"]["id"]).await;
    let clock = datetime::DateTime::parse_from_rfc3339(clock["receivedAt"].as_str().unwrap())
        .unwrap()
        .timestamp_millis();
    assert!(clock >= before && clock <= datetime::Utc::now().timestamp_millis());
    assert_eq!(
        response["notCreated"]["offset"]["type"],
        "invalidProperties"
    );
}

// Observe the real SQLite connection, including the executing OS thread. This
// catches accidental synchronous calls on a current-thread async HTTP server.
struct SqlTrace {
    context: Box<TraceContext>,
    ms: std::sync::Arc<maild::mailstore::SqliteMailStore>,
}
struct TraceContext {
    executor: std::thread::ThreadId,
    statements: std::sync::Mutex<Vec<(String, bool)>>,
}
unsafe extern "C" fn trace_statement(
    kind: u32,
    context: *mut std::ffi::c_void,
    statement: *mut std::ffi::c_void,
    _: *mut std::ffi::c_void,
) -> i32 {
    if kind == rusqlite::ffi::SQLITE_TRACE_STMT {
        // SAFETY: SQLite retains the live boxed context until SqlTrace drops;
        // STMT events provide a sqlite3_stmt valid for this callback.
        let context = unsafe { &*(context.cast::<TraceContext>()) };
        let sql = unsafe { rusqlite::ffi::sqlite3_sql(statement.cast()) };
        if !sql.is_null() {
            let sql = unsafe { std::ffi::CStr::from_ptr(sql) }
                .to_string_lossy()
                .into_owned();
            if let Ok(mut statements) = context.statements.lock() {
                statements.push((sql, std::thread::current().id() == context.executor));
            }
        }
    }
    0
}
impl SqlTrace {
    fn new(f: &Fixture) -> Self {
        let mut trace = Self {
            context: Box::new(TraceContext {
                executor: std::thread::current().id(),
                statements: Default::default(),
            }),
            ms: f.built.app_state.mailstore.clone(),
        };
        let context = (&mut *trace.context as *mut TraceContext) as usize;
        trace
            .ms
            .mds()
            .with_set_read(&maild::mailstore::account_id_to_setid(1), |conn| {
                // SAFETY: the guard owns the context and removes the callback before
                // freeing it. with_set_read serialises access to this connection.
                let result = unsafe {
                    rusqlite::ffi::sqlite3_trace_v2(
                        conn.handle(),
                        rusqlite::ffi::SQLITE_TRACE_STMT,
                        Some(trace_statement),
                        context as *mut std::ffi::c_void,
                    )
                };
                assert_eq!(result, rusqlite::ffi::SQLITE_OK);
                Ok(())
            })
            .unwrap();
        trace
    }
    fn assert_off_executor(&self) {
        let statements = self.context.statements.lock().unwrap();
        assert!(!statements.is_empty());
        let blocking = statements
            .iter()
            .filter(|(_, on_executor)| *on_executor)
            .collect::<Vec<_>>();
        assert!(
            blocking.is_empty(),
            "SQLite executed on async executor: {blocking:?}"
        );
    }
}
impl Drop for SqlTrace {
    fn drop(&mut self) {
        self.ms
            .mds()
            .with_set_read(&maild::mailstore::account_id_to_setid(1), |conn| {
                // SAFETY: removing the callback while holding the connection lock
                // ensures no subsequent callback can use the context being freed.
                unsafe {
                    rusqlite::ffi::sqlite3_trace_v2(conn.handle(), 0, None, std::ptr::null_mut());
                }
                Ok(())
            })
            .unwrap();
    }
}

#[tokio::test(flavor = "current_thread")]
async fn email_import_storage_runs_off_async_executor() {
    let f = Fixture::new().await;
    let blob = f.upload("import-thread").await;
    let trace = SqlTrace::new(&f);
    let response = f
        .call(
            "Email/import",
            json!({"emails": {"a": {"blobId": blob, "mailboxIds": {&f.inbox: true}}}}),
        )
        .await;
    assert!(response["created"]["a"]["id"].is_string(), "{response}");
    trace.assert_off_executor();
}

#[tokio::test(flavor = "current_thread")]
async fn email_set_blob_storage_runs_off_async_executor() {
    let f = Fixture::new().await;
    let blob = f.upload("set-thread").await;
    let trace = SqlTrace::new(&f);
    let response = f
        .call(
            "Email/set",
            json!({"create": {"a": {"blobId": blob, "mailboxIds": {&f.inbox: true}}}}),
        )
        .await;
    assert!(response["created"]["a"]["id"].is_string(), "{response}");
    trace.assert_off_executor();
}

#[tokio::test(flavor = "current_thread")]
async fn email_get_batches_optional_threads_off_async_executor_without_writes() {
    let f = Fixture::new().await;
    let a = f.import("thread-a").await["created"]["a"].clone();
    let b = f.import("thread-b").await["created"]["a"].clone();
    let ms = &f.built.app_state.mailstore;
    let set = maild::mailstore::account_id_to_setid(1);
    ms.mds()
        .with_set_tx(&set, |tx| {
            tx.tx()
                .execute(
                    "DELETE FROM mail_threads WHERE item_id = ?1",
                    [b["id"].as_str().unwrap()],
                )
                .map_err(|e| mds::Error::Other(e.to_string()))?;
            Ok(())
        })
        .unwrap();
    // A plain reader succeeds on a query-only connection. BEGIN IMMEDIATE from
    // with_set_tx would fail here even if it contained only SELECT statements.
    ms.mds()
        .with_set_read(&set, |conn| {
            conn.execute_batch("PRAGMA query_only=ON").unwrap();
            Ok(())
        })
        .unwrap();
    assert!(
        ms.thread_for_email(1, mds::ItemId(b["id"].as_str().unwrap().parse().unwrap()))
            .unwrap()
            .is_none()
    );
    ms.mds()
        .with_set_read(&set, |conn| {
            conn.execute_batch("PRAGMA query_only=OFF").unwrap();
            Ok(())
        })
        .unwrap();
    let trace = SqlTrace::new(&f);
    let response = f
        .call(
            "Email/get",
            json!({"ids": [a["id"], b["id"]], "properties": ["id", "threadId"]}),
        )
        .await;
    assert_eq!(response["list"][0]["threadId"], a["threadId"]);
    assert!(response["list"][1]["threadId"].is_null(), "{response}");
    trace.assert_off_executor();
    let statements = trace.context.statements.lock().unwrap();
    assert_eq!(
        statements
            .iter()
            .filter(|(sql, _)| sql.contains("FROM mail_threads"))
            .count(),
        1,
        "{statements:?}"
    );
}

#[tokio::test]
async fn duplicate_import_into_other_mailboxes_preserves_existing_email() {
    let f = Fixture::new().await;
    let first = f.import("different-memberships").await;
    let id = &first["created"]["a"]["id"];
    let before = f.get(id).await;
    let blob = f.upload("different-memberships").await;
    let response = f.call("Email/import", json!({"emails": {"b": {"blobId": blob, "mailboxIds": {&f.archive: true}, "keywords": {"$seen": true}, "receivedAt": "2025-01-01T00:00:00Z"}}})).await;
    assert_eq!(
        response["notCreated"]["b"],
        json!({"type": "alreadyExists", "existingId": id})
    );
    assert_eq!(response["oldState"], response["newState"]);
    assert_eq!(f.get(id).await, before);
}

#[tokio::test]
async fn creation_references_cover_same_call_parent_update_destroy_and_errors() {
    let f = Fixture::new().await;
    let blob = f.upload("references").await;
    let response = f.request(json!([
        ["Mailbox/set", {"accountId": "1", "create": {
            "a-child": {"name": "Child", "parentId": "#z-parent"},
            "z-parent": {"name": "Parent"}, "bad": {"name": "Bad", "parentId": "#absent"}
        }, "update": {"#a-child": {"name": "Renamed"}, "#absent": {"name": "No"}}, "destroy": ["#absent"]}, "m"],
        ["Email/set", {"accountId": "1", "create": {"email": {"blobId": blob, "mailboxIds": {"#a-child": true}}},
            "update": {"#email": {"keywords/$seen": true}, "#absent": {"keywords/$seen": true}}, "destroy": ["#absent"]}, "e"]
    ])).await;
    let calls = &response["methodResponses"];
    let child = &calls[0][1]["created"]["a-child"]["id"];
    assert!(child.is_string(), "{response}");
    assert!(
        calls[0][1]["updated"]
            .as_object()
            .unwrap()
            .contains_key(child.as_str().unwrap())
    );
    assert_eq!(
        calls[0][1]["notCreated"]["bad"]["type"],
        "invalidProperties"
    );
    assert_eq!(calls[0][1]["notUpdated"]["#absent"]["type"], "notFound");
    assert_eq!(calls[0][1]["notDestroyed"]["#absent"]["type"], "notFound");
    let id = &calls[1][1]["created"]["email"]["id"];
    assert_eq!(f.get(id).await["keywords"]["$seen"], true, "{response}");
    let boxes = f.call("Mailbox/get", json!({"ids": [child]})).await;
    assert_eq!(boxes["list"][0]["name"], "Renamed");
    assert_eq!(
        boxes["list"][0]["parentId"],
        calls[0][1]["created"]["z-parent"]["id"]
    );
    let destroyed = f
        .request(json!([
            ["Email/set", {"accountId": "1", "destroy": ["#email"]}, "d"],
        ]))
        .await;
    // Creation ids are request-local: a later request must reject the old ref.
    assert_eq!(
        destroyed["methodResponses"][0][1]["notDestroyed"]["#email"]["type"],
        "notFound"
    );
    let created_destroyed = f.request(json!([["Mailbox/set", {"accountId": "1", "create": {"temp": {"name": "Temporary"}}, "destroy": ["#temp"]}, "t"]])).await;
    assert_eq!(
        created_destroyed["methodResponses"][0][1]["destroyed"],
        json!([created_destroyed["createdIds"]["temp"]])
    );
}

#[tokio::test]
async fn creation_references_resolve_calendar_contact_and_all_set_target_ids() {
    let f = Fixture::new().await;
    let response = f.request(json!([
        ["Calendar/set", {"accountId": "1", "create": {"cal": {"name": "Calendar"}}, "update": {"#cal": {"name": "Renamed"}}, "destroy": ["#absent"]}, "c"],
        ["CalendarEvent/set", {"accountId": "1", "create": {"ev": {"calendarId": "#cal", "title": "#literal", "start": "2027-01-01T10:00:00Z"}, "bad-ev": {"calendarId": "#absent"}}, "update": {"#ev": {"title": "Changed"}}}, "e"],
        ["AddressBook/set", {"accountId": "1", "create": {"book": {"name": "Book"}}, "update": {"#book": {"name": "Renamed"}}}, "b"],
        ["Contact/set", {"accountId": "1", "create": {"person": {"addressBookId": "#book", "fullName": "#literal"}, "bad-person": {"addressBookId": "#absent"}}, "update": {"#person": {"fullName": "Changed"}}}, "p"],
        ["CalendarEvent/set", {"accountId": "1", "destroy": ["#ev", "#absent"]}, "ed"],
        ["Contact/set", {"accountId": "1", "destroy": ["#person", "#absent"]}, "pd"],
        ["VacationResponse/set", {"accountId": "1", "update": {"#absent": {"isEnabled": true}}}, "v"]
    ])).await;
    for (index, creation) in [(0, "cal"), (1, "ev"), (2, "book"), (3, "person")] {
        let call = &response["methodResponses"][index][1];
        let id = call["created"][creation]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{response}"));
        assert!(
            call["updated"].as_object().unwrap().contains_key(id),
            "{response}"
        );
    }
    assert_eq!(
        response["methodResponses"][1][1]["notCreated"]["bad-ev"]["properties"],
        json!(["calendarId"])
    );
    assert_eq!(
        response["methodResponses"][3][1]["notCreated"]["bad-person"]["properties"],
        json!(["addressBookId"])
    );
    for index in [0, 4, 5] {
        assert_eq!(
            response["methodResponses"][index][1]["notDestroyed"]["#absent"]["type"],
            "notFound"
        );
    }
    for (index, key) in [(4, "ev"), (5, "person")] {
        assert_eq!(
            response["methodResponses"][index][1]["destroyed"],
            json!([response["createdIds"][key]])
        );
    }
    assert_eq!(
        response["methodResponses"][6][1]["notUpdated"]["#absent"]["type"],
        "notFound"
    );
}

#[tokio::test]
async fn submission_success_references_modify_only_the_successful_submissions_email() {
    let f = Fixture::new().await;
    let blob = f.upload("success-actions").await;
    let identities = f.call("Identity/get", json!({})).await;
    let response = f.request(json!([
        ["Mailbox/set", {"accountId": "1", "create": {"destination": {"name": "Sent fixture"}}}, "m"],
        ["Email/import", {"accountId": "1", "emails": {"draft": {"blobId": blob, "mailboxIds": {&f.inbox: true}, "keywords": {"$draft": true}}}}, "i"],
        ["EmailSubmission/set", {"accountId": "1", "create": {
            "sent": {"emailId": "#draft", "identityId": identities["list"][0]["id"]},
            "bad": {"emailId": "#absent"}
        }, "onSuccessUpdateEmail": {"#sent": {"keywords/$draft": null, "keywords/$seen": true, "mailboxIds/#destination": true, format!("mailboxIds/{}", f.inbox): null}}, "onSuccessDestroyEmail": ["#bad"]}, "s"]
    ])).await;
    let calls = &response["methodResponses"];
    assert_eq!(calls[2][0], "EmailSubmission/set", "{response}");
    assert_eq!(
        calls[2][1]["notCreated"]["bad"]["type"],
        "invalidProperties"
    );
    assert_eq!(calls[3][0], "Email/set", "{response}");
    assert_eq!(calls[3][2], "s");
    assert!(
        calls[3][1]["updated"]
            .as_object()
            .is_some_and(|m| m.contains_key(response["createdIds"]["draft"].as_str().unwrap())),
        "{response}"
    );
    let got = f.get(&response["createdIds"]["draft"]).await;
    assert_eq!(got["keywords"]["$seen"], true);
    assert!(got["keywords"]["$draft"].is_null());
    assert_eq!(
        got["mailboxIds"][response["createdIds"]["destination"].as_str().unwrap()],
        true
    );
    let destroy = f.request(json!([
        ["EmailSubmission/set", {"accountId": "1", "create": {"sent": {"emailId": response["createdIds"]["draft"]}}, "onSuccessDestroyEmail": ["#sent"]}, "d"]
    ])).await;
    assert_eq!(destroy["methodResponses"][1][0], "Email/set", "{destroy}");
    assert_eq!(
        destroy["methodResponses"][1][1]["destroyed"],
        json!([response["createdIds"]["draft"]])
    );
}

#[tokio::test]
async fn round2_set_rejects_malformed_arguments_before_any_write() {
    let f = Fixture::new().await;
    let methods = [
        "Email/set",
        "Mailbox/set",
        "EmailSubmission/set",
        "Calendar/set",
        "CalendarEvent/set",
        "AddressBook/set",
        "Contact/set",
        "VacationResponse/set",
    ];
    let invalid = [
        json!({"create": "x"}),
        json!({"create": []}),
        json!({"create": {"a": 42}}),
        json!({"update": "x"}),
        json!({"update": []}),
        json!({"update": {"a": null}}),
        json!({"destroy": "x"}),
        json!({"destroy": {}}),
        json!({"destroy": [42]}),
        json!({"destroy": ["#missing", false]}),
        json!({"ifInState": 42}),
    ];
    for method in methods {
        for mut args in invalid.clone() {
            args["accountId"] = "1".into();
            let response = f.request(json!([[method, args, "bad"]])).await;
            assert_eq!(
                response["methodResponses"][0][0], "error",
                "{method}: {response}"
            );
            assert_eq!(
                response["methodResponses"][0][1]["type"], "invalidArguments",
                "{method}: {response}"
            );
        }
        // Omitted and explicitly null arguments both mean no operation.
        f.call(
            method,
            json!({"create": null, "update": null, "destroy": null, "ifInState": null}),
        )
        .await;
    }
    for args in [
        json!({"onSuccessUpdateEmail": []}),
        json!({"onSuccessUpdateEmail": {"#a": 42}}),
        json!({"onSuccessDestroyEmail": [null]}),
    ] {
        let response = f
            .request(json!([["EmailSubmission/set", args, "bad"]]))
            .await;
        assert_eq!(response["methodResponses"][0][0], "error", "{response}");
        assert_eq!(
            response["methodResponses"][0][1]["type"], "invalidArguments",
            "{response}"
        );
    }
    let before = f.call("Mailbox/get", json!({})).await;
    let response = f
        .request(json!([["Mailbox/set", {"accountId": "1",
        "create": {"must-not-run": {"name": "Malformed request"}}, "destroy": [42]
    }, "mixed"]]))
        .await;
    assert_eq!(
        response["methodResponses"][0][1]["type"], "invalidArguments",
        "{response}"
    );
    assert_eq!(f.call("Mailbox/get", json!({})).await, before);
}

#[tokio::test]
async fn round2_submission_actions_ignore_ids_without_successful_operations() {
    let f = Fixture::new().await;
    let prior = f.import("prior-submission").await["created"]["a"]["id"].clone();
    let email = f.import("current-submission").await["created"]["a"]["id"].clone();
    // The first call creates a real existing submission. Its creation reference
    // is still in scope for the second call, but has no operation in that call.
    let response = f.request(json!([
        ["EmailSubmission/set", {"accountId": "1", "create": {"earlier": {"emailId": prior}}, "onSuccessUpdateEmail": {}}, "prior"],
        ["EmailSubmission/set", {"accountId": "1", "create": {
            "sent": {"emailId": email}, "failed": {"emailId": "#absent"}
        }, "onSuccessUpdateEmail": {
            "#sent": {"keywords/$seen": true}, "#earlier": {"keywords/$flagged": true},
            "#failed": {"keywords/$flagged": true}, "#unknown": {"keywords/$flagged": true}
        }, "onSuccessDestroyEmail": ["#earlier", "#failed", "#unknown"]}, "current"]
    ])).await;
    let calls = response["methodResponses"].as_array().unwrap();
    assert_eq!(calls.len(), 3, "{response}");
    assert_eq!(calls[2][0], "Email/set", "{response}");
    assert_eq!(calls[2][2], "current");
    assert!(calls[2][1]["notUpdated"].is_null(), "{response}");
    assert!(calls[2][1]["notDestroyed"].is_null(), "{response}");
    assert_eq!(
        calls[2][1]["updated"],
        json!({email.as_str().unwrap(): null})
    );
    assert_eq!(f.get(&email).await["keywords"]["$seen"], true);
    assert!(f.get(&prior).await["keywords"]["$flagged"].is_null());
    let existing = &calls[0][1]["created"]["earlier"]["id"];
    assert!(existing.is_string(), "{response}");
    let ignored = f.request(json!([["EmailSubmission/set", {"accountId": "1",
        "onSuccessUpdateEmail": {existing.as_str().unwrap(): {"keywords/$flagged": true}, "#unknown": {}},
        "onSuccessDestroyEmail": [existing, "#unknown"]
    }, "ignored"]])).await;
    assert_eq!(
        ignored["methodResponses"].as_array().unwrap().len(),
        1,
        "{ignored}"
    );
    assert!(f.get(&prior).await["keywords"]["$flagged"].is_null());
}

#[tokio::test]
async fn round2_set_if_in_state_fences_every_stage_at_the_initial_state() {
    let f = Fixture::new().await;
    let email = f.import("state-existing").await["created"]["a"]["id"].clone();
    let blob = f.upload("state-create").await;
    let calendar = f
        .call(
            "Calendar/set",
            json!({"create": {"a": {"name": "Calendar"}}}),
        )
        .await["created"]["a"]["id"]
        .clone();
    let book = f
        .call(
            "AddressBook/set",
            json!({"create": {"a": {"name": "Book"}}}),
        )
        .await["created"]["a"]["id"]
        .clone();
    let cases = [
        (
            "Mailbox",
            json!({"create": {"a": {"name": "Must not create"}}, "update": {&f.inbox: {"name": "Must not update"}}, "destroy": [&f.archive]}),
        ),
        (
            "Email",
            json!({"create": {"a": {"blobId": blob, "mailboxIds": {&f.inbox: true}}}, "update": {email.as_str().unwrap(): {"keywords/$seen": true}}, "destroy": [email]}),
        ),
        (
            "Calendar",
            json!({"create": {"a": {"name": "Must not create"}}, "update": {calendar.as_str().unwrap(): {"name": "Must not update"}}, "destroy": [calendar]}),
        ),
        (
            "CalendarEvent",
            json!({"create": {"a": {"calendarId": calendar, "title": "Must not create"}}}),
        ),
        (
            "AddressBook",
            json!({"create": {"a": {"name": "Must not create"}}, "update": {book.as_str().unwrap(): {"name": "Must not update"}}, "destroy": [book]}),
        ),
        (
            "Contact",
            json!({"create": {"a": {"addressBookId": book, "fullName": "Must not create"}}}),
        ),
        (
            "VacationResponse",
            json!({"update": {"singleton": {"isEnabled": true, "textBody": "Must not update"}}}),
        ),
        (
            "EmailSubmission",
            json!({"create": {"a": {"emailId": email}}, "onSuccessDestroyEmail": ["#a"]}),
        ),
    ];
    for (kind, mut args) in cases {
        let get = format!("{kind}/get");
        let before = f.call(&get, json!({})).await;
        args["accountId"] = "1".into();
        args["ifInState"] = "stale-state".into();
        let response = f
            .request(json!([[format!("{kind}/set"), args, "stale"]]))
            .await;
        assert_eq!(
            response["methodResponses"].as_array().unwrap().len(),
            1,
            "{response}"
        );
        assert_eq!(
            response["methodResponses"][0][0], "error",
            "{kind}: {response}"
        );
        assert_eq!(
            response["methodResponses"][0][1]["type"], "stateMismatch",
            "{kind}: {response}"
        );
        assert_eq!(
            f.call(&get, json!({})).await,
            before,
            "{kind} changed on stateMismatch"
        );
        assert_eq!(response["createdIds"], json!({}), "{response}");
    }
    // The matching guard is checked only at the start. The creates advance
    // state; update and destroy must still run against those created ids.
    let initial = f.call("Mailbox/get", json!({})).await["state"].clone();
    let changed = f
        .call(
            "Mailbox/set",
            json!({"ifInState": initial,
                "create": {"keep": {"name": "Before"}, "remove": {"name": "Temporary"}},
                "update": {"#keep": {"name": "After"}}, "destroy": ["#remove"]
            }),
        )
        .await;
    assert_eq!(changed["oldState"], initial);
    assert_ne!(changed["newState"], initial);
    let kept = &changed["created"]["keep"]["id"];
    assert_eq!(changed["updated"], json!({kept.as_str().unwrap(): null}));
    assert_eq!(
        changed["destroyed"],
        json!([changed["created"]["remove"]["id"]])
    );
    assert_eq!(
        f.call("Mailbox/get", json!({"ids": [kept]})).await["list"][0]["name"],
        "After"
    );
}
