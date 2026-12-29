// SPDX-License-Identifier: MIT OR Apache-2.0
//! Optimistic mode changes, fenced against the snapshot already applied here.
use super::*;

#[cfg(test)]
#[path = "mode_owner_tests.rs"]
mod mode_owner_tests;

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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Owner {
    Unknown,
    Settings,
    Scenes,
}

impl Owner {
    pub fn as_str(self) -> Option<&'static str> {
        match self {
            Self::Unknown => None,
            Self::Settings => Some("settings"),
            Self::Scenes => Some("scenes"),
        }
    }
}

impl State {
    fn writable_mode_record(&self, edge: &str) -> Option<&crate::preferences::Record> {
        shell_edge(edge)
            .and_then(|edge| self.preferences.record(edge))
            .filter(|r| {
                !settings::registry::retired_panel_key(&format!("shell.panels.{}.mode", r.id))
            })
    }

    pub(super) fn mode_owner(&self, edge: &str) -> Owner {
        if self.settings_snapshot.is_none() {
            return Owner::Unknown;
        }
        if self.writable_mode_record(edge).is_some() {
            Owner::Settings
        } else {
            Owner::Scenes
        }
    }

    pub(super) fn stored_mode(&self, edge: &str) -> Option<PanelMode> {
        match self.mode_owner(edge) {
            Owner::Unknown | Owner::Settings if self.writable_mode_record(edge).is_some() => {
                self.writable_mode_record(edge).map(|r| r.preference.mode())
            }
            _ => self.scene_modes.get(edge).copied(),
        }
    }

    pub(super) fn protected_mode(&self, edge: &str) -> bool {
        self.mode_writes.iter().any(|p| p.edge == edge)
            || self
                .scene_mode_flight
                .as_ref()
                .is_some_and(|p| p.edge == edge)
    }

    pub(super) fn apply_stored_mode(&mut self, edge: &str) {
        if let Some(mode) = self.stored_mode(edge) {
            self.apply_edge_mode(edge, mode);
        }
    }

    fn apply_edge_mode(&mut self, edge: &str, mode: PanelMode) {
        if self.protected_mode(edge) {
            return;
        }
        let now = self.started.elapsed();
        for ((_, candidate), panel) in &mut self.panels {
            if candidate == edge {
                let _ = panel.apply(now, PanelInput::SetMode(mode));
            }
        }
    }
}

pub(super) const EDGES: [&str; 4] = ["left", "right", "top", "bottom"];

pub(super) fn loader_service() -> String {
    std::env::var("SCENES_SERVICE").unwrap_or_else(|_| "scenes".into())
}

pub(super) fn adopt_table(
    shared: &mut State,
    command: &bus::IncomingCommand,
    args: &Value,
) -> (u8, Value) {
    let loader = loader_service();
    if command.from != loader || command.header("broker_origin") != Some("local") {
        return (
            10,
            json!({"error_code":"FORBIDDEN","hint":"Match the local loader's Bus name to viu's SCENES_SERVICE"}),
        );
    }
    let Some(modes) = args["modes"].as_object().and_then(|modes| {
        modes
            .iter()
            .map(|(edge, value)| {
                shell_edge(edge)?;
                Some((edge.clone(), PanelMode::parse(value.as_str()?)?))
            })
            .collect::<Option<BTreeMap<_, _>>>()
    }) else {
        return (
            10,
            json!({"error_code":"INVALID_ARGS","hint":"Use a modes map keyed by edge"}),
        );
    };
    let previous = std::mem::replace(&mut shared.scene_modes, modes);
    let first = shared.scene_mode_owner.replace(loader).is_none();
    let mut applied = Vec::new();
    for edge in EDGES {
        if shared.mode_owner(edge) != Owner::Settings
            && shared.writable_mode_record(edge).is_none()
            && (shared.scene_modes.get(edge) != previous.get(edge)
                || (first && shared.scene_modes.contains_key(edge)))
            && !shared.protected_mode(edge)
        {
            let mode = shared
                .scene_modes
                .get(edge)
                .copied()
                .unwrap_or(PanelMode::Hidden);
            shared.apply_edge_mode(edge, mode);
            applied.push(edge);
        }
    }
    let owners: BTreeMap<_, _> = EDGES
        .into_iter()
        .map(|edge| (edge, shared.mode_owner(edge).as_str()))
        .collect();
    shared.observe_panels();
    shared.bus_wake.notify_one();
    shared.wake();
    (
        0,
        json!({"generation":shared.panel_generation,"applied":applied,"owners":owners}),
    )
}

pub(super) struct Source {
    pub seat: &'static str,
    pub revision: Option<settings::Revision>,
}

impl Source {
    pub fn human() -> Self {
        Self {
            seat: "human",
            revision: None,
        }
    }
}

