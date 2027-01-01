// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Tab strips (chrome specification §3.10–3.12): the overflow rules shared
//! by panel tabs, Studio pills and document tabs, and the document tabs.
//!
//! **Overflow** ([`fit`], §3.10). When the tabs do not fit:
//!
//! 1. they shrink, widest first, to a common cap, but never below
//!    min(natural, minimum);
//! 2. labels elide with "…", the padding giving way down to a third before
//!    the label is cut ([`label`]);
//! 3. tabs that still do not fit move into an 18 pt "»" chevron menu at the
//!    end of the strip ([`chevron`]); the selected tab always stays;
//! 4. a cut tab shows its full name as a tooltip.
//!
//! **Document tabs** ([`documents`], §3.12). Pro: a 26 pt `tab_strip` strip
//! of edge-to-edge tabs in Inter 11.5, title plus 42 wide (at least 72),
//! each ending in a 1 pt `separator`; a hovered tab uses `hover` at 35%,
//! the rest bare, both in
//! `text_faint`; a 14 pt close box 13 pt from the right with a 10 pt ×.
//! Studio and Classic: a `canvas` strip (margins 8, 6 top, 4 bottom) of
//! tabs 4 pt apart, name plus meta plus 48 wide: the name in Inter Medium
//! 12.5 from 10 pt in, the meta in Inter 10.5 `text_faint` 6 pt after; the
//! hovered tab uses `hover` at 50%; a 16 pt close box 12 pt from the right, filled `hover`
//! at radius 4 when hovered, with an 11 pt ×. A tab under a layer drag
//! gets a 1.5 pt `accent` outline; a background job shows a progress
//! underline. Both styles use the shared selected control fill and ink.

use crate::button::{IconButton, paint_icon};
use crate::chrome::Chrome;
use crate::icons::Icon;
use crate::tooltip::TooltipResponse;
use design::family::style::DocumentTabs;
use egui::emath::GuiRounding;
use egui::text::{LayoutJob, TextWrapping};
use egui::{
    Color32, FontFamily, FontId, Frame, Galley, Id, Margin, Popup, Rect, Role, Sense, Shape,
    Stroke, StrokeKind, Ui, WidgetInfo, pos2, vec2,
};
use std::f32::consts::{FRAC_PI_2, PI};
use std::sync::Arc;

/// The dirty marker after a document's name, as the window title has it.
pub const DIRTY: &str = "  •";

/// How a strip's tabs fit: each tab's width, or `None` when it moved into
/// the chevron menu.
#[derive(Clone, Debug, PartialEq)]
pub struct Fit {
    pub widths: Vec<Option<f32>>,
}

impl Fit {
    /// Whether any tab is in the chevron menu.
    pub fn overflows(&self) -> bool {
        self.widths.iter().any(Option::is_none)
    }
}

/// Fit tabs of natural widths `naturals` (each at least `minimum` unless its
/// natural width is less) into `available`, keeping `selected` on the strip
/// and leaving [`CHEVRON`] for the chevron when any must move (§3.10).
pub fn fit(naturals: &[f32], minimum: f32, available: f32, selected: Option<usize>) -> Fit {
    fit_with_chevron(
        naturals,
        minimum,
        available,
        selected,
        crate::style::default_tokens().tabs_chevron as f32,
    )
}

