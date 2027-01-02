// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Metadata for the writable style and chrome vocabulary.

use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum TunableRange {
    Number { min: f64, max: f64, step: f64 },
    Choice { variants: Vec<String> },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Tunable {
    pub name: String,
    pub kind: &'static str,
    pub range: Option<TunableRange>,
    pub since: &'static str,
    pub aliases: Vec<String>,
    pub retired: Option<&'static str>,
    pub domains: Vec<&'static str>,
    pub group: String,
    pub order: usize,
    pub label: String,
}

// Settings accepts bounded edits. Historical sources still parse using the
// original source grammar. The registry transition records any clamped edits.
fn size_limits(name: &str, min: f64, max: f64) -> (f64, f64) {
    match name {
        "row" | "control" | "pane_footer" | "menu_title_height" => (22., 72.),
        "control_small" | "field_clear_height" => (16., 48.),
        "row_double" | "row_tall" | "pane_header" | "title_bar_height" => (28., 96.),
        "tooltip_min_height" => (16., 64.),
        "tooltip_preview_width" | "tooltip_preview_height" => (32., 640.),
        "tooltip_width" | "tooltip_menu_side_room" => (80., 800.),
        "tooltip_shadow_margin" | "pane_inset" => (0., 32.),
        "settings_page_width" | "settings_condensed_width" => (320., 1000.),
        "settings_sidebar_width" | "settings_drawer_width" => (160., 640.),
        "settings_append_button_slot" => (32., 320.),
        "settings_swatch_size" => (16., 96.),
        "settings_card_row_height" | "settings_item_height" => (20., 80.),
        "settings_label_room" | "button_push_padding" => (8., 80.),
        "dialog_button_min" => (32., 320.),
        "dialog_max_width" | "dialog_min_width" => (200., 1000.),
        "line_height" | "notification_line_height" | "notification_summary_height" => (12., 48.),
        "body_size" | "mono_size" | "settings_drawer_title_size" => (8., 48.),
        "text_caption" | "text_label" | "text_small" => (9., 22.),
        "icon_small" | "icon_minor" | "icon_tiny" | "field_clear_icon" => (8., 32.),
        "icon_medium" | "icon_large" => (12., 64.),
        "control_radius" | "menu_highlight_radius" => (0., 20.),
        "hairline_width" | "field_caret_width" | "focus_ring" => (0.5, 4.),
        "space_xs" | "space_sm" | "space_snug" | "space_md" => (0., 16.),
        "scroll_width" | "scroll_width_hot" | "scroll_allocated" => (1., 32.),
        "scroll_handle_min" => (4., 96.),
        "scroll_margin" | "scroll_outer_margin" | "tool_margin" => (0., 24.),
        "tool_bar" | "rail" | "rail_button" => (20., 120.),
        "button_icon_share" | "dialog_resize_max_share" => (0.1, 1.),
        "panel_button_travel" | "focus_offset" | "panel_drop_line" => (0., 8.),
        "calendar_column_min" | "panel_pill_min" => (20., 128.),
        "calendar_week_height" | "panel_drag_band" | "panel_ellipsis" => (12., 128.),
        "button_pro_outline"
        | "combo_chevron_stroke"
        | "toggle_outline"
        | "toggle_tick"
        | "tabs_drop_outline"
        | "slider_halo_width" => (0.5, 6.),
        "caption_glyph" | "icon_width" | "checkbox_box" | "mark" => (8., 40.),
        "caption_width" | "combo_width" | "value_width" => (24., 480.),
        "combo_chevron_half" | "combo_chevron_height" => (1., 10.),
        "combo_list_height" => (48., 960.),
        "dock_width" => (80., 960.),
        "canvas_bar" | "canvas_thumb_min" | "divider_slot" => (2., 64.),
        "canvas_dot_size" | "divider_height" | "bars_rail_rule" => (1., 48.),
        "canvas_thumb_inset" | "mark_gap" | "submenu_gap" => (0., 32.),
        "dialog_centre_drop" => (1., 4.),
        "md_measure" => (12., 160.),
        "md_line" | "md_heading_line" => (1., 3.),
        "md_inline_code_scale" => (0.5, 2.),
        _ if name.starts_with("md_heading_scale_") => (0.5, 4.),
        _ if name.starts_with("md_") => (0., 8.),
        "menu_min_width" | "menu_search_width" | "tabs_chevron_menu_width" => (64., 640.),
        "menu_separator_height" => (1., 24.),
        "menu_row_padding_y" | "menu_title_padding_y" | "bar_padding_y" => (0., 12.),
        "slider_key_step_share" => (0.001, 1.),
        "slider_width" | "slider_min_width" => (32., 640.),
        "slider_big_step" => (1., 100.),
        "slider_double_click"
        | "slider_long_press"
        | "tooltip_delay"
        | "tooltip_grace"
        | "animation_time" => (0., 5.),
        "slider_halo_radius" | "slider_track_radius" => (0., 32.),
        _ if name.starts_with("slider_") && max == 1000. => (1., 32.),
        "tabs_pro_min" | "tabs_pro_pad" | "tabs_studio_pad" => (12., 180.),
        "tabs_chevron_inset_x" | "tabs_chevron_inset_y" | "tabs_marker_gap" => (0., 12.),
        _ if name.starts_with("tabs_") && max == 1000. => (1., 48.),
        "title_combo_max_width"
        | "title_combo_min_width"
        | "title_link_room"
        | "title_min_room" => (32., 480.),
        "switch_track_h" | "switch_track_w" | "value_unit_reserve" => (8., 80.),
        "toggle_knob" | "toggle_knob_inset" => (1., 24.),
        "toggle_box_radius" => (0., 16.),
        _ if name.starts_with("text_") => (10., 56.),
        _ if name.starts_with("space_") => (0., 48.),
        _ if name.starts_with("settings_") && name.ends_with("_width") => (16., 800.),
        _ if name.starts_with("settings_") && name.ends_with("_height") => (6., 640.),
        _ if name.starts_with("settings_") && name.ends_with("_radius") => (0., 128.),
        _ if name.starts_with("settings_") => (1., 128.),
        _ if name.starts_with("header_padding_") => (0., 32.),
        _ if name.starts_with("spacing_") => (0., 192.),
        _ if name.ends_with("_width") && max == 1000. => (1., 1000.),
        _ if name.ends_with("_height") && max == 1000. => (1., 640.),
        _ => (min, max),
    }
}

pub(crate) fn style_entry(
    name: &str,
    ty: &str,
    min: f64,
    max: f64,
    variants: Option<Vec<String>>,
) -> Tunable {
    // Never wider than the style itself reads, or an app skips the value.
    let (low, high) = size_limits(name, min, max);
    let (min, max) = (low.max(min), high.min(max));
    let kind = if variants.is_some() {
        "choice"
    } else {
        match ty {
            "bool" => "flag",
            "u8" => "radius",
            "StyleColour" => "colour",
            _ => "number",
        }
    };
    let range = if let Some(variants) = variants {
        Some(TunableRange::Choice { variants })
    } else if kind == "flag" {
        None
    } else {
        Some(TunableRange::Number {
            min,
            max,
            step: if ty == "u8" { 1.0 } else { 0.01 },
        })
    };
    let domains = match name {
        "widgets" | "faces" | "panel_groups" | "document_tabs" => {
            vec!["paint", "text", "layout", "resources"]
        }
        "body_size"
        | "notification_line_height"
        | "text_caption"
        | "text_small"
        | "text_label"
        | "text_title"
        | "text_window_title"
        | "text_subheading"
        | "text_heading"
        | "text_display"
        | "settings_drawer_title_size"
        | "canvas_dot_size"
        | "md_bullet"
        | "md_code_padding_x"
        | "md_code_padding_y"
        | "md_gap"
        | "md_gap_after_heading"
        | "md_gap_before_heading"
        | "md_gutter"
        | "md_heading_line"
        | "md_heading_scale_1"
        | "md_heading_scale_2"
        | "md_heading_scale_3"
        | "md_heading_scale_4"
        | "md_heading_scale_5"
        | "md_heading_scale_6"
        | "md_inline_code_scale"
        | "md_item_gap"
        | "md_line"
        | "md_measure"
        | "md_quote_indent"
        | "md_quote_rule"
        | "mono_size"
        | "line_height" => vec!["text", "layout"],
        "bevels"
        | "panel_button_travel"
        | "field_caret_width"
        | "widget_stroke"
        | "selection"
        | "canvas_dots"
        | "primary_hover_alpha"
        | "primary_press_alpha"
        | "tool_bar_rule"
        | "close_pressed_alpha"
        | "combo_chevron_alpha"
        | "disabled_alpha"
        | "field_focus_role"
        | "pair_active_mix"
        | "pair_hover_mix"
        | "popup_shadow_alpha"
        | "scroll_handle_alpha_active"
        | "scroll_handle_alpha_hot"
        | "scroll_handle_alpha_rest"
        | "scroll_track_alpha_active"
        | "scroll_track_alpha_hot"
        | "scroll_track_alpha_rest"
        | "slider_knob_pro_fill"
        | "slider_knob_pro_ring"
        | "slider_knob_studio_fill"
        | "slider_shadow"
        | "tabs_chevron_hover_alpha"
        | "tabs_pro_hover_alpha"
        | "tabs_studio_hover_alpha"
        | "toggle_mark"
        | "weak_alpha" => vec!["paint"],
        "scroll_bars"
        | "toggle"
        | "switch"
        | "knob"
        | "push_shape"
        | "secondary_button"
        | "menu_highlight_radius"
        | "control_radius"
        | "radius_sm"
        | "radius"
        | "radius_lg"
        | "slider_halo_radius"
        | "slider_track_radius"
        | "settings_colour_chip_radius"
        | "settings_preview_sample_radius"
        | "settings_round_preview_radius"
        | "settings_soft_preview_radius"
        | "toggle_box_radius" => vec!["layout", "paint"],
        "slider_fill"
        | "dock_width"
        | "tool_bar"
        | "tool_margin"
        | "rail"
        | "rail_button"
        | "title_bar_height"
        | "mark"
        | "menu_title_height"
        | "menu_row_padding_y"
        | "menu_min_width"
        | "bars_rail_rule"
        | "button_icon_share"
        | "button_pro_outline"
        | "button_push_padding"
        | "canvas_bar"
        | "canvas_dot_pitch"
        | "canvas_thumb_inset"
        | "canvas_thumb_min"
        | "caption_glyph"
        | "caption_width"
        | "checkbox_box"
        | "combo_chevron_half"
        | "combo_chevron_height"
        | "combo_chevron_stroke"
        | "combo_list_height"
        | "combo_width"
        | "dialog_button_min"
        | "dialog_centre_drop"
        | "dialog_max_width"
        | "dialog_min_width"
        | "dialog_resize_max_share"
        | "divider_height"
        | "divider_slot"
        | "focus_offset"
        | "focus_ring"
        | "hairline_width"
        | "icon_width"
        | "mark_gap"
        | "menu_search_width"
        | "menu_separator_height"
        | "menu_title_padding_y"
        | "panel_drag_band"
        | "panel_drop_line"
        | "panel_ellipsis"
        | "panel_pill_min"
        | "popup_shadow_blur"
        | "popup_shadow_offset_x"
        | "popup_shadow_offset_y"
        | "popup_shadow_spread"
        | "scroll_allocated"
        | "scroll_handle_min"
        | "scroll_margin"
        | "scroll_outer_margin"
        | "scroll_width"
        | "scroll_width_hot"
        | "search_lead"
        | "settings_item_height"
        | "settings_label_room"
        | "settings_alert_icon"
        | "settings_append_button_slot"
        | "settings_card_row_gap"
        | "settings_card_row_height"
        | "settings_child_height"
        | "settings_child_icon_inset"
        | "settings_child_icon_size"
        | "settings_child_title_inset"
        | "settings_child_trailing_inset"
        | "settings_colour_chip_padding"
        | "settings_colour_width"
        | "settings_condensed_width"
        | "settings_control_width"
        | "settings_drawer_width"
        | "settings_form_label_width"
        | "settings_hex_width"
        | "settings_image_sample_height"
        | "settings_image_sample_left"
        | "settings_image_sample_top"
        | "settings_image_sample_width"
        | "settings_image_window_height"
        | "settings_image_window_top"
        | "settings_label_min_width"
        | "settings_number_width"
        | "settings_order_menu_width"
        | "settings_page_action_reserve"
        | "settings_page_heading_height"
        | "settings_page_width"
        | "settings_picker_height"
        | "settings_preview_caption_height"
        | "settings_preview_height"
        | "settings_preview_inset"
        | "settings_preview_sample_height"
        | "settings_preview_sample_inset"
        | "settings_preview_sample_width"
        | "settings_preview_top"
        | "settings_preview_width"
        | "settings_preview_window_height"
        | "settings_records_width"
        | "settings_scheme_chip_size"
        | "settings_scheme_label_inset"
        | "settings_scheme_width_padding"
        | "settings_section_heading_height"
        | "settings_sidebar_width"
        | "settings_slider_slot_width"
        | "settings_slider_width"
        | "settings_swatch_check_inset"
        | "settings_swatch_size"
        | "settings_table_gap_x"
        | "settings_text_width"
        | "settings_toggle_width"
        | "slider_gradient_track"
        | "slider_halo_width"
        | "slider_knob_classic_h"
        | "slider_knob_classic_w"
        | "slider_knob_pro"
        | "slider_knob_studio"
        | "slider_min_width"
        | "slider_plain_track"
        | "slider_width"
        | "space_lg"
        | "space_md"
        | "field_clear_height"
        | "field_clear_icon"
        | "tooltip_min_height"
        | "tooltip_preview_width"
        | "tooltip_preview_height"
        | "tooltip_shadow_margin"
        | "tooltip_menu_side_room"
        | "notification_summary_height"
        | "calendar_column_min"
        | "calendar_week_height"
        | "icon_tiny"
        | "icon_minor"
        | "space_mid"
        | "space_wide"
        | "space_snug"
        | "space_roomy"
        | "icon_small"
        | "icon_medium"
        | "icon_large"
        | "row"
        | "row_tall"
        | "row_double"
        | "control"
        | "control_small"
        | "pane_header"
        | "pane_footer"
        | "pane_inset"
        | "space_sm"
        | "space_xl"
        | "space_xs"
        | "submenu_gap"
        | "switch_track_h"
        | "switch_track_w"
        | "tabs_chevron"
        | "tabs_chevron_inset_x"
        | "tabs_chevron_inset_y"
        | "tabs_chevron_menu_width"
        | "tabs_drop_outline"
        | "tabs_marker"
        | "tabs_marker_gap"
        | "tabs_pro_close"
        | "tabs_pro_close_from_right"
        | "tabs_pro_min"
        | "tabs_pro_pad"
        | "tabs_progress"
        | "tabs_studio_close"
        | "tabs_studio_close_from_right"
        | "tabs_studio_pad"
        | "title_combo_max_width"
        | "title_combo_min_width"
        | "title_link_room"
        | "title_min_room"
        | "toggle_knob"
        | "toggle_knob_inset"
        | "toggle_outline"
        | "toggle_tick"
        | "tooltip_width"
        | "value_unit_reserve"
        | "value_width"
        | "window_shadow_blur"
        | "window_shadow_offset_x"
        | "window_shadow_offset_y"
        | "window_shadow_spread" => vec!["layout"],
        "animation_time" | "menu_scroll_speed" | "tooltip_delay" | "tooltip_grace" => {
            vec!["motion"]
        }
        "double_click_time"
        | "fine_scrub_rate"
        | "resize_corner"
        | "resize_edge"
        | "scrub_rate"
        | "slider_big_step"
        | "slider_double_click"
        | "slider_double_click_distance"
        | "slider_key_step_share"
        | "slider_long_press" => vec!["input"],
        "fine_span" => vec!["input", "text", "layout"],
        "hot_distance" => vec!["input", "paint"],
        "icon_mask" => vec!["paint", "resources"],
        "dark_luminance" => vec!["paint"],
        "square_radius" => vec!["layout", "paint"],
        "bar_padding_y" => vec!["layout"],
        "radius_0" | "radius_xs" | "radius_s" | "radius_m" | "radius_l" | "radius_xl"
        | "radius_pill" => vec!["layout", "paint"],
        "spacing_none"
        | "spacing_xxxs"
        | "spacing_xxs"
        | "spacing_xs"
        | "spacing_s"
        | "spacing_m"
        | "spacing_l"
        | "spacing_xl"
        | "spacing_xxl"
        | "spacing_xxxl"
        | "header_padding_top"
        | "header_padding_right"
        | "header_padding_bottom"
        | "header_padding_left" => vec!["layout"],
        _ => panic!("style token has no audited domains: {name}"),
    };
    let group = if name.starts_with("field_") || name.starts_with("value_") {
        "fields"
    } else if name.starts_with("scroll_") || name.starts_with("canvas_") {
        "scroll"
    } else if name.starts_with("md_") {
        "markdown"
    } else {
        "style"
    };
    Tunable {
        name: format!("style.{name}"),
        kind,
        range,
        since: "0.9.0",
        aliases: if name == "control_radius" {
            vec!["style.fieldradius".into()]
        } else {
            Vec::new()
        },
        retired: None,
        domains,
        group: group.into(),
        order: 0,
        label: format!("tune-{}", name.replace('_', "-")),
    }
}

pub fn tunables() -> &'static [Tunable] {
    static ENTRIES: std::sync::OnceLock<Vec<Tunable>> = std::sync::OnceLock::new();
    ENTRIES.get_or_init(|| {
        let mut entries = crate::family::style::declarations();
        entries.extend(crate::family::chrome::ROLES.iter().map(|role| Tunable {
            name: format!("chrome.{role}"),
            kind: "colour",
            range: None,
            since: "0.9.0",
            aliases: Vec::new(),
            retired: None,
            domains: vec!["paint"],
            group: "colours".into(),
            order: 0,
            label: format!("tune-{}", role.replace('_', "-")),
        }));
        for (order, entry) in entries.iter_mut().enumerate() {
            entry.order = order;
        }
        entries
    })
}
