// SPDX-License-Identifier: MIT OR Apache-2.0
//! Application-supplied menus, command bars, property fields and modal forms.
//! Command identity, availability and form outcomes remain application data.
use crate::widgets::{Intent, Widget};
use egui::{Rect, Ui};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use toolkit::tooltip::TooltipResponse;

pub const KINDS: &[&str] = &[
    "menubar",
    "command-bar",
    "property-grid",
    "dialog-form",
    "settings-browser",
];
#[derive(Clone, Default)]
struct MenuPresentation {
    settings: Value,
    service: Option<String>,
    popup: Option<(f32, bool)>,
    hosted_menu: bool,
    hosted_actions: bool,
    command_popup: Option<String>,
}
fn presentation_id(ctx: &egui::Context) -> egui::Id {
    egui::Id::unique((ctx.viewport_id(), "viu-menu-presentation"))
}
fn presentation(ctx: &egui::Context) -> MenuPresentation {
    let key = presentation_id(ctx);
    ctx.data(|data| data.get_temp(key)).unwrap_or_default()
}
/// Native window/menu policy is shared by scene and direct Rust callers.
/// A compositor-hosted menu is never claimed before a host adapter exists.
pub fn configure_menu(ctx: &egui::Context, settings: &Value, service: Option<&str>) {
    let key = presentation_id(ctx);
    ctx.data_mut(|data| {
        let state = data.get_temp_mut_or_default::<MenuPresentation>(key);
        state.settings = settings.clone();
        state.service = service.map(str::to_owned);
    });
}
/// Host acknowledgement is supplied by the owning native client, never
/// inferred from desktop branding alone. A foreign/unavailable host retains
/// the ordinary controls in the client.
pub fn configure_hosting(ctx: &egui::Context, menu: bool, actions: bool) {
    let key = presentation_id(ctx);
    ctx.data_mut(|d| {
        let p = d.get_temp_mut_or_default::<MenuPresentation>(key);
        p.hosted_menu = menu;
        p.hosted_actions = actions;
    });
}
pub fn command_popup(ctx: &egui::Context, id: &str) {
    let key = presentation_id(ctx);
    ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<MenuPresentation>(key)
            .command_popup = Some(id.into())
    });
    egui::Popup::open_id(
        ctx,
        egui::Id::unique((ctx.viewport_id(), "viu-hosted-command-popup")),
    );
    ctx.request_repaint();
}
pub fn menu_form(ctx: &egui::Context) -> Value {
    let state = presentation(ctx);
    let style = design::MenuStyle::resolve(
        state.settings["window.menu_style"]
            .as_str()
            .unwrap_or("bar"),
    );
    let side = design::MenuSide::resolve(
        state.settings["window.menu_side"]
            .as_str()
            .unwrap_or("left"),
    );
    let effective = if state.hosted_menu {
        "titlebar"
    } else if style == design::MenuStyle::Bar && ctx.content_rect().width() >= 640.0 {
        "bar"
    } else {
        "button"
    };
    json!({"style":style.name(),"side":side.name(),"effective":effective,"hosted":state.hosted_menu,"service":state.service})
}
/// Open the complete vertical menu at the top of this viewport. The normal
/// popup memory owns dismissal and Escape; no alternate input dispatcher.
pub fn menu_popup(ctx: &egui::Context, id: &str, args: &Value) -> Result<(), String> {
    if !args.is_object() {
        return Err("arguments must be an object".into());
    }
    let state = presentation(ctx);
    let side = match args.get("side") {
        None => design::MenuSide::resolve(
            state.settings["window.menu_side"]
                .as_str()
                .unwrap_or("left"),
        ),
        Some(value) => value
            .as_str()
            .and_then(design::MenuSide::from_name)
            .ok_or("side must be left, center or right")?,
    };
    let bounds = ctx.content_rect();
    let x = match args.get("x") {
        None => match side {
            design::MenuSide::Left => bounds.left(),
            design::MenuSide::Center => bounds.center().x,
            design::MenuSide::Right => bounds.right(),
        },
        Some(value) => value
            .as_f64()
            .filter(|x| x.is_finite() && (*x as f32).is_finite())
            .ok_or("x must be finite")? as f32,
    }
    .clamp(bounds.left(), bounds.right());
    let key = presentation_id(ctx);
    ctx.data_mut(|data| {
        data.get_temp_mut_or_default::<MenuPresentation>(key).popup =
            Some((x, side == design::MenuSide::Right))
    });
    egui::Popup::open_id(
        ctx,
        egui::Id::unique((ctx.viewport_id(), id, "vertical-menu")),
    );
    ctx.request_repaint();
    Ok(())
}
pub fn actions(kind: &str) -> Vec<&'static str> {
    match kind {
        "menubar" | "command-bar" => vec!["set", "command"],
        "dialog-form" => vec!["set", "edit", "answer"],
        "settings-browser" => vec![
            "set",
            "navigate",
            "query",
            "edit",
            "activate",
            "remove",
            "problem",
            "drawer.close",
            "focus.done",
            "fragment",
        ],
        _ => vec!["set"],
    }
}
fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}
fn entries(value: &Value, depth: usize, ids: &mut BTreeSet<String>) -> Result<(), String> {
    if depth > 8 {
        return Err("menu nesting exceeds eight levels".into());
    }
    let values = value.as_array().ok_or("command items must be an array")?;
    for entry in values {
        if entry["separator"] == true {
            continue;
        }
        if text(entry, "id").is_empty()
            || !ids.insert(text(entry, "id").into())
            || !entry["label"].is_string()
            || !entry["enabled"].is_boolean()
            || entry.get("destructive").is_some_and(|v| !v.is_boolean())
        {
            return Err("command items require unique ID, label and enabled flag".into());
        }
        if let Some(icon) = entry["icon"].as_str()
            && crate::icons::Icon::from_name(icon).is_none()
        {
            return Err("unknown command icon".into());
        }
        crate::drag_paths::validate(entry.get("drag_paths"))?;
        if entry.get("children").is_some() {
            entries(&entry["children"], depth + 1, ids)?;
        }
    }
    Ok(())
}
pub fn validate(kind: &str, value: &Value) -> Result<(), String> {
    match kind {
        "menubar" | "command-bar" => entries(value, 0, &mut BTreeSet::new()),
        "property-grid" => {
            let fields = value.as_array().ok_or("property fields must be an array")?;
            if fields
                .iter()
                .any(|f| !f["label"].is_string() || !f["value"].is_string())
            {
                Err("property fields require label and value strings".into())
            } else {
                Ok(())
            }
        }
        "dialog-form" => {
            crate::dialog_form::validate_options(value)?;
            for row in value["fields"].as_array().into_iter().flatten() {
                crate::dialog_form::validate_options(row)?;
            }
            if let Some(commands) = value.get("shortcuts") {
                crate::command_palette::validate(&json!({"open":false,"commands":commands}))?;
            }
            if !value["open"].is_boolean()
                || !value["title"].is_string()
                || !value["body"].is_string()
            {
                return Err("modal form requires open, title and body".into());
            }
            if value
                .get("field")
                .is_some_and(|f| !f.is_null() && !f.is_string())
            {
                return Err("modal form field must be string or null".into());
            }
            if let Some(selection) = value.get("field_selection")
                && (!value["field"].is_string() || field_selection(selection).is_none())
            {
                return Err("modal form field_selection requires two character offsets".into());
            }
            if value.get("fields").is_some_and(|f| {
                f.as_array().is_none_or(|rows| {
                    rows.len() > 32
                        || rows.iter().any(|r| {
                            !r["id"].is_string()
                                || !r["label"].is_string()
                                || !r["value"].is_string()
                                || !r["hint"].is_string()
                                || !r["enabled"].is_boolean()
                        })
                })
            }) {
                return Err("modal fields require bounded labelled text".into());
            }
            if value
                .get("max_field_bytes")
                .is_some_and(|v| v.as_u64().is_none_or(|n| n == 0 || n > 1_048_576))
                || value.get("multiline").is_some_and(|v| !v.is_boolean())
                || value
                    .get("rows")
                    .is_some_and(|v| v.as_u64().is_none_or(|n| !(1..=40).contains(&n)))
                || value.get("width").is_some_and(|v| {
                    v.as_f64()
                        .is_none_or(|n| !n.is_finite() || !(320.0..=1200.0).contains(&n))
                })
            {
                return Err("invalid bounded form editor options".into());
            }
            let mut ids = BTreeSet::new();
            entries(&value["choices"], 0, &mut ids)?;
            if let Some(rows) = value.get("grid") {
                let rows = rows
                    .as_array()
                    .filter(|r| r.len() <= 1024)
                    .ok_or("bounded dialog grid required")?;
                for row in rows {
                    if !row["label"].is_string()
                        || row.get("keys").is_some_and(|keys| {
                            keys.as_array().is_none_or(|keys| {
                                keys.len() > 16 || keys.iter().any(|k| !k.is_string())
                            })
                        })
                    {
                        return Err("dialog grid requires labels and shortcut strings".into());
                    }
                }
                for flag in ["grid_striped", "grid_monospace"] {
                    if value.get(flag).is_some_and(|v| !v.is_boolean()) {
                        return Err("dialog grid flags must be boolean".into());
                    }
                }
            }
            for key in ["picks", "tools"] {
                if let Some(rows) = value.get(key) {
                    entries(rows, 0, &mut ids)?;
                }
            }
            if let Some(items) = value.get("items") {
                let items = items
                    .as_array()
                    .filter(|r| r.len() <= 1024)
                    .ok_or("bounded dialog rows required")?;
                for row in items {
                    if !row["label"].is_string() {
                        return Err("dialog row label required".into());
                    }
                    entries(&row["choices"], 0, &mut ids)?;
                }
            }
            Ok(())
        }
        "settings-browser" => crate::settings_browser::validate(value),
        _ => Err("unknown rich control".into()),
    }
}
fn find<'a>(value: &'a Value, id: &str) -> Option<&'a Value> {
    for item in value.as_array().into_iter().flatten() {
        if item["enabled"] != true {
            continue;
        }
        if text(item, "id") == id {
            return Some(item);
        }
        if let Some(found) = find(&item["children"], id) {
            return Some(found);
        }
    }
    None
}
/// Resolve an application-owned menu path to native geometry identities.
/// Both labels and stable IDs are accepted; disabled/leaf/ambiguous paths
/// refuse before any input is queued.
pub fn menu_targets(value: &Value, id: &str, args: &Value) -> Result<Vec<String>, String> {
    validate("menubar", value)?;
    let mut names = Vec::new();
    if let Some(path) = args.get("path") {
        for entry in path.as_array().ok_or("menu path must be an array")? {
            names.push(entry.as_str().ok_or("menu path entries must be strings")?);
        }
    } else {
        names.push(args["menu"].as_str().ok_or("menu label or ID required")?);
    }
    if names.is_empty() || names.len() > 8 {
        return Err("menu path exceeds eight levels".into());
    }
    let mut level = value;
    let mut targets = Vec::new();
    for (depth, name) in names.into_iter().enumerate() {
        let matches: Vec<_> = level
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| text(item, "id") == name || text(item, "label") == name)
            .collect();
        if matches.len() != 1 || matches[0]["enabled"] != true || !matches[0]["children"].is_array()
        {
            return Err("unknown, disabled, ambiguous or leaf menu path".into());
        }
        let item = matches[0];
        targets.push(format!(
            "{id}.{}.{}",
            if depth == 0 { "menu" } else { "command" },
            text(item, "id")
        ));
        level = &item["children"];
    }
    Ok(targets)
}

