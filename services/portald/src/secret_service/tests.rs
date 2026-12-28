// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::{interfaces::*, objects::prompt_path, *};
use bus::{SupervisedClient, native_client::IncomingCommand};
use futures_util::StreamExt;
use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
};
use tokio::{sync::mpsc, task::JoinHandle, time::timeout};
use zbus::{
    Proxy,
    zvariant::{OwnedValue, Value as Variant},
};

const A: &str = "11111111111111111111111111111111";
const B: &str = "22222222222222222222222222222222";
const C: &str = "33333333333333333333333333333333";
const SESSION: &str = "org.freedesktop.Secret.Session";

pub(super) type Hook = (oneshot::Sender<()>, oneshot::Receiver<bool>);

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Fixture {
    face: Arc<Face>,
    server: Connection,
    client: Connection,
    address: String,
    store: Arc<SupervisedClient>,
    requests: mpsc::UnboundedReceiver<IncomingCommand>,
    props: watch::Sender<Value>,
    listener: JoinHandle<()>,
    lifecycle: Option<JoinHandle<anyhow::Result<()>>>,
    _broker: test_broker::Broker,
    _daemon: Daemon,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.listener.abort();
        if let Some(lifecycle) = &self.lifecycle {
            lifecycle.abort();
        }
    }
}

impl Fixture {
    async fn new() -> Option<Self> {
        Self::with_loop(false).await
    }

    async fn with_loop(live: bool) -> Option<Self> {
        let daemon = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .spawn();
        let mut daemon = match daemon {
            Ok(child) => Daemon(child),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("Secret Service timeout tests need dbus-daemon");
                return None;
            }
            Err(error) => panic!("could not start private D-Bus: {error}"),
        };
        let mut address = String::new();
        BufReader::new(daemon.0.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        let address = address.trim();
        let server = zbus::connection::Builder::address(address)
            .unwrap()
            .build()
            .await
            .unwrap();
        let client = zbus::connection::Builder::address(address)
            .unwrap()
            .build()
            .await
            .unwrap();
        let broker = test_broker::Broker::bounce_stable();
        let store = Arc::new(
            SupervisedClient::connect_options("secret", &broker.url)
                .verified_unix(broker.options())
                .bounded_incoming_rpc(64)
                .connect()
                .await
                .unwrap(),
        );
        let face = Arc::new(Face::new(false));
        let mut deliveries = store.deliveries_bounded().unwrap();
        let (send, requests) = mpsc::unbounded_channel();
        let (props, props_rx) =
            watch::channel(json!({"state":"unlocked","generation":1,"protection":"key-file"}));
        let responder = store.clone();
        let listener = tokio::spawn(async move {
            while let Some(bus::BoundedDeliveryEvent::Command(delivery)) = deliveries.recv().await {
                let cmd = delivery.into_command();
                if cmd.command == "secret.props.get" {
                    let body = props_rx.borrow().to_string();
                    responder.respond(&cmd, 0, &body).await.unwrap();
                } else if send.send(cmd).is_err() {
                    break;
                }
            }
        });
        let lifecycle = if live {
            let mut options = broker.options();
            options.incoming_capacity = Some(64);
            Some(tokio::spawn(lifecycle::serve(
                face.clone(),
                server.clone(),
                options,
                broker.url.clone(),
                true,
            )))
        } else {
            *face.bus.write().await = lifecycle::connect(&broker.options(), &broker.url, true)
                .await
                .unwrap();
            assert!(face.bus.read().await.is_some());
            export(
                &server,
                path(ROOT),
                Service(face.clone()),
                Properties::new(&face, SERVICE),
            )
            .await
            .unwrap();
            export(
                &server,
                path(DEFAULT),
                Collection(face.clone()),
                Properties::new(&face, COLLECTION),
            )
            .await
            .unwrap();
            server.request_name(NAME).await.unwrap();
            face.owned.store(true, Ordering::Release);
            None
        };
        Some(Self {
            face,
            server,
            client,
            address: address.to_owned(),
            store,
            requests,
            props,
            listener,
            lifecycle,
            _broker: broker,
            _daemon: daemon,
        })
    }

    fn pause(&self, step: &'static str) -> (oneshot::Receiver<()>, oneshot::Sender<bool>) {
        let (entered, arrived) = oneshot::channel();
        let (release, held) = oneshot::channel();
        assert!(
            self.face
                .hooks
                .lock()
                .unwrap()
                .insert(step, (entered, held))
                .is_none()
        );
        (arrived, release)
    }

    async fn request(&mut self, name: &str) -> IncomingCommand {
        let cmd = timeout(Duration::from_secs(7), self.requests.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cmd.command, name);
        cmd
    }

    async fn answer(&self, cmd: &IncomingCommand, body: Value) {
        self.store.respond(cmd, 0, &body.to_string()).await.unwrap();
    }

