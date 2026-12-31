// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Modal dialogs (chrome specification §3.13, §3.21).
//!
//! To AccessKit a dialog is one node of role Dialog, modal, labelled with
//! its title, with the title, body and buttons inside it.
//!
//! A modal uses scheme chrome for its flat title strip, card for its
//! body and the scheme scrim behind it. Its close button acts like Escape.
//! The body and right-aligned actions share the same horizontal inset.
//!
//! It opens centred, then keeps its top-left where it is, so a body that
//! grows extends down and right; dragging the title row moves it, kept on
//! screen. Esc cancels (the topmost dialog only, and only while no popup is
//! open); Enter runs the default button while no widget had keyboard focus
//! when the frame began (a focused button or field takes Enter itself).
//! Page Up, Page Down, Home and End scroll a body that outgrows the window,
//! unless the focused control uses them.
//!
//! **Button order.** Windows puts the default first. Linux and macOS put it
//! last, with Cancel beside it and the alternates further left. Buttons are
//! laid out left to right, so Tab follows reading order.

use crate::button::{PushButton, paint_icon};
use crate::chrome::Chrome;
use crate::icons::Icon;
use crate::tooltip::TooltipResponse;
use egui::{
    Align2, Area, Color32, Context, Id, Key, Label, Modal, Modifiers, Order, Pos2, Rangef,
    RichText, Sense, Ui, UiKind, Vec2, os::OperatingSystem,
};

/// What a dialog button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// The default action: the primary button, run by Enter.
    Default,
    /// Run by Esc.
    Cancel,
    /// An alternate ("Apply", "No").
    Other,
}

/// One dialog button.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub label: String,
    pub role: Role,
    pub enabled: bool,
    /// Destructive choices are never activated by Enter.
    pub destructive: bool,
    /// Explanation offered by a disabled choice.
    pub disabled_reason: Option<String>,
}

impl Choice {
    pub fn new(label: impl Into<String>, role: Role) -> Self {
        Self {
            label: label.into(),
            role,
            enabled: true,
            destructive: false,
            disabled_reason: None,
        }
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn destructive(mut self, destructive: bool) -> Self {
        self.destructive = destructive;
        self
    }

    pub fn disabled_reason(mut self, reason: Option<String>) -> Self {
        self.disabled_reason = reason;
        self
    }

    fn button(&self) -> PushButton {
        match self.role {
            Role::Default => PushButton::primary(&self.label),
            Role::Cancel | Role::Other => PushButton::secondary(&self.label),
        }
    }

    /// Draw a choice outside the standard footer, with identical activation
    /// and refusal semantics (for example in a scrolling command list).
    pub fn show(&self, ui: &mut Ui, min_width: f32) -> egui::Response {
        self.show_button(ui, self.button().min_width(min_width))
    }

    fn show_button(&self, ui: &mut Ui, button: PushButton) -> egui::Response {
        // Native button activation may consume Enter while drawing, so keep
        // its presence before the button processes keyboard input.
        let enter = self.destructive && ui.input(|i| i.key_pressed(Key::Enter));
        let response = ui.add_enabled(self.enabled, button);
        ui.ctx()
            .data_mut(|d| d.insert_temp(response.id.with("destructive-enter"), enter));
        if let Some(reason) = &self.disabled_reason {
            ui.ctx()
                .accesskit_node_builder(response.id, |node| node.set_description(reason.clone()));
            response.with_disabled_tooltip(reason)
        } else {
            response
        }
    }

    pub fn activated(&self, ui: &Ui, response: &egui::Response) -> bool {
        response.clicked()
            && !(self.destructive
                && ui
                    .ctx()
                    .data(|d| d.get_temp::<bool>(response.id.with("destructive-enter")))
                    .unwrap_or(false))
    }
}

/// Choice indices in the platform's reading order.
// Adapted from craft-libs crates/ui-panels/src/sections/footer.rs @60f7753d93f0093503759d4dd3900073106fa601
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)
pub fn order(choices: &[Choice], os: OperatingSystem) -> Vec<usize> {
    let windows = os == OperatingSystem::Windows;
    let mut indices: Vec<_> = (0..choices.len()).collect();
    indices.sort_by_key(|&i| {
        let choice = &choices[i];
        match (windows, choice.role, choice.destructive) {
            (true, Role::Default, _) | (false, Role::Other, false) => 0,
            (false, Role::Default, _) => 3,
            (_, _, true) => 1,
            (_, Role::Cancel, false) => 2,
            (true, Role::Other, false) => 3,
        }
    });
    indices
}

/// What happened in a dialog this frame.
pub struct DialogResponse<R> {
    pub inner: R,
    /// The index (into the choices given) of the button chosen by click,
    /// Enter or Esc.
    pub chosen: Option<usize>,
    /// Esc on a dialog with no Cancel button.
    pub dismissed: bool,
    /// The dialog's frame.
    pub rect: egui::Rect,
    /// Native button rectangles, keyed by the supplied choice index.
    pub buttons: Vec<(usize, egui::Rect)>,
    /// Native focus targets, in supplied choice order.
    pub button_ids: Vec<(usize, Id)>,
}

/// Where a dialog sits: unplaced until it has been shown centred once.
#[derive(Clone, Copy, Debug, Default)]
struct Placement {
    at: Option<Pos2>,
    shown: bool,
    /// The frame it was last drawn in: a gap means it has been closed since.
    last_frame: u64,
    opened_at: Option<std::time::Instant>,
}

