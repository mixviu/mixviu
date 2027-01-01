// SPDX-License-Identifier: MIT OR Apache-2.0

use super::Fixture;
use serde_json::{Value, json};

async fn book(f: &Fixture) -> String {
    f.call("AddressBook/set", json!({"create":{"b":{"name":"People"}}}))
        .await["created"]["b"]["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn url(f: &Fixture, book: &str, uid: &str) -> String {
    format!("{}/dav/addressbooks/1/{book}/{uid}.vcf", f.url)
}

async fn put(f: &Fixture, url: &str, body: impl Into<reqwest::Body>) -> reqwest::Response {
    f.client
        .put(url)
        .basic_auth("alice@example.com", Some("password"))
        .body(body)
        .send()
        .await
        .unwrap()
}

async fn get(f: &Fixture, url: &str) -> String {
    f.client
        .get(url)
        .basic_auth("alice@example.com", Some("password"))
        .header("Accept", "text/vcard; version=4.0")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap()
}

#[tokio::test]
async fn unversioned_carddav_requests_get_vcard_three() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let endpoint = url(&f, &b, "negotiation");
    let raw = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:negotiation\r\nFN:Group\r\nKIND:group\r\nMEMBER:mailto:a@example.com\r\nEND:VCARD\r\n";
    assert_eq!(put(&f, &endpoint, raw).await.status(), 201);
    for (accept, status, version) in [
        (None, 200, "3.0"),
        (Some("*/*"), 200, "3.0"),
        (Some("text/vcard"), 200, "3.0"),
        (Some("text/vcard; version=4.0"), 200, "4.0"),
        (Some("text/vcard; version=2.1"), 406, ""),
        (Some("application/json"), 406, ""),
    ] {
        let mut request = f
            .client
            .get(&endpoint)
            .basic_auth("alice@example.com", Some("password"));
        if let Some(accept) = accept {
            request = request.header("Accept", accept);
        }
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), status);
        let text = response.text().await.unwrap();
        if status == 200 {
            assert!(text.contains(&format!("VERSION:{version}")), "{text}");
            assert_eq!(
                text.contains("X-ADDRESSBOOKSERVER-MEMBER:"),
                version == "3.0"
            );
        }
    }
    let collection = format!("{}/dav/addressbooks/1/{b}/", f.url);
    for (attributes, status, expected) in [
        ("", 207, "X-ADDRESSBOOKSERVER-KIND:group"),
        (" version=\"4.0\"", 207, "\r\nKIND:group"),
        (" version=\"2.1\"", 403, "supported-address-data"),
        (
            " content-type=\"application/json\"",
            403,
            "supported-address-data",
        ),
    ] {
        let response = f.client.request("REPORT".parse::<reqwest::Method>().unwrap(), &collection)
            .basic_auth("alice@example.com", Some("password"))
            .body(format!(r#"<C:addressbook-multiget xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav"><D:prop><C:address-data{attributes}/></D:prop><D:href>/dav/addressbooks/1/{b}/negotiation.vcf</D:href></C:addressbook-multiget>"#))
            .send().await.unwrap();
        assert_eq!(response.status(), status);
        let text = response.text().await.unwrap();
        assert!(text.contains(expected), "{text}");
    }
}

async fn put_matched(
    f: &Fixture,
    url: &str,
    tag: &reqwest::header::HeaderValue,
    body: String,
) -> reqwest::Response {
    f.client
        .put(url)
        .basic_auth("alice@example.com", Some("password"))
        .header("If-Match", tag)
        .body(body)
        .send()
        .await
        .unwrap()
}

async fn card(f: &Fixture, uid: &str) -> Value {
    let ids = f
        .call("ContactCard/query", json!({"filter":{"uid":uid}}))
        .await;
    let got = f.call("ContactCard/get", json!({"ids":ids["ids"]})).await;
    got["list"][0].clone()
}

#[tokio::test]
async fn group_before_contacts_resolves_text_uuid_and_uri_members() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let keys = [
        "a",
        "a b",
        "a%20b",
        "é",
        "ABCDEF12-3456-7890-ABCD-EF1234567890",
        "urn:uuid:fedcba98-7654-3210-fedc-ba9876543210",
        "https://example.com/a%20b",
    ];
    let members: serde_json::Map<_, _> = keys
        .iter()
        .map(|key| ((*key).into(), json!(true)))
        .collect();
    let created = f
        .call(
            "ContactCard/set",
            json!({"create":{"g":{
                "uid":"outbound","kind":"group","members":members,"addressBookIds":{&b:true}
            }}}),
        )
        .await;
    assert!(created["created"]["g"]["id"].is_string(), "{created}");
    let raw = get(&f, &url(&f, &b, "outbound"))
        .await
        .replace("UID:outbound", "UID:inbound");
    assert_eq!(put(&f, &url(&f, &b, "inbound"), raw).await.status(), 201);
    assert_eq!(card(&f, "inbound").await["members"]["urn:uuid:a%20b"], true);
    for key in keys {
        let mut endpoint =
            reqwest::Url::parse(&format!("{}/dav/addressbooks/1/{b}/", f.url)).unwrap();
        endpoint
            .path_segments_mut()
            .unwrap()
            .pop_if_empty()
            .push(&format!("{key}.vcf"));
        if matches!(key, "a b" | "é") {
            let body =
                format!("BEGIN:VCARD\r\nVERSION:4.0\r\nUID:{key}\r\nFN:Person\r\nEND:VCARD\r\n");
            assert_eq!(put(&f, endpoint.as_str(), body).await.status(), 201);
        } else {
            let created = f
                .call(
                    "ContactCard/set",
                    json!({"create":{"p":{
                        "uid":key,"addressBookIds":{&b:true}
                    }}}),
                )
                .await;
            assert!(
                created["created"]["p"]["id"].is_string(),
                "{key}: {created}"
            );
        }
        assert!(
            get(&f, endpoint.as_str())
                .await
                .lines()
                .any(|line| line.strip_prefix("UID:") == Some(key))
        );
    }
    assert_eq!(card(&f, "inbound").await["members"], json!(members));
    let matched = f
        .call("ContactCard/query", json!({"filter":{"hasMember":"a"}}))
        .await;
    assert_eq!(matched["ids"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn three_emails_two_phones_round_trip_from_either_protocol() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let created = f
        .call(
            "ContactCard/set",
            json!({"create":{"p":{
                "uid":"jmap","addressBookIds":{&b:true},"name":{"full":"Zoë"},
                "emails":{"first":{"address":"a@example.com","pref":1},
                    "middle":{"address":"b@example.com","contexts":{"work":true}},
                    "last":{"address":"c@example.com","contexts":{"private":true}}},
                "phones":{"mobile":{"number":"111","features":{"mobile":true}},
                    "work":{"number":"222","contexts":{"work":true},"pref":1}}
            }}}),
        )
        .await;
    assert!(created["created"]["p"]["id"].is_string(), "{created}");
    let from_phone = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:dav\r\nFN:Zoë\r\nN:山田;Zoë;;;\r\n\
        EMAIL;PREF=1:a@example.com\r\nEMAIL;TYPE=work;X-EXAMPLE=\"a:b;c\":b@example.com\r\n\
        EMAIL;TYPE=home:c@example.com\r\nTEL;TYPE=cell:111\r\nTEL;TYPE=work;PREF=1:222\r\nX-KEEP:yes\r\nEND:VCARD\r\n";
    assert_eq!(put(&f, &url(&f, &b, "dav"), from_phone).await.status(), 201);
    assert_eq!(
        card(&f, "dav").await["name"]["components"][1]["value"],
        "Zoë"
    );
    for uid in ["jmap", "dav"] {
        let mut expected = card(&f, uid).await;
        let endpoint = url(&f, &b, uid);
        let raw = get(&f, &endpoint).await;
        assert!(
            raw.contains("a@example.com") && raw.contains("c@example.com") && raw.contains(":222")
        );
        assert_eq!(
            put(
                &f,
                &endpoint,
                raw.replace("b@example.com", "edited@example.com")
            )
            .await
            .status(),
            204
        );
        let email = if uid == "jmap" { "middle" } else { "p0000001" };
        expected["emails"][email]["address"] = json!("edited@example.com");
        assert_eq!(card(&f, uid).await, expected);
    }
    let before = card(&f, "dav").await;
    let id = before["id"].as_str().unwrap();
    let edit = f
        .call(
            "ContactCard/set",
            json!({"update":{id:{
                "emails/default/address":"jmap@example.com", "phones/p0000001/number":"333"
            }}}),
        )
        .await;
    assert!(edit["updated"].get(id).is_some(), "{edit}");
    let raw = get(&f, &url(&f, &b, "dav")).await;
    for value in [
        "jmap@example.com",
        "edited@example.com",
        "c@example.com",
        ":111",
        ":333",
        "X-KEEP:yes",
        "X-EXAMPLE=\"a:b;c\"",
    ] {
        assert!(raw.contains(value), "{value}: {raw}");
    }
}

#[tokio::test]
async fn group_edits_keep_missing_and_nested_members_and_allow_empty_groups() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let created = f.call("ContactCard/set", json!({"create":{
        "nested":{"uid":"nested","kind":"group","members":{},"addressBookIds":{&b:true}},
        "gone":{"uid":"gone","addressBookIds":{&b:true}},
        "remove":{"uid":"remove","addressBookIds":{&b:true}},
        "group":{"uid":"group","kind":"group","addressBookIds":{&b:true},"members":{
            "nested":true,"gone":true,"remove":true,"mailto:absent@example.com":true,"https://example.com/m":true
        }}
    }})).await;
    let gone = &created["created"]["gone"]["id"];
    assert!(gone.is_string(), "{created}");
    f.call("ContactCard/set", json!({"destroy":[gone]})).await;
    let endpoint = url(&f, &b, "group");
    let raw = get(&f, &endpoint).await;
    assert_eq!(
        raw.lines()
            .filter(|line| line.starts_with("MEMBER:"))
            .count(),
        5
    );
    let raw = raw
        .replace("MEMBER:urn:uuid:remove\r\n", "")
        .replace("END:VCARD", "X-KEEP:yes\r\nEND:VCARD");
    assert_eq!(put(&f, &endpoint, raw).await.status(), 204);
    let group = card(&f, "group").await;
    assert_eq!(
        group["members"],
        json!({"nested":true,"gone":true,"mailto:absent@example.com":true,"https://example.com/m":true})
    );
    let id = group["id"].as_str().unwrap();
    f.call("ContactCard/set", json!({"update":{id:{"members":{}}}}))
        .await;
    let raw = get(&f, &endpoint).await;
    assert!(
        raw.contains("KIND:group") && raw.contains("X-KEEP:yes") && !raw.contains("MEMBER:"),
        "{raw}"
    );
    assert_eq!(card(&f, "group").await["members"], json!({}));
}

#[tokio::test]
async fn negotiated_vcard_three_group_round_trip() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let collection = format!("{}/dav/addressbooks/1/{b}/", f.url);
    let endpoint = url(&f, &b, "group3");
    let members = json!({"mailto:a@example.com":true,"mailto:b@example.com":true,
        "mailto:c@example.com":true,"mailto:d@example.com":true,"mailto:e@example.com":true});
    f.call(
        "ContactCard/set",
        json!({"create":{"g":{
            "uid":"group3","kind":"group","members":members,"addressBookIds":{&b:true}
        }}}),
    )
    .await;
    let advertised = f
        .client
        .request(
            reqwest::Method::from_bytes(b"PROPFIND").unwrap(),
            &collection,
        )
        .header("Depth", "0")
        .basic_auth("alice@example.com", Some("password"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        advertised.contains("version=\"3.0\"") && advertised.contains("version=\"4.0\""),
        "{advertised}"
    );
    let report = f
        .client
        .request(reqwest::Method::from_bytes(b"REPORT").unwrap(), &collection)
        .basic_auth("alice@example.com", Some("password"))
        .body(format!(
            r#"<C:addressbook-multiget xmlns:C="urn:ietf:params:xml:ns:carddav" xmlns:D="DAV:">
            <D:prop><D:getetag/><C:address-data content-type="text/vcard" version="3.0"/></D:prop>
            <D:href>/dav/addressbooks/1/{b}/group3.vcf</D:href></C:addressbook-multiget>"#
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(report.status(), 207);
    let xml = report.text().await.unwrap();
    let start = xml.find("BEGIN:VCARD").unwrap();
    let end = start + xml[start..].find("</CR:address-data>").unwrap();
    let wire = &xml[start..end];
    assert!(
        wire.contains("VERSION:3.0\r\n") && wire.contains("X-ADDRESSBOOKSERVER-KIND:group"),
        "{wire}"
    );
    assert_eq!(
        wire.lines()
            .filter(|line| line.starts_with("X-ADDRESSBOOKSERVER-MEMBER:"))
            .count(),
        5
    );
    let edit = wire.replace("X-ADDRESSBOOKSERVER-MEMBER:mailto:c@example.com\r\n", "");
    assert_eq!(put(&f, &endpoint, edit.clone()).await.status(), 204);
    assert_eq!(
        put(
            &f,
            &url(&f, &b, "import3"),
            edit.replace("UID:group3", "UID:import3")
        )
        .await
        .status(),
        201
    );
    let mut expected = members;
    expected
        .as_object_mut()
        .unwrap()
        .remove("mailto:c@example.com");
    for uid in ["group3", "import3"] {
        let card = card(&f, uid).await;
        assert_eq!(card["members"], expected);
        let v4 = get(&f, &url(&f, &b, uid)).await;
        assert!(
            v4.contains("VERSION:4.0") && v4.contains("\r\nMEMBER:mailto:a@example.com"),
            "{v4}"
        );
    }
}

#[tokio::test]
async fn carddav_type_edits_use_the_clients_values() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let endpoint = url(&f, &b, "type-edit");
    let original = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:type-edit\r\nFN:Example\r\nN:;;;;\r\nTEL;TYPE=home,X-OLD:123\r\nTEL;TYPE=X-KEEP:777\r\nEND:VCARD\r\n";
    let created = put(&f, &endpoint, original).await;
    assert_eq!(created.status(), 201);
    let view = original
        .replace("VERSION:3.0", "VERSION:4.0")
        .replace("home,X-OLD:123", "work,X-NEW:123");
    let changed = put_matched(&f, &endpoint, &created.headers()["etag"], view).await;
    assert_eq!(changed.status(), 204);
    let read = get(&f, &endpoint).await;
    assert!(read.contains("TEL;TYPE=work,X-NEW:123\r\n"), "{read}");
    assert!(read.contains("TEL;TYPE=X-KEEP:777\r\n"), "{read}");
    assert!(!read.contains("X-OLD"), "{read}");
}

#[tokio::test]
async fn type_parameters_keep_required_quotes_across_versions() {
    use davproto::vcard::{Version, convert_version};
    let f = Fixture::new().await;
    let b = book(&f).await;
    let endpoint = url(&f, &b, "quoted-type");
    let prefix = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:quoted-type\r\nFN:Example\r\nN:;;;;\r\n";
    let old = "EMAIL;TYPE=\"a:b\":x@example.com";
    let raw = format!("{prefix}{old}\r\nEND:VCARD\r\n");
    let created = put(&f, &endpoint, raw.clone()).await;
    assert_eq!(created.status(), 201);
    let view = convert_version(&raw, Version::V4);
    assert!(view.lines().any(|line| line == old), "{view}");
    let edit = "EMAIL;TYPE=\"c;d\",\"e,f\",home:x@example.com";
    let response = put_matched(
        &f,
        &endpoint,
        &created.headers()["etag"],
        view.replace(old, edit),
    )
    .await;
    assert_eq!(response.status(), 204);
    assert_ne!(response.headers()["etag"], created.headers()["etag"]);
    let saved = get(&f, &endpoint).await;
    assert!(saved.lines().any(|line| line == edit), "{saved}");
    assert_eq!(
        card(&f, "quoted-type").await["emails"]["default"]["address"],
        "x@example.com"
    );
}

#[tokio::test]
async fn guarded_cross_version_delete_removes_all_n_properties() {
    use davproto::vcard::{Version, convert_version};
    let f = Fixture::new().await;
    let b = book(&f).await;
    let endpoint = url(&f, &b, "delete-n");
    let raw = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:delete-n\r\nFN:Example\r\nFN;LANGUAGE=fr:Exemple\r\nN:Example;Main;;;;Other;\r\nN;LANGUAGE=fr:Exemple;Alt;;;;Hidden;\r\nEND:VCARD\r\n";
    let created = put(&f, &endpoint, raw).await;
    assert_eq!(created.status(), 201);
    let view = convert_version(raw, Version::V3);
    let without_n = view
        .lines()
        .filter(|line| !line.starts_with("N:") && !line.starts_with("N;"))
        .collect::<Vec<_>>()
        .join("\r\n")
        + "\r\n";
    let no_fn = without_n
        .lines()
        .filter(|line| !line.starts_with("FN"))
        .collect::<Vec<_>>()
        .join("\r\n")
        + "\r\n";
    let previous = &created.headers()["etag"];
    assert_eq!(
        put_matched(&f, &endpoint, previous, no_fn).await.status(),
        422
    );
    let edited = put_matched(&f, &endpoint, previous, without_n).await;
    assert_eq!(edited.status(), 204);
    assert_ne!(&edited.headers()["etag"], previous);
    let saved = get(&f, &endpoint).await;
    assert!(
        saved
            .lines()
            .all(|line| !line.starts_with("N:") && !line.starts_with("N;")),
        "{saved}"
    );
    assert!(saved.contains("FN;LANGUAGE=fr:Exemple"));
    assert!(card(&f, "delete-n").await["name"]["components"].is_null());
}

#[tokio::test]
async fn alternate_name_keeps_hidden_fields_after_a_parameter_edit() {
    use davproto::vcard::{Version, convert_version};
    let f = Fixture::new().await;
    let b = book(&f).await;
    for (uid, guarded) in [("guarded-name", true), ("unguarded-name", false)] {
        let endpoint = url(&f, &b, uid);
        let raw = format!(
            "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:{uid}\r\nFN:Example\r\nN:Example;Main;;;\r\nN;LANGUAGE=fr:Exemple;Second;;;;Cache;\r\nN;LANGUAGE=de:Beispiel;Dritte;;;;Versteckt;\r\nEND:VCARD\r\n"
        );
        let created = put(&f, &endpoint, raw.clone()).await;
        assert_eq!(created.status(), 201);
        let view = convert_version(&raw, Version::V3)
            .replace("LANGUAGE=fr:Exemple;Second", "LANGUAGE=it:Esempio;Altro");
        let response = if guarded {
            put_matched(&f, &endpoint, &created.headers()["etag"], view).await
        } else {
            put(&f, &endpoint, view).await
        };
        assert_eq!(response.status(), 204);
        let saved = get(&f, &endpoint).await;
        assert!(
            saved.contains("N;LANGUAGE=it:Esempio;Altro;;;;Cache;\r\n"),
            "{saved}"
        );
        assert!(
            saved.contains("N;LANGUAGE=de:Beispiel;Dritte;;;;Versteckt;\r\n"),
            "{saved}"
        );
        assert!(!saved.contains("LANGUAGE=fr"), "{saved}");
    }
}

#[tokio::test]
async fn unguarded_cross_version_edits_replace_only_their_counterparts() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let endpoint = url(&f, &b, "raw-edit");
    let prefix = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:raw-edit\r\nFN:Example\r\nN:Example;;;;\r\n";
    let original = format!(
        "{prefix}PHOTO;ENCODING=b:AAAA\r\nFN;LANGUAGE=fr:Ancien\r\nFN;LANGUAGE=de:Beispiel\r\nN;LANGUAGE=fr:Ancien;;;;\r\nX-FOO;P=1:old\r\nX-KEEP:yes\r\nEND:VCARD\r\n"
    );
    assert_eq!(put(&f, &endpoint, original).await.status(), 201);
    let view = prefix.replace("3.0", "4.0");
    let incoming = format!(
        "{view}PHOTO;ENCODING=b:BBBB\r\nFN;LANGUAGE=fr:Nouveau\r\nN;LANGUAGE=fr:Nouveau;;;;\r\nX-FOO;P=2:new\r\nX-NEW:here\r\nEND:VCARD\r\n"
    );
    assert_eq!(put(&f, &endpoint, incoming).await.status(), 204);
    let saved = get(&f, &endpoint).await;
    for value in [
        "PHOTO:data:application/octet-stream;base64,BBBB",
        "FN;LANGUAGE=fr:Nouveau",
        "FN;LANGUAGE=de:Beispiel",
        "N;LANGUAGE=fr:Nouveau;;;;",
        "X-FOO;P=2:new",
        "X-KEEP:yes",
        "X-NEW:here",
    ] {
        assert_eq!(
            saved.lines().filter(|line| *line == value).count(),
            1,
            "{saved}"
        );
    }
    for value in ["AAAA", "Ancien", "X-FOO;P=1"] {
        assert!(!saved.contains(value), "{saved}");
    }
}

#[tokio::test]
async fn exact_etag_replaces_sent_unknown_properties_across_versions() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let endpoint = url(&f, &b, "extensions");
    let start = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:extensions\r\nFN:Example\r\nN:;;;;\r\n";
    let created = put(
        &f,
        &endpoint,
        format!("{start}X-FOO:old\r\nX-FOO:other\r\nX-KEEP:present\r\nEND:VCARD\r\n"),
    )
    .await;
    assert_eq!(created.status(), 201);
    let view = start.replace("3.0", "4.0");
    let changed = put_matched(
        &f,
        &endpoint,
        &created.headers()["etag"],
        format!("{view}X-FOO:new\r\nEND:VCARD\r\n"),
    )
    .await;
    assert_eq!(changed.status(), 204);
    assert_ne!(changed.headers()["etag"], created.headers()["etag"]);
    let saved = get(&f, &endpoint).await;
    assert_eq!(
        saved
            .lines()
            .filter(|line| line.starts_with("X-FOO"))
            .collect::<Vec<_>>(),
        ["X-FOO:new"]
    );
    assert!(saved.contains("X-KEEP:present\r\n"));
}

