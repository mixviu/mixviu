// SPDX-License-Identifier: MIT OR Apache-2.0
//! The same independent client's contacts lifecycle on maild and its control.
use super::*;
use mailcraft_dav::{
    answer::Multistatus,
    href::TrustedOrigin,
    http::{HttpRequest as DavRequest, HttpResponse as DavResponse, Secret},
    request::{Endpoint, Kind},
    status::{Verdict, classify},
};
use mailcraft_jmap::{ApiRequest, CallFailure, MethodErrorKind};
use maild::runtime::BuiltMaild;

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
    json!([{"owner":"own","state":ds[0]["delta"],"books":[ds[0]["folder"]["id"].as_str().expect("downloaded book id")]}])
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

fn assert_gone(p: &[Value], id: &str, old_state: &str) {
    let ds = downloads(p);
    assert_eq!(ds.len(), 1, "{ds:?}");
    assert_eq!(ds[0]["complete"], false, "{ds:?}");
    assert!(ds[0]["contacts"].as_array().is_none_or(Vec::is_empty));
    assert_eq!(ds[0]["gone"], json!([id]));
    assert_ne!(ds[0]["delta"].as_str().expect("new state"), old_state);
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
    let p = contacts(&c, SESSION, json!([]), json!([])).await;
    let old_state = downloads(&p)[0]["delta"].as_str().unwrap().to_owned();
    operate(&c, SESSION, "delete", &id, "").await;
    c.http().with(|d| assert!(d.contacts.get(&id).is_none()));
    assert_gone(
        &contacts(&c, SESSION, json!([]), places(&p)).await,
        &id,
        &old_state,
    );
    Ok(())
}

async fn dav(router: &Router, request: DavRequest) -> Result<DavResponse> {
    let url: axum::http::Uri = request.url().parse()?;
    let mut builder = Request::builder()
        .method(request.method().as_str())
        .uri(url.path_and_query().expect("DAV path").as_str());
    for (name, value) in request.fields() {
        builder = builder.header(name, value);
    }
    let response = router
        .clone()
        .oneshot(builder.body(Body::from(request.body().to_vec()))?)
        .await?;
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, request.max_response_bytes()).await?;
    let mut response = DavResponse::new(parts.status.as_u16(), bytes.to_vec());
    for (name, value) in parts.headers.iter() {
        if let Ok(value) = value.to_str() {
            response = response.with_field(name.as_str(), value);
        }
    }
    Ok(response)
}

fn endpoint(email: &str) -> Result<Endpoint> {
    Ok(Endpoint::new(
        TrustedOrigin::from_account_settings(SESSION)?,
        Some(Secret::basic(email, PASSWORD)?),
    ))
}

fn assert_status(response: &DavResponse, expected: u16) {
    assert_eq!(
        response.status(),
        expected,
        "{}",
        String::from_utf8_lossy(response.body())
    );
}

fn read_vcard(response: &DavResponse) -> Result<&str> {
    assert_status(response, 200);
    assert_eq!(
        response
            .header("content-type")
            .and_then(|h| h.split(';').next()),
        Some("text/vcard")
    );
    std::str::from_utf8(response.body())
        .map_err(|err| anyhow!("invalid UTF-8 CardDAV response: {err}"))
}

async fn multistatus(
    router: &Router,
    endpoint: &Endpoint,
    request: DavRequest,
) -> Result<Multistatus> {
    let url = request.url().to_owned();
    let response = dav(router, request).await?;
    assert_status(&response, 207);
    let listing = Multistatus::parse(response.body(), endpoint.origin(), &url)?;
    assert!(!listing.truncated && !listing.capped && listing.skipped == 0);
    Ok(listing)
}

async fn collection(router: &Router, endpoint: &Endpoint, book: &str) -> Result<String> {
    let redirect = dav(router, endpoint.propfind_principal("/.well-known/carddav")?).await?;
    assert_status(&redirect, 301);
    let root = redirect.header("location").expect("CardDAV redirect");
    let principals = multistatus(router, endpoint, endpoint.propfind_principal(root)?).await?;
    let principal = principals
        .entries
        .iter()
        .find_map(|item| item.principal.as_deref())
        .expect("current-user-principal");
    let homes = multistatus(router, endpoint, endpoint.propfind_homes(principal)?).await?;
    let home = homes
        .entries
        .iter()
        .flat_map(|item| &item.addressbook_homes)
        .next()
        .expect("addressbook-home-set");
    let books = multistatus(router, endpoint, endpoint.propfind_collections(home)?).await?;
    Ok(books
        .entries
        .into_iter()
        .find(|item| {
            item.is_addressbook && item.href.trim_end_matches('/').rsplit('/').next() == Some(book)
        })
        .expect("JMAP book in CardDAV discovery")
        .href)
}