fn fit_with_chevron(
    naturals: &[f32],
    minimum: f32,
    available: f32,
    selected: Option<usize>,
    chevron: f32,
) -> Fit {
    let floors: Vec<f32> = naturals.iter().map(|n| n.min(minimum)).collect();
    let mut shown: Vec<bool> = vec![true; naturals.len()];
    let total = |shown: &[bool], of: &[f32]| {
        shown
            .iter()
            .zip(of)
            .filter(|(s, _)| **s)
            .map(|(_, w)| w)
            .sum::<f32>()
    };
    let mut room = available;
    if total(&shown, &floors) > available {
        room = available - chevron;
        // The rightmost tabs go first, never the selected one.
        for index in (0..naturals.len()).rev() {
            if total(&shown, &floors) <= room {
                break;
            }
            if Some(index) != selected {
                shown[index] = false;
            }
        }
    }
    let widths = if total(&shown, naturals) <= room {
        naturals.to_vec()
    } else {
        let width = |cap: f32| -> Vec<f32> {
            naturals
                .iter()
                .zip(&floors)
                .map(|(n, f)| cap.min(*n).max(*f))
                .collect()
        };
        // The common cap, by bisection: the widths shrink monotonically with it.
        let (mut low, mut high) = (0.0_f32, naturals.iter().copied().fold(0.0, f32::max));
        for _ in 0..32 {
            let mid = (low + high) / 2.0;
            if total(&shown, &width(mid)) > room {
                high = mid
            } else {
                low = mid
            }
        }
        width(low)
    };
    Fit {
        widths: widths
            .into_iter()
            .zip(shown)
            .map(|(w, s)| s.then_some(w))
            .collect(),
    }
}

/// `text` laid out for a tab `width` wide whose natural padding is
/// `padding`: whole while the padding can give way to a third of itself,
/// else elided with "…". Returns the galley and whether the label was cut.
pub fn label(ui: &Ui, text: &str, font: FontId, width: f32, padding: f32) -> (Arc<Galley>, bool) {
    let painter = ui.painter();
    let whole = painter.layout_no_wrap(text.to_owned(), font.clone(), Color32::PLACEHOLDER);
    let room = width - padding / 3.0;
    if whole.size().x <= room {
        return (whole, false);
    }
    let mut job = LayoutJob::simple_singleline(text.to_owned(), font, Color32::PLACEHOLDER);
    job.wrap = TextWrapping::truncate_at_width(room.max(0.0));
    (painter.layout_job(job), true)
}

/// The "»" chevron in `rect` and its menu of `hidden` tabs (index and
/// label). Returns the index chosen from the menu.
pub fn chevron(ui: &mut Ui, id: Id, rect: Rect, hidden: &[(usize, String)]) -> Option<usize> {
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| {
        WidgetInfo::labeled(
            Role::Button,
            ui.is_enabled(),
            crate::strings::own("more-tabs"),
        )
    });
    let chrome = Chrome::of(ui.ctx());
    let p = &chrome.palette;
    let hot =
        response.hovered() || Popup::is_id_open(ui.ctx(), Popup::default_response_id(&response));
    if hot {
        let fill = p.hover.gamma_multiply(
            crate::chrome::Chrome::of(ui.ctx())
                .style
                .tabs_chevron_hover_alpha as f32,
        );
        ui.painter().rect_filled(
            rect.shrink2(vec2(
                crate::chrome::Chrome::of(ui.ctx())
                    .style
                    .tabs_chevron_inset_x as f32,
                crate::chrome::Chrome::of(ui.ctx())
                    .style
                    .tabs_chevron_inset_y as f32,
            )),
            chrome.metrics.radius_sm,
            fill,
        );
    }
    paint_icon(
        ui,
        Icon::ChevronsRight,
        rect.center(),
        crate::chrome::Chrome::of(ui.ctx()).style.icon_tiny as f32,
        if hot { p.text } else { p.text_dim },
    );
    let mut chosen = None;
    crate::menu::button_popup(ui, &response).show(|ui| {
        ui.set_min_width(
            crate::chrome::Chrome::of(ui.ctx())
                .style
                .tabs_chevron_menu_width as f32,
        );
        for (index, name) in hidden {
            if crate::selectable(ui, false, name).clicked() {
                chosen = Some(*index);
            }
        }
    });
    chosen
}

/// One document tab.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DocTab {
    /// The Pro title ("name @ zoom% (mode/bits)").
    pub title: String,
    /// The Studio name and meta ("mode/bits").
    pub name: String,
    pub meta: String,
    pub dirty: bool,
    /// A background job's progress, 0 to 1.
    pub progress: Option<f32>,
    /// A leading status marker: the turn, in radians, of the half-filled
    /// disc drawn before the name (see [`split_marker`]).
    pub marker: Option<f32>,
    /// This tab cannot be closed: no close box. Its room stays, so the name
    /// does not move when the tab becomes closable.
    pub fixed: bool,
}

