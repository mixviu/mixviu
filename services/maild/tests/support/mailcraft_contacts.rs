// SPDX-License-Identifier: MIT OR Apache-2.0
//! The same independent client's contacts lifecycle on maild and its control.
use super::*;

async fn contacts<H: HttpExchange>(
    c: &Connection<H>,
    session: &str,
    ops: Value,
    places: Value,
) -> Vec<Value> {
    let request = serde_json::from_value(json!({"account":1,"email":ALICE,"session":session,
        "window":100,"listFolders":true,"scope":"all","contacts":{"ops":ops,"places":places}}))
    .unwrap();
    let mut pieces = Vec::new();
    mailcraft_jmap::sync_mail(c, &request, &AtomicBool::new(false), &mut |p| {
        pieces.push(serde_json::to_value(p).unwrap())
    })
    .await;
    let last = pieces.last().expect("completion");
    assert_eq!(last["whole"], true, "{pieces:?}");
    assert!(
        pieces
            .iter()
            .all(|p| p["errors"].as_array().is_none_or(Vec::is_empty)),
        "{pieces:?}"
    );
    pieces
}

fn downloads(p: &[Value]) -> Vec<Value> {
    p.iter()
        .flat_map(|p| p["contacts"].as_array().into_iter().flatten().cloned())
        .collect()
}

fn places(p: &[Value]) -> Value {
    let ds = downloads(p);
    assert_eq!(ds.len(), 1, "one address book: {ds:?}");
    assert!(!ds[0]["delta"].as_str().unwrap().is_empty());
    json!([{"owner":"own","state":ds[0]["delta"],"books":[ds[0]["folder"]["id"].as_str().unwrap_or("")]}])
}

fn seeds(book: &str) -> Vec<Value> {
    vec![
        json!({"@type":"Card","version":"1.0","uid":"unicode","kind":"individual",
        "addressBookIds":{book:true},"name":{"full":"Zoë 山田","components":[{"kind":"given","value":"Zoë"},{"kind":"surname","value":"山田"}]}}),
        json!({"@type":"Card","version":"1.0","uid":"channels","kind":"individual","addressBookIds":{book:true},
        "name":{"full":"Sam Channels"},"emails":{"e":{"address":"sam@example.com","label":"work"}},
        "phones":{"p":{"number":"+61 7 5550 0100","label":"home"}}}),
    ]
}

fn assert_seeds(p: &[Value]) {
    let ds = downloads(p);
    assert_eq!(ds.len(), 1, "{ds:?}");
    assert_eq!(ds[0]["complete"], true);
    let cards = ds[0]["contacts"].as_array().unwrap();
    assert_eq!(cards.len(), 2, "{cards:?}");
    let zoe = cards
        .iter()
        .find(|c| c["displayName"] == "Zoë 山田")
        .expect("Unicode card");
    assert_eq!(zoe["first"], "Zoë");
    assert_eq!(zoe["last"], "山田");
    let sam = cards
        .iter()
        .find(|c| c["displayName"] == "Sam Channels")
        .unwrap();
    assert_eq!(
        sam["emails"],
        json!([{"label":"work","value":"sam@example.com"}])
    );
    assert_eq!(
        sam["phones"],
        json!([{"label":"home","value":"+61 7 5550 0100"}])
    );
}

async fn operate<H: HttpExchange>(
    c: &Connection<H>,
    session: &str,
    kind: &str,
    remote: &str,
    name: &str,
) -> String {
    let p = contacts(
        c,
        session,
        json!([{"kind":kind,"contact":7,"remote":remote,"fields":["displayName"],
        "values":{"displayName":name,"emails":[{"label":"work","value":"new@example.com"}]}}]),
        json!([]),
    )
    .await;
    let outcomes: Vec<&Value> = p
        .iter()
        .filter_map(|p| p.get("contactsSent"))
        .flat_map(|p| p["outcomes"].as_array().into_iter().flatten())
        .collect();
    assert_eq!(outcomes.len(), 1, "{p:?}");
    assert_eq!(outcomes[0]["result"], "done", "{p:?}");
    outcomes[0]["remote"].as_str().unwrap().to_string()
}

fn assert_delta(p: &[Value], id: &str) {
    let ds = downloads(p);
    assert_eq!(ds.len(), 1, "{ds:?}");
    assert_eq!(
        ds[0]["complete"], false,
        "incremental, no full-read fallback"
    );
    let cards = ds[0]["contacts"].as_array().unwrap();
    assert_eq!(cards.len(), 1, "only changed card: {cards:?}");
    assert_eq!(cards[0]["id"], id);
    assert_eq!(cards[0]["displayName"], "Changed elsewhere");
}

