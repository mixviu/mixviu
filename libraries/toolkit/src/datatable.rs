// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Data tables: a header of sortable, resizable columns over virtualised
//! rows, with an optional two-line layout, pager, keyboard navigation and a drive
//! surface for agents. Built on `egui_extras`' table for layout, scrolling
//! and column resizing.
//!
//! The table is data-agnostic and engine first ([`model`]):
//!
//! - the app describes its [`Column`]s once (id, Fluent label key, width
//!   policy, alignment, sortability, eliding);
//! - its rows come through the [`Rows`] trait (or [`TextRows`]), one
//!   [`Cell`] per column and an optional [`RowStyle`] per row (strong for
//!   unread mail), with [`Rows::custom`] for cells that draw widgets;
//! - everything the table remembers is one serialisable [`TableState`]
//!   (sort, page, page size, selection, focus, dragged widths, density),
//!   which the app owns, persists in its config and reports over the Bus;
//! - [`DataTable::show`] only *reports* what the person did, as
//!   [`TableEvent`]s. The app applies them ([`TableState::apply`] for the
//!   table's own fields) and decides whether a sort or a page is answered
//!   in memory ([`sort_rows`], [`page_of`]) or by a server query.
//!
//! Interaction: a click selects a row (Ctrl-click toggles one in
//! [`SelectionMode::Multi`]), a double-click or Enter activates it, and once
//! the table has the keyboard Up, Down, Page Up, Page Down, Home and End
//! move the selection, scrolling it into view. A header click cycles its
//! column's sort; dragging a header edge resizes a resizable column.
//!
//! Agents: the table is an AccessKit `Table` node labelled with its target
//! id, each row a `Row` node labelled with its cells' text (comma
//! separated) and marked selected, each header a button carrying its sort
//! direction, and the pager's buttons are labelled ("Next page", …). The
//! drive commands (`<app>.ui.tree role=Row`, `<app>.ui.click`) read and drive
//! it as a hand would. For the data itself an app reports
//! [`TableState::describe`] and [`rows_json`] in its own state command.
//!
//! Colours, row heights and type all come from the theme: the row height
//! is the chrome's menu-row height (a design token), compact by default.

pub mod commands;
pub mod model;

pub use model::{
    Align, Column, DEFAULT_PAGE_SIZE, Density, Order, PageMove, Pick, SelectionMode, Sort,
    TableEvent, TableKey, TableState, Total, Width, compare_text, page_of, sort_rows,
};

use crate::tooltip::TooltipResponse;
use egui::accesskit::{Role, SortDirection};
use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{
    Color32, EventFilter, FontId, Id, Key, Layout, Modifiers, Rect, Sense, TextStyle, Ui,
    UiBuilder, WidgetInfo, pos2, vec2,
};
use egui_extras::TableBuilder;
use serde_json::{Value, json};
use std::collections::HashSet;

use crate::button::{IconButton, paint_icon};
use crate::icons::Icon;
use crate::strings::Strings;
use crate::{chrome::Chrome, collection};

/// One cell: its text, and icons drawn at the cell's end (markers such as a
/// flag or an attachment). The text is what tooltips, row labels and
/// [`rows_json`] carry.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cell {
    pub text: String,
    pub icons: Vec<Icon>,
    /// Drawn in the weak text colour.
    pub weak: bool,
}

impl Cell {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    /// Add a marker icon at the cell's end.
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icons.push(icon);
        self
    }

    pub fn weak(mut self, weak: bool) -> Self {
        self.weak = weak;
        self
    }
}

/// A row's look.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RowStyle {
    /// Emphasised: the medium face in the strong text colour.
    pub strong: bool,
    /// Every cell in the weak text colour.
    pub weak: bool,
}

/// The rows of the shown page.
pub trait Rows {
    fn len(&self) -> usize;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Row `row`'s stable key (the selection holds keys).
    fn key(&self, row: usize) -> String;

    fn form(&self, _row: usize) -> RowForm<'_> {
        RowForm::Item
    }

    /// Row `row`'s cell in column `column` (a [`Column::id`]).
    fn cell(&self, row: usize, column: &str) -> Cell;

    fn style(&self, _row: usize) -> RowStyle {
        RowStyle::default()
    }

    /// Draw the cell yourself; `true` when drawn, so the table skips its
    /// text. The cell's [`Rows::cell`] text still labels the row.
    fn custom(&self, _ui: &mut Ui, _row: usize, _column: &str) -> bool {
        false
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RowForm<'a> {
    Item,
    Divider(&'a str),
    Action { id: &'a str, label: &'a str },
}

mod two_line;
mod viewport;
pub use two_line::TwoLine;
use viewport::Viewport;

/// One row of [`TextRows`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextRow {
    pub key: String,
    /// One cell per column, in [`TextRows::columns`] order.
    pub cells: Vec<Cell>,
    pub style: RowStyle,
}

/// Rows held as cells: the simple [`Rows`] for tests and small tables.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextRows {
    /// The column ids, in the cells' order.
    pub columns: Vec<&'static str>,
    pub rows: Vec<TextRow>,
}

impl Rows for TextRows {
    fn len(&self) -> usize {
        self.rows.len()
    }

    fn key(&self, row: usize) -> String {
        self.rows[row].key.clone()
    }

    fn cell(&self, row: usize, column: &str) -> Cell {
        self.columns
            .iter()
            .position(|c| *c == column)
            .and_then(|i| self.rows[row].cells.get(i).cloned())
            .unwrap_or_default()
    }

    fn style(&self, row: usize) -> RowStyle {
        self.rows[row].style
    }
}

/// The shown rows as agents read them: each row's key, its cells' text by
/// column id, and whether it is strong.
pub fn rows_json(columns: &[Column], rows: &dyn Rows) -> Value {
    (0..rows.len())
        .map(|row| {
            let cells: serde_json::Map<String, Value> = columns
                .iter()
                .map(|c| (c.id.to_owned(), json!(rows.cell(row, c.id).text)))
                .collect();
            json!({"key": rows.key(row), "cells": cells, "strong": rows.style(row).strong})
        })
        .collect()
}

pub fn metrics(ui: &Ui, _density: Density) -> design::collection::Metrics {
    collection::metrics(ui)
}

pub fn cell_font(
    ui: &Ui,
    metrics: design::collection::Metrics,
    weak: bool,
    strong: bool,
) -> FontId {
    let body = if weak {
        collection::font(ui, metrics.caption)
    } else {
        collection::body_font(ui)
    };
    if strong {
        crate::fonts::bound(ui.ctx(), crate::fonts::medium(body.size))
    } else {
        body
    }
}

pub fn cell_insets(metrics: design::collection::Metrics, markers: usize) -> f32 {
    2.0 * metrics.pad + markers as f32 * (metrics.icon + metrics.gap)
}
/// The height of one row, including any room needed by accessibility text scaling.
pub fn row_height(ui: &Ui, density: Density) -> f32 {
    collection::height(ui, metrics(ui, density))
}

/// The keyboard focus target of the table with target id `id`.
pub fn focus_id(id: &str) -> Id {
    Id::unique(("toolkit.datatable", id))
}

