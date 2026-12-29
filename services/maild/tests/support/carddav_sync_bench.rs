// SPDX-License-Identifier: MIT OR Apache-2.0

use super::Fixture;
use serde_json::json;
use std::time::Instant;

#[tokio::test]
#[ignore = "release-only CardDAV timing"]
async fn sync_5000_contacts() {
    assert!(!cfg!(debug_assertions), "run with --release");
    let f = Fixture::new().await;
    let book = f
        .call(
            "AddressBook/set",
            json!({"create":{"book":{"name":"Benchmark"}}}),
        )
        .await["created"]["book"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    {
        let c = f.built.app_state.db.conn.lock().unwrap();
        let tx = c.unchecked_transaction().unwrap();
        let data = json!({"name":{"full":"Example"},"emails":{
            "a":{"address":"a@example.com","pref":1}, "b":{"address":"b@example.com","contexts":{"work":true}},
            "c":{"address":"c@example.com","contexts":{"private":true}}
        },"phones":{"a":{"number":"111"},"b":{"number":"222","features":{"mobile":true}}}}).to_string();
        for i in 0..5000 {
            let id = uuid::Uuid::from_u128(i + 1);
            tx.execute("INSERT INTO contacts(id,account_id,addressbook_id,uid,data,full_name,email) VALUES(?1,1,?2,?1,?3,'Example','a@example.com')", [&id.to_string(), &book, &data]).unwrap();
            maild::db::changelog::record_tx(&tx, 1, "ContactCard", id, "created").unwrap();
        }
        tx.commit().unwrap();
    }
    let url = format!("{}/dav/addressbooks/1/{book}/", f.url);
    let mut times = Vec::new();
    for run in 0..8 {
        let start = Instant::now();
        let mut token = String::new();
        let mut cards = 0;
        for _ in 0..3 {
            let response = f.client.request(reqwest::Method::from_bytes(b"REPORT").unwrap(), &url)
                .basic_auth("alice@example.com", Some("password"))
                .body(format!(r#"<D:sync-collection xmlns:D="DAV:"><D:sync-token>{token}</D:sync-token><D:sync-level>1</D:sync-level><D:prop><D:getetag/></D:prop></D:sync-collection>"#))
                .send().await.unwrap();
            assert_eq!(response.status(), 207);
            let xml = response.text().await.unwrap();
            cards += xml.matches("<D:getetag>").count();
            token = xml
                .split_once("<D:sync-token>")
                .unwrap()
                .1
                .split_once("</D:sync-token>")
                .unwrap()
                .0
                .into();
        }
        if run != 0 {
            times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        assert_eq!(cards, 5000);
    }
    times.sort_by(f64::total_cmp);
    println!(
        "5000 cards, three REPORTs, median {:.2} ms, samples {times:?}",
        times[times.len() / 2]
    );
}

#[tokio::test]
#[ignore = "run sequentially with the new and old binaries"]
async fn contact_database_downgrade() {
    let path = std::env::var("CARDDAV_COMPAT_DB").unwrap();
    if std::env::var_os("CARDDAV_COMPAT_WRITE").is_some() {
        let f = Fixture::new().await;
        let book = f
            .call(
                "AddressBook/set",
                json!({"create":{"book":{"name":"Compatibility"}}}),
            )
            .await["created"]["book"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let response = f.client.put(format!("{}/dav/addressbooks/1/{book}/group.vcf", f.url))
            .basic_auth("alice@example.com", Some("password"))
            .body("BEGIN:VCARD\r\nVERSION:4.0\r\nUID:group\r\nFN:Compatibility\r\nKIND:group\r\nMEMBER:urn:uuid:future\r\nEMAIL:one@example.com\r\nEMAIL:two@example.com\r\nEND:VCARD\r\n")
            .send().await.unwrap();
        assert_eq!(response.status(), 201);
        f.built
            .app_state
            .db
            .conn
            .lock()
            .unwrap()
            .execute("VACUUM INTO ?1", [&path])
            .unwrap();
    } else {
        let blobs = tempfile::tempdir().unwrap();
        let old = maild::db::Db::connect(&path, blobs.path().to_str().unwrap())
            .await
            .unwrap();
        old.migrate().await.unwrap();
        let c = old.conn.lock().unwrap();
        let (data, email): (String, String) = c
            .query_row(
                "SELECT data,email FROM contacts WHERE uid='group'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        let data: serde_json::Value = serde_json::from_str(&data).unwrap();
        assert_eq!(email, "one@example.com");
        assert_eq!(data["emails"].as_object().unwrap().len(), 2);
        assert_eq!(data["members"]["urn:uuid:future"], true);
        assert!(
            davproto::vcard::raw_vcard(&data)
                .unwrap()
                .unwrap()
                .contains("EMAIL:two@example.com")
        );
    }
}
