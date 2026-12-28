// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::{
    interfaces::{Collection, Properties, Service, SessionObject, changed},
    *,
};
use bus::native_client::{Delivery, UnixConnectOptions, UnixConnectOutcome};
use futures_util::StreamExt;
use tokio::{
    signal::unix::{SignalKind, signal},
    time::{Instant, MissedTickBehavior},
};
use zbus::fdo::{DBusProxy, RequestNameFlags, RequestNameReply};

const STATUS: &str = "portald-secrets.status";
const CHANGE: &str = "secret.changed";
const PROPS: &str = "secret.props.changed";
const DONE: &str = "secret.prompt.done";
const REGISTRATION: &str = "noded.props.changed";

fn connect_options(unit: Option<BrokerUnit>) -> anyhow::Result<(UnixConnectOptions, String)> {
    use bus::client_helpers::{resolve_broker_account, resolve_noded_url, unix_connect_options};
    let mut options = unix_connect_options(resolve_broker_account()?)?;
    options.allow_unverified_tcp_fallback = false;
    if let Some(unit) = unit {
        options.require_broker_unit(unit);
    }
    options.incoming_capacity = Some(64);
    Ok((options, resolve_noded_url()))
}

async fn connect(
    options: &UnixConnectOptions,
    url: &str,
    override_binding: bool,
) -> anyhow::Result<Option<Arc<VerifiedConnection>>> {
    let attempt = NodedClient::connect_unix("portald-secrets", url, options, None);
    let Ok(Ok(UnixConnectOutcome::VerifiedUnix(link))) =
        tokio::time::timeout(TIMEOUT, attempt).await
    else {
        return Ok(None);
    };
    let client = link.client();
    let info = rpc(client, "noded", "noded.info", &BTreeMap::new(), "").await;
    let Ok((0, info)) = info else {
        client.close().await;
        return Ok(None);
    };
    if !override_binding && info.0["meta"]["unit_name_binding"].as_bool() != Some(true) {
        client.close().await;
        anyhow::bail!("noded does not bind service names to system units");
    }
    client.set_commands(vec![bus::CommandDescriptor::new(
        STATUS,
        &[],
        "Secret Service status",
        true,
    )]);
    for topic in [CHANGE, PROPS, DONE, REGISTRATION] {
        let headers = BTreeMap::from([("name".into(), topic.into())]);
        // Successful topic subscriptions have empty response bodies.
        let subscribed = tokio::time::timeout(
            TIMEOUT,
            client.call_with_headers_raw_within("noded", "topic.subscribe", &headers, "", TIMEOUT),
        )
        .await;
        if !matches!(subscribed, Ok(Ok((0, _, _)))) {
            client.close().await;
            return Ok(None);
        }
    }
    Ok(Some(Arc::new(link)))
}

#[derive(Default)]
struct Status {
    registration: Option<String>,
    snapshot: Option<(String, u64)>,
    conflict: bool,
    queried: Option<Instant>,
}

