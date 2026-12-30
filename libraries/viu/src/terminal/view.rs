// SPDX-License-Identifier: MIT OR Apache-2.0
//! Reusable terminal surface. Mix supplies session handles, focus requests,
//! appearance and shortcut bindings; native output stays in native storage.
use super::{
    config::Cursor, gpu::Pane, ime::Composition, input, model::MouseModifiers, raster::Raster,
    sessions::Sessions,
};
use crate::widgets::{Intent, Widget};
use egui::{Color32, PointerButton, Rect, Response, Sense, Ui};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Instant,
};
use toolkit::scrollbar;

/// The raw input hook runs before the addressed viewport's next pass.
#[derive(Clone, Default)]
struct PaneTargets {
    pass: u64,
    panes: Vec<(egui::Id, Rect, egui::LayerId)>,
}

fn targets_id(viewport: egui::ViewportId) -> egui::Id {
    egui::Id::unique(("terminal.panes", viewport))
}

pub(crate) fn pane_target(
    ctx: &egui::Context,
    viewport: egui::ViewportId,
    focus: Option<egui::Id>,
    pointer: Option<egui::Pos2>,
) -> bool {
    let Some(targets) = ctx.data(|d| d.get_temp::<PaneTargets>(targets_id(viewport))) else {
        return false;
    };
    targets.pass == ctx.cumulative_pass_nr_for(viewport)
        && targets.panes.iter().any(|(id, rect, layer)| {
            pointer.map_or(Some(*id) == focus, |pos| {
                rect.contains(pos) && ctx.layer_id_at(pos) == Some(*layer)
            })
        })
}

struct Surface {
    blink: super::blink::Blink,
    raster: Arc<Mutex<Raster>>,
    pane: Pane,
    look: (f32, f32, String, u16),
    focus: u64,
    preedit: String,
    grid_size: (u16, u16, u16, u16),
    search: Option<super::view_search::Search>,
    scroll: Option<ScrollBar>,
    scroll_grab: Option<f32>,
}

/// Terminal offsets count upwards from the live bottom; painter positions
/// count downwards from the oldest history. Use the app/scene token mapping.
struct ScrollBar {
    area: Rect,
    style: egui::style::ScrollStyle,
    history: usize,
    offset: usize,
    length: f32,
}

impl ScrollBar {
    fn new(
        area: Rect,
        (history, rows, offset): (usize, usize, usize),
        style: egui::style::ScrollStyle,
    ) -> Option<Self> {
        if history == 0 || area.height() <= 0.0 {
            return None;
        }
        let track = scrollbar::track(area, &style);
        let length = scrollbar::thumb_length(track, rows as f32 / (history + rows) as f32, &style);
        Some(Self {
            area,
            style,
            history,
            offset,
            length,
        })
    }

    fn track(&self) -> Rect {
        scrollbar::track(self.area, &self.style)
    }

    fn thumb(&self, hot: bool) -> Rect {
        scrollbar::thumb(
            self.track(),
            self.length,
            1.0 - self.offset as f32 / self.history as f32,
            scrollbar::thumb_width(&self.style, hot, false),
        )
    }

    fn move_to(&mut self, y: f32, grab: f32, terminal: &super::Terminal) {
        let travel = self.area.height() - self.length;
        if travel <= 0.0 {
            return;
        }
        let fraction = ((y - self.area.top() - grab * self.length) / travel).clamp(0.0, 1.0);
        let target = ((1.0 - fraction) * self.history as f32).round() as usize;
        terminal.scroll_view(super::model::ScrollRequest::Lines(
            target as i64 - terminal.display_offset() as i64,
        ));
        self.offset = terminal.display_offset();
    }

    fn event(
        &mut self,
        event: &egui::Event,
        grab: &mut Option<f32>,
        terminal: &super::Terminal,
    ) -> bool {
        match event {
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                ..
            } => {
                if *pressed && self.track().contains(*pos) {
                    let thumb = self.thumb(true);
                    *grab = Some(if thumb.contains(*pos) {
                        (pos.y - thumb.top()) / self.length
                    } else {
                        0.5
                    });
                } else if grab.is_none() {
                    return false;
                }
                self.move_to(pos.y, grab.unwrap(), terminal);
                if !pressed {
                    *grab = None;
                }
                true
            }
            egui::Event::PointerMoved(pos) if grab.is_some() => {
                self.move_to(pos.y, grab.unwrap(), terminal);
                true
            }
            _ => false,
        }
    }

    fn paint(&self, ui: &Ui, ink: Color32, active: bool) {
        let hot = ui.rect_contains_pointer(self.track());
        let painter = ui.painter().with_clip_rect(self.area);
        scrollbar::paint(
            &painter,
            &self.style,
            self.track(),
            self.thumb(hot || active),
            ink,
            (hot, active),
        );
    }
}

fn scroll_grid_area(mut area: Rect, history: usize, tokens: &design::ResolvedStyle) -> Rect {
    if history > 0 {
        let gutter = toolkit::style::scroll_style(tokens).allocated_width();
        area.max.x = (area.max.x - gutter).max(area.min.x);
    }
    area
}

// Gold's pane arithmetic: fit in physical pixels, retain a legal minimum
// grid even for tiny panes, and respect the common GPU texture ceiling.
fn grid_geometry(
    area: Rect,
    cell: (u32, u32),
    scale: f32,
    border: f32,
    padding: f32,
) -> ((u16, u16), Rect, f32) {
    let border = (border * scale).round().max(1.0) / scale;
    let inset = design::text_pane::snap(padding, scale);
    let fit = |logical: f32, cell: u32, minimum: u32, maximum: u32| {
        ((((logical - 2.0 * inset).max(0.0) * scale + 0.01) / cell.max(1) as f32) as u32)
            .clamp(minimum, maximum.min(4096 / cell.max(1)).max(minimum)) as u16
    };
    let size = (
        fit(area.width(), cell.0, 2, 240),
        fit(area.height(), cell.1, 1, 100),
    );
    let grid = Rect::from_min_size(
        egui::pos2(
            design::text_pane::snap(area.min.x + inset, scale),
            design::text_pane::snap(area.min.y + inset, scale),
        ),
        egui::vec2(
            size.0 as f32 * cell.0 as f32 / scale,
            size.1 as f32 * cell.1 as f32 / scale,
        ),
    );
    (size, grid, border)
}

fn shortcut(
    p: &Value,
    key: egui::Key,
    modifiers: egui::Modifiers,
    alternate: bool,
) -> Option<&Value> {
    p["shortcuts"].as_array()?.iter().find(|s| {
        s["key"].as_str() == Some(key.name())
            && (s["ctrl"] == true) == modifiers.ctrl
            && (s["shift"] == true) == modifiers.shift
            && (s["alt"] == true) == modifiers.alt
            && !(s["normal_screen_only"] == true && alternate)
    })
}