/// Put the scroll area shown on `ui` with this salt back at its top and at
/// rest, for a dialog that opens again. egui keeps the offset and the speed by
/// id, and `ScrollArea::scroll_offset` replaces only the offset.
pub fn rewind(ui: &Ui, salt: impl egui::AsIdSalt) {
    // The same id as `ScrollArea` makes, which hashes its salt first.
    let id = ui.make_persistent_id(egui::IdSalt::new(salt));
    egui::scroll_area::State::default().store(ui.ctx(), id);
}

/// Makes contents that scroll fill `width`, so the wheel works beside short
/// rows and the bar sits at the edge. `available` is the width outside the
/// scroll area. Call it after drawing the contents.
pub fn fill_scrolled(ui: &mut Ui, viewport: egui::Rect, available: f32, width: f32) {
    if ui.min_size().y > viewport.height() {
        let bar = available - viewport.width();
        ui.set_min_width((width - bar).max(0.0));
    }
}

/// Lets Page Up, Page Down, Home and End scroll the contents of a scroll area
/// in the topmost dialog. Call it last in the area, with the area's viewport:
/// the focused control and any area inside have then taken the keys they use.
/// A key that can't move this area is left for the one around it, and so is
/// every key while this area is scrolled out of sight.
pub fn page_keys(ui: &Ui, viewport: egui::Rect) {
    let room = ui.min_size().y - viewport.height();
    if room <= 0.0
        || !ui.is_enabled()
        || !ui.clip_rect().is_positive()
        || egui::Popup::is_any_open(ui.ctx())
        || ui.memory(|m| m.top_modal_layer()) != Some(ui.layer_id())
    {
        return;
    }
    let from = viewport.top();
    let page = viewport.height() * 0.9;
    // A text field moves its caret with Home and End, but doesn't consume them.
    let in_text = ui.ctx().text_edit_focused();
    let mut to = from;
    for (key, target) in [
        (Key::PageUp, from - page),
        (Key::PageDown, from + page),
        (Key::Home, 0.0),
        (Key::End, room),
    ] {
        let target = target.clamp(0.0, room);
        if (in_text && matches!(key, Key::Home | Key::End)) || (target - from).abs() < 0.5 {
            continue;
        }
        // `consume_key` would take the key with Shift or Alt too.
        let pressed = |event: &egui::Event| {
            matches!(event, egui::Event::Key { key: k, pressed: true, modifiers, .. }
                if *k == key && modifiers.is_none())
        };
        let taken = ui.input_mut(|i| {
            let count = i.events.len();
            i.events.retain(|event| !pressed(event));
            i.events.len() < count
        });
        if taken {
            to = target;
        }
    }
    if to != from {
        // egui's delta is the way the contents move, not the offset.
        ui.scroll_with_delta_animation(
            egui::vec2(0.0, from - to),
            egui::style::ScrollAnimation::none(),
        );
    }
}

/// A modal dialog.
pub struct Dialog {
    id: Id,
    title: String,
    width: Option<Rangef>,
    /// The body's size when the person may resize it: (default, minimum).
    /// The size is kept by egui for the id, so it is remembered while the
    /// app runs. None keeps the fixed width range.
    resize: Option<(Vec2, Vec2)>,
    choices: Vec<Choice>,
    enabled: bool,
    quick_entrance: bool,
}