pub fn menu_snapshot(value: &Value, id: &str, geometry: &BTreeMap<String, Rect>) -> Value {
    fn descend(value: &Value, id: &str, geometry: &BTreeMap<String, Rect>, path: &mut Vec<String>) {
        for item in value.as_array().into_iter().flatten() {
            if let Some(children) = item["children"].as_array()
                && children.iter().any(|child| {
                    geometry.contains_key(&format!("{id}.command.{}", text(child, "id")))
                })
            {
                path.push(text(item, "label").into());
                descend(&item["children"], id, geometry, path);
                break;
            }
        }
    }
    let mut path = Vec::new();
    descend(value, id, geometry, &mut path);
    json!({"open":!path.is_empty() || geometry.contains_key(&format!("{id}.popup")),"path":path})
}
pub fn admit(kind: &str, current: &Value, action: &str, payload: &Value) -> Result<(), String> {
    if kind == "settings-browser" {
        return crate::settings_browser::admit(current, action, payload);
    }
    validate(kind, current)?;
    match action {
        "command" => {
            if find(current, text(payload, "command"))
                .is_none_or(|item| item["enabled"] != true || item.get("children").is_some())
            {
                return Err("disabled or unknown command".into());
            }
        }
        "answer" => {
            if current["open"] != true
                || current
                    .get("instance")
                    .is_some_and(|instance| payload.get("instance") != Some(instance))
                || find(&current["choices"], text(payload, "choice"))
                    .or_else(|| find(&current["picks"], text(payload, "choice")))
                    .or_else(|| find(&current["tools"], text(payload, "choice")))
                    .or_else(|| {
                        current["items"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .find_map(|r| find(&r["choices"], text(payload, "choice")))
                    })
                    .is_none_or(|item| item["enabled"] != true)
            {
                return Err("disabled or unknown form choice".into());
            }
        }
        "edit" => {
            if let (Some(fields), Some(edits)) = (current["fields"].as_array(), payload.as_object())
            {
                if current["open"] != true
                    || edits.is_empty()
                    || edits.iter().any(|(key, v)| {
                        !v.as_str().is_some_and(|s| s.len() <= 65536)
                            || !fields
                                .iter()
                                .any(|r| r["id"] == *key && r["enabled"] == true)
                    })
                {
                    return Err("form is not editable".into());
                }
                return Ok(());
            }
            if current["open"] != true
                || !current["field"].is_string()
                || payload.as_str().is_none_or(|s| {
                    s.len() > current["max_field_bytes"].as_u64().unwrap_or(4096) as usize
                })
            {
                return Err("form is not editable".into());
            }
        }
        _ => {}
    }
    Ok(())
}
fn emit(events: &mut Vec<Intent>, id: &str, action: &str, value: Value) {
    events.push(Intent {
        id: id.into(),
        action: action.into(),
        value,
    });
}
fn label(item: &Value) -> egui::RichText {
    egui::RichText::new(format!(
        "{}{}",
        if item["checked"] == true { "✓  " } else { "" },
        text(item, "label")
    ))
}
fn menu(
    ui: &mut Ui,
    value: &Value,
    id: &str,
    geometry: &mut BTreeMap<String, Rect>,
    events: &mut Vec<Intent>,
) {
    for item in value.as_array().into_iter().flatten() {
        if item["separator"] == true {
            ui.separator();
            continue;
        }
        if item.get("children").is_some() {
            let shown = ui.add_enabled_ui(item["enabled"] == true, |ui| {
                toolkit::menu::button(ui, label(item), |ui| {
                    menu(ui, &item["children"], id, geometry, events)
                })
            });
            if ui.is_visible() && !ui.is_sizing_pass() {
                geometry.insert(
                    format!("{id}.command.{}", text(item, "id")),
                    shown.inner.response.rect,
                );
            }
        } else {
            let mut button = if let Some(icon) = item["icon"]
                .as_str()
                .and_then(crate::icons::Icon::from_name)
            {
                egui::Button::image_and_text(
                    crate::icons::image_of(ui.ctx(), icon, 16.0, ui.visuals().text_color()),
                    label(item),
                )
            } else {
                egui::Button::new(label(item))
            };
            if let Some(shortcut) = item["shortcut"].as_str() {
                button = button.shortcut_text(shortcut);
            }
            let response = ui.add_enabled(item["enabled"] == true, button);
            if ui.is_visible() && !ui.is_sizing_pass() {
                geometry.insert(format!("{id}.command.{}", text(item, "id")), response.rect);
            }
            if response.clicked() {
                emit(events, id, "command", json!({"command":item["id"]}));
                ui.close();
            }
        }
    }
}
fn menu_roots(
    ui: &mut Ui,
    value: &Value,
    id: &str,
    geometry: &mut BTreeMap<String, Rect>,
    events: &mut Vec<Intent>,
) {
    for item in value.as_array().into_iter().flatten() {
        let shown = ui.add_enabled_ui(item["enabled"] == true, |ui| {
            toolkit::menu::button(ui, text(item, "label"), |ui| {
                menu(ui, &item["children"], id, geometry, events)
            })
        });
        if ui.is_visible() && !ui.is_sizing_pass() {
            geometry.insert(
                format!("{id}.menu.{}", text(item, "id")),
                shown.inner.response.rect,
            );
        }
    }
}
fn native_entries(ctx: &egui::Context, value: &Value) -> Vec<toolkit::menu::Entry> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| {
            if item["separator"] == true {
                return toolkit::menu::Entry::Separator;
            }
            let children = native_entries(ctx, &item["children"]);
            toolkit::menu::Entry::Row(toolkit::menu::Row {
                id: if item["children"].is_array() {
                    None
                } else {
                    Some(text(item, "id").to_owned().into())
                },
                label: text(item, "label").into(),
                shortcut: crate::native_menu::shortcut(Some(ctx), item),
                enabled: item["enabled"] == true,
                checked: item["checked"].as_bool(),
                children,
            })
        })
        .collect()
}