/// Whether the table with target id `id` has the keyboard: what an app's
/// focus-scoped shortcuts (single keys such as Delete) test.
pub fn is_focused(ctx: &egui::Context, id: &str) -> bool {
    ctx.memory(|m| m.has_focus(focus_id(id)))
}

/// Give the table with target id `id` the keyboard.
pub fn focus(ctx: &egui::Context, id: &str) {
    ctx.memory_mut(|m| m.request_focus(focus_id(id)));
}

/// The drag-and-drop payload of a row drag (egui's [`egui::DragAndDrop`]):
/// the table it left and its rows' keys. A drop target reads it with
/// `DragAndDrop::payload::<RowsDrag>(ctx)` and checks `table`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowsDrag {
    pub table: String,
    pub keys: Vec<String>,
}

/// The keys a focused table answers, without modifiers.
const KEYS: [(Key, TableKey); 7] = [
    (Key::ArrowUp, TableKey::Up),
    (Key::ArrowDown, TableKey::Down),
    (Key::PageUp, TableKey::PageUp),
    (Key::PageDown, TableKey::PageDown),
    (Key::Home, TableKey::Home),
    (Key::End, TableKey::End),
    (Key::Enter, TableKey::Enter),
];

/// One pass's layout inputs to the table body.
#[derive(Clone, Copy)]
struct Pass<'p> {
    stacked: Option<TwoLine>,
    item_height: f32,
    /// The shown columns (the hidden ones left out).
    columns: &'p [Column],
    keys: &'p [String],
    height: f32,
    body: f32,
    focused: bool,
    scroll_to: Option<usize>,
    scroll_offset: Option<f32>,
    forms: &'p [RowForm<'p>],
    tops: &'p [f32],
    action_focus: Option<usize>,
    viewport_id: Id,
}

/// A table over one page of rows. Build it each frame from the app's
/// state and call [`DataTable::show`].
pub struct DataTable<'a> {
    two_line: Option<TwoLine>,
    id: &'a str,
    columns: &'a [Column],
    state: &'a TableState,
    total: Total,
    strings: Option<&'a Strings>,
    column_label: Option<&'a dyn Fn(&str) -> String>,
    viewport: Option<(&'a str, Option<&'a str>, bool)>,
    scroll_anchor: Option<&'a str>,
    empty_tail: Option<&'a str>,
    allow_unsorted: bool,
    selection: SelectionMode,
    page_sizes: &'a [u32],
    pager: bool,
    keeps_tab: bool,
    striped: bool,
    empty: Option<String>,
    context: Option<ContextMenu<'a>>,
    drag: Option<&'a dyn Fn(usize) -> String>,
    everything: Option<Everything>,
    /// The selection's size when it is more than the page's rows.
    selected: Option<u64>,
}

/// The footer's "select every row" offer (multi-selection tables).
#[derive(Clone, Debug, PartialEq)]
pub struct Everything {
    /// The link's words ("Select all 2,866 in folder").
    pub link: String,
    /// Shown in its place once every row is selected ("All 2,866 selected").
    pub done: Option<String>,
}

/// Draws a row's context menu: given the menu's `Ui` and the row's index.
pub struct ContextMenu<'a> {
    pub entries: &'a dyn Fn(usize) -> Vec<crate::menu::Entry>,
    pub picked: &'a mut dyn FnMut(usize, &str),
}

impl<'a> DataTable<'a> {
    /// The table with target id `id` (its egui id, focus target and
    /// accessible label) over `columns`, showing `state`.
    pub fn new(id: &'a str, columns: &'a [Column], state: &'a TableState) -> Self {
        Self {
            two_line: None,
            id,
            columns,
            state,
            total: Total::Unknown { more: false },
            strings: None,
            column_label: None,
            viewport: None,
            scroll_anchor: None,
            empty_tail: None,
            allow_unsorted: false,
            selection: SelectionMode::Single,
            page_sizes: &[],
            pager: true,
            keeps_tab: false,
            striped: false,
            empty: None,
            context: None,
            drag: None,
            everything: None,
            selected: None,
        }
    }

    /// Stack three columns when the table is narrow. The top right cell
    /// takes its natural width before the top left cell gets the rest.
    pub fn two_line(mut self, layout: TwoLine) -> Self {
        self.two_line = Some(layout);
        if self.viewport.is_none() {
            self.viewport = Some((self.id, None, false));
        }
        self
    }

    /// Offer, in the footer, to select every row of the whole set once the
    /// page is all selected (multi-selection).
    pub fn select_everything(mut self, everything: Everything) -> Self {
        self.everything = Some(everything);
        self
    }

    /// The selection is `count` rows, more than the page holds (every row
    /// of the set is selected): the footer counts those.
    pub fn selected_count(mut self, count: Option<u64>) -> Self {
        self.selected = count;
        self
    }

    /// A right-click on a row reports [`TableEvent::ContextMenu`] (after
    /// selecting the row, when it was not) and opens a popup that `menu`
    /// fills, for that row.
    pub fn context_menu(mut self, menu: ContextMenu<'a>) -> Self {
        self.context = Some(menu);
        self
    }

    /// Rows can be dragged: a drag carries the selection (or the one
    /// unselected row it starts on) as a [`RowsDrag`] payload, reports
    /// [`TableEvent::DragStarted`], and shows `label(count)` ("3 messages")
    /// by the pointer.
    pub fn draggable(mut self, label: &'a dyn Fn(usize) -> String) -> Self {
        self.drag = Some(label);
        self
    }

    /// What is known of the whole set's size (the pager reads it).
    pub fn total(mut self, total: Total) -> Self {
        self.total = total;
        self
    }

    /// The app's catalogue, for the column labels (else the toolkit's).
    pub fn strings(mut self, strings: &'a Strings) -> Self {
        self.strings = Some(strings);
        self
    }

    /// Display plain column text supplied by a scene, without compiling it
    /// as a translation catalogue.
    pub fn column_labels(mut self, label: &'a dyn Fn(&str) -> String) -> Self {
        self.column_label = Some(label);
        self
    }

    /// Keep the viewport by row key. A new table key optionally opens at a
    /// named row. Near-end notifications are opt-in.
    pub fn viewport(mut self, key: &'a str, start: Option<&'a str>, near_end: bool) -> Self {
        self.viewport = Some((key, start, near_end));
        self
    }

    /// Prefer this row to the first visible row if it is already on screen.
    pub fn scroll_anchor(mut self, key: Option<&'a str>) -> Self {
        self.scroll_anchor = key;
        self
    }

    /// Empty-state text below the last row, outside the selectable rows.
    pub fn empty_tail(mut self, text: &'a str) -> Self {
        self.empty_tail = Some(text);
        self
    }

    /// A third header click returns to unsorted.
    pub fn allow_unsorted(mut self, allow: bool) -> Self {
        self.allow_unsorted = allow;
        self
    }

    pub fn selection(mut self, mode: SelectionMode) -> Self {
        self.selection = mode;
        self
    }

    /// Offer these page sizes in the footer (none: no picker).
    pub fn page_sizes(mut self, sizes: &'a [u32]) -> Self {
        self.page_sizes = sizes;
        self
    }

    /// Show the pager footer (the default). Without it, a bar under the
    /// rows still counts a selection of several and offers the whole set
    /// ([`DataTable::select_everything`]).
    pub fn pager(mut self, pager: bool) -> Self {
        self.pager = pager;
        self
    }