impl Dialog {
    pub fn new(id: impl Into<Id>, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            width: None,
            resize: None,
            choices: Vec::new(),
            enabled: true,
            quick_entrance: false,
        }
    }

    /// A wider range, for complex dialogs (600) or a new-document one (800).
    pub fn width(mut self, width: Rangef) -> Self {
        self.width = Some(width);
        self
    }

    /// The body can be resized from its bottom-right corner, starting at
    /// `default` and never below `min`. Replaces the fixed width range.
    pub fn resizable(mut self, default: Vec2, min: Vec2) -> Self {
        self.resize = Some((default, min));
        self
    }

    /// The buttons, default first.
    pub fn buttons(mut self, choices: Vec<Choice>) -> Self {
        self.choices = choices;
        self
    }

    /// Suspend this dialog while a child dialog is open above it.
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Use the short entrance timing shared with menus.
    pub fn quick_entrance(mut self, quick: bool) -> Self {
        self.quick_entrance = quick;
        self
    }

    /// Forget where the dialog was, so it opens centred next time. Its body
    /// opens at the top with or without this.
    pub fn reset(ctx: &Context, id: impl Into<Id>) {
        ctx.data_mut(|d| d.remove::<Placement>(id.into()));
    }

    pub fn show<R>(self, ctx: &Context, body: impl FnOnce(&mut Ui) -> R) -> DialogResponse<R> {
        self.show_with_choices(ctx, |ui, _| body(ui))
    }

    /// The body may update choice validity after editing a local draft and
    /// before the footer is drawn in this same pass.
    pub fn show_with_choices<R>(
        self,
        ctx: &Context,
        body: impl FnOnce(&mut Ui, &mut [Choice]) -> R,
    ) -> DialogResponse<R> {
        let Self {
            id,
            title,
            width,
            resize,
            mut choices,
            enabled,
            quick_entrance,
        } = self;
        let chrome = Chrome::of(ctx);
        let tokens = &chrome.style;
        let pad = tokens.space_md.round() as i8;
        let compact = ctx.content_rect().width() < 640.0 || ctx.content_rect().height() < 480.0;
        // Resizable bodies such as the chooser need room for two scrolling
        // regions. Keep the normal insets on content-sized dialogs so their
        // outside scroll area does not shift a fixed footer.
        let tight = compact && resize.is_some();
        let edge = 2.0
            * if tight {
                tokens.space_md
            } else {
                tokens.space_lg
            } as f32;
        let frame = egui::Frame::popup(&ctx.global_style())
            .inner_margin(egui::Margin {
                left: pad,
                right: pad,
                top: 0,
                bottom: pad,
            })
            .fill(chrome.palette.card)
            .stroke(egui::Stroke::new(
                tokens.hairline_width as f32,
                chrome.palette.card_border,
            ))
            .corner_radius(tokens.control_radius);
        let mut width = width.unwrap_or(Rangef {
            min: tokens.dialog_min_width as f32,
            max: tokens.dialog_max_width as f32,
        });
        if compact {
            let available = (ctx.content_rect().width() - edge).max(0.0);
            width.max = width.max.min(available);
            width.min = width.min.min(width.max);
        }
        let mut place: Placement = ctx.data(|d| d.get_temp(id)).unwrap_or_default();
        let frame_nr = ctx.cumulative_frame_nr();
        let opening = !place.shown || frame_nr > place.last_frame + 1;
        let mut area = Area::new(id)
            .accessible_name(title.clone())
            .kind(UiKind::Modal)
            .sense(Sense::hover())
            .order(Order::Foreground)
            .fade_in(!quick_entrance)
            .interactable(true);
        area = match place.at {
            Some(at) => area.fixed_pos(at),
            None => area.anchor(
                Align2::CENTER_CENTER,
                Vec2::new(0.0, tokens.dialog_centre_drop as f32),
            ),
        };
        let os = ctx.os();
        // Read before the body draws: a text or value field gives up focus
        // on Enter without consuming it, so after the body nothing looks
        // focused and the key would run the default button too.
        let focused_before = ctx.memory(|m| m.focused());
        let mut chosen = None;
        let mut buttons = Vec::new();
        let mut button_ids = Vec::new();
        let mut title_drag = Vec2::ZERO;
        let mut close_clicked = false;
        // Measure the short entrance in wall time. After a slow frame or a
        // pause between paints, the next frame draws at the current opacity.
        let duration =
            f64::from(ctx.global_style().animation_time).min(motion::scene::MENU_DURATION_S);
        let opacity = if quick_entrance && duration > 0.0 {
            let opened_at = place.opened_at.get_or_insert_with(std::time::Instant::now);
            let progress = (opened_at.elapsed().as_secs_f64() / duration).min(1.0) as f32;
            if progress < 1.0 {
                ctx.request_repaint();
            }
            egui::emath::easing::quadratic_out(progress)
        } else {
            1.0
        };
        let modal = Modal::new(id)
            .area(area)
            .frame(frame.multiply_with_opacity(opacity))
            .backdrop_color(if enabled {
                chrome.palette.scrim.gamma_multiply(opacity)
            } else {
                Color32::TRANSPARENT
            })
            .show(ctx, |ui| {
                ui.multiply_opacity(opacity);
                if !enabled {
                    ui.disable();
                }
                ctx.accesskit_node_builder(id, |node| node.set_modal());
                if resize.is_none() {
                    ui.set_min_width(width.min);
                    ui.set_max_width(width.max);
                }
                // The title spans the measured body, including a resized chooser.
                let title_font = crate::fonts::bound(
                    ctx,
                    crate::fonts::heading(chrome.style.text_title as f32 * chrome.text_scale),
                );
                // The installed token already includes accessibility and interface scaling.
                let line_height = ui.fonts_mut(|fonts| fonts.row_height(&title_font));
                let title_height = (tokens.row as f32).max(line_height + f32::from(pad));
                let (_, title_slot) = ui.allocate_space(egui::vec2(0.0, title_height));
                let region_gap = if tight {
                    tokens.space_sm
                } else {
                    tokens.space_md + tokens.space_sm
                } as f32;
                ui.add_space(region_gap - ui.spacing().item_spacing.y);
                // Reserve the title, wrapped footer and modal margins before
                // sizing the body. A small viewport must clamp both bounds:
                // egui::Resize cannot accept a minimum above its maximum.
                let footer = if choices.is_empty() {
                    0.0
                } else {
                    region_gap + Footer::measure(ui, &choices).height()
                };
                let vertical = title_height + region_gap + footer + f32::from(pad);
                let body_max =
                    (ctx.content_rect().size() - egui::vec2(edge, vertical + edge)).max(Vec2::ZERO);
                let body = |ui: &mut Ui| {
                    let mut font = egui::TextStyle::Body.resolve(ui.style());
                    font.size = tokens.text_small as f32 * chrome.text_scale;
                    ui.style_mut()
                        .text_styles
                        .insert(egui::TextStyle::Body, font);
                    ui.spacing_mut().item_spacing.y = tokens.space_sm as f32;
                    // A resizable body is given its size, which leaves room for
                    // the buttons. Any other scrolls when it outgrows the window.
                    if resize.is_some() && !compact {
                        return body(ui, &mut choices);
                    }
                    let salt = id.with("scrolled-body");
                    if opening {
                        rewind(ui, salt);
                    }
                    egui::ScrollArea::new([compact, true])
                        .id_salt(salt)
                        .max_height(body_max.y)
                        // The dialog may have been shorter when last drawn.
                        .min_scrolled_height(if compact { 0.0 } else { body_max.y })
                        .min_scrolled_width(0.0)
                        .auto_shrink(resize.is_none())
                        .show_viewport(ui, |ui, viewport| {
                            if compact {
                                ui.set_max_height(body_max.y);
                                // Only a resizable body may fill the window. Any
                                // other wraps at the width of its dialog.
                                if resize.is_some() {
                                    ui.set_max_width(body_max.x);
                                }
                            } else {
                                // The bar sits at the edge of the dialog, not of a
                                // short line, and a focus ring keeps its top edge.
                                ui.set_min_width(width.min - ui.spacing().scroll.allocated_width());
                                let clip = ui.clip_rect().expand2(egui::vec2(0.0, 3.0));
                                ui.set_clip_rect(clip);
                            }
                            let inner = body(ui, &mut choices);
                            page_keys(ui, viewport);
                            inner
                        })
                        .inner
                };
                let inner = match resize {
                    Some((default, min)) => {
                        // The body keeps the size the person left it at, up to
                        // most of the window; the buttons stay below it.
                        let max = (ui.ctx().content_rect().size()
                            * crate::chrome::Chrome::of(ctx).style.dialog_resize_max_share as f32)
                            .min(body_max);
                        egui::Resize::default()
                            .id_salt(id.with("size"))
                            .default_size(default.min(max))
                            .min_size(min.min(max))
                            .max_size(max)
                            .show(ui, body)
                    }
                    None => body(ui),
                };
                if !choices.is_empty() {
                    ui.add_space(region_gap - ui.spacing().item_spacing.y);
                    chosen = button_row(ui, &choices, os, &mut buttons, &mut button_ids);
                }
                let row = egui::Rect::from_min_max(
                    egui::pos2(ui.min_rect().left() - f32::from(pad), title_slot.top()),
                    egui::pos2(ui.min_rect().right() + f32::from(pad), title_slot.bottom()),
                );
                (title_drag, close_clicked) = title_strip(ui, id, row, &title, title_font, &chrome);
                inner
            });
        let rect = modal.response.rect;
        if place.shown || place.at.is_some() {
            let screen = ctx.content_rect();
            let at = place.at.unwrap_or(rect.min) + title_drag;
            let max = (screen.max - rect.size()).max(screen.min);
            place.at = Some(at.clamp(screen.min, max));
        }
        place.shown = true;
        place.last_frame = frame_nr;
        ctx.data_mut(|d| d.insert_temp(id, place));

        let mut dismissed = false;
        if enabled && modal.is_top_modal && !modal.any_popup_open {
            let find = |role: Role| {
                choices.iter().position(|c| {
                    c.role == role && c.enabled && (role != Role::Default || !c.destructive)
                })
            };
            // egui can report a focused click without consuming the key.
            // Consume the title action before considering the footer default.
            let close_key = focused_before == Some(id.with("close"))
                && ctx.input_mut(|i| {
                    let enter = i.consume_key(Modifiers::NONE, Key::Enter);
                    let space = i.consume_key(Modifiers::NONE, Key::Space);
                    enter || space
                });
            if close_clicked
                || close_key
                || (chosen.is_none()
                    && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)))
            {
                chosen = find(Role::Cancel);
                dismissed = chosen.is_none();
            } else if chosen.is_none()
                && focused_before.is_none()
                && ctx.memory(|m| m.focused().is_none())
                && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter))
            {
                chosen = find(Role::Default);
            }
        }
        DialogResponse {
            inner: modal.inner,
            chosen,
            dismissed,
            rect,
            buttons,
            button_ids,
        }
    }
}

