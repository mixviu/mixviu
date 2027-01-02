// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The data table driven through kittest: a header click sorts, a row
//! click selects and hands the table the keyboard, the arrows move the
//! selection and Enter activates, the pager pages, and the rows are
//! `Row` nodes agents can find. Then offscreen snapshots of a sample table
//! (long cells elided, an unread row strong, markers, the pager) in a light
//! and a dark theme. Regenerate the images with `UPDATE_SNAPSHOTS=1` and
//! look at them before committing.

#[path = "support/fixture.rs"]
mod fixture;

use design::{Mode, Scheme};
use egui::accesskit::Role;
use egui::{Key, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use toolkit::Icon;
use toolkit::datatable::{
    Align, Cell, Column, DataTable, Order, RowForm, RowStyle, Rows, RowsDrag, SelectionMode, Sort,
    TableEvent, TableState, TextRow, TextRows, Total, Width, compare_text, page_of, sort_rows,
};

/// One sample message.
#[derive(Clone)]
struct Message {
    id: &'static str,
    from: &'static str,
    subject: &'static str,
    /// Sorts as text: ISO dates.
    date: &'static str,
    unread: bool,
    flagged: bool,
    attachment: bool,
}

const MESSAGES: [Message; 7] = [
    Message {
        id: "m1",
        from: "Ann Lee",
        subject: "Lunch on Friday?",
        date: "2026-10-16",
        unread: true,
        flagged: false,
        attachment: false,
    },
    Message {
        id: "m2",
        from: "Bob Rivera-Montgomery of the Extremely Long Display Name Society",
        subject: "Quarterly report: the full numbers, every appendix, and a summary of the summary",
        date: "2026-10-15",
        unread: false,
        flagged: true,
        attachment: true,
    },
    Message {
        id: "m3",
        from: "cy@example.invalid",
        subject: "Minutes",
        date: "2026-10-14",
        unread: false,
        flagged: false,
        attachment: false,
    },
    Message {
        id: "m4",
        from: "Dee",
        subject: "Re: build cluster",
        date: "2026-10-13",
        unread: true,
        flagged: true,
        attachment: false,
    },
    Message {
        id: "m5",
        from: "Eve",
        subject: "Photos",
        date: "2026-10-12",
        unread: false,
        flagged: false,
        attachment: true,
    },
    Message {
        id: "m6",
        from: "Fay",
        subject: "Invoice 1043",
        date: "2026-09-30",
        unread: false,
        flagged: false,
        attachment: true,
    },
    Message {
        id: "m7",
        from: "Gus",
        subject: "Old thread",
        date: "2025-12-01",
        unread: false,
        flagged: false,
        attachment: false,
    },
];

fn columns() -> Vec<Column> {
    vec![
        Column::new("from", "From")
            .width(Width::Share {
                share: 0.3,
                min: 80.0,
            })
            .sortable(Order::Ascending),
        Column::new("subject", "Subject")
            .width(Width::Remainder { min: 120.0 })
            .sortable(Order::Ascending),
        Column::new("date", "Date")
            .width(Width::Fixed(92.0))
            .align(Align::End)
            .sortable(Order::Descending),
    ]
}

/// A table app with every row in memory: it sorts and pages client side.
struct Sample {
    columns: Vec<Column>,
    state: TableState,
    seen: Vec<TableEvent>,
    pages: bool,
    /// The row the context menu's one item was chosen for.
    archived: Option<usize>,
    mode: SelectionMode,
}

impl Sample {
    fn new(page_size: u32) -> Self {
        Self {
            columns: columns(),
            state: TableState {
                page_size,
                ..TableState::sorted(Sort::new("date", Order::Descending))
            },
            seen: Vec::new(),
            pages: true,
            archived: None,
            mode: SelectionMode::Single,
        }
    }

    fn rows(&self) -> TextRows {
        let mut all = MESSAGES.to_vec();
        sort_rows(
            &mut all,
            self.state.sort.as_ref(),
            |a, b, column| match column {
                "from" => compare_text(a.from, b.from),
                "subject" => compare_text(a.subject, b.subject),
                _ => a.date.cmp(b.date),
            },
        );
        let rows = page_of(&all, &self.state)
            .iter()
            .map(|m| {
                let mut subject = Cell::new(m.subject);
                if m.flagged {
                    subject = subject.icon(Icon::Flag);
                }
                if m.attachment {
                    subject = subject.icon(Icon::Paperclip);
                }
                TextRow {
                    key: m.id.into(),
                    cells: vec![
                        Cell::new(m.from),
                        subject,
                        Cell::new(m.date).weak(!m.unread),
                    ],
                    style: RowStyle {
                        strong: m.unread,
                        weak: false,
                    },
                }
            })
            .collect();
        TextRows {
            columns: vec!["from", "subject", "date"],
            rows,
        }
    }
}

fn harness(sample: Sample, scheme: Scheme, mode: Mode) -> Harness<'static, Sample> {
    let mut h = test_harness::configure(Harness::builder())
        .with_size(vec2(720.0, 260.0))
        .with_step_dt(0.05)
        .wgpu()
        .build_ui_state(
            |ui, s: &mut Sample| {
                let rows = s.rows();
                let label = |n: usize| format!("{n} messages");
                let mut picked = None;
                let menu = toolkit::datatable::ContextMenu {
                    entries: &|_| {
                        vec![toolkit::menu::Entry::Row(toolkit::menu::Row::command(
                            "archive", "Archive", None, true,
                        ))]
                    },
                    picked: &mut |row, _| picked = Some(row),
                };
                let events = DataTable::new("messages", &s.columns, &s.state)
                    .total(Total::Known(MESSAGES.len() as u64))
                    .selection(s.mode)
                    .page_sizes(&[5, 10, 25])
                    .pager(s.pages)
                    .empty_text("Nothing here")
                    .context_menu(menu)
                    .draggable(&label)
                    .show(ui, &rows);
                if let Some(row) = picked {
                    s.archived = Some(row);
                }
                for event in events {
                    s.state.apply(&event, s.mode);
                    s.seen.push(event);
                }
                let keys: Vec<String> = s.rows().rows.into_iter().map(|r| r.key).collect();
                s.state.rows_changed(&keys);
            },
            sample,
        );
    toolkit::install(&h.ctx, &fixture::theme(scheme, mode));
    h.run();
    h
}

