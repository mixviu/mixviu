// SPDX-License-Identifier: MIT OR Apache-2.0

use super::Fixture;
use serde_json::{Value, json};

async fn book(f: &Fixture) -> String {
    f.call("AddressBook/set", json!({"create":{"b":{"name":"People"}}}))
        .await["created"]["b"]["id"].as_str().unwrap().to_owned()
}

fn url(f: &Fixture, book: &str, uid: &str) -> String {
    format!("{}/dav/addressbooks/1/{book}/{uid}.vcf", f.url)
}

async fn put(f: &Fixture, url: &str, body: impl Into<reqwest::Body>) -> reqwest::Response {
    f.client.put(url).basic_auth("alice@example.com", Some("password"))
        .body(body).send().await.unwrap()
}

async fn get(f: &Fixture, url: &str) -> String {
    f.client.get(url).basic_auth("alice@example.com", Some("password"))
        .send().await.unwrap().error_for_status().unwrap().text().await.unwrap()
}

async fn card(f: &Fixture, uid: &str) -> Value {
    let ids = f.call("ContactCard/query", json!({"filter":{"uid":uid}})).await;
    let got = f.call("ContactCard/get", json!({"ids":ids["ids"]})).await;
    got["list"][0].clone()
}

#[tokio::test]
async fn group_before_contacts_resolves_text_uuid_and_uri_members() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let keys = ["a", "a b", "a%20b", "é", "ABCDEF12-3456-7890-ABCD-EF1234567890",
        "urn:uuid:fedcba98-7654-3210-fedc-ba9876543210", "https://example.com/a%20b"];
    let members: serde_json::Map<_, _> = keys.iter().map(|key| ((*key).into(), json!(true))).collect();
    let created = f.call("ContactCard/set", json!({"create":{"g":{
        "uid":"outbound","kind":"group","members":members,"addressBookIds":{&b:true}
    }}})).await;
    assert!(created["created"]["g"]["id"].is_string(), "{created}");
    let raw = get(&f, &url(&f, &b, "outbound")).await.replace("UID:outbound", "UID:inbound");
    assert_eq!(put(&f, &url(&f, &b, "inbound"), raw).await.status(), 201);
    assert_eq!(card(&f, "inbound").await["members"]["urn:uuid:a%20b"], true);
    for key in keys {
        let created = f.call("ContactCard/set", json!({"create":{"p":{
            "uid":key,"addressBookIds":{&b:true}
        }}})).await;
        assert!(created["created"]["p"]["id"].is_string(), "{key}: {created}");
    }
    assert_eq!(card(&f, "inbound").await["members"], json!(members));
    let matched = f.call("ContactCard/query", json!({"filter":{"hasMember":"a"}})).await;
    assert_eq!(matched["ids"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn three_emails_two_phones_round_trip_from_either_protocol() {
    let f = Fixture::new().await;
    let b = book(&f).await;
    let created = f.call("ContactCard/set", json!({"create":{"p":{
        "uid":"jmap","addressBookIds":{&b:true},"name":{"full":"Zoë"},
        "emails":{"first":{"address":"a@example.com","pref":1},
            "middle":{"address":"b@example.com","contexts":{"work":true}},
            "last":{"address":"c@example.com","contexts":{"private":true}}},
        "phones":{"mobile":{"number":"111","features":{"mobile":true}},
            "work":{"number":"222","contexts":{"work":true},"pref":1}}
    }}})).await;
    assert!(created["created"]["p"]["id"].is_string(), "{created}");
    let from_phone = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:dav\r\nFN:Zoë\r\nN:山田;Zoë;;;\r\n\
        EMAIL;PREF=1:a@example.com\r\nEMAIL;TYPE=work;X-EXAMPLE=\"a:b;c\":b@example.com\r\n\
        EMAIL;TYPE=home:c@example.com\r\nTEL;TYPE=cell:111\r\nTEL;TYPE=work;PREF=1:222\r\nX-KEEP:yes\r\nEND:VCARD\r\n";
    assert_eq!(put(&f, &url(&f, &b, "dav"), from_phone).await.status(), 201);
    assert_eq!(card(&f, "dav").await["name"]["components"][1]["value"], "Zoë");
    for uid in ["jmap", "dav"] {
        let mut expected = card(&f, uid).await;
        let endpoint = url(&f, &b, uid);
        let raw = get(&f, &endpoint).await;
        assert!(raw.contains("a@example.com") && raw.contains("c@example.com") && raw.contains(":222"));
        assert_eq!(put(&f, &endpoint, raw.replace("b@example.com", "edited@example.com")).await.status(), 204);
        let email = if uid == "jmap" { "middle" } else { "p0000001" };
        expected["emails"][email]["address"] = json!("edited@example.com");
        assert_eq!(card(&f, uid).await, expected);
    }
    let before = card(&f, "dav").await;
    let id = before["id"].as_str().unwrap();
    let edit = f.call("ContactCard/set", json!({"update":{id:{
        "emails/default/address":"jmap@example.com", "phones/p0000001/number":"333"
    }}})).await;
    assert!(edit["updated"].get(id).is_some(), "{edit}");
    let raw = get(&f, &url(&f, &b, "dav")).await;
    for value in ["jmap@example.com", "edited@example.com", "c@example.com", ":111", ":333", "X-KEEP:yes", "X-EXAMPLE=\"a:b;c\""] {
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
    assert_eq!(raw.lines().filter(|line| line.starts_with("MEMBER:")).count(), 5);
    let raw = raw.replace("MEMBER:urn:uuid:remove\r\n", "").replace("END:VCARD", "X-KEEP:yes\r\nEND:VCARD");
    assert_eq!(put(&f, &endpoint, raw).await.status(), 204);
    let group = card(&f, "group").await;
    assert_eq!(group["members"], json!({"nested":true,"gone":true,"mailto:absent@example.com":true,"https://example.com/m":true}));
    let id = group["id"].as_str().unwrap();
    f.call("ContactCard/set", json!({"update":{id:{"members":{}}}})).await;
    let raw = get(&f, &endpoint).await;
    assert!(raw.contains("KIND:group") && raw.contains("X-KEEP:yes") && !raw.contains("MEMBER:"), "{raw}");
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
    f.call("ContactCard/set", json!({"create":{"g":{
        "uid":"group3","kind":"group","members":members,"addressBookIds":{&b:true}
    }}})).await;
    let advertised = f.client.request(reqwest::Method::from_bytes(b"PROPFIND").unwrap(), &collection)
        .header("Depth", "0").basic_auth("alice@example.com", Some("password"))
        .send().await.unwrap().text().await.unwrap();
    assert!(advertised.contains("version=\"3.0\"") && advertised.contains("version=\"4.0\""), "{advertised}");
    let report = f.client.request(reqwest::Method::from_bytes(b"REPORT").unwrap(), &collection)
        .basic_auth("alice@example.com", Some("password"))
        .body(format!(r#"<C:addressbook-multiget xmlns:C="urn:ietf:params:xml:ns:carddav" xmlns:D="DAV:">
            <D:prop><D:getetag/><C:address-data content-type="text/vcard" version="3.0"/></D:prop>
            <D:href>/dav/addressbooks/1/{b}/group3.vcf</D:href></C:addressbook-multiget>"#))
        .send().await.unwrap();
    assert_eq!(report.status(), 207);
    let xml = report.text().await.unwrap();
    let start = xml.find("BEGIN:VCARD").unwrap();
    let end = start + xml[start..].find("</CR:address-data>").unwrap();
    let wire = &xml[start..end];
    assert!(wire.contains("VERSION:3.0\r\n") && wire.contains("X-ADDRESSBOOKSERVER-KIND:group"), "{wire}");
    assert_eq!(wire.lines().filter(|line| line.starts_with("X-ADDRESSBOOKSERVER-MEMBER:")).count(), 5);
    let edit = wire.replace("X-ADDRESSBOOKSERVER-MEMBER:mailto:c@example.com\r\n", "");
    assert_eq!(put(&f, &endpoint, edit.clone()).await.status(), 204);
    assert_eq!(put(&f, &url(&f,&b,"import3"), edit.replace("UID:group3", "UID:import3")).await.status(), 201);
    let mut expected = members;
    expected.as_object_mut().unwrap().remove("mailto:c@example.com");
    for uid in ["group3", "import3"] {
        let card = card(&f, uid).await;
        assert_eq!(card["members"], expected);
        let v4 = get(&f, &url(&f, &b, uid)).await;
        assert!(v4.contains("VERSION:4.0") && v4.contains("\r\nMEMBER:mailto:a@example.com"), "{v4}");
    }
}