// Adapted from craft-libs crates/ui-panels/src/dialog/frame.rs @60f7753d93f0093503759d4dd3900073106fa601
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)
fn title_strip(
    ui: &mut Ui,
    id: Id,
    row: egui::Rect,
    title: &str,
    font: egui::FontId,
    chrome: &Chrome,
) -> (Vec2, bool) {
    let p = &chrome.palette;
    let edge = chrome.style.hairline_width as u8;
    let radius = chrome.style.radius_xs.saturating_sub(edge);
    let corners = egui::CornerRadius {
        nw: radius,
        ne: radius,
        sw: 0,
        se: 0,
    };
    ui.painter().rect_filled(row, corners, p.chrome);
    let close_rect = egui::Rect::from_min_max(
        egui::pos2((row.right() - row.height()).max(row.left()), row.top()),
        row.right_bottom(),
    );
    let drag_rect = egui::Rect::from_min_max(row.min, close_rect.left_bottom());
    let drag = ui.interact(drag_rect, id.with("title"), Sense::DRAG);
    let close = ui.interact(close_rect, id.with("close"), Sense::click());
    let label = crate::strings::own("window-close");
    close.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &label));

    let inset = (chrome.style.space_md as f32).min(drag_rect.width() / 2.0);
    let mut heading = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(drag_rect.shrink2(egui::vec2(inset, 0.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    heading.add(
        Label::new(RichText::new(title).font(font).color(p.text))
            .truncate()
            .selectable(false),
    );

    let ink = if close.hovered() || close.is_pointer_button_down_on() {
        ui.painter().rect_filled(
            close_rect,
            egui::CornerRadius {
                ne: radius,
                ..egui::CornerRadius::ZERO
            },
            p.caption_close,
        );
        p.caption_close_text
    } else {
        p.icon
    };
    paint_icon(
        ui,
        Icon::X,
        close_rect.center(),
        chrome.metrics.caption_glyph,
        ink,
    );
    if close.has_focus() && close.enabled() {
        crate::button::focus_ring(ui, close_rect, f32::from(radius), chrome);
    }
    (drag.drag_delta(), close.clicked())
}

struct Footer {
    available: f32,
    width: f32,
    row_height: f32,
    gap: f32,
    per_line: usize,
    lines: usize,
}

impl Footer {
    fn measure(ui: &Ui, choices: &[Choice]) -> Self {
        let style = Chrome::of(ui.ctx()).style;
        let density = crate::button::density(ui.ctx());
        let min = egui::vec2(
            style.dialog_button_min as f32 * density,
            style.control as f32,
        );
        let size = choices
            .iter()
            .fold(min, |size, choice| size.max(choice.button().size(ui)));
        let available = ui.available_width().max(0.0);
        let gap = style.space_snug as f32;
        let width = size.x.min(available);
        let per_line = (((available + gap) / (width + gap).max(1.0)).floor() as usize)
            .clamp(1, choices.len().max(1));
        Self {
            available,
            width,
            row_height: size.y,
            gap,
            per_line,
            lines: choices.len().div_ceil(per_line),
        }
    }

    fn height(&self) -> f32 {
        self.row_height * self.lines as f32 + self.gap * self.lines.saturating_sub(1) as f32
    }
}

/// Equal-width buttons in reading order, with each line aligned to the end.
fn button_row(
    ui: &mut Ui,
    choices: &[Choice],
    os: OperatingSystem,
    buttons: &mut Vec<(usize, egui::Rect)>,
    button_ids: &mut Vec<(usize, Id)>,
) -> Option<usize> {
    let ordered = order(choices, os);
    let layout = Footer::measure(ui, choices);
    let Footer {
        available,
        width,
        row_height,
        gap,
        per_line,
        ..
    } = layout;
    let (_, footer) = ui.allocate_space(egui::vec2(available, layout.height()));
    let mut chosen = None;
    for (row, line) in ordered.chunks(per_line).enumerate() {
        let total = width * line.len() as f32 + gap * (line.len() - 1) as f32;
        let mut x = footer.right() - total;
        let y = footer.top() + row as f32 * (row_height + gap);
        for &index in line {
            let choice = &choices[index];
            let rect = egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(width, row_height));
            let mut cell = ui.new_child(egui::UiBuilder::new().max_rect(rect));
            let button = choice.button();
            if button.width(&cell) > width {
                cell.set_clip_rect(cell.clip_rect().intersect(rect));
            }
            let response = choice.show_button(&mut cell, button.min_width(width).max_width(width));
            buttons.push((index, response.rect));
            button_ids.push((index, response.id));
            if choice.activated(&cell, &response) {
                chosen = Some(index);
            }
            x += width + gap;
        }
    }
    chosen
}

/// The installed value of the former `WIDTH` constant.
pub fn width_of(ctx: &egui::Context) -> Rangef {
    Rangef {
        min: crate::chrome::Chrome::of(ctx).style.dialog_min_width as f32,
        max: crate::chrome::Chrome::of(ctx).style.dialog_max_width as f32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choices() -> Vec<Choice> {
        vec![
            Choice::new("OK", Role::Default),
            Choice::new("Cancel", Role::Cancel),
            Choice::new("Apply", Role::Other),
        ]
    }

    #[test]
    fn tuned_footer_allocates_the_button_hit_rectangle() {
        let ctx = Context::default();
        let mut overlay = crate::theme::Overlay::default();
        for (name, value) in [("control", 42.), ("dialog_button_min", 136.)] {
            overlay
                .style
                .insert(name.into(), design::StyleValueSource::Number(value));
        }
        crate::install(
            &ctx,
            &crate::Theme::embedded().with_overlay(overlay).unwrap(),
        );
        ctx.run_ui(Default::default(), |ui| {
            let mut rects = Vec::new();
            button_row(
                ui,
                &choices()[..1],
                OperatingSystem::Nix,
                &mut rects,
                &mut Vec::new(),
            );
            assert_eq!(rects[0].1.size(), egui::vec2(136., 42.));
        })
        .drop_without_applying_deltas();
    }

    #[test]
    fn the_default_comes_first_on_windows() {
        assert_eq!(order(&choices(), OperatingSystem::Nix), [2, 1, 0]);
        assert_eq!(order(&choices(), OperatingSystem::Windows), [0, 1, 2]);
        assert_eq!(
            order(&choices(), OperatingSystem::Mac),
            [2, 1, 0],
            "alternates, Cancel, then the default"
        );
    }

    #[test]
    fn a_destructive_default_still_comes_last_on_linux_and_macos() {
        let mut choices = choices();
        choices[0].destructive = true;
        choices.push(Choice::new("Remove", Role::Other).destructive(true));
        assert_eq!(order(&choices, OperatingSystem::Nix), [2, 3, 1, 0]);
        assert_eq!(order(&choices, OperatingSystem::Mac), [2, 3, 1, 0]);
        assert_eq!(order(&choices, OperatingSystem::Windows), [0, 3, 1, 2]);
    }

    #[test]
    fn a_compact_dialog_reserves_every_wrapped_footer_row() {
        let ctx = Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(160.0, 270.0));
        for frame in 0..3 {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    let mut choices = choices();
                    choices.push(Choice::new("Discard", Role::Other));
                    let dialog = Dialog::new(Id::unique("wrapped-footer"), "Confirm")
                        .buttons(choices)
                        .show(ui.ctx(), |ui| {
                            for _ in 0..40 {
                                ui.label("Body");
                            }
                        });
                    if frame > 0 {
                        assert_eq!(dialog.buttons.len(), 4);
                        assert!(
                            dialog
                                .buttons
                                .windows(2)
                                .all(|pair| pair[0].1.bottom() < pair[1].1.top())
                        );
                        let bottom = dialog.buttons.last().unwrap().1.bottom();
                        assert!(
                            bottom <= screen.bottom(),
                            "footer ends at {bottom} in {screen:?}"
                        );
                        assert!(dialog.rect.height() <= screen.height(), "{:?}", dialog.rect);
                    }
                },
            )
            .drop_without_applying_deltas();
        }
    }

    #[test]
    fn text_in_a_short_window_wraps_inside_its_dialog() {
        let ctx = Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(700.0, 260.0));
        for frame in 0..6 {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    let mut text = egui::Rect::NOTHING;
                    let mut clip = egui::Rect::NOTHING;
                    let dialog = Dialog::new(Id::unique("short-window"), "Shortcuts")
                        .buttons(choices())
                        .show(ui.ctx(), |ui| {
                            text = ui.label("A sentence that is long. ".repeat(12)).rect;
                            clip = ui.clip_rect();
                            for _ in 0..40 {
                                ui.label("Row");
                            }
                        });
                    if frame > 0 {
                        assert!(
                            text.right() <= clip.right() && text.right() <= dialog.rect.right(),
                            "frame {frame}: {text:?} in {clip:?} of {:?}",
                            dialog.rect
                        );
                    }
                },
            )
            .drop_without_applying_deltas();
        }
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Body {
        /// A text field, then this many lines less one.
        Lines(usize),
        /// 60 lines in a scroll area of its own, as a scene dialog has.
        OwnScroll,
        /// A resizable dialog twice the size of the window, filled.
        Resizable,
    }

    struct Tall {
        dialog: DialogResponse<()>,
        field: Id,
        /// The last line, and the part of the window the body shows.
        last: egui::Rect,
        clip: egui::Rect,
    }

    fn window(height: f32) -> egui::Rect {
        egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, height))
    }

    fn empty_frame(ctx: &Context) {
        let input = egui::RawInput {
            screen_rect: Some(window(720.0)),
            ..Default::default()
        };
        ctx.run_ui(input, |_| {}).drop_without_applying_deltas();
    }

    fn tall_dialog(ctx: &Context, height: f32, body: Body, events: Vec<egui::Event>) -> Tall {
        let screen = window(height);
        let mut shown = None;
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            },
            |ui| {
                let mut field = Id::NULL;
                let (mut last, mut clip) = (egui::Rect::NOTHING, egui::Rect::NOTHING);
                let mut dialog =
                    Dialog::new(Id::unique("tall-body"), "Replace files").buttons(choices());
                if body == Body::Resizable {
                    dialog = dialog.resizable(screen.size() * 2.0, Vec2::splat(100.0));
                }
                let dialog = dialog.show(ui.ctx(), |ui| {
                    clip = ui.clip_rect();
                    let mut lines = |ui: &mut Ui, count: usize| {
                        field = ui.text_edit_singleline(&mut String::new()).id;
                        for line in 1..count {
                            let text = format!("/home/user/Pictures/picture-{line}.png");
                            last = ui.label(text).rect;
                        }
                    };
                    match body {
                        Body::Lines(count) => lines(ui, count),
                        Body::OwnScroll => {
                            egui::ScrollArea::vertical()
                                .max_height(screen.height() * 0.9)
                                .show(ui, |ui| lines(ui, 60));
                        }
                        Body::Resizable => {
                            ui.allocate_space(ui.available_size());
                        }
                    }
                });
                shown = Some(Tall {
                    dialog,
                    field,
                    last,
                    clip,
                });
            },
        )
        .drop_without_applying_deltas();
        shown.unwrap()
    }

    fn assert_placed(tall: &Tall, height: f32, when: &str) {
        let (dialog, screen) = (&tall.dialog, window(height));
        assert_eq!(dialog.buttons.len(), 3);
        for (index, rect) in &dialog.buttons {
            assert!(
                screen.contains_rect(*rect),
                "{when}: button {index} at {rect:?}"
            );
        }
        assert!(
            screen.contains_rect(dialog.rect),
            "{when}: {:?}",
            dialog.rect
        );
        let off = (dialog.rect.center().y - screen.center().y).abs();
        assert!(
            off < 6.0,
            "{when}: {off} points from the middle, {:?}, body {:?}, last line {:?}",
            dialog.rect,
            tall.clip,
            tall.last
        );
    }

    #[test]
    fn a_tall_body_scrolls_and_leaves_the_buttons_in_the_window() {
        for body in [Body::Lines(60), Body::OwnScroll, Body::Resizable] {
            let ctx = Context::default();
            // The first pass of a new area is invisible and only finds its size.
            tall_dialog(&ctx, 720.0, body, vec![]);
            let first = tall_dialog(&ctx, 720.0, body, vec![]);
            for frame in 0..5 {
                let tall = tall_dialog(&ctx, 720.0, body, vec![]);
                let when = format!("frame {frame}");
                assert_placed(&tall, 720.0, &when);
                assert!(tall.dialog.rect.height() > 600.0, "{when}");
                assert_eq!(tall.dialog.rect, first.dialog.rect, "{when}: it moved");
            }
        }
    }

    #[test]
    fn the_wheel_brings_the_last_line_of_a_tall_body_into_view() {
        let ctx = Context::default();
        let body = Body::Lines(60);
        for _ in 0..3 {
            tall_dialog(&ctx, 720.0, body, vec![]);
        }
        let before = tall_dialog(&ctx, 720.0, body, vec![]);
        assert!(!before.clip.intersects(before.last), "{:?}", before.last);
        let mut events = vec![egui::Event::PointerMoved(before.dialog.rect.center())];
        events.push(egui::Event::MouseWheel {
            source: egui::MouseWheelSource::Unknown,
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -9000.0),
            phase: egui::TouchPhase::Move,
            modifiers: Modifiers::NONE,
        });
        let mut after = tall_dialog(&ctx, 720.0, body, events);
        for _ in 0..90 {
            after = tall_dialog(&ctx, 720.0, body, vec![]);
        }
        assert!(
            after.clip.contains_rect(after.last),
            "{:?} in {:?}",
            after.last,
            after.clip
        );
        assert_eq!(after.dialog.buttons, before.dialog.buttons);

        // Closed for one frame, with no reset.
        empty_frame(&ctx);
        for _ in 0..3 {
            after = tall_dialog(&ctx, 720.0, body, vec![]);
        }
        assert_eq!(
            after.last, before.last,
            "opened again, it starts at the top"
        );
    }

    fn press(key: Key) -> Vec<egui::Event> {
        press_with(key, Modifiers::NONE)
    }

    fn press_with(key: Key, modifiers: Modifiers) -> Vec<egui::Event> {
        let event = |pressed| egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers,
        };
        vec![event(true), event(false)]
    }

    #[test]
    fn the_page_keys_scroll_a_tall_body() {
        let ctx = Context::default();
        let body = Body::Lines(60);
        for _ in 0..4 {
            tall_dialog(&ctx, 720.0, body, vec![]);
        }
        let mut after = |key| {
            tall_dialog(&ctx, 720.0, body, press(key));
            for _ in 0..3 {
                tall_dialog(&ctx, 720.0, body, vec![]);
            }
            tall_dialog(&ctx, 720.0, body, vec![])
        };
        let top = after(Key::Home);
        assert!(!top.clip.intersects(top.last), "nothing to scroll");

        let page = after(Key::PageDown);
        let moved = top.last.top() - page.last.top();
        let height = top.clip.height();
        assert!(
            moved > height * 0.8 && moved < height,
            "{moved} of {height}"
        );
        assert_eq!(after(Key::PageUp).last, top.last);

        let end = after(Key::End);
        assert!(end.clip.contains_rect(end.last), "{:?}", end.last);
        assert_eq!(after(Key::PageDown).last, end.last, "past the end");
        assert_eq!(after(Key::Home).last, top.last);
        assert_eq!(end.dialog.buttons, top.dialog.buttons);
    }

    #[test]
    fn a_focused_text_field_keeps_home_and_end() {
        let ctx = Context::default();
        let body = Body::Lines(60);
        for _ in 0..4 {
            tall_dialog(&ctx, 720.0, body, vec![]);
        }
        let top = tall_dialog(&ctx, 720.0, body, vec![]);
        ctx.memory_mut(|m| m.request_focus(top.field));
        tall_dialog(&ctx, 720.0, body, vec![]);
        for (key, scrolls) in [(Key::End, false), (Key::PageDown, true), (Key::Home, false)] {
            let before = tall_dialog(&ctx, 720.0, body, vec![]);
            tall_dialog(&ctx, 720.0, body, press(key));
            tall_dialog(&ctx, 720.0, body, vec![]);
            let after = tall_dialog(&ctx, 720.0, body, vec![]);
            assert_eq!(after.last != before.last, scrolls, "{key:?}");
        }
    }

    #[test]
    fn a_list_out_of_sight_leaves_the_page_keys_to_the_body() {
        let ctx = Context::default();
        let draw = |events| {
            let input = egui::RawInput {
                screen_rect: Some(window(720.0)),
                events,
                ..Default::default()
            };
            let mut first = egui::Rect::NOTHING;
            let mut list = f32::NAN;
            ctx.run_ui(input, |ui| {
                Dialog::new(Id::unique("nested"), "Nested").show(ui.ctx(), |ui| {
                    first = ui.label("first").rect;
                    for line in 0..60 {
                        ui.label(format!("line {line}"));
                    }
                    egui::ScrollArea::vertical()
                        .id_salt("list")
                        .max_height(120.0)
                        .show_viewport(ui, |ui, viewport| {
                            list = viewport.top();
                            for row in 0..60 {
                                ui.label(format!("row {row}"));
                            }
                            page_keys(ui, viewport);
                        });
                });
            })
            .drop_without_applying_deltas();
            (first.top(), list)
        };
        let settle = || {
            for _ in 0..3 {
                draw(vec![]);
            }
            draw(vec![])
        };
        let before = settle();
        // Shift is up again by the end of the frame: the event still has it.
        for modifiers in [Modifiers::SHIFT, Modifiers::ALT] {
            draw(press_with(Key::PageDown, modifiers));
            assert_eq!(settle(), before, "{modifiers:?} and Page Down");
        }
        draw(press(Key::PageDown));
        let page = settle();
        assert!(page.0 < before.0, "the body did not move");
        assert_eq!(page.1, 0.0, "the list moved out of sight");

        // In sight, the list goes first and the body keeps still.
        for _ in 0..8 {
            draw(press(Key::PageDown));
            settle();
            if settle().1 > 0.0 {
                break;
            }
        }
        let shown = settle();
        assert!(shown.1 > 0.0, "the list never took a key");
        draw(press(Key::PageUp));
        let back = settle();
        assert_eq!(back, (shown.0, 0.0), "Page Up in the list");
    }

    #[test]
    fn only_the_topmost_dialog_takes_the_page_keys() {
        let ctx = Context::default();
        let draw = |events| {
            let input = egui::RawInput {
                screen_rect: Some(window(720.0)),
                events,
                ..Default::default()
            };
            let mut last = [egui::Rect::NOTHING; 2];
            ctx.run_ui(input, |ui| {
                for (index, name) in ["under", "over"].into_iter().enumerate() {
                    Dialog::new(Id::unique(name), name).show(ui.ctx(), |ui| {
                        for line in 0..60 {
                            last[index] = ui.label(format!("{name} {line}")).rect;
                        }
                    });
                }
            })
            .drop_without_applying_deltas();
            last
        };
        for _ in 0..4 {
            draw(vec![]);
        }
        let before = draw(vec![]);
        draw(press(Key::PageDown));
        draw(vec![]);
        let after = draw(vec![]);
        assert_eq!(after[0], before[0], "the dialog below moved");
        assert!(after[1].top() < before[1].top(), "the top dialog did not");
    }

    #[test]
    fn a_dialog_closed_during_a_fling_opens_at_rest() {
        let ctx = Context::default();
        let body = Body::Lines(60);
        for _ in 0..4 {
            tall_dialog(&ctx, 720.0, body, vec![]);
        }
        let top = tall_dialog(&ctx, 720.0, body, vec![]);
        let at = top.clip.center();
        let touch = |phase, pos| egui::Event::Touch {
            device_id: egui::TouchDeviceId(0),
            id: egui::TouchId(1),
            phase,
            pos,
            force: None,
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        // A first tap: the content can be dragged once a touch has been seen.
        let tap = vec![
            touch(egui::TouchPhase::Start, at),
            touch(egui::TouchPhase::End, at),
        ];
        tall_dialog(&ctx, 720.0, body, tap);
        tall_dialog(&ctx, 720.0, body, vec![]);
        let down = vec![
            touch(egui::TouchPhase::Start, at),
            egui::Event::PointerMoved(at),
            button(at, true),
        ];
        tall_dialog(&ctx, 720.0, body, down);
        let mut pos = at;
        for _ in 0..6 {
            pos.y -= 30.0;
            let moved = vec![
                touch(egui::TouchPhase::Move, pos),
                egui::Event::PointerMoved(pos),
            ];
            tall_dialog(&ctx, 720.0, body, moved);
        }
        let up = vec![touch(egui::TouchPhase::End, pos), button(pos, false)];
        let released = tall_dialog(&ctx, 720.0, body, up);
        let moving = tall_dialog(&ctx, 720.0, body, vec![]);
        assert!(
            moving.last.top() < released.last.top(),
            "the fling is over: {:?} then {:?}",
            released.last,
            moving.last
        );

        Dialog::reset(&ctx, Id::unique("tall-body"));
        for frame in 0..10 {
            let tall = tall_dialog(&ctx, 720.0, body, vec![]);
            // The first two frames find the size and the place.
            if frame > 1 {
                assert_eq!(tall.last, top.last, "frame {frame}");
            }
        }
    }

    #[test]
    fn a_body_that_grows_keeps_the_buttons_and_the_keyboard() {
        let ctx = Context::default();
        for _ in 0..3 {
            tall_dialog(&ctx, 720.0, Body::Lines(3), vec![]);
        }
        let short = tall_dialog(&ctx, 720.0, Body::Lines(3), vec![]);
        ctx.memory_mut(|m| m.request_focus(short.field));
        for (lines, height) in [(60, 600.0..720.0), (3, 0.0..300.0)] {
            // As ever, the dialog is moved into the window one frame later.
            tall_dialog(&ctx, 720.0, Body::Lines(lines), vec![]);
            for frame in 1..4 {
                let tall = tall_dialog(&ctx, 720.0, Body::Lines(lines), vec![]);
                let when = format!("{lines} lines, frame {frame}");
                let rect = tall.dialog.rect;
                assert!(window(720.0).contains_rect(rect), "{when}: {rect:?}");
                assert!(height.contains(&rect.height()), "{when}: {rect:?}");
                assert_eq!(tall.field, short.field, "{when}: the field changed its id");
                let focused = ctx.memory(|m| m.focused());
                assert_eq!(focused, Some(short.field), "{when}: the keyboard");
            }
        }
    }

    #[test]
    fn a_window_that_changes_height_never_loses_the_buttons() {
        for body in [Body::Lines(60), Body::OwnScroll] {
            let ctx = Context::default();
            for (height, least) in [(500.0, 400.0), (1080.0, 740.0), (720.0, 640.0)] {
                for _ in 0..3 {
                    tall_dialog(&ctx, height, body, vec![]);
                }
                let settled = tall_dialog(&ctx, height, body, vec![]).dialog.rect;
                assert!(
                    window(height).contains_rect(settled),
                    "{height}: {settled:?}"
                );
                assert!(settled.height() > least, "{height}: {settled:?}");
                for _ in 0..3 {
                    let rect = tall_dialog(&ctx, height, body, vec![]).dialog.rect;
                    assert_eq!(rect, settled, "{height}: it moved");
                }
            }
        }
    }

    #[test]
    fn footer_and_hit_targets_fit_a_dialog_narrower_than_one_button() {
        let ctx = Context::default();
        let mut rects = Vec::new();
        let mut ids = Vec::new();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.set_max_width(42.0);
            let left = ui.cursor().left();
            let choices = [Choice::new("Keep everything unchanged", Role::Default)];
            button_row(ui, &choices, OperatingSystem::Nix, &mut rects, &mut ids);
            assert_eq!(rects[0].1.x_range(), egui::Rangef::new(left, left + 42.0));
            assert!(ui.min_rect().right() <= left + 42.0);
        });
        output.textures_delta.clear();
        assert!(output.shapes.iter().any(|shape| {
            matches!(shape.shape, egui::Shape::Text(_))
                && shape.clip_rect.x_range() == rects[0].1.x_range()
        }));
    }

    #[test]
    fn narrow_footers_keep_equal_buttons_in_reading_order() {
        let ctx = Context::default();
        let mut rects = Vec::new();
        let mut ids = Vec::new();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.set_max_width(180.0);
            button_row(ui, &choices(), OperatingSystem::Nix, &mut rects, &mut ids);
        });
        output.textures_delta.clear();
        assert_eq!(
            rects.iter().map(|(index, _)| *index).collect::<Vec<_>>(),
            [2, 1, 0]
        );
        let [(_, other), (_, cancel), (_, default)] = rects.as_slice() else {
            panic!("expected three button rectangles");
        };
        assert_eq!(other.width(), 84.0);
        assert_eq!(other.size(), default.size());
        assert_eq!(cancel.right(), default.right());
        assert_eq!(default.top() - cancel.bottom(), 6.0);
    }
}
