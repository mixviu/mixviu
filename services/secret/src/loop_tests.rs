// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use crate::{
    bus_loop::serve_with,
    disk,
    service::Service,
    service_tests::{call, local},
    tests::*,
};
use bus::native_client::{NodedClient, SupervisedClient, UnixConnectOutcome, VerifiedConnection};
use serde_json::json;
use std::{sync::Arc, time::Duration};
use tokio::{sync::mpsc, time::timeout};

async fn clients(
    broker: &test_broker::Broker,
    name: &str,
) -> (Arc<SupervisedClient>, VerifiedConnection) {
    let client = SupervisedClient::connect_options("secret", &broker.url)
        .verified_unix(broker.options())
        .bounded_incoming_rpc(32)
        .connect()
        .await
        .unwrap();
    let UnixConnectOutcome::VerifiedUnix(app) =
        NodedClient::connect_unix(name, &broker.url, &broker.options(), None)
            .await
            .unwrap()
    else {
        panic!("unverified")
    };
    (Arc::new(client), app)
}

#[tokio::test]
async fn stalled_publisher_drops_events_keeps_latest_props_and_allows_reads() {
    let broker = test_broker::Broker::start();
    let tmp = tempfile::tempdir().unwrap();
    let service = Service::new(load(tmp.path()));
    let (client, app) = clients(&broker, "example").await;
    let (tx, mut rx) = mpsc::channel(1);
    tx.try_send(("blocked".into(), json!({}))).unwrap();
    let task = tokio::spawn(serve_with(service, client.clone(), tx));
    // No publisher consumes the queue until all calls have completed.
    timeout(Duration::from_secs(3), async {
        let app = app.client();
        for _ in 0..3 {
            let created = app
                .call("secret", "secret.item.create", body())
                .await
                .unwrap();
            let batch = json!({"ids":[created["id"]]});
            let read = app.call("secret", "secret.item.get", batch).await.unwrap();
            assert!(read["items"][0]["secret"] == "c3ludGhldGlj");
        }
        assert_eq!(rx.recv().await.unwrap().0, "blocked");
        let (topic, props) = rx.recv().await.unwrap();
        assert_eq!(topic, "secret.props.changed");
        assert_eq!(props["generation"], 3);
        assert!(rx.try_recv().is_err());
        let check = key_check(tmp.path());
        disk::FAIL_SYNC_AT.with(|n| n.set(1));
        let (rc, error, _) = app
            .call_with_headers_raw(
                "secret",
                "secret.item.create",
                &Default::default(),
                &body().to_string(),
            )
            .await
            .unwrap();
        assert_eq!(rc, 10);
        assert!(error.contains("directory_sync"));
        assert!(task.await.unwrap().is_err());
        let (topic, props) = rx.try_recv().unwrap();
        assert_eq!(topic, "secret.props.changed");
        assert_eq!(props["state"], "directory_sync");
        check();
    })
    .await
    .unwrap();
    app.client().close().await;
    client.close().await;
}

#[tokio::test]
async fn refused_second_reset_move_replies_then_stops() {
    let broker = test_broker::Broker::start();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut s = load(dir);
    let old = create(&mut s);
    let check = key_check(dir);
    let (client, prefs) = clients(&broker, "prefs").await;
    let task = tokio::spawn(crate::bus_loop::serve(Service::new(s), client.clone()));
    disk::FAIL_MOVE_AT.with(|n| n.set(2));
    let (rc, reply, _) = prefs
        .client()
        .call_with_headers_raw("secret", "secret.reset", &Default::default(), "{}")
        .await
        .unwrap();
    assert_eq!(rc, 10);
    assert!(reply.contains("reset_incomplete"));
    assert!(
        timeout(Duration::from_secs(4), task)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    check();
    let mut new = load(dir);
    create(&mut new);
    new.change_protection(Some(pass(1))).await.unwrap();
    recover_archive(dir, &old);
    prefs.client().close().await;
    client.close().await;
}

#[tokio::test]
async fn prompt_limits_and_disconnect_dismissals_after_reconnect() {
    let tmp = tempfile::tempdir().unwrap();
    let mut store = load(tmp.path());
    create(&mut store);
    store.change_protection(Some(pass(1))).await.unwrap();
    store.lock();
    let mut service = Service::new(store);
    for _ in 0..8 {
        call(&mut service, "secret.unlock", json!({}));
    }
    assert_eq!(
        service.handle(&local("app"), "secret.unlock", &json!({})).1["error"],
        "busy"
    );
    for n in 0..15 {
        let request = json!({"on_behalf_of":{"sender":format!(":1.{n}")}});
        for _ in 0..8 {
            assert_eq!(
                service
                    .handle(&local("portald-secrets"), "secret.unlock", &request)
                    .0,
                0
            );
        }
        assert_eq!(
            service
                .handle(&local("portald-secrets"), "secret.unlock", &request)
                .1["error"],
            "busy"
        );
    }
    let mut other = local("other");
    other.principal.as_mut().unwrap().connection = [5; 16];
    assert_eq!(
        service.handle(&other, "secret.unlock", &json!({})).1["error"],
        "busy"
    );
    service.expire(None);
    service.events.clear();
    let mut broker = test_broker::Broker::bounce_stable();
    let (client, app) = clients(&broker, "example").await;
    let (tx, mut rx) = mpsc::channel(8);
    let task = tokio::spawn(serve_with(service, client.clone(), tx));
    let mut prompts = Vec::new();
    for _ in 0..3 {
        let reply = app
            .client()
            .call("secret", "secret.unlock", json!({}))
            .await
            .unwrap();
        prompts.push(reply["prompt"].clone());
    }
    let before = client.connection_generation();
    broker.bounce();
    timeout(Duration::from_secs(12), async {
        for _ in 0..3 {
            let (topic, event) = rx.recv().await.unwrap();
            assert!(client.connection_generation() > before);
            assert_eq!(topic, "secret.prompt.done");
            assert_eq!(event["dismissed"], true);
            assert!(prompts.contains(&event["prompt"]));
            prompts.retain(|id| id != &event["prompt"]);
        }
        assert!(prompts.is_empty());
        client.close().await;
        task.await.unwrap().unwrap();
        assert!(rx.recv().await.is_none());
    })
    .await
    .unwrap();
}
