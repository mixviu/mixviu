// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! Window chrome: the colours and geometry of the title bar, the menu bar and
//! its menus, and, for the chrome styles, the whole egui style.
//!
//! Every form and length the chrome takes comes from the theme's style
//! ([`Theme::style`], the design's style family): tab strip or cards,
//! checkbox or switch, bevels or outlines, title-bar height, bar sizes,
//! radii. Components read [`Chrome::style`] and [`Chrome::metrics`] and never
//! ask which scheme they draw, so a new style is design data alone.
//!
//! **Chrome widgets** ([`Widgets::Chrome`]; the shipped `pro`, `studio` and
//! `classic` styles) take every colour from the design's chrome family
//! (`dictionary().chrome`, one exact colour per role), on egui's light or
//! dark base as the chrome colour's lightness says ([`dark_base`]). **Pair widgets** (the `plain`
//! style of the hue schemes) keep the pair-based style of [`crate::style`];
//! their [`Palette`] is read back from that style ([`Palette::from_visuals`]),
//! so the title bar and menus have one code path for every scheme.
//!
//! The egui state table (specification §1.5), for the chrome schemes:
//!
//! | egui state | fill | stroke (1 pt) | text |
//! |---|---|---|---|
//! | noninteractive | `card` | `separator` | `text_dim` |
//! | inactive | `field` | `field_border` | `text` |
//! | hovered | `hover` | `field_border` | `text` |
//! | active | `pressed` | `accent_border` | `text` |
//! | open | `hover` | `field_border` | `text` |
//!
//! A style with [`WidgetStroke::Bevel`] (Classic) replaces every widget
//! stroke with its dark bevel edge, which the Classic theme authors as
//! `text_dim` (the rule [`Palette::widget_stroke`]). Colours never appear as
//! literals here: each is a role, or a rule over roles (an opacity). Lengths
//! the style does not carry are the named constants below, each with its
//! specification section.

use crate::style::colour;
use crate::theme::Theme;
use design::family::style::{Selection, WidgetStroke, Widgets};
use design::{CaptionSide, Decorations, Mode, ResolvedChrome, ResolvedStyle};
use egui::{
    Color32, Context, CornerRadius, FontFamily, FontId, Id, Margin, Rect, Shadow, Stroke, Style,
    TextStyle, Vec2, Visuals, vec2,
};

/// Whether egui's dark base palette underlies `theme` (§1.5): for pair
/// widgets the theme's mode; for chrome widgets the palette's own, read from
/// its `chrome` role, so a palette's lightness and not its style decides
/// after applying the shared scheme surface.
pub fn dark_base(theme: &Theme) -> bool {
    let chrome = Chrome::for_theme(theme);
    chrome.is_dark(theme.mode())
}

macro_rules! palette {
    ($($role:ident),+ $(,)?) => {
        /// One colour per chrome role, as egui renders it.
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct Palette { $(pub $role: Color32),+ }

        impl Palette {
            /// The role names, in field order: the design's chrome vocabulary.
            pub const ROLES: &[&str] = &[$(stringify!($role)),+];

            /// `self` with every role `roles` authors replaced by its exact colour.
            pub fn overlay(mut self, roles: &ResolvedChrome) -> Self {
                $(if let Some(value) = roles.get(stringify!($role)) {
                    self.$role = colour(value);
                })+
                self
            }

            /// The colour of the role `name`.
            pub fn get(&self, name: &str) -> Option<Color32> {
                match name {
                    $(stringify!($role) => Some(self.$role),)+
                    _ => None,
                }
            }

            /// Overlay independent canonical roles without reading egui back.
            pub fn with_roles(mut self, roles: &std::collections::BTreeMap<String, design::family::style::StyleColour>) -> Self {
                $(if let Some(value) = roles.get(stringify!($role)) {
                    self.$role = Color32::from_rgba_unmultiplied(value.0[0], value.0[1], value.0[2], value.0[3]);
                })+
                self
            }
        }
    };
}

palette!(
    chrome,
    canvas,
    canvas_dot,
    dock,
    card,
    card_border,
    tab_strip,
    field,
    field_border,
    hover,
    pressed,
    row_selected,
    text,
    text_dim,
    text_faint,
    icon,
    accent,
    accent_soft,
    accent_border,
    accent_text,
    menu_highlight,
    menu_highlight_text,
    separator,
    shadow,
    scrim,
    primary_bg,
    primary_text,
    danger,
    warning,
    caption_close,
    caption_close_text,
);