/// The turn of the half-filled disc for a status glyph, or `None` when
/// `glyph` is not one. The shipped `contrast` icon is the right half filled,
/// which is ◑ as drawn; every other glyph is that icon turned a quarter or
/// half turn, clockwise on screen.
pub fn half_disc_turn(glyph: char) -> Option<f32> {
    match glyph {
        '\u{25D1}' => Some(0.0),             // ◑ right half
        '\u{25D3}' => Some(FRAC_PI_2),       // ◓ lower half
        '\u{25D0}' => Some(PI),              // ◐ left half
        '\u{25D2}' => Some(3.0 * FRAC_PI_2), // ◒ upper half
        _ => None,
    }
}

/// Splits a leading status glyph (a program's spinner) from its title: the
/// marker's turn and the rest of the title, with its leading spaces removed.
pub fn split_marker(title: &str) -> (Option<f32>, &str) {
    let mut chars = title.chars();
    match chars.next().and_then(half_disc_turn) {
        Some(turn) => (Some(turn), chars.as_str().trim_start()),
        None => (None, title),
    }
}

/// The room a tab's marker takes before its name, or zero without one.
fn marker_room(ui: &Ui, tab: &DocTab) -> f32 {
    if tab.marker.is_some() {
        (Chrome::of(ui.ctx()).style.tabs_marker as f32)
            + (Chrome::of(ui.ctx()).style.tabs_marker_gap as f32)
    } else {
        0.0
    }
}

/// What happened on a document strip this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DocEvents {
    /// A tab was clicked (or chosen from the chevron menu).
    pub selected: Option<usize>,
    /// A tab's close box was clicked.
    pub closed: Option<usize>,
    /// The index of the trailing action clicked this frame.
    pub action: Option<usize>,
}

/// An icon button at the right of a document tab strip.
pub struct DocAction<'a> {
    pub icon: Icon,
    pub tooltip: &'a str,
    pub enabled: bool,
    pub checked: bool,
}

/// The document strip across `ui`'s width: `tabs`, `selected` drawn as the
/// selected one, `drop_target` outlined for a drag in progress.
pub fn documents(
    ui: &mut Ui,
    id: Id,
    tabs: &[DocTab],
    selected: usize,
    drop_target: Option<usize>,
) -> DocEvents {
    strip(ui, id, tabs, selected, drop_target, false, &[])
}