#[tokio::test]
async fn exact_etag_edits_secondary_names_from_another_version() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let endpoint = url(&f, &b, "name-edits");
    let original = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:name-edits\r\nFN:Example\r\nN:Example;First;;;\r\nFN;LANGUAGE=fr:Deuxième\r\nN;LANGUAGE=fr:Exemple;Deuxième;;;\r\nEND:VCARD\r\n";
    let created = put(&f, &endpoint, original).await;
    assert_eq!(created.status(), 201);
    let view = original.replace("VERSION:3.0", "VERSION:4.0");
    let changed = put_matched(
        &f,
        &endpoint,
        &created.headers()["etag"],
        view.replace("Deuxième", "Autre"),
    )
    .await;
    assert_eq!(changed.status(), 204);
    assert_ne!(changed.headers()["etag"], created.headers()["etag"]);
    let read = get(&f, &endpoint).await;
    assert!(read.contains("FN;LANGUAGE=fr:Autre\r\n"));
    assert!(read.contains("N;LANGUAGE=fr:Exemple;Autre;;;\r\n"));
    let without_variant = view
        .lines()
        .filter(|line| !line.contains("LANGUAGE=fr"))
        .collect::<Vec<_>>()
        .join("\r\n")
        + "\r\n";
    let deleted = put_matched(&f, &endpoint, &changed.headers()["etag"], without_variant).await;
    assert_eq!(deleted.status(), 204);
    assert_ne!(deleted.headers()["etag"], changed.headers()["etag"]);
    let read = get(&f, &endpoint).await;
    assert!(!read.contains("LANGUAGE=fr"));
    assert!(read.contains("FN:Example\r\nN:Example;First;;;\r\n"));
}