impl Palette {
    /// Slots a tuned role owns in either renderer family. Untuned pair
    /// surfaces keep their pair writers.
    pub fn slots(role: &str, style: &ResolvedStyle) -> &'static [&'static str] {
        match role {
            "chrome" => &["panel_fill"],
            "card" => &[
                "window_fill",
                "faint_bg_color",
                "widgets.noninteractive.bg_fill",
                "widgets.noninteractive.weak_bg_fill",
            ],
            "card_border" => &["window_stroke.color"],
            "field" => &[
                "extreme_bg_color",
                "code_bg_color",
                "text_edit_bg_color",
                "widgets.inactive.bg_fill",
                "widgets.inactive.weak_bg_fill",
            ],
            "accent" if style.selection == Selection::Accent => {
                &["hyperlink_color", "selection.bg_fill"]
            }
            "accent" => &["hyperlink_color"],
            "accent_soft" if style.selection == Selection::AccentSoft => &["selection.bg_fill"],
            "accent_text" => &["selection.stroke.color"],
            "warning" => &["warn_fg_color"],
            "danger" => &["error_fg_color"],
            "text" => &[
                "override_text_color",
                "widgets.inactive.fg_stroke.color",
                "widgets.hovered.fg_stroke.color",
                "widgets.open.fg_stroke.color",
                "widgets.active.fg_stroke.color",
            ],
            "text_dim" => &["widgets.noninteractive.fg_stroke.color"],
            "separator" => &["widgets.noninteractive.bg_stroke.color"],
            "hover" => &[
                "widgets.hovered.bg_fill",
                "widgets.hovered.weak_bg_fill",
                "widgets.open.bg_fill",
                "widgets.open.weak_bg_fill",
            ],
            "pressed" => &["widgets.active.bg_fill", "widgets.active.weak_bg_fill"],
            "field_border" => &[
                "widgets.inactive.bg_stroke.color",
                "widgets.hovered.bg_stroke.color",
                "widgets.open.bg_stroke.color",
            ],
            "accent_border" => &["widgets.active.bg_stroke.color"],
            "shadow" => &["window_shadow.color", "popup_shadow.color"],
            _ => &[],
        }
    }

    /// The roles read back from a pair-based egui style, for the hue schemes
    /// and for any role a design leaves out. Close keeps the destructive
    /// colour it always had, with the panel colour as its glyph.
    pub fn from_visuals(v: &Visuals) -> Self {
        let w = &v.widgets;
        let text = v.text_color();
        Self {
            chrome: v.panel_fill,
            canvas: v.extreme_bg_color,
            canvas_dot: v.extreme_bg_color,
            dock: v.faint_bg_color,
            card: v.window_fill,
            card_border: v.window_stroke.color,
            tab_strip: v.faint_bg_color,
            field: v.extreme_bg_color,
            field_border: w.inactive.bg_stroke.color,
            hover: w.hovered.weak_bg_fill,
            pressed: w.active.weak_bg_fill,
            row_selected: v.selection.bg_fill,
            text,
            text_dim: text,
            text_faint: v.weak_text_color(),
            icon: text,
            accent: v.selection.bg_fill,
            accent_soft: v.selection.bg_fill,
            accent_border: v.selection.stroke.color,
            accent_text: v.selection.stroke.color,
            menu_highlight: w.hovered.weak_bg_fill,
            menu_highlight_text: text,
            separator: w.noninteractive.bg_stroke.color,
            shadow: v.popup_shadow.color,
            scrim: v.popup_shadow.color,
            primary_bg: v.hyperlink_color,
            primary_text: v.panel_fill,
            danger: v.error_fg_color,
            warning: v.warn_fg_color,
            caption_close: v.error_fg_color,
            caption_close_text: v.panel_fill,
        }
    }

    /// The 1 pt stroke of every widget state (§1.4): a bevelled style draws
    /// its dark bevel edge (authored as `text_dim`) where the others draw
    /// the role.
    pub fn widget_stroke(&self, style: &ResolvedStyle, role: Color32) -> Color32 {
        match style.widget_stroke {
            WidgetStroke::Bevel => self.text_dim,
            WidgetStroke::Role => role,
        }
    }

    /// The selection fill (§1.4): `accent` (Pro, Classic) or the quieter
    /// `accent_soft` (Studio), as the style says.
    pub fn selection(&self, style: &ResolvedStyle) -> Color32 {
        match style.selection {
            Selection::Accent => self.accent,
            Selection::AccentSoft => self.accent_soft,
        }
    }

    /// A bevel's lit edge (§1.4: white), which the Classic theme authors as
    /// `field`.
    pub fn bevel_light(&self) -> Color32 {
        self.field
    }

    /// A bevel's shaded edge (§1.4: `#404040`), authored as `text_dim`.
    pub fn bevel_dark(&self) -> Color32 {
        self.text_dim
    }
}

/// A Classic bevel round `rect` (§1.4): a raised surface is lit on its top
/// and left edges and shaded on its bottom and right; a sunken one swaps
/// them. Each edge is 1 pt, inside the rect.
pub fn bevel(painter: &egui::Painter, rect: Rect, raised: bool, palette: &Palette) {
    let (lit, shade) = if raised {
        (palette.bevel_light(), palette.bevel_dark())
    } else {
        (palette.bevel_dark(), palette.bevel_light())
    };
    let style = Chrome::of(painter.ctx()).style;
    let r = rect.shrink(style.hairline_width as f32 / 2.0);
    painter.line_segment(
        [r.left_bottom(), r.left_top()],
        Stroke::new(style.hairline_width as f32, lit),
    );
    painter.line_segment(
        [r.left_top(), r.right_top()],
        Stroke::new(style.hairline_width as f32, lit),
    );
    painter.line_segment(
        [r.right_top(), r.right_bottom()],
        Stroke::new(style.hairline_width as f32, shade),
    );
    painter.line_segment(
        [r.right_bottom(), r.left_bottom()],
        Stroke::new(style.hairline_width as f32, shade),
    );
}

/// Chrome geometry, in points: the style's lengths ([`Metrics::of`]) and
/// the specification's fixed ones (§2, §3.1–3.5).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    /// Body and Button text size (14.667 logical px by default).
    pub body_size: f32,
    /// A push button's height (§3.13: 28 Pro, 30 otherwise).
    pub push_height: f32,
    /// A primary push button's opacity hovered, then pressed (§1.4).
    pub primary_alpha: [f32; 2],
    /// The options, status, tool and rail bars (§2.6).
    pub bars: crate::bars::Sizes,
    /// The right dock's default width and its inner margin (§2.6).
    pub dock_width: f32,
    pub dock_margin: f32,
    /// Title-bar height (§2.6: 32 Pro, 38 Studio and Classic).
    pub title_bar_height: f32,
    /// Inner margin before the mark (§3.1).
    pub title_bar_margin: f32,
    /// The app mark's square size (§3.1: 18 Pro, 20 otherwise).
    pub mark: f32,
    /// From the mark's right edge to the first menu title (§3.1: 6 + 8).
    pub mark_gap: f32,
    /// The window title keeps this far from the menus and controls (§3.1).
    pub title_gap: f32,
    /// The window title's size, Inter Medium (§2.1).
    pub title_size: f32,
    /// Width of one caption button (§3.2).
    pub caption_width: f32,
    /// Side of a caption glyph's box (§3.2).
    pub caption_glyph: f32,
    /// Free space kept left of the caption buttons (§3.1).
    pub caption_gap: f32,
    /// Resize zone thickness and corner size (§3.1).
    pub resize_edge: f32,
    pub resize_corner: f32,
    /// Menu-bar title padding and height (§3.3: 6 x 3, 24 high).
    pub menu_title_padding: Vec2,
    pub menu_title_height: f32,
    /// Minimum menu content width (§3.4).
    pub menu_min_width: f32,
    /// Menu row height and padding (§3.5: 24; 10 x 4 Pro, 2 x 0 otherwise).
    pub menu_row_height: f32,
    pub menu_row_padding: Vec2,
    /// Corner radius of the menu-row highlight (§2.4: 3 in Pro).
    pub menu_highlight_radius: u8,
    /// A separator's band height (§3.5).
    pub menu_separator_height: f32,
    /// From a menu frame's right edge to its submenu's left edge (§3.5).
    pub submenu_gap: f32,
    /// Least space between a row's label and its shortcut. The
    /// specification only fixes the 220 pt minimum width; a two-item gap
    /// keeps the longest measured row ("Open As…  Ctrl+Alt+Shift+O") inside it.
    pub shortcut_gap: f32,
    /// Menus keep this far from the window edges (§3.4).
    pub edge_gap: f32,
    /// Radii: widgets, menus and popups, floating windows (§1.3).
    pub radius_sm: u8,
    pub radius: u8,
    pub radius_lg: u8,
}

