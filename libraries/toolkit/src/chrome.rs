// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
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

// Adapted from craft-libs crates/ui-contract/src/style/cx.rs @60f7753d93f0093503759d4dd3900073106fa601
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)
/// Draw the shared control focus ring at the edge of the control.
pub fn control_focus_ring(ui: &egui::Ui, rect: Rect, radius: f32, chrome: &Chrome) {
    ui.painter().rect_stroke(
        rect,
        radius,
        Stroke::new(chrome.style.focus_ring as f32, chrome.palette.accent),
        egui::StrokeKind::Middle,
    );
}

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
        // Which design role each slot shows is design's table: the floor
        // repair reads the same one.
        let c = |slot| {
            let role = design::tuned::role_of(slot).expect("every chrome role is mapped");
            colour(roles.colour(role).expect("complete design roles"))
        };
        Self {
            chrome: c("chrome"),
            canvas: c("canvas"),
            canvas_dot: c("canvas_dot"),
            dock: c("dock"),
            card: c("card"),
            card_border: c("card_border"),
            tab_strip: c("tab_strip"),
            field: c("field"),
            field_border: c("field_border"),
            hover: c("hover"),
            pressed: c("pressed"),
            row_selected: c("row_selected"),
            text: c("text"),
            text_dim: c("text_dim"),
            text_faint: c("text_faint"),
            icon: c("icon"),
            accent: c("accent"),
            accent_soft: c("accent_soft"),
            accent_border: c("accent_border"),
            accent_text: c("accent_text"),
            menu_highlight: c("menu_highlight"),
            menu_highlight_text: c("menu_highlight_text"),
            separator: c("separator"),
            shadow: c("shadow"),
            scrim: c("scrim"),
            primary_bg: c("primary_bg"),
            primary_text: c("primary_text"),
            danger: c("danger"),
            warning: c("warning"),
            caption_close: c("caption_close"),
            caption_close_text: c("caption_close_text"),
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

    /// The fill of a resting field, button or chip ([`well`]).
    pub fn well(&self) -> Color32 {
        well(self.field, self.chrome, self.text)
    }

    /// A hover over the house well deepens its wash.
    pub fn well_hover(&self) -> Color32 {
        if self.field == self.chrome {
            self.text.gamma_multiply(WELL_HOVER_ALPHA)
        } else {
            self.hover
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
            push_height: pt(style.control),
            primary_alpha: [pt(style.primary_hover_alpha), pt(style.primary_press_alpha)],
            bars: crate::bars::Sizes {
                options: pt(style.pane_header),
                status: pt(style.pane_footer),
                tool: pt(style.tool_bar),
                tool_button: pt(style.control),
                tool_margin: pt(style.tool_margin),
                rail: pt(style.rail),
                rail_button: pt(style.rail_button),
            },
            dock_width: pt(style.dock_width),
            dock_margin: pt(style.space_md),
            title_bar_height: pt(style.title_bar_height),
            title_bar_margin: pt(style.space_mid),
            mark: pt(style.mark),
            mark_gap: pt(style.mark_gap),
            title_gap: pt(style.space_lg),
            title_size: pt(style.text_window_title),
            caption_width: pt(style.caption_width),
            caption_glyph: pt(style.caption_glyph),
            caption_gap: pt(style.space_sm),
            resize_edge: pt(style.resize_edge),
            resize_corner: pt(style.resize_corner),
            menu_title_padding: vec2(pt(style.space_md), pt(style.menu_title_padding_y)),
            menu_title_height: pt(style.menu_title_height),
            menu_min_width: pt(style.menu_min_width),
            menu_row_height: pt(style.row),
            menu_row_padding: vec2(pt(style.space_md), pt(style.menu_row_padding_y)),
            menu_highlight_radius: style.menu_highlight_radius,
            menu_separator_height: pt(style.menu_separator_height),
            // §3.5 gives 3.5 from the parent frame's inner edge; outer edge to
            // outer edge the evidence measures 2.5.
            submenu_gap: pt(style.submenu_gap),
            shortcut_gap: pt(style.space_lg),
            edge_gap: pt(style.space_snug),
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
#[derive(Clone, Debug, PartialEq)]
pub struct Chrome {
    /// The installed design mode. egui's contrast base can differ (Pro Light
    /// has grey chrome), so it cannot identify the window's mode choice.
    pub mode: Mode,
    /// High contrast keeps the outlines that the house look leaves out.
    pub high_contrast: bool,
    /// Interface font ratio; at 1.0 controls retain their authored geometry.
    pub interface_size_scale: f32,
    /// Combined accessibility and interface scale for authored text steps.
    pub text_scale: f32,
    /// The forms the chrome takes (the theme's style).
    pub style: std::sync::Arc<ResolvedStyle>,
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
        // Tunes are laid over the roles here, so the pair floors are applied
        // here too: the theme repairs them once ([`Theme::tuned`]).
        if let Some(tuned) = theme.tuned() {
            chrome.palette = chrome.palette.with_roles(&tuned.chrome);
            let alphas = tuned.alphas;
            let style = std::sync::Arc::make_mut(&mut chrome.style);
            style.weak_alpha = alphas.weak;
            style.primary_hover_alpha = alphas.primary_hover;
            style.primary_press_alpha = alphas.primary_press;
            style.icon_mask = alphas.icon_mask;
            chrome.metrics.primary_alpha =
                [alphas.primary_hover as f32, alphas.primary_press as f32];
        }
        chrome
    }

    pub(crate) fn base_for_theme(theme: &Theme) -> Self {
        let mut chrome = Self::for_roles(theme);
        if theme.dictionary().style.is_none() {
            chrome.metrics = Metrics::from_egui(&crate::style::pair_style(theme), &chrome.style);
            chrome.metrics.title_size *= chrome.text_scale;
        }
        chrome
    }

    pub(crate) fn for_roles(theme: &Theme) -> Self {
        let style = theme.style();
        let text_scale = theme.ui().text_scale as f32 * theme.interface_size_scale();
        let roles = crate::style::roles(theme);
        let palette = Palette::from_roles(&roles);
        let mut metrics = Metrics::of(&style);
        metrics.title_size *= text_scale;
        Self {
            mode: theme.mode(),
            high_contrast: theme.contrast() == design::Contrast::High,
            interface_size_scale: theme.interface_size_scale(),
            text_scale,
            style: std::sync::Arc::new(style),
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
                ..design::frame::Frame::resolve(theme.band().style, theme.dictionary(), &roles)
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
            static PLAIN: std::sync::OnceLock<std::sync::Arc<ResolvedStyle>> =
                std::sync::OnceLock::new();
            let tokens = PLAIN.get_or_init(|| {
                std::sync::Arc::new(
                    Theme::for_context(design::DesignContext::revision_one()).style(),
                )
            });
            let style = ctx.global_style();
            Self {
                mode: if style.visuals.dark_mode {
                    Mode::Dark
                } else {
                    Mode::Light
                },
                high_contrast: false,
                interface_size_scale: 1.0,
                text_scale: 1.0,
                style: tokens.clone(),
                palette: Palette::from_visuals(&style.visuals),
                metrics: Metrics::from_egui(&style, tokens),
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

    /// Menus use the same regular UI face as other controls.
    pub fn menu_font(style: &Style) -> FontId {
        TextStyle::Body.resolve(style)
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
    ctx.data_mut(|d| d.insert_temp(key(), chrome.clone()));
}

/// The complete egui style of chrome widgets (§1.5, §2).
pub fn style(theme: &Theme) -> Style {
    let chrome = Chrome::for_theme(theme);
    let m = chrome.metrics;
    let tokens = &chrome.style;
    let mut style = Style {
        visuals: visuals(theme, &chrome),
        ..Style::default()
    };

    let spacing = &mut style.spacing;
    spacing.item_spacing = vec2(tokens.space_md as f32, tokens.space_snug as f32);
    spacing.button_padding = vec2(tokens.space_md as f32, tokens.space_sm as f32);
    spacing.interact_size = Vec2::splat(tokens.control_small as f32);
    spacing.slider_width = tokens.slider_width as f32;
    spacing.combo_width = tokens.combo_width as f32;
    spacing.menu_margin = Margin::same(tokens.space_snug.round() as i8);
    spacing.window_margin = Margin::same(tokens.space_lg.round() as i8);
    spacing.icon_width = tokens.icon_width as f32;
    spacing.tooltip_width = tokens.tooltip_width as f32;
    spacing.menu_width = m.menu_min_width;
    // Thin floating bars, or solid ones (Classic, §3.19). egui's presets
    // carry exactly the specified widths, margins and opacities.
    spacing.scroll = crate::style::egui_scroll_style(tokens);

    let interaction = &mut style.interaction;
    interaction.tooltip_delay = tokens.tooltip_delay as f32;
    interaction.tooltip_grace_time = tokens.tooltip_grace as f32;
    interaction.show_tooltips_only_when_still = true;
    style.animation_time = tokens.animation_time as f32;

    let body = crate::button::body_font(tokens);
    let proportional = |size: f32| FontId::new(size, FontFamily::Proportional);
    style.text_styles.insert(
        TextStyle::Small,
        proportional(tokens.text_small as f32 * chrome.text_scale),
    );
    style.text_styles.insert(TextStyle::Body, body.clone());
    style.text_styles.insert(TextStyle::Button, body);
    style.text_styles.insert(
        TextStyle::Heading,
        crate::fonts::heading(tokens.text_heading as f32 * chrome.text_scale),
    );
    style.text_styles.insert(
        TextStyle::Monospace,
        FontId::new(tokens.mono_size as f32, FontFamily::Monospace),
    );
    style
}

/// How much of the ink a resting control's fill takes.
const WELL_ALPHA: f32 = 0.12;
const WELL_HOVER_ALPHA: f32 = 0.20;

/// The fill of a resting control. The house `control` role is the window's own
/// surface, so without an outline the control would vanish: a wash of the ink
/// shows on the window and on a card alike, in light and dark. A theme that
/// gives controls their own colour keeps it.
pub fn well(control: Color32, surface: Color32, ink: Color32) -> Color32 {
    if control == surface {
        ink.gamma_multiply(WELL_ALPHA)
    } else {
        control
    }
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

    let radius = CornerRadius::same(style.control_radius);
    let stroke = |role| Stroke::new(style.hairline_width as f32, p.widget_stroke(style, role));
    let w = &mut v.widgets;
    let states = [
        (
            &mut w.noninteractive,
            p.card,
            // No separators: the role keeps its colour and paints nothing.
            Stroke::new(0.0, p.separator),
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
    w.inactive.weak_bg_fill = p.well();
    if !chrome.high_contrast {
        for state in [&mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
            state.bg_stroke.width = 0.0;
        }
    }
    v.window_corner_radius = CornerRadius::same(m.radius_lg);
    v.menu_corner_radius = CornerRadius::same(style.control_radius);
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
    fn a_resting_control_takes_a_fixed_wash_of_the_ink() {
        let surface = Color32::from_rgb(40, 50, 60);
        assert_eq!(
            well(surface, surface, Color32::WHITE),
            Color32::from_rgba_premultiplied(31, 31, 31, 31)
        );
        let own = Color32::from_rgb(41, 50, 60);
        assert_eq!(well(own, surface, Color32::WHITE), own);
    }

    #[test]
    fn a_resting_control_shows_without_an_outline_in_every_scheme() {
        let light = |c: Color32| {
            let c = egui::Rgba::from(c);
            0.2126 * c.r() + 0.7152 * c.g() + 0.0722 * c.b() + 0.05
        };
        let ratio = |a, b| {
            let (a, b) = (light(a), light(b));
            a.max(b) / a.min(b)
        };
        for scheme in Scheme::REVISION_ONE {
            for mode in [Mode::Light, Mode::Dark] {
                let theme = Theme::for_context(DesignContext {
                    scheme,
                    mode,
                    ..Default::default()
                });
                let p = Chrome::for_theme(&theme).palette;
                let drawn = p.chrome.blend(p.well());
                assert!(ratio(drawn, p.chrome) >= 1.2, "{scheme:?} {mode:?} fill");
                assert!(ratio(p.text, drawn) >= 4.5, "{scheme:?} {mode:?} ink");
                // The left-hand panel: the selected row and the labels show.
                let [r, g, b, _] = design::seeds::derived_theme(theme.context())
                    .sidebar()
                    .to_srgba8();
                let panel = Color32::from_rgb(r, g, b);
                let row = panel.blend(p.menu_highlight);
                assert!(ratio(row, panel) >= 1.19, "{scheme:?} {mode:?} row");
                assert!(ratio(p.text, panel) >= 4.5, "{scheme:?} {mode:?} label");
            }
        }
    }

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
                let p = Chrome::for_theme(&theme).palette;
                let mut colours = visual_colours(&crate::style::visuals(&theme));
                // A resting control's fill is the well, no longer the role.
                assert_eq!(
                    colours.insert("inactive.weak_bg_fill".into(), p.field.to_array()),
                    Some(p.well().to_array()),
                    "{scheme:?} {mode:?}"
                );
                assert_house_colours("toolkit", scheme, mode, colours);
                let baseline = house_colours("viu", scheme, mode);
                let palette = Palette::ROLES
                    .iter()
                    .map(|name| (format!("palette.{name}"), p.get(name).unwrap().to_array()))
                    .collect();
                compare_house_colours("viu", scheme, mode, &baseline, &palette);
            }
        }
    }

    #[test]
    fn s7_consumer_role_contrast_table() {
        let mut highlight_fallbacks = Vec::new();
        let mut highlight_floor_exceptions = Vec::new();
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
                    let pair_for = |ink, fill| {
                        design::roles::PAIRS
                            .iter()
                            .find(|p| p.foreground == ink && p.background == fill)
                            .unwrap()
                    };
                    let floor = pair_for("highlight.ink", "highlight").floor_at(contrast);
                    for pair in design::roles::PAIRS
                        .iter()
                        .filter(|p| p.foreground == "icon")
                    {
                        let (ink, fill, floor) =
                            (pair.foreground, pair.background, pair.floor_at(contrast));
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
                    let fitted: serde_json::Value =
                        serde_json::from_str(include_str!("day2_house_changes.json")).unwrap();
                    let key = format!("viu/{}/{}", scheme.name(), mode.name());
                    let bytes = fitted[&key]["palette.menu_highlight_text"]
                        .get(1)
                        .map(|value| serde_json::from_value::<[u8; 4]>(value.clone()).unwrap())
                        .unwrap_or(baseline["palette.menu_highlight_text"]);
                    let today = design::roles::from_bytes(bytes);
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
                    let ratio = design::roles::ratio(c("highlight.ink"), c("highlight"));
                    if ratio < floor {
                        // Fifth ruling: terminal fallback, collect and name;
                        // the six dark high-contrast fills cannot reach 7.0.
                        assert_eq!(contrast, design::Contrast::High);
                        assert_eq!(mode, Mode::Dark);
                        assert_eq!(c("highlight.ink"), design::LinearRgba::WHITE);
                        highlight_floor_exceptions
                            .push(format!("{scheme:?}/{mode:?}/{contrast:?} ({ratio:.9})"));
                    }
                    let ratio = design::roles::ratio(c("ink"), c("control"));
                    if ratio < pair_for("ink", "control").floor_at(contrast) {
                        control_failures
                            .push(format!("{scheme:?}/{mode:?}/{contrast:?} ({ratio:.9})"));
                    }
                    let ratio = design::roles::ratio(c("ink.muted"), c("highlight"));
                    if ratio < pair_for("ink.muted", "highlight").floor_at(contrast) {
                        muted_highlight_failures
                            .push(format!("{scheme:?}/{mode:?}/{contrast:?} ({ratio:.9})"));
                    }
                }
            }
        }
        println!("S7_HIGHLIGHT_FALLBACKS {highlight_fallbacks:?}");
        println!("S7_HIGHLIGHT_FLOOR_EXCEPTIONS {highlight_floor_exceptions:?}");
        assert!(
            highlight_floor_exceptions.is_empty(),
            "{highlight_floor_exceptions:?}"
        );
        assert!(control_failures.is_empty(), "{control_failures:?}");
        println!("S7_CONTROL_FLOOR_EXCEPTIONS {control_failures:?}");
        println!("S7_MUTED_HIGHLIGHT_TODO {muted_highlight_failures:?}");
        assert!(
            muted_highlight_failures.is_empty(),
            "{muted_highlight_failures:?}"
        );
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
