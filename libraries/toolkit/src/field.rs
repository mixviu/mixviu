// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Input fields (chrome specification §3.14–3.15): numeric value fields,
//! single-line text fields and the search field.
//!
//! **Value fields** are 24 pt boxes in `field` with a 1 pt `field_border`
//! inside (Classic: a sunken bevel instead), the number in JetBrains Mono 12
//! right-aligned 4 pt in, and an optional unit in JetBrains Mono 11
//! `text_faint` in a 16 pt reserve at the right. At rest the box scrubs:
//! dragging moves the value 0.5 per point (0.01 for ranges of 10 or less),
//! and a click opens the inner editor, which has no fill or stroke of its
//! own. Up and Down step by 1 (x10 with Shift, x0.1 with Ctrl/Cmd) after
//! rounding to the step, so 55.4 + 1 is 56. A plain number applies as it is
//! typed; arithmetic (`+ - * /`, `− × ÷`, parentheses) applies on Enter, Tab
//! or click-away, and Escape abandons the edit.
//!
//! **Text fields** use the same geometry for native single-line, multiline
//! and search inputs. Search adds a leading icon and a clear button when
//! there is text. Egui owns editing, selection and the input method.

use crate::button::paint_icon;
use crate::chrome::{self, Chrome};
use crate::icons::Icon;
use crate::tooltip::TooltipResponse as _;
use egui::emath::GuiRounding;
use egui::{
    EventFilter, FontFamily, FontId, Key, Margin, Rect, Response, Sense, Stroke, StrokeKind,
    TextEdit, Ui, UiBuilder, Widget, WidgetInfo, pos2, vec2,
};
use std::ops::RangeInclusive;

/// Field geometry and focus, resolved on the context that draws the field.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    pub radius: u8,
    pub padding: Margin,
    pub height: f32,
    pub focus_width: f32,
    pub border_width: f32,
    pub focus_role: design::family::style::FieldFocusRole,
}

impl Style {
    pub fn of(ctx: &egui::Context) -> Self {
        let tokens = Chrome::of(ctx).style;
        Self {
            radius: tokens.control_radius,
            padding: Margin::symmetric(
                tokens.space_md.round() as i8,
                tokens.space_sm.round() as i8,
            ),
            height: tokens.control as f32,
            focus_width: tokens.hairline_width as f32,
            border_width: tokens.hairline_width as f32,
            focus_role: tokens.field_focus_role,
        }
    }

    fn stroke(self, palette: &chrome::Palette, focused: bool) -> Stroke {
        if focused {
            Stroke::new(
                self.focus_width,
                palette
                    .get(self.focus_role.name())
                    .expect("field focus role"),
            )
        } else {
            Stroke::new(self.border_width, palette.field_border)
        }
    }
}

/// Whether `range` takes two decimals and the fine scrub.
pub fn is_fine(range: &RangeInclusive<f64>) -> bool {
    range.end() - range.start() <= crate::style::default_tokens().fine_span
}

