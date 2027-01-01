// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Draw and hit-test a laid-out scene: each node at exactly the rectangle
//! [`super::flex`] gave it, parents before children (so a control inside a
//! clickable row takes its own press), descendants of scroll containers
//! offset and clipped to their enclosing boxes.

use std::sync::Arc;

use egui::{Align2, Color32, Id, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use scene::Node;
use serde_json::{Value, json};

pub(crate) use super::flex::font;
use super::flex::{Placed, Source};
use super::{Route, SceneMessage, SceneUi, colour, field_id, flag, hex, linear, number};
use crate::templates::text as port_text;

#[cfg(test)]
mod buttons;

pub(super) fn roles(theme: &toolkit::Theme, strength: f64) -> Result<design::roles::Roles, String> {
    #[cfg(test)]
    super::work::ROLES.update(|n| n + 1);
    let accent = design::roles::from_bytes(scheme_accent(theme).to_array());
    let override_accent = theme
        .context()
        .accent
        .resolve(theme.mode())
        .map(|c| design::roles::from_bytes(c.to_srgba8()));
    design::roles::Roles::resolve_with_override(
        theme.dictionary(),
        theme.mode(),
        theme.contrast(),
        strength,
        accent,
        override_accent,
    )
    .map_err(str::to_owned)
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

#[cfg(test)]
pub(super) fn scene_colour(theme: &toolkit::Theme, role: &str) -> Option<Color32> {
    let resolved = roles(theme, design::scale::DEFAULT_STRENGTH).ok();
    lookup(theme.mode(), resolved.as_ref(), role)
}

fn panel_colour(panel: &super::PanelStyle, role: &str) -> Option<Color32> {
    lookup(panel.theme.mode(), panel.roles.as_ref(), role)
}

// Motion and hover can change the alias during a frame. The roles themselves
// belong to the prepared look.
fn lookup(mode: design::Mode, roles: Option<&design::roles::Roles>, role: &str) -> Option<Color32> {
    if !role.starts_with("panel.") {
        return hex(role);
    }
    if let Some(name) = role.strip_prefix("panel.accent-ink.") {
        let fill = preview_accent(mode, name)?;
        return Some(linear(design::desktop_palette::tile_ink(
            design::roles::from_bytes(fill.to_array()),
        )));
    }
    if let Some(name) = role.strip_prefix("panel.accent.") {
        return preview_accent(mode, name);
    }
    roles?.panel(role.strip_prefix("panel.")?).map(linear)
}

fn preview_accent(mode: design::Mode, name: &str) -> Option<Color32> {
    let (name, fallback) = name.split_once('.').unwrap_or((name, ""));
    let Some(scheme) = design::Scheme::ALL.into_iter().find(|s| s.name() == name) else {
        return hex(fallback);
    };
    thread_local! {
        static PREVIEWS: std::cell::RefCell<std::collections::BTreeMap<(design::Scheme, design::Mode), Color32>> = const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
    }
    Some(PREVIEWS.with(|cache| {
        *cache.borrow_mut().entry((scheme, mode)).or_insert_with(|| {
            let preview = toolkit::Theme::for_context(design::DesignContext {
                scheme,
                mode,
                ..Default::default()
            });
            scheme_accent(&preview)
        })
    }))
}

#[cfg(test)]
#[path = "panel_reference.rs"]
mod reference;

#[cfg(test)]
#[path = "panel_roles_tests.rs"]
mod panel_mode_tests;

/// The node a placement draws, from the document or its row instance.
fn node_of<'a>(scene: &'a SceneUi, placed: &Placed) -> Option<&'a Node> {
    match &placed.source {
        Source::Tree => scene.content.tree.nodes.get(&placed.id),
        Source::Row { list, item } => {
            if placed.cell {
                scene
                    .content
                    .lists
                    .get(list)?
                    .owner(&scene.content.tree, &scene.content.lists)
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
    row_route(scene, placed, node, node.ports.contains_key("on_click"))
}

fn row_route(scene: &SceneUi, placed: &Placed, node: &Node, own: bool) -> Arc<Route> {
    let tree = &scene.content.tree;
    match &placed.source {
        Source::Tree => Arc::new(Route::new(tree, &placed.id, node)),
        Source::Row { list, item } => {
            let lists = &scene.content.lists;
            let data = &lists[list];
            let list_node = data.owner(tree, lists).unwrap_or(node);
            // A control inside a row owns its explicit actions. Only the
            // row's passive content inherits the list's activation route.
            let mut route = if own {
                Route::new(tree, &placed.id, node)
            } else {
                Route::new(tree, &data.node, list_node)
            };
            route.ancestors = data.parent.as_ref().map(|p| p.path());
            route.item = data.item(list_node, item).cloned();
            Arc::new(route)
        }
    }
}

fn secondary(
    scene: &SceneUi,
    item: &Placed,
    node: &Node,
    response: &egui::Response,
) -> Option<SceneMessage> {
    if !response.secondary_clicked() {
        return None;
    }
    // Placement is parent first. Follow just the clicked branch back to
    // its nearest menu, retaining the cell's item for a list menu.
    let mut ancestors = scene.layout.placed.iter().rev();
    let (mut owner, mut source) = (item, node);
    while !viu::native_menu::owns_context(source) {
        let parent = owner.parent.as_deref()?;
        owner = ancestors.find(|p| p.key == parent)?;
        source = node_of(scene, owner)?;
    }
    let route = row_route(scene, owner, source, !owner.cell);
    if let Some(rows) = source.ports.get("context_menu") {
        let point = response.interact_pointer_pos()?;
        let entries = viu::native_menu::context_entries(rows, route.context.as_deref());
        if !entries.is_empty() {
            return Some(SceneMessage::Menu(route, point, entries));
        }
    }
    route
        .context
        .is_some()
        .then_some(SceneMessage::Context(route))
}

#[cfg(test)]
pub(super) use viu::view::label::elide_end;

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
    if let Some(path) = &route.ancestors {
        body["ancestors"] = path.clone();
    }
    if pointer {
        body["activation"] = json!("pointer");
    }
    Some(SceneMessage::Event(route.citizen.clone(), command, body))
}
/// Paint the whole scene and collect its interactions.
pub(crate) fn paint(
    scene: &mut SceneUi,
    ui: &mut Ui,
    emit: &mut Vec<SceneMessage>,
    mut readback: Option<&mut super::readback::Readback>,
) {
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
    // Clamp before hit testing: a resized outer area moves its descendants.
    let pointer = ui.ctx().input(|input| input.pointer.hover_pos());
    let wheel = ui.ctx().input(|input| input.smooth_scroll_delta.y);
    viu::list_cells::scroll(&scene.layout, &mut scene.scroll, full, pointer, wheel);
    let layout = scene.layout.clone();
    // Only a layout or scroll change can change the set of clipped pictures.
    let moved = !scene.image_view.0.ptr_eq(&Arc::downgrade(&layout.0))
        || scene.image_view.1 != scene.scroll;
    if moved {
        scene.image_view = (Arc::downgrade(&layout.0), scene.scroll.clone());
    }
    let mut visible_images = std::collections::BTreeSet::new();
    let placed = &layout.placed;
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
    let mut inactive = std::collections::BTreeSet::new();
    let mut hover_surfaces = std::collections::BTreeSet::new();
    for item in placed {
        let Some(node) = node_of(scene, item) else {
            continue;
        };
        let mut node = node.clone();
        if item
            .parent
            .as_ref()
            .is_some_and(|p| hover_surfaces.contains(p))
        {
            hover_surfaces.insert(item.key.clone());
        }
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
        let (rect, clip) = item.scrolled(&scene.layout, &scene.scroll, full);
        let cell = viu::list_cells::Cell { rect, clip };
        let visible = cell.visible();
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
        if node.ports.get("enabled") == Some(&Value::Bool(false))
            || item.parent.as_ref().is_some_and(|p| inactive.contains(p))
        {
            inactive.insert(item.key.clone());
            if node.family == "button" {
                ui.disable();
            }
        }
        layers.insert(item.key.clone(), ui.layer_id());
        let painter = ui.painter().with_clip_rect(clip);
        let id = Id::unique(("scene-node", &item.key));
        if !item.cell
            && node.family == "list"
            && (item.source != Source::Tree || scene.content.lists[&item.id].shield)
        {
            // Behind inner cells and above the outer row, including gaps.
            ui.interact(
                visible,
                id,
                Sense::click() - Sense::focusable_noninteractive(),
            );
        }
        if item.cell {
            // The whole row is the list's click target (Quoin's ClickRow).
            let Source::Row { list, item: row } = &item.source else {
                continue;
            };
            // The cell owns the list action. Controls inside it may also
            // have actions of their own.
            let data = &scene.content.lists[list];
            let response = cell.interact(ui, id, None, viu::list_cells::Cell::sense(&node));
            if data.parent.is_some() && node.ports.contains_key("on_click") {
                let nodes = &data.instances[row];
                let root = &nodes[crate::templates::text(&node, "row")];
                viu::list_cells::label(&response, root, nodes);
            }
            if response.clicked() {
                emit.push(SceneMessage::Click(route_of(scene, item, &node)));
            }
            emit.extend(secondary(scene, item, &node, &response));
            motion.painted(ui, capture, rect);
            if let Some(readback) = readback.as_deref_mut() {
                let transform = ui
                    .ctx()
                    .layer_transform_to_global(ui.layer_id())
                    .unwrap_or_default();
                readback.record(item, rect, clip, transform);
            }
            continue;
        }
        let mut draw_rect = rect;
        let start = ui.ctx().graphics_mut(|g| g.entry(ui.layer_id()).next_idx());
        (|| {
            match node.family.as_str() {
                "column" | "row" => {
                    let viu::view::row::Colours {
                        normal,
                        hover,
                        selected,
                    } = viu::view::row::Colours::panel(&node, |role| {
                        panel_colour(&scene.panel, role)
                    });
                    let radius = number(&node, "radius").unwrap_or(0.0);
                    // Hover observers leave the hit to the enclosing action
                    // or list cell, including inside an instantiated row.
                    let observes_hover =
                        node.ports.contains_key("on_hover") || node.ports.contains_key("on_leave");
                    let clickable = node.ports.contains_key("on_click")
                        || node.ports.contains_key("on_context")
                        || node.ports.contains_key("context_menu")
                        || item.source != Source::Tree && !observes_hover;
                    let tip = node
                        .ports
                        .get("tooltip")
                        .or_else(|| node.ports.get("tip"))
                        .and_then(super::tip::Tip::from_port);
                    let hovered = if clickable
                        || observes_hover
                        || selected
                        || hover != normal
                        || tip.is_some()
                    {
                        let response = if clickable {
                            cell.interact(ui, id, None, viu::list_cells::Cell::sense(&node))
                        } else {
                            ui.interact(visible, id, Sense::hover())
                        };
                        let on_press =
                            node.ports.get("activate_on_press") == Some(&Value::Bool(true));
                        let press_key = id.with("press-emitted");
                        let released =
                            ui.input(|i| i.pointer.button_released(egui::PointerButton::Primary));
                        let suppress = ui.ctx().data_mut(|d| {
                            released && d.remove_temp::<bool>(press_key).unwrap_or(false)
                        });
                        if clickable
                            && on_press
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
                        // A child can own the click while its parent remains hovered.
                        let over = response.contains_pointer();
                        let was = ui.ctx().data_mut(|d| {
                            let key = id.with("hover-enter");
                            let was = d.get_temp::<bool>(key).unwrap_or(false);
                            d.insert_temp(key, over);
                            was
                        });
                        // Drag-over is remembered; release alone is not a new visit.
                        if over && !was && !ui.input(|i| i.pointer.any_down()) {
                            emit.extend(routed(scene, item, &node, "on_hover", "hover", false));
                        }
                        if was && !over {
                            emit.extend(routed(scene, item, &node, "on_leave", "leave", false));
                        }
                        // In a list row the route (and its on_context) is the list's.
                        emit.extend(secondary(scene, item, &node, &response));
                        over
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
                    let fill = if hovered { hover } else { normal };
                    if fill.is_some() || node.ports.contains_key("outline") {
                        if fill == panel_colour(&scene.panel, "panel.hover") {
                            hover_surfaces.insert(item.key.clone());
                        } else {
                            hover_surfaces.remove(&item.key);
                        }
                        let background_rect = viu::view::row::background_rect(&node, rect);
                        if let Some(fill) = fill {
                            painter.rect_filled(background_rect, radius, fill);
                        }
                        let border =
                            if selected && scene.panel.theme.contrast() == design::Contrast::High {
                                panel_colour(
                                    &scene.panel,
                                    if hovered {
                                        "panel.selected-hover-border"
                                    } else {
                                        "panel.selected-border"
                                    },
                                )
                            } else {
                                panel_colour(&scene.panel, port_text(&node, "outline"))
                            };
                        if let Some(border) = border {
                            viu::view::row::outline(
                                &painter,
                                &node,
                                background_rect,
                                radius,
                                border,
                            );
                        }
                    }
                }
                "text" => {
                    let role = port_text(&node, "color");
                    let role = if role == "panel.muted" && hover_surfaces.contains(&item.key) {
                        "panel.hover.ink.muted"
                    } else {
                        role
                    };
                    let colour = panel_colour(&scene.panel, role).unwrap_or(ink);
                    viu::view::label::paint_at(
                        ui,
                        &painter,
                        &scene.text,
                        &node,
                        item,
                        rect,
                        styles,
                        colour,
                    );
                }
                "button" => {
                    let button = item.button.as_ref().expect("button placement");
                    let response = ui.interact(
                        visible,
                        id,
                        if button.enabled {
                            Sense::click()
                        } else {
                            Sense::hover()
                        },
                    );
                    if response.hovered()
                        && let Some(tip) = node
                            .ports
                            .get("tooltip")
                            .or_else(|| node.ports.get("tip"))
                            .and_then(super::tip::Tip::from_port)
                    {
                        tip_candidate = Some(super::tip::Candidate {
                            key: item.key.clone(),
                            rect: visible,
                            tip,
                        });
                    }
                    let layout =
                        super::flex::Measurer(ui.ctx(), &scene.text).button(button, rect.width());
                    ui.set_clip_rect(clip.intersect(ui.clip_rect()));
                    draw_rect = button.paint(ui, rect, &response, layout, motion_enabled);
                    for activation in button.activations(&response) {
                        match activation {
                            toolkit::button::Activation::PointerPress => {
                                emit.extend(routed(scene, item, &node, "on_click", "click", true));
                            }
                            toolkit::button::Activation::Click => {
                                emit.push(SceneMessage::Click(route_of(scene, item, &node)));
                            }
                        }
                    }
                    // A right click: the button's own on_context (or, inside a
                    // list row, the list's).
                    emit.extend(secondary(scene, item, &node, &response));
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
                    // In a child clipped like the other nodes, so a field half
                    // scrolled out of its list neither paints nor takes input
                    // outside the list's box.
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    child.set_clip_rect(clip.intersect(ui.clip_rect()));
                    if node.ports.get("enabled") == Some(&Value::Bool(false)) {
                        child.disable();
                    }
                    let face = viu::field::Field::read(|key| node.ports.get(key));
                    let response = if face.layout_rows().is_some() {
                        child.set_clip_rect(rect.intersect(child.clip_rect()));
                        let edit = face
                            .edit(&mut text, field, rect.width(), child.is_enabled())
                            .body_font(font(styles.ui.size, false, false));
                        child.put(rect, edit)
                    } else {
                        let sizes = toolkit::chrome::Chrome::of(child.ctx()).style;
                        let edit = face
                            .legacy_edit(&mut text, field, child.is_enabled())
                            .font(font(styles.ui.size, false, false))
                            .margin(egui::Margin::symmetric(
                                sizes.space_md.round() as i8,
                                sizes.space_sm.round() as i8,
                            ));
                        child.put(rect, edit)
                    };
                    let route = route_of(scene, item, &node);
                    if response.changed() {
                        emit.push(SceneMessage::Input(Arc::clone(&route), key, text.clone()));
                    }
                    if response.enabled()
                        && response.lost_focus()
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
                    toolkit::toggle::RoundSwitch {
                        on: visuals.selection.bg_fill,
                        off: visuals.widgets.inactive.bg_fill,
                        hover: None,
                        thumb: visuals.widgets.active.fg_stroke.color,
                        thumb_radius: h / 2.0 - 2.0,
                        inset: h / 2.0,
                    }
                    .paint(&painter, switch, id, value, motion_enabled);
                    let label = port_text(&node, "label");
                    if !label.is_empty() {
                        scene.text.draw(
                            &painter,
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
                "image" => {
                    if moved && let Source::Row { list, item: row } = &item.source {
                        visible_images.insert((list.clone(), row.clone(), item.id.clone()));
                    }
                    drawn.extend(paint_image(scene, ui, &painter, item, &node, rect, ink));
                }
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
            * toolkit::scene_motion::pulse_opacity(ui.ctx(), node.ports.get("pulse_hz"), enabled)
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
        if let Some(readback) = readback.as_deref_mut() {
            let transform = ui
                .ctx()
                .layer_transform_to_global(ui.layer_id())
                .unwrap_or_default();
            readback.record(item, draw_rect, clip, transform);
            if item.source == Source::Tree && item.id == "root" {
                let opacity =
                    f64::from(ui.painter().opacity()) * opacity * motion.opacity(&item.key);
                readback.opacity = (opacity != 1.0).then_some(opacity);
            }
        }
        // Keep the solved rectangles untouched for the next pass.
        if item.source == Source::Tree
            && let Some(transform) = ui.ctx().layer_transform_to_global(ui.layer_id())
            && transform != egui::emath::TSTransform::IDENTITY
            && let Some(r) = scene.layout.nodes.get_mut(&item.id)
        {
            *r = transform.mul_rect(*r);
        }
    }
    // Register bars after content so they own presses in the gutter.
    let scroll_style = scene.panel.scroll;
    for item in placed {
        let id = item.scroll_id();
        let Some(area) = scene
            .layout
            .lists
            .get(id)
            .filter(|area| area.max_scroll() > 0.0)
        else {
            continue;
        };
        let (rect, clip) = item.scrolled(&scene.layout, &scene.scroll, full);
        if !rect.is_positive() {
            continue;
        }
        // Floating bars expand only when the pointer reaches the bar.
        let hot_rect = toolkit::scrollbar::track(rect, &scroll_style);
        let hot = pointer.is_some_and(|at| hot_rect.intersect(clip).contains(at));
        let response_id = Id::unique(("scene-scroll", id));
        let response = ui.interact(
            hot_rect.intersect(clip),
            response_id,
            Sense::click_and_drag(),
        );
        let active = response.is_pointer_button_down_on();
        // Without an entry the area was never drawn, or a new `scroll_key`
        // has just sent it to its top.
        let reset = !scene.scroll.contains_key(id);
        let offset = scene.scroll.entry(id.to_owned()).or_insert(0.0);
        let mut bar = scroll_bar(
            rect,
            area.content_height,
            *offset,
            &scroll_style,
            (hot, active),
        );
        if response.drag_started() {
            ui.ctx()
                .data_mut(|data| data.insert_temp(response_id, *offset));
        }
        if response.dragged() {
            let travel = rect.height() - bar.thumb.height();
            if travel > 0.0 {
                let moved =
                    response.total_drag_delta().unwrap_or_default().y * area.max_scroll() / travel;
                if reset {
                    // A thumb still held goes on from there.
                    ui.ctx()
                        .data_mut(|data| data.insert_temp(response_id, *offset - moved));
                }
                let from = ui
                    .ctx()
                    .data(|data| data.get_temp::<f32>(response_id))
                    .unwrap_or(*offset);
                *offset = (from + moved).clamp(0.0, area.max_scroll());
            }
        } else if response.clicked()
            && let Some(at) = response.interact_pointer_pos()
            && !bar.thumb.contains(at)
        {
            let travel = rect.height() - bar.thumb.height();
            if travel > 0.0 {
                *offset = ((at.y - rect.top() - bar.thumb.height() / 2.0) * area.max_scroll()
                    / travel)
                    .clamp(0.0, area.max_scroll());
            }
        }
        bar = scroll_bar(
            rect,
            area.content_height,
            *offset,
            &scroll_style,
            (hot, active),
        );
        let painter = ui
            .ctx()
            .layer_painter(layers.get(&item.key).copied().unwrap_or(ui.layer_id()))
            .with_clip_rect(clip.intersect(ui.clip_rect()));
        toolkit::scrollbar::paint(
            &painter,
            &scroll_style,
            bar.track,
            bar.thumb,
            ink,
            (hot, active),
        );
    }
    if !scene.layout.omitted.is_empty() {
        motion.keep_unseen(|key| {
            scene.layout.omitted.iter().any(|root| {
                key == root
                    || key
                        .strip_prefix(root)
                        .is_some_and(|tail| tail.starts_with('/'))
            })
        });
    }
    if let Some(readback) = readback {
        let transform = ui
            .ctx()
            .layer_transform_to_global(ui.layer_id())
            .unwrap_or_default();
        motion.end_with_exits(
            ui,
            Some(&mut |key, rect, opacity| {
                readback.record_exit(key, transform.mul_rect(rect), opacity);
            }),
        );
    } else {
        motion.end(ui);
    }
    scene.motion = motion;
    if moved {
        scene
            .images
            .retain(|key, _| key.0.is_empty() || visible_images.contains(key));
        scene
            .missing_images
            .retain(|key, _| visible_images.contains(key));
    }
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

pub(super) struct ScrollBar {
    pub track: Rect,
    pub thumb: Rect,
}

/// Scene bars use the same resolved scroll style as egui widgets.
pub(super) fn scroll_bar(
    rect: Rect,
    content_height: f32,
    offset: f32,
    style: &egui::style::ScrollStyle,
    (hot, active): (bool, bool),
) -> ScrollBar {
    let track = toolkit::scrollbar::track(rect, style);
    let length = toolkit::scrollbar::thumb_length(track, rect.height() / content_height, style);
    let fraction = offset / (content_height - rect.height());
    let width = toolkit::scrollbar::thumb_width(style, hot, active);
    ScrollBar {
        track,
        thumb: toolkit::scrollbar::thumb(track, length, fraction, width),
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
    let (now, pressed, scrolled) = ctx.input(|input| {
        (
            input.time,
            input.pointer.any_down() || input.pointer.any_pressed(),
            toolkit::tooltip::scrolled(input),
        )
    });
    match scene.hover.pass(now, candidate, pressed, scrolled) {
        super::tip::Outcome::Same => {}
        super::tip::Outcome::Show(at) => emit.push(SceneMessage::Tooltip(Some(at))),
        super::tip::Outcome::Hide => emit.push(SceneMessage::Tooltip(None)),
        super::tip::Outcome::Wait { after, hide } => {
            if hide {
                emit.push(SceneMessage::Tooltip(None));
            }
            ctx.request_repaint_after(after);
        }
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
    let sizes = toolkit::chrome::Chrome::of(ui.ctx()).style;
    let rect = Rect::from_min_size(full.min, vec2(full.width(), sizes.title_bar_height as f32));
    ui.painter().rect_filled(rect, 0.0, colour(bar.surface));
    let theme = scene.theme();
    let display =
        design::active_typography(Some(theme.typography()), design::TypographyRole::UiDisplay);
    let size = display.font_size as f32 * theme.interface_size_scale() * scene.text_scale();
    scene.text.draw(
        ui.painter(),
        pos2(rect.left() + sizes.space_roomy as f32, rect.center().y),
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
        ui.painter().rect_filled(
            close,
            sizes.control_radius,
            ui.visuals().widgets.hovered.weak_bg_fill,
        );
    }
    scene.text.draw(
        ui.painter(),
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
) -> Option<(u64, u32, u32, u32)> {
    let rect = viu::picture::placement(rect);
    let ink = panel_colour(&scene.panel, port_text(node, "color")).unwrap_or(ink);
    let key = match &item.source {
        Source::Tree => (String::new(), String::new(), item.id.clone()),
        Source::Row { list, item: row } => (list.clone(), row.clone(), item.id.clone()),
    };
    // Recheck misses at most once a second on existing paints. Never wake
    // the surface or decode again unless the source changed.
    let stamp = |failed| crate::images::row_stamp(port_text(node, "src"), failed);
    if let Some((next, old)) = scene.missing_images.get_mut(&key) {
        let now = ui.input(|i| i.time);
        if now >= *next && stamp(true).as_ref() != Some(&*old) {
            scene.missing_images.remove(&key);
            scene.images.remove(&key);
        } else if now >= *next {
            *next = now + 1.;
        }
    }
    // Only document pictures can affect layout (panel substitutions).
    // Resolve row assets on their first visible paint.
    if let Source::Row { list, item: row } = &item.source
        && !scene.images.contains_key(&key)
        && !scene.missing_images.contains_key(&key)
    {
        let tree = &scene.content.tree;
        let lists = &scene.content.lists;
        let data = &lists[list];
        let app = data
            .owner(tree, lists)
            .and_then(|owner| data.item(owner, row))
            .and_then(|v| v["app_id"].as_str())
            .unwrap_or(row);
        let image = crate::images::RowImage {
            key: &key,
            node,
            app,
        };
        let assets = crate::images::prepare(
            tree,
            Some(image),
            toolkit::icons::stroke_width(&scene.panel.theme),
        );
        if let Some(old) = stamp(assets.is_empty()) {
            let next = ui.input(|i| i.time) + 1.;
            scene.missing_images.insert(key.clone(), (next, old));
        }
        scene.images.extend(assets);
    }
    let Some(asset) = scene.images.get(&key).cloned() else {
        // Always visible, in the design foreground, even when no icon theme
        // or application icon is installed.
        let size = viu::picture::extent(node, Some(16.));
        let size = viu::icons::logical_size(size.x.min(size.y));
        toolkit::icons::image_of(ui.ctx(), toolkit::icons::Icon::Image, size, ink)
            .paint_at(ui, Rect::from_center_size(rect.center(), vec2(size, size)));
        return None;
    };
    let ppp = ui.ctx().pixels_per_point();
    let (cache, texture, tint) = match &asset {
        crate::images::Asset::Raster(raster) => {
            let cache = (raster.id, 0, 0, 0);
            let texture = scene.textures.entry(cache).or_insert_with(|| {
                let image = egui::ColorImage::from_rgba_unmultiplied(raster.size, &raster.rgba);
                ui.ctx().load_texture(
                    format!("scene-image-{}", raster.id),
                    image,
                    egui::TextureOptions::LINEAR,
                )
            });
            (cache, texture.id(), None)
        }
        crate::images::Asset::Svg(svg) => {
            let (pw, ph, logical_size) =
                viu::picture::svg_size(rect.size(), ppp, svg.catalogue.is_some());
            let dark_brand = svg.is_brand()
                && port_text(node, "color") == "panel.selected-foreground"
                && ink == Color32::BLACK;
            let variant = if dark_brand {
                0
            } else {
                logical_size.to_bits()
            };
            let cache = (svg.id, pw, ph, variant);
            let texture = match scene.textures.get(&cache) {
                Some(texture) => texture.id(),
                None => {
                    let dark;
                    let svg = if dark_brand {
                        dark = svg.dark_brand();
                        &dark
                    } else {
                        svg
                    };
                    let image = crate::images::rasterise_at(svg, pw, ph, logical_size)?;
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
            (cache, texture, svg.symbolic.then_some(ink))
        }
    };
    viu::picture::paint_at(painter, rect, texture, tint);
    Some(cache)
}

#[cfg(test)]
mod image_size_tests {
    use super::*;

    #[test]
    fn placed_images_accept_bad_sizes_and_bound_animated_texture_variants() {
        let document = scene::parse(
            "---\nscene: 1\nname: icons\ncitizen: test\n---\n```mix\nroot: {widget: \"image\", src: \"icon:bell\", w: 24, h: 24}\n```\n",
        ).unwrap();
        let tree = scene::resolve(&document).unwrap();
        let node = tree.nodes["root"].clone();
        let lists = crate::templates::validate_templates(&tree).unwrap();
        let mut scene = SceneUi::new(Arc::new(super::super::Content {
            tree,
            lists,
            revision: 1,
            frame: None,
            dialog: false,
        }));
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(2.5);
        scene.setup(&ctx);
        let mut placed = Placed {
            fitted_size: None,
            button: None,
            parent: None,
            key: "root".into(),
            id: "root".into(),
            source: Source::Tree,
            rect: Rect::ZERO,
            cell: false,
            scroll_ancestors: Vec::new(),
        };
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for size in [f32::INFINITY, f32::NAN, 0.0, -1.0] {
                placed.rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(size, size));
                let cache = paint_image(
                    &mut scene,
                    ui,
                    ui.painter(),
                    &placed,
                    &node,
                    placed.rect,
                    Color32::WHITE,
                )
                .unwrap();
                let expected = viu::icons::logical_size(size);
                assert_eq!(cache.3, expected.to_bits());
                assert_eq!(cache.1, (expected * 2.5).ceil() as u32);
                assert_eq!(cache.2, cache.1);
            }
            // Accumulate deliberately, bypassing the pass's normal eviction:
            // thousands of fractional placements still need only 113 textures.
            for step in 0..8_001 {
                let size = step as f32 / 100.0;
                placed.rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(size, size));
                assert!(
                    paint_image(
                        &mut scene,
                        ui,
                        ui.painter(),
                        &placed,
                        &node,
                        placed.rect,
                        Color32::WHITE
                    )
                    .is_some()
                );
            }
        });
        output.textures_delta.clear();
        assert_eq!(scene.textures.len(), 113);
        assert_eq!(ctx.pixels_per_point(), 2.5);
    }
}