pub(crate) fn menu_model(ctx: &egui::Context, value: &Value) -> Vec<toolkit::menu::Menu> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| toolkit::menu::Menu {
            title: text(item, "label").into(),
            entries: native_entries(ctx, &item["children"]),
        })
        .collect()
}

fn native_menu(
    ui: &mut Ui,
    value: &Value,
    id: &str,
    mark: Option<&str>,
    events: &mut Vec<Intent>,
) -> egui::Response {
    let menus = menu_model(ui.ctx(), value);
    let search = menus
        .iter()
        .position(|m| m.title == "Help")
        .map(toolkit::menu::Search::new);
    ui.allocate_ui_with_layout(
        ui.available_size_before_wrap(),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let form = toolkit::menu::form(ui.ctx());
            let hosted = form["hosted"] == true;
            crate::native_menu::header_mark(ui, mark, hosted);
            let picked = if hosted {
                let rect = ui.ctx().content_rect();
                let side = toolkit::chrome::Chrome::of(ui.ctx()).menu_side;
                let x = match side {
                    design::MenuSide::Left => rect.left(),
                    design::MenuSide::Center => rect.center().x,
                    design::MenuSide::Right => rect.right(),
                };
                toolkit::menu::data_picked_with_origin(
                    ui,
                    &menus,
                    search.as_ref(),
                    Some(egui::Rect::from_min_size(
                        egui::pos2(x, rect.top()),
                        egui::Vec2::ZERO,
                    )),
                )
            } else if form["effective"] == "bar"
                && crate::native_menu::row_fits(ui, menus.iter().map(|menu| menu.title.as_str()))
            {
                toolkit::menu::data_picked_with_origin(ui, &menus, search.as_ref(), None)
            } else {
                let response = ui.add(
                    toolkit::button::IconButton::new(toolkit::Icon::Menu).tooltip("Window menu"),
                );
                if (response.hovered() && ui.input(|i| i.pointer.primary_pressed()))
                    || (response.clicked() && !response.clicked_by(egui::PointerButton::Primary))
                {
                    toolkit::menu::toggle(ui.ctx());
                }
                toolkit::menu::data_picked_with_origin(
                    ui,
                    &menus,
                    search.as_ref(),
                    Some(response.rect),
                )
            };
            if let Some((command, palette)) = picked {
                emit(
                    events,
                    id,
                    "command",
                    json!({"command":command,"origin":if palette {"palette"}else{"menu"}}),
                );
            }
        },
    )
    .response
}

