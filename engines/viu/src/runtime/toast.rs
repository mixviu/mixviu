// SPDX-License-Identifier: MIT OR Apache-2.0
//! Native presentation of the existing Mix-authored toast seat.
use super::*;

#[cfg(test)]
mod paired_layout;

#[cfg(test)]
const MARGIN: i32 = 16;

fn toast_margin(state: &State) -> i32 {
    state.look.as_ref().map_or_else(
        || toolkit::Theme::embedded().style().space_lg.round() as i32,
        |look| look.length_style.space_lg.round() as i32,
    )
}
/// Narrower than this beside a panel, the card keeps its resting place.
const MIN_BESIDE: f32 = 240.0;
const NOTES_FADE: Duration = Duration::from_millis(200);

fn note_id(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        // Scene headers normalise all numbers to f64.
        .or_else(|| {
            value
                .as_f64()
                .filter(|n| *n > 0.0 && *n < 9_007_199_254_740_992.0 && n.fract() == 0.0)
                .map(|n| n as u64)
        })
        .filter(|id| *id > 0)
}

pub(super) struct NotesReveal {
    note_id: u64,
    requested: Instant,
    ready: Option<Instant>,
    plain_fade: bool,
}

pub(super) fn begin_handover(state: &mut State, output: &str) {
    let Some(seat) = state.store.toast_seat().filter(|seat| {
        seat.scene == "toast"
            && (seat.output == output || seat.output == comp_model::snapshot::output_key(output))
    }) else {
        return;
    };
    if let Some(note_id) = state
        .store
        .scene(&seat.scene)
        .and_then(|entry| note_id(&entry.tree().model["id"]))
    {
        state.notes_reveals.insert(
            output.into(),
            NotesReveal {
                note_id,
                requested: Instant::now(),
                ready: None,
                plain_fade: false,
            },
        );
    }
}

fn first_notes_id(store: &SceneStore) -> Option<u64> {
    store
        .scene("notes")
        .and_then(|entry| note_id(&entry.tree().model["rows"][0]["id"]))
}

pub(super) fn advance_handover(state: &mut State, output: &str, ctx: &egui::Context) {
    let Some(snap) = state.notes_motion(output) else {
        state.notes_reveals.remove(output);
        return;
    };
    let Some(fade) = state.notes_reveals.get_mut(output) else {
        return;
    };
    if fade.ready.is_none() && snap.target_fraction > 0.0 {
        let matched = first_notes_id(&state.store) == Some(fade.note_id);
        // Give the Mix behaviour time to place the toast's notification at
        // the top. The panel can still open if the notification has vanished.
        if matched || fade.requested.elapsed() >= Duration::from_millis(300) {
            fade.ready = Some(Instant::now());
            fade.plain_fade = !matched;
        }
    }
    if fade
        .ready
        .is_some_and(|start| start.elapsed() >= NOTES_FADE)
    {
        state.notes_reveals.remove(output);
    } else {
        ctx.request_repaint_after(Duration::from_millis(16));
    }
}

pub(super) fn notes_fraction(state: &State, output: &str, snap: &edges::PanelSnapshot) -> f32 {
    state
        .notes_reveals
        .get(output)
        .map_or(snap.visible_fraction, |fade| {
            let progress = fade.ready.map_or(0.0, |start| {
                start.elapsed().as_secs_f32() / NOTES_FADE.as_secs_f32()
            });
            progress.min(snap.visible_fraction)
        })
}

#[derive(Clone)]
struct Card {
    name: String,
    content: Arc<Content>,
    size: (u32, u32),
    margin: (i32, i32, i32, i32),
    /// Moved clear of a right-edge page, so away from its card in Notes.
    beside: bool,
    fit: Option<Fit>,
    natural_height: u32,
    controls_height: u32,
}

#[derive(Clone, Copy, PartialEq)]
struct Fit {
    width: u32,
    scale: f32,
    zoom: f32,
    look_revision: u64,
}

impl Card {
    fn note_id(&self) -> Option<u64> {
        note_id(&self.content.tree.model["id"])
    }

    fn fit_height(
        &mut self,
        ctx: &egui::Context,
        info: &SurfaceInfo,
        state: &State,
        last: Option<&Card>,
    ) {
        if self.name != "toast" {
            return;
        }
        let fit = Fit {
            width: self.size.0,
            scale: info.scale,
            zoom: ctx.zoom_factor(),
            look_revision: state.look_revision,
        };
        if let Some(card) = last
            .filter(|card| card.fit == Some(fit) && card.content.revision == self.content.revision)
        {
            self.natural_height = card.natural_height;
            self.controls_height = card.controls_height;
        } else {
            let mut view = SceneUi::new(self.content.clone());
            if let Some(look) = &state.look {
                view.apply_appearance(look.clone());
            }
            // Presentation runs outside the paint pass. Measure with the same
            // fonts and scale in a separate context before sizing the layer.
            let measure = egui::Context::default();
            measure.set_zoom_factor(fit.zoom);
            view.setup(&measure);
            let mut input = egui::RawInput::default();
            input
                .viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .native_pixels_per_point = Some(fit.scale);
            measure
                .run_ui(input, |_| {
                    let layout = view.fit_layout(&measure, fit.width as f32 / fit.zoom);
                    let height = |id: &str| layout.nodes.get(id).map_or(0., egui::Rect::height);
                    let full = height("root");
                    self.natural_height = (full * fit.zoom).ceil().max(1.) as u32;
                    if layout.nodes.contains_key("t_actions") {
                        self.controls_height = ((full - height("t_text")) * fit.zoom).ceil() as u32;
                    }
                })
                .drop_without_applying_deltas();
        }
        self.fit = Some(fit);
        self.size.1 = self.size.1.min(self.natural_height);
        if let Some(id) = self.scroll_target()
            && let Some(node) = Arc::make_mut(&mut self.content).tree.nodes.get_mut(id)
        {
            node.ports.insert("scroll".into(), Value::Bool(true));
        }
    }

    // Keep the actions pinned while they fit. If even an empty text area
    // leaves no room for them, let the whole card scroll to the last action.
    fn scroll_target(&self) -> Option<&'static str> {
        if !self.is_capped() {
            None
        } else if self.controls_height >= self.size.1 {
            Some("card")
        } else {
            Some("t_text")
        }
    }

    fn is_capped(&self) -> bool {
        self.natural_height > self.size.1
    }
}

