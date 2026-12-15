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

type Colours = std::collections::BTreeMap<String, [u8; 4]>;

// S7 round 3: warning/danger must pass on surface AND hover. These twelve
// normal-contrast dark values are the only status-ink look changes.
fn status_ink_exception(
    scheme: design::Scheme,
    mode: design::Mode,
    name: &str,
) -> Option<([u8; 4], [u8; 4])> {
    use design::{Mode::*, Scheme::*};
    if mode != Dark {
        return None;
    }
    let warning = matches!(name, "warning" | "palette.warning" | "panel.warning");
    let danger = matches!(
        name,
        "error" | "palette.danger" | "palette.caption_close" | "panel.danger"
    );
    if !warning && !danger {
        return None;
    }
    let (old, new) = match (scheme, warning) {
        (Ocean, true) => (0xffa37d, 0xf4c0ab),
        (Ocean, false) => (0xffa09a, 0xf4bebc),
        (Crimson, true) => (0xffa37d, 0xfeb79b),
        (Crimson, false) => (0xffa09a, 0xfeb5b1),
        (Stone, true) => (0xffa37d, 0xfbbb9f),
        (Stone, false) => (0xffa09a, 0xfbb9b4),
        (Forest, true) => (0xffa37d, 0xf6c0a4),
        (Forest, false) => (0xffa09a, 0xf6bfb7),
        (Sunset, true) => (0xffa37d, 0xffb799),
        (Sunset, false) => (0xffa09a, 0xffb5ae),
        (Mono, true) => (0xffa37d, 0xf9bea6),
        (Mono, false) => (0xffa09a, 0xf9bcb8),
        _ => return None,
    };
    let bytes = |rgb: u32| [(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, 255];
    Some((bytes(old), bytes(new)))
}

fn house_colours(consumer: &str, scheme: design::Scheme, mode: design::Mode) -> Colours {
    let snapshots: std::collections::BTreeMap<String, Colours> =
        serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../toolkit/src/s7_house_colours.json"
        )))
        .unwrap();
    snapshots[&format!("{consumer}/{}/{}", scheme.name(), mode.name())].clone()
}

// Fifth ruling: the seven primary-button text exceptions, all towards the
// existing on.accent endpoint. Caption-close text remains byte-exact.
fn primary_text_exception(
    scheme: design::Scheme,
    mode: design::Mode,
) -> Option<([u8; 4], [u8; 4])> {
    use design::{Mode::*, Scheme::*};
    let (old, new) = match (scheme, mode) {
        (Ocean, Dark) => (0x000101, 0x000000),
        (Crimson, Light) => (0xfff6f5, 0xffffff),
        (Crimson, Dark) => (0x0e0504, 0x000000),
        (Stone, Light) => (0xfdefe5, 0xffffff),
        (Stone, Dark) => (0x050302, 0x000000),
        (Mono, Light) => (0xf1f1f1, 0xffffff),
        (Mono, Dark) => (0x0b0b0b, 0x000000),
        _ => return None,
    };
    let bytes = |rgb: u32| [(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, 255];
    Some((bytes(old), bytes(new)))
}

fn assert_house_colours(
    consumer: &str,
    scheme: design::Scheme,
    mode: design::Mode,
    after: Colours,
) {
    let before = house_colours(consumer, scheme, mode);
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        after.keys().collect::<Vec<_>>(),
        "{consumer}/{scheme:?}/{mode:?}: emitted colour vocabulary"
    );
    compare_house_colours(consumer, scheme, mode, &before, &after);
}

