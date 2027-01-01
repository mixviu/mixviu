// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Native chrome ownership on the existing compositor Bus connection.
use crate::port::{FireSender, PortIngress};
use bus::{IncomingCommand, SupervisedClient};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

static ENABLED: AtomicBool = AtomicBool::new(false);
static TARGETS: std::sync::Mutex<BTreeSet<String>> = std::sync::Mutex::new(BTreeSet::new());
/// The targets that arrived since the worker last looked. One that left and
/// returned in between leaves `TARGETS` as it was, so only this shows it. It
/// holds no name that is no target, however long the worker is busy. Lock
/// order: `TARGETS`, then this.
static ARRIVED: std::sync::Mutex<BTreeSet<String>> = std::sync::Mutex::new(BTreeSet::new());
static TARGETS_CHANGED: tokio::sync::Notify = tokio::sync::Notify::const_new();
/// A topic delivery found the worker's queue full and was dropped. The broker
/// did deliver it, so no gap marker follows: the worker has to look for itself.
static LOST: tokio::sync::Notify = tokio::sync::Notify::const_new();
/// Hand a topic delivery to the worker without waiting for it.
pub(crate) fn deliver(worker: &tokio::sync::mpsc::Sender<IncomingCommand>, event: IncomingCommand) {
    if let Err(tokio::sync::mpsc::error::TrySendError::Full(event)) = worker.try_send(event) {
        tracing::debug!(topic = ?event.topic(), "chrome worker busy; a delivery was dropped");
        LOST.notify_one();
    }
}
pub fn targets(targets: BTreeSet<String>) {
    let mut current = TARGETS.lock().unwrap();
    if *current != targets {
        let mut arrived = ARRIVED.lock().unwrap();
        arrived.retain(|name| targets.contains(name));
        arrived.extend(targets.difference(&current).cloned());
        *current = targets;
        TARGETS_CHANGED.notify_one();
    }
}
pub fn enable() {
    ENABLED.store(true, Ordering::Release);
}
pub(crate) fn enabled() -> bool {
    ENABLED.load(Ordering::Acquire)
}

pub fn install_emitters(fires: FireSender) {
    let notify = fires.clone();
    decor::title_bar::install_notifier(move || {
        notify.fire("notify", "notify.send", title_bar_tip())
    });
    let menu = fires.clone();
    decor::window::menu_emitter(move |service, viewport, side, x| {
        menu.fire(
            service,
            &format!("{service}.ui.menu.popup"),
            menu_args(viewport, side.name(), x),
        )
    });
    decor::window::action_emitter(move |service, viewport, command, caller| {
        fires.fire_for(
            service,
            &format!("{service}.execute"),
            action_args(viewport, command),
            caller,
        )
    });
}
/// Shown once in a session. It goes by itself, so that the tips of earlier
/// sessions do not pile up unread.
fn title_bar_tip() -> Value {
    json!({
        "summary": "Title bar hidden.",
        "body": "Super+right-click the window, or right-click its button in the bottom panel, to show it again.",
        "app": "viud",
        "timeout_ms": 600_000,
    })
}
fn menu_args(viewport: Option<&str>, side: &str, x: f32) -> Value {
    let mut args = json!({"side": side, "x": x});
    if let Some(viewport) = viewport {
        args["viewport"] = json!(viewport);
    }
    args
}
fn action_args(viewport: Option<&str>, command: &str) -> Value {
    let mut args = json!({"id": command});
    if let Some(viewport) = viewport {
        args["window"] = json!(viewport);
    }
    args
}

fn registration_identity(row: &Value) -> Option<String> {
    if let Some(id) = row["meta"]["noded.registration_id"].as_str() {
        return Some(id.to_owned());
    }
    let session = &row["native_session"];
    let identity: Vec<_> = [
        "broker_epoch",
        "record_id",
        "incarnation",
        "binding_generation",
    ]
    .iter()
    .map(|key| session[*key].clone())
    .collect();
    identity
        .iter()
        .all(|v| !v.is_null())
        .then(|| json!(identity).to_string())
}

/// The names of a `services.registered` list, or none when it is no list
/// of names.
fn roster(names: &Value) -> Option<BTreeSet<String>> {
    names
        .as_array()?
        .iter()
        .map(|name| name.as_str().map(str::to_owned))
        .collect()
}

pub struct Update {
    generation: u64,
    live: Arc<AtomicU64>,
    theme: Option<decor::appearance::Look>,
    agent_seat: Option<comp_model::agent_seat::Policy>,
    rules: Option<comp_model::rules::Rules>,
    screen_off: Option<Option<u64>>,
    focus_policy: Option<decor::window::FocusPolicy>,
    output_scales: Option<BTreeMap<String, u32>>,
    services: BTreeSet<String>,
    bars: BTreeMap<String, Value>,
}
impl Update {
    pub(crate) fn take_output_scales(&mut self) -> Option<BTreeMap<String, u32>> {
        (self.live.load(Ordering::Acquire) == self.generation).then_some(())?;
        self.output_scales.take()
    }

    pub(crate) fn screen_off(&self) -> Option<Option<u64>> {
        (self.live.load(Ordering::Acquire) == self.generation)
            .then_some(self.screen_off)
            .flatten()
    }
    pub(crate) fn look(&self) -> Option<&decor::appearance::Look> {
        (self.live.load(Ordering::Acquire) == self.generation).then_some(())?;
        self.theme.as_ref()
    }
    /// Runs only on the engine thread. Reconnect fences queued presentations.
    pub(crate) fn apply(self) -> bool {
        if self.live.load(Ordering::Acquire) != self.generation {
            return false;
        }
        let mut changed = self.theme.is_some();
        if let Some(policy) = self.focus_policy {
            decor::window::install_focus_policy(policy);
        }
        if let Some(policy) = self.agent_seat {
            changed |= comp_model::agent_seat::install(policy);
        }
        if let Some(rules) = self.rules {
            rules.install(|entry| tracing::warn!(%entry, "skipping windows.rules entry"));
        }
        if let Some(look) = self.theme {
            decor::window::install(look.chrome(look.window_style));
        }
        changed |= decor::window::menu_services(self.services);
        for (service, form) in self.bars {
            let bands = if form["service"].as_str() == Some(&service) {
                serde_json::from_value(form["bands"].clone()).unwrap_or_default()
            } else {
                Default::default()
            };
            decor::window::update_title_bands(&service, bands);
            let bar = if form["hosted"] == true && form["service"].as_str() == Some(&service) {
                serde_json::from_value(form["bar"].clone()).unwrap_or_default()
            } else {
                Default::default()
            };
            changed |= decor::window::update_actions(&service, bar);
        }
        changed
    }
}