/// `value` as a value field shows it: two decimals in a fine range, else
/// no decimals for a whole number and at most two otherwise ("100",
/// "12.5", never "100.0").
pub fn format(value: f64, fine: bool) -> String {
    if fine {
        return format!("{value:.2}");
    }
    if value.fract() == 0.0 {
        return format!("{value:.0}");
    }
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// `value` stepped by `step` in `direction` (+1 or -1), rounded to the
/// step first (§3.14: 55.4 + 1 = 56).
pub fn step(value: f64, step: f64, direction: f64) -> f64 {
    // In whole steps, so float noise (0.1 * 3) never accumulates.
    ((value / step).round() + direction) * step
}

/// `value` held inside `range`, on the nearest multiple of `step` from its
/// start. Both ends stay reachable when the step does not divide the range.
fn snap(value: f64, range: &RangeInclusive<f64>, step: Option<f64>) -> f64 {
    let (start, end) = (*range.start(), *range.end());
    let value = value.clamp(start, end);
    match step {
        Some(step) if value > start && value < end => {
            (start + ((value - start) / step).round() * step).clamp(start, end)
        }
        _ => value,
    }
}

/// `value` moved by `steps` whole steps of the grid from the range's start.
/// Between two grid points, the nearer one in that direction is one step away.
pub(crate) fn along(value: f64, range: &RangeInclusive<f64>, step: f64, steps: f64) -> f64 {
    let at = (value - range.start()) / step;
    // On a grid point, give or take float noise.
    let at = if (at - at.round()).abs() < 1e-6 {
        at.round()
    } else if steps > 0.0 {
        at.floor()
    } else {
        at.ceil()
    };
    range.start() + (at + steps) * step
}

/// `text` as a plain finite number ("NaN" and "inf" parse as `f64` but are
/// refused, keeping the previous value).
pub fn plain(text: &str) -> Option<f64> {
    text.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

/// The value of an arithmetic expression: numbers, `+ - * /` and their
/// typographic forms `− × ÷`, unary minus and parentheses, with the usual
/// precedence. `None` when it does not parse or divides by zero.
pub fn evaluate(text: &str) -> Option<f64> {
    let tokens: Vec<char> = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| match c {
            '−' => '-',
            '×' => '*',
            '÷' => '/',
            other => other,
        })
        .collect();
    let mut parser = Parser {
        tokens: &tokens,
        at: 0,
    };
    let value = parser.sum()?;
    (parser.at == tokens.len() && value.is_finite()).then_some(value)
}

struct Parser<'a> {
    tokens: &'a [char],
    at: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.tokens.get(self.at).copied()
    }

    fn sum(&mut self) -> Option<f64> {
        let mut value = self.product()?;
        while let Some(op @ ('+' | '-')) = self.peek() {
            self.at += 1;
            let rhs = self.product()?;
            value = if op == '+' { value + rhs } else { value - rhs };
        }
        Some(value)
    }

    fn product(&mut self) -> Option<f64> {
        let mut value = self.unary()?;
        while let Some(op @ ('*' | '/')) = self.peek() {
            self.at += 1;
            let rhs = self.unary()?;
            if op == '/' && rhs == 0.0 {
                return None;
            }
            value = if op == '*' { value * rhs } else { value / rhs };
        }
        Some(value)
    }

    fn unary(&mut self) -> Option<f64> {
        match self.peek()? {
            '-' => {
                self.at += 1;
                self.unary().map(|v| -v)
            }
            '+' => {
                self.at += 1;
                self.unary()
            }
            '(' => {
                self.at += 1;
                let value = self.sum()?;
                if self.peek() != Some(')') {
                    return None;
                }
                self.at += 1;
                Some(value)
            }
            _ => {
                let start = self.at;
                while self.peek().is_some_and(|c| c.is_ascii_digit() || c == '.') {
                    self.at += 1;
                }
                self.tokens[start..self.at]
                    .iter()
                    .collect::<String>()
                    .parse()
                    .ok()
            }
        }
    }
}

/// What a value field remembers between frames.
#[derive(Clone, Debug, Default)]
struct Edit {
    /// The editor's text while it is open.
    text: Option<String>,
    /// The value when the current drag began.
    drag_from: f64,
}

/// A numeric value field.
#[must_use = "add it with `ui.add`"]
pub struct ValueField<'a> {
    value: &'a mut f64,
    range: RangeInclusive<f64>,
    unit: Option<&'a str>,
    width: Option<f32>,
    small: bool,
    step: Option<f64>,
}

impl<'a> ValueField<'a> {
    pub fn new(value: &'a mut f64, range: RangeInclusive<f64>) -> Self {
        Self {
            value,
            range,
            unit: None,
            width: None,
            small: false,
            step: None,
        }
    }

    /// Keep values on multiples of `step` from the range's start, and make it
    /// the size of one arrow press. Zero or less means no step.
    pub fn step(mut self, step: f64) -> Self {
        self.step = (step.is_finite() && step > 0.0).then_some(step);
        self
    }

