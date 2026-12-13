// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! One native dialog host, draft, field routine and focus lifetime for every
//! dialog-form layout. Application policy remains in the Mix behaviour.

use crate::widgets::{Intent, Widget};
use egui::{Context, Id, Key, Rect, Response, Ui};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use toolkit::dialog::{Choice, Dialog, Role};

#[derive(Clone)]
struct Draft {
    instance: Value,
    dialog: Id,
    field: Option<String>,
    fields: BTreeMap<String, String>,
    opener: Option<Id>,
    focused: bool,
    owned: HashSet<Id>,
}

fn key(ctx: &Context, id: &str) -> Id {
    Id::unique((ctx.viewport_id(), id, "dialog-text"))
}

/// Retire disappeared overlays as well as controls explicitly set to closed.
#[derive(Default)]
pub(crate) struct Dialogs {
    contexts: HashMap<Id, Context>,
    visible: HashSet<Id>,
}

impl Dialogs {
    pub fn begin_frame(&mut self) {
        self.visible.clear();
    }
    pub fn track(&mut self, ctx: &Context, id: &str) {
        let key = key(ctx, id);
        self.visible.insert(key);
        self.contexts.insert(key, ctx.clone());
    }
    pub fn hide(&mut self, ctx: &Context, id: &str) {
        let key = key(ctx, id);
        close(ctx, key);
        self.contexts.remove(&key);
    }
    pub fn finish_frame(&mut self) {
        let mut gone: Vec<_> = self
            .contexts
            .keys()
            .filter(|id| !self.visible.contains(id))
            .copied()
            .collect();
        // Retire the focused child before its parent if a whole stack closes.
        while !gone.is_empty() {
            let index = gone
                .iter()
                .position(|id| {
                    let ctx = &self.contexts[id];
                    ctx.memory(|m| m.focused()).is_some_and(|focus| {
                        ctx.data(|d| d.get_temp::<Draft>(*id))
                            .is_some_and(|d| d.owned.contains(&focus))
                    })
                })
                .unwrap_or_default();
            let key = gone.remove(index);
            close(&self.contexts.remove(&key).unwrap(), key);
        }
    }
}

fn close(ctx: &Context, key: Id) {
    let draft = ctx.data_mut(|d| {
        let draft = d.get_temp::<Draft>(key);
        d.remove::<Draft>(key);
        draft
    });
    if let Some(draft) = draft {
        Dialog::reset(ctx, draft.dialog);
        // A replacement dialog may already have taken focus this pass.
        let focused = ctx.memory(|m| m.focused());
        if focused.is_none_or(|id| draft.owned.contains(&id))
            && let Some(opener) = draft.opener
        {
            ctx.memory_mut(|m| m.request_focus(opener));
        }
    }
}

fn text<'a>(value: &'a Value, name: &str) -> &'a str {
    value[name].as_str().unwrap_or("")
}