#[tokio::test]
async fn exact_etag_updates_inline_photos_from_another_version() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let endpoint = url(&f, &b, "photo-edit");
    let template = |version, photo| {
        format!(
            "BEGIN:VCARD\r\nVERSION:{version}\r\nUID:photo-edit\r\nFN:Example\r\nN:;;;;\r\n{photo}END:VCARD\r\n"
        )
    };
    let mut response = put(&f, &endpoint, template("3.0", "")).await;
    assert_eq!(response.status(), 201);
    for photo in [
        "PHOTO:data:application/octet-stream;base64,AAAA\r\n",
        "PHOTO:data:application/octet-stream;base64,BBBB\r\n",
        "",
    ] {
        let previous = response.headers()["etag"].clone();
        response = put_matched(&f, &endpoint, &previous, template("4.0", photo)).await;
        assert_eq!(response.status(), 204);
        assert_ne!(response.headers()["etag"], previous);
        let saved = get(&f, &endpoint).await;
        assert_eq!(
            saved.lines().find(|line| line.starts_with("PHOTO")),
            (!photo.is_empty()).then(|| photo.trim_end())
        );
    }
}

#[tokio::test]
async fn inline_media_round_trips_between_versions_without_rewriting_the_picture() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let endpoint = url(&f, &b, "picture");
    let raw = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:picture\r\nFN:Example\r\nN:;;;;\r\nTEL:111\r\nPHOTO;ENCODING=BASE64:/9j/AA==\r\nPHOTO;VALUE=uri:https://example.com/p.png\r\nEND:VCARD\r\n";
    let created = put(&f, &endpoint, raw).await;
    assert_eq!(created.status(), 201);
    let view = get(&f, &endpoint).await;
    assert!(
        view.contains("PHOTO:data:image/jpeg;base64,/9j/AA==\r\n"),
        "{view}"
    );
    assert!(
        view.contains("PHOTO:https://example.com/p.png\r\n"),
        "{view}"
    );
    let previous = &created.headers()["etag"];
    let noop = put_matched(&f, &endpoint, previous, view.clone()).await;
    assert_eq!(noop.headers()["etag"], previous);
    let edited = put_matched(&f, &endpoint, previous, view.replace("TEL:111", "TEL:222")).await;
    assert_eq!(edited.status(), 204);
    let stored = f
        .client
        .get(&endpoint)
        .header("Accept", "text/vcard; version=3.0")
        .basic_auth("alice@example.com", Some("password"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(stored, raw.replace("TEL:111", "TEL:222"));
}

#[tokio::test]
async fn phone_edits_keep_whole_client_cards_before_and_after_upgrade() {
    const PHOTO: &str = "R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";
    let shapes = [
        (
            "apple",
            "3.0",
            "item1.EMAIL;type=pref:alice@example.com\r\nitem1.X-ABLabel:_$!<Home>!$_\r\nitem2.X-ABDATE:2000-01-01\r\nX-ABShowAs:COMPANY\r\nNOTE:One folded\r\n  line\r\n",
            "PHOTO;ENCODING=b;TYPE=GIF:",
        ),
        (
            "apple-group",
            "3.0",
            "X-ADDRESSBOOKSERVER-KIND:group\r\nX-ADDRESSBOOKSERVER-MEMBER:mailto:alice@example.com\r\n",
            "PHOTO;ENCODING=b;TYPE=GIF:",
        ),
        (
            "davx5-three",
            "3.0",
            "item1.EMAIL;TYPE=HOME:alice@example.com\r\nitem1.X-ABLabel:Friends\r\nX-ADDRESSBOOKSERVER-KIND:group\r\nX-ADDRESSBOOKSERVER-MEMBER:mailto:bob@example.com\r\n",
            "PHOTO;ENCODING=b:",
        ),
        (
            "davx5-four",
            "4.0",
            "item1.EMAIL;TYPE=home:alice@example.com\r\nitem1.X-ABLabel:Friends\r\nKIND:group\r\nMEMBER:mailto:bob@example.com\r\n",
            "PHOTO:data:image/gif;base64,",
        ),
        (
            "thunderbird",
            "4.0",
            "EMAIL;PREF=1:alice@example.com\r\nADR;TYPE=work:;;100 Waters Edge;Baytown;LA;30314;USA\r\nNOTE:One folded\r\n  line\r\n",
            "PHOTO:data:image/gif;base64,",
        ),
        (
            "google",
            "3.0",
            "item1.EMAIL;TYPE=INTERNET:alice@example.com\r\nitem1.X-ABLabel:_$!<Other>!$_\r\nORG:Example Co;Engineering\r\nCATEGORIES:My Contacts\r\n",
            "PHOTO;ENCODING=b;TYPE=GIF:",
        ),
    ];
    for legacy in [false, true] {
        let f = Fixture::new().await;
        let b = book(&f).await;
        let db = &f.built.app_state.db;
        let cases: Vec<_> = shapes.iter().map(|(key, version, extra, photo)| {
            let uid = format!("{key}-{legacy}");
            let raw = format!("BEGIN:VCARD\r\nVERSION:{version}\r\nUID:{uid}\r\nFN:John Doe\r\nN:Doe;John;;;\r\nTEL;TYPE=CELL:111\r\n{extra}{photo}{PHOTO}\r\nEND:VCARD\r\n");
            (uid, raw, *version)
        }).collect();
        if legacy {
            let c = db.conn.lock().unwrap();
            c.execute(
                "DELETE FROM dav_contact_jmap_only WHERE change_id IN (0,-1)",
                [],
            )
            .unwrap();
            for (uid, raw, _) in &cases {
                let data = json!({
                    "@type":"Card", "uid":uid, "name":{"full":"John Doe","components":[
                        {"kind":"surname","value":"Doe"},{"kind":"given","value":"John"}
                    ]}, "phones":{"default":{"number":"111"}}, "mix:rawVCard":raw
                });
                c.execute("INSERT INTO contacts(id,account_id,addressbook_id,uid,data,full_name,email,company) VALUES (?1,1,?2,?3,?4,'John Doe',?5,?6)",
                    rusqlite::params![uuid::Uuid::new_v4().to_string(), b, uid, data.to_string(),
                    raw.contains("EMAIL;").then_some("alice@example.com"), raw.contains("ORG:").then_some("Example Co")]).unwrap();
            }
        } else {
            for (uid, raw, _) in &cases {
                assert_eq!(put(&f, &url(&f, &b, uid), raw.clone()).await.status(), 201);
            }
        }
        if legacy {
            db.migrate().await.unwrap();
        }
        for (uid, raw, stored_version) in cases {
            let endpoint = url(&f, &b, &uid);
            let get_version = |version: &str| {
                f.client
                    .get(&endpoint)
                    .basic_auth("alice@example.com", Some("password"))
                    .header("Accept", format!("text/vcard; version={version}"))
                    .send()
            };
            let without_phone = |body: &str| {
                body.split_inclusive('\n')
                    .filter(|line| !line.starts_with("TEL"))
                    .collect::<String>()
            };
            let mut old_number = "111";
            for (version, next) in [("3.0", "222"), ("4.0", "333")] {
                let response = get_version(version)
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
                let tag = response.headers()["etag"].clone();
                let view = response.text().await.unwrap();
                assert!(
                    view.contains(&format!("VERSION:{version}")),
                    "{uid}: {view}"
                );
                let edit = view.replace(&format!(":{old_number}\r\n"), &format!(":{next}\r\n"));
                assert_ne!(edit, view, "{uid}");
                assert_eq!(
                    put_matched(&f, &endpoint, &tag, edit).await.status(),
                    204,
                    "{uid}"
                );
                let stored = get_version(stored_version)
                    .await
                    .unwrap()
                    .text()
                    .await
                    .unwrap();
                assert_eq!(without_phone(&stored), without_phone(&raw), "{uid}");
                assert!(stored.contains(&format!(":{next}\r\n")), "{uid}: {stored}");
                old_number = next;
            }
        }
    }
}

#[tokio::test]
async fn exact_etag_allows_deletions_from_either_vcard_view() {
    use davproto::vcard::{Version, convert_version, parse_vcf};

    let f = Fixture::new().await;
    let b = book(&f).await;
    for (uid, stored, viewed) in [
        ("from-three", Version::V3, Version::V4),
        ("from-four", Version::V4, Version::V3),
    ] {
        let endpoint = url(&f, &b, uid);
        let original = format!(
            "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:{uid}\r\nFN:Example\r\nN:;;;;\r\nEMAIL;PREF=2:keep@example.com\r\nEMAIL:remove@example.com\r\nTEL:123\r\nORG:Remove Co\r\nNOTE:Remove note\r\nX-KEEP:yes\r\nEND:VCARD\r\n"
        );
        let created = put(
            &f,
            &endpoint,
            convert_version(&original, stored).into_owned(),
        )
        .await;
        assert_eq!(created.status(), 201);
        let tag = &created.headers()["etag"];
        let collection = format!("{}/dav/addressbooks/1/{b}/", f.url);
        let xml = f.client.request(reqwest::Method::from_bytes(b"REPORT").unwrap(), &collection)
            .basic_auth("alice@example.com", Some("password"))
            .body(format!(r#"<C:addressbook-multiget xmlns:C="urn:ietf:params:xml:ns:carddav" xmlns:D="DAV:"><D:prop><C:address-data version="{}"/></D:prop><D:href>/dav/addressbooks/1/{b}/{uid}.vcf</D:href></C:addressbook-multiget>"#, viewed.as_str()))
            .send().await.unwrap().text().await.unwrap();
        let card = xml
            .split_once("<CR:address-data>")
            .unwrap()
            .1
            .split_once("</CR:address-data>")
            .unwrap()
            .0;
        assert!(card.contains(&format!("VERSION:{}", viewed.as_str())));
        let body = card
            .lines()
            .filter(|line| {
                !line.contains("remove@example.com")
                    && !line.starts_with("TEL:")
                    && !line.starts_with("ORG:")
                    && !line.starts_with("NOTE:")
            })
            .collect::<Vec<_>>()
            .join("\r\n")
            + "\r\n";
        let edited = f
            .client
            .put(&endpoint)
            .basic_auth("alice@example.com", Some("password"))
            .header("If-Match", tag)
            .body(body)
            .send()
            .await
            .unwrap();
        assert_eq!(edited.status(), 204);
        assert_ne!(&edited.headers()["etag"], tag);
        let saved = get(&f, &endpoint).await;
        for deleted in ["remove@example.com", "TEL:", "ORG:", "NOTE:"] {
            assert!(!saved.contains(deleted), "{saved}");
        }
        assert!(saved.contains("X-KEEP:yes"));
        assert!(saved.contains("keep@example.com"));
        if stored == Version::V4 {
            assert_eq!(
                parse_vcf(&saved).unwrap().data["emails"]["default"]["pref"],
                2
            );
        }
    }
}

#[tokio::test]
async fn legacy_set_edits_the_indexed_lines_and_creates_missing_maps() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let endpoint = url(&f, &b, "indexed");
    let raw = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:indexed\r\nFN:Example\r\nEMAIL:keep@example.com\r\nEMAIL;PREF=1:replace@example.com\r\nTEL:111\r\nTEL;PREF=1:222\r\nORG:Keep Co\r\nORG;PREF=1:Replace Co\r\nEND:VCARD\r\n";
    assert_eq!(put(&f, &endpoint, raw).await.status(), 201);
    let existing = card(&f, "indexed").await;
    let id = existing["id"].as_str().unwrap();
    let result = f.call("Contact/set", json!({"update":{id:{"email":"edited@example.com","phone":"333","company":"Edited Co"}}})).await;
    assert!(result["updated"].get(id).is_some(), "{result}");
    let edited = get(&f, &endpoint).await;
    for line in [
        "EMAIL:keep@example.com",
        "EMAIL;PREF=1:edited@example.com",
        "TEL:111",
        "TEL;PREF=1:333",
        "ORG:Keep Co",
        "ORG;PREF=1:Edited Co",
    ] {
        assert!(
            edited.lines().any(|actual| actual == line),
            "{line}: {edited}"
        );
    }
    let id = uuid::Uuid::new_v4().to_string();
    f.built.app_state.db.conn.lock().unwrap().execute(
        "INSERT INTO contacts(id,account_id,addressbook_id,uid,data,email,company) VALUES(?1,1,?2,'bare','{}','bare@example.com','Bare Co')",
        [&id, &b],
    ).unwrap();
    let result = f
        .call(
            "Contact/set",
            json!({"update":{&id:{"email":"new@example.com","company":"New Co"}}}),
        )
        .await;
    assert!(result["updated"].get(&id).is_some(), "{result}");
    let bare = card(&f, "bare").await;
    assert_eq!(bare["emails"]["default"]["address"], "new@example.com");
    assert_eq!(bare["organizations"]["default"]["name"], "New Co");
}

async fn sync(f: &Fixture, b: &str, state: &str) -> String {
    let response = f.client.request(reqwest::Method::from_bytes(b"REPORT").unwrap(),
        format!("{}/dav/addressbooks/1/{b}/", f.url))
        .basic_auth("alice@example.com", Some("password"))
        .body(format!(r#"<D:sync-collection xmlns:D="DAV:"><D:sync-token>https://mix.invalid/ns/sync/{state}</D:sync-token><D:sync-level>1</D:sync-level><D:prop><D:getetag/></D:prop></D:sync-collection>"#))
        .send().await.unwrap();
    assert_eq!(response.status(), 207);
    response.text().await.unwrap()
}

#[tokio::test]
async fn projection_upgrade_discards_preexisting_remembered_etags() {
    use davproto::{etag, vcard};
    let f = Fixture::new().await;
    let b = book(&f).await;
    let db = &f.built.app_state.db;
    let raw = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:tag-plain\r\nFN:Example\r\nEND:VCARD\r\n";
    let simple = json!({"name":{"full":"Example"},"mix:rawVCard":raw});
    let rich = json!({"name":{"full":"Example"},"notes":{"n":{"note":"Rich note"}}});
    let supplied = etag::strong(b"client-supplied tag");
    {
        let c = db.conn.lock().unwrap();
        c.execute("DELETE FROM dav_contact_jmap_only WHERE change_id=0", [])
            .unwrap();
        for (uid, original) in [("tag-plain", &simple), ("tag-rich", &rich)] {
            let rendered =
                vcard::contact_to_vcf(uid, Some("Example"), None, None, original).unwrap();
            let mut data = original.clone();
            data[etag::PREVIOUS_CONTACT_ETAG] = json!({
                "tag":supplied, "fingerprint":etag::strong(rendered.as_bytes())
            });
            c.execute("INSERT INTO contacts(id,account_id,addressbook_id,uid,data,full_name) VALUES (?1,1,?2,?3,?4,'Example')",
                rusqlite::params![uuid::Uuid::new_v4().to_string(), b, uid, data.to_string()]).unwrap();
        }
    }
    let tag = |uid| {
        f.client
            .get(url(&f, &b, uid))
            .basic_auth("alice@example.com", Some("password"))
            .send()
    };
    assert_eq!(tag("tag-rich").await.unwrap().headers()["etag"], supplied);
    let legacy = etag::legacy_for_contact("tag-plain", Some("Example"), None, None, &simple);
    let rendered = vcard::contact_to_vcf("tag-rich", Some("Example"), None, None, &rich).unwrap();
    for _ in 0..2 {
        db.migrate().await.unwrap();
        assert_eq!(tag("tag-plain").await.unwrap().headers()["etag"], legacy);
        assert_eq!(
            tag("tag-rich").await.unwrap().headers()["etag"],
            etag::strong(rendered.as_bytes())
        );
    }
}

#[tokio::test]
async fn projection_upgrade_and_noop_put_keep_state_and_etags_in_step() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let a = uuid::Uuid::new_v4();
    let plain = uuid::Uuid::new_v4();
    let before;
    let plain_etag;
    let rich = json!({"name":{"full":"Rich"},"emails":{"a":{"address":"a@example.com"},"b":{"address":"b@example.com"}}});
    let db = &f.built.app_state.db;
    {
        let c = db.conn.lock().unwrap();
        c.execute("DELETE FROM dav_contact_jmap_only WHERE change_id=0", [])
            .unwrap();
        let raw = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:simple\r\nFN:Simple\r\nEND:VCARD\r\n";
        let simple = json!({"name":{"full":"Simple"},"mix:rawVCard":raw});
        for (id, uid, data, name, email) in [
            (a, "rich", &rich, "Rich", Some("a@example.com")),
            (plain, "simple", &simple, "Simple", None),
        ] {
            c.execute("INSERT INTO contacts(id,account_id,addressbook_id,uid,data,full_name,email) VALUES (?1,1,?2,?3,?4,?5,?6)",
                rusqlite::params![id.to_string(), b, uid, data.to_string(), name, email]).unwrap();
            maild::db::changelog::record_tx(&c, 1, "ContactCard", id, "created").unwrap();
        }
        before = c.last_insert_rowid().to_string();
        plain_etag =
            davproto::etag::legacy_for_contact("simple", Some("Simple"), None, None, &simple);
    }
    db.migrate().await.unwrap();
    let delta = sync(&f, &b, &before).await;
    assert!(
        delta.contains("rich.vcf") && !delta.contains("simple.vcf"),
        "{delta}"
    );
    let tag = |uid| {
        f.client
            .get(url(&f, &b, uid))
            .basic_auth("alice@example.com", Some("password"))
            .send()
    };
    assert_eq!(tag("simple").await.unwrap().headers()["etag"], plain_etag);
    let rich_url = url(&f, &b, "rich");
    let response = tag("rich").await.unwrap();
    let etag = response.headers()["etag"].clone();
    assert_ne!(
        etag,
        davproto::etag::legacy_for_contact(
            "rich",
            Some("Rich"),
            Some("a@example.com"),
            None,
            &rich
        )
    );
    let raw = response.text().await.unwrap();
    assert!(raw.contains("b@example.com"));
    let read_state = || f.call("ContactCard/get", json!({"ids":[]}));
    let state = read_state().await["state"].as_str().unwrap().to_owned();
    db.migrate().await.unwrap();
    let same = put(&f, &rich_url, raw.clone()).await;
    assert_eq!(same.status(), 204);
    assert_eq!(same.headers()["etag"], etag);
    assert_eq!(read_state().await["state"], state);
    let edit = put(
        &f,
        &rich_url,
        raw.replace("b@example.com", "changed@example.com"),
    )
    .await;
    assert_eq!(edit.status(), 204);
    assert_ne!(edit.headers()["etag"], etag);
    assert_ne!(read_state().await["state"], state);
    assert!(sync(&f, &b, &state).await.contains("rich.vcf"));
}

#[tokio::test]
async fn upgrade_keeps_the_tag_and_sync_state_of_an_unchanged_vcard_three() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let db = &f.built.app_state.db;
    let uid = "old-three";
    let raw = "BEGIN:VCARD\nVERSION:3.0\nUID:old-three\nFN:Example\nX-KEEP:old\nEND:VCARD\n";
    let data = json!({"@type":"Card","mix:rawVCard":raw});
    let id = uuid::Uuid::new_v4();
    let previous = davproto::etag::legacy_for_contact(uid, Some("Example"), None, None, &data);
    let state = {
        let c = db.conn.lock().unwrap();
        c.execute("DELETE FROM dav_contact_jmap_only WHERE change_id=0", [])
            .unwrap();
        c.execute("INSERT INTO contacts(id,account_id,addressbook_id,uid,data,full_name) VALUES(?1,1,?2,?3,?4,'Example')",
            rusqlite::params![id.to_string(), b, uid, data.to_string()]).unwrap();
        maild::db::changelog::record_tx(&c, 1, "ContactCard", id, "created")
            .unwrap()
            .to_string()
    };
    db.migrate().await.unwrap();
    let response = f
        .client
        .get(url(&f, &b, uid))
        .basic_auth("alice@example.com", Some("password"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.headers()["etag"], previous);
    assert_eq!(response.text().await.unwrap(), raw);
    assert!(!sync(&f, &b, &state).await.contains("old-three.vcf"));
}

#[tokio::test]
async fn legacy_percent_href_stays_live_through_edit_and_sync() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let db = &f.built.app_state.db;
    let id = uuid::Uuid::new_v4();
    let raw = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:a%20b\r\nFN:Example\r\nN:;;;;\r\nEND:VCARD\r\n";
    let state = {
        let c = db.conn.lock().unwrap();
        c.execute("DELETE FROM dav_contact_jmap_only WHERE change_id=0", [])
            .unwrap();
        c.execute("INSERT INTO contacts(id,account_id,addressbook_id,uid,data,full_name) VALUES (?1,1,?2,'a%20b',?3,'Example')",
            rusqlite::params![id.to_string(), b, json!({"mix:rawVCard":raw}).to_string()]).unwrap();
        maild::db::changelog::record_tx(&c, 1, "ContactCard", id, "created")
            .unwrap()
            .to_string()
    };
    db.migrate().await.unwrap();
    let endpoint = url(&f, &b, "a%20b");
    let old = f
        .client
        .get(&endpoint)
        .basic_auth("alice@example.com", Some("password"))
        .send()
        .await
        .unwrap();
    assert_eq!(old.status(), 200);
    let tag = old.headers()["etag"].clone();
    assert_eq!(old.text().await.unwrap(), raw);
    assert!(!sync(&f, &b, &state).await.contains("a%"));
    let edit = raw.replace("FN:Example", "FN:Edited");
    let updated = put_matched(&f, &endpoint, &tag, edit).await;
    assert_eq!(updated.status(), 204);
    let observed = card(&f, "a%20b").await;
    assert_eq!(observed["id"], id.to_string());
    assert_eq!(observed["uid"], "a%20b");
    let delta = sync(&f, &b, &state).await;
    assert!(
        delta.contains("/a%20b.vcf") && !delta.contains("a%2520b.vcf"),
        "{delta}"
    );
    let alternate = get(&f, &url(&f, &b, "a%2520b")).await;
    assert!(alternate.contains("FN:Edited"));
}

#[tokio::test]
async fn migration_skips_bad_ids_and_leaves_non_json_rows_intact() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let db = &f.built.app_state.db;
    let bad_id = json!({"notes":{"n":{"note":"An old note"}}}).to_string();
    let bad_json = "invalid old JSON";
    {
        let c = db.conn.lock().unwrap();
        c.execute(
            "DELETE FROM dav_contact_jmap_only WHERE change_id IN (0,-1)",
            [],
        )
        .unwrap();
        for (uid, id, data) in [
            ("bad-id", "not-a-uuid".into(), bad_id.as_str()),
            ("bad-json", uuid::Uuid::new_v4().to_string(), bad_json),
            ("good", uuid::Uuid::new_v4().to_string(), "{}"),
        ] {
            c.execute("INSERT INTO contacts(id,account_id,addressbook_id,uid,data,full_name,email) VALUES (?1,1,?2,?3,?4,'Example','old@example.com')",
                rusqlite::params![id, b, uid, data]).unwrap();
        }
    }
    db.migrate().await.unwrap();
    for (uid, original) in [("bad-id", bad_id.as_str()), ("bad-json", bad_json)] {
        let c = db.conn.lock().unwrap();
        let after: String = c
            .query_row("SELECT data FROM contacts WHERE uid=?1", [uid], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(after, original);
    }
    assert_eq!(
        card(&f, "good").await["emails"]["default"]["address"],
        "old@example.com"
    );
}

#[tokio::test]
async fn pending_member_resolution_uses_a_sparse_index() {
    let f = Fixture::new().await;
    let c = f.built.app_state.db.conn.lock().unwrap();
    let plan: String = c.query_row(
        "EXPLAIN QUERY PLAN SELECT id,data FROM contacts INDEXED BY idx_contacts_pending_members
         WHERE account_id=1 AND CASE WHEN json_valid(data) THEN json_type(data,'$.mix:davPendingMembers')='object' ELSE 0 END
         AND EXISTS(SELECT 1 FROM json_each(data,'$.mix:davPendingMembers') WHERE value='arrived')",
        [], |row| row.get(3)
    ).unwrap();
    assert!(
        plan.contains("SEARCH contacts USING INDEX idx_contacts_pending_members"),
        "{plan}"
    );
}

#[tokio::test]
#[ignore = "measure first upload of 3000 cards in release mode"]
async fn first_upload_of_3000_cards() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let padding = "a".repeat(1024);
    let cards: Vec<_> = (0..3000).map(|i| {
        let uid = format!("upload-{i}");
        let vcf = format!("BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:John Doe\r\nX-PADDING:{padding}\r\nEND:VCARD\r\n");
        (url(&f, &b, &uid), vcf)
    }).collect();
    let start = std::time::Instant::now();
    for (endpoint, raw) in cards {
        assert_eq!(put(&f, &endpoint, raw).await.status(), 201, "{endpoint}");
    }
    println!(
        "first upload of 3000 cards: {:.3} seconds",
        start.elapsed().as_secs_f64()
    );
}

#[tokio::test]
async fn legacy_cards_fill_missing_fields_and_remain_editable() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let raw = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:old-dav\r\nFN:Raw Name\r\nN:山田;Zoë;;;\r\n\
        EMAIL;TYPE=work:first@example.com\r\nEMAIL;TYPE=home;PREF=1:second@example.com\r\n\
        TEL;TYPE=cell:111\r\nTEL;TYPE=work:222\r\nORG:First;Team\r\nORG:Second\r\n\
        ADR;TYPE=work:;;1 Example Street;Example;;;;\r\nX-KEEP:yes\r\nEND:VCARD\r\n";
    let group = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:old-group\r\nFN:Group\r\n\
        X-ADDRESSBOOKSERVER-KIND:group\r\nX-ADDRESSBOOKSERVER-MEMBER:urn:uuid:old-dav\r\n\
        X-ADDRESSBOOKSERVER-MEMBER:mailto:absent@example.com\r\nEND:VCARD\r\n";
    let r2 = raw
        .replace("UID:old-dav", "UID:already-projected")
        .replace("second@example.com", "r2@example.com");
    let db = &f.built.app_state.db;
    let rows = [
        // The first TEL and FN were all main had in these JSContact fields.
        (
            "old-dav",
            json!({"name":{"full":"Stored Name"},"phones":{"default":{"number":"111"}},"mix:rawVCard":raw}),
            Some("Raw Name"),
            Some("first@example.com"),
            Some("First"),
        ),
        (
            "old-columns",
            json!({}),
            Some("Columns"),
            Some("column@example.com"),
            Some("Column Co"),
        ),
        ("old-empty", json!({}), None, None, None),
        (
            "old-group",
            json!({"mixos:rawVCard":group}),
            Some("Group"),
            None,
            None,
        ),
        // This row has already passed r2. A structured email edit takes
        // precedence at its slot while a raw sibling remains recoverable.
        (
            "old-import",
            json!({"emails":{"saved":{"address":"saved@example.com"}},"mix:rawVCard":raw.replace("UID:old-dav", "UID:old-import")}),
            Some("Raw Name"),
            Some("first@example.com"),
            Some("First"),
        ),
        (
            "old-layout",
            json!({"phones":{"default":{"number":"333"}}}),
            Some("Layout"),
            Some("layout@example.com"),
            Some("Layout Co"),
        ),
        (
            "already-projected",
            davproto::vcard::parse_vcf(&r2).unwrap().data,
            Some("Raw Name"),
            Some("first@example.com"),
            Some("First"),
        ),
    ];
    let mut ids = std::collections::BTreeMap::new();
    {
        let c = db.conn.lock().unwrap();
        c.execute("DELETE FROM dav_contact_jmap_only WHERE change_id=-1", [])
            .unwrap();
        for (uid, data, name, email, company) in rows {
            let id = uuid::Uuid::new_v4();
            c.execute("INSERT INTO contacts(id,account_id,addressbook_id,uid,data,full_name,email,company) VALUES (?1,1,?2,?3,?4,?5,?6,?7)",
                rusqlite::params![id.to_string(), b, uid, data.to_string(), name, email, company]).unwrap();
            maild::db::changelog::record_tx(&c, 1, "ContactCard", id, "created").unwrap();
            ids.insert(uid, id.to_string());
        }
    }
    let view = |uid| {
        f.client
            .get(url(&f, &b, uid))
            .basic_auth("alice@example.com", Some("password"))
            .send()
    };
    let mut old_views = Vec::new();
    for uid in ids.keys() {
        let response = view(uid).await.unwrap().error_for_status().unwrap();
        old_views.push((
            *uid,
            response.headers()["etag"].clone(),
            response.text().await.unwrap(),
        ));
    }
    let filter = json!({"email":"second@example.com"});
    let before = f.call("ContactCard/query", json!({"filter":filter})).await;
    assert_eq!(before["ids"], json!([]));

    db.migrate().await.unwrap();
    let imported = card(&f, "old-dav").await;
    assert_eq!(imported["name"]["full"], "Stored Name");
    assert_eq!(imported["name"]["components"][1]["value"], "Zoë");
    assert_eq!(
        imported["emails"]["default"]["address"],
        "first@example.com"
    );
    assert_eq!(
        imported["emails"]["p0000001"]["address"],
        "second@example.com"
    );
    assert_eq!(imported["phones"]["default"]["features"]["mobile"], true);
    assert_eq!(imported["phones"]["p0000001"]["number"], "222");
    assert_eq!(
        imported["organizations"]["default"]["units"][0]["name"],
        "Team"
    );
    assert_eq!(imported["organizations"]["p0000001"]["name"], "Second");
    assert!(imported["addresses"]["default"]["components"].is_array());
    let columns = card(&f, "old-columns").await;
    assert_eq!(columns["name"]["full"], "Columns");
    assert_eq!(
        columns["emails"]["default"]["address"],
        "column@example.com"
    );
    assert_eq!(columns["organizations"]["default"]["name"], "Column Co");
    let empty = card(&f, "old-empty").await;
    for field in ["name", "emails", "phones", "organizations"] {
        assert!(empty.get(field).is_none(), "{empty}");
    }
    let imported_group = card(&f, "old-group").await;
    assert_eq!(imported_group["kind"], "group");
    assert_eq!(
        imported_group["members"],
        json!({"old-dav":true,"mailto:absent@example.com":true})
    );
    assert_eq!(
        card(&f, "old-import").await["emails"]["saved"]["address"],
        "saved@example.com"
    );

    let found = f.call("ContactCard/query", json!({"filter":filter})).await;
    assert_eq!(found["ids"].as_array().unwrap().len(), 2);
    assert!(
        found["ids"]
            .as_array()
            .unwrap()
            .contains(&json!(ids["old-dav"]))
    );
    assert!(
        found["ids"]
            .as_array()
            .unwrap()
            .contains(&json!(ids["old-import"]))
    );
    let delta = f
        .call(
            "ContactCard/queryChanges",
            json!({"filter":filter,"sinceQueryState":before["queryState"]}),
        )
        .await;
    assert_eq!(delta["newQueryState"], found["queryState"]);
    assert_eq!(delta["added"][0]["id"], found["ids"][0]);
    assert_eq!(delta["added"][1]["id"], found["ids"][1]);
    let changes = f
        .call(
            "ContactCard/changes",
            json!({"sinceState":before["queryState"]}),
        )
        .await;
    assert_eq!(changes["updated"].as_array().unwrap().len(), 5, "{changes}");
    assert!(
        !changes["updated"]
            .as_array()
            .unwrap()
            .contains(&json!(ids["already-projected"]))
    );
    let column_match = f
        .call(
            "ContactCard/query",
            json!({"filter":{"email":"column@example.com"}}),
        )
        .await;
    assert_eq!(column_match["ids"], json!([ids["old-columns"]]));
    for (uid, tag, body) in old_views {
        let response = view(uid).await.unwrap().error_for_status().unwrap();
        assert_eq!(response.headers()["etag"], tag, "{uid}");
        assert_eq!(response.text().await.unwrap(), body, "{uid}");
    }
    assert!(
        !sync(&f, &b, before["queryState"].as_str().unwrap())
            .await
            .contains(".vcf")
    );
    db.migrate().await.unwrap();
    assert_eq!(
        f.call("ContactCard/query", json!({"filter":filter})).await,
        found
    );

    let edit = f.call("ContactCard/set", json!({"update":{
        (&ids["old-dav"]):{"emails/p0000001/address":"new@example.com","phones/p0000001/number":"999"},
        (&ids["old-columns"]):{"emails/default/address":"new-column@example.com"},
        (&ids["old-empty"]):{"name":{"full":"New name"}},
        (&ids["old-group"]):{"members": {"old-dav":true}}
    }})).await;
    assert_eq!(edit["updated"].as_object().unwrap().len(), 4, "{edit}");
    let updated = get(&f, &url(&f, &b, "old-dav")).await;
    for kept in [
        "UID:old-dav",
        "first@example.com",
        "new@example.com",
        ":111",
        ":999",
        "ORG:First;Team",
        "ORG:Second",
        "X-KEEP:yes",
    ] {
        assert!(updated.contains(kept), "{kept}: {updated}");
    }
    assert!(!updated.contains("second@example.com"));
    let columns = get(&f, &url(&f, &b, "old-columns")).await;
    assert!(columns.contains("EMAIL:new-column@example.com") && columns.contains("ORG:Column Co"));
    assert!(
        get(&f, &url(&f, &b, "old-empty"))
            .await
            .contains("FN:New name")
    );
    let group = get(&f, &url(&f, &b, "old-group")).await;
    assert!(group.contains("MEMBER:urn:uuid:old-dav") && !group.contains("absent@example.com"));
    let legacy_edit = f
        .call(
            "Contact/set",
            json!({"update":{(&ids["old-columns"]):{"email":"legacy-edit@example.com"}}}),
        )
        .await;
    assert!(
        legacy_edit["updated"].get(&ids["old-columns"]).is_some(),
        "{legacy_edit}"
    );
    assert_eq!(
        card(&f, "old-columns").await["emails"]["default"]["address"],
        "legacy-edit@example.com"
    );
    assert!(
        get(&f, &url(&f, &b, "old-columns"))
            .await
            .contains("EMAIL:legacy-edit@example.com")
    );
}