    /// Tab stays with the app while the table has the keyboard: the app moves
    /// the focus between its panes itself. Off, Tab leaves the table as usual.
    pub fn keeps_tab(mut self, keeps: bool) -> Self {
        self.keeps_tab = keeps;
        self
    }

    /// Stripe alternate rows in the card colour.
    pub fn striped(mut self, striped: bool) -> Self {
        self.striped = striped;
        self
    }

    /// What an empty page says.
    pub fn empty_text(mut self, text: impl Into<String>) -> Self {
        self.empty = Some(text.into());
        self
    }

    fn label(&self, key: &str) -> String {
        match self.strings {
            Some(strings) => crate::action::label_text(strings, key),
            None => crate::strings::own(key),
        }
    }

    /// Draw the table into the space `ui` has left, the pager along its
    /// bottom, and report what the person did.
    pub fn show(mut self, ui: &mut Ui, rows: &dyn Rows) -> Vec<TableEvent> {
        let mut events = Vec::new();
        let mut context = self.context.take();
        let mut columns = self.state.visible(self.columns);
        if columns.is_empty() {
            let Some(first) = self.columns.first() else {
                return events;
            };
            columns.push(first.clone());
        }
        let builder = UiBuilder::new().id_salt(("toolkit.datatable", self.id));
        ui.scope_builder(builder, |ui| {
            let stacked = self.two_line.filter(|layout| layout.active(ui, &columns));
            ui.ctx().accesskit_node_builder(ui.unique_id(), |node| {
                node.set_role(Role::Table);
                node.set_label(self.id);
                node.set_row_count((0..rows.len()).filter(|row| rows.form(*row) == RowForm::Item).count());
                node.set_column_count(if stacked.is_some() { 1 } else { columns.len() });
            });
            let height = row_height(ui, self.state.density);
            let keys: Vec<String> = (0..rows.len()).map(|row| rows.key(row)).collect();
            let forms: Vec<_> = (0..rows.len()).map(|row| rows.form(row)).collect();
            let inline = forms.iter().any(|form| *form != RowForm::Item);
            let item_height = if stacked.is_some() { two_line::height(ui) } else { height };
            let mut tops = vec![0.0];
            for form in &forms {
                tops.push(tops.last().copied().unwrap_or(0.0) + if *form == RowForm::Item { item_height } else { height });
            }
            let focus = focus_id(self.id);
            let viewport_id = ui.make_persistent_id("viewport");
            let previous: Viewport = ui.data(|data| data.get_temp(viewport_id)).unwrap_or_default();
            // Without the pager, a bar of its own still says how many are
            // selected (and offers the whole set) while several are.
            let noted = !self.pager && self.selection_total() >= 2;
            let footer = if self.pager || noted { height } else { 0.0 };
            let header = if stacked.is_some() { 0.0 } else { height };
            let body = (ui.available_height() - footer - header).max(height);
            let scroll_offset = self.viewport.and_then(|(key, start, _)| previous.restore(key, start, self.scroll_anchor, &keys, &tops, body));
            let action_id = viewport_id.with("action");
            let mut action_focus = ui.data(|data| data.get_temp::<String>(action_id))
                .and_then(|key| keys.iter().position(|candidate| *candidate == key))
                .filter(|index| matches!(forms[*index], RowForm::Action { .. }));
            if self.viewport.is_some_and(|(key, _, _)| key != previous.key) {
                action_focus = None;
                ui.data_mut(|data| {
                    data.remove::<String>(action_id);
                    // A kept state may still supply the old viewport's key.
                    let id = viewport_id.with("range");
                    if let Some(mut prior) = data.get_temp::<RememberedAnchor>(id) {
                        prior.expected = None;
                        data.insert_temp(id, prior);
                    }
                });
            }
            let focused = ui.memory(|m| m.has_focus(focus));
            // The table takes the keyboard from under its rows (registered
            // first, so a row's click wins and hands the focus here).
            let back = ui.interact(ui.available_rect_before_wrap(), focus, Sense::click());
            if back.clicked() {
                back.request_focus();
            }
            let visible = (body / item_height).floor().max(1.0) as usize;
            let mut scroll_to = None;
            if focused {
                let multi = self.selection == SelectionMode::Multi;
                // Escape stays with the table while it has a selection of
                // several to collapse (egui would otherwise take it to drop
                // the focus); with one row or none it lets the keyboard go.
                let escape = multi && self.state.selection.len() >= 2;
                ui.memory_mut(|m| {
                    m.set_focus_lock_filter(
                        focus,
                        // The arrows stay with the table: Left and Right do
                        // nothing here, rather than moving the focus away
                        // and leaving Up and Down with another widget.
                        EventFilter {
                            tab: self.keeps_tab,
                            vertical_arrows: true,
                            horizontal_arrows: true,
                            escape,
                        },
                    )
                });
                for (key, press) in KEYS {
                    // Shift with a moving key extends the selection. Taken
                    // first: egui's match for a key with no modifiers
                    // ignores Shift, so the plain move would eat it.
                    if multi
                        && press != TableKey::Enter
                        && ui.input_mut(|i| i.consume_key(Modifiers::SHIFT, key))
                    {
                        let from = range_start(ui.ctx(), viewport_id.with("range"), self.state, &keys);
                        let event = if inline {
                            inline_move(press, self.state.focus, body, &tops, &forms, true)
                                .and_then(|index| from.range_to(index, &keys))
                        } else {
                            from.extend(press, &keys, visible)
                        };
                        if let Some(event) = event {
                            if let TableEvent::SelectionChanged { focus, .. } = &event {
                                scroll_to = *focus;
                            }
                            action_focus = None;
                            ui.data_mut(|data| data.remove::<String>(action_id));
                            events.push(event);
                        }
                        continue;
                    }
                    if ui.input_mut(|i| i.consume_key(Modifiers::NONE, key)) {
                        if inline {
                            let at = action_focus.or(self.state.focus);
                            if press == TableKey::Enter {
                                match at.and_then(|i| forms.get(i)) {
                                    Some(RowForm::Action { id, .. }) => events.push(TableEvent::Action { id: (*id).to_owned() }),
                                    Some(RowForm::Item) => events.extend(self.state.key(press, &keys, visible)),
                                    _ => {}
                                }
                            } else if let Some(index) = inline_move(press, at, body, &tops, &forms, false) {
                                scroll_to = Some(index);
                                if matches!(forms[index], RowForm::Action { .. }) {
                                    action_focus = Some(index);
                                    ui.data_mut(|data| data.insert_temp(action_id, keys[index].clone()));
                                } else {
                                    action_focus = None;
                                    ui.data_mut(|data| data.remove::<String>(action_id));
                                    events.push(TableEvent::Selected { index, key: keys[index].clone(), pick: Pick::Only });
                                }
                            }
                            continue;
                        }
                        for event in self.state.key(press, &keys, visible) {
                            if let TableEvent::Selected { index, .. } = &event {
                                scroll_to = Some(*index);
                            }
                            events.push(event);
                        }
                    }
                }
                if multi {
                    // Ctrl+A only while the table has the keyboard: in a
                    // text field it still selects the text.
                    if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::A)) {
                        events.extend(self.state.select_all(&keys));
                    }
                    if let Some(event) = self.state.collapse(&keys)
                        && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
                    {
                        events.push(event);
                    }
                }
            }
            let layout = Pass {
                stacked,
                item_height,
                columns: &columns,
                keys: &keys,
                height,
                body,
                focused,
                scroll_to,
                scroll_offset,
                forms: &forms,
                tops: &tops,
                action_focus,
                viewport_id,
            };
            let available = ui.available_width();
            let (offset, view_height) = crate::pane_scroll::table(ui, |ui| {
                let available = available
                    .min(ui.available_width() - ui.spacing().scroll.allocated_width())
                    .max(0.0);
                self.table(ui, available, rows, &layout, &mut context, &mut events)
            });
            if inline {
                let item = |index: usize| forms.get(index) == Some(&RowForm::Item);
                for event in &mut events {
                    if let TableEvent::SelectionChanged { keys: selected, focus, anchor } = event {
                        // A range starting on a divider takes the first item
                        // towards its target, whichever way it was extended.
                        let backwards = anchor.as_ref() == selected.last();
                        selected.retain(|key| keys.iter().position(|candidate| candidate == key).is_some_and(item));
                        if focus.is_some_and(|index| !item(index)) {
                            *focus = forms.iter().position(|form| *form == RowForm::Item);
                        }
                        if anchor.is_some() {
                            *anchor = if backwards { selected.last() } else { selected.first() }.cloned();
                        }
                    }
                }
                events.retain(|event| !matches!(event, TableEvent::SelectionChanged { keys, .. } if keys.is_empty()));
            }
            let viewport = if let Some((key, _, near_end)) = self.viewport
                && !ui.is_sizing_pass()
                && !ui.ctx().will_discard()
            {
                let mut end_sent = previous.key == key && previous.keys == keys && previous.end_sent;
                if near_end && !end_sent && offset + view_height >= tops[rows.len().saturating_sub(3)] {
                    events.push(TableEvent::NearEnd);
                    end_sent = true;
                }
                Some((key, end_sent))
            } else {
                None
            };
            self.drag_preview(ui);
            let shown = forms.iter().filter(|form| **form == RowForm::Item).count();
            if self.pager {
                self.footer(ui, shown, height, &mut events);
            } else if noted {
                self.note_bar(ui, shown, height, &mut events);
            }
            // The footer can append SelectEverything after row input.
            if self.selection == SelectionMode::Multi
                && events.iter().any(|event| matches!(event,
                    TableEvent::Selected { .. } | TableEvent::SelectionChanged { .. } | TableEvent::SelectEverything
                ))
            {
                remember_selection(ui.ctx(), viewport_id.with("range"), self.state, &keys, &forms, &events);
            }
            if let Some((key, end_sent)) = viewport {
                ui.data_mut(|data| data.insert_temp(viewport_id, Viewport {
                    key: key.to_owned(), keys, tops, offset, height: view_height, end_sent,
                }));
            }
        });
        events
    }

    fn table(
        &self,
        ui: &mut Ui,
        available: f32,
        rows: &dyn Rows,
        pass: &Pass,
        context: &mut Option<ContextMenu<'a>>,
        events: &mut Vec<TableEvent>,
    ) -> (f32, f32) {
        let Pass {
            stacked,
            item_height,
            columns,
            keys,
            height,
            body,
            focused,
            scroll_to,
            scroll_offset,
            forms,
            tops,
            action_focus,
            viewport_id,
        } = *pass;
        let metrics = metrics(ui, self.state.density);
        // TableBuilder owns the row backgrounds, including across cell gaps.
        let chrome = Chrome::of(ui.ctx());
        ui.visuals_mut().selection.bg_fill = chrome.palette.menu_highlight;
        ui.visuals_mut().selection.stroke.color = chrome.palette.menu_highlight_text;
        // Rows abut: the selection and hover fills meet.
        ui.spacing_mut().item_spacing.y = 0.0;
        // The rules are the header's own; a column edge shows only while
        // its resize handle is hovered or dragged.
        let header_ui = ui.new_child(UiBuilder::new());
        let half_gap = ui.spacing().item_spacing.x / 2.0;
        ui.visuals_mut().widgets.noninteractive.bg_stroke.color = Color32::TRANSPARENT;
        let last = columns.len().saturating_sub(1);
        let sense = if self.drag.is_some() {
            Sense::click_and_drag()
        } else {
            Sense::click()
        };
        // The column set is part of the id: hiding one starts its widths over.
        let shape: Vec<&str> = if stacked.is_some() {
            Vec::new()
        } else {
            columns.iter().map(|c| c.id).collect()
        };
        let salt = ("toolkit.datatable.columns", self.id, shape);
        // Whether somebody holds a column's edge, by the ID egui gives it:
        // the builder salts with the `IdSalt` it makes of `salt`.
        let edges = ui
            .scope_id()
            .with(egui::IdSalt::new(&salt))
            .with("resize_column");
        let dragged = (0..columns.len()).any(|i| {
            ui.ctx()
                .read_response(edges.with(i))
                .is_some_and(|r| r.is_pointer_button_down_on() || r.drag_stopped())
        });
        let fitted = if stacked.is_some() {
            Vec::new()
        } else {
            column_widths(columns, self.state, available, 2.0 * half_gap)
        };
        let place = stacked.is_none()
            && !ui.is_sizing_pass()
            && !dragged
            && ui.data_mut(|d| {
                let key = focus_id(self.id).with("fitted-columns");
                let last = d.get_temp::<Vec<f32>>(key);
                d.insert_temp(key, fitted.clone());
                last.is_none_or(|last| last != fitted)
            });
        let mut builder = TableBuilder::new(ui)
            .id_salt(salt)
            .striped(self.striped)
            .resizable(true)
            .sense(sense)
            .cell_layout(Layout::left_to_right(egui::Align::Center))
            .auto_shrink(false)
            .min_scrolled_height(body)
            .max_scroll_height(body);
        if stacked.is_some() {
            builder = builder.column(
                egui_extras::Column::exact(available)
                    .clip(true)
                    .resizable(false),
            );
        } else {
            for (column, width) in columns.iter().zip(fitted) {
                builder = builder.column(fitted_column(column.width, width, !place));
            }
        }
        if let Some(offset) = scroll_offset {
            builder = builder.vertical_scroll_offset(offset);
        }
        if let Some(row) = scroll_to {
            builder = builder.scroll_to_row(row, None);
        }
        let mut widths = Vec::new();
        let focus = focus_id(self.id);
        let output = builder
            .header(
                if stacked.is_some() { 0.0 } else { height },
                |mut header| {
                    if stacked.is_some() {
                        return;
                    }
                    for (n, column) in columns.iter().enumerate() {
                        let sorted = self
                            .state
                            .sort
                            .as_ref()
                            .filter(|s| s.column == column.id)
                            .map(|s| s.order);
                        let label = self
                            .column_label
                            .map_or_else(|| self.label(column.label), |label| label(column.id));
                        let mut whole = Rect::NOTHING;
                        let (_, response) = header.col(|ui| {
                            whole = ui.max_rect();
                            ui.allocate_space(whole.size());
                        });
                        response.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, column.sortable, &label)
                        });
                        header_node(&response, whole, sorted);
                        let mut header_response = response.clone();
                        header_response.rect = whole;
                        let mut surface = whole;
                        if n > 0 {
                            surface.min.x -= half_gap;
                        }
                        if n < last {
                            surface.max.x += half_gap;
                        }
                        collection::header_with_surface(
                            &header_ui,
                            &header_response,
                            &label,
                            column.align == Align::End,
                            sorted.map(|order| order == Order::Descending),
                            metrics,
                            surface,
                        );
                        if column.sortable && response.clicked() {
                            events.extend(self.state.header_clicked(
                                self.columns,
                                column.id,
                                self.allow_unsorted,
                            ));
                        }
                    }
                },
            )
            .body(|table| {
                widths = table.widths().to_vec();
                let empty_tail = self.empty_tail.filter(|_| !rows.is_empty());
                let paint = |mut row: egui_extras::TableRow<'_, '_>| {
                    let index = row.index();
                    if let Some(text) = empty_tail.filter(|_| index == rows.len()) {
                        let mut rect = Rect::NOTHING;
                        let mut clip = Rect::NOTHING;
                        row.set_hovered(false);
                        for _ in 0..widths.len() {
                            row.col(|cell| {
                                rect = rect.union(cell.max_rect());
                                clip = clip.union(cell.clip_rect());
                            });
                        }
                        collection::empty(&header_ui, rect.intersect(clip), text, metrics);
                        return;
                    }
                    let key = &keys[index];
                    if forms[index] != RowForm::Item {
                        if let Some(event) = inline_row(
                            &header_ui,
                            &mut row,
                            widths.len(),
                            forms[index],
                            focused && action_focus == Some(index),
                        ) {
                            header_ui.ctx().memory_mut(|m| m.request_focus(focus));
                            header_ui.ctx().data_mut(|data| {
                                data.insert_temp(viewport_id.with("action"), key.clone())
                            });
                            events.push(event);
                        }
                        return;
                    }
                    let selected = self.state.is_selected(key);
                    row.set_selected(selected);
                    let mut texts = Vec::new();
                    let mut whole = Rect::NOTHING;
                    let mut clip = Rect::NOTHING;
                    if let Some(layout) = stacked {
                        let mut elided = false;
                        let (_, response) = row.col(|ui| {
                            whole = ui.max_rect();
                            clip = ui.clip_rect();
                            elided = layout.paint(ui, rows, index, selected, &mut texts);
                        });
                        if elided {
                            response.with_tooltip(texts.join("\n"));
                        }
                    } else {
                        let style = rows.style(index);
                        for column in columns {
                            let cell = rows.cell(index, column.id);
                            let mut elided = false;
                            let (_, response) = row.col(|ui| {
                                whole = whole.union(ui.max_rect());
                                clip = clip.union(ui.clip_rect());
                                if !rows.custom(ui, index, column.id) {
                                    elided = paint_cell(
                                        ui, &cell, column, style, selected, metrics, None,
                                    );
                                }
                            });
                            if elided {
                                response.with_tooltip(cell.text.clone());
                            }
                            if !cell.text.is_empty() {
                                texts.push(cell.text);
                            }
                        }
                    }
                    let response = row.response();
                    let label = texts.join(", ");
                    response
                        .widget_info(|| WidgetInfo::selected(Role::Button, true, selected, &label));
                    // The whole row, this pass: the cells' own responses
                    // carry the last pass's content rects.
                    response.ctx.accesskit_node_builder(response.id, |node| {
                        node.set_role(Role::Row);
                        node.set_bounds(bounds(whole));
                        // A row is selected, not toggled.
                        node.clear_toggled();
                        node.set_selected(selected);
                    });
                    if response.double_clicked() {
                        events.push(TableEvent::Activated {
                            index,
                            key: key.clone(),
                        });
                    } else if response.clicked() {
                        let multi = self.selection == SelectionMode::Multi;
                        let modifiers = response.ctx.input(|i| i.modifiers);
                        if multi && modifiers.shift {
                            let from = range_start(
                                &response.ctx,
                                viewport_id.with("range"),
                                self.state,
                                keys,
                            );
                            events.extend(from.range_to(index, keys));
                        } else {
                            let toggle = multi && modifiers.command;
                            events.push(TableEvent::Selected {
                                index,
                                key: key.clone(),
                                pick: if toggle { Pick::Toggle } else { Pick::Only },
                            });
                        }
                    }
                    if response.secondary_clicked() {
                        // A row outside the selection is selected first.
                        if !selected {
                            events.push(TableEvent::Selected {
                                index,
                                key: key.clone(),
                                pick: Pick::Only,
                            });
                        }
                        events.push(TableEvent::ContextMenu {
                            index,
                            key: key.clone(),
                        });
                    }
                    if let Some(menu) = context.as_mut()
                        && (response.secondary_clicked()
                            || crate::menu::context_is_open(&response.ctx, response.id))
                    {
                        let ctx = response.ctx.clone();
                        let mut menu_ui = Ui::new(
                            ctx.clone(),
                            response.id.with("context-ui"),
                            egui::UiBuilder::new()
                                .layer_id(response.layer_id)
                                .max_rect(ctx.content_rect()),
                        );
                        if let Some(command) =
                            crate::menu::context(&mut menu_ui, &response, &(menu.entries)(index))
                        {
                            (menu.picked)(index, &command);
                        }
                    }
                    if self.drag.is_some() && response.drag_started() {
                        let keys = self.state.drag_keys(key, keys);
                        if !selected {
                            events.push(TableEvent::Selected {
                                index,
                                key: key.clone(),
                                pick: Pick::Only,
                            });
                        }
                        egui::DragAndDrop::set_payload(
                            &response.ctx,
                            RowsDrag {
                                table: self.id.to_owned(),
                                keys: keys.clone(),
                            },
                        );
                        events.push(TableEvent::DragStarted { keys });
                    }
                    if response.clicked()
                        || response.double_clicked()
                        || response.secondary_clicked()
                    {
                        response.ctx.memory_mut(|m| m.request_focus(focus));
                        response
                            .ctx
                            .data_mut(|data| data.remove::<String>(viewport_id.with("action")));
                    }
                    // The fill marks a row that is the whole selection. Elsewhere the
                    // ring is the only sign of where the keyboard is.
                    let lone = selected && self.state.selection.len() == 1;
                    if focused && action_focus.is_none() && self.state.focus == Some(index) && !lone
                    {
                        let painter = response
                            .ctx
                            .layer_painter(response.layer_id)
                            .with_clip_rect(clip);
                        collection::focus_at(
                            &painter,
                            whole,
                            // TableBuilder's own row fill is square.
                            f32::from(chrome.style.square_radius),
                            &chrome,
                        );
                    }
                };
                if empty_tail.is_some() || forms.iter().any(|form| *form != RowForm::Item) {
                    let tail = empty_tail.map(|_| height);
                    table.heterogeneous_rows(
                        tops.windows(2).map(|pair| pair[1] - pair[0]).chain(tail),
                        paint,
                    );
                } else {
                    table.rows(item_height, rows.len(), paint);
                }
            });
        if rows.is_empty()
            && let Some(text) = &self.empty
        {
            collection::empty(ui, output.inner_rect, text, metrics);
        }
        if stacked.is_none() {
            self.resized(ui, columns, &widths, place, events);
        }
        (output.state.clamped_offset().y, output.inner_rect.height())
    }

    /// The count badge by the pointer while this table's rows are dragged.
    fn drag_preview(&self, ui: &Ui) {
        let Some(label) = self.drag else {
            return;
        };
        let Some(drag) = egui::DragAndDrop::payload::<RowsDrag>(ui.ctx()) else {
            return;
        };
        let Some(pointer) = ui.ctx().pointer_latest_pos() else {
            return;
        };
        if drag.table != self.id {
            return;
        }
        let chrome = Chrome::of(ui.ctx());
        let p = &chrome.palette;
        let font = TextStyle::Body.resolve(ui.style());
        let layer = egui::LayerId::new(egui::Order::Tooltip, focus_id(self.id).with("drag"));
        let painter = ui.ctx().layer_painter(layer);
        let galley = painter.layout_no_wrap(label(drag.keys.len()), font, p.primary_text);
        let pad = ui.spacing().button_padding;
        let rect = Rect::from_min_size(pointer + vec2(12.0, 12.0), galley.size() + 2.0 * pad);
        painter.rect_filled(rect, f32::from(chrome.metrics.radius), p.primary_bg);
        painter.galley(rect.min + pad, galley, p.primary_text);
    }

    /// Report a resizable column whose width changed, once no button is down.
    /// `placed`: the table set the shared columns' widths in this frame, so
    /// a change of theirs is nobody's choice.
    fn resized(
        &self,
        ui: &Ui,
        columns: &[Column],
        widths: &[f32],
        placed: bool,
        events: &mut Vec<TableEvent>,
    ) {
        let seen = focus_id(self.id).with("widths");
        let down = ui.input(|i| i.pointer.any_down());
        // By column id, so showing or hiding a column moves nothing.
        let mut settled: Vec<(&'static str, f32)> =
            ui.data(|d| d.get_temp(seen)).unwrap_or_default();
        settled.retain(|(id, _)| columns.iter().any(|c| c.id == *id));
        for (column, width) in columns.iter().zip(widths.iter().copied()) {
            let Some((_, before)) = settled.iter_mut().find(|(id, _)| *id == column.id) else {
                settled.push((column.id, width));
                continue;
            };
            // A drag counts from where it began, however slowly it goes.
            if down && !placed {
                continue;
            }
            if column.width.resizable() && !placed && (width - *before).abs() > 0.5 {
                events.push(TableEvent::ColumnResized {
                    column: column.id.to_owned(),
                    width: width.round(),
                });
            }
            *before = width;
        }
        ui.data_mut(|d| d.insert_temp(seen, settled));
    }

    /// The pager: the shown range on the left; the page size picker and
    /// first, previous, next and last on the right.
    /// After the range: "N selected" while several rows are, and, with the
    /// whole page selected and more rows than it holds, the link that
    /// selects every row ([`TableEvent::SelectEverything`]), or the app's
    /// word that it has.
    fn selection_note(&self, ui: &mut Ui, shown: usize, events: &mut Vec<TableEvent>) {
        let count = self.selection_total();
        if count < 2 {
            return;
        }
        let note = crate::strings::own_with("datatable-selected", &[("count", &count.to_string())]);
        ui.label(egui::RichText::new(note).strong());
        let Some(everything) = &self.everything else {
            return;
        };
        let whole_page = shown > 0 && self.state.selection.len() >= shown;
        let more = matches!(self.total, Total::Known(all) if all > shown as u64);
        match &everything.done {
            Some(done) => {
                ui.label(egui::RichText::new(done).weak());
            }
            None if whole_page && more => {
                let link = crate::button::Link::new(Icon::Check, &everything.link);
                if ui.add(link).clicked() {
                    events.push(TableEvent::SelectEverything);
                }
            }
            None => {}
        }
    }

    /// How many rows are selected: the app's count of the whole set, else
    /// the page's.
    fn selection_total(&self) -> u64 {
        self.selected.unwrap_or(self.state.selection.len() as u64)
    }

    /// With the pager off: the selection note alone, in a bar of the
    /// footer's height.
    fn note_bar(&self, ui: &mut Ui, shown: usize, height: f32, events: &mut Vec<TableEvent>) {
        let size = vec2(ui.available_width(), height);
        ui.allocate_ui_with_layout(size, Layout::left_to_right(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = ui.spacing().item_spacing.x / 2.0;
            ui.add_space(ui.spacing().item_spacing.x);
            self.selection_note(ui, shown, events);
        });
    }

    fn footer(&self, ui: &mut Ui, shown: usize, height: f32, events: &mut Vec<TableEvent>) {
        let state = self.state;
        let total = self.total;
        let range = match (state.range(shown), total) {
            (Some((first, last)), Total::Known(all)) => crate::strings::own_with(
                "datatable-range",
                &[
                    ("first", &first.to_string()),
                    ("last", &last.to_string()),
                    ("total", &all.to_string()),
                ],
            ),
            (Some((first, last)), Total::Unknown { .. }) => crate::strings::own_with(
                "datatable-range-open",
                &[("first", &first.to_string()), ("last", &last.to_string())],
            ),
            (None, _) => crate::strings::own("datatable-none"),
        };
        let size = vec2(ui.available_width(), height);
        // The left side's events, kept apart from the right side's.
        let mut noted = Vec::new();
        ui.allocate_ui_with_layout(size, Layout::left_to_right(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = ui.spacing().item_spacing.x / 2.0;
            egui::Sides::new().height(height).show(
                ui,
                |ui| {
                    ui.add_space(ui.spacing().item_spacing.x);
                    ui.label(egui::RichText::new(range).weak());
                    self.selection_note(ui, shown, &mut noted);
                },
                |ui| {
                    // Right to left: Last is added first.
                    for (to, icon, key) in [
                        (PageMove::Last, Icon::ChevronsRight, "datatable-last-page"),
                        (PageMove::Next, Icon::ChevronRight, "datatable-next-page"),
                        (
                            PageMove::Previous,
                            Icon::ChevronLeft,
                            "datatable-previous-page",
                        ),
                        (PageMove::First, Icon::ChevronsLeft, "datatable-first-page"),
                    ] {
                        let button = IconButton::new(icon)
                            .size(height)
                            .tooltip(crate::strings::own(key));
                        if ui.add_enabled(state.can(to, total), button).clicked() {
                            events.extend(state.page_event(to, total));
                        }
                    }
                    if !self.page_sizes.is_empty() {
                        let options: Vec<String> =
                            self.page_sizes.iter().map(u32::to_string).collect();
                        let mut chosen = self
                            .page_sizes
                            .iter()
                            .position(|s| *s == state.page_size)
                            .unwrap_or(0);
                        let picker = crate::combo::show(
                            ui,
                            ("toolkit.datatable.page-size", self.id),
                            &mut chosen,
                            &options,
                            Some(height * 2.5),
                        )
                        .accessible_name(crate::strings::own("datatable-page-size"));
                        if picker.changed()
                            && let Some(size) = self.page_sizes.get(chosen)
                        {
                            events.push(TableEvent::PageSizeChanged(*size));
                        }
                        ui.label(
                            egui::RichText::new(crate::strings::own("datatable-page-size")).weak(),
                        );
                    }
                },
            );
        });
        events.extend(noted);
    }
}