    /// A unit suffix such as "%" or "px".
    pub fn unit(mut self, unit: &'a str) -> Self {
        self.unit = Some(unit);
        self
    }

    /// Use a small control in a single-line footer.
    pub fn small(mut self) -> Self {
        self.small = true;
        self
    }

    /// Authored width; a non-default interface size may grow it to fit the text.
    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }
}

impl Widget for ValueField<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let Self {
            value,
            range,
            unit,
            width,
            small,
            step: grid,
        } = self;
        let chrome = Chrome::of(ui.ctx());
        let mut field = Style::of(ui.ctx());
        if small {
            field.height = chrome.style.control_small as f32;
        }
        let p = chrome.palette;
        let fine = range.end() - range.start() <= chrome.style.fine_span;
        let number_font = FontId::monospace(crate::collection::body_font(ui).size);
        let unit_font = FontId::new(
            chrome.style.text_label as f32 * chrome.text_scale,
            FontFamily::Monospace,
        );
        let unit_galley = unit.map(|u| {
            ui.painter()
                .layout_no_wrap(u.to_owned(), unit_font, p.text_faint)
        });
        let reserve = unit_galley.as_ref().map_or(0.0, |g| {
            (chrome.style.value_unit_reserve as f32)
                .max(chrome.style.space_snug as f32 + g.size().x + chrome.style.space_xs as f32)
        });
        let width = width.unwrap_or(chrome.style.value_width as f32);
        // Preserve every authored layout at the design's interface size.
        let (width, height) = if chrome.interface_size_scale == 1.0
            && crate::ui_scale::of(ui.ctx()).text_scale <= 1.0
        {
            (width, field.height)
        } else {
            let number_size = ui
                .painter()
                .layout_no_wrap(format(*value, fine), number_font.clone(), p.text)
                .size();
            let min_width = number_size.x
                + reserve
                + f32::from(field.padding.left)
                + f32::from(field.padding.right);
            let text_height = number_size
                .y
                .max(unit_galley.as_ref().map_or(0.0, |g| g.size().y));
            let min_height =
                text_height + f32::from(field.padding.top) + f32::from(field.padding.bottom);
            (
                width.max(min_width.ceil()),
                field.height.max(min_height.ceil()),
            )
        };
        // One id for the resting box and its editor, as egui's DragValue
        // has: the field edits while it has keyboard focus.
        let id = ui.next_auto_id();
        let (_, rect) = ui.allocate_space(vec2(width, height));
        let editing = ui.memory(|m| m.has_focus(id));
        let mut edit: Edit = ui.data(|d| d.get_temp(id)).unwrap_or_default();
        let before = *value;
        let clamp = |v: f64| snap(v, &range, grid);

        // Up and Down step while editing.
        if editing {
            let lock = EventFilter {
                vertical_arrows: true,
                ..EventFilter::default()
            };
            ui.memory_mut(|m| m.set_focus_lock_filter(id, lock));
            let steps = ui.input_mut(|i| {
                let mut steps = Vec::new();
                i.events.retain(|event| {
                    let egui::Event::Key {
                        key: key @ (Key::ArrowUp | Key::ArrowDown),
                        pressed: true,
                        modifiers,
                        ..
                    } = event
                    else {
                        return true;
                    };
                    let size: f64 = if modifiers.shift {
                        10.0
                    } else if modifiers.command {
                        0.1
                    } else {
                        1.0
                    };
                    steps.push((size, if *key == Key::ArrowUp { 1.0 } else { -1.0 }));
                    false
                });
                steps
            });
            for (size, direction) in steps {
                *value = match grid {
                    // A fine press is one whole step.
                    Some(grid) => clamp(along(*value, &range, grid, size.max(1.0) * direction)),
                    None => clamp(step(*value, size, direction)),
                };
                edit.text = Some(format(*value, fine));
            }
        }

        let inner = Rect::from_min_max(rect.min, pos2(rect.right() - reserve, rect.bottom()));
        let painter = ui.painter_at(rect.expand(1.0));
        painter.rect_filled(rect, field.radius, p.well());
        // Both modes take the same ids from the parent (the box's auto id and
        // one child cell), so opening the editor never renumbers the widgets
        // drawn after the field.
        let layout = egui::Layout::centered_and_justified(egui::Direction::TopDown);
        let mut cell = ui.new_child(
            UiBuilder::new()
                .scope_id(id.with("cell"))
                .max_rect(inner)
                .layout(layout),
        );
        let escaped = ui.input(|i| i.key_pressed(Key::Escape));
        let mut response;
        if editing {
            let mut text = edit.text.take().unwrap_or_else(|| format(*value, fine));
            let output = TextEdit::singleline(&mut text)
                .id(id)
                .frame(egui::Frame::new().inner_margin(field.padding))
                .font(number_font.clone())
                .align(egui::Align2::RIGHT_CENTER)
                .desired_width(inner.width())
                .min_size(inner.size());
            response = cell.add(output);
            if response.changed()
                && let Some(number) = plain(&text)
            {
                *value = clamp(number);
            }
            if response.lost_focus() {
                if !escaped && let Some(result) = evaluate(&text) {
                    *value = clamp(result);
                }
            } else {
                edit.text = Some(text);
            }
        } else {
            // Focus can leave before the editor sees it go (to a widget drawn
            // earlier in the frame): what was typed still applies.
            if let Some(text) = edit.text.take()
                && !escaped
                && let Some(result) = evaluate(&text)
            {
                *value = clamp(result);
            }
            response = ui.interact(rect, id, Sense::click_and_drag());
            // Scrubbing from the resting box; a click opens the editor.
            if response.drag_started() {
                edit.drag_from = *value;
            }
            if response.dragged() {
                let travel = ui.input(|i| {
                    i.pointer
                        .press_origin()
                        .zip(i.pointer.interact_pos())
                        .map(|(a, b)| b.x - a.x)
                });
                let rate = if fine {
                    crate::chrome::Chrome::of(ui.ctx()).style.fine_scrub_rate
                } else {
                    crate::chrome::Chrome::of(ui.ctx()).style.scrub_rate
                };
                *value = clamp(
                    ((edit.drag_from + f64::from(travel.unwrap_or(0.0)) * rate) / rate).round()
                        * rate,
                );
            }
            if response.clicked() {
                ui.memory_mut(|m| m.request_focus(id));
            }
            let galley = painter.layout_no_wrap(format(*value, fine), number_font, p.text);
            let x = inner.right()
                - f32::from(
                    Margin::symmetric(
                        crate::chrome::Chrome::of(ui.ctx()).style.space_md.round() as i8,
                        crate::chrome::Chrome::of(ui.ctx()).style.space_sm.round() as i8,
                    )
                    .right,
                )
                - galley.size().x;
            let at = pos2(x, rect.center().y - galley.size().y / 2.0)
                .round_to_pixels(ui.pixels_per_point());
            painter.galley(at, galley, p.text);
            response = response.on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
        }
        if let Some(galley) = unit_galley {
            let x = rect.right()
                - crate::chrome::Chrome::of(ui.ctx()).style.space_snug as f32
                - galley.size().x;
            let at = pos2(x, rect.center().y - galley.size().y / 2.0)
                .round_to_pixels(ui.pixels_per_point());
            painter.galley(at, galley, p.text_faint);
        }
        if chrome.style.bevels {
            chrome::bevel(&painter, rect, false, &p);
        }
        if editing || (chrome.high_contrast && !chrome.style.bevels) {
            // An open editor shows focus as a text field does (§3.15).
            painter.rect_stroke(
                rect,
                field.radius,
                field.stroke(&p, editing),
                StrokeKind::Inside,
            );
        }
        ui.data_mut(|d| d.insert_temp(id, edit));
        if *value != before {
            response.mark_changed();
        }
        if !editing {
            response.widget_info(|| WidgetInfo::drag_value(ui.is_enabled(), *value));
        }
        response
    }
}

