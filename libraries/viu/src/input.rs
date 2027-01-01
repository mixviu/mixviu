// SPDX-License-Identifier: MIT OR Apache-2.0
//! Native egui input automation; all targets come from the current SceneView
//! geometry, and modifiers travel as native input events as well as payloads.
use crate::view::SceneView;
use serde_json::Value;
use std::collections::VecDeque;

fn focus_id(ctx: &egui::Context, name: &str) -> egui::Id {
    viewport_focus_id(ctx.viewport_id(), name)
}

fn viewport_focus_id(viewport: egui::ViewportId, name: &str) -> egui::Id {
    egui::Id::unique(("viu.key-focus", viewport, name))
}

fn app_key(event: &egui::Event) -> bool {
    matches!(event, egui::Event::Key {
        key: egui::Key::Tab | egui::Key::Space | egui::Key::Enter,
        modifiers, ..
    } if !modifiers.ctrl && !modifiers.command && !modifiers.mac_cmd && !modifiers.alt)
}

/// Install after the drive plugin so both platform and driven input are
/// partitioned before native focus traversal and widget activation.
pub(crate) fn key_focus(ctx: &egui::Context, app: bool) {
    key_focus_for_viewport(ctx, ctx.viewport_id(), app);
}

pub(crate) fn key_focus_for_viewport(ctx: &egui::Context, viewport: egui::ViewportId, app: bool) {
    // egui deduplicates plugins by type for the lifetime of the context.
    ctx.add_plugin(AppKeyFocus);
    let id = viewport_focus_id(viewport, "app");
    ctx.data_mut(|d| d.insert_temp(id, app));
}

#[derive(Clone, Copy, Default)]
struct FocusOwner {
    app: bool,
    app_menu: bool,
    initial_focus: Option<egui::Id>,
}

fn focus_owner(ctx: &egui::Context) -> FocusOwner {
    let id = focus_id(ctx, "owner");
    ctx.data(|d| d.get_temp::<FocusOwner>(id))
        .unwrap_or_default()
}

pub(crate) fn frame_app_focus(ctx: &egui::Context) -> bool {
    focus_owner(ctx).app
}

fn filtered_key(event: &egui::Event) -> bool {
    app_key(event) && matches!(event, egui::Event::Key { pressed: true, .. })
}

struct AppKeyFocus;
impl egui::Plugin for AppKeyFocus {
    fn debug_name(&self) -> &'static str {
        "Scene key focus"
    }
    fn input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        let app_id = viewport_focus_id(raw.viewport_id, "app");
        let app = ctx.data(|d| d.get_temp::<bool>(app_id)).unwrap_or(false);
        // App focus must leave native menus their keys up front. Host focus
        // checks what remains after menu navigation and widget activation.
        let app_menu = app
            && (toolkit::titlebar::window_menu_open(ctx, raw.viewport_id)
                || toolkit::menu::is_open(ctx)
                || raw.events.iter().any(|e| {
                    matches!(e, egui::Event::Key {
                key: egui::Key::Space, modifiers, pressed: true, ..
            } if *modifiers == egui::Modifiers::ALT)
                }));
        let id = viewport_focus_id(raw.viewport_id, "events");
        let owner_id = viewport_focus_id(raw.viewport_id, "owner");
        ctx.data_mut(|d| {
            // Ownership belongs to this input batch, even if a scene or menu
            // changes while drawing it. Never replay an undelivered old batch.
            d.remove::<Vec<egui::Event>>(id);
            d.insert_temp(
                owner_id,
                FocusOwner {
                    app,
                    app_menu,
                    initial_focus: None,
                },
            );
        });
        if !app || app_menu {
            return;
        }
        ctx.data_mut(|d| d.insert_temp(id, raw.events.clone()));
        // Releases must reach egui: their press may have gone to a menu in an
        // earlier batch. They cannot activate a widget or traverse focus.
        raw.events.retain(|e| !filtered_key(e));
    }

    fn on_begin_pass(&mut self, ui: &mut egui::Ui) {
        // egui has applied pending focus changes for this viewport. Sample
        // before a control can activate and move focus, even on a redraw or
        // when the previous pass skipped scene event delivery.
        if ui.input(|i| i.events.iter().any(activation_press)) {
            let id = focus_id(ui.ctx(), "owner");
            ui.memory_mut(|m| {
                let focused = m.focused();
                m.data
                    .get_temp_mut_or_default::<FocusOwner>(id)
                    .initial_focus = focused;
            });
        }
    }
}

/// Recover reserved keys in their original order alongside unconsumed keys
/// and text. Taking the snapshot prevents duplicate delivery on extra passes.
pub(crate) fn focus_events(ctx: &egui::Context) -> Option<Vec<egui::Event>> {
    let id = focus_id(ctx, "events");
    let original = ctx.data_mut(|d| d.remove_temp::<Vec<egui::Event>>(id))?;
    Some(ctx.input(|i| {
        let mut remaining = i.events.clone();
        let mut events = Vec::new();
        for event in original {
            if filtered_key(&event) {
                events.push(event);
            } else if let Some(at) = remaining.iter().position(|e| *e == event) {
                events.push(remaining.remove(at));
            }
        }
        // Keep events introduced after the raw hook, including plugin text.
        events.extend(remaining);
        events
    }))
}

fn activation_press(event: &egui::Event) -> bool {
    matches!(
        event,
        egui::Event::Key {
            key: egui::Key::Enter | egui::Key::Space,
            pressed: true,
            ..
        }
    )
}

// egui also reports Clicked for numeric inputs whose value only changes
// through dragging, editing or stepping. Only action roles use the click.
fn activates_on_click(role: egui::Role) -> bool {
    use egui::Role;
    matches!(
        role,
        Role::Button
            | Role::DefaultButton
            | Role::CheckBox
            | Role::RadioButton
            | Role::Switch
            | Role::Link
            | Role::ComboBox
            | Role::MenuItem
            | Role::MenuItemCheckBox
            | Role::MenuItemRadio
            | Role::Tab
            | Role::ListBoxOption
            | Role::Row
    )
}

fn keyboard_click(ctx: &egui::Context, before: Option<egui::Id>) -> bool {
    let reported = ctx.output(|o| {
        o.events.iter().any(|e| {
            matches!(e, egui::output::OutputEvent::Clicked(info)
                if info.enabled && activates_on_click(info.role))
        })
    });
    if !reported || ctx.input(|i| i.pointer.primary_clicked()) {
        return false;
    }
    // Tab can grant focus during widget creation. If the action immediately
    // hands it on, neither focus snapshot sees the control that reported it.
    if ctx.input(|i| {
        i.events.iter().any(|e| {
            matches!(
                e,
                egui::Event::Key {
                    key: egui::Key::Tab,
                    ..
                }
            ) && filtered_key(e)
        })
    }) {
        return true;
    }
    // read_response recomputes clicks using focus *now*. A control can hand
    // focus on as it acts, so check both focus IDs against this pass alone.
    let now = ctx.memory(|m| m.focused());
    ctx.viewport(|v| {
        [before, now].into_iter().flatten().any(|id| {
            v.this_pass
                .widgets
                .get(id)
                .is_some_and(|w| w.enabled && w.sense.senses_click())
        })
    })
}

