// SPDX-License-Identifier: MIT OR Apache-2.0
//! Desktop text accessibility and spacing, applied after design resolution.
use design::ResolvedStyle;
pub use settings::model::CommonUi;

/// The named density choices; other stored values remain continuous.
pub const DENSITY_STEPS: [f64; 3] = [0.85, 1.0, 1.2];

/// The named step a stored density is, if any. Another value (set over the
/// Bus or by hand) is no step, so a chooser shows it as custom instead of
/// claiming a step it would overwrite.
pub fn density_step(value: f64) -> Option<usize> {
    DENSITY_STEPS
        .iter()
        .position(|step| (value - step).abs() < 1e-6)
}

pub fn clamped(mut ui: CommonUi) -> CommonUi {
    ui.text_scale = finite(ui.text_scale, 0.5, 3.0);
    ui.density = finite(ui.density, 0.5, 2.0);
    ui
}

fn finite(value: f64, min: f64, max: f64) -> f64 {
    if value.is_nan() {
        1.0
    } else {
        value.clamp(min, max)
    }
}

fn text_tokens(style: &mut ResolvedStyle, scale: f64) {
    for size in [
        &mut style.body_size,
        &mut style.small_size,
        &mut style.heading_size,
        &mut style.button_link_size,
        &mut style.dialog_title_size,
        &mut style.panel_pill_size,
        &mut style.panel_section_size,
        &mut style.push_label_size,
        &mut style.tabs_pro_size,
        &mut style.tabs_studio_name_size,
        &mut style.tabs_studio_meta_size,
        &mut style.title_size,
        &mut style.value_number_size,
        &mut style.value_unit_size,
    ] {
        *size *= scale;
    }
}

/// Interface font size reaches native controls as well as egui text styles.
/// Monospace content keeps its independent size.
pub fn interface_tokens(mut style: ResolvedStyle, scale: f64) -> ResolvedStyle {
    text_tokens(&mut style, scale);
    style
}

pub fn tokens(mut style: ResolvedStyle, ui: &CommonUi) -> ResolvedStyle {
    // Desktop values only: the current summary has no per-app overrides.
    let text = ui.text_scale;
    let density = ui.density;
    text_tokens(&mut style, text);
    style.mono_size *= text;
    design::geometry::scale_lengths(style, density)
}
