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
//!
//! **Button order.** Buttons are given in the Windows order, the
//! default first ("OK, Cancel, Apply"; "Yes, No, Cancel"). On macOS and
//! Linux the default goes last with Cancel beside it and alternates further left.
//! Either way they are laid out left to right, so Tab follows reading order.

use crate::button::{PushButton, paint_icon};
use crate::chrome::Chrome;
use crate::icons::Icon;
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

    /// Draw a choice outside the standard footer, with identical activation
    /// and refusal semantics (for example in a scrolling command list).
    pub fn show(&self, ui: &mut Ui, min_width: f32) -> egui::Response {
        // Native button activation may consume Enter while drawing, so keep
        // its presence before the button processes keyboard input.
        let enter = self.destructive && ui.input(|i| i.key_pressed(Key::Enter));
        let button = match self.role {
            Role::Default => PushButton::primary(&self.label),
            Role::Cancel | Role::Other => PushButton::secondary(&self.label),
        };
        let response = ui.add_enabled(self.enabled, button.min_width(min_width));
        ui.ctx()
            .data_mut(|d| d.insert_temp(response.id.with("destructive-enter"), enter));
        if let Some(reason) = &self.disabled_reason {
            ui.ctx()
                .accesskit_node_builder(response.id, |node| node.set_description(reason.clone()));
            response.on_disabled_hover_text(reason)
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

/// `choices` in the order the platform lays them out, as indices into
/// `choices` (given in the Windows order).
pub fn order(choices: &[Choice], os: OperatingSystem) -> Vec<usize> {
    let all = 0..choices.len();
    if os == OperatingSystem::Windows {
        return all.collect();
    }
    let of = |role: Role| all.clone().filter(move |&i| choices[i].role == role);
    of(Role::Other)
        .chain(of(Role::Cancel))
        .chain(of(Role::Default))
        .collect()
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

    /// Forget where the dialog was, so it opens centred next time.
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
        } = self;
        let chrome = Chrome::of(ctx);
        let tokens = &chrome.style;
        let pad = tokens.space_md as i8;
        let scale = crate::ui_scale::of(ctx);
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
            .corner_radius(tokens.radius_xs);
        let mut width = width.unwrap_or(Rangef {
            min: tokens.dialog_min_width as f32,
            max: tokens.dialog_max_width as f32,
        });
        let compact = ctx.content_rect().width() < 640.0 || ctx.content_rect().height() < 480.0;
        if compact {
            let available = (ctx.content_rect().width() - 32.0).max(0.0);
            width.max = width.max.min(available);
            width.min = width.min.min(width.max);
        }
        let mut place: Placement = ctx.data(|d| d.get_temp(id)).unwrap_or_default();
        let mut area = Area::new(id)
            .accessible_name(title.clone())
            .kind(UiKind::Modal)
            .sense(Sense::hover())
            .order(Order::Foreground)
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
        let modal = Modal::new(id)
            .area(area)
            .frame(frame)
            .backdrop_color(if enabled {
                chrome.palette.scrim
            } else {
                Color32::TRANSPARENT
            })
            .show(ctx, |ui| {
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
                    crate::fonts::heading(tokens.dialog_title_size as f32),
                );
                // The installed token already includes accessibility and interface scaling.
                let line_height = ui.fonts_mut(|fonts| fonts.row_height(&title_font));
                let title_height = (design::family::style::DIALOG_TITLE_HEIGHT
                    * scale.density as f32)
                    .max(line_height + f32::from(pad));
                let (_, title_slot) = ui.allocate_space(egui::vec2(0.0, title_height));
                let region_gap = (tokens.space_md + tokens.space_sm) as f32;
                ui.add_space(region_gap - ui.spacing().item_spacing.y);
                // Reserve the title, buttons and modal margins before
                // sizing the body. A small viewport must clamp both bounds:
                // egui::Resize cannot accept a minimum above its maximum.
                let body_max = if compact {
                    let footer = if choices.is_empty() {
                        0.0
                    } else {
                        region_gap + chrome.metrics.push_height
                    };
                    let vertical = title_height + region_gap + footer + f32::from(pad);
                    (ctx.content_rect().size() - egui::vec2(32.0, vertical + 32.0)).max(Vec2::ZERO)
                } else {
                    Vec2::INFINITY
                };
                let body = |ui: &mut Ui| {
                    let mut font = egui::TextStyle::Body.resolve(ui.style());
                    font.size = design::family::style::DIALOG_BODY_SIZE * scale.text_scale as f32;
                    ui.style_mut()
                        .text_styles
                        .insert(egui::TextStyle::Body, font);
                    ui.spacing_mut().item_spacing.y = tokens.space_sm as f32;
                    if compact {
                        egui::ScrollArea::both()
                            .id_salt(id.with("compact-body"))
                            .max_height(body_max.y)
                            .min_scrolled_height(0.0)
                            .min_scrolled_width(0.0)
                            .auto_shrink(resize.is_none())
                            .show(ui, |ui| {
                                ui.set_max_size(body_max);
                                body(ui, &mut choices)
                            })
                            .inner
                    } else {
                        body(ui, &mut choices)
                    }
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
    let drag = ui.interact(drag_rect, id.with("title"), Sense::drag());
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

/// The button row, right-aligned and laid out left to right.
fn button_row(
    ui: &mut Ui,
    choices: &[Choice],
    os: OperatingSystem,
    buttons: &mut Vec<(usize, egui::Rect)>,
    button_ids: &mut Vec<(usize, Id)>,
) -> Option<usize> {
    let font = crate::fonts::bound(
        ui.ctx(),
        crate::fonts::medium(crate::button::push_size_of(ui.ctx())),
    );
    let ordered = order(choices, os);
    let widths: Vec<f32> = ordered
        .iter()
        .map(|&i| {
            let galley = ui.painter().layout_no_wrap(
                choices[i].label.clone(),
                font.clone(),
                Color32::PLACEHOLDER,
            );
            (galley.size().x + Chrome::of(ui.ctx()).style.button_push_padding as f32)
                .max(crate::chrome::Chrome::of(ui.ctx()).style.dialog_button_min as f32)
        })
        .collect();
    let chrome = Chrome::of(ui.ctx());
    let gap = chrome.style.space_md as f32;
    let total = widths.iter().sum::<f32>() + gap * (widths.len().saturating_sub(1)) as f32;
    let height = chrome.metrics.push_height;
    let (_, row) = ui.allocate_space(egui::vec2(ui.available_width(), height));
    // Placed left to right, so focus order is reading order, flush right.
    let mut x = row.right() - total;
    let mut chosen = None;
    for (&index, width) in ordered.iter().zip(&widths) {
        let choice = &choices[index];
        let rect = egui::Rect::from_min_size(egui::pos2(x, row.top()), egui::vec2(*width, height));
        buttons.push((index, rect));
        let mut cell = ui.new_child(egui::UiBuilder::new().max_rect(rect));
        let response = choice.show(&mut cell, *width);
        button_ids.push((index, response.id));
        if choice.activated(&cell, &response) {
            chosen = Some(index);
        }
        x += width + gap;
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
    fn the_default_comes_first_on_windows() {
        assert_eq!(order(&choices(), OperatingSystem::Nix), [2, 1, 0]);
        assert_eq!(order(&choices(), OperatingSystem::Windows), [0, 1, 2]);
        assert_eq!(
            order(&choices(), OperatingSystem::Mac),
            [2, 1, 0],
            "alternates, Cancel, then the default"
        );
    }
}
