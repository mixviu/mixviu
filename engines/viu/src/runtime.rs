// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Client furniture host. No compositor Loop, registry or input hooks.
#[cfg(test)]
mod corner_tests;
#[cfg(test)]
pub(crate) mod escape_fixture;
mod mode;
mod order;
mod readback;
mod snapshot;
#[cfg(test)]
mod tip_placement_tests;
mod toast;
mod window_menu;
use crate::{
    appearance,
    command::SceneCommand,
    mount,
    store::{Mounted, SceneMount, SceneStore},
    view::{self, Content, SceneMessage, SceneUi},
};
use edges::{PanelConfig, PanelInput, PanelMode, PanelStateMachine, PanelWake};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use toolkit::layer::{
    self, Anchor, KeyboardInteractivity, Layer, LayerOptions, LayerPresentation, LayerProgram,
    Outputs, SurfaceInfo,
};

type Shared = Arc<Mutex<State>>;
type Key = (String, String);
type EngagedCorners = BTreeMap<String, (String, String)>;
const TOPBAR_SCENE: &str = "topbar";
fn supports_window_previews(info: &Value) -> bool {
    info["capture_window_max"]["width"]
        .as_u64()
        .is_some_and(|n| n > 0)
        && info["capture_window_max"]["height"]
            .as_u64()
            .is_some_and(|n| n > 0)
        && info["capture_window_max"]["in_flight"]
            .as_u64()
            .is_some_and(|n| n >= 1)
        && info["capture_window_max"]["interval_ms"]
            .as_u64()
            .is_some_and(|n| n > 0)
}
#[cfg(test)]
mod sizing_tests {
    use super::*;

    #[test]
    fn fixed_bars_keep_live_thickness_across_frames() {
        for edge in ["top", "bottom"] {
            let mut state = State::new();
            state.outputs = json!({"o":{"name":"o","width":1366,"height":768}});
            state.preferences = crate::preferences::Preferences::prepare(
                &crate::preferences::panels_of(&[("shell.panels.top.enabled", json!(true))]),
            )
            .unwrap();
            state.panel("o", edge).restore_thickness(72.0).unwrap();
            let shared = Arc::new(Mutex::new(state));
            let (send, _receive) = tokio::sync::mpsc::unbounded_channel();
            let mut program = Program {
                edge: edge.into(),
                state: shared.clone(),
                send,
                views: BTreeMap::new(),
                last: BTreeMap::new(),
                cold: false,
                surface_origins: BTreeMap::new(),
                cold_frame: false,
            };
            let info = SurfaceInfo {
                output: Some("o".into()),
                width: 1366,
                height: 72,
                scale: 1.25,
            };
            for _ in 0..3 {
                program.presentation(&egui::Context::default(), &info);
                assert_eq!(
                    shared
                        .lock()
                        .unwrap()
                        .panel("o", edge)
                        .snapshot()
                        .thickness_px,
                    72.0,
                    "fixed bar live thickness overwritten across frames"
                );
            }
            let mut state = shared.lock().unwrap();
            state.fit_panel("o", edge, None, 80.0);
            assert_eq!(state.panel("o", edge).snapshot().thickness_px, 80.0);
        }
    }

    #[test]
    fn side_fit_tracks_geometry_and_percentage_without_frame_resets() {
        let mut state = State::new();
        state.outputs = json!({"o":{"name":"o","width":1366,"height":768}});
        state.preferences = crate::preferences::Preferences::prepare(
            &crate::preferences::panels_of(&[("shell.panels.left.enabled", json!(true))]),
        )
        .unwrap();
        assert_eq!(
            state.panel("o", "left").snapshot().thickness_px,
            314.0,
            "seed from real output"
        );
        state.fit_panel("o", "left", None, 0.0);
        state.panel("o", "left").restore_thickness(350.0).unwrap();
        state.fit_panel("o", "left", None, 0.0);
        assert_eq!(state.panel("o", "left").snapshot().thickness_px, 350.0);
        state.outputs["o"]["width"] = json!(1536);
        state.fit_panel("o", "left", None, 0.0);
        assert_eq!(state.panel("o", "left").snapshot().thickness_px, 353.0);
        state.preferences =
            crate::preferences::Preferences::prepare(&crate::preferences::panels_of(&[
                ("shell.panels.left.enabled", json!(true)),
                ("shell.panels.left.width_pct", json!(30)),
            ]))
            .unwrap();
        state.fit_panel("o", "left", None, 0.0);
        assert_eq!(state.panel("o", "left").snapshot().thickness_px, 461.0);
        state.fit_panel("o", "left", None, 900.0);
        assert_eq!(state.panel("o", "left").snapshot().thickness_px, 900.0);
        state.fit_panel("o", "left", None, 0.0);
        assert_eq!(state.panel("o", "left").snapshot().thickness_px, 461.0);
    }

    #[test]
    fn right_panel_shrinks_after_wide_scene() {
        let mut state = State::new();
        state.outputs = json!({"o":{"name":"o","width":1920,"height":1080}});
        state.input("o", "right", PanelInput::Pin);
        let shared = Arc::new(Mutex::new(state));
        let (send, _receive) = tokio::sync::mpsc::unbounded_channel();
        let mut program = Program {
            edge: "right".into(),
            state: shared.clone(),
            send,
            views: BTreeMap::new(),
            last: BTreeMap::new(),
            cold: false,
            surface_origins: BTreeMap::new(),
            cold_frame: false,
        };
        let info = SurfaceInfo {
            output: Some("o".into()),
            width: 440,
            height: 1080,
            scale: 1.0,
        };
        let ctx = egui::Context::default();
        for (accepted_at, name, width, expected) in [(1, "wide", 880, 880), (2, "narrow", 380, 440)]
        {
            let source = format!(
                "---\nscene: 1\nname: {name}\ncitizen: loader\nwindow: {{\"kind\":\"edge\",\"edge\":\"right\",\"panel\":\"{name}\",\"w\":{width}}}\n---\n```mix\nroot: {{widget: text, text: hello}}\n```\n"
            );
            let mount = SceneMount {
                output: "o",
                owner: "loader",
                accepted_at,
            };
            let mut state = shared.lock().unwrap();
            state
                .store
                .request_mounted(SceneCommand::Load, &source, &Value::Null, Some(&mount))
                .unwrap();
            state
                .selected
                .insert(("o".into(), "right".into()), name.into());
            drop(state);
            let presentation = program.presentation(&ctx, &info);
            assert!(presentation.visible);
            assert_eq!(presentation.size, Some((expected, 0)));
        }
    }
}
fn shell_edge(edge: &str) -> Option<edges::Edge> {
    Some(match edge {
        "left" => edges::Edge::Left,
        "right" => edges::Edge::Right,
        "top" => edges::Edge::Top,
        "bottom" => edges::Edge::Bottom,
        _ => return None,
    })
}

#[derive(PartialEq)]
struct PanelFit {
    scene: Option<String>,
    requested: f32,
    minimum: f32,
}

