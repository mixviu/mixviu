// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The style family: how application chrome is shaped, as one closed set of
//! typed tokens. The chrome family says which colours the chrome is; a style
//! says which forms it takes (tab strips or cards, checkboxes or switches,
//! bevels or outlines) and its lengths (title-bar height, bar sizes, radii).
//! A renderer reads the resolved [`ResolvedStyle`] and never asks which
//! scheme it draws, so a new style is new data, not new code.
//!
//! Source shape, under `design.v1.families`:
//!
//! ```text
//! style: {
//!   schemes: { ocean: "mixviu", ... },
//!   styles: {} // built-in forms supply their complete token sets
//! }
//! ```
//!
//! `styles` names token sets (including built-in forms); `schemes` binds every scheme to one of them,
//! its own style. A context's style axis ([`crate::DesignContext::style`])
//! selects any authored style instead, so any scheme can take any style.
//! Every style authors every token: a missing, unknown or ill-typed token is
//! an error, as is a scheme left unbound or bound to a style that does not
//! exist, or a selected style the design does not author. A style is
//! independent of mode and contrast, and modifier blocks cannot alter it.
//!
//! Whether the chrome sits on a light or dark base is the palette's, not the
//! style's: a renderer reads it from the chrome colours.

use crate::source::{DesignV1Source, StyleFamilySource, StyleValueSource};
use crate::{DesignDiagnostic, Scheme, Style};
use std::collections::{BTreeMap, BTreeSet};

const PATH: &str = "design.v1.families.style";

/// The original vocabulary. Later tokens default through the compatibility
/// table; these names remain required in every authored style.
pub const REQUIRED: [&str; 40] = [
    "widgets",
    "faces",
    "body_size",
    "bevels",
    "widget_stroke",
    "selection",
    "scroll_bars",
    "canvas_dots",
    "toggle",
    "switch",
    "knob",
    "slider_fill",
    "push_shape",
    "secondary_button",
    "push_height",
    "primary_hover_alpha",
    "primary_press_alpha",
    "panel_groups",
    "document_tabs",
    "tool_bar_rule",
    "dock_width",
    "dock_margin",
    "options_bar",
    "status_bar",
    "tool_bar",
    "tool_button",
    "tool_margin",
    "rail",
    "rail_button",
    "title_bar_height",
    "mark",
    "menu_title_height",
    "menu_row_height",
    "menu_row_padding_x",
    "menu_row_padding_y",
    "menu_min_width",
    "menu_highlight_radius",
    "radius_sm",
    "radius",
    "radius_lg",
];

/// A closed set of named token values: the variants, their source names, and
/// lookups both ways. The first variant is the default a refused token
/// stands in with while the compiler collects every error.
macro_rules! choice {
    ($(#[doc = $doc:literal])* $name:ident { $($(#[doc = $vdoc:literal])* $variant:ident = $text:literal),+ $(,)? }) => {
        $(#[doc = $doc])*
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        pub enum $name { $($(#[doc = $vdoc])* $variant),+ }

        impl $name {
            pub const ALL: &[Self] = &[$(Self::$variant),+];

            pub const fn name(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }

            pub fn from_name(name: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|value| value.name() == name)
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::ALL[0]
            }
        }

        impl Token for $name {
            fn write(&self) -> StyleValueSource {
                StyleValueSource::Name(self.name().into())
            }

            fn variants() -> Option<Vec<String>> {
                Some(Self::ALL.iter().map(|v| v.name().into()).collect())
            }

            fn read(value: &StyleValueSource, _: Range) -> Result<Self, String> {
                let names = || Self::ALL.iter().map(|v| format!("`{}`", v.name())).collect::<Vec<_>>().join(", ");
                match value {
                    StyleValueSource::Name(name) => Self::from_name(name).ok_or_else(|| format!("`{name}` is not one of {}", names())),
                    _ => Err(format!("expected one of {}", names())),
                }
            }
        }
    };
}

choice! {
    /// The colour role for a field's focus outline.
    FieldFocusRole {
        AccentText = "accent_text",
        Accent = "accent",
        FieldBorder = "field_border",
    }
}

/// An exact sRGB colour carried by a style token.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StyleColour(pub [u8; 4]);

impl Token for StyleColour {
    fn read(value: &StyleValueSource, Range(min, max): Range) -> Result<Self, String> {
        let StyleValueSource::Name(value) = value else {
            return Err("expected a hexadecimal colour".into());
        };
        let rgba = crate::parse_legacy_v0_hex_colour(value)?;
        if rgba
            .iter()
            .any(|c| !(min..=max).contains(&(f64::from(*c) / 255.0)))
        {
            return Err(format!(
                "each colour channel must be between {min} and {max}"
            ));
        }
        Ok(Self(rgba))
    }

    fn write(&self) -> StyleValueSource {
        let [r, g, b, a] = self.0;
        StyleValueSource::Name(format!("#{r:02x}{g:02x}{b:02x}{a:02x}"))
    }
}

/// Semantic roles supply colours; the form and custom source supply geometry.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum Widgets {
    #[default]
    Chrome,
}

impl Widgets {
    pub const ALL: &[Self] = &[Self::Chrome];
    pub const fn name(self) -> &'static str {
        "chrome"
    }
    /// Old source documents retain their bytes and compile through this alias.
    pub fn from_name(name: &str) -> Option<Self> {
        matches!(name, "chrome" | "pairs").then_some(Self::Chrome)
    }
}

impl Token for Widgets {
    fn write(&self) -> StyleValueSource {
        StyleValueSource::Name(self.name().into())
    }
    fn variants() -> Option<Vec<String>> {
        Some(vec!["chrome".into()])
    }
    fn read(value: &StyleValueSource, _: Range) -> Result<Self, String> {
        match value {
            StyleValueSource::Name(name) => {
                Self::from_name(name).ok_or_else(|| format!("unknown widget grammar `{name}`"))
            }
            _ => Err("expected chrome widget grammar".into()),
        }
    }
}

choice! {
    /// Interface faces: the typography roles' weights, or the chrome's fixed
    /// Regular body with Medium and SemiBold accents.
    Faces {
        Typography = "typography",
        Fixed = "fixed",
    }
}

choice! {
    /// The edge colour of every widget state.
    WidgetStroke {
        /// The state's own role (field border, accent border).
        Role = "role",
        /// A bevel's shaded edge.
        Bevel = "bevel",
    }
}

choice! {
    /// The selection fill.
    Selection {
        Accent = "accent",
        AccentSoft = "accent_soft",
    }
}

choice! {
    /// Scroll bars.
    ScrollBars {
        /// Thin bars floating over the content.
        Thin = "thin",
        /// Solid bars beside it.
        Solid = "solid",
    }
}

choice! {
    /// The on/off control a style offers.
    Toggle {
        Switch = "switch",
        Checkbox = "checkbox",
    }
}

choice! {
    /// A switch's track and knob.
    Switch {
        /// A round track and knob.
        Round = "round",
        /// A sunken square track with a raised square knob.
        Block = "block",
    }
}

choice! {
    /// A slider knob.
    Knob {
        /// A plain disc.
        Plain = "plain",
        /// A smaller disc with a ring.
        Ringed = "ringed",
        /// A raised square block.
        Block = "block",
    }
}

choice! {
    /// The filled part of a slider track.
    SliderFill {
        TextDim = "text_dim",
        Accent = "accent",
    }
}

choice! {
    /// A push button's corners.
    PushShape {
        /// The small radius.
        Rounded = "rounded",
        /// Fully round ends.
        Pill = "pill",
    }
}

choice! {
    /// A secondary push button.
    SecondaryButton {
        /// A field-filled button with a border.
        Filled = "filled",
        /// An outline only, filled on hover.
        Outline = "outline",
    }
}

choice! {
    /// How a dock group shows its tabs.
    PanelGroups {
        /// A card with pill tabs in its header.
        Cards = "cards",
        /// A tab strip across the group's top.
        TabStrip = "tab_strip",
    }
}

choice! {
    /// The document tab strip.
    DocumentTabs {
        /// Separate cards with name and detail.
        Cards = "cards",
        /// Flush tabs with rules between them.
        Strip = "strip",
    }
}

/// The accepted span of a numeric token.
#[derive(Clone, Copy, Debug)]
struct Range(f64, f64);

/// Any length a chrome can sensibly take, in points.
const LENGTH: Range = Range(0.0, 1000.0);
/// An opacity.
const ALPHA: Range = Range(0.0, 1.0);
/// A corner radius, in whole points.
const RADIUS: Range = Range(0.0, 255.0);
/// A choice or a flag carries no span.
const NONE: Range = Range(0.0, 0.0);

trait Token: Sized + Default {
    fn read(value: &StyleValueSource, range: Range) -> Result<Self, String>;
    fn write(&self) -> StyleValueSource;
    fn variants() -> Option<Vec<String>> {
        None
    }
}

impl Token for bool {
    fn write(&self) -> StyleValueSource {
        StyleValueSource::Flag(*self)
    }
    fn read(value: &StyleValueSource, _: Range) -> Result<Self, String> {
        match value {
            StyleValueSource::Flag(flag) => Ok(*flag),
            _ => Err("expected true or false".into()),
        }
    }
}

impl Token for f64 {
    fn write(&self) -> StyleValueSource {
        StyleValueSource::Number(*self)
    }
    fn read(value: &StyleValueSource, Range(min, max): Range) -> Result<Self, String> {
        match value {
            StyleValueSource::Number(n) if n.is_finite() && (min..=max).contains(n) => Ok(*n),
            StyleValueSource::Number(n) => Err(format!("{n} is outside {min} to {max}")),
            _ => Err("expected a number".into()),
        }
    }
}

impl Token for u8 {
    fn write(&self) -> StyleValueSource {
        StyleValueSource::Number(f64::from(*self))
    }
    fn read(value: &StyleValueSource, range: Range) -> Result<Self, String> {
        let n = f64::read(value, range)?;
        if n.fract() == 0.0 {
            Ok(n as u8)
        } else {
            Err(format!("{n} is not a whole number"))
        }
    }
}

/// Reads one style's tokens, collecting every error.
struct Reader<'a> {
    tokens: &'a BTreeMap<String, StyleValueSource>,
    path: String,
    errors: Vec<DesignDiagnostic>,
}

impl Reader<'_> {
    fn get<T: Token>(&mut self, name: &str, range: Range) -> T {
        let path = format!("{}.{name}", self.path);
        let Some(value) = self.tokens.get(name) else {
            self.errors.push(DesignDiagnostic::error(
                "missing-style-token",
                path,
                format!("style token `{name}` is not authored"),
            ));
            return T::default();
        };
        T::read(value, range).unwrap_or_else(|message| {
            self.errors.push(DesignDiagnostic::error(
                "invalid-style-token",
                path,
                format!("style token `{name}`: {message}"),
            ));
            T::default()
        })
    }
}