fn card_bounds(width: u32, inset: f32, gutter: f32, header: f32, gap: f32) -> egui::Rect {
    let panel = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width as f32, 0.0));
    let (area, _) = crate::panels::inner_edge("right", panel);
    egui::Rect::from_min_max(
        egui::pos2(area.left() + inset, inset + header + gap),
        egui::pos2(area.right() - inset - gutter, inset + header + gap),
    )
}

fn notes_geometry(
    state: &State,
    output: &str,
    lengths: &viu::lengths::Lengths,
) -> Option<(u32, (i32, i32, i32, i32))> {
    let notes = state.store.scene("notes")?.tree();
    let mut window = mount::mount_config(notes)?;
    lengths.window(&mut window).ok()?;
    let fit = state.panel_fit(
        output,
        "right",
        Some("notes".into()),
        window["w"].as_f64()? as f32,
    );
    let width = state.fitted_thickness(output, "right", &fit) as u32;
    let length = |id: &str, port: &str| {
        let value = notes.nodes.get(id)?.ports.get(port)?;
        Some(value.as_f64().or_else(|| lengths.token(value))? as f32)
    };
    let style = state.look.as_ref().map_or_else(
        || toolkit::Theme::embedded().style(),
        |look| look.theme.style(),
    );
    let bounds = card_bounds(
        width,
        length("root", "padding")?,
        toolkit::style::scroll_style(&style).allocated_width(),
        length("nh", "max_height")?,
        length("root", "gap")?,
    );
    let snap = state
        .fresh_panel("right", state.output_geometry(output))
        .snapshot();
    let mut margin = state
        .panel_layout_for(output, edges::Edge::Right, &snap, true, true)
        .margin;
    margin.0 += state.bar_reservation(output, edges::Edge::Top) as i32;
    margin.0 += bounds.top().round() as i32;
    margin.1 += width as i32 - bounds.right().round() as i32;
    let width = (bounds.right().round() - bounds.left().round()).max(1.0) as u32;
    Some((width, margin))
}

/// The panel on the right edge. A popup placed at a point of its own is not on
/// the edge.
fn right_panel(state: &State, output: &str) -> Option<edges::PanelSnapshot> {
    let snap = state
        .panels
        .get(&(output.into(), "right".into()))?
        .snapshot();
    (snap.mapped && state.panel_anchor(output, "right").is_none()).then_some(snap)
}

/// Whether that panel is part way, on any page: a card keeps up with it, and
/// must not stop where a change of page finds it.
fn right_moving(state: &State, output: &str) -> bool {
    right_panel(state, output).is_some_and(|snap| snap.visible_fraction != snap.target_fraction)
}

/// That panel, while it shows a page other than Notes.
fn other_page(state: &State, output: &str) -> Option<edges::PanelSnapshot> {
    let snap = right_panel(state, output)?;
    let (_, content) = state.content(output, "right")?;
    (mount::page_id(&content.tree) != "scene-notes").then_some(snap)
}

/// Width and right margin clear of that page, so that a toast never covers
/// its controls. They follow how far the panel is open, which makes the card
/// ride the motion of the panel; `resting` is the place in line with Notes.
fn beside_page(state: &State, output: &str, width: u32, resting: i32) -> Option<(u32, i32)> {
    let mut snap = other_page(state, output)?;
    let open = snap.visible_fraction;
    if open <= 0.0 {
        return None;
    }
    snap.visible_fraction = 1.0;
    let panel = state.panel_layout(output, edges::Edge::Right, &snap, true);
    let margin = toast_margin(state) as f32;
    let beside = panel.margin.1 as f32 + snap.thickness_px + margin;
    // One width for the whole ride, so that the text wraps once.
    let room = state.output_geometry(output)?.width() - beside - margin;
    if room < MIN_BESIDE {
        return None;
    }
    let right = resting as f32 + open * (beside - resting as f32);
    Some((width.min(room.floor() as u32), right.round() as i32))
}

fn content(state: &State, output: &str) -> Option<Card> {
    let seat = state.store.toast_seat()?;
    if seat.output != output && seat.output != comp_model::snapshot::output_key(output) {
        return None;
    }
    let entry = state.store.scene(&seat.scene)?;
    let lengths = state
        .look
        .as_ref()
        .map(|look| viu::lengths::Lengths::new(&look.length_style));
    let lengths = lengths.as_ref().unwrap_or_else(|| viu::lengths::defaults());
    let (w, max_h, _, _) = mount::toast_geometry_with_lengths(entry.tree(), lengths);
    let (mut w, mut margin) = if seat.scene == "toast" {
        notes_geometry(state, output, lengths)
    } else {
        None
    }
    .unwrap_or_else(|| {
        let m = toast_margin(state);
        (w as u32, (m, m, m, m))
    });
    let beside = beside_page(state, output, w, margin.1);
    if let Some((width, right)) = beside {
        w = width;
        margin.1 = right;
    }
    let height = seat.h.min(max_h);
    let height = state.output_geometry(output).map_or(height, |size| {
        height.min((size.height() - margin.0 as f32 - margin.2 as f32).max(1.0))
    });
    Some(Card {
        name: seat.scene.clone(),
        content: Arc::new(Content {
            tree: entry.tree().clone(),
            lists: entry.prepared().clone(),
            revision: entry.revision(),
            frame: None,
            dialog: false,
        }),
        size: (w, height.floor() as u32),
        margin,
        beside: beside.is_some(),
        fit: None,
        natural_height: 0,
        controls_height: 0,
    })
}

#[derive(Default)]
struct Handover {
    card: Option<Card>,
    opacity: f32,
    absorbed_id: Option<u64>,
    returning: Option<Instant>,
    input_passthrough: bool,
}