fn light(sample: Sample) -> Harness<'static, Sample> {
    harness(sample, Scheme::Ocean, Mode::Light)
}

/// The rows' labels, top to bottom.
fn row_labels(h: &Harness<'static, Sample>) -> Vec<String> {
    let mut rows: Vec<(f32, String)> = h
        .query_all_by_role(Role::Row)
        .map(|n| {
            (
                n.rect().top(),
                n.accesskit_node().label().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rows.into_iter().map(|(_, label)| label).collect()
}

#[test]
fn rows_are_row_nodes_labelled_with_their_cells() {
    let h = light(Sample::new(5));
    let labels = row_labels(&h);
    assert_eq!(labels.len(), 5, "{labels:?}");
    assert_eq!(labels[0], "Ann Lee, Lunch on Friday?, 2026-10-16");
    assert!(h.query_by_role(Role::Table).is_some());
}

#[test]
fn a_header_click_sorts_and_a_second_reverses() {
    let mut h = light(Sample::new(10));
    h.get_by_label("From").click();
    h.run();
    assert_eq!(
        h.state().state.sort,
        Some(Sort::new("from", Order::Ascending))
    );
    assert!(row_labels(&h)[0].starts_with("Ann Lee"));
    h.get_by_label("From").click();
    h.run();
    assert_eq!(
        h.state().state.sort,
        Some(Sort::new("from", Order::Descending))
    );
    assert!(row_labels(&h)[0].starts_with("Gus"));
    assert!(
        h.state()
            .seen
            .iter()
            .all(|e| matches!(e, TableEvent::SortChanged(Some(_))))
    );
}

#[test]
fn a_click_selects_then_the_keyboard_moves_and_enter_activates() {
    let mut h = light(Sample::new(10));
    h.get_by_label_contains("Minutes").click();
    h.run();
    assert_eq!(h.state().state.selection, vec!["m3".to_owned()]);
    h.key_press(Key::ArrowDown);
    h.run();
    assert_eq!(h.state().state.selection, vec!["m4".to_owned()]);
    h.key_press(Key::End);
    h.run();
    assert_eq!(h.state().state.selection, vec!["m7".to_owned()]);
    h.key_press(Key::Enter);
    h.run();
    assert!(matches!(
        h.state().seen.last(),
        Some(TableEvent::Activated { key, .. }) if key == "m7"
    ));
    let selected: Vec<_> = h
        .query_all_by_role(Role::Row)
        .filter(|n| n.accesskit_node().is_selected() == Some(true))
        .collect();
    assert_eq!(selected.len(), 1);
}

#[test]
fn a_double_click_activates() {
    let mut h = light(Sample::new(10));
    let row = h.get_by_label_contains("Photos").rect().center();
    h.hover_at(row);
    for _ in 0..2 {
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton {
                pos: row,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            // Four steps of 50 ms: inside the double-click window.
            h.step();
        }
    }
    h.run();
    assert!(
        h.state()
            .seen
            .iter()
            .any(|e| matches!(e, TableEvent::Activated { key, .. } if key == "m5"))
    );
}

#[test]
fn the_pager_moves_between_pages() {
    let mut h = light(Sample::new(5));
    assert!(h.query_by_label("1–5 of 7").is_some());
    assert!(
        h.get_by_label("Previous page")
            .accesskit_node()
            .is_disabled()
    );
    h.get_by_label("Next page").click();
    h.run();
    assert_eq!(h.state().state.page, 1);
    assert!(h.query_by_label("6–7 of 7").is_some());
    assert_eq!(row_labels(&h).len(), 2);
    assert!(h.get_by_label("Next page").accesskit_node().is_disabled());
    h.get_by_label("First page").click();
    h.run();
    assert_eq!(h.state().state.page, 0);
}

#[test]
fn a_right_click_selects_its_row_and_opens_the_menu_for_it() {
    let mut h = light(Sample::new(10));
    h.get_by_label_contains("Minutes").click_secondary();
    h.run_steps(6);
    let seen = &h.state().seen;
    assert!(
        matches!(seen.as_slice(), [
        TableEvent::Selected { key, .. },
        TableEvent::ContextMenu { key: menu, index: 2 },
    ] if key == "m3" && menu == "m3"),
        "{seen:?}"
    );
    h.get_by_label("Archive").click();
    h.run_steps(6);
    assert_eq!(h.state().archived, Some(2));
}

#[test]
fn a_drag_carries_the_selection_and_shows_its_count() {
    let mut h = light(Sample::new(10));
    h.get_by_label_contains("Minutes").click();
    h.run();
    let from = h.get_by_label_contains("Minutes").rect().center();
    h.event(egui::Event::PointerButton {
        pos: from,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
    for dy in [10.0, 30.0, 60.0] {
        h.hover_at(from + vec2(0.0, dy));
        h.step();
    }
    let drag = egui::DragAndDrop::payload::<RowsDrag>(&h.ctx).expect("a payload");
    assert_eq!(drag.table, "messages");
    assert_eq!(drag.keys, ["m3"]);
    assert!(
        h.state()
            .seen
            .iter()
            .any(|e| matches!(e, TableEvent::DragStarted { keys } if keys == &["m3".to_owned()]))
    );
    // An unselected row's drag selects it and carries it alone.
    let mut h = light(Sample::new(10));
    let from = h.get_by_label_contains("Photos").rect().center();
    h.hover_at(from);
    h.event(egui::Event::PointerButton {
        pos: from,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
    for dy in [10.0, 30.0] {
        h.hover_at(from + vec2(0.0, dy));
        h.step();
    }
    assert_eq!(h.state().state.selection, ["m5"]);
    let drag = egui::DragAndDrop::payload::<RowsDrag>(&h.ctx).expect("a payload");
    assert_eq!(drag.keys, ["m5"]);
}

#[test]
fn multi_selection_takes_ctrl_a_shift_clicks_and_escape() {
    let mut sample = Sample::new(10);
    sample.mode = SelectionMode::Multi;
    let mut h = light(sample);
    h.get_by_label_contains("Lunch on Friday").click();
    h.run();
    // Shift+click: the range from the row clicked first.
    h.get_by_label_contains("Re: build cluster")
        .click_modifiers(egui::Modifiers::SHIFT);
    h.run();
    assert_eq!(h.state().state.selection, ["m1", "m2", "m3", "m4"]);
    assert!(h.query_by_label("4 selected").is_some());
    // Ctrl+click takes one out.
    h.get_by_label_contains("Minutes")
        .click_modifiers(egui::Modifiers::COMMAND);
    h.run();
    assert_eq!(h.state().state.selection, ["m1", "m2", "m4"]);
    // Ctrl+A: the whole page; Escape: back to the keyboard's row.
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.run();
    assert_eq!(h.state().state.selection.len(), 7);
    h.key_press(egui::Key::Escape);
    h.run();
    assert_eq!(h.state().state.selection, ["m3"]);
    // Shift+Down extends from there.
    h.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::ArrowDown);
    h.run();
    assert_eq!(h.state().state.selection.len(), 2);
}

struct RangeApp {
    rows: TextRows,
    divider: Option<usize>,
    viewport: &'static str,
    selection: Vec<String>,
    focus: Option<usize>,
    kept: Option<TableState>,
}

impl RangeApp {
    /// The message at `row`; `None` for the divider.
    fn message(&self, row: usize) -> Option<usize> {
        match self.divider {
            Some(at) if row == at => None,
            Some(at) if row > at => Some(row - 1),
            _ => Some(row),
        }
    }
}

impl Rows for RangeApp {
    fn len(&self) -> usize {
        self.rows.len() + usize::from(self.divider.is_some())
    }

    fn key(&self, row: usize) -> String {
        self.message(row)
            .map_or_else(|| "divider".into(), |row| self.rows.key(row))
    }

    fn form(&self, row: usize) -> RowForm<'_> {
        match self.message(row) {
            None => RowForm::Divider("Now"),
            Some(_) => RowForm::Item,
        }
    }

    fn cell(&self, row: usize, column: &str) -> Cell {
        self.rows
            .cell(self.message(row).expect("a message"), column)
    }
}

type RangeHarness = Harness<'static, RangeApp>;

/// A scene rebuilds the table from the selection and focus on each pass.
fn range_table(kept: bool, divider: Option<usize>) -> RangeHarness {
    let columns = columns();
    let mut h = Harness::builder()
        .with_size(vec2(720.0, 360.0))
        .with_step_dt(0.05)
        .build_ui_state(
            move |ui, app: &mut RangeApp| {
                let mut state = app.kept.take().unwrap_or_default();
                state.selection = std::mem::take(&mut app.selection);
                state.focus = app.focus;
                if !kept {
                    // A scene presents its selected keys in row order.
                    state
                        .selection
                        .sort_by_key(|key| app.rows.rows.iter().position(|row| row.key == *key));
                }
                for event in DataTable::new("messages", &columns, &state)
                    .selection(SelectionMode::Multi)
                    .viewport(app.viewport, None, false)
                    .total(Total::Known(14))
                    .select_everything(toolkit::datatable::Everything {
                        link: "Select all 14".into(),
                        done: None,
                    })
                    .draggable(&|n| format!("{n} messages"))
                    .show(ui, app)
                {
                    if event == TableEvent::SelectEverything {
                        state.selection = (1..=14).map(|n| format!("m{n}")).collect();
                    } else {
                        state.apply(&event, SelectionMode::Multi);
                    }
                }
                app.selection = std::mem::take(&mut state.selection);
                app.focus = state.focus;
                if kept {
                    app.kept = Some(state);
                }
            },
            RangeApp {
                rows: Sample::new(10).rows(),
                divider,
                viewport: "inbox",
                selection: Vec::new(),
                focus: None,
                kept: None,
            },
        );
    toolkit::install(&h.ctx, &fixture::theme(Scheme::Ocean, Mode::Light));
    h.run();
    h
}

fn shift_click(h: &mut RangeHarness, label: &str) {
    h.get_by_label_contains(label)
        .click_modifiers(egui::Modifiers::SHIFT);
    h.run();
}

fn shift_up(h: &mut RangeHarness) {
    h.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::ArrowUp);
    h.run();
}

fn replace_selection(kept: bool) {
    for divider in [None, Some(2)] {
        for keep_first in [true, false] {
            let mut h = range_table(kept, divider);
            h.get_by_label_contains("Lunch on Friday").click();
            h.run();
            h.state_mut().selection = if keep_first {
                vec!["m1".into(), "m3".into()]
            } else {
                vec!["m3".into()]
            };
            focus_minutes(&mut h);
            shift_click(&mut h, "Re: build cluster");
            assert_eq!(h.state().selection, ["m3", "m4"]);
        }
    }
}

#[test]
fn app_selection_replaces_the_rebuilt_start() {
    replace_selection(false);
}

#[test]
fn app_selection_replaces_the_kept_start() {
    replace_selection(true);
}

fn footer_range(kept: bool) {
    for divider in [None, Some(2)] {
        let mut h = range_table(kept, divider);
        h.get_by_label_contains("Quarterly report").click();
        h.run();
        assert_eq!(h.state().selection, ["m2"]);
        // The link appears at seven selected keys. Six are on the other
        // page so the footer will change membership on this page too.
        h.state_mut()
            .selection
            .extend((8..=13).map(|n| format!("m{n}")));
        h.run();
        h.get_by_label("Select all 14").click();
        h.run();
        assert_eq!(h.state().selection.len(), 14);
        h.get_by_label_contains("Photos").click_secondary();
        h.run();
        assert_eq!(h.state().focus, Some(if divider.is_some() { 5 } else { 4 }));
        shift_click(&mut h, "Old thread");
        assert_eq!(h.state().selection, ["m2", "m3", "m4", "m5", "m6", "m7"]);
    }
}

#[test]
fn range_start_survives_the_footer_in_kept_state() {
    footer_range(true);
}

#[test]
fn range_start_survives_the_footer_in_rebuilt_state() {
    footer_range(false);
}

#[test]
fn range_start_does_not_cross_viewports_with_shared_keys() {
    for kept in [true, false] {
        let mut h = range_table(kept, None);
        h.get_by_label_contains("Lunch on Friday").click();
        h.run();
        h.state_mut().viewport = "search";
        h.state_mut().selection = vec!["m1".into(), "m3".into()];
        focus_minutes(&mut h);
        shift_click(&mut h, "Re: build cluster");
        assert_eq!(h.state().selection, ["m3", "m4"]);
    }
}

#[test]
fn select_all_updates_the_selection_without_moving_the_start() {
    for kept in [true, false] {
        let mut h = range_table(kept, Some(2));
        h.get_by_label_contains("Lunch on Friday").click();
        h.run();
        shift_click(&mut h, "Minutes");
        h.key_press_modifiers(egui::Modifiers::COMMAND, Key::A);
        h.run();
        assert_eq!(h.state().selection.len(), 7);
        shift_up(&mut h);
        assert_eq!(h.state().selection, ["m1", "m2"]);
    }
}

#[test]
fn select_all_cannot_revive_a_start_after_an_app_selection() {
    for kept in [true, false] {
        let mut h = range_table(kept, None);
        h.get_by_label_contains("Lunch on Friday").click();
        h.run();
        h.state_mut().selection = vec!["m3".into()];
        focus_minutes(&mut h);
        h.key_press_modifiers(egui::Modifiers::COMMAND, Key::A);
        h.run();
        shift_up(&mut h);
        assert_eq!(h.state().selection, ["m2", "m3"]);
    }
}

fn toggle_off_second_row(kept: bool) -> RangeHarness {
    let mut h = range_table(kept, None);
    h.get_by_label_contains("Quarterly report").click();
    h.run();
    for label in ["Minutes", "Lunch on Friday", "Quarterly report"] {
        h.get_by_label_contains(label)
            .click_modifiers(egui::Modifiers::COMMAND);
        h.run();
    }
    if kept {
        assert_eq!(h.state().selection, ["m3", "m1"]);
    } else {
        assert_eq!(h.state().selection, ["m1", "m3"]);
    }
    h
}

#[test]
fn reordering_the_remaining_selection_keeps_the_toggled_start() {
    for kept in [true, false] {
        let mut h = toggle_off_second_row(kept);
        h.state_mut().rows.rows.swap(0, 2);
        h.run();
        h.get_by_label_contains("Minutes").click_secondary();
        h.run();
        shift_click(&mut h, "Re: build cluster");
        assert_eq!(h.state().selection, ["m2", "m1", "m4"]);
    }
}

#[test]
fn filtering_another_selected_row_keeps_the_toggled_start() {
    for kept in [true, false] {
        let mut h = toggle_off_second_row(kept);
        h.state_mut().rows.rows.remove(0);
        h.state_mut().selection = vec!["m3".into()];
        h.state_mut().focus = Some(1);
        h.run();
        shift_click(&mut h, "Re: build cluster");
        assert_eq!(h.state().selection, ["m2", "m3", "m4"]);
    }
}

#[test]
fn filtering_the_start_itself_falls_back_to_focus() {
    for kept in [true, false] {
        let mut h = range_table(kept, None);
        h.get_by_label_contains("Quarterly report").click();
        h.run();
        h.state_mut().rows.rows.remove(1);
        h.state_mut().focus = Some(1);
        h.run();
        assert_eq!(h.state().selection, ["m2"]);
        shift_click(&mut h, "Re: build cluster");
        assert_eq!(h.state().selection, ["m3", "m4"]);
    }
}

#[test]
fn a_range_from_a_divider_starts_on_the_first_item_towards_the_target() {
    for kept in [true, false] {
        let mut h = range_table(kept, Some(2));
        h.state_mut().focus = Some(2);
        h.run();
        shift_click(&mut h, "Re: build cluster");
        assert_eq!(h.state().selection, ["m3", "m4"]);
        shift_click(&mut h, "Lunch on Friday");
        assert_eq!(h.state().selection, ["m1", "m2", "m3"]);

        let mut h = range_table(kept, Some(2));
        h.state_mut().focus = Some(2);
        h.run();
        shift_click(&mut h, "Lunch on Friday");
        assert_eq!(h.state().selection, ["m1", "m2"]);
        shift_click(&mut h, "Re: build cluster");
        assert_eq!(h.state().selection, ["m2", "m3", "m4"]);
    }
}

#[test]
fn dragging_a_new_row_starts_the_next_range() {
    for kept in [true, false] {
        let mut h = range_table(kept, Some(2));
        h.get_by_label_contains("Lunch on Friday").click();
        h.run();
        shift_click(&mut h, "Minutes");
        let from = h.get_by_label_contains("Photos").rect().center();
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        h.hover_at(from);
        h.event(button(from, true));
        h.step();
        let to = from + vec2(0.0, 30.0);
        h.hover_at(to);
        h.step();
        assert_eq!(h.state().selection, ["m5"]);
        h.event(button(to, false));
        h.run();
        shift_click(&mut h, "Quarterly report");
        assert_eq!(h.state().selection, ["m2", "m3", "m4", "m5"]);
    }
}

#[test]
fn right_click_within_a_range_keeps_its_start() {
    for kept in [true, false] {
        for divider in [Some(2), None] {
            let mut h = range_table(kept, divider);
            h.get_by_label_contains("Lunch on Friday").click();
            h.run();
            shift_click(&mut h, "Re: build cluster");
            h.get_by_label_contains("Minutes").click_secondary();
            h.run();
            shift_click(&mut h, "Quarterly report");
            assert_eq!(h.state().selection, ["m1", "m2"]);
        }
    }
}

#[test]
fn right_click_on_a_selected_row_keeps_the_ctrl_click_start() {
    for kept in [true, false] {
        for divider in [Some(2), None] {
            let mut h = range_table(kept, divider);
            h.get_by_label_contains("Lunch on Friday").click();
            h.run();
            h.get_by_label_contains("Minutes")
                .click_modifiers(egui::Modifiers::COMMAND);
            h.run();
            assert_eq!(h.state().selection, ["m1", "m3"]);
            h.get_by_label_contains("Lunch on Friday").click_secondary();
            h.run();
            shift_click(&mut h, "Quarterly report");
            assert_eq!(
                h.state().selection,
                ["m2", "m3"],
                "kept {kept}, divider {divider:?}"
            );

            // Toggling m3 off also picks it as the start.
            h.get_by_label_contains("Minutes")
                .click_modifiers(egui::Modifiers::COMMAND);
            h.run();
            assert_eq!(h.state().selection, ["m2"]);
            h.get_by_label_contains("Quarterly report")
                .click_secondary();
            h.run();
            shift_click(&mut h, "Lunch on Friday");
            assert_eq!(h.state().selection, ["m1", "m2", "m3"]);
        }
    }
}

fn focus_minutes(h: &mut RangeHarness) {
    h.state_mut().focus = Some(if h.state().divider.is_some() { 3 } else { 2 });
    toolkit::datatable::focus(&h.ctx, "messages");
    h.run();
}

#[test]
fn first_shift_up_keeps_the_original_focus() {
    for kept in [true, false] {
        for divider in [None, Some(2)] {
            let mut h = range_table(kept, divider);
            focus_minutes(&mut h);
            shift_up(&mut h);
            assert_eq!(h.state().selection, ["m2", "m3"]);
            shift_up(&mut h);
            assert_eq!(h.state().selection, ["m1", "m2", "m3"]);
        }
    }
}

#[test]
fn removing_the_divider_keeps_the_start_taken_from_focus() {
    for kept in [true, false] {
        let mut h = range_table(kept, Some(2));
        focus_minutes(&mut h);
        shift_click(&mut h, "Quarterly report");
        assert_eq!(h.state().selection, ["m2", "m3"]);
        h.state_mut().divider = None;
        h.run();
        shift_up(&mut h);
        assert_eq!(h.state().selection, ["m1", "m2", "m3"]);
    }
}

#[test]
fn escape_starts_the_next_range_at_the_surviving_row() {
    for kept in [true, false] {
        for divider in [None, Some(2)] {
            for select_all in [false, true] {
                let mut h = range_table(kept, divider);
                h.get_by_label_contains("Lunch on Friday").click();
                h.run();
                shift_click(&mut h, "Minutes");
                h.key_press(egui::Key::Escape);
                h.run();
                assert_eq!(h.state().selection, ["m3"]);
                if select_all {
                    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
                    h.run();
                }
                shift_up(&mut h);
                assert_eq!(
                    h.state().selection,
                    ["m2", "m3"],
                    "kept {kept}, divider {divider:?}, select all {select_all}"
                );
            }
        }
    }
}

#[test]
fn select_all_does_not_choose_a_start_before_first_shift_up() {
    for kept in [true, false] {
        for divider in [None, Some(2)] {
            let mut h = range_table(kept, divider);
            focus_minutes(&mut h);
            h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
            h.run();
            shift_up(&mut h);
            assert_eq!(h.state().selection, ["m2", "m3"]);
            shift_up(&mut h);
            assert_eq!(h.state().selection, ["m1", "m2", "m3"]);
        }
    }
}

#[test]
fn a_range_keeps_its_start_as_a_divider_comes_and_goes() {
    for kept in [true, false] {
        let mut h = range_table(kept, Some(2));
        let selected = |h: &RangeHarness| h.state().selection.clone();
        let click = |h: &mut RangeHarness, label: &str, modifiers| {
            h.get_by_label_contains(label).click_modifiers(modifiers);
            h.run();
        };
        let press = |h: &mut RangeHarness, modifiers, key| {
            h.key_press_modifiers(modifiers, key);
            h.run();
        };
        click(&mut h, "Re: build cluster", egui::Modifiers::NONE);
        press(&mut h, egui::Modifiers::SHIFT, egui::Key::ArrowUp);
        assert_eq!(selected(&h), ["m3", "m4"], "kept {kept}");

        // The divider goes: the focus is still on m3.
        h.state_mut().divider = None;
        h.state_mut().focus = Some(2);
        h.run();
        click(&mut h, "Lunch on Friday", egui::Modifiers::SHIFT);
        assert_eq!(selected(&h), ["m1", "m2", "m3", "m4"], "kept {kept}");

        // It comes back, below the focus; the range runs across it.
        h.state_mut().divider = Some(2);
        h.run();
        press(&mut h, egui::Modifiers::SHIFT, egui::Key::ArrowDown);
        assert_eq!(selected(&h), ["m2", "m3", "m4"], "kept {kept}");

        // Ctrl+click starts anew, though m4 is still selected.
        click(&mut h, "Photos", egui::Modifiers::COMMAND);
        assert_eq!(selected(&h), ["m2", "m3", "m4", "m5"], "kept {kept}");
        click(&mut h, "Minutes", egui::Modifiers::SHIFT);
        assert_eq!(selected(&h), ["m3", "m4", "m5"], "kept {kept}");

        // So does Escape, from the row with the focus.
        press(&mut h, egui::Modifiers::NONE, egui::Key::Escape);
        assert_eq!(selected(&h), ["m3"], "kept {kept}");
        press(&mut h, egui::Modifiers::SHIFT, egui::Key::ArrowDown);
        press(&mut h, egui::Modifiers::SHIFT, egui::Key::ArrowDown);
        assert_eq!(selected(&h), ["m3", "m4", "m5"], "kept {kept}");

        // The app picks a row: the next range starts there.
        h.state_mut().selection = vec!["m1".into()];
        h.state_mut().focus = Some(0);
        if let Some(state) = &mut h.state_mut().kept {
            state.anchor = None;
        }
        h.run();
        click(&mut h, "Quarterly report", egui::Modifiers::SHIFT);
        assert_eq!(selected(&h), ["m1", "m2"], "kept {kept}");
    }
}

#[test]
fn narrow_pages_and_ranges_cross_now_without_selecting_it() {
    struct Messages;
    impl Rows for Messages {
        fn len(&self) -> usize {
            1000
        }
        fn key(&self, row: usize) -> String {
            row.to_string()
        }
        fn form(&self, row: usize) -> RowForm<'_> {
            if row == 1 {
                RowForm::Divider("Now")
            } else {
                RowForm::Item
            }
        }
        fn cell(&self, row: usize, column: &str) -> Cell {
            Cell::new(format!("{column} {row}"))
        }
    }
    let mut h = Harness::builder()
        .with_size(vec2(320., 220.))
        .build_ui_state(
            |ui, state: &mut TableState| {
                let columns = columns();
                ui.set_height(200.);
                let events = DataTable::new("mixed", &columns, state)
                    .two_line(toolkit::datatable::TwoLine {
                        left: "from",
                        right: "date",
                        below: "subject",
                    })
                    .pager(false)
                    .selection(SelectionMode::Multi)
                    .show(ui, &Messages);
                for event in events {
                    state.apply(&event, SelectionMode::Multi);
                }
            },
            TableState::default(),
        );
    toolkit::install(&h.ctx, &fixture::theme(Scheme::Ocean, Mode::Light));
    h.run();
    h.get_by_label_contains("subject 0").click();
    h.run();
    h.key_press(Key::PageDown);
    h.run();
    // Three double rows plus Now fit, a fourth double row does not.
    assert_eq!(h.state().focus, Some(4));
    h.key_press(Key::PageUp);
    h.run();
    assert_eq!(h.state().focus, Some(0));
    h.get_by_label_contains("subject 2")
        .click_modifiers(egui::Modifiers::SHIFT);
    h.run();
    assert_eq!(h.state().selection, ["0", "2"]);
    h.key_press_modifiers(egui::Modifiers::COMMAND, Key::A);
    h.run();
    assert_eq!(h.state().selection.len(), 999);
    assert!(!h.state().is_selected("1"));
}

#[test]
fn each_place_of_a_two_line_row_keeps_its_size_when_weak() {
    struct Mail;
    impl Rows for Mail {
        fn len(&self) -> usize {
            3
        }
        fn key(&self, row: usize) -> String {
            row.to_string()
        }
        fn style(&self, row: usize) -> RowStyle {
            RowStyle {
                weak: row == 2,
                ..Default::default()
            }
        }
        fn cell(&self, row: usize, column: &str) -> Cell {
            Cell::new(format!("{column} {row}")).weak(row == 1)
        }
    }
    let mut h = Harness::builder()
        .with_size(vec2(320., 220.))
        .build_ui_state(
            |ui, state: &mut TableState| {
                let columns = columns();
                DataTable::new("weak", &columns, state)
                    .two_line(toolkit::datatable::TwoLine {
                        left: "from",
                        right: "date",
                        below: "subject",
                    })
                    .pager(false)
                    .show(ui, &Mail);
            },
            TableState::default(),
        );
    toolkit::install(&h.ctx, &fixture::theme(Scheme::Ocean, Mode::Light));
    h.run();
    let size = |text: String| {
        h.output()
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == text => {
                    Some(t.galley.job.sections[0].format.font_id.size)
                }
                _ => None,
            })
            .unwrap()
    };
    for column in ["from", "date", "subject"] {
        for row in [1, 2] {
            assert_eq!(
                size(format!("{column} {row}")),
                size(format!("{column} 0")),
                "{column} {row}"
            );
        }
    }
    assert_eq!(size("subject 0".into()), size("from 0".into()));
}

#[test]
fn a_right_hand_text_wider_than_its_row_ends_in_an_ellipsis() {
    struct Wide(&'static str);
    impl Rows for Wide {
        fn len(&self) -> usize {
            1
        }
        fn key(&self, row: usize) -> String {
            row.to_string()
        }
        fn cell(&self, _row: usize, column: &str) -> Cell {
            Cell::new(if column == "date" { self.0 } else { "x" })
        }
    }
    let long = "Waiting for the other side to confirm the new address of the server";
    for (text, cut) in [("14:05", false), (long, true)] {
        let mut h = Harness::builder()
            .with_size(vec2(320., 220.))
            .build_ui_state(
                |ui, state: &mut TableState| {
                    let columns = columns();
                    DataTable::new("wide", &columns, state)
                        .two_line(toolkit::datatable::TwoLine {
                            left: "from",
                            right: "date",
                            below: "subject",
                        })
                        .pager(false)
                        .show(ui, &Wide(text));
                },
                TableState::default(),
            );
        toolkit::install(&h.ctx, &fixture::theme(Scheme::Ocean, Mode::Light));
        h.run();
        let elided = h
            .output()
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == text => Some(t.galley.elided),
                _ => None,
            });
        assert_eq!(elided, Some(cut), "{text}");
    }
}