/// A single-line text field, `width` wide and one control high.
pub fn text(ui: &mut Ui, text: &mut String, hint: &str, width: f32) -> Response {
    ui.add(text_edit(text, hint, width))
}

pub fn text_edit<'t>(text: &'t mut String, hint: &str, width: f32) -> TextField<'t> {
    TextField {
        text,
        hint: hint.to_owned(),
        width,
        body_font: None,
        id: None,
        salt: None,
        rows: None,
        search: false,
        clear_label: None,
        password: false,
        interactive: true,
        invalid: false,
        weak: false,
    }
}

#[must_use = "call show or add it with ui.add"]
pub struct TextField<'t> {
    text: &'t mut String,
    hint: String,
    width: f32,
    body_font: Option<FontId>,
    id: Option<egui::Id>,
    salt: Option<egui::IdSalt>,
    rows: Option<usize>,
    search: bool,
    clear_label: Option<String>,
    password: bool,
    interactive: bool,
    invalid: bool,
    weak: bool,
}

impl TextField<'_> {
    /// Use the body font the caller resolved for layout.
    pub fn body_font(mut self, font: FontId) -> Self {
        self.body_font = Some(font);
        self
    }

    pub fn id(mut self, id: egui::Id) -> Self {
        self.id = Some(id);
        self
    }

    pub fn id_salt(mut self, salt: impl egui::AsIdSalt) -> Self {
        self.salt = Some(egui::IdSalt::new(salt));
        self
    }

    pub fn password(mut self, password: bool) -> Self {
        self.password = password;
        self
    }

    pub fn multiline(mut self, rows: usize) -> Self {
        self.rows = Some(rows);
        self
    }

    pub fn search(mut self, search: bool) -> Self {
        self.search = search;
        self
    }

    pub fn clear_label(mut self, label: &str) -> Self {
        self.clear_label = Some(label.to_owned());
        self
    }

    pub fn interactive(mut self, interactive: bool) -> Self {
        self.interactive = interactive;
        self
    }

    pub fn invalid(mut self, invalid: bool) -> Self {
        self.invalid = invalid;
        self
    }

    pub fn weak(mut self, weak: bool) -> Self {
        self.weak = weak;
        self
    }

    pub fn show(self, ui: &mut Ui) -> egui::text_edit::TextEditOutput {
        let chrome = Chrome::of(ui.ctx());
        let style = &chrome.style;
        let field = Style::of(ui.ctx());
        let search = self.search && self.rows.is_none() && !self.password;
        let show_clear = search && self.interactive && !self.text.is_empty();
        let clear_height = style.field_clear_height as f32;
        let clear_space = (style.space_xs as f32 + clear_height).round() as i8;
        let gap = style.space_snug.round() as i8;
        let icon = style.icon_small.round() as i8;
        let inset = style.space_md.round() as i8;
        let mut padding = Margin::symmetric(inset, style.space_sm.round() as i8);
        if search {
            padding.left = inset.saturating_add(icon).saturating_add(gap);
        }
        if show_clear {
            padding.right = clear_space.saturating_add(gap);
        }
        let mut edit = if let Some(rows) = self.rows {
            TextEdit::multiline(self.text).desired_rows(rows)
        } else {
            TextEdit::singleline(self.text).align(egui::Align2::LEFT_CENTER)
        };
        if let Some(id) = self.id {
            edit = edit.id(id);
        } else if let Some(salt) = self.salt {
            edit = edit.id(ui.make_persistent_id(salt));
        }
        if self.weak {
            edit = edit.text_color(ui.visuals().weak_text_color());
        }
        let font = self
            .body_font
            .unwrap_or_else(|| egui::TextStyle::Body.resolve(ui.style()));
        let rows = self.rows.unwrap_or(1);
        let height = scaled_height(style, font.size, rows);
        let scale = text_scale(font.size);
        let line_height = style.line_height.max(style.text_label) as f32 * scale;
        let row_height = ui.fonts_mut(|fonts| fonts.row_height(&font));
        let old_spacing = ui.spacing().extra_text_line_spacing;
        let old_caret_width = ui.visuals().text_cursor.stroke.width;
        // A tall font can require negative spacing to keep the Craft line advance.
        ui.spacing_mut().extra_text_line_spacing = line_height - row_height;
        ui.visuals_mut().text_cursor.stroke.width = style.field_caret_width as f32;
        let mut output = edit
            .hint_text(
                egui::RichText::new(&self.hint)
                    .font(font.clone())
                    .line_height((row_height > line_height).then_some(line_height)),
            )
            .font(font)
            .desired_width(self.width)
            .password(self.password)
            .interactive(self.interactive)
            .frame(
                egui::Frame::new()
                    .inner_margin(padding)
                    .corner_radius(style.control_radius)
                    .fill(chrome.palette.well()),
            )
            .min_size(vec2(0.0, height))
            .show(ui);
        ui.spacing_mut().extra_text_line_spacing = old_spacing;
        ui.visuals_mut().text_cursor.stroke.width = old_caret_width;
        let response = &mut output.response.response;
        if !self.hint.is_empty() {
            *response = response.clone().accessible_name(&self.hint);
        }
        let focused = self.interactive && response.enabled() && response.has_focus();
        let palette = &chrome.palette;
        let focus = field.stroke(palette, true).color;
        let border = if focused {
            focus
        } else if self.invalid {
            ui.visuals().error_fg_color
        } else {
            palette.field_border
        };
        let rect = response.rect;
        // At rest the fill marks the field; an outline means something.
        if focused || self.invalid || chrome.high_contrast {
            ui.painter().rect_stroke(
                rect,
                style.control_radius,
                Stroke::new(
                    if focused {
                        field.focus_width
                    } else {
                        style.hairline_width as f32
                    },
                    border,
                ),
                StrokeKind::Inside,
            );
        }
        if focused && self.invalid {
            ui.painter().rect_stroke(
                rect.shrink(field.focus_width),
                style.control_radius.saturating_sub(field.focus_width as u8),
                Stroke::new(style.hairline_width as f32, ui.visuals().error_fg_color),
                StrokeKind::Inside,
            );
        }
        if search {
            let side = f32::from(icon);
            let centre = pos2(rect.left() + f32::from(inset) + side / 2.0, rect.center().y);
            paint_icon(ui, Icon::Search, centre, side, palette.text_faint);
            if show_clear && !self.text.is_empty() {
                let centre = pos2(
                    rect.right() - f32::from(clear_space) + clear_height / 2.0,
                    rect.center().y,
                );
                let target = Rect::from_center_size(centre, egui::Vec2::splat(clear_height));
                let label = self.clear_label.as_deref().unwrap_or("Clear search");
                let clear = ui
                    .interact(target, response.id.with("clear"), Sense::click())
                    .with_tooltip(label);
                clear.widget_info(|| {
                    WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label)
                });
                paint_icon(
                    ui,
                    Icon::X,
                    centre,
                    style.field_clear_icon as f32,
                    palette.text_faint,
                );
                if clear.clicked() {
                    self.text.clear();
                    response.request_focus();
                    response.mark_changed();
                    ui.ctx().request_repaint();
                }
            }
        }
        output
    }
}