/// The names of a `services.registered` list.
fn roster_of(names: &Value) -> BTreeSet<String> {
    names
        .as_array()
        .map(|names| {
            names
                .iter()
                .filter_map(|name| name.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

struct State {
    bus_connected: Option<bool>,
    bus_outage_warned: bool,
    window_menu: Option<Arc<window_menu::Popup>>,
    window_menu_wake: Option<Arc<dyn Fn() + Send + Sync>>,
    panel_seats: BTreeMap<Key, String>,
    window_previews: bool,
    /// The `new` roster of the last `services.registered` notice that
    /// carried `reregistered`, or none since a reconnect or a gap.
    roster: Option<BTreeSet<String>>,
    thumbnails: crate::thumbnails::Shared,
    panel_generation: String,
    panel_revision: u64,
    panel_signature: Value,
    panel_preferences: Value,
    settings_snapshot: Option<settings::Snapshot>,
    mode_writes: Vec<mode::Pending>,
    mode_flight: Option<mode::Flight>,
    mode_refresh: bool,
    mode_seq: u64,
    scene_mode_owner: Option<String>,
    scene_modes: BTreeMap<String, PanelMode>,
    scene_mode_flight: Option<mode::Pending>,
    panel_pending: bool,
    store: SceneStore,
    panels: BTreeMap<Key, PanelStateMachine>,
    panel_fits: BTreeMap<Key, PanelFit>,
    contexts: BTreeMap<Key, egui::Context>,
    layouts: readback::Layouts,
    wakes: Vec<Arc<dyn Fn() + Send + Sync>>,
    started: Instant,
    look: Option<Arc<appearance::Look>>,
    look_revision: u64,
    corner_events: u64,
    corner_phases: Vec<String>,
    // Each seat has one corner detector. Keep its output name and corner.
    engaged_corners: EngagedCorners,
    outputs: Value,
    publish: Vec<String>,
    hover: Value,
    tips: BTreeMap<String, (String, view::tip::TipAt)>,
    preferences: crate::preferences::Preferences,
    selected: BTreeMap<Key, String>,
    holds: BTreeMap<Key, PanelHold>,
    autofocus_events: AutofocusEvents,
    autofocus: BTreeMap<Key, PanelAutofocus>,
    keyboard_requested: BTreeSet<Key>,
    keyboard_releases: BTreeMap<Key, Option<u32>>,
    page_keyboard_returns: BTreeMap<Key, Option<u32>>,
    closing_notes: BTreeSet<String>,
    notes_reveals: BTreeMap<String, toast::NotesReveal>,
    visible_toast_cards: BTreeSet<String>,
    /// Target, mapping and thickness of the right panel, per output, as last
    /// presented: a toast beside it follows the panel.
    right_motion: BTreeMap<String, (f32, bool, f32)>,
    errors: BTreeMap<String, String>,
    bus_wake: Arc<tokio::sync::Notify>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PanelAutofocus {
    Reveal(PanelAutofocusRequest),
    Requested(PanelAutofocusRequest),
    Granted,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PanelAutofocusRequest {
    ticket: u64,
    deadline: Instant,
    release_on_failure: bool,
}

const AUTOFOCUS_EVENT_AGE: Duration = Duration::from_secs(3);

struct AutofocusEvent {
    source: Key,
    deadline: Instant,
}

#[derive(Default)]
struct AutofocusEvents(BTreeMap<String, AutofocusEvent>);

impl AutofocusEvents {
    fn note(&mut self, ctx: &egui::Context, citizen: &str, body: &Value, source: Option<&Key>) {
        if toolkit::drive::input_request(ctx).is_some() || toolkit::layer::other_seat_input(ctx) {
            self.0.remove(citizen);
        } else if matches!(body["kind"].as_str(), Some("click" | "submit" | "context"))
            && let Some(source) = source
        {
            self.0.retain(|name, _| name == citizen);
            self.0.insert(
                citizen.into(),
                AutofocusEvent {
                    source: source.clone(),
                    deadline: Instant::now() + AUTOFOCUS_EVENT_AGE,
                },
            );
        }
    }

    fn from_edge(&self, key: &Key) -> bool {
        self.0
            .values()
            .any(|event| &event.source == key && event.deadline > Instant::now())
    }

    fn take(&mut self, citizen: &str) -> Option<Instant> {
        self.0
            .remove(citizen)
            .map(|event| event.deadline)
            .filter(|deadline| *deadline > Instant::now())
    }
}

struct PanelHold {
    owner: String,
    page: Option<String>,
    anchor: Option<(f64, f64)>,
    opened_at: u64,
}

async fn panel_keyboard(
    state: &Shared,
    client: &bus::SupervisedClient,
    comp: &str,
    key: Key,
    ticket: Option<u64>,
    release_serial: Option<u32>,
) {
    if let Some(ticket) = ticket {
        let mut state = state.lock().unwrap();
        if !matches!(state.autofocus.get(&key),
            Some(PanelAutofocus::Requested(request)) if request.ticket == ticket && request.deadline > Instant::now())
        {
            finish_panel_autofocus(&mut state, key, ticket, false);
            return;
        }
    }
    let (output, edge) = &key;
    let generation = client.connection_generation();
    let mut args = json!({"output":output,"edge":edge,"surface":format!("viu-panel-{edge}"),
        "acquire":ticket.is_some(),"generation":generation});
    if let Some(serial) = release_serial {
        args["release_serial"] = json!(serial);
    }
    let args = args.to_string();
    loop {
        let reply = client
            .call_with_headers_raw_within(
                comp,
                "comp.panel.focus",
                &BTreeMap::new(),
                &args,
                Duration::from_secs(1),
            )
            .await;
        let body = reply
            .as_ref()
            .ok()
            .and_then(|(_, body, _)| serde_json::from_str::<Value>(body).ok());
        if let Some(ticket) = ticket {
            let granted =
                matches!(reply, Ok((0, _, _))) && body.is_some_and(|v| v["accepted"] == true);
            finish_panel_autofocus(&mut state.lock().unwrap(), key, ticket, granted);
            return;
        }
        // A busy reply refused admission, so the release still needs sending.
        if !body.is_some_and(|v| v["error"] == "busy")
            || client.connection_generation() != generation
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn finish_panel_autofocus(state: &mut State, key: Key, ticket: u64, granted: bool) {
    let Some(PanelAutofocus::Requested(request)) = state.autofocus.get(&key).copied() else {
        return;
    };
    if request.ticket != ticket {
        return;
    }
    if granted {
        state.autofocus.insert(key.clone(), PanelAutofocus::Granted);
        if let Some(ctx) = state.contexts.get(&key) {
            ctx.request_repaint();
        }
        state.wake();
    } else {
        state.autofocus.remove(&key);
        if request.release_on_failure {
            state.release_panel_keyboard(&key);
            if let Some(ctx) = state.contexts.get(&key) {
                ctx.request_repaint();
            }
            state.wake();
        }
    }
}
fn is_bar(edge: &str) -> bool {
    matches!(edge, "top" | "bottom")
}

// A close without a serial must never turn a guarded return into an
// unconditional one. Wayland serials wrap at the end of the u32 range.
fn newest_release(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    match (a, b) {
        (Some(a), Some(b)) if b.wrapping_sub(a) < 1 << 31 => Some(b),
        _ => a.or(b),
    }
}

fn queue_release(queue: &mut BTreeMap<Key, Option<u32>>, key: Key, serial: Option<u32>) {
    let waiting = queue.entry(key).or_default();
    *waiting = newest_release(*waiting, serial);
}

impl State {
    fn page_held(&self, output: &str) -> bool {
        self.holds
            .iter()
            .any(|((target, _), hold)| target == output && hold.page.is_some())
    }

    fn release_panel_keyboard(&mut self, key: &Key) {
        if self.keyboard_requested.remove(key) {
            self.keyboard_releases.entry(key.clone()).or_default();
        }
    }

    fn panel_anchor(&self, output: &str, edge: &str) -> Option<(f64, f64)> {
        self.holds.get(&(output.into(), edge.into()))?.anchor
    }

    fn held_scene(&self, output: &str, edge: &str, hold: &PanelHold) -> Option<String> {
        let page = hold.page.as_ref()?;
        let (name, content) = self.content(output, edge)?;
        (mount::page_id(&content.tree) == *page).then_some(name)
    }

    fn escape_edge(&mut self, output: &str, edge: &str) -> Option<String> {
        let mode = self.panel(output, edge).snapshot().mode;
        let bar = is_bar(edge);
        if !bar
            && let Some(hold) = self.holds.get(&(output.into(), edge.into()))
            && let Some(scene) = self.held_scene(output, edge, hold)
        {
            return Some(scene);
        }
        if bar {
            // Keyboard focus can stay on the bar when a popup opens.
            let popup = self
                .holds
                .iter()
                .filter(|((target_output, _), _)| target_output == output)
                .filter_map(|((_, target_edge), hold)| {
                    self.held_scene(output, target_edge, hold)
                        .map(|scene| (hold.opened_at, scene))
                })
                .max_by_key(|(opened_at, _)| *opened_at);
            if let Some((_, scene)) = popup {
                return Some(scene);
            }
        }
        if mode == PanelMode::Hidden {
            self.input(output, edge, PanelInput::Escape);
        } else if !bar {
            self.input(output, edge, PanelInput::SetMode(PanelMode::Hidden));
        }
        None
    }

    fn output_geometry(&self, output: &str) -> Option<edges::LogicalSize> {
        let row = self
            .outputs
            .as_object()?
            .values()
            .find(|r| r["name"] == output)?;
        edges::LogicalSize::new(
            row["width"].as_f64()? as f32,
            row["height"].as_f64()? as f32,
        )
        .ok()
    }

    fn requested_px(&self, output: &str, edge: &str) -> Option<f32> {
        let record = self.preferences.record(shell_edge(edge)?)?;
        Some(
            record
                .preference
                .requested_px(self.output_geometry(output)?),
        )
    }
    fn new() -> Self {
        use settings::view::View;
        Self {
            bus_connected: None,
            bus_outage_warned: false,
            window_menu: None,
            window_menu_wake: None,
            panel_seats: BTreeMap::new(),
            window_previews: false,
            roster: None,
            thumbnails: Default::default(),
            panel_generation: std::fs::read_to_string("/proc/sys/kernel/random/uuid")
                .expect("random host incarnation token")
                .trim()
                .to_owned(),
            panel_revision: 0,
            panel_signature: Value::Null,
            panel_preferences: Value::Null,
            settings_snapshot: None,
            mode_writes: Vec::new(),
            mode_flight: None,
            mode_refresh: false,
            mode_seq: 0,
            scene_mode_owner: None,
            scene_modes: BTreeMap::new(),
            scene_mode_flight: None,
            panel_pending: false,
            store: SceneStore::default(),
            panels: BTreeMap::new(),
            panel_fits: BTreeMap::new(),
            contexts: BTreeMap::new(),
            layouts: Default::default(),
            wakes: Vec::new(),
            started: Instant::now(),
            look: None,
            look_revision: 0,
            corner_events: 0,
            corner_phases: Vec::new(),
            engaged_corners: BTreeMap::new(),
            outputs: Value::Null,
            publish: Vec::new(),
            hover: Value::Null,
            tips: BTreeMap::new(),
            selected: BTreeMap::new(),
            holds: BTreeMap::new(),
            autofocus_events: AutofocusEvents::default(),
            autofocus: BTreeMap::new(),
            keyboard_requested: BTreeSet::new(),
            keyboard_releases: BTreeMap::new(),
            page_keyboard_returns: BTreeMap::new(),
            closing_notes: BTreeSet::new(),
            notes_reveals: BTreeMap::new(),
            visible_toast_cards: BTreeSet::new(),
            right_motion: BTreeMap::new(),
            errors: BTreeMap::new(),
            bus_wake: Arc::new(tokio::sync::Notify::new()),
            preferences: crate::preferences::Preferences::prepare(&settings::view::Panels::of(
                &Default::default(),
            ))
            .expect("embedded panel defaults"),
        }
    }
    fn wake(&self) {
        if self.window_menu.is_some() {
            self.wake_window_menu();
        }
        for wake in &self.wakes {
            wake();
        }
        for ctx in self.contexts.values() {
            ctx.request_repaint();
        }
    }
    fn set_bus_connected(&mut self, connected: bool) {
        if self.bus_connected != Some(connected) {
            self.bus_connected = Some(connected);
            self.bus_outage_warned = false;
            if !connected {
                self.engaged_corners.clear();
                self.autofocus_events.0.clear();
            }
            self.wake();
        }
    }

    fn update_corners(&mut self, update: impl FnOnce(&mut EngagedCorners)) {
        // One seat can move between outputs, or join another on the same one.
        // Compare only the requested tips whose visibility depends on a corner.
        let hidden = |corners: &EngagedCorners| {
            self.tips
                .keys()
                .filter(|output| corners.values().any(|(o, _)| o == *output))
                .collect::<BTreeSet<_>>()
        };
        let before = hidden(&self.engaged_corners);
        update(&mut self.engaged_corners);
        if before != hidden(&self.engaged_corners) {
            self.wake();
        }
    }

    /// A `services.registered` notice. True when the compositor must be read
    /// again in full.
    ///
    /// noded's `reregistered` names the present services that registered
    /// again since its last notice. A restart inside its cap leaves the
    /// compositor in both lists, so only the field shows it; with the field
    /// the compositor is read again only if it arrived or is listed. Arrival
    /// is judged against the roster the shell itself last applied, never the
    /// notice's `old`: a subscriber that read mid-burst never saw that state.
    /// Until a notice follows a reconnect or a gap there is no such roster,
    /// and `old` stands in: the full resync covered everything. Without the
    /// field (an older noded), or with a gap, every notice is a resync, as
    /// before.
    fn registry_changed(&mut self, comp: &str, body: &Value, gap: bool) -> bool {
        let registered = body["path"] == "services.registered";
        if !registered && !gap {
            // Another noded property: it says nothing about the roster.
            return false;
        }
        if registered && let Some(names) = body["new"].as_array() {
            self.release_absent_holders(names);
        }
        let contains = |names: &Value| {
            names
                .as_array()
                .is_some_and(|names| names.iter().any(|name| name == comp))
        };
        let present = registered && contains(&body["new"]);
        let again = if gap || !registered {
            None
        } else {
            body["reregistered"].as_array()
        };
        let (was_present, resync) = match again {
            Some(again) => {
                // Until a notice follows a reconnect or a gap there is no
                // roster of the shell's own: `old` stands in for it. An
                // absent compositor then counts as one that left, as the
                // resync may have read it inside a burst `old` never shows.
                let was_present = match &self.roster {
                    Some(names) => names.contains(comp),
                    None => !present || contains(&body["old"]),
                };
                self.roster = Some(roster_of(&body["new"]));
                (
                    was_present,
                    present && (!was_present || again.iter().any(|name| name == comp)),
                )
            }
            None => {
                self.forget_roster();
                let was_present = registered && contains(&body["old"]);
                (was_present, present || gap)
            }
        };
        // A resync decides previews again; a departure drops them. A listed
        // restart resyncs, and an unrelated registration touches nothing.
        if resync || (was_present && !present) {
            self.window_previews = false;
        }
        // A coalesced restart looks like an unrelated registration when the
        // compositor stays in both lists. Clearing then would show a waiting
        // tip under a live corner. Keep it hidden until a gap or membership change.
        if gap || present != was_present {
            self.update_corners(BTreeMap::clear);
        }
        resync
    }

    /// A reconnect or a gap: the full resync covers every present service,
    /// and the next notice has no roster of the shell's own to judge by.
    fn forget_roster(&mut self) {
        self.roster = None;
    }

    fn sync_outputs(&mut self, outputs: Value) {
        if self.outputs != outputs {
            self.outputs = outputs;
            self.outputs_changed();
        }
    }

    fn outputs_changed(&mut self) {
        self.engaged_corners.retain(|_, (output, _)| {
            self.outputs
                .as_object()
                .is_some_and(|rows| rows.values().any(|row| row["name"] == *output))
        });
        self.observe_panels();
        self.wake();
    }

    fn project_bus_outage(&mut self, name: &str, content: &mut Arc<Content>) {
        let Some(down) = content.tree.model.get("bus_activity_down") else {
            return;
        };
        let entry = self.store.scene(name).expect("selected panel scene");
        // Keep the loader's last activity model ready for reconnect.
        let diagnostics = match scene::bindings::reevaluate(
            &content.tree,
            &entry.bindings,
            "model.bus_activity",
            down,
        ) {
            Ok(result) => {
                Arc::make_mut(content).tree = result.tree;
                result.diagnostics
            }
            Err(diagnostics) => diagnostics,
        };
        if !diagnostics.is_empty() && !self.bus_outage_warned {
            eprintln!("viu: {name} Bus outage model diagnostics: {diagnostics:?}");
            self.bus_outage_warned = true;
        }
    }
    fn panel(&mut self, output: &str, edge: &str) -> &mut PanelStateMachine {
        let key = (output.into(), edge.into());
        if !self.panels.contains_key(&key) {
            let panel = self.fresh_panel(edge, self.output_geometry(output));
            self.panels.insert(key.clone(), panel);
        }
        self.panels.get_mut(&key).unwrap()
    }
    fn fresh_panel(&self, edge: &str, geometry: Option<edges::LogicalSize>) -> PanelStateMachine {
        let pref = shell_edge(edge)
            .and_then(|edge| self.preferences.record(edge))
            .map(|r| r.preference);
        let thickness = Self::requested_thickness(pref, edge, geometry);
        let mut model = PanelStateMachine::new(
            PanelConfig::new(
                thickness,
                Duration::from_millis(800),
                Duration::from_millis(200),
            )
            .unwrap(),
            Duration::ZERO,
        )
        .unwrap();
        model.set_holder_plane(true, Duration::ZERO).unwrap();
        model
            .apply(
                Duration::ZERO,
                PanelInput::SetMode(self.stored_mode(edge).unwrap_or(PanelMode::Hidden)),
            )
            .unwrap();
        model
    }
    fn requested_thickness(
        preference: Option<edges::PanelPreference>,
        edge: &str,
        geometry: Option<edges::LogicalSize>,
    ) -> f32 {
        let thickness = preference
            .and_then(|p| {
                if p.is_percentage() {
                    geometry.map(|g| p.requested_px(g))
                } else {
                    Some(p.thickness())
                }
            })
            .unwrap_or_else(|| {
                if edge == "left" || edge == "right" {
                    440.0
                } else {
                    40.0
                }
            });
        // Preferences are validated at admission; keep read-time fallback
        // construction safe even if an older preference escaped that boundary.
        if thickness.is_finite() {
            thickness.clamp(1.0, 2048.0)
        } else {
            40.0
        }
    }
    fn release_absent_holders(&mut self, names: &[Value]) {
        let gone: Vec<_> = self
            .holds
            .iter()
            .filter(|(_, hold)| !names.contains(&json!(hold.owner)))
            .map(|(key, _)| key.clone())
            .collect();
        for (output, edge) in gone {
            self.holds.remove(&(output.clone(), edge.clone()));
            self.input(&output, &edge, PanelInput::Hold(false));
        }
    }
    fn panel_fit(&self, output: &str, edge: &str, scene: Option<String>, minimum: f32) -> PanelFit {
        let preference = shell_edge(edge)
            .and_then(|e| self.preferences.record(e))
            .map(|r| r.preference);
        let requested = Self::requested_thickness(preference, edge, self.output_geometry(output));
        PanelFit {
            scene,
            requested,
            minimum,
        }
    }

    fn fitted_thickness(&self, output: &str, edge: &str, fit: &PanelFit) -> f32 {
        let key = (output.into(), edge.into());
        if self.panel_fits.get(&key) == Some(fit)
            && let Some(panel) = self.panels.get(&key)
        {
            return panel.snapshot().thickness_px.max(fit.minimum);
        }
        fit.requested.max(fit.minimum)
    }

    fn fit_panel(&mut self, output: &str, edge: &str, scene: Option<String>, minimum: f32) {
        let key = (output.into(), edge.into());
        let has_scene = scene.is_some();
        let fit = self.panel_fit(output, edge, scene, minimum);
        // Keep live resizes across frames with the same sizing inputs.
        let changed = self
            .panel_fits
            .get(&key)
            .map_or(has_scene, |previous| previous != &fit);
        let thickness = self.fitted_thickness(output, edge, &fit);
        self.panel_fits.insert(key, fit);
        let model = self.panel(output, edge);
        if changed || model.snapshot().thickness_px < minimum {
            let _ = model.restore_thickness(thickness);
        }
    }
    fn input(&mut self, output: &str, edge: &str, input: PanelInput) {
        self.input_at(output, edge, input, Some(mode::Source::human()));
    }
    fn input_at(
        &mut self,
        output: &str,
        edge: &str,
        input: PanelInput,
        source: Option<mode::Source>,
    ) {
        let explicit = mode::explicit(input);
        let page = explicit.then(|| self.edge_page(output, edge)).flatten();
        let page_output = page.as_ref().map_or(output, |(name, _)| name.as_str());
        if explicit && self.holds.contains_key(&(page_output.into(), edge.into())) {
            return;
        }
        let before = self.panel(output, edge).snapshot();
        let now = self.started.elapsed();
        let _ = self.panel(output, edge).apply(now, input);
        let after = self.panel(output, edge).snapshot();
        if edge == "right"
            && before.target_fraction == 0.0
            && after.target_fraction > 0.0
            && self.notes_selected(output)
        {
            toast::begin_handover(self, output);
        }
        let (before, after) = (before.mode, after.mode);
        if before != after {
            self.panel_seats
                .insert((output.into(), edge.into()), "human".into());
        }
        if (before != after
            || (matches!(
                input,
                PanelInput::SetMode(_) | PanelInput::Pin | PanelInput::Dock
            ) && self.stored_mode(edge) != Some(after)
                && !self.protected_mode(edge)
                && !self
                    .mode_flight
                    .as_ref()
                    .is_some_and(|f| f.saves(edge, after))))
            && explicit
            && let Some(source) = source
            && (self.mode_owner(edge) != mode::Owner::Scenes || page.is_some())
            && let Some(id) = self.resolve_output(Some(output))
        {
            let page = page.map_or_else(String::new, |(_, page)| page);
            mode::queue(self, edge, id, page, before, after, source);
        }
        self.observe_panels();
        self.bus_wake.notify_one();
        self.wake();
    }
    fn content(&self, output: &str, edge: &str) -> Option<(String, Arc<Content>)> {
        let effective = self.effective_page(output, edge);
        self.content_for_page(output, edge, effective.as_deref())
    }

    fn content_for_page(
        &self,
        output: &str,
        edge: &str,
        page: Option<&str>,
    ) -> Option<(String, Arc<Content>)> {
        self.store
            .scenes()
            .filter_map(|(name, entry)| {
                let tree = entry.tree();
                if mount::is_dialog(tree) || mount::is_toast(tree) || self.page_edge(tree) != edge {
                    return None;
                }
                let id = mount::page_id(tree);
                if page.is_some_and(|page| page != id) {
                    return None;
                }
                let seat = self.store.pages().seat(&id)?;
                if seat.output != output && seat.output != comp_model::snapshot::output_key(output)
                {
                    return None;
                }
                Some((
                    seat.accepted_at,
                    name.to_owned(),
                    Arc::new(Content {
                        tree: tree.clone(),
                        lists: entry.prepared().clone(),
                        revision: entry.revision(),
                        frame: None,
                        dialog: false,
                    }),
                ))
            })
            .min_by_key(|(accepted, name, _)| (*accepted, name.to_string()))
            .map(|(_, name, content)| (name, content))
    }

    fn bar_inset(&self, output: &str, edge: edges::Edge, respect_reservation: bool) -> i32 {
        let name = edge.as_str();
        let Some(panel) = self.panels.get(&(output.into(), name.into())) else {
            return 0;
        };
        let snap = panel.snapshot();
        if !snap.mapped
            || self.effective_page(output, name).is_none()
            || (respect_reservation && self.bar_reservation(output, edge) > 0.0)
        {
            return 0;
        }
        let gap = self
            .preferences
            .record(edge)
            .map_or(0, |r| r.preference.gap().min(i32::MAX as u32) as i32);
        // Keep popups clear of the full bar while it opens or closes.
        (snap.thickness_px as i32).saturating_add(gap)
    }

    /// The compositor adds this inset before applying a side panel's margin.
    fn bar_reservation(&self, output: &str, edge: edges::Edge) -> f32 {
        let name = edge.as_str();
        let Some(panel) = self.panels.get(&(output.into(), name.into())) else {
            return 0.0;
        };
        let gap = self
            .preferences
            .record(edge)
            .map_or(0, |r| r.preference.gap());
        let active = self.effective_page(output, name).is_some();
        edges::panel_layout(edge, &panel.snapshot(), gap, active).reserved_px
    }

    fn panel_layout(
        &self,
        output: &str,
        edge: edges::Edge,
        snap: &edges::PanelSnapshot,
        active: bool,
    ) -> edges::PanelLayout {
        self.panel_layout_for(
            output,
            edge,
            snap,
            active,
            edge == edges::Edge::Right && self.notes_selected(output),
        )
    }

    fn panel_layout_for(
        &self,
        output: &str,
        edge: edges::Edge,
        snap: &edges::PanelSnapshot,
        active: bool,
        notes: bool,
    ) -> edges::PanelLayout {
        let gap = self
            .preferences
            .record(edge)
            .map_or(0, |r| r.preference.gap());
        let mut geometry = *snap;
        if notes {
            // Keep the notification card at its destination during the fade.
            geometry.visible_fraction = 1.0;
        }
        let mut layout = edges::panel_layout(edge, &geometry, gap, active);
        if matches!(edge, edges::Edge::Left | edges::Edge::Right) {
            // Every side page starts under the top bar (and ends above the
            // bottom one), so switching pages never moves the frame. A
            // reserving bar's inset already comes from the compositor,
            // outside these margins; this clears bars over the usable area.
            self.clear_overlay_bars(output, &mut layout.margin);
        }
        layout
    }

    fn clear_overlay_bars(&self, output: &str, margin: &mut (i32, i32, i32, i32)) {
        margin.0 = margin
            .0
            .saturating_add(self.bar_inset(output, edges::Edge::Top, true));
        margin.2 = margin
            .2
            .saturating_add(self.bar_inset(output, edges::Edge::Bottom, true));
    }

    fn notes_selected(&self, output: &str) -> bool {
        self.effective_page(output, "right").as_deref() == Some("scene-notes")
    }

    fn notes_motion(&self, output: &str) -> Option<edges::PanelSnapshot> {
        if !self.notes_selected(output) {
            return None;
        }
        let snap = self
            .panels
            .get(&(output.into(), "right".into()))?
            .snapshot();
        snap.mapped.then_some(snap)
    }

    fn clear_panel_tip(&mut self, output: &str, edge: &str) {
        if self
            .tips
            .get(output)
            .is_some_and(|(owner, _)| owner == edge)
        {
            self.tips.remove(output);
            self.wake();
        }
    }

    fn panel_tip_origin(&self, output: &str, name: &str, size: (f32, f32)) -> egui::Vec2 {
        if let Some((x, y)) = self.panel_anchor(output, name) {
            return egui::vec2(x.round() as f32, y.round() as f32);
        }
        let edge = shell_edge(name).expect("panel edge");
        let Some(panel) = self.panels.get(&(output.into(), name.into())) else {
            return egui::Vec2::ZERO;
        };
        let snap = panel.snapshot();
        let (top, right, bottom, left) = self.panel_layout(output, edge, &snap, true).margin;
        let side_top = || top as f32 + self.bar_reservation(output, edges::Edge::Top);
        match edge {
            edges::Edge::Top => egui::vec2(left as f32, top as f32),
            edges::Edge::Bottom => {
                egui::vec2(left as f32, size.1 - snap.thickness_px - bottom as f32)
            }
            edges::Edge::Left => egui::vec2(left as f32, side_top()),
            edges::Edge::Right => egui::vec2(size.0 - snap.thickness_px - right as f32, side_top()),
        }
    }
}
enum Outgoing {
    BarPick(window_menu::BarPick),
    ReadMenu(std::sync::Weak<window_menu::Popup>),
    PickApp(std::sync::Weak<window_menu::Popup>, Value),
    #[cfg(test)]
    Checkpoint(tokio::sync::oneshot::Sender<()>),
    Fire(String, String, Value),
    SceneInput(String, String, Value, &'static str, Option<PressedEdge>),
    Register(String, String),
    PanelAcquire(Key, u64),
    PanelRelease(Key, Option<u32>),
    #[cfg(test)]
    Mode(String, String, String),
    Presented(String, String, u64),
    Frame(String, u32),
}

/// Output and edge of a scene input, and the serial of the press behind it.
type PressedEdge = (String, String, Option<u32>);

// Classify at the event's egui pass, before the Bus task drains the channel.
fn scene_input(
    ctx: &egui::Context,
    to: &str,
    command: &str,
    mut body: Value,
    panel: Option<(&str, &str)>,
) -> Outgoing {
    let input =
        if toolkit::drive::input_request(ctx).is_some() || toolkit::layer::other_seat_input(ctx) {
            "bus"
        } else {
            "physical"
        };
    if input == "physical"
        && panel.is_some()
        && matches!(body["kind"].as_str(), Some("click" | "submit"))
        && let Some(serial) =
            toolkit::layer::activation_serial(ctx, body["activation"] == "pointer")
    {
        body["release_serial"] = json!(serial);
    }
    Outgoing::SceneInput(
        to.into(),
        command.into(),
        body,
        input,
        panel.map(|(output, edge)| {
            let serial = toolkit::layer::press_serial(ctx);
            (output.into(), edge.into(), serial)
        }),
    )
}

#[test]
fn scene_input_follows_the_pass_that_clicked_the_button() {
    let ctx = egui::Context::default();
    toolkit::drive::install(&ctx, "shell");
    let mut clicked = false;
    for frame in 0..12 {
        ctx.run_ui(egui::RawInput::default(), |ui| {
            if ui.button("Choose").clicked() {
                let event =
                    scene_input(ui.ctx(), "scene", "choose", json!({}), Some(("out", "top")));
                assert!(matches!(event, Outgoing::SceneInput(_, _, _, "bus", _)));
                clicked = true;
            }
        })
        .drop_without_applying_deltas();
        let _answers = toolkit::drive::logic(&ctx);
        if frame == 2 {
            let args = json!({"label": "Choose"});
            assert!(toolkit::drive::request(&ctx, 1, "ui.click", &args).is_none());
        }
    }
    assert!(clicked);
    let event = scene_input(&ctx, "scene", "choose", json!({}), Some(("out", "top")));
    assert!(matches!(
        event,
        Outgoing::SceneInput(_, _, _, "physical", _)
    ));
}

/// Each surface projects a little local state into the authored content
/// (the Bus indicator or the toast scroll target). Only acknowledge what
/// was applied. A new look or projection can make a refused revision usable.
struct SurfaceView<P> {
    name: String,
    view: SceneUi,
    look_revision: u64,
    projection: P,
    refused: Option<(u64, u64, P)>,
}

impl<P: Copy + Eq> SurfaceView<P> {
    fn mount<'a>(
        slot: std::collections::btree_map::Entry<'a, String, Self>,
        ctx: &egui::Context,
        name: &str,
        content: Arc<Content>,
        look: Option<Arc<appearance::Look>>,
        look_revision: u64,
        projection: P,
    ) -> &'a mut Self {
        let create = || {
            let mut view = SceneUi::with_session(content.clone(), look.clone());
            view.setup(ctx);
            Self {
                name: name.into(),
                view,
                look_revision,
                projection,
                refused: None,
            }
        };
        let entry = slot.or_insert_with(create);
        if entry.name != name {
            *entry = create();
        } else {
            entry.sync(content, look, look_revision, projection);
        }
        entry
    }

    fn needs_content(&self, revision: u64, look_revision: u64, projection: P) -> bool {
        (self.view.revision() != revision || self.projection != projection)
            && self.refused != Some((revision, look_revision, projection))
    }

    fn sync(
        &mut self,
        content: Arc<Content>,
        look: Option<Arc<appearance::Look>>,
        look_revision: u64,
        projection: P,
    ) {
        let key = (content.revision, look_revision, projection);
        let replace = self.needs_content(content.revision, look_revision, projection);
        let restyle = self.look_revision != look_revision;
        if self.refused == Some(key) || !(replace || restyle) {
            return;
        }
        let appearance = restyle.then_some(look).flatten();
        if self
            .view
            .refresh(replace.then_some(content), appearance.clone())
        {
            self.refused = None;
            self.look_revision = look_revision;
            self.projection = projection;
        } else {
            self.refused = Some(key);
            // The new content may be the only problem. Keep the previous
            // revision interactive and give it the pending look immediately.
            if replace && appearance.is_some() && self.view.refresh(None, appearance) {
                self.look_revision = look_revision;
            }
        }
    }
}

struct Program {
    edge: String,
    state: Shared,
    send: tokio::sync::mpsc::UnboundedSender<Outgoing>,
    views: BTreeMap<String, SurfaceView<bool>>,
    last: BTreeMap<String, (String, u64)>,
    surface_origins: BTreeMap<String, egui::Vec2>,
    cold: bool,
    cold_frame: bool,
}

#[cfg(test)]
mod notes_handover_tests {
    use super::*;

    fn right_panel() -> Program {
        let mut state = State::new();
        state.outputs = json!({"o_test":{"name":"test","width":1280,"height":864}});
        toast::tests::load_handover(&mut state, json!("7"));
        let (send, _) = tokio::sync::mpsc::unbounded_channel();
        Program {
            edge: "right".into(),
            state: Arc::new(Mutex::new(state)),
            send,
            views: BTreeMap::new(),
            last: BTreeMap::new(),
            cold: false,
            surface_origins: BTreeMap::new(),
            cold_frame: false,
        }
    }

    fn hold_notes(state: &mut State, held: bool) {
        let command = bus::IncomingCommand {
            generation: 0,
            from: "loader".into(),
            command: "shell.panel.hold".into(),
            id: None,
            args: json!({}),
            body: "{}".into(),
            headers: BTreeMap::new(),
        };
        let (rc, reply) = dispatch_inner(
            state,
            "shell",
            &command,
            &json!({"output":"o_test","edge":"right","owner":"loader","held":held,"page":"scene-notes"}),
        );
        assert_eq!(rc, 0, "{reply}");
    }

    #[tokio::test]
    async fn edge_layout_uses_the_presented_panel_origin() {
        let mut panel = right_panel();
        {
            let mut state = panel.state.lock().unwrap();
            state
                .store
                .set_toast_visible("toast", false, "o_test", None)
                .unwrap();
            hold_notes(&mut state, true);
        }
        let ctx = egui::Context::default();
        panel.setup(&ctx);
        let info = SurfaceInfo {
            output: Some("test".into()),
            width: 380,
            height: 864,
            scale: 2.0,
        };
        let presentation = panel.presentation(&ctx, &info);
        assert!(presentation.visible);
        let (_, right, _, _) = presentation.margin.unwrap();
        let draw = |panel: &mut Program| {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(info.width as f32, info.height as f32),
                    )),
                    ..Default::default()
                },
                |ui| panel.show(ui, &info),
            )
            .drop_without_applying_deltas();
        };
        draw(&mut panel);
        panel.presented(&info);
        // The frame should still be captured without the legacy menu temporary.
        ctx.data_mut(|data| {
            data.remove::<egui::Vec2>(egui::Id::unique("viu.panel-menu-origin"));
        });
        let state = panel.state.clone();
        let pending = tokio::spawn(async move {
            readback::query(&state, &json!({"scene":"notes","output":"o_test"})).await
        });
        tokio::task::yield_now().await;
        draw(&mut panel);
        assert!(!pending.is_finished());
        panel.presented(&info);
        let (rc, reply) = pending.await.unwrap();
        assert_eq!(rc, 0, "{reply}");
        assert_eq!(reply["page"], "scene-notes");
        assert_eq!(reply["surface"]["x"], 1280.0 - 380.0 - f64::from(right));
        assert_eq!(reply["surface"]["width"], 380.0);
        assert_eq!(reply["scale"], 2.0);
    }

    #[test]
    fn handover_panel_takes_input_during_an_unpaired_open() {
        let mut panel = right_panel();
        {
            let mut state = panel.state.lock().unwrap();
            state
                .store
                .set_toast_visible("toast", false, "o_test", None)
                .unwrap();
            hold_notes(&mut state, true);
        }
        let info = SurfaceInfo {
            output: Some("test".into()),
            width: 380,
            height: 864,
            scale: 1.0,
        };
        let presentation = panel.presentation(&egui::Context::default(), &info);
        assert!(presentation.visible);
        assert!(
            !presentation.input_passthrough,
            "Notes owns input while opening without a toast"
        );
    }

    #[test]
    fn handover_panel_tracks_input_while_the_toast_is_visible() {
        let mut panel = right_panel();
        let mut toast = toast::tests::paired_toast(panel.state.clone());
        let panel_ctx = egui::Context::default();
        let toast_ctx = egui::Context::default();
        let info = SurfaceInfo {
            output: Some("test".into()),
            width: 380,
            height: 864,
            scale: 1.0,
        };
        {
            let mut state = panel.state.lock().unwrap();
            toast::tests::load_handover(&mut state, json!("6"));
            assert!(state.visible_toast_cards.is_empty());
        }
        assert!(toast.presentation(&toast_ctx, &info).visible);
        hold_notes(&mut panel.state.lock().unwrap(), true);
        let presentation = panel.presentation(&panel_ctx, &info);
        assert!(presentation.visible);
        assert!(
            presentation.input_passthrough,
            "the waiting panel passes input through while the toast owns it"
        );

        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let wake_count = wakes.clone();
        panel.set_waker(Arc::new(move || {
            wake_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }));
        panel
            .state
            .lock()
            .unwrap()
            .store
            .set_toast_visible("toast", false, "o_test", None)
            .unwrap();
        toast.presentation(&toast_ctx, &info);
        assert!(
            !panel.presentation(&panel_ctx, &info).input_passthrough,
            "the waiting panel takes input as soon as the toast card drops"
        );
        assert!(wakes.load(std::sync::atomic::Ordering::Relaxed) > 0);
    }

    #[test]
    fn a_panel_that_moves_on_its_own_timer_wakes_the_toast() {
        let mut panel = right_panel();
        let mut toast = toast::tests::paired_toast(panel.state.clone());
        let ctx = egui::Context::default();
        let info = SurfaceInfo {
            output: Some("test".into()),
            width: 380,
            height: 864,
            scale: 1.0,
        };
        {
            let mut state = panel.state.lock().unwrap();
            toast::tests::load_handover(&mut state, json!("7"));
            toast::tests::open_volume(&mut state, Duration::from_secs(1));
        }
        assert!(panel.presentation(&ctx, &info).visible);
        let beside = toast.presentation(&ctx, &info).margin.unwrap().1;
        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = wakes.clone();
        panel.set_waker(Arc::new(move || {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }));
        let woken = || wakes.load(std::sync::atomic::Ordering::Relaxed);
        panel.presentation(&ctx, &info);
        assert_eq!(woken(), 0, "a panel at rest wakes nobody");
        {
            // Straight to the model, as a timer does: State::input would wake.
            let mut state = panel.state.lock().unwrap();
            let now = state.started.elapsed();
            let model = state.panel("test", "right");
            model.apply(now, PanelInput::Hold(false)).unwrap();
            assert_eq!(model.snapshot().target_fraction, 0.0);
        }
        panel.presentation(&ctx, &info);
        assert!(woken() > 0, "the toast is told that the panel moves");
        toast::tests::advance(&mut panel.state.lock().unwrap(), Duration::from_millis(100));
        assert!(toast.presentation(&ctx, &info).margin.unwrap().1 < beside);
    }

    #[test]
    fn handover_close_then_reopen_starts_a_fresh_reveal() {
        let panel = right_panel();
        let mut state = panel.state.lock().unwrap();
        hold_notes(&mut state, true);
        // Advance without sleeping, then hold a new question over the closing page.
        let at = state.started.elapsed() + Duration::from_millis(250);
        state.started = Instant::now() - at;
        state.panel("test", "right").tick(at).unwrap();
        state.notes_reveals.remove("test");
        hold_notes(&mut state, false);
        assert!(state.closing_notes.contains("test"));
        assert!(state.notes_selected("test"));
        let closing = state.notes_motion("test").unwrap();
        assert_eq!(closing.target_fraction, 0.0);
        assert!(closing.visible_fraction > 0.0);
        toast::tests::show_question(&mut state, 8);
        hold_notes(&mut state, true);
        let opening = state.notes_motion("test").unwrap();
        assert_eq!(opening.target_fraction, 1.0);
        assert_eq!(toast::notes_fraction(&state, "test", &opening), 0.0);
    }

    #[test]
    fn removed_panel_drops_only_its_own_tip() {
        let mut panel = right_panel();
        let info = SurfaceInfo {
            output: Some("test".into()),
            width: 380,
            height: 864,
            scale: 1.0,
        };
        for edge in ["top", "right"] {
            let tip = view::TipAt {
                tip: view::Tip::default(),
                anchor: egui::Rect::ZERO,
            };
            panel
                .state
                .lock()
                .unwrap()
                .tips
                .insert("test".into(), (edge.into(), tip));
            panel.removed(&egui::Context::default(), &info);
            let state = panel.state.lock().unwrap();
            assert_eq!(state.tips.contains_key("test"), edge == "top");
        }
    }

    #[test]
    fn handover_panel_release_prunes_output_state() {
        let mut panel = right_panel();
        {
            let mut state = panel.state.lock().unwrap();
            hold_notes(&mut state, true);
            assert!(state.notes_reveals.contains_key("test"));
            hold_notes(&mut state, false);
            assert!(state.closing_notes.contains("test"));
        }
        let info = SurfaceInfo {
            output: Some("test".into()),
            width: 380,
            height: 864,
            scale: 1.0,
        };
        panel.removed(&egui::Context::default(), &info);
        let state = panel.state.lock().unwrap();
        assert!(
            !state.closing_notes.contains("test"),
            "output release drops the close pin"
        );
        assert!(
            !state.notes_reveals.contains_key("test"),
            "output release drops the reveal"
        );
    }
}

impl LayerProgram for Program {
    fn set_waker(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.state.lock().unwrap().wakes.push(wake);
    }
    fn setup(&mut self, ctx: &egui::Context) {
        toolkit::install(ctx, &toolkit::Theme::embedded());
        ctx.add_plugin(window_menu::SceneKeys::default());
    }
    fn frame_interval(&self) -> Duration {
        Duration::from_millis(16)
    }
    fn strict_frame_callbacks(&self) -> bool {
        true
    }
    fn presentation(&mut self, ctx: &egui::Context, info: &SurfaceInfo) -> LayerPresentation {
        let output = info.output.as_deref().unwrap_or("default");
        let mut state = self.state.lock().unwrap();
        let key = (output.into(), self.edge.clone());
        if let std::collections::btree_map::Entry::Vacant(entry) = state.contexts.entry(key.clone())
        {
            entry.insert(ctx.clone());
            let _ = self
                .send
                .send(Outgoing::Register(output.into(), self.edge.clone()));
        }
        let content = state.content(output, &self.edge);
        let has_content = content.is_some();
        let config = content
            .as_ref()
            .and_then(|(_, c)| mount::mount_config(&c.tree))
            .and_then(|mut config| {
                let lengths = state
                    .look
                    .as_ref()
                    .map(|look| viu::lengths::Lengths::new(&look.length_style));
                lengths
                    .as_ref()
                    .unwrap_or_else(|| viu::lengths::defaults())
                    .window(&mut config)
                    .ok()?;
                Some(config)
            });
        let popup = state
            .panel_anchor(output, &self.edge)
            .zip(state.output_geometry(output))
            .and_then(|((x, y), output)| {
                let config = config.as_ref()?;
                let w = config["w"]
                    .as_f64()?
                    .clamp(1.0, f64::from(output.width()).max(1.0)) as u32;
                let h = config["h"]
                    .as_f64()?
                    .clamp(1.0, f64::from(output.height()).max(1.0)) as u32;
                let x = x
                    .round()
                    .clamp(0.0, (f64::from(output.width()) - f64::from(w)).max(0.0));
                let y = y
                    .round()
                    .clamp(0.0, (f64::from(output.height()) - f64::from(h)).max(0.0));
                Some(((w, h), (y as i32, 0, 0, x as i32)))
            });
        let minimum = config
            .and_then(|c| {
                c[if self.edge == "left" || self.edge == "right" {
                    "w"
                } else {
                    "h"
                }]
                .as_f64()
            })
            .unwrap_or(0.0) as f32;
        let edge = shell_edge(&self.edge).expect("panel edge");
        let side = matches!(edge, edges::Edge::Left | edges::Edge::Right);
        let before_inset = if side {
            0
        } else {
            state.bar_inset(output, edge, false)
        };
        let now = state.started.elapsed();
        state.fit_panel(
            output,
            &self.edge,
            content.as_ref().map(|(name, _)| name.clone()),
            minimum,
        );
        let model = state.panel(output, &self.edge);
        let before = model.snapshot().mode;
        let _ = model.tick(now);
        let snap = model.snapshot();
        if model.wake() == PanelWake::Animate {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        if edge == edges::Edge::Right {
            // A hide delay ends on a timer of this surface, so nothing else
            // tells the toast that the panel has started to move.
            let motion = (snap.target_fraction, snap.mapped, snap.thickness_px);
            if state.right_motion.insert(output.into(), motion) != Some(motion)
                && state.store.toast_seat().is_some()
            {
                state.wake();
            }
        }
        state.layouts.visibility(
            &key,
            content
                .as_ref()
                .filter(|_| snap.mapped)
                .map(|(name, _)| name.as_str()),
        );
        let mode_changed = before != snap.mode;
        if edge == edges::Edge::Right && (!snap.mapped || snap.target_fraction > 0.0) {
            state.closing_notes.remove(output);
        }
        if edge == edges::Edge::Right {
            toast::advance_handover(&mut state, output, ctx);
        }
        let layout = state.panel_layout(output, edge, &snap, has_content);
        if !side && before_inset != state.bar_inset(output, edge, false) {
            state.wake();
        }
        state.observe_panels();
        if mode_changed {
            state.bus_wake.notify_one();
        }
        let mut acquire = None;
        if let Some(PanelAutofocus::Reveal(request)) = state.autofocus.get(&key).copied() {
            // None while the held page is away, as when its scene is loaded again.
            let has_field = content
                .as_ref()
                .filter(|(_, c)| {
                    state.holds.get(&key).and_then(|hold| hold.page.as_deref())
                        == Some(mount::page_id(&c.tree).as_str())
                })
                .map(|(_, c)| view::autofocus(&c.tree).is_some());
            let left = request.deadline.saturating_duration_since(Instant::now());
            if has_field == Some(false) || left.is_zero() {
                state.autofocus.remove(&key);
                if request.release_on_failure {
                    state.release_panel_keyboard(&key);
                }
            } else if has_field.is_none()
                || !snap.mapped
                || snap.visible_fraction != 1.0
                || snap.target_fraction != 1.0
            {
                // Look again by the deadline, even if nothing else moves.
                ctx.request_repaint_after(left);
            } else {
                state
                    .autofocus
                    .insert(key.clone(), PanelAutofocus::Requested(request));
                acquire = Some(request.ticket);
            }
        }
        let page_return = state
            .page_keyboard_returns
            .remove(&key)
            .filter(|_| toolkit::layer::has_human_keyboard(ctx));
        let keyboard = state.keyboard_releases.remove(&key);
        if keyboard.is_some() || page_return.is_some() {
            let serial = newest_release(keyboard.flatten(), page_return.flatten());
            let _ = self.send.send(Outgoing::PanelRelease(key.clone(), serial));
        }
        if let Some(ticket) = acquire {
            state.keyboard_requested.insert(key.clone());
            let _ = self.send.send(Outgoing::PanelAcquire(key.clone(), ticket));
        }
        if !has_content || !snap.mapped {
            state.clear_panel_tip(output, &self.edge);
            if let Some(entry) = self.views.get_mut(output) {
                entry.view.update(SceneMessage::ForgetTip);
            }
        }
        if let Some((size, margin)) = popup {
            self.surface_origins
                .insert(output.into(), egui::vec2(margin.3 as f32, margin.0 as f32));
            return LayerPresentation {
                visible: has_content && snap.mapped,
                exclusive_zone: Some(-1),
                size: Some(size),
                layer: Some(Layer::Overlay),
                anchor: Some(Anchor::TOP | Anchor::LEFT),
                margin: Some(margin),
                ..Default::default()
            };
        }
        if let Some(size) = state.output_geometry(output) {
            let reserved =
                |edge| state.bar_inset(output, edge, false) - state.bar_inset(output, edge, true);
            let (top, right, bottom, left) = layout.margin;
            let origin = egui::vec2(
                if self.edge == "right" {
                    size.width() - right as f32 - info.width as f32
                } else {
                    left as f32
                },
                if self.edge == "bottom" {
                    size.height() - bottom as f32 - info.height as f32
                } else {
                    top as f32
                        + if side {
                            reserved(edges::Edge::Top) as f32
                        } else {
                            0.0
                        }
                },
            );
            self.surface_origins.insert(output.into(), origin);
        } else {
            self.surface_origins.remove(output);
        }
        LayerPresentation {
            keyboard_request: None,
            // While the toast covers its card, the panel's exposed controls
            // still need input as soon as the panel starts to show.
            input_passthrough: edge == edges::Edge::Right
                && state.notes_selected(output)
                && state.visible_toast_cards.contains(output)
                && toast::notes_fraction(&state, output, &snap) == 0.0,
            input_regions: None,
            visible: has_content && snap.mapped,
            exclusive_zone: Some(layout.exclusive_zone),
            size: Some(if side {
                (snap.thickness_px as u32, 0)
            } else {
                (0, snap.thickness_px as u32)
            }),
            // Panel modes change geometry/reserve, never trusted overlay priority.
            layer: Some(Layer::Top),
            anchor: None,
            margin: Some(layout.margin),
        }
    }
    fn show(&mut self, ui: &mut egui::Ui, info: &SurfaceInfo) {
        let output = info.output.as_deref().unwrap_or("default").to_owned();
        let (name, content, bus_down, look, look_revision, fully_visible, opacity) = {
            let mut state = self.state.lock().unwrap();
            let Some((name, mut content)) = state.content(&output, &self.edge) else {
                self.last.remove(&output);
                return;
            };
            let bus_down = name == TOPBAR_SCENE && state.bus_connected == Some(false);
            if bus_down
                && self.views.get(&output).is_none_or(|entry| {
                    entry.name != name
                        || entry.needs_content(content.revision, state.look_revision, bus_down)
                })
            {
                state.project_bus_outage(&name, &mut content);
            }
            (
                name,
                content,
                bus_down,
                state.look.clone(),
                state.look_revision,
                state
                    .panels
                    .get(&(output.clone(), self.edge.clone()))
                    .is_some_and(|panel| {
                        let snap = panel.snapshot();
                        snap.mapped && snap.visible_fraction == 1.0
                    }),
                if self.edge == "right" {
                    state.notes_motion(&output).map_or(1.0, |snap| {
                        (toast::notes_fraction(&state, &output, &snap) * 2.0).min(1.0)
                    })
                } else {
                    1.0
                },
            )
        };
        let entry = SurfaceView::mount(
            self.views.entry(output.clone()),
            ui.ctx(),
            &name,
            content,
            look,
            look_revision,
            bus_down,
        );
        let mut messages = Vec::new();
        let (content_rect, border_rect) = crate::panels::inner_edge(&self.edge, ui.max_rect());
        ui.set_opacity(opacity);
        // During motion the strip remains plain panel surface.
        let strip = if fully_visible {
            view::colour(entry.view.palette().border)
        } else {
            let theme = entry.view.theme();
            let surface = design::surface::shared(&theme.dictionary().colours, theme.mode()).1;
            toolkit::style::colour(surface)
        };
        ui.painter().rect_filled(border_rect, 0.0, strip);
        let mut content_ui = ui.new_child(egui::UiBuilder::new().max_rect(content_rect));
        content_ui.set_clip_rect(ui.clip_rect().intersect(content_rect));
        let origin = self.surface_origins.get(&output).copied();
        let key = (output.clone(), self.edge.clone());
        let focus_field = |view: &SceneUi| {
            if let Some(field) = view::autofocus(&view.content().tree) {
                let mut state = self.state.lock().unwrap();
                if state.autofocus.get(&key) == Some(&PanelAutofocus::Granted)
                    && view.focus_field(ui.ctx(), field)
                {
                    state.autofocus.remove(&key);
                    ui.ctx().request_repaint();
                }
            }
        };
        focus_field(&entry.view);
        readback::paint(
            &self.state,
            (output.clone(), self.edge.clone()),
            &name,
            &mut entry.view,
            &mut content_ui,
            &mut messages,
            (info, || origin),
        );
        focus_field(&entry.view);
        if let Some(error) = self.state.lock().unwrap().errors.get(&name)
            && crate::dev_loop::error_strip(
                ui,
                &format!("{error} — open Scene Editor"),
                egui::Align::Max,
            )
        {
            let _ = self.send.send(Outgoing::Fire(
                crate::dev_loop::scenes_service(),
                "scenes.editor.open".into(),
                json!({"scene":name}),
            ));
        }
        let mut activated = false;
        for message in messages {
            if let SceneMessage::Menu(route, point, entries) = message {
                activated = true;
                let mut state = self.state.lock().unwrap();
                if let Some(origin) = origin {
                    let anchor = (point.to_vec2() * ui.ctx().zoom_factor() + origin).to_pos2();
                    window_menu::open_scene(&mut state, ui.ctx(), &key, anchor, &route, entries);
                }
                continue;
            }
            if let Some((to, command, mut body)) = view::event_of(&message) {
                activated |= matches!(
                    body["kind"].as_str(),
                    Some("click" | "context" | "submit" | "change")
                );
                self.state
                    .lock()
                    .unwrap()
                    .autofocus_events
                    .note(ui.ctx(), to, &body, Some(&key));
                stamp_output(&mut body, &self.state.lock().unwrap(), &output);
                let _ = self.send.send(scene_input(
                    ui.ctx(),
                    to,
                    command,
                    body,
                    Some((&output, &self.edge)),
                ));
            }
            if matches!(message, SceneMessage::EscapeEdge) {
                let close = self.state.lock().unwrap().escape_edge(&output, &self.edge);
                if let Some(scene) = close {
                    let (command, mut body) = popup_close(&scene);
                    if let Some(serial) = toolkit::layer::escape_serial(ui.ctx()) {
                        body["release_serial"] = json!(serial);
                    }
                    let _ = self.send.send(Outgoing::Fire(
                        crate::dev_loop::scenes_service(),
                        command.into(),
                        body,
                    ));
                }
            }
            if let SceneMessage::Tooltip(tip) = &message {
                let mut state = self.state.lock().unwrap();
                if let Some(tip) = tip {
                    state
                        .tips
                        .insert(output.clone(), (self.edge.clone(), tip.clone()));
                } else if state
                    .tips
                    .get(&output)
                    .is_some_and(|(edge, _)| edge == &self.edge)
                {
                    state.tips.remove(&output);
                }
                state.wake();
            }
            entry.view.update(message);
        }
        let revision = entry.view.revision();
        if is_bar(&self.edge) {
            self.finish_bar_press(ui.ctx(), &key, activated);
        }
        self.last.insert(output, (name, revision));
    }
    fn presented(&mut self, info: &SurfaceInfo) {
        let output = info.output.as_deref().unwrap_or("default");
        if let Some((name, revision)) = self.last.get(output) {
            self.state
                .lock()
                .unwrap()
                .layouts
                .presented((output.into(), self.edge.clone()), name);
            let _ = self
                .send
                .send(Outgoing::Presented(name.clone(), output.into(), *revision));
            if !self.cold {
                println!(
                    "VIU_PANEL_FIRST_COMMIT edge={} output={} cold_ms={:.3}",
                    self.edge,
                    output,
                    self.state.lock().unwrap().started.elapsed().as_secs_f64() * 1000.0
                );
                self.cold = true;
            }
        }
    }
    fn paint_skipped(&mut self, info: &SurfaceInfo) {
        let output = info.output.as_deref().unwrap_or("default");
        self.state
            .lock()
            .unwrap()
            .layouts
            .skipped(&(output.into(), self.edge.clone()));
    }
    fn frame(&mut self, info: &SurfaceInfo, time_ms: u32) {
        let output = info.output.as_deref().unwrap_or("default");
        if let Some((name, _)) = self.last.get(output) {
            let _ = self.send.send(Outgoing::Frame(name.clone(), time_ms));
            if !self.cold_frame {
                println!(
                    "VIU_PANEL_FIRST_FRAME edge={} output={} cold_ms={:.3}",
                    self.edge,
                    output,
                    self.state.lock().unwrap().started.elapsed().as_secs_f64() * 1000.0
                );
                self.cold_frame = true;
            }
        }
    }
    fn removed(&mut self, _: &egui::Context, info: &SurfaceInfo) {
        let output = info.output.as_deref().unwrap_or("default");
        let key = (output.into(), self.edge.clone());
        let mut state = self.state.lock().unwrap();
        state.contexts.remove(&key);
        state.autofocus.remove(&key);
        state.keyboard_requested.remove(&key);
        state.keyboard_releases.remove(&key);
        state.page_keyboard_returns.remove(&key);
        state.layouts.visibility(&key, None);
        state.clear_panel_tip(output, &self.edge);
        if self.edge == "right" {
            state.closing_notes.remove(output);
            state.notes_reveals.remove(output);
        }
        self.views.remove(output);
        self.last.remove(output);
        self.surface_origins.remove(output);
    }
}

struct CardState {
    view: crate::tooltip::TooltipUi,
    metrics: egui::Context,
    hover: view::tip::Hover,
    shown: Option<view::tip::TipAt>,
    revision: u64,
}
struct TooltipProgram {
    state: Shared,
    cards: BTreeMap<String, CardState>,
}
impl LayerProgram for TooltipProgram {
    fn set_waker(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.state.lock().unwrap().wakes.push(wake);
    }
    fn setup(&mut self, ctx: &egui::Context) {
        toolkit::install(ctx, &toolkit::Theme::embedded());
    }
    fn presentation(&mut self, ctx: &egui::Context, info: &SurfaceInfo) -> LayerPresentation {
        use view::tip::{self, Candidate, Outcome, Tip};
        let output = info.output.as_deref().unwrap_or("default");
        let mut shared = self.state.lock().unwrap();
        shared
            .contexts
            .insert((output.into(), "tooltip".into()), ctx.clone());
        let card = self.cards.entry(output.into()).or_insert_with(|| {
            let metrics = egui::Context::default();
            toolkit::install(&metrics, &toolkit::Theme::embedded());
            let mut view = crate::tooltip::TooltipUi {
                tip: Tip::default(),
                viewport_width: 0.0,
                look: shared.look.clone(),
                installed: None,
                previews: shared.thumbnails.clone(),
            };
            view.setup(ctx);
            CardState {
                view,
                metrics,
                hover: tip::Hover::default(),
                shown: None,
                revision: u64::MAX,
            }
        });
        if card.revision != shared.look_revision {
            if let Some(look) = &shared.look {
                card.view
                    .update(crate::tooltip::Message::Appearance(look.clone()));
                appearance::install(&card.metrics, &look.theme, look.text_scale, false);
            }
            card.metrics
                .run_ui(egui::RawInput::default(), |_| {})
                .drop_without_applying_deltas();
            card.revision = shared.look_revision;
        }
        let hover = &shared.hover;
        let active = hover["output"]
            .as_str()
            .is_some_and(|key| key == output || key == comp_model::snapshot::output_key(output));
        let anchor: Vec<f32> = hover["anchor"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_f64().map(|v| v as f32))
                    .collect()
            })
            .unwrap_or_default();
        let candidate = (active && anchor.len() == 4).then(|| Candidate {
            key: hover["key"].as_str().unwrap_or_default().into(),
            rect: egui::Rect::from_min_size(
                egui::pos2(anchor[0], anchor[1]),
                egui::vec2(anchor[2], anchor[3]),
            ),
            tip: Tip {
                title: hover["title"].as_str().unwrap_or_default().into(),
                ..Tip::default()
            },
        });
        match card.hover.pass(
            shared.started.elapsed().as_secs_f64(),
            candidate,
            active && hover["pressed"] == true,
            // Title bars do not scroll.
            false,
        ) {
            Outcome::Show(at) => card.shown = Some(at),
            Outcome::Hide => card.shown = None,
            Outcome::Wait { after, hide } => {
                if hide {
                    card.shown = None;
                }
                ctx.request_repaint_after(after);
            }
            Outcome::Same => {}
        }
        // Panel configures describe the surface after exclusive-zone layout,
        // not the output. Placement and layer-shell margins use full output
        // logical pixels; the compositor alone converts them to physical.
        let mut size = shared
            .output_geometry(output)
            .map(|size| (size.width(), size.height()))
            .unwrap_or((0.0, 0.0));
        let want = if let Some(at) = &card.shown {
            if let Some(values) = hover["output_size"].as_array() {
                size = (
                    values[0].as_f64().unwrap_or(0.0) as f32,
                    values[1].as_f64().unwrap_or(0.0) as f32,
                );
            }
            Some((at.anchor, at.tip.clone()))
        } else if shared.engaged_corners.values().any(|(o, _)| o == output) {
            None
        } else {
            shared.tips.get(output).map(|(edge, at)| {
                let mut tip = at.tip.clone();
                if !shared.window_previews && tip.thumbnail.take().is_some() {
                    tip.lines.push("Window previews unavailable".into());
                }
                let origin = shared.panel_tip_origin(output, edge, size);
                (at.anchor.translate(origin), tip)
            })
        };
        let Some((anchor, tip)) = want.filter(|_| size.0 > 0.0 && size.1 > 0.0) else {
            return LayerPresentation {
                visible: false,
                input_passthrough: true,
                ..Default::default()
            };
        };
        // The shadow must fit as well: the compositor narrows a surface that
        // passes the output's far edge, and the card would lose that much text.
        let style = toolkit::chrome::Chrome::of(&card.metrics).style;
        let margin = style.tooltip_shadow_margin as f32;
        let bounds = egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(size.0, size.1) - egui::Vec2::splat(margin),
        );
        let layout = tip.layout(&card.metrics, size.0, card.view.scale());
        let rect = toolkit::tooltip::place(&card.metrics, bounds, anchor, layout.size, None);
        if card.view.viewport_width != size.0 || card.view.tip != tip {
            card.view.viewport_width = size.0;
            card.view.update(crate::tooltip::Message::Replace(tip));
            ctx.request_repaint();
        }
        let (x, y, w, h) = (rect.left(), rect.top(), rect.width(), rect.height());
        LayerPresentation {
            visible: true,
            input_passthrough: true,
            exclusive_zone: Some(-1),
            size: Some((
                (w + 2.0 * margin).ceil() as u32,
                (h + 2.0 * margin).ceil() as u32,
            )),
            margin: Some((
                (y - margin).round() as i32,
                0,
                0,
                (x - margin).round() as i32,
            )),
            ..Default::default()
        }
    }
    fn show(&mut self, ui: &mut egui::Ui, info: &SurfaceInfo) {
        if let Some(card) = self
            .cards
            .get_mut(info.output.as_deref().unwrap_or("default"))
        {
            card.view.show(ui, &mut Vec::new());
        }
    }
    fn removed(&mut self, _: &egui::Context, info: &SurfaceInfo) {
        let output = info.output.as_deref().unwrap_or("default");
        self.cards.remove(output);
        let mut shared = self.state.lock().unwrap();
        shared.contexts.remove(&(output.into(), "tooltip".into()));
        shared.engaged_corners.retain(|_, (o, _)| o != output);
    }
}

pub fn run(service: String, comp: String) -> Result<(), String> {
    let state = Arc::new(Mutex::new(State::new()));
    let (send, receive) = tokio::sync::mpsc::unbounded_channel();
    let worker_state = state.clone();
    let menu_comp = comp.clone();
    std::thread::Builder::new()
        .name("viu-bus".into())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            if let Err(error) = runtime.block_on(worker(service, comp, worker_state, receive)) {
                eprintln!("viu Bus: {error}");
                std::process::exit(1);
            }
        })
        .map_err(|e| e.to_string())?;
    let mut threads = Vec::new();
    threads.push(window_menu::start(state.clone(), menu_comp, send.clone()));
    threads.push(toast::start(state.clone(), send.clone()));
    let tip_state = state.clone();
    threads.push(std::thread::spawn(move || {
        let options = LayerOptions {
            namespace: "viu-tooltip".into(),
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::LEFT,
            keyboard: KeyboardInteractivity::None,
            exclusive_zone: -1,
            size: (320, 100),
            outputs: Outputs::Each,
        };
        if let Err(error) = layer::run(
            options,
            TooltipProgram {
                state: tip_state,
                cards: BTreeMap::new(),
            },
        ) {
            eprintln!("viu tooltip: {error}");
            std::process::exit(1);
        }
    }));
    for edge in ["left", "right", "top", "bottom"] {
        let anchor = match edge {
            "left" => Anchor::LEFT | Anchor::TOP | Anchor::BOTTOM,
            "right" => Anchor::RIGHT | Anchor::TOP | Anchor::BOTTOM,
            "top" => Anchor::TOP | Anchor::LEFT | Anchor::RIGHT,
            _ => Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
        };
        let options = LayerOptions {
            namespace: format!("viu-panel-{edge}"),
            layer: Layer::Top,
            anchor,
            keyboard: KeyboardInteractivity::OnDemand,
            exclusive_zone: 0,
            size: if edge == "left" || edge == "right" {
                (440, 0)
            } else {
                (0, 40)
            },
            outputs: Outputs::Each,
        };
        let program = Program {
            edge: edge.into(),
            state: state.clone(),
            send: send.clone(),
            views: BTreeMap::new(),
            last: BTreeMap::new(),
            cold: false,
            surface_origins: BTreeMap::new(),
            cold_frame: false,
        };
        threads.push(std::thread::spawn(move || {
            if let Err(error) = layer::run(options, program) {
                eprintln!("viu layer: {error}");
                std::process::exit(1);
            }
        }));
    }
    for thread in threads {
        thread.join().map_err(|_| "viu layer thread panicked")?;
    }
    Ok(())
}