#[test]
fn shift_click_uses_the_current_anchor_as_a_divider_comes_and_goes() {
    for kept in [true, false] {
        let mut h = range_table(kept, Some(2));
        h.get_by_label_contains("Lunch on Friday").click();
        h.run();
        shift_click(&mut h, "Minutes");
        assert_eq!(h.state().selection, ["m1", "m2", "m3"]);

        h.state_mut().divider = None;
        h.state_mut().focus = Some(2);
        h.run();
        h.get_by_label_contains("Quarterly report").click();
        h.run();
        shift_click(&mut h, "Re: build cluster");
        assert_eq!(h.state().selection, ["m2", "m3", "m4"]);

        h.state_mut().divider = Some(2);
        h.state_mut().focus = Some(4);
        h.run();
        h.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::ArrowDown);
        h.run();
        assert_eq!(h.state().selection, ["m2", "m3", "m4", "m5"]);
    }
}

#[test]
fn the_ring_marks_the_cursor_only_where_the_fill_does_not() {
    let rings = |h: &Harness<'static, Sample>| {
        h.output()
            .shapes
            .iter()
            .filter(|shape| {
                matches!(&shape.shape, egui::Shape::Rect(r)
                    if r.stroke.width > 0. && r.fill == egui::Color32::TRANSPARENT)
            })
            .count()
    };
    let mut sample = Sample::new(6);
    sample.mode = SelectionMode::Multi;
    let mut h = light(sample);
    let none = rings(&h);
    h.get_by_label_contains("Lunch on Friday").click();
    h.run();
    assert_eq!(h.state().state.selection.len(), 1);
    assert_eq!(rings(&h), none, "one chosen row has its fill");
    h.get_by_label_contains("Minutes")
        .click_modifiers(egui::Modifiers::SHIFT);
    h.run();
    assert_eq!(h.state().state.selection.len(), 3);
    assert_eq!(rings(&h), none + 1, "the cursor among three chosen rows");
}

