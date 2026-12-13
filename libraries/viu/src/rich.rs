// SPDX-License-Identifier: MIT OR Apache-2.0
//! Application-supplied menus, command bars, property fields and modal forms.
//! Command identity, availability and form outcomes remain application data.
use crate::widgets::{Intent, Widget};
use egui::{Rect, Ui};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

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
        {
            return Err("command items require unique ID, label and enabled flag".into());
        }
        if let Some(icon) = entry["icon"].as_str()
            && crate::icons::Icon::from_name(icon).is_none()
        {
            return Err("unknown command icon".into());
        }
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
                ui.menu_button(label(item), |ui| {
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
            ui.menu_button(text(item, "label"), |ui| {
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

fn native_menu(
    ui: &mut Ui,
    value: &Value,
    id: &str,
    mark: Option<&str>,
    events: &mut Vec<Intent>,
) -> egui::Response {
    let menus: Vec<_> = value
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| toolkit::menu::Menu {
            title: text(item, "label").into(),
            entries: native_entries(ui.ctx(), &item["children"]),
        })
        .collect();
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
            } else if form["effective"] == "bar" {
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
    if widget.kind != "dialog-form" || widget.properties["style"] == "command-search" {
        return draw_inner(ui, widget, value, geometry, events, images);
    }
    let key = egui::Id::unique((ui.ctx().viewport_id(), &widget.id, "dialog-text"));
    let previous = ui.ctx().data(|d| d.get_temp::<Value>(key));
    let mut local = previous.filter(|p| p["instance"] == value["instance"]).unwrap_or_else(|| {
        json!({"instance":value["instance"],"field":value["field"],"fields":value["fields"],"fresh":true})
    });
    let mut projected = value.clone();
    projected["field"] = local["field"].clone();
    if let Some(rows) = projected["fields"].as_array_mut() {
        for row in rows {
            if let Some(saved) = local["fields"]
                .as_array()
                .and_then(|rows| rows.iter().find(|r| r["id"] == row["id"]))
            {
                row["value"] = saved["value"].clone();
            }
        }
    }
    if widget.properties["required"] == true
        && local["field"].as_str().is_some_and(|s| s.trim().is_empty())
    {
        for choice in projected["choices"].as_array_mut().into_iter().flatten() {
            if choice["default"] == true {
                choice["enabled"] = json!(false);
            }
        }
    }
    projected["__focus_on_open"] = local["fresh"].clone();
    let mut internal = Vec::new();
    let response = draw_inner(ui, widget, &projected, geometry, &mut internal, images);
    local["fresh"] = json!(false);
    for intent in &internal {
        if intent.action == "edit" {
            if intent.value.is_string() {
                local["field"] = intent.value.clone();
            } else if let Some(rows) = local["fields"].as_array_mut() {
                for row in rows {
                    if let Some(edit) = intent.value.get(text(row, "id")) {
                        row["value"] = edit.clone();
                    }
                }
            }
        }
    }
    for mut intent in internal {
        if intent.action == "edit" && widget.properties["live"] != true && value["live"] != true {
            continue;
        }
        if intent.action == "answer" {
            let choice = find(&value["choices"], text(&intent.value, "choice"));
            let cancel = choice.map_or_else(
                || text(&intent.value, "choice") == "close",
                |c| c["cancel"] == true,
            );
            intent.value.as_object_mut().unwrap().remove("field");
            if !cancel {
                if widget.properties["required"] == true
                    && local["field"].as_str().is_some_and(|s| s.trim().is_empty())
                    && find(&value["choices"], text(&intent.value, "choice"))
                        .is_some_and(|c| c["default"] == true)
                {
                    continue;
                }
                if local["field"].is_string() {
                    intent.value["value"] = local["field"].clone();
                    intent.value["field"] = local["field"].clone();
                }
                if let Some(rows) = local["fields"].as_array() {
                    intent.value["fields"] = Value::Object(
                        rows.iter()
                            .map(|r| (text(r, "id").to_owned(), r["value"].clone()))
                            .collect(),
                    );
                }
            }
        }
        events.push(intent);
    }
    ui.ctx().data_mut(|d| d.insert_temp(key, local));
    response
}

fn focus_dialog_field(ui: &Ui, response: &egui::Response, value: &Value, text: &str) {
    if value["__focus_on_open"] == true {
        response.request_focus();
        if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), response.id) {
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(text.chars().count()),
                )));
            state.store(ui.ctx(), response.id);
        }
    }
}

