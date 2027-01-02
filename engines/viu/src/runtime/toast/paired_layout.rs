// SPDX-License-Identifier: MIT OR Apache-2.0
use super::{
    tests::{load, program},
    *,
};
use crate::view::SceneLayout;
use egui::{FullOutput, Rect, Shape, Vec2, pos2, vec2};

const OUTPUT_SIZE: Vec2 = vec2(1280., 864.);
const APP: &str = "Dev ship";
const SUMMARY: &str = "Restart?";
const SHORT_BODY: &str = "Ready to restart.";
const LONG_BODY: &str = concat!(
    "The next desk update includes changes to notifications and window menus. ",
    "Finish saving your work before restarting the session. ",
    "You can postpone the restart and return to it once your current work is done. ",
    "The update will be ready to install whenever you return."
);
const LABELS: [&str; 4] = [
    "Restart the session",
    "Keep working for now",
    "Read the release notes",
    "Remind me in an hour",
];

struct Notification {
    name: &'static str,
    app: &'static str,
    summary: &'static str,
    body: &'static str,
    actions: usize,
    body_lines: usize,
}

const SUMMARY_ONLY: Notification = Notification {
    name: "summary only",
    app: APP,
    summary: SUMMARY,
    body: "",
    actions: 0,
    body_lines: 0,
};
const SHORT: Notification = Notification {
    name: "short body",
    body: SHORT_BODY,
    body_lines: 1,
    ..SUMMARY_ONLY
};
const NOTIFICATIONS: [Notification; 7] = [
    SUMMARY_ONLY,
    SHORT,
    Notification {
        name: "long body",
        body: LONG_BODY,
        body_lines: 3,
        ..SHORT
    },
    Notification {
        name: "one action",
        actions: 1,
        ..SHORT
    },
    Notification {
        name: "two actions",
        actions: 2,
        ..SHORT
    },
    Notification {
        name: "four actions",
        actions: 4,
        ..SHORT
    },
    Notification {
        name: "long app name and summary",
        app: "A notification from a mail app with a particularly long application name",
        summary: "A pending session restart needs your attention before the notification can be cleared",
        ..SHORT
    },
];

const TOAST_NODES: [&str; 9] = [
    "root", "t_app", "t_close", "t_sum", "t_body", "b0", "b1", "b2", "b3",
];
const NOTES_NODES: [&str; 9] = [
    "n_row",
    "n_app",
    "n_dismiss",
    "n_sum",
    "n_body",
    "n_button0",
    "n_button1",
    "n_button2",
    "n_button3",
];
const ROLES: [&str; 9] = [
    "card",
    "app line",
    "dismiss X",
    "summary",
    "body",
    "action 1",
    "action 2",
    "action 3",
    "action 4",
];

struct SurfaceLayout {
    rects: BTreeMap<&'static str, Rect>,
    radius: egui::CornerRadius,
    lines: BTreeMap<&'static str, Vec<String>>,
    /// The font size painted in each text's box, and where its glyphs are.
    fonts: BTreeMap<&'static str, f32>,
    ink: BTreeMap<&'static str, Rect>,
    line_ink: BTreeMap<&'static str, Vec<(Rect, Rect)>>,
}