fn snapshot_sample() -> Sample {
    let mut sample = Sample::new(5);
    sample.state.selection = vec!["m3".into()];
    sample.state.focus = Some(2);
    sample
}

#[test]
fn a_sample_table_in_a_light_and_a_dark_theme() {
    let mut results = egui_kittest::SnapshotResults::new();
    for (id, scheme, mode) in [
        ("ocean_light", Scheme::Ocean, Mode::Light),
        ("forest_dark", Scheme::Forest, Mode::Dark),
    ] {
        let mut h = harness(snapshot_sample(), scheme, mode);
        h.run();
        results.add(h.try_snapshot(format!("datatable_{id}")));
    }
}

#[test]
fn columns_fit_the_table_after_the_window_changes() {
    let mut h = light(Sample::new(5));
    let show = |h: &mut Harness<'static, Sample>, width: f32| {
        h.set_size(vec2(width, 260.0));
        h.run();
        let [from, subject, date] = ["From", "Subject", "Date"]
            .map(|label| h.get_by_role_and_label(Role::Button, label).rect());
        assert!(
            date.right() <= width + 1.0,
            "at {width} the date ends at {}",
            date.right()
        );
        assert!(from.right() <= subject.left() + 1.0 && subject.right() <= date.left() + 1.0);
        assert!(from.width() >= 79.0 && subject.width() >= 119.0);
        from.width()
    };
    for width in [720.0, 360.0, 1200.0, 400.0] {
        show(&mut h, width);
        // And in the frames after, when egui has the widths again.
        show(&mut h, width);
    }
    let share = show(&mut h, 1200.0) / 1200.0;
    assert!((share - 0.3).abs() < 0.03, "{share}");
    assert!(h.state().seen.is_empty(), "{:?}", h.state().seen);
    // A width somebody chose gives way too, and comes back with the room.
    h.state_mut().state.widths.insert("from".into(), 300.0);
    for (width, least, most) in [
        (1200.0, 299.0, 301.0),
        (400.0, 79.0, 200.0),
        (1200.0, 299.0, 301.0),
    ] {
        let got = show(&mut h, width);
        assert!((least..=most).contains(&got), "at {width}: {got}");
    }
    assert!(h.state().seen.is_empty(), "{:?}", h.state().seen);
}

