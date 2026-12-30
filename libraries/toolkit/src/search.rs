// SPDX-License-Identifier: MIT OR Apache-2.0
//! Command search for apps without a document find bar or filter.
use crate::{Action, Registry, Strings, action::Origin};
use egui::{
    Button, KeyboardShortcut, Response, Ui, Vec2, class::HasClasses as _, widget_style::ButtonStyle,
};

/// Draw a command search result with the active shortcuts in priority order.
pub fn result_button(
    ui: &mut Ui,
    label: &str,
    shortcuts: impl IntoIterator<Item = KeyboardShortcut>,
) -> Response {
    let shortcuts: Vec<_> = shortcuts
        .into_iter()
        .map(|shortcut| ui.ctx().format_shortcut(&shortcut))
        .collect();
    let available = ui.available_width();
    let mut button = Button::new(label).truncate();
    if shortcuts.is_empty() {
        return ui.add(button);
    }

    let style: ButtonStyle = ui.widget_style(ui.next_auto_id(), button.classes());
    let style = style.atom_layout;
    // shortcut_text places a grow atom between the label and the keys, with a gap on each side.
    let text_space = available - style.frame.total_margin().sum().x - 2.0 * style.gap;
    let all = shortcuts.join(", ");
    let visible = ui.fonts_mut(|fonts| {
        let mut width = |text: &str| {
            fonts
                .layout_no_wrap(
                    text.to_owned(),
                    style.text_style.font_id.clone(),
                    egui::Color32::PLACEHOLDER,
                )
                .size()
                .x
        };
        let remaining = text_space - width(label);
        let mut end = 0;
        for shortcut in &shortcuts {
            let next = end + if end == 0 { 0 } else { ", ".len() } + shortcut.len();
            if width(&all[..next]) > remaining {
                break;
            }
            end = next;
        }
        &all[..end]
    });
    if !visible.is_empty() {
        button = button
            .min_size(Vec2::new(available, 0.0))
            .shortcut_text(visible);
    }
    let response = ui.add(button);
    // egui includes shortcut_text in the button label. Keep the command name
    // exact and expose every binding, including those hidden for lack of space.
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label(label);
        node.set_description(all);
    });
    response
}

/// Register through `Registry::search_action`; the app owns open/close state.
pub fn command<S>(enabled: fn(&S) -> bool, open: fn(&mut S)) -> Action<S> {
    Action {
        id: "view.search",
        label: "search-menus",
        menu: None,
        submenu: None,
        group: 0,
        shortcut: None,
        icon: Some(crate::Icon::Search),
        enabled,
        run: open,
    }
}

/// `None` stays open; `Some(None)` closes; `Some(Some(id))` runs a result.
pub fn show<S>(
    ctx: &egui::Context,
    registry: &Registry<S>,
    state: &S,
    strings: &Strings,
    open: bool,
) -> Option<Option<(&'static str, Origin)>> {
    let key = crate::window_id(ctx.viewport_id(), "toolkit.command-search");
    if !open {
        ctx.data_mut(|d| d.remove::<String>(key));
        return None;
    }
    let previous = ctx.data(|d| d.get_temp::<String>(key));
    let first = previous.is_none();
    let mut query = previous.unwrap_or_default();
    let mut chosen = None;
    let response =
        crate::dialog::Dialog::new(key, crate::strings::own("search-menus")).show(ctx, |ui| {
            let field = crate::field::search(
                ui,
                &mut query,
                &crate::strings::own("search-menus"),
                ui.available_width(),
            );
            if first {
                field.request_focus();
                crate::dialog::rewind(ui, "results");
            }
            let list = egui::ScrollArea::vertical().id_salt("results");
            list.show(ui, |ui| {
                for action in registry.search(&query, state, strings) {
                    if action.id != "view.search"
                        && result_button(
                            ui,
                            &crate::action::label_text(strings, action.label),
                            registry.shortcuts_of(action.id),
                        )
                        .clicked()
                    {
                        chosen = Some((action.id, Origin::Palette));
                    }
                }
            });
        });
    ctx.data_mut(|d| d.insert_temp(key, query));
    if chosen.is_some() || response.dismissed {
        Some(chosen)
    } else {
        None
    }
}
