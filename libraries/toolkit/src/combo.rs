// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Combo boxes (chrome specification §3.17): egui's combo, whose button and
//! list the chrome style already draws to the specification, with three
//! changes.
//!
//! - The arrow is a small chevron: two strokes forming a "v", 6.4 pt wide
//!   and 3.2 pt tall, 1.3 pt thick, in the text colour at 80%.
//! - A click gives the button keyboard focus.
//! - While the list is open, Up and Down step the selection at once,
//!   clamped at the ends, without closing the list.
//!
//! The list is the popup frame hanging from the button, at most 420 pt
//! tall; its items are selectable labels one control high with the item
//! spacing between them (a 30 pt pitch), the selected one in the selection
//! fill. Under the chrome style egui's popup carries every §3.17 value
//! itself: the frame is `card` with a 1 pt `card_border`, `radius`, a 6 pt
//! margin and the popup shadow; rows are the 24 pt interact height with
//! 6 pt item spacing; the selected row takes the selection fill and the
//! resting widget stroke (`field_border`, as measured in Pro); text starts
//! 1 + 6 + 2 = 9 pt in (border, margin, egui's menu-style padding; the
//! specification measures "about 10").

use egui::{
    AsIdSalt, ComboBox, EventFilter, Id, IdSalt, Key, Rect, Response, Stroke, Ui, WidgetText, pos2,
    style::WidgetVisuals,
};

/// The chevron centred in `rect`, in `visuals`' text colour at 80%.
pub fn chevron(ui: &Ui, rect: Rect, visuals: &WidgetVisuals, _open: bool) {
    let c = rect.center();
    let ink = visuals.text_color().gamma_multiply(
        crate::chrome::Chrome::of(ui.ctx())
            .style
            .combo_chevron_alpha as f32,
    );
    let points = vec![
        pos2(
            c.x - crate::chrome::Chrome::of(ui.ctx()).style.combo_chevron_half as f32,
            c.y - crate::chrome::Chrome::of(ui.ctx())
                .style
                .combo_chevron_height as f32
                / 2.0,
        ),
        pos2(
            c.x,
            c.y + crate::chrome::Chrome::of(ui.ctx())
                .style
                .combo_chevron_height as f32
                / 2.0,
        ),
        pos2(
            c.x + crate::chrome::Chrome::of(ui.ctx()).style.combo_chevron_half as f32,
            c.y - crate::chrome::Chrome::of(ui.ctx())
                .style
                .combo_chevron_height as f32
                / 2.0,
        ),
    ];
    ui.painter().add(egui::Shape::line(
        points,
        Stroke::new(
            crate::chrome::Chrome::of(ui.ctx())
                .style
                .combo_chevron_stroke as f32,
            ink,
        ),
    ));
}

/// `selected` in `options`, as a combo `width` wide (egui's `combo_width`,
/// 120, when `None`). Returns the button's response, changed when the
/// selection changed.
pub fn show<T: AsRef<str>>(
    ui: &mut Ui,
    id_salt: impl AsIdSalt,
    selected: &mut usize,
    options: &[T],
    width: Option<f32>,
) -> Response {
    show_sized(ui, id_salt, selected, options, width, None)
}

/// A standalone form control, sized like the other controls in the form.
pub fn show_control<T: AsRef<str>>(
    ui: &mut Ui,
    id_salt: impl AsIdSalt,
    selected: &mut usize,
    options: &[T],
    width: Option<f32>,
) -> Response {
    let control = crate::chrome::Chrome::of(ui.ctx()).style.control as f32;
    let font = crate::collection::body_font(ui);
    let line = ui.fonts_mut(|fonts| fonts.row_height(&font));
    let control = control.max(line + 2.0 * ui.spacing().button_padding.y);
    show_sized(ui, id_salt, selected, options, width, Some(control))
}