#[derive(Clone)]
struct RememberedAnchor {
    key: String,
    // None rejects a stale key still supplied by a retained TableState.
    expected: Option<Vec<String>>,
}

/// Scan the app's selection without copying or indexing other pages.
fn page_selection<'a>(
    selection: &'a [String],
    keys: &'a [String],
) -> impl Iterator<Item = &'a String> {
    let mut page: HashSet<_> = keys.iter().collect();
    selection
        .iter()
        .filter(move |key| page.remove(*key))
        .take(keys.len())
}

impl RememberedAnchor {
    fn matches(&self, selection: &[String], keys: &[String]) -> bool {
        let Some(expected) = &self.expected else {
            return false;
        };
        if expected == selection {
            return true;
        }
        // Apps may reorder the selection and keep or prune filtered keys.
        // Only a membership change on this page ends the range.
        let expected: HashSet<_> = expected.iter().collect();
        let actual: HashSet<_> = page_selection(selection, keys).collect();
        keys.iter()
            .all(|key| expected.contains(key) == actual.contains(key))
    }
}

/// Replay the events in order, including toggles and any select-all in
/// the same pass. A select-all on its own preserves only a valid start.
fn remember_selection(
    ctx: &egui::Context,
    id: Id,
    state: &TableState,
    keys: &[String],
    forms: &[RowForm<'_>],
    events: &[TableEvent],
) {
    let mut next = TableState {
        selection: page_selection(&state.selection, keys).cloned().collect(),
        ..Default::default()
    };
    for event in events {
        if event == &TableEvent::SelectEverything {
            // The app owns the whole set. Here only the items on this
            // page become selected, without changing the range start.
            next.selection = keys
                .iter()
                .zip(forms)
                .filter(|(_, form)| **form == RowForm::Item)
                .map(|(key, _)| key.clone())
                .collect();
        } else {
            next.apply(event, SelectionMode::Multi);
        }
    }
    ctx.data_mut(|data| {
        if let Some(key) = next.anchor {
            let remembered = RememberedAnchor {
                key,
                expected: Some(next.selection),
            };
            data.insert_temp(id, remembered);
        } else if let Some(mut prior) = data.get_temp::<RememberedAnchor>(id) {
            let valid = prior.matches(&state.selection, keys);
            prior.expected = valid.then_some(next.selection);
            data.insert_temp(id, prior);
        }
    });
}

/// Check the same selection for kept and rebuilt states. A different
/// explicit anchor belongs to the app. A missing row falls back to focus
/// in range_to.
fn range_start(ctx: &egui::Context, id: Id, state: &TableState, keys: &[String]) -> TableState {
    let anchor = match ctx.data(|data| data.get_temp::<RememberedAnchor>(id)) {
        Some(prior) if state.anchor.as_ref().is_none_or(|key| key == &prior.key) => {
            prior.matches(&state.selection, keys).then_some(prior.key)
        }
        _ => state.anchor.clone(),
    };
    TableState {
        focus: state.focus,
        anchor,
        ..Default::default()
    }
}

#[test]
fn range_start_remembers_only_selected_keys_on_this_page() {
    let ctx = egui::Context::default();
    let id = Id::unique("range");
    let state = TableState {
        selection: (1..=50_000).map(|n| format!("m{n}")).collect(),
        ..Default::default()
    };
    let keys = &state.selection[..3];
    let toggle = TableEvent::Selected {
        index: 1,
        key: keys[1].clone(),
        pick: Pick::Toggle,
    };
    let forms = [RowForm::Item; 3];
    remember_selection(&ctx, id, &state, keys, &forms, &[toggle]);
    let remembered = ctx.data(|data| data.get_temp::<RememberedAnchor>(id).unwrap());
    let expected = remembered.expected.unwrap();
    assert_eq!(expected.len(), 2);
    assert_eq!(expected, ["m1", "m3"]);
}

fn inline_move(
    press: TableKey,
    at: Option<usize>,
    body: f32,
    tops: &[f32],
    forms: &[RowForm<'_>],
    range: bool,
) -> Option<usize> {
    let indices: Vec<_> = forms
        .iter()
        .enumerate()
        .filter_map(|(index, form)| match form {
            RowForm::Item => Some(index),
            RowForm::Action { .. } if !range => Some(index),
            _ => None,
        })
        .collect();
    let state = TableState {
        focus: at.and_then(|at| indices.iter().position(|index| *index == at)),
        ..Default::default()
    };
    // Page by distance between row tops, counting space taken by skipped
    // dividers and controls. A small viewport must still advance one item.
    let step = match (press, state.focus) {
        (TableKey::PageDown, Some(i)) => {
            indices[i + 1..].partition_point(|&row| tops[row] <= tops[indices[i]] + body)
        }
        (TableKey::PageUp, Some(i)) => {
            i - indices[..i].partition_point(|&row| tops[row] < tops[indices[i]] - body)
        }
        _ => 1,
    };
    state
        .moved(press, indices.len(), step)
        .map(|index| indices[index])
}

fn inline_row(
    ui: &Ui,
    row: &mut egui_extras::TableRow<'_, '_>,
    columns: usize,
    form: RowForm<'_>,
    focused: bool,
) -> Option<TableEvent> {
    let (label, action) = match form {
        RowForm::Divider(label) => (label, None),
        RowForm::Action { id, label } => (label, Some(id)),
        RowForm::Item => return None,
    };
    let mut rect = Rect::NOTHING;
    let mut clip = Rect::NOTHING;
    row.set_hovered(action.is_some() && focused);
    for _ in 0..columns {
        row.col(|cell| {
            rect = rect.union(cell.max_rect());
            clip = clip.union(cell.clip_rect());
        });
    }
    let response = row.response();
    let painter = ui.painter().with_clip_rect(clip);
    let chrome = Chrome::of(ui.ctx());
    let metrics = design::collection::Metrics::of(&chrome.style);
    let ink = collection::row_ink(ui, false, true);
    let font = if action.is_some() {
        collection::body_font(ui)
    } else {
        collection::font(ui, metrics.caption)
    };
    let left = rect.left() + metrics.pad;
    let galley = line(
        ui,
        label,
        font,
        ink,
        rect.right() - metrics.pad - left,
        true,
    );
    let centre = rect.center().y;
    painter.galley(pos2(left, centre - galley.size().y / 2.0), galley, ink);
    if let Some(id) = action {
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, label));
        response
            .ctx
            .accesskit_node_builder(response.id, |node| node.set_bounds(bounds(rect)));
        if focused {
            collection::focus_at(&painter, rect, chrome.style.control_radius as f32, &chrome);
        }
        return response
            .clicked()
            .then(|| TableEvent::Action { id: id.to_owned() });
    }
    response.ctx.accesskit_node_builder(response.id, |node| {
        node.set_role(Role::Splitter);
        node.set_label(label);
        node.clear_actions();
        node.set_bounds(bounds(rect));
    });
    None
}