pub fn validate(value: &Value) -> Result<(), String> {
    fn node(value: &Value, depth: usize, handles: &mut std::collections::BTreeSet<String>) -> bool {
        if depth >= 64 || handles.len() >= 256 {
            return false;
        }
        if let Some(handle) = value.as_str() {
            return !handle.is_empty() && handle.len() <= 128 && handles.insert(handle.into());
        }
        value.is_object()
            && matches!(value["dir"].as_str(), Some("h" | "v"))
            && value["ratio"]
                .as_f64()
                .is_some_and(|r| r.is_finite() && (0.0..=1.0).contains(&r))
            && node(&value["first"], depth + 1, handles)
            && node(&value["second"], depth + 1, handles)
    }
    if node(value, 0, &mut Default::default()) {
        Ok(())
    } else {
        Err("terminal layout requires bounded distinct session handles and h/v splits".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scroll_fixture(alternate: bool) -> super::super::Terminal {
        let mut bytes = b"line\r\n".repeat(100);
        if alternate {
            bytes.extend_from_slice(b"\x1b[?1049h");
        }
        super::super::Terminal::from_test_vt(80, 24, &bytes)
    }

    #[test]
    fn scrollbar_is_absent_without_history_and_on_the_alternate_screen() {
        let style = egui::style::ScrollStyle::solid();
        let area = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 240.0));
        for terminal in [
            super::super::Terminal::from_test_vt(80, 24, b"prompt"),
            scroll_fixture(true),
        ] {
            assert!(ScrollBar::new(area, terminal.scroll_metrics(), style).is_none());
        }
        assert!(ScrollBar::new(area, scroll_fixture(false).scroll_metrics(), style).is_some());
    }

    #[test]
    fn knob_covers_the_screen_share_and_tracks_top_middle_and_live_bottom() {
        let terminal = scroll_fixture(false);
        let area = Rect::from_min_size(egui::pos2(20.0, 30.0), egui::vec2(800.0, 400.0));
        let style = egui::style::ScrollStyle::solid();
        let (history, rows, _) = terminal.scroll_metrics();
        for offset in [history, history / 2, 0] {
            terminal.scroll_view(super::super::model::ScrollRequest::Lines(
                offset as i64 - terminal.display_offset() as i64,
            ));
            let bar = ScrollBar::new(area, terminal.scroll_metrics(), style).unwrap();
            let knob = bar.thumb(false);
            assert!(
                (knob.height() - area.height() * rows as f32 / (history + rows) as f32).abs()
                    < 0.001
            );
            let fraction = (knob.top() - area.top()) / (area.height() - knob.height());
            assert!((fraction - (1.0 - offset as f32 / history as f32)).abs() < 0.001);
        }
    }

    #[test]
    fn knob_drag_and_track_click_move_the_existing_scrollback_offset() {
        let terminal = scroll_fixture(false);
        let area = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 400.0));
        let mut bar = ScrollBar::new(
            area,
            terminal.scroll_metrics(),
            egui::style::ScrollStyle::solid(),
        )
        .unwrap();
        let mut grab = None;
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        assert!(bar.event(
            &button(bar.thumb(true).center(), true),
            &mut grab,
            &terminal
        ));
        assert_eq!(
            terminal.display_offset(),
            0,
            "pressing the knob must not jump"
        );
        let middle = egui::pos2(bar.track().center().x, area.center().y);
        assert!(bar.event(&egui::Event::PointerMoved(middle), &mut grab, &terminal));
        assert!(terminal.display_offset().abs_diff(bar.history / 2) <= 1);
        let top = egui::pos2(middle.x, area.top());
        assert!(bar.event(&button(top, false), &mut grab, &terminal));
        assert_eq!(terminal.display_offset(), bar.history);
        assert!(grab.is_none());
        let bottom = egui::pos2(middle.x, area.bottom() - 1.0);
        assert!(bar.event(&button(bottom, true), &mut grab, &terminal));
        assert!(bar.event(&button(bottom, false), &mut grab, &terminal));
        assert_eq!(terminal.display_offset(), 0);
    }

    #[test]
    fn drawn_bar_drag_stays_out_of_selection_and_program_mouse_input() {
        let sessions = Sessions::fixture();
        let mut bytes = b"line\r\n".repeat(100);
        bytes.extend_from_slice(b"\x1b[?1003h\x1b[?1006h");
        sessions.fixture_pane("vt-1", &bytes);
        let receiver = sessions
            .get("vt-1")
            .unwrap()
            .lock()
            .unwrap()
            .listener
            .test_input_receiver();
        let ctx = egui::Context::default();
        crate::appearance::install(&ctx);
        crate::fonts::install(&ctx, 400, 600);
        let mut views = Views::default();
        let widget = Widget::new("term", "terminal", "Term", json!("vt-1"));
        let frame = |views: &mut Views, events| {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 400.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    views.draw(ui, &widget, &json!("vt-1"), &sessions, &mut Vec::new());
                },
            )
            .drop_without_applying_deltas();
        };
        frame(&mut views, vec![]);
        frame(&mut views, vec![]);
        let bar = views.surfaces["vt-1"].scroll.as_ref().unwrap();
        let start = bar.thumb(true).center();
        let end = egui::pos2(start.x, bar.area.top());
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(
            &mut views,
            vec![
                button(start, true),
                egui::Event::PointerMoved(end),
                button(end, false),
            ],
        );
        let owner = sessions.get("vt-1").unwrap();
        let terminal = owner.lock().unwrap();
        let (history, _, offset) = terminal.scroll_metrics();
        assert_eq!(offset, history);
        assert!(terminal.selection_text().is_none());
        assert!(super::pointer_order_tests::read(&receiver).is_empty());
        assert!(views.surfaces["vt-1"].scroll_grab.is_none());
        drop(terminal);
        // A wheel event in the following frame has no new pointer move.
        // Shift retains the existing local-scroll override of mouse reporting.
        frame(
            &mut views,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: egui::vec2(0.0, -1.0),
                modifiers: egui::Modifiers::SHIFT,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
            }],
        );
        assert!(owner.lock().unwrap().display_offset() < history);
        assert!(super::pointer_order_tests::read(&receiver).is_empty());
    }

    #[test]
    fn either_scrollbar_mode_reserves_the_same_gutter_only_with_history() {
        let area = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 400.0));
        let mut tokens = toolkit::Theme::for_context(Default::default()).style();
        tokens.scroll_width_hot = 10.0;
        for solid in [true, false] {
            tokens.scroll_bars = if solid {
                design::family::style::ScrollBars::Solid
            } else {
                design::family::style::ScrollBars::Thin
            };
            for history in [0, 100] {
                let fitted = scroll_grid_area(area, history, &tokens);
                let expected = if history > 0 { 790.0 } else { 800.0 };
                assert_eq!(fitted.width(), expected);
                assert_eq!(
                    grid_geometry(fitted, (10, 10), 1.0, 1.0, 0.0).0.0,
                    (expected / 10.0) as u16
                );
            }
        }
    }

    #[test]
    fn terminal_bar_preserves_the_shared_scroll_look_for_each_colour_and_mode() {
        for scheme in [
            design::Scheme::Mono,
            design::Scheme::Ocean,
            design::Scheme::Forest,
            design::Scheme::Sunset,
            design::Scheme::Crimson,
            design::Scheme::Stone,
        ] {
            for mode in [design::Mode::Light, design::Mode::Dark] {
                let theme = toolkit::Theme::for_context(design::DesignContext {
                    scheme,
                    mode,
                    ..Default::default()
                });
                let tokens = theme.style();
                let style = toolkit::style::scroll_style(&tokens);
                let area = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 400.0));
                let bar = ScrollBar::new(area, (100, 24, 0), style).unwrap();
                assert_eq!(bar.track().width(), style.bar_width);
                assert_eq!(bar.thumb(false).width(), style.floating_width);
                assert_eq!(bar.thumb(true).width(), style.bar_width);
                let ink =
                    toolkit::style::colour(toolkit::style::roles(&theme).colour("ink").unwrap());
                for (hot, active, handle, track) in [
                    (
                        false,
                        false,
                        tokens.scroll_handle_alpha_rest,
                        tokens.scroll_track_alpha_rest,
                    ),
                    (
                        true,
                        false,
                        tokens.scroll_handle_alpha_hot,
                        tokens.scroll_track_alpha_hot,
                    ),
                    (
                        false,
                        true,
                        tokens.scroll_handle_alpha_active,
                        tokens.scroll_track_alpha_active,
                    ),
                ] {
                    let ctx = egui::Context::default();
                    let output = ctx.run_ui(
                        egui::RawInput {
                            events: if hot {
                                vec![egui::Event::PointerMoved(bar.track().center())]
                            } else {
                                vec![]
                            },
                            ..Default::default()
                        },
                        |ui| bar.paint(ui, ink, active),
                    );
                    let fills: Vec<_> = output
                        .shapes
                        .iter()
                        .filter_map(|s| {
                            if let egui::Shape::Rect(r) = &s.shape {
                                Some(r.fill)
                            } else {
                                None
                            }
                        })
                        .collect();
                    assert!(
                        fills.ends_with(&[
                            ink.gamma_multiply(track as f32),
                            ink.gamma_multiply(handle as f32)
                        ]),
                        "{scheme:?} {mode:?} {hot} {active}: {fills:?}"
                    );
                    output.drop_without_applying_deltas();
                }
            }
        }
    }

    #[test]
    fn drawn_terminal_follows_the_intended_editor_tint_and_light_override() {
        for scheme in design::Scheme::ALL {
            for mode in [design::Mode::Light, design::Mode::Dark] {
                let theme = toolkit::Theme::for_context(design::DesignContext {
                    scheme,
                    mode,
                    ..Default::default()
                });
                let ctx = egui::Context::default();
                crate::appearance::install_theme(&ctx, &theme).unwrap();
                crate::fonts::install(&ctx, 400, 600);
                let sessions = Sessions::fixture();
                let mut views = Views::default();
                let mut widget = Widget::new("term", "terminal", "Term", json!("vt-1"));
                for light in [false, true] {
                    widget.properties = json!({"light":light});
                    ctx.run_ui(Default::default(), |ui| {
                        let body = crate::editor::native_palette(ui, &widget);
                        let rgb = |c: Color32| [c.r(), c.g(), c.b()];
                        views.draw(ui, &widget, &json!("vt-1"), &sessions, &mut Vec::new());
                        let grid = sessions
                            .get("vt-1")
                            .unwrap()
                            .lock()
                            .unwrap()
                            .grid_snapshot();
                        let expected = editor::Palette::from_theme(if light {
                            toolkit::content::light_theme()
                        } else {
                            &theme
                        });
                        assert_eq!(grid.screen.cells[0].bg, rgb(expected.background));
                        assert!(editor::palette::contrast(body.text, body.background) >= 4.5);
                        assert_ne!(body.background, Color32::WHITE);
                        assert_ne!(body.selection, body.background);
                        assert_ne!(body.current_line, body.background);
                        // Selection swaps the AA default pair. Search supplies
                        // its own foreground/background instead of inheriting ink.
                        let search = super::super::view_search::colors(ui.ctx());
                        let colour = |rgb: [u8; 3]| Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
                        assert!(
                            editor::palette::contrast(
                                colour(search.foreground),
                                colour(search.background)
                            ) >= 4.5
                        );
                        assert_ne!(colour(search.background), body.background);
                    })
                    .drop_without_applying_deltas();
                }
            }
        }
    }

    #[test]
    fn find_bar_submit_keeps_focus_and_never_reaches_pty() {
        for opt_in in [false, true] {
            for (shift, released, first_frame) in [
                (false, false, false),
                (true, false, false),
                (true, true, false),
                (false, false, true),
                (true, false, true),
            ] {
                if first_frame && !opt_in {
                    continue;
                }
                let sessions = Sessions::fixture();
                let receiver = sessions
                    .get("vt-1")
                    .unwrap()
                    .lock()
                    .unwrap()
                    .listener
                    .test_input_receiver();
                let ctx = egui::Context::default();
                crate::appearance::install(&ctx);
                crate::fonts::install(&ctx, 400, 600);
                let mut views = Views::default();
                let mut widget = Widget::new("vt", "terminal", "Terminal", json!("vt-1"));
                let mut bar = json!({"pattern":"needle","replacement":"","replace":false,"regex":false,"case":true,"instance":1});
                if opt_in {
                    bar["submit_modifiers"] = json!(true);
                }
                let key = |pressed, modifiers| egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers,
                };
                let mut frame = |open: bool,
                                 serial: u64,
                                 input_events: Vec<egui::Event>,
                                 modifiers: egui::Modifiers| {
                    let mut events = Vec::new();
                    let mut input_events = input_events;
                    input_events.insert(0, egui::Event::ModifiersChanged(modifiers));
                    widget.properties = json!({"focus_serial":serial});
                    ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(
                                egui::Pos2::ZERO,
                                egui::vec2(900.0, 560.0),
                            )),
                            events: input_events,
                            ..Default::default()
                        },
                        |ui| {
                            if open {
                                crate::editor_controls::draw(
                                    ui,
                                    "find",
                                    "search-bar",
                                    &bar,
                                    &mut events,
                                );
                            }
                            views.draw(ui, &widget, &json!("vt-1"), &sessions, &mut events);
                        },
                    )
                    .drop_without_applying_deltas();
                    events
                };
                for _ in 0..2 {
                    frame(false, 1, vec![], egui::Modifiers::NONE);
                }
                let previous_field = if first_frame {
                    None
                } else {
                    for _ in 0..2 {
                        frame(true, 1, vec![], egui::Modifiers::NONE);
                    }
                    ctx.memory(|m| m.focused())
                };
                let modifiers = egui::Modifiers {
                    shift,
                    ..egui::Modifiers::NONE
                };
                let mut input = vec![key(true, modifiers)];
                if released {
                    input.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
                }
                let events = frame(true, 1, input, modifiers);
                let field = ctx.memory(|m| m.focused());
                if let Some(previous) = previous_field
                    && opt_in
                {
                    assert_eq!(field, Some(previous));
                }
                let actions: Vec<_> = events.iter().filter(|e| e.id == "find").collect();
                assert_eq!(actions.len(), 1, "{events:?}");
                assert_eq!(actions[0].action, if opt_in { "submit" } else { "next" });
                if opt_in {
                    assert_eq!(actions[0].value, json!({"shift":shift}));
                    assert!(
                        field.is_some(),
                        "first-frame submission must retain the find field focus"
                    );
                    let control = Widget::new("find", "search-bar", "Find", bar.clone());
                    assert!(control.actions().contains(&"submit"));
                    assert!(control.validate_action("submit", &actions[0].value).is_ok());
                    assert!(
                        control
                            .admit(&json!({}), "submit", &actions[0].value)
                            .is_ok()
                    );
                } else {
                    let control = Widget::new("find", "search-bar", "Find", bar.clone());
                    assert!(!control.actions().contains(&"submit"));
                    assert!(
                        control
                            .validate_action("submit", &json!({"shift":shift}))
                            .is_err()
                    );
                }
                assert!(
                    super::pointer_order_tests::read(&receiver).is_empty(),
                    "find submission reached the PTY input queue"
                );
                if opt_in {
                    let events = frame(
                        true,
                        1,
                        vec![
                            key(true, egui::Modifiers::SHIFT),
                            key(false, egui::Modifiers::SHIFT),
                            key(true, egui::Modifiers::NONE),
                        ],
                        egui::Modifiers::NONE,
                    );
                    let submits: Vec<_> = events
                        .iter()
                        .filter(|e| e.id == "find" && e.action == "submit")
                        .collect();
                    assert_eq!(submits.len(), 1);
                    assert_eq!(submits[0].value, json!({"shift":true}));
                    assert_eq!(
                        ctx.input(|i| i
                            .events
                            .iter()
                            .filter(|e| matches!(
                                e,
                                egui::Event::Key {
                                    key: egui::Key::Enter,
                                    ..
                                }
                            ))
                            .count()),
                        2,
                        "unrelated Enter events must survive"
                    );
                    assert_eq!(ctx.memory(|m| m.focused()), field);
                    assert!(super::pointer_order_tests::read(&receiver).is_empty());
                }
                frame(
                    false,
                    2,
                    vec![key(false, egui::Modifiers::NONE)],
                    egui::Modifiers::NONE,
                );
                frame(false, 2, vec![], egui::Modifiers::NONE);
                frame(
                    false,
                    2,
                    vec![key(true, egui::Modifiers::NONE)],
                    egui::Modifiers::NONE,
                );
                assert_eq!(
                    super::pointer_order_tests::read(&receiver),
                    b"\r",
                    "closed find bar must leave Enter with the shell"
                );
            }
        }
    }

    #[test]
    fn authored_search_reports_from_the_drawn_owner_and_clears_on_removal() {
        let sessions = Sessions::fixture();
        sessions.fixture_pane("vt-2", b"sibling");
        let owner = sessions.get("vt-1").unwrap();
        let mut views = Views::default();
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx, 400, 600);
        let mut widget = Widget::new("vt", "terminal", "Terminal", json!("vt-1"));
        widget.properties = json!({"search":{"handle":"vt-1","query":"native","request":1}});
        let mut events = Vec::new();
        let mut draw = |widget: &Widget, value: &Value, events: &mut Vec<Intent>| {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 560.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    views.draw(ui, widget, value, &sessions, events);
                },
            )
            .drop_without_applying_deltas();
        };
        draw(&widget, &json!("vt-1"), &mut events);
        assert_eq!(events.iter().filter(|e| e.action == "search").count(), 1);
        let found = events.iter().find(|e| e.action == "search").unwrap();
        assert_eq!(found.id, "vt");
        assert_eq!(found.value["handle"], "vt-1");
        assert_eq!(found.value["matched"]["start"]["col"], 0);
        assert_eq!(found.value["matched"]["end"]["col"], 5);
        events.clear();
        draw(&widget, &json!("vt-1"), &mut events);
        assert!(!events.iter().any(|e| e.action == "search"));
        draw(&widget, &json!("vt-2"), &mut events);
        assert!(!events.iter().any(|e| e.action == "search"));
        assert!(
            sessions
                .get("vt-2")
                .unwrap()
                .lock()
                .unwrap()
                .selection_text()
                .is_none()
        );
        widget.properties["search"] = Value::Null;
        draw(&widget, &json!("vt-1"), &mut events);
        assert!(views.surfaces["vt-1"].search.is_none());
        assert!(Arc::ptr_eq(&owner, &sessions.get("vt-1").unwrap()));
        assert!(owner.lock().unwrap().selection_text().is_none());
        sessions.call("close", "vt-1", json!({})).unwrap();
        let mut widget = Widget::new("vt", "terminal", "Terminal", json!("vt-2"));
        widget.properties = json!({"search":{"handle":"vt-1","query":"sibling","request":2}});
        ctx.run_ui(Default::default(), |ui| {
            views.draw(ui, &widget, &json!("vt-2"), &sessions, &mut events);
        })
        .drop_without_applying_deltas();
        assert!(!views.surfaces.contains_key("vt-1"));
        assert!(!events.iter().any(|e| e.action == "search"));
    }

    #[test]
    fn alternate_screen_keeps_scroll_keys_but_not_other_commands() {
        let shift = egui::Modifiers {
            shift: true,
            ..egui::Modifiers::NONE
        };
        let properties = json!({"shortcuts":[
            {"key":"PageUp","shift":true,"command":"history","normal_screen_only":true},
            {"key":"T","shift":true,"command":"open"}
        ]});
        assert!(shortcut(&properties, egui::Key::PageUp, shift, false).is_some());
        assert!(shortcut(&properties, egui::Key::PageUp, shift, true).is_none());
        assert_eq!(
            shortcut(&properties, egui::Key::T, shift, true).unwrap()["command"],
            "open"
        );
        assert_eq!(
            input::keys_for(egui::Key::PageUp, shift)
                .into_iter()
                .flat_map(super::super::model::encode)
                .collect::<Vec<_>>(),
            vec![27, b'[', b'5', b'~']
        );
    }

    #[test]
    fn held_commands_are_consumed_and_only_authored_repeats_run() {
        let sessions = Sessions::fixture();
        let mut views = Views::default();
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx, 400, 600);
        let mut widget = Widget::new("vt", "terminal", "Terminal", json!("vt-1"));
        for (repeat, allowed, expected) in [(false, false, 1), (true, false, 0), (true, true, 1)] {
            widget.properties = json!({"focus_serial":1,"shortcuts":[{"key":"T","ctrl":true,"command":"open","repeat":allowed}]});
            let mut events = Vec::new();
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 560.0),
                    )),
                    events: vec![egui::Event::Key {
                        key: egui::Key::T,
                        physical_key: None,
                        pressed: true,
                        repeat,
                        modifiers: egui::Modifiers {
                            ctrl: true,
                            ..egui::Modifiers::NONE
                        },
                    }],
                    ..Default::default()
                },
                |ui| {
                    views.draw(ui, &widget, &json!("vt-1"), &sessions, &mut events);
                },
            )
            .drop_without_applying_deltas();
            assert_eq!(
                events.iter().filter(|e| e.action == "command").count(),
                expected
            );
            assert!(!events.iter().any(|e| e.action == "error"));
        }
    }

    #[test]
    fn tab_stays_in_terminal_with_another_focusable_control() {
        let sessions = Sessions::fixture();
        let mut views = Views::default();
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx, 400, 600);
        let mut widget = Widget::new("vt", "terminal", "Terminal", json!("vt-1"));
        widget.properties = json!({"focus_serial":1,"shortcuts":[{"key":"Tab","command":"next"}]});
        // egui's filter requires had_focus_last_frame as well as has_focus.
        // Establish focus, install the filter, then deliver the real Tab.
        for pressed in [false, false, true] {
            let mut events = Vec::new();
            let input = if pressed {
                vec![egui::Event::Key {
                    key: egui::Key::Tab,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }]
            } else {
                vec![]
            };
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 560.0),
                    )),
                    events: input,
                    ..Default::default()
                },
                |ui| {
                    views.draw(ui, &widget, &json!("vt-1"), &sessions, &mut events);
                    let _ = ui.button("Other focus target");
                },
            )
            .drop_without_applying_deltas();
            if pressed {
                assert!(
                    events
                        .iter()
                        .any(|e| e.action == "command" && e.value == "next")
                );
            }
        }
    }

    #[test]
    fn control_wheel_reaches_authored_commands_instead_of_scrollback() {
        let sessions = Sessions::fixture();
        let mut views = Views::default();
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx, 400, 600);
        let mut widget = Widget::new("vt", "terminal", "Terminal", json!("vt-1"));
        widget.properties =
            json!({"focus_serial":1,"wheel_zoom":{"increase":"larger","decrease":"smaller"}});
        for wheel in [false, true] {
            let mut events = Vec::new();
            let mut input = vec![egui::Event::PointerMoved(egui::pos2(100.0, 100.0))];
            if wheel {
                input.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: egui::vec2(0.0, 2.0),
                    modifiers: egui::Modifiers {
                        ctrl: true,
                        ..egui::Modifiers::NONE
                    },
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                });
            }
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 560.0),
                    )),
                    events: input,
                    ..Default::default()
                },
                |ui| {
                    views.draw(ui, &widget, &json!("vt-1"), &sessions, &mut events);
                },
            )
            .drop_without_applying_deltas();
            if wheel {
                assert_eq!(
                    events
                        .iter()
                        .filter(|e| e.action == "command" && e.value == "larger")
                        .count(),
                    2
                );
            }
        }
    }

    #[test]
    fn pane_geometry_matches_gold_at_fractional_scales_and_texture_limits() {
        let area = |w, h| Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
        for (w, h, cell, scale, expected) in [
            (816.0, 496.0, (8, 16), 1.0, (100, 30)),
            (815.0, 495.0, (8, 16), 1.0, (99, 29)),
            (400.0, 200.0, (20, 40), 2.5, (48, 11)),
            (3.0, 3.0, (8, 16), 1.0, (2, 1)),
            (9000.0, 9000.0, (40, 80), 1.0, (102, 51)),
        ] {
            assert_eq!(grid_geometry(area(w, h), cell, scale, 1.0, 8.0).0, expected);
        }
        for scale in [1.0, 1.25, 1.5, 2.5] {
            for width in 1..=4 {
                for padding in [0, 1, 4, 8, 16] {
                    let (_, rect, border) = grid_geometry(
                        area(832.0, 512.0),
                        (19, 40),
                        scale,
                        width as f32,
                        padding as f32,
                    );
                    assert!((rect.min.x * scale).fract().abs() < 0.001);
                    assert_eq!(rect.min.x, design::text_pane::snap(padding as f32, scale));
                    assert!(border * scale >= 1.0);
                }
            }
        }
    }

    #[test]
    fn pane_readbacks_are_widget_local_while_pointer_areas_stay_in_the_window() {
        let sessions = Sessions::fixture();
        for handle in ["vt-2", "vt-3", "vt-4"] {
            sessions.fixture_pane(handle, b"pane geometry");
        }
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx, 400, 600);
        let mut views = Views::default();
        let widget = Widget::new("split", "terminal", "Terminal", json!(null));
        let sibling = Widget::new("sibling", "terminal", "Terminal", json!(null));
        let layout = json!({"dir":"v","ratio":0.5,"first":"vt-1",
            "second":{"dir":"h","ratio":0.5,"first":"vt-2","second":"vt-3"}});
        let expected = [
            ("vt-1", [0.0, 0.0, 300.0, 400.0]),
            ("vt-2", [300.0, 0.0, 300.0, 200.0]),
            ("vt-3", [300.0, 200.0, 300.0, 200.0]),
        ];
        for origin in [egui::pos2(32.0, 70.0), egui::pos2(45.0, 110.0)] {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1000.0, 700.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    let mut child = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(Rect::from_min_size(origin, egui::vec2(600.0, 400.0)))
                            .layout(egui::Layout::top_down(egui::Align::Min)),
                    );
                    views.draw(&mut child, &widget, &layout, &sessions, &mut Vec::new());
                    for (placement, (handle, rect)) in views.placements.iter().zip(expected) {
                        assert_eq!(placement.handle, handle);
                        assert_eq!(placement.area.min, origin + egui::vec2(rect[0], rect[1]));
                        assert_eq!(placement.area.size(), egui::vec2(rect[2], rect[3]));
                    }
                    let mut other = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(Rect::from_min_size(
                                egui::pos2(740.0, 65.0),
                                egui::vec2(120.0, 100.0),
                            ))
                            .layout(egui::Layout::top_down(egui::Align::Min)),
                    );
                    views.draw(
                        &mut other,
                        &sibling,
                        &json!("vt-4"),
                        &sessions,
                        &mut Vec::new(),
                    );
                    assert_eq!(views.placements[0].area.min, egui::pos2(740.0, 65.0));
                },
            )
            .drop_without_applying_deltas();
            for (handle, rect) in expected
                .into_iter()
                .chain([("vt-4", [0.0, 0.0, 120.0, 100.0])])
            {
                let state = sessions.call("state", handle, json!({})).unwrap();
                assert_eq!(
                    state["geometry"],
                    json!({"x":rect[0],"y":rect[1],"w":rect[2],"h":rect[3]})
                );
                let window_origin = if handle == "vt-4" {
                    egui::pos2(740.0, 65.0)
                } else {
                    origin
                };
                assert_eq!(
                    state["window_geometry"],
                    json!({"x":window_origin.x+rect[0],"y":window_origin.y+rect[1],"w":rect[2],"h":rect[3]})
                );
            }
        }
    }

    #[test]
    fn malformed_and_aliased_layouts_are_refused() {
        assert!(validate(&json!({"dir":"v","ratio":0.5,"first":"vt-1","second":"vt-2"})).is_ok());
        for value in [
            json!({"dir":"v","ratio":0.5,"first":"vt-1","second":"vt-1"}),
            json!({"dir":"x","ratio":0.5,"first":"vt-1","second":"vt-2"}),
            json!({"dir":"h","ratio":2,"first":"vt-1","second":"vt-2"}),
        ] {
            assert!(validate(&value).is_err());
        }
    }

    #[test]
    fn live_font_change_keeps_session_and_idle_draw_does_not_resize_again() {
        let sessions = Sessions::fixture();
        let owner = sessions.get("vt-1").unwrap();
        let mut views = Views::default();
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx, 400, 600);
        let mut widget = Widget::new("vt", "terminal", "Terminal", json!("vt-1"));
        let mut previous_height = None;
        for (size, text_scale) in [
            (14.667, 1.0),
            (14.667, 1.0),
            (18.0, 1.0),
            (18.0, 1.5),
            (18.0, 1.5),
        ] {
            widget.properties = json!({"font_size":size,"text_scale":text_scale});
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 560.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    views.draw(ui, &widget, &json!("vt-1"), &sessions, &mut Vec::new());
                },
            );
            output.textures_delta.clear();
            assert!(Arc::ptr_eq(&owner, &sessions.get("vt-1").unwrap()));
            let observed = sessions.call("state", "vt-1", json!({})).unwrap();
            assert_eq!(observed["font_px"], json!(size as f32));
            assert_eq!(observed["scale"], json!(1.0));
            let cell_height = observed["cell"][1].as_f64().unwrap();
            assert!(cell_height > 0.0);
            if let Some(previous) = previous_height {
                assert!(cell_height >= previous);
            }
            previous_height = Some(cell_height);
            let t = owner.lock().unwrap();
            assert!(t.snapshot().contains("native fixture"));
            let diagnostic = t.snapshot();
            assert!(
                diagnostic.contains("VT_notification_to_GPU_snapshot:"),
                "{diagnostic}"
            );
            assert!(
                diagnostic.contains("gpu_prepare_cpu_side:n=0"),
                "unrendered egui fixture must not invent prepare samples: {diagnostic}"
            );
            assert!(
                t.stats.lock().unwrap().frames > 0,
                "live widget records GPU handoffs"
            );
            assert!(t.grid_snapshot().dirty_rows.iter().all(|dirty| !dirty));
        }
    }

    #[test]
    fn platform_clipboard_events_reach_mix_once_and_keep_the_pane_owner() {
        let sessions = Sessions::fixture();
        let mut views = Views::default();
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx, 400, 600);
        let mut widget = Widget::new("vt", "terminal", "Terminal", json!("vt-1"));
        widget.properties = json!({"focus_serial":1});
        let shifted = egui::Modifiers {
            ctrl: true,
            shift: true,
            ..egui::Modifiers::NONE
        };
        for (mut input_events, modifiers, expected) in [
            (vec![], shifted, 0),
            (vec![egui::Event::Copy, egui::Event::Copy], shifted, 1),
            (
                vec![
                    egui::Event::Key {
                        key: egui::Key::C,
                        physical_key: None,
                        pressed: false,
                        repeat: false,
                        modifiers: shifted,
                    },
                    egui::Event::Copy,
                ],
                shifted,
                1,
            ),
            (vec![egui::Event::Paste("wide: 中".into())], shifted, 1),
            (
                vec![egui::Event::Copy],
                egui::Modifiers {
                    ctrl: true,
                    ..egui::Modifiers::NONE
                },
                0,
            ),
            (
                vec![
                    egui::Event::Copy,
                    egui::Event::ModifiersChanged(egui::Modifiers::NONE),
                ],
                shifted,
                1,
            ),
        ] {
            let mut events = Vec::new();
            input_events.insert(0, egui::Event::ModifiersChanged(modifiers));
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 560.0),
                    )),
                    events: input_events,
                    ..Default::default()
                },
                |ui| {
                    views.draw(ui, &widget, &json!("vt-1"), &sessions, &mut events);
                },
            )
            .drop_without_applying_deltas();
            let clipboard = events
                .iter()
                .filter(|event| event.action == "clipboard")
                .collect::<Vec<_>>();
            assert_eq!(clipboard.len(), expected);
            for event in clipboard {
                assert_eq!(event.value["handle"], "vt-1");
            }
        }
    }
}

