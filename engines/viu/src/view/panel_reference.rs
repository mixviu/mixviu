// SPDX-License-Identifier: MIT OR Apache-2.0
//! Frozen #483 reference used only by the strength-none identity test.
use super::*;
pub(super) fn contrast(a: Color32, b: Color32) -> f32 {
    let luminance = |c: Color32| {
        let c = egui::Rgba::from(c);
        0.2126 * c.r() + 0.7152 * c.g() + 0.0722 * c.b()
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

// Search tint first, then the smallest accent-to-ink adjustment at that tint.
// A 0.1% tint grid avoids skipping the first quantised visible fill. In
// particular, a faint accent must not get stuck at the old 20% fallback.
fn selection_tint(
    background: Color32,
    foreground: Color32,
    hover: Color32,
    accent: Color32,
    light: bool,
) -> (Color32, f32, u32) {
    for step in if light { 200 } else { 350 }..=1000 {
        let tint = step as f32 / 1000.0;
        for adjustment in 0..=100 {
            let candidate = accent.lerp_to_gamma(foreground, adjustment as f32 / 100.0);
            let fill = background.lerp_to_gamma(candidate, tint);
            if contrast(background, fill) >= 1.2
                && contrast(background, fill) > contrast(background, hover)
                && contrast(hover, fill) >= 1.1
            {
                return (candidate, tint, adjustment);
            }
        }
    }
    unreachable!("opaque panel ink clears selection floors against its hover")
}

// Semantic scene colours resolve at paint time, so a session update also
// recolours cached task/tray rows without a behaviour restart or model rebuild.
pub(super) fn legacy_colour(theme: &toolkit::Theme, role: &str) -> Option<Color32> {
    if !role.starts_with("panel.") {
        return hex(role);
    }
    // Settings scheme previews resolve the named scheme in the current mode.
    if let Some(name) = role.strip_prefix("panel.accent.") {
        let scheme = design::Scheme::ALL.into_iter().find(|s| s.name() == name)?;
        let preview = toolkit::Theme::for_context(design::DesignContext {
            scheme,
            mode: theme.mode(),
            ..Default::default()
        });
        return Some(colour(
            crate::appearance::page(&preview, false).primary.surface,
        ));
    }
    // The same surface app pages use (`page(theme, false)`: base is the
    // secondary pair), so every piece of furniture and every app agree:
    // dark grey in dark mode, light grey (never white) in light mode.
    let palette = crate::appearance::page(theme, false);
    let background = colour(palette.base.surface);
    // Use the resolved scheme/user accent; the primary pair can be neutral.
    let accent = theme.accent().map_or(colour(palette.primary.surface), |c| {
        let [r, g, b, _] = c.to_srgba8();
        Color32::from_rgb(r, g, b)
    });
    let readable = |surface, foreground| {
        if contrast(surface, foreground) >= 4.5 {
            foreground
        } else if contrast(surface, Color32::BLACK) >= contrast(surface, Color32::WHITE) {
            Color32::BLACK
        } else {
            Color32::WHITE
        }
    };
    let foreground = readable(background, colour(palette.base.foreground));
    // Keep main’s stronger hover baseline, with the selection visibility floor.
    let hover_strength = 0.16;
    let hover = (0..=100)
        .map(|i| background.lerp_to_gamma(foreground, hover_strength + i as f32 / 1000.0))
        .find(|fill| contrast(background, *fill) >= 1.25)
        .unwrap_or_else(|| background.lerp_to_gamma(foreground, hover_strength));
    let (selection_accent, tint, _) = selection_tint(
        background,
        foreground,
        hover,
        accent,
        theme.mode() == design::Mode::Light,
    );
    let selected = background.lerp_to_gamma(selection_accent, tint);
    let selected_hover = background.lerp_to_gamma(selection_accent, (tint + 0.04).min(1.0));
    // Near the accent endpoint, byte rounding can erase the hover step.
    let selected_hover = (0..=100)
        .map(|i| selected_hover.lerp_to_gamma(foreground, i as f32 / 100.0))
        .find(|fill| contrast(background, *fill) > contrast(background, selected))
        .unwrap_or(foreground);
    let raised = background.lerp_to_gamma(foreground, 0.06);
    let accent_soft = background.lerp_to_gamma(accent, 0.12);
    // Status ink keeps the dictionary hue, moving towards panel ink only
    // as far as needed to remain readable on every furniture surface.
    let status = |name: &str, fallback: Color32| {
        let source = if name == "accent" {
            None // The resolved accent supplies accent ink, as well as selection.
        } else if name == "success" {
            theme
                .dictionary()
                .colours
                .primitives
                .get("status.success")
                .copied()
        } else {
            theme.dictionary().chrome.as_ref().and_then(|c| c.get(name))
        };
        let source = source.map_or(fallback, linear);
        (0..=100)
            .map(|i| source.lerp_to_gamma(foreground, i as f32 / 100.0))
            .find(|ink| {
                [background, raised, hover, accent_soft]
                    .into_iter()
                    .all(|surface| contrast(surface, *ink) >= 4.5)
            })
            .unwrap_or(foreground)
    };
    match role {
        "panel.background" => Some(background),
        "panel.raised" => Some(raised),
        "panel.border" => Some(colour(palette.border)),
        "panel.accent" => Some(status("accent", accent)),
        "panel.accent-soft" => Some(accent_soft),
        "panel.warning" => Some(status("warning", foreground)),
        "panel.danger" => Some(status("danger", colour(palette.destructive.surface))),
        "panel.success" => Some(status("success", foreground)),
        "panel.hover" => Some(hover),
        "panel.foreground" => Some(foreground),
        // As faint as stays readable on both the panel and its hover.
        "panel.muted" => Some(
            [0.25, 0.2, 0.15, 0.1, 0.05]
                .into_iter()
                .map(|t| foreground.lerp_to_gamma(background, t))
                .find(|m| {
                    [background, raised, hover, accent_soft]
                        .into_iter()
                        .all(|surface| contrast(surface, *m) >= 4.5)
                })
                .unwrap_or(foreground),
        ),
        "panel.selected" => Some(selected),
        "panel.selected-hover" => Some(selected_hover),
        "panel.selected-foreground" => Some(
            (0..=100)
                .map(|i| accent.lerp_to_gamma(foreground, i as f32 / 100.0))
                .find(|ink| {
                    [selected, selected_hover]
                        .into_iter()
                        .all(|surface| contrast(surface, *ink) >= 4.5)
                })
                .unwrap_or(foreground),
        ),
        _ => None,
    }
}