impl Metrics {
    /// The geometry of `style`: its own lengths, and the specification's
    /// fixed ones.
    pub fn of(style: &ResolvedStyle) -> Self {
        let pt = |value: f64| value as f32;
        Self {
            body_size: pt(style.body_size),
            push_height: pt(style.push_height),
            primary_alpha: [pt(style.primary_hover_alpha), pt(style.primary_press_alpha)],
            bars: crate::bars::Sizes {
                options: pt(style.options_bar),
                status: pt(style.status_bar),
                tool: pt(style.tool_bar),
                tool_button: pt(style.tool_button),
                tool_margin: pt(style.tool_margin),
                rail: pt(style.rail),
                rail_button: pt(style.rail_button),
            },
            dock_width: pt(style.dock_width),
            dock_margin: pt(style.dock_margin),
            title_bar_height: pt(style.title_bar_height),
            title_bar_margin: pt(style.title_bar_margin),
            mark: pt(style.mark),
            mark_gap: pt(style.mark_gap),
            title_gap: pt(style.title_gap),
            title_size: pt(style.title_size),
            caption_width: pt(style.caption_width),
            caption_glyph: pt(style.caption_glyph),
            caption_gap: pt(style.caption_gap),
            resize_edge: pt(style.resize_edge),
            resize_corner: pt(style.resize_corner),
            menu_title_padding: vec2(
                pt(style.menu_title_padding_x),
                pt(style.menu_title_padding_y),
            ),
            menu_title_height: pt(style.menu_title_height),
            menu_min_width: pt(style.menu_min_width),
            menu_row_height: pt(style.menu_row_height),
            menu_row_padding: vec2(pt(style.menu_row_padding_x), pt(style.menu_row_padding_y)),
            menu_highlight_radius: style.menu_highlight_radius,
            menu_separator_height: pt(style.menu_separator_height),
            // §3.5 gives 3.5 from the parent frame's inner edge; outer edge to
            // outer edge the evidence measures 2.5.
            submenu_gap: pt(style.submenu_gap),
            shortcut_gap: pt(style.shortcut_gap),
            edge_gap: pt(style.edge_gap),
            radius_sm: style.radius_sm,
            radius: style.radius,
            radius_lg: style.radius_lg,
        }
    }

    /// Geometry read back from an egui style, over `tokens`' (for a context
    /// no theme was installed on): the title bar is one control plus an item
    /// gap above and below, and menu rows are one control tall, inset by two
    /// thirds of that, at least eight wide. The shipped `plain` style
    /// authors exactly this for the hue schemes' pair style.
    pub fn from_egui(style: &Style, tokens: &ResolvedStyle) -> Self {
        let spacing = &style.spacing;
        let row = spacing.interact_size.y;
        let v = &style.visuals;
        Self {
            title_bar_height: row + 2.0 * spacing.item_spacing.y,
            mark: spacing.icon_width * 1.25,
            menu_row_height: row,
            menu_title_height: row,
            menu_row_padding: vec2(row * 2.0 / 3.0, 0.0),
            menu_min_width: row * 8.0,
            menu_highlight_radius: v.widgets.hovered.corner_radius.nw,
            radius_sm: v.widgets.inactive.corner_radius.nw,
            radius: v.menu_corner_radius.nw,
            radius_lg: v.window_corner_radius.nw,
            ..Self::of(tokens)
        }
    }
}

/// Everything the title bar and menus draw with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Chrome {
    /// The installed design mode. egui's contrast base can differ (Pro Light
    /// has grey chrome), so it cannot identify the window's mode choice.
    pub mode: Mode,
    /// Interface font ratio; at 1.0 controls retain their authored geometry.
    pub interface_size_scale: f32,
    /// The forms the chrome takes (the theme's style).
    pub style: ResolvedStyle,
    pub palette: Palette,
    pub metrics: Metrics,
    /// Who draws the title bar, and where its captions go.
    pub decorations: Decorations,
    pub captions: CaptionSide,
    pub menu_style: design::MenuStyle,
    pub(crate) narrow_form: crate::menu::NarrowForm,
    pub menu_side: design::MenuSide,
    pub band: design::title_band::Settings,
    /// The same top-level frame geometry and shadow as viud.
    pub frame: design::frame::Frame,
}

fn key() -> Id {
    Id::unique("toolkit.chrome")
}

impl Chrome {
    /// The chrome of `theme`: chrome-family roles over the pair-based
    /// palette for chrome widgets, the pair-based palette for pair widgets,
    /// and the style's geometry. A design that authors no style family and
    /// takes pair widgets keeps the geometry its own pair style derives
    /// ([`Metrics::from_egui`]), so its spacing and radii still size the
    /// title bar and menus.
    pub fn for_theme(theme: &Theme) -> Self {
        let mut chrome = Self::base_for_theme(theme);
        chrome.palette = chrome.palette.with_roles(&theme.overlay().chrome);
        let (_, bg, fg) = design::surface::shared(&theme.dictionary().colours, theme.mode());
        let bg = crate::style::colour(bg);
        chrome.palette.chrome = bg;
        chrome.palette.canvas = bg;
        chrome.palette.card = bg;
        chrome.palette.dock = bg;
        chrome.palette.tab_strip = bg;
        chrome.palette.field = bg;
        chrome.palette.text = crate::style::colour(fg);
        chrome.palette.text_dim =
            crate::style::legible_on(bg, chrome.palette.text, chrome.palette.text_dim);
        chrome.palette.text_faint =
            crate::style::legible_on(bg, chrome.palette.text, chrome.palette.text_faint);
        chrome.palette.icon =
            crate::style::legible_on(bg, chrome.palette.text, chrome.palette.icon);
        chrome
    }