pub(crate) fn draw(
    ui: &mut Ui,
    widget: &Widget,
    value: &Value,
    geometry: &mut BTreeMap<String, Rect>,
    events: &mut Vec<Intent>,
    images: &mut crate::image_view::Images,
) -> egui::Response {
    let id = &widget.id;
    if widget.kind == "dialog-form" && widget.properties["style"] == "command-search" {
        let marker = egui::Id::unique((ui.ctx().viewport_id(), id, "search-instance"));
        let first =
            ui.ctx().data(|d| d.get_temp::<Value>(marker)).as_ref() != Some(&value["instance"]);
        let mut registry = toolkit::Registry::<()>::new();
        let mut catalogue = String::new();
        for (index, choice) in value["choices"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["enabled"] == true && c["id"] != "cancel")
            .enumerate()
        {
            let Some(slot) = crate::native_menu::native_id(ui.ctx(), text(choice, "id")) else {
                continue;
            };
            let Some(label) = crate::native_menu::label_slot(index) else {
                continue;
            };
            catalogue.push_str(&format!(
                "{} = {}\n",
                label,
                text(choice, "label").replace(['\r', '\n', '{', '}'], " ")
            ));
            registry.add(toolkit::Action {
                id: slot,
                label,
                menu: None,
                submenu: None,
                group: 0,
                shortcut: None,
                icon: None,
                enabled: toolkit::action::always,
                run: |_| {},
            });
        }
        let strings = toolkit::Strings::new(&catalogue);
        if first {
            toolkit::search::show(ui.ctx(), &registry, &(), &strings, false);
            ui.ctx()
                .data_mut(|d| d.insert_temp(marker, value["instance"].clone()));
        }
        if let Some(chosen) =
            toolkit::search::show(ui.ctx(), &registry, &(), &strings, value["open"] == true)
        {
            let choice = chosen
                .and_then(|(slot, _)| crate::native_menu::application_id(ui.ctx(), slot))
                .unwrap_or_else(|| "cancel".into());
            toolkit::search::show(ui.ctx(), &registry, &(), &strings, false);
            emit(
                events,
                id,
                "answer",
                json!({"choice":choice,"instance":value["instance"]}),
            );
        }
        return ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover());
    }
    if widget.kind == "dialog-form" {
        return crate::dialog_form::draw(ui, widget, value, geometry, events);
    }
    match widget.kind.as_str() {
        "settings-browser" => crate::settings_browser::draw(ui, id, value, geometry, events),
        "menubar" => {
            if widget.properties["native_menu"] == true {
                return native_menu(
                    ui,
                    value,
                    id,
                    widget.properties["header_icon"].as_str(),
                    events,
                );
            }
            let gold = widget.properties["style"] == "gold";
            let form = if gold {
                toolkit::menu::form(ui.ctx())
            } else {
                menu_form(ui.ctx())
            };
            let response = if form["hosted"] == true && !gold {
                ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
            } else if widget.properties["style"] == "gold" {
                let response = crate::native_menu::draw(
                    ui,
                    value,
                    form["effective"] != "bar",
                    widget.properties["header_icon"].as_str(),
                );
                if let Some(command) = crate::native_menu::picked(ui.ctx()) {
                    emit(events, id, "command", command);
                }
                response
            } else if form["effective"] == "bar" {
                egui::MenuBar::new()
                    .ui(ui, |ui| menu_roots(ui, value, id, geometry, events))
                    .response
            } else {
                let response = crate::icons::button(
                    ui,
                    crate::icons::Icon::from_name("menu").unwrap(),
                    "",
                    16.0,
                    None,
                    true,
                    false,
                )
                .with_tooltip("Window menu");
                geometry.insert(format!("{id}.toggle"), response.rect);
                if let Some(shown) = toolkit::menu::button_popup(ui, &response).show(|ui| {
                    menu_roots(ui, value, id, geometry, events);
                    ui.is_visible() && !ui.is_sizing_pass()
                }) && shown.inner
                {
                    geometry.insert(format!("{id}.popup"), shown.response.rect);
                }
                response
            };
            let popup = presentation(ui.ctx()).popup;
            if let Some((x, right)) = popup {
                let popup_id = egui::Id::unique((ui.ctx().viewport_id(), id, "vertical-menu"));
                if let Some(shown) = egui::Popup::new(
                    popup_id,
                    ui.ctx().clone(),
                    egui::Rect::from_min_max(
                        egui::pos2(x, ui.ctx().content_rect().top()),
                        egui::pos2(x, ui.ctx().content_rect().top()),
                    ),
                    ui.layer_id(),
                )
                .kind(egui::PopupKind::Menu)
                .frame(toolkit::menu::frame(ui))
                .layout(egui::Layout::top_down_justified(egui::Align::Min))
                .align(if right {
                    egui::RectAlign::BOTTOM_END
                } else {
                    egui::RectAlign::BOTTOM_START
                })
                .open_memory(None)
                .show(|ui| {
                    menu_roots(ui, value, id, geometry, events);
                    ui.is_visible() && !ui.is_sizing_pass()
                }) && shown.inner
                {
                    geometry.insert(format!("{id}.popup"), shown.response.rect);
                }
            }
            response
        }
        "command-bar" => {
            let state = presentation(ui.ctx());
            let gold = widget.properties["style"] == "gold";
            let hostable = widget.properties["hostable"] != false;
            let gold_icon_bar = gold
                && value.as_array().is_some_and(|items| {
                    items
                        .iter()
                        .all(|item| item["icon"].is_string() && item.get("children").is_none())
                });
            if gold && hostable {
                let items = value
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|item| {
                        Some(toolkit::titlebar::IconBarItem {
                            command: crate::native_menu::native_id(ui.ctx(), item["id"].as_str()?)?,
                            icon: crate::icons::Icon::from_name(item["icon"].as_str()?)?,
                            tooltip: item["shortcut"]
                                .as_str()
                                .and_then(toolkit::keymap::parse_chord)
                                .map_or_else(
                                    || text(item, "label").into(),
                                    |s| {
                                        format!(
                                            "{} ({})",
                                            text(item, "label"),
                                            ui.ctx().format_shortcut(&s)
                                        )
                                    },
                                ),
                            enabled: item["enabled"] == true,
                            toggled: item["checked"] == true,
                        })
                    })
                    .collect::<Vec<_>>();
                toolkit::titlebar::hosting::publish(ui.ctx(), &items);
            }
            let response = if hostable
                && (state.hosted_actions || (gold && toolkit::titlebar::hosting::hosted(ui.ctx())))
            {
                ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
            } else if hostable && gold_icon_bar {
                // Match the native title bar's fixed cells. Repeated automatic
                // layout quantises every advance and accumulates fractional
                // drift under compact density and text scaling.
                let chrome = toolkit::chrome::Chrome::of(ui.ctx());
                let bounds = ui.available_rect_before_wrap();
                let pad = if chrome.band.actions.alignment() == design::title_band::Alignment::Right
                {
                    if crate::window_frame::client_of(ui.ctx())
                        && chrome
                            .captions
                            .alignment(design::title_band::Alignment::Right)
                            == design::title_band::Alignment::Right
                    {
                        chrome.metrics.caption_gap
                    } else {
                        chrome.metrics.title_bar_margin
                    }
                } else {
                    0.0
                };
                let mut x = bounds.right() - pad;
                if crate::window_frame::client_of(ui.ctx())
                    && chrome.band.actions.alignment() == design::title_band::Alignment::Right
                    && chrome
                        .captions
                        .alignment(design::title_band::Alignment::Right)
                        == design::title_band::Alignment::Right
                {
                    let native_right =
                        ui.ctx().content_rect().right() - 3.0 * chrome.metrics.caption_width;
                    if (native_right - bounds.right()).abs() < 0.1 {
                        x = native_right - pad;
                    }
                }
                let width = chrome.style.control as f32;
                for item in value.as_array().unwrap().iter().rev() {
                    // Keep the whole hit target in the assigned toolbar.
                    if x - width < bounds.left() - 0.001 {
                        break;
                    }
                    let rect = Rect::from_min_max(
                        egui::pos2(x - width, bounds.top()),
                        egui::pos2(x, bounds.bottom()),
                    );
                    let mut cell = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(rect)
                            .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    );
                    let tip = item["shortcut"]
                        .as_str()
                        .and_then(toolkit::keymap::parse_chord)
                        .map_or_else(
                            || text(item, "label").to_owned(),
                            |shortcut| {
                                format!(
                                    "{} ({})",
                                    text(item, "label"),
                                    ui.ctx().format_shortcut(&shortcut)
                                )
                            },
                        );
                    let response = cell.add_enabled(
                        item["enabled"] == true,
                        toolkit::button::IconButton::new(
                            crate::icons::Icon::from_name(text(item, "icon")).unwrap(),
                        )
                        .titlebar()
                        .selected(item["checked"] == true)
                        .tooltip(tip),
                    );
                    let response = crate::drag_paths::button(response, id, item);
                    if item["macro_anchor"] == true || item["id"] == "help.macros" {
                        toolkit::macros::anchor(ui.ctx(), response.rect);
                    }
                    geometry.insert(format!("{id}.command.{}", text(item, "id")), response.rect);
                    if response.clicked() {
                        emit(events, id, "command", json!({"command":item["id"]}));
                    }
                    x -= width + chrome.style.space_snug as f32;
                }
                ui.allocate_rect(bounds, egui::Sense::hover())
            } else {
                let horizontal_height = if !hostable && widget.properties["vertical"] != true {
                    let push = toolkit::button::IconButton::side_of(ui.ctx(), Default::default());
                    let icon = if gold_icon_bar {
                        toolkit::button::icon_button_of(ui.ctx())
                    } else {
                        push
                    };
                    let default = ui.spacing().interact_size.y;
                    value
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|item| {
                            if item["separator"] == true {
                                toolkit::bars::divider_height_of(ui.ctx())
                            } else if item["primary"] == true
                                || (gold
                                    && item["icon_only"] == true
                                    && item["framed_icon"] == true
                                    && item["icon"]
                                        .as_str()
                                        .and_then(crate::icons::Icon::from_name)
                                        .is_some())
                            {
                                push
                            } else if gold && item["icon"].as_str().is_some() {
                                icon
                            } else if item["icon"]
                                .as_str()
                                .and_then(crate::icons::Icon::from_name)
                                .is_some()
                            {
                                (16.0 + 2.0 * ui.spacing().button_padding.y).max(default)
                            } else if gold {
                                push
                            } else {
                                default
                            }
                        })
                        .fold(0.0_f32, f32::max)
                } else {
                    0.0
                };
                ui.allocate_ui_with_layout(
                    if !hostable && widget.properties["vertical"] != true {
                        egui::vec2(0.0, horizontal_height)
                    } else {
                        ui.available_size_before_wrap()
                    },
                    if widget.properties["vertical"] == true {
                        egui::Layout::top_down(egui::Align::Center)
                    } else if widget.properties["reverse"]
                        .as_bool()
                        .unwrap_or(gold && hostable)
                    {
                        egui::Layout::right_to_left(egui::Align::Center)
                    } else {
                        egui::Layout::left_to_right(egui::Align::Center)
                    },
                    |ui| {
                        if gold && hostable {
                            let chrome = toolkit::chrome::Chrome::of(ui.ctx());
                            if chrome.band.actions.alignment()
                                == design::title_band::Alignment::Right
                            {
                                let pad = if crate::window_frame::client_of(ui.ctx())
                                    && chrome
                                        .captions
                                        .alignment(design::title_band::Alignment::Right)
                                        == design::title_band::Alignment::Right
                                {
                                    chrome.metrics.caption_gap
                                } else {
                                    chrome.metrics.title_bar_margin
                                };
                                ui.add_space(pad);
                            }
                            ui.spacing_mut().item_spacing.x =
                                toolkit::chrome::Chrome::of(ui.ctx()).style.space_snug as f32;
                        } else {
                            let gap = toolkit::panel::item_gap(ui);
                            if widget.properties["vertical"] == true {
                                ui.spacing_mut().item_spacing.y =
                                    toolkit::chrome::Chrome::of(ui.ctx()).style.space_xs as f32;
                            } else {
                                ui.spacing_mut().item_spacing.x = gap;
                            }
                        }
                        let mut items = value.as_array().into_iter().flatten().collect::<Vec<_>>();
                        if gold && hostable {
                            items.reverse();
                        }
                        for item in items {
                            if item["separator"] == true {
                                ui.add_space(toolkit::panel::group_gap(ui));
                                continue;
                            }
                            let response = if item["primary"] == true {
                                ui.add_enabled(
                                    item["enabled"] == true,
                                    toolkit::button::PushButton::primary(text(item, "label")),
                                )
                            } else if gold
                                && item["icon_only"] == true
                                && item["framed_icon"] == true
                                && let Some(icon) = item["icon"]
                                    .as_str()
                                    .and_then(crate::icons::Icon::from_name)
                            {
                                ui.add_enabled(
                                    item["enabled"] == true,
                                    toolkit::button::PushButton::secondary_icon(
                                        icon,
                                        text(item, "label"),
                                    ),
                                )
                            } else if gold && item["icon"].as_str().is_some() {
                                let icon =
                                    crate::icons::Icon::from_name(item["icon"].as_str().unwrap())
                                        .expect("validated icon");
                                let button = toolkit::button::IconButton::new(icon);
                                let button =
                                    if !hostable && widget.properties["button_size"] == "toolbar" {
                                        toolkit::button::IconButton::toolbar(ui, icon)
                                    } else if gold_icon_bar && !hostable {
                                        button.size(toolkit::button::icon_button_of(ui.ctx()))
                                    } else {
                                        button
                                    };
                                ui.add_enabled(
                                    item["enabled"] == true,
                                    button.selected(item["checked"] == true).tooltip(
                                        item["shortcut"]
                                            .as_str()
                                            .and_then(toolkit::keymap::parse_chord)
                                            .map_or_else(
                                                || text(item, "label").to_owned(),
                                                |s| {
                                                    format!(
                                                        "{} ({})",
                                                        text(item, "label"),
                                                        ui.ctx().format_shortcut(&s)
                                                    )
                                                },
                                            ),
                                    ),
                                )
                            } else if let Some(icon) = item["icon"]
                                .as_str()
                                .and_then(crate::icons::Icon::from_name)
                            {
                                crate::icons::button(
                                    ui,
                                    icon,
                                    if item["icon_only"] == true {
                                        ""
                                    } else {
                                        text(item, "label")
                                    },
                                    16.0,
                                    None,
                                    item["enabled"] == true,
                                    item["checked"] == true,
                                )
                            } else if gold {
                                ui.add_enabled(
                                    item["enabled"] == true,
                                    toolkit::button::PushButton::secondary(text(item, "label")),
                                )
                            } else {
                                if item["primary"] == true {
                                    ui.add_enabled(
                                        item["enabled"] == true,
                                        toolkit::button::PushButton::primary(text(item, "label")),
                                    )
                                } else {
                                    ui.add_enabled(
                                        item["enabled"] == true,
                                        egui::Button::new(label(item)),
                                    )
                                }
                            };
                            let response = crate::drag_paths::button(response, id, item);
                            if gold && item["id"] == "help.macros" {
                                let viewport = ui.ctx().viewport_id();
                                // Match the toolkit titlebar's viewport-scoped popup keys.
                                let anchor = egui::Id::unique((viewport, "macro-anchor"));
                                let busy = egui::Id::unique((viewport, "macro-busy"));
                                ui.ctx().data_mut(|d| d.insert_temp(anchor, response.rect));
                                if ui.ctx().data(|d| d.get_temp::<bool>(busy)).unwrap_or(false) {
                                    let chrome = toolkit::chrome::Chrome::of(ui.ctx());
                                    ui.painter().circle_filled(
                                        response.rect.right_top()
                                            + egui::vec2(
                                                -chrome.metrics.menu_row_padding.x / 2.0,
                                                chrome.metrics.menu_row_padding.y,
                                            ),
                                        chrome.style.hairline_width as f32 * 2.0,
                                        chrome.palette.accent,
                                    );
                                }
                            }
                            let shortcut = item["shortcut"]
                                .as_str()
                                .and_then(toolkit::keymap::parse_chord)
                                .map(|key| ui.ctx().format_shortcut(&key));
                            let response = response.with_tooltip(toolkit::tooltip::text(
                                text(item, "label"),
                                shortcut.as_deref(),
                            ));
                            if item["macro_anchor"] == true {
                                toolkit::macros::anchor(ui.ctx(), response.rect);
                            }
                            geometry.insert(
                                format!("{id}.command.{}", text(item, "id")),
                                response.rect,
                            );
                            if item.get("children").is_some() {
                                toolkit::menu::button_popup(ui, &response)
                                    .show(|ui| menu(ui, &item["children"], id, geometry, events));
                            } else if response.clicked() {
                                emit(events, id, "command", json!({"command":item["id"]}));
                            }
                        }
                    },
                )
                .response
            };
            if let Some(target) = state.command_popup.as_deref().and_then(|id| {
                value.as_array()?.iter().find(|item| {
                    text(item, "id") == id && item["enabled"] == true && item["children"].is_array()
                })
            }) {
                let bounds = ui.ctx().content_rect();
                egui::Popup::new(
                    egui::Id::unique((ui.ctx().viewport_id(), "viu-hosted-command-popup")),
                    ui.ctx().clone(),
                    egui::Rect::from_min_size(bounds.right_top(), egui::Vec2::ZERO),
                    ui.layer_id(),
                )
                .kind(egui::PopupKind::Menu)
                .frame(toolkit::menu::frame(ui))
                .align(egui::RectAlign::BOTTOM_END)
                .open_memory(None)
                .show(|ui| menu(ui, &target["children"], id, geometry, events));
            }
            response
        }
        "property-grid" => {
            ui.vertical(|ui| {
                toolkit::pane_scroll::show(
                    ui,
                    egui::ScrollArea::vertical()
                        .id_salt((id, "fields"))
                        .auto_shrink([false, false]),
                    |ui| {
                        if widget.properties["preview"]["phase"] == "ready" {
                            images.draw(
                                ui,
                                &format!("{id}.preview"),
                                &widget.properties["preview"],
                            );
                            ui.add_space(
                                toolkit::chrome::Chrome::of(ui.ctx()).style.space_md as f32,
                            );
                        }
                        let body_font =
                            toolkit::collection::font(ui, toolkit::collection::metrics(ui).body);
                        let body_values = widget.properties["values"] == "body";
                        for field in value.as_array().into_iter().flatten() {
                            ui.label(egui::RichText::new(text(field, "label")).small().weak());
                            let value = text(field, "value");
                            if field["elide"] == "middle" {
                                let shown =
                                    crate::elide::fit(ui, value, &body_font, ui.available_width());
                                let elided = shown != value;
                                let label = egui::Label::new(
                                    egui::RichText::new(shown).font(body_font.clone()),
                                );
                                let response = ui.add(label.extend());
                                if elided {
                                    response.with_tooltip(value);
                                }
                            } else {
                                let mut text = egui::RichText::new(value);
                                if body_values {
                                    text = text.font(body_font.clone());
                                }
                                ui.add(egui::Label::new(text).wrap());
                            }
                            ui.add_space(
                                toolkit::chrome::Chrome::of(ui.ctx()).style.space_sm as f32,
                            );
                        }
                    },
                );
            })
            .response
        }
        _ => ui.colored_label(egui::Color32::RED, "Unsupported rich widget"),
    }
}