/// The headers' rectangles.
fn heads(h: &Harness<'static, Sample>) -> [egui::Rect; 3] {
    ["From", "Subject", "Date"].map(|label| h.get_by_role_and_label(Role::Button, label).rect())
}

#[test]
fn a_saved_default_width_survives_a_narrow_layout() {
    let mut sample = Sample::new(5);
    sample.columns[0].width = Width::Resizable {
        initial: 120.,
        min: 80.,
    };
    sample.state.widths.insert("from".into(), 300.);
    let mut h = light(sample);
    for (window, expected) in [(720., 300.), (400., 180.), (720., 300.)] {
        h.set_size(vec2(window, 260.));
        h.run();
        let [from, _, date] = heads(&h);
        assert!(date.right() <= window + 1.0, "{date:?} at {window}");
        if window == 400. {
            assert!((80.0..=expected + 1.).contains(&from.width()), "{from:?}");
        } else {
            assert!((from.width() - expected).abs() <= 1., "{from:?}");
        }
        assert_eq!(h.state().state.widths["from"], 300.);
        assert!(h.state().seen.is_empty(), "{:?}", h.state().seen);
    }
}

#[test]
fn two_shared_columns_use_the_room_there_is() {
    let mut sample = Sample::new(5);
    sample.columns[1].width = Width::Share {
        share: 0.55,
        min: 120.0,
    };
    sample.state.widths.insert("from".into(), 80.0);
    sample.state.widths.insert("subject".into(), 600.0);
    let mut h = light(sample);
    h.set_size(vec2(360.0, 260.0));
    h.run();
    let [from, subject, date] = heads(&h);
    assert!(from.width() >= 79.0 && subject.width() >= 119.0);
    assert!((340.0..=361.0).contains(&date.right()), "{date:?}");
}