async fn refresh(
    face: &Arc<Face>,
    conn: &Connection,
    who: &str,
    status: &mut Status,
    compare: bool,
) -> Result<()> {
    let (rc, reply) = face.broker("noded", "noded.list", "").await?;
    if rc != 0 {
        return Err(Error::unavailable());
    }
    let registration = reply
        .0
        .as_array()
        .and_then(|services| services.iter().find(|s| s["name"] == "secret"))
        .and_then(|s| s["meta"]["noded.registration_id"].as_str())
        .map(str::to_owned);
    if registration != status.registration {
        face.store_binding.store(false, Ordering::Release);
        // Disconnect and disappearance already settle the old prompts.
        // After that, the first registration observation may follow a new
        // Unlock on the replacement store.
        if status.registration.is_some() {
            let _order = face.prompt_order.lock().await;
            face.dismiss_where(conn, |_| true, false).await;
        }
        status.snapshot = None;
        status.queried = None;
        status.registration = registration;
    }
    if status.registration.is_none() {
        return Err(Error::unavailable());
    }
    if !compare
        && !*face.stalled.borrow()
        && status
            .queried
            .is_some_and(|t| t.elapsed() < Duration::from_secs(45))
    {
        return Ok(());
    }
    let props = face
        .store_direct(who, "secret.props.get", json!({}), true)
        .await?;
    let state = props.0["state"].as_str().ok_or_else(Error::unavailable)?;
    let generation = props.0["generation"]
        .as_u64()
        .ok_or_else(Error::unavailable)?;
    let next = (state.to_owned(), generation);
    if compare || status.snapshot.as_ref() != Some(&next) {
        if matches!(state, "absent" | "locked" | "unlocked") {
            let previous = face.objects.lock().await.items.clone();
            let (unlocked, locked) = face.search(who, json!({})).await?;
            face.objects
                .lock()
                .await
                .reconcile(
                    face,
                    conn,
                    &previous,
                    unlocked.into_iter().chain(locked).collect(),
                )
                .await?;
        }
        if face.owned.load(Ordering::Acquire) {
            collection_changed(conn).await?;
            if status
                .snapshot
                .as_ref()
                .is_none_or(|(old, last)| old != state || last.checked_add(1) != Some(generation))
            {
                let paths: Paths = face
                    .objects
                    .lock()
                    .await
                    .items
                    .iter()
                    .map(|id| item_path(id))
                    .collect();
                for path in paths {
                    changed(
                        conn,
                        path.as_str(),
                        ITEM,
                        &["Label", "Attributes", "Locked", "Created", "Modified"],
                    )
                    .await?;
                }
            }
        }
        status.snapshot = Some(next);
    }
    status.queried = Some(Instant::now());
    Ok(())
}

async fn collection_changed(conn: &Connection) -> Result<()> {
    conn.emit_signal(
        None::<&str>,
        ROOT,
        SERVICE,
        "CollectionChanged",
        &(path(LOGIN),),
    )
    .await
    .map_err(internal)?;
    for p in [LOGIN, DEFAULT] {
        changed(conn, p, COLLECTION, &["Items", "Locked"]).await?;
    }
    Ok(())
}

async fn item_changed(face: &Arc<Face>, conn: &Connection, body: &Value) -> Result<()> {
    let (signal, delete) = match body["kind"].as_str() {
        Some("created") => ("ItemCreated", false),
        Some("changed") => ("ItemChanged", false),
        Some("deleted") => ("ItemDeleted", true),
        _ => return Ok(()),
    };
    for id in ids(&body["ids"])? {
        face.objects.lock().await.add_item(face, conn, &id).await?;
        let p = item_path(&id);
        for collection in [LOGIN, DEFAULT] {
            conn.emit_signal(None::<&str>, collection, COLLECTION, signal, &(&p,))
                .await
                .map_err(internal)?;
        }
        if delete {
            face.objects.lock().await.remove_item(conn, &id).await?;
        } else if signal == "ItemChanged" {
            changed(conn, p.as_str(), ITEM, &["Label", "Attributes", "Modified"]).await?;
        }
    }
    Ok(())
}

async fn prompt_done(face: &Arc<Face>, conn: &Connection, body: &Value) -> Result<()> {
    let _order = face.prompt_order.lock().await;
    let id = body["prompt"]
        .as_str()
        .filter(|id| valid_id(id))
        .ok_or_else(Error::unavailable)?;
    let mut objects = face.objects.lock().await;
    if !objects.prompts.contains_key(id) {
        return Ok(());
    }
    let dismissed = body["dismissed"].as_bool().ok_or_else(Error::unavailable)?;
    let mut paths = Vec::new();
    if !dismissed {
        for item in ids(&body["unlocked"])? {
            objects.add_item(face, conn, &item).await?;
            paths.push(item_path(&item));
        }
    }
    let pending = objects.prompts.remove(id).ok_or_else(Error::missing)?;
    drop(objects);
    objects::Objects::complete(conn, id, pending, dismissed, paths).await
}