fn text_scale(body_size: f32) -> f32 {
    body_size / design::default_typography(design::TypographyRole::Ui).font_size as f32
}

/// Minimum outer height for the resolved body size and requested line count.
/// Round up to whole points so the scene layout can round its cell edges
/// without cutting into the scaled line advance or its padding.
pub fn text_height(ctx: &egui::Context, body_size: f32, rows: usize) -> f32 {
    scaled_height(&Chrome::of(ctx).style, body_size, rows)
}

fn scaled_height(style: &design::ResolvedStyle, body_size: f32, rows: usize) -> f32 {
    let line_height = style.line_height.max(style.text_label) as f32 * text_scale(body_size);
    let padding = f32::from(style.space_sm.round() as i8);
    let content = rows.max(1) as f32 * line_height + 2.0 * padding;
    design::geometry::even_min(content.max(design::text_field::height(style, rows)))
}

impl Widget for TextField<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        self.show(ui).response.response
    }
}

/// A search field with leading search and trailing clear controls.
pub fn search(ui: &mut Ui, text: &mut String, hint: &str, width: f32) -> Response {
    ui.add(text_edit(text, hint, width).search(true))
}

/// The installed value of the former `HEIGHT` constant.
pub fn height_of(ctx: &egui::Context) -> f32 {
    crate::chrome::Chrome::of(ctx).style.control as f32
}

