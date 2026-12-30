// SPDX-License-Identifier: MIT OR Apache-2.0
//! RFC 9610 §§2–4 through the authenticated production router.
use super::Fixture;
use serde_json::{Value, json};

#[tokio::test]
async fn structured_names_roundtrip_between_carddav_and_contactcard() {
    let f = Fixture::new().await;
    let books = f
        .call("AddressBook/set", json!({"create":{"b":{"name":"Names"}}}))
        .await;
    let book = books["created"]["b"]["id"].as_str().unwrap();
    let cases = [
        (
            "山田;Zoë;;;",
            json!([
                {"kind":"surname","value":"山田"}, {"kind":"given","value":"Zoë"}
            ]),
        ),
        (
            "Doe;John;Q.,R.;Dr.;Jr.",
            json!([
                {"kind":"surname","value":"Doe"}, {"kind":"given","value":"John"},
                {"kind":"given2","value":"Q."}, {"kind":"given2","value":"R."},
                {"kind":"title","value":"Dr."}, {"kind":"credential","value":"Jr."}
            ]),
        ),
        (
            r"Doe\;山田;Zoë\,Jo;Q\\R;Dr\nProf;Jr\;III",
            json!([
                {"kind":"surname","value":"Doe;山田"}, {"kind":"given","value":"Zoë,Jo"},
                {"kind":"given2","value":"Q\\R"}, {"kind":"title","value":"Dr\nProf"},
                {"kind":"credential","value":"Jr;III"}
            ]),
        ),
        (
            "Doe;;Q.;;",
            json!([
                {"kind":"surname","value":"Doe"}, {"kind":"given2","value":"Q."}
            ]),
        ),
        (";;;;", Value::Null),
        (
            r"Doe,Smith;John,Jack;;;",
            json!([
                {"kind":"surname","value":"Doe"}, {"kind":"surname","value":"Smith"},
                {"kind":"given","value":"John"}, {"kind":"given","value":"Jack"}
            ]),
        ),
        (
            "García,López;Ana;;;Jr.;López;Jr.",
            json!([
                {"kind":"surname","value":"García"}, {"kind":"given","value":"Ana"},
                {"kind":"surname2","value":"López"}, {"kind":"generation","value":"Jr."}
            ]),
        ),
    ];
    for (i, (n, components)) in cases.into_iter().enumerate() {
        let uid = format!("dav-name-{i}");
        let url = format!("{}/dav/addressbooks/1/{book}/{uid}.vcf", f.url);
        // Fold inside a component to exercise logical-line unfolding too.
        let folded = n.replace("Zoë", "Zo\r\n ë");
        let property = if i == 0 { "item1.N" } else { "N" };
        let raw = format!(
            "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:{uid}\r\nFN:Display\r\n{property}:{folded}\r\nX-KEEP:yes\r\nEND:VCARD\r\n"
        );
        let put = f
            .client
            .put(&url)
            .basic_auth("alice@example.com", Some("password"))
            .header("content-type", "text/vcard")
            .body(raw.clone())
            .send()
            .await
            .unwrap();
        assert!(put.status().is_success(), "{}", put.status());
        let found = f
            .call("ContactCard/query", json!({"filter":{"uid":uid}}))
            .await;
        let id = found["ids"][0].as_str().unwrap();
        let got = f.call("ContactCard/get", json!({"ids":[id]})).await;
        assert_eq!(got["list"][0]["name"]["components"], components, "N:{n}");
        let text = f
            .client
            .get(&url)
            .basic_auth("alice@example.com", Some("password"))
            .header("Accept", "text/vcard; version=4.0")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(text, raw);
        if i == 0 {
            let changed = raw.replace(&format!("{property}:{folded}"), "item1.N:Brown;Jan;;;");
            let put = f
                .client
                .put(&url)
                .basic_auth("alice@example.com", Some("password"))
                .header("content-type", "text/vcard")
                .body(changed)
                .send()
                .await
                .unwrap();
            assert_eq!(put.status(), 204);
            let card = f.call("ContactCard/get", json!({"ids":[id]})).await;
            assert_eq!(
                card["list"][0]["name"]["components"],
                json!([
                    {"kind":"surname","value":"Brown"}, {"kind":"given","value":"Jan"}
                ])
            );
        }

        // Create independently through JMAP: a raw DAV stash cannot mask emission bugs.
        let mut name = json!({"full":"Display"});
        if !components.is_null() {
            name["components"] = components.clone();
        }
        let created = f
            .call(
                "ContactCard/set",
                json!({"create":{"c":{
                    "uid":format!("jmap-name-{i}"),"addressBookIds":{book:true},
                    "name":name
                }}}),
            )
            .await;
        assert!(created["created"]["c"]["id"].is_string(), "{created}");
        let jmap_url = format!("{}/dav/addressbooks/1/{book}/jmap-name-{i}.vcf", f.url);
        let text = f
            .client
            .get(&jmap_url)
            .basic_auth("alice@example.com", Some("password"))
            .header("Accept", "text/vcard; version=4.0")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        if components.is_null() {
            assert!(!text.contains("\r\nN:"), "{text}");
        } else {
            assert!(text.contains(&format!("\r\nN:{n}\r\n")), "{text}");
        }
        let parsed = davproto::vcard::parse_vcf(&text).unwrap();
        assert_eq!(parsed.data["name"]["components"], components);

        let empty = f
            .call(
                "ContactCard/set",
                json!({"update":{id:{"name/components":[]}}}),
            )
            .await;
        assert_eq!(empty["notUpdated"][id]["type"], "invalidProperties");
        assert_eq!(empty["notUpdated"][id]["properties"], json!(["name"]));
        assert_eq!(empty["oldState"], empty["newState"]);

        // Replace a DAV-seeded name, then remove the components altogether.
        for replacement in [
            json!([{"kind":"given","value":"New;Zoë,山田"}]),
            Value::Null,
        ] {
            let edited = f
                .call(
                    "ContactCard/set",
                    json!({"update":{id:{"name/components":replacement}}}),
                )
                .await;
            assert!(
                edited["updated"].as_object().unwrap().contains_key(id),
                "{edited}"
            );
            let text = f
                .client
                .get(&url)
                .basic_auth("alice@example.com", Some("password"))
                .header("Accept", "text/vcard; version=4.0")
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            assert!(text.contains("X-KEEP:yes\r\n"), "{text}");
            let parsed = davproto::vcard::parse_vcf(&text).unwrap();
            assert_eq!(parsed.data["name"]["components"], replacement);
            if i == 0 {
                assert_eq!(
                    text.matches("\r\nitem1.N:").count(),
                    usize::from(!replacement.is_null())
                );
                assert!(!text.contains("\r\nN:"), "{text}");
            }
        }
    }
}