/// Fit column preferences into the available space, including column gaps.
/// Saved widths yield after automatic text and numeric widths. When only the
/// minimums are left, reserve the remainder's floor and compress the other
/// columns proportionally. If the remainder cannot fit either, compress all.
pub fn column_widths(columns: &[Column], state: &TableState, available: f32, gap: f32) -> Vec<f32> {
    let room = (available - gap * columns.len().saturating_sub(1) as f32).max(0.0);
    let mut widths = Vec::with_capacity(columns.len());
    let mut minimums = Vec::with_capacity(columns.len());
    let mut flexible = Vec::new();
    let mut remainders = Vec::new();
    for (index, column) in columns.iter().enumerate() {
        let saved = column
            .width
            .resizable()
            .then(|| state.widths.get(column.id).copied())
            .flatten()
            .filter(|width| width.is_finite() && *width >= 0.0);
        let (wish, min) = match column.width {
            Width::Fixed(width) => (width, width),
            Width::Preferred { initial, min } | Width::Resizable { initial, min } => (initial, min),
            Width::Share { share, min } => (available * share, min),
            Width::Remainder { min } => {
                remainders.push(index);
                (min, min)
            }
        };
        let min = saved.map_or(min, |width| min.min(width)).max(0.0);
        let wish = saved.unwrap_or(wish).max(min);
        if wish > min {
            flexible.push((index, saved.is_some(), column.align == Align::End));
        }
        minimums.push(min);
        widths.push(wish);
    }
    let mut deficit = (widths.iter().sum::<f32>() - room).max(0.0);
    if deficit > 0.0 {
        flexible.sort_by(|(a, saved_a, end_a), (b, saved_b, end_b)| {
            saved_a
                .cmp(saved_b)
                .then_with(|| end_a.cmp(end_b))
                .then_with(|| widths[*b].total_cmp(&widths[*a]))
        });
        for (index, _, _) in flexible {
            let reduction = deficit.min(widths[index] - minimums[index]);
            widths[index] -= reduction;
            deficit -= reduction;
        }
    }

    if deficit > 0.0 {
        let remainder_min: f32 = remainders.iter().map(|&index| minimums[index]).sum();
        let keep_remainder = remainder_min < room && remainders.len() < widths.len();
        let compressible = |index| !keep_remainder || !remainders.contains(&index);
        let kept = if keep_remainder { remainder_min } else { 0.0 };
        let total: f32 = minimums
            .iter()
            .enumerate()
            .filter(|(index, _)| compressible(*index))
            .map(|(_, &min)| min.max(1.0))
            .sum();
        for (index, width) in widths.iter_mut().enumerate() {
            if compressible(index) {
                *width = minimums[index].max(1.0) * (room - kept) / total;
            }
        }
    } else if !remainders.is_empty() {
        let surplus = (room - widths.iter().sum::<f32>()).max(0.0);
        for index in remainders.iter().copied() {
            widths[index] += surplus / remainders.len() as f32;
        }
    }
    widths
}

