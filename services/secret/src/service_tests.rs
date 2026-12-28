// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use crate::{
    access::{Caller, Identity},
    disk,
    service::{COMMANDS, Service},
    tests::*,
};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) fn local(from: &str) -> Caller<'_> {
    Caller {
        origin: Some("local"),
        from,
        principal: Some(Identity {
            uid: disk::uid(),
            pid: 123,
            connection: [1; 16],
            epoch: [2; 16],
            node: "example".into(),
        }),
    }
}
pub(super) fn call(s: &mut Service, verb: &str, b: Value) -> Value {
    let (rc, v) = s.handle(&local("app"), verb, &b);
    assert_eq!(rc, 0, "{verb}");
    v
}
#[test]
fn agents_cannot_mutate_directly_or_through_actions() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = Service::new(load(tmp.path()));
    let id = create(&mut s.store);
    for name in ["mcp-123-abcd", "mcp-s-example-abcd"] {
        let agent = local(name);
        for (action, params) in [
            ("create", body()),
            ("set", json!({"id":id,"label":"updated"})),
            ("delete", json!({"ids":[id]})),
        ] {
            let verb = format!("secret.item.{action}");
            let request = json!({"id":action,"params":params});
            for (command, args) in [(verb.as_str(), &params), ("secret.execute", &request)] {
                let (rc, reply) = s.handle(&agent, command, args);
                assert_eq!(rc, 10);
                assert_eq!(reply["error"], "forbidden");
            }
        }
        for (verb, args) in [
            ("secret.lock", json!({})),
            ("secret.search", json!({"attributes":{}})),
            ("secret.unlock", json!({})),
            ("secret.item.info", json!({"id":id})),
            ("secret.history", json!({})),
        ] {
            assert_eq!(s.handle(&agent, verb, &args).0, 0);
        }
    }
    assert_eq!(s.store.generation(), 1);
    assert!(s.store.items().unwrap().contains_key(&id));
}

#[test]
fn set_content_type_alone_persists_and_validates() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = Service::new(load(tmp.path()));
    let id = create(&mut s.store);
    let invalid = json!({"id":id,"content_type":false});
    let (_, reply) = s.handle(&local("app"), "secret.item.set", &invalid);
    assert_eq!(reply["error"], "invalid");
    let update = json!({"id":id,"content_type":"application/octet-stream"});
    call(&mut s, "secret.item.set", update.clone());
    call(&mut s, "secret.item.set", update);
    assert_eq!(s.store.generation(), 2);
    drop(s);
    let mut s = Service::new(load(tmp.path()));
    let reply = call(&mut s, "secret.item.get", json!({"ids":[id]}));
    assert!(reply["items"][0]["content_type"] == "application/octet-stream");
    assert!(reply["items"][0]["secret"] == body()["secret"]);
}

#[test]
fn history_requires_string_bounds() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = Service::new(load(tmp.path()));
    for field in ["since", "until"] {
        for value in [json!(0), json!(null), json!({})] {
            let request = json!({(field):value});
            let (_, reply) = s.handle(&local("app"), "secret.history", &request);
            assert_eq!(reply["error"], "invalid");
        }
    }
    call(&mut s, "secret.history", json!({"since":"","until":"9999"}));
}

#[test]
fn history_limit_requires_an_integer_in_range() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = Service::new(load(tmp.path()));
    for value in [json!("2"), json!(null), json!(-1), json!(1.5), json!(1001)] {
        let (_, reply) = s.handle(&local("app"), "secret.history", &json!({"limit":value}));
        assert_eq!(reply["error"], "invalid");
    }
    let reply = call(&mut s, "secret.history", json!({"limit":0}));
    assert_eq!(reply["rows"], json!([]));
    assert!(call(&mut s, "secret.history", json!({"limit":1000}))["rows"].is_array());
}

