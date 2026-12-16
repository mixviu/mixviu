// SPDX-License-Identifier: MIT OR Apache-2.0
//! Private session bus and real native broker, with scripted notify and comp citizens.
use bus::native_client::SupervisedClient;
use futures_util::StreamExt;
use portald::notifications::{BUS_NAME, Notifications, OBJECT_PATH, Source};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::Duration,
};
use tokio::sync::mpsc;
use zbus::{
    Connection, MatchRule, MessageStream,
    zvariant::{OwnedValue, Str},
};

struct Daemon(Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
async fn connect(address: &str) -> Connection {
    zbus::connection::Builder::address(address)
        .unwrap()
        .build()
        .await
        .unwrap()
}
async fn notify(
    proxy: &zbus::Proxy<'_>,
    replace: u32,
    timeout: i32,
    actions: Vec<&str>,
    urgency: u8,
) -> zbus::Result<u32> {
    notify_with_hints(
        proxy,
        replace,
        timeout,
        actions,
        HashMap::from([("urgency", OwnedValue::from(urgency))]),
    )
    .await
}
async fn notify_with_hints(
    proxy: &zbus::Proxy<'_>,
    replace: u32,
    timeout: i32,
    actions: Vec<&str>,
    hints: HashMap<&str, OwnedValue>,
) -> zbus::Result<u32> {
    proxy
        .call(
            "Notify",
            &(
                "",
                replace,
                "ignored",
                "Summary",
                "<b>plain</b>",
                actions,
                hints,
                timeout,
            ),
        )
        .await
}
async fn signal(stream: &mut MessageStream, member: &str) -> zbus::Message {
    let msg = tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(msg.header().member().unwrap().as_str(), member);
    msg
}
async fn publish(client: &SupervisedClient, id: u64, kind: &str) {
    let mut frame = bus::BusMessage::new();
    frame.set(
        "command",
        if kind == "action" {
            "notification.answered"
        } else {
            "notification.closed"
        },
    );
    frame.body = json!({"id":id,"outcome":{"kind":kind,"action":"default"}}).to_string();
    let headers = BTreeMap::from([
        ("name".into(), "notify.changed".into()),
        ("retain".into(), "false".into()),
    ]);
    let (rc, body, _) = client
        .call_with_headers_raw("noded", "topic.publish", &headers, &frame.to_wire())
        .await
        .unwrap();
    assert_eq!(rc, 0, "{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn notifications_native_and_session_contract() {
    let dir = tempfile::tempdir().unwrap();
    let mut daemon = Daemon(
        Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--nopidfile", "--print-address=1"])
            .arg(format!("--address=unix:path={}/bus", dir.path().display()))
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut address = String::new();
    BufReader::new(daemon.0.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    let broker = test_broker::Broker::start();
    let provider = Arc::new(
        SupervisedClient::connect_options("notify", &broker.url)
            .with_commands(
                ["notify.send", "notify.close", "notify.get"]
                    .into_iter()
                    .map(|s| bus::CommandDescriptor::new(s, &[], "test", false))
                    .collect(),
            )
            .connect()
            .await
            .unwrap(),
    );
    let mut incoming = provider.incoming().unwrap();
    let (seen_tx, mut seen) = mpsc::unbounded_channel();
    let citizen = provider.clone();
    let task = tokio::spawn(async move {
        let mut next = 100;
        while let Some(command) = incoming.recv().await {
            let body: Value = serde_json::from_str(&command.body).unwrap();
            let value = if command.command == "notify.send" {
                next += 1;
                json!({"id":next,"status":"open"})
            } else {
                json!({"id":body["id"],"outcome":null})
            };
            if command.command != "notify.get" {
                seen_tx.send((command.command.clone(), body)).unwrap();
            }
            citizen
                .respond(&command, 0, &value.to_string())
                .await
                .unwrap();
        }
    });
    let (native, incoming) = portald::service::connect(&broker.url).unwrap();
    // Start the normal settings source, which owns registration and routes bridge events.
    let (outcomes, received) = mpsc::channel(1024);
    let (projections, _projections) = mpsc::channel(8);
    let feed = tokio::spawn(portald::service::run(
        settings::Binding {
            instance: "test".into(),
            profile: "default".into(),
        },
        native.clone(),
        Source { incoming, outcomes },
        projections,
        portald::status::shared(),
    ));
    let server = connect(address.trim()).await;
    let bridge = Notifications::new(native.clone());
    let attach = tokio::spawn({
        let server = server.clone();
        async move {
            bridge.attach(server, received).await.unwrap();
        }
    });
    let caller = connect(address.trim()).await;
    let other = connect(address.trim()).await;
    let proxy = zbus::Proxy::new(&caller, BUS_NAME, OBJECT_PATH, BUS_NAME)
        .await
        .unwrap();
    for _ in 0..100 {
        if proxy
            .call::<_, _, Vec<String>>("GetCapabilities", &())
            .await
            .is_ok()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        proxy
            .call::<_, _, Vec<String>>("GetCapabilities", &())
            .await
            .unwrap(),
        ["actions", "body"]
    );
    let info: (String, String, String, String) =
        proxy.call("GetServerInformation", &()).await.unwrap();
    assert_eq!(
        info,
        (
            "MixViu".into(),
            "MixViu".into(),
            env!("CARGO_PKG_VERSION").into(),
            "1.2".into()
        )
    );
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(BUS_NAME)
        .unwrap()
        .path(OBJECT_PATH)
        .unwrap()
        .build();
    let mut signals = MessageStream::for_match_rule(rule.clone(), &caller, Some(32))
        .await
        .unwrap();
    let mut other_signals = MessageStream::for_match_rule(rule, &other, Some(32))
        .await
        .unwrap();
    let id = notify(
        &proxy,
        0,
        i32::MAX,
        vec![
            "default", "", "a", "A", "b", "B", "c", "C", "d", "D", "tail",
        ],
        2,
    )
    .await
    .unwrap();
    assert_ne!(id, 0);
    let (command, body) = seen.recv().await.unwrap();
    assert_eq!(command, "notify.send");
    assert_eq!(
        body,
        json!({"app":caller.unique_name().unwrap().as_str(),"source":"dbus","summary":"Summary","body":"<b>plain</b>","urgency":"critical","timeout_ms":86400000,"actions":[{"id":"default","label":"default"},{"id":"a","label":"A"},{"id":"b","label":"B"},{"id":"c","label":"C"}]})
    );
    assert_eq!(notify(&proxy, id, 0, vec![], 0).await.unwrap(), id);
    assert_eq!(
        seen.recv().await.unwrap(),
        ("notify.close".into(), json!({"id":101}))
    );
    let (_, body) = seen.recv().await.unwrap();
    assert_eq!(body["urgency"], "low");
    assert!(body.get("timeout_ms").is_none());
    let other_proxy = zbus::Proxy::new(&other, BUS_NAME, OBJECT_PATH, BUS_NAME)
        .await
        .unwrap();
    assert!(
        other_proxy
            .call::<_, _, ()>("CloseNotification", &(id,))
            .await
            .is_err()
    );
    let other_id = notify(&other_proxy, id, -1, vec![], 1).await.unwrap();
    assert_ne!(id, other_id);
    let (_, body) = seen.recv().await.unwrap();
    assert_eq!(body["urgency"], "normal");
    assert!(body.get("timeout_ms").is_none());
    proxy
        .call::<_, _, ()>("CloseNotification", &(id,))
        .await
        .unwrap();
    assert_eq!(
        seen.recv().await.unwrap(),
        ("notify.close".into(), json!({"id":102}))
    );
    let msg = signal(&mut signals, "NotificationClosed").await;
    assert_eq!(msg.body().deserialize::<(u32, u32)>().unwrap(), (id, 3));
    assert_eq!(
        msg.header().destination().unwrap().as_str(),
        caller.unique_name().unwrap().as_str()
    );
    proxy
        .call::<_, _, ()>("CloseNotification", &(id,))
        .await
        .unwrap();
    assert!(seen.try_recv().is_err());
    for (kind, reason) in [
        ("action", 2),
        ("expired", 1),
        ("dismissed", 2),
        ("closed", 3),
    ] {
        let id = notify(&proxy, 0, 10, vec!["default", "Go"], 1)
            .await
            .unwrap();
        seen.recv().await.unwrap();
        // Native ids: 101 original, 102 replacement, 103 other, then 104 onward.
        let native_id = match kind {
            "action" => 104,
            "expired" => 105,
            "dismissed" => 106,
            _ => 107,
        };
        publish(&provider, native_id, kind).await;
        if kind == "action" {
            assert_eq!(
                signal(&mut signals, "ActionInvoked")
                    .await
                    .body()
                    .deserialize::<(u32, String)>()
                    .unwrap(),
                (id, "default".into())
            );
        }
        assert_eq!(
            signal(&mut signals, "NotificationClosed")
                .await
                .body()
                .deserialize::<(u32, u32)>()
                .unwrap(),
            (id, reason)
        );
    }

    let compositor = SupervisedClient::connect_options("comp", &broker.url)
        .with_commands(
            ["comp.windows.list", "comp.window.focus"]
                .into_iter()
                .map(|s| bus::CommandDescriptor::new(s, &[], "test", false))
                .collect(),
        )
        .connect()
        .await
        .unwrap();
    let mut requests = compositor.incoming().unwrap();
    for (native_id, case) in (108..).zip([
        "foreign desktop-entry",
        "window list error",
        "window list timeout",
        "window focus error",
        "window focus timeout",
    ]) {
        let id = notify_with_hints(
            &proxy,
            0,
            0,
            vec!["default", "Go"],
            HashMap::from([("desktop-entry", OwnedValue::from(Str::from("other-app")))]),
        )
        .await
        .unwrap();
        assert_eq!(seen.recv().await.unwrap().0, "notify.send");
        publish(&provider, native_id, "action").await;
        tokio::time::timeout(Duration::from_millis(1500), async {
            let list = requests.recv().await.unwrap();
            assert_eq!(list.command, "comp.windows.list");
            match case {
                "window list error" => compositor.respond(&list, 10, "failure").await.unwrap(),
                "window list timeout" => {}
                _ => {
                    let pid = std::process::id() + u32::from(case == "foreign desktop-entry");
                    let windows = json!({"windows":[
                        {"id":7,"generation":8,"pid":pid,"app_id":"other-app","band":"normal"}
                    ]});
                    compositor
                        .respond(&list, 0, &windows.to_string())
                        .await
                        .unwrap();
                    if case != "foreign desktop-entry" {
                        let focus = requests.recv().await.unwrap();
                        assert_eq!(focus.command, "comp.window.focus");
                        assert_eq!(
                            serde_json::from_str::<Value>(&focus.body).unwrap(),
                            json!({"id":7,"generation":8,"raise":true})
                        );
                        if case == "window focus error" {
                            compositor.respond(&focus, 10, "failure").await.unwrap();
                        }
                    }
                }
            }
            assert_eq!(
                signal(&mut signals, "ActionInvoked")
                    .await
                    .body()
                    .deserialize::<(u32, String)>()
                    .unwrap(),
                (id, "default".into())
            );
            assert_eq!(
                signal(&mut signals, "NotificationClosed")
                    .await
                    .body()
                    .deserialize::<(u32, u32)>()
                    .unwrap(),
                (id, 2)
            );
            assert!(
                requests.try_recv().is_err(),
                "{case}: unexpected compositor call"
            );
        })
        .await
        .unwrap_or_else(|_| panic!("{case}: action delivery stalled"));
    }
    compositor.close().await;

    assert!(
        tokio::time::timeout(Duration::from_millis(50), other_signals.next())
            .await
            .is_err(),
        "signals must be unicast"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), signals.next())
            .await
            .is_err(),
        "replacement must not signal closure"
    );
    task.abort();
    provider.close().await;
    let error = notify(&proxy, 0, -1, vec![], 1).await.unwrap_err();
    assert!(error.to_string().contains("notifyd"), "{error}");

    // Another notification server must not prevent the portal owning its own name.
    let second = connect(address.trim()).await;
    second
        .request_name(portald::portal::BUS_NAME)
        .await
        .unwrap();
    second
        .object_server()
        .at(
            portald::portal::OBJECT_PATH,
            portald::openuri::OpenUri::new(native.clone()),
        )
        .await
        .unwrap();
    let (_tx, rx) = mpsc::channel(1);
    Notifications::new(native.clone())
        .attach(second.clone(), rx)
        .await
        .unwrap();
    let portal = zbus::Proxy::new(
        &caller,
        portald::portal::BUS_NAME,
        portald::portal::OBJECT_PATH,
        portald::openuri::INTERFACE,
    )
    .await
    .unwrap();
    assert_eq!(portal.get_property::<u32>("version").await.unwrap(), 5);
    attach.abort();
    feed.abort();
    native.close().await;
}
