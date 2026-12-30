// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The only transport. One owner serialises mutations. Publishing and reply
//! backpressure never hold up a search behind an interactive unlock.
use crate::{
    Store,
    access::{Caller, Identity},
    service::{COMMANDS, Service, wipe},
};
use anyhow::Context;
use bus::{BoundedDeliveryEvent, ConnState, SupervisedClient, native_client::BrokerUnit};
use paths::Root;
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::mpsc,
    time::timeout,
};
use zeroize::{Zeroize, Zeroizing};

const TIMEOUT: Duration = Duration::from_secs(2);

pub(crate) fn broker_unit_requirement<T>(
    required: bool,
    detect: impl FnOnce() -> std::io::Result<Option<T>>,
) -> anyhow::Result<Option<T>> {
    if !required {
        return Ok(None);
    }
    let unit = detect()
        .context("--require-broker-unit cannot read the caller's cgroup v2 membership")?
        .context(
            "--require-broker-unit needs an instanced system service in the caller's cgroup v2 path",
        )?;
    Ok(Some(unit))
}

pub fn run(require_broker_unit: bool) -> anyhow::Result<()> {
    let unit = broker_unit_requirement(require_broker_unit, BrokerUnit::for_current_instance)
        .inspect_err(|error| eprintln!("secret: {error:#}"))?;
    let binding = unit.is_some();
    if !binding {
        eprintln!("secret: broker system unit is not checked (use --require-broker-unit)");
    }
    let mut options =
        bus::client_helpers::unix_connect_options(bus::client_helpers::resolve_broker_account()?)?;
    options.allow_unverified_tcp_fallback = false;
    if let Some(unit) = unit {
        options.require_broker_unit(unit);
    }
    let var = paths::root(Root::Var);
    let etc = paths::root(Root::Etc);
    std::fs::create_dir_all(&var)?;
    std::fs::create_dir_all(&etc)?;
    let dir = var.join("secret");
    let store = Store::load(dir, etc.join("secret-key"))
        .map_err(|_| anyhow::anyhow!("private store unavailable"))?;
    let mut service = Service::new(store);
    service.broker_unit_binding = binding;
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(async {
            let client = SupervisedClient::connect_options(
                "secret",
                &bus::client_helpers::resolve_noded_url(),
            )
            .verified_unix(options)
            .bounded_incoming_rpc(32)
            .fatal_on_registration_rejection(true)
            .with_commands(
                COMMANDS
                    .iter()
                    .map(|(verb, read)| bus::CommandDescriptor::new(verb, &[], verb, *read))
                    .collect(),
            )
            .start();
            serve(service, Arc::new(client)).await
        })
}
type Event = (String, serde_json::Value);

#[derive(Default)]
struct Outbox {
    props: Option<Event>,
}
impl Outbox {
    fn drain(&mut self, service: &mut Service, tx: &mpsc::Sender<Event>) {
        for event in service.events.drain(..) {
            let snapshot = event.0 == "secret.props.changed";
            if snapshot {
                self.props = None;
            }
            if let Err(mpsc::error::TrySendError::Full(event)) = tx.try_send(event)
                && snapshot
            {
                self.props = Some(event);
            }
        }
    }
    fn flush(&mut self, permit: mpsc::Permit<'_, Event>) {
        if let Some(event) = self.props.take() {
            permit.send(event);
        }
    }
}

// A watch can coalesce a whole disconnect/reconnect into one Connected
// notification. Compare generations too. No new commands are processed
// offline, so the retained dismissals are bounded by the prompt limit.
fn connection(service: &mut Service, generation: &mut u64, next: u64, state: ConnState) -> bool {
    if state != ConnState::Connected || next != *generation {
        service.expire(None);
    }
    *generation = next;
    state == ConnState::Connected
}