/// Keep the raw hook's app reservation even if a menu closes during drawing.
/// In either focus mode, a native click owns the activation presses egui saw.
pub(crate) fn scene_events(
    ctx: &egui::Context,
    keyboard: bool,
    text: bool,
    typing: bool,
) -> Vec<(&'static str, Value)> {
    let owner = focus_owner(ctx);
    let mut events = focus_events(ctx).unwrap_or_else(|| ctx.input(|i| i.events.clone()));
    if owner.app_menu {
        events.retain(|event| !app_key(event));
    }
    // focus_events also restored app presses that never reached the widgets.
    let native_press = |e: &egui::Event| activation_press(e) && !(owner.app && app_key(e));
    if keyboard
        && !typing
        && events.iter().any(native_press)
        && keyboard_click(ctx, owner.initial_focus)
    {
        events.retain(|event| !native_press(event));
    }
    scene_owner_events(
        &events,
        ctx.input(|i| i.modifiers),
        keyboard,
        text,
        typing,
        owner.app && !owner.app_menu,
    )
}

pub(crate) fn capture_scene_events(
    ctx: &egui::Context,
    keyboard: bool,
    text: bool,
    typing: bool,
) -> Vec<(&'static str, Value)> {
    let owner = focus_owner(ctx);
    // Host capture owns the remaining input regardless of earlier widget
    // output. App focus still needs its reserved keys and menu handling.
    let events = if owner.app {
        scene_events(ctx, keyboard, text, typing)
    } else {
        ctx.input(|i| owner_events(&i.events, i.modifiers, keyboard, text, typing))
    };
    // Only app focus leaves keys for menus drawn after capture.
    let capture_keys = keyboard && !owner.app_menu;
    ctx.input_mut(|input| {
        input.events.retain(|event| {
            !(capture_keys && matches!(event, egui::Event::Key { .. })
                || text && matches!(event, egui::Event::Text(_)))
        });
    });
    events
}

/// The repeats of a held key, for the keys an app names in `keyboard_repeat`.
/// Everybody else hears only the first press: a held key must not switch
/// something on and off again and again.
pub(crate) fn held_events(
    events: &[egui::Event],
    names: &Value,
    typing: bool,
) -> Vec<(&'static str, Value)> {
    let Some(names) = names.as_array().filter(|_| !typing) else {
        return Vec::new();
    };
    events
        .iter()
        .filter_map(|event| {
            let egui::Event::Key {
                key,
                pressed: true,
                repeat: true,
                modifiers,
                ..
            } = event
            else {
                return None;
            };
            let key = key_name(*key);
            names.iter().any(|name| name == key).then(|| {
                (
                    "viu.key",
                    serde_json::json!({
                        "key": key,
                        "ctrl": modifiers.ctrl || modifiers.command,
                        "alt": modifiers.alt,
                        "shift": modifiers.shift,
                        "typing": false,
                        "repeat": true,
                    }),
                )
            })
        })
        .collect()
}

/// Only the reserved keys gain unconditional delivery from the declaration.
/// Ordinary keys and text retain their existing model opt-ins.
pub(crate) fn scene_owner_events(
    events: &[egui::Event],
    modifiers: egui::Modifiers,
    keyboard: bool,
    text: bool,
    typing: bool,
    app: bool,
) -> Vec<(&'static str, Value)> {
    if app {
        owner_events_with_focus(events, modifiers, keyboard, text, typing, true)
    } else {
        owner_events(events, modifiers, keyboard, text, typing)
    }
}
#[derive(Debug)]
struct DroppedPath(std::path::PathBuf);
impl egui::DroppedFile for DroppedPath {
    fn path(&self) -> &std::path::Path {
        &self.0
    }
    fn bytes(&self) -> Result<Vec<u8>, String> {
        thumbs::cache::read_regular(&self.0, 64 * 1024 * 1024).map_err(|e| e.to_string())
    }
}
#[derive(Default)]
pub struct Input {
    pub now: Vec<egui::Event>,
    pub later: VecDeque<Vec<egui::Event>>,
    pub dropped: Vec<egui::DroppedFileHandle>,
    menu_path: VecDeque<String>,
    menu_wait_frames: u8,
    menu_depth: usize,
}
fn finite_point(x: f64, y: f64) -> Result<egui::Pos2, String> {
    let point = egui::pos2(x as f32, y as f32);
    if !point.is_finite() {
        return Err("Coordinates must fit finite native points".into());
    }
    Ok(point)
}
impl Input {
    /// Give an addressed Bus batch logical focus for this pass only. Leave
    /// unfocused native events in their own pass with their original focus.
    pub(crate) fn inject(&mut self, raw: &mut egui::RawInput) -> bool {
        if !raw.focused && !raw.events.is_empty() {
            return false;
        }
        if !self.now.is_empty() {
            raw.events.append(&mut self.now);
        } else if let Some(mut events) = self.later.pop_front() {
            raw.events.append(&mut events);
        } else {
            return false;
        }
        raw.focused = true;
        true
    }