/// The installed value of the former `VALUE_WIDTH` constant.
pub fn value_width_of(ctx: &egui::Context) -> f32 {
    crate::chrome::Chrome::of(ctx).style.value_width as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_interface_size_keeps_authored_field_geometry() {
        let base = crate::Theme::embedded();
        let ui_size = design::active_typography(Some(base.typography()), design::TypographyRole::Ui)
            .font_size as f32;
        for size in [None, Some(ui_size)] {
            let ctx = egui::Context::default();
            let theme = crate::Theme::embedded()
                .with_overlay(crate::theme::Overlay {
                    size,
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(theme.interface_size_scale(), 1.0);
            crate::install(&ctx, &theme);
            let mut value = 18.0;
            let mut output = ctx.run_ui(Default::default(), |ui| {
                let rect = ui
                    .add(
                        ValueField::new(&mut value, 9.0..=18.0)
                            .unit("px")
                            .width(74.0),
                    )
                    .rect;
                assert_eq!(rect.size(), vec2(74.0, Style::of(ui.ctx()).height));
            });
            output.textures_delta.clear();
        }
    }

    #[test]
    fn value_field_keeps_the_number_and_unit_inside_at_the_largest_interface_font() {
        for minimum in [None, Some(10.0)] {
            let ctx = egui::Context::default();
            let theme = crate::Theme::embedded()
                .with_overlay(crate::theme::Overlay {
                    size: Some(18.0),
                    weight: Some(700),
                    ..Default::default()
                })
                .unwrap();
            crate::install(&ctx, &theme);
            let mut rect = Rect::NOTHING;
            let mut value = 18.0;
            let mut output = ctx.run_ui(Default::default(), |ui| {
                let mut field = ValueField::new(&mut value, 9.0..=18.0).unit("px");
                if let Some(width) = minimum {
                    field = field.width(width);
                }
                rect = ui.add(field).rect;
            });
            output.textures_delta.clear();
            let mut labels = 0;
            for clipped in &output.shapes {
                if let egui::Shape::Text(text) = &clipped.shape
                    && ["18.00", "px"].contains(&text.galley.job.text.as_str())
                {
                    labels += 1;
                    assert_eq!(
                        text.galley.job.sections[0].format.font_id.size,
                        theme.style().body_size as f32,
                    );
                    let bounds = Rect::from_min_size(text.pos, text.galley.size());
                    assert!(rect.contains_rect(bounds), "{bounds:?} outside {rect:?}");
                    assert!(clipped.clip_rect.contains_rect(bounds));
                }
            }
            assert_eq!(labels, 2);
        }
    }

    #[test]
    fn numbers_show_without_needless_decimals() {
        assert_eq!(format(100.0, false), "100");
        assert_eq!(format(12.5, false), "12.5");
        assert_eq!(format(12.25, false), "12.25");
        assert_eq!(format(0.5, true), "0.50");
        assert!(is_fine(&(0.0..=10.0)) && !is_fine(&(0.0..=100.0)));
    }

    #[test]
    fn steps_round_to_the_step_first() {
        assert_eq!(step(55.4, 1.0, 1.0), 56.0);
        assert_eq!(step(55.6, 1.0, -1.0), 55.0);
        assert_eq!(step(55.0, 1.0, 1.0), 56.0);
        assert_eq!(step(50.0, 10.0, -1.0), 40.0);
        assert!((step(0.2, 0.1, 1.0) - 0.3).abs() < 1e-9);
    }

    #[test]
    fn a_stepped_field_stays_on_its_grid_and_reaches_both_ends() {
        let range = -10.0..=12.0;
        assert_eq!(snap(1.0, &range, Some(5.0)), 0.0);
        assert_eq!(snap(3.0, &range, Some(5.0)), 5.0);
        assert_eq!(snap(12.0, &range, Some(5.0)), 12.0);
        assert_eq!(snap(99.0, &range, Some(5.0)), 12.0);
        assert_eq!(snap(-99.0, &range, Some(5.0)), -10.0);
        assert_eq!(snap(1.25, &range, None), 1.25);
        // The end is off the grid: one step down is the grid point below it.
        assert_eq!(along(12.0, &range, 5.0, -1.0), 10.0);
        assert_eq!(along(12.0, &range, 5.0, -10.0), -35.0);
        assert_eq!(along(7.0, &range, 5.0, 1.0), 10.0);
        assert_eq!(along(7.0, &range, 5.0, -1.0), 5.0);
        assert!((along(0.3, &(0.0..=1.0), 0.1, 1.0) - 0.4).abs() < 1e-9);
    }

    #[test]
    fn an_arrow_press_moves_a_stepped_field_by_its_step() {
        let ctx = egui::Context::default();
        crate::install(&ctx, &crate::Theme::embedded());
        let mut value = 40.0;
        let mut press = |key: Option<Key>, modifiers: egui::Modifiers| {
            let events = key
                .map(|key| egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                })
                .into_iter()
                .collect();
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    ui.add(ValueField::new(&mut value, 0.0..=498.0).step(5.0))
                        .request_focus();
                },
            );
            output.textures_delta.clear();
            value
        };
        press(None, egui::Modifiers::NONE);
        assert_eq!(press(Some(Key::ArrowUp), egui::Modifiers::NONE), 45.0);
        assert_eq!(press(Some(Key::ArrowDown), egui::Modifiers::NONE), 40.0);
        assert_eq!(press(Some(Key::ArrowUp), egui::Modifiers::SHIFT), 90.0);
        assert_eq!(press(Some(Key::ArrowUp), egui::Modifiers::COMMAND), 95.0);
        for _ in 0..9 {
            press(Some(Key::ArrowUp), egui::Modifiers::SHIFT);
        }
        assert_eq!(press(None, egui::Modifiers::NONE), 498.0);
        assert_eq!(press(Some(Key::ArrowDown), egui::Modifiers::NONE), 495.0);
    }

    #[test]
    fn arithmetic_takes_both_spellings_and_precedence() {
        assert_eq!(evaluate("100"), Some(100.0));
        assert_eq!(evaluate("10 + 5 × 2"), Some(20.0));
        assert_eq!(evaluate("(10 + 5) * 2"), Some(30.0));
        assert_eq!(evaluate("90 ÷ 3 − 5"), Some(25.0));
        assert_eq!(evaluate("-4/2"), Some(-2.0));
        assert_eq!(evaluate("1/0"), None);
        assert_eq!(evaluate("2 +"), None);
        assert_eq!(evaluate("abc"), None);
    }

    #[test]
    fn non_finite_plain_input_is_refused() {
        assert_eq!(plain(" 12.5 "), Some(12.5));
        for text in ["NaN", "nan", "inf", "-infinity", "1e999"] {
            assert_eq!(plain(text), None, "{text}");
        }
        assert_eq!(evaluate("NaN"), None);
    }
}
