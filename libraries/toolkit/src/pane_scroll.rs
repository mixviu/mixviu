// SPDX-License-Identifier: MIT OR Apache-2.0
//! Vertical scrollbars that use their pane's edge, through intervening padding.

use egui::{
    Color32, CornerRadius, Frame, Rect, ScrollArea, Ui, UiBuilder, UiKind, UiStackInfo,
    scroll_area::ScrollAreaOutput,
};

const EDGE: &str = "toolkit.pane-scroll.right";

pub fn boundary(right: f32) -> UiStackInfo {
    UiStackInfo::default().with_tag_value(EDGE, right)
}

/// Give scroll fades the fill of a pane painted by its caller.
pub fn surface(fill: Color32) -> UiStackInfo {
    UiStackInfo::default().with_frame(Frame::new().fill(fill))
}

/// Paint a pane and declare its fill for the native scroll fades. The stack
/// composites this fill with the surrounding frames, including translucent
/// panes and nested surfaces.
pub fn paint_surface(ui: &Ui, rect: Rect, radius: CornerRadius, fill: Color32) -> UiStackInfo {
    ui.painter().rect_filled(rect, radius, fill);
    surface(fill).with_tag_value(EDGE, rect.right())
}

/// Keep a standalone window-edge pane along the straight part of the frame.
pub fn window_side(ui: &Ui, area: Rect, right: f32) -> Rect {
    if right >= ui.ctx().content_rect().right() - 0.5 / ui.pixels_per_point() {
        pane_area(ui, area)
    } else {
        area
    }
}

/// Align neighbouring panes with the straight part of the window frame.
pub fn pane_area(ui: &Ui, mut area: Rect) -> Rect {
    let straight = crate::window_frame::straight_side(ui.ctx());
    area.min.y = area.min.y.max(straight.min).min(area.max.y);
    area.max.y = area.max.y.min(straight.max).max(area.min.y);
    area
}

fn edge(ui: &Ui) -> Option<f32> {
    ui.stack()
        .iter()
        .take_while(|entry| {
            !matches!(
                entry.kind(),
                Some(UiKind::ScrollArea | UiKind::Popup | UiKind::Menu)
            )
        })
        .find_map(|entry| entry.tags().get_any(EDGE)?.downcast_ref::<f32>().copied())
}

fn at_edge<R>(ui: &mut Ui, right: f32, draw: impl FnOnce(&mut Ui) -> R) -> R {
    let original = ui.available_rect_before_wrap();
    let mut viewport = original;
    viewport.max.x = right;
    // The native scrollbar can use the pane's padding. Keep any vertical clip
    // (for example a docked footer) and report only the original layout width.
    let mut extended = ui.new_child(UiBuilder::new().scope_id(ui.scope_id()).max_rect(viewport));
    let mut clip = ui.clip_rect();
    clip.max.x = right;
    extended.set_clip_rect(clip);
    let style = &mut extended.spacing_mut().scroll;
    style.floating = true;
    style.bar_outer_margin = 0.0;
    let result = draw(&mut extended);
    let mut used = extended.min_rect();
    used.max.x = used.max.x.min(original.right());
    ui.advance_cursor_after_rect(used);
    result
}

pub fn show<R>(
    ui: &mut Ui,
    scroll: ScrollArea,
    draw: impl FnOnce(&mut Ui) -> R,
) -> ScrollAreaOutput<R> {
    show_viewport(ui, scroll, None, |ui, _| draw(ui))
}

/// The full-width vertical scrollbar target that egui allocates for this
/// viewport. It includes the space the thumb can occupy when hovered.
pub fn vertical_track<R>(ui: &Ui, shown: &ScrollAreaOutput<R>) -> Option<Rect> {
    if shown.content_size.y <= shown.inner_rect.height().ceil() {
        return None;
    }
    // egui keys its scrollbar response by the scroll axis (0 = x, 1 = y).
    let rect = ui
        .ctx()
        .read_response(shown.id.with(1_usize))?
        .rect
        .intersect(ui.clip_rect());
    rect.is_positive().then_some(rect)
}

/// Keep any gutter already reserved by the caller, and ensure the widest
/// scrollbar fits even when the pane itself has very little padding.
pub fn show_viewport<R>(
    ui: &mut Ui,
    scroll: ScrollArea,
    gutter: Option<f32>,
    draw: impl FnOnce(&mut Ui, Rect) -> R,
) -> ScrollAreaOutput<R> {
    let original = ui.available_rect_before_wrap();
    let Some(right) = edge(ui) else {
        return scroll.show_viewport(ui, |ui, viewport| {
            if let Some(gutter) = gutter {
                let right = (original.right() - gutter).max(original.left());
                // A full row can leave less than nothing.
                let room = ui.available_width().max(0.0);
                let width = (right - ui.cursor().left()).clamp(0.0, room);
                ui.set_width(width);
                let mut clip = ui.clip_rect();
                clip.max.x = clip.max.x.min(right);
                ui.set_clip_rect(clip);
            }
            draw(ui, viewport)
        });
    };
    let content_right = (original.right() - gutter.unwrap_or_default())
        .min(right - ui.spacing().scroll.bar_width)
        .max(original.left());
    at_edge(ui, right, |ui| {
        ui.spacing_mut().scroll.floating_allocated_width = 0.0;
        scroll.show_viewport(ui, |ui, viewport| {
            ui.set_width(content_right - original.left());
            let mut clip = ui.clip_rect();
            clip.max.x = clip.max.x.min(content_right);
            ui.set_clip_rect(clip);
            draw(ui, viewport)
        })
    })
}

/// TableBuilder deducts its scrollbar allocation from the column budget
/// whether there is overflow or not. Include the pane padding in that budget.
pub(crate) fn table<R>(ui: &mut Ui, draw: impl FnOnce(&mut Ui) -> R) -> R {
    let Some(right) = edge(ui) else {
        return draw(ui);
    };
    let extra = right - ui.available_rect_before_wrap().right();
    let reserve =
        (ui.spacing().scroll.allocated_width() + extra).max(ui.spacing().scroll.bar_width);
    at_edge(ui, right, |ui| {
        ui.spacing_mut().scroll.floating_allocated_width = reserve;
        draw(ui)
    })
}
