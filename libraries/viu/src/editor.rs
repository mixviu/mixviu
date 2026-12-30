// SPDX-License-Identifier: MIT OR Apache-2.0
//! In-process editor documents. File and editd authority belong to the Mix
//! owner; this adapter never opens, saves or sends a Bus message.
use std::collections::BTreeMap;

use egui::{Color32, Response, TextStyle, Ui};
use serde_json::Value;

use crate::widgets::{Intent, Widget};

struct Document {
    local: editor::local::Document,
    acknowledged: String,
    find: String,
    replacement: String,
    searching: bool,
    command_serial: u64,
}

#[derive(Default)]
pub struct Editors {
    documents: BTreeMap<(String, String), Document>,
}

struct Theme<'a>(&'a Ui);

impl editor::palette::Theme for Theme<'_> {
    fn surface_pair(&self) -> (Color32, Color32) {
        editor::palette::Theme::surface_pair(crate::appearance::roles(self.0.ctx()).as_ref())
    }
    fn editor_colour(&self, role: &str) -> Color32 {
        editor::palette::Theme::editor_colour(crate::appearance::roles(self.0.ctx()).as_ref(), role)
    }
}

impl Editors {
    pub(crate) fn forget(&mut self, widget: &str) {
        self.documents.retain(|(id, _), _| id != widget);
    }

    pub fn draw(
        &mut self,
        ui: &mut Ui,
        widget: &Widget,
        value: &Value,
        selection: Option<[usize; 2]>,
        events: &mut Vec<Intent>,
        context_changed: bool,
    ) -> Response {
        let text = value.as_str().unwrap_or_default();
        let key = (
            widget.id.clone(),
            widget.properties["document"]
                .as_str()
                .unwrap_or(&widget.id)
                .to_owned(),
        );
        let language = widget.properties["language"].as_str().unwrap_or("text");
        if !self.documents.contains_key(&key) {
            match editor::local::Document::new(text, language) {
                Ok(local) => {
                    self.documents.insert(
                        key.clone(),
                        Document {
                            local,
                            acknowledged: text.to_owned(),
                            find: String::new(),
                            replacement: String::new(),
                            searching: false,
                            command_serial: 0,
                        },
                    );
                }
                Err(e) => return ui.colored_label(Color32::RED, e.to_string()),
            }
        }
        let doc = self.documents.get_mut(&key).unwrap();
        if context_changed && !ui.is_sizing_pass() {
            let model = doc.local.model_mut();
            model.sel = editor::Selection {
                anchor: text.len(),
                head: text.len(),
            };
            model.scroll.first_line = text.bytes().filter(|&byte| byte == b'\n').count() + 1;
        }
        // A Mix echo acknowledges typing without reconstructing the model or
        // destroying undo, selection, scroll and composition. A different
        // authoritative value is an explicit reload, never a transport write.
        if text != doc.acknowledged {
            if text != doc.local.contents()
                && let Err(e) = doc.local.set_contents(text)
            {
                return ui.colored_label(Color32::RED, e.to_string());
            }
            doc.acknowledged = text.to_owned();
        }
        if let Some([start, end]) = selection {
            // Native focus uses scalar offsets, the editor uses UTF-8 bytes.
            let byte = |n| text.char_indices().nth(n).map_or(text.len(), |(i, _)| i);
            doc.local.model_mut().sel = editor::Selection {
                anchor: byte(start),
                head: byte(end),
            };
        }
        let mut view = native_view(ui, widget);
        let before = doc.local.doc().revision;
        let mut paste = false;
        if let Some(serial) = crate::widgets::whole(&widget.properties["command"]["serial"])
            && serial > doc.command_serial
            && !view.read_only
        {
            doc.command_serial = serial;
            let name = widget.properties["command"]["name"].as_str().unwrap_or("");
            if name == "paste" {
                paste = true;
            } else if matches!(name, "cut" | "copy") {
                let selection = doc.local.selection();
                let text = doc.local.contents();
                let range =
                    selection.anchor.min(selection.head)..selection.anchor.max(selection.head);
                if let Some(text) = text.get(range).filter(|s| !s.is_empty()) {
                    ui.ctx().copy_text(text.to_owned());
                }
            }
            if !view.read_only {
                let command = match name {
                    "cut" if doc.local.selection().anchor != doc.local.selection().head => {
                        Some(editor::EditCommand::Delete)
                    }
                    "select-all" => Some(editor::EditCommand::SelectAll),
                    "duplicate-line" => Some(editor::EditCommand::DuplicateLine),
                    "delete-line" => Some(editor::EditCommand::DeleteLine),
                    "move-line-up" => Some(editor::EditCommand::MoveLineUp),
                    "move-line-down" => Some(editor::EditCommand::MoveLineDown),
                    "toggle-comment" => Some(editor::EditCommand::ToggleComment),
                    "indent" => Some(editor::EditCommand::Tab),
                    "outdent" => Some(editor::EditCommand::Outdent),
                    _ => None,
                };
                let result = if let Some(command) = command {
                    doc.local.command(command, &view)
                } else if name == "undo" {
                    doc.local.undo()
                } else if name == "redo" {
                    doc.local.redo()
                } else {
                    Ok(())
                };
                if let Err(e) = result {
                    ui.colored_label(Color32::RED, e.to_string());
                }
            }
        }
        let editor_id = ui.make_persistent_id(&key);
        if ui.memory(|m| m.has_focus(editor_id))
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F))
        {
            doc.searching = true;
        }
        if widget.properties["find_bar"] == true || doc.searching {
            ui.horizontal(|ui| {
                ui.label("Find");
                ui.text_edit_singleline(&mut doc.find);
                if ui.button("Next").clicked() && !doc.find.is_empty() {
                    let text = doc.local.contents();
                    let from = doc.local.selection().head;
                    let found = text[from..]
                        .find(&doc.find)
                        .map(|i| i + from)
                        .or_else(|| text[..from].find(&doc.find));
                    if let Some(start) = found {
                        doc.local.model_mut().sel = editor::Selection {
                            anchor: start,
                            head: start + doc.find.len(),
                        };
                    }
                }
                if ui.button("×").clicked() {
                    doc.searching = false;
                }
            });
            if !view.read_only {
                ui.horizontal(|ui| {
                    ui.label("Replace");
                    ui.text_edit_singleline(&mut doc.replacement);
                    if ui.button("Replace").clicked() && !doc.find.is_empty() {
                        let sel = doc.local.selection();
                        let text = doc.local.contents();
                        let range = sel.anchor.min(sel.head)..sel.anchor.max(sel.head);
                        if text.get(range) == Some(doc.find.as_str())
                            && let Err(e) = doc.local.command(
                                editor::EditCommand::Insert(doc.replacement.clone()),
                                &view,
                            )
                        {
                            ui.colored_label(Color32::RED, e.to_string());
                        }
                    }
                });
            }
            if !doc.find.is_empty() {
                view.matches = doc
                    .local
                    .contents()
                    .match_indices(&doc.find)
                    .map(|(i, s)| i..i + s.len())
                    .collect();
            }
        }
        let palette = native_palette(ui, widget);
        let padding = widget.properties["padding"].as_f64().unwrap_or(0.0).round() as i8;
        let out = egui::Frame::new()
            .fill(palette.background)
            .inner_margin(egui::Margin::same(padding))
            .show(ui, |ui| doc.local.show_as(ui, &key, &palette, &view))
            .inner;
        if paste {
            // The menu can take focus. Address the next pass's Paste key
            // to the editor that received the command.
            out.response.request_focus();
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::RequestPaste);
        }
        if let Some(error) = doc.local.take_refusal() {
            ui.colored_label(Color32::RED, error.to_string());
        }
        if before != doc.local.doc().revision {
            let contents = doc.local.contents();
            // Hold the draft locally until Mix acknowledges the new value.
            doc.acknowledged = text.to_owned();
            events.push(Intent::set(&widget.id, Value::String(contents)));
        }
        out.response
    }
}