/// Put the fitted width into egui while keeping the native resize handle
/// available once the new layout is in place.
pub fn fitted_column(width: Width, fitted: f32, can_resize: bool) -> egui_extras::Column {
    match width {
        Width::Resizable { min, .. } | Width::Share { min, .. } => {
            egui_extras::Column::initial(fitted)
                .at_least(min.min(fitted))
                .resizable(can_resize)
        }
        Width::Remainder { min } => egui_extras::Column::remainder()
            .at_least(min.min(fitted))
            .resizable(false),
        Width::Fixed(_) | Width::Preferred { .. } => {
            egui_extras::Column::exact(fitted).resizable(false)
        }
    }
    .clip(true)
}

#[cfg(test)]
mod width_tests {
    use super::*;

    #[test]
    fn table_uses_the_remainder_then_the_widest_text_column_before_numbers() {
        let columns = [
            Column::new("wide", "Wide").width(Width::Preferred {
                initial: 200.,
                min: 60.,
            }),
            Column::new("short", "Short").width(Width::Share {
                share: 0.25,
                min: 60.,
            }),
            Column::new("pid", "PID")
                .width(Width::Share {
                    share: 0.25,
                    min: 50.,
                })
                .align(Align::End),
            Column::new("rest", "Rest").width(Width::Remainder { min: 60. }),
        ];
        assert_eq!(
            column_widths(&columns, &TableState::default(), 400., 0.),
            [140., 100., 100., 60.]
        );
    }
}