fn card_url(endpoint: &Endpoint, book: &str, uid: &str) -> Result<String> {
    Ok(endpoint.resolve(&format!("{}/{uid}.vcf", book.trim_end_matches('/')))?)
}

fn vcard(uid: &str, name: &str) -> String {
    format!("BEGIN:VCARD\r\nVERSION:4.0\r\nUID:{uid}\r\nFN:{name}\r\nEND:VCARD\r\n")
}

fn contact_request() -> ApiRequest {
    let mut request = ApiRequest::new();
    request.using("urn:ietf:params:jmap:contacts").unwrap();
    request
}

async fn call(c: &Connection<RouterExchange>, method: &str, mut args: Value) -> Value {
    args["accountId"] = c.client().account_id().as_str().into();
    let mut request = contact_request();
    let id = request
        .add_call(method, args.as_object().unwrap().clone())
        .unwrap();
    let mut response = c.client().call(c.http(), &request).await.unwrap();
    Value::Object(response.take_named(&id, method).unwrap())
}

async fn fixture() -> Result<(tempfile::TempDir, BuiltMaild)> {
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
    create_account(&built, BOB).await?;
    Ok((tmp, built))
}

async fn connect(router: &Router, email: &str) -> Result<Connection<RouterExchange>> {
    Ok(Connection::connect(
        RouterExchange {
            router: router.clone(),
            emails: RefCell::new(Vec::new()),
            calls: RefCell::new(Vec::new()),
        },
        SESSION,
        Credentials::basic(email, PASSWORD)?,
    )
    .await?)
}

fn default_book(books: &Value) -> &str {
    let mut defaults = books["list"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|book| book["isDefault"] == true);
    let book = defaults.next().expect("default book");
    assert!(defaults.next().is_none(), "multiple default books");
    book["id"].as_str().expect("default book id")
}

async fn state(c: &Connection<RouterExchange>, kind: &str) -> String {
    let answer = call(c, &format!("{kind}/get"), json!({"ids":[]})).await;
    let state = answer["state"].as_str().expect("JMAP state string");
    assert!(!state.is_empty(), "{kind}/get returned empty state");
    state.to_owned()
}

async fn assert_deletion(c: &Connection<RouterExchange>, kind: &str, old_state: &str, id: &str) {
    let answer = call(
        c,
        &format!("{kind}/changes"),
        json!({"sinceState":old_state}),
    )
    .await;
    let change: wire::ChangesResponse = decode(&answer);
    assert_eq!(change.account_id.as_str(), c.client().account_id().as_str());
    assert_eq!(change.old_state, old_state);
    assert_ne!(change.new_state, old_state);
    assert_eq!(change.new_state, state(c, kind).await);
    assert!(!change.has_more_changes);
    assert!(change.created.is_empty() && change.updated.is_empty());
    assert_eq!(change.destroyed.len(), 1);
    assert_eq!(change.destroyed[0].as_str(), id);
    assert_eq!(
        call(c, &format!("{kind}/get"), json!({"ids":[id]})).await["notFound"],
        json!([id])
    );
}

