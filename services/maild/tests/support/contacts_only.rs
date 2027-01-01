// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use maild::submission_guard::{Refusal, admit};

const ALICE: &str = "alice@example.com";
const BOB: &str = "bob@example.com";
const CAROL: &str = "carol@example.com";

async fn setting(built: &BuiltMaild) -> Result<Value> {
    let key = RecordKey::collection(maild::props::accounts::namespace_name(), ALICE);
    let record = built.accounts_runtime().store().get(&key).await?.value;
    Ok(serde_json::to_value(record.value)?["allowed_recipients"].clone())
}

#[tokio::test]
async fn contacts_only_setting_survives_reopen_and_changes_back() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (built, _) = fixture(&tmp, None).await?;
    let alice = account(&built, ALICE).await?;
    set_guard(&built, json!("contacts"), None).await?;
    assert_eq!(setting(&built).await?, "contacts");
    let error = set_guard(&built, json!("everyone"), None)
        .await
        .unwrap_err()
        .to_string();
    for form in ["contacts", "list", "null"] {
        assert!(error.contains(form), "{error}");
    }
    drop(built);
    let (built, _) = fixture(&tmp, None).await?;
    assert_eq!(setting(&built).await?, "contacts");
    let db = &built.app_state.db;
    assert!(
        admit(db, alice, &[BOB.into()])
            .await
            .unwrap_err()
            .is::<Refusal>()
    );
    guard_props(&built, Some(vec![BOB]), None).await?;
    assert_eq!(setting(&built).await?, json!([BOB]));
    admit(db, alice, &[BOB.into()]).await?;
    assert!(admit(db, alice, &[ALICE.into()]).await.is_err());
    guard_props(&built, None, None).await?;
    assert!(setting(&built).await?.is_null());
    admit(db, alice, &[CAROL.into()]).await?;
    Ok(())
}

#[tokio::test]
async fn contacts_only_uses_card_emails_across_owned_books() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (built, _) = fixture(&tmp, None).await?;
    let alice = account(&built, ALICE).await?;
    let bob = account(&built, BOB).await?;
    set_guard(&built, json!("contacts"), None).await?;
    let db = &built.app_state.db;
    let door = "door@example.com";
    alias(&built, door, &[ALICE], Version::zero()).await?;
    admit(db, alice, &[ALICE.to_uppercase(), door.to_uppercase()]).await?;
    // An alias that also leads to somebody else is not the account's own.
    for (team, targets) in [
        ("team@example.com", [ALICE, CAROL]),
        ("crew@example.com", [CAROL, ALICE]),
    ] {
        alias(&built, team, &targets, Version::zero()).await?;
        let error = admit(db, alice, &[team.into()]).await.unwrap_err();
        assert!(error.is::<Refusal>(), "{error}");
    }
    db.conn.lock().unwrap().execute(
        "UPDATE __props_values SET value_json=json_set(value_json,'$.enabled',json('false'))
         WHERE namespace='aliases' AND key=?1",
        [door],
    )?;
    assert!(
        admit(db, alice, &[door.into()])
            .await
            .unwrap_err()
            .is::<Refusal>()
    );
    let books = maild::jmap::contact::set(
        db,
        alice,
        json!({"create":{
            "a":{"name":"Work"}, "b":{"name":"Private"}
        }}),
    )
    .await?;
    let a = &books["created"]["a"]["id"];
    let b = &books["created"]["b"]["id"];
    let cards = maild::jmap::contact::contact_set(
        db,
        alice,
        json!({"create":{
            "one":{"addressBookId":a,"emails":{"work":{"address":"USER@bücher.example"},
                "other":{"address":"second@xn--bcher-kva.example"}}},
            "two":{"addressBookId":b,"email":BOB},
            "group":{"addressBookId":b,"kind":"group","name":{"full":CAROL},
                "members":{"mailto:carol@example.com":true}}
        }}),
    )
    .await?;
    assert_eq!(cards["created"].as_object().unwrap().len(), 3, "{cards}");
    admit(
        db,
        alice,
        &[
            "user@xn--bcher-kva.example".into(),
            "SECOND@bücher.example".into(),
            BOB.to_uppercase(),
        ],
    )
    .await?;
    let missing = admit(
        db,
        alice,
        &[BOB.into(), CAROL.into(), "other@example.com".into()],
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        missing.contains(CAROL) && missing.contains("other@example.com") && !missing.contains(BOB),
        "{missing}"
    );
    // A damaged card holds up only the addresses that no other card has.
    for data in ["'unreadable'", "x'ff'"] {
        db.conn.lock().unwrap().execute_batch(&format!(
            "INSERT INTO contacts(id,account_id,addressbook_id,uid,data)
             SELECT 'damaged',account_id,id,'damaged',{data} FROM addressbooks
             WHERE name='Work' AND account_id={alice};"
        ))?;
        admit(db, alice, &[BOB.into(), ALICE.into()]).await?;
        let error = admit(db, alice, &[BOB.into(), CAROL.into()])
            .await
            .unwrap_err();
        assert!(!error.is::<Refusal>(), "{error:#}");
        assert!(format!("{error:#}").contains("damaged"), "{error:#}");
        db.conn
            .lock()
            .unwrap()
            .execute("DELETE FROM contacts WHERE id='damaged'", [])?;
    }
    assert!(admit(db, bob, &[CAROL.into()]).await.is_ok());
    db.conn.lock().unwrap().execute(
        "UPDATE accounts SET allowed_recipients=?1 WHERE id=?2",
        rusqlite::params![r#""contacts""#, bob],
    )?;
    assert!(
        admit(db, bob, &["user@bücher.example".into()])
            .await
            .unwrap_err()
            .is::<Refusal>()
    );
    maild::jmap::contact::contact_set(
        db,
        alice,
        json!({"destroy":[cards["created"]["one"]["id"]]}),
    )
    .await?;
    assert!(
        admit(db, alice, &["second@bücher.example".into()])
            .await
            .unwrap_err()
            .is::<Refusal>()
    );
    Ok(())
}

