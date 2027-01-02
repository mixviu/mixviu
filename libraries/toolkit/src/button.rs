// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Buttons (chrome specification §3.8, §3.13): square icon buttons for bars,
//! the title bar and the icon rail; the default-action ("primary") and
//! secondary push buttons of dialogs; and a frameless text link.
//!
//! Icon button states (§3.8):
//!
//! | state | fill | outline | icon tint |
//! |---|---|---|---|
//! | rest | none | none | `icon` |
//! | hover | `hover` | none | `text` |
//! | selected | `accent_soft` | 1 pt `accent_border` inside | `accent_text` |
//!
//! The rail variant is `card` with a 1 pt `card_border` and `text` when on,
//! `hover` and `text` on hover, and `text_faint` at rest.
//!
//! Push buttons and scene buttons share the Craft face geometry. The caller
//! supplies the state colours from its own resolved theme.
//!
//! Disabled buttons need nothing here: a disabled `Ui` paints at
//! `disabled_alpha` (50%, §1.4).

use crate::chrome::Chrome;
use crate::icons::{self, Icon};
use crate::tooltip::TooltipResponse;
use design::family::{button as tokens, style::SecondaryButton};
use design::{
    ButtonCellKey, ButtonSize, ButtonVariant, InteractionState, ResolvedButtonCell,
    ResolvedButtonTable,
};
use egui::emath::GuiRounding;
use egui::{
    Color32, CornerRadius, FontId, Rect, Response, Role, Sense, Stroke, StrokeKind, Ui, Vec2,
    Widget, WidgetInfo, pos2, vec2,
};
use std::sync::Arc;

/// The shape, colours and content shared by native and scene buttons.
pub struct Face {
    pub radius: f32,
    pub fill: Option<Color32>,
    pub border: Stroke,
    pub focus: Stroke,
    pub ink: Color32,
    pub icon_gap: f32,
}

impl Face {
    fn for_scene(chrome: &Chrome, cell: &ResolvedButtonCell, panel: bool) -> Self {
        use crate::style::colour;
        let style = &chrome.style;
        let radius = if panel {
            cell.radius as f32
        } else {
            style.control_radius as f32
        };
        let border = if chrome.high_contrast {
            let line = if panel {
                cell.border_width.max(style.hairline_width) as f32
            } else {
                style.hairline_width as f32
            };
            cell.border.map_or_else(
                || Stroke::new(line, chrome.palette.field_border),
                |ink| Stroke::new(line, colour(ink)),
            )
        } else {
            Stroke::NONE
        };
        Self {
            radius,
            fill: Some(colour(cell.pair.surface)),
            border,
            focus: cell.ring.map_or(Stroke::NONE, |ink| {
                Stroke::new(style.focus_ring as f32, colour(ink))
            }),
            ink: colour(cell.pair.foreground),
            icon_gap: style.space_snug as f32,
        }
    }

    pub fn paint(
        self,
        ui: &Ui,
        rect: Rect,
        label: Option<Arc<egui::Galley>>,
        icon: Option<(Icon, f32)>,
    ) {
        let painter = ui.painter();
        if let Some(fill) = self.fill {
            painter.rect_filled(rect, self.radius, fill);
        }
        painter.rect_stroke(rect, self.radius, self.border, StrokeKind::Inside);
        painter.rect_stroke(rect, self.radius, self.focus, StrokeKind::Middle);

        let label = label.filter(|text| !text.job.text.is_empty());
        let text_width = label.as_ref().map_or(0.0, |text| text.size().x);
        let gap = if label.is_some() && icon.is_some() {
            self.icon_gap
        } else {
            0.0
        };
        let icon_width = icon.map_or(0.0, |(_, side)| side);
        let start = rect.center().x - (text_width + gap + icon_width) / 2.0;
        if let Some((icon, side)) = icon {
            let centre = if label.is_some() {
                pos2(start + side / 2.0, rect.center().y)
            } else {
                rect.center()
            };
            paint_icon(ui, icon, centre, side, self.ink);
        }
        if let Some(label) = label {
            let at = pos2(
                start + icon_width + gap,
                rect.center().y - label.size().y / 2.0,
            );
            painter.galley(
                at.round_to_pixels(painter.pixels_per_point()),
                label,
                self.ink,
            );
        }
    }
}

#[derive(Debug)]
struct SceneStyle {
    sizes: Arc<design::ResolvedStyle>,
    table: ResolvedButtonTable,
    roles: design::roles::Roles,
    line_height: f32,
    scale: f32,
    house: bool,
}

impl SceneStyle {
    fn for_theme(theme: &crate::Theme, sizes: Arc<design::ResolvedStyle>) -> Self {
        let record =
            design::active_typography(Some(theme.typography()), design::TypographyRole::Ui);
        let scale = theme.interface_size_scale() * theme.ui().text_scale as f32;
        let line_height = record
            .line_height
            .map_or_else(|| body_font(&sizes).size * 1.2, |h| h as f32 * scale);
        Self {
            sizes,
            table: theme.design().tables().button.clone(),
            roles: crate::style::roles(theme),
            line_height,
            scale,
            house: design::desktop_tint::is_projected(theme.dictionary()),
        }
    }

    fn of(ctx: &egui::Context) -> Arc<Self> {
        ctx.data(|data| data.get_temp(egui::Id::unique("toolkit.scene-button")))
            .unwrap_or_else(|| {
                static DEFAULT: std::sync::OnceLock<Arc<SceneStyle>> = std::sync::OnceLock::new();
                DEFAULT
                    .get_or_init(|| {
                        let theme = crate::Theme::embedded();
                        Arc::new(Self::for_theme(&theme, Arc::new(theme.style())))
                    })
                    .clone()
            })
    }
}

pub(crate) fn control_selection(ctx: &egui::Context) -> design::roles::ControlSelection {
    SceneStyle::of(ctx).roles.control_selection()
}

pub(crate) fn install_scene_style(
    ctx: &egui::Context,
    theme: &crate::Theme,
    sizes: Arc<design::ResolvedStyle>,
) {
    let style = Arc::new(SceneStyle::for_theme(theme, sizes));
    ctx.data_mut(|data| data.insert_temp(egui::Id::unique("toolkit.scene-button"), style));
}

/// Resolved scene ports. The accessor keeps the toolkit independent of the
/// document format and works for both tree nodes and instantiated list rows.
#[derive(Debug)]
pub struct SceneButton {
    pub name: String,
    pub enabled: bool,
    pub motion: bool,
    icon: Option<Icon>,
    icon_size: Option<f32>,
    width: Option<f32>,
    height: Option<f32>,
    size: ButtonSize,
    variant: ButtonVariant,
    panel: bool,
    icon_only: bool,
    selected: Option<bool>,
    exclusive: bool,
    pill: bool,
    activate_on_press: bool,
    outline: String,
    outline_offset: f32,
    outline_width: f32,
    // Each host retains this specification in its own context. Do not reuse
    // a galley across passes, since the font atlas may have been rebuilt.
    measured: std::sync::Mutex<Option<Measurement>>,
}

#[derive(Debug)]
struct Measurement {
    pass: u64,
    width: f32,
    scale: f32,
    style: Arc<SceneStyle>,
    atlas: Arc<egui::Galley>,
    layout: ButtonLayout,
}

