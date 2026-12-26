// SPDX-License-Identifier: MIT OR Apache-2.0
//! The window's menu remains available when its header has no layout.
use super::{Entry, Menu, Row};
use crate::window_frame::{TitleBar, title_bar, toggle_bar};
use egui::{Context, Event, Id, PointerButton, Pos2, RawInput, Ui, ViewportId};
use std::borrow::Cow;

const TOGGLE: &str = "comp.window.decorations";

pub(super) fn id(viewport: ViewportId) -> Id {
    crate::window_id(viewport, "toolkit.app-menu")
}

/// Claim both halves before egui derives clicks, even if Ctrl is released
/// first. Leave ordinary secondary clicks to the underlying app.
pub(crate) fn input(ctx: &Context, raw: &mut RawInput) {
    let key = id(raw.viewport_id);
    let Some(mut held) = ctx.data(|d| d.get_temp::<bool>(key)) else {
        return;
    };
    raw.events.retain(|event| {
        match event {
            Event::PointerButton { button: PointerButton::Secondary, pressed, modifiers, pos } => {
                if *pressed {
                    held = modifiers.ctrl && !modifiers.shift && !modifiers.alt && !modifiers.mac_cmd;
                    if held {
                        ctx.data_mut(|d| d.insert_temp(key.with("open"), *pos));
                    }
                    return !held;
                }
                return !std::mem::take(&mut held);
            }
            Event::WindowFocused(false) => held = false,
            _ => {}
        }
        true
    });
    ctx.data_mut(|d| d.insert_temp(key, held));
}

pub(crate) fn request(ctx: &Context) -> bool {
    let key = id(ctx.viewport_id());
    let point = ctx.content_rect().left_top();
    let available = ctx.data_mut(|d| {
        if d.get_temp::<bool>(key).is_none() {
            return false;
        }
        d.insert_temp(key.with("open"), point);
        true
    });
    if available {
        ctx.request_repaint();
    }
    available
}

pub(super) fn cancel(ctx: &Context) {
    let key = id(ctx.viewport_id());
    ctx.data_mut(|d| d.remove::<Pos2>(key.with("open")));
}

fn entries(bar: TitleBar, menus: Vec<Menu>) -> Vec<Entry> {
    let mut rows = vec![Entry::Row(Row::command(
        TOGGLE,
        if bar.hidden { "Show title bar" } else { "Hide title bar" },
        None,
        bar.target.is_some(),
    ))];
    if !menus.is_empty() {
        rows.push(Entry::Separator);
        rows.extend(menus.into_iter().map(|menu| Entry::Row(Row {
            enabled: true,
            ..Row::submenu(menu.title, menu.entries)
        })));
    }
    rows
}

/// Call once per viewport. Resolve live commands only while the popup is open.
pub fn show(ui: &mut Ui, menus: impl FnOnce(&Context) -> Vec<Menu>) -> Option<Cow<'static, str>> {
    let ctx = ui.ctx();
    let key = id(ctx.viewport_id());
    let opening = ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<bool>(key);
        d.remove_temp::<Pos2>(key.with("open"))
    });
    if opening.is_none() && !super::context_is_open(ctx, key) {
        return None;
    }
    let bar = title_bar(ctx);
    let rows = entries(bar, menus(ctx));
    match super::context_over(ui, key, opening, &rows)? {
        Cow::Borrowed(TOGGLE) => {
            toggle_bar(ui.ctx(), bar);
            None
        }
        command => Some(command),
    }
}