async fn report(
    client: &bus::SupervisedClient,
    comp: &str,
    output: &str,
    edge: &str,
    mode: &str,
    seat: &str,
) -> bool {
    let mut args = panel_identity(output, edge, client.connection_generation());
    args["seat"] = json!(seat);
    args["mode"] = json!(mode);
    #[cfg(feature = "test-support")]
    if let Some(root) = std::env::var_os(paths::env::test::TEST_RECORD_FIXTURE) {
        use std::io::Write;
        if let Ok(mut log) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(std::path::Path::new(&root).join("panel-mode-history"))
        {
            let _ = writeln!(log, "{edge}:{mode}");
        }
    }
    matches!(
        tokio::time::timeout(
            Duration::from_secs(1),
            client.call(comp, "comp.panel.mode", args),
        )
        .await,
        Ok(Ok(_))
    )
}

fn panel_identity(output: &str, edge: &str, generation: u64) -> Value {
    json!({"output":output,"edge":edge,"surface":format!("viu-panel-{edge}"),"generation":generation})
}

const LAUNCH_EVENT_AGE: Duration = Duration::from_secs(3);

#[derive(Default)]
struct LaunchEvents(BTreeMap<String, (Instant, PressedEdge)>);

fn launch_refused(error: &str, hint: &str) -> (u8, Value) {
    (10, json!({"error_code":error,"hint":hint}))
}