/// Syntactic checks are local; a behaviour's refusal is supplied as data.
fn field_reason(text: &str, options: &Value) -> Option<String> {
    if options["required"] == true && text.trim().is_empty() {
        Some("A value is required.".into())
    } else if let Some(max) =
        crate::widgets::whole(&options["max_len"]).filter(|max| text.chars().count() as u64 > *max)
    {
        Some(format!("Use at most {max} characters."))
    } else {
        options["field_error"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    }
}

pub(crate) fn validate_options(options: &Value) -> Result<(), String> {
    if options.get("required").is_some_and(|v| !v.is_boolean())
        || options
            .get("max_len")
            .is_some_and(|v| crate::widgets::whole(v).is_none())
        || options
            .get("field_error")
            .is_some_and(|v| !v.is_null() && !v.is_string())
    {
        return Err(
            "dialog field requires boolean required, integer max_len and text field_error".into(),
        );
    }
    Ok(())
}

fn options(widget: &Widget, value: &Value) -> Value {
    let mut options = widget.properties.clone();
    for name in [
        "field_error",
        "required",
        "max_len",
        "multiline",
        "rows",
        "placeholder",
    ] {
        if let Some(value) = value.get(name) {
            options[name] = value.clone();
        }
    }
    // The single document field historically uses the code editor font;
    // multiline rows such as an Email signature retain the normal font.
    options["code_editor"] = json!(value["multiline"] == true);
    options
}

#[derive(Default)]
struct Focus {
    field: Option<Id>,
    default: Option<Id>,
    control: Option<Id>,
    owned: HashSet<Id>,
}

impl Focus {
    fn control(&mut self, response: &Response, default: bool, destructive: bool) {
        self.owned.insert(response.id);
        if response.enabled() && !destructive {
            self.control.get_or_insert(response.id);
            if default {
                self.default.get_or_insert(response.id);
            }
        }
    }
    fn apply(self, ctx: &Context, draft: &mut Draft) {
        eprintln!("DIALOG_FOCUS opening={} field={:?} default={:?} current={:?}", !draft.focused, self.field, self.default, ctx.memory(|m| m.focused()));
        draft.owned = self.owned;
        if !draft.focused {
            if let Some(target) = self.field.or(self.default).or(self.control) {
                ctx.memory_mut(|m| m.request_focus(target));
            }
            draft.focused = true;
        }
    }
}

struct FieldResponse {
    changed: bool,
    submit: bool,
}

/// Every single-line, title, multiline and multi-row dialog field comes here.
fn field(
    ui: &mut Ui,
    id: Id,
    buffer: &mut String,
    name: &str,
    options: &Value,
    opening: bool,
    focus: &mut Focus,
) -> (Response, FieldResponse) {
    ui.vertical(|ui| {
        let multiline = options["multiline"] == true;
        let mut edit = if multiline {
            egui::TextEdit::multiline(buffer)
        } else {
            egui::TextEdit::singleline(buffer)
        };
        if options["code_editor"] == true {
            edit = edit.code_editor();
        }
        if let Some(rows) = options["rows"].as_u64() {
            edit = edit.desired_rows(rows as usize);
        }
        let response = ui
            .add_enabled(
                options["enabled"] != false,
                edit.id(id)
                    .desired_width(ui.available_width())
                    .hint_text(text(options, "placeholder")),
            )
            .accessible_name(name);
        focus.owned.insert(response.id);
        if response.enabled() && focus.field.is_none() {
            focus.field = Some(response.id);
            if opening
                && let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), response.id)
            {
                    state
                        .cursor
                        .set_char_range(Some(egui::text::CCursorRange::two(
                            egui::text::CCursor::new(0),
                            egui::text::CCursor::new(buffer.chars().count()),
                        )));
                    state.store(ui.ctx(), response.id);
            }
        }
        let submit = (response.has_focus() || response.lost_focus())
            && ui.input(|i| {
                if multiline {
                    i.modifiers.ctrl && (i.key_pressed(Key::Enter) || i.key_pressed(Key::S))
                } else {
                    i.key_pressed(Key::Enter)
                }
            });
        eprintln!("DIALOG_FIELD {:?} opening={opening} enabled={} focused={} lost={} submit={submit} changed={} text={buffer:?}", response.id, response.enabled(), response.has_focus(), response.lost_focus(), response.changed());
        // An owner may refuse a submission while retaining this instance. Enter
        // commits the field without abandoning its editing focus in that case.
        if submit && !multiline && response.lost_focus() {
            response.request_focus();
        }
        let reason = field_reason(buffer, options);
        if let Some(reason) = reason {
            ui.colored_label(ui.visuals().error_fg_color, reason);
        }
        let result = FieldResponse {
            changed: response.changed(),
            submit,
        };
        (response, result)
    })
    .inner
}

fn choice(value: &Value) -> Choice {
    Choice::new(
        text(value, "label"),
        if value["cancel"] == true {
            Role::Cancel
        } else if value["default"] == true {
            Role::Default
        } else {
            Role::Other
        },
    )
    .enabled(value["enabled"] == true)
    .destructive(value["destructive"] == true)
    .disabled_reason(value["reason"].as_str().map(str::to_owned))
}

fn reason(draft: &Draft, value: &Value, primary: &Value) -> Option<String> {
    if let Some(field) = &draft.field
        && let Some(reason) = field_reason(field, primary)
    {
        return Some(reason);
    }
    for row in value["fields"].as_array().into_iter().flatten() {
        if row["enabled"] != false
            && let Some(reason) = draft
                .fields
                .get(text(row, "id"))
                .and_then(|s| field_reason(s, row))
        {
            return Some(reason);
        }
    }
    None
}

