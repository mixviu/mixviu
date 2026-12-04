// SPDX-License-Identifier: MIT OR Apache-2.0
//! Optimistic mode changes, fenced against the snapshot already applied here.
use super::*;

#[cfg(feature = "test-support")]
pub(super) fn fixture(state: &Shared) -> bool {
    let Some(root) = std::env::var_os(paths::env::test::TEST_RECORD_FIXTURE) else {
        return false;
    };
    let root = std::path::Path::new(&root);
    let batch = root.join("panel-mode-batch");
    if let Ok(body) = std::fs::read_to_string(&batch) {
        let _ = std::fs::remove_file(batch);
        let entries: Vec<(String, String)> = serde_json::from_str(&body).unwrap();
        let mut shared = state.lock().unwrap();
        let output = shared.panels.keys().next().unwrap().0.clone();
        for (edge, mode) in entries {
            shared.input(
                &output,
                &edge,
                PanelInput::SetMode(PanelMode::parse(&mode).unwrap()),
            );
        }
    }
    let hold = root.join("panel-mode-hold").exists();
    if hold {
        eprintln!("viu: fixture holds echo");
    }
    hold
}

pub(super) struct Pending {
    pub edge: String,
    before: PanelMode,
    mode: PanelMode,
    deferred: bool,
    request: Result<settings::ApplyRequest, Value>,
}

pub(super) struct Flight {
    revision: Option<settings::Revision>,
    incarnation: String,
    pub deadline: Instant,
}

pub(super) fn queue(
    shared: &mut State,
    edge: &str,
    before: PanelMode,
    mode: PanelMode,
    revision: Option<&Value>,
) {
    // Top persistence is deliberately deferred pending its ownership ruling.
    if edge == "top" {
        eprintln!("viu: top mode is not persisted");
        return;
    }
    // An edge with no enabled record is Quoin's own: live only, no write.
    if shell_edge(edge)
        .and_then(|e| shared.preferences.record(e))
        .is_none()
    {
        eprintln!("viu: {edge} mode is not persisted (no settings record manages it)");
        return;
    }
    let request = (|| {
        let owner = shell_edge(edge)
            .and_then(|e| shared.preferences.record(e))
            .ok_or_else(|| json!({"error_code":"PANEL_NOT_MANAGED","edge":edge,"message":"No settings record manages this edge"}))?;
        shared
            .settings_snapshot
            .as_ref()
            .ok_or_else(|| json!({"error_code":"SETTINGS_NOT_READY"}))?;
        let path = format!("shell.panels.{}", owner.id);
        let value = match mode {
            PanelMode::Pinned => "overlay",
            PanelMode::Docked => "dock",
            // Replaced with the fresh stored choice at submission below.
            PanelMode::Hidden => "dock",
        };
        order::transaction(
            shared,
            BTreeMap::from([
                (format!("{path}.mode"), json!(value)),
                (format!("{path}.autohide"), json!(mode == PanelMode::Hidden)),
            ]),
            revision,
        )
    })();
    // One latest intent per owning edge; retain the original rollback target.
    let before = shared
        .mode_writes
        .iter()
        .find(|p| p.edge == edge)
        .map_or(before, |p| p.before);
    shared.mode_writes.retain(|p| p.edge != edge);
    shared.mode_writes.push(Pending {
        edge: edge.into(),
        before,
        mode,
        deferred: shared.mode_flight.is_some(),
        request,
    });
}

pub(super) fn adopted(shared: &mut State, snapshot: &settings::Snapshot) {
    if shared.mode_flight.as_ref().is_some_and(|f| {
        f.incarnation != snapshot.incarnation || f.revision.is_some_and(|r| snapshot.revision >= r)
    }) {
        shared.mode_flight = None;
    }
    shared.mode_refresh = false;
}

