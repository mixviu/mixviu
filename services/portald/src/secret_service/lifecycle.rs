// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::{*, interfaces::{Collection, Properties, Service, SessionObject, changed}};
use bus::{BoundedDeliveryEvent, ConnState};
use futures_util::StreamExt;
use tokio::{signal::unix::{SignalKind, signal}, time::{Instant, MissedTickBehavior}};
use zbus::fdo::{DBusProxy, RequestNameFlags, RequestNameReply};

const STATUS: &str = "portald-secrets.status";
const CHANGE: &str = "secret.changed";
const PROPS: &str = "secret.props.changed";
const DONE: &str = "secret.prompt.done";
const REGISTRATION: &str = "noded.props.changed";

fn connect() -> anyhow::Result<SupervisedClient> {
    use bus::client_helpers::{resolve_broker_account, resolve_noded_url, unix_connect_options};
    let mut options = unix_connect_options(resolve_broker_account()?)?;
    options.allow_unverified_tcp_fallback = false;
    Ok(SupervisedClient::connect_options("portald-secrets", &resolve_noded_url())
        .verified_unix(options)
        .bounded_incoming_rpc(64)
        .fatal_on_registration_rejection(true)
        .with_commands(vec![bus::CommandDescriptor::new(STATUS, &[], "Secret Service status", true)])
        .start())
}

#[derive(Default)]
struct Status {
    registration: Option<String>,
    snapshot: Option<(String, u64)>,
    conflict: bool,
}

async fn refresh(
    face: &Arc<Face>, conn: &Connection, who: &str, status: &mut Status, force: bool,
) -> Result<()> {
    let (rc, reply) = face.broker("noded", "noded.list", "").await?;
    if rc != 0 {
        return Err(Error::unavailable());
    }
    let registration = reply.0.as_array().and_then(|services| services.iter().find(|s| s["name"] == "secret"))
        .and_then(|s| s["meta"]["noded.registration_id"].as_str()).map(str::to_owned);
    if registration != status.registration {
        face.objects.lock().await.dismiss_where(face, conn, |_| true, false).await;
        status.snapshot = None;
        status.registration = registration;
    }
    if status.registration.is_none() {
        return Err(Error::unavailable());
    }
    let props = face.store(who, "secret.props.get", json!({})).await?;
    let state = props.0["state"].as_str().ok_or_else(Error::unavailable)?;
    let generation = props.0["generation"].as_u64().ok_or_else(Error::unavailable)?;
    let next = (state.to_owned(), generation);
    if force || status.snapshot.as_ref() != Some(&next) {
        if matches!(state, "absent" | "locked" | "unlocked") {
            face.objects.lock().await.reconcile(face, conn, who).await?;
        }
        if face.owned.load(Ordering::Acquire) {
            collection_changed(conn).await?;
        }
        status.snapshot = Some(next);
    }
    Ok(())
}

async fn collection_changed(conn: &Connection) -> Result<()> {
    conn.emit_signal(None::<&str>, ROOT, SERVICE, "CollectionChanged", &(path(LOGIN),))
        .await.map_err(internal)?;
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
    let mut objects = face.objects.lock().await;
    for id in ids(&body["ids"])? {
        objects.add_item(face, conn, &id).await?;
        let p = item_path(&id);
        for collection in [LOGIN, DEFAULT] {
            conn.emit_signal(None::<&str>, collection, COLLECTION, signal, &(&p,))
                .await.map_err(internal)?;
        }
        if delete {
            objects.remove_item(conn, &id).await?;
        } else if signal == "ItemChanged" {
            changed(conn, p.as_str(), ITEM, &["Label", "Attributes", "Modified"]).await?;
        }
    }
    Ok(())
}

async fn prompt_done(face: &Arc<Face>, conn: &Connection, body: &Value) -> Result<()> {
    let id = body["prompt"].as_str().filter(|id| valid_id(id)).ok_or_else(Error::unavailable)?;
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
    objects.complete(conn, id, dismissed, paths).await
}

async fn take_name(face: &Face, conn: &Connection, status: &mut Status) -> anyhow::Result<()> {
    if face.owned.load(Ordering::Acquire) {
        return Ok(());
    }
    match conn.request_name_with_flags(NAME, RequestNameFlags::DoNotQueue.into()).await {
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
                let _ = face.broker("notify", "notify.send", &note.to_string()).await;
            }
        }
        _ => anyhow::bail!("could not request the Secret Service name"),
    }
    Ok(())
}