#[derive(Clone, Debug)]
pub struct ButtonLayout {
    pub size: Vec2,
    label: Option<Arc<egui::Galley>>,
    icon: Option<(Icon, f32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activation {
    PointerPress,
    Click,
}

#[derive(Clone)]
struct PrimaryPress {
    pass: u64,
    downs: Arc<[egui::Id]>,
    held_owner: Option<Option<egui::Id>>,
    held_started_here: bool,
    released_owner: Option<Option<egui::Id>>,
    released_started_here: bool,
    held_early: Option<egui::Id>,
    released_early: Option<egui::Id>,
}

impl PrimaryPress {
    fn begin(ctx: &egui::Context, pass: u64, previous: Option<Self>) -> Self {
        let edges = ctx.input(|i| {
            i.events
                .iter()
                .filter_map(|event| match event {
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        ..
                    } => Some(pressed.then_some(*pos)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        });
        let mut press = Self {
            pass,
            downs: Arc::default(),
            held_owner: previous.as_ref().and_then(|press| press.held_owner),
            held_started_here: false,
            released_owner: None,
            released_started_here: false,
            held_early: previous.and_then(|press| press.held_early),
            released_early: None,
        };
        let mut downs = Vec::new();
        for edge in edges {
            if let Some(pos) = edge {
                let owner = press_owner(ctx, pos);
                downs.extend(owner);
                press.held_owner = Some(owner);
                press.held_started_here = true;
                press.held_early = None;
            } else {
                press.released_owner = press.held_owner.take();
                press.released_started_here = std::mem::take(&mut press.held_started_here);
                press.released_early = press.held_early.take();
            }
        }
        press.downs = downs.into();
        press
    }
}

fn press_owner(ctx: &egui::Context, position: egui::Pos2) -> Option<egui::Id> {
    // egui hit-tests at the final pointer position. If the pointer moved
    // after the down, look up the clipped, stacked widgets at the down instead.
    if ctx.pointer_interact_pos() == Some(position) {
        return ctx.viewport(|v| v.hits.click.map(|w| w.id));
    }
    let layer = ctx.layer_id_at(position)?;
    let local = ctx.layer_transform_from_global(layer).unwrap_or_default() * position;
    ctx.viewport(|v| {
        v.prev_pass
            .widgets
            .get_layer(layer)
            .filter(|w| w.visible && w.enabled && w.sense.senses_click())
            .filter(|w| w.interact_rect.is_positive() && w.interact_rect.contains(local))
            .last()
            .map(|w| w.id)
    })
}

/// The caller supplies the original stroke box and the ancestor clip.
/// Negative offsets can consume the whole box. Never invert it.
pub fn paint_outline(
    painter: &egui::Painter,
    rect: Rect,
    radius: f32,
    offset: f32,
    stroke: Stroke,
) {
    let rect = rect.expand(offset);
    if rect.is_positive() && stroke.width > 0.0 {
        let radius = (radius + offset).clamp(0.0, rect.width().min(rect.height()) * 0.5);
        painter.rect_stroke(rect, radius, stroke, StrokeKind::Inside);
    }
}

impl SceneButton {
    pub fn parse<'a>(port: impl Fn(&str) -> Option<&'a serde_json::Value>) -> Self {
        let text = |key| port(key).and_then(serde_json::Value::as_str).unwrap_or("");
        let number = |key| {
            port(key)
                .and_then(serde_json::Value::as_f64)
                .map(|n| n as f32)
        };
        let flag = |key| port(key).and_then(serde_json::Value::as_bool);
        let icon = Icon::from_name(text("icon"));
        Self {
            name: text("label").into(),
            enabled: flag("enabled") != Some(false),
            motion: flag("motion") != Some(false),
            icon,
            icon_size: number("icon_size"),
            width: number("width"),
            height: number("height"),
            size: ButtonSize::ALL
                .into_iter()
                .find(|size| size.name() == text("button_size"))
                .unwrap_or_default(),
            variant: match text("tone") {
                "primary" => ButtonVariant::Primary,
                "danger" => ButtonVariant::Destructive,
                _ => ButtonVariant::Default,
            },
            panel: text("button_style") == "panel",
            selected: flag("selected"),
            exclusive: flag("exclusive") == Some(true),
            pill: text("button_style") == "pill",
            activate_on_press: flag("activate_on_press") == Some(true),
            outline: text("outline").into(),
            outline_offset: number("outline_offset").unwrap_or_default(),
            outline_width: number("outline_width").unwrap_or(1.0),
            measured: Default::default(),
            icon_only: icon.is_some() && flag("icon_with_label") != Some(true),
        }
    }

    /// One activation, including a down and up delivered in the same frame.
    /// Keyboard and accessibility clicks have no pointer release to suppress.
    pub fn activations(&self, response: &Response) -> impl Iterator<Item = Activation> + use<> {
        use egui::PointerButton::Primary;
        let ctx = &response.ctx;
        let edge = ctx.input(|i| i.pointer.primary_pressed() || i.pointer.button_released(Primary));
        let mut suppress = false;
        let mut early = 0;
        let enabled = response.enabled() && self.enabled;
        if edge {
            let key = crate::window_id(ctx.viewport_id(), "scene-button-primary");
            let pass = ctx.cumulative_pass_nr();
            let mut press = ctx.data(|d| d.get_temp::<PrimaryPress>(key));
            if press.as_ref().is_none_or(|press| press.pass != pass) {
                press = Some(PrimaryPress::begin(ctx, pass, press));
            }
            let mut press = press.unwrap();
            if enabled && self.activate_on_press {
                early = press.downs.iter().filter(|id| **id == response.id).count();
                if press.held_started_here && press.held_owner == Some(Some(response.id)) {
                    press.held_early = Some(response.id);
                }
            }
            suppress = press.released_early == Some(response.id)
                || press.released_owner.is_some_and(|owner| {
                    owner != Some(response.id)
                        || (press.released_started_here && self.activate_on_press)
                });
            ctx.data_mut(|d| d.insert_temp(key, press));
        }
        let click = if !enabled {
            false
        } else if suppress && response.clicked_by(Primary) {
            let focused = response.has_focus();
            ctx.input(|i| {
                (focused && (i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Space)))
                    || i.has_accesskit_action_request(response.id, egui::accesskit::Action::Click)
            })
        } else {
            response.clicked()
        };
        std::iter::repeat_n(Activation::PointerPress, early)
            .chain(click.then_some(Activation::Click))
    }

    pub fn label(&self) -> &str {
        if self.icon_only { "" } else { &self.name }
    }

    pub fn key(&self, interaction: InteractionState) -> ButtonCellKey {
        ButtonCellKey {
            variant: self.variant,
            size: self.size,
            interaction,
            focus_visible: false,
        }
    }

    /// Both hosts shape with egui's proportional fonts and placeholder ink.
    /// The panel supplies its retained galley cache for that atlas. The
    /// constraint is the full box, so release padding before breaking a label.
    pub fn measure(
        &self,
        ctx: &egui::Context,
        width: f32,
        atlas: Arc<egui::Galley>,
        shape: impl FnOnce(&str, FontId, f32) -> Arc<egui::Galley>,
    ) -> ButtonLayout {
        let width = width.max(0.0);
        let pass = ctx.cumulative_pass_nr();
        let style = SceneStyle::of(ctx);
        let scale = ctx.pixels_per_point();
        if let Some(cached) = &*self.measured.lock().unwrap()
            && cached.pass == pass
            && cached.scale == scale
            && Arc::ptr_eq(&cached.style, &style)
            && Arc::ptr_eq(&cached.atlas, &atlas)
            && (cached.width == width
                || (cached.width.is_infinite()
                    && self.width.is_none()
                    && cached.layout.size.x <= width))
        {
            return cached.layout.clone();
        }
        let sizes = &style.sizes;
        let geometry = tokens::ButtonGeometry::for_size(sizes, self.size);
        let icon = self.icon.map(|icon| {
            let side = self.icon_size.unwrap_or(if self.panel {
                sizes.icon_small as f32
            } else if self.label().is_empty() {
                geometry.glyph
            } else {
                geometry.icon
            });
            (icon, side)
        });
        let room = icon.map_or(0.0, |(_, side)| side + sizes.space_snug as f32);
        let font = body_font(sizes);
        let label =
            (!self.label().is_empty()).then(|| shape(self.label(), font, (width - room).max(0.0)));
        let ink = label.as_ref().map_or(Vec2::ZERO, |g| g.size());
        let (padding, natural) = if self.panel {
            (
                sizes.space_wide as f32,
                style.line_height + sizes.space_md as f32,
            )
        } else {
            (2.0 * geometry.padding(sizes), geometry.height)
        };
        let side = icon.map_or(0.0, |(_, side)| side);
        let height = self.height.unwrap_or(natural).max(ink.y).max(side);
        let height = if self.height.is_some() && (style.scale <= 1.0 || label.is_none()) {
            height
        } else {
            design::geometry::even_min(height)
        };
        let natural_width = if label.is_none() && icon.is_some() {
            design::geometry::even_min(natural.max(side))
        } else {
            (ink.x + padding + room).ceil()
        };
        let content_width = ink.x + if label.is_some() { room } else { side };
        let size = vec2(
            self.width
                .unwrap_or(natural_width)
                .min(width)
                .max(content_width),
            height,
        );
        let layout = ButtonLayout { size, label, icon };
        *self.measured.lock().unwrap() = Some(Measurement {
            pass,
            width,
            scale,
            style,
            atlas,
            layout: layout.clone(),
        });
        layout
    }

    pub fn inline_layout(&self, ui: &Ui, available: f32) -> ButtonLayout {
        let width = self.width.unwrap_or(available);
        let atlas = ui.fonts_mut(|fonts| fonts.layout_job(Default::default()));
        self.measure(ui.ctx(), width, atlas, |label, font, width| {
            ui.painter()
                .layout(label.to_owned(), font, Color32::PLACEHOLDER, width)
        })
    }

    pub fn inline(&self, ui: &mut Ui, layout: ButtonLayout) -> Response {
        let (rect, response) =
            ui.allocate_exact_size(layout.size, crate::titlebar::sense(ui, Sense::click()));
        self.paint(ui, rect, &response, layout, self.motion);
        response
    }

    /// Return the painted box for presentation readback. Travel never moves the hit.
    pub fn paint(
        &self,
        ui: &Ui,
        rect: Rect,
        response: &Response,
        layout: ButtonLayout,
        motion: bool,
    ) -> Rect {
        let enabled = self.enabled && ui.is_enabled();
        if let Some(selected) = self.selected {
            response
                .widget_info(|| WidgetInfo::selected(Role::Button, enabled, selected, &self.name));
            ui.ctx()
                .accesskit_node_builder(response.id, |node| node.set_selected(selected));
        } else {
            response.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, &self.name));
        }
        if !ui.is_rect_visible(rect) {
            return rect;
        }
        let interaction = if !enabled {
            InteractionState::Disabled
        } else if response.is_pointer_button_down_on() {
            InteractionState::Pressed
        } else if response.hovered() {
            InteractionState::Hovered
        } else {
            InteractionState::Resting
        };
        let mut key = self.key(interaction);
        key.focus_visible = enabled && response.has_focus();
        let chrome = Chrome::of(ui.ctx());
        let sizes = &chrome.style;
        let rect = if self.panel {
            let travel = crate::scene_motion::scalar(
                ui.ctx(),
                response.id.with("press"),
                if interaction == InteractionState::Pressed {
                    sizes.panel_button_travel
                } else {
                    0.0
                },
                90.0,
                motion,
            );
            rect.translate(vec2(0.0, travel))
        } else {
            rect
        };
        let style = SceneStyle::of(ui.ctx());
        let mut face = Face::for_scene(&chrome, style.table.cell(key), self.panel);
        if self.pill {
            face.radius = rect.width().min(rect.height()) * 0.5;
        }
        let role = |name| crate::style::colour(style.roles.colour(name).expect("design role"));
        if interaction == InteractionState::Pressed || (self.selected == Some(true) && enabled) {
            let hover = interaction == InteractionState::Hovered;
            let selected = style.roles.control_selection();
            face.fill = Some(crate::style::colour(if hover {
                selected.hover
            } else {
                selected.fill
            }));
            face.ink = crate::style::colour(selected.ink);
            if chrome.high_contrast {
                face.border = Stroke::new(
                    face.border.width,
                    role(if hover {
                        "selected.hover.border"
                    } else {
                        "selected.border"
                    }),
                );
            }
        } else if interaction == InteractionState::Resting && self.exclusive {
            face.fill = None;
        } else if interaction == InteractionState::Resting && self.variant == ButtonVariant::Default
        {
            face.fill = Some(if style.house {
                chrome.palette.well()
            } else {
                crate::chrome::well(
                    face.fill.expect("button cell fill"),
                    chrome.palette.chrome,
                    face.ink,
                )
            });
        } else if interaction == InteractionState::Hovered
            && self.variant == ButtonVariant::Default
            && style.house
        {
            face.fill = Some(chrome.palette.well_hover());
        }
        let radius = face.radius;
        let focus = std::mem::replace(&mut face.focus, Stroke::NONE);
        face.paint(ui, rect, layout.label, layout.icon);
        if !self.outline.is_empty() {
            let colour = if let Some(name) = self.outline.strip_prefix("panel.") {
                style.roles.panel(name).map(crate::style::colour)
            } else if let Some(name) = self.outline.strip_prefix("design.") {
                style.roles.colour(name).map(crate::style::colour)
            } else {
                design::Colour8::from_hex(&self.outline).map(|c| {
                    let [r, g, b, a] = c.0;
                    Color32::from_rgba_unmultiplied(r, g, b, a)
                })
            };
            if let Some(colour) = colour {
                paint_outline(
                    ui.painter(),
                    rect,
                    radius,
                    self.outline_offset,
                    Stroke::new(self.outline_width, colour),
                );
            }
        }
        ui.painter()
            .rect_stroke(rect, radius, focus, StrokeKind::Middle);
        rect
    }
}

