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

// Fourth ruling: the only normal-contrast selected-ink changes.
fn selected_ink_exception(
    scheme: design::Scheme,
    mode: design::Mode,
) -> Option<([u8; 4], [u8; 4])> {
    use design::{Mode::*, Scheme::*};
    let (old, new) = match (scheme, mode) {
        (Ocean, Light) => (0x006f87, 0x00657b),
        (Ocean, Dark) => (0x3dbfe2, 0x4ec4e4),
        (Crimson, Light) => (0xa10a69, 0x960c62),
        (Forest, Light) => (0x1d7339, 0x1a6a34),
        (Forest, Dark) => (0x63b376, 0x81c290),
        (Sunset, Dark) => (0xee8266, 0xf29982),
        _ => return None,
    };
    let bytes = |rgb: u32| [(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, 255];
    Some((bytes(old), bytes(new)))
}