/// Validated `[start, end]` character offsets of a dialog field's initial selection.
pub(crate) fn field_selection(value: &Value) -> Option<[usize; 2]> {
    let [start, end] = value.as_array()?.as_slice() else {
        return None;
    };
    let start = usize::try_from(crate::widgets::whole(start)?).ok()?;
    let end = usize::try_from(crate::widgets::whole(end)?).ok()?;
    (start <= end).then_some([start, end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn property_grid_body_values_are_opt_in() {
        let contents = "1 folder, 65 files (14.7 KiB)";
        let ctx = egui::Context::default();
        let mut widgets = crate::widgets::Widgets::default();
        let mut widget = Widget::new(
            "properties",
            "property-grid",
            "Properties",
            json!([{"label":"Contents", "value":contents}]),
        );
        for body_values in [false, true] {
            if body_values {
                widget.properties = json!({"values":"body"});
            }
            let mut expected_font = egui::FontId::default();
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let default_font = egui::FontId::proportional(24.0);
                ui.style_mut()
                    .text_styles
                    .insert(egui::TextStyle::Body, default_font.clone());
                let body_font =
                    toolkit::collection::font(ui, toolkit::collection::metrics(ui).body);
                assert_ne!(default_font, body_font);
                expected_font = if body_values { body_font } else { default_font };
                widgets.begin_frame();
                widgets.widget(ui, &widget, &json!({}));
            });
            output.textures_delta.clear();
            let value = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == contents => {
                        Some(&text.galley.job.sections[0].format.font_id)
                    }
                    _ => None,
                })
                .expect("painted property value");
            assert_eq!(value, &expected_font);
        }
    }

    #[test]
    fn gold_frame_action_icons_use_menu_title_ink_at_fractional_scale() {
        fn image_tints(shape: &egui::Shape, colours: &mut Vec<egui::Color32>) {
            match shape {
                egui::Shape::Rect(rect) if rect.brush.is_some() => {
                    colours.push(rect.fill);
                }
                egui::Shape::Vec(shapes) => {
                    for shape in shapes {
                        image_tints(shape, colours);
                    }
                }
                _ => {}
            }
        }
        for mode in design::Mode::ALL {
            let ctx = egui::Context::default();
            toolkit::install(
                &ctx,
                &toolkit::Theme::for_context(design::DesignContext {
                    scheme: design::Scheme::Crimson,
                    mode,
                    ..Default::default()
                }),
            );
            ctx.set_pixels_per_point(2.5);
            let ink = toolkit::chrome::Chrome::of(&ctx).palette.text_dim;
            let mut widget = Widget::new(
                "actions",
                "command-bar",
                "",
                json!([
                    {"id":"layout", "label":"Layout", "icon":"layout-grid", "enabled":true},
                    {"id":"search", "label":"Search", "icon":"search", "enabled":true},
                    {"id":"keys", "label":"Keys", "icon":"keyboard", "enabled":true},
                    {"id":"theme", "label":"Theme", "icon":"sun", "enabled":true}
                ]),
            );
            widget.properties = json!({"style":"gold"});
            widget.validate_model(&json!({})).unwrap();
            let mut widgets = crate::widgets::Widgets::default();
            for state in 0..4 {
                let mut input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(180.0, 40.0),
                    )),
                    ..Default::default()
                };
                if state > 1 {
                    let pos = widgets.geometry["actions.command.search"].center();
                    input.events.push(egui::Event::PointerMoved(pos));
                    if state == 3 {
                        input.events.push(egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed: true,
                            modifiers: Default::default(),
                        });
                    }
                }
                let mut output = ctx.run_ui(input, |ui| {
                    widgets.begin_frame();
                    widgets.widget(ui, &widget, &json!({}));
                });
                let mut colours = Vec::new();
                for shape in &output.shapes {
                    image_tints(&shape.shape, &mut colours);
                }
                output.textures_delta.clear();
                if state > 0 {
                    assert_eq!(colours.len(), 4, "{mode:?}/{state}");
                    assert!(
                        colours.iter().all(|c| *c == ink),
                        "{mode:?}/{state}: {colours:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn gold_shortcut_grid_reaches_the_live_widget_renderer() {
        let rows: Vec<_> = (0..23)
            .map(|i| {
                json!({
                    "label":format!("Command {i}"), "keys":["Ctrl+Shift+T"]
                })
            })
            .collect();
        let mut widget = Widget::new(
            "keys",
            "dialog-form",
            "Keys",
            json!({
                "open":true, "title":"Keyboard Shortcuts", "body":"", "instance":"keys",
                "grid":rows,"grid_striped":true,"grid_monospace":true,
                "choices":[{"id":"done","label":"Close","enabled":true,"default":true}]
            }),
        );
        widget.properties = json!({"style":"gold"});
        let mut widgets = crate::widgets::Widgets::default();
        let ctx = egui::Context::default();
        for _ in 0..3 {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 560.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    widgets.begin_frame();
                    assert!(widgets.widget(ui, &widget, &json!({})).is_empty());
                },
            )
            .drop_without_applying_deltas();
        }
        assert!(
            widgets.geometry["keys"].height() > 400.0,
            "shortcut rows must contribute to the dialog body"
        );
        widget.initial["grid"][0]["keys"] = json!(42);
        assert!(validate("dialog-form", &widget.initial).is_err());
    }
}