pub(super) fn explicit(input: PanelInput) -> bool {
    matches!(
        input,
        PanelInput::SetMode(_)
            | PanelInput::Pin
            | PanelInput::Release
            | PanelInput::Dock
            | PanelInput::PinToggle
            | PanelInput::DockToggle
    )
}

pub(super) struct Pending {
    pub edge: String,
    output: String,
    page: String,
    pub seq: u64,
    before: PanelMode,
    mode: PanelMode,
    source: Source,
    deferred: bool,
    fence: Option<(String, settings::Binding, String, settings::Revision)>,
}

pub(super) struct Flight {
    /// The choices being saved, by edge.
    choices: Vec<(String, PanelMode)>,
    revision: Option<settings::Revision>,
    incarnation: String,
    pub deadline: Instant,
}

impl Flight {
    pub fn saves(&self, edge: &str, mode: PanelMode) -> bool {
        self.choices.iter().any(|(e, m)| e == edge && *m == mode)
    }
}

pub(super) fn queue(
    shared: &mut State,
    edge: &str,
    output: String,
    page: String,
    before: PanelMode,
    mode: PanelMode,
    source: Source,
) {
    let fence = shared
        .settings_snapshot
        .as_ref()
        .zip(shared.writable_mode_record(edge))
        .map(|(s, r)| {
            (
                r.id.clone(),
                s.binding.clone(),
                s.incarnation.clone(),
                s.revision,
            )
        });
    // One latest intent per owning edge; retain the original rollback target.
    let before = shared
        .mode_writes
        .iter()
        .find(|p| p.edge == edge)
        .map_or(before, |p| p.before);
    shared.mode_writes.retain(|p| p.edge != edge);
    shared.mode_seq += 1;
    shared.mode_writes.push(Pending {
        edge: edge.into(),
        output,
        page,
        seq: shared.mode_seq,
        before,
        mode,
        source,
        deferred: shared.mode_flight.is_some(),
        fence,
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
        if shared.mode_flight.is_some() || shared.scene_mode_flight.is_some() || shared.mode_refresh
        {
            return None;
        }
        shared.settings_snapshot.as_ref()?;
        let (writes, held): (Vec<_>, Vec<_>) = std::mem::take(&mut shared.mode_writes)
            .into_iter()
            .partition(|p| shared.mode_owner(&p.edge) == Owner::Settings);
        shared.mode_writes = held;
        if writes.is_empty() {
            return None;
        }
        // Coalesce and compare under the same lock as the flight reservation.
        let request = (|| {
            let mut changes = BTreeMap::new();
            for pending in &writes {
                let snapshot = shared.settings_snapshot.as_ref().unwrap();
                let owner = shared.writable_mode_record(&pending.edge).unwrap();
                if pending
                    .fence
                    .as_ref()
                    .is_some_and(|(id, binding, incarnation, revision)| {
                        *id != owner.id
                            || *binding != snapshot.binding
                            || *incarnation != snapshot.incarnation
                            || (!pending.deferred && *revision != snapshot.revision)
                    })
                    || pending
                        .source
                        .revision
                        .is_some_and(|r| r != snapshot.revision)
                {
                    return Err(
                        json!({"error_code":"conflict","hint":"Read shell.panel.state and retry with its settings_revision"}),
                    );
                }
                let mode_key = format!("shell.panels.{}.mode", owner.id);
                let mode = match pending.mode {
                    PanelMode::Pinned => json!("overlay"),
                    PanelMode::Docked => json!("dock"),
                    PanelMode::Hidden => snapshot
                        .values
                        .get(&mode_key)
                        .cloned()
                        .unwrap_or(json!("dock")),
                };
                let values = [
                    (mode_key, mode),
                    (
                        format!("shell.panels.{}.autohide", owner.id),
                        json!(pending.mode == PanelMode::Hidden),
                    ),
                ];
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
                choices: writes.iter().map(|p| (p.edge.clone(), p.mode)).collect(),
                revision: None,
                incarnation,
                deadline: Instant::now() + Duration::from_secs(3),
            });
        }
        (writes, request)
    };
    let mut failure = None;
    let (rc, mut reply) = match request {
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
    if reply["hint"].is_null() {
        reply["hint"] = json!("Read shell.panel.state before retrying the mode change");
    }
    let mut shared = state.lock().unwrap();
    shared.mode_flight = None;
    // A genuine refusal is never retried with a newer fence. Refresh first;
    // adoption restores managed panels even if their preferences are equal.
    shared.mode_refresh = true;
    for pending in writes {
        if reply["error_code"] != "conflict" {
            rollback(&mut shared, &pending);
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

fn rollback(shared: &mut State, pending: &Pending) {
    if shared.protected_mode(&pending.edge) {
        return;
    }
    let mode = shared.stored_mode(&pending.edge).unwrap_or(pending.before);
    let output = shared.outputs[&pending.output]["name"]
        .as_str()
        .unwrap_or_default();
    if let Some(panel) = shared
        .panels
        .get_mut(&(output.into(), pending.edge.clone()))
    {
        let _ = panel.apply(shared.started.elapsed(), PanelInput::SetMode(mode));
    }
}

pub(super) fn start_scene_write(shared: &mut State) -> Option<(String, Value)> {
    if shared.mode_flight.is_some() || shared.scene_mode_flight.is_some() || shared.mode_refresh {
        return None;
    }
    let owner = shared.scene_mode_owner.clone()?;
    while let Some(index) = shared
        .mode_writes
        .iter()
        .position(|p| shared.mode_owner(&p.edge) == Owner::Scenes)
    {
        let mut p = shared.mode_writes.remove(index);
        if p.page.is_empty() {
            let output = shared.outputs[&p.output]["name"]
                .as_str()
                .unwrap_or_default();
            let Some((_, page)) = shared.edge_page(output, &p.edge) else {
                continue;
            };
            p.page = page;
        }
        let args = json!({"edge":p.edge,"mode":p.mode.as_str(),"output":p.output,"page":p.page,
            "seat":p.source.seat,"generation":shared.panel_generation,"seq":p.seq});
        shared.scene_mode_flight = Some(p);
        return Some((owner, args));
    }
    None
}

pub(super) async fn submit_scene(
    client: &bus::SupervisedClient,
    owner: String,
    args: Value,
) -> (u8, Value) {
    match client
        .call_with_headers_raw_within(
            &owner,
            "scenes.edge.mode",
            &BTreeMap::new(),
            &args.to_string(),
            Duration::from_secs(3),
        )
        .await
    {
        Ok((rc, body, _)) => {
            let mut reply = serde_json::from_str::<Value>(&body)
                .ok()
                .filter(Value::is_object);
            if let Some(reply) = reply.as_mut() {
                if rc != 0 && reply["hint"].is_null() {
                    reply["hint"] =
                        json!("Check the scene loader supports scenes.edge.mode, then retry");
                }
                (rc, std::mem::take(reply))
            } else {
                (10, scene_mode_reply_error())
            }
        }
        Err(error) => (
            10,
            json!({"error_code":"SCENES_MODE_UNAVAILABLE","message":error.to_string(),"hint":"Check the scene loader is running, then retry the mode change"}),
        ),
    }
}

pub(super) fn scene_mode_reply_error() -> Value {
    json!({"error_code":"SCENES_MODE_REPLY","hint":"Check shell.panel.state and the scene loader before retrying"})
}

pub(super) fn finish_scene_write(shared: &mut State, rc: u8, reply: &Value) -> bool {
    let p = shared
        .scene_mode_flight
        .take()
        .expect("scene mode in flight");
    let stored = rc == 0
        && (reply["stored"] == true || reply["ignored"] == true)
        && reply["edge"] == p.edge
        && reply["mode"] == p.mode.as_str();
    if stored {
        shared.scene_modes.insert(p.edge.clone(), p.mode);
    } else {
        rollback(shared, &p);
        shared
            .errors
            .insert(format!("panel.mode.{}", p.edge), reply.to_string());
    }
    // If settings took the edge over meanwhile, the write held its mode back on
    // every display. A refusal by scenes concerns the clicked display alone.
    if stored || shared.mode_owner(&p.edge) == Owner::Settings {
        shared.apply_stored_mode(&p.edge);
    }
    shared.observe_panels();
    shared.wake();
    stored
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
fn queue_bottom(shared: &mut State, before: PanelMode, after: PanelMode) {
    queue(
        shared,
        "bottom",
        "o_example".into(),
        "scene-panel".into(),
        before,
        after,
        Source::human(),
    );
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
                choices: vec![("top".into(), PanelMode::Docked)],
                revision: Some(settings::Revision(1)),
                incarnation: "first".into(),
                deadline: Instant::now() + Duration::from_secs(2),
            });
            let final_mode = if autohide {
                PanelMode::Hidden
            } else {
                PanelMode::Docked
            };
            queue_bottom(&mut shared, final_mode, PanelMode::Pinned);
            queue_bottom(&mut shared, PanelMode::Pinned, final_mode);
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
    queue_bottom(
        &mut state.lock().unwrap(),
        PanelMode::Docked,
        PanelMode::Pinned,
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
        queue_bottom(&mut shared, PanelMode::Docked, PanelMode::Pinned);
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
        queue_bottom(&mut shared, PanelMode::Pinned, PanelMode::Docked);
        assert!(shared.mode_writes[0].deferred);
    }
    task.abort();
    let _ = task.await;
    forward.abort();
    settings_forward.abort();
}

#[cfg(test)]
#[tokio::test]
async fn first_settings_snapshot_builds_the_latest_intent() {
    let broker = test_broker::Broker::start();
    let (_settings, mut requests, settings_forward) = idle_bus::native(&broker, "settingsd").await;
    let (client, _incoming, forward) = idle_bus::native(&broker, "shell").await;
    let state = Arc::new(Mutex::new(State::new()));
    {
        let mut shared = state.lock().unwrap();
        queue_bottom(&mut shared, PanelMode::Docked, PanelMode::Pinned);
        queue_bottom(&mut shared, PanelMode::Pinned, PanelMode::Hidden);
    }
    assert!(flush(&state, &client).await.is_none());
    assert!(requests.try_recv().is_err());
    {
        let mut shared = state.lock().unwrap();
        assert_eq!(shared.mode_writes.len(), 1);
        shared.settings_snapshot = Some(idle_bus::snapshot(7, "first"));
    }
    let task = tokio::spawn(async move { flush(&state, &client).await });
    let request = idle_bus::ready("first settings apply", requests.recv())
        .await
        .unwrap();
    assert_eq!(request.command, "settings.apply");
    assert_eq!(request.args["expected_revision"], "7");
    assert_eq!(
        request.args["changes"]["shell.panels.bottom.autohide"],
        true
    );
    task.abort();
    forward.abort();
    settings_forward.abort();
}

#[cfg(test)]
#[test]
fn loader_adopt_uses_record_ownership_and_preserves_pending_intent() {
    let mut state = State::new();
    state.preferences =
        crate::preferences::Preferences::prepare(&crate::preferences::panels_of(&[
            ("shell.panels.top.enabled", json!(true)),
            ("shell.panels.top.edge", json!("left")),
            ("shell.panels.bottom.edge", json!("top")),
        ]))
        .unwrap();
    state.settings_snapshot = Some(idle_bus::snapshot(1, "first"));
    assert_eq!(state.mode_owner("left").as_str(), Some("scenes"));
    assert_eq!(state.mode_owner("top").as_str(), Some("settings"));
    assert_eq!(
        state.panel("first", "left").snapshot().mode,
        PanelMode::Hidden
    );
    assert_eq!(
        state.panel("first", "top").snapshot().mode,
        PanelMode::Docked
    );
    queue(
        &mut state,
        "left",
        "o_second".into(),
        "scene-launcher".into(),
        PanelMode::Hidden,
        PanelMode::Docked,
        Source {
            seat: "agent",
            revision: None,
        },
    );
    assert!(start_scene_write(&mut state).is_none());
    let command = bus::IncomingCommand {
        generation: 0,
        from: "scenes".into(),
        command: "shell.panel.modes.adopt".into(),
        id: None,
        args: json!({}),
        body: "{}".into(),
        headers: BTreeMap::from([("broker_origin".into(), "local".into())]),
    };
    let modes = json!({"modes":{"left":"pinned","top":"hidden","right":"pinned"}});
    let (rc, reply) = adopt_table(&mut state, &command, &modes);
    assert_eq!(rc, 0);
    assert_eq!(reply["applied"], json!(["right"]));
    assert_eq!(
        state.panel("first", "left").snapshot().mode,
        PanelMode::Hidden
    );
    assert_eq!(
        state.panel("later", "right").snapshot().mode,
        PanelMode::Pinned
    );
    assert_eq!(
        state.panel("later", "top").snapshot().mode,
        PanelMode::Docked
    );
    let (owner, args) = start_scene_write(&mut state).unwrap();
    assert_eq!(owner, "scenes");
    assert_eq!(
        args,
        json!({"edge":"left","output":"o_second","page":"scene-launcher","mode":"docked",
        "seat":"agent","generation":state.panel_generation,"seq":1})
    );
    assert!(finish_scene_write(
        &mut state,
        0,
        &json!({"edge":"left","mode":"docked","stored":false,"ignored":true})
    ));
    assert_eq!(
        state.panel("first", "left").snapshot().mode,
        PanelMode::Docked
    );
    assert!(state.mode_writes.is_empty());
    let (_, replay) = adopt_table(
        &mut state,
        &command,
        &json!({"modes":{"left":"docked","top":"hidden","right":"pinned"}}),
    );
    assert_eq!(replay["applied"], json!([]));
    let (_, vacated) = adopt_table(&mut state, &command, &json!({"modes":{"left":"docked"}}));
    assert_eq!(vacated["applied"], json!(["right"]));
    assert_eq!(
        state.panel("later", "right").snapshot().mode,
        PanelMode::Hidden
    );
    assert_eq!(
        state.panel("later", "top").snapshot().mode,
        PanelMode::Docked
    );
    assert!(start_scene_write(&mut state).is_none());
}