#[tokio::test]
async fn maild_contacts_and_carddav_bridge() -> Result<()> {
    let (_tmp, built) = fixture().await?;
    let router = &built.router;
    let c = connect(router, ALICE).await?;
    let books = call(&c, "AddressBook/get", json!({})).await;
    let book = default_book(&books);
    for card in seeds(book) {
        let made = call(&c, "ContactCard/set", json!({"create":{"seed":card}})).await;
        assert!(made["created"]["seed"]["id"].is_string(), "{made}");
    }
    let p = contacts(&c, SESSION, json!([]), json!([])).await;
    assert_seeds(&p);
    let id = operate(&c, SESSION, "create", "", "Created here").await;
    let card = call(&c, "ContactCard/get", json!({"ids":[id]})).await;
    let uid = card["list"][0]["uid"].as_str().unwrap();
    let endpoint = endpoint(ALICE)?;
    let collection = collection(router, &endpoint, book).await?;
    let url = card_url(&endpoint, &collection, uid)?;
    let response = dav(router, endpoint.get(&url)?).await?;
    let text = read_vcard(&response)?;
    assert!(
        text.contains("Created here") && text.contains("new@example.com"),
        "{text}"
    );
    operate(&c, SESSION, "change", &id, "Edited here").await;
    let response = dav(router, endpoint.get(&url)?).await?;
    let text = read_vcard(&response)?;
    assert!(
        text.contains("Edited here") && text.contains("new@example.com"),
        "{text}"
    );
    let p = contacts(&c, SESSION, json!([]), json!([])).await;
    let etag = response.header("etag").expect("CardDAV ETag");
    assert_status(
        &dav(
            router,
            endpoint.put_change(
                Kind::AddressBook,
                &collection,
                &url,
                etag,
                &vcard(uid, "Changed elsewhere"),
            )?,
        )
        .await?,
        204,
    );
    let before = c.http().calls.borrow().len();
    assert_delta(&contacts(&c, SESSION, json!([]), places(&p)).await, &id);
    let calls = c.http().calls.borrow()[before..].to_vec();
    assert!(calls.iter().any(|m| m[0] == "ContactCard/changes"));
    assert!(!calls.iter().any(|m| m[0] == "ContactCard/query"));
    let initial = multistatus(
        router,
        &endpoint,
        endpoint.sync_collection(&collection, None, None)?,
    )
    .await?;
    let token = initial
        .sync_token
        .as_deref()
        .filter(|s| !s.is_empty())
        .expect("initial DAV sync token");
    let unicode = card_url(&endpoint, &collection, "unicode")?;
    let channels = card_url(&endpoint, &collection, "channels")?;
    assert_eq!(
        initial
            .entries
            .iter()
            .map(|entry| (entry.href.as_str(), entry.status))
            .collect::<BTreeMap<_, _>>(),
        BTreeMap::from([
            (url.as_str(), 200),
            (unicode.as_str(), 200),
            (channels.as_str(), 200)
        ]),
    );
    assert_eq!(initial.entries.len(), 3);
    assert!(initial.entries.iter().all(|entry| entry.etag.is_some()));

    let (created_url, create) = endpoint.put_create(
        Kind::AddressBook,
        &collection,
        "dav-created",
        &vcard("dav-created", "Created over CardDAV"),
    )?;
    assert_status(&dav(router, create).await?, 201);
    let cards = call(&c, "ContactCard/get", json!({})).await;
    let cards = cards["list"].as_array().unwrap();
    let created = cards
        .iter()
        .find(|card| card["uid"] == "dav-created")
        .expect("DAV card in JMAP");
    assert_eq!(created["name"]["full"], "Created over CardDAV");
    let channels_jmap = cards
        .iter()
        .find(|card| card["uid"] == "channels")
        .expect("channels seed");
    let channels_id = channels_jmap["id"].as_str().unwrap();
    let changed = call(
        &c,
        "ContactCard/set",
        json!({"update":{channels_id:{"name/full":"Updated channels"}}}),
    )
    .await;
    assert!(
        changed["updated"]
            .as_object()
            .unwrap()
            .contains_key(channels_id),
        "{changed}"
    );

    let p = contacts(&c, SESSION, json!([]), json!([])).await;
    let old_state = state(&c, "ContactCard").await;
    assert_eq!(downloads(&p)[0]["delta"], old_state);
    operate(&c, SESSION, "delete", &id, "").await;
    assert_gone(
        &contacts(&c, SESSION, json!([]), places(&p)).await,
        &id,
        &old_state,
    );
    assert_deletion(&c, "ContactCard", &old_state, &id).await;
    assert_status(&dav(router, endpoint.get(&url)?).await?, 404);

    let changes = multistatus(
        router,
        &endpoint,
        endpoint.sync_collection(&collection, Some(token), None)?,
    )
    .await?;
    let new_token = changes
        .sync_token
        .as_deref()
        .filter(|s| !s.is_empty())
        .expect("incremental DAV sync token");
    assert_ne!(new_token, token);
    assert_eq!(changes.entries.len(), 3);
    assert_eq!(
        changes
            .entries
            .iter()
            .map(|entry| (entry.href.as_str(), entry.status))
            .collect::<BTreeMap<_, _>>(),
        BTreeMap::from([
            (created_url.as_str(), 200),
            (channels.as_str(), 200),
            (url.as_str(), 404)
        ]),
    );
    assert!(
        changes
            .entries
            .iter()
            .filter(|entry| entry.status == 200)
            .all(|entry| entry.etag.is_some())
    );
    let unchanged = multistatus(
        router,
        &endpoint,
        endpoint.sync_collection(&collection, Some(new_token), None)?,
    )
    .await?;
    assert!(unchanged.entries.is_empty());
    assert_eq!(unchanged.sync_token.as_deref(), Some(new_token));
    let invalid = dav(
        router,
        endpoint.sync_collection(&collection, Some("urn:example:unissued-sync-token"), None)?,
    )
    .await?;
    assert_status(&invalid, 403);
    assert_eq!(classify(&invalid, 0), Verdict::SyncTokenInvalid);

    let added = call(
        &c,
        "AddressBook/set",
        json!({"create":{"temporary":{"name":"Temporary"}}}),
    )
    .await;
    let added_id = added["created"]["temporary"]["id"]
        .as_str()
        .expect("temporary book");
    let old_state = state(&c, "AddressBook").await;
    let removed = call(&c, "AddressBook/set", json!({"destroy":[added_id]})).await;
    assert_eq!(removed["destroyed"], json!([added_id]));
    assert_deletion(&c, "AddressBook", &old_state, added_id).await;
    Ok(())
}