#[tokio::test]
async fn large_group_and_card_size_limit() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let members: serde_json::Map<_, _> = (0..1000)
        .map(|i| (format!("mailto:{i}@example.com"), json!(true)))
        .collect();
    let created = f
        .call(
            "ContactCard/set",
            json!({"create":{"large":{
                "uid":"large","kind":"group","members":members,"addressBookIds":{&b:true}
            }}}),
        )
        .await;
    assert!(created["created"]["large"]["id"].is_string(), "{created}");
    let raw = get(&f, &url(&f, &b, "large")).await;
    assert_eq!(
        raw.lines()
            .filter(|line| line.starts_with("MEMBER:"))
            .count(),
        1000
    );
    assert_eq!(
        put(
            &f,
            &url(&f, &b, "large-copy"),
            raw.replace("UID:large", "UID:large-copy")
        )
        .await
        .status(),
        201
    );
    assert_eq!(card(&f, "large-copy").await["members"], json!(members));
    let limit = 2 * 1024 * 1024;
    let frame = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Over limit\r\nX-PADDING:";
    let end = "\r\nEND:VCARD\r\n";
    let oversized = format!(
        "{frame}{}{end}",
        "x".repeat(limit + 1 - frame.len() - end.len())
    );
    assert_eq!(oversized.len(), limit + 1);
    assert_eq!(put(&f, &url(&f, &b, "size"), oversized).await.status(), 413);
    assert!(card(&f, "size").await.is_null());
}

