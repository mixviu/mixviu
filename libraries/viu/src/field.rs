// SPDX-License-Identifier: MIT OR Apache-2.0
//! Shared field face. Hosts retain their draft, focus and submit protocols.
use egui::{Id, TextEdit};
use serde_json::Value;

pub struct Field<'a> {
    hint: &'a str,
    pub(crate) password: bool,
    search: bool,
    invalid: bool,
    legacy: bool,
    pub rows: Option<usize>,
}

impl<'a> Field<'a> {
    pub fn read(get: impl Fn(&str) -> Option<&'a Value>) -> Self {
        let flag = |name| get(name).and_then(Value::as_bool).unwrap_or(false);
        Self {
            hint: get("placeholder")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            password: flag("password"),
            search: flag("search"),
            invalid: flag("invalid"),
            legacy: get("field_style").and_then(Value::as_str) == Some("legacy"),
            rows: get("rows")
                .and_then(crate::widgets::whole)
                .map(|n| n.clamp(1, 32) as usize),
        }
    }

    pub fn layout_rows(&self) -> Option<usize> {
        (!self.legacy).then_some(self.rows.unwrap_or(1))
    }

    pub fn edit<'t>(
        &self,
        text: &'t mut String,
        id: Id,
        width: f32,
        interactive: bool,
    ) -> toolkit::field::TextField<'t> {
        let edit = toolkit::field::text_edit(text, self.hint, width)
            .id(id)
            .password(self.password)
            .interactive(interactive)
            .search(self.search)
            .invalid(self.invalid);
        match self.rows {
            Some(rows) => edit.multiline(rows),
            None => edit,
        }
    }

    pub fn legacy_edit<'t>(&self, text: &'t mut String, id: Id, interactive: bool) -> TextEdit<'t> {
        TextEdit::singleline(text)
            .id(id)
            .hint_text(self.hint)
            .interactive(interactive)
            .password(self.password)
    }
}
