// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! Draw and hit-test a laid-out scene: each node at exactly the rectangle
//! [`super::flex`] gave it, parents before children (so a control inside a
//! clickable row takes its own press), rows of a scrolling list offset by
//! its scroll and clipped to its box.

use std::sync::Arc;

use design::InteractionState;
use egui::{
    Align2, Color32, FontFamily, FontId, Id, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2,
};
use scene::Node;
use serde_json::{Value, json};

use super::flex::{Placed, Source};
use super::{
    Route, SceneMessage, SceneUi, TITLEBAR, button_key, colour, field_id, flag, hex, linear, number,
};
use crate::templates::text as port_text;

fn contrast(a: Color32, b: Color32) -> f32 {
    let luminance = |c: Color32| {
        let c = egui::Rgba::from(c);
        0.2126 * c.r() + 0.7152 * c.g() + 0.0722 * c.b()
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

// Search tint first, then the smallest accent-to-ink adjustment at that tint.
// A 0.1% tint grid avoids skipping the first quantised visible fill. In
// particular, a faint accent must not get stuck at the old 20% fallback.
fn selection_tint(
    background: Color32,
    foreground: Color32,
    hover: Color32,
    accent: Color32,
    light: bool,
) -> (Color32, f32, u32) {
    for step in if light { 200 } else { 350 }..=1000 {
        let tint = step as f32 / 1000.0;
        for adjustment in 0..=100 {
            let candidate = accent.lerp_to_gamma(foreground, adjustment as f32 / 100.0);
            let fill = background.lerp_to_gamma(candidate, tint);
            if contrast(background, fill) >= 1.2
                && contrast(background, fill) > contrast(background, hover)
                && contrast(hover, fill) >= 1.1
            {
                return (candidate, tint, adjustment);
            }
        }
    }
    unreachable!("opaque panel ink clears selection floors against its hover")
}

// Semantic scene colours resolve at paint time, so a session update also
// recolours cached task/tray rows without a behaviour restart or model rebuild.
pub(super) fn scene_colour(theme: &toolkit::Theme, role: &str) -> Option<Color32> {
    if !role.starts_with("panel.") {
        return hex(role);
    }
    // Keep only the current theme; theme equality includes custom sources and
    // overlays, so changing either invalidates every cached semantic colour.
    thread_local! {
        static CACHE: std::cell::RefCell<Option<(toolkit::Theme, std::collections::HashMap<String, Color32>)>> = const { std::cell::RefCell::new(None) };
    }
    CACHE.with_borrow_mut(|cache| {
        if cache.as_ref().is_none_or(|(saved, _)| saved != theme) {
            *cache = Some((theme.clone(), Default::default()));
        }
        let (_, colours) = cache.as_mut().unwrap();
        if let Some(colour) = colours.get(role) {
            return Some(*colour);
        }
        let colour = resolve_scene_colour(theme, role)?;
        colours.insert(role.to_owned(), colour);
        Some(colour)
    })
}

fn scheme_accent(theme: &toolkit::Theme) -> Color32 {
    theme.accent().map_or_else(
        || colour(crate::appearance::page(theme, false).primary.surface),
        |c| {
            let [r, g, b, _] = c.to_srgba8();
            Color32::from_rgb(r, g, b)
        },
    )
}

fn resolve_scene_colour(theme: &toolkit::Theme, role: &str) -> Option<Color32> {
    // Settings scheme previews resolve the named scheme in the current mode.
    if let Some(name) = role.strip_prefix("panel.accent.") {
        // The snapshot carries a fallback for schemes newer than this binary.
        let (name, fallback) = name.split_once('.').unwrap_or((name, ""));
        let Some(scheme) = design::Scheme::ALL.into_iter().find(|s| s.name() == name) else {
            return hex(fallback);
        };
        let preview = toolkit::Theme::for_context(design::DesignContext {
            scheme,
            mode: theme.mode(),
            ..Default::default()
        });
        return Some(scheme_accent(&preview));
    }
    // The same surface app pages use (`page(theme, false)`: base is the
    // secondary pair), so every piece of furniture and every app agree:
    // dark grey in dark mode, light grey (never white) in light mode.
    let palette = crate::appearance::page(theme, false);
    let background = colour(palette.base.surface);
    // Use the resolved scheme/user accent; the primary pair can be neutral.
    let accent = theme.accent().map_or(colour(palette.primary.surface), |c| {
        let [r, g, b, _] = c.to_srgba8();
        Color32::from_rgb(r, g, b)
    });
    let readable = |surface, foreground| {
        if contrast(surface, foreground) >= 4.5 {
            foreground
        } else if contrast(surface, Color32::BLACK) >= contrast(surface, Color32::WHITE) {
            Color32::BLACK
        } else {
            Color32::WHITE
        }
    };
    let foreground = readable(background, colour(palette.base.foreground));
    // Keep main’s stronger hover baseline, with the selection visibility floor.
    let hover_strength = 0.16;
    let hover = (0..=100)
        .map(|i| background.lerp_to_gamma(foreground, hover_strength + i as f32 / 1000.0))
        .find(|fill| contrast(background, *fill) >= 1.25)
        .unwrap_or_else(|| background.lerp_to_gamma(foreground, hover_strength));
    let (selection_accent, tint, _) = selection_tint(
        background,
        foreground,
        hover,
        accent,
        theme.mode() == design::Mode::Light,
    );
    let selected = background.lerp_to_gamma(selection_accent, tint);
    let selected_hover = background.lerp_to_gamma(selection_accent, (tint + 0.04).min(1.0));
    // Near the accent endpoint, byte rounding can erase the hover step.
    let selected_hover = (0..=100)
        .map(|i| selected_hover.lerp_to_gamma(foreground, i as f32 / 100.0))
        .find(|fill| contrast(background, *fill) > contrast(background, selected))
        .unwrap_or(foreground);
    let raised = background.lerp_to_gamma(foreground, 0.06);
    let accent_soft = background.lerp_to_gamma(accent, 0.12);
    // Status ink keeps the dictionary hue, moving towards panel ink only
    // as far as needed to remain readable on every furniture surface.
    let status = |name: &str, fallback: Color32| {
        let source = if name == "accent" {
            None // The resolved accent supplies accent ink, as well as selection.
        } else if name == "success" {
            theme
                .dictionary()
                .colours
                .primitives
                .get("status.success")
                .copied()
        } else {
            theme.dictionary().chrome.as_ref().and_then(|c| c.get(name))
        };
        let source = source.map_or(fallback, linear);
        (0..=100)
            .map(|i| source.lerp_to_gamma(foreground, i as f32 / 100.0))
            .find(|ink| {
                [background, raised, hover, accent_soft]
                    .into_iter()
                    .all(|surface| contrast(surface, *ink) >= 4.5)
            })
            .unwrap_or(foreground)
    };
    match role {
        "panel.background" => Some(background),
        "panel.raised" => Some(raised),
        "panel.border" => Some(colour(palette.border)),
        "panel.accent" => Some(status("accent", accent)),
        "panel.accent-soft" => Some(accent_soft),
        "panel.warning" => Some(status("warning", foreground)),
        "panel.danger" => Some(status("danger", colour(palette.destructive.surface))),
        "panel.success" => Some(status("success", foreground)),
        "panel.hover" => Some(hover),
        "panel.foreground" => Some(foreground),
        // As faint as stays readable on both the panel and its hover.
        "panel.muted" => Some(
            [0.25, 0.2, 0.15, 0.1, 0.05]
                .into_iter()
                .map(|t| foreground.lerp_to_gamma(background, t))
                .find(|m| {
                    [background, raised, hover, accent_soft]
                        .into_iter()
                        .all(|surface| contrast(surface, *m) >= 4.5)
                })
                .unwrap_or(foreground),
        ),
        "panel.selected" => Some(selected),
        "panel.selected-hover" => Some(selected_hover),
        "panel.selected-foreground" => Some(
            (0..=100)
                .map(|i| accent.lerp_to_gamma(foreground, i as f32 / 100.0))
                .find(|ink| {
                    [selected, selected_hover]
                        .into_iter()
                        .all(|surface| contrast(surface, *ink) >= 4.5)
                })
                .unwrap_or(foreground),
        ),
        _ => None,
    }
}

/// The font a scene text draws in: the session's body or display face,
/// or the independent mono face.
pub(crate) fn font(size: f32, mono: bool, bold: bool) -> FontId {
    let family = if mono {
        FontFamily::Monospace
    } else if bold {
        FontFamily::Name(toolkit::fonts::HEADING.into())
    } else {
        FontFamily::Proportional
    };
    FontId::new(size, family)
}

/// The node a placement draws, from the document or its row instance.
fn node_of<'a>(scene: &'a SceneUi, placed: &Placed) -> Option<&'a Node> {
    match &placed.source {
        Source::Tree => scene.content.tree.nodes.get(&placed.id),
        Source::Row { list, item } => {
            if placed.cell {
                scene.content.tree.nodes.get(list)
            } else {
                scene
                    .content
                    .lists
                    .get(list)?
                    .instances
                    .get(item)?
                    .get(&placed.id)
            }
        }
    }
}