fn gate(choices: &mut [Choice], reason: Option<&str>, value: &Value) {
    for choice in choices {
        if choice.role == Role::Default {
            if let Some(reason) = reason {
                choice.enabled = false;
                choice.disabled_reason = Some(reason.into());
            }
            if !choice.enabled && choice.disabled_reason.is_none() {
                choice.disabled_reason = Some(
                    value["ok_reason"]
                        .as_str()
                        .unwrap_or("This choice is unavailable.")
                        .into(),
                );
            }
        }
    }
}

fn answer(
    events: &mut Vec<Intent>,
    widget: &Widget,
    draft: &Draft,
    value: &Value,
    choice: &Value,
    cancel: bool,
) {
    let mut body = json!({"choice":choice,"instance":draft.instance});
    if !cancel {
        if let Some(field) = &draft.field {
            body["value"] = json!(field);
            body["field"] = json!(field);
        }
        if let Some(rows) = value["fields"].as_array() {
            body["fields"] = Value::Object(
                rows.iter()
                    .filter_map(|row| {
                        let id = text(row, "id");
                        draft.fields.get(id).map(|s| (id.to_owned(), json!(s)))
                    })
                    .collect(),
            );
        }
    }
    events.push(Intent {
        id: widget.id.clone(),
        action: "answer".into(),
        value: body,
    });
}

