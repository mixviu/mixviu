// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::{
    interfaces::{Collection, Properties, Service, SessionObject, changed},
    objects::{Done, item_signal},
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
/// How long a settled face trusts the notices before it looks for itself.
const REST: Duration = Duration::from_secs(45);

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

pub(super) async fn connect(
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

#[derive(Clone, Default)]
struct Status {
    registration: Option<String>,
    snapshot: Option<(String, u64)>,
    queried: Option<Instant>,
}

impl Status {
    /// The last pass finished, and recently enough to wait for a notice.
    fn resting(&self) -> bool {
        self.queried.is_some_and(|at| at.elapsed() < REST)
    }
}

/// noded reports every property on one topic, its own traffic level included.
/// Only the registry matters here. A body that can not be read counts.
fn registry_changed(body: &str) -> bool {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|body| {
            body["path"]
                .as_str()
                .map(|path| path.starts_with("services."))
        })
        .unwrap_or(true)
}

#[derive(Default)]
struct Conflicts {
    current: Option<String>,
    epoch: u64,
    notices: HashMap<String, Notice>,
    withdrawals: BTreeMap<u64, Option<Instant>>,
}

#[derive(Default)]
struct Notice {
    attempted: Option<Instant>,
    delivered: bool,
    id: Option<u64>,
}

enum NoticeRequest {
    Send { owner: String, epoch: u64 },
    Close(u64),
}

enum NoticeReply {
    Sent { owner: String, epoch: u64, id: u64 },
    Closed(u64),
}

impl Conflicts {
    fn observe(&mut self, owner: Option<&str>) {
        if self.current.as_deref() == owner {
            return;
        }
        if let Some(old) = &self.current
            && let Some(notice) = self.notices.get_mut(old)
        {
            notice.delivered = false;
            if let Some(id) = notice.id.take() {
                self.withdrawals.entry(id).or_default();
            }
        }
        self.current = owner.map(str::to_owned);
        self.epoch = self.epoch.wrapping_add(1);
    }

    fn due(&mut self, now: Instant) -> Option<NoticeRequest> {
        let ready = |attempted: Option<Instant>| {
            attempted.is_none_or(|then| now - then >= Duration::from_secs(60))
        };
        for (&id, attempted) in &mut self.withdrawals {
            if ready(*attempted) {
                *attempted = Some(now);
                return Some(NoticeRequest::Close(id));
            }
        }
        let owner = self.current.as_ref()?;
        let notice = self.notices.entry(owner.clone()).or_default();
        if notice.delivered || !ready(notice.attempted) {
            return None;
        }
        if notice.attempted.is_none() {
            eprintln!("portald-secrets: another service owns {NAME}");
        }
        notice.attempted = Some(now);
        Some(NoticeRequest::Send {
            owner: owner.clone(),
            epoch: self.epoch,
        })
    }

    fn delivered(&mut self, owner: &str, epoch: u64, id: u64) {
        if self.epoch == epoch
            && let Some(notice) = self.notices.get_mut(owner)
        {
            notice.delivered = true;
            notice.id = Some(id);
            return;
        }
        // The conflict may have ended while notify.send was in flight.
        self.withdrawals.entry(id).or_default();
    }
}

enum Check {
    Connected(Option<Arc<VerifiedConnection>>),
    Refreshed(Status, u64, bool, bool, Result<bool>),
}