/// An attached document strip with space reserved for trailing actions.
pub fn documents_with_actions(
    ui: &mut Ui,
    id: Id,
    tabs: &[DocTab],
    selected: usize,
    actions: &[DocAction<'_>],
) -> DocEvents {
    strip(ui, id, tabs, selected, None, true, actions)
}

fn strip(
    ui: &mut Ui,
    id: Id,
    tabs: &[DocTab],
    selected: usize,
    drop_target: Option<usize>,
    attached: bool,
    actions: &[DocAction<'_>],
) -> DocEvents {
    let chrome = Chrome::of(ui.ctx());
    let pro = is_strip(&chrome);
    let frame = if pro {
        Frame::new().fill(chrome.palette.tab_strip)
    } else {
        Frame::new()
            .fill(chrome.palette.canvas)
            .inner_margin(Margin {
                left: crate::chrome::Chrome::of(ui.ctx()).style.space_md.round() as i8,
                right: crate::chrome::Chrome::of(ui.ctx()).style.space_md.round() as i8,
                top: crate::chrome::Chrome::of(ui.ctx()).style.space_snug.round() as i8,
                bottom: if attached {
                    0
                } else {
                    crate::chrome::Chrome::of(ui.ctx()).style.space_sm.round() as i8
                },
            })
    };
    frame
        .show(ui, |ui| {
            let (strip, _) = ui.allocate_exact_size(
                vec2(
                    ui.available_width(),
                    crate::chrome::Chrome::of(ui.ctx()).style.row as f32,
                ),
                Sense::hover(),
            );
            let size = strip
                .height()
                .min(strip.width() / actions.len().max(1) as f32);
            let mut tabs_rect = strip;
            tabs_rect.max.x -= size * actions.len() as f32;
            let clip = ui.clip_rect();
            if !actions.is_empty() {
                ui.set_clip_rect(clip.intersect(tabs_rect));
            }
            let mut events = strip_tabs(
                ui,
                id,
                &chrome,
                tabs_rect,
                tabs,
                selected,
                drop_target,
                attached,
            );
            ui.set_clip_rect(clip);
            for (index, action) in actions.iter().enumerate() {
                let center = pos2(
                    tabs_rect.right() + size * (index as f32 + 0.5),
                    strip.center().y,
                );
                let rect = Rect::from_center_size(center, vec2(size, size));
                let mut button_ui =
                    ui.new_child(egui::UiBuilder::new().id_salt((id, index)).max_rect(rect));
                if button_ui
                    .add_enabled(
                        action.enabled,
                        IconButton::new(action.icon)
                            .size(size)
                            .selected(action.checked)
                            .tooltip(action.tooltip),
                    )
                    .clicked()
                {
                    events.action = Some(index);
                }
            }
            events
        })
        .inner
}

#[expect(
    clippy::too_many_arguments,
    reason = "the strip's inputs, called from one place"
)]
fn strip_tabs(
    ui: &mut Ui,
    id: Id,
    chrome: &Chrome,
    strip: Rect,
    tabs: &[DocTab],
    selected: usize,
    drop_target: Option<usize>,
    attached: bool,
) -> DocEvents {
    let pro = is_strip(chrome);
    let (pad, minimum, gap) = if pro {
        (
            crate::chrome::Chrome::of(ui.ctx()).style.tabs_pro_pad as f32,
            crate::chrome::Chrome::of(ui.ctx()).style.tabs_pro_min as f32,
            0.0,
        )
    } else {
        (
            crate::chrome::Chrome::of(ui.ctx()).style.tabs_studio_pad as f32,
            crate::chrome::Chrome::of(ui.ctx()).style.tabs_pro_min as f32,
            crate::chrome::Chrome::of(ui.ctx()).style.space_sm as f32,
        )
    };
    let body = crate::collection::body_font(ui);
    let name_font = if pro {
        body
    } else {
        crate::fonts::bound(ui.ctx(), crate::fonts::medium(body.size))
    };
    let chrome = crate::chrome::Chrome::of(ui.ctx());
    let meta_font = FontId::new(
        chrome.style.text_caption as f32 * chrome.text_scale,
        FontFamily::Proportional,
    );
    let painter = ui.painter();
    let text_width = |text: &str, font: &FontId| {
        painter
            .layout_no_wrap(text.to_owned(), font.clone(), Color32::PLACEHOLDER)
            .size()
            .x
    };
    let names: Vec<String> = tabs
        .iter()
        .map(|t| {
            let base = if pro { &t.title } else { &t.name };
            if t.dirty {
                format!("{base}{DIRTY}")
            } else {
                base.clone()
            }
        })
        .collect();
    let naturals: Vec<f32> = tabs
        .iter()
        .zip(&names)
        .map(|(t, name)| {
            let meta = if pro || t.meta.is_empty() {
                0.0
            } else {
                crate::chrome::Chrome::of(ui.ctx()).style.space_sm as f32
                    + text_width(&t.meta, &meta_font)
            };
            text_width(name, &name_font) + meta + pad + gap + marker_room(ui, t)
        })
        .collect();
    let fit = fit_with_chevron(
        &naturals,
        minimum + gap,
        strip.width(),
        Some(selected),
        Chrome::of(ui.ctx()).style.tabs_chevron as f32,
    );
    let mut events = DocEvents::default();
    let mut x = strip.left();
    let mut hidden = Vec::new();
    for (index, (tab, width)) in tabs.iter().zip(&fit.widths).enumerate() {
        let Some(width) = *width else {
            hidden.push((index, names[index].clone()));
            continue;
        };
        let rect = Rect::from_min_size(pos2(x, strip.top()), vec2(width - gap, strip.height()));
        x += width;
        let tab_events = doc_tab(
            ui,
            id.with(index),
            chrome,
            rect,
            tab,
            &names[index],
            (&name_font, &meta_font),
            index == selected,
            attached,
        );
        if tab_events.0 {
            events.selected = Some(index);
        }
        if tab_events.1 {
            events.closed = Some(index);
        }
        if drop_target == Some(index) {
            let corner = if pro { 0 } else { chrome.metrics.radius_sm };
            ui.painter().rect_stroke(
                rect,
                corner,
                Stroke::new(
                    crate::chrome::Chrome::of(ui.ctx()).style.tabs_drop_outline as f32,
                    if index == selected {
                        chrome.palette.accent_text
                    } else {
                        chrome.palette.accent
                    },
                ),
                StrokeKind::Inside,
            );
        }
    }
    if fit.overflows() {
        let rect = Rect::from_min_size(
            pos2(x, strip.top()),
            vec2(
                crate::chrome::Chrome::of(ui.ctx()).style.tabs_chevron as f32,
                strip.height(),
            ),
        );
        if let Some(index) = chevron(ui, id.with("overflow"), rect, &hidden) {
            events.selected = Some(index);
        }
    }
    events
}

