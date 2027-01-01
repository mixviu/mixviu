// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use crate::view::tests::content;

// Exercise the hidden controls too, including both sides of the editor's fork.
fn scenes(scales: &[f32], mut check: impl FnMut(&str, f32, &SceneUi, egui::FullOutput)) {
    let mut views = Vec::new();
    for name in [
        "toast",
        "notes",
        "volume",
        "calendar",
        "workspace-rename",
        "network",
        "editor",
        "installed",
        "fork",
    ] {
        let dir = match name {
            "installed" | "fork" => "editor",
            _ => name,
        };
        let source = std::fs::read_to_string(format!(
            "{}/../../share/scenes/{dir}/scene.mix",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        let header = |key: &str| {
            let row = source.lines().find(|s| s.starts_with(key)).unwrap();
            let value: Value = serde_json::from_str(&row[key.len()..]).unwrap();
            (row, value)
        };
        let (_, window) = header("window:");
        let (row, mut model) = header("model:");
        let actions = json!({"shown":[true,true,true,true],"labels":["OK","Later","Open","Stop"]});
        match name {
            "toast" => {
                model["shown"] = actions["shown"].clone();
                model["labels"] = actions["labels"].clone();
                model["summary"] = json!("Ready");
            }
            "notes" => {
                let mut note = actions;
                note["id"] = json!("one");
                note["cells"] = json!(["App", "Ready", ""]);
                model["rows"] = json!([note]);
                model["empty"] = json!(false);
                model["count"] = json!(1);
            }
            "volume" => {
                model["has_out"] = json!(true);
                model["has_in"] = json!(true);
                model["stream"]["shown"] = json!(true);
            }
            "network" => {
                for key in ["shown", "is_wifi", "has_undo"] {
                    model["edit"][key] = json!(true);
                }
            }
            "workspace-rename" => {
                model["cancel"] = json!("Cancel");
                model["save"] = json!("Save");
            }
            "editor" => {
                model["tpl"]["shown"] = json!(true);
                model["tpl"]["can_install"] = json!(true);
            }
            "installed" | "fork" => {
                model["view"] = json!("installed");
                model["selected"]["shown"] = json!(true);
                model["selected"]["has_behaviour"] = json!(true);
                model["selected"]["is_fork"] = json!(name == "fork");
            }
            _ => {}
        }
        let source = source.replace(row, &format!("model: {model}"));
        let content = content(&source, None, false);
        let size = vec2(
            window["w"].as_f64().unwrap() as f32,
            window["h"].as_f64().unwrap_or(864.) as f32,
        );
        for (i, &scale) in scales.iter().enumerate() {
            if views.len() == i {
                let look = crate::appearance::fixture("dark", f64::from(scale));
                let mut scene = SceneUi::with_look(content.clone(), look);
                let ctx = egui::Context::default();
                scene.setup(&ctx);
                views.push((scene, ctx));
            } else {
                views[i].0.update(SceneMessage::Replace(content.clone()));
            }
            let (scene, ctx) = &mut views[i];
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    if matches!(name, "installed" | "fork") && scale == 3.0 {
                        vec2(size.x, 820.0)
                    } else {
                        size
                    },
                )),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                ui.style_mut().animation_time = 0.0;
                scene.show(ui, &mut Vec::new());
            });
            output.textures_delta.clear();
            check(name, scale, scene, output);
        }
    }
}

#[test]
fn a_scene_button_paints_the_tuned_height_and_label() {
    let mut snapshot = crate::appearance::snapshot_of(settings::Desktop::default());
    snapshot
        .values
        .insert("tune.style.control".into(), json!(42));
    snapshot
        .values
        .insert("tune.style.body_size".into(), json!(15));
    let look = Arc::new(crate::appearance::build(&snapshot).unwrap());
    let source = "---\nscene: 1\nname: size\ncitizen: test\n---\n```mix\nroot: {widget: column, children: [save]}\nsave: {widget: button, label: Save}\n```\n";
    let mut scene = SceneUi::with_look(content(source, None, false), look);
    let ctx = egui::Context::default();
    scene.setup(&ctx);
    let mut output = ctx.run_ui(Default::default(), |ui| scene.show(ui, &mut Vec::new()));
    output.textures_delta.clear();
    let rect = scene.layout().nodes["save"];
    assert_eq!(rect.height(), 42.);
    assert!(output.shapes.iter().any(|shape| {
        matches!(&shape.shape, egui::Shape::Rect(r) if r.rect == rect && r.fill != egui::Color32::TRANSPARENT)
    }));
    assert!(output.shapes.iter().any(|shape| {
        matches!(&shape.shape, egui::Shape::Text(t) if t.galley.job.text == "Save"
            && t.galley.job.sections[0].format.font_id.size == 15.
            && rect.contains(t.pos + t.galley.size() * 0.5))
    }));
}