async fn refresh(
    face: &Arc<Face>,
    conn: &Connection,
    who: &str,
    status: &mut Status,
    compare: bool,
    invalidate: bool,
) -> Result<bool> {
    #[cfg(test)]
    face.checkpoint("pass").await;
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
            face.prompt_epoch.fetch_add(1, Ordering::AcqRel);
            dismiss(face, conn, |_, _| true, false).await;
        }
        status.snapshot = None;
        status.queried = None;
        status.registration = registration;
    }
    if status.registration.is_none() {
        return Err(Error::unavailable());
    }
    if !compare && !invalidate && !*face.stalled.borrow() && status.resting() {
        return Ok(status
            .snapshot
            .as_ref()
            .is_some_and(|(state, _)| readable(state)));
    }
    let props = face
        .store_direct(who, "secret.props.get", json!({}), true)
        .await?;
    let state = props.0["state"].as_str().ok_or_else(Error::unavailable)?;
    let generation = props.0["generation"]
        .as_u64()
        .ok_or_else(Error::unavailable)?;
    let next = (state.to_owned(), generation);
    let readable = readable(state);
    if compare || invalidate || status.snapshot.as_ref() != Some(&next) {
        if readable {
            let (revision, previous) = {
                let objects = face.objects.lock().await;
                (objects.item_revision, objects.items.clone())
            };
            let (unlocked, locked) = face.search(who, Json(json!({}))).await?;
            let mut objects = face.objects.lock().await;
            if revision != objects.item_revision {
                return Err(Error::unavailable());
            }
            objects
                .reconcile(
                    face,
                    conn,
                    &previous,
                    unlocked.into_iter().chain(locked).collect(),
                    face.owned.load(Ordering::Acquire),
                )
                .await?;
        }
        if face.owned.load(Ordering::Acquire) {
            collection_changed(conn).await?;
            if invalidate
                || status.snapshot.as_ref().is_none_or(|(old, last)| {
                    old != state || last.checked_add(1) != Some(generation)
                })
            {
                let objects = face.objects.lock().await;
                for id in &objects.items {
                    item_signal(conn, "ItemChanged", id).await?;
                    changed(
                        conn,
                        item_path(id).as_str(),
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
    Ok(readable)
}

fn readable(state: &str) -> bool {
    matches!(state, "absent" | "locked" | "unlocked")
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
    let kind = match body["kind"].as_str() {
        Some(kind @ ("created" | "changed" | "deleted")) => kind,
        _ => return Ok(()),
    };
    for id in ids(&body["ids"])? {
        let mut objects = face.objects.lock().await;
        objects.item_revision = objects.item_revision.wrapping_add(1);
        match kind {
            "created" => objects.announce_item(face, conn, &id).await?,
            "changed" => {
                objects.announce_item(face, conn, &id).await?;
                item_signal(conn, "ItemChanged", &id).await?;
                changed(
                    conn,
                    item_path(&id).as_str(),
                    ITEM,
                    &["Label", "Attributes", "Modified"],
                )
                .await?;
            }
            _ => {
                objects.add_item(face, conn, &id).await?;
                item_signal(conn, "ItemDeleted", &id).await?;
                objects.remove_item(conn, &id).await?;
            }
        }
    }
    Ok(())
}

async fn prompt_done(face: &Arc<Face>, conn: &Connection, body: &Value) -> Result<()> {
    let id = body["prompt"]
        .as_str()
        .filter(|id| valid_id(id))
        .ok_or_else(Error::unavailable)?;
    let dismissed = body["dismissed"].as_bool().ok_or_else(Error::unavailable)?;
    let done = Done {
        dismissed,
        unlocked: if dismissed {
            Vec::new()
        } else {
            ids(&body["unlocked"])?
        },
    };
    let mut objects = face.objects.lock().await;
    if let Some(pending) = objects.prompts.remove(id) {
        let face_for_task = face.clone();
        let conn = conn.clone();
        let id = id.to_owned();
        face.finish_in_background(async move {
            face_for_task.settle_done(&conn, &id, pending, done).await
        });
    } else if let Some(early) = &mut objects.early
        && early.len() < 128
    {
        early.entry(id.to_owned()).or_insert(done);
    }
    Ok(())
}

async fn dismiss(
    face: &Arc<Face>,
    conn: &Connection,
    predicate: impl Fn(&str, &objects::Pending) -> bool,
    cancel: bool,
) {
    for (id, pending) in face.take_prompts(predicate).await {
        let face_for_task = face.clone();
        let conn = conn.clone();
        face.finish_in_background(async move {
            let _ = face_for_task
                .finish_prompt(&conn, &id, pending, true, Vec::new(), cancel)
                .await;
        });
    }
}

async fn take_name(
    face: &Face,
    conn: &Connection,
    conflicts: &mut Conflicts,
) -> anyhow::Result<()> {
    if face.owned.load(Ordering::Acquire) {
        return Ok(());
    }
    match conn
        .request_name_with_flags(NAME, RequestNameFlags::DoNotQueue.into())
        .await
    {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {
            face.owned.store(true, Ordering::Release);
            conflicts.observe(None);
        }
        Ok(RequestNameReply::Exists) | Err(zbus::Error::NameTaken) => {}
        _ => anyhow::bail!("could not request the Secret Service name"),
    }
    Ok(())
}

async fn notify_conflict(face: &Face) -> Option<u64> {
    let note = json!({
        "summary":"Another application owns the password service",
        "body":"Passwords supplied to the desktop password service go to that application.",
        "source":"portald-secrets",
        "urgency":"critical",
    });
    let (0, reply) = face
        .broker("notify", "notify.send", &note.to_string())
        .await
        .ok()?
    else {
        return None;
    };
    reply.0["id"].as_u64().filter(|id| *id != 0)
}

async fn close_conflict(face: &Face, id: u64) -> bool {
    let Ok((rc, reply)) = face
        .broker("notify", "notify.close", &json!({"id":id}).to_string())
        .await
    else {
        return false;
    };
    matches!(
        (rc, reply.0["error_code"].as_str()),
        (0, _) | (14, Some("NOT_FOUND")) | (15, Some("ALREADY_ANSWERED" | "EXPIRED"))
    )
}

#[test]
fn only_registry_notices_start_a_pass() {
    assert!(registry_changed(
        r#"{"path":"services.registered","old":["secret"],"new":["secret"]}"#
    ));
    assert!(!registry_changed(
        r#"{"path":"bus.activity","old":{"level":"idle"},"new":{"level":"low"}}"#
    ));
    for unreadable in ["", "{}", "not json", r#"{"path":7}"#] {
        assert!(registry_changed(unreadable));
    }
}

#[test]
fn a_failed_withdrawal_retries_after_a_minute() {
    let mut state = Conflicts::default();
    let now = Instant::now();
    state.observe(Some(":1.2"));
    let Some(NoticeRequest::Send { owner, epoch }) = state.due(now) else {
        panic!("expected a send");
    };
    state.delivered(&owner, epoch, 7);
    state.observe(None);
    assert!(matches!(state.due(now), Some(NoticeRequest::Close(7))));
    assert!(state.due(now + Duration::from_secs(59)).is_none());
    assert!(matches!(
        state.due(now + Duration::from_secs(60)),
        Some(NoticeRequest::Close(7))
    ));
}

pub(super) async fn run(unit: Option<BrokerUnit>) -> anyhow::Result<()> {
    let override_binding = unit.is_none();
    let address = crate::env::session_address()?;
    let (options, url) = connect_options(unit)?;
    let face = Arc::new(Face::new(!override_binding));
    let conn = zbus::connection::Builder::address(address.as_str())
        .map_err(|_| anyhow::anyhow!("invalid session bus address"))?
        .build()
        .await
        .map_err(|_| anyhow::anyhow!("could not connect to the session bus"))?;
    serve(face, conn, options, url, override_binding).await
}

pub(super) async fn serve(
    face: Arc<Face>,
    conn: Connection,
    options: UnixConnectOptions,
    url: String,
    override_binding: bool,
) -> anyhow::Result<()> {
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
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
    let mut checks = tokio::task::JoinSet::new();
    let mut notices = tokio::task::JoinSet::new();
    let mut conflicts = Conflicts::default();
    let mut owner_known = false;
    let mut query = false;
    let mut compare = false;
    let mut invalidate = false;
    let mut epoch = 0u64;
    let outcome = loop {
        #[cfg(test)]
        face.checkpoint("event dispatch").await;
        if link.is_some()
            && notices.is_empty()
            && let Some(request) = conflicts.due(Instant::now())
        {
            let face = face.clone();
            notices.spawn(async move {
                match request {
                    NoticeRequest::Send { owner, epoch } => notify_conflict(&face)
                        .await
                        .map(|id| NoticeReply::Sent { owner, epoch, id }),
                    NoticeRequest::Close(id) => close_conflict(&face, id)
                        .await
                        .then_some(NoticeReply::Closed(id)),
                }
            });
        }
        if query && checks.is_empty() {
            query = false;
            let face = face.clone();
            let conn = conn.clone();
            let mut snapshot = status.clone();
            let check_paths = std::mem::take(&mut compare) || !face.owned.load(Ordering::Acquire);
            let check_properties = std::mem::take(&mut invalidate);
            let checked_epoch = epoch;
            let (options, url) = (options.clone(), url.clone());
            let who = who.to_owned();
            let connected = link.is_some();
            checks.spawn(async move {
                if !connected {
                    return Ok(Check::Connected(
                        connect(&options, &url, override_binding).await?,
                    ));
                }
                let result = refresh(
                    &face,
                    &conn,
                    &who,
                    &mut snapshot,
                    check_paths,
                    check_properties,
                )
                .await;
                Ok(Check::Refreshed(
                    snapshot,
                    checked_epoch,
                    check_paths,
                    check_properties,
                    result,
                ))
            });
        }
        let deadline = face
            .objects
            .lock()
            .await
            .prompts
            .values()
            .map(|p| p.deadline)
            .min();
        tokio::select! {
            _ = term.recv() => break Ok(()),
            _ = interrupt.recv() => break Ok(()),
            _ = conn.closed() => break Err(anyhow::anyhow!("the session bus closed")),
            owner = owners.next() => {
                let Some(owner) = owner else { break Err(anyhow::anyhow!("the session bus owner stream closed")) };
                if let Ok(args) = owner.args() {
                    let name = args.name().as_str();
                    if name == NAME {
                        let new_owner = args.new_owner().as_ref().map(|name| name.as_str());
                        conflicts.observe(new_owner.filter(|name| *name != who && !face.owned.load(Ordering::Acquire)));
                        owner_known = true;
                        if new_owner.is_none() {
                            query = true;
                            compare = true;
                        }
                    }
                    if name.starts_with(':') && args.new_owner().as_ref().is_none() {
                        if conflicts.current.as_deref() == Some(name) {
                            conflicts.observe(None);
                        }
                        conflicts.notices.remove(name);
                        face.call_sender_left(name);
                        let mut objects = face.objects.lock().await;
                        objects.owner_left(name);
                        let sessions: Vec<_> = objects.sessions.extract_if(|_, s| s.owner == name).map(|(p, _)| p).collect();
                        drop(objects);
                        for path in sessions {
                            let _ = conn.object_server().remove::<SessionObject, _>(&path).await;
                        }
                        dismiss(&face, &conn, |_, p| p.owner == name, true).await;
                    }
                }
            }
            _ = async {
                match deadline {
                    Some(t) => tokio::time::sleep_until(t).await,
                    None => std::future::pending().await,
                }
            } => dismiss(&face, &conn, |_, p| p.deadline <= Instant::now(), true).await,
            _ = tick.tick() => {
                // The topics announce changes, so a settled face only rests.
                // Anything unsettled is tried again on every tick.
                query |= link.is_none()
                    || !face.owned.load(Ordering::Acquire)
                    || compare
                    || invalidate
                    || *face.stalled.borrow()
                    || !status.resting();
                if !owner_known {
                    match tokio::time::timeout(TIMEOUT, dbus.get_name_owner(NAME.try_into().expect("valid bus name"))).await {
                        Ok(Ok(owner)) => {
                            conflicts.observe((owner.as_str() != who).then(|| owner.as_str()));
                            owner_known = true;
                        }
                        Ok(Err(zbus::fdo::Error::NameHasNoOwner(_))) => owner_known = true,
                        _ => {}
                    }
                }
            },
            done = notices.join_next(), if !notices.is_empty() => {
                match done {
                    Some(Ok(Some(NoticeReply::Sent { owner, epoch, id }))) => {
                        conflicts.delivered(&owner, epoch, id);
                        #[cfg(test)]
                        face.checkpoint("conflict notice recorded").await;
                    }
                    Some(Ok(Some(NoticeReply::Closed(id)))) => { conflicts.withdrawals.remove(&id); }
                    _ => {}
                }
            },
            checked = checks.join_next(), if !checks.is_empty() => match checked.expect("active check").unwrap_or_else(|error| Err(error.into())) {
                Ok(Check::Connected(new)) => {
                    *face.bus.write().await = new.clone();
                    query |= new.is_some();
                    link = new;
                }
                Ok(Check::Refreshed(snapshot, checked_epoch, checked_paths, checked_properties, result)) => {
                    if checked_epoch != epoch {
                        face.store_binding.store(false, Ordering::Release);
                        continue;
                    }
                    status = snapshot;
                    match result {
                        Ok(readable) => {
                            let can_take = !compare && (readable || conflicts.current.is_none());
                            compare |= checked_paths && !readable;
                            invalidate |= checked_properties && !readable;
                            if can_take && let Err(error) = take_name(&face, &conn, &mut conflicts).await {
                                break Err(error);
                            }
                        }
                        Err(_) => {
                            status.queried = None;
                            compare |= checked_paths;
                            invalidate |= checked_properties;
                        }
                    }
                }
                Err(error) => break Err(error),
            },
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
                    epoch = epoch.wrapping_add(1);
                    face.prompt_epoch.fetch_add(1, Ordering::AcqRel);
                    dismiss(&face, &conn, |_, _| true, false).await;
                    status = Status::default();
                    query = true;
                    compare = true;
                    invalidate = true;
                    continue;
                };
                let cmd = event.command();
                let client = link.as_ref().expect("receive requires a connection").client();
                let delivery = event.delivery();
                let from_topic = cmd.is_topic_delivery() && cmd.header("broker_origin") == Some("local");
                if matches!(delivery, Delivery::Gap) || from_topic && cmd.header("gap") == Some("true") {
                    face.prompt_epoch.fetch_add(1, Ordering::AcqRel);
                    dismiss(&face, &conn, |_, _| true, true).await;
                    query = true;
                    compare = true;
                    invalidate = true;
                    continue;
                }
                if matches!(delivery, Delivery::Refuse) {
                    let _ = tokio::time::timeout(TIMEOUT, client.respond(cmd, 10, r#"{"error":"busy"}"#)).await;
                } else if !cmd.is_topic_delivery() && cmd.command == STATUS {
                    let reply = json!({
                        "name_owned":face.owned.load(Ordering::Acquire),
                        "name_conflict":conflicts.current.is_some(),
                        "allow_unbound_test_broker":override_binding,
                        "store_registered":status.registration.is_some(),
                        "broker_unit_binding":!override_binding,
                        "store_broker_unit_binding":face.store_binding.load(Ordering::Acquire),
                        "store_timed_out":*face.stalled.borrow(),
                    });
                    let _ = tokio::time::timeout(TIMEOUT, client.respond(cmd, 0, &reply.to_string())).await;
                } else if from_topic {
                    match (cmd.header("broker_service"), cmd.topic()) {
                        (Some("noded"), Some(REGISTRATION)) => query |= registry_changed(&cmd.body),
                        (Some("secret"), Some(PROPS)) => {
                            query = true;
                            compare = true;
                        }
                        (Some("secret"), Some(topic)) => {
                            if let Ok(body) = serde_json::from_str::<Value>(&cmd.body) {
                                match topic {
                                    CHANGE if face.owned.load(Ordering::Acquire) => {
                                        if item_changed(&face, &conn, &body).await.is_err() {
                                            query = true;
                                            compare = true;
                                            invalidate = true;
                                        }
                                    }
                                    DONE => { let _ = prompt_done(&face, &conn, &body).await; }
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    };
    face.owned.store(false, Ordering::Release);
    face.stopping.send_replace(true);
    while checks.join_next().await.is_some() {}
    face.drain_calls().await;
    face.dismiss_where(&conn, |_, _| true, true).await;
    face.drain_background().await;
    face.objects.lock().await.sessions.clear();
    if let Some(link) = face.bus.write().await.take() {
        link.client().close().await;
    }
    outcome
}