#[test]
fn history_retention_and_prefs_reset() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let collection = dir.join("collection");
    disk::directory(&collection).unwrap();
    let history = collection.join("history");
    disk::directory(&history).unwrap();
    let stale = history.join("old.jsonl");
    let f = disk::private(&stale, true).unwrap();
    f.set_modified(std::time::UNIX_EPOCH).unwrap();
    let mut s = Service::new(load(dir));
    assert!(!stale.exists());
    let rows = call(&mut s, "secret.history", json!({}));
    assert_eq!(rows["rows"][0]["data"]["reason"], "prune");
    assert_eq!(rows["rows"][1]["data"]["reason"], "startup");
    let id = create(&mut s.store);
    let before = std::fs::read(dir.join("collection/login.mx")).unwrap();
    assert_eq!(s.handle(&local("prefs"), "secret.reset", &json!({})).0, 0);
    assert_eq!(s.store.state(), "absent");
    assert!(
        std::fs::read_dir(dir.join("collection"))
            .unwrap()
            .any(|entry| {
                let path = entry.unwrap().path();
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("login.mx.lost-")
                    && std::fs::read(path).unwrap() == before
            })
    );
    assert_ne!(id, create(&mut s.store));
}

#[test]
fn reject_origin_principal_missing_from_agents_and_false_delegation() {
    let temp = tempfile::tempdir().unwrap();
    let mut s = Service::new(load(temp.path()));
    let app = local("app");
    let mut other = local("app");
    other.principal.as_mut().unwrap().uid ^= 1;
    for caller in [
        local(""),
        other,
        Caller {
            principal: None,
            ..local("app")
        },
        Caller {
            origin: None,
            ..local("app")
        },
        Caller {
            origin: Some("mesh"),
            ..local("app")
        },
        Caller {
            origin: Some("unknown"),
            ..local("app")
        },
    ] {
        for (verb, _) in COMMANDS {
            assert_eq!(s.handle(&caller, verb, &json!({})).1["error"], "forbidden")
        }
    }
    for name in ["mcp-123-abcd", "mcp-s-example-abcd"] {
        assert_eq!(
            s.handle(&local(name), "secret.item.get", &json!({"ids":[]}))
                .1["error"],
            "forbidden"
        );
    }
    let delegated = json!({"on_behalf_of":{"sender":":1.23","app":"sentinel-app"}});
    assert_eq!(s.handle(&app, "secret.props.get", &delegated).0, 10);
    assert_eq!(s.handle(&app, "secret.reset", &json!({})).0, 10);
    let (_, reply) = s.handle(&local("portald"), "secret.props.get", &delegated);
    assert_eq!(reply["error"], "forbidden");
    let mut portal = local("portald-secrets");
    assert_eq!(s.handle(&portal, "secret.props.get", &delegated).0, 0);
    portal.principal.as_mut().unwrap().connection = [3; 16];
    assert_eq!(s.handle(&portal, "secret.props.get", &delegated).0, 0);
    portal.principal.as_mut().unwrap().connection = [1; 16];
    portal.principal.as_mut().unwrap().epoch = [4; 16];
    assert_eq!(s.handle(&portal, "secret.props.get", &delegated).0, 0);
    for bad in [
        json!(null),
        json!(123),
        json!("1.2"),
        json!(":1"),
        json!(":1."),
        json!(":1..2"),
        json!(":foo.bar"),
        json!(":1.2\n"),
        json!(format!(":1.{}", "2".repeat(253))),
    ] {
        let request = json!({"on_behalf_of":{"sender":bad}});
        assert_eq!(
            s.handle(&portal, "secret.props.get", &request).1["error"],
            "invalid"
        );
    }
    let request = json!({"id":"lock","params":delegated});
    for caller in [&portal, &app] {
        assert_eq!(
            s.handle(caller, "secret.execute", &request).1["error"],
            "forbidden"
        );
    }
    assert!(
        !call(&mut s, "secret.history", json!({}))
            .to_string()
            .contains("sentinel")
    );
}
#[test]
fn crud_locked_reads_exact_replace_actions_and_sentinels() {
    let temp = tempfile::tempdir().unwrap();
    let mut s = Service::new(load(temp.path()));
    assert_eq!(
        call(&mut s, "secret.search", json!({"attributes":{}})),
        json!({"locked":[],"unlocked":[]})
    );
    let id = call(&mut s, "secret.item.create", body())["id"].clone();
    let mut b = body();
    b["replace"] = json!(true);
    assert_eq!(call(&mut s, "secret.item.create", b.clone())["id"], id);
    assert_eq!(s.store.generation(), 1);
    b["attributes"].as_object_mut().unwrap().remove("username");
    let two = call(&mut s, "secret.item.create", b)["id"].clone();
    assert_ne!(id, two);
    assert_eq!(
        call(&mut s, "secret.item.get", json!({"ids":[id,two]}))["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    call(
        &mut s,
        "secret.item.set",
        json!({"id":id,"label":"sentinel-change","secret":"AAE="}),
    );
    assert!(call(&mut s, "secret.item.get", json!({"ids":[id]}))["items"][0]["secret"] == "AAE=");
    call(&mut s, "secret.lock", json!({}));
    let info = call(&mut s, "secret.item.info", json!({"id":id}));
    assert!(
        info["locked"] == true
            && info["label"] == ""
            && info["created"] == 0
            && info["modified"] == 0
    );
    let search = call(
        &mut s,
        "secret.execute",
        json!({"id":"search","params":{"attributes":{"username":"sentinel-name"}}}),
    );
    assert_eq!(search["locked"], json!([id]));
    for verb in [
        "secret.item.get",
        "secret.item.create",
        "secret.item.set",
        "secret.item.delete",
    ] {
        let (_, v) = s.handle(&local("app"), verb, &body());
        assert_eq!(v["error"], "locked");
        assert!(!v.to_string().contains("sentinel"))
    }
    let unlock = call(&mut s, "secret.unlock", json!({"ids":[id]}));
    assert_eq!(unlock["unlocked"].as_array().unwrap().len(), 2);
    call(&mut s, "secret.item.delete", json!({"ids":[two]}));
    assert!(
        !call(&mut s, "secret.actions", json!({}))
            .to_string()
            .contains("item.get")
    );
    for name in ["secret.item.get", "secret.reset", "sentinel-verb"] {
        assert_ne!(
            s.handle(&local("app"), "secret.execute", &json!({"id":name}))
                .0,
            0
        );
    }
    let _ = s.handle(&local("app"), "sentinel-verb", &body());
    let history = call(&mut s, "secret.history", json!({})).to_string();
    for token in ["sentinel", "c3ludGhldGlj", "AAE=", "username", "xdg:schema"] {
        assert!(!history.contains(token));
        assert!(!serde_json::to_string(&s.events).unwrap().contains(token))
    }
    for (name, event) in s.events {
        if name == "secret.changed" {
            assert_eq!(event.as_object().unwrap().len(), 2);
            assert!(event["ids"].is_array() && event["kind"].is_string())
        }
    }
}
#[tokio::test]
async fn prompt_owner_cancel_deadline_and_locked_reads_during_derivation() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let mut store = load(dir);
    create(&mut store);
    store.change_protection(Some(pass(1))).await.unwrap();
    store.lock();
    let mut s = Service::new(store);
    let a = call(&mut s, "secret.unlock", json!({}));
    let b = call(&mut s, "secret.unlock", json!({}));
    assert_ne!(a, b);
    let unavailable = s.handle(&local("app"), "secret.prompt.show", &a).1;
    assert_eq!(unavailable["error"], "prompt_unavailable");
    assert!(unavailable["hint"].is_string());
    let mut different = local("app");
    different.principal.as_mut().unwrap().connection = [7; 16];
    assert_eq!(s.handle(&different, "secret.prompt.cancel", &a).0, 10);
    assert_eq!(s.handle(&different, "secret.prompt.answer", &a).0, 10);
    call(&mut s, "secret.prompt.cancel", a);
    let worker = tokio::spawn(crate::crypto::derive(pass(2), [0; 32], 600_000));
    tokio::task::yield_now().await;
    assert_eq!(
        s.handle(&local("app"), "secret.item.get", &json!({"ids":[]}))
            .1["error"],
        "locked"
    );
    assert_eq!(
        call(&mut s, "secret.search", json!({"attributes":{}}))["locked"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(!worker.is_finished());
    worker.await.unwrap().unwrap();
    assert!(s.deadline().is_some());
    s.expire(Some(Instant::now() + Duration::from_secs(121)));
    s.expire(None);
    assert_eq!(s.events.len(), 2);
    for (topic, event) in s.events {
        assert_eq!(topic, "secret.prompt.done");
        assert_eq!(event["dismissed"], true);
        assert_eq!(event["unlocked"], json!([]))
    }
}
#[tokio::test]
async fn verified_bus_key_file_end_to_end() {
    use bus::native_client::{NodedClient, SupervisedClient, UnixConnectOutcome};
    let broker = test_broker::Broker::start();
    let temp = tempfile::tempdir().unwrap();
    let service = Service::new(load(temp.path()));
    let client = Arc::new(
        SupervisedClient::connect_options("secret", &broker.url)
            .verified_unix(broker.options())
            .bounded_incoming_rpc(32)
            .connect()
            .await
            .unwrap(),
    );
    let task = tokio::spawn(crate::bus_loop::serve(service, client.clone()));
    let UnixConnectOutcome::VerifiedUnix(app) =
        NodedClient::connect_unix("example", &broker.url, &broker.options(), None)
            .await
            .unwrap()
    else {
        panic!("unverified")
    };
    let app = app.client();
    let created = app
        .call("secret", "secret.item.create", body())
        .await
        .unwrap();
    let id = &created["id"];
    assert!(id.is_string());
    app.call("secret", "secret.lock", json!({})).await.unwrap();
    app.call("secret", "secret.unlock", json!({}))
        .await
        .unwrap();
    let items = app
        .call("secret", "secret.item.get", json!({"ids":[id]}))
        .await
        .unwrap();
    assert!(items["items"][0]["secret"] == "c3ludGhldGlj");
    let UnixConnectOutcome::VerifiedUnix(agent) =
        NodedClient::connect_unix("mcp-100-1234", &broker.url, &broker.options(), None)
            .await
            .unwrap()
    else {
        panic!("unverified")
    };
    let request = json!({"ids":[id]}).to_string();
    for headers in [
        std::collections::BTreeMap::new(),
        std::collections::BTreeMap::from([("from".into(), "portald-secrets".into())]),
    ] {
        let (rc, answer, _) = agent
            .client()
            .call_with_headers_raw("secret", "secret.item.get", &headers, &request)
            .await
            .unwrap();
        assert_eq!(rc, 10);
        assert!(answer.contains("forbidden") && !answer.contains("c3ludGhldGlj"));
    }
    agent.client().close().await;
    let UnixConnectOutcome::VerifiedUnix(portal) =
        NodedClient::connect_unix("portald-secrets", &broker.url, &broker.options(), None)
            .await
            .unwrap()
    else {
        panic!("unverified")
    };
    let delegated = json!({"ids":[id],"on_behalf_of":{"sender":":1.42"}});
    let answer = portal
        .client()
        .call("secret", "secret.item.get", delegated)
        .await
        .unwrap();
    assert!(answer["items"][0]["secret"] == "c3ludGhldGlj");
    let history = app
        .call("secret", "secret.history", json!({"limit":1}))
        .await
        .unwrap();
    let row = &history["rows"][0]["data"];
    assert_eq!(row["on_behalf_of"]["sender"], ":1.42");
    assert_eq!(row["principal"]["from"], "portald-secrets");
    assert_eq!(row["principal"]["uid"], disk::uid());
    assert!(row["principal"]["pid"].is_number());
    assert!(row["principal"]["connection_id"].is_string());
    portal.client().close().await;
    app.close().await;
    client.close().await;
    task.await.unwrap().unwrap();
}