    pub fn queue(&mut self, command: &str, a: &Value, view: &mut SceneView) -> Result<(), String> {
        if !self.now.is_empty() || !self.later.is_empty() {
            return Err("BUSY: native input gesture in progress".into());
        }
        let modifiers = egui::Modifiers {
            ctrl: a["ctrl"] == true,
            command: a["ctrl"] == true,
            shift: a["shift"] == true,
            alt: a["alt"] == true,
            ..Default::default()
        };
        let mut now = vec![egui::Event::ModifiersChanged(modifiers)];
        match command {
            "drop" => {
                let paths = a["paths"]
                    .as_array()
                    .filter(|p| !p.is_empty() && p.len() <= 1024)
                    .ok_or("expected 1..1024 paths")?;
                self.dropped = paths
                    .iter()
                    .map(|p| {
                        p.as_str()
                            .filter(|s| s.len() <= 4096 && std::path::Path::new(s).is_absolute())
                            .map(|s| {
                                std::sync::Arc::new(DroppedPath(s.into()))
                                    as egui::DroppedFileHandle
                            })
                            .ok_or("expected absolute file paths")
                    })
                    .collect::<Result<Vec<_>, _>>()?;
            }
            "clipboard" => {
                let event = match a["kind"].as_str() {
                    Some("copy") => egui::Event::Copy,
                    Some("cut") => egui::Event::Cut,
                    Some("paste") => egui::Event::Paste(
                        a["text"]
                            .as_str()
                            .filter(|s| s.len() <= 65_536)
                            .ok_or("Clipboard text limit is 65536 bytes")?
                            .into(),
                    ),
                    _ => return Err("Clipboard kind must be copy, cut or paste".into()),
                };
                now.push(event);
                let key = match a["kind"].as_str() {
                    Some("copy") => egui::Key::C,
                    Some("cut") => egui::Key::X,
                    _ => egui::Key::V,
                };
                self.later.push_back(vec![
                    egui::Event::Key {
                        key,
                        physical_key: None,
                        pressed: false,
                        repeat: false,
                        modifiers,
                    },
                    egui::Event::ModifiersChanged(egui::Modifiers::NONE),
                ]);
            }
            "ime" => {
                let text = a["text"].as_str().unwrap_or("");
                if text.len() > 65536 {
                    return Err("IME text limit is 65536 bytes".into());
                }
                let event = match a["phase"].as_str() {
                    Some("enabled") => return Ok(()),
                    Some("preedit") => egui::ImeEvent::Preedit {
                        text: text.into(),
                        active_range_chars: None,
                    },
                    Some("commit") => egui::ImeEvent::Commit(text.into()),
                    Some("disabled") => egui::ImeEvent::Preedit {
                        text: String::new(),
                        active_range_chars: None,
                    },
                    _ => {
                        return Err("IME phase must be enabled, preedit, commit or disabled".into());
                    }
                };
                now.push(egui::Event::Ime(event));
            }
            "menu.open" => {
                let targets =
                    crate::rich::menu_targets(&view.model()["values"]["menu"], "menu", a)?;
                let mut targets: VecDeque<_> = targets.into();
                let depth = targets.len();
                if view.geometry.contains_key("menu.toggle") {
                    targets.push_front("menu.toggle".into());
                }
                let first = targets.pop_front().ok_or("menu path is empty")?;
                if view.geometry.contains_key(&first) {
                    self.queue("click", &serde_json::json!({"id":first}), view)?;
                } else {
                    targets.push_front(first);
                }
                self.menu_path = targets;
                self.menu_wait_frames = 0;
                self.menu_depth = depth;
                return Ok(());
            }
            "focus" => {
                if let Some(selection) = a.get("selection") {
                    view.request_focus_value(
                        &serde_json::json!({"id":a["id"],"selection":selection}),
                    )?;
                } else {
                    view.request_focus(a["id"].as_str().ok_or("id required")?)?;
                }
            }
            "key" => {
                let key = a["key"]
                    .as_str()
                    .and_then(toolkit::drive::key_name)
                    .ok_or_else(|| format!("unknown key {:?}", a["key"]))?;
                for pressed in [true, false] {
                    now.push(egui::Event::Key {
                        key,
                        physical_key: None,
                        pressed,
                        repeat: false,
                        modifiers,
                    });
                }
            }
            "type" | "text" => {
                let text = a["text"]
                    .as_str()
                    .filter(|s| s.len() <= 65_536)
                    .ok_or("Text limit is 65536 bytes")?;
                now.push(egui::Event::Text(text.into()));
            }
            "click" | "hover" | "scroll" | "drag" | "pointer" => {
                let position = |id: &str| {
                    view.geometry
                        .get(id)
                        .filter(|r| r.is_positive())
                        .map(|r| r.center())
                        .ok_or_else(|| format!("Target is not visible: {id}"))
                };
                // The drive contract calls a scene id `key`; `id` is the older
                // spelling of the same target on this surface.
                let start = match (a["id"].as_str(), a["key"].as_str()) {
                    (Some(_), Some(_)) => return Err("Pass id or key, not both".into()),
                    (Some(id), None) | (None, Some(id)) => position(id)?,
                    (None, None) => {
                        let x = a["x"].as_f64().ok_or("id, key or x/y required")?;
                        let y = a["y"].as_f64().ok_or("id, key or x/y required")?;
                        finite_point(x, y)?
                    }
                };
                now.push(egui::Event::PointerMoved(start));
                let button = match a["button"].as_str().unwrap_or("left") {
                    "left" => egui::PointerButton::Primary,
                    "right" => egui::PointerButton::Secondary,
                    _ => return Err("Unknown pointer button".into()),
                };
                if command == "scroll" {
                    let delta = a["delta"]
                        .as_f64()
                        .filter(|v| v.is_finite() && v.abs() <= 100_000.0)
                        .ok_or("finite delta required")?;
                    now.push(egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0.0, delta as f32),
                        modifiers,
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Unknown,
                    });
                } else if command == "drag" {
                    let end = if let Some(id) = a["to"].as_str() {
                        position(id)?
                    } else {
                        finite_point(
                            a["to_x"].as_f64().ok_or("to or to_x/to_y required")?,
                            a["to_y"].as_f64().ok_or("to_y required")?,
                        )?
                    };
                    now.push(egui::Event::PointerButton {
                        pos: start,
                        button,
                        pressed: true,
                        modifiers,
                    });
                    self.later
                        .push_back(vec![egui::Event::PointerMoved(start.lerp(end, 0.5))]);
                    self.later.push_back(vec![egui::Event::PointerMoved(end)]);
                    self.later.push_back(vec![
                        egui::Event::PointerMoved(end),
                        egui::Event::PointerButton {
                            pos: end,
                            button,
                            pressed: false,
                            modifiers,
                        },
                    ]);
                } else if command == "click" {
                    now.push(egui::Event::PointerButton {
                        pos: start,
                        button,
                        pressed: true,
                        modifiers,
                    });
                    self.later.push_back(vec![egui::Event::PointerButton {
                        pos: start,
                        button,
                        pressed: false,
                        modifiers,
                    }]);
                    if a["double"] == true {
                        self.later.push_back(vec![egui::Event::PointerButton {
                            pos: start,
                            button,
                            pressed: true,
                            modifiers,
                        }]);
                        self.later.push_back(vec![egui::Event::PointerButton {
                            pos: start,
                            button,
                            pressed: false,
                            modifiers,
                        }]);
                    }
                } else if command == "pointer" {
                    let pressed = a["pressed"].as_bool().ok_or("pressed flag required")?;
                    now.push(egui::Event::PointerButton {
                        pos: start,
                        button,
                        pressed,
                        modifiers,
                    });
                }
            }
            _ => return Err("Unknown native input command".into()),
        }
        self.now = now;
        Ok(())
    }
    /// Resolve each submenu against the geometry drawn after the preceding
    /// native click. No command intent is synthesised by this driver.
    pub fn advance_menu(&mut self, view: &mut SceneView) -> Option<Result<(), String>> {
        if !self.now.is_empty() || !self.later.is_empty() {
            return None;
        }
        let Some(target) = self.menu_path.front().cloned() else {
            if self.menu_depth == 0 {
                return None;
            }
            let snapshot =
                crate::rich::menu_snapshot(&view.model()["values"]["menu"], "menu", &view.geometry);
            if snapshot["path"]
                .as_array()
                .is_some_and(|path| path.len() == self.menu_depth)
            {
                self.menu_depth = 0;
                return None;
            }
            self.menu_wait_frames += 1;
            if self.menu_wait_frames <= 3 {
                return Some(Ok(()));
            }
            self.menu_depth = 0;
            return Some(Err(
                "Native menu did not produce visible popup geometry".into()
            ));
        };
        if !view.geometry.contains_key(&target) && self.menu_wait_frames < 3 {
            self.menu_wait_frames += 1;
            return Some(Ok(()));
        }
        self.menu_wait_frames = 0;
        self.menu_path.pop_front();
        let result = self.queue("click", &serde_json::json!({"id":target}), view);
        if result.is_err() {
            self.menu_path.clear();
            self.menu_depth = 0;
        }
        Some(result)
    }
}

/// Stable key spelling at the native-to-Mix event boundary.
pub fn key_name(key: egui::Key) -> &'static str {
    match key {
        egui::Key::ArrowDown => "ArrowDown",
        egui::Key::ArrowUp => "ArrowUp",
        egui::Key::ArrowLeft => "ArrowLeft",
        egui::Key::ArrowRight => "ArrowRight",
        _ => key.name(),
    }
}

/// Opt-in owner events preserve native key/text order. Text has its own
/// channel because not every printable character has an egui Key variant.
pub(crate) fn owner_events(
    events: &[egui::Event],
    modifiers: egui::Modifiers,
    keyboard: bool,
    text: bool,
    typing: bool,
) -> Vec<(&'static str, Value)> {
    owner_events_with_focus(events, modifiers, keyboard, text, typing, false)
}