#[tokio::test]
async fn inline_photo_fits_in_the_raw_card_alone() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let raw = format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:large-photo\r\nFN:Photo\r\nPHOTO;ENCODING=b;TYPE=JPEG:{}\r\nPHOTO;VALUE=uri:https://example.com/photo.jpg\r\nEND:VCARD\r\n",
        "A".repeat(1_200_000)
    );
    let endpoint = url(&f, &b, "large-photo");
    assert_eq!(put(&f, &endpoint, raw).await.status(), 201);
    let contact = card(&f, "large-photo").await;
    assert_eq!(contact["media"].as_object().unwrap().len(), 1);
    assert_eq!(
        contact["media"]["default"]["uri"],
        "https://example.com/photo.jpg"
    );
    let saved = get(&f, &endpoint).await;
    assert!(saved.contains(&"A".repeat(1_200_000)));
}

#[tokio::test]
async fn jmap_size_limit_counts_the_final_hidden_vcard() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let endpoint = url(&f, &b, "size-limit");
    let raw = format!(
        "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:size-limit\r\nFN:Small\r\nPHOTO:data:image/jpeg;base64,{}\r\nEND:VCARD\r\n",
        "a".repeat(1_200_000)
    );
    assert_eq!(put(&f, &endpoint, raw.clone()).await.status(), 201);
    let saved = card(&f, "size-limit").await;
    let id = saved["id"].as_str().unwrap();
    let oversized = "b".repeat(600_000);
    for (method, edit) in [
        ("ContactCard/set", json!({"name":{"full":oversized}})),
        ("Contact/set", json!({"fullName":oversized})),
    ] {
        let response = f.call(method, json!({"update":{(id):edit}})).await;
        assert_eq!(response["notUpdated"][id]["type"], "invalidProperties");
        assert_eq!(get(&f, &endpoint).await, raw);
        assert_eq!(card(&f, "size-limit").await, saved);
    }
    let rejected = f
        .call(
            "Contact/set",
            json!({"create":{"c":{"addressBookId":b,"fullName":"x".repeat(2*1024*1024)}}}),
        )
        .await;
    assert_eq!(rejected["notCreated"]["c"]["type"], "invalidProperties");
}