impl SurfaceLayout {
    /// Read the layout rectangles and the painter's actual text and corner
    /// radius before tessellation. Both surfaces use their own local origin.
    fn capture(layout: &SceneLayout, paint: FullOutput, origin: Vec2, ids: [&str; 9]) -> Self {
        let local: BTreeMap<_, _> = ROLES
            .into_iter()
            .zip(ids)
            .filter_map(|(role, id)| {
                let node = layout.placed.iter().find(|node| node.id == id)?;
                Some((role, node.rect))
            })
            .collect();
        let radius = paint
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                Shape::Rect(shape) if shape.rect == local["card"] => Some(shape.corner_radius),
                _ => None,
            })
            .expect("card background is painted");
        let lines = ["summary", "body"]
            .into_iter()
            .map(|role| {
                let mut lines: Vec<_> = paint
                    .shapes
                    .iter()
                    .filter_map(|clipped| {
                        let Shape::Text(text) = &clipped.shape else {
                            return None;
                        };
                        let rect = local.get(role)?;
                        let centre = text.pos + text.galley.size() * 0.5;
                        rect.contains(centre)
                            .then_some((text.pos.y, text.galley.job.text.clone()))
                    })
                    .collect();
                lines.sort_by(|a, b| a.0.total_cmp(&b.0));
                (role, lines.into_iter().map(|(_, text)| text).collect())
            })
            .collect();
        let mut fonts = BTreeMap::new();
        let mut ink = BTreeMap::new();
        let mut line_ink = BTreeMap::<_, Vec<_>>::new();
        for role in ["app line", "summary", "body", "action 1"] {
            let Some(rect) = local.get(role) else {
                continue;
            };
            for clipped in &paint.shapes {
                if let Shape::Text(text) = &clipped.shape
                    && rect.contains(text.pos + text.galley.size() * 0.5)
                {
                    fonts.insert(role, text.galley.job.sections[0].format.font_id.size);
                    let glyphs = text.galley.mesh_bounds;
                    let glyphs = glyphs.translate(text.pos.to_vec2() + origin);
                    ink.insert(role, glyphs);
                    line_ink
                        .entry(role)
                        .or_default()
                        .push((glyphs, clipped.clip_rect.translate(origin)));
                }
            }
        }
        let pixels = |p: egui::Pos2| {
            // epaint snaps to the nearest physical pixel.
            let p = (p + origin) * paint.pixels_per_point;
            pos2(p.x.round(), p.y.round())
        };
        let rects = local
            .into_iter()
            .map(|(role, rect)| (role, Rect::from_min_max(pixels(rect.min), pixels(rect.max))))
            .collect();
        Self {
            rects,
            radius,
            lines,
            fonts,
            ink,
            line_ink,
        }
    }
}

fn surface_input(size: Vec2, scale: f32) -> egui::RawInput {
    let mut input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
        ..Default::default()
    };
    input
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .native_pixels_per_point = Some(scale);
    input
}

fn with_model(source: &str, model: Value) -> String {
    let old = source
        .lines()
        .find(|line| line.starts_with("model:"))
        .unwrap();
    source.replace(old, &format!("model: {model}"))
}

struct PairFixture {
    program: ToastProgram,
    notes: SceneUi,
    notes_ctx: egui::Context,
    toast_ctx: egui::Context,
}

const NOTES: &str = include_str!("../../../../../share/scenes/notes/scene.mix");
const TOAST: &str = include_str!("../../../../../share/scenes/toast/scene.mix");

impl PairFixture {
    fn new(text_scale: f64) -> Self {
        Self::with_look(crate::appearance::fixture("dark", text_scale))
    }

    fn with_look(look: Arc<crate::appearance::Look>) -> Self {
        let program = program(OUTPUT_SIZE.y as u32);
        let mut notes = {
            let mut state = program.state.lock().unwrap();
            state.look = Some(look.clone());
            load(&mut state, NOTES);
            state.fit_panel("test", "right", Some("notes".into()), 380.);
            SceneUi::with_look(state.content("test", "right").unwrap().1, look.clone())
        };
        let notes_ctx = egui::Context::default();
        notes.setup(&notes_ctx);
        let toast_ctx = egui::Context::default();
        toolkit::install(&toast_ctx, &look.theme);
        Self {
            program,
            notes,
            notes_ctx,
            toast_ctx,
        }
    }

    fn show_notification(&mut self, note: &Notification) {
        self.show_with_labels(note, LABELS);
    }

