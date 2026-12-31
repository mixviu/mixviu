// SPDX-License-Identifier: MIT OR Apache-2.0
//! Storage contract of registry 13. The renderer has a wider vocabulary
//! and narrower size limits. Neither changes a sealed profile.
use design::{Tunable, TunableRange};
use std::{collections::BTreeMap, sync::OnceLock};

pub(super) fn entry(name: &str) -> Option<&'static Tunable> {
    static TABLE: OnceLock<BTreeMap<String, Tunable>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = BTreeMap::new();
        for name in design::tunables()
            .iter()
            .filter_map(|t| t.name.strip_prefix("style."))
            .chain(design::size_names::ALIASES.iter().map(|&(old, _)| old))
        {
            if let Some(entry) = original(name) {
                table.insert(entry.name.clone(), entry);
            }
        }
        table
    }).get(name)
}

// Names, kinds and ranges from the version 13 style declarations.
// Only the renamed sizes need their domains from a successor.
fn original(name: &str) -> Option<Tunable> {
    let range = match name {
        "animation_time" | "bar_row_gap" | "bars_bar_inset" | "bars_rail_rule" | "body_size"
        | "button_icon_share" | "button_link_icon" | "button_link_size" | "button_padding_x"
        | "button_padding_y" | "button_pro_outline" | "button_push_padding" | "canvas_bar"
        | "canvas_dot_size" | "canvas_thumb_inset" | "canvas_thumb_min" | "caption_gap"
        | "caption_glyph" | "caption_width" | "checkbox_box" | "combo_chevron_half"
        | "combo_chevron_height" | "combo_chevron_stroke" | "combo_list_height" | "combo_width"
        | "dialog_above_buttons" | "dialog_above_rule" | "dialog_below_rule"
        | "dialog_button_gap" | "dialog_button_min" | "dialog_centre_drop" | "dialog_max_width"
        | "dialog_min_width" | "dialog_resize_max_share" | "dialog_title_size"
        | "divider_height" | "divider_slot" | "dock_margin" | "dock_width" | "edge_gap"
        | "field_height" | "fine_span" | "focus_offset" | "focus_ring" | "hairline_width"
        | "header_padding_bottom" | "header_padding_left" | "header_padding_right"
        | "header_padding_top" | "heading_size" | "icon_button" | "icon_width" | "interact"
        | "item_spacing_x" | "item_spacing_y" | "link_gap" | "mark" | "mark_gap" | "md_bullet"
        | "md_code_padding_x" | "md_code_padding_y" | "md_gap" | "md_gap_after_heading"
        | "md_gap_before_heading" | "md_gutter" | "md_heading_line" | "md_heading_scale_1"
        | "md_heading_scale_2" | "md_heading_scale_3" | "md_heading_scale_4"
        | "md_heading_scale_5" | "md_heading_scale_6" | "md_inline_code_scale" | "md_item_gap"
        | "md_line" | "md_measure" | "md_quote_indent" | "md_quote_rule" | "menu_min_width"
        | "menu_row_height" | "menu_row_padding_x" | "menu_row_padding_y" | "menu_search_width"
        | "menu_separator_height" | "menu_title_height" | "menu_title_padding_x"
        | "menu_title_padding_y" | "mono_size" | "options_bar" | "panel_card_after"
        | "panel_drag_band" | "panel_drop_inset_horizontal" | "panel_drop_inset_vertical"
        | "panel_drop_line" | "panel_ellipsis" | "panel_ellipsis_gap" | "panel_header"
        | "panel_header_after" | "panel_pill_gap" | "panel_pill_min" | "panel_pill_pad"
        | "panel_pill_size" | "panel_section_size" | "panel_strip" | "push_height"
        | "push_label_size" | "rail" | "rail_button" | "scroll_allocated" | "scroll_handle_min"
        | "scroll_margin" | "scroll_outer_margin" | "scroll_width" | "scroll_width_hot"
        | "search_icon" | "shortcut_gap" | "slider_big_step" | "slider_double_click"
        | "slider_double_click_distance" | "slider_gradient_track" | "slider_halo_radius"
        | "slider_halo_width" | "slider_height" | "slider_inset" | "slider_key_step_share"
        | "slider_knob_classic_h" | "slider_knob_classic_w" | "slider_knob_pro"
        | "slider_knob_studio" | "slider_long_press" | "slider_min_width"
        | "slider_plain_track" | "slider_row_gap" | "slider_track_radius" | "slider_width"
        | "small_size" | "space_lg" | "space_md" | "space_sm" | "space_xl" | "space_xs"
        | "spacing_l" | "spacing_m" | "spacing_none" | "spacing_s" | "spacing_xl"
        | "spacing_xs" | "spacing_xxl" | "spacing_xxs" | "spacing_xxxl" | "spacing_xxxs"
        | "status_bar" | "submenu_gap" | "switch_track_h" | "switch_track_w" | "tabs_chevron"
        | "tabs_chevron_icon" | "tabs_chevron_inset_x" | "tabs_chevron_inset_y"
        | "tabs_chevron_menu_width" | "tabs_drop_outline" | "tabs_marker" | "tabs_marker_gap"
        | "tabs_pro_close" | "tabs_pro_close_from_right" | "tabs_pro_close_icon"
        | "tabs_pro_min" | "tabs_pro_pad" | "tabs_pro_size" | "tabs_pro_title_left"
        | "tabs_progress" | "tabs_strip" | "tabs_studio_close" | "tabs_studio_close_from_right"
        | "tabs_studio_close_icon" | "tabs_studio_close_radius" | "tabs_studio_gap"
        | "tabs_studio_meta_gap" | "tabs_studio_meta_size" | "tabs_studio_name_left"
        | "tabs_studio_name_size" | "tabs_studio_pad" | "title_bar_height" | "title_bar_margin"
        | "title_combo_max_width" | "title_combo_min_width" | "title_control_spacing"
        | "title_gap" | "title_link_room" | "title_min_room" | "title_size"
        | "toggle_box_radius" | "toggle_knob" | "toggle_knob_inset" | "toggle_label_gap"
        | "toggle_outline" | "toggle_tick" | "tool_bar" | "tool_button" | "tool_margin"
        | "tooltip_delay" | "tooltip_grace" | "tooltip_width" | "value_number_size"
        | "value_unit_gap" | "value_unit_inset" | "value_unit_reserve" | "value_unit_size"
        | "value_width" => Some((0.0, 1000.0, false)),
        "bar_padding_y" | "field_padding_x" | "field_padding_y" | "menu_margin"
        | "panel_card_margin_bottom" | "panel_card_margin_collapsed" | "panel_card_margin_left"
        | "panel_card_margin_right" | "panel_card_margin_top" | "search_lead"
        | "tabs_studio_margin_bottom" | "tabs_studio_margin_left" | "tabs_studio_margin_right"
        | "tabs_studio_margin_top" | "window_margin" => Some((0.0, 127.0, false)),
        "bevels" | "canvas_dots" | "document_tabs" | "faces" | "field_focus_role" | "icon_mask"
        | "knob" | "panel_groups" | "push_shape" | "scroll_bars" | "secondary_button"
        | "selection" | "slider_fill" | "slider_knob_pro_fill" | "slider_knob_pro_ring"
        | "slider_knob_studio_fill" | "slider_shadow" | "switch" | "toggle" | "toggle_mark"
        | "tool_bar_rule" | "widget_stroke" | "widgets" => None,
        "canvas_dot_pitch" => Some((4.0, 1000.0, false)),
        "close_pressed_alpha" | "combo_chevron_alpha" | "dark_luminance" | "disabled_alpha"
        | "pair_active_mix" | "pair_hover_mix" | "popup_shadow_alpha" | "primary_hover_alpha"
        | "primary_press_alpha" | "scroll_handle_alpha_active" | "scroll_handle_alpha_hot"
        | "scroll_handle_alpha_rest" | "scroll_track_alpha_active" | "scroll_track_alpha_hot"
        | "scroll_track_alpha_rest" | "tabs_chevron_hover_alpha" | "tabs_pro_hover_alpha"
        | "tabs_studio_hover_alpha" | "weak_alpha" => Some((0.0, 1.0, false)),
        "double_click_time" => Some((0.1, 1.5, false)),
        "field_focus_width" => Some((0.0, 3.0, false)),
        "field_radius" | "menu_highlight_radius" | "menu_radius" | "radius" | "radius_0"
        | "radius_l" | "radius_lg" | "radius_m" | "radius_pill" | "radius_s" | "radius_sm"
        | "radius_xl" | "radius_xs" | "square_radius" => Some((0.0, 255.0, true)),
        "fine_scrub_rate" => Some((0.001, 0.5, false)),
        "hot_distance" => Some((0.0, 12.0, false)),
        "menu_scroll_speed" => Some((100.0, 3000.0, false)),
        "popup_shadow_blur" | "popup_shadow_spread" | "window_shadow_blur"
        | "window_shadow_spread" => Some((0.0, 255.0, false)),
        "popup_shadow_offset_x" | "popup_shadow_offset_y" | "window_shadow_offset_x"
        | "window_shadow_offset_y" => Some((-128.0, 127.0, false)),
        "resize_corner" => Some((2.0, 32.0, false)),
        "resize_edge" => Some((2.0, 16.0, false)),
        "scrub_rate" => Some((0.05, 5.0, false)),
        _ => return None,
    };
    let key = format!("style.{}", design::size_names::canonical(name));
    let mut entry = design::tunables().iter().find(|t| t.name == key)?.clone();
    entry.name = format!("style.{name}");
    if let Some((min, max, whole)) = range {
        entry.kind = if whole { "radius" } else { "number" };
        entry.range = Some(TunableRange::Number {
            min,
            max,
            step: if whole { 1.0 } else { 0.01 },
        });
    }
    Some(entry)
}

pub(super) fn display_value(key: &str, value: &serde_json::Value) -> Option<serde_json::Value> {
    let name = key.strip_prefix("style.")?;
    let canonical = design::size_names::canonical(name);
    if canonical == name {
        return None;
    }
    let original = entry(key)?;
    super::kind::check_tunable(key, value, original).ok()?;
    let target = super::tunable(&format!("style.{canonical}"))?;
    let TunableRange::Number { min, max, .. } = target.range.as_ref()? else {
        return None;
    };
    let n = value.as_f64()?.clamp(*min, *max);
    Some(if target.kind == "radius" {
        (n.round() as u64).into()
    } else {
        n.into()
    })
}