#[tokio::test]
async fn contacts_only_checks_smtp_bus_and_jmap_bcc() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (built, tls) = fixture(&tmp, None).await?;
    let alice = account(&built, ALICE).await?;
    let bob = account(&built, BOB).await?;
    let carol = account(&built, CAROL).await?;
    set_guard(&built, json!("contacts"), None).await?;
    let db = &built.app_state.db;
    db.conn.lock().unwrap().execute_batch(
        r#"
        INSERT INTO addressbooks(id,account_id,name) VALUES('a',1,'Work');
        INSERT INTO contacts(id,account_id,addressbook_id,uid,data) VALUES
        ('b',1,'a','b','{"emails":{"home":{"address":"BOB@example.com"}}}');"#,
    )?;
    let mut io = authenticated(&built, &tls, ALICE).await?;
    guard_message(&mut io, &[BOB, CAROL], "550 5.7.1 recipientNotAllowed").await?;
    let bus = |op: &str, to: &[&str]| {
        submit_native(
            &built,
            json!({"operation_id":op,"account":ALICE,"to":to,"subject":"Hi","text":"body"}),
        )
    };
    let error = bus("contacts-mixed", &[BOB, CAROL])
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(CAROL) && error.contains("Contacts"),
        "{error}"
    );
    let ms = &built.app_state.mailstore;
    let bytes =
        b"From: alice@example.com\r\nTo: bob@example.com\r\nBcc: carol@example.com\r\n\r\nHello";
    let (item, _) = ms.create_email(
        alice,
        ms.mailbox_by_role(alice, MailboxRole::Drafts)?.unwrap(),
        ms.put_blob(bytes)?,
        maild::mailstore::EmailEnvelope {
            from: ALICE.into(),
            to: vec![BOB.into()],
            cc: vec![],
            bcc: vec![CAROL.into()],
            reply_to: vec![],
            subject: "Hi".into(),
            date: 0,
            message_id: None,
        },
        &[],
        mds::Flags(0),
        mds::Tags::new(),
        datetime::Utc::now().timestamp_millis(),
    )?;
    let jmap = || {
        maild::jmap::submission::set(
            db,
            ms,
            &built.app_state.aliases_runtime,
            alice,
            json!({"create":{"s":{"emailId":item.0.to_string()}}}),
        )
    };
    let refusal = &jmap().await?["notCreated"]["s"];
    assert_eq!(refusal["type"], "forbiddenToSend");
    assert!(refusal["description"].as_str().unwrap().contains(CAROL));
    assert_eq!(inbox_count(&built, bob)?, 0);
    guard_message(&mut io, &[BOB], "250").await?;
    bus("contacts-known", &[BOB]).await?;
    db.conn.lock().unwrap().execute_batch(r#"
        UPDATE contacts SET data='{"emails":{"a":{"address":"bob@example.com"},"b":{"address":"carol@example.com"}}}';"#)?;
    let sent = jmap().await?;
    assert!(sent["created"]["s"]["id"].is_string(), "{sent}");
    assert_eq!(inbox_count(&built, bob)?, 3);
    assert_eq!(inbox_count(&built, carol)?, 1);
    db.conn
        .lock()
        .unwrap()
        .execute_batch("DELETE FROM contacts")?;
    guard_message(&mut io, &[BOB], "550 5.7.1 recipientNotAllowed").await?;
    db.conn
        .lock()
        .unwrap()
        .execute_batch("DROP TABLE contact_emails")?;
    guard_message(&mut io, &[BOB], "451").await?;
    assert_eq!(jmap().await?["notCreated"]["s"]["type"], "serverFail");
    let error = bus("contacts-down", &[BOB]).await.unwrap_err().to_string();
    assert!(error.contains("temporarily unavailable"), "{error}");
    assert_eq!(inbox_count(&built, bob)?, 3);
    Ok(())
}