/// `rect` as AccessKit bounds.
fn bounds(rect: Rect) -> egui::accesskit::Rect {
    egui::accesskit::Rect {
        x0: rect.min.x.into(),
        y0: rect.min.y.into(),
        x1: rect.max.x.into(),
        y1: rect.max.y.into(),
    }
}

/// A header's accessible node: the whole cell this pass, and its sort.
fn header_node(response: &egui::Response, whole: Rect, sorted: Option<Order>) {
    response.ctx.accesskit_node_builder(response.id, |node| {
        node.set_bounds(bounds(whole));
        if let Some(order) = sorted {
            node.set_sort_direction(match order {
                Order::Ascending => SortDirection::Ascending,
                Order::Descending => SortDirection::Descending,
            });
        }
    });
}

/// `text` laid out on one line in `font` and `colour`, cut to `width` with
/// "…" when `elide`.
fn line(
    ui: &Ui,
    text: &str,
    font: FontId,
    colour: Color32,
    width: f32,
    elide: bool,
) -> std::sync::Arc<egui::Galley> {
    let mut job = LayoutJob::single_section(text.to_owned(), TextFormat::simple(font, colour));
    job.wrap = if elide {
        TextWrapping::truncate_at_width(width.max(0.0))
    } else {
        TextWrapping::no_max_width()
    };
    ui.painter().layout_job(job)
}

