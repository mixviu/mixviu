// SPDX-License-Identifier: MIT OR Apache-2.0
// Complete colour inventory, including inherited egui colours.
fn visual_colours(v: &egui::Visuals) -> std::collections::BTreeMap<String, [u8; 4]> {
    let mut values = std::collections::BTreeMap::new();
    for (name, colour) in [
        ("panel_fill", v.panel_fill),
        ("window_fill", v.window_fill),
        ("window_stroke", v.window_stroke.color),
        ("extreme_bg_color", v.extreme_bg_color),
        ("faint_bg_color", v.faint_bg_color),
        ("code_bg_color", v.code_bg_color),
        ("text", v.text_color()),
        ("weak_text", v.weak_text_color()),
        ("hyperlink", v.hyperlink_color),
        ("warning", v.warn_fg_color),
        ("error", v.error_fg_color),
        ("window_shadow", v.window_shadow.color),
        ("popup_shadow", v.popup_shadow.color),
        // Compare the drawn wash; selected permits one LSB per channel.
        ("selected", v.panel_fill.blend(v.selection.bg_fill)),
        ("selected.ink", v.selection.stroke.color),
    ] {
        values.insert(name.to_owned(), colour.to_array());
    }
    for (name, colour) in [
        ("override_text_color", v.override_text_color),
        ("weak_text_color", v.weak_text_color),
        ("text_edit_bg_color", v.text_edit_bg_color),
    ] {
        if let Some(colour) = colour {
            values.insert(name.to_owned(), colour.to_array());
        }
    }
    for (name, widget) in [
        ("noninteractive", v.widgets.noninteractive),
        ("inactive", v.widgets.inactive),
        ("hovered", v.widgets.hovered),
        ("active", v.widgets.active),
        ("open", v.widgets.open),
    ] {
        for (slot, colour) in [
            ("bg_fill", widget.bg_fill),
            ("weak_bg_fill", widget.weak_bg_fill),
            ("bg_stroke", widget.bg_stroke.color),
            ("fg_stroke", widget.fg_stroke.color),
        ] {
            values.insert(format!("{name}.{slot}"), colour.to_array());
        }
    }
    values
}