#[test]
fn shell_button_default_geometry() {
    use sha2::{Digest, Sha256};
    let mut moved = Vec::new();
    scenes(&[1.], |name, _, scene, output| {
        let mut hash = Sha256::new();
        for item in &scene.layout().placed {
            let r = item.rect;
            for v in [r.left(), r.top(), r.right(), r.bottom()] {
                hash.update(v.to_le_bytes());
            }
        }
        for shape in output.shapes {
            if let egui::Shape::Text(t) = shape.shape {
                hash.update(t.pos.x.to_le_bytes());
                hash.update(t.pos.y.to_le_bytes());
            }
        }
        // All placed edges and painted text origins in draw order at comfortable density.
        let expected = match name {
            // The toast and Notes cards share their inset and body font.
            "toast" => "0a8d984c8864442d72f57b30f519605bb6a8f0e93fc26b2d3a34c1d4f5ae10eb",
            "notes" => "56fff75a11dbbb89ee4ba70450c6fce1da0f4206f742c9549ade3e077d27366f",
            // Volume uses the shared card inset and shows the device name once.
            "volume" => "8a7665fef20169b789d8fe5717b4242068e2351eaca3156de8cbff2ad98b0b12",
            // Calendar reserves the popup scrollbar allowance at the trailing edge.
            "calendar" => "159899d4897c04b423d6ef5f5df938a4cf9592ca7008f840f36c01fe65aadb68",
            "workspace-rename" => {
                "87444bbd829516e6d3376d4f3c488bf250333f76bc177023468bccc4a066edd5"
            }
            // Network's empty message now uses the wrapped-text layout.
            "network" => "51712eb94455f1d059440fa1f14c212d9c16b0a7d8fe54be7b8966f1ec187729",
            "editor" => "9b990b9ef08af61d80dc30bf9674093e2886cda00c4345d7c10530aa4bfd013d",
            "installed" => "c2eda3d44484aae142a0df3e794c78e4325c4143c17fc491623b0c240aef1348",
            "fork" => "d9f6bbe05bb43f403a8c08a09a7c4428b46d741db1d0c49b5a3b30366bb0980a",
            _ => unreachable!(),
        };
        let hash = format!("{:x}", hash.finalize());
        if hash != expected {
            moved.push(format!("{name}: {hash}"));
        }
    });
    assert!(moved.is_empty(), "{moved:#?}");
}