pub(crate) async fn run(
    client: &SupervisedClient,
    ingress: PortIngress,
    mut events: tokio::sync::mpsc::Receiver<IncomingCommand>,
    live: Arc<AtomicU64>,
) {
    let Ok(binding) = settings::session::binding() else {
        return;
    };
    let Ok(mut consumer) = settings::consumer::Consumer::for_shell(binding) else {
        return;
    };
    let mut states = client.subscribe_state();
    let mut registry_dirty = true;
    let mut registry_retry = None;
    let mut registry_delay = std::time::Duration::from_secs(1);
    let mut bars_dirty = BTreeSet::new();
    let mut presentation_retry = None;
    let mut presentation_delay = std::time::Duration::from_secs(1);
    let mut generation = None;
    let mut work = None;
    let mut services = BTreeSet::new();
    let mut incarnations = BTreeMap::new();
    // Set by a notice that carried `reregistered`, so a new target needs no
    // registry read. A reconnect or an older noded clears it.
    let mut noticed = false;
    let mut watched_targets = {
        let current = TARGETS.lock().unwrap();
        ARRIVED.lock().unwrap().clear();
        current.clone()
    };
    // After a dropped delivery: how many older ones are still queued.
    let mut lost: Option<usize> = None;
    // The next loss is made up for no sooner than this. A program that keeps
    // the queue full must not keep this worker reading.
    let mut lost_rest: Option<std::time::Instant> = None;
    #[cfg(test)]
    let mut checkpoints: Vec<IncomingCommand> = Vec::new();
    loop {
        if lost == Some(0) && lost_rest.is_none_or(|at| std::time::Instant::now() >= at) {
            // Whatever was dropped, a notice, a title bar change or a
            // setting, is newer than all that was queued before it. Those are
            // taken now, so none of them can undo this read.
            lost = None;
            lost_rest = Some(std::time::Instant::now() + std::time::Duration::from_secs(1));
            // None while a read is under way: it is then done once more.
            if let Some(next) = consumer.lost() {
                work = Some(next);
            }
            bars_dirty.extend(TARGETS.lock().unwrap().iter().cloned());
            presentation_retry = None;
            presentation_delay = std::time::Duration::from_secs(1);
            // A read that is owed already keeps its own retry time.
            if !registry_dirty {
                registry_dirty = true;
                registry_retry = None;
                registry_delay = std::time::Duration::from_secs(1);
            }
        }
        if let Some(now) = settings::native::live_generation(client) {
            if generation != Some(now) {
                generation = Some(now);
                work = consumer.connected(now);
                registry_dirty = true;
                registry_retry = None;
                registry_delay = std::time::Duration::from_secs(1);
                // This is the Bus epoch, not a settingsd restart. The next
                // registry snapshot must refresh every live target on a new
                // connection, even if its registration identity stayed equal.
                incarnations.clear();
                bars_dirty.clear();
                // The noded behind the new connection may be an older one.
                noticed = false;
                presentation_retry = None;
                presentation_delay = std::time::Duration::from_secs(1);
            }
        } else {
            generation = None;
            consumer.disconnected();
        }
        while let Some(action) = work.take() {
            let result = settings::native::execute(client, &action).await;
            work = consumer.complete(&action, result);
        }
        let mut theme = None;
        let mut agent_seat = None;
        let mut rules = None;
        let mut screen_off = None;
        let mut focus_policy = None;
        let mut output_scales = None;
        let pending = consumer.pending().cloned();
        if let Some(update) = &pending {
            screen_off = Some(
                update
                    .snapshot()
                    .values
                    .get("power.screen_off_s")
                    .and_then(Value::as_u64),
            );
            use settings::view::View;
            output_scales = Some(
                settings::view::Displays::of(&update.snapshot().values)
                    .0
                    .into_iter()
                    .filter_map(|(connector, display)| Some((connector, display.scale?)))
                    .collect(),
            );
            let window = settings::view::Window::of(&update.snapshot().values);
            if consumer.applied().is_none_or(|old| {
                old.values.get("windows.rules") != update.snapshot().values.get("windows.rules")
            }) {
                rules = Some(comp_model::rules::Rules::parse(&window.rules));
            }
            focus_policy = Some(decor::window::FocusPolicy {
                follows: window.focus_follows_cursor,
                delay_ms: window.focus_delay_ms,
                titlebar: window.raise_on_click == "titlebar",
            });
            let policy = settings::view::AgentSeat::of(&update.snapshot().values);
            agent_seat = Some(comp_model::agent_seat::Policy {
                default: policy.default,
                allow: policy.allow,
                deny: policy.deny,
            });
            match decor::appearance::build(update.snapshot()) {
                Ok(look) => theme = Some(look),
                Err(error) => tracing::warn!(?error, "native chrome settings refused"),
            }
        }
        // Read only on recovery/event/retry. Calls stay off the compositor loop.
        if let Some(epoch) = generation {
            if registry_dirty && registry_retry.is_none_or(|at| std::time::Instant::now() >= at) {
                let result = tokio::time::timeout(std::time::Duration::from_secs(1), async {
                    client.subscribe_topic("noded.props.changed").await?;
                    let names = client
                        .call(
                            "noded",
                            "noded.props.get",
                            json!({"path":"services.registered"}),
                        )
                        .await?;
                    // Discovery is event-driven too. The broker's registration
                    // identity distinguishes unchanged targets from restarts
                    // hidden by the names-only property delivery.
                    let identities = if TARGETS.lock().unwrap().is_empty() {
                        Value::Null
                    } else {
                        client
                            .call("noded", "noded.list", json!({}))
                            .await
                            .unwrap_or(Value::Null)
                    };
                    Ok::<_, bus::SupervisedError>((names, identities))
                })
                .await;
                let snapshot = result.ok().and_then(Result::ok);
                let names = snapshot.as_ref().and_then(|(names, _)| roster(names));
                if let Some(names) = names {
                    services = names;
                    registry_dirty = false;
                    let identities = snapshot.as_ref().map(|(_, identities)| identities);
                    let targets = TARGETS.lock().unwrap().clone();
                    let mut next = BTreeMap::new();
                    for target in targets.iter().filter(|name| services.contains(*name)) {
                        let identity = identities
                            .and_then(Value::as_array)
                            .and_then(|rows| {
                                rows.iter()
                                    .find(|row| row["name"].as_str() == Some(target.as_str()))
                            })
                            .and_then(registration_identity);
                        // Native discovery rows currently lack a registration
                        // id too. Use their session identity when available;
                        // otherwise conservatively refresh per delivery, just
                        // as on older brokers. There is still no idle poll.
                        if identity.is_none() || incarnations.get(target) != identity.as_ref() {
                            bars_dirty.insert(target.clone());
                            presentation_retry = None;
                            presentation_delay = std::time::Duration::from_secs(1);
                        }
                        if let Some(identity) = identity {
                            next.insert(target.clone(), identity);
                        }
                    }
                    incarnations = next;
                    bars_dirty.retain(|name| services.contains(name));
                }
                registry_retry = if registry_dirty {
                    Some(next_retry(&mut registry_delay))
                } else {
                    registry_delay = std::time::Duration::from_secs(1);
                    None
                };
            }
            let presentation_due =
                presentation_retry.is_none_or(|at| std::time::Instant::now() >= at);
            let mut bars = BTreeMap::new();
            let targets = TARGETS.lock().unwrap().clone();
            let dirty: Vec<_> = targets
                .iter()
                .filter(|name| {
                    presentation_due && services.contains(*name) && bars_dirty.contains(*name)
                })
                .cloned()
                .collect();
            for service in &dirty {
                // A restarted registration must not inherit its predecessor's band
                // while its first form is unavailable.
                bars.insert(service.clone(), Value::Null);
                let subscribed = tokio::time::timeout(
                    std::time::Duration::from_secs(1),
                    client.subscribe_topic(&format!("{service}.ui.titlebar.changed")),
                )
                .await;
                if !matches!(subscribed, Ok(Ok(()))) {
                    continue;
                }
                if let Ok(Ok(form)) = tokio::time::timeout(
                    std::time::Duration::from_millis(250),
                    client.call(service, &format!("{service}.ui.titlebar.form"), json!({})),
                )
                .await
                {
                    bars.insert(service.clone(), form);
                    bars_dirty.remove(service);
                }
            }
            let theme_ready = pending.is_none() || theme.is_some();
            let accepted = settings::native::live_generation(client) == Some(epoch)
                && ingress.chrome(Update {
                    generation: epoch,
                    live: live.clone(),
                    theme,
                    agent_seat,
                    rules,
                    screen_off,
                    focus_policy,
                    output_scales,
                    services: services.clone(),
                    bars,
                })
                && theme_ready;
            if accepted && let Some(update) = &pending {
                consumer.acknowledge(update);
            }
            if !accepted {
                // A full engine queue must not discard a fetched titlebar.
                bars_dirty.extend(dirty);
            }
            if accepted && !bars_dirty.iter().any(|s| services.contains(s)) {
                presentation_retry = None;
                presentation_delay = std::time::Duration::from_secs(1);
            } else if presentation_due {
                presentation_retry = Some(next_retry(&mut presentation_delay));
            }
        }
        let deadline = consumer
            .retry_deadline()
            .into_iter()
            .chain(registry_retry.filter(|_| generation.is_some()))
            .chain(presentation_retry.filter(|_| generation.is_some()))
            .chain(lost_rest.filter(|_| lost == Some(0)))
            .min();
        #[cfg(test)]
        if !registry_dirty
            && lost.is_none()
            && bars_dirty.is_empty()
            && deadline.is_none()
            && consumer.pending().is_none()
        {
            for command in checkpoints.drain(..) {
                client
                    .respond_parts(
                        command.generation,
                        &command.from,
                        &command.command,
                        command.id.as_deref(),
                        0,
                        "{\"settled\":true}",
                    )
                    .await
                    .unwrap();
            }
        }
        tokio::select! {
            _ = TARGETS_CHANGED.notified() => {
                let (current, arrived) = {
                    let current = TARGETS.lock().unwrap();
                    let arrived = std::mem::take(&mut *ARRIVED.lock().unwrap());
                    (current.clone(), arrived)
                };
                // `arrived` also holds a target that left and returned while
                // the worker was busy. It may have restarted meanwhile, and a
                // notice or a read taken while it was away passed it over.
                if watched_targets != current || !arrived.is_empty() {
                    // Nothing followed the form of a target that was away, so
                    // the next full read must find it new.
                    incarnations.retain(|name, _| {
                        current.contains(name) && !arrived.contains(name)
                    });
                    if noticed && !registry_dirty {
                        // noded says itself which names registered again, so
                        // the roster is the one of its last notice: a new
                        // target that is present has its bar read, one that
                        // left is forgotten, and noded is asked nothing.
                        for target in arrived.iter().filter(|name| services.contains(*name))
                        {
                            bars_dirty.insert(target.clone());
                            presentation_retry = None;
                            presentation_delay = std::time::Duration::from_secs(1);
                        }
                        bars_dirty.retain(|name| current.contains(name));
                    } else {
                        registry_dirty = true;
                        registry_retry = None;
                    }
                    watched_targets = current;
                }
            }
            _ = LOST.notified(), if lost.is_none() => { lost = Some(events.len()); }
            changed = states.changed() => { if changed.is_err() { break; } states.borrow_and_update(); }
            event = events.recv() => {
                let Some(event) = event else { break; };
                lost = lost.map(|older| older.saturating_sub(1));
                #[cfg(test)]
                if event.command == "test.checkpoint" {
                    checkpoints.push(event);
                    continue;
                }
                if let Some(next) = consumer.native_delivery(&event) { work = Some(next); }
                if event.header("broker_origin") == Some("local") {
                    if event.topic() == Some("noded.props.changed") && event.header("broker_service") == Some("noded") {
                        if let Ok(body) = serde_json::from_str::<Value>(&event.body) {
                            let gap = body["gap"] == true || event.header("gap") == Some("true");
                            let registered = body["path"] == "services.registered";
                            // Only this connection's notice carries a roster to
                            // believe: one queued before a reconnect may be older
                            // than the read that followed it.
                            let again = roster(&body["reregistered"])
                                .filter(|_| generation == Some(event.generation));
                            // noded that sends `reregistered` says itself which
                            // names registered again, so a new target need not
                            // read the registry.
                            if registered || gap {
                                noticed = !gap && again.is_some();
                            }
                            // With the field, no gap and no read owed, the
                            // roster is the notice's `new` and noded is asked
                            // nothing: a title bar is read again only for a target
                            // that is listed, or that arrived against the roster
                            // comp itself remembers, never the notice's `old`. A
                            // gap, an older noded, a read already owed, the first
                            // read and a reconnect read as before. `incarnations`
                            // only loses the names that left, so the next full
                            // read still sees a restart the notice named.
                            let applied = (!gap && !registry_dirty && registered)
                                .then_some(again)
                                .flatten()
                                .and_then(|again| roster(&body["new"]).map(|names| (names, again)));
                            if let Some((names, again)) = applied {
                                let targets = TARGETS.lock().unwrap().clone();
                                for target in targets.iter().filter(|name| names.contains(*name)) {
                                    if again.contains(target) || !services.contains(target) {
                                        bars_dirty.insert(target.clone());
                                        presentation_retry = None;
                                        presentation_delay = std::time::Duration::from_secs(1);
                                    }
                                }
                                services = names;
                                bars_dirty.retain(|name| services.contains(name));
                                // A full read must find a target that left new,
                                // or it would not read its bar again.
                                incarnations.retain(|name, _| services.contains(name));
                            } else if registered || gap {
                                registry_dirty = true;
                                registry_retry = None;
                                registry_delay = std::time::Duration::from_secs(1);
                            }
                        }
                    } else if let Some(service) = event.header("broker_service")
                        && event.topic() == Some(format!("{service}.ui.titlebar.changed").as_str())
                        && services.contains(service)
                        // Without a window there is nothing to read, and the
                        // retry would run for as long as the service stays.
                        && TARGETS.lock().unwrap().contains(service)
                    {
                        bars_dirty.insert(service.to_owned());
                        presentation_retry = None;
                        presentation_delay = std::time::Duration::from_secs(1);
                    }
                }
            }
            _ = recovery_deadline(deadline) => {
                if consumer.retry_deadline().is_some_and(|at| std::time::Instant::now() >= at) { work = consumer.retry(); }
            }
        }
    }
}