#[tokio::test]
async fn jmap_refuses_internal_keys_on_every_contact_write() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let created = f
        .call(
            "ContactCard/set",
            json!({"create":{"c":{"addressBookIds":{(&b):true}}}}),
        )
        .await;
    let id = created["created"]["c"]["id"].as_str().unwrap();
    for key in [
        "mix:rawVCard",
        "mixos:rawVCard",
        "cosmix:rawVCard",
        "mix:davPendingMembers",
        "mix:davPreviousETag",
        "mix:davColumnOrder",
    ] {
        let bad = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Injected\r\nEND:VCARD\r\n";
        for (method, args, error) in [
            (
                "ContactCard/set",
                json!({"create":{"c":{"addressBookIds":{(&b):true},(key):bad}}}),
                "notCreated",
            ),
            (
                "ContactCard/set",
                json!({"update":{(id):{(key):null}}}),
                "notUpdated",
            ),
            (
                "ContactCard/copy",
                json!({"fromAccountId":"1","create":{"c":{"id":id,"uid":"copy",(key):bad}}}),
                "notCreated",
            ),
            (
                "Contact/set",
                json!({"create":{"c":{"addressBookId":b,(key):bad}}}),
                "notCreated",
            ),
            (
                "Contact/set",
                json!({"update":{(id):{(key):bad}}}),
                "notUpdated",
            ),
        ] {
            let response = f.call(method, args).await;
            let target = if error == "notCreated" { "c" } else { id };
            assert_eq!(
                response[error][target]["type"], "invalidProperties",
                "{method} {key}: {response}"
            );
        }
    }
}