pub(super) async fn run(override_binding: bool) -> anyhow::Result<()> {
    let address = crate::env::session_address()?;
    let face = Arc::new(Face {
        bus: connect()?,
        verified: AtomicU64::new(0),
        owned: AtomicBool::new(false),
        objects: Mutex::default(),
    });
    let mut events = face.bus.deliveries_bounded().ok_or_else(|| anyhow::anyhow!("missing Bus delivery stream"))?;
    let mut connection = face.bus.subscribe_state();
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let conn = zbus::connection::Builder::address(address.as_str())
        .map_err(|_| anyhow::anyhow!("invalid session bus address"))?.build().await
        .map_err(|_| anyhow::anyhow!("could not connect to the session bus"))?;
    let who = conn.unique_name().ok_or_else(|| anyhow::anyhow!("session bus supplied no unique name"))?.as_str();
    let dbus = DBusProxy::new(&conn).await?;
    let mut owners = dbus.receive_name_owner_changed().await?;
    interfaces::export(&conn, path(ROOT), Service(face.clone()), Properties::new(&face, SERVICE))
        .await.map_err(|_| anyhow::anyhow!("could not export Secret Service"))?;
    for p in [LOGIN, DEFAULT] {
        interfaces::export(&conn, path(p), Collection(face.clone()), Properties::new(&face, COLLECTION))
            .await.map_err(|_| anyhow::anyhow!("could not export the login collection"))?;
    }
    let mut status = Status::default();
    let mut tick = tokio::time::interval(Duration::from_secs(3));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let outcome = loop {
        let generation = face.bus.connection_generation();
        let verified = face.verified.load(Ordering::Acquire);
        let online = face.bus.state() == ConnState::Connected;
        if (!online || verified != generation) && verified != 0 {
            face.verified.store(0, Ordering::Release);
            face.objects.lock().await.dismiss_where(&face, &conn, |_| true, false).await;
            status.snapshot = None;
            status.registration = None;
        }
        if face.bus.state() == ConnState::Fatal {
            break Err(anyhow::anyhow!("portald-secrets Bus registration was refused"));
        }
        if online && face.verified.load(Ordering::Acquire) == 0 {
            if let Ok((0, info)) = face.broker("noded", "noded.info", "").await {
                if !override_binding && info.0["meta"]["unit_name_binding"].as_bool() != Some(true) {
                    break Err(anyhow::anyhow!("noded does not bind service names to system units"));
                }
                let mut subscribed = true;
                for topic in [CHANGE, PROPS, DONE, REGISTRATION] {
                    if !matches!(tokio::time::timeout(TIMEOUT, face.bus.subscribe_topic(topic)).await, Ok(Ok(()))) {
                        subscribed = false;
                        break;
                    }
                }
                if subscribed && generation == face.bus.connection_generation() {
                    face.verified.store(generation, Ordering::Release);
                    tick.reset_immediately();
                }
            }
        }
        let deadline = face.objects.lock().await.prompts.values().map(|p| p.deadline).min();
        tokio::select! {
            biased;
            _ = term.recv() => break Ok(()),
            _ = interrupt.recv() => break Ok(()),
            _ = conn.closed() => break Err(anyhow::anyhow!("the session bus closed")),
            state = connection.changed() => {
                if state.is_err() { break Err(anyhow::anyhow!("the Bus supervisor closed")) }
            }
            owner = owners.next() => {
                let Some(owner) = owner else { break Err(anyhow::anyhow!("the session bus owner stream closed")) };
                if let Ok(args) = owner.args() {
                    let name = args.name().as_str();
                    if name == NAME && args.new_owner().as_ref().is_none() {
                        tick.reset_immediately();
                    }
                    if name.starts_with(':') && args.new_owner().as_ref().is_none() {
                        let mut objects = face.objects.lock().await;
                        let sessions: Vec<_> = objects.sessions.iter().filter(|(_, s)| s.owner == name)
                            .map(|(path, _)| path.clone()).collect();
                        for path in sessions {
                            objects.sessions.remove(&path);
                            let _ = conn.object_server().remove::<SessionObject, _>(&path).await;
                        }
                        objects.dismiss_where(&face, &conn, |p| p.owner == name, true).await;
                    }
                }
            }
            _ = async {
                match deadline {
                    Some(t) => tokio::time::sleep_until(t).await,
                    None => std::future::pending().await,
                }
            } => {
                face.objects.lock().await.dismiss_where(&face, &conn, |p| p.deadline <= Instant::now(), true).await;
            }
            event = events.recv() => {
                let Some(event) = event else { break Err(anyhow::anyhow!("the Bus delivery stream closed")) };
                let BoundedDeliveryEvent::Command(delivery) = event else {
                    status.snapshot = None;
                    tick.reset_immediately();
                    continue;
                };
                let cmd = delivery.into_command();
                if cmd.generation != face.verified.load(Ordering::Acquire) { continue; }
                if !cmd.is_topic_delivery() && cmd.command == STATUS {
                    let reply = json!({
                        "name_owned":face.owned.load(Ordering::Acquire),
                        "name_conflict":status.conflict,
                        "allow_unbound_test_broker":override_binding,
                        "store_registered":status.registration.is_some(),
                    });
                    let _ = tokio::time::timeout(TIMEOUT, face.bus.respond(&cmd, 0, &reply.to_string())).await;
                } else if cmd.header("broker_origin") == Some("local") {
                    match (cmd.header("broker_service"), cmd.topic()) {
                        (Some("noded"), Some(REGISTRATION)) => tick.reset_immediately(),
                        (Some("secret"), Some(topic)) if topic == PROPS || cmd.header("gap") == Some("true") => {
                            tick.reset_immediately();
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
                if face.verified.load(Ordering::Acquire) != 0
                    && refresh(&face, &conn, who, &mut status, false).await.is_ok()
                    && let Err(error) = take_name(&face, &conn, &mut status).await
                {
                    break Err(error);
                }
            }
        }
    };
    face.owned.store(false, Ordering::Release);
    face.objects.lock().await.dismiss_where(&face, &conn, |_| true, true).await;
    face.objects.lock().await.sessions.clear();
    face.bus.close().await;
    outcome
}
