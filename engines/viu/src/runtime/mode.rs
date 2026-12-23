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
            .ok_or_else(|| json!({"error_code":"SETTINGS_NOT_READY","message":"The settings have not arrived yet","hint":"Send the same command again in a moment"}))?;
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
    let (writes, request) = {
        let mut shared = state.lock().unwrap();
        if shared.mode_flight.is_some() || shared.mode_refresh {
            return None;
        }
        if shared.mode_writes.is_empty() {
            return None;
        }
        let writes = std::mem::take(&mut shared.mode_writes);
        // Coalesce and compare under the same lock as the flight reservation.
        let request = (|| {
            let mut changes = BTreeMap::new();
            for pending in &writes {
                let request = pending.request.as_ref().map_err(Clone::clone)?;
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
                if values.iter().any(|(key, value)| {
                    settings::registry::effective(&snapshot.values, key).as_ref() != Some(value)
                }) {
                    changes.extend(values);
                }
            }
            if changes.is_empty() {
                return Ok(None);
            }
            order::transaction(&shared, changes, None).map(Some)
        })();
        if matches!(request, Ok(None)) {
            return None;
        }
        // Reserve only real writes (or preserve the existing refusal path).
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
        (writes, request)
    };
    let mut failure = None;
    let (rc, reply) = match request {
        Ok(Some(request)) => order::submit(client, &request).await,
        Ok(None) => unreachable!("empty writes do not start a flight"),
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
fn managed_state(autohide: bool) -> Shared {
    use settings::view::View;
    let mut snapshot = idle_bus::snapshot(1, "first");
    // Defaults are implicit in accepted snapshots (bottom: enabled, dock).
    if autohide {
        snapshot
            .values
            .insert("shell.panels.bottom.autohide".into(), json!(true));
    }
    let mut shared = State::new();
    shared.preferences =
        crate::preferences::Preferences::prepare(&settings::view::Panels::of(&snapshot.values))
            .unwrap();
    shared.settings_snapshot = Some(snapshot);
    Arc::new(Mutex::new(shared))
}

#[cfg(test)]
#[tokio::test]
async fn coalesced_modes_and_hidden_noop_never_start_a_flight() {
    let broker = test_broker::Broker::start();
    let (_settings, mut requests, settings_forward) = idle_bus::native(&broker, "settingsd").await;
    let (client, _incoming, forward) = idle_bus::native(&broker, "shell").await;
    for autohide in [false, true] {
        let state = managed_state(autohide);
        {
            let mut shared = state.lock().unwrap();
            shared.mode_flight = Some(Flight {
                revision: Some(settings::Revision(1)),
                incarnation: "first".into(),
                deadline: Instant::now() + Duration::from_secs(2),
            });
            let final_mode = if autohide {
                PanelMode::Hidden
            } else {
                PanelMode::Docked
            };
            queue(&mut shared, "bottom", final_mode, PanelMode::Pinned, None);
            queue(&mut shared, "bottom", PanelMode::Pinned, final_mode, None);
        }
        // Both intents arrived during an earlier flight; its echo unblocks
        // submission without changing this edge's stored pair.
        assert!(flush(&state, &client).await.is_none());
        {
            let mut shared = state.lock().unwrap();
            assert!(shared.mode_writes[0].deferred);
            let snapshot = shared.settings_snapshot.clone().unwrap();
            adopted(&mut shared, &snapshot);
        }
        assert!(flush(&state, &client).await.is_none());
        tokio::time::sleep(Duration::from_millis(2100)).await;
        assert!(flush(&state, &client).await.is_none());
        let shared = state.lock().unwrap();
        assert!(shared.mode_writes.is_empty());
        assert!(
            shared.mode_flight.is_none(),
            "no flight deadline can force a refresh"
        );
        assert!(!shared.mode_refresh);
        assert!(requests.try_recv().is_err(), "no settings.apply");
    }
    forward.abort();
    settings_forward.abort();
}

#[cfg(test)]
#[tokio::test]
async fn real_mode_change_submits_exactly_once() {
    let broker = test_broker::Broker::start();
    let (settings, mut requests, settings_forward) = idle_bus::native(&broker, "settingsd").await;
    let (client, _incoming, forward) = idle_bus::native(&broker, "shell").await;
    let state = managed_state(false);
    queue(
        &mut state.lock().unwrap(),
        "bottom",
        PanelMode::Docked,
        PanelMode::Pinned,
        None,
    );
    let pending = state.clone();
    let task = tokio::spawn(async move {
        assert!(flush(&pending, &client).await.is_none());
        assert!(flush(&pending, &client).await.is_none());
    });
    let command = tokio::time::timeout(Duration::from_secs(3), requests.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(command.command, "settings.apply");
    let request: settings::ApplyRequest = serde_json::from_str(&command.body).unwrap();
    assert_eq!(
        request.changes,
        BTreeMap::from([
            ("shell.panels.bottom.mode".into(), json!("overlay")),
            ("shell.panels.bottom.autohide".into(), json!(false)),
        ])
    );
    settings
        .respond_parts(
            command.generation,
            &command.from,
            &command.command,
            command.id.as_deref(),
            0,
            &json!({"receipt":{"revision":settings::Revision(2)}}).to_string(),
        )
        .await
        .unwrap();
    task.await.unwrap();
    assert!(requests.try_recv().is_err());
    assert_eq!(
        state.lock().unwrap().mode_flight.as_ref().unwrap().revision,
        Some(settings::Revision(2))
    );
    forward.abort();
    settings_forward.abort();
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
