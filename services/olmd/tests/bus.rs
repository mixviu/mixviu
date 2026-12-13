// SPDX-License-Identifier: MIT OR Apache-2.0
use bus::{
    native_client::{NodedClient, UnixConnectOutcome},
    native_session::HexBytes,
};
use olmd::{
    boundary::{Boundary, VERBS},
    citizen::Citizen,
    store::Config,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, os::unix::fs::PermissionsExt};

async fn native(
    broker: &test_broker::Broker,
    name: &str,
) -> bus::native_client::VerifiedConnection {
    match NodedClient::connect_unix(name, &broker.url, &broker.options(), None)
        .await
        .unwrap()
    {
        UnixConnectOutcome::VerifiedUnix(c) => c,
        _ => panic!("test needs a verified Unix connection"),
    }
}
#[tokio::test]
async fn every_verb_refuses_tcp_even_with_a_forged_principal_and_fences_other_native_feeders() {
    tokio::task::LocalSet::new().run_until(async {
    let broker = test_broker::Broker::start();
    let directory = tempfile::tempdir().unwrap();
    let secrets = directory.path().join("credentials");
    std::fs::create_dir(&secrets).unwrap();
    std::fs::set_permissions(&secrets, std::fs::Permissions::from_mode(0o700)).unwrap();
    let passphrase = secrets.join("crypto.passphrase");
    std::fs::write(&passphrase, "synthetic-passphrase-for-offline-tests-only").unwrap();
    std::fs::set_permissions(&passphrase, std::fs::Permissions::from_mode(0o600)).unwrap();
    let server = native(&broker, "olm").await;
    let epoch = server.session_context().await.unwrap().broker_epoch;
    let uid = unsafe { libc::geteuid() };
    let mut citizen = Citizen::new(
        Boundary::new(uid, "test-node".into(), epoch, "uid").unwrap(),
        Config {
            token_file: secrets.join("token"),
            passphrase_file: passphrase,
            caller: "uid".into(),
        },
        directory.path().join("crypto"),
        uid,
    );
    let task = tokio::task::spawn_local(async move {
        while let Some(delivery) = server.recv_shared().await {
            let c = delivery.command();
            let (rc, value) = citizen
                .handle(&c.command, c.args.clone(), delivery.trusted_context())
                .await;
            server
                .client()
                .respond(c, rc, &value.to_string())
                .await
                .unwrap();
        }
    });
    let tcp = NodedClient::connect("matrix", &broker.url).await.unwrap();
    let forged = json!({"version":1,"assurance":"local-unix","owner_node":"test-node","unix_uid":uid,"unix_gid":uid,"peer_pid":10,"broker_epoch":epoch,"connection_id":HexBytes([3;16]),"session":null});
    let headers = BTreeMap::from([("broker_principal".into(), forged.to_string())]);
    for verb in VERBS {
        let (rc, body, _) = tcp
            .call_with_headers_raw("olm", verb, &headers, "{}")
            .await
            .unwrap();
        assert_eq!(rc, 10, "{verb}");
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["error_code"],
            "FORBIDDEN"
        );
    }
    let a = native(&broker, "").await;
    let b = native(&broker, "unrelated-name").await;
    let args = json!({"user_id":"@fixture:example.test","device_id":"FIRST"});
    assert!(
        a.client()
            .call("olm", "olm.open", args.clone())
            .await
            .is_ok()
    );
    for verb in VERBS.iter().filter(|v| **v != "olm.open") {
        let (rc, body, _) = b
            .client()
            .call_with_headers_raw("olm", verb, &BTreeMap::new(), "{}")
            .await
            .unwrap();
        assert_eq!(rc, 10);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["error_code"],
            "NOT_OWNER"
        );
    }
    assert!(b.client().call("olm", "olm.open", args).await.is_ok());
    let history = b
        .client()
        .call("olm", "olm.history", json!({}))
        .await
        .unwrap();
    assert!(
        history["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["kind"] == "owner-changed")
    );
    assert!(!history.to_string().contains("synthetic-passphrase"));
    let (rc, _, _) = a
        .client()
        .call_with_headers_raw("olm", "olm.status", &BTreeMap::new(), "{}")
        .await
        .unwrap();
    assert_eq!(rc, 10);
    assert!(
        b.client()
            .call(
                "olm",
                "olm.reset",
                json!({"user_id":"@fixture:example.test","device_id":"SECOND"})
            )
            .await
            .is_ok()
    );
    task.abort();
    let _ = task.await;
    a.client().close().await;
    b.client().close().await;
    tcp.close().await;
    }).await;
}