/// Which family of icon button (§3.8).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IconKind {
    /// Title bar and options bar.
    #[default]
    Bar,
    /// The icon rail's toggles.
    Rail,
}

/// A square button showing one Lucide icon.
#[must_use = "add it with `ui.add`"]
pub struct IconButton {
    icon: Icon,
    size: Option<f32>,
    glyph: Option<f32>,
    selected: bool,
    kind: IconKind,
    tooltip: Option<String>,
    titlebar: bool,
    chrome_states: bool,
    control_size: ButtonSize,
}

impl IconButton {
    pub fn new(icon: Icon) -> Self {
        Self {
            icon,
            size: None,
            glyph: None,
            selected: false,
            kind: IconKind::Bar,
            tooltip: None,
            titlebar: false,
            chrome_states: false,
            control_size: ButtonSize::default(),
        }
    }

    /// The side of a plain icon button of `size`, for a caller that has to
    /// know its room before drawing it.
    pub fn side_of(ctx: &egui::Context, size: ButtonSize) -> f32 {
        tokens::ButtonGeometry::for_size(&Chrome::of(ctx).style, size).height
    }

    /// A pane button scales its target with density and keeps the small icon.
    pub fn toolbar(ui: &Ui, icon: Icon) -> Self {
        let style = &Chrome::of(ui.ctx()).style;
        Self {
            size: Some(style.control as f32),
            glyph: Some(style.icon_small as f32),
            ..Self::new(icon)
        }
    }

    pub fn toolbar_side(ui: &Ui) -> f32 {
        Chrome::of(ui.ctx()).style.control as f32
    }

    /// The box's side; the icon is 52% of it.
    pub fn size(mut self, size: f32) -> Self {
        self.size = Some(size);
        self
    }

    /// The semantic size of an icon button without an explicit box size.
    pub fn control_size(mut self, size: ButtonSize) -> Self {
        self.control_size = size;
        self
    }

    /// Toggled on.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Title-band actions share the menu titles' ink, retaining their fills.
    pub fn titlebar(mut self) -> Self {
        self.titlebar = true;
        self
    }

    /// Window-menu action styling, keeping the ordinary bar icon tint.
    pub(crate) fn chrome_states(mut self) -> Self {
        self.chrome_states = true;
        self
    }

    /// The icon rail's colours.
    pub fn rail(mut self) -> Self {
        self.kind = IconKind::Rail;
        self
    }

    /// The tooltip, which is also the button's accessible name.
    pub fn tooltip(mut self, text: impl Into<String>) -> Self {
        self.tooltip = Some(text.into());
        self
    }
}