/// Where a run `width` wide starts in `[left, right]` under `align`.
fn start(align: Align, left: f32, right: f32, width: f32) -> f32 {
    match align {
        Align::Start => left,
        Align::Center => left + ((right - left - width) / 2.0).max(0.0),
        Align::End => (right - width).max(left),
    }
}

/// A body cell's text and marker icons; `true` when the text was elided.
fn paint_cell(
    ui: &mut Ui,
    cell: &Cell,
    column: &Column,
    style: RowStyle,
    selected: bool,
    metrics: design::collection::Metrics,
    natural: Option<std::sync::Arc<egui::Galley>>,
) -> bool {
    let rect: Rect = ui.max_rect();
    let pad = metrics.pad;
    let colour = collection::row_ink(ui, selected, style.weak || cell.weak);
    let marker = collection::row_ink(ui, selected, true);
    let side = metrics.icon;
    let left = rect.left() + pad;
    let right = rect.right() + pad - cell_insets(metrics, cell.icons.len());
    let galley = natural.unwrap_or_else(|| {
        let font = cell_font(ui, metrics, style.weak || cell.weak, style.strong);
        line(ui, &cell.text, font, colour, right - left, column.elide)
    });
    let elided = galley.elided;
    let x = start(column.align, left, right, galley.size().x);
    let y = rect.center().y - galley.size().y / 2.0;
    ui.painter().galley(pos2(x, y), galley, colour);
    for (n, icon) in cell.icons.iter().enumerate() {
        let centre = pos2(
            rect.right() - pad - side / 2.0 - n as f32 * (side + metrics.gap),
            rect.center().y,
        );
        paint_icon(ui, *icon, centre, side, marker);
    }
    elided
}
