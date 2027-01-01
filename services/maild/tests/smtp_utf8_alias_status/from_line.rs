// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use maild::config::{DkimDomainConfig, FromLineMode};

const ALICE: &str = "alice@example.com";
const BOB: &str = "bob@example.com";
const REMOTE: &str = "remote@example.org";
const TEAM: &str = "team@alias.example";

async fn setup(
    tmp: &tempfile::TempDir,
    mode: FromLineMode,
) -> Result<(BuiltMaild, tokio_rustls::TlsConnector, i32, i32)> {
    let key_path = tmp.path().join("signing.pem");
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519)?;
    std::fs::write(&key_path, key.serialize_pem())?;
    let (built, tls) = configured_fixture(tmp, Default::default(), |cfg| {
        cfg.from_line = mode;
        cfg.dkim.domains.push(DkimDomainConfig {
            domain: "signed.example".into(),
            selector: "test".into(),
            algorithm: "ed25519-sha256".into(),
            key_path,
            canonicalization: None,
            headers: None,
            active_for_signing: true,
            allow_body_length_tag: false,
        });
    })
    .await?;
    let alice = account(&built, ALICE).await?;
    let bob = account(&built, BOB).await?;
    account(&built, "owner@xn--bcher-kva.example").await?;
    alias(&built, TEAM, &[ALICE], Version::zero()).await?;
    for addr in ["off@example.com", "off@disabled.example"] {
        set_alias(&built, addr, &[ALICE], Version::zero(), false).await?;
    }
    Ok((built, tls, alice, bob))
}

fn counts(built: &BuiltMaild, bob: i32) -> Result<[i64; 4]> {
    let inbox = i64::try_from(inbox_count(built, bob)?)?;
    let conn = built.app_state.db.conn.lock().unwrap();
    Ok(conn.query_row(
        "SELECT (SELECT count(*) FROM smtp_queue),
                (SELECT count(*) FROM email_submissions),
                (SELECT count(*) FROM bus_submissions)",
        [],
        |row| Ok([inbox, row.get(0)?, row.get(1)?, row.get(2)?]),
    )?)
}

async fn jmap_send(built: &BuiltMaild, alice: i32, data: &str, sender: &str) -> Result<Value> {
    let state = &built.app_state;
    let ms = &state.mailstore;
    let drafts = ms.mailbox_by_role(alice, MailboxRole::Drafts)?.unwrap();
    let (id, _) = ms.create_email(
        alice,
        drafts,
        ms.put_blob(data.as_bytes())?,
        maild::mailstore::EmailEnvelope {
            from: ALICE.into(),
            to: vec![BOB.into(), REMOTE.into()],
            cc: vec![],
            bcc: vec![],
            reply_to: vec![],
            subject: "private subject".into(),
            date: 0,
            message_id: None,
        },
        &[],
        mds::Flags(0),
        mds::Tags::new(),
        datetime::Utc::now().timestamp_millis(),
    )?;
    let before = ms.get_email(alice, id)?;
    let result = maild::jmap::submission::set(
        &state.db,
        ms,
        &state.aliases_runtime,
        alice,
        json!({"create":{"s":{"emailId":id.0.to_string(),"envelope":{
            "mailFrom":{"email":sender},"rcptTo":[{"email":BOB},{"email":REMOTE}]
        }}}}),
    )
    .await?;
    if result["notCreated"]["s"].is_object() {
        assert_eq!(ms.get_email(alice, id)?, before);
    } else {
        assert!(result["created"]["s"]["id"].is_string(), "{result}");
    }
    Ok(result["notCreated"]["s"].clone())
}

fn warnings(logs: &RejectLog, via: &str, mode: FromLineMode, expected: Option<&str>) {
    let lines = std::mem::take(&mut *logs.0.lock().unwrap());
    let events = lines
        .iter()
        .filter(|line| line.contains("rule=\"from_line\""))
        .collect::<Vec<_>>();
    assert_eq!(events.len(), usize::from(expected.is_some()), "{lines:?}");
    if let Some(address) = expected {
        let event = events[0];
        let mode = format!("{mode:?}").to_lowercase();
        assert!(event.contains(&format!("mode=\"{mode}\"")), "{event}");
        assert!(event.contains(&format!("via=\"{via}\"")), "{event}");
        assert!(event.contains(&format!("account={ALICE}")), "{event}");
        assert!(event.contains(&format!("from={address}")), "{event}");
        assert!(!event.contains(REMOTE) && !event.contains("private"));
        assert!(!event.contains(['\r', '\n']));
        if address.is_empty() {
            assert!(event.contains("unreadable"));
        }
    }
}