#[test]
fn shell_button_labels_fit() {
    let mut failures = Vec::new();
    scenes(&[1., 1.5, 2., 3., 0.5], |name, scale, scene, output| {
        let placed = &scene.layout().placed;
        let mut seen = 0;
        for (i, item) in placed.iter().enumerate() {
            for other in &placed[..i] {
                assert!(
                    item.parent != other.parent || !item.rect.intersect(other.rect).is_positive(),
                    "{name} {scale} {item:?} overlaps {other:?}"
                );
            }
            let node = node_of(scene, item).unwrap();
            if node.family != "button" {
                continue;
            }
            let label = item.button.as_ref().unwrap().label();
            if label.is_empty() {
                continue;
            }
            seen += 1;
            let case = format!("{name} {scale} {label} {:?}", item.rect);
            let Some((text, clip)) = output.shapes.iter().find_map(|s| {
                let egui::Shape::Text(t) = &s.shape else {
                    return None;
                };
                (t.galley.job.text == label && item.rect.contains(t.pos + t.galley.size() * 0.5))
                    .then_some((t, s.clip_rect))
            }) else {
                failures.push(format!("{case} missing"));
                continue;
            };
            let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
            if !item.rect.contains_rect(ink) || !clip.contains_rect(ink) {
                failures.push(format!("{case} ink {ink:?} clip {clip:?}"));
            }
            let size = (scene.theme().style().body_size * f64::from(scale)) as f32;
            assert_eq!(
                text.galley.job.sections[0].format.font_id.size, size,
                "{case}"
            );
        }
        let expected = match name {
            "toast" | "network" => 4,
            "notes" => 5,
            "volume" => 9,
            "calendar" => 2,
            "workspace-rename" => 2,
            "editor" => 5,
            "installed" | "fork" => 14,
            _ => unreachable!(),
        };
        assert_eq!(seen, expected, "{name} at {scale}");
    });
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn network_panel_text_fits() {
    const SOURCE: &str = include_str!("../../../../../share/scenes/network/scene.mix");
    const IPV4: &str = "192.0.2.10/24";
    const IPV6: &str = "2001:db8:abcd:1234:5678:9abc:def0:1234/64";
    let model_line = SOURCE
        .lines()
        .find(|line| line.starts_with("model:"))
        .unwrap();
    let mut model: Value = serde_json::from_str(&model_line["model:".len()..]).unwrap();
    model["count"] = json!("5 interfaces");
    model["summary"] = json!("Connected via example0 (Ethernet)");
    model["gateway"] = json!("192.0.2.1 on example0");
    model["has_gateway"] = json!(true);
    model["dns"] = json!("192.0.2.53, 2001:db8::53");
    model["has_dns"] = json!(true);
    model["note"] = json!("Showing kernel state only");
    model["has_note"] = json!(true);
    model["hostd_note"] = json!("Host configuration is available");
    model["has_hostd_note"] = json!(true);
    model["new_tunnels"] = json!([{
        "id": "wg_example", "cells": [], "label": "New tunnel: wg0"
    }]);
    model["has_new_tunnels"] = json!(true);
    model["empty"] = json!(false);
    model["rows"] = json!([
        {"id":"one", "cells":[], "display_name":"example1", "sub":"Ethernet · up",
         "address_lines":[IPV4],
         "editable":false, "has_detail":false, "background":"panel.raised"},
        {"id":"two", "cells":[], "display_name":"example2", "sub":"Virtual · up",
         "address_lines":[IPV4, IPV6], "editable":true, "cta":"Configure",
         "has_detail":true, "detail":"default route · networkd: configured",
         "background":"panel.raised"},
        {"id":"three", "cells":[], "display_name":"example3", "sub":"Ethernet · down",
         "address_lines":[IPV4, IPV6], "editable":false, "has_detail":false,
         "background":"panel.raised"},
        {"id":"four", "cells":[], "display_name":"example4", "sub":"Ethernet · up",
         "address_lines":[IPV4, "192.0.2.11/24", IPV6, "2001:db8::7/64"], "address_more":"+2 more",
         "editable":false, "has_detail":false, "background":"panel.raised"},
        {"id":"no-address", "cells":[], "display_name":"example5", "sub":"Ethernet · down",
         "address_lines":[],
         "editable":false, "has_detail":false, "background":"panel.raised"}
    ]);
    let mut cases = vec![("default", content(SOURCE, None, false))];
    for (case, editor) in [
        ("link", "link"),
        ("wg", "wg"),
        ("wifi", "wifi"),
        ("empty wifi", "wifi"),
    ] {
        let edit = &mut model["edit"];
        for kind in ["link", "wg", "wifi"] {
            edit[format!("is_{kind}")] = json!(editor == kind);
        }
        edit["title"] = json!(format!("Configure {editor}"));
        edit["shown"] = json!(true);
        edit["is_static"] = json!(editor == "link");
        edit["has_pubkey"] = json!(editor == "wg");
        edit["wg_pubkey"] = json!("abcdefghijklmnopqrstuvwxyz0123456789ABCDEF=");
        edit["has_networks"] = json!(case == "wifi");
        edit["show_pass"] = json!(case == "wifi");
        edit["pass_value"] = json!("");
        edit["has_undo"] = json!(editor != "wifi");
        edit["has_note"] = json!(true);
        edit["note"] = json!("Configuration will be kept once the link has come up.");
        if case == "wifi" {
            edit["networks"] = json!([{
                "id":"ssid_example", "cells":[], "ssid":"Example wireless network",
                "info":"WPA2 · −70 dBm", "background":"panel.raised"
            }]);
        }
        if case == "empty wifi" {
            edit["networks"] = json!([]);
            edit["has_no_networks"] = json!(true);
            edit["no_networks"] =
                json!("No wireless networks were found. Scan again to refresh the list.");
            model["rows"] = json!([]);
            model["empty"] = json!(true);
            model["empty_text"] =
                json!("No network interfaces are available on this system right now.");
        }
        let source = SOURCE.replace(model_line, &format!("model: {model}"));
        cases.push((case, content(&source, None, false)));
    }
    let matches_text = |label: &str, painted: &str, wraps: bool| {
        let prefix = painted.strip_suffix('…').unwrap_or(painted);
        painted == label
            || (!matches!(label, "DNS" | "Default route" | "Close" | "Configure")
                && !prefix.is_empty()
                && ((painted != prefix && label.starts_with(prefix))
                    || (wraps && label.contains(prefix))))
    };
    assert!(!matches_text("Network", "…", false));
    assert!(!matches_text("Network", "…", true));
    for label in ["DNS", "Default route", "Close", "Configure"] {
        assert!(!matches_text(label, &format!("{}…", &label[..1]), false));
    }
    assert!(matches_text("Network", "Net…", false));
    let mut failures = Vec::new();
    for scale in [1., 1.5, 2., 3.] {
        let look = crate::appearance::fixture("dark", scale);
        let ctx = egui::Context::default();
        let mut scene = SceneUi::with_look(cases[0].1.clone(), look);
        scene.setup(&ctx);
        for (editor, content) in &cases {
            let case = format!("{editor} at {scale}");
            scene.update(SceneMessage::Replace(content.clone()));
            // Leave room to inspect every row's ink in one pass. The shipped
            // scene's scroll behaviour is covered separately.
            let panel = Rect::from_min_size(egui::Pos2::ZERO, vec2(400., 4000.));
            let input = egui::RawInput {
                screen_rect: Some(panel),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                ui.style_mut().animation_time = 0.0;
                scene.show(ui, &mut Vec::new());
            });
            output.textures_delta.clear();
            let placed = &scene.layout().placed;
            let populated = matches!(*editor, "link" | "wg" | "wifi");
            if populated {
                let nodes = &scene.layout().nodes;
                assert_eq!(nodes["n_route_v"].left(), nodes["n_dns_v"].left(), "{case}");
                assert_eq!(nodes["n_route_v"].top(), nodes["n_route_l"].top(), "{case}");
                assert_eq!(nodes["n_dns_v"].top(), nodes["n_dns_l"].top(), "{case}");
                let no_address = placed
                    .iter()
                    .find(|item| item.id == "n_row" && item.key.contains("#no-address/"))
                    .expect("no-address card is placed");
                if placed.iter().any(|item| {
                    item.key.starts_with(&no_address.key) && item.id.starts_with("n_addr")
                }) {
                    failures.push(format!("{case}: no-address card has an address slot"));
                }
            }
            if populated && scale == 1. {
                eprintln!(
                    "{case}: {:?}",
                    placed
                        .iter()
                        .filter(|item| matches!(
                            item.id.as_str(),
                            "n_row" | "f_row" | "n_newwg_btn" | "e_dhcp" | "e_static" | "w_hs"
                        ))
                        .map(|item| (&item.id, item.rect))
                        .collect::<Vec<_>>()
                );
            }
            let mut address_lines = Vec::new();
            let mut capped_lines = 0;
            let mut empty_lines = 0;
            let mut no_network_lines = 0;
            let mut checked = vec![false; output.shapes.len()];
            let mut ink_rects = Vec::new();
            for (i, item) in placed.iter().enumerate() {
                for sibling in &placed[..i] {
                    if item.parent == sibling.parent
                        && item.rect.intersect(sibling.rect).is_positive()
                    {
                        failures.push(format!("{case}: {} overlaps {}", item.key, sibling.key));
                    }
                }
                if item.cell {
                    continue;
                }
                let node = node_of(&scene, item).unwrap();
                let label = match node.family.as_str() {
                    "text" => port_text(node, "text"),
                    "button" => port_text(node, "label"),
                    "field" => port_text(node, "placeholder"),
                    _ => continue,
                };
                if label.is_empty() {
                    continue;
                }
                let mut found = false;
                for (shape, checked) in output.shapes.iter().zip(&mut checked) {
                    let egui::Shape::Text(text) = &shape.shape else {
                        continue;
                    };
                    let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                    if !ink.is_positive() || *checked {
                        continue;
                    }
                    let painted = text.galley.job.text.as_str();
                    if !matches_text(label, painted, flag(node, "wrap"))
                        || !item.rect.contains(text.pos + text.galley.size() * 0.5)
                    {
                        continue;
                    }
                    *checked = true;
                    found = true;
                    // Taffy rounds boxes to whole pixels. Check the ink
                    // strictly at painted rows, click cells and the clip.
                    let rounding = vec2(0., 1.);
                    if !item.rect.expand2(rounding).contains_rect(ink)
                        || !shape.clip_rect.contains_rect(ink)
                        || !panel.contains_rect(ink)
                    {
                        failures.push(format!(
                            "{case}: {} ink {ink:?} outside {:?}",
                            item.key, item.rect
                        ));
                    }
                    let mut parent = item.parent.as_ref();
                    while let Some(key) = parent {
                        let ancestor = placed.iter().find(|ancestor| &ancestor.key == key).unwrap();
                        let painted_box = node_of(&scene, ancestor)
                            .is_some_and(|node| !port_text(node, "background").is_empty());
                        let bounds = if ancestor.cell || painted_box {
                            ancestor.rect
                        } else {
                            ancestor.rect.expand2(rounding)
                        };
                        if !bounds.contains_rect(ink) {
                            failures.push(format!(
                                "{case}: {} ink {ink:?} outside {}",
                                item.key, ancestor.key
                            ));
                        }
                        parent = ancestor.parent.as_ref();
                    }
                    for (other, rect) in &ink_rects {
                        if ink.intersect(*rect).is_positive() {
                            failures.push(format!("{case}: {} ink overlaps {other}", item.key));
                        }
                    }
                    ink_rects.push((&item.key, ink));
                    if item.key.contains("#two/") && (label.starts_with(IPV4) || label == IPV6) {
                        address_lines.push(painted);
                    }
                    if item.key.contains("#four/") && item.id.starts_with("n_addr_") {
                        capped_lines += 1;
                    }
                    if item.id == "n_empty" {
                        empty_lines += 1;
                    }
                    if item.id == "f_none" {
                        no_network_lines += 1;
                    }
                }
                if !found {
                    failures.push(format!("{case}: missing {label:?} in {}", item.key));
                }
            }
            for (shape, checked) in output.shapes.iter().zip(checked) {
                if let egui::Shape::Text(text) = &shape.shape
                    && text.galley.mesh_bounds.is_positive()
                    && !checked
                {
                    failures.push(format!(
                        "{case}: unassigned ink for {:?}",
                        text.galley.job.text
                    ));
                }
            }
            if populated
                && (address_lines.len() != 2
                    || (scale <= 1.5 && address_lines[0] != IPV4)
                    || (scale >= 2. && !address_lines[1].ends_with('…')))
            {
                failures.push(format!(
                    "{case}: expected two address lines, got {address_lines:?}"
                ));
            }
            if populated && capped_lines != 5 {
                failures.push(format!(
                    "{case}: expected four addresses and the overflow line"
                ));
            }
            if *editor == "empty wifi" {
                let minimum_lines = if scale >= 2. { 2 } else { 1 };
                if empty_lines < minimum_lines {
                    failures.push(format!("{case}: empty panel message did not fit"));
                }
                if no_network_lines < minimum_lines {
                    failures.push(format!("{case}: no-networks message did not fit"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}