/// Whether the style draws document tabs as a flush strip (Pro) rather than
/// as cards.
fn is_strip(chrome: &Chrome) -> bool {
    chrome.style.document_tabs == DocumentTabs::Strip
}

/// One document tab in `rect`: (clicked, close clicked).
#[expect(
    clippy::too_many_arguments,
    reason = "one tab's inputs, called from one place"
)]
fn doc_tab(
    ui: &mut Ui,
    id: Id,
    chrome: &Chrome,
    rect: Rect,
    tab: &DocTab,
    name: &str,
    (name_font, meta_font): (&FontId, &FontId),
    selected: bool,
    attached: bool,
) -> (bool, bool) {
    let (p, pro) = (&chrome.palette, is_strip(chrome));
    let (close_size, close_from_right, close_icon) = if pro {
        (
            crate::chrome::Chrome::of(ui.ctx()).style.tabs_pro_close as f32,
            crate::chrome::Chrome::of(ui.ctx())
                .style
                .tabs_pro_close_from_right as f32,
            crate::chrome::Chrome::of(ui.ctx()).style.icon_tiny as f32,
        )
    } else {
        (
            crate::chrome::Chrome::of(ui.ctx()).style.tabs_studio_close as f32,
            crate::chrome::Chrome::of(ui.ctx())
                .style
                .tabs_studio_close_from_right as f32,
            crate::chrome::Chrome::of(ui.ctx()).style.icon_tiny as f32,
        )
    };
    let close_rect = Rect::from_center_size(
        pos2(rect.right() - close_from_right, rect.center().y),
        vec2(close_size, close_size),
    );
    let mut select_rect = rect;
    if tab.fixed {
        select_rect.max.x = close_rect.left().clamp(rect.left(), rect.right());
    }
    let response = ui.interact(select_rect, id, Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::Button, ui.is_enabled(), selected, name));
    let close = (!tab.fixed).then(|| {
        let close = ui.interact(close_rect, id.with("close"), Sense::click());
        close.widget_info(|| {
            WidgetInfo::labeled(
                Role::Button,
                ui.is_enabled(),
                crate::strings::own_with("close-document", &[("name", name)]),
            )
        });
        close
    });
    let close_hovered = close.as_ref().is_some_and(egui::Response::hovered);
    let hovered = response.hovered() || close_hovered;
    let ppp = ui.pixels_per_point();
    let painter = ui.painter();
    let radius = if pro { 0 } else { chrome.metrics.radius_sm };
    let (idle, surface) = if pro {
        (p.text_faint, p.tab_strip)
    } else {
        (p.text_dim, p.canvas)
    };
    let selection = selected.then(|| {
        use design::roles::from_bytes;
        let pair = crate::button::control_selection(ui.ctx());
        let key = Id::unique(("document-selection", pair.fill.to_srgba8(), idle, surface));
        ui.ctx().data_mut(|data| {
            *data.get_temp_mut_or_insert_with(key, || {
                pair.beside(from_bytes(idle.to_array()), from_bytes(surface.to_array()))
            })
        })
    });
    if let Some(selection) = selection {
        let corner = if attached {
            egui::CornerRadius {
                nw: radius,
                ne: radius,
                sw: 0,
                se: 0,
            }
        } else {
            radius.into()
        };
        painter.rect_filled(rect, corner, crate::style::colour(selection.fill));
        if chrome.high_contrast {
            let hairline = chrome.style.hairline_width as f32;
            // An attached tab opens into the body below: no bottom edge. Stroke
            // a rect that runs past the bottom and clip it to the tab.
            let (outline, clip) = if attached {
                let mut open = rect;
                open.max.y += hairline + 1.0 / ppp;
                (open, rect)
            } else {
                (rect, rect.expand(hairline))
            };
            painter
                .with_clip_rect(clip.intersect(painter.clip_rect()))
                .rect_stroke(
                    outline,
                    corner,
                    Stroke::new(hairline, p.separator),
                    StrokeKind::Inside,
                );
        }
    } else if hovered {
        let alpha = if pro {
            crate::chrome::Chrome::of(ui.ctx())
                .style
                .tabs_pro_hover_alpha as f32
        } else {
            crate::chrome::Chrome::of(ui.ctx())
                .style
                .tabs_studio_hover_alpha as f32
        };
        painter.rect_filled(rect, radius, p.hover.gamma_multiply(alpha));
    }
    let left = if pro {
        crate::chrome::Chrome::of(ui.ctx()).style.space_roomy as f32
    } else {
        crate::chrome::Chrome::of(ui.ctx()).style.space_roomy as f32
    };
    let lead = marker_room(ui, tab);
    let text_room = close_rect.left() - (rect.left() + left + lead);
    let (galley, cut) = label(ui, name, name_font.clone(), text_room, 0.0);
    let ink = selection.map_or(idle, |pair| crate::style::colour(pair.ink));
    if let Some(turn) = tab.marker {
        // A ring with a solid half-disc inside it, touching the ring's inner edge
        // (no gap). The half is turned in place; the ring never moves.
        let centre = pos2(
            rect.left() + left + crate::chrome::Chrome::of(ui.ctx()).style.tabs_marker as f32 / 2.0,
            rect.center().y,
        )
        .round_to_pixels(ppp);
        let scale = crate::chrome::Chrome::of(ui.ctx()).style.tabs_marker as f32 / 24.0;
        let ring = 10.0 * scale;
        let stroke = 2.0 * scale;
        painter.circle_stroke(centre, ring, Stroke::new(stroke, ink));
        let inner = ring - stroke / 2.0;
        let steps = 16;
        let mut points = Vec::with_capacity(steps + 2);
        points.push(centre);
        for step in 0..=steps {
            let angle = -FRAC_PI_2 + turn + PI * step as f32 / steps as f32;
            points.push(centre + vec2(angle.cos(), angle.sin()) * inner);
        }
        painter.add(Shape::convex_polygon(points, ink, Stroke::NONE));
    }
    let name_at = pos2(
        rect.left() + left + lead,
        rect.center().y - galley.size().y / 2.0,
    )
    .round_to_pixels(ppp);
    let name_right = name_at.x + galley.size().x;
    painter.galley(name_at, galley, ink);
    if !pro && !tab.meta.is_empty() && !cut {
        let meta_ink = if selected { ink } else { p.text_faint };
        let meta = painter.layout_no_wrap(tab.meta.clone(), meta_font.clone(), meta_ink);
        if name_right + crate::chrome::Chrome::of(ui.ctx()).style.space_sm as f32 + meta.size().x
            <= close_rect.left()
        {
            let at = pos2(
                name_right + crate::chrome::Chrome::of(ui.ctx()).style.space_sm as f32,
                rect.center().y - meta.size().y / 2.0,
            )
            .round_to_pixels(ppp);
            painter.galley(at, meta, meta_ink);
        }
    }
    if close_hovered && (!pro || selected) {
        painter.rect_filled(
            close_rect,
            crate::chrome::Chrome::of(ui.ctx()).style.control_radius as f32,
            p.hover,
        );
    }
    if let Some(progress) = tab.progress {
        let line = Rect::from_min_size(
            rect.left_bottom()
                - vec2(
                    0.0,
                    crate::chrome::Chrome::of(ui.ctx()).style.tabs_progress as f32,
                ),
            vec2(
                rect.width() * progress.clamp(0.0, 1.0),
                crate::chrome::Chrome::of(ui.ctx()).style.tabs_progress as f32,
            ),
        );
        painter.rect_filled(line, Chrome::of(ui.ctx()).style.square_radius, p.accent);
    }
    if close.is_some() {
        let close_ink = if close_hovered {
            p.text
        } else if selected {
            ink
        } else {
            p.text_faint
        };
        paint_icon(ui, Icon::X, close_rect.center(), close_icon, close_ink);
    }
    let response = if cut {
        response.with_tooltip(name)
    } else {
        response
    };
    (
        response.clicked(),
        close.is_some_and(|close| close.clicked()),
    )
}