#[tokio::test]
async fn immediate_from_and_envelope() -> Result<()> {
    let logs = RejectLog::default();
    let _capture = tracing::subscriber::set_default(logs.clone());
    for mode in [FromLineMode::Log, FromLineMode::Refuse] {
        let tmp = tempfile::tempdir()?;
        let (built, tls, alice, bob) = setup(&tmp, mode).await?;
        let mut io = authenticated(&built, &tls, ALICE).await?;
        for (value, bad) in [
            (ALICE, None),
            (TEAM, None),
            ("off@example.com", Some("off@example.com")),
            (BOB, Some(BOB)),
            ("nobody@example.com", Some("nobody@example.com")),
            ("other@alias.example", Some("other@alias.example")),
            ("off@disabled.example", None),
            ("other@outside.example", None),
            ("other@sub.example.com", None),
            ("alice@example.com, bob@example.com", Some(BOB)),
            ("alice@example.com\r\nFrom: bob@example.com", Some(BOB)),
            ("bob@example.com\r\nFrom: alice@example.com", Some(BOB)),
            ("Team: alice@example.com, bob@example.com;", Some(BOB)),
            ("BOB@EXAMPLE.COM", Some(BOB)),
            ("\"bob@example.com\" <alice@example.com>", None),
            ("other@sub.signed.example", Some("other@sub.signed.example")),
            ("a@bücher.example", Some("a@xn--bcher-kva.example")),
            ("bob@example.com, off@example.com", Some(BOB)),
            ("", Some("")),
            ("Empty:;", Some("")),
            ("alice@example.com\r\nFrom: nobody", Some("")),
        ] {
            let header = if value.is_empty() {
                String::new()
            } else {
                format!("From: {value}\r\n")
            };
            let data =
                format!("{header}To: {BOB}\r\nSubject: private subject\r\n\r\nprivate body\r\n");
            let refused = mode == FromLineMode::Refuse && bad.is_some_and(|a| !a.is_empty());
            let warning = if refused { None } else { bad };
            let mut expected = counts(&built, bob)?;
            let error = jmap_send(&built, alice, &data, ALICE).await?;
            if refused {
                assert_eq!(error["type"], "forbiddenFrom", "{value}: {error}");
                let description = error["description"].as_str().unwrap();
                assert!(description.contains(bad.unwrap()) && description.contains("alias"));
            } else {
                assert!(error.is_null(), "{value}: {error}");
                expected[0] += 1;
                expected[1] += 1;
                expected[2] += 1;
            }
            assert_eq!(counts(&built, bob)?, expected, "jmap {value}");
            warnings(&logs, "jmap", mode, warning);

            command(&mut io, &format!("MAIL FROM:<{ALICE}> SMTPUTF8"), "250").await?;
            for to in [BOB, REMOTE] {
                command(&mut io, &format!("RCPT TO:<{to}>"), "250").await?;
            }
            command(&mut io, "DATA", "354").await?;
            let code = if refused { "550 5.7.1" } else { "250" };
            let reply = command(&mut io, &format!("{data}."), code).await?;
            if refused {
                assert!(reply.contains(bad.unwrap()) && reply.contains("alias"));
            } else {
                expected[0] += 1;
                expected[1] += 1;
            }
            assert_eq!(counts(&built, bob)?, expected, "smtp {value}");
            warnings(&logs, "smtp", mode, warning);

            // The native request cannot express a separate From header.
            // Its single sender must pass the existing envelope check first.
            let operation = uuid::Uuid::new_v4().to_string();
            let result = submit_native(
                &built,
                json!({"operation_id":operation,"account":ALICE,"from":value,
                    "to":[BOB,REMOTE],"subject":"private subject","text":"private body"}),
            )
            .await;
            if value == ALICE || value == TEAM {
                result?;
                expected.iter_mut().for_each(|n| *n += 1);
            } else {
                assert!(result.is_err(), "bus {value}");
            }
            assert_eq!(counts(&built, bob)?, expected, "bus {value}");
            warnings(&logs, "bus", mode, None);
        }
        for sender in ["other@outside.example", ""] {
            let before = counts(&built, bob)?;
            let error =
                jmap_send(&built, alice, "From: alice@example.com\r\n\r\nbody", sender).await?;
            assert_eq!(error["type"], "forbiddenMailFrom", "{error}");
            assert_eq!(counts(&built, bob)?, before);
        }
    }
    Ok(())
}
