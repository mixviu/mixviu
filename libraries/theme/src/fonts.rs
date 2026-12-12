// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use crate::Theme;
use design::TypographyRole;
/// The body weight of the chrome schemes: Inter Regular.
pub const CHROME_WEIGHT: u16 = 400;

/// Static Inter weights available to interface controls and title renderers.
pub use fonts::{INTER_WEIGHTS, inter_face};
pub fn mono_face() -> (&'static str, &'static [u8]) {
    fonts::mono_face(400)
}

/// Body and display weights, with the session override preserving the
/// design's display offset and clamping it to the bundled range.
pub fn weights(theme: &Theme) -> (u16, u16) {
    let typography = theme.typography();
    let mut ui = design::active_typography(Some(typography), TypographyRole::Ui).weight;
    let mut display = design::active_typography(Some(typography), TypographyRole::UiDisplay).weight;
    // The chrome specification fixes its faces (§2.1): Inter Regular, with
    // Medium (window title, push buttons) and SemiBold (headings).
    if theme.style().faces == design::family::style::Faces::Fixed {
        (ui, display) = (CHROME_WEIGHT, CHROME_WEIGHT + 200);
    }
    // The session's weight replaces the body's, even where the chrome fixes
    // its faces; headings keep the design's offset above the body.
    if let Some(weight) = theme.overlay().weight {
        let offset = i32::from(display) - i32::from(ui);
        ui = weight;
        display = (i32::from(weight) + offset).clamp(300, 700) as u16;
    }
    (ui, display)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Body,
    Heading,
    Caption,
    Mono,
    Title,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextStyle {
    pub family: String,
    pub weight: u16,
    pub size: f32,
    pub line_height: Option<f32>,
}

/// Logical sizes: design × interface scale × accessibility text scale.
/// Backends retain their existing family and monospace policies in slice 1.
pub fn resolve(theme: &Theme, role: Role, text_scale: f32) -> TextStyle {
    let design_role = match role {
        Role::Body => TypographyRole::Ui,
        Role::Heading | Role::Title => TypographyRole::UiDisplay,
        Role::Caption => TypographyRole::Small,
        Role::Mono => TypographyRole::Mono,
    };
    let record = design::active_typography(Some(theme.typography()), design_role);
    let (body, heading) = weights(theme);
    let weight = match role {
        Role::Body => body,
        Role::Heading => heading,
        Role::Title if theme.overlay().weight.is_some() => heading,
        _ => record.weight,
    };
    let family = if role == Role::Mono {
        theme.overlay().mono.as_ref()
    } else {
        theme.overlay().family.as_ref()
    }
    .unwrap_or(&record.family)
    .clone();
    let scale = theme.interface_size_scale() * text_scale;
    TextStyle {
        family,
        weight,
        size: record.font_size as f32 * scale,
        line_height: record.line_height.map(|h| h as f32 * scale),
    }
}
