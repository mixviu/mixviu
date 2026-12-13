// SPDX-License-Identifier: MIT OR Apache-2.0
//! Egui-free theme values shared by the compositor and UI adapters.
pub mod fonts;
pub mod session_context;
pub mod theme;
pub mod ui_scale;
pub use theme::*;
pub mod strings {
    pub use action::Strings;
}
pub mod icons {
    pub const DEFAULT_STROKE: f32 = 1.5;

    /// Session choice, then design metric, then the shipped baseline.
    pub fn stroke_width(theme: &crate::Theme) -> f32 {
        theme.overlay().stroke.unwrap_or_else(|| {
            theme
                .dictionary()
                .metrics
                .get("icon.stroke_width")
                .filter(|metric| {
                    metric.kind == design::ResolvedMetricKind::Px && metric.value > 0.0
                })
                .map_or(DEFAULT_STROKE, |metric| metric.value as f32)
        })
    }
}

pub mod region;

#[cfg(test)]
mod icon_tests {
    use super::*;

    #[test]
    fn settings_icon_stroke_and_font_weight_drive_independent_outputs() {
        let mut appearance = settings::model::Appearance::default();
        appearance.icon_stroke = Some(1.5);
        appearance.font_weight = Some(400);
        let resolve = |a: &settings::model::Appearance| {
            let theme = Theme::embedded()
                .with_overlay(Overlay::from_appearance(a))
                .unwrap();
            (icons::stroke_width(&theme), fonts::weights(&theme))
        };
        let baseline = resolve(&appearance);
        appearance.icon_stroke = Some(2.5);
        let heavier_icon = resolve(&appearance);
        assert_eq!(heavier_icon.0, 2.5);
        assert_eq!(heavier_icon.1, baseline.1);
        appearance.font_weight = Some(600);
        let heavier_text = resolve(&appearance);
        assert_eq!(heavier_text.0, heavier_icon.0);
        assert_eq!(heavier_text.1.0, 600);
        assert_ne!(heavier_text.1, heavier_icon.1);
    }
}
