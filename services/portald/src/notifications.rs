// SPDX-License-Identifier: MIT OR Apache-2.0
//! Session D-Bus edge for the native notify citizen. Notification policy stays in notifyd.
use bus::{
    PortReply,
    native_client::{BoundedIncomingEvent, SupervisedClient},
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::sync::{Mutex, mpsc};
use zbus::{Connection, message::Header, zvariant::OwnedValue};

pub const BUS_NAME: &str = "org.freedesktop.Notifications";
pub const OBJECT_PATH: &str = "/org/freedesktop/Notifications";
const TIMEOUT: Duration = Duration::from_secs(2);

struct Entry {
    owner: String,
    pid: Option<u32>,
    desktop_entry: Option<String>,
    native: u64,
    generation: u64,
}
#[derive(Default)]
struct Registry {
    sequence: u32,
    entries: HashMap<u32, Entry>,
}
#[derive(Clone)]
pub struct Notifications {
    client: Arc<SupervisedClient>,
    registry: Arc<Mutex<Registry>>,
}

/// Shares portald's one incoming lane with the other bridges.
pub struct Source<I> {
    pub incoming: I,
    pub outcomes: mpsc::Sender<(u64, Value)>,
}
impl<I> Source<I> {
    fn forward(&self, event: BoundedIncomingEvent) -> Option<BoundedIncomingEvent> {
        if let BoundedIncomingEvent::Command(command) = &event
            && command.headers.get("topic").map(String::as_str) == Some("notify.changed")
        {
            if command.headers.get("broker_service").map(String::as_str) == Some("notify") {
                if let Ok(value) = serde_json::from_str(&command.body)
                    && self.outcomes.try_send((command.generation, value)).is_err()
                {
                    tracing::warn!("notify.changed lane full; outcome dropped");
                }
            } else {
                tracing::warn!("notify.changed without notify owner stamp ignored");
            }
            return None;
        }
        Some(event)
    }
}
impl<I: crate::service::CommandSource> crate::service::CommandSource for Source<I> {
    async fn next_event(&mut self) -> Option<BoundedIncomingEvent> {
        loop {
            let event = self.incoming.next_event().await?;
            if let Some(event) = self.forward(event) {
                return Some(event);
            }
        }
    }
    fn try_next_event(&mut self) -> Option<BoundedIncomingEvent> {
        loop {
            let event = self.incoming.try_next_event()?;
            if let Some(event) = self.forward(event) {
                return Some(event);
            }
        }
    }
}
impl Notifications {
    pub fn new(client: Arc<SupervisedClient>) -> Self {
        Self {
            client,
            registry: Arc::default(),
        }
    }
    async fn call(&self, command: &str, body: Value) -> zbus::fdo::Result<Value> {
        match tokio::time::timeout(TIMEOUT, self.client.call_typed("notify", command, body)).await {
            Ok(Ok(PortReply::Ok { rc: 0, value })) => Ok(value),
            // Replies can contain user text. Never copy them into errors or logs.
            _ => Err(zbus::fdo::Error::Failed(format!(
                "notifyd: {command} failed or unavailable"
            ))),
        }
    }
    async fn closed(connection: &Connection, id: u32, entry: &Entry, reason: u32) {
        if connection
            .emit_signal(
                Some(entry.owner.as_str()),
                OBJECT_PATH,
                BUS_NAME,
                "NotificationClosed",
                &(id, reason),
            )
            .await
            .is_err()
        {
            tracing::warn!("Notifications: NotificationClosed delivery failed");
        }
    }
    async fn focus_sender(&self, entry: &Entry) {
        let focus = async {
            let Ok(PortReply::Ok { rc: 0, value }) = self
                .client
                .call_typed("comp", "comp.windows.list", json!({}))
                .await
            else {
                return Err("window list unavailable");
            };
            let (id, generation) = value["windows"]
                .as_array()
                .and_then(|rows| sender_window(rows, entry.pid, entry.desktop_entry.as_deref()))
                .ok_or("no matching window")?;
            match self
                .client
                .call_typed(
                    "comp",
                    "comp.window.focus",
                    json!({"id": id, "generation": generation, "raise": true}),
                )
                .await
            {
                Ok(PortReply::Ok { rc: 0, value }) if value["focused"].as_bool() == Some(true) => {
                    Ok(())
                }
                _ => Err("window focus failed or unavailable"),
            }
        };
        match tokio::time::timeout(TIMEOUT, focus).await {
            Ok(Ok(())) => {}
            Ok(Err(reason)) => tracing::debug!(reason, "Notifications: sender window not focused"),
            Err(_) => tracing::debug!("Notifications: sender window focus timed out"),
        }
    }
    async fn emit_outcome(
        &self,
        connection: &Connection,
        id: u32,
        entry: &Entry,
        outcome: &Value,
        reason: u32,
    ) {
        if outcome["kind"].as_str() == Some("action")
            && let Some(action) = outcome["action"].as_str()
        {
            self.focus_sender(entry).await;
            let _ = connection
                .emit_signal(
                    Some(entry.owner.as_str()),
                    OBJECT_PATH,
                    BUS_NAME,
                    "ActionInvoked",
                    &(id, action),
                )
                .await;
        }
        Self::closed(connection, id, entry, reason).await;
    }
    async fn outcome(&self, connection: &Connection, value: &Value) {
        let Some(native) = value["id"].as_u64() else {
            return;
        };
        let outcome = &value["outcome"];
        let Some(reason) = close_reason(outcome) else {
            return;
        };
        let mut registry = self.registry.lock().await;
        let id = registry.entries.iter().find_map(|(id, e)| {
            (e.native == native
                && Some(e.generation) == settings::native::live_generation(&self.client))
            .then_some(*id)
        });
        if let Some(id) = id {
            let entry = registry.entries.remove(&id).unwrap();
            drop(registry);
            self.emit_outcome(connection, id, &entry, outcome, reason)
                .await;
        }
    }
    /// Export on the portal connection; an existing notification owner is harmless.
    pub async fn attach(
        &self,
        connection: Connection,
        mut outcomes: mpsc::Receiver<(u64, Value)>,
    ) -> anyhow::Result<()> {
        let proxy = zbus::fdo::DBusProxy::new(&connection).await?;
        let mut owners = proxy.receive_name_owner_changed().await?;
        connection
            .object_server()
            .at(OBJECT_PATH, self.clone())
            .await?;
        match connection
            .request_name_with_flags(BUS_NAME, zbus::fdo::RequestNameFlags::DoNotQueue.into())
            .await
        {
            Ok(zbus::fdo::RequestNameReply::PrimaryOwner) => {}
            _ => {
                tracing::warn!(
                    "org.freedesktop.Notifications already owned; portal continues without notifications"
                );
                return Ok(());
            }
        }
        let mut lifecycle = self.client.subscribe_state();
        let mut generation = settings::native::live_generation(&self.client);
        loop {
            tokio::select! {
                _ = connection.closed() => return Ok(()),
                change = owners.next() => {
                    let Some(change) = change else { return Ok(()); };
                    if let Ok(args) = change.args() && args.new_owner().is_none() {
                        self.registry.lock().await.entries.retain(|_, e| e.owner != args.name().as_str());
                    }
                }
                event = outcomes.recv() => {
                    let Some((at, value)) = event else { return Ok(()); };
                    if settings::native::live_generation(&self.client) == Some(at) { self.outcome(&connection, &value).await; }
                }
                changed = lifecycle.changed() => {
                    if changed.is_err() { return Ok(()); }
                    lifecycle.borrow_and_update();
                    let now = settings::native::live_generation(&self.client);
                    if generation != now {
                        let mut registry = self.registry.lock().await;
                        let entries: Vec<_> = registry.entries.extract_if(|_, e| Some(e.generation) != now).collect();
                        drop(registry);
                        for (id, e) in entries { Self::closed(&connection, id, &e, 3).await; }
                        generation = now;
                    }
                }
            }
        }
    }
}

fn close_reason(outcome: &Value) -> Option<u32> {
    match outcome["kind"].as_str()? {
        "expired" => Some(1),
        "action" | "dismissed" => Some(2),
        "closed" => Some(3),
        _ => None,
    }
}

fn sender_window(
    rows: &[Value],
    pid: Option<u32>,
    desktop_entry: Option<&str>,
) -> Option<(u64, u64)> {
    let pid = pid.map(u64::from);
    let desktop_entry = desktop_entry.filter(|entry| !entry.is_empty());
    rows.iter()
        .filter(|row| row["band"].as_str() == Some("normal"))
        .filter_map(|row| {
            let pid_matches = pid.is_some() && row["pid"].as_u64() == pid;
            let hint_matches = desktop_entry.is_some() && row["app_id"].as_str() == desktop_entry;
            (pid_matches || hint_matches).then_some(())?;
            Some((
                pid_matches,
                row["id"].as_u64()?,
                row["generation"].as_u64()?,
            ))
        })
        .max_by_key(|&(pid_matches, id, _)| (pid_matches, id))
        .map(|(_, id, generation)| (id, generation))
}

fn sender(header: &Header<'_>) -> zbus::fdo::Result<String> {
    header
        .sender()
        .map(ToString::to_string)
        .ok_or_else(|| zbus::fdo::Error::Failed("Notifications: no sender".into()))
}
fn payload(
    app: &str,
    owner: &str,
    summary: &str,
    body: &str,
    actions: &[String],
    hints: &HashMap<String, OwnedValue>,
    timeout: i32,
) -> Value {
    let urgency = hints
        .get("urgency")
        .and_then(|v| v.downcast_ref::<u8>().ok())
        .unwrap_or(1);
    let actions: Vec<_> = actions.chunks_exact(2).take(4).map(|pair| json!({"id":pair[0],"label":if pair[1].is_empty() { &pair[0] } else { &pair[1] }})).collect();
    let mut value = json!({"app":if app.is_empty() { owner } else { app }, "source":"dbus", "summary":summary, "body":body, "actions":actions, "urgency":match urgency { 0 => "low", 2 => "critical", _ => "normal" }});
    if timeout > 0 {
        value["timeout_ms"] = json!(timeout.min(86_400_000));
    }
    value
}

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Notifications {
    #[zbus(signal)]
    async fn action_invoked(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        id: u32,
        action: &str,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn notification_closed(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        id: u32,
        reason: u32,
    ) -> zbus::Result<()>;
    fn get_capabilities(&self) -> Vec<&str> {
        vec!["actions", "body"]
    }
    fn get_server_information(&self) -> (&str, &str, &str, &str) {
        ("MixViu", "MixViu", env!("CARGO_PKG_VERSION"), "1.2")
    }
    #[allow(clippy::too_many_arguments)]
    async fn notify(
        &self,
        app_name: &str,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        expire_timeout: i32,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> zbus::fdo::Result<u32> {
        let _ = app_icon;
        let owner = sender(&header)?;
        let mut registry = self.registry.lock().await;
        let generation = settings::native::live_generation(&self.client)
            .ok_or_else(|| zbus::fdo::Error::Failed("notifyd: native Bus unavailable".into()))?;
        let mut replacing = registry
            .entries
            .get(&replaces_id)
            .is_some_and(|e| e.owner == owner && e.generation == generation);
        if replacing {
            let old = registry.entries.get(&replaces_id).unwrap().native;
            let current = self.call("notify.get", json!({"id":old})).await?;
            let outcome = &current["outcome"];
            if !outcome.is_null() {
                let entry = registry.entries.remove(&replaces_id).unwrap();
                self.emit_outcome(
                    connection,
                    replaces_id,
                    &entry,
                    outcome,
                    close_reason(outcome).unwrap_or(3),
                )
                .await;
                replacing = false;
            }
        }
        if !replacing
            && (registry.entries.len() >= 1024
                || registry
                    .entries
                    .values()
                    .filter(|e| e.owner == owner)
                    .count()
                    >= 256)
        {
            return Err(zbus::fdo::Error::LimitsExceeded(
                "Notifications: live mapping limit".into(),
            ));
        }
        tokio::time::timeout(TIMEOUT, self.client.subscribe_topic("notify.changed"))
            .await
            .map_err(|_| zbus::fdo::Error::Failed("notifyd: subscribe timed out".into()))?
            .map_err(|_| zbus::fdo::Error::Failed("notifyd: subscribe failed".into()))?;
        if replacing {
            let old = registry.entries.get(&replaces_id).unwrap().native;
            self.call("notify.close", json!({"id":old})).await?;
            registry.entries.remove(&replaces_id);
        }
        let value = self
            .call(
                "notify.send",
                payload(
                    app_name,
                    &owner,
                    summary,
                    body,
                    &actions,
                    &hints,
                    expire_timeout,
                ),
            )
            .await?;
        let native = value["id"]
            .as_u64()
            .filter(|v| *v != 0)
            .ok_or_else(|| zbus::fdo::Error::Failed("notifyd: notify.send missing id".into()))?;
        if settings::native::live_generation(&self.client) != Some(generation) {
            return Err(zbus::fdo::Error::Failed(
                "notifyd: native Bus changed during Notify".into(),
            ));
        }
        let id = if replacing {
            replaces_id
        } else {
            loop {
                registry.sequence = registry.sequence.wrapping_add(1).max(1);
                if !registry.entries.contains_key(&registry.sequence) {
                    break registry.sequence;
                }
            }
        };
        // A caller can disconnect while notifyd is answering, before insertion.
        let proxy = zbus::fdo::DBusProxy::new(connection).await?;
        let name = zbus::names::BusName::try_from(owner.as_str()).unwrap();
        let pid = proxy
            .get_connection_unix_process_id(name.clone())
            .await
            .ok();
        if !proxy.name_has_owner(name).await? {
            let _ = self.call("notify.close", json!({"id":native})).await;
            return Err(zbus::fdo::Error::Failed(
                "Notifications: sender disconnected".into(),
            ));
        }
        registry.entries.insert(
            id,
            Entry {
                owner,
                pid,
                desktop_entry: hints
                    .get("desktop-entry")
                    .and_then(|value| value.downcast_ref::<&str>().ok())
                    .map(str::to_owned),
                native,
                generation,
            },
        );
        Ok(id)
    }
    async fn close_notification(
        &self,
        id: u32,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> zbus::fdo::Result<()> {
        let owner = sender(&header)?;
        let mut registry = self.registry.lock().await;
        let Some(entry) = registry.entries.get(&id) else {
            return Ok(());
        };
        if entry.owner != owner {
            return Err(zbus::fdo::Error::AccessDenied(
                "Notifications: id belongs to another sender".into(),
            ));
        }
        if settings::native::live_generation(&self.client) != Some(entry.generation) {
            let entry = registry.entries.remove(&id).unwrap();
            Self::closed(connection, id, &entry, 3).await;
            return Ok(());
        }
        self.call("notify.close", json!({"id":entry.native}))
            .await?;
        let entry = registry.entries.remove(&id).unwrap();
        Self::closed(connection, id, &entry, 3).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(id: u64, pid: u32, app_id: &str, band: &str) -> Value {
        json!({"id": id, "generation": id + 10, "pid": pid, "app_id": app_id, "band": band})
    }

    #[test]
    fn pid_match_takes_precedence_over_desktop_entry() {
        let rows = [
            window(1, 42, "sender", "normal"),
            window(2, 43, "hint", "normal"),
        ];
        assert_eq!(sender_window(&rows, Some(42), Some("hint")), Some((1, 11)));
    }

    #[test]
    fn highest_id_wins_for_the_same_pid() {
        let rows = [
            window(4, 42, "sender", "normal"),
            window(2, 42, "sender", "normal"),
        ];
        assert_eq!(sender_window(&rows, Some(42), None), Some((4, 14)));
    }

    #[test]
    fn skips_windows_outside_the_normal_band() {
        let rows = [
            window(1, 42, "sender", "normal"),
            window(2, 42, "sender", "bottom"),
            window(3, 43, "hint", "top"),
        ];
        assert_eq!(sender_window(&rows, Some(42), None), Some((1, 11)));
        assert_eq!(sender_window(&rows, None, Some("hint")), None);
    }

    #[test]
    fn falls_back_to_desktop_entry() {
        let rows = [window(1, 43, "hint", "normal")];
        assert_eq!(sender_window(&rows, Some(42), Some("hint")), Some((1, 11)));
        assert_eq!(sender_window(&rows, None, Some("hint")), Some((1, 11)));
    }

    #[test]
    fn no_matching_pid_or_desktop_entry_returns_none() {
        let rows = [window(1, 43, "other", "normal")];
        assert_eq!(sender_window(&rows, Some(42), Some("hint")), None);
    }
}
