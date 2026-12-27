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
    pub fn finish_frame(&mut self, documents: &crate::documents::Focus) -> bool {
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
            let ctx = self.contexts.remove(&key).unwrap();
            let retired = close(&ctx, key, |ctx, opener| {
                if self.visible.is_empty() {
                    documents.dialog_opener(ctx, opener)
                } else {
                    opener
                }
            });
            // A dialog that replaced this one in the same frame saw its focus
            // as the opener. Hand on the opener that is still there.
            if let Some(retired) = retired {
                for heir in &self.visible {
                    ctx.data_mut(|d| {
                        if let Some(mut next) = d.get_temp::<Draft>(*heir)
                            && next.opener.is_some_and(|id| retired.owned.contains(&id))
                        {
                            next.opener = retired.opener;
                            d.insert_temp(*heir, next);
                        }
                    });
                }
            }
        }
        !self.visible.is_empty()
    }
}

fn close(
    ctx: &Context,
    key: Id,
    opener: impl FnOnce(&Context, Option<Id>) -> Option<Id>,
) -> Option<Draft> {
    let draft = ctx.data_mut(|d| {
        let draft = d.get_temp::<Draft>(key);
        d.remove::<Draft>(key);
        draft
    });
    if let Some(draft) = &draft {
        Dialog::reset(ctx, draft.dialog);
        // A replacement dialog may already have taken focus this pass.
        let focused = ctx.memory(|m| m.focused());
        if focused.is_none_or(|id| draft.owned.contains(&id))
            && let Some(target) = opener(ctx, draft.opener)
        {
            ctx.memory_mut(|m| m.request_focus(target));
            ctx.request_repaint();
        }
    }
    draft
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
        "field_selection",
    ] {
        if let Some(value) = value.get(name) {
            options[name] = value.clone();
        }
    }
    // The single document field historically uses the code editor font;
    // multiline rows such as an Email signature retain the normal font.
    if options["code_editor"].is_null() {
        options["code_editor"] = json!(value["multiline"] == true);
    }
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
        let enabled = options["enabled"] != false;
        let rows = crate::widgets::whole(&options["rows"])
            .unwrap_or(4)
            .clamp(1, 32) as usize;
        let hint = text(options, "placeholder");
        let width = ui.available_width();
        let response = if options["code_editor"] == true {
            let edit = if multiline {
                egui::TextEdit::multiline(buffer).desired_rows(rows)
            } else {
                egui::TextEdit::singleline(buffer)
            };
            let edit = edit
                .code_editor()
                .id(id)
                .desired_width(width)
                .hint_text(hint);
            if multiline && enabled {
                let output = edit.show(ui);
                crate::widgets::multiline_page_keys(ui, output, buffer)
            } else {
                ui.add_enabled(enabled, edit)
            }
        } else {
            let edit = toolkit::field::text_edit(buffer, hint, width)
                .id(id)
                .invalid(!text(options, "field_error").is_empty());
            if multiline && enabled {
                let output = edit.multiline(rows).show(ui);
                crate::widgets::multiline_page_keys(ui, output, buffer)
            } else if multiline {
                ui.add_enabled(false, edit.multiline(rows))
            } else {
                ui.add_enabled(enabled, edit)
            }
        }
        .accessible_name(name);
        focus.owned.insert(response.id);
        // A new ScrollArea measures its body with disabled responses. The
        // authored enabled flag still identifies the opening focus target;
        // waiting for that measurement to end would consume the opening and
        // incorrectly focus a footer button instead.
        if options["enabled"] != false && focus.field.is_none() {
            focus.field = Some(response.id);
            if opening && let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), response.id) {
                // The whole text unless the owner names a range, e.g. a
                // file name's stem without its extension.
                let len = buffer.chars().count();
                let [start, end] =
                    crate::rich::field_selection(&options["field_selection"]).unwrap_or([0, len]);
                state
                    .cursor
                    .set_char_range(Some(egui::text::CCursorRange::two(
                        egui::text::CCursor::new(start.min(len)),
                        egui::text::CCursor::new(end.min(len)),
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

#[derive(Clone, Copy)]
enum AnswerFields {
    None,
    Field,
    Draft,
}

impl AnswerFields {
    fn unless_cancelled(self, cancel: bool) -> Self {
        if cancel { Self::None } else { self }
    }
}

fn answer(
    events: &mut Vec<Intent>,
    widget: &Widget,
    draft: &Draft,
    value: &Value,
    choice: &Value,
    fields: AnswerFields,
) {
    let mut body = json!({"choice":choice,"instance":draft.instance});
    if matches!(fields, AnswerFields::Field) {
        body["field"] = json!(draft.field);
    }
    if matches!(fields, AnswerFields::Draft) {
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
    let mut fresh = false;
    let mut draft = if let Some(draft) = previous
        .as_ref()
        .filter(|d| d.instance == value["instance"])
    {
        draft.clone()
    } else {
        fresh = true;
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
    let items = value["items"].as_array().filter(|items| !items.is_empty());
    let mut choices: Vec<_> = value["choices"]
        .as_array()
        .into_iter()
        .flatten()
        .map(choice)
        .collect();
    let mut picked = None;
    let mut edits = serde_json::Map::new();
    let mut field_changed = false;
    let mut dialog = Dialog::new(draft.dialog, text(value, "title"));
    let width = value["width"].as_f64().map(|width| width as f32);
    if let Some(width) = width {
        dialog = dialog.width(egui::Rangef::new(width, width));
    }
    let shown = dialog
        .enabled(ui.is_enabled())
        .quick_entrance(value["quick_entrance"] == true)
        .buttons(if list { Vec::new() } else { choices.clone() })
        .show_with_choices(ui.ctx(), |ui, footer| {
            // The dialog scrolls a body with more than its room: stay inside it,
            // or a long list would have two scroll bars.
            let max_body_height = body_height(ui).min(ui.available_height());
            let available_width = ui.available_width();
            let dialog_width = available_width.min(ui.clip_rect().width());
            // The button row already takes the available width. Without it,
            // fill only the dialog's minimum so the scroll area cannot widen it.
            let body_width = if footer.is_empty() {
                width
                    .unwrap_or_else(|| toolkit::dialog::width_of(ui.ctx()).min)
                    .min(dialog_width)
            } else {
                dialog_width
            };
            if fresh {
                toolkit::dialog::rewind(ui, draft.dialog.with("body"));
            }
            let mut body_scroll = egui::ScrollArea::vertical();
            if items.is_some() {
                // Measure item layouts against the body limit even if the
                // dialog was shorter on the previous frame. The body still
                // shrinks to fit its contents.
                body_scroll = body_scroll.min_scrolled_height(max_body_height);
            }
            body_scroll
                .id_salt(draft.dialog.with("body"))
                .max_height(max_body_height)
                .show_viewport(ui, |ui, viewport| {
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
                                    picked = Some((
                                        row["id"].clone(),
                                        AnswerFields::Draft
                                            .unless_cancelled(item.role == Role::Cancel),
                                    ));
                                }
                            }
                        });
                    }
                    if !text(value, "error").is_empty() {
                        let color = if value["error_warning"] == true {
                            ui.add_space(6.0);
                            ui.visuals().warn_fg_color
                        } else {
                            ui.visuals().error_fg_color
                        };
                        ui.colored_label(color, text(value, "error"));
                    }
                    if let Some(lines) = value["lines"].as_str() {
                        ui.label(lines);
                    }
                    if let Some(commands) = value.get("shortcuts") {
                        crate::command_palette::shortcuts(ui, commands, fresh);
                    }
                    if let Some(rows) = value["grid"].as_array() {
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
                                                    toolkit::keymap::parse_chord(key).map_or_else(
                                                        || key.to_owned(),
                                                        |key| ui.ctx().format_shortcut(&key),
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
                    if let Some(items) = items {
                        let list_height = |ui: &Ui| {
                            let footer_height = value["footer"].as_str().map_or(0.0, |text| {
                                let label = egui::RichText::new(text).weak();
                                let label = egui::WidgetText::from(label);
                                let galley = label.into_galley(
                                    ui,
                                    None,
                                    ui.available_width(),
                                    egui::TextStyle::Body,
                                );
                                galley.size().y + ui.spacing().item_spacing.y
                            });
                            (ui.available_height() - footer_height).max(0.0)
                        };
                        let list_width = ui.available_width();
                        // Less the body's own bar, when it has one.
                        let fill_width = body_width - (available_width - viewport.width());
                        let selectable = value["row_layout"] == "selectable";
                        let mut row_choices = |ui: &mut Ui, row: &Value| {
                            for c in row["choices"].as_array().into_iter().flatten() {
                                let item = choice(c);
                                let enter = selectable
                                    && item.destructive
                                    && ui.input(|i| i.key_pressed(Key::Enter));
                                let response = if selectable {
                                    ui.add_enabled_ui(item.enabled, |ui| {
                                        toolkit::selectable(ui, false, &item.label)
                                    })
                                    .inner
                                } else {
                                    item.show(ui, ui.spacing().interact_size.x)
                                };
                                focus.control(&response, false, item.destructive);
                                geometry.insert(
                                    format!("{}.choice.{}", widget.id, text(c, "id")),
                                    response.rect,
                                );
                                if item.activated(ui, &response) && !enter {
                                    let fields = if selectable {
                                        AnswerFields::None
                                    } else {
                                        AnswerFields::Field
                                    };
                                    picked = Some((
                                        c["id"].clone(),
                                        fields.unless_cancelled(item.role == Role::Cancel),
                                    ));
                                }
                            }
                        };
                        match text(value, "row_layout") {
                            "selectable" => {
                                scroll(ui, draft.dialog.with("selectable-items"), fresh)
                                    .max_height(list_height(ui).min(320.0))
                                    .show_viewport(ui, |ui, viewport| {
                                        for row in items {
                                            row_choices(ui, row);
                                        }
                                        fill_scrolled(ui, viewport, list_width, fill_width);
                                    });
                            }
                            "inline" => {
                                for row in items {
                                    ui.horizontal(|ui| {
                                        ui.label(text(row, "label"));
                                        row_choices(ui, row);
                                    });
                                }
                            }
                            _ => {
                                scroll(ui, draft.dialog.with("items-scroll"), fresh)
                                    .max_height(list_height(ui).min(360.0))
                                    .show_viewport(ui, |ui, viewport| {
                                        egui::Grid::new(draft.dialog.with("items"))
                                            .striped(true)
                                            .show(ui, |ui| {
                                                for row in items {
                                                    ui.label(text(row, "label"));
                                                    if let Some(shortcut) = row["shortcut"].as_str()
                                                    {
                                                        ui.monospace(
                                                            toolkit::keymap::parse_chord(shortcut)
                                                                .map_or_else(
                                                                    || shortcut.to_owned(),
                                                                    |chord| {
                                                                        ui.ctx()
                                                                            .format_shortcut(&chord)
                                                                    },
                                                                ),
                                                        );
                                                    }
                                                    row_choices(ui, row);
                                                    ui.end_row();
                                                }
                                            });
                                        fill_scrolled(ui, viewport, list_width, fill_width);
                                    });
                            }
                        }
                    }
                    if let Some(footer) = value["footer"].as_str() {
                        ui.weak(footer);
                    }
                    let refused = reason(&draft, value, &primary);
                    gate(&mut choices, refused.as_deref(), value);
                    if list {
                        // A field above the list stays in view while the list scrolls.
                        scroll(ui, draft.dialog.with("choices"), fresh)
                            .max_height(ui.available_height())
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
                                            AnswerFields::Draft
                                                .unless_cancelled(item.role == Role::Cancel),
                                        ));
                                    }
                                }
                            });
                    } else {
                        footer.clone_from_slice(&choices);
                    }
                    fill_scrolled(ui, viewport, available_width, body_width);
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
    if ui.is_enabled() {
        focus.apply(ui.ctx(), &mut draft);
    } else {
        draft.owned = focus.owned;
    }
    let default = || {
        choices
            .iter()
            .position(|c| ui.is_enabled() && c.role == Role::Default && c.enabled && !c.destructive)
    };
    if let Some(index) = shown.chosen.or_else(|| submit.then(default).flatten()) {
        picked = Some((
            value["choices"][index]["id"].clone(),
            AnswerFields::Draft.unless_cancelled(choices[index].role == Role::Cancel),
        ));
    }
    if shown.dismissed {
        picked = choices
            .iter()
            .position(|c| c.role == Role::Cancel && c.enabled)
            .map(|i| (value["choices"][i]["id"].clone(), AnswerFields::None))
            .or(Some((json!("close"), AnswerFields::None)));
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
    if let Some((choice, fields)) = picked {
        answer(events, widget, &draft, value, &choice, fields);
    }
    ui.ctx().data_mut(|d| d.insert_temp(state_key, draft));
    ui.allocate_rect(shown.rect, egui::Sense::hover())
}

/// A scroll area inside the dialog: at its top when the dialog opens.
fn scroll(ui: &Ui, salt: Id, fresh: bool) -> egui::ScrollArea {
    if fresh {
        toolkit::dialog::rewind(ui, salt);
    }
    egui::ScrollArea::vertical().id_salt(salt)
}

/// Makes contents that scroll fill `width`, so the wheel works beside short
/// rows and the bar sits at the edge. `available` is the width outside the
/// scroll area. Call it after drawing the contents.
fn fill_scrolled(ui: &mut Ui, viewport: Rect, available: f32, width: f32) {
    if ui.min_size().y > viewport.height() {
        let bar = available - viewport.width();
        ui.set_min_width((width - bar).max(0.0));
    }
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
    fn single_line_code_field_keeps_monospace() {
        let widget = Widget::new("dialog", "dialog-form", "", json!({}))
            .with_properties(json!({"code_editor": true}));
        let options = options(&widget, &json!({"multiline":false}));
        let ctx = Context::default();
        let mut buffer = "Code name".to_owned();
        let mut output = ctx.run_ui(Default::default(), |ui| {
            field(
                ui,
                Id::unique("code-name"),
                &mut buffer,
                "Name",
                &options,
                false,
                &mut Focus::default(),
            );
        });
        output.textures_delta.clear();
        let galley = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == buffer => Some(&text.galley),
                _ => None,
            })
            .expect("the field text was painted");
        assert_eq!(galley.rows.len(), 1);
        assert_eq!(
            galley.job.sections[0].format.font_id.family,
            egui::FontFamily::Monospace
        );
    }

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