/// The route an interaction on `placed` takes: its own node's in the
/// document, the list's (with the row item) inside a row.
fn route_of(scene: &SceneUi, placed: &Placed, node: &Node) -> Arc<Route> {
    let tree = &scene.content.tree;
    match &placed.source {
        Source::Tree => Arc::new(Route::new(tree, &placed.id, node)),
        Source::Row { list, item } => {
            let list_node = tree.nodes.get(list).unwrap_or(node);
            let mut route = Route::new(tree, list, list_node);
            route.item = crate::templates::rows(list_node)
                .iter()
                .find(|row| row["id"].as_str() == Some(item.as_str()))
                .cloned();
            Arc::new(route)
        }
    }
}

/// Keep the start of a line and end it with an ellipsis within its layout box.
pub(super) fn elide_end(ui: &Ui, text: &str, font: &FontId, width: f32) -> String {
    let fits = |s: &str| {
        ui.fonts_mut(|fonts| {
            fonts
                .layout_no_wrap(s.to_owned(), font.clone(), Color32::WHITE)
                .size()
                .x
        }) <= width
    };
    if fits(text) {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut keep = chars.len();
    while keep > 0 {
        keep -= 1;
        let candidate: String = chars[..keep].iter().chain(std::iter::once(&'…')).collect();
        if fits(&candidate) {
            return candidate;
        }
    }
    if fits("…") {
        "…".into()
    } else {
        String::new()
    }
}

fn routed(
    scene: &SceneUi,
    item: &Placed,
    node: &Node,
    port: &str,
    kind: &str,
    pointer: bool,
) -> Option<SceneMessage> {
    let route = route_of(scene, item, node);
    let command = if port == "on_click" {
        route.click.clone()?
    } else {
        node.ports.get(port)?.as_str()?.to_owned()
    };
    let mut body = json!({"scene":route.scene,"node":route.node,"kind":kind});
    if let Some(item) = &route.item {
        body["item"] = item.clone();
    }
    if pointer {
        body["activation"] = json!("pointer");
    }
    Some(SceneMessage::Event(route.citizen.clone(), command, body))
}
/// Paint the whole scene and collect its interactions.
pub(crate) fn paint(scene: &mut SceneUi, ui: &mut Ui, emit: &mut Vec<SceneMessage>) {
    let mut motion = std::mem::take(&mut scene.motion);
    motion.begin(ui);
    let full = ui.max_rect();
    let palette = scene.palette();
    let page = colour(palette.base.surface);
    let ink = colour(palette.base.foreground);
    let framed = scene.content.frame.is_some();
    // Chrome-less scenes own their background, including its alpha/radius.
    if scene
        .content
        .tree
        .window
        .as_ref()
        .and_then(|w| w.get("chrome"))
        .and_then(Value::as_bool)
        != Some(false)
    {
        ui.painter().rect_filled(full, 0.0, page);
    }
    if let Some(frame) = scene.content.frame.clone() {
        paint_frame(scene, ui, full, &frame.title, emit);
    }
    // Scroll the lists under the pointer, and keep every offset inside its
    // list's current content (rows removed, box grown) or drop it with the
    // list.
    let pointer = ui.ctx().input(|input| input.pointer.hover_pos());
    let wheel = ui.ctx().input(|input| input.smooth_scroll_delta.y);
    let lists = &scene.layout.lists;
    scene.scroll.retain(|id, _| lists.contains_key(id));
    for (id, list) in lists {
        let most = (list.content_height - list.rect.height()).max(0.0);
        if wheel != 0.0 && pointer.is_some_and(|at| list.rect.contains(at)) {
            let offset = scene.scroll.entry(id.clone()).or_insert(0.0);
            *offset -= wheel;
        }
        if let Some(offset) = scene.scroll.get_mut(id) {
            *offset = offset.clamp(0.0, most);
        }
    }
    let placed = scene.layout.placed.clone();
    let styles = scene.text_styles();
    // The textures this pass draws; the rest are dropped after it (egui
    // frees them, and the painter retires them a pass later).
    let mut drawn = std::collections::BTreeSet::new();
    // The innermost hovered node that has a tip (children paint after
    // their parents, so a later hit replaces an earlier one).
    let mut tip_candidate: Option<super::tip::Candidate> = None;
    let mut layers = std::collections::BTreeMap::new();
    let mut opacities = std::collections::BTreeMap::<String, f64>::new();
    let mut disabled = std::collections::BTreeSet::new();
    for item in &placed {
        let Some(node) = node_of(scene, item) else {
            continue;
        };
        let mut node = node.clone();
        let motion_enabled = node.ports.get("motion") != Some(&serde_json::Value::Bool(false))
            && !item.parent.as_ref().is_some_and(|p| disabled.contains(p));
        if !motion_enabled {
            disabled.insert(item.key.clone());
        }
        for prop in ["color", "background", "hover"] {
            if let Some(target) = node.ports.get(prop).cloned() {
                let value = toolkit::scene_motion::value(
                    ui.ctx(),
                    &item.key,
                    prop,
                    &target,
                    node.ports.get("transition"),
                    motion_enabled,
                );
                node.ports.insert(prop.into(), value);
            }
        }
        // A row of a scrolling list moves with its scroll and stays in its box.
        let (rect, clip) = match item
            .in_list
            .as_ref()
            .and_then(|list| scene.layout.lists.get(list).map(|b| (list, b)))
        {
            Some((list, boxed)) => {
                let offset = scene.scrolled(list);
                (item.rect.translate(vec2(0.0, -offset)), boxed.rect)
            }
            None => (item.rect, full),
        };
        let visible = rect.intersect(clip);
        if !visible.is_positive() && !(rect.width() == 0.0 || rect.height() == 0.0) {
            motion.keep_unpainted(&item.key);
            continue;
        }
        let mut base = ui.new_child(
            egui::UiBuilder::new()
                .id_salt((&item.key, "motion-host"))
                .layer_id(
                    item.parent
                        .as_ref()
                        .and_then(|p| layers.get(p))
                        .copied()
                        .unwrap_or(ui.layer_id()),
                ),
        );
        let offset = toolkit::scene_motion::value(
            base.ctx(),
            &item.key,
            "offset",
            node.ports
                .get("offset")
                .unwrap_or(&serde_json::json!([0., 0.])),
            node.ports.get("transition"),
            motion_enabled,
        );
        let inherited_motion = scene
            .content
            .tree
            .nodes
            .get("root") // Conventional scene root id.
            .and_then(|n| n.ports.get("enter"))
            .filter(|v| {
                v.as_str()
                    .or_else(|| v.get("preset").and_then(Value::as_str))
                    == Some(toolkit::scene_motion::MENU_PRESET)
            })
            .cloned()
            .unwrap_or_else(|| serde_json::json!("fade"));
        let mut capture = motion.capture(
            &base,
            &item.key,
            item.parent.as_deref(),
            node.ports.get("enter").or(if item.cell {
                Some(&inherited_motion)
            } else {
                None
            }),
            node.ports.get("exit").or(if item.cell {
                Some(&inherited_motion)
            } else if item.parent.as_ref().is_some_and(|p| layers.contains_key(p))
                || node.ports.contains_key("offset")
            {
                Some(&serde_json::Value::Null)
            } else {
                None
            }),
            motion_enabled,
        );
        let offset = [
            offset[0].as_f64().unwrap_or(0.),
            offset[1].as_f64().unwrap_or(0.),
        ];
        let layer = motion
            .layer(&base, &mut capture, rect, offset)
            .or_else(|| toolkit::scene_motion::offset_layer(&base, &item.key, offset));
        let mut child = base.new_child(
            egui::UiBuilder::new()
                .id_salt(&item.key)
                .layer_id(layer.unwrap_or(base.layer_id())),
        );
        let ui = &mut child;
        layers.insert(item.key.clone(), ui.layer_id());
        let painter = ui.painter().with_clip_rect(clip);
        let id = Id::unique(("scene-node", &item.key));
        if item.cell {
            // The whole row is the list's click target (Quoin's ClickRow).
            let response = ui.interact(visible, id, Sense::click());
            if response.clicked() {
                emit.push(SceneMessage::Click(route_of(scene, item, &node)));
            }
            if response.secondary_clicked() {
                let route = route_of(scene, item, &node);
                if route.context.is_some() {
                    emit.push(SceneMessage::Context(route));
                }
            }
            motion.painted(ui, capture, rect);
            continue;
        }
        let start = ui.ctx().graphics_mut(|g| g.entry(ui.layer_id()).next_idx());
        (|| {
            match node.family.as_str() {
                "column" | "row" => {
                    let normal = scene_colour(&scene.theme(), port_text(&node, "background"));
                    let hover = scene_colour(&scene.theme(), port_text(&node, "hover")).or(normal);
                    // Selected labels use their paired ink. A generic hover
                    // surface must not replace that ink's contrasting fill.
                    let hover = if normal == scene_colour(&scene.theme(), "panel.selected")
                        && hover == scene_colour(&scene.theme(), "panel.hover")
                    {
                        scene_colour(&scene.theme(), "panel.selected-hover")
                    } else {
                        hover
                    };
                    let radius = number(&node, "radius").unwrap_or(0.0);
                    let clickable = node.ports.contains_key("on_click")
                        || node.ports.contains_key("on_hover")
                        || node.ports.contains_key("on_leave")
                        || node.ports.contains_key("on_context")
                        || item.source != Source::Tree;
                    let tip = node
                        .ports
                        .get("tooltip")
                        .and_then(super::tip::Tip::from_port);
                    let hovered = if clickable || hover != normal || tip.is_some() {
                        let response = ui.interact(
                            visible,
                            id,
                            if clickable {
                                Sense::click()
                            } else {
                                Sense::hover()
                            },
                        );
                        let on_press =
                            node.ports.get("activate_on_press") == Some(&Value::Bool(true));
                        let press_key = id.with("press-emitted");
                        let released =
                            ui.input(|i| i.pointer.button_released(egui::PointerButton::Primary));
                        let suppress = ui.ctx().data_mut(|d| {
                            released && d.remove_temp::<bool>(press_key).unwrap_or(false)
                        });
                        if on_press
                            && response.hovered()
                            && ui.input(|i| i.pointer.primary_pressed())
                            && let Some(event) =
                                routed(scene, item, &node, "on_click", "click", true)
                        {
                            emit.push(event);
                            ui.ctx().data_mut(|d| d.insert_temp(press_key, true));
                        } else if clickable && response.clicked() && !suppress {
                            emit.push(SceneMessage::Click(route_of(scene, item, &node)));
                        }
                        let was = ui.ctx().data_mut(|d| {
                            let key = id.with("hover-enter");
                            let was = d.get_temp::<bool>(key).unwrap_or(false);
                            d.insert_temp(key, response.hovered());
                            was
                        });
                        // Drag-over is remembered; release alone is not a new visit.
                        if response.hovered() && !was && !ui.input(|i| i.pointer.any_down()) {
                            emit.extend(routed(scene, item, &node, "on_hover", "hover", false));
                        }
                        if was && !response.hovered() {
                            emit.extend(routed(scene, item, &node, "on_leave", "leave", false));
                        }
                        // In a list row the route (and its on_context) is the list's.
                        if clickable && response.secondary_clicked() {
                            let route = route_of(scene, item, &node);
                            if route.context.is_some() {
                                emit.push(SceneMessage::Context(route));
                            }
                        }
                        response.hovered()
                    } else {
                        false
                    };
                    if hovered && let Some(tip) = tip {
                        tip_candidate = Some(super::tip::Candidate {
                            key: item.key.clone(),
                            rect: visible,
                            tip,
                        });
                    }
                    if let Some(fill) = if hovered { hover } else { normal } {
                        let mut background_rect = rect;
                        if let Some(a) = node
                            .ports
                            .get("background_inset")
                            .and_then(serde_json::Value::as_array)
                            .filter(|a| a.len() == 4)
                        {
                            let v: Vec<f32> = a
                                .iter()
                                .map(|v| (v.as_f64().unwrap_or(0.).clamp(0., 1e6)) as f32)
                                .collect();
                            background_rect.min += egui::vec2(v[3], v[0]);
                            background_rect.max -= egui::vec2(v[1], v[2]);
                            background_rect.max = background_rect.max.max(background_rect.min);
                        }
                        painter.rect_filled(background_rect, radius, fill);
                    }
                }
                "text" => {
                    let mono = flag(&node, "mono");
                    let style = if mono { styles.mono } else { styles.ui };
                    let size = style.size(number(&node, "size"));
                    let font = font(size, mono, flag(&node, "bold"));
                    let colour =
                        scene_colour(&scene.theme(), port_text(&node, "color")).unwrap_or(ink);
                    let mut text = port_text(&node, "text").to_owned();
                    if flag(&node, "wrap") {
                        let lines = super::flex::wrap_text(
                            &text,
                            rect.width(),
                            number(&node, "max_lines").unwrap_or(3.0) as usize,
                            &|s| {
                                ui.fonts_mut(|fonts| {
                                    fonts
                                        .layout_no_wrap(s.to_owned(), font.clone(), colour)
                                        .size()
                                        .x
                                })
                            },
                        );
                        let line_height = number(&node, "line_height")
                            .map(|v| v.clamp(0.1, 4096.))
                            .unwrap_or_else(|| styles.line(mono, size));
                        for (i, line) in lines.iter().enumerate() {
                            let (align, x) = match port_text(&node, "align") {
                                "center" => (Align2::CENTER_CENTER, rect.center().x),
                                "right" => (Align2::RIGHT_CENTER, rect.right()),
                                _ => (Align2::LEFT_CENTER, rect.left()),
                            };
                            painter.text(
                                pos2(x, rect.top() + (i as f32 + 0.5) * line_height),
                                align,
                                line,
                                font.clone(),
                                colour,
                            );
                        }
                        return;
                    }
                    if flag(&node, "elide") {
                        text = elide_end(ui, &text, &font, rect.width());
                    }
                    let (align, x) = match port_text(&node, "align") {
                        "center" => (Align2::CENTER_CENTER, rect.center().x),
                        "right" => (Align2::RIGHT_CENTER, rect.right()),
                        _ => (Align2::LEFT_CENTER, rect.left()),
                    };
                    painter.text(pos2(x, rect.center().y), align, text, font, colour);
                }
                "button" => {
                    let response = ui.interact(visible, id, Sense::click());
                    let interaction = if response.is_pointer_button_down_on() {
                        InteractionState::Pressed
                    } else if response.hovered() {
                        InteractionState::Hovered
                    } else {
                        InteractionState::Resting
                    };
                    let travel = toolkit::scene_motion::scalar(
                        ui.ctx(),
                        id.with("press"),
                        if response.is_pointer_button_down_on() {
                            1.0
                        } else {
                            0.0
                        },
                        90.0,
                        motion_enabled,
                    );
                    let rect = rect.translate(vec2(0.0, travel));
                    if response.hovered()
                        && let Some(tip) = node
                            .ports
                            .get("tooltip")
                            .and_then(super::tip::Tip::from_port)
                    {
                        tip_candidate = Some(super::tip::Candidate {
                            key: item.key.clone(),
                            rect: visible,
                            tip,
                        });
                    }
                    let theme = scene.theme();
                    let tables = theme.design().tables();
                    let cell = tables.button.cell(button_key(&node, interaction));
                    let radius = cell.radius as f32;
                    painter.rect_filled(rect, radius, linear(cell.pair.surface));
                    if let Some(border) = cell.border {
                        painter.rect_stroke(
                            rect,
                            radius,
                            Stroke::new(cell.border_width as f32, linear(border)),
                            StrokeKind::Inside,
                        );
                    }
                    if let Some(icon) = toolkit::Icon::from_name(port_text(&node, "icon")) {
                        let size = number(&node, "icon_size").unwrap_or(16.0);
                        toolkit::icons::image_of(
                            ui.ctx(),
                            icon,
                            size,
                            linear(cell.pair.foreground),
                        )
                        .paint_at(ui, Rect::from_center_size(rect.center(), vec2(size, size)));
                    } else {
                        painter.text(
                            rect.center(),
                            Align2::CENTER_CENTER,
                            port_text(&node, "label"),
                            font(styles.ui.size, false, false),
                            linear(cell.pair.foreground),
                        );
                    }
                    if response.clicked() {
                        emit.push(SceneMessage::Click(route_of(scene, item, &node)));
                    }
                    // A right click: the button's own on_context (or, inside a
                    // list row, the list's).
                    if response.secondary_clicked() {
                        let route = route_of(scene, item, &node);
                        if route.context.is_some() {
                            emit.push(SceneMessage::Context(route));
                        }
                    }
                }
                "field" => {
                    let key = item.key.clone();
                    let value = scene
                        .edits
                        .get(&key)
                        .cloned()
                        .unwrap_or_else(|| port_text(&node, "value").to_owned());
                    let mut text = value.clone();
                    let field = if item.source == Source::Tree {
                        field_id(&item.id)
                    } else {
                        Id::unique(("scene-field-row", &item.key))
                    };
                    let edit = egui::TextEdit::singleline(&mut text)
                        .id(field)
                        .hint_text(port_text(&node, "placeholder"))
                        .password(flag(&node, "password"))
                        .font(font(styles.ui.size, false, false))
                        .margin(egui::Margin::symmetric(7, 4));
                    // In a child clipped like the other nodes, so a field half
                    // scrolled out of its list neither paints nor takes input
                    // outside the list's box.
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    child.set_clip_rect(clip.intersect(ui.clip_rect()));
                    let response = child.put(rect, edit);
                    let route = route_of(scene, item, &node);
                    if response.changed() {
                        emit.push(SceneMessage::Input(Arc::clone(&route), key, text.clone()));
                    }
                    if response.lost_focus()
                        && ui.ctx().input(|input| input.key_pressed(egui::Key::Enter))
                    {
                        emit.push(SceneMessage::Submit(route, text));
                    }
                }
                "toggle" => {
                    let key = item.key.clone();
                    let value = scene
                        .toggles
                        .get(&key)
                        .copied()
                        .unwrap_or(flag(&node, "value"));
                    let response = ui.interact(visible, id, Sense::click());
                    let h = styles.ui.line(styles.ui.size).min(rect.height());
                    let switch = Rect::from_min_size(
                        pos2(rect.left(), rect.center().y - h / 2.0),
                        vec2(h * 1.8, h),
                    );
                    let visuals = ui.visuals();
                    let track = if value {
                        visuals.selection.bg_fill
                    } else {
                        visuals.widgets.inactive.bg_fill
                    };
                    painter.rect_filled(switch, h / 2.0, track);
                    let slide = toolkit::scene_motion::scalar(
                        ui.ctx(),
                        id.with("slide"),
                        if value { 1.0 } else { 0.0 },
                        160.0,
                        motion_enabled,
                    );
                    let knob_x =
                        egui::lerp(switch.left() + h / 2.0..=switch.right() - h / 2.0, slide);
                    painter.circle_filled(
                        pos2(knob_x, switch.center().y),
                        h / 2.0 - 2.0,
                        visuals.widgets.active.fg_stroke.color,
                    );
                    let label = port_text(&node, "label");
                    if !label.is_empty() {
                        painter.text(
                            pos2(switch.right() + 8.0, rect.center().y),
                            Align2::LEFT_CENTER,
                            label,
                            font(styles.ui.size, false, false),
                            ink,
                        );
                    }
                    if response.clicked() {
                        emit.push(SceneMessage::Toggle(
                            route_of(scene, item, &node),
                            key,
                            !value,
                        ));
                    }
                }
                "image" => drawn.extend(paint_image(scene, ui, &painter, item, &node, rect, ink)),
                _ => {}
            }
        })();
        let enabled = motion_enabled;
        let opacity = toolkit::scene_motion::value(
            ui.ctx(),
            &item.key,
            "opacity",
            node.ports.get("opacity").unwrap_or(&serde_json::json!(1.0)),
            node.ports.get("transition"),
            enabled,
        )
        .as_f64()
        .unwrap_or(1.0);
        let opacity = opacity.clamp(0., 1.)
            * item
                .parent
                .as_ref()
                .and_then(|p| opacities.get(p))
                .copied()
                .unwrap_or(1.);
        opacities.insert(item.key.clone(), opacity);
        toolkit::scene_motion::visual(ui, start, rect, opacity, [0.0, 0.0]);
        toolkit::scene_motion::highlight(
            ui,
            ui.layer_id(),
            start,
            &item.key,
            node.ports.get("transition"),
            motion_enabled,
        );
        motion.painted(ui, capture, rect);
        if item.source == Source::Tree
            && let Some(r) = scene.layout.nodes.get_mut(&item.id)
        {
            *r = ui
                .ctx()
                .layer_transform_to_global(ui.layer_id())
                .unwrap_or_default()
                .mul_rect(*r);
        }
    }
    motion.end(ui);
    scene.motion = motion;
    scene.textures.retain(|key, _| drawn.contains(key));
    tip_pass(scene, ui, tip_candidate, emit);
    if framed {
        ui.painter().rect_stroke(
            full,
            0.0,
            Stroke::new(1.0, colour(palette.border)),
            StrokeKind::Inside,
        );
    }
}

/// Advance the hover tip: show, move, hide, or ask to be woken when the
/// delay runs out (a one-shot deadline, never a frame loop).
fn tip_pass(
    scene: &mut SceneUi,
    ui: &Ui,
    candidate: Option<super::tip::Candidate>,
    emit: &mut Vec<SceneMessage>,
) {
    let ctx = ui.ctx().clone();
    let pressed = ctx.input(|input| input.pointer.any_pressed());
    let size = scene.text_styles().ui.size;
    let measure = |text: &str, font: &egui::FontId| {
        let size = ctx.fonts_mut(|fonts| {
            fonts
                .layout_no_wrap(text.to_owned(), font.clone(), Color32::WHITE)
                .size()
        });
        (size.x, size.y)
    };
    let size_of = |tip: &super::tip::Tip| super::tip::card(tip, size, &measure);
    match scene
        .hover
        .pass(std::time::Instant::now(), candidate, pressed, &size_of)
    {
        super::tip::Outcome::Same => {}
        super::tip::Outcome::Show(at) => emit.push(SceneMessage::Tooltip(Some(at))),
        super::tip::Outcome::Hide => emit.push(SceneMessage::Tooltip(None)),
        super::tip::Outcome::Wait(after) => ctx.request_repaint_after(after),
    }
}

fn paint_frame(
    scene: &SceneUi,
    ui: &mut Ui,
    full: Rect,
    title: &str,
    emit: &mut Vec<SceneMessage>,
) {
    let bar = scene.palette().secondary;
    let rect = Rect::from_min_size(full.min, vec2(full.width(), TITLEBAR));
    ui.painter().rect_filled(rect, 0.0, colour(bar.surface));
    let theme = scene.theme();
    let display =
        design::active_typography(Some(theme.typography()), design::TypographyRole::UiDisplay);
    let size = display.font_size as f32 * theme.interface_size_scale() * scene.text_scale();
    ui.painter().text(
        pos2(rect.left() + 12.0, rect.center().y),
        Align2::LEFT_CENTER,
        title,
        font(
            size,
            false,
            theme.overlay().weight.is_some() || display.weight >= 600,
        ),
        colour(bar.foreground),
    );
    let Some(close) = scene
        .layout
        .close
        .map(|close| close.translate(full.min.to_vec2()))
    else {
        return;
    };
    let response = ui.interact(
        close,
        Id::unique(("scene-node", super::CLOSE_ID)),
        Sense::click(),
    );
    if response.hovered() {
        ui.painter()
            .rect_filled(close, 4.0, ui.visuals().widgets.hovered.weak_bg_fill);
    }
    ui.painter().text(
        close.center(),
        Align2::CENTER_CENTER,
        "×",
        font(16.0, false, false),
        colour(bar.foreground),
    );
    if response.clicked() {
        emit.push(SceneMessage::Close);
    }
}

fn paint_image(
    scene: &mut SceneUi,
    ui: &Ui,
    painter: &egui::Painter,
    item: &Placed,
    node: &Node,
    rect: Rect,
    ink: Color32,
) -> Option<(u64, u32, u32)> {
    let ink = scene_colour(&scene.theme(), port_text(node, "color")).unwrap_or(ink);
    let key = match &item.source {
        Source::Tree => (String::new(), String::new(), item.id.clone()),
        Source::Row { list, item: row } => (list.clone(), row.clone(), item.id.clone()),
    };
    let Some(asset) = scene.images.get(&key).cloned() else {
        // Always visible, in the design foreground, even when no icon theme
        // or application icon is installed.
        let size = number(node, "w")
            .unwrap_or(16.0)
            .min(number(node, "h").unwrap_or(16.0));
        toolkit::icons::image_of(ui.ctx(), toolkit::icons::Icon::Image, size, ink)
            .paint_at(ui, Rect::from_center_size(rect.center(), vec2(size, size)));
        return None;
    };
    let ppp = ui.ctx().pixels_per_point();
    let (pw, ph) = (
        (rect.width() * ppp).ceil().max(1.0) as u32,
        (rect.height() * ppp).ceil().max(1.0) as u32,
    );
    let (cache, texture, tint) = match &asset {
        crate::images::Asset::Raster(raster) => {
            let cache = (raster.id, 0, 0);
            let texture = scene.textures.entry(cache).or_insert_with(|| {
                let image = egui::ColorImage::from_rgba_unmultiplied(raster.size, &raster.rgba);
                ui.ctx().load_texture(
                    format!("scene-image-{}", raster.id),
                    image,
                    egui::TextureOptions::LINEAR,
                )
            });
            (cache, texture.id(), Color32::WHITE)
        }
        crate::images::Asset::Svg(svg) => {
            let cache = (svg.id, pw, ph);
            let texture = match scene.textures.get(&cache) {
                Some(texture) => texture.id(),
                None => {
                    let image = crate::images::rasterise(svg, pw, ph)?;
                    let handle = ui.ctx().load_texture(
                        format!("scene-svg-{}-{pw}x{ph}", svg.id),
                        image,
                        egui::TextureOptions::LINEAR,
                    );
                    let id = handle.id();
                    scene.textures.insert(cache, handle);
                    id
                }
            };
            let tint = if svg.symbolic {
                scene_colour(&scene.theme(), port_text(node, "color")).unwrap_or(ink)
            } else {
                Color32::WHITE
            };
            (cache, texture, tint)
        }
    };
    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    painter.image(texture, rect, uv, tint);
    Some(cache)
}

#[cfg(test)]
mod panel_mode_tests {
    use super::*;
    const FURNITURE: &[&str] = &[
        include_str!("../../../../share/scenes/panel/scene.mix"),
        include_str!("../../../../share/scenes/topbar/scene.mix"),
        include_str!("../../../../share/scenes/toast/scene.mix"),
        include_str!("../../../../share/scenes/launcher/scene.mix"),
        include_str!("../../../../share/scenes/notes/scene.mix"),
        include_str!("../../../../share/scenes/network/scene.mix"),
        include_str!("../../../../share/scenes/volume/scene.mix"),
        include_str!("../../../../share/scenes/calendar/scene.mix"),
        include_str!("../../../../share/scenes/settings/scene.mix"),
        include_str!("../../../../share/scenes/workspace-rename/scene.mix"),
    ];

    #[test]
    fn scheme_preview_matches_live_accent() {
        for mode in [design::Mode::Light, design::Mode::Dark] {
            let theme = toolkit::Theme::for_context(design::DesignContext {
                scheme: design::Scheme::Ocean,
                mode,
                ..Default::default()
            });
            let [r, g, b, _] = theme.accent().unwrap().to_srgba8();
            assert_eq!(
                scene_colour(&theme, "panel.accent.ocean"),
                Some(Color32::from_rgb(r, g, b))
            );
            assert_eq!(
                scene_colour(&theme, "panel.accent.ocean.#123456"),
                scene_colour(&theme, "panel.accent.ocean")
            );
        }
    }

    #[test]
    fn unknown_scheme_preview_uses_snapshot_accent() {
        let theme = toolkit::Theme::embedded();
        assert_eq!(
            scene_colour(&theme, "panel.accent.future-scheme.#123456"),
            Some(Color32::from_rgb(0x12, 0x34, 0x56))
        );
        assert_eq!(scene_colour(&theme, "panel.accent.future-scheme"), None);
    }

    #[test]
    fn furniture_accent_text_uses_readable_ink() {
        for (source, ids) in [
            (FURNITURE[5], &["n_newwg_t", "n_cta"][..]),
            (FURNITURE[6], &["vo_mark", "vi_mark"][..]),
        ] {
            let doc = scene::parse(source).unwrap();
            for id in ids {
                assert_eq!(doc.nodes[*id].ports["color"], "panel.accent", "{id}");
            }
        }
        for scheme in design::Scheme::ALL {
            for mode in [design::Mode::Light, design::Mode::Dark] {
                let theme = toolkit::Theme::for_context(design::DesignContext {
                    scheme,
                    mode,
                    ..Default::default()
                });
                let ink = scene_colour(&theme, "panel.accent").unwrap();
                for surface in ["panel.background", "panel.raised", "panel.hover"] {
                    assert!(
                        contrast(ink, scene_colour(&theme, surface).unwrap()) >= 4.5,
                        "{scheme:?} {mode:?} {surface}"
                    );
                }
                // Cached colours must agree with a fresh resolution after
                // every theme transition, including named scheme previews.
                for role in ["panel.accent", "panel.selected", "panel.accent.ocean"] {
                    assert_eq!(
                        scene_colour(&theme, role),
                        resolve_scene_colour(&theme, role)
                    );
                }
            }
        }
    }

    #[test]
    fn furniture_colour_ports_and_expression_literals_are_semantic() {
        fn role(value: &Value) {
            let Some(value) = value.as_str() else { return };
            if value.starts_with("= ") {
                for quote in ['\'', '"'] {
                    for literal in value.split(quote).skip(1).step_by(2) {
                        assert!(
                            literal.starts_with("panel.") || literal == "#00000000",
                            "{value}"
                        );
                    }
                }
            } else {
                assert!(
                    value.starts_with("panel.") || value == "#00000000",
                    "{value}"
                );
            }
        }
        for source in FURNITURE {
            let doc = scene::parse(source).unwrap();
            assert_eq!(doc.nodes["root"].ports["background"], "panel.background");
            for node in doc.nodes.values() {
                for (port, value) in &node.ports {
                    if [
                        "background",
                        "hover",
                        "color",
                        "border",
                        "fill_color",
                        "stroke",
                    ]
                    .contains(&port.as_str())
                    {
                        role(value);
                    }
                }
            }
            // Includes the initial models, not only static ports.
            for word in source.split('"').chain(source.split('\'')) {
                if word.starts_with('#') && word.chars().skip(1).all(|c| c.is_ascii_hexdigit()) {
                    assert_eq!(word, "#00000000");
                }
            }
        }
        let models = include_str!("../../../../share/scenes/lib/models.mix");
        for word in models.split('"') {
            if word.starts_with('#') {
                assert_eq!(word, "#00000000");
            }
        }
    }

    #[test]
    fn furniture_ink_is_readable_on_every_shared_surface() {
        for scheme in design::Scheme::ALL {
            for mode in [design::Mode::Light, design::Mode::Dark] {
                let theme = toolkit::Theme::for_context(design::DesignContext {
                    scheme,
                    mode,
                    ..Default::default()
                });
                for preview in design::Scheme::ALL {
                    let role = format!("panel.accent.{}", preview.name());
                    assert!(scene_colour(&theme, &role).is_some(), "{role}");
                }
                for source in FURNITURE
                    .iter()
                    .copied()
                    .chain([include_str!("../../../../share/scenes/lib/models.mix")])
                {
                    for role in source
                        .split(['"', '\''])
                        .map(|s| s.trim_end_matches('\\'))
                        .filter(|s| s.starts_with("panel.") && *s != "panel.accent.")
                    {
                        assert!(
                            scene_colour(&theme, role).is_some(),
                            "{scheme:?} {mode:?} {role}"
                        );
                    }
                }
                for surface in [
                    "panel.background",
                    "panel.raised",
                    "panel.hover",
                    "panel.accent-soft",
                ] {
                    let bg = scene_colour(&theme, surface).unwrap();
                    assert_eq!(bg.a(), 255);
                    if mode == design::Mode::Light {
                        assert_ne!(bg, Color32::WHITE);
                    }
                    for ink in [
                        "panel.foreground",
                        "panel.muted",
                        "panel.accent",
                        "panel.warning",
                        "panel.danger",
                        "panel.success",
                    ] {
                        assert!(
                            contrast(bg, scene_colour(&theme, ink).unwrap()) >= 4.5,
                            "{scheme:?} {mode:?} {surface} {ink}"
                        );
                    }
                }
                assert_ne!(
                    scene_colour(&theme, "panel.raised"),
                    scene_colour(&theme, "panel.hover")
                );
                assert_eq!(
                    scene_colour(&theme, "panel.border"),
                    Some(colour(crate::appearance::page(&theme, false).border))
                );
            }
        }
    }

    #[test]
    fn panel_and_editor_share_the_extreme_scheme_surface() {
        for scheme in design::Scheme::ALL {
            for mode in [design::Mode::Light, design::Mode::Dark] {
                let theme = toolkit::Theme::for_context(design::DesignContext {
                    scheme,
                    mode,
                    ..Default::default()
                });
                let palette = editor::Palette::from_theme(&theme);
                let (role, bg, _) = design::surface::shared(&theme.dictionary().colours, mode);
                assert_eq!(
                    scene_colour(&theme, "panel.background"),
                    Some(palette.background)
                );
                assert_eq!(scene_colour(&theme, "panel.foreground"), Some(palette.text));
                assert_eq!(palette.background.to_array(), bg.to_srgba8());
                assert!(contrast(palette.background, palette.text) >= 4.5);
                assert!(contrast(palette.background, palette.current_line) >= 1.1);
                let luminance =
                    |c: design::LinearRgba| 0.2126 * c.red + 0.7152 * c.green + 0.0722 * c.blue;
                for pair in theme.dictionary().colours.pairs.values() {
                    let other = pair.rendered_surface.rendered();
                    if mode == design::Mode::Dark {
                        assert!(luminance(bg) <= luminance(other) + 1e-6);
                    } else if other.to_srgba8() != [255; 4] {
                        assert!(luminance(bg) + 1e-6 >= luminance(other));
                    }
                }
                println!(
                    "SHARED_SURFACE {scheme:?} {mode:?}: {role} {:?}",
                    bg.to_srgba8()
                );
            }
        }
    }
    #[test]
    fn panel_selection_follows_user_accent() {
        for mode in [design::Mode::Light, design::Mode::Dark] {
            let make = |name| {
                toolkit::Theme::for_context(design::DesignContext {
                    scheme: design::Scheme::Adwaita,
                    mode,
                    accent: design::AccentChoice::from_name(name).unwrap(),
                    ..Default::default()
                })
            };
            let blue = make("#3584e4");
            let red = make("#e43535");
            let adwaita = toolkit::Theme::for_context(design::DesignContext {
                scheme: design::Scheme::Adwaita,
                mode,
                ..Default::default()
            });
            for role in [
                "panel.background",
                "panel.selected",
                "panel.selected-hover",
                "panel.hover",
                "panel.selected-foreground",
            ] {
                println!(
                    "ADWAITA {mode:?} {role} {:?}",
                    scene_colour(&adwaita, role).unwrap()
                );
            }
            for role in [
                "panel.selected",
                "panel.selected-hover",
                "panel.selected-foreground",
            ] {
                assert_ne!(
                    scene_colour(&blue, role),
                    scene_colour(&red, role),
                    "{mode:?} {role}"
                );
            }
        }
    }

    #[test]
    fn ocean_light_uses_the_smallest_visible_accent_adjustment() {
        let theme = toolkit::Theme::for_context(design::DesignContext {
            scheme: design::Scheme::Ocean,
            mode: design::Mode::Light,
            ..Default::default()
        });
        let bg = scene_colour(&theme, "panel.background").unwrap();
        let fg = scene_colour(&theme, "panel.foreground").unwrap();
        let [r, g, b, _] = theme.accent().unwrap().to_srgba8();
        let accent = Color32::from_rgb(r, g, b);
        assert!((0..=100).all(|i| contrast(bg, bg.lerp_to_gamma(accent, i as f32 / 100.0)) < 1.2));
        let selected = scene_colour(&theme, "panel.selected").unwrap();
        let hover = scene_colour(&theme, "panel.hover").unwrap();
        let (adjusted, tint, step) = selection_tint(bg, fg, hover, accent, true);
        assert_eq!(selected, bg.lerp_to_gamma(adjusted, tint));
        assert!(
            tint > 0.20,
            "strong hover needs more than the old fixed tint"
        );
        // Independently check every earlier offered tint and hue adjustment.
        for earlier in 200..(tint * 1000.0).round() as u32 {
            for adjustment in 0..=100 {
                let fill = bg.lerp_to_gamma(
                    accent.lerp_to_gamma(fg, adjustment as f32 / 100.0),
                    earlier as f32 / 1000.0,
                );
                assert!(
                    contrast(bg, fill) < 1.2
                        || contrast(bg, fill) <= contrast(bg, hover)
                        || contrast(hover, fill) < 1.1
                );
            }
        }
        assert_eq!(selected.a(), 255);
        let ink = scene_colour(&theme, "panel.selected-foreground").unwrap();
        for role in ["panel.selected", "panel.selected-hover"] {
            let fill = scene_colour(&theme, role).unwrap();
            assert!(contrast(fill, ink) >= 4.5);
            println!("OCEAN_LIGHT {role} {fill:?} ink={ink:?} adjustment={step}% tint={tint}");
        }
    }

    #[test]
    fn every_scheme_and_mode_has_readable_panel_surfaces() {
        let doc = scene::parse(include_str!("../../../../share/scenes/panel/scene.mix")).unwrap();
        assert_eq!(doc.nodes["root"].ports["background"], "panel.background");
        for chip in [
            "launcher_btn",
            "task_btn",
            "tray_btn",
            "st_notes",
            "st_vol",
            "st_net",
            "st_settings",
            "clock",
        ] {
            for port in [
                "height",
                "min_width",
                "radius",
                "padding",
                "align",
                "justify",
            ] {
                assert_eq!(
                    doc.nodes[chip].ports[port], doc.nodes["ws_btn"].ports[port],
                    "{chip} {port}"
                );
            }
            assert!(
                doc.nodes[chip].ports["hover"]
                    .as_str()
                    .unwrap()
                    .contains("panel.selected-hover")
            );
            assert!(doc.nodes[chip].ports.contains_key("background"));
        }
        for id in ["root", "pager", "tasks", "tray", "status"] {
            assert_eq!(doc.nodes[id].ports["gap"].as_f64(), Some(4.0), "{id}");
        }
        for id in [
            "launcher_icon",
            "task_icon",
            "tray_icon",
            "st_notes_i",
            "st_vol_i",
            "st_net_i",
            "st_settings_i",
        ] {
            assert_eq!(doc.nodes[id].ports["w"].as_f64(), Some(24.0), "{id}");
            assert_eq!(doc.nodes[id].ports["h"].as_f64(), Some(24.0), "{id}");
        }
        for scheme in design::Scheme::ALL {
            for mode in [design::Mode::Light, design::Mode::Dark] {
                let theme = toolkit::Theme::for_context(design::DesignContext {
                    scheme,
                    mode,
                    ..Default::default()
                });
                for (bg, fg) in [
                    ("panel.background", "panel.foreground"),
                    ("panel.background", "panel.muted"),
                    ("panel.selected", "panel.selected-foreground"),
                    ("panel.selected-hover", "panel.selected-foreground"),
                ] {
                    let bg = scene_colour(&theme, bg).unwrap();
                    let fg = scene_colour(&theme, fg).unwrap();
                    assert_eq!(bg.a(), 255);
                    assert!(contrast(bg, fg) >= 4.5, "{scheme:?} {mode:?}");
                }
                let bg = scene_colour(&theme, "panel.background").unwrap();
                let hover = scene_colour(&theme, "panel.hover").unwrap();
                assert_ne!(bg, hover, "hover feedback {scheme:?} {mode:?}");
                // The current workspace and active task must stand out from
                // the panel, not only by a bolder label.
                let selected = scene_colour(&theme, "panel.selected").unwrap();
                assert!(
                    contrast(bg, selected) >= 1.2,
                    "selected stands out {scheme:?} {mode:?}: {} bg={bg:?} selected={selected:?} accent={:?}",
                    contrast(bg, selected),
                    theme.accent()
                );
                let selected_hover = scene_colour(&theme, "panel.selected-hover").unwrap();
                assert!(
                    contrast(bg, hover) < contrast(bg, selected),
                    "hover is quieter {scheme:?} {mode:?}"
                );
                assert!(
                    contrast(hover, selected) >= 1.1,
                    "hover differs from selection {scheme:?} {mode:?}"
                );
                assert!(
                    contrast(bg, selected_hover) > contrast(bg, selected),
                    "selected hover deepens tint {scheme:?} {mode:?}"
                );
                // Selection stays on the resolved accent's tint path, or on
                // that accent moved towards panel ink for a faint scheme.
                let [r, g, b, _] = theme.accent().unwrap().to_srgba8();
                let accent = Color32::from_rgb(r, g, b);
                let foreground = scene_colour(&theme, "panel.foreground").unwrap();
                let (adjusted, tint, adjustment) =
                    selection_tint(bg, foreground, hover, accent, mode == design::Mode::Light);
                assert_eq!(selected, bg.lerp_to_gamma(adjusted, tint));
                println!(
                    "SELECTION_TINT {scheme:?} {mode:?} tint={tint} adjustment={adjustment}% fill={selected:?}"
                );
                if scheme == design::Scheme::Adwaita {
                    println!(
                        "PANEL_COLOURS {mode:?} background={bg:?} selected={selected:?} selected_hover={selected_hover:?} hover={hover:?} ink={:?}",
                        scene_colour(&theme, "panel.selected-foreground").unwrap()
                    );
                }
                assert_ne!(
                    selected_hover, hover,
                    "distinct hover states {scheme:?} {mode:?}"
                );
                if matches!(scheme, design::Scheme::Adwaita | design::Scheme::Mono) {
                    println!("PANEL_HOVER {scheme:?} {mode:?} bg={bg:?} hover={hover:?}");
                }
                assert!(
                    contrast(bg, hover) >= 1.25,
                    "hover is visible {scheme:?} {mode:?}: {}",
                    contrast(bg, hover)
                );
                for role in ["panel.foreground", "panel.muted"] {
                    assert!(
                        contrast(hover, scene_colour(&theme, role).unwrap()) >= 4.5,
                        "hover contrast {scheme:?} {mode:?} {role}"
                    );
                }
                if mode == design::Mode::Light {
                    assert!(
                        contrast(bg, Color32::BLACK) > contrast(bg, Color32::WHITE),
                        "light panel {scheme:?}"
                    );
                    assert_ne!(bg, Color32::WHITE, "light panel is not white {scheme:?}");
                }
                // One surface for furniture and app pages.
                let page = crate::appearance::page(&theme, false);
                assert_eq!(
                    bg,
                    colour(page.base.surface),
                    "panel = page {scheme:?} {mode:?}"
                );
                for node in doc.nodes.values() {
                    if let Some(role) = node.ports.get("color").and_then(|v| v.as_str()) {
                        assert!(
                            role.starts_with("panel.") || role.starts_with("= "),
                            "{role}"
                        );
                    }
                }
            }
        }
    }
}