impl LaunchEvents {
    fn note(&mut self, citizen: &str, input: &str, panel: Option<PressedEdge>, now: Instant) {
        if let Some(panel) = panel.filter(|_| input == "physical") {
            self.0
                .retain(|_, (at, _)| now.duration_since(*at) <= LAUNCH_EVENT_AGE);
            self.0.insert(citizen.into(), (now, panel));
        } else {
            self.0.remove(citizen);
        }
    }

    fn take(
        &mut self,
        command: &bus::IncomingCommand,
        args: &Value,
        now: Instant,
    ) -> Result<Value, (u8, Value)> {
        if command.header("broker_origin") != Some("local") {
            return Err(launch_refused(
                "FORBIDDEN",
                "Ask from the local scene behaviour.",
            ));
        }
        if !args.as_object().is_some_and(|object| object.is_empty()) {
            return Err(launch_refused(
                "ARGUMENT",
                "Send an empty object. The host supplies the panel identity.",
            ));
        }
        let (_, (output, edge, serial)) = self
            .0
            .remove(&command.from)
            .filter(|(at, _)| now.duration_since(*at) <= LAUNCH_EVENT_AGE)
            .ok_or_else(|| {
                launch_refused(
                    "NO_LAUNCH_EVENT",
                    "Ask once within three seconds of a physical edge event for this scene.",
                )
            })?;
        let mut request = panel_identity(&output, &edge, command.generation);
        if let Some(serial) = serial {
            request["release_serial"] = json!(serial);
        }
        Ok(request)
    }
}

#[test]
fn launch_token_requires_an_unused_local_physical_edge_event_for_the_citizen() {
    let mut events = LaunchEvents::default();
    let now = Instant::now();
    let mut request = bus::IncomingCommand {
        generation: 7,
        from: "scene-topbar".into(),
        command: "shell.launch.token".into(),
        id: Some("launch".into()),
        args: json!({}),
        body: "{}".into(),
        headers: BTreeMap::from([("broker_origin".into(), "local".into())]),
    };
    let panel = || Some(("DP-1".into(), "top".into(), Some(5)));
    assert!(events.take(&request, &request.args, now).is_err());
    events.note("scene-topbar", "physical", panel(), now);
    request.from = "scene-launcher".into();
    assert!(events.take(&request, &request.args, now).is_err());
    request.from = "scene-topbar".into();
    request
        .headers
        .insert("broker_origin".into(), "mesh".into());
    assert!(events.take(&request, &request.args, now).is_err());
    request
        .headers
        .insert("broker_origin".into(), "local".into());
    assert!(events.take(&request, &json!({"edge":"left"}), now).is_err());
    assert_eq!(
        events
            .take(&request, &request.args, now + LAUNCH_EVENT_AGE)
            .unwrap(),
        json!({"output":"DP-1","edge":"top","surface":"viu-panel-top","generation":7,"release_serial":5})
    );
    assert!(
        events
            .take(&request, &request.args, now + LAUNCH_EVENT_AGE)
            .is_err()
    );

    events.note("scene-topbar", "physical", panel(), now);
    assert!(
        events
            .take(
                &request,
                &request.args,
                now + LAUNCH_EVENT_AGE + Duration::from_nanos(1)
            )
            .is_err()
    );
    events.note("scene-topbar", "physical", panel(), now);
    events.note("scene-topbar", "bus", panel(), now);
    assert!(events.take(&request, &request.args, now).is_err());
    events.note("scene-topbar", "physical", panel(), now);
    events.note("scene-topbar", "physical", None, now); // Toast and other non-edge surfaces.
    assert!(events.take(&request, &request.args, now).is_err());
}

async fn request_launch_token(
    client: &bus::SupervisedClient,
    comp: &str,
    identity: Value,
) -> (u8, Value) {
    match tokio::time::timeout(
        Duration::from_secs(1),
        client.call_with_headers_raw(
            comp,
            "comp.launch.token",
            &BTreeMap::new(),
            &identity.to_string(),
        ),
    )
    .await
    {
        Ok(Ok((rc, body, _))) => (
            rc,
            serde_json::from_str(&body).unwrap_or_else(|_| json!({"message":body})),
        ),
        _ => launch_refused(
            "COMPOSITOR_UNAVAILABLE",
            "Launch without a token while the compositor is unavailable.",
        ),
    }
}

impl Program {
    fn finish_bar_press(&self, ctx: &egui::Context, key: &Key, activated: bool) {
        let deferred = egui::Id::unique("bar-deferred-release");
        if !toolkit::layer::pointer_keyboard(ctx) {
            ctx.data_mut(|data| data.remove::<u32>(deferred));
            return;
        }
        let event = toolkit::layer::activation(ctx);
        let other_action = event.other_action || toolkit::drive::input_request(ctx).is_some();
        let waiting = ctx.data_mut(|data| data.remove_temp::<u32>(deferred));
        // Some controls fire on press. Their hold may still be travelling
        // through the loader when the button comes up.
        let used = egui::Id::unique("bar-activated-press");
        if activated && let Some(serial) = event.down {
            ctx.data_mut(|data| data.insert_temp(used, (serial, other_action)));
        }
        let Some(serial) = event.up.or(waiting.filter(|_| event.down.is_none())) else {
            return;
        };
        // A control that fired in the pass of the person's press or release used
        // it. If another seat or a Bus request could have fired it, look at the
        // holds in the next pass, once: nobody else may put the return off longer.
        let on_press = ctx
            .data(|data| data.get_temp::<(u32, bool)>(used))
            .filter(|(pressed, _)| *pressed == serial)
            .map(|(_, other)| other);
        let on_release = (activated && event.up.is_some()).then_some(other_action);
        if on_press == Some(false) || on_release == Some(false) {
            return;
        }
        if event.up.is_some() && (on_press.is_some() || on_release.is_some()) {
            ctx.data_mut(|data| data.insert_temp(deferred, serial));
            ctx.request_repaint();
            return;
        }
        let state = self.state.lock().unwrap();
        if !state.page_held(&key.0) {
            let _ = self
                .send
                .send(Outgoing::PanelRelease(key.clone(), Some(serial)));
        }
    }
}

fn page_open(state: &Shared, identity: &Value) -> bool {
    let name = |field: &str| identity[field].as_str().unwrap_or_default().to_owned();
    state
        .lock()
        .unwrap()
        .holds
        .get(&(name("output"), name("edge")))
        .is_some_and(|hold| hold.page.is_some())
}

// Keep this projection aligned with decor::appearance::{build, theme_of} and
// theme::Overlay::from_appearance: authored framing/source, resolved context,
// legacy font overlay and text scale. Snapshot fences are not look inputs.
fn same_look_inputs(a: &settings::Snapshot, b: &settings::Snapshot) -> bool {
    use settings::view::{Accessibility, Appearance, View, Window};
    let inputs = |s: &settings::Snapshot| {
        let appearance = Appearance::of(&s.values);
        let window = Window::of(&s.values);
        let overlay = &s.desktop.appearance;
        (
            s.interpretation_revision,
            appearance.source,
            appearance.style,
            window.framing,
            window.gaps,
            window.clip_floating,
            Accessibility::of(&s.values).text_scale,
            (
                overlay.icon_stroke,
                overlay.font_family.clone(),
                overlay.font_weight,
                overlay.font_size,
                overlay.mono_family.clone(),
            ),
            s.effective.get("desktop").map(|e| {
                (
                    e.scheme.clone(),
                    e.mode.clone(),
                    e.contrast.clone(),
                    e.roundness.clone(),
                    e.icon_stroke,
                )
            }),
        )
    };
    inputs(a) == inputs(b)
}

fn adopt_look(
    shared: &mut State,
    snapshot: &settings::Snapshot,
) -> Result<(), settings::Diagnostic> {
    if shared.look.is_none()
        || !shared
            .settings_snapshot
            .as_ref()
            .is_some_and(|old| same_look_inputs(old, snapshot))
    {
        let look = appearance::build(snapshot)?;
        shared.store.lengths = Some(viu::lengths::Lengths::new(&look.length_style));
        shared.look = Some(Arc::new(look));
        shared.look_revision += 1;
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn panel_revisions_reuse_the_look_but_appearance_changes_rebuild_it() {
    let mut shared = State::new();
    let mut snapshot = appearance::snapshot_of(settings::Desktop::default());
    adopt_look(&mut shared, &snapshot).unwrap();
    shared.settings_snapshot = Some(snapshot.clone());
    let look = shared.look.clone().unwrap();
    snapshot.revision = settings::Revision(2);
    snapshot
        .values
        .insert("shell.panels.bottom.autohide".into(), json!(true));
    adopt_look(&mut shared, &snapshot).unwrap();
    assert_eq!(shared.look_revision, 1);
    assert!(Arc::ptr_eq(shared.look.as_ref().unwrap(), &look));
    shared.settings_snapshot = Some(snapshot.clone());
    snapshot
        .values
        .insert("appearance.mode".into(), json!("light"));
    snapshot.effective =
        settings::resolve::values::resolve(&snapshot.values, settings::EMBEDDED_DEFAULT_SOURCE)
            .unwrap();
    adopt_look(&mut shared, &snapshot).unwrap();
    assert_eq!(shared.look_revision, 2);
    assert!(!Arc::ptr_eq(shared.look.as_ref().unwrap(), &look));
}

async fn recovery_deadline(deadline: Option<Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at.into()).await,
        None => std::future::pending().await,
    }
}
fn comp_retry_after(delay: &mut Duration) -> Instant {
    let at = Instant::now() + *delay;
    *delay = (*delay * 2).min(Duration::from_secs(30));
    at
}

struct PanelPublish {
    retry: Option<Instant>,
    delay: Duration,
}
impl PanelPublish {
    fn new() -> Self {
        Self {
            retry: None,
            delay: Duration::from_secs(1),
        }
    }

    async fn attempt<F, R>(&mut self, state: &Shared, service: &str, publish: F)
    where
        F: FnOnce(Value) -> R,
        R: std::future::Future<Output = Result<(u8, String), String>>,
    {
        // Mutations keep pending set, but cannot bypass a failed publish's deadline.
        if self.retry.is_some_and(|at| Instant::now() < at) {
            return;
        }
        let notice = {
            let mut shared = state.lock().unwrap();
            if std::mem::take(&mut shared.panel_pending) {
                Some(shared.resolve_output(None).map(|id| shared.panel_snapshot(&id)).unwrap_or_else(|| json!({"generation":shared.panel_generation,"revision":shared.panel_revision,"panels":{}})))
            } else {
                None
            }
        };
        let Some(notice) = notice else {
            return;
        };
        let failure = match publish(notice).await {
            Ok((0, _)) => None,
            Ok((rc, body)) => Some(format!("rc={rc}: {body}")),
            Err(error) => Some(error),
        };
        if let Some(error) = failure {
            eprintln!("{service}: panel notice publish failed: {error}");
            // Preserve newer mutations and wake the worker to schedule the deadline.
            self.retry = Some(comp_retry_after(&mut self.delay));
            let mut shared = state.lock().unwrap();
            shared.panel_pending = true;
            shared.bus_wake.notify_one();
        } else {
            self.retry = None;
            self.delay = Duration::from_secs(1);
        }
    }
}
async fn worker(
    service: String,
    comp: String,
    state: Shared,
    outgoing: tokio::sync::mpsc::UnboundedReceiver<Outgoing>,
) -> Result<(), String> {
    let client = host_client(&service, &bus::noded_url()).await?;
    let mut incoming = client.incoming().ok_or("Bus incoming already taken")?;
    let topic = window_menu::topic(&comp);
    client
        .subscribe_topic(&topic)
        .await
        .map_err(|e| e.to_string())?;
    let mut connection = client.subscribe_state();
    let menu_state = state.clone();
    let menu_comp = comp.clone();
    let (send, receive) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                delivery = incoming.recv() => {
                    let Some(command) = delivery else { break };
                    if !window_menu::delivery(&menu_state, &menu_comp, &topic, &command)
                        && send.send(command).is_err()
                    {
                        break;
                    }
                }
                changed = connection.changed() => {
                    let _ = connection.borrow_and_update();
                    let mut shared = menu_state.lock().unwrap();
                    if shared.window_menu.take().is_some() {
                        shared.wake_window_menu();
                    }
                    if changed.is_err() {
                        break;
                    }
                }
            }
        }
    });
    worker_connected(client, service, comp, state, outgoing, receive).await
}