impl Widget for IconButton {
    fn ui(self, ui: &mut Ui) -> Response {
        let Self {
            icon,
            size,
            glyph,
            selected,
            kind,
            tooltip,
            titlebar,
            chrome_states,
            control_size,
        } = self;
        let chrome = Chrome::of(ui.ctx());
        let geometry = tokens::ButtonGeometry::for_size(&chrome.style, control_size);
        let chrome_button = chrome_states || titlebar || kind == IconKind::Rail;
        let custom_glyph = size.is_some() || chrome_button;
        let size = size.unwrap_or(if chrome_button {
            chrome.style.control as f32
        } else {
            Self::side_of(ui.ctx(), control_size)
        });
        let (rect, response) = ui.allocate_exact_size(
            Vec2::splat(size),
            crate::titlebar::sense(ui, Sense::click()),
        );
        let name = tooltip.clone().unwrap_or_else(|| icon.name().to_owned());
        response
            .widget_info(|| WidgetInfo::selected(Role::Button, ui.is_enabled(), selected, &name));
        if ui.is_rect_visible(rect) {
            let p = &chrome.palette;
            let hot = response.hovered() || response.is_pointer_button_down_on();
            let (fill, outline, tint) = match kind {
                IconKind::Bar if selected => {
                    (Some(p.accent_soft), Some(p.accent_border), p.accent_text)
                }
                IconKind::Bar if !chrome_button && response.is_pointer_button_down_on() => {
                    (Some(p.pressed), None, p.text)
                }
                IconKind::Bar if hot => (Some(p.hover), None, p.text),
                IconKind::Bar => (None, None, p.icon),
                IconKind::Rail if selected => (Some(p.well()), Some(p.card_border), p.text),
                IconKind::Rail if hot => (Some(p.hover), None, p.text),
                IconKind::Rail => (None, None, p.text_faint),
            };
            let tint = if titlebar { p.text_dim } else { tint };
            let glyph = if let Some(side) = glyph {
                side.min(size)
            } else if custom_glyph {
                let glyph = size / crate::ui_scale::of(ui.ctx()).density as f32
                    * chrome.style.button_icon_share as f32;
                glyph.round()
            } else {
                geometry.glyph
            };
            let (radius, line) = if custom_glyph {
                (
                    f32::from(chrome.metrics.radius_sm),
                    chrome.style.hairline_width as f32,
                )
            } else {
                (
                    chrome.style.control_radius as f32,
                    chrome.style.hairline_width as f32,
                )
            };
            Face {
                radius,
                fill,
                border: outline
                    .filter(|_| chrome.high_contrast)
                    .map_or(Stroke::NONE, |ink| Stroke::new(line, ink)),
                focus: if !chrome_button && response.has_focus() {
                    Stroke::new(chrome.style.focus_ring as f32, p.accent)
                } else {
                    Stroke::NONE
                },
                ink: tint,
                icon_gap: chrome.style.space_snug as f32,
            }
            .paint(ui, rect, None, Some((icon, glyph)));
        }
        match tooltip {
            Some(text) => response.with_tooltip(text),
            None => response,
        }
    }
}

/// `icon`, `side` points square, centred on `centre` and tinted `tint`, in
/// the context's icon stroke.
pub fn paint_icon(ui: &Ui, icon: Icon, centre: egui::Pos2, side: f32, tint: Color32) {
    let rect =
        Rect::from_center_size(centre, Vec2::splat(side)).round_to_pixels(ui.pixels_per_point());
    icons::image_of(ui.ctx(), icon, side, tint).paint_at(ui, rect);
}

/// The two push-button kinds (§3.13).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The default action: `primary_bg` with `primary_text` ink.
    Primary,
    Secondary,
}

/// A dialog push button.
#[must_use = "add it with `ui.add`"]
pub struct PushButton {
    label: String,
    kind: Kind,
    min_width: f32,
    max_width: f32,
    size: ButtonSize,
    icon: Option<Icon>,
    hide_label: bool,
}

impl PushButton {
    pub fn primary(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            kind: Kind::Primary,
            min_width: 0.0,
            max_width: f32::INFINITY,
            size: ButtonSize::default(),
            icon: None,
            hide_label: false,
        }
    }

    pub fn secondary(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            kind: Kind::Secondary,
            min_width: 0.0,
            max_width: f32::INFINITY,
            size: ButtonSize::default(),
            icon: None,
            hide_label: false,
        }
    }

    /// A square icon control with the secondary push button's frame.
    /// The label is still exposed to assistive technology.
    pub fn secondary_icon(icon: Icon, label: impl Into<String>) -> Self {
        Self {
            hide_label: true,
            ..Self::secondary(label).icon(icon)
        }
    }

    /// At least `width` wide.
    pub fn min_width(mut self, width: f32) -> Self {
        self.min_width = width;
        self
    }

    pub fn control_size(mut self, size: ButtonSize) -> Self {
        self.size = size;
        self
    }

    /// At most `width` wide, eliding the label when it needs more room.
    pub fn max_width(mut self, width: f32) -> Self {
        self.max_width = width.max(0.0);
        self
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Intrinsic width for containers that measure before placing the widget.
    pub fn width(&self, ui: &Ui) -> f32 {
        self.layout(ui).1.x
    }

    pub(crate) fn size(&self, ui: &Ui) -> Vec2 {
        self.layout(ui).1
    }

    fn icon_only(&self) -> bool {
        self.hide_label || (self.icon.is_some() && self.label.is_empty())
    }

    fn layout(&self, ui: &Ui) -> (Option<Arc<egui::Galley>>, Vec2) {
        let style = &Chrome::of(ui.ctx()).style;
        let geometry = tokens::ButtonGeometry::for_size(style, self.size);
        let height = geometry.height;
        if self.icon_only() {
            return (
                None,
                vec2(height.max(self.min_width).min(self.max_width), height),
            );
        }

        let mut galley = (!self.label.is_empty()).then(|| {
            ui.painter().layout_no_wrap(
                self.label.clone(),
                label_font(ui.ctx()),
                Color32::PLACEHOLDER,
            )
        });
        let text = galley.as_ref().map_or(Vec2::ZERO, |galley| galley.size());
        let icon_width = self
            .icon
            .map_or(0.0, |_| geometry.icon + style.space_snug as f32);
        // Keep existing live padding edits relative to the shipped face.
        let default_padding = crate::style::default_tokens().button_push_padding as f32;
        let live_padding = style.button_push_padding as f32;
        let padding = (2.0 * geometry.padding(style) + live_padding
            - default_padding * density(ui.ctx()))
        .max(0.0);
        let size = vec2(
            (text.x + icon_width + padding)
                .max(self.min_width)
                .min(self.max_width),
            design::geometry::even_min(height.max(text.y)),
        );
        let text_room = (size.x - icon_width - padding).max(0.0);
        if text.x > text_room && text.x + icon_width + padding > self.max_width {
            let mut job = egui::text::LayoutJob::single_section(
                self.label.clone(),
                egui::TextFormat::simple(label_font(ui.ctx()), Color32::PLACEHOLDER),
            );
            job.wrap = egui::text::TextWrapping::truncate_at_width(text_room);
            galley = Some(ui.painter().layout_job(job));
        }
        (galley, size)
    }
}

pub(crate) fn density(ctx: &egui::Context) -> f32 {
    crate::ui_scale::of(ctx).density as f32
}

pub fn label_font(ctx: &egui::Context) -> FontId {
    crate::fonts::bound(ctx, body_font(&Chrome::of(ctx).style))
}

pub(crate) fn body_font(style: &design::ResolvedStyle) -> FontId {
    FontId::proportional(style.body_size as f32)
}

impl Widget for PushButton {
    fn ui(self, ui: &mut Ui) -> Response {
        let chrome = Chrome::of(ui.ctx());
        let (style, p) = (&chrome.style, &chrome.palette);
        let (galley, size) = self.layout(ui);
        let (rect, response) =
            ui.allocate_exact_size(size, crate::titlebar::sense(ui, Sense::click()));
        response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), &self.label));
        if !ui.is_rect_visible(rect) {
            return response;
        }
        let elided = galley.as_ref().is_some_and(|galley| galley.elided);
        let pressed = response.is_pointer_button_down_on();
        let hovered = response.hovered();
        // The fill marks the button; high contrast adds the outline.
        let edge = |ink| {
            if chrome.high_contrast {
                Stroke::new(style.hairline_width as f32, ink)
            } else {
                Stroke::NONE
            }
        };
        let (fill, border, ink) = match self.kind {
            Kind::Primary => {
                // Primary hover and pressed opacities (§1.4).
                let [hover, press] = chrome.metrics.primary_alpha;
                let alpha = if pressed {
                    press
                } else if hovered {
                    hover
                } else {
                    1.0
                };
                (
                    Some(p.primary_bg.gamma_multiply(alpha)),
                    Stroke::NONE,
                    p.primary_text,
                )
            }
            Kind::Secondary if style.secondary_button == SecondaryButton::Outline => {
                let outline = if hovered || pressed {
                    p.text
                } else {
                    p.text_dim
                };
                let fill = if pressed {
                    p.pressed
                } else if hovered {
                    p.hover
                } else {
                    p.well()
                };
                (Some(fill), edge(outline), p.text)
            }
            Kind::Secondary => {
                // "85% when pressed" is read as the hover fill at 85%, the
                // primary's pressed rule (§3.13; undetermined, §5.4).
                let fill = if pressed {
                    p.hover.gamma_multiply(chrome.metrics.primary_alpha[1])
                } else if hovered {
                    p.hover
                } else {
                    p.well()
                };
                (Some(fill), edge(p.field_border), p.text)
            }
        };
        Face {
            radius: style.control_radius as f32,
            fill,
            border,
            focus: if response.has_focus() {
                Stroke::new(style.focus_ring as f32, p.accent)
            } else {
                Stroke::NONE
            },
            ink,
            icon_gap: style.space_snug as f32,
        }
        .paint(
            ui,
            rect,
            galley,
            self.icon.map(|icon| {
                let geometry = tokens::ButtonGeometry::for_size(style, self.size);
                (
                    icon,
                    if self.icon_only() {
                        geometry.glyph
                    } else {
                        geometry.icon
                    },
                )
            }),
        );
        if elided {
            response.with_tooltip(&self.label)
        } else {
            response
        }
    }
}