    fn show_with_labels(&mut self, note: &Notification, labels: [&str; 4]) {
        let shown = std::array::from_fn::<_, 4, _>(|index| index < note.actions);
        let mut state = self.program.state.lock().unwrap();
        load(
            &mut state,
            &with_model(
                NOTES,
                json!({"count": 1, "empty": false, "rows": [{
                    "id": "1", "cells": [note.app, note.summary, note.body],
                    "shown": shown, "labels": labels
                }]}),
            ),
        );
        load(
            &mut state,
            &with_model(
                TOAST,
                json!({"id": 1, "app": note.app, "summary": note.summary, "body": note.body,
                    "more": "", "shown": shown, "labels": labels}),
            ),
        );
        state
            .store
            .set_toast_visible("toast", true, "o_test", None)
            .unwrap();
        let notes = state.content("test", "right").unwrap().1;
        self.notes.update(SceneMessage::Replace(notes));
    }

    fn paired_layout(&mut self, panel_width: u32, scale: f32) -> (SurfaceLayout, SurfaceLayout) {
        let panel_margin = {
            let mut state = self.program.state.lock().unwrap();
            let panel = state.panel("test", "right");
            panel.restore_thickness(panel_width as f32).unwrap();
            let snap = panel.snapshot();
            assert_eq!(snap.thickness_px, panel_width as f32);
            state
                .panel_layout_for("test", edges::Edge::Right, &snap, true, true)
                .margin
        };

        let panel_size = vec2(
            panel_width as f32,
            OUTPUT_SIZE.y - (panel_margin.0 + panel_margin.2) as f32,
        );
        let mut notes_paint = self
            .notes_ctx
            .run_ui(surface_input(panel_size, scale), |ui| {
                let (content_rect, _) = crate::panels::inner_edge("right", ui.max_rect());
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(content_rect));
                child.set_clip_rect(ui.clip_rect().intersect(content_rect));
                self.notes.show(&mut child, &mut Vec::new());
            });
        notes_paint.textures_delta.clear();
        let notes_origin = vec2(
            OUTPUT_SIZE.x - panel_size.x - panel_margin.1 as f32,
            panel_margin.0 as f32,
        );

        let mut info = SurfaceInfo {
            output: Some("test".into()),
            width: 360,
            height: 132,
            scale,
        };
        let presentation = self.program.presentation(&self.toast_ctx, &info);
        (info.width, info.height) = presentation.size.unwrap();
        let toast_margin = presentation.margin.unwrap();
        let toast_size = vec2(info.width as f32, info.height as f32);
        // Register the toast's scene fonts before taking its first observation.
        if self.program.views.is_empty() {
            self.toast_ctx
                .run_ui(surface_input(toast_size, scale), |ui| {
                    self.program.show(ui, &info)
                })
                .drop_without_applying_deltas();
        }
        let mut toast_paint = self
            .toast_ctx
            .run_ui(surface_input(toast_size, scale), |ui| {
                // Measure the card in its settled state as action nodes appear and disappear.
                ui.style_mut().animation_time = 0.0;
                self.program.show(ui, &info);
            });
        toast_paint.textures_delta.clear();
        let toast_origin = vec2(
            OUTPUT_SIZE.x - toast_size.x - toast_margin.1 as f32,
            toast_margin.0 as f32,
        );
        assert_eq!(toast_paint.pixels_per_point, scale);
        assert_eq!(notes_paint.pixels_per_point, scale);

        (
            SurfaceLayout::capture(
                self.program.views["test"].view.layout(),
                toast_paint,
                toast_origin,
                TOAST_NODES,
            ),
            SurfaceLayout::capture(self.notes.layout(), notes_paint, notes_origin, NOTES_NODES),
        )
    }
}

fn check_pairs(scale: f32, text_scale: f64) {
    let mut fixture = PairFixture::new(text_scale);
    for note in &NOTIFICATIONS {
        fixture.show_notification(note);
        for width in [380, 512] {
            let (toast, notes) = fixture.paired_layout(width, scale);
            let case = format!(
                "{}, panel width {width}, scale {scale}, text {text_scale}",
                note.name
            );
            let card = fixture.program.handovers["test"].card.as_ref().unwrap();
            if card.is_capped() {
                // The scene's cap (`h`) allows scrolling. The card in Notes
                // has no cap.
                assert!(text_scale > 1.0, "{case}: capped");
                assert_eq!(note.actions, 4, "{case}: capped");
                assert_eq!(card.size.1, 240, "{case}");
                assert!(
                    toast.rects["card"].height() < notes.rects["card"].height(),
                    "{case}"
                );
                continue;
            }
            check_geometry(note, &case, &toast, &notes);
            check_lines(note, &case, &toast, &notes);
        }
    }
}

