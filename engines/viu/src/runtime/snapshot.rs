// SPDX-License-Identifier: MIT OR Apache-2.0
//! Output-scoped readback of the same effective page used by presentation.
use super::*;

const CONTRACT: &str = include_str!("../../../../share/scenes/panel-snapshot.mix");
const EDGES: [&str; 4] = ["left", "right", "top", "bottom"];

fn finite_fraction(fraction: f32) -> f32 {
    if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn ordered_page_ids(mut pages: Vec<(u64, String, String)>) -> Vec<String> {
    pages.sort();
    let mut seen = std::collections::BTreeSet::new();
    pages
        .into_iter()
        .map(|(_, _, page)| page)
        .filter(|page| seen.insert(page.clone()))
        .collect()
}

// Animation is readable in snapshots without publishing a notice every frame.
// Mode, thickness, gap and preference inputs still revise the discrete state.
fn discrete_snapshot(mut snapshot: Value) -> Value {
    snapshot.as_object_mut().unwrap().remove("generation");
    snapshot.as_object_mut().unwrap().remove("revision");
    for row in snapshot["panels"].as_object_mut().unwrap().values_mut() {
        row.as_object_mut().unwrap().remove("fraction");
        row.as_object_mut().unwrap().remove("reserved_px");
    }
    snapshot
}

fn parse_contract(source: &str) -> Value {
    let data = source
        .trim()
        .strip_prefix("$contract")
        .and_then(|rest| rest.trim_start().strip_prefix('='))
        .expect("contract data assignment");
    serde_json::from_str(data.trim()).expect("embedded panel contract")
}

impl State {
    pub(super) fn declared(&self, edge: &str) -> Vec<String> {
        shell_edge(edge)
            .and_then(|e| self.preferences.record(e))
            .map(|r| r.pages.clone())
            .unwrap_or_default()
    }

    pub(super) fn page_edge(&self, tree: &scene::ResolvedScene) -> String {
        mount::scene_edge(tree).as_str().to_owned()
    }
    pub(super) fn resolve_output(&self, selector: Option<&str>) -> Option<String> {
        let rows = self.outputs.as_object()?;
        let (id, row) = if let Some(selector) = selector {
            rows.iter().find(|(id, row)| {
                id.as_str() == selector || row["name"].as_str() == Some(selector)
            })?
        } else {
            rows.iter()
                .filter(|(_, row)| row["default"] == true)
                .min_by_key(|(id, _)| *id)
                .or_else(|| rows.iter().min_by_key(|(id, _)| *id))?
        };
        row["name"].as_str().map(|_| id.clone())
    }

    /// Why `resolve_output` found nothing, and what to send instead.
    pub(super) fn output_refusal(&self, selector: Option<&str>) -> Value {
        let names: Vec<_> = self
            .outputs
            .as_object()
            .into_iter()
            .flat_map(|rows| rows.values())
            .filter_map(|row| row["name"].as_str())
            .map(|name| json!(name).to_string())
            .collect();
        if names.is_empty() {
            return json!({
                "error_code":"OUTPUT_NOT_READY",
                "message":"No output is ready yet",
                "hint":"Send the same command again in a moment",
            });
        }
        let message = match selector {
            // The row is there, but the compositor has not named it yet.
            Some(selector) if self.outputs.get(selector).is_some() => {
                format!("Output {} is not ready yet", json!(selector))
            }
            Some(selector) => format!("There is no output {}", json!(selector)),
            None => "The default output is not ready yet".into(),
        };
        let mut hint = format!("Use {}", names.join(" or "));
        if self.resolve_output(None).is_some() {
            hint.push_str(", or leave output out for the default");
        }
        json!({"error_code":"OUTPUT_NOT_READY","message":message,"hint":hint})
    }

    /// The refusal while the first settings snapshot is still on its way.
    pub(super) fn settings_refusal() -> Value {
        json!({
            "error_code":"SETTINGS_NOT_READY",
            "message":"The settings have not arrived yet",
            "hint":"Send the same command again in a moment",
        })
    }

    pub(super) fn page_order(&self, output_name: &str, edge: &str) -> Vec<String> {
        let pages: Vec<_> = self
            .store
            .scenes()
            .filter_map(|(name, entry)| {
                let tree = entry.tree();
                if mount::is_dialog(tree) || mount::is_toast(tree) || self.page_edge(tree) != edge {
                    return None;
                }
                let page = mount::page_id(tree);
                let seat = self.store.pages().seat(&page)?;
                (seat.output == output_name
                    || seat.output == comp_model::snapshot::output_key(output_name))
                .then(|| (seat.accepted_at, name.to_owned(), page))
            })
            .collect();
        // Store admission refuses collisions; dedupe also protects legacy state.
        let live = ordered_page_ids(pages);
        let mut seen = std::collections::BTreeSet::new();
        let mut ordered: Vec<_> = self
            .declared(edge)
            .into_iter()
            .filter(|id| live.contains(id) && seen.insert(id.clone()))
            .collect();
        for id in live {
            if !ordered.contains(&id) {
                ordered.push(id);
            }
        }
        ordered
    }

    pub(super) fn effective_page(&self, output: &str, edge: &str) -> Option<String> {
        let pages = self.page_order(output, edge);
        self.holds
            .get(&(output.into(), edge.into()))
            .and_then(|hold| hold.page.as_ref())
            .filter(|page| pages.contains(page))
            .cloned()
            .or_else(|| {
                (edge == "right"
                    && self.closing_notes.contains(output)
                    && pages.iter().any(|page| page == "scene-notes")
                    && self
                        .panels
                        .get(&(output.into(), edge.into()))
                        .is_some_and(|panel| {
                            let snap = panel.snapshot();
                            snap.mapped && snap.target_fraction == 0.0
                        }))
                .then(|| "scene-notes".into())
            })
            .or_else(|| {
                self.selected
                    .get(&(output.into(), edge.into()))
                    .filter(|page| pages.contains(page))
                    .cloned()
                    .or_else(|| pages.first().cloned())
            })
    }

    pub(super) fn edge_page(&self, output: &str, edge: &str) -> Option<(String, String)> {
        if let Some(page) = self.effective_page(output, edge) {
            return Some((output.into(), page));
        }
        self.outputs
            .as_object()?
            .iter()
            .filter_map(|(id, row)| {
                let name = row["name"].as_str().filter(|name| *name != output)?;
                let page = self.effective_page(name, edge)?;
                Some(((row["default"] != true, id), name, page))
            })
            .min_by_key(|(priority, _, _)| *priority)
            .map(|(_, name, page)| (name.into(), page))
    }

    fn panel_row(&self, id: &str, edge: &str) -> Value {
        let output = self.outputs[id]["name"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let pages = self.page_order(&output, edge);
        let page = self.effective_page(&output, edge);
        let p = self
            .panels
            .get(&(output.clone(), edge.into()))
            .map(|panel| panel.snapshot())
            .unwrap_or_else(|| {
                self.fresh_panel(edge, self.output_geometry(&output))
                    .snapshot()
            });
        let owner = shell_edge(edge).and_then(|edge| self.preferences.record(edge));
        let gap = owner.map_or(0, |r| r.preference.gap());
        let layout = edges::panel_layout(shell_edge(edge).unwrap(), &p, gap, page.is_some());
        json!({"output":id,"edge":edge,"mode":p.mode.as_str(),"mapped":p.mapped,
            "visible":p.mapped && page.is_some(),"fraction":finite_fraction(p.visible_fraction),
            "target_fraction":finite_fraction(p.target_fraction),
            "pages":pages,"page":page,"declared":self.declared(edge),
            "settings_revision":self.settings_snapshot.as_ref().map(|s| s.revision),
            "settings_owner":owner.map(|r| &r.id),
            "mode_owner":self.mode_owner(edge).as_str(),
            "held":self.holds.contains_key(&(output.clone(), edge.into())),
            "hold_owner":self.holds.get(&(output.clone(), edge.into())).map(|hold| &hold.owner),
            "width_px":p.settled_thickness_px,
            "requested_px":self.requested_px(&output, edge),"fitted_px":null,
            "presented_px":p.thickness_px,"reserved_px":layout.reserved_px,"gap_px":gap,
            "max_thickness_px":null})
    }

    pub(super) fn panel_snapshot(&self, output: &str) -> Value {
        let panels: serde_json::Map<_, _> = EDGES
            .into_iter()
            .map(|edge| (edge.into(), self.panel_row(output, edge)))
            .collect();
        let snapshot = json!({"generation":self.panel_generation,"revision":self.panel_revision,
            "output":output,"panels":panels,"dialog":{"occupied":false}});
        assert!(valid(&snapshot), "host violated embedded panel contract");
        snapshot
    }

    // Compare discrete state at each mutation boundary, not at publication.
    // Animated values are excluded. Presentation calls this after tick,
    // so the final mapped transition wakes an otherwise idle Bus worker.
    pub(super) fn observe_panels(&mut self) {
        let lost: Vec<_> = self
            .holds
            .keys()
            .filter(|(output, _)| self.resolve_output(Some(output)).is_none())
            .cloned()
            .collect();
        for key in lost {
            self.holds.remove(&key);
            if let Some(panel) = self.panels.get_mut(&key) {
                let _ = panel.apply(self.started.elapsed(), PanelInput::Hold(false));
            }
        }
        let ids: Vec<_> = self
            .outputs
            .as_object()
            .into_iter()
            .flat_map(|rows| rows.keys().cloned())
            .collect();
        let mut all = serde_json::Map::new();
        for id in ids {
            if self.outputs[&id]["name"].as_str().is_none() {
                continue;
            }
            let mut snapshot = discrete_snapshot(self.panel_snapshot(&id));
            snapshot["default"] = self.outputs[&id]["default"].clone();
            all.insert(id, snapshot);
        }
        let signature = json!({"outputs":all,
            "preference_values":self.panel_preferences});
        if signature != self.panel_signature {
            self.panel_signature = signature;
            self.panel_revision = self
                .panel_revision
                .checked_add(1)
                .expect("panel revision exhausted");
            assert!(self.panel_revision <= 9_007_199_254_740_991);
            self.panel_pending = true;
            self.bus_wake.notify_one();
        }
    }
}

fn fields(value: &Value, spec: &Value) -> bool {
    spec.as_object().is_some_and(|spec| {
        spec.iter().all(|(name, field)| {
            let Some(value) = value.get(name) else {
                return false;
            };
            field["type"]
                .as_str()
                .unwrap()
                .split('|')
                .any(|kind| match kind {
                    "string" => value.is_string(),
                    "number" => value.is_number(),
                    "integer" => value.as_u64().is_some_and(|n| n <= 9_007_199_254_740_991),
                    "boolean" => value.is_boolean(),
                    "list" => value.is_array(),
                    "map" => value.is_object(),
                    "null" => value.is_null(),
                    _ => false,
                })
        })
    })
}

pub(super) fn valid(value: &Value) -> bool {
    static SPEC: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    let spec = SPEC.get_or_init(|| parse_contract(CONTRACT));
    fields(value, &spec["snapshot"])
        && value["generation"].as_str().is_some_and(|s| !s.is_empty())
        && value["panels"].as_object().is_some_and(|p| p.len() == 4)
        && EDGES.into_iter().all(|edge| {
            let row = &value["panels"][edge];
            fields(row, &spec["panel"])
                && (row["mode_owner"].is_null()
                    || matches!(row["mode_owner"].as_str(), Some("settings" | "scenes")))
                && row["output"] == value["output"]
                && row["edge"] == edge
                && row["pages"].as_array().is_some_and(|pages| {
                    pages.iter().all(Value::is_string)
                        && pages
                            .iter()
                            .enumerate()
                            .all(|(i, p)| !pages[..i].contains(p))
                        && if pages.is_empty() {
                            row["page"].is_null()
                        } else {
                            pages.contains(&row["page"])
                        }
                })
                && row["declared"]
                    .as_array()
                    .is_some_and(|pages| pages.iter().all(Value::is_string))
                && row["visible"] == (row["mapped"] == true && !row["page"].is_null())
                && row["fraction"]
                    .as_f64()
                    .is_some_and(|f| (0.0..=1.0).contains(&f))
        })
        && fields(&value["dialog"], &spec["dialog_seat"])
        && value["dialog"]["occupied"] == false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preferences::Preferences;

    #[test]
    fn animated_reservations_do_not_publish_per_frame_but_gap_changes_do() {
        let baseline = state().panel_snapshot("o_z");
        let mut moving = baseline.clone();
        moving["panels"]["bottom"]["fraction"] = json!(0.5);
        moving["panels"]["bottom"]["reserved_px"] = json!(24.0);
        assert_eq!(
            discrete_snapshot(moving.clone()),
            discrete_snapshot(baseline.clone())
        );
        for (field, value) in [
            ("gap_px", json!(8)),
            ("presented_px", json!(56)),
            ("mode", json!("pinned")),
        ] {
            let mut changed = moving.clone();
            changed["panels"]["bottom"][field] = value;
            assert_ne!(
                discrete_snapshot(changed),
                discrete_snapshot(baseline.clone()),
                "{field}"
            );
        }
    }

    #[tokio::test]
    async fn holds_never_write_settings_and_user_mode_still_does() {
        let broker = test_broker::Broker::start();
        let (_settings, mut requests, settings_forward) =
            idle_bus::native(&broker, "settingsd").await;
        let (client, _incoming, forward) = idle_bus::native(&broker, "shell").await;
        let mut shared = state();
        let mut snapshot = idle_bus::snapshot(1, "first");
        // Match the authored hidden mode below so Docked is a real change,
        // rather than an unchanged write that main correctly coalesces away.
        snapshot
            .values
            .insert("shell.panels.left.autohide".into(), json!(true));
        shared.settings_snapshot = Some(snapshot);
        shared.preferences = Preferences::prepare(&crate::preferences::panels_of(&[
            ("shell.panels.left.enabled", json!(true)),
            ("shell.panels.left.autohide", json!(true)),
        ]))
        .unwrap();
        let source = "---\nscene: 1\nname: actual-popup\ncitizen: loader\nwindow: {\"kind\":\"edge\",\"edge\":\"left\",\"panel\":\"popup\"}\n---\n```mix\nroot: {widget: text, text: hello}\n```\n";
        shared
            .store
            .request_mounted(
                SceneCommand::Load,
                "",
                &json!({"source":source}),
                Some(&SceneMount {
                    output: "z",
                    owner: "loader",
                    accepted_at: 1,
                }),
            )
            .unwrap();
        let mut command = bus::IncomingCommand {
            generation: 0,
            from: "loader".into(),
            command: "shell.panel.hold".into(),
            id: None,
            args: json!({}),
            body: "{}".into(),
            headers: BTreeMap::new(),
        };
        let hold = json!({"edge":"left","owner":"loader","held":true,"page":"popup"});
        let before = shared.panel("z", "left").snapshot().mode;
        for _ in 0..2 {
            let (rc, row) = dispatch_inner(&mut shared, "shell", &command, &hold);
            assert_eq!(rc, 0);
            assert_eq!(row["held"], true);
            assert_eq!(row["visible"], true);
        }
        let (_, refused) = dispatch_inner(
            &mut shared,
            "shell",
            &command,
            &json!({"edge":"left","owner":"other","held":true}),
        );
        assert_eq!(refused["error_code"], "PANEL_HELD");
        assert_eq!(refused["hold_owner"], "loader");
        command.command = "shell.panel.mode".into();
        let (rc, refused) = dispatch_inner(
            &mut shared,
            "shell",
            &command,
            &json!({"edge":"left","mode":"docked"}),
        );
        assert_eq!(rc, 10);
        assert_eq!(refused["error_code"], "PANEL_HELD");
        assert_eq!(refused["hint"], r#"scenes.close {name: "actual-popup"}"#);
        command.command = "shell.panel.hold".into();
        dispatch_inner(
            &mut shared,
            "shell",
            &command,
            &json!({"edge":"left","owner":"loader","held":false}),
        );
        assert_eq!(shared.panel("z", "left").snapshot().mode, before);
        assert!(shared.selected.is_empty());
        let state = Arc::new(Mutex::new(shared));
        mode::flush(&state, &client).await;
        assert!(requests.try_recv().is_err());
        {
            let mut shared = state.lock().unwrap();
            dispatch_inner(&mut shared, "shell", &command, &hold);
            shared.input("z", "left", PanelInput::SetMode(PanelMode::Docked));
            assert!(shared.mode_writes.is_empty());
            shared.release_absent_holders(&[]);
            assert!(shared.holds.is_empty());
            shared.input("z", "left", PanelInput::SetMode(PanelMode::Docked));
            assert_eq!(shared.mode_writes.len(), 1);
            assert_eq!(shared.panel("z", "left").snapshot().mode, PanelMode::Docked);
        }
        let pending = state.clone();
        let task = tokio::spawn(async move { mode::flush(&pending, &client).await });
        let request = tokio::time::timeout(Duration::from_secs(3), requests.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(request.command, "settings.apply");
        assert_eq!(request.args["changes"]["shell.panels.left.autohide"], false);
        assert!(requests.try_recv().is_err());
        task.abort();
        forward.abort();
        settings_forward.abort();
    }

    #[test]
    fn pinned_base_returns_after_popup_and_corner_hide_has_a_hint() {
        let mut shared = state();
        shared.settings_snapshot = Some(idle_bus::snapshot(1, "first"));
        shared.preferences = Preferences::prepare(&crate::preferences::panels_of(&[(
            "shell.panels.left.enabled",
            json!(true),
        )]))
        .unwrap();
        for (index, name) in ["base", "popup"].into_iter().enumerate() {
            let source = format!(
                "---\nscene: 1\nname: {name}\ncitizen: scene-{name}\nwindow: {{\"kind\":\"edge\",\"edge\":\"left\"}}\n---\n```mix\nroot: {{widget: text, text: {name}}}\n```\n"
            );
            shared
                .store
                .request_mounted(
                    SceneCommand::Load,
                    "",
                    &json!({"source":source}),
                    Some(&SceneMount {
                        output: "z",
                        owner: "scenes",
                        accepted_at: index as u64 + 1,
                    }),
                )
                .unwrap();
        }
        let dispatch_as = |shared: &mut State, from: &str, name: &str, args: Value| {
            let command = bus::IncomingCommand {
                generation: 0,
                from: from.into(),
                command: format!("shell.{name}"),
                id: None,
                args: args.clone(),
                body: args.to_string(),
                headers: BTreeMap::from([("broker_origin".into(), "local".into())]),
            };
            dispatch_inner(shared, "shell", &command, &args)
        };
        let call = |shared: &mut State, name: &str, args: Value| {
            dispatch_as(shared, &mode::loader_service(), name, args)
        };
        let (rc, _) = call(
            &mut shared,
            "panel.mode",
            json!({
                "edge":"left","mode":"pinned","intent":"restore"
            }),
        );
        assert_eq!(rc, 0);
        let (rc, shown) = call(
            &mut shared,
            "panel.hold",
            json!({
                "edge":"left","owner":"scenes","held":true,"page":"scene-popup"
            }),
        );
        assert_eq!(rc, 0);
        assert_eq!(shown["page"], "scene-popup");
        let (rc, held) = call(&mut shared, "corner.pin", json!({"corner":"tl"}));
        assert_eq!(rc, 10);
        assert_eq!(held["error_code"], "PANEL_HELD");
        assert_eq!(held["hint"], r#"scenes.close {name: "popup"}"#);
        let (rc, held) = call(
            &mut shared,
            "panel.mode",
            json!({"edge":"left","mode":"hidden","intent":"restore"}),
        );
        assert_eq!(rc, 10);
        assert_eq!(held["error_code"], "PANEL_HELD");
        assert_eq!(held["hint"], r#"scenes.close {name: "popup"}"#);
        let (rc, closed) = call(
            &mut shared,
            "panel.hold",
            json!({
                "edge":"left","owner":"scenes","held":false
            }),
        );
        assert_eq!(rc, 0);
        assert_eq!(closed["page"], "scene-base");
        assert_eq!(closed["mode"], "pinned");
        let (rc, hidden) = call(&mut shared, "corner.hide", json!({"corner":"tl"}));
        assert_eq!(rc, 0);
        assert_eq!(hidden["mode"], "pinned");
        assert!(
            hidden["hint"]
                .as_str()
                .unwrap()
                .contains("shell.panel.mode")
        );
        assert!(shared.mode_writes.is_empty());
        let (rc, legacy) = call(
            &mut shared,
            "panel.mode",
            json!({"edge":"left","mode":"hidden"}),
        );
        assert_eq!(rc, 0);
        assert_eq!(legacy["mode"], "hidden");
        assert_eq!(legacy["reason"], "LIVE_ONLY");
        assert!(shared.mode_writes.is_empty());
        let (rc, chosen) = dispatch_as(
            &mut shared,
            "caller",
            "panel.mode",
            json!({"edge":"left","mode":"hidden"}),
        );
        assert_eq!(rc, 0);
        assert_eq!(chosen["pending"], true);
        assert_eq!(chosen["persisted"], false);
        assert_eq!(shared.mode_writes.len(), 1);
    }

    #[test]
    fn held_page_escape_dismisses_without_saving() {
        let source = include_str!("../../../../share/scenes/settings/scene.mix");
        for initial in [PanelMode::Hidden, PanelMode::Pinned, PanelMode::Docked] {
            let mut shared = state();
            shared
                .store
                .request_mounted(
                    SceneCommand::Load,
                    "",
                    &json!({"source":source}),
                    Some(&SceneMount {
                        output: "z",
                        owner: "scenes",
                        accepted_at: 1,
                    }),
                )
                .unwrap();
            shared
                .panel("z", "right")
                .apply(Duration::ZERO, PanelInput::SetMode(initial))
                .unwrap();
            let command = bus::IncomingCommand {
                generation: 0,
                from: "scenes".into(),
                command: "shell.panel.hold".into(),
                id: None,
                args: json!({}),
                body: "{}".into(),
                headers: BTreeMap::new(),
            };
            let (rc, row) = dispatch_inner(
                &mut shared,
                "shell",
                &command,
                &json!({"edge":"right","owner":"scenes","held":true,"page":"settings.appearance"}),
            );
            assert_eq!(rc, 0);
            assert_eq!(row["mode"], initial.as_str());
            assert_eq!(row["visible"], true);
            let state = Arc::new(Mutex::new(shared));
            let (send, mut messages) = tokio::sync::mpsc::unbounded_channel();
            let mut program = Program {
                edge: "right".into(),
                state: state.clone(),
                send,
                views: BTreeMap::new(),
                last: BTreeMap::new(),
                cold: false,
                surface_origins: BTreeMap::new(),
                cold_frame: false,
            };
            let ctx = egui::Context::default();
            program.setup(&ctx);
            let info = SurfaceInfo {
                output: Some("z".into()),
                width: 400,
                height: 800,
                scale: 1.0,
            };
            let mut draw = |events| {
                let mut frame = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(400.0, 800.0),
                        )),
                        events,
                        ..Default::default()
                    },
                    |ui| program.show(ui, &info),
                );
                frame.textures_delta.clear();
            };
            draw(vec![]);
            draw(vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]);
            let (service, command_name, body) = std::iter::from_fn(|| messages.try_recv().ok())
                .find_map(|message| match message {
                    Outgoing::Fire(service, command, body) => Some((service, command, body)),
                    _ => None,
                })
                .expect("Escape must dismiss the held popup through scenes");
            assert_eq!(service, crate::dev_loop::scenes_service());
            assert_eq!(command_name, "scenes.close");
            assert_eq!(body, json!({"name":"quoin-settings"}));

            // The loader translates scenes.close into release of its edge hold.
            let mut shared = state.lock().unwrap();
            let (rc, row) = dispatch_inner(
                &mut shared,
                "shell",
                &command,
                &json!({"edge":"right","owner":"scenes","held":false}),
            );
            assert_eq!(rc, 0);
            assert_eq!(row["held"], false);
            let now = shared.started.elapsed();
            shared
                .panel("z", "right")
                .tick(now + Duration::from_secs(1))
                .unwrap();
            let row = shared.panel_row("o_z", "right");
            assert_eq!(row["visible"], initial == PanelMode::Docked);
            assert!(shared.mode_writes.is_empty());
        }
    }

    #[test]
    fn fractions_are_finite_before_serialisation() {
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0, 0.5, 2.0] {
            let fraction = finite_fraction(value);
            assert!(fraction.is_finite() && (0.0..=1.0).contains(&fraction));
            assert!(json!(fraction).is_number());
        }
    }

    #[test]
    fn duplicate_page_ids_keep_first_order_and_load_refuses_collision() {
        assert_eq!(
            ordered_page_ids(vec![
                (2, "z".into(), "shared".into()),
                (1, "b".into(), "other".into()),
                (1, "a".into(), "shared".into()),
            ]),
            vec!["shared", "other"],
            "duplicate page ids must keep first ordered occurrence"
        );
        let mut state = state();
        state.preferences = Preferences::prepare(&crate::preferences::panels_of(&[
            ("shell.panels.bottom.edge", json!("left")),
            ("shell.panels.bottom.pages", json!(["shared", "shared"])),
        ]))
        .unwrap();
        let mount = SceneMount {
            output: "z",
            owner: "loader",
            accepted_at: 1,
        };
        let source = "---\nscene: 1\nname: duplicate-one\ncitizen: loader\nwindow: {\"kind\":\"edge\",\"edge\":\"left\",\"panel\":\"shared\"}\n---\n```mix\nroot: {widget: text, text: hello}\n```\n";
        state
            .store
            .request_mounted(
                SceneCommand::Load,
                "",
                &json!({"source":source}),
                Some(&mount),
            )
            .unwrap();
        let error = state
            .store
            .request_mounted(
                SceneCommand::Load,
                "",
                &json!({"source":source.replace("duplicate-one", "duplicate-two")}),
                Some(&mount),
            )
            .unwrap_err();
        assert!(error.to_string().contains("SUBPANEL_COLLISION"));
        state.store.set_mounted(
            "duplicate-one",
            Some(Mounted {
                handle: 1,
                revision: 1,
            }),
        );
        state.store.arm_frame("duplicate-one", "loader").unwrap();
        let frame = state
            .store
            .frame_event("duplicate-one", true, 1.0, 1.0 / 60.0);
        assert!(frame.is_some(), "accepted page must still produce frames");
        state.observe_panels();
        let snapshot = state.panel_snapshot("o_z");
        assert_eq!(snapshot["panels"]["left"]["pages"], json!(["shared"]));
        assert_eq!(snapshot["panels"]["left"]["page"], "shared");
        assert!(valid(&snapshot));
    }

    #[test]
    fn contract_assignment_accepts_whitespace_only_around_tokens() {
        assert_eq!(parse_contract(" \n$contract\t=\n {} \n"), json!({}));
        for source in [
            "$other = {}",
            "$contract_extra = {}",
            "$contract {}",
            "$contract = {} trailing",
        ] {
            assert!(std::panic::catch_unwind(|| parse_contract(source)).is_err());
        }
    }

    async fn notice(
        incoming: &mut tokio::sync::mpsc::UnboundedReceiver<bus::IncomingCommand>,
        after: u64,
    ) -> Value {
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let event = incoming.recv().await.expect("publication observer closed");
                if event.topic() != Some("shell.panel.changed") {
                    continue;
                }
                let hint: Value = serde_json::from_str(&event.body).unwrap();
                assert!(hint["generation"].as_str().is_some_and(|s| !s.is_empty()));
                let revision = hint["revision"].as_u64().expect("integral hint revision");
                if revision > after {
                    return hint;
                }
            }
        })
        .await
        .expect("host mutation did not publish on the private Bus")
    }

    #[tokio::test]
    async fn output_preferences_and_owner_changes_publish_on_private_bus() {
        use crate::runtime::idle_bus;
        let broker = test_broker::Broker::start();
        let settings_service = idle_bus::Service::start(&broker, "settingsd").await;
        let comp = idle_bus::Service::start(&broker, "comp").await;
        let _scenes = idle_bus::Service::start(&broker, "scenes").await;
        let (observer, mut hints, observer_forward) =
            idle_bus::native(&broker, "panel-observer").await;
        observer
            .subscribe_topic("shell.panel.changed")
            .await
            .unwrap();
        let (client, incoming, forward) = idle_bus::native(&broker, "shell").await;
        let (_send, receive) = tokio::sync::mpsc::unbounded_channel();
        let state = Arc::new(Mutex::new(State::new()));
        let worker = tokio::spawn(worker_connected(
            client,
            "shell".into(),
            "comp".into(),
            state.clone(),
            receive,
            incoming,
        ));
        tokio::time::timeout(Duration::from_secs(8), async {
            while state.lock().unwrap().look_revision == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("initial preferences were not applied");
        comp.checkpoint("shell").await;
        // The fixture deliberately starts with no output. Fence the initial
        // settings notice before publishing the topology, without a scoped read.
        let initial_revision = state.lock().unwrap().panel_revision;
        let initial = notice(&mut hints, initial_revision.saturating_sub(1)).await;
        let mut revision = initial["revision"].as_u64().unwrap();
        let outputs = json!({"o_a":{"name":"a","default":false},"o_z":{"name":"z","default":true}});
        comp.publish(
            "comp.props.changed",
            json!({"path":"outputs","new":outputs}),
        )
        .await;
        let added = notice(&mut hints, revision).await;
        let props = observer
            .call("shell", "shell.props.get", json!({}))
            .await
            .unwrap();
        assert_eq!(props["output"], "o_z");
        assert_eq!(props["generation"], added["generation"]);
        assert_eq!(props["revision"], added["revision"]);
        for edge in [json!("diagonal"), json!(7), Value::Null] {
            let error = observer
                .call("shell", "shell.panel.state", json!({"edge":edge}))
                .await
                .unwrap_err();
            assert!(error.to_string().contains("BAD_ARGUMENT"), "{error}");
        }
        let default_props = observer
            .call("shell", "shell.props.get", json!({"output":null}))
            .await
            .unwrap();
        assert_eq!(default_props["output"], props["output"]);
        for output in [json!(7), json!([])] {
            let error = observer
                .call("shell", "shell.props.get", json!({"output":output}))
                .await
                .unwrap_err();
            assert!(error.to_string().contains("BAD_ARGUMENT"), "{error}");
        }
        let oversized = observer
            .call(
                "shell",
                "shell.panel.resize",
                json!({"edge":"left","thickness_px":1e300}),
            )
            .await;
        assert!(
            matches!(&oversized, Err(error) if error.to_string().contains("PANEL_RESIZE_REJECTED")),
            "huge finite resize must be refused: {oversized:?}"
        );
        assert!(valid(
            &observer
                .call("shell", "shell.props.get", json!({}))
                .await
                .unwrap()
        ));
        let before = state.lock().unwrap().panel_revision;
        observer
            .call(
                "shell",
                "shell.scene.load",
                json!({"source":include_str!("../../../../share/scenes/launcher/scene.mix")}),
            )
            .await
            .unwrap();
        let loaded = notice(&mut hints, before).await;
        observer
            .call("shell", "shell.scene.unload", json!({"scene":"launcher"}))
            .await
            .unwrap();
        let unloaded = notice(&mut hints, loaded["revision"].as_u64().unwrap()).await;
        revision = unloaded["revision"].as_u64().unwrap();

        comp.publish(
            "comp.props.changed",
            json!({"path":"outputs","new":{"o_a":{"name":"a","default":true}}}),
        )
        .await;
        let removed = notice(&mut hints, revision).await;
        revision = removed["revision"].as_u64().unwrap();
        assert_eq!(removed["generation"], initial["generation"]);
        assert!(
            observer
                .call("shell", "shell.props.get", json!({"output":"o_z"}))
                .await
                .unwrap_err()
                .to_string()
                .contains("OUTPUT_NOT_READY")
        );
        let props = observer
            .call("shell", "shell.props.get", json!({}))
            .await
            .unwrap();
        assert_eq!(props["output"], "o_a");

        let mut update = idle_bus::snapshot(2, "first");
        update
            .values
            .insert("shell.panels.top.enabled".into(), json!(true));
        update
            .values
            .insert("shell.panels.bottom.enabled".into(), json!(false));
        update.effective =
            settings::resolve::values::resolve(&update.values, settings::EMBEDDED_DEFAULT_SOURCE)
                .unwrap();
        settings_service
            .publish(
                &settings::topics::snapshot_topic(&update.binding.profile),
                serde_json::to_value(
                    settings::compact::encode_values(&update, &update.values).unwrap(),
                )
                .unwrap(),
            )
            .await;
        let preference = notice(&mut hints, revision).await;
        let props = observer
            .call("shell", "shell.props.get", json!({}))
            .await
            .unwrap();
        assert_eq!(props["generation"], preference["generation"]);
        assert_eq!(props["panels"]["top"]["settings_owner"], "top");
        assert!(props["panels"]["bottom"]["settings_owner"].is_null());
        // Theme-only preferences still invalidate consumers, without inventing
        // a panel size/mode change or advancing on a mere publication.
        revision = preference["revision"].as_u64().unwrap();
        update.revision = settings::Revision(3);
        update
            .values
            .insert("appearance.mode".into(), json!("light"));
        update.effective =
            settings::resolve::values::resolve(&update.values, settings::EMBEDDED_DEFAULT_SOURCE)
                .unwrap();
        settings_service
            .publish(
                &settings::topics::snapshot_topic(&update.binding.profile),
                serde_json::to_value(
                    settings::compact::encode_values(&update, &update.values).unwrap(),
                )
                .unwrap(),
            )
            .await;
        let appearance = notice(&mut hints, revision).await;
        let themed = observer
            .call("shell", "shell.props.get", json!({}))
            .await
            .unwrap();
        assert_eq!(themed["revision"], appearance["revision"]);
        let mut expected = props["panels"].clone();
        for edge in EDGES {
            assert_eq!(expected[edge]["settings_revision"], "2");
            expected[edge]["settings_revision"] = json!("3");
        }
        assert_eq!(themed["panels"], expected);
        // No dialog presenter exists in this PR: the idle seat is stable,
        // rather than a fictional dialog transition/publication oracle.
        assert_eq!(props["dialog"], json!({"occupied":false}));
        let again = observer
            .call("shell", "shell.props.get", json!({}))
            .await
            .unwrap();
        assert_eq!(
            again["revision"], themed["revision"],
            "a passive read must not revise state"
        );
        // The Bus oracle is independent of a loader or its retry timer.
        // Top is deliberately local: this publication oracle needs no settings write.
        revision = again["revision"].as_u64().unwrap();
        state
            .lock()
            .unwrap()
            .input("a", "top", PanelInput::SetMode(PanelMode::Pinned));
        let pinned = notice(&mut hints, revision).await;
        let at = state.lock().unwrap().started.elapsed() + Duration::from_secs(2);
        {
            let mut state = state.lock().unwrap();
            state.panel("a", "top").tick(at).unwrap();
            state
                .panel("a", "top")
                .apply(at, PanelInput::SetMode(PanelMode::Hidden))
                .unwrap();
            state.observe_panels();
        }
        let hiding = notice(&mut hints, pinned["revision"].as_u64().unwrap()).await;
        {
            let mut state = state.lock().unwrap();
            state
                .panel("a", "top")
                .tick(at + Duration::from_secs(1))
                .unwrap();
            state.observe_panels();
        }
        let unmapped = notice(&mut hints, hiding["revision"].as_u64().unwrap()).await;
        assert_eq!(unmapped["generation"], initial["generation"]);
        assert!(
            !state.lock().unwrap().panel_snapshot("o_a")["panels"]["top"]["mapped"]
                .as_bool()
                .unwrap()
        );
        worker.abort();
        forward.abort();
        observer_forward.abort();
    }

    #[test]
    fn native_output_leaf_and_row_events_update_percentage_geometry() {
        let mut state = State::new();
        state.outputs = json!({"o_z":{"name":"z","default":true,"width":1920,"height":1080}});
        state.preferences = Preferences::prepare(&crate::preferences::panels_of(&[
            ("shell.panels.left.enabled", json!(true)),
            ("shell.panels.left.width_pct", json!(40)),
        ]))
        .unwrap();
        let shared = Arc::new(Mutex::new(state));
        assert_eq!(
            shared.lock().unwrap().requested_px("z", "left"),
            Some(768.0)
        );
        topic(
            &shared,
            "comp",
            "comp.props.changed",
            &json!({"path":"outputs.o_z.width","new":2400}),
            false,
        );
        assert_eq!(
            shared.lock().unwrap().requested_px("z", "left"),
            Some(960.0)
        );
        topic(
            &shared,
            "comp",
            "comp.props.changed",
            &json!({"path":"outputs.o_z","new":null}),
            false,
        );
        assert!(shared.lock().unwrap().resolve_output(Some("z")).is_none());
        topic(
            &shared,
            "comp",
            "comp.props.changed",
            &json!({"path":"outputs.o_z","new":{"name":"z","default":true,"width":1920,"height":1080}}),
            false,
        );
        assert_eq!(
            shared.lock().unwrap().requested_px("z", "left"),
            Some(768.0)
        );
    }

    fn state() -> State {
        let mut state = State::new();
        state.outputs =
            json!({"o_a":{"name":"a","default":false},"o_z":{"name":"z","default":true}});
        state
            .contexts
            .insert(("a".into(), "bottom".into()), egui::Context::default());
        state
    }

    #[test]
    fn unknown_side_geometry_has_null_request() {
        let mut state = state();
        state.preferences = Preferences::prepare(&crate::preferences::panels_of(&[(
            "shell.panels.left.enabled",
            json!(true),
        )]))
        .unwrap();
        assert!(state.panel_snapshot("o_z")["panels"]["left"]["requested_px"].is_null());
    }

    #[test]
    fn default_precedes_first_context_and_removed_output_is_refused() {
        let mut state = state();
        assert_eq!(state.resolve_output(None).as_deref(), Some("o_z"));
        state.outputs["o_a"]["default"] = json!(true);
        assert_eq!(state.resolve_output(None).as_deref(), Some("o_a"));
        state.outputs["o_a"]["default"] = json!(false);
        let machines = state.panels.len();
        state.panel_snapshot("o_z");
        assert_eq!(state.panels.len(), machines, "read inserted panel machines");
        assert_eq!(
            state.resolve_output(Some("z")),
            state.resolve_output(Some("o_z"))
        );
        state.outputs.as_object_mut().unwrap().remove("o_z");
        assert!(state.resolve_output(Some("o_z")).is_none());
        assert_eq!(state.resolve_output(None).as_deref(), Some("o_a"));
    }

    #[test]
    fn shared_contract_rejects_original_list_and_invalid_cross_fields() {
        let mut state = state();
        state.observe_panels();
        let snapshot = state.panel_snapshot("o_z");
        assert!(valid(&snapshot));
        for (pointer, bad) in [
            ("/panels", json!([])),
            ("/revision", json!(1.5)),
            ("/panels/left/output", json!("o_a")),
            ("/panels/left/page", json!("missing")),
        ] {
            let mut changed = snapshot.clone();
            *changed.pointer_mut(pointer).unwrap() = bad;
            assert!(!valid(&changed), "{pointer}");
        }
    }

    #[test]
    fn revisions_track_discrete_changes_not_sliding_fraction_or_publications() {
        let mut state = state();
        state.observe_panels();
        let original = state.panel_revision;
        state.input("z", "left", PanelInput::SetMode(PanelMode::Pinned));
        let pinned = state.panel_revision;
        assert!(pinned > original);
        state
            .panel("z", "left")
            .tick(Duration::from_millis(50))
            .unwrap();
        state.observe_panels();
        let entering = state.panel_revision;
        state.panel_pending = false;
        state
            .panel("z", "left")
            .tick(Duration::from_millis(100))
            .unwrap();
        state.observe_panels();
        assert_eq!(state.panel_revision, entering);
        assert!(!state.panel_pending);
        state
            .panel("z", "left")
            .apply(
                Duration::from_millis(100),
                PanelInput::SetMode(PanelMode::Hidden),
            )
            .unwrap();
        state.observe_panels();
        let hiding = state.panel_revision;
        state.panel_pending = false;
        state
            .panel("z", "left")
            .tick(Duration::from_secs(2))
            .unwrap();
        state.observe_panels();
        assert!(state.panel_revision > hiding);
        assert!(state.panel_pending, "final mapped transition must publish");
        assert_ne!(state.panel_generation, State::new().panel_generation);
    }
}