pub(super) async fn flush(state: &Shared, client: &bus::SupervisedClient) -> Option<(u8, Value)> {
    let writes = {
        let mut shared = state.lock().unwrap();
        if shared.mode_flight.is_some() || shared.mode_refresh {
            return None;
        }
        if shared.mode_writes.is_empty() {
            return None;
        }
        // Reserve the binding before preparing the request or releasing the lock.
        if let Some(incarnation) = shared
            .settings_snapshot
            .as_ref()
            .map(|s| s.incarnation.clone())
        {
            shared.mode_flight = Some(Flight {
                revision: None,
                incarnation,
                deadline: Instant::now() + Duration::from_secs(3),
            });
        }
        std::mem::take(&mut shared.mode_writes)
    };
    // The binding has a single revision, so submit all records atomically.
    let request = (|| {
        let mut changes = BTreeMap::new();
        for pending in &writes {
            let request = pending.request.as_ref().map_err(Clone::clone)?;
            let shared = state.lock().unwrap();
            let snapshot = shared.settings_snapshot.as_ref().unwrap();
            if request.binding != snapshot.binding
                || request.expected_incarnation != snapshot.incarnation
                || (!pending.deferred && request.expected_revision != snapshot.revision)
            {
                return Err(json!({"error_code":"conflict"}));
            }
            let mut values = request.changes.clone();
            if pending.mode == PanelMode::Hidden {
                for (key, value) in &mut values {
                    if key.ends_with(".mode") {
                        *value = snapshot.values.get(key).cloned().unwrap_or(json!("dock"));
                    }
                }
            }
            changes.extend(values);
        }
        order::transaction(&state.lock().unwrap(), changes, None)
    })();
    let mut failure = None;
    let (rc, reply) = match request {
        Ok(request) => order::submit(client, &request).await,
        Err(error) => (10, error),
    };
    if rc == 0 {
        let mut shared = state.lock().unwrap();
        let flight = shared.mode_flight.as_mut().expect("submitted flight");
        flight.revision =
            Some(serde_json::from_value(reply["revision"].clone()).expect("validated receipt"));
        flight.deadline = Instant::now() + Duration::from_secs(2);
        return None;
    }
    let mut shared = state.lock().unwrap();
    shared.mode_flight = None;
    // A genuine refusal is never retried with a newer fence. Refresh first;
    // adoption restores managed panels even if their preferences are equal.
    shared.mode_writes.clear();
    shared.mode_refresh = true;
    for pending in writes {
        let stored = shell_edge(&pending.edge)
            .and_then(|e| shared.preferences.record(e))
            .map(|r| r.preference.mode());
        let now = shared.started.elapsed();
        for ((_, edge), panel) in &mut shared.panels {
            if edge == &pending.edge && (stored.is_none() || reply["error_code"] != "conflict") {
                let _ = panel.apply(now, PanelInput::SetMode(stored.unwrap_or(pending.before)));
            }
        }
        eprintln!("viu: panel mode persistence refused; restored stored mode: {reply}");
        shared
            .errors
            .insert(format!("panel.mode.{}", pending.edge), reply.to_string());
        failure = Some((rc, reply.clone()));
        shared.observe_panels();
        shared.wake();
    }
    failure
}

#[cfg(test)]
#[tokio::test]
async fn ui_intent_during_apply_is_deferred_before_the_receipt() {
    let broker = test_broker::Broker::start();
    let (_settings, mut requests, settings_forward) = idle_bus::native(&broker, "settingsd").await;
    let (client, _incoming, forward) = idle_bus::native(&broker, "shell").await;
    let state = Arc::new(Mutex::new(State::new()));
    {
        let mut shared = state.lock().unwrap();
        shared.settings_snapshot = Some(idle_bus::snapshot(1, "first"));
        shared.input("example", "bottom", PanelInput::Pin);
    }
    let pending = state.clone();
    let task = tokio::spawn(async move { flush(&pending, &client).await });
    let request = tokio::time::timeout(Duration::from_secs(3), requests.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(request.command, "settings.apply");
    {
        let mut shared = state.lock().unwrap();
        assert!(shared.mode_flight.as_ref().unwrap().revision.is_none());
        shared.input("example", "bottom", PanelInput::SetMode(PanelMode::Docked));
        assert!(shared.mode_writes[0].deferred);
    }
    task.abort();
    let _ = task.await;
    forward.abort();
    settings_forward.abort();
}