fn check_geometry(note: &Notification, case: &str, toast: &SurfaceLayout, notes: &SurfaceLayout) {
    assert_eq!(
        toast.rects["card"], notes.rects["card"],
        "{case}: card edges in output pixels"
    );
    assert_eq!(
        toast.radius, notes.radius,
        "{case}: painted card corner radius"
    );
    for (index, role) in ROLES.into_iter().enumerate().skip(1) {
        let expected = match role {
            "body" => !note.body.is_empty(),
            _ if index >= 5 => index - 5 < note.actions,
            _ => true,
        };
        let point = |layout: &SurfaceLayout| layout.rects.get(role).map(|rect| rect.min);
        assert_eq!(
            point(notes).is_some(),
            expected,
            "{case}: Notes {role} presence"
        );
        assert_eq!(
            point(toast),
            point(notes),
            "{case}: {role} origin in output pixels"
        );
    }
}

fn check_lines(note: &Notification, case: &str, toast: &SurfaceLayout, notes: &SurfaceLayout) {
    for role in ["summary", "body"] {
        assert_eq!(
            toast.lines[role], notes.lines[role],
            "{case}: painted {role} lines"
        );
    }
    assert_eq!(
        notes.lines["summary"].len(),
        1,
        "{case}: summary line count"
    );
    let body = &notes.lines["body"];
    assert_eq!(body.len(), note.body_lines, "{case}: body line count");
    if note.body_lines == 3 {
        assert!(
            body[2].ends_with('…'),
            "{case}: third body line must end in an ellipsis"
        );
    }
}

#[test]
fn toast_and_notes_layout_match_at_1x() {
    check_pairs(1.0, 1.0);
}

#[test]
fn toast_and_notes_layout_match_at_2x() {
    check_pairs(2.0, 1.0);
}

#[test]
fn toast_and_notes_layout_match_at_2_5x() {
    check_pairs(2.5, 1.0);
}

#[test]
fn toast_and_notes_layout_match_with_large_text() {
    check_pairs(2.5, 1.5);
    check_pairs(2.5, 2.0);

    let mut fixture = PairFixture::new(3.0);
    fixture.show_notification(&SUMMARY_ONLY);
    for width in [380, 512] {
        let (toast, notes) = fixture.paired_layout(width, 2.5);
        let case = format!("summary only, panel width {width}, scale 2.5, text 3");
        check_geometry(&SUMMARY_ONLY, &case, &toast, &notes);
    }
}

const TEXTS: [&str; 3] = ["app line", "summary", "body"];

/// The notification and its card in Notes at a text size, at output scale 1.
fn painted_text(text_scale: f64) -> [SurfaceLayout; 2] {
    painted_text_for(crate::appearance::fixture("dark", text_scale))
}

fn painted_text_for(look: Arc<crate::appearance::Look>) -> [SurfaceLayout; 2] {
    let mut fixture = PairFixture::with_look(look);
    fixture.show_notification(&SHORT);
    // The first pass registers the fonts, and the second is measured with them.
    fixture.paired_layout(380, 1.0);
    fixture.paired_layout(380, 1.0).into()
}