// Adapted from craft-libs crates/ui-widgets/src/choice/segmented.rs @60f7753d93f0093503759d4dd3900073106fa601
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)
/// A segment in a group of mutually exclusive choices.
pub fn segment(ui: &mut Ui, selected: bool, name: &str) -> egui::Response {
    let chrome = crate::chrome::Chrome::of(ui.ctx());
    let style = &chrome.style;
    let pad = (style.space_md + style.space_xs) as f32;
    let button = egui::Button::selectable(selected, name)
        .min_size(egui::vec2(0.0, style.control_small as f32));
    let response = ui
        .scope(|ui| {
            ui.spacing_mut().button_padding.x = pad;
            ui.add(button)
        })
        .inner;
    if response.has_focus() && response.enabled() {
        crate::chrome::control_focus_ring(ui, response.rect, style.control_radius as f32, &chrome);
    }
    response
}

/// A text tab with an underline for the active page.
pub fn page_tab(ui: &mut Ui, selected: bool, name: &str) -> egui::Response {
    let chrome = crate::chrome::Chrome::of(ui.ctx());
    let style = &chrome.style;
    let p = &chrome.palette;
    let font = egui::TextStyle::Button.resolve(ui.style());
    let pad = style.space_md as f32;
    let mut job = egui::text::LayoutJob::single_section(
        name.to_owned(),
        egui::TextFormat::simple(font, egui::Color32::PLACEHOLDER),
    );
    let width = if ui.layout().main_wrap {
        ui.max_rect().width()
    } else {
        ui.available_width()
    };
    job.wrap = egui::text::TextWrapping::truncate_at_width((width - 2.0 * pad).max(0.0));
    let galley = ui.painter().layout_job(job);
    let size = egui::vec2(
        (galley.size().x + 2.0 * pad).min(width),
        (style.row as f32).max(galley.size().y),
    );
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let ink = if selected || response.hovered() {
        p.text
    } else {
        p.text_dim
    };
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, style.control_radius as f32, p.hover);
    }
    let elided = galley.elided;
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, ink);
    if selected {
        let y = rect.bottom() - style.tabs_progress as f32 / 2.0;
        ui.painter().hline(
            rect.x_range().shrink(pad),
            y,
            egui::Stroke::new(style.tabs_progress as f32, p.accent),
        );
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Tab, ui.is_enabled(), selected, name)
    });
    if response.has_focus() && response.enabled() {
        crate::chrome::control_focus_ring(ui, rect, style.control_radius as f32, &chrome);
    }
    if elided {
        response.with_tooltip(name)
    } else {
        response
    }
}