fn draw_inner(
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
    if widget.kind == "dialog-form"
        && widget.properties["style"] == "gold"
        && widget.properties["presentation"] != "form"
        && (!value["grid"].is_array()
            || value["grid_striped"] == true
            || value["grid_monospace"] == true)
    {
        return gold_dialog(ui, widget, value, geometry, events);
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
                .on_hover_text("Window menu");
                geometry.insert(format!("{id}.toggle"), response.rect);
                if let Some(shown) = egui::Popup::menu(&response).show(|ui| {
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
            if gold && widget.properties["hostable"] != false {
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
            let response = if widget.properties["hostable"] != false
                && (state.hosted_actions || (gold && toolkit::titlebar::hosting::hosted(ui.ctx())))
            {
                ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
            } else if gold
                && value
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|item| item["icon"].is_string() && item.get("children").is_none())
            {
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
                let width = chrome.style.icon_button as f32;
                for item in value.as_array().unwrap().iter().rev() {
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
                    if item["macro_anchor"] == true || item["id"] == "help.macros" {
                        toolkit::macros::anchor(ui.ctx(), response.rect);
                    }
                    geometry.insert(format!("{id}.command.{}", text(item, "id")), response.rect);
                    if response.clicked() {
                        emit(events, id, "command", json!({"command":item["id"]}));
                    }
                    x -= width + chrome.style.title_control_spacing as f32;
                }
                ui.allocate_rect(bounds, egui::Sense::hover())
            } else {
                ui.allocate_ui_with_layout(
                    if widget.properties["hostable"] == false
                        && widget.properties["vertical"] != true
                    {
                        egui::vec2(0.0, ui.available_height())
                    } else {
                        ui.available_size_before_wrap()
                    },
                    if widget.properties["vertical"] == true {
                        egui::Layout::top_down(egui::Align::Center)
                    } else if widget.properties["reverse"]
                        .as_bool()
                        .unwrap_or(gold && widget.properties["hostable"] != false)
                    {
                        egui::Layout::right_to_left(egui::Align::Center)
                    } else {
                        egui::Layout::left_to_right(egui::Align::Center)
                    },
                    |ui| {
                        if widget.properties["style"] == "gold"
                            && widget.properties["hostable"] != false
                        {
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
                            ui.spacing_mut().item_spacing.x = toolkit::chrome::Chrome::of(ui.ctx())
                                .style
                                .title_control_spacing
                                as f32;
                        }
                        let mut items = value.as_array().into_iter().flatten().collect::<Vec<_>>();
                        if gold && widget.properties["hostable"] != false {
                            items.reverse();
                        }
                        for item in items {
                            if item["separator"] == true {
                                if widget.properties["vertical"] == true {
                                    toolkit::bars::hairline(ui);
                                } else {
                                    toolkit::bars::divider(
                                        ui,
                                        toolkit::bars::divider_height_of(ui.ctx()),
                                    );
                                }
                                continue;
                            }
                            let response = if item["primary"] == true {
                                ui.add_enabled(
                                    item["enabled"] == true,
                                    toolkit::button::PushButton::primary(text(item, "label")),
                                )
                            } else if widget.properties["style"] == "gold"
                                && item["icon"].as_str().is_some()
                            {
                                let icon =
                                    crate::icons::Icon::from_name(item["icon"].as_str().unwrap())
                                        .expect("validated icon");
                                ui.add_enabled(
                                    item["enabled"] == true,
                                    toolkit::button::IconButton::new(icon)
                                        .selected(item["checked"] == true)
                                        .tooltip(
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
                            let response = response.on_hover_text(text(item, "label"));
                            if item["macro_anchor"] == true {
                                toolkit::macros::anchor(ui.ctx(), response.rect);
                            }
                            geometry.insert(
                                format!("{id}.command.{}", text(item, "id")),
                                response.rect,
                            );
                            if item.get("children").is_some() {
                                egui::Popup::menu(&response)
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
                .align(egui::RectAlign::BOTTOM_END)
                .open_memory(None)
                .show(|ui| menu(ui, &target["children"], id, geometry, events));
            }
            response
        }
        "property-grid" => {
            ui.vertical(|ui| {
                egui::ScrollArea::vertical()
                    .id_salt((id, "fields"))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if widget.properties["preview"]["phase"] == "ready" {
                            images.draw(
                                ui,
                                &format!("{id}.preview"),
                                &widget.properties["preview"],
                            );
                            ui.add_space(8.0);
                        }
                        for field in value.as_array().into_iter().flatten() {
                            ui.label(egui::RichText::new(text(field, "label")).small().weak());
                            ui.add(egui::Label::new(text(field, "value")).wrap());
                            ui.add_space(4.0);
                        }
                    });
            })
            .response
        }
        "dialog-form" => {
            if widget.properties["style"] == "gold" {
                let dialog_id = egui::Id::unique((
                    ui.ctx().viewport_id(),
                    id,
                    "gold-dialog",
                    text(value, "instance"),
                    text(value, "title"),
                ));
                let mut field = value["field"].as_str().map(str::to_owned);
                let title_field = value["field_style"] == "title";
                let mut submitted = false;
                let choices: Vec<_> = value["choices"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|c| {
                        toolkit::dialog::Choice::new(
                            text(c, "label"),
                            if c["default"] == true {
                                toolkit::dialog::Role::Default
                            } else if c["cancel"] == true {
                                toolkit::dialog::Role::Cancel
                            } else {
                                toolkit::dialog::Role::Other
                            },
                        )
                        .enabled(c["enabled"] == true)
                    })
                    .collect();
                let mut dialog =
                    toolkit::dialog::Dialog::new(dialog_id, text(value, "title")).buttons(choices);
                if field.is_some() && !title_field {
                    dialog = dialog.width(egui::Rangef::new(480.0, 600.0));
                }
                let shown = dialog.show(ui.ctx(), |ui| {
                    if let Some(rows) = value["grid"].as_array() {
                        egui::ScrollArea::vertical()
                            .max_height(360.0)
                            .show(ui, |ui| {
                                egui::Grid::new((id, "shortcuts")).show(ui, |ui| {
                                    for row in rows {
                                        ui.label(text(row, "label"));
                                        let keys = row["keys"]
                                            .as_array()
                                            .map(|keys| {
                                                keys.iter()
                                                    .filter_map(Value::as_str)
                                                    .filter_map(toolkit::keymap::parse_chord)
                                                    .map(|s| ui.ctx().format_shortcut(&s))
                                                    .collect::<Vec<_>>()
                                                    .join(", ")
                                            })
                                            .unwrap_or_else(|| text(row, "shortcut").into());
                                        ui.weak(keys);
                                        ui.end_row();
                                    }
                                });
                            });
                    } else if !text(value, "body").is_empty() {
                        ui.add(egui::Label::new(text(value, "body")).wrap());
                    }
                    if !text(value, "note").is_empty() {
                        ui.weak(text(value, "note"));
                    }
                    if let Some(path) = field.as_mut() {
                        if !title_field {
                            ui.label(value["field_label"].as_str().unwrap_or("Path"));
                        }
                        let response = ui.add(
                            egui::TextEdit::singleline(path)
                                .id(dialog_id.with("field"))
                                .hint_text(text(value, "placeholder"))
                                .desired_width(if title_field {
                                    ui.spacing().text_edit_width
                                } else {
                                    f32::INFINITY
                                }),
                        );
                        focus_dialog_field(ui, &response, value, path);
                        geometry.insert(format!("{id}.field"), response.rect);
                        submitted =
                            response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if !response.has_focus() && ui.memory(|m| m.focused().is_none()) {
                            response.request_focus();
                        }
                        if response.changed() {
                            emit(events, id, "edit", json!(path));
                        }
                        if !title_field {
                            ui.label(egui::RichText::new(text(value, "status")).small().weak());
                        }
                    }
                });
                if let Some(index) = shown.chosen.or_else(|| {
                    if submitted {
                        value["choices"]
                            .as_array()?
                            .iter()
                            .position(|v| v["default"] == true && v["enabled"] == true)
                    } else {
                        None
                    }
                }) {
                    let choice = &value["choices"][index];
                    emit(
                        events,
                        id,
                        "answer",
                        json!({"choice":choice["id"],"field":field,"instance":value["instance"]}),
                    );
                    toolkit::dialog::Dialog::reset(ui.ctx(), dialog_id);
                } else if shown.dismissed {
                    emit(
                        events,
                        id,
                        "answer",
                        json!({"choice":"close","instance":value["instance"]}),
                    );
                    toolkit::dialog::Dialog::reset(ui.ctx(), dialog_id);
                }
                return ui.interact(shown.rect, dialog_id.with("receipt"), egui::Sense::hover());
            }
            let mut field = value["field"].as_str().map(str::to_owned);
            let modal = egui::Modal::new(egui::Id::unique((ui.ctx().viewport_id(), id, "modal")))
                .show(ui.ctx(), |ui| {
                    let width=value["width"].as_f64().unwrap_or(520.0) as f32;
                    ui.set_min_width(width.min(ui.ctx().content_rect().width()-32.0).max(280.0));
                    ui.set_max_width(width);
                    ui.heading(text(value, "title"));
                    if !text(value, "body").is_empty() {
                        egui::ScrollArea::vertical()
                            .id_salt((id, "body"))
                            .max_height(350.0)
                            .show(ui, |ui| {
                                ui.add(egui::Label::new(text(value, "body")).wrap());
                            });
                    }
                    if let Some(text) = field.as_mut() {
                        let edit=if value["multiline"]==true{egui::TextEdit::multiline(text).desired_rows(value["rows"].as_u64().unwrap_or(16) as usize).code_editor()}else{egui::TextEdit::singleline(text)};
                        let response = ui.add(
                            edit
                                .id(egui::Id::unique((ui.ctx().viewport_id(), id, "field")))
                                .desired_width(ui.available_width()),
                        );
                        focus_dialog_field(ui, &response, value, text);
                        geometry.insert(format!("{id}.field"), response.rect);
                        let marker = egui::Id::unique((
                            ui.ctx().viewport_id(),
                            id,
                            "modal-focused",
                        ));
                        if ui.ctx().data(|d|d.get_temp::<Value>(marker)).as_ref()!=Some(&value["instance"])
                            || (!response.has_focus() && ui.memory(|m|m.focused().is_none())) {
                            response.request_focus();
                            ui.ctx().data_mut(|d| d.insert_temp(marker,value["instance"].clone()));
                        }
                        if response.changed() {
                            emit(events, id, "edit", json!(text));
                        }
                    }
                    if !text(value, "error").is_empty() {
                        ui.colored_label(ui.visuals().error_fg_color, text(value, "error"));
                    }
                    let mut choices = |ui: &mut Ui| {
                        for choice in value["choices"].as_array().into_iter().flatten() {
                            let response = ui.add_enabled(
                                choice["enabled"] == true,
                                egui::Button::new(text(choice, "label")),
                            );
                            geometry.insert(
                                format!("{id}.choice.{}", text(choice, "id")),
                                response.rect,
                            );
                            if response.clicked() {
                                emit(
                                    events,
                                    id,
                                    "answer",
                                    json!({"choice":choice["id"],"field":field,"instance":value["instance"]}),
                                );
                            }
                        }
                    };
                    if value["choice_layout"] == "list" {
                        egui::ScrollArea::vertical()
                            .id_salt((id, "choices"))
                            .max_height(350.0)
                            .show(ui, |ui| {
                                ui.vertical(&mut choices);
                            });
                    } else {
                        ui.horizontal(choices);
                    }
                });
            if modal.should_close() {
                if let Some(cancel) = value["choices"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|c| c["cancel"] == true)
                {
                    emit(
                        events,
                        id,
                        "answer",
                        json!({"choice":cancel["id"],"field":field,"instance":value["instance"]}),
                    );
                }
            } else if ui.input(|i| {
                (value["multiline"] != true && i.key_pressed(egui::Key::Enter))
                    || (value["multiline"] == true
                        && i.modifiers.ctrl
                        && (i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::S)))
            }) && let Some(default) = value["choices"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|c| c["default"] == true && c["enabled"] == true)
            {
                emit(
                    events,
                    id,
                    "answer",
                    json!({"choice":default["id"],"field":field,"instance":value["instance"]}),
                );
            }
            modal.response
        }
        _ => ui.colored_label(egui::Color32::RED, "Unsupported rich widget"),
    }
}

fn gold_dialog(
    ui: &mut Ui,
    widget: &Widget,
    value: &Value,
    geometry: &mut BTreeMap<String, Rect>,
    events: &mut Vec<Intent>,
) -> egui::Response {
    use toolkit::dialog::{Choice, Dialog, Role};
    let id = &widget.id;
    let choices = value["choices"].as_array().unwrap();
    let key = egui::Id::unique((
        ui.ctx().viewport_id(),
        id,
        &value["instance"],
        &value["title"],
    ));
    let mut field = value["field"].as_str().map(str::to_owned);
    let mut accept = false;
    let shown=Dialog::new(key,text(value,"title")).buttons(choices.iter().map(|c|Choice::new(text(c,"label"),if c["default"]==true {Role::Default}else if c["cancel"]==true{Role::Cancel}else{Role::Other}).enabled(c["enabled"]==true)).collect()).show(ui.ctx(),|ui|{
        if let Some(field)=field.as_mut(){
            let response=if value["field_style"]=="title" {
                ui.add(egui::TextEdit::singleline(field).hint_text(text(value,"placeholder"))).accessible_name(text(value,"placeholder"))
            } else if value["field_fill"]==true {
                ui.add(egui::TextEdit::singleline(field).id(key.with("field")).desired_width(f32::INFINITY)).accessible_name(value["field_label"].as_str().unwrap_or(""))
            } else {
                toolkit::field::text(ui,field,text(value,"body"),420.0)
            };
            focus_dialog_field(ui,&response,value,field);
            geometry.insert(format!("{id}.field"),response.rect);
            if response.lost_focus() && ui.input(|i|i.key_pressed(egui::Key::Enter)){accept=true;}
            else if !response.has_focus() && ui.memory(|m| m.focused().is_none()){response.request_focus();}
            if response.changed(){emit(events,id,"edit",json!(field));}
        }else if !text(value,"body").is_empty(){ui.add(egui::Label::new(text(value,"body")).wrap());}
        if let Some(picks)=value["picks"].as_array(){
            ui.horizontal_wrapped(|ui|for pick in picks {if toolkit::selectable(ui,pick["selected"]==true,text(pick,"label")).clicked(){emit(events,id,"answer",json!({"choice":pick["id"],"instance":value["instance"]}));}});
        }
        if let Some(tools)=value["tools"].as_array(){
            ui.horizontal(|ui|for tool in tools {if ui.add_enabled(tool["enabled"]==true,toolkit::button::PushButton::secondary(text(tool,"label"))).clicked(){emit(events,id,"answer",json!({"choice":tool["id"],"instance":value["instance"]}));}});
            ui.add_space(8.0);
        }
        if let Some(fields)=value["fields"].as_array().filter(|_|value["fields_layout"]=="stack"){
            for row in fields {
                let mut buffer=text(row,"value").to_owned();
                let response=ui.add_enabled_ui(row["enabled"]==true,|ui|if row["multiline"]==true {ui.add(egui::TextEdit::multiline(&mut buffer).desired_rows(crate::widgets::whole(&row["rows"]).unwrap_or(4) as usize).desired_width(f32::INFINITY).hint_text(text(row,"hint"))).accessible_name(text(row,"label"))} else {toolkit::field::text(ui,&mut buffer,text(row,"hint"),ui.available_width()).accessible_name(text(row,"label"))}).inner;
                if fields.first()==Some(row) {focus_dialog_field(ui,&response,value,&buffer);}
                geometry.insert(format!("{id}.field.{}",text(row,"id")),response.rect);
                if response.changed(){let mut edit=serde_json::Map::new();edit.insert(text(row,"id").into(),json!(buffer));emit(events,id,"edit",Value::Object(edit));}
            }
        } else if let Some(fields)=value["fields"].as_array(){
            egui::Grid::new((id,"fields")).num_columns(2).show(ui,|ui|{
                let mut edits=serde_json::Map::new();
                for row in fields {
                    let caption=ui.label(text(row,"label"));let mut text_value=text(row,"value").to_owned();
                    let response=ui.add_enabled_ui(row["enabled"]==true,|ui|toolkit::field::text(ui,&mut text_value,text(row,"hint"),300.0_f32.max(ui.available_width())).accessible_name(text(row,"label")).labelled_by(caption.id)).inner;
                    if fields.first()==Some(row) {focus_dialog_field(ui,&response,value,&text_value);}
                    geometry.insert(format!("{id}.field.{}",text(row,"id")),response.rect);
                    if response.changed(){edits.insert(text(row,"id").to_owned(),json!(text_value));}
                    ui.end_row();
                }
                if !edits.is_empty(){emit(events,id,"edit",Value::Object(edits));}
            });
        }
        if let Some(error)=value["error"].as_str().filter(|error| !error.is_empty()){if value["error_warning"]==true{ui.add_space(6.0);}ui.colored_label(if value["error_warning"]==true{ui.visuals().warn_fg_color}else{ui.visuals().error_fg_color},error);}
        if let Some(lines)=value["lines"].as_str(){
            let max_height=ui.ctx().content_rect().height()*toolkit::chrome::Chrome::of(ui.ctx()).style.dialog_resize_max_share as f32/2.0;
            egui::ScrollArea::vertical().max_height(max_height).show(ui,|ui|{ui.label(lines);});
        }
        if let Some(commands)=value.get("shortcuts"){crate::command_palette::shortcuts(ui,commands);}

        if let Some(rows) = value["grid"].as_array() {
            egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                egui::Grid::new((id, "shortcuts"))
                    .striped(value["grid_striped"] == true)
                    .show(ui, |ui| {
                        for row in rows {
                            ui.label(text(row, "label"));
                            let keys = row["keys"].as_array().map(|keys| {
                                keys.iter().filter_map(Value::as_str)
                                    .filter_map(toolkit::keymap::parse_chord)
                                    .map(|s| ui.ctx().format_shortcut(&s))
                                    .collect::<Vec<_>>().join(", ")
                            }).unwrap_or_else(|| text(row, "shortcut").into());
                            if value["grid_monospace"] == true { ui.monospace(keys); }
                            else { ui.weak(keys); }
                            ui.end_row();
                        }
                    });
            });
        }
        if let Some(footer)=value["footer"].as_str(){ui.weak(footer);}
        if let Some(details)=value["details"].as_array(){
            ui.add_space(4.0);
            for row in details {let mut text=egui::RichText::new(text(row,"text"));if row["strong"]==true{text=text.strong();}
                if row["weak"]==true{text=text.weak();}ui.label(text);}
        }
        if let Some(rows)=value["grid"].as_array(){
            egui::ScrollArea::vertical().max_height(360.0).show(ui,|ui|{
                egui::Grid::new("shortcut-grid").show(ui,|ui|{
                    for row in rows {
                        let keys:Vec<String>=row["keys"].as_array().into_iter().flatten()
                            .filter_map(|key| key.as_str())
                            .map(|key|toolkit::keymap::parse_chord(key).map_or_else(||key.to_owned(),|key|ui.ctx().format_shortcut(&key)))
                            .collect();
                        ui.label(text(row,"label"));
                        ui.label(egui::RichText::new(keys.join(", ")).weak());
                        ui.end_row();
                    }
                });
            });
        }
        if let Some(items)=value["items"].as_array(){
          if value["row_layout"]=="selectable" {
            egui::ScrollArea::vertical().max_height(320.0).show(ui,|ui|{
                for row in items {
                    for c in row["choices"].as_array().unwrap(){
                        let response=ui.add_enabled_ui(c["enabled"]==true,|ui|toolkit::selectable(ui,false,text(c,"label"))).inner;
                        geometry.insert(format!("{id}.choice.{}",text(c,"id")),response.rect);
                        if response.clicked(){emit(events,id,"answer",json!({"choice":c["id"],"instance":value["instance"]}));}
                    }
                }
            });
          } else if value["row_layout"]=="inline" {
            for row in items {
              ui.horizontal(|ui|{
                ui.label(text(row,"label"));
                for c in row["choices"].as_array().unwrap(){
                  let response=ui.add_enabled(c["enabled"]==true,egui::Button::new(text(c,"label")));
                  geometry.insert(format!("{id}.choice.{}",text(c,"id")),response.rect);
                  if response.clicked(){emit(events,id,"answer",json!({"choice":c["id"],"field":field,"instance":value["instance"]}));}
                }
              });
            }
          } else {
            egui::ScrollArea::vertical().max_height(360.0).show(ui,|ui|{
                egui::Grid::new((id,"rows")).striped(true).show(ui,|ui|{
                    for row in items {
                        ui.label(text(row,"label"));
                        if let Some(shortcut)=row["shortcut"].as_str(){ui.monospace(toolkit::keymap::parse_chord(shortcut).map_or_else(||shortcut.to_owned(),|key|ui.ctx().format_shortcut(&key)));}
                        for c in row["choices"].as_array().unwrap(){
                            let response=ui.add_enabled(c["enabled"]==true,egui::Button::new(text(c,"label")));
                            geometry.insert(format!("{id}.choice.{}",text(c,"id")),response.rect);
                            if response.clicked(){emit(events,id,"answer",json!({"choice":c["id"],"field":field,"instance":value["instance"]}));}
                        }
                        ui.end_row();
                    }
                });
            });
          }
        }
    });
    for (index, rect) in &shown.buttons {
        geometry.insert(
            format!("{id}.choice.{}", text(&choices[*index], "id")),
            *rect,
        );
    }
    let chosen = shown.chosen.or_else(|| {
        if shown.dismissed {
            choices.iter().position(|c| c["cancel"] == true)
        } else if accept {
            choices
                .iter()
                .position(|c| c["default"] == true && c["enabled"] == true)
        } else {
            None
        }
    });
    if let Some(i) = chosen {
        emit(
            events,
            id,
            "answer",
            json!({"choice":choices[i]["id"],"field":field,"instance":value["instance"]}),
        );
        Dialog::reset(ui.ctx(), key);
    } else if shown.dismissed {
        emit(
            events,
            id,
            "answer",
            json!({"choice":"close","instance":value["instance"]}),
        );
        Dialog::reset(ui.ctx(), key);
    }
    ui.allocate_rect(shown.rect, egui::Sense::hover())
}

#[cfg(test)]
mod tests {
    use super::*;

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
            widget.properties = json!({"style":"gold", "hostable":false});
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