#[cfg(test)]
mod pointer_order_tests {
    use super::*;
    use rio_vt::{corcovado::channel, event::Msg};
    pub(super) fn read(receiver: &channel::Receiver<Msg>) -> Vec<u8> {
        let mut out = Vec::new();
        while let Ok(message) = receiver.try_recv() {
            if let Msg::Input(bytes) = message {
                out.extend_from_slice(&bytes);
            }
        }
        out
    }
    fn ordered_input(click_second: bool) {
        let sessions = Sessions::fixture();
        sessions.fixture_pane("vt-2", b"second");
        let first = sessions
            .get("vt-1")
            .unwrap()
            .lock()
            .unwrap()
            .listener
            .test_input_receiver();
        let second = sessions
            .get("vt-2")
            .unwrap()
            .lock()
            .unwrap()
            .listener
            .test_input_receiver();
        let mut views = Views::default();
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx, 400, 600);
        let tree = json!({"dir":"v","ratio":0.5,"first":"vt-1","second":"vt-2"});
        let mut widget = Widget::new("vt", "terminal", "Terminal", tree.clone());
        widget.properties = json!({"focus_serial":1,"focused_handle":"vt-1"});
        for _ in 0..2 {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 560.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    views.draw(ui, &widget, &tree, &sessions, &mut Vec::new());
                },
            )
            .drop_without_applying_deltas();
        }
        assert_eq!(views.focused.as_deref(), Some("vt-1"));
        let pos = views
            .placements
            .iter()
            .find(|p| p.handle == "vt-2")
            .unwrap()
            .grid
            .center();
        let pos = if click_second {
            pos
        } else {
            egui::pos2(-20.0, -20.0)
        };
        let mut intents = Vec::new();
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 560.0),
                )),
                events: vec![
                    egui::Event::Text("before".into()),
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: Default::default(),
                    },
                    egui::Event::Text("after".into()),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: Default::default(),
                    },
                ],
                ..Default::default()
            },
            |ui| {
                views.draw(ui, &widget, &tree, &sessions, &mut intents);
            },
        )
        .drop_without_applying_deltas();
        assert_eq!(read(&first), b"before");
        assert_eq!(
            read(&second),
            if click_second {
                b"after".as_slice()
            } else {
                b""
            }
        );
        assert_eq!(
            views.focused.as_deref(),
            if click_second { Some("vt-2") } else { None }
        );
        assert_eq!(
            intents
                .iter()
                .any(|intent| intent.action == "focus" && intent.value == "vt-2"),
            click_second
        );
    }
    #[test]
    fn typing_before_and_after_a_same_frame_click_reaches_the_correct_pane() {
        ordered_input(true);
    }
    #[test]
    fn outside_click_preserves_preceding_text_then_surrenders_terminal_focus() {
        ordered_input(false);
    }

    struct FocusFixture {
        intents: Vec<Intent>,
        ctx: egui::Context,
        views: Views,
        sessions: Sessions,
        widget: Widget,
        receiver: channel::Receiver<Msg>,
        query: String,
        popup: Option<String>,
    }

    impl FocusFixture {
        fn new() -> Self {
            let sessions = Sessions::fixture();
            let receiver = sessions
                .get("vt-1")
                .unwrap()
                .lock()
                .unwrap()
                .listener
                .test_input_receiver();
            let ctx = egui::Context::default();
            crate::fonts::install(&ctx, 400, 600);
            let mut widget = Widget::new("vt", "terminal", "Terminal", json!("vt-1"));
            widget.properties = json!({"focus_serial":1,"focused_handle":"vt-1"});
            Self {
                intents: Vec::new(),
                ctx,
                views: Views::default(),
                sessions,
                widget,
                receiver,
                query: String::new(),
                popup: None,
            }
        }

        fn frame(&mut self, focused: bool, events: Vec<egui::Event>) -> Rect {
            let mut strip = Rect::NOTHING;
            self.ctx
                .run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(900.0, 560.0),
                        )),
                        focused,
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        strip = ui
                            .allocate_exact_size(
                                egui::vec2(ui.available_width(), 24.0),
                                Sense::hover(),
                            )
                            .0;
                        ui.add(
                            egui::TextEdit::singleline(&mut self.query)
                                .id(egui::Id::unique("find"))
                                .hint_text("Find"),
                        );
                        self.views.draw(
                            ui,
                            &self.widget,
                            &json!("vt-1"),
                            &self.sessions,
                            &mut self.intents,
                        );
                        if let Some(text) = &mut self.popup {
                            egui::Area::new(egui::Id::unique("popup"))
                                .order(egui::Order::Foreground)
                                .fixed_pos(egui::pos2(100.0, 150.0))
                                .show(ui.ctx(), |ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(text)
                                            .id(egui::Id::unique("overlay")),
                                    );
                                });
                        }
                    },
                )
                .drop_without_applying_deltas();
            strip
        }

        fn pane_id(&self) -> egui::Id {
            self.views.placements[0].id
        }
    }

    #[test]
    fn focused_window_restores_pane_after_title_bar_press() {
        let mut term = FocusFixture::new();
        term.frame(true, vec![]);
        let pos = term.frame(true, vec![]).center();
        let pane = term.pane_id();
        assert!(term.ctx.memory(|m| m.has_focus(pane)));
        assert!(!term.views.placements[0].area.contains(pos));

        let mut click = vec![egui::Event::PointerMoved(pos)];
        click.extend([true, false].map(|pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }));
        term.frame(true, click);
        assert_eq!(term.ctx.memory(|m| m.focused()), None);
        term.frame(true, vec![]);
        term.frame(true, vec![egui::Event::Text("a".into())]);

        assert_eq!(read(&term.receiver), b"a");
    }

    #[test]
    fn background_paste_reaches_the_active_pane_once() {
        let mut term = FocusFixture::new();
        term.frame(true, vec![]);
        let mut view = crate::view::SceneView::new(
            "---\nscene: 1\nname: input\ncitizen: input\n---\n```mix\n{root:{widget:\"text\",text:\"Input\"}}\n```\n",
        )
        .unwrap();
        let mut input = crate::input::Input::default();
        input
            .queue(
                "clipboard",
                &json!({"kind":"paste","text":"中","ctrl":true,"shift":true}),
                &mut view,
            )
            .unwrap();
        let mut native = egui::RawInput {
            focused: false,
            events: vec![egui::Event::WindowFocused(false)],
            ..Default::default()
        };
        assert!(!input.inject(&mut native));
        term.frame(native.focused, native.events);
        for _ in 0..2 {
            let mut raw = egui::RawInput {
                focused: false,
                ..Default::default()
            };
            assert!(input.inject(&mut raw));
            term.frame(raw.focused, raw.events);
        }
        let pastes: Vec<_> = term
            .intents
            .iter()
            .filter(|i| i.action == "clipboard")
            .collect();
        assert_eq!(pastes.len(), 1);
        assert_eq!(
            pastes[0].value,
            json!({"kind":"paste","handle":"vt-1","text":"中"})
        );
    }

    #[test]
    fn driven_key_reaches_the_background_terminal_once() {
        let mut term = FocusFixture::new();
        toolkit::drive::install(&term.ctx, "term");
        term.frame(true, vec![]);
        term.frame(false, vec![egui::Event::WindowFocused(false)]);
        let mut hidden = egui::RawInput::default();
        hidden
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .occluded = Some(true);
        let _ = term.ctx.run_logic(&hidden, |ctx| {
            let answer = toolkit::drive::request(ctx, 1, "ui.key", &json!({"key":"Enter"}));
            assert!(answer.is_none());
        });
        for _ in 0..5 {
            term.frame(false, vec![]);
        }
        assert_eq!(read(&term.receiver), b"\r");
        term.frame(false, vec![egui::Event::Text("local".into())]);
        assert!(read(&term.receiver).is_empty());
    }

    #[test]
    fn unfocused_window_sends_no_terminal_input() {
        let mut term = FocusFixture::new();
        term.frame(true, vec![]);
        term.frame(true, vec![]);
        let pane = term.pane_id();
        assert!(term.ctx.memory(|m| m.has_focus(pane)));

        term.frame(false, vec![egui::Event::Text("a".into())]);
        assert!(read(&term.receiver).is_empty());

        term.ctx.memory_mut(|m| m.surrender_focus(pane));
        term.frame(false, vec![]);
        term.frame(false, vec![egui::Event::Text("b".into())]);
        assert_eq!(term.ctx.memory(|m| m.focused()), None);
        assert!(read(&term.receiver).is_empty());
    }

    #[test]
    fn paste_primary_in_popup_over_pane() {
        use crate::terminal::{
            clipboard::Clipboard,
            selection_worker::{Answer, Request},
        };
        use egui::Event;
        let mut term = FocusFixture::new();
        term.popup = Some(String::new());
        term.frame(true, vec![]);
        term.frame(true, vec![]);
        let field = term.ctx.read_response(egui::Id::unique("overlay")).unwrap();
        let pos = field.rect.center();
        assert!(term.views.placements[0].area.contains(pos));
        assert_eq!(term.ctx.layer_id_at(pos), Some(field.layer_id));
        let (worker, requests) = smithay_client_toolkit::reexports::calloop::channel::channel();
        let (mut clipboard, answers) = Clipboard::with_worker(worker);
        let mut raw = egui::RawInput::default();
        raw.events.extend([
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Middle,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
        clipboard.input(&term.ctx, &mut raw);
        term.frame(true, raw.events);
        let Ok(Request::Read {
            id, primary: true, ..
        }) = requests.try_recv()
        else {
            panic!("missing PRIMARY request")
        };
        answers
            .send(Answer {
                id,
                result: Ok(Event::Paste("primary".into())),
            })
            .unwrap();
        let mut raw = egui::RawInput::default();
        clipboard.input(&term.ctx, &mut raw);
        term.frame(true, raw.events);
        assert_eq!(term.popup.as_deref(), Some("primary"));
    }

    #[test]
    fn paste_control_v_skips_clipboard_in_a_pane_but_reads_in_find() {
        use crate::terminal::{
            clipboard::Clipboard,
            selection_worker::{Answer, Request},
        };
        use egui::{Event, Modifiers};
        let mut term = FocusFixture::new();
        term.frame(true, vec![]);
        term.frame(true, vec![]);
        let (worker, requests) = smithay_client_toolkit::reexports::calloop::channel::channel();
        let (mut clipboard, answers) = Clipboard::with_worker(worker);
        let ctrl_v = |term: &mut FocusFixture, clipboard: &mut Clipboard| {
            let mut raw = egui::RawInput::default();
            raw.events.push(Event::Key {
                key: egui::Key::V,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::CTRL | Modifiers::COMMAND,
            });
            clipboard.input(&term.ctx, &mut raw);
            term.frame(true, raw.events);
        };
        clipboard.read(1, false);
        let Ok(Request::Read { id, .. }) = requests.try_recv() else {
            panic!()
        };
        ctrl_v(&mut term, &mut clipboard);
        assert_eq!(read(&term.receiver), [22]);
        answers
            .send(Answer {
                id,
                result: Err(crate::terminal::selection_worker::ReadError::Empty),
            })
            .unwrap();
        clipboard.take(&term.ctx);
        ctrl_v(&mut term, &mut clipboard);
        assert_eq!(read(&term.receiver), [22]);
        assert!(requests.try_recv().is_err());

        // Shift+Insert is a paste in the very same pane.
        let mut raw = egui::RawInput::default();
        raw.events.extend([
            Event::ModifiersChanged(Modifiers::SHIFT),
            Event::Key {
                key: egui::Key::Insert,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::SHIFT,
            },
        ]);
        clipboard.input(&term.ctx, &mut raw);
        term.frame(true, raw.events);
        let Ok(Request::Read { id, .. }) = requests.try_recv() else {
            panic!("missing Shift+Insert read")
        };
        answers
            .send(Answer {
                id,
                result: Ok(Event::Paste("pane".into())),
            })
            .unwrap();
        let mut raw = egui::RawInput::default();
        raw.events.push(Event::ModifiersChanged(Modifiers::NONE));
        clipboard.input(&term.ctx, &mut raw);
        term.frame(true, raw.events);
        assert!(
            term.intents
                .iter()
                .any(|i| i.action == "clipboard" && i.value["text"] == "pane")
        );

        term.ctx
            .memory_mut(|m| m.request_focus(egui::Id::unique("find")));
        term.frame(true, vec![]);
        ctrl_v(&mut term, &mut clipboard);
        let Ok(Request::Read { id, .. }) = requests.try_recv() else {
            panic!()
        };
        answers
            .send(Answer {
                id,
                result: Ok(Event::Paste("find me".into())),
            })
            .unwrap();
        let mut raw = egui::RawInput::default();
        clipboard.input(&term.ctx, &mut raw);
        term.frame(true, raw.events);
        assert_eq!(term.query, "find me");
        assert!(read(&term.receiver).is_empty());
    }

    #[test]
    fn focused_find_field_keeps_focus_and_receives_text() {
        let mut term = FocusFixture::new();
        term.frame(true, vec![]);
        term.frame(true, vec![]);
        let find = egui::Id::unique("find");
        term.ctx.memory_mut(|m| m.request_focus(find));
        term.frame(true, vec![]);
        term.frame(true, vec![egui::Event::Text("a".into())]);

        assert!(term.ctx.memory(|m| m.has_focus(find)));
        assert_eq!(term.query, "a");
        assert!(read(&term.receiver).is_empty());
    }

    #[test]
    fn open_menu_blocks_terminal_focus_and_input() {
        let mut term = FocusFixture::new();
        term.frame(true, vec![]);
        term.frame(true, vec![]);
        let pane = term.pane_id();
        term.ctx.memory_mut(|m| m.surrender_focus(pane));
        toolkit::menu::toggle(&term.ctx);
        term.frame(true, vec![]);
        term.frame(true, vec![egui::Event::Text("a".into())]);

        assert!(toolkit::menu::is_open(&term.ctx));
        assert_eq!(term.ctx.memory(|m| m.focused()), None);
        assert!(read(&term.receiver).is_empty());
    }
}

#[derive(Default)]
pub struct Views {
    surfaces: BTreeMap<String, Surface>,
    composition: Composition,
    focused: Option<String>,
    focused_widget: Option<String>,
    clipboard: input::ClipboardInput,
    modifiers: egui::Modifiers,
    wheels: input::Wheels,
    mice: BTreeMap<String, super::pointer::Mouse>,
    mouse_seen: std::collections::BTreeSet<String>,
    placements: Vec<super::pointer::Placement>,
    layout_origin: egui::Pos2,
}

impl Views {
    fn sync_keyboard_focus(&mut self, widget: &Widget, active: Option<&str>) -> bool {
        if active.is_none() && self.focused_widget.as_deref() != Some(widget.id.as_str()) {
            return false;
        }
        if self.focused.as_deref() == active {
            return false;
        }
        self.composition.focus(
            active
                .and_then(|handle| handle.strip_prefix("vt-"))
                .and_then(|s| s.parse().ok()),
        );
        if let Some(old) = self
            .focused
            .as_ref()
            .and_then(|handle| self.surfaces.get_mut(handle))
        {
            old.preedit.clear();
        }
        self.focused = active.map(str::to_owned);
        self.focused_widget = active.map(|_| widget.id.clone());
        self.clipboard = input::ClipboardInput::default();
        self.modifiers = egui::Modifiers::NONE;
        true
    }
    fn keyboard(
        &mut self,
        widget: &Widget,
        handle: &str,
        event: &egui::Event,
        sessions: &Sessions,
        events: &mut Vec<Intent>,
    ) {
        let Ok(owner) = sessions.get(handle) else {
            return;
        };
        let mut terminal = owner.lock().unwrap();
        let p = &widget.properties;
        let Some(surface) = self.surfaces.get_mut(handle) else {
            return;
        };
        let pane_id = handle
            .strip_prefix("vt-")
            .and_then(|s| s.parse::<u64>().ok());
        self.focused = Some(handle.into());
        self.composition.focus(pane_id);
        let input_events = std::iter::once(event.clone());
        for event in input_events {
            if matches!(
                &event,
                egui::Event::Key { pressed: true, .. }
                    | egui::Event::Text(_)
                    | egui::Event::Ime(egui::ImeEvent::Commit(_))
            ) {
                sessions.activity();
                terminal.physical_launch_input();
            }
            if let egui::Event::ModifiersChanged(modifiers) = &event {
                self.modifiers = *modifiers;
                self.wheels.modifiers_changed(*modifiers);
            }
            if let Some(clipboard) = self.clipboard.event(&event, self.modifiers) {
                let result = match clipboard {
                    input::Clipboard::Keys(keys) => {
                        surface.blink.activity(Instant::now());
                        terminal.keys(&keys, Instant::now())
                    }
                    input::Clipboard::Ignore => Ok(()),
                    clipboard => {
                        let value = match clipboard {
                            input::Clipboard::Copy => json!({"kind":"copy","handle":handle}),
                            input::Clipboard::Cut => json!({"kind":"cut","handle":handle}),
                            input::Clipboard::Paste(text) => {
                                json!({"kind":"paste","handle":handle,"text":text})
                            }
                            _ => unreachable!(),
                        };
                        events.push(Intent {
                            id: widget.id.clone(),
                            action: "clipboard".into(),
                            value,
                        });
                        Ok(())
                    }
                };
                if let Err(error) = result {
                    events.push(Intent {
                        id: widget.id.clone(),
                        action: "error".into(),
                        value: json!(error),
                    });
                }
                continue;
            }
            let result = match event {
                egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    repeat,
                    ..
                } => {
                    let command = shortcut(p, key, modifiers, terminal.alternate_screen());
                    if let Some(command) = command {
                        if !repeat || command["repeat"] == true {
                            events.push(Intent {
                                id: widget.id.clone(),
                                action: "command".into(),
                                value: command["command"].clone(),
                            });
                        }
                        Ok(())
                    } else {
                        let keys = input::keys_for(key, modifiers);
                        if !keys.is_empty() {
                            surface.blink.activity(Instant::now());
                        }
                        terminal.keys(&keys, Instant::now())
                    }
                }
                egui::Event::Text(text)
                    if !self.composition.has_owner() && !self.composition.stale() =>
                {
                    let keys = input::typed(&text, self.modifiers);
                    if !keys.is_empty() {
                        surface.blink.activity(Instant::now());
                    }
                    terminal.keys(&keys, Instant::now())
                }
                egui::Event::Ime(egui::ImeEvent::Preedit { text, .. }) => {
                    if self.composition.preedit(&text, pane_id) {
                        surface.preedit = text;
                    } else {
                        surface.preedit.clear();
                    }
                    Ok(())
                }
                egui::Event::Ime(egui::ImeEvent::Commit(text)) => {
                    surface.preedit.clear();
                    if self.composition.commit(pane_id) {
                        surface.blink.activity(Instant::now());
                        terminal.keys(&input::text_keys(&text), Instant::now())
                    } else {
                        Ok(())
                    }
                }
                _ => Ok(()),
            };
            if let Err(error) = result {
                events.push(Intent {
                    id: widget.id.clone(),
                    action: "error".into(),
                    value: json!(error),
                });
            }
        }
    }
    fn tree(
        &mut self,
        ui: &mut Ui,
        widget: &Widget,
        value: &Value,
        sessions: &Sessions,
        events: &mut Vec<Intent>,
        depth: usize,
    ) -> Response {
        if depth >= 64 {
            return ui.colored_label(Color32::RED, "terminal layout nesting exceeds 64");
        }
        if value.is_string() {
            return self.draw_leaf(ui, widget, value, sessions, events);
        }
        let (area, mut response) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        let ratio = value["ratio"].as_f64().unwrap_or(0.5).clamp(0.0, 1.0) as f32;
        let scale = ui.ctx().pixels_per_point();
        let (mut first, mut second) = (area, area);
        if value["dir"] == "v" {
            let edge = ((area.min.x + area.width() * ratio) * scale).round() / scale;
            first.max.x = edge;
            second.min.x = edge;
        } else if value["dir"] == "h" {
            let edge = ((area.min.y + area.height() * ratio) * scale).round() / scale;
            first.max.y = edge;
            second.min.y = edge;
        } else {
            return ui.colored_label(Color32::RED, "terminal layout requires h/v direction");
        }
        for (part, rect) in [("first", first), ("second", second)] {
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(rect)
                    .layout(egui::Layout::top_down(egui::Align::Min)),
            );
            child.set_clip_rect(ui.clip_rect().intersect(rect));
            response = response.union(self.tree(
                &mut child,
                widget,
                &value[part],
                sessions,
                events,
                depth + 1,
            ));
        }
        response
    }

    pub fn begin_frame(&mut self) {
        self.mouse_seen.clear();
    }
    pub fn finish_frame(&mut self) {
        self.mice.retain(|id, _| self.mouse_seen.contains(id));
    }
    pub fn draw(
        &mut self,
        ui: &mut Ui,
        widget: &Widget,
        value: &Value,
        sessions: &Sessions,
        events: &mut Vec<Intent>,
    ) -> Response {
        toolkit::decorations::follow_occlusion(ui.ctx());
        self.mouse_seen.insert(widget.id.clone());
        self.placements.clear();
        self.layout_origin = ui.available_rect_before_wrap().min;
        let response = self.draw_leaf(ui, widget, value, sessions, events);
        let grabbed = self
            .mice
            .get(&widget.id)
            .is_some_and(|mouse| mouse.grabbed());
        let secondary = ui.input(|i| {
            (!grabbed
                && (i.pointer.button_pressed(PointerButton::Secondary)
                    || i.pointer.button_released(PointerButton::Secondary)))
            .then(|| i.pointer.interact_pos())
            .flatten()
        });
        let mut menu_gesture = false;
        for placed in &self.placements {
            use toolkit::menu::{self, Entry, Row};
            let id = placed.id.with("context");
            let at = secondary.filter(|at| {
                placed.area.contains(*at) && ui.ctx().layer_id_at(*at) == Some(ui.layer_id())
            });
            if at.is_none() && !menu::context_is_open(ui.ctx(), id) {
                continue;
            }
            let Ok(terminal) = sessions.get(&placed.handle) else {
                continue;
            };
            let terminal = terminal.lock().unwrap();
            let local =
                at.filter(|_| ui.input(|i| i.modifiers.shift) || !terminal.mouse_reporting());
            menu_gesture |= local.is_some();
            let opening = local.filter(|_| ui.input(|i| i.pointer.secondary_clicked()));
            if opening.is_none() && !menu::context_is_open(ui.ctx(), id) {
                continue;
            }
            let can_copy = terminal.selection_text().is_some();
            drop(terminal);
            let entries = [
                Entry::Row(Row::command(
                    "copy",
                    "Copy",
                    Some("Ctrl+Shift+C".into()),
                    can_copy,
                )),
                Entry::Row(Row::command(
                    "paste",
                    "Paste",
                    Some("Ctrl+Shift+V".into()),
                    true,
                )),
            ];
            match menu::context_over(ui, id, opening, &entries).as_deref() {
                Some("copy") => events.push(Intent {
                    id: widget.id.clone(),
                    action: "clipboard".into(),
                    value: json!({"kind":"copy","handle":placed.handle}),
                }),
                Some("paste") => events.push(Intent {
                    id: widget.id.clone(),
                    action: "clipboard".into(),
                    value: json!({"kind":"read","handle":placed.handle,"primary":false}),
                }),
                _ => {}
            }
        }
        let another_grab = self
            .mice
            .iter()
            .any(|(id, mouse)| id != &widget.id && mouse.grabbed())
            || self.surfaces.iter().any(|(handle, surface)| {
                surface.scroll_grab.is_some()
                    && !self.placements.iter().any(|p| &p.handle == handle)
            });
        let mut mouse = self.mice.remove(&widget.id).unwrap_or_default();
        let raw = ui.input(|i| i.events.clone());
        let accepting = ui.is_enabled() && ui.input(|i| i.focused);
        if !accepting {
            for surface in self.surfaces.values_mut() {
                surface.scroll_grab = None;
            }
        }
        let now = Instant::now();
        let copy = widget.properties["copy_on_select"] == true;
        mouse.update(&self.placements, sessions, &[], accepting, copy, now);
        let mut position = mouse.position();
        for event in std::iter::once(None).chain(raw.iter().map(Some)) {
            if let Some(event) = event {
                // A local context gesture belongs to the menu. A reported
                // secondary button still follows the terminal's PTY path.
                if menu_gesture
                    && matches!(
                        event,
                        egui::Event::PointerButton {
                            button: PointerButton::Secondary,
                            ..
                        }
                    )
                {
                    continue;
                }
                if let egui::Event::ModifiersChanged(value) = event {
                    self.wheels.modifiers_changed(*value);
                }
                let pointer = matches!(
                    event,
                    egui::Event::PointerMoved(_)
                        | egui::Event::PointerButton { .. }
                        | egui::Event::MouseWheel { .. }
                );
                let mut delivered = event.clone();
                if let egui::Event::PointerMoved(pos) | egui::Event::PointerButton { pos, .. } =
                    event
                {
                    position = Some(*pos);
                }
                let blocked = pointer
                    && position.is_some_and(|pos| {
                        ui.ctx()
                            .layer_id_at(pos)
                            .is_some_and(|layer| layer != ui.layer_id())
                    });
                if blocked {
                    mouse.cancel();
                    delivered = egui::Event::PointerGone;
                    for surface in self.surfaces.values_mut() {
                        surface.scroll_grab = None;
                    }
                }
                let mut bar_owner = None;
                if accepting && !blocked && !another_grab && !mouse.grabbed() {
                    for placed in &self.placements {
                        let Some(surface) = self.surfaces.get_mut(&placed.handle) else {
                            continue;
                        };
                        if let Some(bar) = &mut surface.scroll
                            && let Ok(terminal) = sessions.get(&placed.handle)
                            && bar.event(event, &mut surface.scroll_grab, &terminal.lock().unwrap())
                        {
                            bar_owner = Some(placed.handle.clone());
                            break;
                        }
                    }
                }
                if let Some(handle) = bar_owner {
                    sessions.activity();
                    if let egui::Event::PointerMoved(pos) | egui::Event::PointerButton { pos, .. } =
                        event
                    {
                        mouse.observe_position(*pos);
                    }
                    if matches!(event, egui::Event::PointerButton { pressed: true, .. }) {
                        self.pointer_effect(
                            ui,
                            widget,
                            sessions,
                            events,
                            super::pointer::Effect::Focus(handle),
                        );
                    }
                    ui.ctx().request_repaint();
                    continue;
                }
                if let egui::Event::PointerButton {
                    pos, pressed: true, ..
                } = event
                {
                    let inside = self.placements.iter().any(|p| {
                        pos.x >= p.area.min.x
                            && pos.x < p.area.max.x
                            && pos.y >= p.area.min.y
                            && pos.y < p.area.max.y
                    });
                    if blocked || !inside {
                        for placed in &self.placements {
                            ui.memory_mut(|m| m.surrender_focus(placed.id));
                        }
                    }
                }
                if !pointer || !another_grab {
                    let effects = mouse.update(
                        &self.placements,
                        sessions,
                        std::slice::from_ref(&delivered),
                        accepting,
                        copy,
                        now,
                    );
                    for effect in effects {
                        self.pointer_effect(ui, widget, sessions, events, effect);
                    }
                }
            }
            let active = if accepting {
                self.placements
                    .iter()
                    .find(|p| ui.memory(|m| m.has_focus(p.id)))
                    .map(|p| p.handle.clone())
            } else {
                None
            };
            if self.sync_keyboard_focus(widget, active.as_deref()) {
                ui.ctx().request_repaint();
            }
            if let (Some(handle), Some(event)) = (active, event) {
                self.keyboard(widget, &handle, event, sessions, events);
            }
        }
        self.composition.finish_batch();
        if !raw.is_empty() {
            ui.ctx().request_repaint();
        }
        self.mice.insert(widget.id.clone(), mouse);
        response
    }
    fn pointer_effect(
        &mut self,
        ui: &mut Ui,
        widget: &Widget,
        sessions: &Sessions,
        events: &mut Vec<Intent>,
        effect: super::pointer::Effect,
    ) {
        use super::pointer::Effect;
        match effect {
            Effect::Focus(handle) => {
                if let Some(placed) = self.placements.iter().find(|p| p.handle == handle) {
                    let focused = ui.memory(|m| m.has_focus(placed.id));
                    ui.memory_mut(|m| m.request_focus(placed.id));
                    if !focused {
                        events.push(Intent {
                            id: widget.id.clone(),
                            action: "focus".into(),
                            value: json!(handle),
                        });
                    }
                }
            }
            Effect::Read { handle, primary } => events.push(Intent {
                id: widget.id.clone(),
                action: "clipboard".into(),
                value: json!({"kind":"read","handle":handle,"primary":primary}),
            }),
            Effect::Write { text, primary } => events.push(Intent {
                id: widget.id.clone(),
                action: "selection".into(),
                value: json!({"text":text,"primary":primary}),
            }),
            Effect::Wheel {
                handle,
                col,
                row,
                unit,
                delta,
                modifiers,
            } => {
                let Some(placed) = self.placements.iter().find(|p| p.handle == handle) else {
                    return;
                };
                let (zoom, lines) = self.wheels.event(
                    &handle,
                    input::Wheel::of(unit, delta),
                    placed.cell.1,
                    widget.properties["scroll_speed"].as_f64().unwrap_or(40.0) as f32,
                    modifiers,
                );
                if zoom {
                    let command = &widget.properties["wheel_zoom"]
                        [if lines > 0 { "increase" } else { "decrease" }];
                    if command.is_string() {
                        for _ in 0..lines.unsigned_abs() {
                            events.push(Intent {
                                id: widget.id.clone(),
                                action: "command".into(),
                                value: command.clone(),
                            });
                        }
                    }
                } else if let Ok(terminal) = sessions.get(&handle) {
                    let terminal = terminal.lock().unwrap();
                    let mods = MouseModifiers {
                        shift: modifiers.shift,
                        alt: modifiers.alt,
                        ctrl: modifiers.ctrl,
                    };
                    if !terminal.mouse_scroll(col, row, lines, mods) {
                        terminal.scroll_wheel(lines, mods);
                    }
                }
            }
        }
    }
    fn draw_leaf(
        &mut self,
        ui: &mut Ui,
        widget: &Widget,
        value: &Value,
        sessions: &Sessions,
        events: &mut Vec<Intent>,
    ) -> Response {
        if value.is_object() {
            return self.tree(ui, widget, value, sessions, events, 0);
        }
        let handle = value.as_str().unwrap_or_default();
        self.surfaces
            .retain(|handle, _| sessions.get(handle).is_ok());
        let owner = match sessions.get(handle) {
            Ok(t) => t,
            Err(e) => return ui.colored_label(Color32::RED, e),
        };
        let terminal = owner.lock().unwrap();
        let p = &widget.properties;
        let scale = ui.ctx().pixels_per_point();
        let font_px = p["font_size"]
            .as_f64()
            .unwrap_or(design::text_pane::profile().size) as f32;
        let text_scale = p["text_scale"]
            .as_f64()
            .filter(|n| n.is_finite())
            .unwrap_or(1.0)
            .clamp(0.5, 3.0) as f32;
        let size = font_px * text_scale;
        let family = p["font_family"].as_str().unwrap_or("");
        let weight = crate::widgets::whole(&p["font_weight"]).unwrap_or(400) as u16;
        let look = (scale, size, family.to_owned(), weight);
        let cursor = match p["cursor"].as_str() {
            Some("block") => Cursor::Block,
            Some("bar") => Cursor::Bar,
            _ => Cursor::Underline,
        };
        if !self.surfaces.contains_key(handle) || self.surfaces[handle].look != look {
            let raster = match Raster::with_face(
                scale,
                size,
                cursor,
                if family.is_empty() {
                    None
                } else {
                    Some(family)
                },
                weight,
            ) {
                Ok(r) => r,
                Err(e) => return ui.colored_label(Color32::RED, e),
            };
            self.surfaces.insert(
                handle.into(),
                Surface {
                    blink: super::blink::Blink::default(),
                    raster: Arc::new(Mutex::new(raster)),
                    pane: Pane::new(),
                    look,
                    focus: 0,
                    preedit: String::new(),
                    grid_size: (0, 0, 0, 0),
                    search: None,
                    scroll: None,
                    scroll_grab: None,
                },
            );
        }
        let surface = self.surfaces.get_mut(handle).unwrap();
        let cell = {
            let mut r = surface.raster.lock().unwrap();
            r.set_cursor(cursor);
            r.cell()
        };
        let padding = p["padding"].as_f64().unwrap_or(8.0).max(0.0) as f32;
        let available = ui.available_size().max(egui::vec2(1.0, 1.0));
        let (area, _) = ui.allocate_exact_size(available, Sense::hover());
        let area = Rect::from_min_max(
            egui::pos2(
                (area.min.x * scale).ceil() / scale,
                (area.min.y * scale).ceil() / scale,
            ),
            egui::pos2(
                (area.max.x * scale).floor() / scale,
                (area.max.y * scale).floor() / scale,
            ),
        );
        let id = ui.make_persistent_id((&widget.id, handle));
        // egui normally surrenders focus using the whole frame's pointer state.
        // This compound surface dispatches that transition at the actual press,
        // after any preceding keyboard events have reached their original pane.
        let surrender = ui.memory_mut(|m| {
            let previous = m.options.input_options.surrender_focus_on;
            m.options.input_options.surrender_focus_on = egui::SurrenderFocusOn::Never;
            previous
        });
        let response = ui.interact(area, id, Sense::focusable_noninteractive());
        let key = targets_id(ui.ctx().viewport_id());
        let pass = ui.ctx().cumulative_pass_nr() + 1;
        ui.data_mut(|d| {
            let targets = d.get_temp_mut_or_default::<PaneTargets>(key);
            if targets.pass != pass {
                targets.pass = pass;
                targets.panes.clear();
            }
            targets
                .panes
                .push((id, response.interact_rect, response.layer_id));
        });
        ui.memory_mut(|m| m.options.input_options.surrender_focus_on = surrender);
        let tokens = toolkit::chrome::Chrome::of(ui.ctx()).style;
        let roles = crate::appearance::roles(ui.ctx());
        let role =
            |name| toolkit::style::colour(roles.colour(name).expect("terminal semantic role"));
        let metrics = terminal.scroll_metrics();
        let content_area = scroll_grid_area(area, metrics.0, &tokens);
        let ((cols, rows), grid, border) = grid_geometry(
            content_area,
            cell,
            scale,
            p["border_width"].as_f64().unwrap_or(1.0).max(0.0) as f32,
            padding,
        );
        let inner = area.shrink(border);
        let grid_size = (
            cols,
            rows,
            cols.saturating_mul(cell.0 as u16),
            rows.saturating_mul(cell.1 as u16),
        );
        // Session geometry is local to this compound widget, as Gold's pane
        // readbacks and directional focus expect. Pointer/IME rectangles stay
        // in window coordinates below.
        sessions.placed(
            handle,
            area.translate(-self.layout_origin.to_vec2()),
            area,
            cell,
            scale,
            font_px,
        );
        self.placements.push(super::pointer::Placement {
            handle: handle.into(),
            id,
            area,
            grid,
            cell: (cell.0 as f32 / scale, cell.1 as f32 / scale),
            dimensions: (cols, rows),
        });
        if grid_size != surface.grid_size {
            terminal.resize(grid_size.0, grid_size.1, grid_size.2, grid_size.3);
            surface.grid_size = grid_size;
        }
        let updated_metrics = terminal.scroll_metrics();
        if (metrics.0 > 0) != (updated_metrics.0 > 0) {
            ui.ctx().request_repaint();
        }
        surface.scroll = ScrollBar::new(
            inner,
            updated_metrics,
            toolkit::style::scroll_style(&tokens),
        );
        if let Some(scroll) = &surface.scroll {
            // The terminal processes its drag events in order. Register the
            // same full-width track with egui so window resize yields to it.
            ui.interact(scroll.track(), id.with("scroll-bar"), Sense::DRAG);
        } else {
            surface.scroll_grab = None;
        }
        let serial = crate::widgets::whole(&p["focus_serial"]).unwrap_or(0);
        let focus_target = p["focused_handle"]
            .as_str()
            .is_none_or(|wanted| wanted == handle);
        if focus_target && serial > surface.focus {
            surface.focus = serial;
            response.request_focus();
            events.push(Intent {
                id: widget.id.clone(),
                action: "focus".into(),
                value: json!(handle),
            });
        }
        // A focused window with no focused widget gives the keyboard to its
        // active pane. A press on the title bar or chrome surrenders pane
        // focus, and focus-follows-pointer brings no click to restore it.
        // Only on a frame without key input: a key that made another widget
        // let go (Enter in the find bar) must not land in the pane.
        if focus_target
            && ui.is_enabled()
            && ui.input(|i| i.focused)
            && !ui.input(|i| {
                i.events.iter().any(|e| {
                    matches!(
                        e,
                        egui::Event::Key { .. }
                            | egui::Event::Text(_)
                            | egui::Event::Paste(_)
                            | egui::Event::Ime(_)
                    )
                })
            })
            && ui.memory(|m| m.focused().is_none())
            && !toolkit::menu::is_open(ui.ctx())
            && !toolkit::titlebar::window_menu_open(ui.ctx(), ui.ctx().viewport_id())
        {
            response.request_focus();
        }
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                id,
                egui::EventFilter {
                    tab: true,
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    escape: true,
                },
            )
        });
        // Term and Ced share the tinted text surface and ANSI/syntax hues.
        let body = crate::editor::native_palette(ui, widget);
        terminal.set_theme_colours(
            [body.text.r(), body.text.g(), body.text.b()],
            [
                body.background.r(),
                body.background.g(),
                body.background.b(),
            ],
            Some(body.ansi),
        );
        let accent = role("accent");
        let prompt_key = egui::Id::new(("term.prompt", accent, body.background));
        let prompt = ui.ctx().data_mut(|data| {
            *data.get_temp_mut_or_insert_with(prompt_key, || {
                design::roles::term_prompt(
                    design::SrgbColour::from_hex(&format!(
                        "#{:02x}{:02x}{:02x}",
                        accent.r(),
                        accent.g(),
                        accent.b()
                    ))
                    .unwrap(),
                    design::SrgbColour::from_hex(&format!(
                        "#{:02x}{:02x}{:02x}",
                        body.background.r(),
                        body.background.g(),
                        body.background.b()
                    ))
                    .unwrap(),
                )
                .to_srgba8()
            })
        });
        terminal.set_prompt_colour([prompt[0], prompt[1], prompt[2]]);
        let mut snapshot = super::view_search::snapshot(
            &mut surface.search,
            widget,
            handle,
            &terminal,
            super::view_search::colors(ui.ctx()),
            events,
        );
        terminal
            .stats
            .lock()
            .expect("metrics")
            .gpu_frame(surface.pane.take_prepare());
        let (shown, next) = surface.blink.frame(
            Instant::now(),
            response.has_focus() && ui.input(|i| i.focused),
            p["cursor_blink"] == true,
            snapshot.screen.cursor_visible,
        );
        if let Some(next) = next {
            ui.ctx().request_repaint_after(next);
        }
        if !shown {
            snapshot.screen.cursor_visible = false;
        }
        if p["cursor_visible"] == false {
            snapshot.screen.cursor_visible = false;
        }
        let caret = Rect::from_min_size(
            grid.min
                + egui::vec2(
                    snapshot.screen.cursor.0 as f32 * cell.0 as f32 / scale,
                    snapshot.screen.cursor.1 as f32 * cell.1 as f32 / scale,
                ),
            egui::vec2(cell.0 as f32 / scale, cell.1 as f32 / scale),
        );
        let interrupt = self.composition.take_interrupt();
        if response.has_focus() || interrupt {
            ui.ctx().output_mut(|o| {
                o.ime = Some(egui::output::IMEOutput {
                    purpose: egui::IMEPurpose::Terminal,
                    rect: area,
                    cursor_rect: caret,
                    should_interrupt_composition: interrupt,
                })
            });
        }
        let high_contrast = toolkit::chrome::Chrome::of(ui.ctx()).high_contrast;
        let ring = if focus_target && p["show_focus"] == true {
            let ring = if p["focus_ring"] == "accent" {
                role("border").lerp_to_gamma(
                    role("accent"),
                    p["focus_strength"].as_f64().unwrap_or(0.25).clamp(0.0, 1.0) as f32,
                )
            } else {
                role("border").lerp_to_gamma(role("ink"), 0.25)
            };
            // A quiet line: it marks the pane without framing it.
            if high_contrast {
                ring
            } else {
                body.background.lerp_to_gamma(ring, 0.5)
            }
        } else if high_contrast {
            role("border")
        } else {
            // Only the focused pane of a split has an edge.
            body.background
        };
        ui.painter().rect_filled(area, 0.0, ring);
        ui.painter().rect_filled(inner, 0.0, body.background);
        surface.pane.update(snapshot.screen, snapshot.dirty_rows);
        ui.painter()
            .with_clip_rect(content_area.shrink(border))
            .add(surface.pane.callback(grid, surface.raster.clone()));
        if terminal.input_bell(Instant::now()) {
            ui.painter().rect_stroke(
                inner,
                0.0,
                egui::Stroke::new(3.0, body.text),
                egui::StrokeKind::Inside,
            );
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(200));
        }
        if !surface.preedit.is_empty() && response.has_focus() {
            let painter = ui.painter();
            let galley = painter.layout_no_wrap(
                surface.preedit.clone(),
                egui::FontId::monospace(caret.height() * 0.8),
                role("ink"),
            );
            let rect = Rect::from_min_size(
                caret.min,
                egui::vec2(galley.size().x.max(caret.width()), caret.height()),
            );
            painter.rect_filled(rect, 0.0, body.background);
            painter.galley(
                egui::pos2(rect.min.x, rect.center().y - galley.size().y / 2.0),
                galley,
                Color32::PLACEHOLDER,
            );
            painter.hline(
                rect.x_range(),
                rect.bottom() - 1.0,
                egui::Stroke::new(1.0, role("accent")),
            );
        }
        if let Some(bar) = &surface.scroll {
            bar.paint(ui, body.text, surface.scroll_grab.is_some());
        }
        response
    }
}