async fn publish(client: Arc<SupervisedClient>, mut rx: mpsc::Receiver<Event>) {
    while let Some((topic, body)) = rx.recv().await {
        let inner = bus::wire::BusMessage::new()
            .with_header("command", &topic)
            .with_body(&body.to_string());
        let headers = BTreeMap::from([("name".into(), topic)]);
        let _ = timeout(
            TIMEOUT,
            client.call_with_headers("noded", "topic.publish", &headers, &inner.to_wire()),
        )
        .await;
    }
}
pub async fn serve(service: Service, client: Arc<SupervisedClient>) -> anyhow::Result<()> {
    let (tx, rx) = mpsc::channel(256);
    let publisher = tokio::spawn(publish(client.clone(), rx));
    let result = serve_with(service, client, tx).await;
    let _ = timeout(TIMEOUT, publisher).await;
    result
}

pub(crate) async fn serve_with(
    mut service: Service,
    client: Arc<SupervisedClient>,
    tx: mpsc::Sender<Event>,
) -> anyhow::Result<()> {
    let mut incoming = client
        .deliveries_bounded()
        .ok_or_else(|| anyhow::anyhow!("no delivery stream"))?;
    let mut state = client.subscribe_state();
    let mut generation = client.connection_generation();
    let mut online = *state.borrow() == ConnState::Connected;
    let mut outbox = Outbox::default();
    let mut stop = signal(SignalKind::terminate())?;
    if *state.borrow() == ConnState::Fatal {
        anyhow::bail!("registration failed")
    }
    let mut replies = tokio::task::JoinSet::new();
    loop {
        let deadline = service.deadline();
        tokio::select! {
            biased;
            _ = stop.recv() => break,
            changed = state.changed() => {
                if changed.is_err() { break }
                let current = *state.borrow_and_update();
                if current == ConnState::Fatal {
                    anyhow::bail!("registration failed")
                }
                if current == ConnState::ShuttingDown { break }
                online = connection(&mut service, &mut generation, client.connection_generation(),current);
            }
            permit = tx.reserve(), if online && outbox.props.is_some() => outbox.flush(permit?),
            _ = async {
                match deadline {
                    Some(t) => tokio::time::sleep_until(t.into()).await,
                    None => std::future::pending().await,
                }
            } => {
                service.expire(Some(Instant::now()));
            }
            Some(_) = replies.join_next(), if !replies.is_empty() => {}
            event = incoming.recv(), if online && replies.len() < 32 => match event {
                None => break,
                Some(BoundedDeliveryEvent::Overflow { .. }) => continue,
                Some(BoundedDeliveryEvent::Command(delivery)) => {
                    let principal = delivery.principal().map(Identity::from);
                    let mut cmd = delivery.into_command();
                    if cmd.is_topic_delivery() || cmd.generation != generation {
                        wipe(&mut cmd.args);
                        cmd.body.zeroize();
                        continue
                    }
                    let caller = Caller {
                        origin: cmd.header("broker_origin"),
                        from: &cmd.from,
                        principal,
                    };
                    let mut body = if cmd.body.is_empty() {
                        serde_json::json!({})
                    } else {
                        serde_json::from_str(&cmd.body).unwrap_or_default()
                    };
                    let (rc, mut value) = service.handle(&caller, &cmd.command, &body);
                    wipe(&mut body);
                    wipe(&mut cmd.args);
                    cmd.body.zeroize();
                    let reply = Zeroizing::new(value.to_string());
                    wipe(&mut value);
                    if service.store.fatal() {
                        service.store.lock();
                        service.expire(None);
                        outbox.drain(&mut service, &tx);
                        let _ = timeout(TIMEOUT, client.respond(&cmd, rc, &reply)).await;
                        anyhow::bail!("storage durability failure");
                    }
                    let client = client.clone();
                    replies.spawn(async move {
                        let _ = timeout(TIMEOUT, client.respond(&cmd, rc, &reply)).await;
                    });
                }
            }
        }
        if online {
            outbox.drain(&mut service, &tx);
        }
    }
    service.store.lock();
    service.expire(None);
    outbox.drain(&mut service, &tx);
    Ok(())
}