async fn host_client(service: &str, url: &str) -> Result<bus::SupervisedClient, String> {
    bus::SupervisedClient::connect_options(service, url)
        .with_provenance(viu::registration_provenance())
        .with_commands(SceneCommand::manifest(service))
        .connect()
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod baseline_tests {
    use super::*;

    #[tokio::test]
    async fn panel_publish_refusals_back_off_and_first_success_recovers() {
        let state = Arc::new(Mutex::new(State::new()));
        let mut publisher = PanelPublish::new();
        let mut attempts = Vec::new();
        let start = Instant::now();
        // The fake noded keeps the session up but refuses every exchange.
        // Frequent mutations/wakes must not bypass the publish deadline.
        while start.elapsed() < Duration::from_millis(2300) {
            state.lock().unwrap().panel_pending = true;
            publisher
                .attempt(&state, "shell", |_| {
                    attempts.push(Instant::now());
                    std::future::ready(Ok((10, "busy".into())))
                })
                .await;
            assert!(
                attempts.len() <= 2,
                "panel publish backoff must bound repeated refusals"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            attempts.len(),
            2,
            "initial attempt and one one-second retry"
        );
        assert!(attempts[1].duration_since(attempts[0]) >= Duration::from_secs(1));
        assert!(state.lock().unwrap().panel_pending);
        tokio::time::sleep_until(publisher.retry.unwrap().into()).await;
        publisher
            .attempt(&state, "shell", |_| {
                std::future::ready(Ok((0, "ok".into())))
            })
            .await;
        assert!(
            !state.lock().unwrap().panel_pending,
            "first success must clear pending work"
        );
        assert!(publisher.retry.is_none());
        // A later failure starts again at one second, not the previous four.
        state.lock().unwrap().panel_pending = true;
        publisher
            .attempt(&state, "shell", |_| {
                std::future::ready(Ok((10, "busy".into())))
            })
            .await;
        // Assert the backoff state, not wall-clock slack: the reset 1 s step
        // was used (so the next is 2 s, not 8 s), and the deadline is at most
        // 1 s away. A loaded worker can only shrink `remaining`.
        assert_eq!(
            publisher.delay,
            Duration::from_secs(2),
            "success must reset publish backoff"
        );
        let remaining = publisher
            .retry
            .unwrap()
            .saturating_duration_since(Instant::now());
        assert!(
            remaining <= Duration::from_secs(1),
            "success must reset publish backoff"
        );
        let mut delay = Duration::from_secs(30);
        let _ = comp_retry_after(&mut delay);
        assert_eq!(delay, Duration::from_secs(30));
    }

    #[tokio::test]
    async fn host_registration_carries_process_and_build_identity() {
        let broker = test_broker::Broker::start();
        let client = host_client("shell", &broker.url).await.unwrap();
        let inventory = client.call("noded", "noded.list", json!({})).await.unwrap();
        let rows = inventory
            .as_array()
            .or_else(|| inventory["services"].as_array())
            .unwrap();
        let shell = rows.iter().find(|row| row["name"] == "shell").unwrap();
        assert_eq!(shell["pid"], std::process::id());
        assert!(shell["git_sha"].is_string());
        client.close().await;
    }

    #[test]
    fn stats_lists_two_surfaces_without_waking_or_drawing() {
        let state = Arc::new(Mutex::new(State::new()));
        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        for edge in ["top", "left"] {
            let ctx = egui::Context::default();
            let observed = wakes.clone();
            ctx.set_request_repaint_callback(move |_| {
                observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            });
            state
                .lock()
                .unwrap()
                .contexts
                .insert(("example".into(), edge.into()), ctx);
        }
        let command = bus::IncomingCommand {
            generation: 0,
            from: "test".into(),
            command: "shell.ui.stats".into(),
            id: None,
            args: json!({}),
            body: "{}".into(),
            headers: BTreeMap::new(),
        };
        for _ in 0..2 {
            let (rc, reply) = dispatch(&state, "shell", &command, &json!({}));
            assert_eq!(rc, 0);
            let surfaces = reply["surfaces"].as_array().unwrap();
            assert_eq!(surfaces.len(), 2);
            assert_eq!(surfaces[0]["surface"], "left");
            assert_eq!(surfaces[1]["surface"], "top");
        }
        assert_eq!(wakes.load(std::sync::atomic::Ordering::SeqCst), 0);
        for ctx in state.lock().unwrap().contexts.values() {
            assert_eq!(ctx.cumulative_pass_nr(), 0);
        }
    }

    #[test]
    fn mesh_layout_query_is_refused_not_panicked() {
        // worker_connected answers local layout queries itself; a mesh-origin
        // one reaches dispatch, whose mesh guard must refuse it before the
        // unreachable!() Layout arm.
        let state = Arc::new(Mutex::new(State::new()));
        let command = bus::IncomingCommand {
            generation: 0,
            from: "peer".into(),
            command: "shell.scene.layout".into(),
            id: Some("1".into()),
            args: json!({"scene": "toast"}),
            body: r#"{"scene":"toast"}"#.into(),
            headers: BTreeMap::from([("broker_origin".into(), "mesh".into())]),
        };
        let (rc, reply) = dispatch(&state, "shell", &command, &json!({"scene": "toast"}));
        assert_eq!(rc, 10);
        assert_eq!(reply["error_code"], "FORBIDDEN");
    }

    #[test]
    fn an_output_refusal_names_the_outputs_there_are() {
        let mut state = State::new();
        let call = |state: &mut State, args: Value| {
            let command = bus::IncomingCommand {
                generation: 0,
                from: "local".into(),
                command: "shell.props.get".into(),
                id: Some("1".into()),
                args: args.clone(),
                body: args.to_string(),
                headers: BTreeMap::new(),
            };
            dispatch_inner(state, "shell", &command, &args)
        };
        // Before the compositor has named an output, waiting is the answer.
        for outputs in [Value::Null, json!({"o_a":{"default":true}})] {
            state.outputs = outputs;
            for args in [json!({}), json!({"output":"o_a"})] {
                let (rc, reply) = call(&mut state, args);
                assert_eq!(rc, 10);
                assert_eq!(reply["error_code"], "OUTPUT_NOT_READY");
                assert_eq!(reply["message"], "No output is ready yet");
                assert_eq!(reply["hint"], "Send the same command again in a moment");
            }
        }
        state.outputs = json!({"o_a":{"name":"DP-1","default":true},"o_b":{"name":"DP-2"}});
        let (rc, reply) = call(&mut state, json!({"output":"HDMI-A-1"}));
        assert_eq!(rc, 10);
        assert_eq!(reply["error_code"], "OUTPUT_NOT_READY");
        assert_eq!(reply["message"], "There is no output \"HDMI-A-1\"");
        assert_eq!(
            reply["hint"],
            "Use \"DP-1\" or \"DP-2\", or leave output out for the default"
        );
        // Both ways out that the hint offers work.
        assert_eq!(call(&mut state, json!({"output":"DP-2"})).0, 0);
        assert_eq!(call(&mut state, json!({})).0, 0);

        // A default output that has no name yet cannot be offered.
        state.outputs = json!({"o_a":{"default":true},"o_b":{"name":"DP-2"}});
        for (args, message) in [
            (json!({}), "The default output is not ready yet"),
            (json!({"output":"o_a"}), "Output \"o_a\" is not ready yet"),
            (json!({"output":"DP-9"}), "There is no output \"DP-9\""),
        ] {
            let (rc, reply) = call(&mut state, args);
            assert_eq!(rc, 10);
            assert_eq!(reply["message"], message);
            assert_eq!(reply["hint"], "Use \"DP-2\"");
        }
        assert_eq!(call(&mut state, json!({"output":"DP-2"})).0, 0);
    }

    #[test]
    fn a_settings_refusal_says_to_try_again() {
        let state = State::new();
        let reply = order::transaction(&state, BTreeMap::new(), None)
            .err()
            .unwrap();
        assert_eq!(reply["error_code"], "SETTINGS_NOT_READY");
        assert_eq!(reply["message"], "The settings have not arrived yet");
        assert_eq!(reply["hint"], "Send the same command again in a moment");
    }

    #[test]
    fn layout_dispatch_fallback_refuses_without_panicking() {
        let mut state = State::new();
        let args = json!({"scene":"notes"});
        let command = bus::IncomingCommand {
            generation: 0,
            from: "local".into(),
            command: "shell.scene.layout".into(),
            id: Some("1".into()),
            args: args.clone(),
            body: args.to_string(),
            headers: BTreeMap::new(),
        };
        let (rc, reply) = dispatch_inner(&mut state, "shell", &command, &args);
        assert_eq!(rc, 10);
        assert_eq!(reply["error_code"], "SCENE_NOT_RENDERED");
        assert_eq!(reply["scene"], "notes");
        assert!(reply["hint"].is_string());
    }
}

async fn scenes_snapshot(
    client: &bus::SupervisedClient,
    scenes: &str,
    floor: Option<(Value, u64)>,
) -> Option<Value> {
    for attempt in 0..2 {
        if attempt != 0 {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        if let Ok(Ok(body)) = tokio::time::timeout(
            Duration::from_secs(1),
            client.call(
                scenes,
                "scenes.list",
                json!({"fields":["load_diagnostic","diagnostic"]}),
            ),
        )
        .await
            && body["scenes"].is_array()
            && floor.as_ref().is_none_or(|(instance, revision)| {
                // A fresh RPC may see a restarted loader. Revisions only
                // compare within an instance.
                !body["instance"].is_null()
                    && (body["instance"] != *instance
                        || body["revision"].as_u64().is_some_and(|at| at >= *revision))
            })
        {
            return Some(body);
        }
    }
    None
}

fn scene_notice(
    command: &bus::IncomingCommand,
    scenes: &str,
    topic: &str,
    last_seq: &mut Option<u64>,
) -> Option<(bool, Option<Value>)> {
    if command.header("broker_origin") != Some("local")
        || command.header("broker_service") != Some(scenes)
        || command.topic() != Some(topic)
    {
        return None;
    }
    let mut gap = command.header("gap") == Some("true");
    // noded stamps a sequence before fan-out, so a dropped delivery can
    // leave a sequence hole even when the next event has no gap header.
    if let Some(seq) = command
        .header("topic_seq")
        .and_then(|seq| seq.parse::<u64>().ok())
    {
        gap |= last_seq.is_some_and(|last| seq > last.saturating_add(1));
        *last_seq = Some(seq);
    }
    let delta = serde_json::from_str::<Value>(&command.body)
        .ok()
        .filter(|body| body["delta"] == true);
    (gap || delta.is_some()).then_some((gap, delta))
}

async fn worker_connected(
    client: bus::SupervisedClient,
    service: String,
    comp: String,
    state: Shared,
    mut outgoing: tokio::sync::mpsc::UnboundedReceiver<Outgoing>,
    mut incoming: tokio::sync::mpsc::UnboundedReceiver<bus::IncomingCommand>,
) -> Result<(), String> {
    let scenes = mode::loader_service();
    let scenes_topic = if scenes == "scenes" {
        "scenes.changed".to_owned()
    } else {
        format!("{scenes}.scenes.changed")
    };
    let client = Arc::new(client);
    // One sender connection and a FIFO keep every release behind its acquire.
    // The shell loop must remain free to process the close while that RPC waits.
    let (keyboard_send, mut keyboard_receive) = tokio::sync::mpsc::unbounded_channel();
    let mut keyboard_worker = tokio::task::JoinSet::new();
    let (keyboard_state, keyboard_client, keyboard_comp) =
        (state.clone(), client.clone(), comp.clone());
    keyboard_worker.spawn(async move {
        while let Some((key, ticket, serial)) = keyboard_receive.recv().await {
            panel_keyboard(
                &keyboard_state,
                &keyboard_client,
                &keyboard_comp,
                key,
                ticket,
                serial,
            )
            .await;
        }
    });
    let _previews = crate::thumbnails::start(
        client.clone(),
        comp.clone(),
        state.lock().unwrap().thumbnails.clone(),
    );
    client
        .subscribe_topic(&scenes_topic)
        .await
        .map_err(|e| e.to_string())?;
    for suffix in [
        "corner.input",
        "corner.clicked.v2",
        "corner.entered",
        "corner.left",
        "panel.command",
        "props.changed",
        "chrome.action.hover",
    ] {
        client
            .subscribe_topic(&format!("{comp}.{suffix}"))
            .await
            .map_err(|e| e.to_string())?;
    }
    let binding = settings::session::binding().map_err(|e| format!("settings binding: {e:?}"))?;
    let mut consumer = settings::consumer::Consumer::for_shell(binding)
        .map_err(|e| format!("settings consumer: {e:?}"))?;
    let mut work = None;
    let mut generation = None;
    let mut states = client.subscribe_state();
    state
        .lock()
        .unwrap()
        .set_bus_connected(*states.borrow_and_update() == bus::ConnState::Connected);
    let wake = state.lock().unwrap().bus_wake.clone();
    let mut reported = BTreeMap::new();
    let mut comp_dirty = true;
    let mut comp_retry = None;
    let mut comp_delay = Duration::from_secs(1);
    let mut panel_publish = PanelPublish::new();
    let mut scene_mode_write = None;
    let mut scene_mode_reply = None::<(u64, bus::IncomingCommand, Value)>;
    // Boot inventory is advisory, just like later refreshes. Poll it beside
    // commands so a silent scenes service cannot delay first validation.
    let mut scenes_refresh = None;
    let mut scene_floor = None;
    let mut scenes_stale = true;
    let mut last_scene_seq = None;
    let mut scene_diagnostics = crate::dev_loop::Diagnostics::default();
    let mut pending_scene_deltas = Vec::new();
    #[cfg(test)]
    let mut checkpoints: Vec<bus::IncomingCommand> = Vec::new();
    #[cfg(test)]
    let mut outgoing_checkpoints: Vec<tokio::sync::oneshot::Sender<()>> = Vec::new();
    // The first delivery of a new connection can be taken before the loop has
    // seen that connection. It is newer than all the shell knows, so it waits
    // for the sync above it and is not dropped as an old one. Nothing behind
    // it is taken in the meantime.
    let mut early: Option<bus::IncomingCommand> = None;
    let mut launch_events = LaunchEvents::default();
    loop {
        panel_publish
            .attempt(&state, &service, |notice| {
                let client = &client;
                let service = &service;
                async move {
                    let mut headers = BTreeMap::new();
                    headers.insert("name".into(), format!("{service}.panel.changed"));
                    headers.insert("retain".into(), "false".into());
                    let wire = format!("---\ncommand: {service}.panel.changed\n---\n{notice}");
                    client
                        .call_with_headers_raw("noded", "topic.publish", &headers, &wire)
                        .await
                        .map(|(rc, body, _)| (rc, body))
                        .map_err(|error| error.to_string())
                }
            })
            .await;
        // This samples the Bus epoch coherently, not settingsd availability.
        // Compositor work below is gated directly on the live Bus connection.
        if let Some(live) = settings::native::live_generation(&client) {
            if generation != Some(live) {
                // The connection watch can coalesce a disconnect and reconnect.
                state.lock().unwrap().forget_roster();
                state.lock().unwrap().update_corners(BTreeMap::clear);
                pending_scene_deltas.clear();
                scene_floor = None;
                scenes_stale = true;
                last_scene_seq = None;
                scenes_refresh = Some(Box::pin(scenes_snapshot(&client, &scenes, None)));
                generation = Some(live);
                work = consumer.connected(live);
                reported.clear();
                launch_events.0.clear();
                comp_dirty = true;
                comp_retry = None;
                comp_delay = Duration::from_secs(1);
            }
        } else {
            generation = None;
            scenes_refresh = None;
            state.lock().unwrap().window_previews = false;
            consumer.disconnected();
        }
        if client.is_connected() && comp_dirty && comp_retry.is_none_or(|at| Instant::now() >= at) {
            state.lock().unwrap().window_previews = false;
            let synced = async {
                client.subscribe_topic("noded.props.changed").await?;
                client.call(&comp, "comp.props.watch", json!({})).await?;
                let outputs = client
                    .call(&comp, "comp.props.get", json!({"path":"outputs"}))
                    .await?;
                let info = client.call(&comp, "comp.info", json!({})).await?;
                let mut shared = state.lock().unwrap();
                shared.window_previews = supports_window_previews(&info);
                let mut previews = shared.thumbnails.lock().unwrap();
                previews.bounds = Some(crate::thumbnails::bounds(&info));
                previews.interval_ms = info["capture_window_max"]["interval_ms"]
                    .as_u64()
                    .unwrap_or(250);
                drop(previews);
                shared.sync_outputs(outputs);
                Ok::<_, bus::SupervisedError>(())
            };
            comp_dirty = !matches!(
                tokio::time::timeout(Duration::from_secs(3), synced).await,
                Ok(Ok(()))
            );
            comp_retry = comp_dirty.then(|| comp_retry_after(&mut comp_delay));
        }
        {
            let mut shared = state.lock().unwrap();
            if shared
                .mode_flight
                .as_ref()
                .is_some_and(|f| Instant::now() >= f.deadline)
            {
                eprintln!("viu: panel mode echo timeout; refreshing settings");
                shared.mode_flight = None;
                shared.mode_refresh = true;
            }
            if shared.mode_refresh && work.is_none() {
                work = consumer.refresh();
            }
        }
        // Subscribe and read share one budget, including when settingsd is slow.
        use settings::native::BOOTSTRAP_BUDGET as SETTINGS_WORK_BUDGET;
        let settings_deadline = tokio::time::Instant::now() + SETTINGS_WORK_BUDGET;
        while let Some(action) = work.take() {
            let result = settings::native::execute_until(&client, &action, settings_deadline).await;
            work = consumer.complete(&action, result);
        }
        #[cfg(feature = "test-support")]
        let hold = mode::fixture(&state) && !state.lock().unwrap().mode_refresh;
        #[cfg(not(feature = "test-support"))]
        let hold = false;
        let update = consumer.pending().cloned();
        let snapshot = update.as_ref().map(|u| u.snapshot().clone()).or_else(|| {
            let shared = state.lock().unwrap();
            consumer
                .applied()
                .filter(|s| {
                    consumer.is_confirmed()
                        && (shared.mode_refresh || shared.settings_snapshot.as_ref() != Some(s))
                })
                .cloned()
        });
        if let Some(snapshot) = snapshot.filter(|_| !hold)
            && let Ok(()) = {
                let mut shared = state.lock().unwrap();
                adopt_look(&mut shared, &snapshot)
            }
        {
            use settings::view::View;
            let preferences = crate::preferences::Preferences::prepare(
                &settings::view::Panels::of(&snapshot.values),
            );
            let mut shared = state.lock().unwrap();
            if let Ok(preferences) = preferences {
                mode::adopted(&mut shared, &snapshot);
                for ((_, edge), panel) in &mut shared.panels {
                    if let Some(record) = shell_edge(edge).and_then(|e| preferences.record(e))
                        && record.preference.thickness() > 0.0
                    {
                        let _ = panel.restore_thickness(record.preference.thickness());
                    }
                }
                let previous = mode::EDGES.map(|edge| shared.mode_owner(edge));
                shared.preferences = preferences;
                shared.settings_snapshot = Some(snapshot.clone());
                for (edge, old) in mode::EDGES.into_iter().zip(previous) {
                    let owner = shared.mode_owner(edge);
                    if owner == mode::Owner::Settings || owner != old {
                        shared.apply_stored_mode(edge);
                    }
                }
            }
            shared.panel_preferences =
                serde_json::to_value(&snapshot.values).expect("accepted preference values");
            shared.observe_panels();
            shared.wake();
            if let Some(update) = update {
                consumer.acknowledge(&update);
            }
        }
        let _ = mode::flush(&state, &client).await;
        if scene_mode_write.is_none()
            && let Some((owner, args)) = mode::start_scene_write(&mut state.lock().unwrap())
        {
            let client = client.clone();
            scene_mode_write = Some(tokio::spawn(async move {
                let seq = args["seq"].as_u64().unwrap();
                (seq, mode::submit_scene(&client, owner, args).await)
            }));
        }
        // Compare all local transitions, including UI deadlines and Bus commands.
        // An unchanged panel generates no RPC. Reconnect clears the cache.
        if client.is_connected() && !comp_dirty {
            let reports: Vec<_> = {
                let shared = state.lock().unwrap();
                shared
                    .panels
                    .iter()
                    .map(|(key, p)| {
                        (
                            key.clone(),
                            p.snapshot().mode.as_str().to_owned(),
                            shared
                                .panel_seats
                                .get(key)
                                .cloned()
                                .unwrap_or_else(|| "human".into()),
                        )
                    })
                    .collect()
            };
            for ((output, edge), mode, seat) in reports {
                if reported.get(&(output.clone(), edge.clone())) != Some(&mode) {
                    if report(&client, &comp, &output, &edge, &mode, &seat).await {
                        reported.insert((output, edge), mode);
                    } else {
                        comp_dirty = true;
                        comp_retry = Some(comp_retry_after(&mut comp_delay));
                        break;
                    }
                }
            }
            // Reset only after the whole sync/report round succeeds. A good
            // outputs read must not reset repeated mode-report failures.
            if !comp_dirty {
                comp_delay = Duration::from_secs(1);
            }
        }
        let deadline = consumer
            .retry_deadline()
            .into_iter()
            .chain(
                state
                    .lock()
                    .unwrap()
                    .mode_flight
                    .as_ref()
                    .map(|f| f.deadline),
            )
            .chain(comp_retry.filter(|_| client.is_connected()))
            .chain(panel_publish.retry)
            .min();
        #[cfg(test)]
        if !comp_dirty && deadline.is_none() && consumer.pending().is_none() {
            for checkpoint in outgoing_checkpoints.drain(..) {
                let _ = checkpoint.send(());
            }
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
            result=async {
                match scene_mode_write.as_mut() {
                    Some(write)=>write.await,
                    None=>std::future::pending().await,
                }
            }=>{
                scene_mode_write=None;
                let (seq, (rc, reply)) = result.expect("panel mode task");
                let stored = mode::finish_scene_write(&mut state.lock().unwrap(), rc, &reply);
                if scene_mode_reply.as_ref().is_some_and(|(waiting, _, _)| *waiting <= seq)
                    && let Some((waiting, command, mut receipt)) = scene_mode_reply.take()
                {
                    receipt.as_object_mut().unwrap().remove("pending");
                    receipt["persisted"] = json!(stored && waiting == seq);
                    let (rc, body) = if waiting != seq {
                        receipt["reason"] = json!("SUPERSEDED");
                        receipt["hint"] = json!("Read shell.panel.state for the newer mode");
                        (0, receipt)
                    } else if stored {
                        (0, receipt)
                    } else if rc == 0 && reply["hint"].is_null() {
                        (10, mode::scene_mode_reply_error())
                    } else { (10, reply) };
                    let _=client.respond_parts(command.generation,&command.from,&command.command,command.id.as_deref(),rc,&body.to_string()).await;
                }
            }
            body=async {
                match scenes_refresh.as_mut() {
                    Some(refresh)=>refresh.await,
                    None=>std::future::pending().await,
                }
            }=>{
                scenes_refresh=None;
                if let Some(body)=body {
                    scenes_stale=false;
                    scene_floor=None;
                    scene_diagnostics.reset();
                    scene_diagnostics.apply(&body);
                    for delta in pending_scene_deltas.drain(..) {
                        if !scene_diagnostics.reset_needed(&delta) {
                            scene_diagnostics.apply(&delta);
                        }
                    }
                    update_scene_errors(&state, &scene_diagnostics);
                }
                pending_scene_deltas.clear();
            }
            changed=states.changed()=>{
                let connected = changed.is_ok() && *states.borrow_and_update() == bus::ConnState::Connected;
                state.lock().unwrap().set_bus_connected(connected);
                if changed.is_err(){break;}
            }
            _=wake.notified()=>{}
            _=recovery_deadline(deadline)=>{
                if consumer.retry_deadline().is_some_and(|at| Instant::now() >= at) {work=consumer.retry();}
            }
            action=outgoing.recv()=>{
                let Some(action)=action else {break;};
                match action {
                    #[cfg(test)]
                    Outgoing::Checkpoint(checkpoint)=>{outgoing_checkpoints.push(checkpoint);}
                    Outgoing::ReadMenu(popup)=>{tokio::spawn(window_menu::read(state.clone(),client.clone(),popup));}
                    Outgoing::PickApp(popup,args)=>{
                        let state=state.clone();
                        let client=client.clone();
                        let comp=comp.clone();
                        tokio::spawn(async move {
                            if let Err((message,hint))=window_menu::pick_app(&state,&client,&comp,popup,args).await {
                                eprintln!("INFO window menu refused: {message}. {hint}");
                            }
                        });
                    }
                    Outgoing::BarPick(pick)=>{
                        launch_events.0.remove(&pick.citizen);
                        tokio::spawn(pick.run(state.clone(),client.clone()));
                    }
                    Outgoing::Fire(to,command,body)=>{
                        launch_events.0.remove(&to);
                        let _=client.send(&to,&command,body).await;
                    }
                    Outgoing::SceneInput(to,command,body,input,panel)=>{
                        let headers = BTreeMap::from([("viu_input".into(), input.into())]);
                        launch_events.note(&to,input,panel,Instant::now());
                        if client.send_with_headers(&to, &command, &headers, &body.to_string()).await.is_err() {
                            launch_events.0.remove(&to);
                        }
                    }
                    Outgoing::Register(output,edge)=>{state.lock().unwrap().panel(&output,&edge);reported.remove(&(output,edge));}
                    Outgoing::PanelAcquire(key,ticket)=>{ let _ = keyboard_send.send((key,Some(ticket),None)); }
                    Outgoing::PanelRelease(key,serial)=>{ let _ = keyboard_send.send((key,None,serial)); }
                    #[cfg(test)]
                    Outgoing::Mode(output,edge,mode)=>{if let Some(mode)=PanelMode::parse(&mode) {state.lock().unwrap().input(&output,&edge,PanelInput::SetMode(mode));}}
                    Outgoing::Presented(name,_output,revision)=>{state.lock().unwrap().store.set_mounted(&name,Some(Mounted {handle:revision,revision}));}
                    Outgoing::Frame(name,time)=>{
                        let event=state.lock().unwrap().store.frame_event(&name,true,f64::from(time)/1000.0,1.0/60.0);
                        if let Some((citizen,body))=event {let _=client.send(&citizen,"frame",body).await;}
                    }
                }
            }
            command=async {
                match early.take() {
                    Some(command)=>Some(command),
                    None=>incoming.recv().await,
                }
            }, if early.as_ref().is_none_or(|command| generation.is_some_and(|live| live>=command.generation))=>{
                let Some(command)=command else {break;};
                #[cfg(test)]
                if command.command == "test.checkpoint" { checkpoints.push(command); continue; }
                if command.is_topic_delivery() && generation.is_none_or(|live| command.generation>live) {
                    early=Some(command);
                    continue;
                }
                if command.is_topic_delivery() {
                    // The receiver outlives a drop, so a delivery queued on the
                    // connection before can be drained after the reconnect's
                    // read. It must not overwrite that read: not the outputs,
                    // nor the roster the shell judges its own arrivals by.
                    if command.topic()==Some("noded.props.changed") && command.header("broker_service")==Some("noded") && command.header("broker_origin")==Some("local")
                        && generation==Some(command.generation)
                        && let Ok(body)=serde_json::from_str::<Value>(&command.body) {
                            // A notice that carries `reregistered` says
                            // which present service registered again; one
                            // without it (an older noded) is read as before.
                            let gap = body["gap"] == true || command.header("gap")==Some("true");
                            if state.lock().unwrap().registry_changed(&comp, &body, gap) {comp_dirty=true;comp_retry=None;comp_delay=Duration::from_secs(1);reported.clear();}
                    }
                    if generation==Some(command.generation)
                        && let Some((gap, delta))=scene_notice(&command,&scenes,&scenes_topic,&mut last_scene_seq)
                    {
                        let restarted=delta.as_ref().is_some_and(|body| scene_diagnostics.reset_needed(body));
                        if gap || restarted {
                            // Fence off reads already in flight, including
                            // legacy gaps without an instance or revision.
                            pending_scene_deltas.clear();
                            scene_floor=delta.as_ref().and_then(|body| {
                                body["revision"].as_u64().map(|revision| (body["instance"].clone(),revision))
                            });
                            scenes_stale=true;
                            scenes_refresh=None;
                        }
                        if scenes_stale && scenes_refresh.is_none() {
                            scenes_refresh=Some(Box::pin(scenes_snapshot(&client,&scenes,scene_floor.clone())));
                        }
                        if restarted {
                            scene_diagnostics.reset();
                        }
                        if let Some(body)=delta {
                            scene_diagnostics.apply(&body);
                            update_scene_errors(&state, &scene_diagnostics);
                            if scenes_refresh.is_some() {
                                pending_scene_deltas.push(body);
                            }
                        }
                    }
                    if command.header("broker_service")==Some(comp.as_str()) && command.header("broker_origin")==Some("local")
                        && let Ok(body)=serde_json::from_str::<Value>(&command.body) {
                            let name = command.topic().unwrap_or("");
                            if generation != Some(command.generation) {
                                // The same fence for everything the compositor
                                // says, corners as much as properties: a scale
                                // queued before the drop must not undo the
                                // outputs read after the reconnect.
                                continue;
                            }
                            let gap = body["gap"]==true || command.header("gap")==Some("true");
                            if name == format!("{comp}.props.changed") && gap {comp_dirty=true;comp_retry=None;comp_delay=Duration::from_secs(1);reported.clear();}
                            topic(&state,&comp,name,&body,gap);
                    }
                    if let Some(next)=consumer.native_delivery(&command) {work=Some(next);}
                    continue;
                }
                let args=serde_json::from_str::<Value>(&command.body).unwrap_or_else(|_|command.args.clone());
                if SceneCommand::parse(&service, &command.command) == Some(SceneCommand::LaunchToken) {
                    if command.id.is_some() {
                        let identity = if generation == Some(command.generation) {
                            launch_events.take(&command, &args, Instant::now())
                        } else {
                            Err(launch_refused("STALE_CONNECTION", "Ask from the current Bus connection."))
                        };
                        let client = client.clone();
                        let (comp, state) = (comp.clone(), state.clone());
                        tokio::spawn(async move {
                            let (rc, body) = match identity {
                                Ok(mut request) => {
                                    // The click gave the edge the keyboard. An open page gives it
                                    // back when it closes; a bar never closes, and the launch
                                    // would wait behind it.
                                    if page_open(&state, &request)
                                        && let Some(request) = request.as_object_mut()
                                    {
                                        request.remove("release_serial");
                                    }
                                    request_launch_token(&client, &comp, request).await
                                }
                                Err(refusal) => refusal,
                            };
                            if rc != 0 {
                                tracing::debug!(from = %command.from, %body, "no launch token");
                            }
                            let _ = client.respond_parts(command.generation, &command.from, &command.command, command.id.as_deref(), rc, &body.to_string()).await;
                        });
                    }
                    continue;
                }
                if SceneCommand::parse(&service, &command.command) == Some(SceneCommand::Layout)
                    && command.header("broker_origin") != Some("mesh")
                {
                    if command.id.is_some() {
                        let state = state.clone();
                        let client = client.clone();
                        tokio::spawn(async move {
                            let (rc, body) = readback::query(&state, &args).await;
                            let _ = client.respond_parts(command.generation, &command.from, &command.command, command.id.as_deref(), rc, &body.to_string()).await;
                        });
                    }
                    continue;
                }
                let previous_seq = state.lock().unwrap().mode_seq;
                let (mut rc,mut body)=if SceneCommand::parse(&service, &command.command) == Some(SceneCommand::WindowMenu)
                    && command.header("broker_origin") == Some("local") {
                    match window_menu::drive(&state,&comp,&args,&format!("local:{}",command.from)) {
                        Ok((body, action)) => {
                            match action {
                                Some(Outgoing::BarPick(pick)) => {
                                    launch_events.0.remove(&pick.citizen);
                                    state.lock().unwrap().autofocus_events.0.remove(&pick.citizen);
                                    tokio::spawn(pick.run(state.clone(),client.clone()));
                                    (0,body)
                                }
                                Some(Outgoing::Fire(to,command,args)) => {
                                    // A driven pick is not a person's click on the edge.
                                    launch_events.0.remove(&to);
                                    state.lock().unwrap().autofocus_events.0.remove(&to);
                                    let _=client.send(&to,&command,args).await;
                                    (0,body)
                                }
                                Some(Outgoing::PickApp(popup,args)) => {
                                    match window_menu::pick_app(&state,&client,&comp,popup,args).await {
                                        Ok(()) => (0,body),
                                        Err((message,hint)) => (10,json!({"error_code":"MENU_REFUSED","message":message,"hint":hint})),
                                    }
                                }
                                _ => (0,body),
                            }
                        }
                        Err((message,hint)) => {
                            let mut refusal = json!({"error_code":"MENU_REFUSED","message":message,"hint":hint});
                            if matches!((message,hint), window_menu::STALE | window_menu::SCENE_STALE) {
                                refusal["reason"] = json!("STALE");
                            }
                            (10,refusal)
                        }
                    }
                } else if SceneCommand::parse(&service, &command.command) == Some(SceneCommand::PanelOrder) {
                    order::apply(&state, &client, &command, &args).await
                } else { dispatch(&state,&service,&command,&args) };
                let settings_seq = {
                    let shared=state.lock().unwrap();
                    (rc == 0 && body["pending"] == true && body["mode_owner"] == "settings")
                        .then(|| shared.mode_writes.iter().find(|p| p.seq > previous_seq && body["edge"] == p.edge).map(|p| p.seq))
                        .flatten()
                };
                let failure = mode::flush(&state, &client).await;
                if let Some(seq) = settings_seq {
                    if let Some(failure) = failure {
                        (rc, body) = failure;
                    } else if !state.lock().unwrap().mode_writes.iter().any(|p| p.seq == seq) {
                        body.as_object_mut().unwrap().remove("pending");
                        body.as_object_mut().unwrap().remove("hint");
                        body["persisted"] = json!(true);
                    }
                }
                let publications=std::mem::take(&mut state.lock().unwrap().publish);
                for wire in publications {
                    let mut headers=std::collections::BTreeMap::new();
                    headers.insert("name".into(),format!("{service}.scene.changed"));
                    headers.insert("retain".into(),"false".into());
                    let _=client.call_with_headers_raw("noded","topic.publish",&headers,&wire).await;
                }
                let (scene_seq, scene_write) = {
                    let mut shared = state.lock().unwrap();
                    let seq = if rc == 0 && command.id.is_some()
                        && body["pending"] == true && body["mode_owner"] == "scenes"
                    {
                        shared.mode_writes.iter().find(|p| p.seq > previous_seq && body["edge"] == p.edge).map(|p| p.seq)
                    } else { None };
                    let write = if scene_mode_write.is_none() {
                        mode::start_scene_write(&mut shared)
                    } else { None };
                    (seq, write)
                };
                if let Some((owner, args)) = scene_write {
                    let seq = args["seq"].as_u64().unwrap();
                    let finalise = scene_seq == Some(seq);
                    if finalise {
                        scene_mode_reply = Some((seq, command, body));
                    } else if command.id.is_some() {
                        let _=client.respond_parts(command.generation,&command.from,&command.command,command.id.as_deref(),rc,&body.to_string()).await;
                    }
                    let client = client.clone();
                    scene_mode_write = Some(tokio::spawn(async move {
                        (seq, mode::submit_scene(&client, owner, args).await)
                    }));
                    continue;
                }
                if command.id.is_some() {let _=client.respond_parts(command.generation,&command.from,&command.command,command.id.as_deref(),rc,&body.to_string()).await;}
            }
        }
    }
    Ok(())
}

fn update_scene_errors(state: &Shared, diagnostics: &crate::dev_loop::Diagnostics) {
    let mut shared = state.lock().unwrap();
    let errors = diagnostics.errors();
    if shared.errors != errors {
        shared.errors = errors;
        shared.wake();
    }
}

fn topic(state: &Shared, comp: &str, topic: &str, body: &Value, gap: bool) {
    let mut shared = state.lock().unwrap();
    if topic == format!("{comp}.chrome.action.hover") {
        shared.hover = body["hover"].clone();
        shared.wake();
        return;
    }
    if topic == format!("{comp}.props.changed") {
        let Some(path) = body["path"].as_str() else {
            return;
        };
        if path == "outputs" {
            shared.sync_outputs(body["new"].clone());
            return;
        } else if let Some(rest) = path.strip_prefix("outputs.") {
            if rest.contains('.') {
                let pointer = format!("/{}", rest.replace('.', "/"));
                let Some(slot) = shared.outputs.pointer_mut(&pointer) else {
                    return;
                };
                if *slot == body["new"] {
                    return;
                }
                *slot = body["new"].clone();
            } else {
                if !shared.outputs.is_object() {
                    shared.outputs = json!({});
                }
                let rows = shared.outputs.as_object_mut().unwrap();
                if body["new"].is_null() {
                    if rows.remove(rest).is_none() {
                        return;
                    }
                } else if rows.get(rest) == Some(&body["new"]) {
                    return;
                } else {
                    rows.insert(rest.into(), body["new"].clone());
                }
            }
        } else {
            return;
        }
        shared.outputs_changed();
        return;
    }
    if topic == format!("{comp}.corner.input") {
        shared.corner_events += 1;
        if let Some(phase) = body["phase"].as_str() {
            if shared.corner_phases.len() == 16 {
                shared.corner_phases.remove(0);
            }
            shared.corner_phases.push(phase.into());
        }
        return;
    }
    let key = body["output"].as_str().unwrap_or_default();
    let output = shared
        .contexts
        .keys()
        .map(|(o, _)| o)
        .find(|o| o.as_str() == key || comp_model::snapshot::output_key(o) == key)
        .cloned();
    let entered = topic == format!("{comp}.corner.entered");
    if entered || topic == format!("{comp}.corner.left") {
        let output = output.or_else(|| shared.outputs[key]["name"].as_str().map(String::from));
        shared.update_corners(|corners| {
            // A gap can arrive alone or accompany a fresh event.
            if gap {
                corners.clear();
            }
            let Some(output) = output else { return };
            let (Some(seat @ ("human" | "agent")), Some(corner @ ("tl" | "tr" | "bl" | "br"))) =
                (body["seat"].as_str(), body["corner"].as_str())
            else {
                return;
            };
            let engagement = (output, corner.to_owned());
            if entered {
                corners.insert(seat.into(), engagement);
            } else if corners.get(seat) == Some(&engagement) {
                corners.remove(seat);
            }
        });
        return;
    }
    let Some(output) = output else {
        return;
    };
    if topic == format!("{comp}.panel.command") {
        if let Some(edge) = body["edge"].as_str() {
            shared.input(
                &output,
                edge,
                if body["action"] == "reveal" {
                    PanelInput::HolderReveal
                } else {
                    PanelInput::HolderConceal
                },
            );
        }
    } else if topic == format!("{comp}.corner.clicked.v2") {
        let edge = match body["corner"].as_str() {
            Some("tl") => "left",
            Some("bl") => "bottom",
            Some("br") => "right",
            Some("tr") => "top",
            _ => return,
        };
        let input = match body["button"].as_str() {
            Some("left") => PanelInput::PinToggle,
            Some("right") => PanelInput::DockToggle,
            _ => return,
        };
        let page_output = shared
            .edge_page(&output, edge)
            .map_or_else(|| output.clone(), |(name, _)| name);
        if shared.holds.contains_key(&(page_output, edge.into())) {
            return;
        }
        let seat = if body["seat"] == "agent" {
            "agent"
        } else {
            "human"
        };
        shared.input_at(
            &output,
            edge,
            input,
            Some(mode::Source {
                seat,
                revision: None,
            }),
        );
        shared
            .panel_seats
            .insert((output, edge.into()), seat.into());
    }
}
fn dispatch(
    state: &Shared,
    service: &str,
    command: &bus::IncomingCommand,
    args: &Value,
) -> (u8, Value) {
    if matches!(command.command.as_str(), "HELP" | "app.describe") {
        return (0, json!({"commands":SceneCommand::manifest(service)}));
    }
    if command.header("broker_origin") == Some("mesh") {
        return (
            10,
            json!({"error_code":"FORBIDDEN","message":"Furniture authority requires a local broker caller","hint":"Call from the local broker."}),
        );
    }
    if SceneCommand::parse(service, &command.command) == Some(SceneCommand::Stats) {
        if !args.is_object()
            || args
                .get("output")
                .is_some_and(|v| !v.is_null() && !v.is_string())
            || args.get("viewport").is_some_and(|v| v != "root")
        {
            return (10, json!({"error_code":"ARGUMENT"}));
        }
        // Presentation can register a context while holding its lock.
        // Release the host lock before reading any context data.
        let (contexts, layout_captures) = {
            let state = state.lock().unwrap();
            (state.contexts.clone(), state.layouts.captures)
        };
        let surfaces: Vec<_> = contexts
            .iter()
            .filter(|((output, _), _)| args["output"].as_str().is_none_or(|o| o == output))
            .map(|((output, surface), ctx)| {
                json!({
                    "output":output,"surface":surface,
                    "stats":toolkit::drive::frame_stats(ctx, egui::ViewportId::ROOT)
                })
            })
            .collect();
        return (
            0,
            json!({"available":!surfaces.is_empty(),"surfaces":surfaces,"layout_captures":layout_captures}),
        );
    }
    let mut shared = state.lock().unwrap();
    let result = dispatch_inner(&mut shared, service, command, args);
    if SceneCommand::parse(service, &command.command).is_some_and(SceneCommand::mutates) {
        shared.observe_panels();
    }
    result
}
// SurfaceInfo names the Wayland output; behaviours receive the stable Bus key.
fn stamp_output(body: &mut Value, state: &State, output: &str) {
    if let Some(body) = body.as_object_mut() {
        // Surface identity owns this field; never trust a widget-supplied key,
        // including when the surface output has just disappeared.
        body.remove("output");
        if let Some(key) = state.resolve_output(Some(output)) {
            body.insert("output".into(), json!(key));
        }
    }
}

fn popup_close(name: &str) -> (&'static str, Value) {
    if name == "editor" {
        ("scenes.editor.close", json!({}))
    } else {
        ("scenes.close", json!({"name":name}))
    }
}

fn dispatch_inner(
    shared: &mut State,
    service: &str,
    command: &bus::IncomingCommand,
    args: &Value,
) -> (u8, Value) {
    let Some(kind) = SceneCommand::parse(service, &command.command) else {
        return (10, json!({"error_code":"UNKNOWN_COMMAND"}));
    };
    if args
        .get("output")
        .is_some_and(|value| !value.is_null() && !value.is_string())
    {
        return (
            10,
            json!({"error_code":"BAD_ARGUMENT","message":"output must be a string"}),
        );
    }
    let resolved = shared.resolve_output(args["output"].as_str());
    if args.get("output").is_some_and(|value| !value.is_null()) && resolved.is_none() {
        return (10, shared.output_refusal(args["output"].as_str()));
    }
    let output = resolved.clone().unwrap_or_default();
    // Bus callers may use the compositor's stable output key; layer clients
    // identify that same output by its Wayland name.
    let output = shared
        .outputs
        .get(&output)
        .and_then(|row| row["name"].as_str())
        .unwrap_or(&output)
        .to_owned();
    let edge = if matches!(kind, SceneCommand::Panel { corner: true, .. }) {
        match args["corner"].as_str() {
            Some("tl") => "left",
            Some("bl") => "bottom",
            Some("br") => "right",
            Some("tr") => "top",
            _ => {
                return (
                    10,
                    json!({"error_code":"BAD_ARGUMENT","message":"unknown corner"}),
                );
            }
        }
    } else {
        args["edge"].as_str().unwrap_or("bottom")
    };
    if args.get("edge").is_some_and(|value| !value.is_string()) || shell_edge(edge).is_none() {
        return (
            10,
            json!({"error_code":"BAD_ARGUMENT","message":"unknown edge"}),
        );
    }
    let result = match kind {
        SceneCommand::Stats => unreachable!("passive query handled before locking"),
        SceneCommand::Ping => json!({"service":service,"status":"ok","engine":"viu"}),
        SceneCommand::Info => {
            json!({"service":service,"engine":"viu","commands":SceneCommand::names(service),"pending":["dialogs"],"window_previews":shared.window_previews})
        }
        SceneCommand::List => shared
            .store
            .list(&comp_model::snapshot::output_key(&output)),
        SceneCommand::PropsGet => {
            let Some(id) = resolved else {
                return (10, shared.output_refusal(args["output"].as_str()));
            };
            let mut snapshot = shared.panel_snapshot(&id);
            snapshot["corner_events"] = json!(shared.corner_events);
            snapshot["corner_phases"] = json!(shared.corner_phases);
            snapshot["window_previews"] = json!(shared.window_previews);
            if let Some(path) = args["path"].as_str().filter(|path| !path.is_empty()) {
                for part in path.split('.') {
                    snapshot = snapshot.get(part).cloned().unwrap_or(Value::Null);
                }
            }
            snapshot
        }
        SceneCommand::PanelState => {
            let Some(id) = resolved else {
                return (10, shared.output_refusal(args["output"].as_str()));
            };
            let mut snapshot = shared.panel_snapshot(&id);
            let row = snapshot["panels"][edge].as_object().unwrap().clone();
            snapshot.as_object_mut().unwrap().extend(row);
            snapshot
        }
        SceneCommand::PanelModesAdopt => {
            return mode::adopt_table(shared, command, args);
        }
        SceneCommand::PanelHold => {
            if output.is_empty() {
                return (10, shared.output_refusal(args["output"].as_str()));
            }
            let (Some(owner), Some(held)) = (
                args["owner"].as_str().filter(|s| !s.is_empty()),
                args["held"].as_bool(),
            ) else {
                return (10, json!({"error_code":"BAD_ARGUMENT"}));
            };
            let key = (output.clone(), edge.to_owned());
            if let Some(hold) = shared.holds.get(&key)
                && hold.owner != owner
            {
                return (
                    10,
                    json!({"error_code":"PANEL_HELD","hold_owner":hold.owner}),
                );
            }
            let page = args.get("page").filter(|p| !p.is_null());
            if page.is_some_and(|p| p.as_str().is_none()) {
                return (10, json!({"error_code":"BAD_ARGUMENT"}));
            }
            let mut dismiss = false;
            let was_notes = edge == "right" && shared.notes_selected(&output);
            if held {
                if let Some(page) = page.and_then(Value::as_str)
                    && !shared.page_order(&output, edge).iter().any(|p| p == page)
                {
                    return (10, json!({"error_code":"UNKNOWN_PAGE"}));
                }
                let anchor = args
                    .get("anchor")
                    .and_then(|anchor| Some((anchor["x"].as_f64()?, anchor["y"].as_f64()?)));
                if args.get("anchor").is_some() && (anchor.is_none() || page.is_none()) {
                    return (10, json!({"error_code":"BAD_ARGUMENT"}));
                }
                let page = page.and_then(Value::as_str);
                if page.is_some() {
                    shared
                        .page_keyboard_returns
                        .retain(|(target_output, _), _| target_output != &output);
                }
                let new_page = !shared
                    .holds
                    .get(&key)
                    .is_some_and(|hold| hold.page.as_deref() == page);
                if new_page {
                    let same_edge_press = shared.autofocus_events.from_edge(&key);
                    if let Some(page) = page
                        && command.from == mode::loader_service()
                        && command.header("broker_origin") == Some("local")
                        && let Some(citizen) = args["autofocus"].as_str()
                        && shared
                            .content_for_page(&output, edge, Some(page))
                            .is_none_or(|(_, c)| view::autofocus(&c.tree).is_some())
                        && let Some(deadline) = shared.autofocus_events.take(citizen)
                    {
                        let request = PanelAutofocusRequest {
                            ticket: shared.panel_revision,
                            deadline,
                            release_on_failure: shared.keyboard_requested.contains(&key),
                        };
                        shared
                            .autofocus
                            .insert(key.clone(), PanelAutofocus::Reveal(request));
                    } else {
                        if !same_edge_press {
                            shared.release_panel_keyboard(&key);
                        }
                        shared.autofocus.remove(&key);
                    }
                }
                // An idempotent hold or anchor update keeps its place.
                let opened_at = shared
                    .holds
                    .get(&key)
                    .filter(|hold| hold.page.as_deref() == page)
                    .map_or_else(
                        || {
                            shared
                                .holds
                                .values()
                                .map(|hold| hold.opened_at)
                                .max()
                                .unwrap_or(0)
                                + 1
                        },
                        |hold| hold.opened_at,
                    );
                shared.holds.insert(
                    key,
                    PanelHold {
                        owner: owner.into(),
                        page: page.map(str::to_owned),
                        anchor,
                        opened_at,
                    },
                );
            } else {
                let serial = args["release_serial"]
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok());
                if shared.keyboard_requested.remove(&key)
                    || shared
                        .holds
                        .get(&key)
                        .is_some_and(|hold| hold.page.is_some())
                        && shared
                            .content(&output, edge)
                            .is_some_and(|(_, content)| view::autofocus(&content.tree).is_some())
                {
                    queue_release(&mut shared.keyboard_releases, key.clone(), serial);
                }
                shared.autofocus.remove(&key);
                let hold = shared.holds.remove(&key);
                if let Some(page) = hold.and_then(|hold| hold.page) {
                    // Only the scene loader's own close may move the keyboard.
                    if command.from == mode::loader_service()
                        && command.header("broker_origin") == Some("local")
                        && args["successor"] != true
                        && !shared.holds.iter().any(|((target_output, _), hold)| {
                            target_output == &output && hold.page.is_some()
                        })
                    {
                        for target in [
                            key,
                            (output.clone(), "top".into()),
                            (output.clone(), "bottom".into()),
                        ] {
                            queue_release(&mut shared.page_keyboard_returns, target, serial);
                        }
                    }
                    let now = shared.started.elapsed();
                    // A popup only borrows visibility. Dismiss the panel live,
                    // even under the pointer. Keep docks and pinned bars.
                    let base_seated = shared
                        .page_order(&output, edge)
                        .iter()
                        .any(|id| id != &page);
                    let panel = shared.panel(&output, edge);
                    let mode = panel.snapshot().mode;
                    dismiss = mode == PanelMode::Hidden
                        || (mode == PanelMode::Pinned && !is_bar(edge) && !base_seated);
                    if dismiss && mode == PanelMode::Pinned {
                        let _ = panel.apply(now, PanelInput::SetMode(PanelMode::Hidden));
                    }
                    if dismiss {
                        let _ = panel.apply(now, PanelInput::Hold(false));
                        if edge == "right" && page == "scene-notes" {
                            // Keep painting this page through the close fade
                            // before exposing the user's previous selection.
                            shared.closing_notes.insert(output.clone());
                        }
                    }
                }
            }
            shared.input(
                &output,
                edge,
                if dismiss {
                    PanelInput::Escape
                } else {
                    PanelInput::Hold(held)
                },
            );
            if held
                && !was_notes
                && edge == "right"
                && shared.notes_selected(&output)
                && !shared.notes_reveals.contains_key(&output)
            {
                toast::begin_handover(shared, &output);
            }
            let id = resolved.as_deref().unwrap();
            let mut snapshot = shared.panel_snapshot(id);
            let row = snapshot["panels"][edge].as_object().unwrap().clone();
            snapshot.as_object_mut().unwrap().extend(row);
            snapshot
        }
        SceneCommand::PanelPageSet => {
            if output.is_empty() {
                return (10, shared.output_refusal(args["output"].as_str()));
            }
            let Some(id) = args["id"].as_str() else {
                return (10, json!({"error_code":"BAD_ARGUMENT"}));
            };
            let known = shared
                .page_order(&output, edge)
                .iter()
                .any(|page| page == id);
            if !known {
                return (10, json!({"error_code":"UNKNOWN_PAGE"}));
            }
            shared
                .selected
                .insert((output.clone(), edge.into()), id.into());
            shared.wake();
            json!({"accepted":true,"applied":true,"page":id})
        }
        SceneCommand::PanelResize => {
            if output.is_empty() {
                return (10, shared.output_refusal(args["output"].as_str()));
            }
            let Some(px) = args["thickness_px"].as_f64().filter(|v| v.is_finite()) else {
                return (10, json!({"error_code":"BAD_ARGUMENT"}));
            };
            if shared
                .panel(&output, edge)
                .resize_thickness(
                    px as f32,
                    edges::resize_thickness_range(shell_edge(edge).unwrap()),
                )
                .is_err()
            {
                return (10, json!({"error_code":"PANEL_RESIZE_REJECTED"}));
            }
            shared.wake();
            json!({"accepted":true,"applied":true})
        }
        SceneCommand::PanelMode | SceneCommand::Panel { .. } => {
            let input = match kind {
                SceneCommand::PanelMode => match args["mode"].as_str().and_then(PanelMode::parse) {
                    Some(mode) => PanelInput::SetMode(mode),
                    None => {
                        return (
                            10,
                            json!({"error_code":"INVALID_ARGS","field":"mode","hint":"Use hidden, pinned or docked"}),
                        );
                    }
                },
                SceneCommand::Panel { kind, .. } => match kind {
                    crate::panels::PanelCommand::Show => PanelInput::Reveal,
                    crate::panels::PanelCommand::Hide => PanelInput::Hide,
                    crate::panels::PanelCommand::Toggle => PanelInput::ToggleShown,
                    crate::panels::PanelCommand::Pin => PanelInput::Pin,
                    crate::panels::PanelCommand::Unpin => PanelInput::Release,
                    crate::panels::PanelCommand::Dock => PanelInput::Dock,
                },
                _ => unreachable!(),
            };
            let restore = kind == SceneCommand::PanelMode && args["intent"] == "restore";
            if kind == SceneCommand::PanelMode && args.get("intent").is_some() && !restore {
                return (
                    10,
                    json!({"error_code":"INVALID_ARGS","field":"intent","hint":"Omit intent for a user choice or use restore for a live-only change"}),
                );
            }
            let legacy_restore = kind == SceneCommand::PanelMode
                && shared.scene_mode_owner.is_none()
                && args.get("intent").is_none()
                && args.get("expected_revision").is_none()
                && command.header("broker_origin") == Some("local")
                && command.from == mode::loader_service();
            let explicit = mode::explicit(input);
            let page = explicit.then(|| shared.edge_page(&output, edge)).flatten();
            let page_output = page.as_ref().map_or(output.as_str(), |(name, _)| name);
            if explicit && let Some(hold) = shared.holds.get(&(page_output.into(), edge.into())) {
                let hint = if let Some(scene) = shared.held_scene(page_output, edge, hold) {
                    let (command, _) = popup_close(&scene);
                    if scene == "editor" {
                        format!("{command} {{}}")
                    } else {
                        format!("{command} {{name: {}}}", json!(scene))
                    }
                } else {
                    format!(
                        "shell.panel.hold {{edge: {}, output: {}, owner: {}, held: false}}",
                        json!(edge),
                        json!(shared.resolve_output(Some(page_output))),
                        json!(hold.owner)
                    )
                };
                return (
                    10,
                    json!({
                        "error_code":"PANEL_HELD", "edge":edge, "hold_owner":hold.owner,
                        "message":"The hold takes precedence over mode changes. Release it to change the mode.",
                        "hint":hint
                    }),
                );
            }
            let revision = if explicit && let Some(value) = args.get("expected_revision") {
                let Some(snapshot) = shared.settings_snapshot.as_ref() else {
                    return (10, State::settings_refusal());
                };
                match serde_json::from_value(value.clone()) {
                    Ok(revision) if revision == snapshot.revision => Some(revision),
                    Ok(_) => {
                        return (
                            10,
                            json!({"error_code":"conflict","hint":"Read shell.panel.state and retry with its settings_revision"}),
                        );
                    }
                    Err(_) => {
                        return (
                            10,
                            json!({"error_code":"INVALID_ARGS","field":"expected_revision","hint":"Use settings_revision from shell.panel.state"}),
                        );
                    }
                }
            } else {
                None
            };
            if output.is_empty() {
                return (10, shared.output_refusal(args["output"].as_str()));
            }
            let owner = shared.mode_owner(edge);
            let own_scene = explicit && !restore && {
                let pages: BTreeSet<_> = shared
                    .outputs
                    .as_object()
                    .into_iter()
                    .flat_map(|rows| rows.values())
                    .filter_map(|row| row["name"].as_str())
                    .flat_map(|name| shared.page_order(name, edge))
                    .collect();
                shared.store.scenes().any(|(_, entry)| {
                    entry.document.citizen == command.from
                        && pages.contains(&mount::page_id(entry.tree()))
                })
            };
            let mut receipt = json!({"edge":edge,"output":resolved,"mode_owner":owner.as_str(),"persisted":false});
            if own_scene && shared.scene_mode_owner.is_some() {
                receipt["mode"] = json!(shared.panel(&output, edge).snapshot().mode.as_str());
                receipt["applied"] = json!(false);
                receipt["reason"] = json!("SCENE_SELF_MODE");
                receipt["hint"] = json!(
                    "set default_mode in template.conf.mix; the user's choice is stored per edge"
                );
                return (0, receipt);
            }
            let source = (!restore && !legacy_restore && !own_scene).then_some(mode::Source {
                seat: "bus",
                revision,
            });
            shared.input_at(&output, edge, input, source);
            let live = shared.panel(&output, edge).snapshot().mode;
            receipt["mode"] = json!(live.as_str());
            if explicit && owner == mode::Owner::Scenes && page.is_none() {
                receipt["reason"] = json!("EDGE_EMPTY");
                receipt["hint"] = json!(format!(
                    "scenes.move {{name, edge:{}}} puts a panel here",
                    json!(edge)
                ));
            } else if restore || legacy_restore || own_scene {
                receipt["reason"] = json!("LIVE_ONLY");
                receipt["hint"] = json!("Use a panel control to make a stored choice");
            } else if explicit {
                let queued = shared.mode_writes.iter().any(|p| p.edge == edge);
                if queued {
                    receipt["pending"] = json!(true);
                    receipt["hint"] = json!("The panel owner will confirm the queued mode");
                } else if shared.stored_mode(edge) == Some(live) {
                    receipt["persisted"] = json!(true);
                } else {
                    receipt["reason"] = json!("UNCHANGED");
                    receipt["hint"] = json!("The panel is already in this mode");
                }
            } else if input == PanelInput::Hide && live != PanelMode::Hidden {
                receipt["hint"] = json!(format!(
                    "shell.panel.mode {{edge:{}, mode:\"hidden\"}} keeps it hidden",
                    json!(edge)
                ));
            }
            receipt
        }
        SceneCommand::Frame => match shared
            .store
            .arm_frame(args["scene"].as_str().unwrap_or_default(), &command.from)
        {
            Ok(()) => json!({"armed":true}),
            Err(error) => return (10, error),
        },
        SceneCommand::Layout => {
            return readback::refused(
                args["scene"].as_str().unwrap_or_default(),
                "Query the local shell service for layout after the scene is visible.",
            );
        }
        SceneCommand::LaunchToken => unreachable!("launch token handled by the Bus worker"),
        SceneCommand::ToastShow | SceneCommand::ToastHide => {
            let name = args["scene"].as_str().unwrap_or_default();
            let visible = kind == SceneCommand::ToastShow;
            let height = if visible && args.get("h").is_some() {
                let Some(h) = args["h"]
                    .as_f64()
                    .or_else(|| args["h"].as_str().and_then(|h| h.parse::<f64>().ok()))
                    .filter(|h| h.is_finite())
                else {
                    return (
                        10,
                        json!({"error_code":"INVALID_HEIGHT","message":"h must be a finite number"}),
                    );
                };
                Some(h.clamp(60.0, 2048.0) as f32)
            } else {
                None
            };
            if output.is_empty() {
                return (10, shared.output_refusal(args["output"].as_str()));
            }
            if let Err(error) = shared.store.set_toast_visible(
                name,
                visible,
                &comp_model::snapshot::output_key(&output),
                height,
            ) {
                return (10, error);
            }
            shared.wake();
            json!({"scene":name,"visible":visible,"applied":true})
        }
        SceneCommand::Load
        | SceneCommand::Validate
        | SceneCommand::Patch
        | SceneCommand::Get
        | SceneCommand::Describe
        | SceneCommand::Unload
        | SceneCommand::Watch => {
            if output.is_empty() {
                return (10, shared.output_refusal(args["output"].as_str()));
            }
            let output = comp_model::snapshot::output_key(&output);
            let mut mount = SceneMount {
                output: &output,
                owner: &command.from,
                accepted_at: command.generation,
            };
            let result = shared.store.dispatch(kind, &command.body, args, &mut mount);
            shared.publish.extend(result.publish);
            shared.wake();
            return (
                result.rc,
                serde_json::from_str(&result.body).unwrap_or(Value::Null),
            );
        }
        _ => {
            return (
                10,
                json!({"error_code":"NOT_IMPLEMENTED","message":"Dialog and menu presentation follows the furniture client"}),
            );
        }
    };
    (0, result)
}

#[cfg(test)]
#[path = "../../../tests/lib/idle_bus.rs"]
mod idle_bus;

#[cfg(test)]
mod idle_tests {
    use super::*;

    struct StateWake {
        state: Shared,
        wake: Arc<dyn Fn() + Send + Sync>,
    }

    impl Drop for StateWake {
        fn drop(&mut self) {
            self.state
                .lock()
                .unwrap()
                .wakes
                .retain(|wake| !Arc::ptr_eq(wake, &self.wake));
        }
    }

    async fn state_ready(state: &Shared, description: &str, predicate: impl Fn(&State) -> bool) {
        let (changed, mut changes) = tokio::sync::watch::channel(());
        // Subscribe before checking the predicate. Use the real scene waker,
        // without consuming the worker's own bus_wake notification.
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            changed.send_modify(|_| {});
        });
        state.lock().unwrap().wakes.push(wake.clone());
        let _subscription = StateWake {
            state: state.clone(),
            wake,
        };
        idle_bus::ready(description, async {
            loop {
                changes.borrow_and_update();
                if predicate(&state.lock().unwrap()) {
                    break;
                }
                changes.changed().await.expect("scene waker dropped");
            }
        })
        .await;
    }

    #[tokio::test]
    async fn topbar_bus_light_tracks_shell_disconnect_and_reconnect() {
        let mut broker = test_broker::Broker::bounce_stable();
        let state = Arc::new(Mutex::new(State::new()));
        state
            .lock()
            .unwrap()
            .store
            .request_mounted(
                SceneCommand::Load,
                "",
                &json!({"source": include_str!("../../../share/scenes/topbar/scene.mix")}),
                Some(&SceneMount {
                    output: "example",
                    owner: "scenes",
                    accepted_at: 1,
                }),
            )
            .unwrap();
        let (send, recv) = tokio::sync::mpsc::unbounded_channel();
        let mut program = Program {
            edge: "top".into(),
            state: state.clone(),
            send,
            views: BTreeMap::new(),
            last: BTreeMap::new(),
            cold: false,
            cold_frame: false,
            surface_origins: BTreeMap::new(),
        };
        let ctx = egui::Context::default();
        program.setup(&ctx);
        let info = SurfaceInfo {
            output: Some("example".into()),
            width: 1366,
            height: 32,
            scale: 1.0,
        };
        let mut check_light = |colour: &str, opacity: f64, tip: &str| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1366.0, 32.0),
                )),
                ..Default::default()
            };
            ctx.run_ui(input, |ui| program.show(ui, &info))
                .drop_without_applying_deltas();
            let tree = program.views["example"].view.resolved_tree();
            let dot = &tree.nodes["bus_dot"].ports;
            assert_eq!(dot["background"], colour);
            assert_eq!(dot["opacity"].as_f64(), Some(opacity));
            assert_eq!(dot["pulse_hz"].as_f64(), Some(0.0));
            assert_eq!(tree.nodes["bus_light"].ports["tooltip"]["title"], tip);
        };
        check_light("panel.muted", 0.55, "Bus: idle (0 msg/s)");

        let (client, incoming, forward) = idle_bus::native(&broker, "shell").await;
        let task = tokio::spawn(worker_connected(
            client,
            "shell".into(),
            "comp".into(),
            state.clone(),
            recv,
            incoming,
        ));
        state_ready(&state, "shell connected", |state| {
            state.bus_connected == Some(true)
        })
        .await;
        check_light("panel.muted", 0.55, "Bus: idle (0 msg/s)");
        broker.stop();
        state_ready(&state, "shell disconnected", |state| {
            state.bus_connected == Some(false)
        })
        .await;
        check_light("panel.danger.mark", 1.0, "Bus: unavailable");
        check_light("panel.danger.mark", 1.0, "Bus: unavailable");
        broker.bounce();
        state_ready(&state, "shell reconnected", |state| {
            state.bus_connected == Some(true)
        })
        .await;
        check_light("panel.muted", 0.55, "Bus: idle (0 msg/s)");
        task.abort();
        forward.abort();
    }

    #[tokio::test]
    async fn previews_follow_only_compositor_registration_lifecycle() {
        let broker = test_broker::Broker::start();
        let _settings = idle_bus::Service::start(&broker, "settingsd").await;
        let comp = idle_bus::Service::start(&broker, "comp").await;
        comp.responses.lock().unwrap().insert("comp.info".into(),
            json!({"capture_window_max":{"width":1024,"height":768,"in_flight":1,"interval_ms":200}}));
        let state = Arc::new(Mutex::new(State::new()));
        let (client, mut incoming, native_forward) = idle_bus::native(&broker, "shell").await;
        let generation = client.connection_generation();
        let (inject, receive) = tokio::sync::mpsc::unbounded_channel();
        let forward = inject.clone();
        let bridge = tokio::spawn(async move {
            while let Some(command) = incoming.recv().await {
                // Supply deterministic full-set/arrival/removal shapes below.
                if command.topic() != Some("noded.props.changed") {
                    forward.send(command).unwrap();
                }
            }
        });
        let (_send, recv) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(worker_connected(
            client,
            "shell".into(),
            "comp".into(),
            state.clone(),
            recv,
            receive,
        ));
        comp.checkpoint("shell").await;
        assert!(state.lock().unwrap().window_previews);
        for (old, new, expected) in [
            (json!([]), json!(["unrelated"]), true),
            (json!(["comp"]), json!([]), false),
            (json!([]), json!(["comp"]), true),
        ] {
            let before = comp.count("comp.info");
            inject
                .send(bus::IncomingCommand {
                    generation,
                    from: "noded".into(),
                    command: "props.changed".into(),
                    id: None,
                    args: Value::Null,
                    body: json!({"path":"services.registered","old":old,"new":new}).to_string(),
                    headers: BTreeMap::from([
                        ("topic".into(), "noded.props.changed".into()),
                        ("broker_service".into(), "noded".into()),
                        ("broker_origin".into(), "local".into()),
                    ]),
                })
                .unwrap();
            comp.checkpoint("shell").await; // Same incoming FIFO, after this event's recovery.
            assert_eq!(
                state.lock().unwrap().window_previews,
                expected,
                "registration lifecycle must preserve truthful previews: old={old}, new={new}"
            );
            if new == json!(["comp"]) {
                assert_eq!(
                    comp.count("comp.info"),
                    before + 1,
                    "arrival must refresh capability"
                );
            } else {
                assert_eq!(
                    comp.count("comp.info"),
                    before,
                    "unrelated/departure must not refresh"
                );
            }
        }
        task.abort();
        bridge.abort();
        native_forward.abort();
    }

    #[test]
    fn previews_require_the_bounded_capture_contract() {
        assert!(!supports_window_previews(&json!({})));
        assert!(!supports_window_previews(&json!({"window_previews":true})));
        let mut info = json!({"capture_window_max":{"width":512,"height":512,"in_flight":1,"interval_ms":250}});
        assert!(supports_window_previews(&info));
        info["capture_window_max"] =
            json!({"width":1024,"height":768,"in_flight":2,"interval_ms":500});
        assert!(supports_window_previews(&info));
        info["capture_window_max"]["in_flight"] = json!(0);
        assert!(!supports_window_previews(&info));
        info["capture_window_max"]["in_flight"] = json!(1);
        info["capture_window_max"]["interval_ms"] = json!(0);
        assert!(!supports_window_previews(&info));
        info["capture_window_max"]["interval_ms"] = json!(250);
        info["capture_window_max"]
            .as_object_mut()
            .unwrap()
            .remove("height");
        assert!(!supports_window_previews(&info));
    }

    #[tokio::test]
    async fn silent_scenes_does_not_block_first_validation() {
        let broker = test_broker::Broker::start();
        let (scenes, mut requests, scenes_forward) = idle_bus::native(&broker, "scenes").await;
        let _settings = idle_bus::Service::start(&broker, "settingsd").await;
        let comp = idle_bus::Service::start(&broker, "comp").await;
        let (client, mut delivered, forward) = idle_bus::native(&broker, "shell").await;
        let generation = client.connection_generation();
        let (deliver, incoming) = tokio::sync::mpsc::unbounded_channel();
        let relay = deliver.clone();
        let relay = tokio::spawn(async move {
            while let Some(command) = delivered.recv().await {
                if relay.send(command).is_err() {
                    break;
                }
            }
        });
        let (_send, recv) = tokio::sync::mpsc::unbounded_channel();
        let state = Arc::new(Mutex::new(State::new()));
        let task = tokio::spawn(worker_connected(
            client,
            "shell".into(),
            "comp".into(),
            state.clone(),
            recv,
            incoming,
        ));
        // Delivery of the boot inventory request is the readiness event.
        // Settings/appearance startup before it is not a latency benchmark.
        let request = idle_bus::ready("first scenes.list delivery", requests.recv())
            .await
            .unwrap();
        assert_eq!(request.command, "scenes.list");
        // Withhold the boot answer until validation replies. Invalid source
        // gets a refusal without needing a GUI or a valid scene fixture.
        let reply = idle_bus::ready(
            "first validation reply while scenes is silent",
            scenes.call("shell", "shell.scene.validate", json!({"source":"invalid"})),
        )
        .await;
        assert!(reply.unwrap_err().to_string().contains("OUTPUT_NOT_READY"));
        // A delta that arrives before the boot RPC answers must survive
        // adoption of the older snapshot without another RPC.
        let mut notice = bus::BusMessage::new().with_header("command", "scenes.changed");
        notice.body = json!({"delta":true,"instance":"loader","revision":2,
            "scenes":[{"name":"panel","diagnostic":{"message":"live error"}}]})
        .to_string();
        scenes
            .call_with_headers_raw(
                "noded",
                "topic.publish",
                &BTreeMap::from([
                    ("name".into(), "scenes.changed".into()),
                    ("retain".into(), "false".into()),
                ]),
                &notice.to_wire(),
            )
            .await
            .unwrap();
        // The broker queued the delta before acknowledging its publication;
        // this incoming FIFO checkpoint proves the worker processed it.
        comp.checkpoint("shell").await;
        scenes
            .respond_parts(
                request.generation,
                &request.from,
                &request.command,
                request.id.as_deref(),
                0,
                &json!({"instance":"loader","revision":1,
                    "scenes":[{"name":"boot","diagnostic":{"message":"boot error"}}]})
                .to_string(),
            )
            .await
            .unwrap();
        // Boot's causal bound: adoption proves validation replied before the
        // boot scenes_snapshot deadline. An answer after timeout is discarded.
        // The readiness ceiling only catches a stuck wait for this evidence.
        state_ready(&state, "authoritative boot scene errors", |state| {
            state.errors.contains_key("boot")
        })
        .await;
        assert!(state.lock().unwrap().errors["boot"].contains("boot error"));
        assert!(state.lock().unwrap().errors["panel"].contains("live error"));
        comp.checkpoint("shell").await;
        assert!(
            requests.try_recv().is_err(),
            "a scene delta caused an inventory read"
        );
        let gap_notice = |owner: Option<&str>, body: Value| {
            let mut headers = BTreeMap::from([
                ("topic".into(), "scenes.changed".into()),
                ("broker_origin".into(), "local".into()),
                ("gap".into(), "true".into()),
            ]);
            if let Some(owner) = owner {
                headers.insert("broker_service".into(), owner.into());
            }
            bus::IncomingCommand {
                generation,
                from: owner.unwrap_or("test").into(),
                command: "scenes.changed".into(),
                id: None,
                args: Value::Null,
                body: body.to_string(),
                headers,
            }
        };
        for owner in [None, Some("comp")] {
            let forged = gap_notice(owner, json!({"delta":true, "scenes":[]}));
            assert!(scene_notice(&forged, "scenes", "scenes.changed", &mut None).is_none());
        }
        // Skip sequence 2 and deliver a full legacy body without a gap header.
        let mut legacy = gap_notice(Some("scenes"), json!({"scenes":[]}));
        legacy.headers.remove("gap");
        legacy.headers.insert("topic_seq".into(), "3".into());
        deliver.send(legacy).unwrap();
        let legacy_read = idle_bus::ready("legacy gap resync", requests.recv())
            .await
            .unwrap();
        assert_eq!(legacy_read.command, "scenes.list");

        // A second gap supersedes that in-flight read. Even a reply to the
        // replacement request has to cover revision 4 before adoption.
        deliver
            .send(gap_notice(
                Some("scenes"),
                json!({"delta":true,"instance":"loader","revision":4,"scenes":[]}),
            ))
            .unwrap();
        let stale_read = idle_bus::ready("versioned gap resync", requests.recv())
            .await
            .unwrap();
        let stale = json!({"instance":"loader","revision":3,"scenes":[
            {"name":"stale","diagnostic":{"message":"pre-gap"}}]});
        for request in [legacy_read, stale_read] {
            scenes
                .respond_parts(
                    request.generation,
                    &request.from,
                    &request.command,
                    request.id.as_deref(),
                    0,
                    &stale.to_string(),
                )
                .await
                .unwrap();
        }
        let retry = idle_bus::ready("retry stale snapshot", requests.recv())
            .await
            .unwrap();
        assert!(!state.lock().unwrap().errors.contains_key("stale"));
        assert!(state.lock().unwrap().errors.contains_key("boot"));
        scenes
            .respond_parts(
                retry.generation,
                &retry.from,
                &retry.command,
                retry.id.as_deref(),
                0,
                r#"{"instance":"loader","revision":4,"scenes":[]}"#,
            )
            .await
            .unwrap();
        state_ready(&state, "gap repaired", |state| state.errors.is_empty()).await;

        deliver
            .send(gap_notice(Some("scenes"), json!({"scenes":[]})))
            .unwrap();
        for _ in 0..2 {
            let request = idle_bus::ready("failed recovery read", requests.recv())
                .await
                .unwrap();
            scenes
                .respond_parts(
                    request.generation,
                    &request.from,
                    &request.command,
                    request.id.as_deref(),
                    10,
                    "{}",
                )
                .await
                .unwrap();
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(500), requests.recv())
                .await
                .is_err(),
            "recovery exceeded one retry without another event"
        );
        task.abort();
        relay.abort();
        forward.abort();
        scenes_forward.abort();
        scenes.close().await;
    }

    #[tokio::test]
    async fn late_settings_response_retries_without_losing_initial_state() {
        let broker = test_broker::Broker::start();
        let settings = idle_bus::connect(&broker, "settingsd").await;
        let mut requests = settings.incoming().unwrap();
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = reads.clone();
        let (release, gate) = tokio::sync::oneshot::channel();
        let (first_read, read_started) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let mut gate = Some(gate);
            let mut first_read = Some(first_read);
            while let Some(request) = requests.recv().await {
                if request.command != "settings.get" {
                    continue;
                }
                let n = observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if n == 0 {
                    first_read.take().unwrap().send(()).unwrap();
                    tokio::time::sleep(Duration::from_millis(1200)).await;
                    let _ = gate.take().unwrap().await;
                }
                let snapshot = idle_bus::snapshot(1, "late-start");
                let body = json!({"status":"current", "snapshot":settings::compact::encode_values(&snapshot, &snapshot.values).unwrap()});
                settings
                    .respond_parts(
                        request.generation,
                        &request.from,
                        &request.command,
                        request.id.as_deref(),
                        0,
                        &body.to_string(),
                    )
                    .await
                    .unwrap();
            }
        });
        let _comp = idle_bus::Service::start(&broker, "comp").await;
        let (caller, _caller_incoming, caller_forward) = idle_bus::native(&broker, "test").await;
        let (client, incoming, forward) = idle_bus::native(&broker, "shell").await;
        let (_send, recv) = tokio::sync::mpsc::unbounded_channel();
        let state = Arc::new(Mutex::new(State::new()));
        let task = tokio::spawn(worker_connected(
            client,
            "shell".into(),
            "comp".into(),
            state.clone(),
            recv,
            incoming,
        ));
        idle_bus::ready("first settings read", read_started)
            .await
            .unwrap();
        // The first authority response is still asleep beyond the shared
        // one-second deadline. Commands resume before that response arrives.
        idle_bus::ready(
            "commands resume after settings bootstrap deadline",
            caller.call("shell", "shell.ui.stats", json!({})),
        )
        .await
        .unwrap();
        assert!(state.lock().unwrap().look.is_none());
        release.send(()).unwrap();
        // Observe adoption rather than guessing how many retry deadlines
        // elapsed while the serial fake authority held its first response.
        state_ready(&state, "late settings adopted", |state| {
            state.look.is_some()
        })
        .await;
        assert!(reads.load(std::sync::atomic::Ordering::SeqCst) >= 2);
        assert_eq!(state.lock().unwrap().look_revision, 1);
        task.abort();
        forward.abort();
        server.abort();
        caller_forward.abort();
        caller.close().await;
    }

    /// One launch from the top edge. Returns the request to the compositor.
    async fn launch_from_top(page: Option<&str>, refused: bool) -> Value {
        let broker = test_broker::Broker::start();
        let _settings = idle_bus::Service::start(&broker, "settingsd").await;
        let comp = idle_bus::Service::start(&broker, "comp").await;
        comp.responses
            .lock()
            .unwrap()
            .insert("comp.launch.token".into(), json!({"token":"fixture"}));
        if refused {
            comp.fail_commands
                .lock()
                .unwrap()
                .insert("comp.launch.token".into(), 1);
        }
        let state = Arc::new(Mutex::new(State::new()));
        state
            .lock()
            .unwrap()
            .input("example", "top", PanelInput::SetMode(PanelMode::Docked));
        let (scene, mut events, scene_forward) = idle_bus::native(&broker, "scene-topbar").await;
        let (client, mut incoming, forward) = idle_bus::native(&broker, "shell").await;
        // This Bus has no loader, so the registry would end the hold: open the
        // page after the first reading, and leave the notices out.
        let (pass, filtered) = tokio::sync::mpsc::unbounded_channel();
        let filter = tokio::spawn(async move {
            while let Some(event) = incoming.recv().await {
                if event.topic() != Some("noded.props.changed") && pass.send(event).is_err() {
                    break;
                }
            }
        });
        let (send, recv) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(worker_connected(
            client,
            "shell".into(),
            "comp".into(),
            state.clone(),
            recv,
            filtered,
        ));
        comp.wait("comp.panel.mode", 1).await;
        if let Some(page) = page {
            state.lock().unwrap().holds.insert(
                ("example".into(), "top".into()),
                PanelHold {
                    owner: "scenes".into(),
                    page: Some(page.into()),
                    anchor: None,
                    opened_at: 1,
                },
            );
        }
        send.send(Outgoing::SceneInput(
            "scene-topbar".into(),
            "settings".into(),
            json!({}),
            "physical",
            Some(("example".into(), "top".into(), Some(5))),
        ))
        .unwrap();
        while idle_bus::ready("the click", events.recv())
            .await
            .unwrap()
            .command
            != "settings"
        {}
        let (rc, body, _) = idle_bus::ready(
            "launch token",
            scene.call_with_headers_raw("shell", "shell.launch.token", &BTreeMap::new(), "{}"),
        )
        .await
        .unwrap();
        assert_eq!(rc, if refused { 10 } else { 0 }, "{body}");
        assert_eq!(body.contains("fixture"), !refused, "{body}");
        assert_eq!(comp.count("comp.launch.token"), 1);
        let request = comp.bodies.lock().unwrap()["comp.launch.token"].clone();
        task.abort();
        filter.abort();
        forward.abort();
        scene_forward.abort();
        serde_json::from_str(&request).unwrap()
    }

    #[tokio::test]
    async fn a_launch_from_a_bar_gives_the_keyboard_back() {
        let mut wanted = panel_identity("example", "top", 1);
        // An open page keeps the keyboard until it closes.
        assert_eq!(launch_from_top(Some("calendar"), false).await, wanted);
        wanted["release_serial"] = json!(5);
        assert_eq!(launch_from_top(None, false).await, wanted);
        assert_eq!(launch_from_top(None, true).await, wanted);
    }

    fn page_hold(state: &mut State, args: Value) {
        page_hold_from(state, mode::loader_service(), args);
    }

    fn page_hold_from(state: &mut State, from: String, args: Value) {
        let command = bus::IncomingCommand {
            generation: 0,
            from,
            command: "shell.panel.hold".into(),
            id: None,
            args: json!({}),
            body: "{}".into(),
            headers: BTreeMap::from([("broker_origin".into(), "local".into())]),
        };
        let mut body = json!({"output":"o_example","edge":"right","owner":command.from});
        body.as_object_mut()
            .unwrap()
            .extend(args.as_object().unwrap().clone());
        let (rc, reply) = dispatch_inner(state, "shell", &command, &body);
        assert_eq!(rc, 0, "{reply}");
    }

    fn bar_with_calendar() -> (Program, tokio::sync::mpsc::UnboundedReceiver<Outgoing>) {
        let mut state = State::new();
        state.outputs = json!({"o_example":{"name":"example","width":1280,"height":864}});
        for source in [
            include_str!("../../../share/scenes/topbar/scene.mix"),
            include_str!("../../../share/scenes/calendar/scene.mix"),
        ] {
            state
                .store
                .request_mounted(
                    SceneCommand::Load,
                    source,
                    &Value::Null,
                    Some(&SceneMount {
                        output: "o_example",
                        owner: "scenes",
                        accepted_at: 1,
                    }),
                )
                .unwrap();
        }
        page_hold(&mut state, json!({"held":true,"page":"scene-calendar"}));
        let (send, receive) = tokio::sync::mpsc::unbounded_channel();
        (
            Program {
                edge: "top".into(),
                state: Arc::new(Mutex::new(state)),
                send,
                views: BTreeMap::new(),
                last: BTreeMap::new(),
                surface_origins: BTreeMap::new(),
                cold: false,
                cold_frame: false,
            },
            receive,
        )
    }

    fn paint_bar(bar: &mut Program, human: bool, agent: bool) {
        let ctx = egui::Context::default();
        bar.setup(&ctx);
        ctx.run_ui(
            egui::RawInput {
                focused: human || agent,
                ..Default::default()
            },
            |_| {},
        )
        .drop_without_applying_deltas();
        toolkit::layer::set_human_keyboard(&ctx, human);
        bar.presentation(
            &ctx,
            &SurfaceInfo {
                output: Some("example".into()),
                width: 1280,
                height: 36,
                scale: 1.0,
            },
        );
    }

    #[test]
    fn a_waiting_keyboard_release_keeps_the_newest_serial() {
        let (bar, _) = bar_with_calendar();
        let mut state = bar.state.lock().unwrap();
        let key = ("example".into(), "right".into());
        for (serial, expected) in [
            (Some(u32::MAX), u32::MAX),
            (None, u32::MAX),
            (Some(1), 1),
            (Some(u32::MAX), 1),
        ] {
            state.keyboard_requested.insert(key.clone());
            page_hold(&mut state, json!({"held":false,"release_serial":serial}));
            assert_eq!(state.keyboard_releases[&key], Some(expected));
        }
    }

    #[test]
    fn a_page_return_and_keyboard_release_send_the_newest_serial() {
        for (keyboard, page, expected) in [
            (None, Some(18), Some(18)),
            (Some(17), Some(18), Some(18)),
            (Some(19), Some(18), Some(19)),
            (Some(19), None, Some(19)),
            (None, None, None),
        ] {
            let (mut bar, mut receive) = bar_with_calendar();
            let key = ("example".into(), "top".into());
            {
                let mut state = bar.state.lock().unwrap();
                state.keyboard_releases.insert(key.clone(), keyboard);
                page_hold(&mut state, json!({"held":false,"release_serial":page}));
            }
            paint_bar(&mut bar, true, false);
            assert!(matches!(receive.try_recv(), Ok(Outgoing::Register(..))));
            let Ok(Outgoing::PanelRelease(edge, serial)) = receive.try_recv() else {
                panic!("expected one keyboard return");
            };
            assert_eq!(edge, key);
            assert_eq!(serial, expected);
            assert!(receive.try_recv().is_err());
        }
    }

    #[test]
    fn the_last_page_returns_the_persons_keyboard_from_the_bar_at_paint() {
        let (mut bar, mut receive) = bar_with_calendar();
        let top = ("example".into(), "top".into());
        {
            let mut state = bar.state.lock().unwrap();
            page_hold(&mut state, json!({"held":false,"release_serial":18}));
            assert_eq!(
                state.page_keyboard_returns,
                BTreeMap::from([
                    (top.clone(), Some(18)),
                    (("example".into(), "bottom".into()), Some(18)),
                    (("example".into(), "right".into()), Some(18)),
                ])
            );
        }
        assert!(receive.try_recv().is_err());
        paint_bar(&mut bar, true, false);
        assert!(matches!(
            receive.try_recv().unwrap(),
            Outgoing::Register(..)
        ));
        assert!(matches!(
            receive.try_recv().unwrap(),
            Outgoing::PanelRelease(key, Some(18)) if key == top
        ));
        paint_bar(&mut bar, true, false);
        assert!(receive.try_recv().is_err());
    }

    #[test]
    fn a_page_with_a_successor_queues_no_keyboard_return() {
        let (bar, _) = bar_with_calendar();
        let mut state = bar.state.lock().unwrap();
        page_hold(&mut state, json!({"held":false,"successor":true}));
        assert!(state.page_keyboard_returns.is_empty());
    }

    #[test]
    fn a_page_closed_by_another_service_queues_no_keyboard_return() {
        let mut state = State::new();
        state.outputs = json!({"o_example":{"name":"example","width":1280,"height":864}});
        state.holds.insert(
            ("example".into(), "right".into()),
            PanelHold {
                owner: "example".into(),
                page: Some("scene-calendar".into()),
                anchor: None,
                opened_at: 1,
            },
        );
        page_hold_from(&mut state, "example".into(), json!({"held":false}));
        assert!(state.holds.is_empty());
        assert!(state.page_keyboard_returns.is_empty());
    }

    #[test]
    fn another_page_held_on_the_output_prevents_the_keyboard_return() {
        let (bar, _) = bar_with_calendar();
        let mut state = bar.state.lock().unwrap();
        let other = ("example".into(), "left".into());
        state.holds.insert(
            other.clone(),
            PanelHold {
                owner: "scenes".into(),
                page: Some("scene-launcher".into()),
                anchor: None,
                opened_at: 2,
            },
        );
        page_hold(&mut state, json!({"held":false}));
        assert!(state.holds.contains_key(&other));
        assert!(state.page_keyboard_returns.is_empty());
    }

    #[test]
    fn a_bar_with_only_agent_focus_or_no_focus_drops_the_keyboard_return() {
        for agent in [false, true] {
            let (mut bar, mut receive) = bar_with_calendar();
            page_hold(&mut bar.state.lock().unwrap(), json!({"held":false}));
            paint_bar(&mut bar, false, agent);
            assert!(matches!(
                receive.try_recv().unwrap(),
                Outgoing::Register(..)
            ));
            assert!(receive.try_recv().is_err());
            paint_bar(&mut bar, true, agent);
            assert!(receive.try_recv().is_err());
        }
    }

    #[test]
    fn a_page_opened_before_paint_cancels_the_keyboard_return() {
        let (mut bar, mut receive) = bar_with_calendar();
        {
            let mut state = bar.state.lock().unwrap();
            page_hold(&mut state, json!({"held":false}));
            assert!(!state.page_keyboard_returns.is_empty());
            page_hold(&mut state, json!({"held":true,"page":"scene-calendar"}));
            assert!(state.page_keyboard_returns.is_empty());
        }
        paint_bar(&mut bar, true, false);
        assert!(matches!(
            receive.try_recv().unwrap(),
            Outgoing::Register(..)
        ));
        assert!(receive.try_recv().is_err());
    }

    async fn comp_failure_backoff(command: &str) {
        let broker = test_broker::Broker::start();
        let _settings = idle_bus::Service::start(&broker, "settingsd").await;
        let comp = idle_bus::Service::start(&broker, "comp").await;
        comp.fail_commands.lock().unwrap().insert(command.into(), 3);
        let state = Arc::new(Mutex::new(State::new()));
        // Keep compositor retry/idle tests on the deliberately local top path.
        state
            .lock()
            .unwrap()
            .input("example", "top", PanelInput::SetMode(PanelMode::Docked));
        let (client, mut incoming, forward) = idle_bus::native(&broker, "shell").await;
        let (pass, filtered) = tokio::sync::mpsc::unbounded_channel();
        // Registration has its own tests; no fresh sync hint may bypass the
        // failure deadlines being measured here.
        let filter = tokio::spawn(async move {
            while let Some(event) = incoming.recv().await {
                if event.topic() != Some("noded.props.changed") && pass.send(event).is_err() {
                    break;
                }
            }
        });
        let (send, recv) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(worker_connected(
            client,
            "shell".into(),
            "comp".into(),
            state,
            recv,
            filtered,
        ));
        comp.checkpoint("shell").await;
        let times: Vec<_> = comp
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(c, _)| c == command)
            .map(|(_, at)| *at)
            .collect();
        assert_eq!(times.len(), 4);
        for (interval, minimum) in times.windows(2).zip([900, 1900, 3900]) {
            assert!(
                interval[1].duration_since(interval[0]) >= Duration::from_millis(minimum),
                "comp retry interval did not grow"
            );
        }
        // A later mode failure starts at the base delay after recovery, even
        // though it follows a successful sync on each retry round.
        comp.fail_commands
            .lock()
            .unwrap()
            .insert("comp.panel.mode".into(), 1);
        let before = comp.count("comp.panel.mode");
        send.send(Outgoing::Mode(
            "example".into(),
            "top".into(),
            "hidden".into(),
        ))
        .unwrap();
        let (checkpoint, complete) = tokio::sync::oneshot::channel();
        send.send(Outgoing::Checkpoint(checkpoint)).unwrap();
        idle_bus::ready("mode recovery checkpoint", complete)
            .await
            .unwrap();
        let times: Vec<_> = comp
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(c, _)| c == "comp.panel.mode")
            .map(|(_, at)| *at)
            .collect();
        assert_eq!(times.len(), before + 2);
        let interval = times[before + 1].duration_since(times[before]);
        assert!(
            interval >= Duration::from_millis(900) && interval < Duration::from_secs(3),
            "success did not reset comp delay: {interval:?}"
        );
        comp.assert_idle(Duration::from_millis(1200)).await;
        task.abort();
        filter.abort();
        forward.abort();
    }
    #[tokio::test]
    async fn shell_failed_sync_backs_off() {
        comp_failure_backoff("comp.props.get").await;
    }
    #[tokio::test]
    async fn shell_failed_mode_report_backs_off() {
        comp_failure_backoff("comp.panel.mode").await;
    }

    /// One `props.changed` delivery from `owner` on `topic` with `body`, to
    /// a shell whose compositor is registered and in step. `gap` adds the
    /// gap header. `resends` says whether the shell then reads the
    /// compositor again.
    async fn recovery_hint(owner: &str, topic: &str, body: Value, gap: bool, resends: bool) {
        let broker = test_broker::Broker::start();
        let _settings = idle_bus::Service::start(&broker, "settingsd").await;
        let comp = idle_bus::Service::start(&broker, "comp").await;
        let state = Arc::new(Mutex::new(State::new()));
        state.lock().unwrap().panel("example", "bottom");
        let (client, mut incoming, native_forward) = idle_bus::native(&broker, "shell").await;
        let generation = client.connection_generation();
        let (inject, receive) = tokio::sync::mpsc::unbounded_channel();
        let forward = inject.clone();
        let bridge = tokio::spawn(async move {
            while let Some(event) = incoming.recv().await {
                if forward.send(event).is_err() {
                    break;
                }
            }
        });
        let (_send, recv) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(worker_connected(
            client,
            "shell".into(),
            "comp".into(),
            state,
            recv,
            receive,
        ));
        comp.wait("comp.panel.mode", 1).await;
        comp.checkpoint("shell").await;
        let watches = comp.count("comp.props.watch");
        let reports = comp.count("comp.panel.mode");
        let mut headers = BTreeMap::from([
            ("topic".into(), topic.into()),
            ("broker_service".into(), owner.into()),
            ("broker_origin".into(), "local".into()),
        ]);
        if gap {
            headers.insert("gap".into(), "true".into());
        }
        // Deterministic broker delivery shapes: no dependence on the 100ms
        // registration cap or another process winning the reconnect race.
        inject
            .send(bus::IncomingCommand {
                generation,
                from: owner.into(),
                command: "props.changed".into(),
                id: None,
                args: Value::Null,
                body: body.to_string(),
                headers,
            })
            .unwrap();
        let again = usize::from(resends);
        if resends {
            comp.wait("comp.props.watch", watches + 1).await;
            comp.wait("comp.panel.mode", reports + 1).await;
        }
        comp.assert_idle(Duration::from_millis(1200)).await;
        assert_eq!(comp.count("comp.props.watch"), watches + again);
        assert_eq!(comp.count("comp.panel.mode"), reports + again);
        task.abort();
        bridge.abort();
        native_forward.abort();
    }
    fn registry_notice(reregistered: Option<Value>, late: bool) -> Value {
        let mut new = vec![json!("comp"), json!("shell")];
        if late {
            new.push(json!("late-app"));
        }
        let mut body = json!({"path":"services.registered","old":["comp","shell"],"new":new});
        if let Some(reregistered) = reregistered {
            body["reregistered"] = reregistered;
        }
        body
    }
    const REGISTRY: &str = "noded.props.changed";
    #[tokio::test]
    async fn shell_reregistered_listed_resends_modes() {
        // The compositor registered again inside noded's cap: both lists
        // read alike and only the field says so.
        recovery_hint(
            "noded",
            REGISTRY,
            registry_notice(Some(json!(["comp"])), false),
            false,
            true,
        )
        .await;
    }
    #[tokio::test]
    async fn shell_reregistered_unrelated_sends_comp_nothing() {
        // Another service arrived; the compositor is present and unchanged.
        recovery_hint(
            "noded",
            REGISTRY,
            registry_notice(Some(json!([])), true),
            false,
            false,
        )
        .await;
    }
    #[tokio::test]
    async fn shell_reregistered_absent_resends_modes() {
        // An older noded: every notice reads the compositor again, as before.
        recovery_hint("noded", REGISTRY, registry_notice(None, true), false, true).await;
    }
    #[tokio::test]
    async fn shell_reregistered_gap_resends_modes() {
        // A gap resends in full, whatever the field says.
        recovery_hint(
            "noded",
            REGISTRY,
            registry_notice(Some(json!([])), true),
            true,
            true,
        )
        .await;
    }
    #[tokio::test]
    async fn shell_comp_props_gap_resends_modes() {
        recovery_hint(
            "comp",
            "comp.props.changed",
            json!({"gap":true}),
            false,
            true,
        )
        .await;
    }

    /// One `props.changed` delivery from `owner` on `topic`, as the broker
    /// stamps it for connection `generation`.
    fn delivery(topic: &str, owner: &str, generation: u64, body: Value) -> bus::IncomingCommand {
        bus::IncomingCommand {
            generation,
            from: owner.into(),
            command: "props.changed".into(),
            id: None,
            args: Value::Null,
            body: body.to_string(),
            headers: BTreeMap::from([
                ("topic".into(), topic.into()),
                ("broker_service".into(), owner.into()),
                ("broker_origin".into(), "local".into()),
            ]),
        }
    }
    /// A delivery of the connection before, drained after the reconnect's
    /// read, must not overwrite what that read brought: neither the outputs
    /// the shell just read, nor the roster it judges arrivals by. The same
    /// deliveries of the live connection still apply.
    #[tokio::test]
    async fn shell_leaves_the_connection_before_behind_after_a_reconnect() {
        let mut broker = test_broker::Broker::bounce_stable();
        let _settings = idle_bus::Service::start(&broker, "settingsd").await;
        let comp = idle_bus::Service::start(&broker, "comp").await;
        let scaled = |scale: f64| json!({"example": {"name": "example", "scale": scale}});
        comp.responses
            .lock()
            .unwrap()
            .insert("comp.props.get".into(), scaled(2.0));
        let state = Arc::new(Mutex::new(State::new()));
        state.lock().unwrap().panel("example", "bottom");
        let (client, mut incoming, native_forward) = idle_bus::native(&broker, "shell").await;
        let before = client.connection_generation();
        let (inject, receive) = tokio::sync::mpsc::unbounded_channel();
        let forward = inject.clone();
        // The broker's own registry notices stay out: one that comes after a
        // reconnect may name the compositor as new, and the shell then rightly
        // reads it once more. Only the notices sent below count here.
        let bridge = tokio::spawn(async move {
            while let Some(event) = incoming.recv().await {
                if event.topic() == Some(REGISTRY) {
                    continue;
                }
                if forward.send(event).is_err() {
                    break;
                }
            }
        });
        let (_send, recv) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(worker_connected(
            client,
            "shell".into(),
            "comp".into(),
            state.clone(),
            recv,
            receive,
        ));
        comp.wait("comp.panel.mode", 1).await;
        comp.checkpoint("shell").await;
        // The broker leaves and comes back: the shell reconnects, on its
        // second connection, and reads the compositor again there.
        broker.stop();
        state_ready(&state, "shell disconnected", |state| {
            state.bus_connected == Some(false)
        })
        .await;
        broker.bounce();
        state_ready(&state, "shell reconnected", |state| {
            state.bus_connected == Some(true)
        })
        .await;
        comp.wait("comp.props.watch", 2).await;
        comp.checkpoint("shell").await;
        let live = before + 1;
        assert_eq!(state.lock().unwrap().outputs, scaled(2.0));
        // A scale change queued on the connection before is delivered now.
        inject
            .send(delivery(
                "comp.props.changed",
                "comp",
                before,
                json!({"path":"outputs.example.scale","old":2.0,"new":1.0}),
            ))
            .unwrap();
        comp.checkpoint("shell").await;
        assert_eq!(
            state.lock().unwrap().outputs,
            scaled(2.0),
            "the scale of the connection before must not win"
        );
        // Nor may a registry notice of that connection say the compositor
        // left: no notice of this connection has named a roster yet, so none is
        // kept, and nothing is read again.
        inject
            .send(delivery(
                REGISTRY,
                "noded",
                before,
                json!({"path":"services.registered","old":["comp","shell"],"new":["shell"],"reregistered":[]}),
            ))
            .unwrap();
        comp.checkpoint("shell").await;
        let after = state.lock().unwrap().roster.clone();
        assert_eq!(
            after, None,
            "a notice from the connection before is not believed"
        );
        comp.assert_idle(Duration::from_millis(1200)).await;
        assert_eq!(comp.count("comp.props.watch"), 2);
        // The same deliveries of the live connection apply.
        inject
            .send(delivery(
                "comp.props.changed",
                "comp",
                live,
                json!({"path":"outputs.example.scale","old":2.0,"new":3.0}),
            ))
            .unwrap();
        comp.checkpoint("shell").await;
        assert_eq!(
            state.lock().unwrap().outputs["example"]["scale"],
            json!(3.0)
        );
        // One of the next connection, taken while the shell is still without
        // it, waits for that connection: a hover that ended meanwhile must
        // not stay on the screen.
        let hover = |generation, hover: Value| {
            delivery(
                "comp.chrome.action.hover",
                "comp",
                generation,
                json!({"hover": hover}),
            )
        };
        inject.send(hover(live, json!({"id": 1}))).unwrap();
        comp.checkpoint("shell").await;
        assert_eq!(state.lock().unwrap().hover, json!({"id": 1}));
        broker.stop();
        state_ready(&state, "shell disconnected again", |state| {
            state.bus_connected == Some(false)
        })
        .await;
        inject.send(hover(live + 1, Value::Null)).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        broker.bounce();
        comp.wait("comp.props.watch", 3).await;
        comp.checkpoint("shell").await;
        assert_eq!(state.lock().unwrap().hover, Value::Null);
        let live = live + 1;
        inject
            .send(delivery(
                REGISTRY,
                "noded",
                live,
                registry_notice(Some(json!(["comp"])), false),
            ))
            .unwrap();
        comp.wait("comp.props.watch", 4).await;
        comp.checkpoint("shell").await;
        assert_eq!(comp.count("comp.props.watch"), 4);
        let roster = BTreeSet::from(["comp".to_string(), "shell".to_string()]);
        assert_eq!(state.lock().unwrap().roster, Some(roster));
        task.abort();
        bridge.abort();
        native_forward.abort();
    }

    #[tokio::test]
    async fn shell_tracks_a_real_comp_reregistration() {
        let broker = test_broker::Broker::start();
        let _settings = idle_bus::Service::start(&broker, "settingsd").await;
        let comp = idle_bus::Service::start(&broker, "comp").await;
        let state = Arc::new(Mutex::new(State::new()));
        state.lock().unwrap().panel("example", "bottom");
        let (client, incoming, forward) = idle_bus::native(&broker, "shell").await;
        let (_send, recv) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(worker_connected(
            client,
            "shell".into(),
            "comp".into(),
            state,
            recv,
            incoming,
        ));
        comp.wait("comp.panel.mode", 1).await;
        comp.checkpoint("shell").await;
        comp.client.shutdown().await;
        drop(comp);
        let replacement = idle_bus::Service::start(&broker, "comp").await;
        replacement.wait("comp.panel.mode", 1).await;
        replacement.assert_idle(Duration::from_millis(1200)).await;
        assert_eq!(replacement.count("comp.props.watch"), 1);
        assert_eq!(replacement.count("comp.props.get"), 1);
        assert_eq!(replacement.count("comp.panel.mode"), 1);
        task.abort();
        forward.abort();
    }

    #[tokio::test]
    async fn shell_comp_sync_and_mode_refusal_survive_missing_settings() {
        let broker = test_broker::Broker::start();
        let comp = idle_bus::Service::start(&broker, "comp").await;
        let state = Arc::new(Mutex::new(State::new()));
        state.lock().unwrap().panel("example", "bottom");
        let (client, incoming, forward) = idle_bus::native(&broker, "shell").await;
        let (caller, _incoming, caller_forward) = idle_bus::native(&broker, "caller").await;
        let (_send, recv) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(worker_connected(
            client,
            "shell".into(),
            "comp".into(),
            state.clone(),
            recv,
            incoming,
        ));
        comp.wait("comp.panel.mode", 1).await;
        assert_eq!(comp.count("comp.props.get"), 1);
        let error = caller
            .call(
                "shell",
                "shell.panel.mode",
                json!({
                    "edge":"bottom","mode":"hidden","expected_revision":"1"
                }),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("SETTINGS_NOT_READY"), "{error}");
        assert_eq!(
            state
                .lock()
                .unwrap()
                .panel("example", "bottom")
                .snapshot()
                .mode,
            PanelMode::Docked
        );
        assert_eq!(
            comp.count("comp.panel.mode"),
            1,
            "refused intent cannot change the reported mode"
        );
        let settings = idle_bus::Service::start(&broker, "settingsd").await;
        settings.wait("settings.get", 1).await;
        state_ready(&state, "settings authority adopted", |state| {
            state.look_revision > 0
        })
        .await;
        task.abort();
        forward.abort();
        caller_forward.abort();
    }

    #[tokio::test]
    async fn pending_modes_drain_on_first_snapshots_and_after_echo_timeout() {
        let broker = test_broker::Broker::start();
        let settings = idle_bus::Service::start(&broker, "settingsd").await;
        let comp = idle_bus::Service::start(&broker, "comp").await;
        let (scenes, mut requests, scenes_forward) =
            idle_bus::native(&broker, &mode::loader_service()).await;
        settings
            .responses
            .lock()
            .unwrap()
            .insert("settings.apply".into(), json!({"receipt":{"revision":"2"}}));
        let state = Arc::new(Mutex::new(State::new()));
        {
            let mut shared = state.lock().unwrap();
            for (edge, before, after) in [
                ("bottom", PanelMode::Docked, PanelMode::Pinned),
                ("top", PanelMode::Hidden, PanelMode::Docked),
                ("left", PanelMode::Hidden, PanelMode::Docked),
            ] {
                mode::queue(
                    &mut shared,
                    edge,
                    "o_example".into(),
                    "scene-panel".into(),
                    before,
                    after,
                    mode::Source::human(),
                );
            }
        }
        let (client, incoming, forward) = idle_bus::native(&broker, "shell").await;
        let (_send, recv) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(worker_connected(
            client,
            "shell".into(),
            "comp".into(),
            state.clone(),
            recv,
            incoming,
        ));
        settings.wait("settings.apply", 1).await;
        assert_eq!(settings.count("settings.get"), 1);
        assert!(state.lock().unwrap().scene_mode_flight.is_none());
        {
            let mut shared = state.lock().unwrap();
            mode::queue(
                &mut shared,
                "bottom",
                "o_example".into(),
                "scene-panel".into(),
                PanelMode::Pinned,
                PanelMode::Hidden,
                mode::Source::human(),
            );
        }
        // The authority acknowledges apply but withholds the echo. A later
        // command leaves the queued intent eligible after the refresh.
        comp.client
            .call("shell", "shell.ui.stats", json!({}))
            .await
            .unwrap();
        settings.wait("settings.get", 2).await;
        settings.wait("settings.apply", 2).await;
        scenes
            .call(
                "shell",
                "shell.panel.modes.adopt",
                json!({"modes":{"top":"pinned","left":"pinned"}}),
            )
            .await
            .unwrap();
        assert!(state.lock().unwrap().scene_mode_flight.is_none());
        // The settings echo releases the first scene write. Its reply alone
        // releases the next write, with no other command sent to the worker.
        settings.settings_changed(2, "first").await;
        for edge in ["top", "left"] {
            loop {
                let request = idle_bus::ready("next queued scene write", requests.recv())
                    .await
                    .unwrap();
                let (reply, submitted) = match request.command.as_str() {
                    "scenes.list" => (json!({"scenes":[]}), false),
                    "scenes.edge.mode" => {
                        assert_eq!(request.args["edge"], edge);
                        assert_eq!(request.args["mode"], "docked");
                        (json!({"edge":edge,"mode":"docked","stored":true}), true)
                    }
                    command => panic!("unexpected loader command: {command}"),
                };
                scenes
                    .respond_parts(
                        request.generation,
                        &request.from,
                        &request.command,
                        request.id.as_deref(),
                        0,
                        &reply.to_string(),
                    )
                    .await
                    .unwrap();
                if submitted {
                    break;
                }
            }
        }
        state_ready(&state, "both scene modes committed", |s| {
            ["top", "left"]
                .iter()
                .all(|edge| s.scene_modes.get(*edge) == Some(&PanelMode::Docked))
        })
        .await;
        assert!(state.lock().unwrap().mode_writes.is_empty());
        task.abort();
        forward.abort();
        scenes_forward.abort();
    }

    #[tokio::test]
    async fn idle_shell_is_quiet_and_changes_and_registration_report_once() {
        let mut broker = test_broker::Broker::bounce_stable();
        let settings = idle_bus::Service::start(&broker, "settingsd").await;
        let comp = idle_bus::Service::start(&broker, "comp").await;
        let observer = idle_bus::Observer::start(&broker).await;
        let state = Arc::new(Mutex::new(State::new()));
        // Keep compositor retry/idle tests on the deliberately local top path.
        state
            .lock()
            .unwrap()
            .input("example", "top", PanelInput::SetMode(PanelMode::Docked));
        let (client, mut incoming, forward) = idle_bus::native(&broker, "shell").await;
        // Isolate connection recovery counts from independently capped registry
        // bursts. The registration tests above exercise those deliveries.
        let (pass, filtered) = tokio::sync::mpsc::unbounded_channel();
        let filter = tokio::spawn(async move {
            while let Some(event) = incoming.recv().await {
                if event.topic() != Some("noded.props.changed") && pass.send(event).is_err() {
                    break;
                }
            }
        });
        let (send, recv) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(worker_connected(
            client,
            "shell".into(),
            "comp".into(),
            state.clone(),
            recv,
            filtered,
        ));
        settings.wait("settings.get", 1).await;
        comp.wait("comp.panel.mode", 1).await;
        settings.checkpoint("shell").await;
        tokio::join!(
            settings.assert_idle(Duration::from_millis(1200)),
            comp.assert_idle(Duration::from_millis(1200))
        );
        assert_eq!(settings.count("settings.get"), 1);
        assert_eq!(comp.count("comp.props.watch"), 1);
        assert_eq!(comp.count("comp.props.get"), 1);
        assert_eq!(comp.count("comp.panel.mode"), 1);
        assert_eq!(observer.registry_reads("shell"), 0);
        settings.settings_changed(2, "first").await;
        state_ready(&state, "settings change adopted", |state| {
            state.look_revision >= 2
        })
        .await;
        assert_eq!(
            settings.count("settings.get"),
            1,
            "inline change needs no re-read"
        );
        settings
            .fail_reads
            .store(1, std::sync::atomic::Ordering::SeqCst);
        settings.settings_changed(3, "restarted").await;
        settings.wait("settings.get", 3).await;
        settings.checkpoint("shell").await;
        settings.assert_read_retry_deadline();
        settings.assert_idle(Duration::from_millis(1200)).await;
        assert_eq!(
            settings.count("settings.get"),
            3,
            "new authority confirms once after a fenced failed-read retry"
        );
        for _ in 0..2 {
            send.send(Outgoing::Mode(
                "example".into(),
                "top".into(),
                "docked".into(),
            ))
            .unwrap();
        }
        let (checkpoint, complete) = tokio::sync::oneshot::channel();
        send.send(Outgoing::Checkpoint(checkpoint)).unwrap();
        idle_bus::ready("unchanged modes checkpoint", complete)
            .await
            .unwrap();
        assert_eq!(comp.count("comp.panel.mode"), 1, "same mode is silent");
        send.send(Outgoing::Mode(
            "example".into(),
            "top".into(),
            "hidden".into(),
        ))
        .unwrap();
        comp.wait("comp.panel.mode", 2).await;
        send.send(Outgoing::Register("example".into(), "top".into()))
            .unwrap();
        comp.wait("comp.panel.mode", 3).await;
        comp.checkpoint("shell").await;
        assert_eq!(comp.count("comp.panel.mode"), 3);
        broker.bounce();
        comp.wait("comp.panel.mode", 4).await;
        settings.wait("settings.get", 4).await;
        // The request counter advances before its reply is applied. Wait
        // for the worker to finish both comp sync and settings recovery.
        comp.checkpoint("shell").await;
        assert_eq!(
            comp.count("comp.panel.mode"),
            4,
            "reconnect reports each panel once"
        );
        assert_eq!(
            settings.count("settings.get"),
            4,
            "reconnect restores settings once"
        );
        assert_eq!(comp.count("comp.props.watch"), 2);
        comp.publish(
            "comp.props.changed",
            json!({"path":"outputs","new":[{"name":"after-bounce"}]}),
        )
        .await;
        state_ready(&state, "outputs change adopted", |state| {
            state.outputs == json!([{"name":"after-bounce"}])
        })
        .await;
        task.abort();
        forward.abort();
        filter.abort();
    }
}