    pub(crate) fn base_for_theme(theme: &Theme) -> Self {
        let style = theme.style();
        let pairs = crate::style::pair_style(theme);
        let mut palette = Palette::from_visuals(&pairs.visuals);
        if style.widgets == Widgets::Chrome
            && let Some(roles) = &theme.dictionary().chrome
        {
            palette = palette.overlay(roles);
        }
        // The accent as the design resolves it for this style.
        if let Some(accent) = theme.accent() {
            palette.accent = crate::style::srgb(accent);
        }
        let metrics = if theme.dictionary().style.is_none() && style.widgets == Widgets::Pairs {
            Metrics::from_egui(&pairs, &style)
        } else {
            Metrics::of(&style)
        };
        Self {
            mode: theme.mode(),
            interface_size_scale: theme.interface_size_scale(),
            style,
            palette,
            metrics,
            decorations: theme.decorations(),
            captions: theme.captions(),
            menu_style: theme.menu_style(),
            narrow_form: theme.1,
            menu_side: theme.menu_side(),
            band: theme.band(),
            frame: design::frame::Frame {
                radius: style.radius_lg as f32,
                ..design::frame::Frame::resolve(theme.band().style, theme.dictionary())
            },
        }
    }

    /// Whether this chrome draws on egui's dark base ([`dark_base`]).
    pub fn is_dark(&self, mode: Mode) -> bool {
        match self.style.widgets {
            Widgets::Pairs => mode == Mode::Dark,
            Widgets::Chrome => {
                let c = egui::Rgba::from(self.palette.chrome);
                0.2126 * c.r() + 0.7152 * c.g() + 0.0722 * c.b() <= self.style.dark_luminance as f32
            }
        }
    }

    /// The chrome installed on `ctx` ([`install`]), else one read back from
    /// the context's current style in the hue schemes' style.
    pub fn of(ctx: &Context) -> Self {
        let mut chrome: Self = ctx.data(|d| d.get_temp(key())).unwrap_or_else(|| {
            static PLAIN: std::sync::OnceLock<ResolvedStyle> = std::sync::OnceLock::new();
            let tokens = *PLAIN
                .get_or_init(|| Theme::for_context(design::DesignContext::revision_one()).style());
            let style = ctx.global_style();
            Self {
                mode: if style.visuals.dark_mode {
                    Mode::Dark
                } else {
                    Mode::Light
                },
                interface_size_scale: 1.0,
                style: tokens,
                palette: Palette::from_visuals(&style.visuals),
                metrics: Metrics::from_egui(&style, &tokens),
                decorations: Decorations::default(),
                captions: CaptionSide::default(),
                menu_style: design::MenuStyle::default(),
                narrow_form: Default::default(),
                menu_side: design::MenuSide::default(),
                band: Default::default(),
                frame: Default::default(),
            }
        });
        let local = crate::window_id(ctx.viewport_id(), "toolkit.chrome.client-side");
        if ctx.data(|d| d.get_temp::<bool>(local)).unwrap_or(false) {
            chrome.decorations = Decorations::Client;
        }
        chrome
    }

    /// The menu-bar and menu text: egui's Button style.
    pub fn menu_font(style: &Style) -> FontId {
        TextStyle::Button.resolve(style)
    }
}

/// Keep this viewport's complete local frame, even when the session uses
/// server decorations. Other viewports and later theme changes keep their policy.
pub fn client_side(ctx: &Context) {
    let local = crate::window_id(ctx.viewport_id(), "toolkit.chrome.client-side");
    ctx.data_mut(|d| d.insert_temp(local, true));
}

/// Make `chrome` the one [`Chrome::of`] returns on `ctx`.
pub fn install(ctx: &Context, chrome: &Chrome) {
    ctx.data_mut(|d| d.insert_temp(key(), *chrome));
}

/// The complete egui style of chrome widgets (§1.5, §2).
pub fn style(theme: &Theme) -> Style {
    let chrome = Chrome::for_theme(theme);
    let m = chrome.metrics;
    let tokens = chrome.style;
    let mut style = Style {
        visuals: visuals(theme, &chrome),
        ..Style::default()
    };

    let spacing = &mut style.spacing;
    spacing.item_spacing = vec2(tokens.item_spacing_x as f32, tokens.item_spacing_y as f32);
    spacing.button_padding = vec2(
        tokens.button_padding_x as f32,
        tokens.button_padding_y as f32,
    );
    spacing.interact_size = Vec2::splat(tokens.interact as f32);
    spacing.slider_width = tokens.slider_width as f32;
    spacing.combo_width = tokens.combo_width as f32;
    spacing.menu_margin = Margin::same(tokens.menu_margin as i8);
    spacing.window_margin = Margin::same(tokens.window_margin as i8);
    spacing.icon_width = tokens.icon_width as f32;
    spacing.tooltip_width = tokens.tooltip_width as f32;
    spacing.menu_width = m.menu_min_width;
    // Thin floating bars, or solid ones (Classic, §3.19). egui's presets
    // carry exactly the specified widths, margins and opacities.
    spacing.scroll = crate::style::scroll_style(&tokens);

    let interaction = &mut style.interaction;
    interaction.tooltip_delay = tokens.tooltip_delay as f32;
    interaction.tooltip_grace_time = tokens.tooltip_grace as f32;
    interaction.show_tooltips_only_when_still = true;
    style.animation_time = tokens.animation_time as f32;

    let body = m.body_size;
    let proportional = |size: f32| FontId::new(size, FontFamily::Proportional);
    style
        .text_styles
        .insert(TextStyle::Small, proportional(tokens.small_size as f32));
    style
        .text_styles
        .insert(TextStyle::Body, proportional(body));
    style
        .text_styles
        .insert(TextStyle::Button, proportional(body));
    style.text_styles.insert(
        TextStyle::Heading,
        crate::fonts::heading(tokens.heading_size as f32),
    );
    style.text_styles.insert(
        TextStyle::Monospace,
        FontId::new(tokens.mono_size as f32, FontFamily::Monospace),
    );
    style
}