#[tokio::test]
async fn legacy_edit_repairs_malformed_indexed_maps() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let id = uuid::Uuid::new_v4().to_string();
    {
        let c = f.built.app_state.db.conn.lock().unwrap();
        c.execute(
            "INSERT INTO contacts(id,account_id,addressbook_id,uid,data) VALUES(?1,1,?2,'damaged',?3)",
            rusqlite::params![id, b, r#"{"emails":"old","phones":{"default":false},"mix:davColumnOrder":"old"}"#],
        ).unwrap();
    }
    let edited = f
        .call(
            "Contact/set",
            json!({"update":{(&id):{"email":"new@example.com","phone":"123"}}}),
        )
        .await;
    assert!(edited["updated"].get(&id).is_some(), "{edited}");
    let saved = get(&f, &url(&f, &b, "damaged")).await;
    assert!(saved.contains("EMAIL:new@example.com\r\n"));
    assert!(saved.contains("TEL:123\r\n"));
}

#[tokio::test]
async fn put_repairs_invalid_json_and_ignores_malformed_pending_members() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    {
        let c = f.built.app_state.db.conn.lock().unwrap();
        for (uid, data) in [
            ("corrupt", "not JSON"),
            ("unrelated", r#"{"mix:davPendingMembers":"arriving"}"#),
        ] {
            c.execute(
                "INSERT INTO contacts(id,account_id,addressbook_id,uid,data) VALUES(?1,1,?2,?3,?4)",
                rusqlite::params![uuid::Uuid::new_v4().to_string(), b, uid, data],
            )
            .unwrap();
        }
    }
    let endpoint = url(&f, &b, "corrupt");
    assert_eq!(put(&f,&endpoint,"BEGIN:VCARD\r\nVERSION:4.0\r\nUID:corrupt\r\nFN:Repaired\r\nEMAIL:repaired@example.com\r\nEND:VCARD\r\n").await.status(),204);
    assert_eq!(
        card(&f, "corrupt").await["emails"]["default"]["address"],
        "repaired@example.com"
    );
    assert_eq!(
        put(
            &f,
            &url(&f, &b, "arriving"),
            "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:arriving\r\nFN:Arriving\r\nEND:VCARD\r\n"
        )
        .await
        .status(),
        201
    );
}