    async fn service(&self) -> Proxy<'static> {
        proxy(&self.client, ROOT.to_owned(), SERVICE).await
    }

    async fn open(&self) -> OwnedObjectPath {
        open(self.service().await).await.unwrap()
    }

    async fn publish(&self, topic: &str, body: Value) {
        let event = bus::wire::BusMessage::new()
            .with_header("command", topic)
            .with_body(&body.to_string());
        let headers = BTreeMap::from([("name".into(), topic.into())]);
        self.store
            .call_with_headers("noded", "topic.publish", &headers, &event.to_wire())
            .await
            .unwrap();
    }

    async fn start_with_item(&mut self) {
        let cmd = self.request("secret.search").await;
        self.answer(&cmd, json!({"unlocked":[A],"locked":[]})).await;
        timeout(Duration::from_secs(4), async {
            while !self.face.owned.load(Ordering::Acquire) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
}

async fn proxy(conn: &Connection, path: String, interface: &'static str) -> Proxy<'static> {
    proxy_for(conn, NAME.to_owned(), path, interface).await
}

async fn proxy_for(
    conn: &Connection,
    destination: String,
    path: String,
    interface: &'static str,
) -> Proxy<'static> {
    zbus::proxy::Builder::new(conn)
        .destination(destination)
        .unwrap()
        .path(path)
        .unwrap()
        .interface(interface)
        .unwrap()
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .unwrap()
}

async fn open(service: Proxy<'static>) -> zbus::Result<OwnedObjectPath> {
    let (_, session): (OwnedValue, OwnedObjectPath) = service
        .call("OpenSession", &("plain", Variant::new("")))
        .await?;
    Ok(session)
}

async fn search(service: Proxy<'static>) -> zbus::Result<(Paths, Paths)> {
    service.call("SearchItems", &(Attributes::new(),)).await
}

async fn unlock(service: Proxy<'static>) -> zbus::Result<OwnedObjectPath> {
    let (_, prompt): (Paths, OwnedObjectPath) =
        service.call("Unlock", &(vec![path(DEFAULT)],)).await?;
    Ok(prompt)
}

async fn no_reply<T>(call: JoinHandle<zbus::Result<T>>) {
    let result = timeout(Duration::from_secs(6), call)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(result, Err(zbus::Error::MethodError(name, _, _)) if name.as_str() == "org.freedesktop.DBus.Error.Failed")
    );
}

async fn drains(f: &Fixture) {
    timeout(Duration::from_secs(4), async {
        loop {
            if f.face.calls.available_permits() == CALLS_TOTAL {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

async fn reached(entered: oneshot::Receiver<()>) {
    timeout(Duration::from_secs(4), entered)
        .await
        .unwrap()
        .unwrap();
}

async fn completed_once(signals: &mut zbus::proxy::SignalStream<'_>) {
    let signal = timeout(TIMEOUT, signals.next()).await.unwrap().unwrap();
    let (dismissed, _): (bool, OwnedValue) = signal.body().deserialize().unwrap();
    assert!(dismissed);
    assert!(
        timeout(Duration::from_millis(150), signals.next())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn timed_out_export_finishes_and_a_half_export_can_be_repeated() {
    let Some(mut f) = Fixture::new().await else {
        return;
    };
    let connection = f.server.clone();
    let server = connection.object_server();
    let half = item_path(B);
    server
        .at(
            &half,
            Item {
                face: f.face.clone(),
                id: B.to_owned(),
            },
        )
        .await
        .unwrap();
    server
        .remove::<zbus::fdo::Properties, _>(&half)
        .await
        .unwrap();
    let (entered, release) = f.pause("properties removed");
    let call = tokio::spawn(search(f.service().await));
    let cmd = f.request("secret.search").await;
    f.answer(&cmd, json!({"unlocked":[A,B],"locked":[]})).await;
    reached(entered).await;
    no_reply(call).await;
    release.send(false).unwrap();
    drains(&f).await;
    for id in [A, B] {
        assert!(
            server
                .interface::<_, Properties>(&item_path(id))
                .await
                .is_ok()
        );
    }
    let second = tokio::spawn(search(f.service().await));
    let cmd = f.request("secret.search").await;
    f.answer(&cmd, json!({"unlocked":[B],"locked":[]})).await;
    assert_eq!(second.await.unwrap().unwrap().0, vec![half]);
}

#[tokio::test]
async fn timed_out_open_is_undone_and_timed_out_close_finishes() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let (entered, release) = f.pause("session exported");
    let call = tokio::spawn(open(f.service().await));
    reached(entered).await;
    let unique = f.server.unique_name().unwrap().as_str()[1..].replace('.', "_");
    let abandoned = path(format!("{ROOT}/session/s{unique}_1"));
    assert!(
        f.server
            .object_server()
            .interface::<_, SessionObject>(&abandoned)
            .await
            .is_ok()
    );
    no_reply(call).await;
    release.send(false).unwrap();
    drains(&f).await;
    assert!(
        f.server
            .object_server()
            .interface::<_, SessionObject>(&abandoned)
            .await
            .is_err()
    );
    assert!(f.face.objects.lock().await.sessions.is_empty());

    let session = f.open().await;
    let p = proxy(&f.client, session.to_string(), SESSION).await;
    let (entered, release) = f.pause("session closing");
    let close = tokio::spawn(async move { p.call::<_, _, ()>("Close", &()).await });
    reached(entered).await;
    no_reply(close).await;
    release.send(false).unwrap();
    drains(&f).await;
    assert!(
        f.server
            .object_server()
            .interface::<_, SessionObject>(&session)
            .await
            .is_err()
    );
    assert!(f.face.objects.lock().await.sessions.is_empty());
}

#[tokio::test]
async fn timed_out_prompt_export_is_cancelled_and_completed() {
    let Some(mut f) = Fixture::new().await else {
        return;
    };
    let p = proxy(&f.client, prompt_path(A).to_string(), PROMPT).await;
    let mut signals = p.receive_signal("Completed").await.unwrap();
    let (entered, release) = f.pause("prompt exported");
    let call = tokio::spawn(unlock(f.service().await));
    let cmd = f.request("secret.unlock").await;
    f.answer(&cmd, json!({"prompt":A})).await;
    reached(entered).await;
    no_reply(call).await;
    release.send(false).unwrap();
    let cancel = f.request("secret.prompt.cancel").await;
    f.answer(&cancel, json!({})).await;
    completed_once(&mut signals).await;
    drains(&f).await;
    assert!(f.face.objects.lock().await.prompts.is_empty());
    assert!(
        f.server
            .object_server()
            .interface::<_, Prompt>(&prompt_path(A))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn dismiss_cancels_while_stalled_and_retries_one_failed_emit_after_deadline() {
    let Some(mut f) = Fixture::new().await else {
        return;
    };
    let unlock = tokio::spawn(unlock(f.service().await));
    let cmd = f.request("secret.unlock").await;
    f.answer(&cmd, json!({"prompt":A})).await;
    let prompt = unlock.await.unwrap().unwrap();
    let p = proxy(&f.client, prompt.to_string(), PROMPT).await;
    let mut signals = p.receive_signal("Completed").await.unwrap();
    let (entered, release) = f.pause("prompt emitting");
    f.face.mark_stalled();
    let dismiss = p.clone();
    let call = tokio::spawn(async move { dismiss.call::<_, _, ()>("Dismiss", &()).await });
    reached(entered).await;
    let cancel = f.request("secret.prompt.cancel").await;
    f.answer(&cancel, json!({})).await;
    no_reply(call).await;
    release.send(true).unwrap();
    completed_once(&mut signals).await;
    drains(&f).await;
    assert!(
        f.server
            .object_server()
            .interface::<_, Prompt>(&prompt)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn late_unlock_cancels_the_prompt_without_holding_the_next_unlock_or_call_slot() {
    let Some(mut f) = Fixture::new().await else {
        return;
    };
    let call = tokio::spawn(unlock(f.service().await));
    let cmd = f.request("secret.unlock").await;
    no_reply(call).await;
    drains(&f).await;
    assert_eq!(f.face.late_unlocks.available_permits(), LATE_UNLOCKS - 1);
    f.face
        .store_direct(":1.0", "secret.props.get", json!({}), true)
        .await
        .unwrap();
    let next = tokio::spawn(unlock(f.service().await));
    let next_request = f.request("secret.unlock").await;
    f.answer(&next_request, json!({"unlocked":[]})).await;
    assert_eq!(next.await.unwrap().unwrap(), path("/"));
    f.answer(&cmd, json!({"prompt":A})).await;
    let cancel = f.request("secret.prompt.cancel").await;
    assert_eq!(
        serde_json::from_str::<Value>(&cancel.body).unwrap()["prompt"],
        A
    );
    f.answer(&cancel, json!({})).await;
    drains(&f).await;
    assert!(
        f.server
            .object_server()
            .interface::<_, Prompt>(&prompt_path(A))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn late_recovery_leaves_its_lock_free_and_cancels_the_prompt() {
    let Some(mut f) = Fixture::new().await else {
        return;
    };
    let face = f.face.clone();
    let old = tokio::spawn(async move { face.recover(":1.0", 0).await });
    let old_request = f.request("secret.unlock").await;
    assert!(matches!(
        timeout(Duration::from_secs(3), old).await.unwrap().unwrap(),
        Err(Error::Timeout)
    ));
    f.face
        .store_direct(":1.0", "secret.props.get", json!({}), true)
        .await
        .unwrap();
    let face = f.face.clone();
    let new = tokio::spawn(async move { face.recover(":1.0", 0).await });
    let new_request = f.request("secret.unlock").await;
    f.answer(&new_request, json!({"unlocked":[]})).await;
    new.await.unwrap().unwrap();
    f.answer(&old_request, json!({"prompt":A})).await;
    let cancel = f.request("secret.prompt.cancel").await;
    let body: Value = serde_json::from_str(&cancel.body).unwrap();
    assert_eq!(body["prompt"], A);
    assert_eq!(body["on_behalf_of"]["sender"], ":1.0");
    f.answer(&cancel, json!({})).await;
}

#[tokio::test]
async fn excess_late_unlocks_are_left_to_the_store_deadline() {
    let Some(mut f) = Fixture::new().await else {
        return;
    };
    let _occupied = f
        .face
        .late_unlocks
        .clone()
        .acquire_many_owned(LATE_UNLOCKS as u32)
        .await
        .unwrap();
    let call = tokio::spawn(unlock(f.service().await));
    let cmd = f.request("secret.unlock").await;
    no_reply(call).await;
    drains(&f).await;
    // The timed-out RPC no longer has a receiver on this side of the Bus.
    let _ = f
        .store
        .respond(&cmd, 0, &json!({"prompt":A}).to_string())
        .await;
    assert!(
        timeout(Duration::from_millis(150), f.requests.recv())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn in_flight_lock_survives_another_calls_stalled_mark() {
    let Some(mut f) = Fixture::new().await else {
        return;
    };
    f.props
        .send_replace(json!({"state":"unlocked","generation":1,"protection":"passphrase"}));
    let service = f.service().await;
    let call = tokio::spawn(async move {
        service
            .call::<_, _, (Paths, OwnedObjectPath)>("Lock", &(vec![path(DEFAULT)],))
            .await
    });
    let request = f.request("secret.lock").await;
    f.face.mark_stalled();
    f.answer(&request, json!({})).await;
    assert_eq!(
        call.await.unwrap().unwrap(),
        (vec![path(DEFAULT)], path("/"))
    );
}

#[tokio::test]
async fn recovery_cancels_while_stalled_and_records_the_result_after_deadline() {
    let Some(mut f) = Fixture::new().await else {
        return;
    };
    let who = f.client.unique_name().unwrap().as_str().to_owned();
    let face = f.face.clone();
    let owner = who.clone();
    let (unlocked, cancel) = f.pause("recovery unlocked");
    let (recording, finish) = f.pause("recovery result");
    let conn = f.server.clone();
    let outer = tokio::spawn(bounded(
        f.face.clone(),
        conn,
        who.clone(),
        READ_BUDGET,
        async move { face.recover(&owner, 0).await },
        |_| Undo::None,
    ));
    let cmd = f.request("secret.unlock").await;
    f.answer(&cmd, json!({"prompt":A})).await;
    reached(unlocked).await;
    f.face.mark_stalled();
    assert!(matches!(outer.await.unwrap(), Err(Error::Timeout)));
    cancel.send(false).unwrap();
    let cmd = f.request("secret.prompt.cancel").await;
    f.answer(&cmd, json!({})).await;
    reached(recording).await;
    let face = f.face.clone();
    let second = tokio::spawn(async move { face.recover(&who, 0).await });
    finish.send(false).unwrap();
    assert!(timeout(TIMEOUT, second).await.unwrap().unwrap().is_ok());
    assert_eq!(f.face.recovered.load(Ordering::Acquire), 1);
    assert!(f.requests.try_recv().is_err());
}

#[tokio::test]
async fn stalled_recovery_has_no_cooldown() {
    let Some(mut f) = Fixture::new().await else {
        return;
    };
    let who = f.client.unique_name().unwrap().as_str().to_owned();
    f.face.mark_stalled();
    assert!(matches!(f.face.recover(&who, 0).await, Err(Error::Stalled)));
    f.face.stalled.send_replace(false);
    let face = f.face.clone();
    let retry = tokio::spawn(async move { face.recover(&who, 0).await });
    let cmd = f.request("secret.unlock").await;
    f.answer(&cmd, json!({"unlocked":[]})).await;
    assert!(retry.await.unwrap().is_ok());
}

#[tokio::test]
async fn slow_create_set_and_delete_survive_a_concurrent_read_timeout() {
    let Some(mut f) = Fixture::new().await else {
        return;
    };
    let session = f.open().await;
    let collection = proxy(&f.client, DEFAULT.to_owned(), COLLECTION).await;
    let item = proxy(&f.client, item_path(A).to_string(), ITEM).await;
    let who = f.client.unique_name().unwrap().as_str().to_owned();
    for command in [
        "secret.item.create",
        "secret.item.set",
        "secret.item.delete",
    ] {
        let wire = (
            session.clone(),
            Vec::<u8>::new(),
            b"fixture".to_vec(),
            "text/plain",
        );
        let collection = collection.clone();
        let item = item.clone();
        let write = tokio::spawn(async move {
            match command {
                "secret.item.create" => collection
                    .call::<_, _, (OwnedObjectPath, OwnedObjectPath)>(
                        "CreateItem",
                        &(HashMap::<String, OwnedValue>::new(), wire, false),
                    )
                    .await
                    .map(|_| ()),
                "secret.item.set" => item.call("SetSecret", &(wire,)).await,
                _ => item
                    .call::<_, _, OwnedObjectPath>("Delete", &())
                    .await
                    .map(|_| ()),
            }
        });
        let mutation = f.request(command).await;
        assert!(!*f.face.stalled.borrow());
        let read = tokio::spawn(search(f.service().await));
        let _unanswered = f.request("secret.search").await;
        no_reply(read).await;
        assert!(*f.face.stalled.borrow());
        assert!(!write.is_finished());
        f.answer(&mutation, json!({"id":A})).await;
        timeout(TIMEOUT, write).await.unwrap().unwrap().unwrap();
        f.face
            .store_direct(&who, "secret.props.get", json!({}), true)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn queued_calls_wait_for_capacity_and_wake_on_stall_departure_and_stop() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let who = f.client.unique_name().unwrap().as_str();
    let other = f.server.unique_name().unwrap().as_str();
    let mut local = Vec::new();
    for _ in 0..CALLS_PER_SENDER {
        local.push(f.face.call_slot(who, &f.server).await.unwrap());
    }
    let expired = bounded(
        f.face.clone(),
        f.server.clone(),
        who.to_owned(),
        Duration::from_millis(20),
        async { Ok(()) },
        |_| Undo::None,
    )
    .await;
    assert!(matches!(expired, Err(Error::Timeout)));
    let mut queued = Box::pin(f.face.call_slot(who, &f.server));
    assert!(futures_util::poll!(&mut queued).is_pending());
    let mut all = Vec::new();
    for i in CALLS_PER_SENDER..CALLS_TOTAL {
        all.push(
            f.face
                .call_slot(&format!(":99.{i}"), &f.server)
                .await
                .unwrap(),
        );
    }
    let mut waiting_global = Box::pin(f.face.call_slot(other, &f.server));
    assert!(futures_util::poll!(&mut waiting_global).is_pending());
    all.pop();
    let advanced = timeout(TIMEOUT, waiting_global).await.unwrap().unwrap();
    assert!(futures_util::poll!(&mut queued).is_pending());
    drop(advanced);
    local.pop();
    local.push(timeout(TIMEOUT, queued).await.unwrap().unwrap());

    for interruption in ["stall", "departure", "stop"] {
        let mut wait = Box::pin(f.face.call_slot(who, &f.server));
        assert!(futures_util::poll!(&mut wait).is_pending());
        match interruption {
            "stall" => f.face.mark_stalled(),
            "departure" => f.face.call_sender_left(who),
            _ => {
                f.face.stopping.send_replace(true);
            }
        }
        let result = timeout(Duration::from_millis(300), wait).await.unwrap();
        if interruption == "stall" {
            assert!(matches!(result, Err(Error::Stalled)));
            f.face.stalled.send_replace(false);
        } else {
            assert!(matches!(result, Err(Error::Dbus(_))));
            if interruption == "departure" {
                // The real connection has not left in this fixture. Refill the
                // new sender queue to exercise shutdown separately.
                local.clear();
                for _ in 0..CALLS_PER_SENDER {
                    local.push(f.face.call_slot(who, &f.server).await.unwrap());
                }
            }
        }
    }
    drop(local);
    drop(all);
    assert_eq!(f.face.calls.available_permits(), CALLS_TOTAL);
}

#[tokio::test]
async fn a_queued_call_keeps_waiting_after_the_stall_clears() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let who = f.client.unique_name().unwrap().as_str();
    let mut slots = Vec::new();
    for _ in 0..CALLS_PER_SENDER {
        slots.push(f.face.call_slot(who, &f.server).await.unwrap());
    }
    let mut wait = Box::pin(f.face.call_slot(who, &f.server));
    assert!(futures_util::poll!(&mut wait).is_pending());
    f.face.mark_stalled();
    f.face.stalled.send_replace(false);
    assert!(futures_util::poll!(&mut wait).is_pending());
    slots.pop();
    timeout(TIMEOUT, wait).await.unwrap().unwrap();
}

#[tokio::test]
async fn mutations_have_a_fifteen_second_rpc_limit_and_twenty_second_reply_limit() {
    let Some(mut f) = Fixture::new().await else {
        return;
    };
    let session = f.open().await;
    for committed in [false, true] {
        let collection = proxy(&f.client, DEFAULT.to_owned(), COLLECTION).await;
        let wire = (
            session.clone(),
            Vec::<u8>::new(),
            b"fixture".to_vec(),
            "text/plain",
        );
        let (entered, release) = f.pause("properties removed");
        let started = Instant::now();
        let write = tokio::spawn(async move {
            collection
                .call::<_, _, (OwnedObjectPath, OwnedObjectPath)>(
                    "CreateItem",
                    &(HashMap::<String, OwnedValue>::new(), wire, false),
                )
                .await
        });
        let cmd = f.request("secret.item.create").await;
        if committed {
            f.answer(&cmd, json!({"id":A})).await;
            reached(entered).await;
        } else {
            // The first request never reaches export.
            f.face.hooks.lock().unwrap().remove("properties removed");
        }
        let expected = if committed {
            WRITE_BUDGET
        } else {
            WRITE_TIMEOUT
        };
        let result = timeout(expected + TIMEOUT, write).await.unwrap().unwrap();
        assert!(
            matches!(result, Err(zbus::Error::MethodError(name, _, _)) if name.as_str() == "org.freedesktop.DBus.Error.Failed")
        );
        assert!(started.elapsed() >= expected);
        if committed {
            release.send(false).unwrap();
            drains(&f).await;
            assert!(
                f.server
                    .object_server()
                    .interface::<_, Item>(&item_path(A))
                    .await
                    .is_ok()
            );
        } else {
            assert!(*f.face.stalled.borrow());
            f.face
                .store_direct(":1.0", "secret.props.get", json!({}), true)
                .await
                .unwrap();
        }
    }
}

#[tokio::test]
async fn same_generation_mark_survives_a_failed_pass_and_signals_both_aliases() {
    let Some(mut f) = Fixture::with_loop(true).await else {
        return;
    };
    let owner = f.server.unique_name().unwrap().as_str().to_owned();
    let login = proxy_for(&f.client, owner.clone(), LOGIN.to_owned(), COLLECTION).await;
    let default = proxy_for(&f.client, owner, DEFAULT.to_owned(), COLLECTION).await;
    let mut login_events = login.receive_all_signals().await.unwrap();
    let mut default_events = default.receive_all_signals().await.unwrap();
    f.start_with_item().await;
    f.publish("secret.props.changed", json!({"generation":1}))
        .await;
    let first = f.request("secret.search").await;
    f.store
        .respond(
            &first,
            10,
            r#"{"error":"damaged","hint":"Synthetic failure."}"#,
        )
        .await
        .unwrap();
    let retry = f.request("secret.search").await;
    f.answer(&retry, json!({"unlocked":[B],"locked":[]})).await;
    for events in [&mut login_events, &mut default_events] {
        for (name, expected) in [("ItemDeleted", item_path(A)), ("ItemCreated", item_path(B))] {
            let event = timeout(TIMEOUT, events.next()).await.unwrap().unwrap();
            assert_eq!(event.header().member().unwrap().as_str(), name);
            let (item,): (OwnedObjectPath,) = event.body().deserialize().unwrap();
            assert_eq!(item, expected);
        }
    }
    assert!(
        f.server
            .object_server()
            .interface::<_, Item>(&item_path(A))
            .await
            .is_err()
    );
    assert!(
        f.server
            .object_server()
            .interface::<_, Item>(&item_path(B))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn comparison_announces_a_served_item_and_changed_announces_an_unknown_item_first() {
    let Some(mut f) = Fixture::with_loop(true).await else {
        return;
    };
    f.start_with_item().await;
    let login = proxy(&f.client, LOGIN.to_owned(), COLLECTION).await;
    let default = proxy(&f.client, DEFAULT.to_owned(), COLLECTION).await;
    let mut left = login.receive_all_signals().await.unwrap();
    let mut right = default.receive_all_signals().await.unwrap();

    let found = tokio::spawn(search(f.service().await));
    let search_request = f.request("secret.search").await;
    f.answer(&search_request, json!({"unlocked":[A,B],"locked":[]}))
        .await;
    assert_eq!(
        found.await.unwrap().unwrap().0,
        [item_path(A), item_path(B)]
    );
    f.publish("secret.props.changed", json!({"generation":1}))
        .await;
    let compare = f.request("secret.search").await;
    f.answer(&compare, json!({"unlocked":[A,B],"locked":[]}))
        .await;
    for stream in [&mut left, &mut right] {
        item_event(stream, "ItemCreated", B).await;
        item_event(stream, "ItemChanged", A).await;
        item_event(stream, "ItemChanged", B).await;
    }

    // A late live create and a subsequent comparison must agree it was sent.
    f.publish("secret.changed", json!({"kind":"created","ids":[B]}))
        .await;
    f.publish("secret.changed", json!({"kind":"changed","ids":[C]}))
        .await;
    for stream in [&mut left, &mut right] {
        item_event(stream, "ItemCreated", C).await;
        item_event(stream, "ItemChanged", C).await;
    }
}

async fn item_event(stream: &mut zbus::proxy::SignalStream<'_>, member: &str, item: &str) {
    let event = timeout(TIMEOUT, stream.next()).await.unwrap().unwrap();
    assert_eq!(event.header().member().unwrap().as_str(), member);
    let (path,): (OwnedObjectPath,) = event.body().deserialize().unwrap();
    assert_eq!(path, item_path(item));
}

#[tokio::test]
async fn failed_live_create_compares_again_and_sends_only_the_missing_alias() {
    let Some(mut f) = Fixture::with_loop(true).await else {
        return;
    };
    f.start_with_item().await;
    let login = proxy(&f.client, LOGIN.to_owned(), COLLECTION).await;
    let default = proxy(&f.client, DEFAULT.to_owned(), COLLECTION).await;
    let mut left = login.receive_signal("ItemCreated").await.unwrap();
    let mut right = default.receive_signal("ItemCreated").await.unwrap();
    let (entered, release) = f.pause(DEFAULT);
    f.publish("secret.changed", json!({"kind":"created","ids":[B]}))
        .await;
    reached(entered).await;
    item_event(&mut left, "ItemCreated", B).await;
    release.send(true).unwrap();
    // No props event or generation change is needed after the emit fails.
    let compare = f.request("secret.search").await;
    f.answer(&compare, json!({"unlocked":[A,B],"locked":[]}))
        .await;
    item_event(&mut right, "ItemCreated", B).await;
    assert!(
        timeout(Duration::from_millis(150), left.next())
            .await
            .is_err()
    );
    f.publish("secret.changed", json!({"kind":"created","ids":[B]}))
        .await;
    assert!(
        timeout(Duration::from_millis(150), right.next())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn probe_collision_retries_on_the_next_tick_without_another_mark() {
    let Some(mut f) = Fixture::with_loop(true).await else {
        return;
    };
    f.start_with_item().await;
    let collection = proxy(&f.client, LOGIN.to_owned(), COLLECTION).await;
    let mut signals = collection.receive_all_signals().await.unwrap();
    f.props
        .send_replace(json!({"state":"unlocked","generation":2,"protection":"key-file"}));
    f.face.mark_stalled();
    let held = f.request("secret.search").await;
    assert!(!*f.face.stalled.borrow());
    f.publish("secret.changed", json!({"kind":"changed","ids":[A]}))
        .await;
    item_event(&mut signals, "ItemChanged", A).await;
    f.answer(&held, json!({"unlocked":[A,B],"locked":[]})).await;
    let retry = f.request("secret.search").await;
    f.answer(&retry, json!({"unlocked":[A,B],"locked":[]}))
        .await;
    item_event(&mut signals, "ItemCreated", B).await;
}

#[tokio::test]
async fn a_settled_face_rests_until_a_notice_or_a_stall() {
    let Some(mut f) = Fixture::with_loop(true).await else {
        return;
    };
    f.start_with_item().await;
    // Let a pass that was already asked for finish first.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (mut entered, release) = f.pause("pass");
    // Two ticks go by without a look at the broker or the store.
    assert!(
        timeout(Duration::from_secs(7), &mut entered).await.is_err(),
        "a settled face looked again without a notice"
    );
    // Another program joins the Bus: the face looks at once.
    let joined = notice_service(&f).await;
    timeout(Duration::from_secs(1), entered)
        .await
        .unwrap()
        .unwrap();
    release.send(false).unwrap();

    // A stall is still tried again on the next tick, with no notice.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (entered, release) = f.pause("pass");
    f.face.mark_stalled();
    reached(entered).await;
    release.send(false).unwrap();
    timeout(Duration::from_secs(1), async {
        while *f.face.stalled.borrow() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    drop(joined);
}

#[tokio::test]
async fn failed_conflict_notice_retries_and_a_returning_owner_is_notified_again() {
    let Some(f) = Fixture::with_loop(true).await else {
        return;
    };
    let notify = notice_service(&f).await;
    let mut deliveries = notify.deliveries_bounded().unwrap();
    let blocker = f.client.clone();
    blocker.request_name(NAME).await.unwrap();
    let first = notice_request(&mut deliveries, "notify.send", 6).await;
    let start = Instant::now();
    notify.respond(&first, 10, r#"{"id":999}"#).await.unwrap();
    let retry = notice_request(&mut deliveries, "notify.send", 66).await;
    assert!(start.elapsed() >= Duration::from_secs(59));
    let retry_at = Instant::now();
    let (entered, release) = f.pause("conflict notice recorded");
    notify.respond(&retry, 0, r#"{"id":11}"#).await.unwrap();
    reached(entered).await;
    release.send(false).unwrap();

    let replacement = zbus::connection::Builder::address(f.address.as_str())
        .unwrap()
        .build()
        .await
        .unwrap();
    blocker.release_name(NAME).await.unwrap();
    replacement.request_name(NAME).await.unwrap();
    let close = notice_request(&mut deliveries, "notify.close", 6).await;
    assert_eq!(
        serde_json::from_str::<Value>(&close.body).unwrap(),
        json!({"id":11})
    );
    notify
        .respond(&close, 15, r#"{"error_code":"ALREADY_ANSWERED"}"#)
        .await
        .unwrap();
    let next = notice_request(&mut deliveries, "notify.send", 6).await;
    notify.respond(&next, 0, r#"{"id":12}"#).await.unwrap();
    replacement.release_name(NAME).await.unwrap();
    blocker.request_name(NAME).await.unwrap();
    let close = notice_request(&mut deliveries, "notify.close", 6).await;
    assert_eq!(
        serde_json::from_str::<Value>(&close.body).unwrap(),
        json!({"id":12})
    );
    notify.respond(&close, 0, "{}").await.unwrap();
    assert!(
        timeout(Duration::from_secs(4), deliveries.recv())
            .await
            .is_err()
    );
    let again = notice_request(&mut deliveries, "notify.send", 66).await;
    assert!(retry_at.elapsed() >= Duration::from_secs(59));
    notify.respond(&again, 0, r#"{"id":13}"#).await.unwrap();
}

async fn notice_service(f: &Fixture) -> SupervisedClient {
    SupervisedClient::connect_options("notify", &f._broker.url)
        .verified_unix(f._broker.options())
        .bounded_incoming_rpc(8)
        .connect()
        .await
        .unwrap()
}

async fn notice_request(
    deliveries: &mut bus::BoundedDeliveryReceiver,
    command: &str,
    secs: u64,
) -> IncomingCommand {
    let delivery = timeout(Duration::from_secs(secs), deliveries.recv())
        .await
        .unwrap()
        .unwrap();
    let bus::BoundedDeliveryEvent::Command(delivery) = delivery else {
        panic!("expected {command}")
    };
    let delivery = delivery.into_command();
    assert_eq!(delivery.command, command);
    delivery
}

async fn wait_for_conflict(f: &Fixture, present: bool) {
    timeout(Duration::from_secs(1), async {
        loop {
            if f.store
                .call("portald-secrets", "portald-secrets.status", json!({}))
                .await
                .is_ok_and(|status| status["name_conflict"] == present)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

async fn withdraw_conflict_notice(during_send: bool) {
    let Some(f) = Fixture::with_loop(true).await else {
        return;
    };
    let notify = notice_service(&f).await;
    let mut deliveries = notify.deliveries_bounded().unwrap();
    let blocker = f.client.clone();
    blocker.request_name(NAME).await.unwrap();
    let send = notice_request(&mut deliveries, "notify.send", 6).await;
    if during_send {
        blocker.close().await.unwrap();
        // Check the face has processed the exit before returning the ID.
        wait_for_conflict(&f, false).await;
        notify.respond(&send, 0, r#"{"id":17}"#).await.unwrap();
    } else {
        let (entered, release) = f.pause("conflict notice recorded");
        notify.respond(&send, 0, r#"{"id":17}"#).await.unwrap();
        reached(entered).await;
        release.send(false).unwrap();
        blocker.close().await.unwrap();
    }
    let close = notice_request(&mut deliveries, "notify.close", 6).await;
    assert_eq!(
        serde_json::from_str::<Value>(&close.body).unwrap(),
        json!({"id":17})
    );
    if during_send {
        notify
            .respond(&close, 14, r#"{"error_code":"NOT_FOUND"}"#)
            .await
            .unwrap();
    } else {
        notify.respond(&close, 0, "{}").await.unwrap();
    }
    assert!(
        timeout(Duration::from_millis(300), deliveries.recv())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn conflict_notice_is_withdrawn_when_its_owner_leaves() {
    withdraw_conflict_notice(false).await;
}

#[tokio::test]
async fn conflict_notice_returned_after_its_owner_leaves_is_withdrawn() {
    withdraw_conflict_notice(true).await;
}

#[tokio::test]
async fn a_late_notice_is_withdrawn_and_the_returning_owner_is_notified_again() {
    let Some(f) = Fixture::with_loop(true).await else {
        return;
    };
    let notify = notice_service(&f).await;
    let mut deliveries = notify.deliveries_bounded().unwrap();
    let blocker = &f.client;
    blocker.request_name(NAME).await.unwrap();
    let send = notice_request(&mut deliveries, "notify.send", 6).await;
    let sent_at = Instant::now();
    blocker.release_name(NAME).await.unwrap();
    wait_for_conflict(&f, false).await;
    blocker.request_name(NAME).await.unwrap();
    wait_for_conflict(&f, true).await;

    notify.respond(&send, 0, r#"{"id":17}"#).await.unwrap();
    let close = notice_request(&mut deliveries, "notify.close", 6).await;
    assert_eq!(
        serde_json::from_str::<Value>(&close.body).unwrap(),
        json!({"id":17})
    );
    notify.respond(&close, 0, "{}").await.unwrap();

    let again = notice_request(&mut deliveries, "notify.send", 66).await;
    assert!(sent_at.elapsed() >= Duration::from_secs(59));
    notify.respond(&again, 0, r#"{"id":18}"#).await.unwrap();
}

#[tokio::test]
async fn blocked_comparison_coalesces_marks_and_leaves_prompt_events_live() {
    let Some(mut f) = Fixture::with_loop(true).await else {
        return;
    };
    f.start_with_item().await;
    let unlock = tokio::spawn(unlock(f.service().await));
    let cmd = f.request("secret.unlock").await;
    f.answer(&cmd, json!({"prompt":A})).await;
    let prompt = unlock.await.unwrap().unwrap();
    let p = proxy(&f.client, prompt.to_string(), PROMPT).await;
    let mut signals = p.receive_signal("Completed").await.unwrap();
    f.publish("secret.props.changed", json!({"generation":1}))
        .await;
    let held = f.request("secret.search").await;
    for _ in 0..10 {
        f.publish("secret.props.changed", json!({"generation":1}))
            .await;
    }
    f.publish("secret.prompt.done", json!({"prompt":A,"dismissed":true}))
        .await;
    // The store still hasn't answered the comparison. Its prompt event must
    // reach the client before the comparison's own two-second limit.
    timeout(Duration::from_secs(1), completed_once(&mut signals))
        .await
        .unwrap();
    f.answer(&held, json!({"unlocked":[A],"locked":[]})).await;
    let merged = f.request("secret.search").await;
    f.answer(&merged, json!({"unlocked":[A],"locked":[]})).await;
    assert!(
        timeout(Duration::from_millis(250), f.requests.recv())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn blocked_comparison_leaves_prompt_deadlines_and_departures_live() {
    let Some(mut f) = Fixture::with_loop(true).await else {
        return;
    };
    f.start_with_item().await;
    let departing = zbus::connection::Builder::address(f.address.as_str())
        .unwrap()
        .build()
        .await
        .unwrap();
    for (client, id) in [(f.client.clone(), A), (departing.clone(), B)] {
        let call = tokio::spawn(unlock(proxy(&client, ROOT.to_owned(), SERVICE).await));
        let cmd = f.request("secret.unlock").await;
        f.answer(&cmd, json!({"prompt":id})).await;
        assert_eq!(call.await.unwrap().unwrap(), prompt_path(id));
    }

    let prompt = proxy(&f.client, prompt_path(A).to_string(), PROMPT).await;
    let mut signals = prompt.receive_signal("Completed").await.unwrap();
    f.publish("secret.props.changed", json!({"generation":1}))
        .await;
    let held = f.request("secret.search").await;
    f.face
        .objects
        .lock()
        .await
        .prompts
        .get_mut(A)
        .unwrap()
        .deadline = Instant::now();
    departing.close().await.unwrap();
    timeout(Duration::from_secs(1), async {
        let mut cancelled = BTreeSet::new();
        for _ in 0..2 {
            let cmd = f.request("secret.prompt.cancel").await;
            cancelled.insert(
                serde_json::from_str::<Value>(&cmd.body).unwrap()["prompt"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            );
            f.answer(&cmd, json!({})).await;
        }
        assert_eq!(cancelled, BTreeSet::from([A.to_owned(), B.to_owned()]));
        completed_once(&mut signals).await;
    })
    .await
    .unwrap();
    f.answer(&held, json!({"unlocked":[A],"locked":[]})).await;
}

#[tokio::test]
async fn a_delivery_gap_cancels_the_pending_prompt_and_signals_item_changed_on_both_aliases() {
    let Some(mut f) = Fixture::with_loop(true).await else {
        return;
    };
    f.start_with_item().await;
    let login = proxy(&f.client, LOGIN.to_owned(), COLLECTION).await;
    let default = proxy(&f.client, DEFAULT.to_owned(), COLLECTION).await;
    let mut left = login.receive_signal("ItemChanged").await.unwrap();
    let mut right = default.receive_signal("ItemChanged").await.unwrap();
    let unlock = tokio::spawn(unlock(f.service().await));
    let cmd = f.request("secret.unlock").await;
    f.answer(&cmd, json!({"prompt":A})).await;
    let prompt = unlock.await.unwrap().unwrap();
    let proxy = proxy(&f.client, prompt.to_string(), PROMPT).await;
    let mut signals = proxy.receive_signal("Completed").await.unwrap();
    let (entered, release) = f.pause("event dispatch");
    f.publish("secret.changed", json!({"kind":"changed","ids":[]}))
        .await;
    reached(entered).await;
    // The verified Bus receive lane overflows while its consumer is paused.
    for _ in 0..160 {
        f.publish("secret.changed", json!({"kind":"changed","ids":[]}))
            .await;
    }
    release.send(false).unwrap();
    loop {
        let cmd = timeout(Duration::from_secs(4), f.requests.recv())
            .await
            .unwrap()
            .unwrap();
        if cmd.command == "secret.prompt.cancel" {
            f.answer(&cmd, json!({})).await;
            break;
        }
        assert_eq!(cmd.command, "secret.search");
        f.answer(&cmd, json!({"unlocked":[A],"locked":[]})).await;
    }
    f.publish("secret.prompt.done", json!({"prompt":A,"dismissed":true}))
        .await;
    completed_once(&mut signals).await;
    for stream in [&mut left, &mut right] {
        let event = item_event(stream, "ItemChanged", A);
        tokio::pin!(event);
        loop {
            tokio::select! {
                () = &mut event => break,
                cmd = f.request("secret.search") => {
                    f.answer(&cmd, json!({"unlocked":[A],"locked":[]})).await;
                }
            }
        }
    }
}