#[tokio::test]
async fn stand_in_contacts_control() -> Result<()> {
    use mailcraft_jmap::standin::{ACCOUNT, SESSION, StandIn, TOKEN};
    let server = StandIn::new();
    server.with(|d| {
        d.mailbox("Inbox", None, Some("inbox"));
        d.contacts.on = true;
        let book = d.contacts.book(ACCOUNT, "Contacts", true);
        for card in seeds(&book) {
            d.contacts.card(ACCOUNT, card);
        }
    });
    let c = Connection::connect(server, SESSION, Credentials::bearer(TOKEN)?).await?;
    let p = contacts(&c, SESSION, json!([]), json!([])).await;
    assert_seeds(&p);
    let id = operate(&c, SESSION, "create", "", "Created here").await;
    c.http()
        .with(|d| assert_eq!(d.contacts.get(&id).unwrap()["name"]["full"], "Created here"));
    operate(&c, SESSION, "change", &id, "Edited here").await;
    c.http()
        .with(|d| assert_eq!(d.contacts.get(&id).unwrap()["name"]["full"], "Edited here"));
    let p = contacts(&c, SESSION, json!([]), json!([])).await;
    c.http().with(|d| {
        assert!(
            d.contacts
                .change(&id, "name", json!({"full":"Changed elsewhere"}))
        )
    });
    let before = c.http().calls().len();
    assert_delta(&contacts(&c, SESSION, json!([]), places(&p)).await, &id);
    let calls = c.http().calls();
    assert!(calls[before..].iter().any(|m| m == "ContactCard/changes"));
    assert!(!calls[before..].iter().any(|m| m == "ContactCard/query"));
    operate(&c, SESSION, "delete", &id, "").await;
    c.http().with(|d| assert!(d.contacts.get(&id).is_none()));
    Ok(())
}

async fn dav(router: &Router, method: &str, path: &str, body: &str) -> (u16, String) {
    use base64::Engine;
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("{ALICE}:{PASSWORD}"));
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("authorization", format!("Basic {auth}"))
                .header("content-type", "text/vcard")
                .body(Body::from(body.to_owned()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

async fn call(c: &Connection<RouterExchange>, method: &str, mut args: Value) -> Value {
    args["accountId"] = c.client().account_id().as_str().into();
    let mut request = mailcraft_jmap::ApiRequest::new();
    request.using("urn:ietf:params:jmap:contacts").unwrap();
    let id = request
        .add_call(method, args.as_object().unwrap().clone())
        .unwrap();
    let mut response = c.client().call(c.http(), &request).await.unwrap();
    Value::Object(response.take_named(&id, method).unwrap())
}

#[tokio::test]
async fn maild_contacts_and_carddav_bridge() -> Result<()> {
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
    create_account(&built, ALICE).await?;
    let c = Connection::connect(
        RouterExchange {
            router: built.router.clone(),
            emails: RefCell::new(Vec::new()),
            calls: RefCell::new(Vec::new()),
        },
        SESSION,
        Credentials::basic(ALICE, PASSWORD)?,
    )
    .await?;
    let books = call(&c, "AddressBook/get", json!({})).await;
    let book = books["list"][0]["id"].as_str().expect("default book");
    for card in seeds(book) {
        let made = call(&c, "ContactCard/set", json!({"create":{"seed":card}})).await;
        assert!(made["created"]["seed"]["id"].is_string(), "{made}");
    }
    let p = contacts(&c, SESSION, json!([]), json!([])).await;
    assert_seeds(&p);
    let id = operate(&c, SESSION, "create", "", "Created here").await;
    let card = call(&c, "ContactCard/get", json!({"ids":[id]})).await;
    let uid = card["list"][0]["uid"].as_str().unwrap();
    let path = format!("/dav/addressbooks/1/{book}/{uid}.vcf");
    let (status, text) = dav(&built.router, "GET", &path, "").await;
    assert_eq!(status, 200);
    assert!(
        text.contains("Created here") && text.contains("new@example.com"),
        "{text}"
    );
    operate(&c, SESSION, "change", &id, "Edited here").await;
    let (status, text) = dav(&built.router, "GET", &path, "").await;
    assert_eq!(status, 200);
    assert!(
        text.contains("Edited here") && text.contains("new@example.com"),
        "{text}"
    );
    let p = contacts(&c, SESSION, json!([]), json!([])).await;
    let (status, text) = dav(
        &built.router,
        "PUT",
        &path,
        &format!(
            "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:{uid}\r\nFN:Changed elsewhere\r\nEND:VCARD\r\n"
        ),
    )
    .await;
    assert!(matches!(status, 200..=299), "{status}: {text}");
    let before = c.http().calls.borrow().len();
    assert_delta(&contacts(&c, SESSION, json!([]), places(&p)).await, &id);
    let calls = c.http().calls.borrow()[before..].to_vec();
    assert!(calls.iter().any(|m| m[0] == "ContactCard/changes"));
    assert!(!calls.iter().any(|m| m[0] == "ContactCard/query"));
    operate(&c, SESSION, "delete", &id, "").await;
    assert_eq!(dav(&built.router, "GET", &path, "").await.0, 404);
    assert_eq!(
        call(&c, "ContactCard/get", json!({"ids":[id]})).await["notFound"],
        json!([id])
    );
    Ok(())
}