#[tokio::test]
async fn maild_contacts_account_isolation() -> Result<()> {
    let (_tmp, built) = fixture().await?;
    let router = &built.router;
    let alice = connect(router, ALICE).await?;
    let bob = connect(router, BOB).await?;
    let alice_account = alice.client().account_id().as_str();
    assert_ne!(alice_account, bob.client().account_id().as_str());
    let books = call(&alice, "AddressBook/get", json!({})).await;
    let book = default_book(&books);
    let created = call(
        &alice,
        "ContactCard/set",
        json!({"create":{"private":seeds(book)[0]}}),
    )
    .await;
    let card = created["created"]["private"]["id"]
        .as_str()
        .expect("private card");
    let book_state = state(&alice, "AddressBook").await;
    let card_state = state(&alice, "ContactCard").await;

    let mut request = contact_request();
    let mut attempts = Vec::new();
    for (kind, id, state, patch) in [
        (
            "AddressBook",
            book,
            &book_state,
            json!({"name":"Changed by Bob"}),
        ),
        (
            "ContactCard",
            card,
            &card_state,
            json!({"name/full":"Changed by Bob"}),
        ),
    ] {
        let bob_list = call(&bob, &format!("{kind}/get"), json!({})).await;
        assert!(
            bob_list["list"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["id"] != id)
        );
        let bob_get = call(&bob, &format!("{kind}/get"), json!({"ids":[id]})).await;
        assert_eq!(bob_get["list"], json!([]));
        assert_eq!(bob_get["notFound"], json!([id]));
        for (operation, mut args) in [
            ("get", json!({"ids":[id]})),
            ("get", json!({"ids":null})),
            ("changes", json!({"sinceState":state})),
            ("set", json!({"update":{id:patch}})),
        ] {
            args["accountId"] = alice_account.into();
            let method = format!("{kind}/{operation}");
            let call_id = request
                .add_call(&method, args.as_object().unwrap().clone())
                .expect("valid fixture JMAP call");
            attempts.push((call_id, method));
        }
    }
    let mut denied = bob.client().call(bob.http(), &request).await?;
    for (id, method) in attempts {
        match denied.take_named(&id, &method) {
            Err(CallFailure::Method(error)) => {
                assert_eq!(error.kind(), &MethodErrorKind::AccountNotFound, "{method}");
            }
            other => panic!("{method}: expected accountNotFound, got {other:?}"),
        }
    }

    // MailCraft signs JMAP requests for its session. Send its generated
    // request body and content type with no credentials through the router.
    let unsigned = alice.client().api_request(&request)?;
    let api_url: axum::http::Uri = unsigned.url().parse()?;
    let anonymous = router
        .clone()
        .oneshot(
            Request::builder()
                .method(unsigned.method().as_str())
                .uri(api_url.path_and_query().expect("JMAP API path").as_str())
                .header("content-type", "application/json")
                .body(Body::from(unsigned.body().to_vec()))?,
        )
        .await?;
    assert_eq!(anonymous.status().as_u16(), 401);

    let dav_alice = endpoint(ALICE)?;
    let collection = collection(router, &dav_alice, book).await?;
    let url = card_url(&dav_alice, &collection, "unicode")?;
    let original = dav(router, dav_alice.get(&url)?).await?;
    assert_status(&original, 200);
    let etag = original.header("etag").expect("Alice's ETag");
    let listing = multistatus(
        router,
        &dav_alice,
        dav_alice.sync_collection(&collection, None, None)?,
    )
    .await?;
    let token = listing.sync_token.as_deref().expect("Alice's sync token");
    for (endpoint, status, verdict) in [
        (endpoint(BOB)?, 403, Verdict::Forbidden),
        (dav_alice.without_credential(), 401, Verdict::Unauthorized),
    ] {
        let patch = vcard("unicode", "Forbidden change");
        for request in [
            endpoint.get(&url)?,
            endpoint.propfind_members(&collection)?,
            endpoint.sync_collection(&collection, Some(token), None)?,
            endpoint.put_change(Kind::AddressBook, &collection, &url, etag, &patch)?,
        ] {
            let response = dav(router, request).await?;
            assert_status(&response, status);
            assert_eq!(classify(&response, 0), verdict);
            if status == 401 {
                assert!(
                    response
                        .header("www-authenticate")
                        .is_some_and(|h| h.starts_with("Basic "))
                );
            }
        }
    }
    let unchanged = dav(router, dav_alice.get(&url)?).await?;
    assert_status(&unchanged, 200);
    assert_eq!(unchanged.header("etag"), Some(etag));
    assert_eq!(unchanged.body(), original.body());
    assert_eq!(state(&alice, "AddressBook").await, book_state);
    assert_eq!(state(&alice, "ContactCard").await, card_state);
    Ok(())
}