#[test]
fn shell_button_ok_follows_text_size_on_both_cards() {
    let body = crate::appearance::fixture("dark", 1.)
        .theme
        .style()
        .body_size;
    for scale in [0.5, 1., 1.25, 1.5, 2., 2.5, 3.] {
        let mut fixture = PairFixture::new(scale);
        let note = Notification {
            actions: 1,
            ..SHORT
        };
        fixture.show_with_labels(&note, ["OK", "", "", ""]);
        fixture.paired_layout(380, 1.);
        let (toast, notes) = fixture.paired_layout(380, 1.);
        for surface in [toast, notes] {
            let ink = surface.ink["action 1"];
            assert_eq!(surface.fonts["action 1"], (body * scale) as f32);
            for role in ["action 1", "card"] {
                let rect = surface.rects[role];
                assert!(
                    rect.contains_rect(ink),
                    "{scale}: {ink:?} leaves {role} {rect:?}"
                );
            }
        }
        if scale == 3. {
            // At the cap, even giving up all the body space cannot fit four
            // long actions. The last one must still be reachable by scrolling.
            fixture.show_notification(&Notification {
                actions: 4,
                ..SHORT
            });
            fixture.paired_layout(380, 1.);
            let layout = fixture.program.views["test"].view.layout();
            let last = layout.nodes["b3"];
            let scroll = layout
                .lists
                .get("card")
                .map_or(0., |area| area.max_scroll());
            let end = last.translate(vec2(0., -scroll));
            assert!(layout.nodes["root"].contains_rect(end), "{last:?} {scroll}");
        }
    }
}

#[test]
fn notification_text_follows_the_text_size_setting() {
    let base = crate::appearance::body_size_fixture(1.0);
    let body = base.length_style.body_size as f32;
    let authored = painted_text_for(base);
    for text_scale in [0.5, 1.25, 1.5, 2.0, 3.0] {
        let look = crate::appearance::body_size_fixture(text_scale);
        for (surface, authored) in painted_text_for(look).iter().zip(&authored) {
            for role in TEXTS {
                let grown = surface.fonts[role];
                let base = if role == "app line" {
                    authored.fonts[role]
                } else {
                    body
                };
                let wanted = base * text_scale as f32;
                assert!(
                    (grown - wanted).abs() < 0.01,
                    "{role} at text {text_scale}: {grown} px, expected {wanted}"
                );
            }
        }
    }
}

/// The app line's row keeps its height, so large text reaches past the row.
/// It must stay on the card and clear of the text below it.
#[test]
fn large_notification_text_stays_on_the_card_and_apart() {
    for text_scale in [1.0, 1.25, 1.5, 2.0, 2.5, 3.0] {
        for surface in painted_text(text_scale) {
            let card = surface.rects["card"];
            let ink = TEXTS.map(|role| surface.ink[role]);
            for (role, ink) in TEXTS.into_iter().zip(ink) {
                assert!(
                    card.contains_rect(ink),
                    "{role} at text {text_scale}: {ink:?} leaves {card:?}"
                );
            }
            for pair in ink.windows(2) {
                assert!(
                    pair[0].bottom() < pair[1].top(),
                    "text {text_scale}: {ink:?} overlap"
                );
            }
        }
    }
}

#[test]
fn body_sized_notification_lines_fit_and_match_the_first_card() {
    for scale in [1.5, 2.0] {
        let mut fixture = PairFixture::with_look(crate::appearance::body_size_fixture(scale));
        let note = &NOTIFICATIONS[2];
        fixture.show_notification(note);
        fixture.paired_layout(380, 1.0);
        let (toast, notes) = fixture.paired_layout(380, 1.0);
        let case = format!("{scale}×");
        check_geometry(note, &case, &toast, &notes);
        check_lines(note, &case, &toast, &notes);
        for surface in [&toast, &notes] {
            let mut previous = surface.ink["app line"].bottom();
            for (role, count) in [("summary", 1), ("body", 3)] {
                let mut lines = surface.line_ink[role].clone();
                lines.sort_by(|a, b| a.0.top().total_cmp(&b.0.top()));
                assert_eq!(lines.len(), count, "{case}: {role}");
                for (ink, clip) in lines {
                    assert!(
                        surface.rects[role].expand(0.5).contains_rect(ink),
                        "{case}: {role} {ink:?}"
                    );
                    assert!(
                        clip.expand(0.5).contains_rect(ink),
                        "{case}: {role} {ink:?} clipped by {clip:?}"
                    );
                    assert!(ink.top() >= previous, "{case}: {role} lines overlap");
                    previous = ink.bottom();
                }
            }
        }
    }
}