#[tokio::test]
async fn contact_methods_enforce_object_limits() {
    let f = Fixture::new().await;
    let ids = (0..501).map(|n| format!("missing{n}")).collect::<Vec<_>>();
    let creates = ids
        .iter()
        .map(|id| (id.clone(), json!({"id": id})))
        .collect::<serde_json::Map<_, _>>();
    let response = f
        .request(json!([
            ["ContactCard/get", {"accountId": "1", "ids": ids}, "cg"],
            ["AddressBook/get", {"accountId": "1", "ids": ids}, "bg"],
            ["ContactCard/set", {
                "accountId": "1",
                "ifInState": "stale",
                "create": {"new": {}},
                "update": {"missing": {}},
                "destroy": &ids[..499]
            }, "cs"],
            ["AddressBook/set", {
                "accountId": "1",
                "ifInState": "stale",
                "create": {"new": {}},
                "update": {"missing": {}},
                "destroy": &ids[..499]
            }, "bs"],
            ["ContactCard/copy", {
                "fromAccountId": "1",
                "accountId": "1",
                "ifFromInState": "stale",
                "create": creates
            }, "cc"]
        ]))
        .await;
    assert_eq!(response["methodResponses"].as_array().unwrap().len(), 5);
    for call in response["methodResponses"].as_array().unwrap() {
        assert_eq!(call[0], "error", "{call}");
        assert_eq!(call[1]["type"], "requestTooLarge", "{call}");
    }
    for method in ["ContactCard/get", "AddressBook/get"] {
        let result = f.call(method, json!({"ids": &ids[..500]})).await;
        assert_eq!(result["notFound"], json!(&ids[..500]));
    }
}