fn show_sized<T: AsRef<str>>(
    ui: &mut Ui,
    id_salt: impl AsIdSalt,
    selected: &mut usize,
    options: &[T],
    width: Option<f32>,
    height: Option<f32>,
) -> Response {
    // The button's id, as egui's combo derives it.
    let button = ui.make_persistent_id(IdSalt::new(&id_salt));
    let mut changed = false;
    if ComboBox::is_open(ui.ctx(), button) && !options.is_empty() {
        let last = options.len() - 1;
        ui.input_mut(|i| {
            i.events.retain(|event| match event {
                egui::Event::Key {
                    key: Key::ArrowDown,
                    pressed: true,
                    modifiers,
                    ..
                } if modifiers.is_none() => {
                    changed |= *selected < last;
                    *selected = (*selected + 1).min(last);
                    false
                }
                egui::Event::Key {
                    key: Key::ArrowUp,
                    pressed: true,
                    modifiers,
                    ..
                } if modifiers.is_none() => {
                    changed |= *selected > 0;
                    *selected = selected.saturating_sub(1);
                    false
                }
                _ => true,
            });
        });
    }
    let text = options.get(*selected).map_or("", AsRef::as_ref);
    if !crate::titlebar::sense(ui, egui::Sense::click()).is_focusable() {
        use egui::{AtomExt as _, class::HasClasses as _};
        // Keep the native combo's atom layout and vector icon. Only its
        // interaction sense differs in the CSD header.
        let open = ComboBox::is_open(ui.ctx(), button);
        let mut classes = egui::class::Classes::default().with_class(ComboBox::CLASS);
        classes.add_class_if(ComboBox::CLASS_OPEN, open);
        let style: egui::widget_style::ButtonStyle = ui.widget_style(button, &classes);
        let size = egui::vec2(
            width.unwrap_or(ui.spacing().combo_width),
            height.unwrap_or(0.0),
        )
        .max(style.atom_layout.min_size);
        let visuals = if open {
            ui.visuals().widgets.open
        } else {
            ui.ctx()
                .read_response(button)
                .map_or(ui.visuals().widgets.inactive, |r| *ui.style().interact(&r))
        };
        let icon = egui::Atom::paint(
            egui::Vec2::splat(ui.spacing().icon_width),
            move |ui, args| {
                chevron(ui, args.rect.expand(visuals.expansion), &visuals, open);
            },
        )
        .atom_grow(true)
        .atom_align(egui::Align2::RIGHT_CENTER);
        let mut response = style
            .atom_layout
            .apply(
                egui::WidgetAtom::new((text, icon))
                    .id(button)
                    .sense(egui::Sense::CLICK)
                    .fallback_font(egui::TextStyle::Button)
                    .wrap_mode(egui::TextWrapMode::Truncate),
            )
            .min_size(size)
            .show(ui)
            .response;
        // The choice is the value, as in the native combo; the caller gives the name.
        response.widget_info(|| {
            let mut info = egui::WidgetInfo::new(egui::Role::ComboBox);
            info.enabled = ui.is_enabled();
            info.current_text_value = Some(text.to_owned());
            info
        });
        egui::Popup::menu(&response).show(|ui| {
            for (index, option) in options.iter().enumerate() {
                if ui
                    .add(
                        egui::Button::new(option.as_ref())
                            .selected(index == *selected)
                            .sense(egui::Sense::CLICK),
                    )
                    .clicked()
                {
                    changed |= index != *selected;
                    *selected = index;
                    ui.close();
                }
            }
        });
        if changed {
            response.mark_changed();
        }
        return response;
    }
    let mut combo = ComboBox::from_id_salt(id_salt)
        .selected_text(WidgetText::from(text))
        .height(crate::chrome::Chrome::of(ui.ctx()).style.combo_list_height as f32)
        .icon(chevron);
    if let Some(width) = width {
        combo = combo.width(width).truncate();
    }
    let previous_height = ui.spacing().interact_size.y;
    if let Some(height) = height {
        ui.spacing_mut().interact_size.y = height;
    }
    let mut response = combo
        .show_ui(ui, |ui| {
            for (index, option) in options.iter().enumerate() {
                if crate::selectable(ui, index == *selected, option.as_ref()).clicked() {
                    changed |= index != *selected;
                    *selected = index;
                }
            }
        })
        .response;
    ui.spacing_mut().interact_size.y = previous_height;
    if response.clicked() {
        response.request_focus();
    }
    if response.has_focus() {
        // Up and Down are the list's, not focus navigation's.
        lock_arrows(ui, response.id);
        if response.enabled() {
            let chrome = crate::chrome::Chrome::of(ui.ctx());
            crate::chrome::control_focus_ring(
                ui,
                response.rect,
                chrome.style.control_radius as f32,
                &chrome,
            );
        }
    }
    if changed {
        response.mark_changed();
    }
    response
}

/// Keep Up and Down from moving keyboard focus off `id`.
fn lock_arrows(ui: &Ui, id: Id) {
    ui.memory_mut(|m| {
        m.set_focus_lock_filter(
            id,
            EventFilter {
                vertical_arrows: true,
                ..EventFilter::default()
            },
        )
    });
}

/// The installed value of the former `LIST_HEIGHT` constant.
pub fn list_height_of(ctx: &egui::Context) -> f32 {
    crate::chrome::Chrome::of(ctx).style.combo_list_height as f32
}
