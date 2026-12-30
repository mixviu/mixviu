// SPDX-License-Identifier: MIT OR Apache-2.0
//! Exact chord admission shared by data-authored application frames.
/// Resolve data-authored defaults through gold's binding conflict policy.
pub fn resolve(args: &serde_json::Value) -> Result<serde_json::Value, String> {
    use serde_json::{Value, json};
    let defaults = args["defaults"]
        .as_array()
        .filter(|a| a.len() <= 256)
        .ok_or("bounded defaults required")?;
    let mut defaults = defaults.iter().collect::<Vec<_>>();
    defaults.sort_by_key(|item| item["id"].as_str().unwrap_or(""));
    let overrides: toolkit::keymap::Overrides =
        serde_json::from_value(args["overrides"].clone()).map_err(|e| e.to_string())?;
    let mut registry = toolkit::Registry::<()>::new();
    let mut ids = std::collections::BTreeMap::new();
    let mut chords = Vec::new();
    for (index, item) in defaults.iter().enumerate() {
        let id = item["id"].as_str().ok_or("command ID required")?;
        if ids.contains_key(id) {
            return Err("duplicate command ID".into());
        }
        let slot = crate::native_menu::command_slot(index).unwrap();
        let shortcut = item["shortcut"]
            .as_str()
            .map(|s| toolkit::keymap::parse_chord(s).ok_or("invalid default chord"))
            .transpose()?;
        if let Some(chord) = shortcut {
            if toolkit::keymap::reserved(chord.logical_key, chord.modifiers) {
                return Err(format!(
                    "{id}: reserved default chord {}",
                    toolkit::keymap::chord_text(&chord)
                ));
            }
            if chords.contains(&chord) {
                return Err("duplicate default chord".into());
            }
            chords.push(chord);
        }
        registry.add(toolkit::Action {
            id: slot,
            label: slot,
            menu: None,
            submenu: None,
            group: 0,
            shortcut,
            icon: None,
            enabled: |_| true,
            run: |_| {},
        });
        ids.insert(id.to_owned(), slot);
    }
    for item in &defaults {
        if let Some(keys) = item["keys"].as_array() {
            if keys.len() > 16 {
                return Err("too many default chords".into());
            }
            let id = item["id"].as_str().unwrap();
            let extra = keys
                .iter()
                .map(|key| {
                    let chord = key
                        .as_str()
                        .and_then(toolkit::keymap::parse_chord)
                        .ok_or_else(|| "invalid default chord".to_string())?;
                    if toolkit::keymap::reserved(chord.logical_key, chord.modifiers) {
                        return Err(format!(
                            "{id}: reserved default chord {}",
                            toolkit::keymap::chord_text(&chord)
                        ));
                    }
                    Ok(chord)
                })
                .collect::<Result<Vec<_>, _>>()?;
            registry.add_shortcuts(ids[id], extra);
        }
    }
    let mapped = overrides
        .iter()
        .filter_map(|(id, keys)| ids.get(id).map(|slot| (slot.to_string(), keys.clone())))
        .collect();
    let notes = registry.rebind(&mapped);
    let bindings = ids
        .into_iter()
        .map(|(id, slot)| {
            let keys = registry
                .shortcuts_of(slot)
                .iter()
                .map(toolkit::keymap::chord_text)
                .collect::<Vec<_>>();
            (id, json!({"shortcut":keys.first(),"keys":keys}))
        })
        .collect::<serde_json::Map<String, Value>>();
    Ok(json!({"bindings":bindings,"notes":notes}))
}
/// Whether a held key's repeats run `binding` again. The binding says so with
/// `repeat`; without it, one that shows a tick (a boolean `checked`) is an
/// on/off command and runs once for each press, and any other one repeats.
fn repeats(binding: &serde_json::Value) -> bool {
    binding["repeat"]
        .as_bool()
        .unwrap_or(!binding["checked"].is_boolean())
}
/// Whether the presses of `chord` waiting in `input` run `binding`. The caller
/// takes the key either way, so no widget gets a repeat that runs nothing.
pub(crate) fn runs(
    binding: &serde_json::Value,
    input: &egui::InputState,
    chord: &egui::KeyboardShortcut,
) -> bool {
    repeats(binding)
        || input.events.iter().any(|event| {
            matches!(event, egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. }
                if *key == chord.logical_key && modifiers.matches_logically(chord.modifiers))
        })
}
pub fn pressed(ctx: &egui::Context, actions: &serde_json::Value) -> Vec<serde_json::Value> {
    let typing = ctx.egui_wants_keyboard_input();
    let mut fired = Vec::new();
    ctx.input_mut(|input| {
        let held = input.modifiers;
        input.events.retain(|event| {
            let (key, modifiers, repeat) = match event {
                egui::Event::Key {
                    key,
                    pressed: true,
                    repeat,
                    modifiers,
                    ..
                } => (*key, *modifiers, *repeat),
                egui::Event::Copy if !typing => (egui::Key::C, held, false),
                egui::Event::Cut if !typing => (egui::Key::X, held, false),
                egui::Event::Paste(_) | egui::Event::PasteImage(_) if !typing => {
                    (egui::Key::V, held, false)
                }
                _ => return true,
            };
            if let Some(action) = actions.as_array().into_iter().flatten().find(|action| {
                action["shortcut"]
                    .as_str()
                    .and_then(toolkit::keymap::parse_chord)
                    .is_some_and(|chord| {
                        chord.logical_key == key && modifiers.matches_exact(chord.modifiers)
                    })
            }) && action["enabled"] == true
                && !(typing && action["scope"] == "browsing")
            {
                if !repeat || repeats(action) {
                    fired.push(action["id"].clone());
                }
                return false;
            }
            true
        });
    });
    fired
}
#[cfg(test)]
fn take(ctx: &egui::Context, chord: &egui::KeyboardShortcut) -> bool {
    let clipboard = !ctx.egui_wants_keyboard_input();
    ctx.input_mut(|input| {
        let found = input.events.iter().position(|event| {
            let (key, modifiers) = match event {
                egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => (*key, *modifiers),
                egui::Event::Copy if clipboard => (egui::Key::C, input.modifiers),
                egui::Event::Cut if clipboard => (egui::Key::X, input.modifiers),
                egui::Event::Paste(_) | egui::Event::PasteImage(_) if clipboard => {
                    (egui::Key::V, input.modifiers)
                }
                _ => return false,
            };
            key == chord.logical_key && modifiers.matches_exact(chord.modifiers)
        });
        if let Some(index) = found {
            input.events.remove(index);
            true
        } else {
            false
        }
    })
}
#[cfg(test)]
mod tests {
    #[test]
    fn unknown_default_keys_are_errors_in_both_fields() {
        for item in [
            serde_json::json!({"id":"x","shortcut":"Meta+F1"}),
            serde_json::json!({"id":"x","keys":["Ctrl+NoSuchKey"]}),
        ] {
            assert!(
                super::resolve(&serde_json::json!({"defaults":[item],"overrides":{}}))
                    .unwrap_err()
                    .contains("invalid default chord")
            );
        }
    }
    #[test]
    fn reserved_defaults_are_refused_but_user_overrides_take_effect() {
        use serde_json::json;
        for defaults in [
            json!([{"id":"x","shortcut":"F5"}]),
            json!([{"id":"x","keys":["F5"]}]),
            json!([{"id":"x","shortcut":"Backspace","keys":["Backspace","Alt+Up"]}]),
        ] {
            let error = super::resolve(&json!({"defaults":defaults,"overrides":{}})).unwrap_err();
            assert!(error.contains("reserved"), "{error}");
        }
        let result = super::resolve(
            &json!({"defaults":[{"id":"x","shortcut":"Ctrl+O"}],"overrides":{"x":["F5"]}}),
        )
        .unwrap();
        assert_eq!(result["bindings"]["x"]["shortcut"], "F5");
        assert_eq!(result["notes"], json!([]));
    }
    #[test]
    fn secondary_defaults_survive_profile_changes_and_restore() {
        let defaults = serde_json::json!([{"id":"parent","shortcut":"Backspace","keys":["Backspace","Ctrl+Shift+ArrowUp"]}]);
        let original =
            super::resolve(&serde_json::json!({"defaults":defaults,"overrides":{}})).unwrap();
        assert_eq!(
            original["bindings"]["parent"]["keys"],
            serde_json::json!(["Backspace", "Ctrl+Shift+ArrowUp"])
        );
        let changed = super::resolve(
            &serde_json::json!({"defaults":defaults,"overrides":{"parent":["Ctrl+U"]}}),
        )
        .unwrap();
        assert_eq!(
            changed["bindings"]["parent"]["keys"],
            serde_json::json!(["Ctrl+U"])
        );
        let restored =
            super::resolve(&serde_json::json!({"defaults":defaults,"overrides":{}})).unwrap();
        assert_eq!(restored["bindings"], original["bindings"]);
    }
    #[test]
    fn user_bindings_claim_defaults_and_restore_without_losing_extra_keys() {
        let defaults = serde_json::json!([{"id":"view.b","shortcut":"Ctrl+B"},{"id":"view.a","shortcut":"Ctrl+A"}]);
        let result = super::resolve(&serde_json::json!({"defaults":defaults,"overrides":{"view.b":["Ctrl+A","Insert"],"view.a":[]}})).unwrap();
        assert_eq!(result["bindings"]["view.a"]["keys"], serde_json::json!([]));
        assert_eq!(
            result["bindings"]["view.b"]["keys"],
            serde_json::json!(["Ctrl+A", "Insert"])
        );
        let restored =
            super::resolve(&serde_json::json!({"defaults":defaults,"overrides":{}})).unwrap();
        assert_eq!(restored["bindings"]["view.a"]["shortcut"], "Ctrl+A");
        assert_eq!(restored["bindings"]["view.b"]["shortcut"], "Ctrl+B");
    }
    #[test]
    fn commands_follow_native_press_order() {
        let ctx = egui::Context::default();
        let event = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        ctx.run_ui(egui::RawInput { events:vec![event(egui::Key::B),event(egui::Key::A)], ..Default::default() },|ui| {
            assert_eq!(super::pressed(ui.ctx(),&serde_json::json!([{"id":"a","shortcut":"A","enabled":true},{"id":"b","shortcut":"B","enabled":true}])),vec![serde_json::json!("b"),serde_json::json!("a")]);
        }).drop_without_applying_deltas();
    }
    #[test]
    fn a_held_key_runs_an_on_off_command_once() {
        use serde_json::json;
        for (extra, expected) in [
            (json!({}), [1, 1, 1]),
            (json!({"checked":null}), [1, 1, 1]),
            (json!({"checked":true}), [1, 0, 0]),
            (json!({"checked":false}), [1, 0, 0]),
            (json!({"repeat":false}), [1, 0, 0]),
            (json!({"checked":true,"repeat":true}), [1, 1, 1]),
        ] {
            let ctx = egui::Context::default();
            let mut action = json!({"id":"x","shortcut":"Ctrl+B","chord":"Ctrl+B","enabled":true});
            action
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            // Held: presses with no release between them, first for each path.
            for (chord, key) in [(false, egui::Key::B), (true, egui::Key::B)] {
                for (press, runs) in expected.into_iter().enumerate() {
                    let event = |pressed| egui::Event::Key {
                        key,
                        physical_key: None,
                        pressed,
                        repeat: false,
                        modifiers: egui::Modifiers::COMMAND,
                    };
                    ctx.run_ui(
                        egui::RawInput {
                            events: vec![event(true)],
                            ..Default::default()
                        },
                        |ui| {
                            let ran = if chord {
                                usize::from(crate::input::consume_chord(ui.ctx(), &action))
                            } else {
                                super::pressed(ui.ctx(), &json!([action])).len()
                            };
                            assert_eq!(ran, runs, "{extra} chord={chord} press {press}");
                            assert!(ui.input(|i| i.events.is_empty()), "the key is taken");
                        },
                    )
                    .drop_without_applying_deltas();
                    if press == 2 {
                        ctx.run_ui(
                            egui::RawInput {
                                events: vec![event(false)],
                                ..Default::default()
                            },
                            |_| {},
                        )
                        .drop_without_applying_deltas();
                    }
                }
            }
        }
    }
    #[test]
    fn user_override_keys_dispatch_without_a_defaults_filter() {
        let ctx = egui::Context::default();
        for text in ["F5", "Command+ArrowLeft", "Alt+Up"] {
            let resolved=super::resolve(&serde_json::json!({"defaults":[{"id":"x","shortcut":"Ctrl+O"}],"overrides":{"x":[text]}})).unwrap();
            let shortcut = resolved["bindings"]["x"]["shortcut"].as_str().unwrap();
            let chord = toolkit::keymap::parse_chord(shortcut).unwrap();
            ctx.run_ui(
                egui::RawInput {
                    events: vec![egui::Event::Key {
                        key: chord.logical_key,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: chord.modifiers,
                    }],
                    ..Default::default()
                },
                |ui| {
                    assert_eq!(
                        super::pressed(
                            ui.ctx(),
                            &serde_json::json!([{"id":"x","shortcut":shortcut,"enabled":true}])
                        ),
                        vec![serde_json::json!("x")]
                    );
                },
            )
            .drop_without_applying_deltas();
        }
    }
    #[test]
    fn shift_delete_never_falls_through_to_delete() {
        let ctx = egui::Context::default();
        ctx.run_ui(
            egui::RawInput {
                events: vec![egui::Event::Key {
                    key: egui::Key::Delete,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::SHIFT,
                }],
                ..Default::default()
            },
            |ui| {
                assert!(!super::take(
                    ui.ctx(),
                    &egui::KeyboardShortcut::new(egui::Modifiers::NONE, egui::Key::Delete)
                ));
                assert!(super::take(
                    ui.ctx(),
                    &egui::KeyboardShortcut::new(egui::Modifiers::SHIFT, egui::Key::Delete)
                ));
            },
        )
        .drop_without_applying_deltas();
    }
}