/// The resolved style's fields, each one token: its type and its span.
macro_rules! style {
    (widget_sizes { $($size:ident: $kind:ty = $bounds:expr,)+ } $($rest:tt)*) => {
        /// Shared widget lengths used by the scene host alongside its native theme.
        pub const WIDGET_SIZES: &[&str] = &[$(stringify!($size)),+];
        style! { $($rest)* $($size: $kind = $bounds,)+ }
    };
    ($($(#[doc = $doc:literal])* $field:ident: $ty:ty = $range:expr),+ $(,)?) => {
        /// One style, every token resolved.
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct ResolvedStyle { $($(#[doc = $doc])* pub $field: $ty),+ }

        /// Every style token, in field order.
        pub const TOKENS: &[&str] = &[$(stringify!($field)),+];

        impl ResolvedStyle {
            /// Exact token values, suitable for introspection or an overlay.
            pub fn values(&self) -> BTreeMap<String, StyleValueSource> {
                BTreeMap::from([$( (stringify!($field).into(), self.$field.write()) ),+])
            }

            /// Validate a complete style after applying a partial overlay.
            pub fn with_values(self, values: &BTreeMap<String, StyleValueSource>)
                -> Result<Self, Vec<DesignDiagnostic>>
            {
                let mut tokens = self.values();
                tokens.extend(values.clone());
                let mut reader = Reader { tokens: &tokens, path: "style".into(), errors: Vec::new() };
                let value = read(&mut reader);
                validate_constraints(&value, "style", &mut reader.errors);
                for name in values.keys().filter(|name| !TOKENS.contains(&name.as_str())) {
                    reader.errors.push(DesignDiagnostic::error("unknown-style-token", format!("style.{name}"), "unknown style token"));
                }
                if reader.errors.is_empty() { Ok(value) } else { Err(reader.errors) }
            }
        }

        pub(crate) fn declarations() -> Vec<crate::Tunable> {
            vec![$( crate::tunable::style_entry(stringify!($field), stringify!($ty), $range.0, $range.1, <$ty as Token>::variants()) ),+]
        }

        fn read(reader: &mut Reader<'_>) -> ResolvedStyle {
            ResolvedStyle { $($field: reader.get(stringify!($field), $range)),+ }
        }
    };
}

style! {
    widget_sizes {
        // Collection rows and table headers
        collection_row: f64 = LENGTH,
        collection_padding: f64 = LENGTH,
        collection_icon: f64 = LENGTH,
        collection_gap: f64 = LENGTH,
        collection_text: f64 = LENGTH,
        collection_caption: f64 = LENGTH,
        collection_header: f64 = LENGTH,
        collection_sort_icon: f64 = LENGTH,
        collection_sort_gap: f64 = LENGTH,
        collection_radius: f64 = LENGTH,
        // Comfortable tables and spacious lists
        collection_roomy_row: f64 = LENGTH,
        collection_roomy_padding: f64 = LENGTH,
        collection_roomy_icon: f64 = LENGTH,
        collection_roomy_gap: f64 = LENGTH,
        collection_roomy_text: f64 = LENGTH,
        collection_roomy_caption: f64 = LENGTH,
        collection_roomy_header: f64 = LENGTH,
        collection_roomy_sort_icon: f64 = LENGTH,
        collection_roomy_sort_gap: f64 = LENGTH,
        // Buttons
        button_small_height: f64 = LENGTH,
        button_small_icon: f64 = LENGTH,
        button_small_glyph: f64 = LENGTH,
        button_height: f64 = LENGTH,
        button_icon: f64 = LENGTH,
        button_glyph: f64 = LENGTH,
        button_label_size: f64 = LENGTH,
        button_control_padding: f64 = LENGTH,
        button_icon_gap: f64 = LENGTH,
        dialog_choice_gap: f64 = LENGTH,
        button_icon_radius: f64 = LENGTH,
        button_border_width: f64 = LENGTH,
        dialog_button_height: f64 = LENGTH,
        panel_button_padding_x: f64 = LENGTH,
        panel_button_padding_y: f64 = LENGTH,
        panel_button_icon: f64 = LENGTH,
        panel_button_travel: f64 = LENGTH,
        // Text fields
        field_text_height: f64 = LENGTH,
        field_clear_height: f64 = LENGTH,
        field_text_radius: u8 = RADIUS,
        field_text_padding_x: f64 = Range(0.0, 127.0),
        field_text_size: f64 = LENGTH,
        field_line_height: f64 = LENGTH,
        field_text_padding_y: f64 = Range(0.0, 127.0),
        field_border_width: f64 = LENGTH,
        field_caret_width: f64 = LENGTH,
        field_icon_gap: f64 = Range(0.0, 127.0),
        field_search_icon: f64 = Range(0.0, 127.0),
        field_clear_icon: f64 = LENGTH,
        field_clear_inset: f64 = LENGTH,
        // Tooltips
        tooltip_size: f64 = LENGTH,
        tooltip_line_height: f64 = LENGTH,
        tooltip_padding_x: f64 = LENGTH,
        tooltip_min_height: f64 = LENGTH,
        tooltip_radius: f64 = LENGTH,
        tooltip_border_width: f64 = LENGTH,
        tooltip_rich_gap: f64 = LENGTH,
        tooltip_preview_width: f64 = LENGTH,
        tooltip_preview_height: f64 = LENGTH,
        tooltip_shadow_margin: f64 = LENGTH,
        tooltip_menu_side_room: f64 = LENGTH,
        // Fixed panel lengths
        panel_card_inset: f64 = LENGTH,
        panel_card_gap: f64 = LENGTH,
        panel_section_gap: f64 = LENGTH,
        panel_inline_gap: f64 = LENGTH,
        panel_action_size: f64 = LENGTH,
        panel_action_radius: f64 = LENGTH,
        notification_radius: f64 = LENGTH,
        notification_line_height: f64 = LENGTH,
        notification_summary_height: f64 = LENGTH,
        notes_pager_height: f64 = LENGTH,
        notes_pager_label: f64 = LENGTH,
        calendar_column_min: f64 = LENGTH,
        calendar_week_height: f64 = LENGTH,
    }
    // The renderer.
    widgets: Widgets = NONE,
    faces: Faces = NONE,
    /// Body and button text size (chrome widgets only).
    body_size: f64 = LENGTH,
    // Surfaces.
    /// Surfaces draw a lit and a shaded edge instead of an outline.
    bevels: bool = NONE,
    widget_stroke: WidgetStroke = NONE,
    selection: Selection = NONE,
    scroll_bars: ScrollBars = NONE,
    /// The canvas surround shows its dot grid.
    canvas_dots: bool = NONE,
    // Controls.
    toggle: Toggle = NONE,
    switch: Switch = NONE,
    knob: Knob = NONE,
    slider_fill: SliderFill = NONE,
    push_shape: PushShape = NONE,
    secondary_button: SecondaryButton = NONE,
    push_height: f64 = LENGTH,
    /// A primary push button's opacity when hovered and when pressed.
    primary_hover_alpha: f64 = ALPHA,
    primary_press_alpha: f64 = ALPHA,
    // Panels and tabs.
    panel_groups: PanelGroups = NONE,
    document_tabs: DocumentTabs = NONE,
    /// A rule down the tool bar's right edge.
    tool_bar_rule: bool = NONE,
    dock_width: f64 = LENGTH,
    dock_margin: f64 = LENGTH,
    /// Bar sizes along their short side.
    options_bar: f64 = LENGTH,
    status_bar: f64 = LENGTH,
    tool_bar: f64 = LENGTH,
    tool_button: f64 = LENGTH,
    tool_margin: f64 = LENGTH,
    rail: f64 = LENGTH,
    rail_button: f64 = LENGTH,
    // The title bar and menus.
    title_bar_height: f64 = LENGTH,
    /// The app mark's square size.
    mark: f64 = LENGTH,
    menu_title_height: f64 = LENGTH,
    menu_row_height: f64 = LENGTH,
    menu_row_padding_x: f64 = LENGTH,
    menu_row_padding_y: f64 = LENGTH,
    menu_min_width: f64 = LENGTH,
    menu_highlight_radius: u8 = RADIUS,
    /// Corner radii: widgets, menus and popups, floating windows.
    radius_sm: u8 = RADIUS,
    radius: u8 = RADIUS,
    radius_lg: u8 = RADIUS,
    animation_time: f64 = LENGTH,
    bar_row_gap: f64 = LENGTH,
    bars_bar_inset: f64 = LENGTH,
    bars_rail_rule: f64 = LENGTH,
    button_icon_share: f64 = LENGTH,
    button_link_icon: f64 = LENGTH,
    button_link_size: f64 = LENGTH,
    button_padding_x: f64 = LENGTH,
    button_padding_y: f64 = LENGTH,
    button_pro_outline: f64 = LENGTH,
    button_push_padding: f64 = LENGTH,
    canvas_bar: f64 = LENGTH,
    canvas_dot_pitch: f64 = Range(4.0, 1000.0),
    canvas_dot_size: f64 = LENGTH,
    canvas_thumb_inset: f64 = LENGTH,
    canvas_thumb_min: f64 = LENGTH,
    caption_gap: f64 = LENGTH,
    caption_glyph: f64 = LENGTH,
    caption_width: f64 = LENGTH,
    checkbox_box: f64 = LENGTH,
    close_pressed_alpha: f64 = ALPHA,
    combo_chevron_alpha: f64 = ALPHA,
    combo_chevron_half: f64 = LENGTH,
    combo_chevron_height: f64 = LENGTH,
    combo_chevron_stroke: f64 = LENGTH,
    combo_list_height: f64 = LENGTH,
    combo_width: f64 = LENGTH,
    control_row_height: f64 = LENGTH,
    dialog_above_buttons: f64 = LENGTH,
    dialog_above_rule: f64 = LENGTH,
    dialog_below_rule: f64 = LENGTH,
    dialog_button_gap: f64 = LENGTH,
    dialog_button_min: f64 = LENGTH,
    dialog_centre_drop: f64 = LENGTH,
    dialog_field_gap: f64 = LENGTH,
    dialog_max_width: f64 = LENGTH,
    dialog_min_width: f64 = LENGTH,
    dialog_padding_x: f64 = LENGTH,
    dialog_resize_max_share: f64 = LENGTH,
    dialog_title_size: f64 = LENGTH,
    disabled_alpha: f64 = ALPHA,
    divider_height: f64 = LENGTH,
    divider_slot: f64 = LENGTH,
    double_click_time: f64 = Range(0.1, 1.5),
    edge_gap: f64 = LENGTH,
    field_focus_role: FieldFocusRole = NONE,
    field_focus_width: f64 = Range(0.0, 3.0),
    field_height: f64 = LENGTH,
    field_padding_x: f64 = Range(0.0, 127.0),
    field_padding_y: f64 = Range(0.0, 127.0),
    field_radius: u8 = RADIUS,
    fine_scrub_rate: f64 = Range(0.001, 0.5),
    fine_span: f64 = Range(0.0, 1000.0),
    focus_offset: f64 = LENGTH,
    focus_ring: f64 = LENGTH,
    hairline_width: f64 = LENGTH,
    heading_size: f64 = LENGTH,
    hot_distance: f64 = Range(0.0, 12.0),
    icon_button: f64 = LENGTH,
    icon_mask: StyleColour = Range(0.1, 1.0),
    icon_width: f64 = LENGTH,
    interact: f64 = LENGTH,
    item_spacing_x: f64 = LENGTH,
    item_spacing_y: f64 = LENGTH,
    link_gap: f64 = LENGTH,
    mark_gap: f64 = LENGTH,
    md_bullet: f64 = LENGTH,
    md_code_padding_x: f64 = LENGTH,
    md_code_padding_y: f64 = LENGTH,
    md_gap: f64 = LENGTH,
    md_gap_after_heading: f64 = LENGTH,
    md_gap_before_heading: f64 = LENGTH,
    md_gutter: f64 = LENGTH,
    md_heading_line: f64 = LENGTH,
    md_heading_scale_1: f64 = LENGTH,
    md_heading_scale_2: f64 = LENGTH,
    md_heading_scale_3: f64 = LENGTH,
    md_heading_scale_4: f64 = LENGTH,
    md_heading_scale_5: f64 = LENGTH,
    md_heading_scale_6: f64 = LENGTH,
    md_inline_code_scale: f64 = LENGTH,
    md_item_gap: f64 = LENGTH,
    md_line: f64 = LENGTH,
    md_measure: f64 = LENGTH,
    md_quote_indent: f64 = LENGTH,
    md_quote_rule: f64 = LENGTH,
    menu_margin: f64 = Range(0.0, 127.0),
    menu_radius: u8 = RADIUS,
    menu_scroll_speed: f64 = Range(100.0, 3000.0),
    menu_search_width: f64 = LENGTH,
    menu_separator_height: f64 = LENGTH,
    menu_title_padding_x: f64 = LENGTH,
    menu_title_padding_y: f64 = LENGTH,
    mono_size: f64 = LENGTH,
    pair_active_mix: f64 = ALPHA,
    pair_hover_mix: f64 = ALPHA,
    panel_card_after: f64 = LENGTH,
    panel_card_margin_bottom: f64 = Range(0.0, 127.0),
    panel_card_margin_collapsed: f64 = Range(0.0, 127.0),
    panel_card_margin_left: f64 = Range(0.0, 127.0),
    panel_card_margin_right: f64 = Range(0.0, 127.0),
    panel_card_margin_top: f64 = Range(0.0, 127.0),
    panel_drag_band: f64 = LENGTH,
    panel_drop_inset_horizontal: f64 = LENGTH,
    panel_drop_inset_vertical: f64 = LENGTH,
    panel_drop_line: f64 = LENGTH,
    panel_ellipsis: f64 = LENGTH,
    panel_ellipsis_gap: f64 = LENGTH,
    panel_header: f64 = LENGTH,
    panel_header_after: f64 = LENGTH,
    panel_pill_gap: f64 = LENGTH,
    panel_pill_min: f64 = LENGTH,
    panel_pill_pad: f64 = LENGTH,
    panel_pill_size: f64 = LENGTH,
    panel_section_size: f64 = LENGTH,
    panel_strip: f64 = LENGTH,
    popup_shadow_alpha: f64 = ALPHA,
    popup_shadow_blur: f64 = Range(0.0, 255.0),
    popup_shadow_offset_x: f64 = Range(-128.0, 127.0),
    popup_shadow_offset_y: f64 = Range(-128.0, 127.0),
    popup_shadow_spread: f64 = Range(0.0, 255.0),
    push_label_size: f64 = LENGTH,
    resize_corner: f64 = Range(2.0, 32.0),
    resize_edge: f64 = Range(2.0, 16.0),
    scroll_allocated: f64 = LENGTH,
    scroll_handle_alpha_active: f64 = ALPHA,
    scroll_handle_alpha_hot: f64 = ALPHA,
    scroll_handle_alpha_rest: f64 = ALPHA,
    scroll_handle_min: f64 = LENGTH,
    scroll_margin: f64 = LENGTH,
    scroll_outer_margin: f64 = LENGTH,
    scroll_track_alpha_active: f64 = ALPHA,
    scroll_track_alpha_hot: f64 = ALPHA,
    scroll_track_alpha_rest: f64 = ALPHA,
    scroll_width: f64 = LENGTH,
    scroll_width_hot: f64 = LENGTH,
    scrub_rate: f64 = Range(0.05, 5.0),
    search_icon: f64 = LENGTH,
    search_lead: f64 = Range(0.0, 127.0),
    settings_label_room: f64 = LENGTH,
    settings_item_height: f64 = LENGTH,
    settings_alert_icon: f64 = LENGTH,
    settings_append_button_slot: f64 = LENGTH,
    settings_button_padding: f64 = LENGTH,
    settings_card_padding_y: f64 = LENGTH,
    settings_card_row_gap: f64 = LENGTH,
    settings_card_row_height: f64 = LENGTH,
    settings_child_height: f64 = LENGTH,
    settings_child_icon_inset: f64 = LENGTH,
    settings_child_icon_size: f64 = LENGTH,
    settings_child_title_inset: f64 = LENGTH,
    settings_child_trailing_inset: f64 = LENGTH,
    settings_colour_chip_padding: f64 = LENGTH,
    settings_colour_chip_radius: f64 = LENGTH,
    settings_colour_width: f64 = LENGTH,
    settings_condensed_width: f64 = LENGTH,
    settings_control_width: f64 = LENGTH,
    settings_drawer_title_size: f64 = LENGTH,
    settings_drawer_width: f64 = LENGTH,
    settings_form_gap_y: f64 = LENGTH,
    settings_form_label_width: f64 = LENGTH,
    settings_hex_width: f64 = LENGTH,
    settings_image_sample_height: f64 = LENGTH,
    settings_image_sample_left: f64 = LENGTH,
    settings_image_sample_top: f64 = LENGTH,
    settings_image_sample_width: f64 = LENGTH,
    settings_image_window_height: f64 = LENGTH,
    settings_image_window_top: f64 = LENGTH,
    settings_label_min_width: f64 = LENGTH,
    settings_number_width: f64 = LENGTH,
    settings_order_menu_width: f64 = LENGTH,
    settings_page_action_reserve: f64 = LENGTH,
    settings_page_heading_height: f64 = LENGTH,
    settings_page_link_padding: f64 = LENGTH,
    settings_page_width: f64 = LENGTH,
    settings_picker_height: f64 = LENGTH,
    settings_preview_caption_height: f64 = LENGTH,
    settings_preview_height: f64 = LENGTH,
    settings_preview_inset: f64 = LENGTH,
    settings_preview_sample_height: f64 = LENGTH,
    settings_preview_sample_inset: f64 = LENGTH,
    settings_preview_sample_radius: f64 = LENGTH,
    settings_preview_sample_width: f64 = LENGTH,
    settings_preview_top: f64 = LENGTH,
    settings_preview_width: f64 = LENGTH,
    settings_preview_window_height: f64 = LENGTH,
    settings_records_width: f64 = LENGTH,
    settings_round_preview_radius: f64 = LENGTH,
    settings_scheme_chip_size: f64 = LENGTH,
    settings_scheme_label_inset: f64 = LENGTH,
    settings_scheme_width_padding: f64 = LENGTH,
    settings_search_group_gap: f64 = LENGTH,
    settings_section_heading_height: f64 = LENGTH,
    settings_segment_height: f64 = LENGTH,
    settings_sidebar_width: f64 = LENGTH,
    settings_slider_slot_width: f64 = LENGTH,
    settings_slider_width: f64 = LENGTH,
    settings_soft_preview_radius: f64 = LENGTH,
    settings_swatch_check_inset: f64 = LENGTH,
    settings_swatch_size: f64 = LENGTH,
    settings_table_gap_x: f64 = LENGTH,
    settings_text_width: f64 = LENGTH,
    settings_toggle_width: f64 = LENGTH,
    shortcut_gap: f64 = LENGTH,
    slider_big_step: f64 = LENGTH,
    slider_double_click: f64 = LENGTH,
    slider_double_click_distance: f64 = LENGTH,
    slider_gradient_track: f64 = LENGTH,
    slider_halo_radius: f64 = LENGTH,
    slider_halo_width: f64 = LENGTH,
    slider_height: f64 = LENGTH,
    slider_inset: f64 = LENGTH,
    slider_key_step_share: f64 = LENGTH,
    slider_knob_classic_h: f64 = LENGTH,
    slider_knob_classic_w: f64 = LENGTH,
    slider_knob_pro: f64 = LENGTH,
    slider_knob_pro_fill: StyleColour = ALPHA,
    slider_knob_pro_ring: StyleColour = ALPHA,
    slider_knob_studio: f64 = LENGTH,
    slider_knob_studio_fill: StyleColour = ALPHA,
    slider_long_press: f64 = LENGTH,
    slider_min_width: f64 = LENGTH,
    slider_plain_track: f64 = LENGTH,
    slider_row_gap: f64 = LENGTH,
    slider_shadow: StyleColour = ALPHA,
    slider_track_radius: f64 = LENGTH,
    slider_width: f64 = LENGTH,
    small_size: f64 = LENGTH,
    space_lg: f64 = LENGTH,
    space_md: f64 = LENGTH,
    space_sm: f64 = LENGTH,
    space_xl: f64 = LENGTH,
    space_xs: f64 = LENGTH,
    submenu_gap: f64 = LENGTH,
    switch_track_h: f64 = LENGTH,
    switch_track_w: f64 = LENGTH,
    tabs_chevron: f64 = LENGTH,
    tabs_chevron_hover_alpha: f64 = ALPHA,
    tabs_chevron_icon: f64 = LENGTH,
    tabs_chevron_inset_x: f64 = LENGTH,
    tabs_chevron_inset_y: f64 = LENGTH,
    tabs_chevron_menu_width: f64 = LENGTH,
    tabs_drop_outline: f64 = LENGTH,
    tabs_marker: f64 = LENGTH,
    tabs_marker_gap: f64 = LENGTH,
    tabs_pro_close: f64 = LENGTH,
    tabs_pro_close_from_right: f64 = LENGTH,
    tabs_pro_close_icon: f64 = LENGTH,
    tabs_pro_hover_alpha: f64 = ALPHA,
    tabs_pro_min: f64 = LENGTH,
    tabs_pro_pad: f64 = LENGTH,
    tabs_pro_size: f64 = LENGTH,
    tabs_pro_title_left: f64 = LENGTH,
    tabs_progress: f64 = LENGTH,
    tabs_strip: f64 = LENGTH,
    tabs_studio_close: f64 = LENGTH,
    tabs_studio_close_from_right: f64 = LENGTH,
    tabs_studio_close_icon: f64 = LENGTH,
    tabs_studio_close_radius: f64 = LENGTH,
    tabs_studio_gap: f64 = LENGTH,
    tabs_studio_hover_alpha: f64 = ALPHA,
    tabs_studio_margin_bottom: f64 = Range(0.0, 127.0),
    tabs_studio_margin_left: f64 = Range(0.0, 127.0),
    tabs_studio_margin_right: f64 = Range(0.0, 127.0),
    tabs_studio_margin_top: f64 = Range(0.0, 127.0),
    tabs_studio_meta_gap: f64 = LENGTH,
    tabs_studio_meta_size: f64 = LENGTH,
    tabs_studio_name_left: f64 = LENGTH,
    tabs_studio_name_size: f64 = LENGTH,
    tabs_studio_pad: f64 = LENGTH,
    title_bar_margin: f64 = LENGTH,
    title_combo_max_width: f64 = LENGTH,
    title_combo_min_width: f64 = LENGTH,
    title_control_spacing: f64 = LENGTH,
    title_gap: f64 = LENGTH,
    title_link_room: f64 = LENGTH,
    title_min_room: f64 = LENGTH,
    title_size: f64 = LENGTH,
    toggle_box_radius: f64 = LENGTH,
    toggle_knob: f64 = LENGTH,
    toggle_knob_inset: f64 = LENGTH,
    toggle_label_gap: f64 = LENGTH,
    toggle_mark: StyleColour = ALPHA,
    toggle_outline: f64 = LENGTH,
    toggle_tick: f64 = LENGTH,
    tooltip_delay: f64 = LENGTH,
    tooltip_grace: f64 = LENGTH,
    tooltip_width: f64 = LENGTH,
    value_number_size: f64 = LENGTH,
    value_unit_gap: f64 = LENGTH,
    value_unit_inset: f64 = LENGTH,
    value_unit_reserve: f64 = LENGTH,
    value_unit_size: f64 = LENGTH,
    value_width: f64 = LENGTH,
    weak_alpha: f64 = ALPHA,
    window_margin: f64 = Range(0.0, 127.0),
    window_shadow_blur: f64 = Range(0.0, 255.0),
    window_shadow_offset_x: f64 = Range(-128.0, 127.0),
    window_shadow_offset_y: f64 = Range(-128.0, 127.0),
    window_shadow_spread: f64 = Range(0.0, 255.0),
    dark_luminance: f64 = ALPHA,
    square_radius: u8 = RADIUS,
    bar_padding_y: f64 = Range(0.0, 127.0),
    /// The COSMIC radius scale, set by the roundness axis
    /// ([`crate::geometry`]); `radius_pill` is `radius_xl`, for pill-shaped
    /// controls.
    radius_0: u8 = RADIUS,
    radius_xs: u8 = RADIUS,
    radius_s: u8 = RADIUS,
    radius_m: u8 = RADIUS,
    radius_l: u8 = RADIUS,
    radius_xl: u8 = RADIUS,
    radius_pill: u8 = RADIUS,
    /// The COSMIC spacing table, set by the density axis
    /// ([`crate::geometry`]). Named `spacing_*` because the legacy
    /// `space_xs` and `space_xl` already mean other lengths.
    spacing_none: f64 = LENGTH,
    spacing_xxxs: f64 = LENGTH,
    spacing_xxs: f64 = LENGTH,
    spacing_xs: f64 = LENGTH,
    spacing_s: f64 = LENGTH,
    spacing_m: f64 = LENGTH,
    spacing_l: f64 = LENGTH,
    spacing_xl: f64 = LENGTH,
    spacing_xxl: f64 = LENGTH,
    spacing_xxxl: f64 = LENGTH,
    /// A client-decorated header bar's padding, set by the density axis.
    header_padding_top: f64 = LENGTH,
    header_padding_right: f64 = LENGTH,
    header_padding_bottom: f64 = LENGTH,
    header_padding_left: f64 = LENGTH,
    /// Shared scene sizes. Older themes that omit them inherit the live
    /// house form; text steps are scaled by the renderer like typed numbers.
    space_snug: f64 = LENGTH,
    space_roomy: f64 = LENGTH,
    text_caption: f64 = LENGTH,
    text_small: f64 = LENGTH,
    text_label: f64 = LENGTH,
    text_title: f64 = LENGTH,
    text_subheading: f64 = LENGTH,
    text_heading: f64 = LENGTH,
    text_display: f64 = LENGTH,
    icon_small: f64 = LENGTH,
    icon_medium: f64 = LENGTH,
    icon_large: f64 = LENGTH,
    row: f64 = LENGTH,
    row_tall: f64 = LENGTH,
    row_double: f64 = LENGTH,
    control: f64 = LENGTH,
    control_small: f64 = LENGTH,
    pane_header: f64 = LENGTH,
    pane_control: f64 = LENGTH,
    pane_footer: f64 = LENGTH,
    pane_inset: f64 = LENGTH,
    section_gap: f64 = LENGTH,
}

/// Flat dialog title strip and corner action extent in logical points.
pub const DIALOG_TITLE_HEIGHT: f32 = 30.0;
/// Regular dialog copy in the compact type scale.
pub const DIALOG_BODY_SIZE: f32 = 12.0;
/// Compact height of a dock header containing more than one panel tab.
pub const PANEL_TAB_HEIGHT: f32 = 28.0;

impl ResolvedStyle {
    /// Maximum interval between clicks for client and server title bars.
    pub fn double_click_seconds(&self) -> f64 {
        self.double_click_time
    }
}

/// Tokens earlier designs authored that no longer select anything. They are
/// accepted and ignored, so a design saved before they were retired still
/// compiles: `base` (the light or dark base is now the palette's own).
pub const RETIRED: &[&str] = &["base"];

/// Compile the style family for `scheme`: `style`, or the scheme's own when
/// `None`. `None` when the design authors no style family. Every style and
/// binding is checked, not only the one selected, so a design that compiles
/// for one context compiles for all.
pub(crate) fn compile(
    source: &DesignV1Source,
    scheme: Scheme,
    style: Option<Style>,
) -> Result<Option<ResolvedStyle>, Vec<DesignDiagnostic>> {
    source
        .families
        .style
        .as_ref()
        .map_or(Ok(None), |family| select(family, scheme, style).map(Some))
}

fn select(
    family: &StyleFamilySource,
    scheme: Scheme,
    style: Option<Style>,
) -> Result<ResolvedStyle, Vec<DesignDiagnostic>> {
    let (family, _) = complete_family(family, crate::compat::table());
    let styles = compile_styles(&family)?;
    let name = style.map_or_else(
        || family.schemes[scheme.name()].clone(),
        |s| s.name().to_owned(),
    );
    styles.get(&name).copied().ok_or_else(|| {
        vec![DesignDiagnostic::error(
            "unknown-style-selection",
            format!("{PATH}.styles.{name}"),
            format!("the selected style `{name}` is not a style in `styles`"),
        )]
    })
}

fn complete_family(
    family: &StyleFamilySource,
    table: &crate::compat::Table,
) -> (StyleFamilySource, BTreeMap<String, String>) {
    let mut family = family.clone();
    // Retired built-in names are aliases, never authored token sets. Preserve
    // explicit custom-source styles while supplying the one complete form.
    let house = family
        .styles
        .entry(crate::form::Form::Mixviu.name().into())
        .or_insert_with(|| crate::form::Form::Mixviu.tokens().clone())
        .clone();
    for style in Style::ALL {
        family
            .styles
            .entry(style.name().into())
            .or_insert_with(|| house.clone());
    }
    for scheme in [
        Scheme::Pro,
        Scheme::Studio,
        Scheme::Classic,
        Scheme::Breeze,
        Scheme::Adwaita,
        Scheme::Mix,
    ] {
        family
            .schemes
            .entry(scheme.name().into())
            .or_insert_with(|| crate::form::Form::Mixviu.name().into());
    }
    for form in crate::form::Form::ALL {
        family
            .styles
            .entry(form.name().into())
            .or_insert_with(|| form.tokens().clone());
    }
    let mut provenance = BTreeMap::new();
    for (version, entries) in &table.versions {
        for (name, tokens) in &entries.styles {
            if !family.styles.contains_key(name) {
                family.styles.insert(name.clone(), tokens.clone());
                provenance.insert(format!("{PATH}.styles.{name}"), version.clone());
            }
        }
        for (scheme, style) in &entries.schemes {
            if Scheme::from_name(scheme).is_some() && !family.schemes.contains_key(scheme) {
                family
                    .schemes
                    .insert(scheme.clone(), style.style().to_owned());
                provenance.insert(format!("{PATH}.schemes.{scheme}"), version.clone());
            }
        }
    }
    (family, provenance)
}

/// The scheme's own style.
#[cfg(test)]
fn compile_family(
    family: &StyleFamilySource,
    scheme: Scheme,
) -> Result<ResolvedStyle, Vec<DesignDiagnostic>> {
    select(family, scheme, None)
}

/// Every authored style, once every style and binding checks.
fn compile_styles(
    family: &StyleFamilySource,
) -> Result<BTreeMap<String, ResolvedStyle>, Vec<DesignDiagnostic>> {
    let mut errors = Vec::new();
    let mut styles = BTreeMap::new();
    for (name, tokens) in &family.styles {
        let path = format!("{PATH}.styles.{name}");
        let tokens = filled_tokens(family, name, tokens, crate::compat::table());
        let mut reader = Reader {
            tokens: &tokens,
            path: path.clone(),
            errors: Vec::new(),
        };
        let style = read(&mut reader);
        validate_constraints(&style, &path, &mut reader.errors);
        errors.append(&mut reader.errors);
        let known: BTreeSet<&str> = TOKENS.iter().chain(RETIRED.iter()).copied().collect();
        for token in tokens
            .keys()
            .filter(|token| !known.contains(token.as_str()))
        {
            errors.push(DesignDiagnostic::error(
                "unknown-style-token",
                format!("{path}.{token}"),
                format!("`{token}` is not a style token"),
            ));
        }
        styles.insert(name.clone(), style);
    }
    for (name, style) in &family.schemes {
        let path = format!("{PATH}.schemes.{name}");
        if Scheme::from_name(name).is_none() {
            errors.push(DesignDiagnostic::error(
                "unknown-style-scheme",
                path,
                format!("`{name}` is not a scheme"),
            ));
        } else if !styles.contains_key(style.as_str()) {
            errors.push(DesignDiagnostic::error(
                "unknown-style",
                path,
                format!("`{style}` is not a style in `styles`"),
            ));
        }
    }
    for unbound in Scheme::ALL
        .into_iter()
        .filter(|s| !family.schemes.contains_key(s.name()))
    {
        let name = unbound.name();
        errors.push(DesignDiagnostic::error(
            "missing-style-binding",
            format!("{PATH}.schemes.{name}"),
            format!("scheme `{name}` has no style"),
        ));
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(styles)
}

fn filled_tokens(
    family: &StyleFamilySource,
    name: &str,
    tokens: &BTreeMap<String, StyleValueSource>,
    table: &crate::compat::Table,
) -> BTreeMap<String, StyleValueSource> {
    let mut filled = tokens.clone();
    crate::size_names::migrate(&mut filled, "", |old, new, value, chosen| {
        if value != chosen {
            eprintln!("style {name}: ignoring conflicting {old}, keeping {new}");
        }
    });
    let base = match tokens.get("base") {
        Some(StyleValueSource::Name(base)) if Style::from_name(base).is_some() => {
            Some(base.as_str())
        }
        _ => None,
    };
    let scheme = default_scheme(family, name);
    for token in TOKENS.iter().filter(|token| !REQUIRED.contains(token)) {
        // Older styles inherit new shared sizes from the house form. Keep
        // frozen compatibility defaults ahead of it for historical tokens.
        if !filled.contains_key(*token)
            && let Some(value) = table
                .token(token, name, base, scheme)
                .map(|(value, _)| value)
                .or_else(|| crate::form::Form::Mixviu.tokens().get(*token))
        {
            filled.insert((*token).into(), value.clone());
        }
    }
    filled
}

fn default_scheme(family: &StyleFamilySource, name: &str) -> &'static str {
    family
        .schemes
        .iter()
        .find_map(|(scheme, bound)| (bound == name).then(|| Scheme::from_name(scheme)).flatten())
        .map(|s| {
            if s.is_chrome_scheme() {
                s.name()
            } else {
                "plain"
            }
        })
        .unwrap_or("plain")
}

fn validate_constraints(style: &ResolvedStyle, path: &str, errors: &mut Vec<DesignDiagnostic>) {
    let values = style.values();
    for constraint in &crate::compat::table().constraints {
        if let (Some(StyleValueSource::Number(a)), Some(StyleValueSource::Number(b))) =
            (values.get(&constraint.a), values.get(&constraint.b))
            && constraint.kind == "le"
            && a > b
        {
            errors.push(DesignDiagnostic::error(
                "invalid-style-token",
                path,
                format!(
                    "`{}` ({a}) must not exceed `{}` ({b})",
                    constraint.a, constraint.b
                ),
            ));
        }
    }
}

#[cfg(test)]
fn default_diagnostics(source: &DesignV1Source) -> Vec<DesignDiagnostic> {
    crate::compat::diagnostics(&default_provenance(source, crate::compat::table()))
}

pub(crate) fn default_provenance(
    source: &DesignV1Source,
    table: &crate::compat::Table,
) -> BTreeMap<String, String> {
    let Some(family) = &source.families.style else {
        return BTreeMap::new();
    };
    let (family, mut provenance) = complete_family(family, table);
    for (name, tokens) in &family.styles {
        let filled = filled_tokens(&family, name, tokens, table);
        let base = match tokens.get("base") {
            Some(StyleValueSource::Name(base)) if Style::from_name(base).is_some() => {
                Some(base.as_str())
            }
            _ => None,
        };
        for token in filled.keys().filter(|token| !tokens.contains_key(*token)) {
            if let Some((_, version)) =
                table.token(token, name, base, default_scheme(&family, name))
            {
                provenance.insert(format!("{PATH}.styles.{name}.{token}"), version.to_owned());
            } else if crate::form::Form::Mixviu.tokens().contains_key(token) {
                provenance.insert(format!("{PATH}.styles.{name}.{token}"), "house-form".into());
            }
        }
    }
    provenance
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DesignCompileResult, DesignContext, Mode, SourceIdentity};

    #[test]
    fn required_names_match_the_frozen_source() {
        let old = crate::parse_design_source(
            SourceIdentity::new("frozen"),
            include_str!("../../tests/fixtures/revision-1-before-axes.theme.conf.mix"),
        )
        .unwrap();
        let family = old.v1.families.style.unwrap();
        let names = family.styles["studio"]
            .keys()
            .filter(|name| !RETIRED.contains(&name.as_str()))
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        assert_eq!(REQUIRED.len(), 40);
        assert_eq!(REQUIRED.into_iter().collect::<BTreeSet<_>>(), names);
        assert_eq!(&TOKENS[..40], REQUIRED);
    }

    #[test]
    fn a_custom_style_keeps_its_defaults_when_a_later_table_is_appended() {
        let source = crate::parse_design_source(
            SourceIdentity::new("custom"),
            include_str!("../../tests/fixtures/custom-named-style.theme.conf.mix"),
        )
        .unwrap();
        let family = source.v1.families.style.as_ref().unwrap();
        let v2 = crate::compat::table();
        let mut v3 = v2.clone();
        v3.versions.insert(
            "v5".into(),
            crate::compat::Version {
                tokens: BTreeMap::from([(
                    "future_token".into(),
                    BTreeMap::from([("all".into(), StyleValueSource::Number(2.0))]),
                )]),
                ..Default::default()
            },
        );
        let original = &family.styles["custom"];
        assert_eq!(
            filled_tokens(family, "custom", original, v2),
            filled_tokens(family, "custom", original, &v3)
        );
        let custom = compile_family(family, Scheme::Studio).unwrap();
        assert_eq!(custom.body_size, 12.5);
        assert_eq!(
            custom.values(),
            compile_styles(&complete_family(family, &v3).0).unwrap()["custom"].values()
        );
        let DesignCompileResult::Success(compiled) = crate::compile_design(
            &source,
            DesignContext {
                scheme: Scheme::Studio,
                ..Default::default()
            },
        ) else {
            panic!("custom style compiles");
        };
        assert!(
            compiled
                .diagnostics
                .iter()
                .any(|d| d.code == "defaulted-style-token")
        );
        assert!(!compiled.candidate.dictionary().defaulted.is_empty());
    }

    #[test]
    fn unsafe_behaviour_values_and_an_unreachable_corner_are_refused() {
        let style = compile_family(&family(), Scheme::Studio).unwrap();
        for (name, below) in [
            ("resize_edge", 1.99),
            ("resize_corner", 1.99),
            ("scrub_rate", 0.049),
            ("fine_scrub_rate", 0.0009),
            ("fine_span", -0.01),
            ("hot_distance", -0.01),
            ("menu_scroll_speed", 99.0),
            ("double_click_time", 0.099),
        ] {
            let result = style.with_values(&BTreeMap::from([(
                name.into(),
                StyleValueSource::Number(below),
            )]));
            assert!(
                result
                    .unwrap_err()
                    .iter()
                    .any(|e| e.code == "invalid-style-token"),
                "{name}"
            );
        }
        assert!(
            style
                .with_values(&BTreeMap::from([(
                    "icon_mask".into(),
                    StyleValueSource::Name("#001111".into())
                )]))
                .is_err()
        );
        let errors = style
            .with_values(&BTreeMap::from([(
                "resize_edge".into(),
                StyleValueSource::Number(13.0),
            )]))
            .unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("resize_edge") && e.message.contains("resize_corner"))
        );
    }

    #[test]
    fn canvas_pitch_refuses_unbounded_paint_density_before_drawing() {
        let style = compile_family(&family(), Scheme::Studio).unwrap();
        for value in [f64::NAN, f64::INFINITY, -1.0, 0.0, 0.001, 3.99, 1000.01] {
            assert!(
                style
                    .with_values(&BTreeMap::from([(
                        "canvas_dot_pitch".into(),
                        StyleValueSource::Number(value)
                    )]))
                    .is_err(),
                "{value}"
            );
        }
        for value in [4.0, 16.0, 1000.0] {
            assert_eq!(
                style
                    .with_values(&BTreeMap::from([(
                        "canvas_dot_pitch".into(),
                        StyleValueSource::Number(value)
                    )]))
                    .unwrap()
                    .canvas_dot_pitch,
                value
            );
        }
        let mut source = embedded();
        source.v1.families.style = Some(family());
        source
            .v1
            .families
            .style
            .as_mut()
            .unwrap()
            .styles
            .get_mut("studio")
            .unwrap()
            .insert("canvas_dot_pitch".into(), StyleValueSource::Number(0.001));
        assert!(matches!(
            crate::compile_design(&source, DesignContext::default()),
            DesignCompileResult::Fatal(_)
        ));
    }

    #[test]
    fn structured_defaults_keep_the_actual_supplier_version_for_a_style_named_all() {
        let mut source = crate::parse_design_source(
            SourceIdentity::new("all"),
            include_str!("../../tests/fixtures/custom-named-style.theme.conf.mix"),
        )
        .unwrap();
        let family = source.v1.families.style.as_mut().unwrap();
        let tokens = family.styles.remove("custom").unwrap();
        family.styles.insert("all".into(), tokens);
        for bound in family.schemes.values_mut() {
            if bound == "custom" {
                *bound = "all".into();
            }
        }
        assert!(matches!(
            crate::compile_design(&source, DesignContext::default()),
            DesignCompileResult::Success(_)
        ));
        let mut later = crate::compat::table().clone();
        let values = later
            .versions
            .get_mut("v2")
            .unwrap()
            .tokens
            .remove("canvas_dot_pitch")
            .unwrap();
        later.versions.insert(
            "v4".into(),
            crate::compat::Version {
                tokens: BTreeMap::from([("canvas_dot_pitch".into(), values)]),
                ..Default::default()
            },
        );
        let origins = default_provenance(&source.v1, &later);
        assert_eq!(
            origins["design.v1.families.style.styles.all.canvas_dot_pitch"],
            "v4"
        );
        assert_eq!(
            origins["design.v1.families.style.styles.all.field_radius"],
            "v2"
        );
        let diagnostics = crate::compat::diagnostics(&origins);
        assert!(
            diagnostics
                .iter()
                .any(|d| d.path.ends_with("all.canvas_dot_pitch") && d.message.ends_with("v4"))
        );
    }

    #[test]
    fn embedded_tokens_need_no_defaults_and_old_sources_report_them() {
        assert!(default_diagnostics(&embedded().v1).is_empty());
        let old = crate::parse_design_source(
            SourceIdentity::new("old"),
            include_str!("../../tests/fixtures/revision-1-before-axes.theme.conf.mix"),
        )
        .unwrap();
        let diagnostics = default_diagnostics(&old.v1);
        assert!(!diagnostics.is_empty());
        assert!(
            diagnostics
                .iter()
                .all(|d| d.severity == crate::DiagnosticSeverity::Info)
        );
    }

    #[test]
    fn older_themes_record_house_form_provenance_for_shared_scene_sizes() {
        let source = crate::parse_design_source(
            SourceIdentity::new("custom"),
            include_str!("../../tests/fixtures/custom-named-style.theme.conf.mix"),
        )
        .unwrap();
        let origins = default_provenance(&source.v1, crate::compat::table());
        let DesignCompileResult::Success(compiled) = crate::compile_design(
            &source,
            DesignContext {
                scheme: Scheme::Studio,
                ..Default::default()
            },
        ) else {
            panic!("custom style compiles");
        };
        let dictionary = compiled.candidate.dictionary();
        assert_eq!(dictionary.style.unwrap().text_subheading, 16.0);
        for token in [
            "space_snug",
            "space_roomy",
            "text_caption",
            "text_small",
            "text_label",
            "text_title",
            "text_subheading",
            "text_heading",
            "text_display",
            "icon_small",
            "icon_medium",
            "icon_large",
            "row",
            "row_tall",
            "row_double",
            "control",
            "control_small",
            "pane_header",
            "pane_control",
            "pane_footer",
            "pane_inset",
            "section_gap",
        ] {
            let path = format!("{PATH}.styles.custom.{token}");
            assert_eq!(
                origins.get(&path).map(String::as_str),
                Some("house-form"),
                "{path} in default_provenance"
            );
            assert_eq!(
                dictionary.defaulted.get(&path).map(String::as_str),
                Some("house-form"),
                "{path} in dictionary.defaulted"
            );
            assert!(
                compiled.diagnostics.iter().any(|d| {
                    d.code == "defaulted-style-token"
                        && d.path == path
                        && d.message == "defaulted from house form"
                }),
                "{path} diagnostic missing"
            );
        }
        assert_eq!(
            dictionary
                .defaulted
                .get(&format!("{PATH}.styles.custom.field_radius"))
                .map(String::as_str),
            Some("v2")
        );
        assert_eq!(
            dictionary
                .defaulted
                .get(&format!("{PATH}.styles.custom.menu_radius"))
                .map(String::as_str),
            Some("v4")
        );
    }

    fn embedded() -> crate::DesignSourceDocument {
        crate::parse_design_source(
            SourceIdentity::new("embedded"),
            crate::EMBEDDED_DEFAULT_SOURCE,
        )
        .expect("embedded design parses")
    }

    fn family() -> StyleFamilySource {
        let family = embedded()
            .v1
            .families
            .style
            .expect("the embedded design authors the style family");
        complete_family(&family, crate::compat::table()).0
    }

    fn codes(result: Result<ResolvedStyle, Vec<DesignDiagnostic>>) -> Vec<&'static str> {
        result
            .expect_err("must refuse")
            .iter()
            .map(|d| d.code)
            .collect()
    }

    fn house() -> ResolvedStyle {
        compile_family(&family(), Scheme::Ocean).unwrap()
    }

    /// Compiling the embedded design yields each scheme's style, in either
    /// mode.
    #[test]
    fn the_embedded_design_styles_every_scheme() {
        let document = embedded();
        for scheme in Scheme::ALL {
            let want = house();
            for mode in Mode::ALL {
                let context = DesignContext {
                    scheme,
                    mode,
                    ..DesignContext::default()
                };
                let DesignCompileResult::Success(success) =
                    crate::compile_design(&document, context)
                else {
                    panic!("{scheme:?}/{mode:?} must compile");
                };
                assert_eq!(
                    success.candidate.dictionary().style,
                    Some(want),
                    "{scheme:?}/{mode:?}"
                );
            }
        }
    }

    #[test]
    fn look_diff_six_colours_keep_every_house_form_token() {
        let document = embedded();
        let tokens = crate::form::Form::Mixviu.tokens();
        assert_eq!(tokens.len(), TOKENS.len(), "the form authors every token");
        assert!(TOKENS.iter().all(|token| tokens.contains_key(*token)));
        for mode in Mode::ALL {
            let resolve = |scheme| {
                let DesignCompileResult::Success(result) = crate::compile_design(
                    &document,
                    DesignContext {
                        scheme,
                        mode,
                        ..Default::default()
                    },
                ) else {
                    panic!("{scheme:?}/{mode:?} must compile")
                };
                result.candidate.dictionary().clone()
            };
            let reference = resolve(Scheme::Ocean);
            let mut colours = Vec::new();
            for scheme in [
                Scheme::Ocean,
                Scheme::Crimson,
                Scheme::Stone,
                Scheme::Forest,
                Scheme::Sunset,
                Scheme::Mono,
            ] {
                let dictionary = resolve(scheme);
                assert_eq!(dictionary.style, reference.style, "{scheme:?}/{mode:?}");
                assert_eq!(dictionary.metrics, reference.metrics, "{scheme:?}/{mode:?}");
                assert_eq!(dictionary.scales, reference.scales, "{scheme:?}/{mode:?}");
                assert_eq!(dictionary.style.unwrap().widgets, Widgets::Chrome);
                let chrome = dictionary.chrome.unwrap();
                let palette = ["chrome", "accent", "primary_bg"]
                    .map(|role| chrome.get(role).unwrap().to_srgba8());
                assert!(
                    !colours.contains(&palette),
                    "{scheme:?}/{mode:?} repeats a colour"
                );
                colours.push(palette);
            }
        }
    }

    #[test]
    fn a_probe_form_changes_geometry_without_changing_colours() {
        let mut document = embedded();
        let house = compile(&document.v1, Scheme::Crimson, None)
            .unwrap()
            .unwrap();
        let family = document.v1.families.style.as_mut().unwrap();
        let mut probe = crate::form::Form::Mixviu.tokens().clone();
        probe.insert("title_bar_height".into(), StyleValueSource::Number(48.0));
        family.styles.insert("probe".into(), probe);
        family.schemes.insert("ocean".into(), "probe".into());
        assert_eq!(
            compile(&document.v1, Scheme::Ocean, None)
                .unwrap()
                .unwrap()
                .title_bar_height,
            48.0
        );
        assert_eq!(
            compile(&document.v1, Scheme::Crimson, None)
                .unwrap()
                .unwrap(),
            house
        );
    }

    #[test]
    fn a_missing_or_unknown_token_is_a_compile_error() {
        let mut missing = family();
        missing.styles.get_mut("pro").unwrap().remove("knob");
        assert_eq!(
            codes(compile_family(&missing, Scheme::Ocean)),
            ["missing-style-token"],
            "every style is checked, not only the selected one"
        );

        let mut unknown = family();
        unknown
            .styles
            .get_mut("studio")
            .unwrap()
            .insert("glow".into(), StyleValueSource::Flag(true));
        assert_eq!(
            codes(compile_family(&unknown, Scheme::Studio)),
            ["unknown-style-token"]
        );

        // The whole document refuses to compile with the stable code.
        let mut document = embedded();
        document.v1.families.style = Some(family());
        document
            .v1
            .families
            .style
            .as_mut()
            .unwrap()
            .styles
            .get_mut("studio")
            .unwrap()
            .remove("toggle");
        let DesignCompileResult::Fatal(failure) =
            crate::compile_design(&document, DesignContext::default())
        else {
            panic!("a missing style token must not compile");
        };
        assert!(
            failure
                .diagnostics
                .iter()
                .any(|d| d.code == "missing-style-token"
                    && d.path == "design.v1.families.style.styles.studio.toggle"),
            "{:?}",
            failure.diagnostics
        );
    }

    #[test]
    fn ill_typed_tokens_are_refused() {
        let mut bad = family();
        let studio = bad.styles.get_mut("studio").unwrap();
        studio.insert("knob".into(), StyleValueSource::Name("square".into()));
        studio.insert("bevels".into(), StyleValueSource::Name("yes".into()));
        studio.insert("radius".into(), StyleValueSource::Number(2.5));
        studio.insert("primary_hover_alpha".into(), StyleValueSource::Number(1.5));
        studio.insert("mark".into(), StyleValueSource::Flag(false));
        assert_eq!(
            codes(compile_family(&bad, Scheme::Studio)),
            ["invalid-style-token"; 5]
        );
    }

    #[test]
    fn every_scheme_must_be_bound_to_a_known_style() {
        let mut unbound = family();
        unbound.schemes.remove("forest");
        assert_eq!(
            codes(compile_family(&unbound, Scheme::Ocean)),
            ["missing-style-binding"]
        );
        let mut dangling = family();
        dangling.schemes.insert("forest".into(), "neon".into());
        assert_eq!(
            codes(compile_family(&dangling, Scheme::Ocean)),
            ["unknown-style"]
        );
        let mut stray = family();
        stray.schemes.insert("teal".into(), "plain".into());
        assert_eq!(
            codes(compile_family(&stray, Scheme::Ocean)),
            ["unknown-style-scheme"]
        );
    }

    #[test]
    fn a_design_without_a_style_family_has_none() {
        let mut document = embedded();
        document.v1.families.style = None;
        assert_eq!(compile(&document.v1, Scheme::Pro, None).unwrap(), None);
    }

    /// The style axis takes any authored style for any scheme, whatever the
    /// scheme's own; a style the design does not author is refused.
    #[test]
    fn the_style_axis_selects_any_style_for_any_scheme() {
        let document = embedded();
        for style in Style::ALL {
            let want = house();
            for scheme in Scheme::ALL {
                let context = DesignContext {
                    scheme,
                    style: Some(style),
                    ..DesignContext::default()
                };
                let DesignCompileResult::Success(success) =
                    crate::compile_design(&document, context)
                else {
                    panic!("{scheme:?} in {style:?} must compile");
                };
                assert_eq!(
                    success.candidate.dictionary().style,
                    Some(want),
                    "{scheme:?} in {style:?}"
                );
            }
        }
        let mut missing = family();
        missing.styles.remove("classic");
        assert_eq!(
            select(&missing, Scheme::Forest, Some(Style::Classic)).unwrap(),
            house()
        );
    }
}