async fn take_name(face: &Face, conn: &Connection, status: &mut Status) -> anyhow::Result<()> {
    if face.owned.load(Ordering::Acquire) {
        return Ok(());
    }
    match conn
        .request_name_with_flags(NAME, RequestNameFlags::DoNotQueue.into())
        .await
    {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {
            face.owned.store(true, Ordering::Release);
            status.conflict = false;
        }
        Ok(RequestNameReply::Exists) | Err(zbus::Error::NameTaken) => {
            if !status.conflict {
                eprintln!("portald-secrets: another service owns {NAME}");
                status.conflict = true;
                let note = json!({
                    "summary":"Another application owns the password service",
                    "body":"Passwords supplied to the desktop password service go to that application.",
                    "source":"portald-secrets",
                    "urgency":"critical",
                });
                let _ = face
                    .broker("notify", "notify.send", &note.to_string())
                    .await;
            }
        }
        _ => anyhow::bail!("could not request the Secret Service name"),
    }
    Ok(())
}

pub(super) async fn run(unit: Option<BrokerUnit>) -> anyhow::Result<()> {
    let override_binding = unit.is_none();
    let address = crate::env::session_address()?;
    let (options, url) = connect_options(unit)?;
    let face = Arc::new(Face::new(!override_binding));
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let conn = zbus::connection::Builder::address(address.as_str())
        .map_err(|_| anyhow::anyhow!("invalid session bus address"))?
        .build()
        .await
        .map_err(|_| anyhow::anyhow!("could not connect to the session bus"))?;
    let who = conn
        .unique_name()
        .ok_or_else(|| anyhow::anyhow!("session bus supplied no unique name"))?
        .as_str();
    let dbus = DBusProxy::new(&conn).await?;
    let mut owners = dbus.receive_name_owner_changed().await?;
    interfaces::export(
        &conn,
        path(ROOT),
        Service(face.clone()),
        Properties::new(&face, SERVICE),
    )
    .await
    .map_err(|_| anyhow::anyhow!("could not export Secret Service"))?;
    for p in [LOGIN, DEFAULT] {
        interfaces::export(
            &conn,
            path(p),
            Collection(face.clone()),
            Properties::new(&face, COLLECTION),
        )
        .await
        .map_err(|_| anyhow::anyhow!("could not export the login collection"))?;
    }
    let mut status = Status::default();
    let mut link: Option<Arc<VerifiedConnection>> = None;
    let mut tick = tokio::time::interval(Duration::from_secs(3));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let outcome = loop {
        let deadline = face
            .objects
            .lock()
            .await
            .prompts
            .values()
            .map(|p| p.deadline)
            .min();
        tokio::select! {
            biased;
            _ = term.recv() => break Ok(()),
            _ = interrupt.recv() => break Ok(()),
            _ = conn.closed() => break Err(anyhow::anyhow!("the session bus closed")),
            owner = owners.next() => {
                let Some(owner) = owner else { break Err(anyhow::anyhow!("the session bus owner stream closed")) };
                if let Ok(args) = owner.args() {
                    let name = args.name().as_str();
                    if name == NAME && args.new_owner().as_ref().is_none() {
                        tick.reset_immediately();
                    }
                    if name.starts_with(':') && args.new_owner().as_ref().is_none() {
                        let mut objects = face.objects.lock().await;
                        objects.owner_left(name);
                        let sessions: Vec<_> = objects.sessions.iter().filter(|(_, s)| s.owner == name)
                            .map(|(path, _)| path.clone()).collect();
                        for path in &sessions {
                            objects.sessions.remove(path);
                        }
                        drop(objects);
                        for path in sessions {
                            let _ = conn.object_server().remove::<SessionObject, _>(&path).await;
                        }
                        face.dismiss_where(&conn, |p| p.owner == name, true).await;
                    }
                }
            }
            _ = async {
                match deadline {
                    Some(t) => tokio::time::sleep_until(t).await,
                    None => std::future::pending().await,
                }
            } => {
                face.dismiss_where(&conn, |p| p.deadline <= Instant::now(), true).await;
            }
            event = async {
                match &link {
                    Some(link) => link.recv_shared().await,
                    None => std::future::pending().await,
                }
            } => {
                let Some(event) = event else {
                    *face.bus.write().await = None;
                    face.store_binding.store(false, Ordering::Release);
                    if let Some(old) = link.take() {
                        old.client().close().await;
                    }
                    let _order = face.prompt_order.lock().await;
                    face.dismiss_where(&conn, |_| true, false).await;
                    status.snapshot = None;
                    status.queried = None;
                    status.registration = None;
                    tick.reset_immediately();
                    continue;
                };
                let cmd = event.command();
                let client = link.as_ref().expect("receive requires a connection").client();
                match event.delivery() {
                    Delivery::Gap => {
                        let _order = face.prompt_order.lock().await;
                        face.dismiss_where(&conn, |_| true, true).await;
                        status.snapshot = None;
                        status.queried = None;
                        tick.reset_immediately();
                        continue;
                    }
                    Delivery::Refuse => {
                        let _ = tokio::time::timeout(TIMEOUT, client.respond(cmd, 10, r#"{"error":"busy"}"#)).await;
                        continue;
                    }
                    Delivery::Command => {}
                }
                if !cmd.is_topic_delivery() && cmd.command == STATUS {
                    let reply = json!({
                        "name_owned":face.owned.load(Ordering::Acquire),
                        "name_conflict":status.conflict,
                        "allow_unbound_test_broker":override_binding,
                        "store_registered":status.registration.is_some(),
                        "broker_unit_binding":!override_binding,
                        "store_broker_unit_binding":face.store_binding.load(Ordering::Acquire),
                        "store_timed_out":*face.stalled.borrow(),
                    });
                    let _ = tokio::time::timeout(TIMEOUT, client.respond(cmd, 0, &reply.to_string())).await;
                } else if cmd.header("broker_origin") == Some("local") {
                    match (cmd.header("broker_service"), cmd.topic()) {
                        (_, Some(_)) if cmd.header("gap") == Some("true") => {
                            let _order = face.prompt_order.lock().await;
                            face.dismiss_where(&conn, |_| true, true).await;
                            status.snapshot = None;
                            status.queried = None;
                            tick.reset_immediately();
                        }
                        (Some("noded"), Some(REGISTRATION)) => tick.reset_immediately(),
                        (Some("secret"), Some(PROPS)) => {
                            status.queried = None;
                            let _ = refresh(&face, &conn, who, &mut status, true).await;
                            if status.conflict { tick.reset_immediately(); }
                        }
                        (Some("secret"), Some(topic)) => {
                            if let Ok(body) = serde_json::from_str::<Value>(&cmd.body) {
                                match topic {
                                    CHANGE if face.owned.load(Ordering::Acquire) => { let _ = item_changed(&face, &conn, &body).await; }
                                    DONE => { let _ = prompt_done(&face, &conn, &body).await; }
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ = tick.tick() => {
                if link.is_none() {
                    match connect(&options, &url, override_binding).await {
                        Ok(new) => {
                            *face.bus.write().await = new.clone();
                            link = new;
                        }
                        Err(error) => break Err(error),
                    }
                }
                if link.is_some()
                    && refresh(&face, &conn, who, &mut status, !face.owned.load(Ordering::Acquire)).await.is_ok()
                    && let Err(error) = take_name(&face, &conn, &mut status).await
                {
                    break Err(error);
                }
            }
        }
    };
    face.owned.store(false, Ordering::Release);
    let _order = face.prompt_order.lock().await;
    face.dismiss_where(&conn, |_| true, true).await;
    face.objects.lock().await.sessions.clear();
    if let Some(link) = face.bus.write().await.take() {
        link.client().close().await;
    }
    outcome
}