fn compare_house_colours(
    consumer: &str,
    scheme: design::Scheme,
    mode: design::Mode,
    before: &Colours,
    after: &Colours,
) {
    // The S7 specimen stays frozen. Check the fitted day-2 outputs exactly,
    // then use their recorded predecessors for the existing S7 assertions.
    let fitted: std::collections::BTreeMap<
        String,
        std::collections::BTreeMap<String, [[u8; 4]; 2]>,
    > = serde_json::from_str(include_str!("day2_house_changes.json")).unwrap();
    let mut after = after.clone();
    if let Some(changes) = fitted.get(&format!("{consumer}/{}/{}", scheme.name(), mode.name())) {
        for (name, [old, new]) in changes {
            if let Some(actual) = after.get_mut(name) {
                assert_eq!(actual, new, "{consumer}/{scheme:?}/{mode:?}/{name} fitted");
                *actual = *old;
            }
        }
    }
    let mut differences = Vec::new();
    // Mark approved the shared post-walk muted-ink repair on 2026-12-13.
    let repaired: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../design/tests/fixtures/contrast-repair-approved.json"
    )))
    .unwrap();
    for (name, new) in &after {
        let mut old = before[name];
        if name == "palette.text_dim"
            && let Some(change) =
                repaired[format!("{}/{}", scheme.name(), mode.name())].get("/flat/text_dim")
        {
            assert_eq!(
                old,
                design::Colour8::from_hex(change[0].as_str().unwrap())
                    .unwrap()
                    .0
            );
            assert_eq!(
                *new,
                design::Colour8::from_hex(change[1].as_str().unwrap())
                    .unwrap()
                    .0
            );
            continue;
        }
        if let Some((expected_old, expected_new)) = status_ink_exception(scheme, mode, name) {
            assert_eq!(old, expected_old, "{scheme:?}/{mode:?} {name} old");
            assert_eq!(*new, expected_new, "{scheme:?}/{mode:?} {name} new");
            continue;
        }
        // The old inventory captured row_selected after drawing, but accent_soft
        // still as a wash. Compare both at the renderer's drawn quantisation.
        if name == "palette.accent_soft" {
            let bg = egui::Color32::from_rgba_premultiplied(
                before["palette.surface.background"][0],
                before["palette.surface.background"][1],
                before["palette.surface.background"][2],
                255,
            );
            old = bg
                .blend(egui::Color32::from_rgba_premultiplied(
                    old[0], old[1], old[2], old[3],
                ))
                .to_array();
        }
        if matches!(
            name.as_str(),
            "selected" | "palette.row_selected" | "palette.accent_soft"
        ) {
            assert!(
                old.into_iter().zip(*new).all(|(a, b)| a.abs_diff(b) <= 1),
                "{scheme:?}/{mode:?} {name}: {old:?} -> {new:?}"
            );
            continue;
        }
        if matches!(name.as_str(), "selected.ink" | "palette.accent_text")
            && let Some((expected_old, expected_new)) = selected_ink_exception(scheme, mode)
        {
            assert_eq!(old, expected_old);
            assert_eq!(*new, expected_new);
            continue;
        }
        if name == "palette.primary_text"
            && let Some((expected_old, expected_new)) = primary_text_exception(scheme, mode)
        {
            assert_eq!(old, expected_old);
            assert_eq!(*new, expected_new);
            // Eighth named look exception: the hub accepted Stone light's
            // larger blue-channel move after measuring the exact bytes.
            if scheme == design::Scheme::Stone && mode == design::Mode::Light {
                assert_eq!(old, [253, 239, 229, 255]);
                assert_eq!(*new, [255, 255, 255, 255]);
                let deltas = std::array::from_fn::<_, 4, _>(|i| old[i].abs_diff(new[i]));
                assert_eq!(deltas, [2, 16, 26, 0]);
            } else {
                assert!(
                    old.into_iter().zip(*new).all(|(a, b)| a.abs_diff(b) <= 16),
                    "{scheme:?}/{mode:?} {name}: {old:?} -> {new:?} exceeds the fifth ruling's 16/255 channel limit"
                );
            }
            let c = design::roles::from_bytes;
            let fill = c(before["palette.primary_bg"]);
            let light = |ink| {
                design::roles::ratio(c(ink), design::LinearRgba::BLACK)
                    > design::roles::ratio(fill, design::LinearRgba::BLACK)
            };
            assert_eq!(light(old), light(*new), "primary ink polarity");
            assert!(design::roles::ratio(c(*new), fill) >= design::roles::ratio(c(old), fill));
            continue;
        }
        // #614's two named muted hierarchy clamps.
        if name == "palette.text_dim" && mode == design::Mode::Light {
            let clamp = match scheme {
                design::Scheme::Crimson => Some(([43, 19, 18, 255], [50, 26, 24, 255])),
                design::Scheme::Sunset => Some(([46, 13, 0, 255], [77, 30, 4, 255])),
                _ => None,
            };
            if let Some((expected_old, expected_new)) = clamp {
                assert_eq!(old, expected_old);
                assert_eq!(*new, expected_new);
                continue;
            }
        }
        if old != *new {
            differences.push(format!("{scheme:?}/{mode:?} {name}: {old:?} -> {new:?}"));
        }
    }
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}