async fn recovery_deadline(deadline: Option<std::time::Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at.into()).await,
        None => std::future::pending().await,
    }
}

// Failure-only recovery: fresh hints/success reset the delay; unrelated
// worker wakes neither advance the deadline nor bypass it.
fn next_retry(delay: &mut std::time::Duration) -> std::time::Instant {
    let at = std::time::Instant::now() + *delay;
    *delay = (*delay * 2).min(std::time::Duration::from_secs(30));
    at
}

#[cfg(test)]
#[path = "../../../../../tests/lib/idle_bus.rs"]
mod idle_bus;

#[cfg(test)]
mod tests {
    #[test]
    fn the_title_bar_tip_goes_by_itself() {
        // notifyd keeps a notice without a timeout until somebody closes it.
        let timeout = super::title_bar_tip()["timeout_ms"].as_u64();
        assert!(timeout.is_some_and(|ms| (1..=86_400_000).contains(&ms)));
    }

    static IDLE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    /// One test at a time, and none starts with a loss that the one before
    /// did not live to make up for.
    async fn idle_lock() -> tokio::sync::MutexGuard<'static, ()> {
        let guard = IDLE_LOCK.lock().await;
        let _ = tokio::time::timeout(std::time::Duration::ZERO, LOST.notified()).await;
        guard
    }
    use super::*;
    #[tokio::test]
    async fn native_props_watch_echoes_the_requested_command() {
        let broker = test_broker::Broker::start();
        let reader = idle_bus::connect(&broker, "watch-reader").await;
        let reply = reader
            .call("noded", "noded.props.watch", json!({}))
            .await
            .unwrap();
        assert_eq!(reply["topic"], "noded.props.changed");
    }
    #[tokio::test]
    async fn registration_identity_is_stable_until_reregistered() {
        let broker = test_broker::Broker::start();
        let app = idle_bus::Service::start(&broker, "example-app").await;
        let reader = idle_bus::connect(&broker, "registry-reader").await;
        async fn identity(reader: &SupervisedClient) -> Value {
            let list = reader.call("noded", "noded.list", json!({})).await.unwrap();
            list.as_array()
                .unwrap()
                .iter()
                .find(|row| row["name"] == "example-app")
                .unwrap()["meta"]["noded.registration_id"]
                .clone()
        }
        let first = identity(&reader).await;
        assert!(
            first.as_str().is_some_and(|id| !id.is_empty()),
            "broker registration identity missing"
        );
        assert_eq!(identity(&reader).await, first);
        app.client
            .call(
                "noded",
                "noded.register",
                json!({"meta":{"noded.registration_id":"forged"}}),
            )
            .await
            .unwrap();
        let second = identity(&reader).await;
        assert_ne!(
            second,
            json!("forged"),
            "caller replaced the broker-owned identity"
        );
        assert_ne!(
            second, first,
            "explicit same-name re-registration kept the old identity"
        );
        app.client.shutdown().await;
        drop(app);
        let _app = idle_bus::Service::start(&broker, "example-app").await;
        assert_ne!(
            identity(&reader).await,
            second,
            "same-name registration reused an incarnation"
        );
    }
    #[tokio::test]
    async fn idle_chrome_reads_once_and_titlebar_changes_read_once() {
        let _guard = idle_lock().await;
        let mut broker = test_broker::Broker::bounce_stable();
        let settings = idle_bus::Service::start(&broker, "settingsd").await;
        let mut app = idle_bus::Service::start(&broker, "example-app").await;
        targets(BTreeSet::from(["example-app".into()]));
        let (client, mut incoming, native_forward) = idle_bus::native(&broker, "comp-idle").await;
        let names = client
            .call(
                "noded",
                "noded.props.get",
                json!({"path":"services.registered"}),
            )
            .await
            .unwrap();
        assert!(
            names
                .as_array()
                .is_some_and(|names| names.contains(&json!("example-app"))),
            "registry: {names}"
        );
        let observer = idle_bus::Observer::start(&broker).await;
        let (send, events) = tokio::sync::mpsc::channel(64);
        let hints = send.clone();
        // Registrations are capped/coalesced independently by the broker.
        // Drive one explicit hint after each completed registration below,
        // so exact per-delivery counts do not depend on that timer's phase.
        let forward = tokio::spawn(async move {
            while let Some(event) = incoming.recv().await {
                if event.topic() != Some("noded.props.changed") && send.send(event).await.is_err() {
                    break;
                }
            }
        });
        let engine_wake = Arc::new(tokio::sync::Notify::new());
        let notify = engine_wake.clone();
        let (wiring, starter) = crate::port::prepare(
            crate::port::PortIdentity {
                service: "comp-idle".into(),
                version: "test".into(),
                backend: "nested",
                engine: "test",
                noded_url: broker.url.clone(),
            },
            Arc::new(move || notify.notify_one()),
        )
        .unwrap();
        let ingress = starter.ingress().clone();
        // Consume the bounded engine lane as a real compositor does. Merely
        // keeping its receiver alive eventually stalls recovery checkpoints.
        let engine = tokio::spawn(async move {
            loop {
                engine_wake.notified().await;
                wiring.service.drain_chrome_fixture();
            }
        });
        let live = Arc::new(AtomicU64::new(client.connection_generation()));
        let task = tokio::spawn(async move {
            run(&client, ingress, events, live).await;
        });
        settings.wait("settings.get", 1).await;
        app.wait("example-app.ui.titlebar.form", 1).await;
        settings.checkpoint("comp-idle").await;
        tokio::join!(
            settings.assert_idle(std::time::Duration::from_millis(1200)),
            app.assert_idle(std::time::Duration::from_millis(1200))
        );
        assert_eq!(settings.count("settings.get"), 1);
        assert_eq!(
            observer.registry_reads("comp-idle"),
            1,
            "idle makes no registry read"
        );
        assert_eq!(
            app.count("example-app.ui.titlebar.form"),
            1,
            "idle does not re-read registrations/titlebars"
        );
        settings.settings_changed(2, "first").await;
        // A titlebar event below also orders the settings delivery on the
        // same connection; checkpoint waits for the resulting presentation.
        assert_eq!(settings.count("settings.get"), 1);
        assert_eq!(
            app.count("example-app.ui.titlebar.form"),
            1,
            "settings delivery is not a registry hint"
        );
        assert_eq!(observer.registry_reads("comp-idle"), 1);
        app.publish("example-app.ui.titlebar.changed", json!({}))
            .await;
        app.wait("example-app.ui.titlebar.form", 2).await;
        app.checkpoint("comp-idle").await;
        assert_eq!(app.count("example-app.ui.titlebar.form"), 2);
        let _newcomer = idle_bus::Service::start(&broker, "late-app").await;
        hints
            .send(idle_bus::Service::registration_hint(&[
                "example-app",
                "late-app",
            ]))
            .await
            .unwrap();
        app.checkpoint("comp-idle").await;
        tokio::time::timeout(std::time::Duration::from_secs(8), async {
            while observer.registry_reads("comp-idle") < 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            observer.registry_reads("comp-idle"),
            2,
            "one registration hint makes one registry read"
        );
        assert_eq!(
            app.count("example-app.ui.titlebar.form"),
            2,
            "unrelated registration re-read an unchanged target"
        );
        app.client.shutdown().await;
        drop(app);
        app = idle_bus::Service::start(&broker, "example-app").await;
        let _coalesced = idle_bus::Service::start(&broker, "coalesced-app").await;
        hints
            .send(idle_bus::Service::registration_hint(&[
                "example-app",
                "late-app",
                "coalesced-app",
            ]))
            .await
            .unwrap();
        app.wait("example-app.ui.titlebar.form", 1).await;
        app.checkpoint("comp-idle").await;
        assert_eq!(
            app.count("example-app.ui.titlebar.form"),
            1,
            "coalesced restart fetched target more than once"
        );
        settings.fail_reads.store(1, Ordering::SeqCst);
        settings.settings_changed(3, "restarted").await;
        settings.wait("settings.get", 3).await;
        settings.checkpoint("comp-idle").await;
        settings.assert_read_retry_deadline();
        assert_eq!(
            settings.count("settings.get"),
            3,
            "authority recovery reads once after a fenced failed-read retry"
        );
        let forms = app.count("example-app.ui.titlebar.form");
        broker.bounce();
        settings.wait("settings.get", 4).await;
        // Native citizens reconnect independently. The first snapshot can
        // precede the app's registration, so explicitly deliver its later
        // registry hint (the forwarder deliberately filters real ones).
        tokio::time::timeout(std::time::Duration::from_secs(8), async {
            loop {
                if let Ok(names) = settings
                    .client
                    .call(
                        "noded",
                        "noded.props.get",
                        json!({"path":"services.registered"}),
                    )
                    .await
                    && names
                        .as_array()
                        .is_some_and(|names| names.contains(&json!("example-app")))
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        hints
            .send(idle_bus::Service::registration_hint(&["example-app"]))
            .await
            .unwrap();
        app.wait("example-app.ui.titlebar.form", forms + 1).await;
        app.checkpoint("comp-idle").await;
        assert_eq!(
            app.count("example-app.ui.titlebar.form"),
            forms + 1,
            "recovery presentation completed"
        );
        assert_eq!(
            settings.count("settings.get"),
            4,
            "reconnect reads once then stays idle"
        );
        let forms = app.count("example-app.ui.titlebar.form");
        app.publish("example-app.ui.titlebar.changed", json!({}))
            .await;
        app.wait("example-app.ui.titlebar.form", forms + 1).await;
        app.checkpoint("comp-idle").await;
        assert_eq!(
            app.count("example-app.ui.titlebar.form"),
            forms + 1,
            "post-bounce titlebar subscription did not resume exactly once"
        );
        task.abort();
        forward.abort();
        native_forward.abort();
        engine.abort();
        drop(starter);
        targets(BTreeSet::new());
    }
    #[tokio::test]
    async fn failed_titlebar_reads_back_off() {
        let _guard = idle_lock().await;
        let broker = test_broker::Broker::bounce_stable();
        let settings = idle_bus::Service::start(&broker, "settingsd").await;
        let app = idle_bus::Service::start(&broker, "example-app").await;
        targets(BTreeSet::from(["example-app".into()]));
        let (client, mut incoming, native_forward) = idle_bus::native(&broker, "comp-idle").await;
        let names = client
            .call(
                "noded",
                "noded.props.get",
                json!({"path":"services.registered"}),
            )
            .await
            .unwrap();
        assert!(
            names
                .as_array()
                .is_some_and(|names| names.contains(&json!("example-app"))),
            "registry: {names}"
        );
        let _observer = idle_bus::Observer::start(&broker).await;
        let (send, events) = tokio::sync::mpsc::channel(64);
        let _hints = send.clone();
        // Registrations are capped/coalesced independently by the broker.
        // Drive one explicit hint after each completed registration below,
        // so exact per-delivery counts do not depend on that timer's phase.
        let forward = tokio::spawn(async move {
            while let Some(event) = incoming.recv().await {
                if event.topic() != Some("noded.props.changed") && send.send(event).await.is_err() {
                    break;
                }
            }
        });
        let engine_wake = Arc::new(tokio::sync::Notify::new());
        let notify = engine_wake.clone();
        let (wiring, starter) = crate::port::prepare(
            crate::port::PortIdentity {
                service: "comp-idle".into(),
                version: "test".into(),
                backend: "nested",
                engine: "test",
                noded_url: broker.url.clone(),
            },
            Arc::new(move || notify.notify_one()),
        )
        .unwrap();
        let ingress = starter.ingress().clone();
        // Consume the bounded engine lane as a real compositor does. Merely
        // keeping its receiver alive eventually stalls recovery checkpoints.
        let engine = tokio::spawn(async move {
            loop {
                engine_wake.notified().await;
                wiring.service.drain_chrome_fixture();
            }
        });
        app.fail_forms.store(3, Ordering::SeqCst);
        let live = Arc::new(AtomicU64::new(client.connection_generation()));
        let task = tokio::spawn(async move {
            run(&client, ingress, events, live).await;
        });

        app.wait("example-app.ui.titlebar.form", 1).await;
        settings.settings_changed(2, "first").await;
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            while app.count("example-app.ui.titlebar.form") < 4 {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        app.checkpoint("comp-idle").await;
        let times: Vec<_> = app
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(c, _)| c.ends_with(".ui.titlebar.form"))
            .map(|(_, at)| *at)
            .collect();
        assert!(times[1].duration_since(times[0]) >= std::time::Duration::from_millis(900));
        assert!(times[2].duration_since(times[1]) >= std::time::Duration::from_millis(1900));
        assert!(times[3].duration_since(times[2]) >= std::time::Duration::from_millis(3900));
        app.assert_idle(std::time::Duration::from_millis(1200))
            .await;
        task.abort();
        forward.abort();
        native_forward.abort();
        engine.abort();
        drop(starter);
        targets(BTreeSet::new());
    }

    /// Every request `comp` sends to noded, by command. A registry read is
    /// two calls, so both are counted.
    struct NodedCalls {
        _client: SupervisedClient,
        rows: Arc<std::sync::Mutex<Vec<Value>>>,
        changes: tokio::sync::watch::Sender<u64>,
        task: tokio::task::JoinHandle<()>,
    }
    impl NodedCalls {
        async fn start(broker: &test_broker::Broker) -> Self {
            let client = idle_bus::connect(broker, "chrome-observer").await;
            let mut incoming = client.incoming().unwrap();
            client
                .call(
                    "noded",
                    "noded.observe.start",
                    json!({"filter":{"commands":["noded.props.get","noded.list"]},"body":"none"}),
                )
                .await
                .unwrap();
            let rows = Arc::new(std::sync::Mutex::new(Vec::new()));
            let captured = rows.clone();
            let (changes, _) = tokio::sync::watch::channel(0_u64);
            let bump = changes.clone();
            let task = tokio::spawn(async move {
                while let Some(command) = incoming.recv().await {
                    if command.command != "noded.observe.event" {
                        continue;
                    }
                    let row: Value = serde_json::from_str(&command.body).unwrap();
                    let mine = row["from"] == "comp-idle";
                    captured.lock().unwrap().push(row);
                    if mine {
                        bump.send_modify(|seen| *seen += 1);
                    }
                }
            });
            Self {
                _client: client,
                rows,
                changes,
                task,
            }
        }
        fn count(&self, command: &str) -> usize {
            self.rows
                .lock()
                .unwrap()
                .iter()
                .filter(|row| row["from"] == "comp-idle" && row["command"] == command)
                .count()
        }
        async fn wait(&self, command: &str, count: usize) {
            let mut changes = self.changes.subscribe();
            idle_bus::ready("noded call count", async {
                loop {
                    changes.borrow_and_update();
                    if self.count(command) >= count {
                        break;
                    }
                    changes.changed().await.expect("observer stopped");
                }
            })
            .await;
        }
        // The whole interval with no request from comp; the first one fails
        // this at once.
        async fn assert_idle(&self, duration: std::time::Duration) {
            let mut changes = self.changes.subscribe();
            changes.borrow_and_update();
            assert!(
                tokio::time::timeout(duration, changes.changed())
                    .await
                    .is_err(),
                "comp asked noded: {:?}",
                self.rows
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|row| row["from"] == "comp-idle")
                    .collect::<Vec<_>>()
            );
        }
    }
    impl Drop for NodedCalls {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    /// Applies chrome updates as the engine loop does; nothing else reaches it.
    struct Sink;
    impl crate::service::CompEngine for Sink {
        fn snapshot(
            &mut self,
            _: &comp_model::snapshot::ReadScopes,
        ) -> Option<comp_model::snapshot::CompSnapshot> {
            None
        }
        fn set(&mut self, _: &str, _: &Value, _: Option<u64>) -> comp_model::reply::ControlReply {
            comp_model::reply::ControlReply::Body(json!({}))
        }
        fn window(&mut self, _: &comp_model::request::WindowOp) -> comp_model::reply::ControlReply {
            comp_model::reply::ControlReply::Body(json!({}))
        }
        fn input(&mut self, _: &comp_model::request::InputOp) -> comp_model::reply::ControlReply {
            comp_model::reply::ControlReply::Body(json!({}))
        }
        fn panel(
            &mut self,
            _: &comp_model::observation::PanelRequest,
        ) -> comp_model::reply::ControlReply {
            comp_model::reply::ControlReply::Body(json!({}))
        }
        fn start_long(
            &mut self,
            _: comp_model::request::LongOp,
            _: crate::service::LongReply,
            _: std::time::Instant,
        ) {
        }
        fn services_live(&mut self, _: &BTreeSet<String>) {}
        fn watch_props(&mut self, _: bool) -> bool {
            true
        }
        fn renew_pointer_lease(&mut self) {}
    }

    /// comp's settings worker on a desk with one target, after its first
    /// read: one registry read, two calls, and one title bar form. Real
    /// registry notices are dropped; each test names its own.
    struct Desk {
        settings: idle_bus::Service,
        app: idle_bus::Service,
        hints: tokio::sync::mpsc::Sender<IncomingCommand>,
        noded: NodedCalls,
        wiring: crate::port::PortWiring,
        _starter: crate::port::PortStarter,
        task: tokio::task::JoinHandle<()>,
        forward: tokio::task::JoinHandle<()>,
        native_forward: tokio::task::JoinHandle<()>,
        broker: test_broker::Broker,
    }
    /// The roster of the desk, as noded sorts it.
    const DESK: [&str; 4] = ["chrome-observer", "comp-idle", "example-app", "settingsd"];
    /// Long enough for a failed read's first retry; an idle comp is silent.
    const SETTLED: std::time::Duration = std::time::Duration::from_millis(1200);
    /// Long enough for a row noded wrote before the worker's last reply.
    const QUIET: std::time::Duration = std::time::Duration::from_millis(500);
    impl Desk {
        async fn start() -> Self {
            Self::with_queue(64).await
        }
        /// A worker whose queue holds `deliveries`.
        async fn with_queue(deliveries: usize) -> Self {
            let broker = test_broker::Broker::start();
            let settings = idle_bus::Service::start(&broker, "settingsd").await;
            let app = idle_bus::Service::start(&broker, "example-app").await;
            targets(BTreeSet::from(["example-app".into()]));
            let noded = NodedCalls::start(&broker).await;
            let (client, mut incoming, native_forward) =
                idle_bus::native(&broker, "comp-idle").await;
            let (send, events) = tokio::sync::mpsc::channel(deliveries);
            let hints = send.clone();
            let forward = tokio::spawn(async move {
                while let Some(event) = incoming.recv().await {
                    if event.topic() != Some("noded.props.changed")
                        && send.send(event).await.is_err()
                    {
                        break;
                    }
                }
            });
            let (wiring, starter) = crate::port::prepare(
                crate::port::PortIdentity {
                    service: "comp-idle".into(),
                    version: "test".into(),
                    backend: "nested",
                    engine: "test",
                    noded_url: broker.url.clone(),
                },
                crate::no_waker(),
            )
            .unwrap();
            let ingress = starter.ingress().clone();
            let live = Arc::new(AtomicU64::new(client.connection_generation()));
            let task = tokio::spawn(async move {
                run(&client, ingress, events, live).await;
            });
            let mut desk = Self {
                settings,
                app,
                hints,
                noded,
                wiring,
                _starter: starter,
                task,
                forward,
                native_forward,
                broker,
            };
            desk.settings.wait("settings.get", 1).await;
            desk.app.wait("example-app.ui.titlebar.form", 1).await;
            desk.noded.wait("noded.list", 1).await;
            desk.settle().await;
            desk.assert_calls(1, 1).await;
            assert_eq!(
                desk.app.count("example-app.ui.titlebar.form"),
                1,
                "the first read fetches the target once"
            );
            desk
        }
        /// Waits until the worker owes nothing, then applies what it queued.
        async fn settle(&mut self) {
            self.settings.checkpoint("comp-idle").await;
            self.wiring.service.service(&mut Sink);
        }
        /// As `settle`, with an engine that takes updates all the while: a
        /// worker that was far behind queues more than the engine holds, and
        /// reads a form again if its update found no room.
        async fn settle_behind(&mut self) {
            let settled = self.settings.checkpoint("comp-idle");
            tokio::pin!(settled);
            loop {
                self.wiring.service.service(&mut Sink);
                tokio::select! {
                    () = &mut settled => break,
                    () = tokio::time::sleep(std::time::Duration::from_millis(10)) => {}
                }
            }
            self.wiring.service.service(&mut Sink);
        }
        /// Once no further call has come in, exactly these calls: the
        /// observer's rows trail the worker's own replies.
        async fn assert_calls(&self, reads: usize, lists: usize) {
            self.noded.wait("noded.props.get", reads).await;
            self.noded.wait("noded.list", lists).await;
            self.noded.assert_idle(QUIET).await;
            assert_eq!(
                self.noded.count("noded.props.get"),
                reads,
                "registry reads by comp"
            );
            assert_eq!(
                self.noded.count("noded.list"),
                lists,
                "identity reads by comp"
            );
        }
        async fn notice(&self, new: &[&str], reregistered: &[&str]) {
            self.hints
                .send(hint(
                    json!({"path":"services.registered","old":[],"new":new,"reregistered":reregistered}),
                    false,
                ))
                .await
                .unwrap();
        }
    }
    impl Drop for Desk {
        fn drop(&mut self) {
            self.task.abort();
            self.forward.abort();
            self.native_forward.abort();
            targets(BTreeSet::new());
        }
    }
    /// A registry notice as noded sends it to comp.
    fn hint(body: Value, gap: bool) -> IncomingCommand {
        let mut headers = BTreeMap::from([
            ("topic".into(), "noded.props.changed".into()),
            ("broker_service".into(), "noded".into()),
            ("broker_origin".into(), "local".into()),
        ]);
        if gap {
            headers.insert("gap".into(), "true".into());
        }
        IncomingCommand {
            generation: 1,
            from: "noded".into(),
            command: "props.changed".into(),
            id: None,
            args: Value::Null,
            body: body.to_string(),
            headers,
        }
    }
    fn has_bar(service: &str) -> bool {
        decor::window::live_menu_services()
            .iter()
            .any(|name| name == service)
    }

    #[tokio::test]
    async fn notice_field_another_program_asks_noded_nothing() {
        let _guard = idle_lock().await;
        let mut desk = Desk::start().await;
        let _late = idle_bus::Service::start(&desk.broker, "late-app").await;
        desk.notice(
            &[
                "chrome-observer",
                "comp-idle",
                "example-app",
                "late-app",
                "settingsd",
            ],
            &[],
        )
        .await;
        desk.settle().await;
        desk.noded.assert_idle(SETTLED).await;
        desk.assert_calls(1, 1).await;
        assert_eq!(
            desk.app.count("example-app.ui.titlebar.form"),
            1,
            "an unrelated arrival re-read the target"
        );
    }
    #[tokio::test]
    async fn notice_field_listing_a_target_reads_its_bar_once() {
        let _guard = idle_lock().await;
        let mut desk = Desk::start().await;
        // Both lists hold the target: a restart inside noded's cap. Only the
        // field shows it.
        desk.notice(&DESK, &["example-app"]).await;
        desk.app.wait("example-app.ui.titlebar.form", 2).await;
        desk.settle().await;
        desk.noded.assert_idle(SETTLED).await;
        desk.assert_calls(1, 1).await;
        assert_eq!(
            desk.app.count("example-app.ui.titlebar.form"),
            2,
            "a listed target is read once"
        );
    }
    #[tokio::test]
    async fn notice_field_arrival_is_read_once_and_departure_sends_nothing() {
        let _guard = idle_lock().await;
        let mut desk = Desk::start().await;
        // A target that is not registered yet: the read that follows owes
        // nothing for it.
        targets(BTreeSet::from(["example-app".into(), "late-app".into()]));
        desk.noded.wait("noded.list", 2).await;
        desk.settle().await;
        desk.assert_calls(2, 2).await;
        let late = idle_bus::Service::start(&desk.broker, "late-app").await;
        desk.notice(
            &[
                "chrome-observer",
                "comp-idle",
                "example-app",
                "late-app",
                "settingsd",
            ],
            &[],
        )
        .await;
        late.wait("late-app.ui.titlebar.form", 1).await;
        desk.settle().await;
        desk.assert_calls(2, 2).await;
        assert_eq!(
            desk.app.count("example-app.ui.titlebar.form"),
            1,
            "an arrival re-read an unchanged target"
        );
        assert!(has_bar("late-app"), "the arrived target has a bar");
        // It leaves: nothing is sent, and its bar is gone.
        late.client.shutdown().await;
        drop(late);
        desk.notice(&DESK, &[]).await;
        desk.settle().await;
        desk.noded.assert_idle(SETTLED).await;
        desk.assert_calls(2, 2).await;
        assert!(!has_bar("late-app"), "a departed target kept its bar");
    }
    #[tokio::test]
    async fn notice_field_absent_reads_the_registry_as_before() {
        let _guard = idle_lock().await;
        let mut desk = Desk::start().await;
        desk.notice(&DESK, &[]).await;
        desk.settle().await;
        desk.assert_calls(1, 1).await;
        // An older noded: both calls, as before.
        desk.hints
            .send(idle_bus::Service::registration_hint(&DESK))
            .await
            .unwrap();
        desk.noded.wait("noded.list", 2).await;
        desk.settle().await;
        desk.assert_calls(2, 2).await;
        // A field that is not a list is no field.
        desk.hints
            .send(hint(
                json!({"path":"services.registered","new":DESK,"reregistered":"none"}),
                false,
            ))
            .await
            .unwrap();
        desk.noded.wait("noded.list", 3).await;
        desk.settle().await;
        desk.assert_calls(3, 3).await;
        // So a new target is a registry read again.
        let _late = idle_bus::Service::start(&desk.broker, "late-app").await;
        targets(BTreeSet::from(["example-app".into(), "late-app".into()]));
        desk.noded.wait("noded.list", 4).await;
        desk.settle().await;
        desk.assert_calls(4, 4).await;
    }
    #[tokio::test]
    async fn notice_field_gap_reads_the_registry_as_before() {
        let _guard = idle_lock().await;
        let mut desk = Desk::start().await;
        desk.notice(&DESK, &[]).await;
        desk.settle().await;
        desk.assert_calls(1, 1).await;
        // A gap in the header, whatever the field says.
        desk.hints
            .send(hint(
                json!({"path":"services.registered","new":DESK,"reregistered":[]}),
                true,
            ))
            .await
            .unwrap();
        desk.noded.wait("noded.list", 2).await;
        desk.settle().await;
        desk.assert_calls(2, 2).await;
        // A gap in the body.
        desk.hints
            .send(hint(
                json!({"path":"services.registered","new":DESK,"reregistered":[],"gap":true}),
                false,
            ))
            .await
            .unwrap();
        desk.noded.wait("noded.list", 3).await;
        desk.settle().await;
        desk.assert_calls(3, 3).await;
    }
    #[tokio::test]
    async fn notice_field_departure_is_undone_by_the_next_full_read() {
        let _guard = idle_lock().await;
        let mut desk = Desk::start().await;
        // A notice from before the last read says that the target left; the
        // one that has it again is lost, and noded says so with a gap.
        desk.notice(&["chrome-observer", "comp-idle", "settingsd"], &[])
            .await;
        desk.settle().await;
        assert!(!has_bar("example-app"), "a departed target kept its bar");
        desk.hints
            .send(hint(json!({"gap":true}), false))
            .await
            .unwrap();
        desk.app.wait("example-app.ui.titlebar.form", 2).await;
        desk.settle().await;
        assert!(has_bar("example-app"), "the bar stayed away for good");
    }
    #[tokio::test]
    async fn notice_field_target_that_returns_during_an_owed_read_is_read_again() {
        let _guard = idle_lock().await;
        let mut desk = Desk::start().await;
        desk.notice(&DESK, &[]).await;
        desk.settle().await;
        // Its last window closes, and noded is not asked.
        targets(BTreeSet::new());
        desk.settle().await;
        desk.assert_calls(1, 1).await;
        // A read is owed when its next window opens: the form may have
        // changed in between, so the registration read before is no proof.
        let paused = desk.broker.pause();
        desk.hints
            .send(hint(json!({"gap":true}), false))
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(1300)).await;
        targets(BTreeSet::from(["example-app".into()]));
        drop(paused);
        desk.app.wait("example-app.ui.titlebar.form", 2).await;
    }
    #[tokio::test]
    async fn notice_field_target_that_returns_unseen_is_read_again() {
        let _guard = idle_lock().await;
        let mut desk = Desk::start().await;
        desk.notice(&DESK, &[]).await;
        desk.settle().await;
        // No await in between: the worker wakes once and finds the same set.
        targets(BTreeSet::new());
        targets(BTreeSet::from(["example-app".into()]));
        desk.app.wait("example-app.ui.titlebar.form", 2).await;
        desk.settle().await;
        desk.assert_calls(1, 1).await;
        assert_eq!(
            desk.app.count("example-app.ui.titlebar.form"),
            2,
            "a target that returned is read once"
        );
    }
    #[tokio::test]
    async fn a_notice_that_finds_the_queue_full_is_made_up_for() {
        let _guard = idle_lock().await;
        let mut desk = Desk::start().await;
        desk.notice(&DESK, &[]).await;
        desk.settle().await;
        desk.assert_calls(1, 1).await;
        // The target leaves, and the worker is behind. No await from here on,
        // so it takes nothing in between.
        let without: Vec<_> = DESK.into_iter().filter(|n| *n != "example-app").collect();
        let left = json!({"path":"services.registered","old":[],"new":without,"reregistered":[]});
        while desk.hints.capacity() > 0 {
            deliver(&desk.hints, hint(left.clone(), false));
        }
        // The notice of its return is dropped, and no later one names it.
        deliver(
            &desk.hints,
            hint(
                json!({"path":"services.registered","old":[],"new":DESK,"reregistered":["example-app"]}),
                false,
            ),
        );
        desk.noded.wait("noded.list", 2).await;
        desk.settle_behind().await;
        desk.noded.assert_idle(SETTLED).await;
        desk.assert_calls(2, 2).await;
        assert!(desk.app.count("example-app.ui.titlebar.form") >= 2);
        assert!(has_bar("example-app"), "an older notice undid the read");
    }
    #[tokio::test]
    async fn a_title_bar_change_that_finds_the_queue_full_is_made_up_for() {
        let _guard = idle_lock().await;
        let mut desk = Desk::start().await;
        let unrelated = json!({"path":"services.registered","old":[],"new":DESK,"reregistered":[]});
        while desk.hints.capacity() > 0 {
            deliver(&desk.hints, hint(unrelated.clone(), false));
        }
        let mut change = hint(json!({}), false);
        change.headers = BTreeMap::from([
            ("topic".into(), "example-app.ui.titlebar.changed".into()),
            ("broker_service".into(), "example-app".into()),
            ("broker_origin".into(), "local".into()),
        ]);
        deliver(&desk.hints, change);
        desk.app.wait("example-app.ui.titlebar.form", 2).await;
        // The settings come through the same queue, so they are read again too.
        desk.settings.wait("settings.get", 2).await;
        desk.settle_behind().await;
        desk.assert_calls(2, 2).await;
    }
    #[tokio::test]
    async fn a_queue_that_is_full_again_leads_to_one_read_a_second() {
        let _guard = idle_lock().await;
        // Both bursts fit in the engine queue with room to spare. An update
        // that found none would be tried again a second later, and that
        // would wake the worker without its own timer.
        let mut desk = Desk::with_queue(4).await;
        let unrelated = json!({"path":"services.registered","old":[],"new":DESK,"reregistered":[]});
        let start = std::time::Instant::now();
        for reads in 2..=3 {
            while desk.hints.capacity() > 0 {
                deliver(&desk.hints, hint(unrelated.clone(), false));
            }
            deliver(&desk.hints, hint(unrelated.clone(), false));
            desk.noded.wait("noded.list", reads).await;
            desk.wiring.service.service(&mut Sink);
        }
        // The first read came after `start`, the second a second after it.
        assert!(start.elapsed() >= std::time::Duration::from_secs(1));
        desk.settle_behind().await;
        desk.assert_calls(3, 3).await;
    }
    /// Threads that keep a queue full. They stop when this is dropped, so a
    /// test that fails leaves none behind.
    struct Feeders {
        done: Arc<std::sync::atomic::AtomicBool>,
        threads: Vec<std::thread::JoinHandle<()>>,
    }
    impl Feeders {
        fn start(hints: &tokio::sync::mpsc::Sender<IncomingCommand>, args: &Value) -> Self {
            let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let threads = (0..4)
                .map(|_| {
                    let (stop, hints, args) = (done.clone(), hints.clone(), args.clone());
                    std::thread::spawn(move || {
                        while !stop.load(Ordering::Relaxed) {
                            deliver(&hints, hint(args.clone(), false));
                        }
                    })
                })
                .collect();
            Self { done, threads }
        }
    }
    impl Drop for Feeders {
        fn drop(&mut self) {
            self.done.store(true, Ordering::Relaxed);
            for thread in self.threads.drain(..) {
                let _ = thread.join();
            }
        }
    }
    /// The worker counts down what was queued at the loss. It never waits for
    /// an empty queue, which a busy program could keep from it for good.
    #[tokio::test]
    async fn a_queue_refilled_all_the_while_still_gets_its_read() {
        let _guard = idle_lock().await;
        let mut desk = Desk::with_queue(256).await;
        let unrelated = json!({"path":"services.registered","old":[],"new":DESK,"reregistered":[]});
        let start = std::time::Instant::now();
        // Threads: on the worker's own a feeder would get its turn only after
        // the worker had emptied the queue. Several, on a deep queue, so that
        // the worker does not get ahead of them.
        let feeders = Feeders::start(&desk.hints, &unrelated);
        let third = desk.noded.wait("noded.list", 3);
        tokio::pin!(third);
        loop {
            desk.wiring.service.service(&mut Sink);
            tokio::select! {
                () = &mut third => break,
                () = tokio::time::sleep(std::time::Duration::from_millis(10)) => {}
            }
        }
        drop(feeders);
        assert!(start.elapsed() >= std::time::Duration::from_secs(1));
        let lists = desk.noded.count("noded.list");
        let most = 2 + start.elapsed().as_secs() as usize;
        assert!(lists <= most, "{lists} reads, at most {most} by now");
    }
    #[tokio::test]
    async fn arrivals_hold_no_name_that_is_no_target() {
        let _guard = idle_lock().await;
        targets(BTreeSet::new());
        for name in ["one", "two", "three"] {
            targets(BTreeSet::from([name.into()]));
            assert_eq!(*ARRIVED.lock().unwrap(), BTreeSet::from([name.into()]));
        }
        targets(BTreeSet::new());
        assert!(ARRIVED.lock().unwrap().is_empty());
    }
    #[tokio::test]
    async fn a_change_of_a_service_without_a_window_owes_nothing() {
        let _guard = idle_lock().await;
        let mut desk = Desk::start().await;
        targets(BTreeSet::new());
        let mut change = hint(json!({}), false);
        change.headers = BTreeMap::from([
            ("topic".into(), "example-app.ui.titlebar.changed".into()),
            ("broker_service".into(), "example-app".into()),
            ("broker_origin".into(), "local".into()),
        ]);
        desk.hints.send(change).await.unwrap();
        // A worker that still owes a read never settles.
        desk.settle().await;
        assert_eq!(desk.app.count("example-app.ui.titlebar.form"), 1);
    }
    #[tokio::test]
    async fn notice_field_absent_target_that_returns_unseen_is_read_again() {
        let _guard = idle_lock().await;
        let mut desk = Desk::start().await;
        // No notice carried the field yet, so noded is asked.
        targets(BTreeSet::new());
        targets(BTreeSet::from(["example-app".into()]));
        desk.app.wait("example-app.ui.titlebar.form", 2).await;
        desk.settle().await;
        desk.assert_calls(2, 2).await;
        assert_eq!(
            desk.app.count("example-app.ui.titlebar.form"),
            2,
            "a target that returned is read once"
        );
    }
    #[tokio::test]
    async fn notice_field_new_target_after_a_gap_reads_the_registry() {
        let _guard = idle_lock().await;
        let mut desk = Desk::start().await;
        desk.notice(&DESK, &[]).await;
        desk.hints
            .send(hint(json!({"gap":true}), false))
            .await
            .unwrap();
        desk.noded.wait("noded.list", 2).await;
        desk.settle().await;
        // Until the next notice a new target asks noded, as before.
        targets(BTreeSet::from(["example-app".into(), "late-app".into()]));
        desk.noded.wait("noded.list", 3).await;
        desk.settle().await;
        desk.assert_calls(3, 3).await;
    }
    #[tokio::test]
    async fn notice_field_from_an_earlier_connection_reads_the_registry() {
        let _guard = idle_lock().await;
        let mut desk = Desk::start().await;
        // Queued before a reconnect and taken after its read: this roster
        // is over, so it is only a reason to ask.
        let mut late = hint(
            json!({"path":"services.registered","new":["settingsd"],"reregistered":[]}),
            false,
        );
        late.generation = 0;
        desk.hints.send(late).await.unwrap();
        desk.noded.wait("noded.list", 2).await;
        desk.settle().await;
        desk.assert_calls(2, 2).await;
        assert!(has_bar("example-app"), "an old roster took a bar away");
    }
    #[tokio::test]
    async fn notice_field_with_something_else_than_names_reads_the_registry() {
        let _guard = idle_lock().await;
        let mut desk = Desk::start().await;
        desk.hints
            .send(hint(
                json!({"path":"services.registered","new":DESK,"reregistered":[1]}),
                false,
            ))
            .await
            .unwrap();
        desk.noded.wait("noded.list", 2).await;
        desk.settle().await;
        desk.assert_calls(2, 2).await;
    }
    #[tokio::test]
    async fn notice_field_while_a_read_is_owed_keeps_the_read() {
        let _guard = idle_lock().await;
        let mut desk = Desk::start().await;
        desk.notice(&DESK, &[]).await;
        desk.settle().await;
        desk.assert_calls(1, 1).await;
        // A gap while noded is stalled: the read it owes fails and waits
        // for its retry.
        let paused = desk.broker.pause();
        desk.hints
            .send(hint(json!({"gap":true}), false))
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(1300)).await;
        // The notice with the field must not cancel it.
        desk.notice(&DESK, &[]).await;
        drop(paused);
        desk.noded.wait("noded.list", 2).await;
        desk.settle().await;
        desk.noded.assert_idle(SETTLED).await;
        desk.assert_calls(2, 2).await;
    }
    #[tokio::test]
    async fn notice_field_new_target_reads_its_bar_and_asks_noded_nothing() {
        let _guard = idle_lock().await;
        let mut desk = Desk::start().await;
        let late = idle_bus::Service::start(&desk.broker, "late-app").await;
        // noded says it arrived, with the field: no read, and it is no
        // target yet.
        desk.notice(
            &[
                "chrome-observer",
                "comp-idle",
                "example-app",
                "late-app",
                "settingsd",
            ],
            &[],
        )
        .await;
        desk.settle().await;
        desk.assert_calls(1, 1).await;
        // A new target that is present: its bar is read, noded is asked
        // nothing.
        targets(BTreeSet::from(["example-app".into(), "late-app".into()]));
        late.wait("late-app.ui.titlebar.form", 1).await;
        desk.settle().await;
        desk.noded.assert_idle(SETTLED).await;
        desk.assert_calls(1, 1).await;
        assert_eq!(
            late.count("late-app.ui.titlebar.form"),
            1,
            "the new target's bar is read once"
        );
        assert_eq!(
            desk.app.count("example-app.ui.titlebar.form"),
            1,
            "a new target re-read an unchanged one"
        );
        // It stops being a target: nothing is sent.
        targets(BTreeSet::from(["example-app".into()]));
        desk.settle().await;
        desk.noded.assert_idle(SETTLED).await;
        desk.assert_calls(1, 1).await;
        assert_eq!(late.count("late-app.ui.titlebar.form"), 1);
    }
    #[tokio::test]
    async fn notice_field_restart_is_seen_again_by_the_next_full_read() {
        let _guard = idle_lock().await;
        let mut desk = Desk::start().await;
        // The target registered again: a new registration at the broker, and
        // a notice that lists it.
        desk.app.client.shutdown().await;
        desk.app = idle_bus::Service::start(&desk.broker, "example-app").await;
        desk.notice(&DESK, &["example-app"]).await;
        desk.app.wait("example-app.ui.titlebar.form", 1).await;
        desk.settle().await;
        desk.assert_calls(1, 1).await;
        // A gap reads the registry, and the new registration is seen there
        // too: the bar is read once more, never missed.
        desk.hints
            .send(hint(json!({"gap":true}), false))
            .await
            .unwrap();
        desk.app.wait("example-app.ui.titlebar.form", 2).await;
        desk.settle().await;
        desk.assert_calls(2, 2).await;
    }

    #[test]
    fn titlebar_routes_keep_application_viewport_contracts() {
        assert_eq!(
            action_args(Some("main"), "file.save"),
            json!({"id":"file.save","window":"main"})
        );
        assert_eq!(
            menu_args(Some("main"), "right", 24.0),
            json!({"viewport":"main","side":"right","x":24.0})
        );
        assert!(action_args(None, "file.save").get("window").is_none());
    }
    #[test]
    fn queued_chrome_from_an_old_connection_cannot_repaint() {
        let before = decor::window::generation();
        let services = decor::window::live_menu_services();
        assert!(
            !Update {
                generation: 1,
                live: Arc::new(AtomicU64::new(2)),
                theme: None,
                agent_seat: None,
                rules: None,
                screen_off: None,
                focus_policy: None,
                output_scales: None,
                services: BTreeSet::from(["unexpected".into()]),
                bars: BTreeMap::new()
            }
            .apply()
        );
        assert_eq!(decor::window::live_menu_services(), services);
        assert_eq!(decor::window::generation(), before);
    }
}