/// The installed value of the former `CHEVRON` constant.
pub fn chevron_of(ctx: &egui::Context) -> f32 {
    crate::chrome::Chrome::of(ctx).style.tabs_chevron as f32
}

/// The installed value of the former `STRIP` constant.
pub fn strip_of(ctx: &egui::Context) -> f32 {
    crate::chrome::Chrome::of(ctx).style.row as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_tab_fits_the_remaining_strip() {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(240., 100.),
                )),
                ..Default::default()
            },
            |ui| {
                ui.horizontal(|ui| {
                    page_tab(ui, false, "First tab");
                    let right = ui.available_rect_before_wrap().right();
                    let tab = page_tab(ui, true, "A very long translation of the second tab");
                    assert!(
                        tab.rect.right() <= right + 0.5,
                        "{:?} runs past {right}",
                        tab.rect
                    );
                });
            },
        );
        assert!(output.shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::Text(text) if text.galley.elided
        )));
        output.textures_delta.clear();
    }

    #[test]
    fn status_glyphs_split_off_as_turns() {
        assert_eq!(split_marker("\u{25D1} build"), (Some(0.0), "build"));
        assert_eq!(split_marker("\u{25D0}  build"), (Some(PI), "build"));
        assert_eq!(split_marker("\u{25D3} build"), (Some(FRAC_PI_2), "build"));
        assert_eq!(
            split_marker("\u{25D2} build"),
            (Some(3.0 * FRAC_PI_2), "build")
        );
    }

    #[test]
    fn other_titles_keep_their_text() {
        assert_eq!(split_marker("build"), (None, "build"));
        assert_eq!(split_marker("\u{25A1} build"), (None, "\u{25A1} build"));
        assert_eq!(split_marker(""), (None, ""));
    }

    #[test]
    fn tabs_that_fit_keep_their_natural_widths() {
        let fit = fit(&[60.0, 80.0], 40.0, 200.0, Some(0));
        assert_eq!(fit.widths, vec![Some(60.0), Some(80.0)]);
        assert!(!fit.overflows());
    }

    #[test]
    fn the_widest_shrink_first_to_a_common_cap() {
        let fit = fit(&[50.0, 100.0, 150.0], 40.0, 240.0, Some(0));
        let widths: Vec<f32> = fit.widths.iter().map(|w| w.unwrap().round()).collect();
        assert_eq!(widths, [50.0, 95.0, 95.0], "50 + 2 x 95 = 240");
    }

    #[test]
    fn tabs_never_shrink_below_their_floor_and_then_overflow() {
        // Four 40 pt floors need 160; 130 leaves 112 after the chevron.
        let fit = fit(&[90.0, 90.0, 90.0, 90.0], 40.0, 130.0, Some(3));
        assert_eq!(fit.widths.iter().filter(|w| w.is_some()).count(), 2);
        assert!(fit.widths[3].is_some(), "the selected tab stays");
        assert!(fit.widths.iter().flatten().all(|w| *w >= 40.0));
        assert!(
            fit.widths.iter().flatten().sum::<f32>()
                <= 130.0 - crate::style::default_tokens().tabs_chevron as f32 + 0.01
        );
    }

    /// The fill marks the selected tab; high contrast adds the outline.
    #[test]
    fn the_selected_document_tab_has_an_outline_in_high_contrast_only() {
        use design::Contrast::{High, Normal};
        for (contrast, wanted) in [(Normal, 0), (High, 1)] {
            let ctx = egui::Context::default();
            let theme = crate::Theme::for_context(design::DesignContext {
                contrast,
                ..Default::default()
            });
            crate::install(&ctx, &theme);
            let tabs = ["one", "two"].map(|name| DocTab {
                title: name.into(),
                name: name.into(),
                ..Default::default()
            });
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                documents(ui, Id::unique("tabs"), &tabs, 0, None);
            });
            out.textures_delta.clear();
            let outlines = out
                .shapes
                .iter()
                .filter(|s| matches!(&s.shape, egui::Shape::Rect(r) if !r.stroke.is_empty()))
                .count();
            assert_eq!(outlines, wanted, "{contrast:?}");
        }
    }

    #[test]
    fn a_narrow_natural_width_is_its_own_floor() {
        let fit = fit(&[30.0, 200.0], 40.0, 100.0, None);
        assert_eq!(fit.widths[0], Some(30.0));
    }
}
