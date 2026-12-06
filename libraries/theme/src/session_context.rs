// SPDX-License-Identifier: MIT OR Apache-2.0
//! Session colour choices shared by toolkit and compositor compilation.
use design::{AccentChoice, Colour8, DesignContext, Tints};
use settings::view::{Accent, Appearance};

/// Apply the session accent and derived-scheme tints to resolved axes.
/// Authored schemes have no tint slots; invalid choices refuse the context.
pub fn colours(mut context: DesignContext, appearance: &Appearance) -> Option<DesignContext> {
    context.accent = match &appearance.accent {
        Accent::Auto => AccentChoice::Auto,
        Accent::Swatch(text) | Accent::Colour(text) => AccentChoice::from_name(text)?,
    };
    let tint = |value: &Option<String>| match value {
        None => Some(None),
        Some(hex) => Colour8::from_hex(hex).map(Some),
    };
    context.tints = if context.scheme.is_derived() {
        Tints {
            window_bg: tint(&appearance.window_bg)?,
            container_bg: tint(&appearance.container_bg)?,
            text_tint: tint(&appearance.text_tint)?,
            control_tint: tint(&appearance.control_tint)?,
        }
    } else {
        Tints::default()
    };
    Some(context)
}