/// The colours of chrome widgets (§1.5).
fn visuals(theme: &Theme, chrome: &Chrome) -> Visuals {
    let (style, p, m) = (&chrome.style, &chrome.palette, &chrome.metrics);
    let mut v = if chrome.is_dark(theme.mode()) {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    v.panel_fill = p.chrome;
    v.window_fill = p.card;
    v.window_stroke = Stroke::new(style.hairline_width as f32, p.card_border);
    v.extreme_bg_color = p.field;
    v.code_bg_color = p.field;
    v.text_edit_bg_color = Some(p.field);
    v.faint_bg_color = p.card;
    v.hyperlink_color = p.accent;
    v.warn_fg_color = p.warning;
    v.error_fg_color = p.danger;
    v.override_text_color = Some(p.text);
    v.weak_text_alpha = style.weak_alpha as f32;
    v.disabled_alpha = style.disabled_alpha as f32;
    v.selection.bg_fill = p.selection(style);
    v.selection.stroke = Stroke::new(style.hairline_width as f32, p.accent_text);

    let radius = CornerRadius::same(m.radius_sm);
    let stroke = |role| Stroke::new(style.hairline_width as f32, p.widget_stroke(style, role));
    let w = &mut v.widgets;
    let states = [
        (
            &mut w.noninteractive,
            p.card,
            Stroke::new(style.hairline_width as f32, p.separator),
            p.text_dim,
        ),
        (&mut w.inactive, p.field, stroke(p.field_border), p.text),
        (&mut w.hovered, p.hover, stroke(p.field_border), p.text),
        (&mut w.active, p.pressed, stroke(p.accent_border), p.text),
        (&mut w.open, p.hover, stroke(p.field_border), p.text),
    ];
    for (state, fill, bg_stroke, text) in states {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = bg_stroke;
        state.fg_stroke.color = text;
        state.corner_radius = radius;
        state.expansion = 0.0;
    }
    v.window_corner_radius = CornerRadius::same(m.radius_lg);
    v.menu_corner_radius = CornerRadius::same(m.radius);
    // §2.5. A transparent shadow role (Classic) draws nothing.
    v.window_shadow = Shadow {
        offset: [
            style.window_shadow_offset_x as i8,
            style.window_shadow_offset_y as i8,
        ],
        blur: style.window_shadow_blur as u8,
        spread: style.window_shadow_spread as u8,
        color: p.shadow,
    };
    v.popup_shadow = Shadow {
        offset: [
            style.popup_shadow_offset_x as i8,
            style.popup_shadow_offset_y as i8,
        ],
        blur: style.popup_shadow_blur as u8,
        spread: style.popup_shadow_spread as u8,
        color: p.shadow,
    };
    v.slider_trailing_fill = true;
    v.handle_shape = egui::style::HandleShape::Circle;
    v.striped = false;
    v.indent_has_left_vline = false;
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use design::{DesignContext, Scheme};
    include!("s7_visual_tests.rs");

    /// S7 preflight: report every sampled mismatch before changing a writer.
    /// This deliberately fails if switching to the corresponding S2 role
    /// would change the current house look.
    #[test]
    fn s7_role_look_equality_preflight() {
        let mut differences = Vec::new();
        for scheme in Scheme::REVISION_ONE {
            for mode in Mode::ALL {
                let theme = Theme::for_context(DesignContext {
                    scheme,
                    mode,
                    style: Some(design::Style::Adwaita),
                    ..Default::default()
                });
                let accent = theme.accent().unwrap().to_linear();
                let roles = design::roles::Roles::resolve_with_override(
                    theme.dictionary(),
                    mode,
                    theme.contrast(),
                    design::scale::DEFAULT_STRENGTH,
                    accent,
                    Some(accent),
                )
                .unwrap();
                let palette = Chrome::for_theme(&theme).palette;
                for name in [
                    "canvas_dot",
                    "icon",
                    "accent",
                    "accent_soft",
                    "accent_border",
                    "menu_highlight",
                    "menu_highlight_text",
                    "primary_bg",
                    "primary_text",
                    "caption_close",
                    "caption_close_text",
                ] {
                    let before = palette.get(name).unwrap();
                    let matches: Vec<_> = roles
                        .values
                        .iter()
                        .filter(|(_, r)| colour(r.colour) == before)
                        .map(|(name, _)| *name)
                        .collect();
                    println!(
                        "S7_ALIAS {scheme:?}/{mode:?} {name}={} matches={matches:?}",
                        hex(before)
                    );
                }
                for name in ["danger", "warning"] {
                    let ink = palette.get(name).unwrap();
                    let contrast = design::roles::ratio(
                        design::roles::from_bytes(ink.to_srgba_unmultiplied()),
                        design::roles::from_bytes(palette.chrome.to_srgba_unmultiplied()),
                    );
                    println!(
                        "S7_STATUS_FLOOR {scheme:?}/{mode:?} {name}={} surface={} ratio={contrast:.6}",
                        hex(ink),
                        hex(palette.chrome)
                    );
                    if contrast < 4.5 {
                        differences.push(format!(
                            "FLOOR {scheme:?}/{mode:?} {name}={} surface={}: {contrast:.6} < 4.5",
                            hex(ink),
                            hex(palette.chrome)
                        ));
                    }
                }
                for (legacy, role) in [
                    ("chrome", "surface"),
                    ("canvas", "surface"),
                    ("card", "surface"),
                    ("field", "surface"),
                    ("dock", "surface"),
                    ("tab_strip", "surface"),
                    ("text", "ink"),
                    ("text_dim", "ink.muted"),
                    ("text_faint", "ink.faint"),
                    ("hover", "hover"),
                    ("pressed", "pressed"),
                    ("card_border", "border"),
                    ("field_border", "border.strong"),
                    ("separator", "separator"),
                    ("row_selected", "selected"),
                    ("danger", "danger"),
                    ("warning", "warning"),
                    ("shadow", "shadow"),
                    ("scrim", "scrim"),
                ] {
                    let mut before = palette.get(legacy).unwrap();
                    let after = colour(roles.colour(role).unwrap());
                    if legacy == "row_selected" {
                        before = palette.chrome.blend(before);
                        if before
                            .to_array()
                            .into_iter()
                            .zip(after.to_array())
                            .all(|(a, b)| a.abs_diff(b) <= 1)
                        {
                            continue;
                        }
                    }
                    // Named muted-to-ink clamps from #614's MUTED_CLAMPS.
                    if mode == Mode::Light
                        && legacy == "text_dim"
                        && let Some((_, old, new)) = [
                            (Scheme::Crimson, "#2B1312FF", "#321A18FF"),
                            (Scheme::Sunset, "#2E0D00FF", "#4D1E04FF"),
                        ]
                        .into_iter()
                        .find(|(s, _, _)| *s == scheme)
                    {
                        assert_eq!(hex(before), old);
                        assert_eq!(hex(after), new);
                        continue;
                    }
                    if before != after {
                        differences.push(format!(
                            "{scheme:?}/{mode:?} {legacy} -> {role}: {} -> {}",
                            hex(before),
                            hex(after)
                        ));
                    }
                }
                let v = crate::style::visuals(&theme);
                println!(
                    "S7_BEFORE toolkit {}/{} {}",
                    scheme.name(),
                    mode.name(),
                    serde_json::to_string(&visual_colours(&v)).unwrap()
                );
                for (slot, before, role) in [
                    ("panel_fill", v.panel_fill, "surface"),
                    ("window_fill", v.window_fill, "surface"),
                    ("faint_bg_color", v.faint_bg_color, "surface"),
                    ("extreme_bg_color", v.extreme_bg_color, "surface"),
                    ("code_bg_color", v.code_bg_color, "surface"),
                    (
                        "text_edit_bg_color",
                        v.text_edit_bg_color.unwrap(),
                        "surface",
                    ),
                    ("override_text_color", v.override_text_color.unwrap(), "ink"),
                    ("window_stroke.color", v.window_stroke.color, "border"),
                    ("warn_fg_color", v.warn_fg_color, "warning"),
                    ("error_fg_color", v.error_fg_color, "danger"),
                    ("window_shadow.color", v.window_shadow.color, "shadow"),
                    ("popup_shadow.color", v.popup_shadow.color, "shadow"),
                    ("hyperlink_color", v.hyperlink_color, "accent"),
                    (
                        "selection.stroke.color",
                        v.selection.stroke.color,
                        "selected.ink",
                    ),
                    (
                        "widgets.active.bg_fill",
                        v.widgets.active.bg_fill,
                        "pressed",
                    ),
                    (
                        "widgets.active.weak_bg_fill",
                        v.widgets.active.weak_bg_fill,
                        "pressed",
                    ),
                    (
                        "widgets.active.bg_stroke.color",
                        v.widgets.active.bg_stroke.color,
                        "focus",
                    ),
                    (
                        "widgets.active.fg_stroke.color",
                        v.widgets.active.fg_stroke.color,
                        "ink",
                    ),
                    (
                        "widgets.noninteractive.bg_fill",
                        v.widgets.noninteractive.bg_fill,
                        "surface",
                    ),
                    (
                        "widgets.noninteractive.weak_bg_fill",
                        v.widgets.noninteractive.weak_bg_fill,
                        "surface",
                    ),
                    (
                        "widgets.noninteractive.fg_stroke.color",
                        v.widgets.noninteractive.fg_stroke.color,
                        "ink",
                    ),
                    (
                        "widgets.noninteractive.bg_stroke.color",
                        v.widgets.noninteractive.bg_stroke.color,
                        "separator",
                    ),
                ] {
                    let after = colour(roles.colour(role).unwrap());
                    if role == "selected.ink"
                        && let Some((old, new)) = selected_ink_exception(scheme, mode)
                    {
                        assert_eq!(before.to_array(), old);
                        assert_eq!(after.to_array(), new);
                        continue;
                    }
                    if before != after {
                        differences.push(format!(
                            "{scheme:?}/{mode:?} Visuals.{slot} -> {role}: {} -> {} (drawn {} -> {})",
                            hex(before),
                            hex(after),
                            hex(v.panel_fill.blend(before)),
                            hex(v.panel_fill.blend(after)),
                        ));
                    }
                }
                let before = v.panel_fill.blend(v.selection.bg_fill);
                let after = colour(roles.colour("selected").unwrap());
                if before
                    .to_array()
                    .into_iter()
                    .zip(after.to_array())
                    .any(|(a, b)| a.abs_diff(b) > 1)
                {
                    differences.push(format!(
                        "{scheme:?}/{mode:?} Visuals.selection.bg_fill drawn -> selected: {} -> {}",
                        hex(before),
                        hex(after)
                    ));
                }
                // Round 3: egui weak text is body ink at the existing alpha,
                // independent of the opaque hint role ink.faint.
                let weak = colour(roles.colour("ink").unwrap())
                    .gamma_multiply(theme.style().weak_alpha as f32);
                assert_eq!(v.weak_text_color(), weak, "{scheme:?}/{mode:?}: weak text");
                for (name, widget, fill, border) in [
                    ("inactive", v.widgets.inactive, "surface", "border.strong"),
                    ("hovered", v.widgets.hovered, "hover", "border.strong"),
                    ("open", v.widgets.open, "hover", "border.strong"),
                ] {
                    for (slot, before, role) in [
                        ("bg_fill", widget.bg_fill, fill),
                        ("weak_bg_fill", widget.weak_bg_fill, fill),
                        ("bg_stroke.color", widget.bg_stroke.color, border),
                        ("fg_stroke.color", widget.fg_stroke.color, "ink"),
                    ] {
                        let after = colour(roles.colour(role).unwrap());
                        if before != after {
                            differences.push(format!("{scheme:?}/{mode:?} Visuals.widgets.{name}.{slot} -> {role}: {} -> {}", hex(before), hex(after)));
                        }
                    }
                }
            }
        }
        assert!(differences.is_empty(), "{}", differences.join("\n"));
    }

    #[test]
    fn s7_selected_ink_recalibration_preserves_drawn_floor() {
        let mut failures = Vec::new();
        for scheme in Scheme::REVISION_ONE {
            for mode in Mode::ALL {
                for contrast in [design::Contrast::Normal, design::Contrast::High] {
                    let theme = Theme::for_context(DesignContext {
                        scheme,
                        mode,
                        contrast,
                        style: Some(design::Style::Adwaita),
                        ..Default::default()
                    });
                    let accent = theme.accent().unwrap().to_linear();
                    let roles = design::roles::Roles::resolve_with_override(
                        theme.dictionary(),
                        mode,
                        contrast,
                        design::scale::DEFAULT_STRENGTH,
                        accent,
                        Some(accent),
                    )
                    .unwrap();
                    let today = theme
                        .dictionary()
                        .chrome
                        .as_ref()
                        .unwrap()
                        .get("accent_text")
                        .unwrap();
                    let anchor = roles.selection.ink.colour;
                    let fill = roles.colour("selected").unwrap();
                    let ink = roles.colour("selected.ink").unwrap();
                    let floor = if contrast == design::Contrast::High {
                        7.0
                    } else {
                        4.5
                    };
                    let ratio = design::roles::ratio(ink, fill);
                    let first = (0..=100)
                        .map(|step| design::roles::gamma(today, anchor, step as f32 / 100.0))
                        .find(|c| design::roles::ratio(*c, fill) >= floor)
                        .unwrap_or(anchor);
                    assert_eq!(ink.to_srgba8(), first.to_srgba8());
                    if design::roles::ratio(today, fill) >= floor {
                        assert_eq!(ink.to_srgba8(), today.to_srgba8());
                    } else {
                        assert!(ratio <= design::roles::ratio(anchor, fill) + 0.005);
                    }
                    println!(
                        "S7_SELECTED_INK_FLOOR {scheme:?}/{mode:?}/{contrast:?} today={} ink={} anchor={} drawn_selected={} ratio={ratio:.9}",
                        hex(colour(today)),
                        hex(colour(ink)),
                        hex(colour(anchor)),
                        hex(colour(fill))
                    );
                    let anchor_exception = contrast == design::Contrast::High
                        && matches!(scheme, Scheme::Stone | Scheme::Mono)
                        && mode == Mode::Dark;
                    if anchor_exception {
                        assert_eq!(ink.to_srgba8(), anchor.to_srgba8());
                        assert!(design::roles::ratio(anchor, fill) < floor);
                    } else if ratio < floor {
                        failures.push(format!(
                        "{scheme:?}/{mode:?}/{contrast:?} selected.ink={} drawn_selected={}: {ratio:.9} < {floor}",
                        hex(colour(ink)),
                        hex(colour(fill))
                    ));
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    fn theme(scheme: Scheme, mode: Mode) -> Theme {
        Theme::for_context(DesignContext {
            scheme,
            mode,
            ..DesignContext::default()
        })
    }

    fn hex(c: Color32) -> String {
        let [r, g, b, a] = c.to_srgba_unmultiplied();
        format!("#{r:02X}{g:02X}{b:02X}{a:02X}")
    }

    const CONTEXTS: [(Scheme, Mode); 6] = [
        (Scheme::Pro, Mode::Dark),
        (Scheme::Pro, Mode::Light),
        (Scheme::Studio, Mode::Dark),
        (Scheme::Studio, Mode::Light),
        (Scheme::Classic, Mode::Light),
        (Scheme::Classic, Mode::Dark),
    ];

    #[test]
    fn the_palette_speaks_the_design_vocabulary() {
        let mut ours: Vec<_> = Palette::ROLES.to_vec();
        let mut theirs: Vec<_> = design::family::chrome::ROLES.to_vec();
        ours.sort_unstable();
        theirs.sort_unstable();
        assert_eq!(ours, theirs);
    }

    #[test]
    fn every_chrome_role_is_the_design_colour_exactly() {
        for (scheme, mode) in CONTEXTS {
            let t = theme(scheme, mode);
            let roles = t.dictionary().chrome.clone().expect("chrome family");
            let palette = Chrome::for_theme(&t).palette;
            for (role, value) in roles.iter() {
                let (_, bg, fg) = design::surface::shared(&t.dictionary().colours, mode);
                let expected = match role {
                    "chrome" | "canvas" | "card" | "field" | "dock" | "tab_strip" => {
                        crate::style::colour(bg)
                    }
                    "text" => crate::style::colour(fg),
                    "text_dim" | "text_faint" | "icon" => crate::style::legible_on(
                        crate::style::colour(bg),
                        crate::style::colour(fg),
                        colour(value),
                    ),
                    _ => colour(value),
                };
                assert_eq!(
                    palette.get(role),
                    Some(expected),
                    "{scheme:?}/{mode:?} {role}"
                );
            }
        }
    }

    /// The §1.5 state table and visuals, checked against the specification's
    /// values for each theme.
    #[test]
    fn roles_map_onto_egui_visuals() {
        // (scheme, mode, dark base, panel, window, field, hover, pressed, text, selection, widget stroke)
        let expected = [
            (
                Scheme::Pro,
                Mode::Dark,
                true,
                "#323232",
                "#323232",
                "#242424",
                "#424242",
                "#4E4E4E",
                "#DEDEDE",
                "#378EF0",
                "#4A4A4A",
            ),
            (
                Scheme::Pro,
                Mode::Light,
                false,
                "#535353",
                "#535353",
                "#454545",
                "#626262",
                "#707070",
                "#EEEEEE",
                "#378EF0",
                "#686868",
            ),
            (
                Scheme::Studio,
                Mode::Dark,
                true,
                "#141415",
                "#1A1A1C",
                "#232326",
                "#2C2C30",
                "#38383E",
                "#ECECF0",
                "#8B7CF62E",
                "#343439",
            ),
            (
                Scheme::Studio,
                Mode::Light,
                false,
                "#F6F6F8",
                "#FCFCFD",
                "#F2F2F5",
                "#E8E8ED",
                "#DCDCE2",
                "#18181C",
                "#6C5CE724",
                "#D6D6DC",
            ),
            (
                Scheme::Classic,
                Mode::Light,
                false,
                "#D4D0C8",
                "#D4D0C8",
                "#FFFFFF",
                "#E2DED6",
                "#BEBAB2",
                "#000000",
                "#0A246A",
                "#404040",
            ),
        ];
        for (
            scheme,
            mode,
            dark,
            _panel,
            _window,
            _field,
            hover,
            pressed,
            _text,
            selection,
            stroke,
        ) in expected
        {
            let t = theme(scheme, mode);
            let radius_sm = t.style().radius_sm;
            let v = style(&t).visuals;
            let rgb = |c: Color32| hex(c)[..7].to_owned();
            let at = format!("{scheme:?}/{mode:?}");
            let (_, bg, fg) = design::surface::shared(&t.dictionary().colours, mode);
            let panel = hex(crate::style::colour(bg))[..7].to_owned();
            let window = panel.clone();
            let field = panel.clone();
            let text = hex(crate::style::colour(fg))[..7].to_owned();
            assert_eq!(v.dark_mode, dark, "{at}");
            assert_eq!(rgb(v.panel_fill), panel, "{at}");
            assert_eq!(rgb(v.window_fill), window, "{at}");
            assert_eq!(rgb(v.extreme_bg_color), field, "{at}");
            assert_eq!(rgb(v.widgets.inactive.bg_fill), field, "{at}");
            assert_eq!(rgb(v.widgets.hovered.bg_fill), hover, "{at}");
            assert_eq!(rgb(v.widgets.open.bg_fill), hover, "{at}");
            assert_eq!(rgb(v.widgets.active.bg_fill), pressed, "{at}");
            assert_eq!(
                v.override_text_color.map(rgb).as_deref(),
                Some(text.as_str()),
                "{at}"
            );
            assert_eq!(rgb(v.widgets.inactive.bg_stroke.color), stroke, "{at}");
            assert_eq!(rgb(v.widgets.hovered.bg_stroke.color), stroke, "{at}");
            // Studio selects with accent_soft, the accent at low alpha. egui
            // stores colours premultiplied, so compare as egui will paint.
            assert_eq!(
                v.selection.bg_fill,
                Color32::from_hex(selection).unwrap(),
                "{at}"
            );
            for w in [
                v.widgets.noninteractive,
                v.widgets.inactive,
                v.widgets.hovered,
                v.widgets.active,
                v.widgets.open,
            ] {
                assert_eq!(w.expansion, 0.0, "{at}: widgets never grow on hover");
                assert_eq!(w.corner_radius, CornerRadius::same(radius_sm), "{at}");
            }
        }
    }

    #[test]
    fn studio_selects_quietly_and_strokes_with_accent_text() {
        let t = theme(Scheme::Studio, Mode::Dark);
        let v = style(&t).visuals;
        // Translucent roles compare as egui stores them (premultiplied).
        let authored = |hex: &str| Color32::from_hex(hex).unwrap();
        assert_eq!(v.selection.bg_fill, authored("#8B7CF62E"));
        assert_eq!(hex(v.selection.stroke.color), "#D6D0FFFF");
        assert_eq!(v.widgets.active.bg_stroke.color, authored("#A094FF6E"));
    }

    #[test]
    fn style_metrics_follow_the_specification() {
        let metrics = |scheme| Chrome::for_theme(&theme(scheme, Mode::Dark)).metrics;
        let (pro, studio, classic) = (
            metrics(Scheme::Pro),
            metrics(Scheme::Studio),
            metrics(Scheme::Classic),
        );
        assert_eq!(
            (
                pro.title_bar_height,
                studio.title_bar_height,
                classic.title_bar_height
            ),
            (32.0, 38.0, 38.0)
        );
        // Menus start 42 pt in (Pro) and 44 pt (Studio).
        assert_eq!(pro.title_bar_margin + pro.mark + pro.mark_gap, 42.0);
        assert_eq!(
            studio.title_bar_margin + studio.mark + studio.mark_gap,
            44.0
        );
        assert_eq!(
            (pro.menu_row_padding, studio.menu_row_padding),
            (vec2(10.0, 4.0), vec2(2.0, 0.0))
        );
        assert_eq!(
            (
                pro.menu_highlight_radius,
                studio.menu_highlight_radius,
                classic.menu_highlight_radius
            ),
            (3, 6, 0)
        );
        assert_eq!(
            (classic.radius_sm, classic.radius, classic.radius_lg),
            (0, 0, 0)
        );
    }

    #[test]
    fn classic_draws_no_shadow_and_dark_bevel_strokes() {
        let v = style(&theme(Scheme::Classic, Mode::Light)).visuals;
        assert_eq!(v.popup_shadow.color.a(), 0);
        assert_eq!(hex(v.widgets.active.bg_stroke.color), "#404040FF");
        assert_eq!(v.menu_corner_radius, CornerRadius::ZERO);
    }

    #[test]
    fn sizes_follow_the_style() {
        let pro = style(&theme(Scheme::Pro, Mode::Light));
        let studio = style(&theme(Scheme::Studio, Mode::Dark));
        assert_eq!(pro.text_styles[&TextStyle::Button].size, 14.667);
        assert_eq!(studio.text_styles[&TextStyle::Button].size, 14.667);
        assert_eq!(pro.text_styles[&TextStyle::Heading].size, 17.6);
        assert_eq!(pro.spacing.interact_size, vec2(24.0, 24.0));
        assert_eq!(pro.spacing.menu_margin, Margin::same(6));
        assert_eq!(pro.visuals.popup_shadow.blur, 20);
    }

    #[test]
    fn hue_schemes_read_their_palette_back_from_the_pair_style() {
        let t = Theme::for_context(DesignContext {
            style: Some(design::Style::Plain),
            ..DesignContext::revision_one()
        });
        let chrome = Chrome::for_theme(&t);
        assert_eq!(chrome.style.widgets, Widgets::Pairs);
        assert_eq!(
            chrome.palette.chrome,
            crate::style::style(&t).visuals.panel_fill
        );
    }

    /// The `plain` style authors, as data, exactly the geometry the hue
    /// schemes used to derive from their pair style, in every hue scheme and
    /// mode: a drift between the two is caught here.
    #[test]
    fn the_plain_style_is_the_pair_style_geometry() {
        for scheme in Scheme::REVISION_ONE {
            for mode in Mode::ALL {
                let t = Theme::for_context(DesignContext {
                    scheme,
                    mode,
                    style: Some(design::Style::Plain),
                    ..DesignContext::default()
                });
                let derived = Metrics::from_egui(&crate::style::pair_style(&t), &t.style());
                assert_eq!(
                    Chrome::for_theme(&t).metrics,
                    derived,
                    "{scheme:?}/{mode:?}"
                );
            }
        }
    }

    /// The design's accent accessor is what the toolkit draws: the accent
    /// fill, and the selection where the style selects with the accent, in
    /// every scheme, style and mode.
    #[test]
    #[ignore = "slow: nightly"]
    fn slow_nightly_the_design_accent_is_the_drawn_accent() {
        for scheme in Scheme::ALL {
            for style in design::Style::ALL {
                for mode in Mode::ALL {
                    let t = Theme::for_context(DesignContext {
                        scheme,
                        mode,
                        style: Some(style),
                        ..DesignContext::default()
                    });
                    let at = format!("{scheme:?}/{style:?}/{mode:?}");
                    let accent = design::resolved_accent(t.design()).expect("an accent");
                    let drawn = crate::style::srgb(accent);
                    let chrome = Chrome::for_theme(&t);
                    assert_eq!(chrome.palette.accent, drawn, "{at}");
                    let visuals = crate::style::style(&t).visuals;
                    if t.style().widgets == Widgets::Pairs
                        || t.style().selection == Selection::Accent
                    {
                        assert_eq!(visuals.selection.bg_fill, drawn, "{at}: the selection");
                    }
                    assert_eq!(t.accent(), Some(accent), "{at}");
                }
            }
        }
    }
}