pub(crate) fn draw(
    ui: &mut Ui,
    widget: &Widget,
    value: &Value,
    geometry: &mut BTreeMap<String, Rect>,
    events: &mut Vec<Intent>,
) -> Response {
    let state_key = key(ui.ctx(), &widget.id);
    let previous = ui.ctx().data(|d| d.get_temp::<Draft>(state_key));
    let mut draft = if let Some(draft) = previous
        .as_ref()
        .filter(|d| d.instance == value["instance"])
    {
        draft.clone()
    } else {
        let dialog = state_key.with(&value["instance"]);
        Dialog::reset(ui.ctx(), dialog);
        Draft {
            instance: value["instance"].clone(),
            dialog,
            field: value["field"].as_str().map(str::to_owned),
            fields: BTreeMap::new(),
            opener: previous.map_or_else(|| ui.memory(|m| m.focused()), |d| d.opener),
            focused: false,
            owned: HashSet::new(),
        }
    };
    let mut focus = Focus::default();
    let mut submit = false;
    let primary = options(widget, value);
    let opening = !draft.focused;
    let list = value["choice_layout"] == "list";
    let mut choices: Vec<_> = value["choices"]
        .as_array()
        .into_iter()
        .flatten()
        .map(choice)
        .collect();
    let mut picked: Option<(Value, bool)> = None;
    let mut edits = serde_json::Map::new();
    let mut field_changed = false;
    let mut dialog = Dialog::new(draft.dialog, text(value, "title"));
    if let Some(width) = value["width"].as_f64() {
        dialog = dialog.width(egui::Rangef::new(width as f32, width as f32));
    }
    let shown = dialog
        .enabled(ui.is_enabled())
        .buttons(if list { Vec::new() } else { choices.clone() })
        .show_with_choices(ui.ctx(), |ui, footer| {
            egui::ScrollArea::vertical()
                .id_salt(draft.dialog.with("body"))
                .max_height(body_height(ui))
                .show(ui, |ui| {
                    if (draft.field.is_none() || widget.properties["presentation"] == "form")
                        && !text(value, "body").is_empty()
                    {
                        ui.add(egui::Label::new(text(value, "body")).wrap());
                    }
                    if !text(value, "note").is_empty() {
                        ui.weak(text(value, "note"));
                    }
                    if let Some(buffer) = &mut draft.field {
                        let name = [
                            text(value, "field_label"),
                            widget.label.as_str(),
                            text(value, "placeholder"),
                            text(value, "body"),
                            text(value, "title"),
                            "Value",
                        ]
                        .into_iter()
                        .find(|s| !s.is_empty())
                        .unwrap();
                        if value["field_style"] != "title" {
                            ui.label(name);
                        }
                        let (response, result) = field(
                            ui,
                            draft.dialog.with("field"),
                            buffer,
                            name,
                            &primary,
                            opening,
                            &mut focus,
                        );
                        geometry.insert(format!("{}.field", widget.id), response.rect);
                        field_changed = result.changed;
                        submit |= result.submit;
                        if !text(value, "status").is_empty() {
                            ui.weak(text(value, "status"));
                        }
                    }
                    let mut rows = |ui: &mut Ui| {
                        for row in value["fields"].as_array().into_iter().flatten() {
                            let id = text(row, "id");
                            let name = row["label"]
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .unwrap_or(id);
                            ui.label(name);
                            let buffer = draft
                                .fields
                                .entry(id.into())
                                .or_insert_with(|| text(row, "value").into());
                            let mut opts = row.clone();
                            opts["placeholder"] = row["hint"].clone();
                            let (response, result) = field(
                                ui,
                                draft.dialog.with(("field", id)),
                                buffer,
                                name,
                                &opts,
                                opening,
                                &mut focus,
                            );
                            geometry.insert(format!("{}.field.{id}", widget.id), response.rect);
                            if result.changed {
                                edits.insert(id.into(), json!(buffer));
                            }
                            submit |= result.submit;
                            if value["fields_layout"] != "stack" {
                                ui.end_row();
                            }
                        }
                    };
                    if value["fields"]
                        .as_array()
                        .is_some_and(|rows| !rows.is_empty())
                    {
                        if value["fields_layout"] == "stack" {
                            rows(ui);
                        } else {
                            egui::Grid::new(draft.dialog.with("fields"))
                                .num_columns(2)
                                .show(ui, rows);
                        }
                    }
                    for group in ["picks", "tools"] {
                        if value[group].as_array().is_none_or(|rows| rows.is_empty()) {
                            continue;
                        }
                        ui.horizontal_wrapped(|ui| {
                            for row in value[group].as_array().into_iter().flatten() {
                                let item = choice(row);
                                let enter = ui.input(|i| i.key_pressed(Key::Enter));
                                let response = if group == "picks" {
                                    ui.add_enabled_ui(item.enabled, |ui| {
                                        toolkit::selectable(
                                            ui,
                                            row["selected"] == true,
                                            &item.label,
                                        )
                                    })
                                    .inner
                                } else {
                                    item.show(ui, ui.spacing().interact_size.x)
                                };
                                focus.control(&response, false, item.destructive);
                                if item.activated(ui, &response) && !(item.destructive && enter) {
                                    picked = Some((row["id"].clone(), row["cancel"] == true));
                                }
                            }
                        });
                    }
                    if !text(value, "error").is_empty() {
                        ui.colored_label(ui.visuals().error_fg_color, text(value, "error"));
                    }
                    if let Some(lines) = value["lines"].as_str() {
                        egui::ScrollArea::vertical()
                            .id_salt(draft.dialog.with("lines"))
                            .max_height(body_height(ui))
                            .show(ui, |ui| {
                                ui.label(lines);
                            });
                    }
                    if let Some(commands) = value.get("shortcuts") {
                        crate::command_palette::shortcuts(ui, commands);
                    }
                    if let Some(rows) = value["grid"].as_array() {
                        egui::ScrollArea::vertical()
                            .id_salt(draft.dialog.with("grid-scroll"))
                            .max_height(body_height(ui))
                            .show(ui, |ui| {
                                egui::Grid::new(draft.dialog.with("grid"))
                                    .striped(value["grid_striped"] == true)
                                    .show(ui, |ui| {
                                        for row in rows {
                                            ui.label(text(row, "label"));
                                            let keys = row["keys"]
                                                .as_array()
                                                .map(|keys| {
                                                    keys.iter()
                                                        .filter_map(Value::as_str)
                                                        .map(|key| {
                                                            toolkit::keymap::parse_chord(key)
                                                                .map_or_else(
                                                                    || key.to_owned(),
                                                                    |key| {
                                                                        ui.ctx()
                                                                            .format_shortcut(&key)
                                                                    },
                                                                )
                                                        })
                                                        .collect::<Vec<_>>()
                                                        .join(", ")
                                                })
                                                .unwrap_or_else(|| text(row, "shortcut").into());
                                            if value["grid_monospace"] == true {
                                                ui.monospace(keys);
                                            } else {
                                                ui.weak(keys);
                                            }
                                            ui.end_row();
                                        }
                                    });
                            });
                    }
                    for row in value["details"].as_array().into_iter().flatten() {
                        let mut label = egui::RichText::new(text(row, "text"));
                        if row["strong"] == true {
                            label = label.strong();
                        }
                        if row["weak"] == true {
                            label = label.weak();
                        }
                        ui.label(label);
                    }
                    for row in value["items"].as_array().into_iter().flatten() {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(text(row, "label"));
                            if let Some(keys) = row["shortcut"].as_str() {
                                ui.monospace(keys);
                            }
                            for c in row["choices"].as_array().into_iter().flatten() {
                                let item = choice(c);
                                let response = item.show(ui, ui.spacing().interact_size.x);
                                focus.control(&response, false, item.destructive);
                                geometry.insert(
                                    format!("{}.choice.{}", widget.id, text(c, "id")),
                                    response.rect,
                                );
                                if item.activated(ui, &response) {
                                    picked = Some((c["id"].clone(), c["cancel"] == true));
                                }
                            }
                        });
                    }
                    if let Some(footer) = value["footer"].as_str() {
                        ui.weak(footer);
                    }
                    let refused = reason(&draft, value, &primary);
                    gate(&mut choices, refused.as_deref(), value);
                    if list {
                        egui::ScrollArea::vertical()
                            .id_salt(draft.dialog.with("choices"))
                            .max_height(body_height(ui))
                            .show(ui, |ui| {
                                for (index, item) in choices.iter().enumerate() {
                                    let response = item.show(ui, ui.available_width());
                                    focus.control(
                                        &response,
                                        item.role == Role::Default,
                                        item.destructive,
                                    );
                                    geometry.insert(
                                        format!(
                                            "{}.choice.{}",
                                            widget.id,
                                            text(&value["choices"][index], "id")
                                        ),
                                        response.rect,
                                    );
                                    if item.activated(ui, &response) {
                                        picked = Some((
                                            value["choices"][index]["id"].clone(),
                                            item.role == Role::Cancel,
                                        ));
                                    }
                                }
                            });
                    } else {
                        footer.clone_from_slice(&choices);
                    }
                });
        });
    for (index, rect) in &shown.buttons {
        geometry.insert(
            format!(
                "{}.choice.{}",
                widget.id,
                text(&value["choices"][*index], "id")
            ),
            *rect,
        );
    }
    for (index, id) in &shown.button_ids {
        focus.owned.insert(*id);
        let choice = &choices[*index];
        if ui.is_enabled() && choice.enabled && !choice.destructive {
            focus.control.get_or_insert(*id);
            if choice.role == Role::Default {
                focus.default.get_or_insert(*id);
            }
        }
    }
    focus.apply(ui.ctx(), &mut draft);
    let default = || {
        choices
            .iter()
            .position(|c| ui.is_enabled() && c.role == Role::Default && c.enabled && !c.destructive)
    };
    if let Some(index) = shown.chosen.or_else(|| submit.then(default).flatten()) {
        picked = Some((
            value["choices"][index]["id"].clone(),
            choices[index].role == Role::Cancel,
        ));
    }
    if shown.dismissed {
        picked = choices
            .iter()
            .position(|c| c.role == Role::Cancel && c.enabled)
            .map(|i| (value["choices"][i]["id"].clone(), true))
            .or(Some((json!("close"), true)));
    }
    if widget.properties["live"] == true || value["live"] == true {
        if field_changed {
            events.push(Intent {
                id: widget.id.clone(),
                action: "edit".into(),
                value: json!(draft.field),
            });
        }
        if !edits.is_empty() {
            events.push(Intent {
                id: widget.id.clone(),
                action: "edit".into(),
                value: Value::Object(edits),
            });
        }
    }
    if let Some((choice, cancel)) = picked {
        answer(events, widget, &draft, value, &choice, cancel);
    }
    ui.ctx().data_mut(|d| d.insert_temp(state_key, draft));
    ui.allocate_rect(shown.rect, egui::Sense::hover())
}

fn body_height(ui: &Ui) -> f32 {
    ui.ctx().content_rect().height()
        * toolkit::chrome::Chrome::of(ui.ctx())
            .style
            .dialog_resize_max_share as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_reasons_count_unicode_and_accept_app_refusals() {
        assert!(field_reason(" \t", &json!({"required":true})).is_some());
        assert!(field_reason("é🦀", &json!({"max_len":2})).is_none());
        assert!(field_reason("é🦀", &json!({"max_len":2.0})).is_none());
        assert!(field_reason("é🦀x", &json!({"max_len":2})).is_some());
        assert_eq!(
            field_reason("name", &json!({"field_error":"Already used"})).as_deref(),
            Some("Already used")
        );
    }
}