#[tokio::test]
async fn photo_upload_rejects_non_images_and_unknown_blobs() {
    let f = Fixture::new().await;
    let b = f
        .call("AddressBook/set", json!({"create":{"b":{"name":"Photos"}}}))
        .await["created"]["b"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // A complete 1x1 PNG, independent of the upload's supplied MIME type.
    use base64::Engine;
    let png = base64::engine::general_purpose::STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=").unwrap();
    for (bytes, expected) in [(png, true), (b"not an image".to_vec(), false)] {
        let upload: Value = f
            .client
            .post(format!("{}/jmap/upload/1", f.url))
            .basic_auth("alice@example.com", Some("password"))
            .header("content-type", "image/png")
            .body(bytes)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let r = f.call("ContactCard/set", json!({"create":{"photo":{"addressBookIds":{&b:true},"media":{"p":{"kind":"photo","blobId":upload["blobId"],"mediaType":"image/png"}}}}})).await;
        assert_eq!(r["created"]["photo"]["id"].is_string(), expected, "{r}");
        if expected {
            let card = f
                .call(
                    "ContactCard/get",
                    json!({"ids":[r["created"]["photo"]["id"]]}),
                )
                .await;
            assert_eq!(card["list"][0]["media"]["p"]["mediaType"], "image/png");
            let projected = f
                .call(
                    "ContactCard/get",
                    json!({
                        "ids":[r["created"]["photo"]["id"]],"properties":["uid"]
                    }),
                )
                .await;
            assert!(projected["list"][0].get("media").is_none());
            assert!(projected["list"][0]["uid"].is_string());
        } else {
            assert_eq!(r["notCreated"]["photo"]["type"], "invalidProperties");
        }
    }
    let r = f.call("ContactCard/set", json!({"create":{"photo":{"addressBookIds":{&b:true},"media":{"p":{"kind":"photo","blobId":"00000000-0000-0000-0000-000000000000"}}}}})).await;
    assert_eq!(r["notCreated"]["photo"]["type"], "invalidProperties");
}

#[tokio::test]
async fn contact_size_limits_reject_oversized_photos_and_cards() {
    use base64::Engine;
    let f = Fixture::new().await;
    let session: Value = f
        .client
        .get(format!("{}/.well-known/jmap", f.url))
        .basic_auth("alice@example.com", Some("password"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let limits = &session["accounts"]["1"]["accountCapabilities"]["https://mixviu.ai/jmap/pim"];
    let media_limit = limits["maxSizeContactMedia"].as_u64().unwrap() as usize;
    let card_limit = limits["maxSizeContactCard"].as_u64().unwrap() as usize;
    let mut image = vec![0; media_limit + 1];
    image[..6].copy_from_slice(b"GIF89a");
    let upload: Value = f
        .client
        .post(format!("{}/jmap/upload/1", f.url))
        .basic_auth("alice@example.com", Some("password"))
        .header("content-type", "image/gif")
        .body(image.clone())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let uri = format!(
        "data:image/gif;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(image)
    );
    let books = f.call("AddressBook/get", json!({})).await;
    let book = books["list"][0]["id"].as_str().unwrap();
    let result = f.call("ContactCard/set", json!({"create":{
        "uploaded":{"addressBookIds":{book:true},"media":{"p":{"kind":"photo","blobId":upload["blobId"]}}},
        "inline":{"addressBookIds":{book:true},"media":{"p":{"kind":"photo","uri":uri}}},
        "card":{"addressBookIds":{book:true},"notes":{"n":{"note":"a".repeat(card_limit)}}}
    }})).await;
    assert_eq!(
        result["notCreated"]["uploaded"]["properties"],
        json!(["media/p"])
    );
    assert_eq!(
        result["notCreated"]["inline"]["properties"],
        json!(["media/p"])
    );
    assert_eq!(result["notCreated"]["card"]["type"], "invalidProperties");
}

#[tokio::test]
async fn one_default_is_assigned_when_a_call_creates_the_first_books() {
    let f = Fixture::new().await;
    let seeded = f.call("AddressBook/get", json!({})).await;
    let seeded = &seeded["list"][0]["id"];
    let deleted = f.call("AddressBook/set", json!({"destroy":[seeded]})).await;
    assert_eq!(deleted["destroyed"], json!([seeded]));

    let created = f
        .call(
            "AddressBook/set",
            json!({"create":{
                "a":{"name":"First"},
                "b":{"name":"Second"}
            }}),
        )
        .await;
    assert_eq!(created["created"]["a"]["isDefault"], true);
    assert_eq!(created["created"]["b"]["isDefault"], false);
    let first = &created["created"]["a"]["id"];
    let second = &created["created"]["b"]["id"];
    let failed = f
        .call(
            "AddressBook/set",
            json!({
                "create":{"bad":{"name":""}}, "onSuccessSetIsDefault":second
            }),
        )
        .await;
    assert_eq!(failed["notCreated"]["bad"]["type"], "invalidProperties");
    let books = f.call("AddressBook/get", json!({})).await;
    let defaults: Vec<_> = books["list"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|book| book["isDefault"] == true)
        .map(|book| &book["id"])
        .collect();
    assert_eq!(defaults, [first]);
}

#[tokio::test]
async fn default_switch_uses_the_initial_state_and_commits_with_the_create() {
    let f = Fixture::new().await;
    let initial = f.call("AddressBook/get", json!({})).await;
    let old = &initial["list"][0]["id"];
    let created = f
        .call(
            "AddressBook/set",
            json!({
                "ifInState": initial["state"],
                "create":{"new":{"name":"New default"}},
                "onSuccessSetIsDefault":"#new"
            }),
        )
        .await;
    assert_eq!(created["oldState"], initial["state"]);
    assert_eq!(created["created"]["new"]["isDefault"], true);
    assert_eq!(
        created["updated"][old.as_str().unwrap()]["isDefault"],
        false
    );

    // Fail the default write inside SQLite, after the create has run.
    f.built
        .app_state
        .db
        .conn
        .lock()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fail_default_switch BEFORE UPDATE OF is_default ON addressbooks
         BEGIN SELECT RAISE(ABORT, 'fixture default-switch failure'); END;",
        )
        .unwrap();
    let result = f
        .request(json!([["AddressBook/set", {
        "accountId":"1", "ifInState":created["newState"],
        "create":{"rollback":{"name":"Roll back"}}, "onSuccessSetIsDefault":"#rollback"
    }, "set"]]))
        .await;
    assert_eq!(result["methodResponses"][0][1]["type"], "serverFail");
    let books = f.call("AddressBook/get", json!({})).await;
    assert_eq!(books["state"], created["newState"]);
    assert_eq!(books["list"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn malformed_jscontact_shapes_return_the_invalid_property_names() {
    let f = Fixture::new().await;
    let books = f.call("AddressBook/get", json!({})).await;
    let book = books["list"][0]["id"].as_str().unwrap();
    let created = f
        .call(
            "ContactCard/set",
            json!({"create":{
        "bad":{"addressBookIds":{book:true},"@type":"Foo","version":"9.0","name":"bad",
                    "emails":{"e":{"address":false}},"phones":[{"number":"1"}],
                    "organizations":{"o":{"units":[{}]}},"members":{"urn:example:member":false}},
                "ok":{"addressBookIds":{book:true},"name":{"full":"Valid"},
            "created":"2024-01-01T00:00:00Z","kind":"example.com:custom"},
        "v2":{"addressBookIds":{book:true},"version":"2.0"}
            }}),
        )
        .await;
    let bad = &created["notCreated"]["bad"];
    assert_eq!(bad["type"], "invalidProperties");
    assert_eq!(
        bad["properties"],
        json!([
            "@type",
            "emails",
            "members",
            "name",
            "organizations",
            "phones",
            "version"
        ])
    );
    let id = created["created"]["ok"]["id"].as_str().expect("valid card");
    let v2_id = created["created"]["v2"]["id"]
        .as_str()
        .expect("valid JSContact 2.0 card");
    let v2 = f.call("ContactCard/get", json!({"ids":[v2_id]})).await;
    assert_eq!(v2["list"][0]["version"], "2.0");
    let rejected = f
        .call(
            "ContactCard/set",
            json!({"update":{id:{
                "name/full":false, "version":null, "updated":"not a timestamp"
            }}}),
        )
        .await;
    assert_eq!(rejected["notUpdated"][id]["type"], "invalidProperties");
    assert_eq!(
        rejected["notUpdated"][id]["properties"],
        json!(["name", "updated", "version"])
    );
    let intact = f.call("ContactCard/get", json!({"ids":[id]})).await;
    assert_eq!(intact["list"][0]["name"]["full"], "Valid");
    assert_eq!(intact["list"][0]["created"], "2024-01-01T00:00:00Z");
    assert_eq!(intact["list"][0]["version"], "1.0");
}

#[tokio::test]
async fn editing_an_oversize_legacy_card_keeps_its_media_intact() {
    let f = Fixture::new().await;
    let books = f.call("AddressBook/get", json!({})).await;
    let book = books["list"][0]["id"].as_str().unwrap();
    let card = uuid::Uuid::new_v4().to_string();
    let legacy_uri = format!("data:image/gif;base64,{}", "A".repeat(2 * 1024 * 1024));
    {
        let conn = f.built.app_state.db.conn.lock().unwrap();
        let data = json!({
            "media": {
                "p": {"kind":"photo","mediaType":"image/png","uri":"https://example.com/p.png","label":"old"},
                "q": {"kind":"photo","mediaType":"image/gif","uri":legacy_uri}
            }
        });
        conn.execute("INSERT INTO contacts(id,account_id,addressbook_id,uid,data) VALUES (?1,1,?2,'legacy-media',?3)",
            rusqlite::params![card,book,data.to_string()]).unwrap();
    }
    let patched = f
        .call(
            "ContactCard/set",
            json!({"update":{&card:{"media/p/label":"new"}}}),
        )
        .await;
    assert_eq!(patched["notUpdated"][&card]["type"], "invalidProperties");
    let got = f
        .call(
            "ContactCard/get",
            json!({"ids":[&card],"properties":["media"]}),
        )
        .await;
    assert_eq!(got["list"][0]["media"]["p"]["label"], "old");
    assert_eq!(got["list"][0]["media"]["q"]["uri"], legacy_uri);

    let rejected = f
        .call(
            "ContactCard/set",
            json!({"update":{&card:{"media/q/label":"new"}}}),
        )
        .await;
    assert_eq!(
        rejected["notUpdated"][&card]["properties"],
        json!(["media/q"])
    );
    let growth = f
        .call(
            "ContactCard/set",
            json!({"update":{&card:{"name":{"full":"Too large"}}}}),
        )
        .await;
    assert_eq!(growth["notUpdated"][&card]["type"], "invalidProperties");
}

#[tokio::test]
async fn dav_rejects_cards_that_exceed_the_stored_size_limit() {
    let f = Fixture::new().await;
    let books = f.call("AddressBook/get", json!({})).await;
    let book = books["list"][0]["id"].as_str().unwrap();
    let url = format!("{}/dav/addressbooks/1/{book}/", f.url);
    let vcard = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:DAV save\r\nNOTE:";
    let limit = 2 * 1024 * 1024;
    let large = format!("{vcard}{}\r\nEND:VCARD\r\n", "x".repeat(limit));
    let response = f
        .client
        .put(format!("{url}too-big.vcf"))
        .basic_auth("alice@example.com", Some("password"))
        .body(large)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 413);
    let card = f
        .call(
            "ContactCard/set",
            json!({"create":{"card":{
                "uid":"nearly-full","addressBookIds":{book:true},
                "name":{"full":"Original"},"notes":{"n":{"note":"a".repeat(limit - 512)}}
            }}}),
        )
        .await;
    let id = card["created"]["card"]["id"].as_str().unwrap();
    let response = f
        .client
        .put(format!("{url}nearly-full.vcf"))
        .basic_auth("alice@example.com", Some("password"))
        .body(format!("{vcard}{}\r\nEND:VCARD\r\n", "x".repeat(1024)))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 413);
    let after = f
        .call("ContactCard/get", json!({"ids":[id],"properties":["name"]}))
        .await;
    assert_eq!(after["state"], card["newState"]);
    assert_eq!(after["list"][0]["name"]["full"], "Original");
}

#[tokio::test]
async fn rfc_initial_fetch_default_switch_and_dav_roundtrip() {
    let f = Fixture::new().await;
    let initial = f.call("AddressBook/get", json!({})).await;
    let initial = initial["list"].as_array().unwrap();
    assert_eq!(initial.iter().filter(|v| v["isDefault"] == true).count(), 1);
    let books=f.call("AddressBook/set",json!({"create":{"personal":{"name":"Personal"},"auto":{"name":"Autosaved","sortOrder":1}},"onSuccessSetIsDefault":"#personal"})).await;
    let personal = books["created"]["personal"]["id"].as_str().unwrap();
    assert_eq!(books["created"]["personal"]["isDefault"], true);
    let auto = books["created"]["auto"]["id"].as_str().unwrap();
    let fixture: Value = serde_json::from_str(include_str!("../fixtures/rfc9610.json")).unwrap();
    let mut calls = fixture["initialFetch"].clone();
    for call in calls.as_array_mut().unwrap() {
        call[1]["accountId"] = "1".into();
    }
    let response = f.request(calls).await;
    let list = response["methodResponses"][0][1]["list"]
        .as_array()
        .unwrap();
    assert_eq!(list.len(), initial.len() + 2);
    for id in [personal, auto] {
        assert_eq!(list.iter().filter(|book| book["id"] == id).count(), 1);
    }
    assert_eq!(list.iter().filter(|v| v["isDefault"] == true).count(), 1);
    for v in list {
        assert!(v["isSubscribed"].is_boolean());
        assert!(v["shareWith"].is_null());
        assert_eq!(v["myRights"]["mayRead"], true);
    }
    let mut args = fixture["changeDefault"][0][1].clone();
    args["onSuccessSetIsDefault"] = auto.into();
    let changed = f.call("AddressBook/set", args).await;
    assert_eq!(changed["updated"][personal]["isDefault"], false);
    assert_eq!(changed["updated"][auto]["isDefault"], true);
    let card=f.call("ContactCard/set",json!({"create":{"joe":{
        "uid":"joe","addressBookIds":{personal:true},
        "name":{"full":"Joe Bloggs","components":[{"kind":"given","value":"Joe"},{"kind":"surname","value":"Bloggs"}],"isOrdered":true},
        "emails":{"0":{"contexts":{"private":true},"address":"joe.bloggs@example.com"},"1":{"address":"other@example.com"}},
        "notes":{"n":{"note":"Preserve this"}},
        "https://example.com/contact-extension":"preserve"
    }}})).await;
    let id = card["created"]["joe"]["id"].as_str().unwrap();
    let url = format!("{}/dav/addressbooks/1/{personal}/joe.vcf", f.url);
    let dav = f
        .client
        .get(&url)
        .basic_auth("alice@example.com", Some("password"))
        .send()
        .await
        .unwrap();
    assert_eq!(dav.status(), 200);
    assert!(dav.text().await.unwrap().contains("joe.bloggs@example.com"));
    let put=f.client.put(&url).basic_auth("alice@example.com",Some("password")).header("content-type","text/vcard").body("BEGIN:VCARD\r\nVERSION:4.0\r\nUID:joe\r\nFN:Joseph Bloggs\r\nEMAIL:joe@example.com\r\nEND:VCARD\r\n").send().await.unwrap();
    assert!(put.status().is_success());
    let changes = f
        .call(
            "ContactCard/changes",
            json!({"sinceState":card["newState"]}),
        )
        .await;
    assert_eq!(changes["updated"], json!([id]));
    let got = f
        .call("ContactCard/get", json!({"ids":[id,"absent"]}))
        .await;
    assert_eq!(got["notFound"], json!(["absent"]));
    assert_eq!(got["list"][0]["name"]["full"], "Joseph Bloggs");
    assert_eq!(got["list"][0]["emails"]["0"]["address"], "joe@example.com");
    assert_eq!(got["list"][0]["emails"]["0"]["contexts"]["private"], true);
    assert_eq!(
        got["list"][0]["emails"]["1"]["address"],
        "other@example.com"
    );
    assert_eq!(got["list"][0]["notes"]["n"]["note"], "Preserve this");
    let extension = f
        .call(
            "ContactCard/get",
            json!({
                "ids":[id],"properties":["https://example.com/contact-extension"]
            }),
        )
        .await;
    assert_eq!(
        extension["list"],
        json!([{
            "id":id,"https://example.com/contact-extension":"preserve"
        }])
    );
    let edit = f
        .call(
            "ContactCard/set",
            json!({"update":{id:{"name/full":"Jo Bloggs"}}}),
        )
        .await;
    assert_eq!(edit["updated"][id], Value::Null);
    let text = f
        .client
        .get(&url)
        .basic_auth("alice@example.com", Some("password"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(text.contains("Jo Bloggs"), "{text}");
    let blocked = f
        .call("AddressBook/set", json!({"destroy":[personal]}))
        .await;
    assert_eq!(
        blocked["notDestroyed"][personal]["type"],
        "addressBookHasContents"
    );
    let destroyed = f
        .call(
            "AddressBook/set",
            json!({"destroy":[personal],"onDestroyRemoveContents":true}),
        )
        .await;
    assert_eq!(destroyed["destroyed"], json!([personal]));
    assert!(
        f.call("ContactCard/get", json!({"ids":[id]})).await["list"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn set_reports_invalid_arguments_and_destroys_a_card_once() {
    let f = Fixture::new().await;
    let books = f.call("AddressBook/get", json!({})).await;
    let book = books["list"][0]["id"].as_str().unwrap();
    let created = f.call("ContactCard/set", json!({
        "create":{"card":{"addressBookIds":{book:true},"name":{"components":[{"kind":"given","value":"Alice"}]}}}
    })).await;
    let card = &created["created"]["card"]["id"];
    let before = &created["newState"];
    let invalid = f
        .call(
            "ContactCard/set",
            json!({
                "update": {card.as_str().unwrap():{"name/components/0/value":"Bob"}}
            }),
        )
        .await;
    assert_eq!(
        invalid["notUpdated"][card.as_str().unwrap()]["type"],
        "invalidPatch"
    );
    for mut args in [
        json!({"create":[]}),
        json!({"update": {card.as_str().unwrap():null}}),
        json!({"destroy":[123]}),
    ] {
        args["accountId"] = "1".into();
        let response = f
            .request(json!([["ContactCard/set", args, "invalid"]]))
            .await;
        assert_eq!(response["methodResponses"][0][0], "error");
        assert_eq!(
            response["methodResponses"][0][1]["type"],
            "invalidArguments"
        );
    }
    let deleted = f
        .call("ContactCard/set", json!({"destroy":[card, card]}))
        .await;
    assert_eq!(deleted["destroyed"], json!([card]));
    assert_eq!(deleted["notDestroyed"], json!({}));
    let changes = f
        .call("ContactCard/changes", json!({"sinceState":before}))
        .await;
    assert_eq!(changes["destroyed"], json!([card]));
}

#[tokio::test]
async fn contact_operations_respect_account_ownership() {
    use maild::mailstore::MailStore;
    use mds::Mds;

    let f = Fixture::new().await;
    let book = uuid::Uuid::new_v4().to_string();
    let card = uuid::Uuid::new_v4().to_string();
    let other_account = {
        let conn = f.built.app_state.db.conn.lock().unwrap();
        let account: i32 = conn
            .query_row(
                "INSERT INTO accounts(email,password) VALUES ('contact-owner@example.com','unused') RETURNING id",
                [],
                |row| row.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO addressbooks(id,account_id,name) VALUES (?1,?2,'Other contacts')",
            rusqlite::params![book, account],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO contacts(id,account_id,addressbook_id,uid,data) VALUES (?1,?2,?3,'other','{}')",
            rusqlite::params![card, account, book],
        )
        .unwrap();
        account
    };
    let store = &f.built.app_state.mailstore;
    store.ensure_account_set(other_account).unwrap();
    let bytes = b"GIF89a";
    let hash = store.mds().put_blob(bytes).unwrap();
    store
        .create_blob_ref(other_account, hash, bytes.len() as u64, i64::MAX)
        .unwrap();
    assert!(store.owns_blob_hash(other_account, &hash).unwrap());

    let own = f.call("AddressBook/get", json!({})).await;
    let own = own["list"][0]["id"].as_str().unwrap();
    let created = f.call("ContactCard/set", json!({"create":{
        "foreignBook":{"addressBookIds":{&book:true}},
        "foreignMedia":{"addressBookIds":{own:true},"media":{"p":{"kind":"photo","blobId":mds::blob::hex(&hash)}}}
    }})).await;
    assert_eq!(
        created["notCreated"]["foreignBook"]["properties"],
        json!(["addressBookIds"])
    );
    assert_eq!(
        created["notCreated"]["foreignMedia"]["properties"],
        json!(["media/p"])
    );
    let foreign_account = f
        .request(json!([["ContactCard/copy", {
        "accountId":"1","fromAccountId":other_account.to_string(),"create":{}
    }, "copy"]]))
        .await;
    assert_eq!(
        foreign_account["methodResponses"][0][1]["type"],
        "fromAccountNotFound"
    );
    let copy = f
        .call(
            "ContactCard/copy",
            json!({
                "fromAccountId":"1","create":{"foreign":{"id":card}}
            }),
        )
        .await;
    assert_eq!(copy["notCreated"]["foreign"]["type"], "notFound");
}

#[tokio::test]
async fn upgrade_preserves_dav_history_and_edits_to_preexisting_uid_copies() {
    let f = Fixture::new().await;
    let first = uuid::Uuid::new_v4().to_string();
    let second = uuid::Uuid::new_v4().to_string();
    let a = uuid::Uuid::new_v4().to_string();
    let b = uuid::Uuid::new_v4().to_string();
    let removed = uuid::Uuid::new_v4().to_string();
    let db = &f.built.app_state.db;
    let before = {
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "ALTER TABLE addressbooks DROP COLUMN is_default;
                            ALTER TABLE addressbooks DROP COLUMN is_subscribed;",
        )
        .unwrap();
        conn.execute("INSERT INTO addressbooks(id,account_id,name,sort_order) VALUES (?1,1,'First',-1),(?2,1,'Second',10)", [&first,&second]).unwrap();
        conn.execute("INSERT INTO contacts(id,account_id,addressbook_id,uid,data) VALUES (?1,1,?2,'same','{}'),(?3,1,?4,'same','{}')", [&a,&first,&b,&second]).unwrap();
        conn.execute("INSERT INTO changelog(account_id,object_type,object_id,change_type) VALUES (1,'Contact',?1,'updated')", [&a]).unwrap();
        let before = conn.last_insert_rowid();
        conn.execute("INSERT INTO dav_tombstones(object_id,account_id,object_type,collection_id,uid) VALUES (?1,1,'Contact',?2,'removed')", [&removed,&first]).unwrap();
        conn.execute("INSERT INTO changelog(account_id,object_type,object_id,change_type) VALUES (1,'Contact',?1,'destroyed')", [&removed]).unwrap();
        before
    };
    db.migrate().await.unwrap();
    let recent = uuid::Uuid::new_v4().to_string();
    {
        let conn = db.conn.lock().unwrap();
        let picked: String = conn
            .query_row(
                "SELECT id FROM addressbooks WHERE account_id=1 AND is_default=1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(picked, first);
        // A partially upgraded schema and new history written by an older binary.
        conn.execute_batch(
            "ALTER TABLE addressbooks DROP COLUMN is_subscribed;
                            UPDATE addressbooks SET is_default=0 WHERE account_id=1;",
        )
        .unwrap();
        conn.execute("INSERT INTO dav_tombstones(object_id,account_id,object_type,collection_id,uid) VALUES (?1,1,'Contact',?2,'recent')", [&recent,&first]).unwrap();
        conn.execute("INSERT INTO changelog(account_id,object_type,object_id,change_type) VALUES (1,'Contact',?1,'destroyed')", [&recent]).unwrap();
    }
    db.migrate().await.unwrap();
    db.migrate().await.unwrap();
    let books = f.call("AddressBook/get", json!({})).await;
    let defaults: Vec<_> = books["list"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|book| book["isDefault"] == true)
        .map(|book| &book["id"])
        .collect();
    assert_eq!(defaults, vec![&json!(first)]);
    assert!(
        books["list"]
            .as_array()
            .unwrap()
            .iter()
            .all(|book| book["isSubscribed"] == true)
    );
    let url = format!("{}/dav/addressbooks/1/{first}/", f.url);
    let report = format!(
        r#"<D:sync-collection xmlns:D="DAV:"><D:sync-token>https://mixos.invalid/ns/sync/{before}</D:sync-token><D:sync-level>1</D:sync-level><D:prop><D:getetag/></D:prop></D:sync-collection>"#
    );
    let response = f
        .client
        .request(reqwest::Method::from_bytes(b"REPORT").unwrap(), &url)
        .basic_auth("alice@example.com", Some("password"))
        .body(report)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 207);
    let body = response.text().await.unwrap();
    assert!(body.contains("removed.vcf"));
    assert!(body.contains("recent.vcf"));
    let dav = f
        .client
        .put(format!("{url}same.vcf"))
        .basic_auth("alice@example.com", Some("password"))
        .body("BEGIN:VCARD\r\nVERSION:4.0\r\nUID:same\r\nFN:DAV Copy\r\nEND:VCARD\r\n")
        .send()
        .await
        .unwrap();
    assert_eq!(dav.status(), 204);
    let response = f
        .call(
            "ContactCard/set",
            json!({
                "update": {&b:{"name":{"full":"JMAP Copy"}}},
                "create": {"duplicate":{"uid":"same","addressBookIds":{&first:true}}}
            }),
        )
        .await;
    assert!(response["updated"].get(&b).is_some(), "{response}");
    assert_eq!(
        response["notCreated"]["duplicate"]["properties"],
        json!(["uid"])
    );
    let legacy = f
        .call(
            "Contact/set",
            json!({"create":{
                "duplicate":{"uid":"same","addressBookId":first},
                "fresh":{"uid":"fresh","addressBookId":first}
            }}),
        )
        .await;
    assert_eq!(
        legacy["notCreated"]["duplicate"]["properties"],
        json!(["uid"])
    );
    assert!(legacy["created"]["fresh"]["id"].is_string(), "{legacy}");
}

#[tokio::test]
async fn filters_sorts_errors_and_account_isolation() {
    let f = Fixture::new().await;
    let b = f
        .call("AddressBook/set", json!({"create":{"b":{"name":"Book"}}}))
        .await["created"]["b"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let cards=f.call("ContactCard/set",json!({"create":{
        "a":{"uid":"a","addressBookIds":{&b:true},"kind":"individual","created":"2024-01-01T00:00:00Z","prodId":"internal-producer","name":{"full":"Alice Example","components":[{"kind":"given","value":"Alice"}]}},
        "z":{"uid":"z","addressBookIds":{&b:true},"kind":"group","created":"2025-01-01T00:00:00Z","members":{"a":true},"name":{"full":"Zed"}},
        "bad":{"addressBookIds":{&b:false}},"unknown":{"addressBookIds":{&b:true},"bogus":true}
    }})).await;
    assert_eq!(cards["notCreated"]["bad"]["type"], "invalidProperties");
    assert_eq!(cards["notCreated"]["unknown"]["type"], "invalidProperties");
    let a = &cards["created"]["a"]["id"];
    let z = &cards["created"]["z"]["id"];
    assert_eq!(
        f.call(
            "ContactCard/query",
            json!({"filter":{"text":"internal-producer"}})
        )
        .await["ids"],
        json!([])
    );
    for filter in [
        json!({"name/given":"alice"}),
        json!({"text":"Example Alice"}),
        json!({"inAddressBook":b,"uid":"a"}),
        json!({"operator":"NOT","conditions":[{"kind":"group"}]}),
        json!({"createdBefore":"2025-01-01T00:00:00Z"}),
    ] {
        assert_eq!(
            f.call("ContactCard/query", json!({"filter":filter})).await["ids"],
            json!([a])
        );
    }
    assert_eq!(
        f.call("ContactCard/query", json!({"filter":{"hasMember":"a"}}))
            .await["ids"],
        json!([z])
    );
    assert_eq!(
        f.call(
            "ContactCard/query",
            json!({"sort":[{"property":"created","isAscending":false}]})
        )
        .await["ids"],
        json!([z, a])
    );
    for (method, args, kind) in [
        (
            "ContactCard/query",
            json!({"filter":{"unknown":"x"}}),
            "unsupportedFilter",
        ),
        (
            "ContactCard/query",
            json!({"sort":[{"property":"unknown"}]}),
            "unsupportedSort",
        ),
        (
            "ContactCard/get",
            json!({"properties":["unknown"]}),
            "invalidArguments",
        ),
        (
            "ContactCard/get",
            json!({"accountId":"2"}),
            "accountNotFound",
        ),
        (
            "ContactCard/queryChanges",
            json!({"sinceQueryState":"999999999"}),
            "cannotCalculateChanges",
        ),
        (
            "ContactCard/changes",
            json!({"sinceState":"999999999"}),
            "cannotCalculateChanges",
        ),
    ] {
        let mut args = args;
        if args.get("accountId").is_none() {
            args["accountId"] = "1".into();
        }
        let r = f.request(json!([[method, args, "x"]])).await;
        assert_eq!(r["methodResponses"][0][0], "error", "{r}");
        assert_eq!(r["methodResponses"][0][1]["type"], kind, "{r}");
    }
}

#[tokio::test]
async fn query_changes_copy_and_state_coalescing() {
    let f = Fixture::new().await;
    let b = f
        .call(
            "AddressBook/set",
            json!({"create":{"b":{"name":"Query changes"}}}),
        )
        .await["created"]["b"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let r=f.call("ContactCard/set",json!({"create":{"a":{"uid":"original","addressBookIds":{&b:true},"name":{"full":"Alice"}}}})).await;
    let id = r["created"]["a"]["id"].as_str().unwrap();
    let q = f
        .call("ContactCard/query", json!({"filter":{"name":"Alice"}}))
        .await;
    assert_eq!(q["canCalculateChanges"], true);
    f.call(
        "ContactCard/set",
        json!({"update":{id:{"name/full":"Bob"}}}),
    )
    .await;
    let delta=f.call("ContactCard/queryChanges",json!({"filter":{"name":"Alice"},"sinceQueryState":q["queryState"],"calculateTotal":true})).await;
    assert_eq!(delta["removed"], json!([id]));
    assert_eq!(delta["added"], json!([]));
    assert_eq!(delta["total"], 0);
    let all = f
        .call(
            "ContactCard/queryChanges",
            json!({"sinceQueryState":q["queryState"]}),
        )
        .await;
    assert_eq!(all["added"], json!([{"id":id,"index":0}]));
    assert_eq!(all["removed"], json!([id]));
    assert!(all.get("total").is_none());
    let changes = f
        .call("ContactCard/changes", json!({"sinceState":"0"}))
        .await;
    assert_eq!(changes["created"], json!([id]));
    assert_eq!(changes["updated"], json!([]));
    let copy = f
        .call(
            "ContactCard/copy",
            json!({"fromAccountId":"1","create":{"same":{"id":id},"missing":{"id":"absent"}}}),
        )
        .await;
    assert_eq!(copy["notCreated"]["same"]["type"], "alreadyExists");
    assert_eq!(copy["notCreated"]["missing"]["type"], "notFound");
    let copy = f
        .call(
            "ContactCard/copy",
            json!({"fromAccountId":"1","onSuccessDestroyOriginal":true,"create":{"new":{"id":id,"uid":"copy"}}}),
        )
        .await;
    assert!(copy["created"]["new"]["id"].is_string(), "{copy}");
    assert_eq!(
        f.call("ContactCard/get", json!({"ids":[id]})).await["notFound"],
        json!([id])
    );
}

#[tokio::test]
async fn copy_preserves_success_when_the_original_cannot_be_destroyed() {
    let f = Fixture::new().await;
    let books = f.call("AddressBook/get", json!({})).await;
    let book = books["list"][0]["id"].as_str().unwrap();
    let card = f
        .call(
            "ContactCard/set",
            json!({"create":{"source":{"addressBookIds":{book:true}}}}),
        )
        .await;
    let source = card["created"]["source"]["id"].as_str().unwrap();
    let answer = f
        .request(json!([["ContactCard/copy",{
        "fromAccountId":"1", "accountId":"1", "onSuccessDestroyOriginal":true,
        "destroyFromIfInState":card["newState"], "create":{"copy":{"id":source,"uid":"copied"}}
    },"copy"]]))
        .await;
    let responses = answer["methodResponses"].as_array().unwrap();
    assert_eq!(responses.len(), 2);
    assert_eq!(responses[0][0], "ContactCard/copy");
    let copied = responses[0][1]["created"]["copy"]["id"]
        .as_str()
        .expect("committed copy");
    assert_eq!(
        responses[1],
        json!(["error",{"type":"stateMismatch"},"copy"])
    );
    let existing = f
        .call("ContactCard/get", json!({"ids":[source,copied]}))
        .await;
    assert_eq!(existing["list"].as_array().unwrap().len(), 2);

    let malformed = f
        .request(json!([["ContactCard/copy",{
        "fromAccountId":"1", "accountId":"1", "onSuccessDestroyOriginal":"true",
        "create":{"bad":{"id":source,"uid":"bad"}}
    },"bad"]]))
        .await;
    assert_eq!(
        malformed["methodResponses"][0][1]["type"],
        "invalidArguments"
    );
}

#[tokio::test]
async fn dav_uid_conflict_is_separate_from_http_preconditions() {
    let f = Fixture::new().await;
    let books = f
        .call(
            "AddressBook/set",
            json!({"create":{"a":{"name":"A"},"b":{"name":"B"}}}),
        )
        .await;
    let a = books["created"]["a"]["id"].as_str().unwrap();
    let b = books["created"]["b"]["id"].as_str().unwrap();
    let card = f
        .call(
            "ContactCard/set",
            json!({"create":{"card":{
                "addressBookIds":{a:true},"uid":"same","name":{"full":"Name"}
            }}}),
        )
        .await;
    let id = card["created"]["card"]["id"].as_str().unwrap();
    let put = |book: &str, body: &'static str| {
        f.client
            .put(format!("{}/dav/addressbooks/1/{book}/same.vcf", f.url))
            .basic_auth("alice@example.com", Some("password"))
            .body(body)
    };
    let valid = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:same\r\nFN:Name\r\nEND:VCARD\r\n";
    assert_eq!(put(b, valid).send().await.unwrap().status(), 409);
    assert_eq!(
        put(b, valid)
            .header("if-match", "*")
            .send()
            .await
            .unwrap()
            .status(),
        412
    );
    let missing_fn = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:same\r\nEND:VCARD\r\n";
    assert_eq!(put(a, missing_fn).send().await.unwrap().status(), 422);
    let got = f.call("ContactCard/get", json!({"ids":[id]})).await;
    assert_eq!(got["list"][0]["name"]["full"], "Name");
}

#[tokio::test]
async fn address_book_membership_requires_true_before_and_after_resolving_ids() {
    let f = Fixture::new().await;
    let books = f.call("AddressBook/get", json!({})).await;
    let book = books["list"][0]["id"].as_str().unwrap();
    let created = f
        .call(
            "ContactCard/set",
            json!({"create":{
                "valid":{"addressBookIds":{book:true}},
                "boolean":{"addressBookIds":{book:false}},
                "string":{"addressBookIds":{book:"yes"}},
                "number":{"addressBookIds":{book:1}},
                "null":{"addressBookIds":{book:null}}
            }}),
        )
        .await;
    for key in ["boolean", "string", "number", "null"] {
        assert_eq!(created["notCreated"][key]["type"], "invalidProperties");
        assert_eq!(
            created["notCreated"][key]["properties"],
            json!(["addressBookIds"])
        );
    }
    let id = created["created"]["valid"]["id"].as_str().unwrap();
    let state = &created["newState"];
    let path = format!("addressBookIds/{book}");
    let patched = f
        .call("ContactCard/set", json!({"update":{id:{path:false}}}))
        .await;
    assert_eq!(patched["notUpdated"][id]["type"], "invalidProperties");
    assert_eq!(
        patched["notUpdated"][id]["properties"],
        json!(["addressBookIds"])
    );
    assert_eq!(&patched["newState"], state);

    // Both keys name the same book. Resolving the alias cannot hide its bad value.
    let response: Value = f
        .client
        .post(format!("{}/jmap", f.url))
        .basic_auth("alice@example.com", Some("password"))
        .json(&json!({
            "using":["urn:ietf:params:jmap:core","urn:ietf:params:jmap:contacts"],
            "createdIds":{"book":book},
            "methodCalls":[["ContactCard/set",{
                "accountId":"1","update":{id:{"addressBookIds":{"#book":"yes",book:true}}}
            },"set"]]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let result = &response["methodResponses"][0][1];
    assert_eq!(result["notUpdated"][id]["type"], "invalidProperties");
    assert_eq!(
        result["notUpdated"][id]["properties"],
        json!(["addressBookIds"])
    );
    assert_eq!(&result["newState"], state);
    let got = f.call("ContactCard/get", json!({"ids":[id]})).await;
    assert_eq!(got["list"][0]["addressBookIds"], json!({book:true}));
}

#[tokio::test]
async fn moving_a_card_reports_old_dav_hrefs_without_destroying_the_jmap_card() {
    let f = Fixture::new().await;
    let books = f
        .call(
            "AddressBook/set",
            json!({"create":{
                "a":{"name":"Source"},"b":{"name":"Second source"},"c":{"name":"Destination"}
            }}),
        )
        .await;
    let a = books["created"]["a"]["id"].as_str().unwrap();
    let b = books["created"]["b"]["id"].as_str().unwrap();
    let c = books["created"]["c"]["id"].as_str().unwrap();
    let created = f
        .call(
            "ContactCard/set",
            json!({"create":{"card":{
                "uid":"moved","addressBookIds":{a:true},"name":{"full":"Mover"}
            }}}),
        )
        .await;
    let id = created["created"]["card"]["id"].as_str().unwrap();
    let since = created["newState"].as_str().unwrap();
    let change = |book: &str| {
        f.call(
            "ContactCard/set",
            json!({"update":{id:{"addressBookIds":{book:true}}}}),
        )
    };
    assert!(change(b).await["updated"].get(id).is_some());
    let second = change(c).await;
    assert!(second["updated"].get(id).is_some());

    let token = format!("https://mixviu.ai/ns/sync/{since}");
    for book in [a, b] {
        let answer = sync_carddav(&f, book, &token).await;
        assert!(
            answer.contains(&format!("/dav/addressbooks/1/{book}/moved.vcf")),
            "{answer}"
        );
        assert!(answer.contains("404 Not Found"), "{answer}");
    }
    let destination = sync_carddav(&f, c, &token).await;
    assert!(
        destination.contains("moved.vcf") && destination.contains("200 OK"),
        "{destination}"
    );
    let initial = sync_carddav(&f, a, "").await;
    assert!(!initial.contains("moved.vcf"), "{initial}");
    let delta = f
        .call("ContactCard/changes", json!({"sinceState":since}))
        .await;
    assert_eq!(delta["updated"], json!([id]));
    assert_eq!(delta["destroyed"], json!([]));
}

#[tokio::test]
async fn one_change_reports_two_dav_departures_and_preserves_migrated_history() {
    use maild::db::{changelog::record_tx, contact::record_book_departures};

    let f = Fixture::new().await;
    let books = f
        .call(
            "AddressBook/set",
            json!({"create":{
                "a":{"name":"First source"},"b":{"name":"Second source"},
                "c":{"name":"Destination"},"d":{"name":"Historical source"}
            }}),
        )
        .await;
    let book = |key: &str| books["created"][key]["id"].as_str().unwrap();
    let (a, b, c, d) = (book("a"), book("b"), book("c"), book("d"));
    let card = f
        .call(
            "ContactCard/set",
            json!({"create":{"card":{"uid":"moved","addressBookIds":{a:true}}}}),
        )
        .await;
    let id = card["created"]["card"]["id"].as_str().unwrap();
    let card_id = uuid::Uuid::parse_str(id).unwrap();
    let since = card["newState"].as_str().unwrap();
    let db = &f.built.app_state.db;
    let historical_change = {
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "DROP TABLE dav_contact_moves;
             CREATE TABLE dav_contact_moves (
                 change_id INTEGER PRIMARY KEY REFERENCES changelog(id) ON DELETE CASCADE,
                 collection_id TEXT NOT NULL,
                 uid TEXT NOT NULL
             );",
        )
        .unwrap();
        let change = record_tx(&conn, 1, "ContactCard", card_id, "updated").unwrap();
        conn.execute(
            "INSERT INTO dav_contact_moves (change_id, collection_id, uid) VALUES (?1, ?2, 'moved')",
            rusqlite::params![change, d],
        )
        .unwrap();
        change
    };
    db.migrate().await.unwrap();
    db.migrate().await.unwrap();

    // The server advertises one book per card. Supply the two-source snapshot
    // at the departure writer boundary, while committing the real destination
    // and ContactCard update in the same transaction.
    let change = {
        let mut conn = db.conn.lock().unwrap();
        let tx = conn.transaction().unwrap();
        tx.execute(
            "UPDATE contacts SET addressbook_id = ?1 WHERE account_id = 1 AND id = ?2",
            [c, id],
        )
        .unwrap();
        let change = record_tx(&tx, 1, "ContactCard", card_id, "updated").unwrap();
        let before = json!({a:true,b:true});
        let after = json!({b:false,c:true});
        record_book_departures(
            &tx,
            change,
            "moved",
            before.as_object().unwrap(),
            after.as_object().unwrap(),
        )
        .unwrap();
        tx.commit().unwrap();
        change
    };
    let token = format!("https://mixviu.ai/ns/sync/{since}");
    for source in [a, b, d] {
        let xml = sync_carddav(&f, source, &token).await;
        let href = format!("/dav/addressbooks/1/{source}/moved.vcf");
        assert_eq!(xml.matches(&href).count(), 1, "{xml}");
        assert!(xml.contains("404 Not Found"), "{xml}");
    }
    let destination = sync_carddav(&f, c, &token).await;
    assert!(
        destination.contains("moved.vcf") && destination.contains("200 OK"),
        "{destination}"
    );
    assert!(!destination.contains("404 Not Found"), "{destination}");
    let delta = f
        .call("ContactCard/changes", json!({"sinceState":since}))
        .await;
    assert_eq!(delta["updated"], json!([id]));
    assert_eq!(delta["destroyed"], json!([]));

    let conn = db.conn.lock().unwrap();
    conn.execute(
        "DELETE FROM changelog WHERE id IN (?1, ?2)",
        [historical_change, change],
    )
    .unwrap();
    let remaining: i64 = conn
        .query_row("SELECT count(*) FROM dav_contact_moves", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(remaining, 0, "departures follow the changelog lifetime");
}

async fn sync_carddav(f: &Fixture, book: &str, token: &str) -> String {
    let response = f.client.request(
        reqwest::Method::from_bytes(b"REPORT").unwrap(),
        format!("{}/dav/addressbooks/1/{book}/", f.url),
    )
    .basic_auth("alice@example.com", Some("password"))
    .body(format!(r#"<D:sync-collection xmlns:D="DAV:"><D:sync-token>{token}</D:sync-token><D:sync-level>1</D:sync-level><D:prop><D:getetag/></D:prop></D:sync-collection>"#))
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), 207);
    response.text().await.unwrap()
}
