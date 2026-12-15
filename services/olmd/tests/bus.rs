// SPDX-License-Identifier: MIT OR Apache-2.0
use bus::{
    native_client::{NodedClient, UnixConnectOutcome},
    native_session::HexBytes,
};
use olmd::{boundary::VERBS, registry::Registry, store::Config};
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
    let started=std::time::Instant::now();
    let mut broker = test_broker::Broker::bounce_stable();
    let directory = tempfile::tempdir().unwrap();
    let secrets = directory.path().join("credentials");
    std::fs::create_dir(&secrets).unwrap();
    std::fs::set_permissions(&secrets, std::fs::Permissions::from_mode(0o700)).unwrap();
    let passphrase = secrets.join("crypto.passphrase");
    std::fs::write(&passphrase, "synthetic-passphrase-for-offline-tests-only").unwrap();
    std::fs::set_permissions(&passphrase, std::fs::Permissions::from_mode(0o600)).unwrap();
    let server = std::sync::Arc::new(bus::SupervisedClient::connect_options("olm",&broker.url).verified_unix(broker.options()).fatal_on_registration_rejection(true).connect().await.unwrap());
    let epoch = server.native_context().await.unwrap().1;
    let uid = unsafe { libc::geteuid() };
    let root=directory.path().join("crypto");
    let mut citizen = Registry::new(
        Config {
            token_file: secrets.join("token"),
            passphrase_file: passphrase.clone(),
            caller: "uid".into(),
            max_machines:1,
        },
        root.clone(),uid,"test-node".into(),epoch,
    ).unwrap();
    let mut deliveries=server.deliveries().unwrap();
    let responder=server.clone();
    let task = tokio::task::spawn_local(async move {
        while let Some(delivery) = deliveries.recv().await {
            let c = delivery.command();
            let (rc, value) = olmd::handle_delivery(&mut citizen,&responder,&delivery).await;
            responder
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
    let pending=a.client().call("olm","olm.sync",json!({})).await.unwrap();
    let original_id=pending["requests"][0]["id"].clone();
    for verb in ["olm.sync","olm.sent","olm.encrypt","olm.decrypt","olm.reset"] {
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
    for verb in ["olm.status","olm.actions","olm.history"] { assert!(b.client().call("olm",verb,json!({})).await.is_ok()); }
    assert!(b.client().call("olm", "olm.open", args.clone()).await.is_ok());
    let (rc,body,_)=a.client().call_with_headers_raw("olm","olm.sent",&BTreeMap::new(),&json!({"id":original_id,"status":200,"body":{"one_time_key_counts":{}}}).to_string()).await.unwrap();
    assert_eq!(rc,10); assert!(body.contains("NOT_OWNER"));
    let replay=b.client().call("olm","olm.sync",json!({})).await.unwrap();
    assert_eq!(replay["requests"][0]["id"],original_id);
    assert!(b.client().call("olm","olm.sent",json!({"id":"unknown"})).await.is_ok());
    assert!(a.client().call("olm","olm.open",args.clone()).await.is_ok());
    assert!(b.client().call("olm","olm.sync",json!({})).await.is_err());
    assert!(b.client().call("olm","olm.open",args).await.is_ok());
    let (rc,body,_)=b.client().call_with_headers_raw("olm","olm.open",&BTreeMap::new(),&json!({"user_id":"@capped:example.test","device_id":"OTHER"}).to_string()).await.unwrap();
    assert_eq!(rc,10); assert!(body.contains("TOO_MANY_MACHINES"));
    assert!(!olmd::store::account_dir(&root,"@capped:example.test").exists());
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
    assert_eq!(rc, 0);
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
    let generation=server.connection_generation();
    broker.bounce();
    tokio::time::timeout(std::time::Duration::from_secs(2),async {
        while server.connection_generation()==generation || !server.is_connected() { tokio::time::sleep(std::time::Duration::from_millis(10)).await; }
    }).await.unwrap();
    let current_epoch = server.native_context().await.unwrap().1;
    assert_ne!(current_epoch,epoch);
    let reconnected=native(&broker,"").await;
    let (rc,body,_)=reconnected.client().call_with_headers_raw("olm","olm.sync",&BTreeMap::new(),"{}").await.unwrap();
    assert_eq!(rc,10);assert!(body.contains("NOT_OWNER"));
    assert!(reconnected.client().call("olm","olm.open",json!({"user_id":"@fixture:example.test","device_id":"SECOND"})).await.is_ok());
    let old_directory=olmd::store::machine_dir(&root,"@fixture:example.test","SECOND");
    std::fs::rename(&old_directory,old_directory.with_extension("fixture-held")).unwrap();
    assert!(reconnected.client().call("olm","olm.reset",json!({"user_id":"@fixture:example.test","device_id":"THIRD"})).await.is_err());
    let (rc,body,_)=reconnected.client().call_with_headers_raw("olm","olm.open",&BTreeMap::new(),&json!({"user_id":"@fixture:example.test","device_id":"SECOND"}).to_string()).await.unwrap();
    assert_eq!(rc,10);assert!(body.contains("STORE"));
    assert!(!old_directory.exists(),"failed reset must not recreate the retired device store");
    reconnected.client().close().await;
    task.abort();
    let _ = task.await;
    // Dropping the receiver closes the supervisor; reuse the verified epoch.
    let mut fresh=Registry::new(Config{token_file:secrets.join("token"),passphrase_file:passphrase,caller:"uid".into(),max_machines:1},root.clone(),uid,"test-node".into(),current_epoch).unwrap();
    let principal=bus::native_session::BrokerPrincipal{version:bus::native_session::PrincipalVersion::V1,assurance:bus::native_session::Assurance::LocalUnix,owner_node:"test-node".into(),unix_uid:uid,unix_gid:uid,peer_pid:std::process::id(),broker_epoch:current_epoch,connection_id:HexBytes([42;16]),session:None};
    let (rc,body)=fresh.handle("olm.open",json!({"user_id":"@fixture:example.test","device_id":"FIRST"}),Some(&principal)).await;
    assert_eq!(rc,10);assert_eq!(body["error_code"],"NEW_DEVICE_REQUIRED");
    assert!(!olmd::store::machine_dir(&root,"@fixture:example.test","FIRST").exists());
    a.client().close().await;
    b.client().close().await;
    tcp.close().await;
    server.close().await;
    assert!(started.elapsed()<std::time::Duration::from_secs(5));
    }).await;
}
