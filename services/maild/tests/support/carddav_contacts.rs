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