type ToastView = (String, SceneUi, u64, Option<&'static str>);

struct ToastProgram {
    state: Shared,
    send: tokio::sync::mpsc::UnboundedSender<Outgoing>,
    views: BTreeMap<String, ToastView>,
    handovers: BTreeMap<String, Handover>,
}
impl LayerProgram for ToastProgram {
    fn set_waker(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.state.lock().unwrap().wakes.push(wake);
    }
    fn setup(&mut self, ctx: &egui::Context) {
        toolkit::install(ctx, &toolkit::Theme::embedded());
    }
    fn strict_frame_callbacks(&self) -> bool {
        true
    }
    fn frame_interval(&self) -> Duration {
        Duration::from_millis(16)
    }
    fn presentation(&mut self, ctx: &egui::Context, info: &SurfaceInfo) -> LayerPresentation {
        let output = info.output.as_deref().unwrap_or("default");
        let mut state = self.state.lock().unwrap();
        let key = (output.into(), "toast".into());
        state
            .contexts
            .entry(key.clone())
            .or_insert_with(|| ctx.clone());
        let candidate = content(&state, output);
        let handover = self.handovers.entry(output.into()).or_default();
        let notes = state.notes_motion(output).filter(|_| {
            candidate
                .as_ref()
                .or(handover.card.as_ref())
                .is_none_or(|card| card.name == "toast")
        });
        let absorbing = notes.is_some_and(|snap| snap.target_fraction > 0.0);
        let fraction = notes.map_or(0.0, |snap| notes_fraction(&state, output, &snap));
        let has_candidate = candidate.is_some();
        let candidate_id = candidate.as_ref().and_then(Card::note_id);
        let mut plain_fade = false;
        if absorbing {
            let State {
                notes_reveals,
                store,
                ..
            } = &mut *state;
            let reveal_id = notes_reveals.get_mut(output).map(|fade| {
                if fade.ready.is_some() {
                    fade.plain_fade |= first_notes_id(store) != Some(fade.note_id);
                    plain_fade = fade.plain_fade;
                }
                fade.note_id
            });
            // A fresh reveal can capture a newer question during the close.
            // Only replace the painted card with the question it captured.
            if let Some(mut card) = candidate
                && fraction < 1.0
                && reveal_id.is_some()
                && card.note_id() == reveal_id
                && handover.card.as_ref().and_then(Card::note_id) != reveal_id
            {
                card.fit_height(ctx, info, &state, handover.card.as_ref());
                handover.card = Some(card);
            }
            // Beside another page it is not over its card in Notes: fade it
            // where it is, from the start.
            plain_fade |= handover.card.as_ref().is_some_and(|card| card.beside);
            handover.absorbed_id = handover
                .card
                .as_ref()
                .and_then(Card::note_id)
                .or(handover.absorbed_id);
            handover.returning = None;
            // With the seat gone during the wait, an opaque toast would
            // cover Notes even though it can no longer receive events.
            if fraction == 1.0 || (!has_candidate && fraction == 0.0) {
                handover.card = None;
            }
        } else if let Some(mut card) = candidate {
            card.fit_height(ctx, info, &state, handover.card.as_ref());
            if handover.card.is_none() {
                handover.returning = handover
                    .absorbed_id
                    .filter(|id| card.note_id() == Some(*id))
                    .map(|_| Instant::now());
            } else if handover.card.as_ref().and_then(Card::note_id) != card.note_id() {
                handover.returning = None;
            }
            handover.card = Some(card);
        } else {
            handover.card = None;
            handover.returning = None;
        }
        if !absorbing && (notes.is_none() || handover.card.is_some()) {
            handover.absorbed_id = None;
        }
        let has_toast = handover
            .card
            .as_ref()
            .is_some_and(|card| card.name == "toast");
        let visibility_changed = if has_toast {
            state.visible_toast_cards.insert(output.into())
        } else {
            state.visible_toast_cards.remove(output)
        };
        if visibility_changed && notes.is_some() {
            state.wake();
        }
        // Let the notes surface reach full opacity beneath the toast before
        // fading the toast itself. Closing uses the same curve in reverse.
        handover.opacity = if plain_fade {
            1.0 - fraction
        } else {
            ((1.0 - fraction) * 2.0).min(1.0)
        };
        // Give the overlay's footprint to Notes once Notes is opaque, or as
        // soon as the painted card is not the seat's live notice (the seat
        // is gone, or holds a newer one during a plain fade): that card can
        // no longer receive input, so it must not eat clicks meant for Notes.
        handover.input_passthrough = fraction >= 0.5
            || (absorbing
                && (!has_candidate
                    || handover.card.as_ref().and_then(Card::note_id) != candidate_id));
        if let Some(start) = handover.returning {
            let progress = (start.elapsed().as_secs_f32() / 0.12).clamp(0.0, 1.0);
            handover.opacity = handover.opacity.min(progress);
            handover.input_passthrough |= handover.opacity < 0.5;
            if progress == 1.0 {
                handover.returning = None;
            }
        }
        let riding = handover.card.is_some() && right_moving(&state, output);
        if handover.returning.is_some()
            || riding
            || notes.is_some_and(|snap| fraction != snap.target_fraction)
        {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        state
            .layouts
            .visibility(&key, handover.card.as_ref().map(|card| card.name.as_str()));
        LayerPresentation {
            visible: handover.card.is_some(),
            exclusive_zone: Some(-1),
            size: handover.card.as_ref().map(|card| card.size),
            margin: handover.card.as_ref().map(|card| card.margin),
            input_passthrough: handover.input_passthrough,
            ..Default::default()
        }
    }
    fn show(&mut self, ui: &mut egui::Ui, info: &SurfaceInfo) {
        let output = info.output.as_deref().unwrap_or("default").to_owned();
        let Some(handover) = self.handovers.get(&output) else {
            return;
        };
        let Some(card) = &handover.card else {
            return;
        };
        let (look, look_revision, interactive) = {
            let state = self.state.lock().unwrap();
            let interactive = !handover.input_passthrough
                && state.store.toast_seat().is_some_and(|seat| {
                    seat.scene == card.name
                        && (seat.output == output
                            || seat.output == comp_model::snapshot::output_key(&output))
                })
                && state
                    .store
                    .scene(&card.name)
                    .is_some_and(|entry| entry.revision() == card.content.revision);
            (state.look.clone(), state.look_revision, interactive)
        };
        let scroll = card.scroll_target();
        let Card {
            name,
            content,
            margin: (top, right, _, _),
            ..
        } = card.clone();
        ui.set_opacity(handover.opacity);
        let entry = self.views.entry(output.clone()).or_insert_with(|| {
            let mut view = SceneUi::new(content.clone());
            view.setup(ui.ctx());
            (name.clone(), view, u64::MAX, scroll)
        });
        if entry.0 != name {
            let mut view = SceneUi::new(content.clone());
            view.setup(ui.ctx());
            *entry = (name.clone(), view, u64::MAX, scroll);
        }
        if entry.1.revision() != content.revision || entry.3 != scroll {
            entry.1.update(SceneMessage::Replace(content));
            entry.3 = scroll;
        }
        if entry.2 != look_revision {
            if let Some(look) = look {
                entry.1.update(SceneMessage::Appearance(look));
            }
            entry.2 = look_revision;
        }
        let mut messages = Vec::new();
        readback::paint(
            &self.state,
            (output.clone(), "toast".into()),
            &name,
            &mut entry.1,
            ui,
            &mut messages,
            (info, || {
                let size = self.state.lock().unwrap().output_geometry(&output)?;
                Some(egui::vec2(
                    size.width() - info.width as f32 - right as f32,
                    top as f32,
                ))
            }),
        );
        if interactive
            && let Some(error) = self.state.lock().unwrap().errors.get(&name)
            && crate::dev_loop::error_strip(
                ui,
                &format!("{error} — open Scene Editor"),
                egui::Align::Min,
            )
        {
            let _ = self.send.send(Outgoing::Fire(
                crate::dev_loop::scenes_service(),
                "scenes.editor.open".into(),
                json!({"scene":name}),
            ));
        }
        for message in messages.into_iter().filter(|_| interactive) {
            if let Some((to, command, mut body)) = view::event_of(&message) {
                self.state
                    .lock()
                    .unwrap()
                    .autofocus_events
                    .note(ui.ctx(), to, &body, None);
                stamp_output(&mut body, &self.state.lock().unwrap(), &output);
                let _ = self
                    .send
                    .send(scene_input(ui.ctx(), to, command, body, None));
            }
            entry.1.update(message);
        }
    }
    fn presented(&mut self, info: &SurfaceInfo) {
        let output = info.output.as_deref().unwrap_or("default");
        if let Some((name, view, ..)) = self.views.get(output) {
            self.state
                .lock()
                .unwrap()
                .layouts
                .presented((output.into(), "toast".into()), name);
            let _ = self.send.send(Outgoing::Presented(
                name.clone(),
                info.output.clone().unwrap_or_default(),
                view.revision(),
            ));
        }
    }
    fn paint_skipped(&mut self, info: &SurfaceInfo) {
        let output = info.output.as_deref().unwrap_or("default");
        self.state
            .lock()
            .unwrap()
            .layouts
            .skipped(&(output.into(), "toast".into()));
    }
    fn frame(&mut self, info: &SurfaceInfo, time: u32) {
        if let Some((name, ..)) = self.views.get(info.output.as_deref().unwrap_or("default")) {
            let _ = self.send.send(Outgoing::Frame(name.clone(), time));
        }
    }
    fn removed(&mut self, _: &egui::Context, info: &SurfaceInfo) {
        let output = info.output.as_deref().unwrap_or("default");
        let key = (output.into(), "toast".into());
        let mut state = self.state.lock().unwrap();
        state.contexts.remove(&key);
        state.layouts.visibility(&key, None);
        state.visible_toast_cards.remove(output);
        self.views.remove(output);
        self.handovers.remove(output);
    }
}

pub(super) fn start(
    state: Shared,
    send: tokio::sync::mpsc::UnboundedSender<Outgoing>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let options = LayerOptions {
            namespace: "viu-toast".into(),
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::RIGHT,
            keyboard: KeyboardInteractivity::None,
            exclusive_zone: -1,
            size: (360, 132),
            outputs: Outputs::Each,
        };
        if let Err(error) = layer::run(
            options,
            ToastProgram {
                state,
                send,
                views: BTreeMap::new(),
                handovers: BTreeMap::new(),
            },
        ) {
            eprintln!("viu toast: {error}");
            std::process::exit(1);
        }
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    const SOURCE: &str = include_str!("../../../../share/scenes/toast/scene.mix");

    fn source(body: &str, actions: bool) -> String {
        let model = json!({
            "app":"Dev ship", "more":"", "summary":"Restart?", "body":body,
            "labels":["Restart now", "Cancel", "", ""],
            "shown":[actions, actions, false, false]
        });
        let old = SOURCE
            .lines()
            .find(|line| line.starts_with("model:"))
            .unwrap();
        SOURCE.replace(old, &format!("model: {model}"))
    }

    /// The Notifications scene with its model line replaced, whatever fields
    /// that line has.
    fn notes_source(model: &Value) -> String {
        let source = include_str!("../../../../share/scenes/notes/scene.mix");
        let old = source
            .lines()
            .find(|line| line.starts_with("model:"))
            .unwrap();
        source.replace(old, &format!("model: {model}"))
    }

    pub(super) fn load(state: &mut State, source: &str) {
        let result = state.store.dispatch(
            SceneCommand::Load,
            source,
            &Value::Null,
            &mut SceneMount {
                output: "o_test",
                owner: "loader",
                accepted_at: 1,
            },
        );
        assert_eq!(result.rc, 0, "{}", result.body);
    }

    pub(super) fn program(output_height: u32) -> ToastProgram {
        let mut state = State::new();
        state.outputs = json!({"o_test":{"name":"test", "width":1280, "height":output_height}});
        let (send, _) = tokio::sync::mpsc::unbounded_channel();
        ToastProgram {
            state: Arc::new(Mutex::new(state)),
            send,
            views: BTreeMap::new(),
            handovers: BTreeMap::new(),
        }
    }

    pub(in crate::runtime) fn paired_toast(state: Shared) -> impl LayerProgram {
        ToastProgram {
            state,
            send: tokio::sync::mpsc::unbounded_channel().0,
            views: BTreeMap::new(),
            handovers: BTreeMap::new(),
        }
    }

    pub(in crate::runtime) fn load_handover(state: &mut State, row_id: Value) {
        let notes = notes_source(&json!({
            "rows":[{
                "id":row_id,
                "cells":["","",""],
                "labels":["","","",""],
                "shown":[false,false,false,false]
            }],
            "place":""
        }));
        load(state, &notes);
        show_question(state, 7);
    }

    pub(in crate::runtime) fn show_question(state: &mut State, id: u64) {
        load(state, &source("Some details", true));
        let model = json!({"scene":"toast","path":"model.id","value":id});
        state
            .store
            .request(SceneCommand::Patch, "", &model)
            .unwrap();
        state
            .store
            .set_toast_visible("toast", true, "o_test", None)
            .unwrap();
    }

    fn handover_fixture() -> (ToastProgram, egui::Context, SurfaceInfo) {
        let program = program(864);
        load_handover(&mut program.state.lock().unwrap(), json!("7"));
        let ctx = egui::Context::default();
        let info = SurfaceInfo {
            output: Some("test".into()),
            width: 360,
            height: 132,
            scale: 1.0,
        };
        (program, ctx, info)
    }

    #[tokio::test]
    async fn toast_key_activation_reaches_the_scene_with_its_input_header() {
        let (mut program, ctx, mut info) = handover_fixture();
        let (send, outgoing) = tokio::sync::mpsc::unbounded_channel();
        program.send = send;
        program.setup(&ctx);
        toolkit::drive::install(&ctx, "shell");
        (info.width, info.height) = program.presentation(&ctx, &info).size.unwrap();
        let size = egui::vec2(info.width as f32, info.height as f32);
        let draw = |program: &mut ToastProgram, events| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                events,
                ..Default::default()
            };
            ctx.run_ui(input, |ui| program.show(ui, &info))
                .drop_without_applying_deltas();
            let _answers = toolkit::drive::logic(&ctx);
        };
        for _ in 0..3 {
            draw(&mut program, vec![]);
        }
        let layout = program.views["test"].1.layout();
        let button = layout.placed.iter().find(|item| item.id == "b0").unwrap();
        let focus = egui::Id::unique(("scene-node", &button.key));
        ctx.memory_mut(|m| m.request_focus(focus));
        let enter = egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        draw(&mut program, vec![enter]);
        ctx.memory_mut(|m| m.request_focus(focus));
        let key = json!({"key": "Space"});
        assert!(toolkit::drive::request(&ctx, 1, "ui.key", &key).is_none());
        for _ in 0..6 {
            draw(&mut program, vec![]);
        }

        // Drain after the input passes. Check what the behaviour actually gets.
        let broker = test_broker::Broker::start();
        let _settings = idle_bus::Service::start(&broker, "settingsd").await;
        let _comp = idle_bus::Service::start(&broker, "comp").await;
        let (_scene, mut events, listener) = idle_bus::native(&broker, "scene-toast").await;
        let (client, incoming, forward) = idle_bus::native(&broker, "shell").await;
        let task = tokio::spawn(worker_connected(
            client,
            "shell".into(),
            "comp".into(),
            Arc::new(Mutex::new(State::new())),
            outgoing,
            incoming,
        ));
        for input in ["physical", "bus"] {
            let event = idle_bus::ready("toast", events.recv()).await.unwrap();
            assert_eq!(event.command, "toast.press0");
            assert_eq!(event.header("viu_input"), Some(input));
        }
        task.abort();
        forward.abort();
        listener.abort();
    }

    fn open_notes(state: &mut State) {
        state.holds.insert(
            ("test".into(), "right".into()),
            PanelHold {
                owner: "loader".into(),
                page: Some("scene-notes".into()),
                anchor: None,
                opened_at: 1,
            },
        );
        state.input("test", "right", PanelInput::Hold(true));
    }

    fn close_notes(state: &mut State) {
        let at = state.started.elapsed() + NOTES_FADE;
        state.started = Instant::now() - at;
        state.panel("test", "right").tick(at).unwrap();
        state.notes_reveals.remove("test");
        state.closing_notes.insert("test".into());
        state.holds.clear();
        state.input("test", "right", PanelInput::Hold(false));
    }

    /// Hold the right panel open on the Volume page, `at` after now.
    pub(in crate::runtime) fn open_volume(state: &mut State, at: Duration) {
        let volume = include_str!("../../../../share/scenes/volume/scene.mix");
        load(state, volume);
        state.holds.insert(
            ("test".into(), "right".into()),
            PanelHold {
                owner: "loader".into(),
                page: Some("scene-volume".into()),
                anchor: None,
                opened_at: 1,
            },
        );
        state.input("test", "right", PanelInput::Hold(true));
        advance(state, at);
    }

    /// Move the clock on, so that later inputs come after this tick.
    pub(in crate::runtime) fn advance(state: &mut State, by: Duration) {
        let at = state.started.elapsed() + by;
        state.started = Instant::now() - at;
        state.panel("test", "right").tick(at).unwrap();
    }

    fn panel_left(state: &mut State) -> i32 {
        let snap = state.panel("test", "right").snapshot();
        let layout = state.panel_layout("test", edges::Edge::Right, &snap, true);
        snap.thickness_px as i32 + layout.margin.1
    }

    #[test]
    fn toast_stands_clear_of_an_open_page_and_returns() {
        let (mut program, ctx, info) = handover_fixture();
        let resting = program.presentation(&ctx, &info);
        open_volume(&mut program.state.lock().unwrap(), NOTES_FADE);
        let beside = program.presentation(&ctx, &info);
        let (top, right, _, _) = beside.margin.unwrap();
        let left = panel_left(&mut program.state.lock().unwrap());
        assert_eq!(right, left + MARGIN, "16 px left of the open page");
        assert_eq!(top, resting.margin.unwrap().0);
        assert_eq!(beside.size, resting.size);
        assert!(beside.visible && !beside.input_passthrough);
        {
            let mut state = program.state.lock().unwrap();
            state.holds.clear();
            state.input("test", "right", PanelInput::Hold(false));
            advance(&mut state, Duration::from_secs(2));
            advance(&mut state, Duration::from_secs(2));
            assert!(!state.panel("test", "right").snapshot().mapped);
        }
        let back = program.presentation(&ctx, &info);
        assert_eq!((back.margin, back.size), (resting.margin, resting.size));
    }

    #[test]
    fn toast_rides_the_panel_as_it_opens() {
        let (mut program, ctx, info) = handover_fixture();
        let resting = program.presentation(&ctx, &info).margin.unwrap().1;
        open_volume(
            &mut program.state.lock().unwrap(),
            Duration::from_millis(60),
        );
        let part = program.state.lock().unwrap().panels[&("test".into(), "right".into())]
            .snapshot()
            .visible_fraction;
        assert!(part > 0.0 && part < 1.0, "part open: {part}");
        let moving = program.presentation(&ctx, &info).margin.unwrap().1;
        open_volume(&mut program.state.lock().unwrap(), NOTES_FADE * 2);
        let beside = program.presentation(&ctx, &info).margin.unwrap().1;
        let expected = resting as f32 + part * (beside - resting) as f32;
        assert!(
            (moving as f32 - expected).abs() <= 1.0,
            "{moving} at {part}, expected {expected}"
        );
    }

    #[test]
    fn toast_keeps_up_when_notes_opens_on_a_moving_panel() {
        let (program, _, _) = handover_fixture();
        let mut state = program.state.lock().unwrap();
        assert!(!right_moving(&state, "test"), "closed");
        open_volume(&mut state, Duration::from_millis(60));
        assert!(right_moving(&state, "test"), "Volume part open");
        open_notes(&mut state);
        assert!(other_page(&state, "test").is_none(), "Notes has the edge");
        assert!(right_moving(&state, "test"), "still part open");
        advance(&mut state, NOTES_FADE * 2);
        assert!(!right_moving(&state, "test"), "at rest");
    }

    #[test]
    fn toast_beside_a_page_narrows_then_gives_up() {
        for (room, fits) in [(MIN_BESIDE as i32, true), (MIN_BESIDE as i32 - 1, false)] {
            let (mut program, ctx, info) = handover_fixture();
            let resting = program.presentation(&ctx, &info);
            open_volume(&mut program.state.lock().unwrap(), NOTES_FADE);
            let left = panel_left(&mut program.state.lock().unwrap());
            let screen = room + left + 2 * MARGIN;
            program.state.lock().unwrap().outputs =
                json!({"o_test":{"name":"test", "width":screen, "height":864}});
            let toast = program.presentation(&ctx, &info);
            if fits {
                assert_eq!(toast.margin.unwrap().1, left + MARGIN);
                assert_eq!(toast.size.unwrap().0, room as u32);
                assert!(toast.size.unwrap().0 < resting.size.unwrap().0);
            } else {
                assert_eq!((toast.margin, toast.size), (resting.margin, resting.size));
            }
        }
    }

    #[test]
    fn toast_beside_a_closing_page_fades_plainly_into_notes() {
        let (mut program, ctx, info) = handover_fixture();
        open_volume(&mut program.state.lock().unwrap(), NOTES_FADE);
        let beside = program.presentation(&ctx, &info);
        {
            let mut state = program.state.lock().unwrap();
            state.holds.clear();
            state.input("test", "right", PanelInput::Hold(false));
            open_notes(&mut state);
            state.notes_reveals.insert(
                "test".into(),
                NotesReveal {
                    note_id: 7,
                    requested: Instant::now(),
                    ready: Some(Instant::now() - NOTES_FADE / 10),
                    plain_fade: false,
                },
            );
        }
        let fading = program.presentation(&ctx, &info);
        assert_eq!(fading.margin, beside.margin, "it does not slide back");
        let opacity = program.handovers["test"].opacity;
        assert!(
            opacity > 0.0 && opacity < 1.0,
            "a plain fade starts at once: {opacity}"
        );
    }

    #[test]
    fn handover_released_seat_drops_card_during_pre_ready_wait() {
        let (mut program, ctx, info) = handover_fixture();
        assert!(program.presentation(&ctx, &info).visible);
        {
            let mut state = program.state.lock().unwrap();
            open_notes(&mut state);
            state
                .store
                .set_toast_visible("toast", false, "o_test", None)
                .unwrap();
        }
        assert!(
            !program.presentation(&ctx, &info).visible,
            "a released toast seat leaves no card blocking Notes during the wait"
        );
    }

    #[test]
    fn handover_mismatched_featured_row_uses_plain_fade() {
        let (mut program, ctx, info) = handover_fixture();
        assert!(program.presentation(&ctx, &info).visible);
        {
            let mut state = program.state.lock().unwrap();
            open_notes(&mut state);
            load_handover(&mut state, json!("8"));
            show_question(&mut state, 8);
            let at = state.started.elapsed() + NOTES_FADE;
            state.panel("test", "right").tick(at).unwrap();
            state.notes_reveals.get_mut("test").unwrap().requested -= Duration::from_millis(300);
            advance_handover(&mut state, "test", &ctx);
            state.notes_reveals.get_mut("test").unwrap().ready =
                Some(Instant::now() - NOTES_FADE / 8);
        }
        let toast = program.presentation(&ctx, &info);
        assert!(toast.visible);
        assert!(
            toast.input_passthrough,
            "the old card cannot answer its seat's newer notice, so Notes takes input"
        );
        let handover = &program.handovers["test"];
        assert_eq!(handover.card.as_ref().and_then(Card::note_id), Some(7));
        assert!(
            handover.opacity < 1.0,
            "a mismatched row fades the old toast from the start of the reveal"
        );
    }

    #[test]
    fn handover_return_passes_input_through_below_half_opacity() {
        let (mut program, ctx, info) = handover_fixture();
        program.presentation(&ctx, &info);
        {
            let mut state = program.state.lock().unwrap();
            open_notes(&mut state);
            let at = state.started.elapsed() + NOTES_FADE;
            state.panel("test", "right").tick(at).unwrap();
            state.notes_reveals.remove("test");
        }
        assert!(!program.presentation(&ctx, &info).visible);
        {
            let mut state = program.state.lock().unwrap();
            close_notes(&mut state);
            let at = state.started.elapsed() + NOTES_FADE;
            state.started = Instant::now() - at;
            state.panel("test", "right").tick(at).unwrap();
        }
        let toast = program.presentation(&ctx, &info);
        assert!(toast.visible);
        assert!(program.handovers["test"].opacity < 0.5);
        assert!(
            toast.input_passthrough,
            "the returning toast is still too faint to own input"
        );
    }

    #[test]
    fn handover_reopen_takes_the_current_question_mid_close() {
        let (mut program, ctx, info) = handover_fixture();
        program.presentation(&ctx, &info);
        {
            let mut state = program.state.lock().unwrap();
            open_notes(&mut state);
            close_notes(&mut state);
            show_question(&mut state, 8);
            open_notes(&mut state);
        }
        assert!(program.presentation(&ctx, &info).visible);
        assert_eq!(
            program.handovers["test"]
                .card
                .as_ref()
                .and_then(Card::note_id),
            Some(8),
            "reopening paints the current question captured by the fresh reveal"
        );
    }

    #[test]
    fn handover_toast_owns_input_until_notes_is_opaque() {
        let (mut program, ctx, info) = handover_fixture();
        assert!(program.presentation(&ctx, &info).visible);
        open_notes(&mut program.state.lock().unwrap());
        let toast = program.presentation(&ctx, &info);
        assert!(toast.visible);
        assert!(
            !toast.input_passthrough,
            "opaque toast owns input during the pre-ready wait"
        );
        {
            let mut state = program.state.lock().unwrap();
            let at = state.started.elapsed() + NOTES_FADE;
            state.panel("test", "right").tick(at).unwrap();
            state.notes_reveals.get_mut("test").unwrap().ready =
                Some(Instant::now() - NOTES_FADE / 2);
        }
        assert!(program.presentation(&ctx, &info).input_passthrough);
    }

    #[test]
    fn handover_unrelated_toast_does_not_return() {
        let (mut program, ctx, info) = handover_fixture();
        program.presentation(&ctx, &info);
        {
            let mut state = program.state.lock().unwrap();
            open_notes(&mut state);
            let at = state.started.elapsed() + NOTES_FADE;
            state.panel("test", "right").tick(at).unwrap();
            state.notes_reveals.remove("test");
            state
                .store
                .set_toast_visible("toast", false, "o_test", None)
                .unwrap();
        }
        assert!(!program.presentation(&ctx, &info).visible);
        {
            let mut state = program.state.lock().unwrap();
            let at = state.started.elapsed() + Duration::from_secs(1);
            state
                .panel("test", "right")
                .apply(at, PanelInput::Hold(false))
                .unwrap();
            state
                .panel("test", "right")
                .tick(at + Duration::from_secs(1))
                .unwrap();
            state.holds.clear();
        }
        assert!(!program.presentation(&ctx, &info).visible);
        show_question(&mut program.state.lock().unwrap(), 8);
        assert!(program.presentation(&ctx, &info).visible);
        assert_eq!(
            program.handovers["test"].opacity, 1.0,
            "an unrelated toast appears immediately"
        );
    }

    #[test]
    fn handover_featured_row_accepts_numeric_id_before_timeout() {
        let (program, ctx, _) = handover_fixture();
        let mut state = program.state.lock().unwrap();
        load_handover(&mut state, json!(7));
        open_notes(&mut state);
        advance_handover(&mut state, "test", &ctx);
        assert!(
            state.notes_reveals["test"].ready.is_some(),
            "numeric featured row starts reveal immediately"
        );
    }

    #[test]
    fn handover_waits_for_the_featured_row_or_the_fallback() {
        let (program, ctx, _) = handover_fixture();
        let mut state = program.state.lock().unwrap();
        load_handover(&mut state, json!("8"));
        open_notes(&mut state);
        advance_handover(&mut state, "test", &ctx);
        assert!(state.notes_reveals["test"].ready.is_none());
        state.notes_reveals.get_mut("test").unwrap().requested -= Duration::from_millis(300);
        advance_handover(&mut state, "test", &ctx);
        let reveal = state.notes_reveals.get_mut("test").unwrap();
        assert!(reveal.ready.is_some());
        reveal.ready = Some(Instant::now() - NOTES_FADE);
        advance_handover(&mut state, "test", &ctx);
        assert!(!state.notes_reveals.contains_key("test"));
    }

    #[test]
    fn toast_geometry_matches_the_first_notes_card_before_the_panel_opens() {
        for body in [
            "Click the bell: this card should sink into the top of the panel.",
            LONG_BODY,
            "",
        ] {
            for density in [1.0, 0.85] {
                check_card_geometry(body, density);
            }
        }
    }

    fn check_card_geometry(body: &str, density: f64) {
        let mut program = program(864);
        let shared = program.state.clone();
        let mut state = shared.lock().unwrap();
        let mut look = (*crate::appearance::fixture("dark", 1.)).clone();
        look.length_style.row *= density;
        look.length_style.control_small *= density;
        let look = Arc::new(look);
        state.look = Some(look.clone());
        let model = json!({
            "count":1, "empty":false, "older":false, "newer":false, "place":"",
            "rows":[{"id":"1","cells":["Dev ship","Restart?",body],
                     "labels":["Restart now","Cancel","",""],"shown":[true,true,false,false]}],
        });
        let source = notes_source(&model);
        load(&mut state, &source);
        load(&mut state, &self::source(body, true));
        state
            .store
            .set_toast_visible("toast", true, "o_test", None)
            .unwrap();
        let mut view = SceneUi::new(state.content("test", "right").unwrap().1);
        drop(state);
        let ctx = egui::Context::default();
        view.apply_appearance(look.clone());
        view.setup(&ctx);
        let lengths = viu::lengths::Lengths::new(&look.length_style);
        let mut input = egui::RawInput::default();
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(2.5);
        for requested in [380., 440., 512.] {
            let mut state = shared.lock().unwrap();
            state.fit_panel("test", "right", Some("notes".into()), 380.);
            state
                .panel("test", "right")
                .restore_thickness(requested)
                .unwrap();
            let snap = state.panel("test", "right").snapshot();
            let right = state.panel_layout("test", edges::Edge::Right, &snap, true);
            let (width, margin) = notes_geometry(&state, "test", &lengths).unwrap();
            drop(state);
            let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(requested, 700.));
            input.screen_rect = Some(rect);
            ctx.run_ui(input.clone(), |ui| {
                let (area, _) = crate::panels::inner_edge("right", ui.max_rect());
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area));
                view.show(&mut child, &mut Vec::new());
            })
            .drop_without_applying_deltas();
            let row = view.layout().instances["n_list"]["1"];
            let toast_right = requested - (margin.1 - right.margin.1) as f32;
            assert!(
                (toast_right - row.right()).abs() <= 1.0,
                "{row:?}, right={toast_right}"
            );
            assert!((toast_right - width as f32 - row.left()).abs() <= 1.0);
            assert_eq!(row.top(), (margin.0 - right.margin.0) as f32);
            let mut info = SurfaceInfo {
                output: Some("test".into()),
                width,
                height: 132,
                scale: 2.5,
            };
            let (toast_width, height) = program.presentation(&ctx, &info).size.unwrap();
            assert_eq!(toast_width, width);
            assert!(
                (row.height() - height as f32).abs() <= 1.0,
                "{body:?}: {row:?}, toast height={height}"
            );
            info.height = height;
            input.screen_rect = Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width as f32, height as f32),
            ));
            ctx.run_ui(input.clone(), |ui| program.show(ui, &info))
                .drop_without_applying_deltas();
            let toast = program.views["test"].1.layout();
            for (toast_id, notes_id) in [
                ("t_app", "n_app"),
                ("t_sum", "n_sum"),
                ("t_body", "n_body"),
                ("t_close", "n_dismiss"),
            ] {
                let note = view.layout().placed.iter().find(|node| node.id == notes_id);
                let toast_rect = toast.nodes.get(toast_id);
                assert_eq!(
                    note.map(|node| (node.rect.top() - row.top(), node.rect.height())),
                    toast_rect.map(|rect| (rect.top(), rect.height())),
                    "{toast_id}/{notes_id}, density={density}, width={width}, body={body:?}",
                );
            }
        }
    }

    fn present(program: &mut ToastProgram, source: &str, expected: u32, actions: bool) {
        {
            let mut state = program.state.lock().unwrap();
            load(&mut state, source);
            state
                .store
                .set_toast_visible("toast", true, "o_test", None)
                .unwrap();
            // A late loader snapshot must keep the size of the notification
            // just shown, including when a short notice replaces a question.
            load(&mut state, source);
        }
        let ctx = egui::Context::default();
        program.setup(&ctx);
        let info = SurfaceInfo {
            output: Some("test".into()),
            width: 360,
            height: 132,
            scale: 2.5,
        };
        let size = program.presentation(&ctx, &info).size.unwrap();
        assert_eq!(size, (360, expected));
        let window =
            egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(size.0 as f32, size.1 as f32));
        for _ in 0..3 {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(window),
                    ..Default::default()
                },
                |ui| {
                    program.show(
                        ui,
                        &SurfaceInfo {
                            width: size.0,
                            height: size.1,
                            ..info.clone()
                        },
                    );
                },
            )
            .drop_without_applying_deltas();
        }
        let layout = program.views["test"].1.layout();
        if actions && layout.lists.contains_key("t_text") {
            assert!(layout.lists["t_text"].rect.bottom() <= layout.nodes["t_actions"].top());
        }
        for id in if actions {
            vec!["t_close", "b0", "b1"]
        } else {
            vec!["t_close"]
        } {
            let rect = layout.nodes[id];
            assert!(
                window.contains_rect(rect),
                "{id}: {rect:?} outside {window:?}"
            );
            assert!(rect.height() >= 24., "{id} shrank: {rect:?}");
        }
    }

    const LONG_BODY: &str = "First body line\nSecond body line\nThird body line\nFourth body line";

    #[test]
    fn layout_query_waits_for_a_submitted_toast_frame() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut program = program(768);
            let args = json!({"scene":"toast", "output":"o_test", "nodes":["head", "b1"]});
            let (rc, error) = readback::query(&program.state, &args).await;
            assert_eq!(rc, 10);
            assert_eq!(error["error_code"], "SCENE_NOT_RENDERED");

            {
                let mut state = program.state.lock().unwrap();
                load(
                    &mut state,
                    include_str!("../../../../share/scenes/notes/scene.mix"),
                );
                load(&mut state, &source(LONG_BODY, true));
                state
                    .store
                    .set_toast_visible("toast", true, "o_test", None)
                    .unwrap();
            }
            let ctx = egui::Context::default();
            program.setup(&ctx);
            let mut info = SurfaceInfo {
                output: Some("test".into()),
                width: 360,
                height: 132,
                scale: 2.5,
            };
            let presentation = program.presentation(&ctx, &info);
            (info.width, info.height) = presentation.size.unwrap();
            let (top, right, _, _) = presentation.margin.unwrap();
            let x = 1280. - f64::from(info.width) - f64::from(right);
            assert_ne!((top, right), (MARGIN, MARGIN));
            let draw = |program: &mut ToastProgram| {
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(info.width as f32, info.height as f32),
                        )),
                        ..Default::default()
                    },
                    |ui| program.show(ui, &info),
                )
                .drop_without_applying_deltas();
            };
            draw(&mut program);
            program.presented(&info);
            let state = program.state.clone();
            let pending = tokio::spawn(async move { readback::query(&state, &args).await });
            tokio::task::yield_now().await;

            draw(&mut program);
            program.paint_skipped(&info);
            assert_eq!(program.state.lock().unwrap().layouts.captures, 0);
            assert!(!pending.is_finished());
            program.handovers.get_mut("test").unwrap().opacity = 0.5;
            draw(&mut program);
            program.presented(&info);
            let (rc, reply) = pending.await.unwrap();
            assert_eq!(rc, 0, "{reply}");
            assert_eq!(
                reply["surface"],
                json!({
                    "x":x, "y":f64::from(top),
                    "width":f64::from(info.width), "height":f64::from(info.height)
                })
            );
            assert_eq!(reply["scale"], 2.5);
            assert_eq!(reply["opacity"], 0.5);
            assert_eq!(reply["nodes"].as_object().unwrap().len(), 2);
            assert!(reply["nodes"]["head"]["x"].as_f64().unwrap() > x);
            draw(&mut program);
            program.presented(&info);
            assert_eq!(program.state.lock().unwrap().layouts.captures, 1);
        });
    }

    #[test]
    fn toast_content_grows_and_shrinks_with_the_layout() {
        let mut program = program(768);
        // Two 8 px insets, 24 px header, 6 px gap and 20 px summary.
        // Details add a gap and 18 px per line, actions a gap and 24 px.
        present(&mut program, &source(LONG_BODY, true), 156, true);
        present(&mut program, &source("", false), 66, false);
        present(&mut program, &source("Some details", true), 120, true);
    }

    #[test]
    fn toast_content_output_height_caps_before_controls() {
        present(&mut program(180), &source(LONG_BODY, true), 148, true);
        present(&mut program(120), &source(LONG_BODY, true), 88, true);
    }

    #[test]
    fn toast_content_legacy_authored_height_is_a_cap() {
        let source = source(LONG_BODY, true).replace("\"h\":240", "\"h\":132");
        present(&mut program(768), &source, 132, true);
    }

    #[test]
    fn toast_content_uses_live_design_cap_on_show_and_reload() {
        let source = source(LONG_BODY, true).replace("\"h\":240", "\"h\":\"design.tool_bar\"");
        for (cap, expected) in [(300., 156), (148., 148)] {
            let mut program = program(768);
            let mut look = (*crate::appearance::fixture("dark", 1.)).clone();
            look.length_style.tool_bar = cap;
            {
                let mut state = program.state.lock().unwrap();
                state.store.lengths = Some(viu::lengths::Lengths::new(&look.length_style));
                state.look = Some(Arc::new(look));
            }
            present(&mut program, &source, expected, true);
        }
    }

    #[test]
    fn toast_content_live_length_changes_preserve_content_and_output_caps() {
        let program = program(180);
        let source = source(LONG_BODY, true)
            .replace("\"h\":240", "\"h\":\"design.tool_bar\"")
            .replace("\"w\":360", "\"w\":\"design.tools_width\"");
        let mut state = program.state.lock().unwrap();
        let mut look = (*crate::appearance::fixture("dark", 1.)).clone();
        look.length_style.tool_bar = 360.;
        state.store.lengths = Some(viu::lengths::Lengths::new(&look.length_style));
        state.look = Some(Arc::new(look.clone()));
        load(&mut state, &source);
        state
            .store
            .set_toast_visible("toast", true, "o_test", Some(232.))
            .unwrap();
        assert_eq!(
            content(&state, "test").map(|card| card.size),
            Some((360, 148))
        );
        // A new look resolves the authored width and cap without restoring
        // the authored height over the accepted content height.
        look.length_style.tool_bar = 420.;
        state.look = Some(Arc::new(look.clone()));
        assert_eq!(
            content(&state, "test").map(|card| card.size),
            Some((420, 148))
        );
        state.outputs["o_test"]["height"] = json!(768);
        assert_eq!(
            content(&state, "test").map(|card| card.size),
            Some((420, 232))
        );
        look.length_style.tool_bar = 132.;
        state.look = Some(Arc::new(look));
        assert_eq!(
            content(&state, "test").map(|card| card.size),
            Some((240, 132))
        );
    }
}