#[test]
fn a_slow_drag_of_a_column_edge_counts_while_the_window_changes() {
    let mut h = light(Sample::new(5));
    h.set_size(vec2(1200.0, 260.0));
    h.run();
    let before = heads(&h)[0].width();
    // egui has the edge halfway between the columns.
    let middle = |h: &Harness<'static, Sample>| {
        let [from, subject, _] = heads(h);
        f32::midpoint(from.right(), subject.left())
    };
    let edge = egui::pos2(middle(&h), 100.0);
    let press = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    h.hover_at(edge);
    h.run();
    let cursor = h.output().platform_output.cursor_icon;
    assert_eq!(cursor, egui::CursorIcon::ResizeColumn, "{:?}", heads(&h));
    h.event(press(edge, true));
    h.step();
    let mut at = edge;
    for step in 1..=250 {
        at.x = edge.x + 0.4 * step as f32;
        h.hover_at(at);
        if step == 125 {
            h.set_size(vec2(1150.0, 260.0));
        }
        h.step();
        let moved = middle(&h) - edge.x;
        // egui calls it a drag after six points.
        assert!((moved - 0.4 * step as f32).abs() < 8.0, "{step}: {moved}");
    }
    // The window changes in the frame of the release, too.
    h.set_size(vec2(1100.0, 260.0));
    h.event(press(at, false));
    h.run();
    let sent: Vec<f32> = h
        .state()
        .seen
        .iter()
        .filter_map(|event| match event {
            TableEvent::ColumnResized { column, width } if column == "from" => Some(*width),
            _ => None,
        })
        .collect();
    assert_eq!(sent.len(), 1, "{:?}", h.state().seen);
    assert!((sent[0] - before - 100.0).abs() < 8.0, "{before} {sent:?}");
    assert!((heads(&h)[0].width() - sent[0]).abs() < 8.0);
}

#[test]
fn an_empty_table_says_so() {
    let mut sample = Sample::new(5);
    sample.state.page = 9;
    let mut h = light(sample);
    h.run();
    assert!(row_labels(&h).is_empty());
    assert!(h.query_by_label("No rows").is_some());
}

#[test]
fn an_empty_table_omits_the_tail() {
    let ctx = egui::Context::default();
    let columns = columns();
    let state = Sample::new(5).state;
    let rows = TextRows {
        columns: vec!["from", "subject", "date"],
        rows: Vec::new(),
    };
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        DataTable::new("empty-tail", &columns, &state)
            .empty_text("Empty table message")
            .empty_tail("Empty tail message")
            .show(ui, &rows);
    });
    output.textures_delta.clear();
    let painted: Vec<_> = output
        .shapes
        .iter()
        .filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some(text.galley.job.text.as_str()),
            _ => None,
        })
        .collect();
    assert!(painted.contains(&"Empty table message"), "{painted:?}");
    assert!(!painted.contains(&"Empty tail message"), "{painted:?}");
}

#[path = "support/harness.rs"]
mod test_harness;