/// The keyboard focus ring round `rect` of corner radius `radius` (§3.13):
/// 2 pt `accent`, 2 pt outside, its radius grown to match.
pub fn focus_ring(ui: &Ui, rect: Rect, radius: f32, chrome: &Chrome) {
    let ring = rect.expand(crate::chrome::Chrome::of(ui.ctx()).style.focus_offset as f32);
    let corner = CornerRadius::same(
        (radius + crate::chrome::Chrome::of(ui.ctx()).style.focus_offset as f32).round() as u8,
    );
    ui.painter().rect_stroke(
        ring,
        corner,
        Stroke::new(
            crate::chrome::Chrome::of(ui.ctx()).style.focus_ring as f32,
            chrome.palette.accent,
        ),
        StrokeKind::Inside,
    );
}

/// A frameless link: a 14 pt icon and a 12 pt `text_dim` label, `text` on
/// hover (the hover ink is undetermined, §5.4).
#[must_use = "add it with `ui.add`"]
pub struct Link {
    icon: Icon,
    label: String,
    pane: bool,
}

impl Link {
    pub fn new(icon: Icon, label: impl Into<String>) -> Self {
        Self {
            icon,
            label: label.into(),
            pane: false,
        }
    }

    pub fn pane(icon: Icon, label: impl Into<String>) -> Self {
        Self {
            pane: true,
            ..Self::new(icon, label)
        }
    }

    fn layout(ui: &Ui, label: &str, pane: bool) -> (Arc<egui::Galley>, Vec2, f32, f32) {
        let chrome = Chrome::of(ui.ctx());
        let style = &chrome.style;
        let (icon, gap, height) = if pane {
            (
                style.icon_small,
                style.space_sm.round(),
                style.control as f32,
            )
        } else {
            (
                style.icon_minor,
                style.space_sm,
                ui.spacing().interact_size.y,
            )
        };
        let font = if pane {
            label_font(ui.ctx())
        } else {
            egui::FontId::proportional(chrome.style.text_title as f32 * chrome.text_scale)
        };
        let galley = ui
            .painter()
            .layout_no_wrap(label.to_owned(), font, Color32::PLACEHOLDER);
        // Snap each advance before placing its neighbour. Rounding only
        // when painting lets fractional label widths accumulate in the row.
        let lead = (icon + gap) as f32;
        let mut width = lead + galley.size().x;
        if pane {
            width = width.round_to_pixels(ui.pixels_per_point());
        }
        // Large text is taller than a control; all of it takes the click.
        let height = height.max(galley.size().y);
        (galley, vec2(width, height), icon as f32, lead)
    }

    pub fn pane_width(ui: &Ui, label: &str) -> f32 {
        Self::layout(ui, label, true).1.x
    }

    /// The width it takes in a row.
    pub fn width(ui: &Ui, label: &str) -> f32 {
        Self::layout(ui, label, false).1.x
    }
}

impl Widget for Link {
    fn ui(self, ui: &mut Ui) -> Response {
        let (galley, size, icon, lead) = Self::layout(ui, &self.label, self.pane);
        let (rect, response) =
            ui.allocate_exact_size(size, crate::titlebar::sense(ui, Sense::click()));
        response.widget_info(|| WidgetInfo::labeled(Role::Link, ui.is_enabled(), &self.label));
        if ui.is_rect_visible(rect) {
            let p = Chrome::of(ui.ctx()).palette;
            let ink = if response.hovered() {
                p.text
            } else {
                p.text_dim
            };
            paint_icon(
                ui,
                self.icon,
                pos2(rect.left() + icon / 2.0, rect.center().y),
                icon,
                ink,
            );
            let at = pos2(rect.left() + lead, rect.center().y - galley.size().y / 2.0);
            ui.painter()
                .galley(at.round_to_pixels(ui.pixels_per_point()), galley, ink);
        }
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    }
}

/// A selectable label (list rows, chips, tabs, combo items) that keeps its
/// place on hover. Use it instead of `Ui::selectable_label`.
///
/// egui lays out a frame's stroke inside its margin, and `button_style`
/// takes the stroke width back off the padding so a framed widget is the
/// same size in every state. `selectable_label` draws no frame while it is
/// inactive and unselected, though, and keeps the reduced padding: with
/// the chrome's 1 pt stroke at rest, every such row grew by the stroke on
/// hover and its text moved right and down. Here the frame is always laid
/// out, with a transparent fill and a transparent 1 pt border at rest, so
/// hover only changes colours.
pub fn selectable(ui: &mut Ui, selected: bool, text: impl Into<egui::WidgetText>) -> Response {
    let button = egui::Button::selectable(selected, text).frame_when_inactive(true);
    if selected {
        return ui.add(button);
    }
    let rest = ui.visuals().widgets.inactive;
    {
        let inactive = &mut ui.visuals_mut().widgets.inactive;
        inactive.weak_bg_fill = Color32::TRANSPARENT;
        inactive.bg_stroke.color = Color32::TRANSPARENT;
    }
    let response = ui.add(button);
    ui.visuals_mut().widgets.inactive = rest;
    response
}

/// The installed value of the former `ICON_BUTTON` constant.
pub fn icon_button_of(ctx: &egui::Context) -> f32 {
    crate::chrome::Chrome::of(ctx).style.control as f32
}

/// The installed value of the former `PUSH_SIZE` constant.
pub fn push_size_of(ctx: &egui::Context) -> f32 {
    body_font(&Chrome::of(ctx).style).size
}

/// The installed value of the former `FOCUS_RING` constant.
pub fn focus_ring_of(ctx: &egui::Context) -> f32 {
    crate::chrome::Chrome::of(ctx).style.focus_ring as f32
}

