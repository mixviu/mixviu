// SPDX-License-Identifier: MIT OR Apache-2.0
//! The v1 appearance migration. Sources are opaque, immutable inputs.
use super::Values;
use serde_json::Value;

pub const LEGACY_SCHEMES: &[&str] = &[
    "adwaita", "breeze", "pro", "studio", "classic", "mix", "mixos",
];
pub const REMOVED: &[&str] = &[
    "appearance.style",
    "appearance.accent",
    "appearance.accent_palette",
    "appearance.window_bg",
    "appearance.container_bg",
    "appearance.control_tint",
    "appearance.text_tint",
    "appearance.frosted.thickness",
    "appearance.frosted.opacity",
    "appearance.frosted.panel",
    "appearance.frosted.applets",
    "appearance.frosted.system",
    "appearance.frosted.windows",
];

pub fn scheme(name: &str) -> &str {
    if LEGACY_SCHEMES.contains(&name) {
        "mono"
    } else {
        name
    }
}

/// Preserve an explicit radius choice; older profiles derived it from style.
pub fn migrate(values: &mut Values) {
    if !values.contains_key("appearance.roundness") {
        let roundness = match values.get("appearance.style").and_then(Value::as_str) {
            Some("classic" | "plain") => Some("square"),
            Some("breeze" | "pro") => Some("slightly_round"),
            Some("studio" | "adwaita") => Some("round"),
            _ => None,
        };
        if let Some(roundness) = roundness {
            values.insert("appearance.roundness".into(), roundness.into());
        }
    }
    for (key, value) in values.iter_mut() {
        if (key == "appearance.scheme"
            || (key.starts_with("apps.")
                && key.ends_with(".scheme")
                && key.split('.').count() == 3))
            && let Some(name) = value.as_str()
        {
            *value = scheme(name).into();
        }
    }
    for key in REMOVED {
        values.remove(*key);
    }
    values.insert("appearance.form".into(), "mixviu".into());
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_roundness_precedes_style_removal_and_is_idempotent() {
        for (style, expected) in [
            ("classic", "square"),
            ("plain", "square"),
            ("breeze", "slightly_round"),
            ("pro", "slightly_round"),
            ("studio", "round"),
            ("adwaita", "round"),
        ] {
            for stored in [None, Some("slightly_round")] {
                let mut values = Values::from([("appearance.style".into(), style.into())]);
                if let Some(stored) = stored {
                    values.insert("appearance.roundness".into(), stored.into());
                }
                migrate(&mut values);
                assert_eq!(values["appearance.roundness"], stored.unwrap_or(expected));
                assert!(!values.contains_key("appearance.style"));
                let once = values.clone();
                migrate(&mut values);
                assert_eq!(values, once);
            }
        }
    }

    #[test]
    fn every_table_row_and_source_bytes_survive_a_second_run() {
        for name in super::super::appearance::SCHEMES
            .iter()
            .chain(LEGACY_SCHEMES)
        {
            let mut values = Values::from([
                ("appearance.scheme".into(), json!(name)),
                ("apps.example.scheme".into(), json!(name)),
                (
                    "appearance.source".into(),
                    json!("# opaque\n\t source bytes \n"),
                ),
                ("appearance.mode".into(), json!("light")),
                ("appearance.density".into(), json!("compact")),
                ("appearance.roundness".into(), json!("square")),
                ("appearance.contrast".into(), json!("high")),
                ("appearance.font_family".into(), json!("Example Sans")),
                ("appearance.mono_family".into(), json!("Example Mono")),
                ("appearance.font_weight".into(), json!(300)),
                ("appearance.font_size".into(), json!(16.0)),
                ("appearance.icon_stroke".into(), json!(1.75)),
                ("appearance.mono_size".into(), json!(18.0)),
                ("accessibility.text_scale".into(), json!(1.25)),
                ("appearance.icon_theme".into(), json!("example")),
                ("appearance.export_toolkits".into(), json!(false)),
                ("appearance.export_desktop".into(), json!(false)),
            ]);
            for key in REMOVED {
                values.insert((*key).into(), json!("legacy"));
            }
            let before = values.clone();
            migrate(&mut values);
            assert_eq!(values["appearance.scheme"], scheme(name));
            assert_eq!(values["apps.example.scheme"], scheme(name));
            assert_eq!(values["appearance.form"], "mixviu");
            for key in REMOVED {
                assert!(!values.contains_key(*key), "{key}");
            }
            for (key, value) in &before {
                if !REMOVED.contains(&key.as_str())
                    && key != "appearance.scheme"
                    && key != "apps.example.scheme"
                {
                    assert_eq!(values.get(key), Some(value), "{key}");
                }
            }
            let once = values.clone();
            migrate(&mut values);
            assert_eq!(values, once);
        }
    }

    #[test]
    fn accent_auto_swatch_and_hex_are_all_retired_once() {
        for accent in ["auto", "green", "#ff00ff"] {
            let mut values = Values::from([("appearance.accent".into(), json!(accent))]);
            migrate(&mut values);
            assert!(!values.contains_key("appearance.accent"));
            let once = values.clone();
            migrate(&mut values);
            assert_eq!(values, once);
        }
    }
}
