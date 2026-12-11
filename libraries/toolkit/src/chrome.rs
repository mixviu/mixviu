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
//! Colours are resolved once by `design::roles`; this adapter only maps
//! their renderer vocabulary onto the toolkit palette and egui slots.

use crate::style::colour;
use crate::theme::Theme;
use design::family::style::{Selection, WidgetStroke, Widgets};
use design::{CaptionSide, Decorations, Mode, ResolvedStyle};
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
    /// Renderer aliases of the public semantic roles. No surface is derived here.
    pub fn from_roles(roles: &design::roles::Roles) -> Self {
        let c = |name| colour(roles.colour(name).expect("complete design roles"));
        Self {
            chrome: c("surface"),
            canvas: c("surface"),
            canvas_dot: c("separator"),
            dock: c("surface"),
            card: c("surface"),
            card_border: c("border"),
            tab_strip: c("surface"),
            field: c("surface"),
            field_border: c("border.strong"),
            hover: c("hover"),
            pressed: c("pressed"),
            row_selected: c("selected"),
            text: c("ink"),
            text_dim: c("ink.muted"),
            text_faint: c("ink.faint"),
            icon: c("icon"),
            accent: c("accent"),
            accent_soft: c("selected"),
            accent_border: c("accent"),
            accent_text: c("selected.ink"),
            menu_highlight: c("highlight"),
            menu_highlight_text: c("highlight.ink"),
            separator: c("separator"),
            shadow: c("shadow"),
            scrim: c("scrim"),
            primary_bg: c("accent"),
            primary_text: c("on.accent"),
            danger: c("danger"),
            warning: c("warning"),
            caption_close: c("danger"),
            caption_close_text: c("on.accent"),
        }
    }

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
        chrome
    }

    pub(crate) fn base_for_theme(theme: &Theme) -> Self {
        let mut chrome = Self::for_roles(theme);
        if theme.dictionary().style.is_none() {
            chrome.metrics = Metrics::from_egui(&crate::style::pair_style(theme), &chrome.style);
        }
        chrome
    }

    pub(crate) fn for_roles(theme: &Theme) -> Self {
        let style = theme.style();
        let palette = Palette::from_roles(&crate::style::roles(theme));
        let metrics = Metrics::of(&style);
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
        if self.style.widgets == Widgets::Chrome {
            let c = egui::Rgba::from(self.palette.chrome);
            0.2126 * c.r() + 0.7152 * c.g() + 0.0722 * c.b() <= self.style.dark_luminance as f32
        } else {
            mode == Mode::Dark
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
pub(crate) fn visuals(theme: &Theme, chrome: &Chrome) -> Visuals {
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
    v.weak_text_color = Some(p.text.gamma_multiply(style.weak_alpha as f32));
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
            p.text,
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

    #[test]
    fn s7_role_look_equality_preflight() {
        for scheme in Scheme::REVISION_ONE {
            for mode in Mode::ALL {
                let theme = Theme::for_context(DesignContext {
                    scheme,
                    mode,
                    style: Some(design::Style::Adwaita),
                    ..Default::default()
                });
                assert_house_colours(
                    "toolkit",
                    scheme,
                    mode,
                    visual_colours(&crate::style::visuals(&theme)),
                );
                let p = Chrome::for_theme(&theme).palette;
                let baseline = house_colours("viu", scheme, mode);
                let palette = Palette::ROLES
                    .iter()
                    .map(|name| (format!("palette.{name}"), p.get(name).unwrap().to_array()))
                    .collect();
                assert_palette_colours(scheme, mode, &baseline, palette);
            }
        }
    }

    #[test]
    fn s7_consumer_role_contrast_table() {
        let mut highlight_fallbacks = Vec::new();
        let mut control_failures = Vec::new();
        let mut muted_highlight_failures = Vec::new();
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
                    let roles = crate::style::roles(&theme);
                    let c = |name| roles.colour(name).unwrap();
                    let floor = if contrast == design::Contrast::High {
                        7.0
                    } else {
                        4.5
                    };
                    for (ink, fill, floor) in [
                        ("icon", "surface", floor),
                        ("icon", "hover", 3.0),
                        ("highlight.ink", "highlight", floor),
                    ] {
                        let ratio = design::roles::ratio(c(ink), c(fill));
                        if ratio < floor {
                            failures.push(format!("{scheme:?}/{mode:?}/{contrast:?} {ink} on {fill}: {ratio:.9} < {floor}"));
                        }
                    }
                    assert_eq!(
                        roles.panel("highlight-foreground"),
                        roles.colour("highlight.ink")
                    );
                    let baseline = house_colours("viu", scheme, mode);
                    let today = design::roles::from_bytes(baseline["palette.menu_highlight_text"]);
                    if design::roles::ratio(today, c("highlight")) < floor {
                        highlight_fallbacks.push(format!("{scheme:?}/{mode:?}/{contrast:?}"));
                        let terminal = if mode == Mode::Dark {
                            design::LinearRgba::WHITE
                        } else {
                            design::LinearRgba::BLACK
                        };
                        assert_eq!(c("highlight.ink"), terminal);
                    } else {
                        assert_eq!(c("highlight.ink").to_srgba8(), today.to_srgba8());
                    }
                    let ratio = design::roles::ratio(c("ink"), c("control"));
                    if ratio < floor {
                        control_failures
                            .push(format!("{scheme:?}/{mode:?}/{contrast:?} ({ratio:.9})"));
                    }
                    let ratio = design::roles::ratio(c("ink.muted"), c("highlight"));
                    if ratio < 4.5 {
                        muted_highlight_failures
                            .push(format!("{scheme:?}/{mode:?}/{contrast:?} ({ratio:.9})"));
                    }
                }
            }
        }
        println!("S7_HIGHLIGHT_FALLBACKS {highlight_fallbacks:?}");
        println!("S7_CONTROL_FLOOR_EXCEPTIONS {control_failures:?}");
        println!("S7_MUTED_HIGHLIGHT_TODO {muted_highlight_failures:?}");
        assert!(failures.is_empty(), "{}", failures.join("\n"));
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
                    let today = design::roles::from_bytes(
                        house_colours("toolkit", scheme, mode)["selected.ink"],
                    );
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
}