/// The installed value of the former `FOCUS_OFFSET` constant.
pub fn focus_offset_of(ctx: &egui::Context) -> f32 {
    crate::chrome::Chrome::of(ctx).style.focus_offset as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_holds_its_whole_text_at_every_text_scale() {
        for text_scale in [1.0, 1.5, 3.0] {
            let ctx = egui::Context::default();
            let theme = crate::Theme::embedded().with_ui(settings::model::CommonUi {
                text_scale,
                ..Default::default()
            });
            crate::install(&ctx, &theme);
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let control = Chrome::of(ui.ctx()).style.control as f32;
                for (pane, least) in [(false, ui.spacing().interact_size.y), (true, control)] {
                    let (galley, size, ..) = Link::layout(ui, "Reply", pane);
                    assert!(size.y >= galley.size().y, "{text_scale} {pane} {size}");
                    if text_scale == 1.0 {
                        assert_eq!(size.y, least, "{pane}");
                    }
                }
            });
            output.textures_delta.clear();
        }
    }

    /// Adds one widget and returns its response.
    type Add = fn(&mut Ui) -> Response;

    /// A context styled for `context`.
    fn styled(context: design::DesignContext) -> egui::Context {
        let ctx = egui::Context::default();
        crate::install(&ctx, &crate::Theme::for_context(context));
        ctx
    }

    /// The rect a widget takes at rest and while hovered, in the default
    /// design.
    fn rest_and_hover(add: Add) -> (Rect, Rect) {
        rest_and_hover_in(&styled(design::DesignContext::default()), add)
    }

    /// The rect a widget takes at rest and while hovered in `ctx`. The
    /// pointer leaves first, so a context can measure one widget after
    /// another.
    fn rest_and_hover_in(ctx: &egui::Context, add: Add) -> (Rect, Rect) {
        let frame = |ctx: &egui::Context, input: egui::RawInput| {
            let mut rect = Rect::NOTHING;
            let mut output = ctx.run_ui(input, |ui| {
                ui.horizontal(|ui| rect = add(ui).rect);
            });
            output.textures_delta.clear();
            rect
        };
        let away = egui::RawInput {
            events: vec![egui::Event::PointerGone],
            ..Default::default()
        };
        frame(ctx, away.clone());
        let rest = frame(ctx, away);
        let hover = egui::RawInput {
            events: vec![egui::Event::PointerMoved(rest.center())],
            ..Default::default()
        };
        frame(ctx, hover.clone());
        let hovered = frame(ctx, hover);
        (rest, hovered)
    }

    #[test]
    fn a_selectable_keeps_its_place_on_hover() {
        let (rest, hovered) = rest_and_hover(|ui| selectable(ui, false, "Applications"));
        assert_eq!(rest, hovered);
        // Selected rows are framed in every state already.
        let (rest, hovered) = rest_and_hover(|ui| selectable(ui, true, "Applications"));
        assert_eq!(rest, hovered);
    }

    #[test]
    fn labelled_pane_actions_use_the_push_button_font() {
        for text_scale in [1., 1.5] {
            let ctx = egui::Context::default();
            let theme = crate::Theme::embedded().with_ui(settings::model::CommonUi {
                text_scale,
                ..Default::default()
            });
            crate::install(&ctx, &theme);
            ctx.run_ui(Default::default(), |ui| {
                let (label, _, _, _) = Link::layout(ui, "Save", true);
                assert_eq!(label.job.sections[0].format.font_id, label_font(&ctx));
            })
            .drop_without_applying_deltas();
        }
    }

    #[test]
    fn scene_controls_paint_wells_and_only_high_contrast_outlines() {
        for contrast in design::Contrast::ALL {
            let ctx = styled(design::DesignContext {
                contrast,
                ..Default::default()
            });
            let chrome = Chrome::of(&ctx);
            for (style, selected) in [("panel", false), ("pill", true), ("standard", false)] {
                let ports = serde_json::json!({
                    "label": "Apply", "button_style": style, "selected": selected,
                });
                let button = SceneButton::parse(|key| ports.get(key));
                let mut rect = Rect::NOTHING;
                let output = ctx.run_ui(Default::default(), |ui| {
                    let layout = button.inline_layout(ui, f32::INFINITY);
                    rect = button.inline(ui, layout).rect;
                });
                let fill = if selected {
                    crate::style::colour(SceneStyle::of(&ctx).roles.control_selection().fill)
                } else {
                    chrome.palette.well()
                };
                let shapes = output.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Rect(shape) if shape.rect == rect => Some(shape),
                    _ => None,
                });
                assert!(shapes.clone().any(|shape| shape.fill == fill), "{style}");
                assert_eq!(
                    shapes.into_iter().any(|shape| shape.stroke.width > 0.0),
                    contrast == design::Contrast::High,
                    "{style}"
                );
                output.drop_without_applying_deltas();
            }
        }
    }

    #[test]
    fn scene_control_contrast_in_the_shipped_schemes() {
        use design::roles::{ControlSelection, from_bytes, ratio};
        for scheme in design::Scheme::ALL {
            for mode in design::Mode::ALL {
                for contrast in design::Contrast::ALL {
                    let ctx = styled(design::DesignContext {
                        scheme,
                        mode,
                        contrast,
                        ..Default::default()
                    });
                    let style = SceneStyle::of(&ctx);
                    let roles = &style.roles;
                    let chrome = Chrome::of(&ctx);
                    let selected = roles.control_selection();
                    let colour = |name| roles.colour(name).unwrap();
                    let regular = ratio(colour("ink"), colour("surface"));
                    let lit = ratio(selected.ink, selected.fill);
                    let lit_hover = ratio(selected.ink, selected.hover);
                    let score = |ink: Color32, fill: Color32| {
                        ratio(from_bytes(ink.to_array()), from_bytes(fill.to_array()))
                    };
                    let well = chrome.palette.well();
                    let cell = style
                        .table
                        .cell(SceneButton::parse(|_| None).key(InteractionState::Resting));
                    let rest_before = ratio(cell.pair.foreground, cell.pair.surface);
                    let rest = |surface: Color32| {
                        score(
                            crate::style::colour(cell.pair.foreground),
                            surface.blend(well),
                        )
                    };
                    let page = crate::style::colour(colour("surface"));
                    let raised = crate::style::colour(colour("raised"));
                    eprintln!(
                        "SCENE_CONTROL_CONTRAST {scheme:?}/{mode:?}/{contrast:?} neighbour={regular:.3} step={:.3} selected_before={:.3} selected={lit:.3} hover={lit_hover:.3} rest_before={rest_before:.3} rest_page={:.3} rest_card={:.3} brand_before={:.3}",
                        ratio(selected.fill, colour("surface")),
                        ratio(colour("selected.ink"), colour("selected")),
                        rest(page),
                        rest(raised),
                        ratio(design::LinearRgba::WHITE, colour("selected")),
                    );
                    assert!(
                        lit >= ControlSelection::INK && lit_hover >= ControlSelection::INK,
                        "{scheme:?}/{mode:?}/{contrast:?}"
                    );
                    let step = ratio(selected.fill, colour("surface"));
                    assert!(
                        step >= ControlSelection::STEP,
                        "{scheme:?}/{mode:?}/{contrast:?} step {step:.3}"
                    );
                    if mode == design::Mode::Dark {
                        assert!(
                            ratio(selected.fill, design::LinearRgba::BLACK)
                                > ratio(colour("surface"), design::LinearRgba::BLACK),
                            "{scheme:?}/{contrast:?} the highlight is darker than a dark page"
                        );
                    }
                    assert!(rest(page) >= 4.5 && rest(raised) >= 4.5);
                }
            }
        }
    }

    #[test]
    fn scene_button_outline_changes_only_the_stroke_box() {
        let ctx = styled(design::DesignContext::default());
        let mut hit = Rect::NOTHING;
        for offset in [0, -3, 4, -100] {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let ports = serde_json::json!({
                    "label":"Choice", "button_style":"pill", "selected":true,
                    "outline":"#ff00ff", "outline_width":2, "outline_offset":offset,
                });
                let button = SceneButton::parse(|k| ports.get(k));
                let layout = button.inline_layout(ui, f32::INFINITY);
                let rect = button.inline(ui, layout).rect;
                if offset == 0 {
                    hit = rect;
                }
                assert_eq!(rect, hit);
            });
            output.textures_delta.clear();
            let ring = output.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.stroke.color == Color32::from_rgb(255, 0, 255) => Some(r),
                _ => None,
            });
            if offset == -100 {
                assert!(ring.is_none());
            } else {
                let ring = ring.unwrap();
                assert_eq!(ring.rect, hit.expand(offset as f32));
                assert_eq!(ring.stroke.width, 2.);
                assert_eq!(
                    ring.corner_radius.nw,
                    (ring.rect.height() / 2.).round() as u8
                );
            }
        }
    }

    #[test]
    fn scene_button_uses_the_press_target_and_preserves_the_down_mode() {
        use egui::{Event, PointerButton, RawInput, TouchDeviceId, TouchId, TouchPhase};
        let mut failures = Vec::new();
        for (down_mode, up_mode, starts_inside, moves, touch) in [
            (true, true, true, true, false),
            (true, true, false, true, false),
            (true, false, true, false, false),
            (false, true, true, false, false),
            (true, true, true, true, true),
        ] {
            let ctx = styled(design::DesignContext::default());
            let mut hit = Rect::NOTHING;
            let mut frame = |events, early| {
                let mut out = Vec::new();
                ctx.run_ui(
                    RawInput {
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        let ports = serde_json::json!({"label":"Apply","activate_on_press":early});
                        let button = SceneButton::parse(|key| ports.get(key));
                        let response = button.inline(ui, button.inline_layout(ui, 100.));
                        hit = response.rect;
                        out.extend(button.activations(&response));
                    },
                )
                .drop_without_applying_deltas();
                (hit, out)
            };
            let inside = frame(vec![], down_mode).0.center();
            let outside = inside + vec2(150., 0.);
            let origin = if starts_inside { inside } else { outside };
            let moved = if starts_inside { outside } else { inside };
            let pointer = |pos, pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            let contact = |pos, phase| Event::Touch {
                device_id: TouchDeviceId(0),
                id: TouchId(0),
                phase,
                pos,
                force: None,
            };
            frame(vec![Event::PointerMoved(origin)], down_mode);
            let mut down = vec![pointer(origin, true)];
            if touch {
                down.push(contact(origin, TouchPhase::Start));
            }
            if moves {
                down.push(Event::PointerMoved(moved));
                if touch {
                    down.push(contact(moved, TouchPhase::Move));
                }
            }
            let expected = (starts_inside && down_mode).then_some(Activation::PointerPress);
            let down = frame(down, down_mode).1;
            let down_matches = down.iter().copied().eq(expected);
            let pos = if moves { moved } else { origin };
            let mut up = vec![pointer(pos, false)];
            if touch {
                up.extend([contact(pos, TouchPhase::End), Event::PointerGone]);
            }
            let expected = (starts_inside && !down_mode && !moves).then_some(Activation::Click);
            let up = frame(up, up_mode).1;
            if !down_matches || !up.iter().copied().eq(expected) {
                failures.push(format!(
                    "mode {down_mode}->{up_mode}, inside {starts_inside}, moved {moves}, touch {touch}: {down:?} then {up:?}"
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn scene_button_handles_two_complete_presses_in_one_frame() {
        let ctx = styled(design::DesignContext::default());
        let ports = serde_json::json!({"label":"Apply","activate_on_press":true});
        let button = SceneButton::parse(|key| ports.get(key));
        let frame = |events| {
            let mut result = None;
            ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    let response = button.inline(ui, button.inline_layout(ui, 100.));
                    let mut activations = Vec::new();
                    activations.extend(button.activations(&response));
                    result = Some((response.rect.center(), activations));
                },
            )
            .drop_without_applying_deltas();
            result.unwrap()
        };
        let pos = frame(vec![]).0;
        let events = [true, false, true, false].map(|pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        });
        assert_eq!(frame(events.to_vec()).1, [Activation::PointerPress; 2]);
    }

    #[test]
    fn look_walk_button_labels_use_the_form_body_and_fit_at_large_text_scale() {
        let base = crate::Theme::embedded().style().body_size as f32;
        for (text_scale, density) in [(1.0, 1.0), (1.5, 1.0), (3.0, 0.85)] {
            let theme = crate::Theme::embedded().with_ui(settings::model::CommonUi {
                text_scale,
                density,
                ..Default::default()
            });
            let ctx = egui::Context::default();
            crate::install(&ctx, &theme);
            let mut bounds = Vec::new();
            let width = if text_scale <= 1.5 { 240. } else { 440. };
            let mut output = ctx.run_ui(Default::default(), |ui| {
                let ports = serde_json::json!({"label":"Apply changes"});
                let scene = SceneButton::parse(|key| ports.get(key));
                bounds.push(scene.inline(ui, scene.inline_layout(ui, 300.)).rect);
                bounds.push(ui.add(PushButton::primary("Save changes")).rect);
                bounds.push(
                    crate::combo::show_control(
                        ui,
                        "choice",
                        &mut 0,
                        &["Automatic mode"],
                        Some(width),
                    )
                    .rect,
                );
            });
            let shapes = std::mem::take(&mut output.shapes);
            output.drop_without_applying_deltas();
            let expected = base * text_scale as f32;
            for (label, rect) in ["Apply changes", "Save changes", "Automatic mode"]
                .into_iter()
                .zip(bounds)
            {
                let (text, clip) = shapes
                    .iter()
                    .find_map(|s| match &s.shape {
                        egui::Shape::Text(t) if t.galley.text() == label => Some((t, s.clip_rect)),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("missing complete label {label}"));
                assert!(
                    (text.galley.job.sections[0].format.font_id.size - expected).abs() < 0.01,
                    "{label}"
                );
                assert!(!text.galley.elided, "{label}");
                let ink = text.galley.rect.translate(text.pos.to_vec2());
                assert!(
                    clip.intersect(rect).expand(0.5).contains_rect(ink),
                    "{label}: {ink:?} outside {rect:?}"
                );
            }
        }
    }

    #[test]
    fn narrow_panel_button_holds_a_wrapped_translation() {
        for text_scale in [1.5, 3.0] {
            let theme = crate::Theme::embedded().with_ui(settings::model::CommonUi {
                text_scale,
                ..Default::default()
            });
            let ctx = egui::Context::default();
            crate::install(&ctx, &theme);
            ctx.run_ui(Default::default(), |ui| {
                let ports = serde_json::json!({
                    "label":"Erweiterte Einstellungen übernehmen",
                    "button_style":"panel"
                });
                let button = SceneButton::parse(|key| ports.get(key));
                let layout = button.inline_layout(ui, 165.0);
                let galley = layout.label.as_ref().unwrap();
                assert!(galley.rows.len() > 1);
                assert!(galley.size().y <= layout.size.y);
                assert!(galley.size().x <= layout.size.x && layout.size.x <= 165.0);
            })
            .drop_without_applying_deltas();
        }
    }

    #[test]
    fn scene_button_measurement_covers_icons_and_wrapped_labels() {
        for scale in [1., 3.] {
            let theme = crate::Theme::embedded();
            let mut settings = theme.ui().clone();
            settings.text_scale = scale;
            let ctx = egui::Context::default();
            crate::install(&ctx, &theme.with_ui(settings));
            ctx.run_ui(Default::default(), |ui| {
                let icon =
                    serde_json::json!({"icon":"check", "icon_size":64, "height":16, "width":12});
                let icon = SceneButton::parse(|key| icon.get(key)).inline_layout(ui, 12.);
                let text =
                    serde_json::json!({"label":"Open another report", "width":45, "height":16});
                let text = SceneButton::parse(|key| text.get(key)).inline_layout(ui, 45.);
                let galley = text.label.unwrap();
                assert!(galley.rows.len() > 1);
                assert_eq!(
                    (
                        icon.size.x >= 64.,
                        icon.size.y >= 64.,
                        text.size.y >= galley.size().y
                    ),
                    (true, true, true),
                    "scale {scale}, icon {:?}, caption {:?}, label {:?}",
                    icon.size,
                    text.size,
                    galley.size()
                );
            })
            .drop_without_applying_deltas();
        }
    }

    #[test]
    fn scene_button_measurement_never_goes_negative() {
        let ctx = styled(design::DesignContext::default());
        ctx.run_ui(Default::default(), |ui| {
            assert_eq!(
                SceneButton::parse(|_| None).inline_layout(ui, -10.).size.x,
                0.
            );
        })
        .drop_without_applying_deltas();
    }

    #[test]
    fn scene_button_measurement_refreshes_when_the_look_changes_in_one_pass() {
        let theme = crate::Theme::embedded();
        let ctx = egui::Context::default();
        crate::install(&ctx, &theme);
        let mut settings = theme.ui().clone();
        settings.text_scale = 3.;
        let bigger = theme.with_ui(settings);
        let ports = serde_json::json!({"label":"Apply"});
        let button = SceneButton::parse(|key| ports.get(key));
        ctx.run_ui(Default::default(), |ui| {
            let first = button.inline_layout(ui, 200.);
            install_scene_style(&ctx, &bigger, Arc::new(bigger.style()));
            let second = button.inline_layout(ui, 200.);
            assert!(second.size.x > first.size.x);
            assert!(second.label.unwrap().size().y > first.label.unwrap().size().y);
        })
        .drop_without_applying_deltas();
    }

    #[test]
    fn scene_button_measurement_belongs_to_the_font_atlas() {
        let plain = egui::Context::default();
        let mono = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let monospace = fonts.families[&egui::FontFamily::Monospace].clone();
        fonts
            .families
            .insert(egui::FontFamily::Proportional, monospace);
        mono.set_fonts(fonts);
        let ports = serde_json::json!({"label":"iiii WWWW"});
        let button = SceneButton::parse(|key| ports.get(key));
        let mut first = Vec2::ZERO;
        plain
            .run_ui(Default::default(), |ui| {
                first = button.inline_layout(ui, 200.).size;
            })
            .drop_without_applying_deltas();
        mono.run_ui(Default::default(), |ui| {
            let measured = button.inline_layout(ui, 200.).size;
            let fresh = SceneButton::parse(|key| ports.get(key))
                .inline_layout(ui, 200.)
                .size;
            assert_eq!(measured, fresh);
            assert_ne!(measured, first);
        })
        .drop_without_applying_deltas();
    }

    #[test]
    fn scene_button_accounts_for_the_icon_gap_and_wraps_at_the_allocated_width() {
        let ctx = styled(design::DesignContext::default());
        ctx.run_ui(egui::RawInput::default(), |ui| {
            for kind in ["panel", "standard"] {
                let mut ports = serde_json::json!({
                    "label":"Open another report", "button_style":kind, "icon_with_label":true
                });
                let plain = SceneButton::parse(|k| ports.get(k)).inline_layout(ui, f32::INFINITY);
                ports["icon"] = "check".into();
                let button = SceneButton::parse(|k| ports.get(k));
                let wide = button.inline_layout(ui, f32::INFINITY);
                let atlas = ui.fonts_mut(|fonts| fonts.layout_job(Default::default()));
                let fitted =
                    button.measure(&ctx, wide.size.x, atlas, |_, _, _| panic!("shaped twice"));
                assert_eq!(fitted.size, wide.size);
                let room = wide.icon.unwrap().1 + Chrome::of(&ctx).style.space_snug as f32;
                assert!((wide.size.x - plain.size.x - room).abs() < 1.);
                let narrow = button.inline_layout(ui, wide.size.x / 2.);
                assert!(narrow.label.unwrap().rows.len() > 1);
                assert!(narrow.size.y >= wide.size.y);
                ports["height"] = 50.into();
                assert_eq!(
                    SceneButton::parse(|k| ports.get(k))
                        .inline_layout(ui, f32::INFINITY)
                        .size
                        .y,
                    50.
                );
            }
        })
        .drop_without_applying_deltas();
    }

    #[test]
    fn an_empty_label_with_an_icon_is_square_and_paints_the_icon_in_the_centre() {
        let ctx = styled(design::DesignContext::default());
        let mut rect = Rect::NOTHING;
        let style = Chrome::of(&ctx).style;
        let geometry = tokens::ButtonGeometry::for_size(&style, ButtonSize::Md);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let button = PushButton::primary("").icon(Icon::Check);
            let (label, size) = button.layout(ui);
            assert!(label.is_none());
            assert_eq!(size, Vec2::splat(geometry.height));
            rect = ui.add(button).rect;
        });
        output.textures_delta.clear();
        let painter = |label| {
            ctx.run_ui(egui::RawInput::default(), |ui| {
                let label = if label {
                    Some(ui.painter().layout_no_wrap(
                        String::new(),
                        label_font(&ctx),
                        Color32::PLACEHOLDER,
                    ))
                } else {
                    None
                };
                Face {
                    radius: style.control_radius as f32,
                    fill: None,
                    border: Stroke::NONE,
                    focus: Stroke::NONE,
                    ink: Chrome::of(&ctx).palette.primary_text,
                    icon_gap: style.space_snug as f32,
                }
                .paint(ui, rect, label, Some((Icon::Check, geometry.glyph)));
            })
        };
        let icon_bounds = |out: &egui::FullOutput| {
            out.shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Rect(rect) if rect.brush.is_some() => Some(rect.rect),
                    _ => None,
                })
                .expect("textured icon")
        };
        let mut empty_galley = painter(true);
        let mut no_label = painter(false);
        empty_galley.textures_delta.clear();
        no_label.textures_delta.clear();
        let expected = Rect::from_center_size(rect.center(), Vec2::splat(geometry.glyph))
            .round_to_pixels(ctx.pixels_per_point());
        assert_eq!(icon_bounds(&output), expected);
        assert_eq!(icon_bounds(&empty_galley), expected);
        assert_eq!(icon_bounds(&no_label), expected);
    }

    #[test]
    fn native_button_bounds_follow_desktop_density() {
        let sizes = crate::ui_scale::DENSITY_STEPS.map(|density| {
            let ctx = egui::Context::default();
            let theme = crate::Theme::embedded().with_ui(crate::ui_scale::CommonUi {
                density,
                ..Default::default()
            });
            crate::install(&ctx, &theme);
            let (push, _) = rest_and_hover_in(&ctx, |ui| ui.add(PushButton::primary("Apply")));
            let (icon, _) = rest_and_hover_in(&ctx, |ui| ui.add(IconButton::new(Icon::Check)));
            (push.size(), icon.size())
        });
        for pair in sizes.windows(2) {
            let [(push_a, icon_a), (push_b, icon_b)] = pair else {
                unreachable!()
            };
            assert!(push_a.x < push_b.x && push_a.y < push_b.y && icon_a.x < icon_b.x);
        }
    }

    #[test]
    fn every_widget_keeps_its_place_on_hover() {
        use design::{DesignContext, Mode, Scheme};
        let widgets: [(&str, Add); 12] = [
            ("button", |ui| ui.button("Find next")),
            ("small_button", |ui| ui.small_button("Dismiss")),
            ("frameless image", |ui| {
                let image = icons::image_of(ui.ctx(), Icon::Ellipsis, 16.0, Color32::PLACEHOLDER);
                ui.add(egui::Button::image(image).frame(false))
            }),
            ("selectable", |ui| selectable(ui, false, "Applications")),
            ("icon", |ui| ui.add(IconButton::new(Icon::Ellipsis))),
            ("rail icon", |ui| {
                ui.add(IconButton::new(Icon::Ellipsis).rail())
            }),
            ("primary", |ui| ui.add(PushButton::primary("Apply"))),
            ("secondary", |ui| ui.add(PushButton::secondary("Cancel"))),
            ("label", |ui| ui.label("Published")),
            ("weak wrapped label", |ui| {
                ui.add(egui::Label::new(egui::RichText::new("Select an app").weak()).wrap())
            }),
            ("label with a tooltip", |ui| {
                ui.label("Update")
                    .with_tooltip("A newer release is published")
            }),
            ("section label", |ui| {
                crate::panel::section_label(ui, "Scheme")
            }),
        ];
        let mut moved = Vec::new();
        for scheme in Scheme::ALL {
            for mode in [Mode::Light, Mode::Dark] {
                let ctx = styled(DesignContext {
                    scheme,
                    mode,
                    ..DesignContext::default()
                });
                for (name, add) in widgets {
                    let (rest, hovered) = rest_and_hover_in(&ctx, add);
                    if rest != hovered {
                        moved.push(format!(
                            "{name} in {scheme:?} {mode:?}: {rest:?} -> {hovered:?}"
                        ));
                    }
                }
            }
        }
        assert!(moved.is_empty(), "moved on hover:\n{}", moved.join("\n"));
    }

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn egui_selectable_label_keeps_its_place_on_hover() {
        // egui 0.37 fixes the former hover-dependent size change.
        let (rest, hovered) = rest_and_hover(|ui| ui.selectable_label(false, "Applications"));
        assert_eq!(rest, hovered);
    }

    #[test]
    fn push_buttons_follow_the_style() {
        use design::{DesignContext, Scheme};
        let height = |scheme| {
            Chrome::for_theme(&crate::Theme::for_context(DesignContext {
                scheme,
                ..DesignContext::default()
            }))
            .metrics
            .push_height
        };
        assert_eq!(
            (
                height(Scheme::Ocean),
                height(Scheme::Forest),
                height(Scheme::Mono)
            ),
            (32.0, 32.0, 32.0)
        );
    }

    #[test]
    fn the_icon_is_about_half_the_box() {
        assert_eq!(
            (crate::style::default_tokens().control as f32
                * crate::style::default_tokens().button_icon_share as f32)
                .round(),
            16.0
        );
        assert_eq!(
            (22.0 * crate::style::default_tokens().button_icon_share as f32).round(),
            11.0
        );
    }
}