fn owner_events_with_focus(
    events: &[egui::Event],
    mut modifiers: egui::Modifiers,
    keyboard: bool,
    text: bool,
    typing: bool,
    app: bool,
) -> Vec<(&'static str, Value)> {
    let mut out = Vec::new();
    for event in events {
        match event {
            egui::Event::ModifiersChanged(value) => modifiers = *value,
            egui::Event::Key {
                key,
                pressed: true,
                repeat: false,
                modifiers: value,
                ..
            } => {
                modifiers = *value;
                if keyboard || app && app_key(event) {
                    out.push(("viu.key", serde_json::json!({"key":key_name(*key),"ctrl":modifiers.ctrl||modifiers.command,"alt":modifiers.alt,"shift":modifiers.shift,"typing":typing})));
                }
            }
            egui::Event::Text(value) if text => {
                out.push(("viu.text", serde_json::json!({"text":value,"ctrl":modifiers.ctrl||modifiers.command,"alt":modifiers.alt,"shift":modifiers.shift,"typing":typing})));
            }
            _ => {}
        }
    }
    out
}

/// Application-authored shortcuts use native key consumption before widgets.
/// Whether `binding` runs now: its chord is taken even when a held key's
/// repeat does not run it ([`crate::shortcuts::runs`]).
pub(crate) fn consume_chord(ctx: &egui::Context, binding: &serde_json::Value) -> bool {
    binding["chord"]
        .as_str()
        .and_then(toolkit::keymap::parse_chord)
        .is_some_and(|chord| {
            ctx.input_mut(|i| {
                let run = crate::shortcuts::runs(binding, i, &chord);
                i.consume_key(chord.modifiers, chord.logical_key) && run
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn key_event(key: egui::Key, pressed: bool, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn a_held_key_repeats_only_where_the_app_names_it() {
        let press = |key, repeat| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat,
            modifiers: egui::Modifiers::NONE,
        };
        let events = [
            press(egui::Key::Period, false),
            press(egui::Key::Period, true),
            press(egui::Key::Space, true),
        ];
        let names = serde_json::json!(["Comma", "Period"]);
        let held = held_events(&events, &names, false);
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].0, "viu.key");
        assert_eq!(held[0].1["key"], "Period");
        assert_eq!(held[0].1["repeat"], true);
        // The way every key goes gives the first press alone.
        let once = owner_events(&events, egui::Modifiers::NONE, true, false, false);
        assert_eq!(once.len(), 1);
        assert_eq!(once[0].1["key"], "Period");
        assert!(held_events(&events, &names, true).is_empty());
        assert!(held_events(&events, &Value::Null, false).is_empty());
    }

    #[test]
    fn capture_leaves_no_repeat_of_a_held_key() {
        let ctx = egui::Context::default();
        key_focus(&ctx, false);
        let names = serde_json::json!(["Period"]);
        let press = egui::Event::Key {
            key: egui::Key::Period,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        // egui marks the second press of a key that is still down.
        for (capture, want) in [(false, 0), (false, 1), (true, 0)] {
            let input = egui::RawInput {
                events: vec![press.clone()],
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                if capture {
                    let taken = capture_scene_events(ui.ctx(), true, false, false);
                    assert!(taken.is_empty(), "{taken:?}");
                }
                let held = ui.input(|i| held_events(&i.events, &names, false));
                assert_eq!(held.len(), want, "capture {capture}");
            })
            .drop_without_applying_deltas();
        }
    }

    fn button_focused_between_passes() -> (egui::Context, egui::Pos2) {
        let ctx = egui::Context::default();
        key_focus(&ctx, false);
        let mut button = None;
        ctx.run_ui(Default::default(), |ui| {
            let r = ui.button("Open");
            button = Some((r.id, r.rect.center()));
            assert!(scene_events(ui.ctx(), true, false, false).is_empty());
        })
        .drop_without_applying_deltas();
        let (id, pos) = button.unwrap();
        ctx.memory_mut(|m| m.request_focus(id));
        (ctx, pos)
    }

    #[test]
    fn host_activation_after_focus_granted_between_passes() {
        let (ctx, _) = button_focused_between_passes();
        let input = egui::RawInput {
            events: vec![key_event(egui::Key::Enter, true, egui::Modifiers::NONE)],
            ..Default::default()
        };
        let mut clicks = 0;
        let mut passes = 0;
        ctx.run_ui(input, |ui| {
            passes += 1;
            let opener = ui.button("Open");
            let passive = egui::Sense::focusable_noninteractive();
            let next = ui.allocate_response(egui::vec2(20., 20.), passive);
            if opener.clicked() {
                clicks += 1;
                next.request_focus();
                assert!(next.has_focus());
                ui.ctx().request_discard("redraw after focus transfer");
            }
            let sent = scene_events(ui.ctx(), true, false, false);
            assert!(sent.is_empty(), "{sent:?}");
        })
        .drop_without_applying_deltas();
        assert_eq!(clicks, 1);
        assert_eq!(passes, 2);
    }

    #[test]
    fn host_activation_redraw_forgets_focus_even_if_delivery_was_skipped() {
        let (ctx, _) = button_focused_between_passes();
        let input = egui::RawInput {
            events: vec![key_event(egui::Key::Space, true, egui::Modifiers::NONE)],
            ..Default::default()
        };
        let mut redrawn = false;
        ctx.run_ui(input, |ui| {
            let button = ui.button("Open");
            if ui.current_pass_index() == 0 {
                assert!(button.clicked());
                button.surrender_focus();
                ui.request_discard("skip scene delivery");
                return;
            }
            redrawn = true;
            assert_ne!(focus_owner(ui.ctx()).initial_focus, Some(button.id));
            assert!(scene_events(ui.ctx(), true, false, false).is_empty());
        })
        .drop_without_applying_deltas();
        assert!(redrawn);
    }

    #[test]
    fn host_activation_capture_keeps_enter_even_after_a_reported_click() {
        let (ctx, _) = button_focused_between_passes();
        let input = egui::RawInput {
            events: vec![key_event(egui::Key::Enter, true, egui::Modifiers::NONE)],
            ..Default::default()
        };
        ctx.run_ui(input, |ui| {
            assert!(ui.button("Open").clicked());
            let sent = capture_scene_events(ui.ctx(), true, false, false);
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].0, "viu.key");
            assert_eq!(sent[0].1["key"], "Enter");
            assert!(!ui.input(|i| i.key_pressed(egui::Key::Enter)));
        })
        .drop_without_applying_deltas();
    }

    #[test]
    fn host_activation_primary_click_in_same_batch_preserves_enter() {
        let (ctx, pos) = button_focused_between_passes();
        let pointer = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let input = egui::RawInput {
            events: vec![
                egui::Event::PointerMoved(pos),
                pointer(true),
                pointer(false),
                key_event(egui::Key::Enter, true, egui::Modifiers::NONE),
                key_event(egui::Key::Enter, false, egui::Modifiers::NONE),
            ],
            ..Default::default()
        };
        ctx.run_ui(input, |ui| {
            let button = ui.button("Open");
            assert!(button.has_focus() && button.clicked_by(egui::PointerButton::Primary));
            let sent = scene_events(ui.ctx(), true, false, false);
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].1["key"], "Enter");
        })
        .drop_without_applying_deltas();
    }

    #[test]
    fn host_activation_of_a_scene_row_acts_once_and_keeps_the_key() {
        for (key, list) in [
            (egui::Key::Enter, false),
            (egui::Key::Space, false),
            (egui::Key::Enter, true),
            (egui::Key::Space, true),
        ] {
            let ctx = egui::Context::default();
            toolkit::install(&ctx, &toolkit::Theme::embedded());
            key_focus(&ctx, false);
            let nodes = if list {
                "root:{widget:\"list\",on_click:\"test.open\",row:\"row\",row_height:24,rows:[{id:\"one\",cells:[\"Ced\"]}]},row:{widget:\"row\",children:[\"name\"]},name:{widget:\"text\",text:\"{cells[0]}\"}"
            } else {
                "root:{widget:\"row\",on_click:\"test.open\",children:[\"name\"]},name:{widget:\"text\",text:\"Open\"}"
            };
            let mut view = SceneView::new(&format!(
                "---\nscene: 1\nname: row-key\ncitizen: test\n---\n```mix\n{{{nodes}}}\n```\n"
            ))
            .unwrap();
            let mut press = |key: Option<egui::Key>| {
                let mut acted = Vec::new();
                let mut sent = Vec::new();
                let input = egui::RawInput {
                    events: key
                        .map(|key| key_event(key, true, egui::Modifiers::NONE))
                        .into_iter()
                        .collect(),
                    ..Default::default()
                };
                ctx.run_ui(input, |ui| {
                    acted = view.show(ui);
                    sent = scene_events(ui.ctx(), true, false, false);
                })
                .drop_without_applying_deltas();
                (acted, sent)
            };
            press(None);
            press(Some(egui::Key::Tab));
            press(None);
            assert!(ctx.memory(|m| m.focused()).is_some(), "list {list}");
            let (acted, sent) = press(Some(key));
            assert_eq!(acted.len(), 1, "{key:?}, list {list}");
            assert_eq!(acted[0].command, "test.open");
            assert!(sent.is_empty(), "{key:?}, list {list}: {sent:?}");
        }
    }

    #[test]
    fn host_activation_distinguishes_actions_from_numeric_controls() {
        for key in [egui::Key::Enter, egui::Key::Space] {
            let check = |acts: bool, draw: &mut dyn FnMut(&mut egui::Ui) -> egui::Response| {
                let ctx = egui::Context::default();
                toolkit::install(&ctx, &toolkit::Theme::embedded());
                key_focus(&ctx, false);
                ctx.run_ui(Default::default(), |ui| draw(ui).request_focus())
                    .drop_without_applying_deltas();
                let input = egui::RawInput {
                    events: vec![key_event(key, true, egui::Modifiers::NONE)],
                    ..Default::default()
                };
                ctx.run_ui(input, |ui| {
                    let response = draw(ui);
                    let sent = scene_events(ui.ctx(), true, false, false);
                    if acts {
                        assert!(response.clicked());
                        assert!(sent.is_empty(), "{sent:?}");
                    } else {
                        assert!(!response.changed());
                        assert_eq!(sent.len(), 1, "{key:?} on {response:?}");
                        assert_eq!(sent[0].0, "viu.key");
                        assert_eq!(sent[0].1["key"], key_name(key));
                    }
                })
                .drop_without_applying_deltas();
            };
            check(true, &mut |ui| ui.button("Open"));
            check(true, &mut |ui| ui.checkbox(&mut false, "Show"));
            check(true, &mut |ui| ui.radio(false, "Choice"));
            check(true, &mut |ui| ui.selectable_label(false, "Row"));
            check(true, &mut |ui| ui.link("Details"));
            let mut value = 50.;
            check(false, &mut |ui| {
                ui.add(toolkit::slider::Slider::new(&mut value, 0.0..=100.0))
            });
            // Tab itself opens DragValue's editor. Check before the press
            // and on the following frame so a newly opened editor is visible.
            let ctx = egui::Context::default();
            key_focus(&ctx, false);
            for press in [Some(egui::Key::Tab), Some(key), None] {
                let input = egui::RawInput {
                    events: press
                        .map(|k| key_event(k, true, egui::Modifiers::NONE))
                        .into_iter()
                        .collect(),
                    ..Default::default()
                };
                ctx.run_ui(input, |ui| {
                    let response = ui.add(egui::DragValue::new(&mut value));
                    assert!(!response.changed());
                    let editing = press == Some(egui::Key::Tab) || key == egui::Key::Space;
                    assert_eq!(response.has_focus(), editing);
                    if editing {
                        assert!(egui::TextEdit::load_state(ui.ctx(), response.id).is_some());
                    }
                    let sent = scene_events(ui.ctx(), true, false, false);
                    if press == Some(key) {
                        assert_eq!(sent.len(), 1);
                        assert_eq!(sent[0].0, "viu.key");
                        assert_eq!(sent[0].1["key"], key_name(key));
                    }
                })
                .drop_without_applying_deltas();
            }
            assert_eq!(value, 50.);
        }
    }

    #[test]
    fn host_activation_tab_and_enter_can_pass_focus_on() {
        let ctx = egui::Context::default();
        key_focus(&ctx, false);
        let input = egui::RawInput {
            events: vec![
                key_event(egui::Key::Tab, true, egui::Modifiers::NONE),
                key_event(egui::Key::Enter, true, egui::Modifiers::NONE),
            ],
            ..Default::default()
        };
        ctx.run_ui(input, |ui| {
            assert!(ui.button("Open").clicked());
            let passive = egui::Sense::focusable_noninteractive();
            ui.allocate_response(egui::vec2(20., 20.), passive)
                .request_focus();
            let sent = scene_events(ui.ctx(), true, false, false);
            assert_eq!(sent.len(), 1, "{sent:?}");
            assert_eq!(sent[0].0, "viu.key");
            assert_eq!(sent[0].1["key"], "Tab");
        })
        .drop_without_applying_deltas();
    }

    #[test]
    fn host_activation_includes_modified_enter() {
        for (app, modifiers) in [
            (false, egui::Modifiers::CTRL),
            (false, egui::Modifiers::ALT),
            (true, egui::Modifiers::CTRL),
        ] {
            let (ctx, _) = button_focused_between_passes();
            key_focus(&ctx, app);
            let input = egui::RawInput {
                events: vec![key_event(egui::Key::Enter, true, modifiers)],
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                assert!(ui.button("Open").clicked());
                assert!(scene_events(ui.ctx(), true, false, false).is_empty());
            })
            .drop_without_applying_deltas();
        }
    }

    #[test]
    fn app_focus_keeps_reserved_space_when_ctrl_enter_clicks_a_button() {
        let (ctx, _) = button_focused_between_passes();
        key_focus(&ctx, true);
        let input = egui::RawInput {
            events: vec![
                key_event(egui::Key::Space, true, egui::Modifiers::NONE),
                key_event(egui::Key::Enter, true, egui::Modifiers::CTRL),
            ],
            ..Default::default()
        };
        ctx.run_ui(input, |ui| {
            assert!(ui.button("Open").clicked());
            let sent = scene_events(ui.ctx(), true, false, false);
            assert_eq!(sent.len(), 1, "{sent:?}");
            assert_eq!(sent[0].0, "viu.key");
            assert_eq!(sent[0].1["key"], "Space");
        })
        .drop_without_applying_deltas();
    }

    #[test]
    fn a_key_belongs_to_the_control_that_used_it_in_this_pass() {
        let ctx = egui::Context::default();
        key_focus(&ctx, false);
        // `drawn` is false when the opener has gone and something else is clicked.
        let pass = |events: Vec<egui::Event>, focus: bool, drawn: bool| {
            let (mut clicks, mut sent) = (0, Vec::new());
            ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    let opener = drawn.then(|| ui.button("Open"));
                    if opener.is_none() {
                        let other = egui::WidgetInfo::new(egui::Role::Button);
                        let clicked = egui::output::OutputEvent::Clicked(other);
                        ui.ctx().output_mut(|o| o.events.push(clicked));
                    }
                    // Hand focus to a passive target or a clickable canvas.
                    let canvas = ui.interact(
                        egui::Rect::from_min_size(egui::pos2(0.0, 100.0), egui::vec2(50.0, 50.0)),
                        egui::Id::unique("canvas"),
                        if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            egui::Sense::focusable_noninteractive()
                        } else {
                            egui::Sense::click()
                        },
                    );
                    if let Some(opener) = opener {
                        if focus {
                            opener.request_focus();
                        }
                        if opener.clicked() {
                            clicks += 1;
                            canvas.request_focus();
                        }
                    }
                    sent.extend(scene_events(ui.ctx(), true, false, false));
                },
            )
            .drop_without_applying_deltas();
            (clicks, sent)
        };
        let press = |key| vec![key_event(key, true, egui::Modifiers::NONE)];
        // Without a release, egui marks the next press as a repeat.
        let release = |key| vec![key_event(key, false, egui::Modifiers::NONE)];
        for key in [egui::Key::Enter, egui::Key::Space] {
            pass(vec![], true, true);
            pass(vec![], false, true);
            let (clicks, sent) = pass(press(key), false, true);
            assert_eq!(clicks, 1);
            assert!(sent.is_empty(), "the opener used {key:?}: {sent:?}");
            pass(release(key), false, true);
            let (clicks, sent) = pass(press(key), false, true);
            assert_eq!(clicks, 0);
            assert_eq!(sent.len(), 1, "the canvas leaves {key:?} to the app");
            pass(release(key), true, true);
            pass(vec![], false, true);
            let (clicks, sent) = pass(press(key), false, false);
            assert_eq!(clicks, 0);
            assert_eq!(sent.len(), 1, "the opener has gone: {key:?}");
            pass(release(key), false, true);
        }
    }

    fn menu_frame(
        ctx: &egui::Context,
        events: Vec<egui::Event>,
        capture: bool,
    ) -> Vec<(&'static str, Value)> {
        let mut delivered = Vec::new();
        ctx.run_ui(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |ui| {
                if capture {
                    delivered.extend(capture_scene_events(ui.ctx(), true, true, false));
                }
                toolkit::titlebar::show_with(
                    ui,
                    "Focus",
                    None,
                    &toolkit::action::Registry::new(),
                    &(),
                    &toolkit::Strings::new(""),
                    &mut [],
                );
                if !capture {
                    delivered.extend(scene_events(ui.ctx(), true, true, false));
                }
            },
        )
        .drop_without_applying_deltas();
        delivered
    }

    fn menu_context() -> egui::Context {
        let ctx = egui::Context::default();
        toolkit::install(
            &ctx,
            &toolkit::Theme::embedded()
                .framed(design::Decorations::Client, design::CaptionSide::Right),
        );
        toolkit::drive::install(&ctx, "focus");
        key_focus(&ctx, true);
        menu_frame(&ctx, vec![], false);
        ctx
    }

    #[test]
    fn host_activation_alt_space_opens_window_menu_or_clicks_button() {
        for (app, available) in [(false, true), (false, false), (true, true), (true, false)] {
            let ctx = if available {
                menu_context()
            } else {
                egui::Context::default()
            };
            key_focus(&ctx, app);
            ctx.run_ui(Default::default(), |ui| ui.button("Open").request_focus())
                .drop_without_applying_deltas();
            let input = egui::RawInput {
                events: vec![key_event(egui::Key::Space, true, egui::Modifiers::ALT)],
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                assert_eq!(ui.button("Open").clicked(), !available);
                assert!(scene_events(ui.ctx(), true, false, false).is_empty());
            })
            .drop_without_applying_deltas();
            assert_eq!(
                toolkit::titlebar::window_menu_open(&ctx, ctx.viewport_id()),
                available
            );
            if available {
                // The native window menu handles input before scene capture.
                for (key, modifiers) in [
                    (egui::Key::Enter, egui::Modifiers::CTRL),
                    (egui::Key::ArrowDown, egui::Modifiers::NONE),
                    (egui::Key::Enter, egui::Modifiers::NONE),
                ] {
                    assert!(toolkit::titlebar::window_menu_open(&ctx, ctx.viewport_id()));
                    let press = key_event(key, true, modifiers);
                    let release = key_event(key, false, modifiers);
                    assert!(menu_frame(&ctx, vec![press, release], !app).is_empty());
                }
                assert!(!toolkit::titlebar::window_menu_open(
                    &ctx,
                    ctx.viewport_id()
                ));
            }
        }
    }

    #[test]
    fn host_activation_focused_menu_row_acts_once() {
        use toolkit::menu::{self, Entry, Menu, Row};
        let menus = [Menu {
            title: "File".into(),
            entries: vec![Entry::Row(Row::command("open", "Open", None, true))],
        }];
        for (app, modifiers) in [
            (false, egui::Modifiers::NONE),
            (false, egui::Modifiers::CTRL),
            (true, egui::Modifiers::CTRL),
        ] {
            let ctx = egui::Context::default();
            toolkit::install(&ctx, &toolkit::Theme::embedded());
            key_focus(&ctx, app);
            let frame = |events| {
                let mut picks = Vec::new();
                let mut sent = Vec::new();
                let input = egui::RawInput {
                    events,
                    ..Default::default()
                };
                ctx.run_ui(input, |ui| {
                    picks.extend(menu::bar(ui, &menus));
                    sent.extend(scene_events(ui.ctx(), true, false, false));
                })
                .drop_without_applying_deltas();
                (picks, sent)
            };
            frame(vec![]);
            menu::open_path(&ctx, &["File".into(), "Open".into()]).unwrap();
            frame(vec![]);
            // toolkit::menu::show_level and level_rows use level and row indices.
            let row = egui::Id::unique((ctx.viewport_id(), "toolkit.menu"))
                .with(0usize)
                .with(0usize);
            assert!(ctx.viewport(|v| v.prev_pass.widgets.get(row).is_some()));
            ctx.memory_mut(|m| m.request_focus(row));
            assert!(menu::is_open(&ctx));
            let (picks, sent) = frame(vec![key_event(egui::Key::Enter, true, modifiers)]);
            assert_eq!(picks, ["open"]);
            assert!(sent.is_empty(), "{sent:?}");
        }
    }

    #[test]
    fn app_focus_menus_exclusively_own_real_and_driven_keys_including_capture() {
        for capture in [false, true] {
            for drive in [false, true] {
                for window_menu in [false, true] {
                    for (name, modifiers) in [
                        ("Tab", egui::Modifiers::NONE),
                        ("Tab", egui::Modifiers::SHIFT),
                        ("Space", egui::Modifiers::NONE),
                        ("Enter", egui::Modifiers::SHIFT),
                    ] {
                        let ctx = menu_context();
                        if window_menu {
                            assert!(
                                menu_frame(
                                    &ctx,
                                    vec![key_event(egui::Key::Space, true, egui::Modifiers::ALT,)],
                                    capture
                                )
                                .is_empty()
                            );
                            assert!(toolkit::titlebar::window_menu_open(&ctx, ctx.viewport_id()));
                        } else {
                            toolkit::menu::toggle(&ctx);
                            assert!(toolkit::menu::is_open(&ctx));
                        }
                        if drive {
                            assert!(toolkit::drive::request(&ctx, 1, "ui.key", &json!({
                                "key": name, "modifiers": if modifiers.shift { vec!["shift"] } else { vec![] },
                            })).is_none());
                            for _ in 0..8 {
                                assert!(menu_frame(&ctx, vec![], capture).is_empty());
                                let _ = toolkit::drive::logic(&ctx);
                            }
                        } else {
                            assert!(
                                menu_frame(
                                    &ctx,
                                    vec![key_event(
                                        toolkit::drive::key_name(name).unwrap(),
                                        true,
                                        modifiers,
                                    )],
                                    capture
                                )
                                .is_empty()
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn native_menu_press_then_app_release_clears_key_down() {
        for key in [egui::Key::Enter, egui::Key::Space] {
            let ctx = menu_context();
            menu_frame(
                &ctx,
                vec![key_event(egui::Key::Space, true, egui::Modifiers::ALT)],
                false,
            );
            menu_frame(
                &ctx,
                vec![key_event(egui::Key::Space, false, egui::Modifiers::ALT)],
                false,
            );
            menu_frame(
                &ctx,
                vec![key_event(egui::Key::ArrowDown, true, egui::Modifiers::NONE)],
                false,
            );
            assert!(
                menu_frame(
                    &ctx,
                    vec![key_event(key, true, egui::Modifiers::NONE)],
                    false
                )
                .is_empty()
            );
            assert!(!toolkit::titlebar::window_menu_open(
                &ctx,
                ctx.viewport_id()
            ));
            assert!(ctx.input(|i| i.key_down(key)));
            assert!(
                menu_frame(
                    &ctx,
                    vec![key_event(key, false, egui::Modifiers::NONE)],
                    false
                )
                .is_empty()
            );
            assert!(!ctx.input(|i| i.key_down(key)));
        }
    }

    #[test]
    fn focus_snapshot_belongs_to_its_batch_and_never_replays_after_early_return() {
        let ctx = egui::Context::default();
        key_focus(&ctx, true);
        let space = key_event(egui::Key::Space, true, egui::Modifiers::NONE);
        ctx.run_ui(
            egui::RawInput {
                events: vec![space.clone()],
                ..Default::default()
            },
            |ui| {
                // A scene can change after the raw hook. Finish the batch using
                // the owner that filtered it, rather than dropping its keys.
                key_focus(ui.ctx(), false);
                assert!(frame_app_focus(ui.ctx()));
                let events = scene_events(ui.ctx(), false, false, false);
                assert_eq!(events.len(), 1);
                assert_eq!(events[0].1["key"], "Space");
            },
        )
        .drop_without_applying_deltas();
        key_focus(&ctx, true);
        ctx.run_ui(
            egui::RawInput {
                events: vec![space.clone()],
                ..Default::default()
            },
            |_| {
                // Deliberately leave the snapshot unread, as on an error surface.
            },
        )
        .drop_without_applying_deltas();
        key_focus(&ctx, false);
        ctx.run_ui(
            egui::RawInput {
                events: vec![space],
                ..Default::default()
            },
            |ui| {
                assert!(!frame_app_focus(ui.ctx()));
                assert!(focus_events(ui.ctx()).is_none());
                assert!(ui.input(|i| i.key_pressed(egui::Key::Space)));
                assert_eq!(scene_events(ui.ctx(), true, false, false).len(), 1);
            },
        )
        .drop_without_applying_deltas();
        // Reinstallation is idempotent, including after frames without a view.
        key_focus(&ctx, true);
        key_focus(&ctx, true);
        ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(scene_events(ui.ctx(), true, true, false).is_empty());
        })
        .drop_without_applying_deltas();
        ctx.run_ui(
            egui::RawInput {
                events: vec![key_event(egui::Key::Tab, true, egui::Modifiers::NONE)],
                ..Default::default()
            },
            |ui| {
                assert!(!ui.input(|i| i.key_pressed(egui::Key::Tab)));
                assert_eq!(scene_events(ui.ctx(), false, false, false).len(), 1);
            },
        )
        .drop_without_applying_deltas();
    }

    #[test]
    fn focus_merge_preserves_post_hook_text_and_native_ime_behaviour() {
        struct TextPlugin;
        impl egui::Plugin for TextPlugin {
            fn debug_name(&self) -> &'static str {
                "test text"
            }
            fn on_begin_pass(&mut self, ui: &mut egui::Ui) {
                ui.input_mut(|i| i.events.push(egui::Event::Text("追加".into())));
            }
        }
        let mut results = Vec::new();
        for app in [false, true] {
            let ctx = egui::Context::default();
            key_focus(&ctx, app);
            ctx.add_plugin(TextPlugin);
            ctx.run_ui(
                egui::RawInput {
                    events: vec![egui::Event::Ime(egui::ImeEvent::Commit("中文".into()))],
                    ..Default::default()
                },
                |ui| {
                    results.push(scene_events(ui.ctx(), false, true, false));
                },
            )
            .drop_without_applying_deltas();
        }
        assert_eq!(results[0], results[1]);
        assert_eq!(results[1].len(), 1);
        assert_eq!(results[1][0].1["text"], "追加");
    }

    #[test]
    fn app_focus_preserves_other_opt_ins_and_consumed_text_count() {
        let ctx = egui::Context::default();
        key_focus(&ctx, true);
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let mut child = egui::RawInput {
            viewport_id: egui::ViewportId::from_hash_of("host-child"),
            events: vec![key(egui::Key::Tab)],
            ..Default::default()
        };
        egui::Plugin::input_hook(&mut AppKeyFocus, &ctx, &mut child);
        assert_eq!(
            child.events.len(),
            1,
            "root policy leaked into a host child"
        );
        let events = vec![
            egui::Event::Text("a".into()),
            egui::Event::Text("a".into()),
            key(egui::Key::Tab),
            key(egui::Key::Num7),
        ];
        ctx.run_ui(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |ui| {
                ui.input_mut(|i| {
                    i.events.remove(0);
                });
                let events = focus_events(ui.ctx()).unwrap();
                let delivered =
                    scene_owner_events(&events, egui::Modifiers::NONE, false, true, false, true);
                assert_eq!(delivered.len(), 2);
                assert_eq!(delivered[0].0, "viu.text");
                assert_eq!(delivered[1].1["key"], "Tab");
                assert!(
                    scene_owner_events(&events, egui::Modifiers::NONE, false, false, false, false)
                        .is_empty()
                );
            },
        )
        .drop_without_applying_deltas();
    }

    #[test]
    fn app_focus_real_and_drive_have_identical_order_without_host_activation() {
        fn sequence(drive: bool) -> Vec<(&'static str, Value)> {
            let ctx = egui::Context::default();
            toolkit::drive::install(&ctx, "focus");
            key_focus(&ctx, true);
            let mut out = Vec::new();
            let widget = egui::Id::unique("host-widget");
            let mut pass = |events| {
                ctx.run_ui(
                    egui::RawInput {
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        assert!(
                            !ui.interact(
                                egui::Rect::from_min_size(
                                    egui::pos2(0., 80.),
                                    egui::vec2(80., 30.)
                                ),
                                widget,
                                egui::Sense::click()
                            )
                            .clicked()
                        );
                        if let Some(events) = focus_events(ui.ctx()) {
                            out.extend(owner_events(
                                &events,
                                egui::Modifiers::NONE,
                                true,
                                true,
                                false,
                            ));
                        }
                    },
                )
                .drop_without_applying_deltas();
            };
            pass(vec![]);
            for (n, (name, shift)) in [
                ("Tab", false),
                ("Tab", false),
                ("Tab", true),
                ("Space", false),
                ("Enter", true),
            ]
            .into_iter()
            .enumerate()
            {
                if drive {
                    assert!(
                        toolkit::drive::request(
                            &ctx,
                            n as u64 + 1,
                            "ui.key",
                            &json!({"key":name,"modifiers":if shift {vec!["shift"]} else {vec![]}})
                        )
                        .is_none()
                    );
                    for _ in 0..8 {
                        pass(vec![]);
                        let _ = toolkit::drive::logic(&ctx);
                    }
                } else {
                    pass(vec![egui::Event::Key {
                        key: toolkit::drive::key_name(name).unwrap(),
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: if shift {
                            egui::Modifiers::SHIFT
                        } else {
                            egui::Modifiers::NONE
                        },
                    }]);
                }
                assert_eq!(ctx.memory(|m| m.focused()), None);
            }
            out
        }
        let real = sequence(false);
        assert_eq!(
            real.iter()
                .map(|e| e.1["key"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["Tab", "Tab", "Tab", "Space", "Enter"]
        );
        assert_eq!(real, sequence(true));
    }
    #[test]
    fn owner_text_is_opt_in_and_keeps_native_order_and_modifiers() {
        let events = vec![
            egui::Event::Key {
                key: egui::Key::Num7,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::Text("7".into()),
            egui::Event::Text("*".into()),
            egui::Event::Key {
                key: egui::Key::Num2,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::Text("2".into()),
            egui::Event::ModifiersChanged(egui::Modifiers::SHIFT),
            egui::Event::Text("%".into()),
        ];
        assert!(owner_events(&events, egui::Modifiers::NONE, false, false, false).is_empty());
        let keys = owner_events(&events, egui::Modifiers::NONE, true, false, false);
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].0, "viu.key");
        let texts = owner_events(&events, egui::Modifiers::NONE, false, true, true);
        assert_eq!(texts.len(), 4);
        assert!(
            texts
                .iter()
                .all(|e| e.0 == "viu.text" && e.1["typing"] == true)
        );
        let both = owner_events(&events, egui::Modifiers::NONE, true, true, false);
        assert_eq!(
            both.iter().map(|e| e.0).collect::<Vec<_>>(),
            vec![
                "viu.key", "viu.text", "viu.text", "viu.key", "viu.text", "viu.text"
            ]
        );
        assert_eq!(both[2].1["text"], "*");
        assert_eq!(both[2].1["shift"], false);
        assert_eq!(both[3].1["key"], "2");
        assert_eq!(both[5].1["shift"], true);
    }
    #[test]
    fn injected_keys_pass_through_without_app_policy_filtering() {
        let mut view = SceneView::new(
            "---
scene: 1
name: input
citizen: input
---
```mix
{root:{widget:\"text\",text:\"Input\"}}
```
",
        )
        .unwrap();
        for args in [
            json!({"key":"F1"}),
            json!({"key":"F12","ctrl":true}),
            json!({"key":"ArrowLeft","ctrl":true}),
            json!({"key":"ArrowUp","alt":true}),
        ] {
            let mut input = Input::default();
            input.queue("key", &args, &mut view).unwrap();
            assert_eq!(input.now.len(), 3);
            assert!(matches!(
                &input.now[1],
                egui::Event::Key { pressed: true, .. }
            ));
            assert!(matches!(
                &input.now[2],
                egui::Event::Key { pressed: false, .. }
            ));
        }
    }
    #[test]
    fn a_click_takes_the_scene_id_as_id_or_key() {
        let mut view=SceneView::new("---\nscene: 1\nname: input\ncitizen: input\n---\n```mix\n{root:{widget:\"text\",text:\"Input\"}}\n```\n").unwrap();
        view.geometry.insert(
            "cancel".into(),
            egui::Rect::from_min_max(egui::pos2(10.0, 20.0), egui::pos2(30.0, 40.0)),
        );
        for target in ["id", "key"] {
            let mut input = Input::default();
            input
                .queue("click", &json!({target:"cancel"}), &mut view)
                .unwrap();
            assert!(
                matches!(&input.now[1],egui::Event::PointerMoved(at) if *at==egui::pos2(20.0, 30.0)),
                "{target}"
            );
        }
        for (args, message) in [
            (
                json!({"id":"cancel","key":"cancel"}),
                "Pass id or key, not both",
            ),
            (json!({"key":"missing"}), "Target is not visible: missing"),
            (json!({"label":"Cancel"}), "id, key or x/y required"),
        ] {
            let mut input = Input::default();
            assert_eq!(input.queue("click", &args, &mut view).unwrap_err(), message);
            assert!(input.now.is_empty() && input.later.is_empty());
        }
    }
    #[test]
    fn malformed_gestures_do_not_queue_partial_native_input() {
        let mut view=SceneView::new("---\nscene: 1\nname: input\ncitizen: input\n---\n```mix\n{root:{widget:\"text\",text:\"Input\"}}\n```\n").unwrap();
        let mut input = Input::default();
        for (command, args) in [
            ("click", json!({"x":1e100,"y":0})),
            ("drag", json!({"x":1,"y":2,"to_x":1e100,"to_y":0})),
            ("drag", json!({"x":1,"y":2,"to_x":0})),
            ("click", json!({"id":"missing"})),
        ] {
            assert!(input.queue(command, &args, &mut view).is_err());
            assert!(input.now.is_empty() && input.later.is_empty());
        }
        input
            .queue("drag", &json!({"x":1,"y":2,"to_x":3,"to_y":4}), &mut view)
            .unwrap();
        assert_eq!(input.later.len(), 3);
        for key in egui::Key::ALL {
            assert_eq!(egui::Key::from_name(key_name(*key)), Some(*key));
        }
    }
    #[test]
    fn clipboard_driver_queues_platform_events_and_releases_modifiers() {
        let mut view=SceneView::new("---\nscene: 1\nname: input\ncitizen: input\n---\n```mix\n{root:{widget:\"text\",text:\"Input\"}}\n```\n").unwrap();
        let mut input = Input::default();
        for args in [
            json!({"kind":"unknown"}),
            json!({"kind":"paste","text":"x".repeat(65537)}),
        ] {
            assert!(input.queue("clipboard", &args, &mut view).is_err());
            assert!(input.now.is_empty() && input.later.is_empty());
        }
        input
            .queue(
                "clipboard",
                &json!({"kind":"paste","text":"中\n","ctrl":true,"shift":true}),
                &mut view,
            )
            .unwrap();
        assert!(matches!(&input.now[0],egui::Event::ModifiersChanged(m) if m.ctrl && m.shift));
        assert!(matches!(&input.now[1],egui::Event::Paste(text) if text=="中\n"));
        assert!(
            matches!(&input.later[0][1],egui::Event::ModifiersChanged(m) if *m==egui::Modifiers::NONE)
        );
    }
}