pub(crate) fn native_view(ui: &Ui, widget: &Widget) -> editor::View {
    editor::View {
        font_size: Some(
            widget.properties["font_size"]
                .as_f64()
                .map(|v| v as f32)
                .unwrap_or_else(|| {
                    if widget.properties["prose"] == true {
                        TextStyle::Body.resolve(ui.style()).size
                    } else {
                        TextStyle::Monospace.resolve(ui.style()).size
                    }
                }),
        ),
        wrap: if widget.properties["soft_wrap"] == true {
            editor::Wrap::Words
        } else {
            editor::Wrap::None
        },
        line_numbers: widget.properties["line_numbers"] != false,
        whitespace: widget.properties["whitespace"] == true,
        remote_carets: widget.properties["remote_carets"] != false,
        read_only: widget.properties["read_only"] == true,
        current_line: widget.properties["prose"] != true,
        label: Some(widget.label.clone()),
        ..Default::default()
    }
}

pub(crate) fn content_theme(ctx: &egui::Context, widget: &Widget) -> Option<toolkit::Theme> {
    match widget.properties["content_mode"].as_str() {
        Some("dark") => Some(crate::appearance::text_theme(ctx, design::Mode::Dark)),
        Some("light") => Some(crate::appearance::light_text_theme(ctx)),
        _ if widget.properties["light"] == true && widget.kind == "terminal" => {
            Some(toolkit::content::light_theme().clone())
        }
        _ if widget.properties["light"] == true => Some(crate::appearance::light_text_theme(ctx)),
        _ => None,
    }
}

pub(crate) fn native_palette(ui: &Ui, widget: &Widget) -> editor::Palette {
    if let Some(theme) = content_theme(ui.ctx(), widget) {
        return editor::Palette::from_theme(&theme);
    }
    if let Some(palette) = ui
        .ctx()
        .data(|d| d.get_temp::<editor::Palette>(egui::Id::unique("viu-gold-editor-palette")))
    {
        return palette;
    }

    editor::Palette::from_theme(&Theme(ui))
}
