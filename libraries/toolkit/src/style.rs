// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Semantic design roles mapped onto egui colours; style tokens own geometry.

use crate::theme::Theme;
use design::LinearRgba;
#[cfg(test)]
use design::TypographyRole;
use egui::{Color32, CornerRadius, FontFamily, FontId, Margin, Style, TextStyle, Visuals};

/// A design colour (linear-light sRGB) as the egui colour it renders as.
pub fn colour(value: LinearRgba) -> Color32 {
    let [r, g, b, a] = value.to_srgba8();
    Color32::from_rgba_unmultiplied(r, g, b, a)
}

/// A design sRGB colour as the egui colour it renders as.
pub fn srgb(value: design::SrgbColour) -> Color32 {
    let [r, g, b, a] = value.to_srgba8();
    Color32::from_rgba_unmultiplied(r, g, b, a)
}

/// Defaults for context-free geometry helpers; widgets pass installed values.
pub(crate) fn default_tokens() -> design::ResolvedStyle {
    static TOKENS: std::sync::OnceLock<design::ResolvedStyle> = std::sync::OnceLock::new();
    *TOKENS.get_or_init(|| Theme::embedded().style())
}

pub fn token_colour(value: design::family::style::StyleColour) -> Color32 {
    let [r, g, b, a] = value.0;
    Color32::from_rgba_unmultiplied(r, g, b, a)
}

#[cfg(all(debug_assertions, feature = "test-work"))]
thread_local! {
    pub static ROLE_RESOLUTIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Resolve semantic colours before any toolkit rendering or tuning.
pub fn roles(theme: &Theme) -> design::roles::Roles {
    #[cfg(all(debug_assertions, feature = "test-work"))]
    ROLE_RESOLUTIONS.update(|n| n + 1);
    let accent = theme.accent().expect("compiled design accent").to_linear();
    // A styled authored source already owns its accent ramp. Its resolved
    // automatic accent is a selection fill, not a replacement ramp seed.
    let override_accent = (theme.dictionary().style.is_none()
        || design::desktop_tint::is_projected(theme.dictionary())
        || theme.context().accent != design::AccentChoice::Auto)
        .then_some(accent);
    design::roles::Roles::resolve_with_override(
        theme.dictionary(),
        theme.mode(),
        theme.contrast(),
        design::scale::DEFAULT_STRENGTH,
        accent,
        override_accent,
    )
    .expect("compiled design roles")
}

/// The egui style for `theme`, using the house chrome grammar.
pub fn style(theme: &Theme) -> Style {
    let mut style = crate::chrome::style(theme);
    let tokens = theme.style();
    style.spacing.scroll = egui_scroll_style(&tokens);
    if theme.overlay().reduced_motion || theme.ui().reduced_motion {
        style.animation_time = 0.0;
        style.scroll_animation = egui::style::ScrollAnimation::none();
        style.visuals.text_cursor.blink = false;
    }
    apply_role_overlay(&mut style.visuals, theme);
    style
}

pub fn readable_on(background: Color32, foreground: Color32) -> Color32 {
    let linear = |c: Color32| {
        let c = egui::Rgba::from(c);
        design::LinearRgba {
            red: c.r().into(),
            green: c.g().into(),
            blue: c.b().into(),
            alpha: 1.0,
        }
    };
    colour(design::surface::readable(
        linear(background),
        linear(foreground),
    ))
}

/// The pair-based style of the table above, for any scheme. The chrome
/// palette of a hue scheme is read back from it, and a chrome scheme falls
/// back on it for any role its design leaves out.
pub fn pair_style(theme: &Theme) -> Style {
    let mut style = Style {
        visuals: pair_visuals(theme),
        ..Style::default()
    };
    let tokens = theme.style();
    let spacing = &mut style.spacing;
    spacing.item_spacing = egui::vec2(tokens.item_spacing_x as f32, tokens.item_spacing_y as f32);
    spacing.button_padding = egui::vec2(
        tokens.button_padding_x as f32,
        tokens.button_padding_y as f32,
    );
    spacing.interact_size = egui::Vec2::splat(tokens.interact as f32);
    spacing.window_margin = Margin::same(tokens.window_margin as i8);
    spacing.menu_margin = Margin::same(tokens.menu_margin as i8);
    let role = |r| theme::fonts::resolve(theme, r, theme.ui().text_scale as f32);
    let ui = role(theme::fonts::Role::Body);
    let small = role(theme::fonts::Role::Caption);
    let display = role(theme::fonts::Role::Heading);
    let text = |size: f32| FontId::new(size, FontFamily::Proportional);
    style.text_styles.insert(TextStyle::Body, text(ui.size));
    style.text_styles.insert(TextStyle::Button, text(ui.size));
    style.text_styles.insert(TextStyle::Small, text(small.size));
    style
        .text_styles
        .insert(TextStyle::Heading, crate::fonts::heading(display.size));
    let mono = role(theme::fonts::Role::Mono);
    // Retain the existing mono size policy until the terminal slice.
    style.text_styles.insert(
        TextStyle::Monospace,
        FontId::new(
            mono.size / theme.interface_size_scale(),
            FontFamily::Monospace,
        ),
    );

    for widget in [
        &mut style.visuals.widgets.noninteractive,
        &mut style.visuals.widgets.inactive,
        &mut style.visuals.widgets.hovered,
        &mut style.visuals.widgets.active,
        &mut style.visuals.widgets.open,
    ] {
        widget.corner_radius = CornerRadius::same(tokens.radius_sm);
    }
    style.visuals.menu_corner_radius = CornerRadius::same(tokens.radius);
    style.visuals.window_corner_radius = CornerRadius::same(tokens.radius_lg);
    let shadow = &mut style.visuals.popup_shadow;
    *shadow = egui::Shadow {
        offset: [
            tokens.popup_shadow_offset_x as i8,
            tokens.popup_shadow_offset_y as i8,
        ],
        blur: tokens.popup_shadow_blur as u8,
        spread: tokens.popup_shadow_spread as u8,
        color: shadow.color,
    };
    for widget in [
        &mut style.visuals.widgets.inactive,
        &mut style.visuals.widgets.hovered,
        &mut style.visuals.widgets.active,
        &mut style.visuals.widgets.open,
    ] {
        // A control is marked by its fill; high contrast adds the outline.
        widget.bg_stroke.width = if theme.contrast() == design::Contrast::High {
            tokens.hairline_width as f32
        } else {
            0.0
        };
    }
    style.visuals.window_stroke.width = tokens.hairline_width as f32;
    // Regions are told apart by space, weight and fill, never by a rule. The
    // colour stays for the few painters that need it (chart grids).
    style.visuals.widgets.noninteractive.bg_stroke.width = 0.0;
    style
}

/// The colours of [`style`].
pub fn visuals(theme: &Theme) -> Visuals {
    style(theme).visuals
}

/// The alternate geometry path uses the same semantic colour projection.
fn pair_visuals(theme: &Theme) -> Visuals {
    let chrome = crate::chrome::Chrome::for_roles(theme);
    crate::chrome::visuals(theme, &chrome)
}

/// Install `theme` on `ctx`: its style, its chrome and its fonts. The style
/// goes in both egui theme slots: the MixViu theme, not the system
/// preference, picks the mode.
pub fn apply(ctx: &egui::Context, theme: &Theme) {
    crate::ui_scale::install(ctx, theme.ui());
    crate::button::install_scene_style(ctx, theme);
    ctx.data_mut(|d| {
        d.insert_temp(
            egui::Id::unique("toolkit.editor-palette"),
            editor::Palette::from_theme(theme),
        )
    });
    ctx.options_mut(|options| {
        options.input_options.max_double_click_delay = theme.style().double_click_seconds();
        options.input_options.max_click_dist = design::DOUBLE_CLICK_DISTANCE;
    });
    ctx.set_global_style(style(theme));
    crate::chrome::install(ctx, &crate::chrome::Chrome::for_theme(theme));
    crate::icons::install(ctx, crate::icons::stroke_width(theme));
    crate::fonts::install(ctx, theme);
    ctx.request_repaint();
}

/// The bar geometry and state opacities of the installed style.
///
/// Solid bars are expressed as egui's floating bar with its full width
/// allocated beside the content: egui 0.37 paints its non-floating bar at
/// full opacity regardless of the opacity fields, which made the house bar
/// near-white. A floating bar honours the dormant/hot/active opacities,
/// and allocating its width keeps the solid layout (it never overlaps the
/// content and does not grow on hover).
pub fn scroll_style(tokens: &design::ResolvedStyle) -> egui::style::ScrollStyle {
    let solid = tokens.scroll_bars == design::family::style::ScrollBars::Solid;
    let bar_width = tokens.scroll_width_hot as f32;
    let outer_margin = tokens.scroll_outer_margin as f32;
    let inner_margin = tokens.scroll_margin as f32;
    egui::style::ScrollStyle {
        floating: true,
        bar_width,
        floating_width: if solid {
            bar_width
        } else {
            (tokens.scroll_width as f32).min(bar_width)
        },
        floating_allocated_width: (tokens.scroll_allocated as f32)
            .max(bar_width + inner_margin + outer_margin),
        handle_min_length: tokens.scroll_handle_min as f32,
        bar_inner_margin: inner_margin,
        bar_outer_margin: outer_margin,
        foreground_color: true,
        dormant_background_opacity: if solid {
            tokens.scroll_track_alpha_rest as f32
        } else {
            0.0 // The thin track is hidden at rest.
        },
        active_background_opacity: tokens.scroll_track_alpha_active as f32,
        interact_background_opacity: tokens.scroll_track_alpha_hot as f32,
        dormant_handle_opacity: tokens.scroll_handle_alpha_rest as f32,
        active_handle_opacity: tokens.scroll_handle_alpha_active as f32,
        interact_handle_opacity: tokens.scroll_handle_alpha_hot as f32,
        ..egui::style::ScrollStyle::solid()
    }
}

pub(crate) fn egui_scroll_style(tokens: &design::ResolvedStyle) -> egui::style::ScrollStyle {
    let mut style = scroll_style(tokens);
    if tokens.scroll_bars == design::family::style::ScrollBars::Thin {
        // egui uses "active" here for hover anywhere in the view. Presses
        // and drags on the bar itself use interact_background_opacity.
        style.active_background_opacity = style.dormant_background_opacity;
    }
    style
}

/// Apply only explicitly overridden roles to their forward-owned egui slots.
/// Pair surfaces retain their own base writes when no role is overridden.
fn apply_role_overlay(visuals: &mut Visuals, theme: &Theme) {
    let tokens = theme.style();
    let palette = crate::chrome::Chrome::for_theme(theme).palette;
    for role in theme.overlay().chrome.keys() {
        let Some(value) = palette.get(role) else {
            continue;
        };
        match role.as_str() {
            "chrome" => visuals.panel_fill = value,
            "card" => {
                visuals.window_fill = value;
                visuals.faint_bg_color = value;
                visuals.widgets.noninteractive.bg_fill = value;
                visuals.widgets.noninteractive.weak_bg_fill = value;
            }
            "card_border" => visuals.window_stroke.color = value,
            "field" => {
                visuals.extreme_bg_color = value;
                visuals.code_bg_color = value;
                visuals.text_edit_bg_color = Some(value);
                visuals.widgets.inactive.bg_fill = value;
                visuals.widgets.inactive.weak_bg_fill = value;
            }
            "accent" => {
                visuals.hyperlink_color = value;
                if tokens.selection == design::family::style::Selection::Accent {
                    visuals.selection.bg_fill = value;
                }
            }
            "accent_soft" if tokens.selection == design::family::style::Selection::AccentSoft => {
                visuals.selection.bg_fill = value
            }
            "accent_text" => visuals.selection.stroke.color = value,
            "warning" => visuals.warn_fg_color = value,
            "danger" => visuals.error_fg_color = value,
            "text" => {
                visuals.override_text_color = Some(value);
                for state in [
                    &mut visuals.widgets.inactive,
                    &mut visuals.widgets.hovered,
                    &mut visuals.widgets.open,
                    &mut visuals.widgets.active,
                ] {
                    state.fg_stroke.color = value;
                }
            }
            "text_dim" => visuals.widgets.noninteractive.fg_stroke.color = value,
            "separator" => visuals.widgets.noninteractive.bg_stroke.color = value,
            "hover" => {
                for state in [&mut visuals.widgets.hovered, &mut visuals.widgets.open] {
                    state.bg_fill = value;
                    state.weak_bg_fill = value;
                }
            }
            "pressed" => {
                visuals.widgets.active.bg_fill = value;
                visuals.widgets.active.weak_bg_fill = value;
            }
            "field_border" => {
                for state in [
                    &mut visuals.widgets.inactive,
                    &mut visuals.widgets.hovered,
                    &mut visuals.widgets.open,
                ] {
                    state.bg_stroke.color = value;
                }
            }
            "accent_border" => visuals.widgets.active.bg_stroke.color = value,
            "shadow" => {
                visuals.window_shadow.color = value;
                visuals.popup_shadow.color = value;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use design::{DesignContext, Mode, Scheme};

    #[test]
    fn native_region_roles_match_the_existing_visuals_in_every_shipped_context() {
        for scheme in Scheme::REVISION_ONE {
            for mode in Mode::ALL {
                for style in [design::Style::Adwaita] {
                    let theme = Theme::for_context(DesignContext {
                        scheme,
                        mode,
                        style: Some(style),
                        ..Default::default()
                    });
                    let visuals = visuals(&theme);
                    let native = theme::region::colours(&theme);
                    let ring = theme
                        .dictionary()
                        .colours
                        .non_text
                        .get("ring")
                        .map(|ring| colour(ring.value))
                        .unwrap_or(visuals.selection.bg_fill);
                    assert_eq!(
                        native.outline,
                        ring.to_srgba_unmultiplied(),
                        "{scheme:?} {mode:?} {style:?}: outline"
                    );
                    assert_eq!(
                        native.back,
                        visuals.window_fill.to_srgba_unmultiplied(),
                        "{scheme:?} {mode:?} {style:?}: background"
                    );
                    assert_eq!(
                        native.edge,
                        visuals.window_stroke.color.to_srgba_unmultiplied(),
                        "{scheme:?} {mode:?} {style:?}: edge"
                    );
                    assert_eq!(
                        native.text,
                        visuals.strong_text_color().to_srgba_unmultiplied(),
                        "{scheme:?} {mode:?} {style:?}: text"
                    );
                }
            }
        }
    }

    #[test]
    fn every_hue_context_maps_without_falling_back_on_the_core_pairs() {
        for scheme in Scheme::ALL.into_iter().filter(|s| !s.is_chrome_scheme()) {
            for mode in Mode::ALL {
                let theme = Theme::for_context(DesignContext {
                    scheme,
                    mode,
                    ..DesignContext::default()
                });
                let colours = &theme.dictionary().colours;
                let v = visuals(&theme);
                let (_, base, text) = design::surface::shared(colours, mode);
                let (base, text) = (colour(base), colour(text));
                assert_eq!(v.panel_fill, base, "{scheme:?}/{mode:?}");
                assert_eq!(v.override_text_color, Some(text));
                assert_eq!(v.dark_mode, mode == Mode::Dark);
                assert_ne!(
                    v.widgets.hovered.bg_fill, v.widgets.inactive.bg_fill,
                    "hover must be visible"
                );
            }
        }
    }

    #[test]
    fn sizes_come_from_the_design() {
        let theme = Theme::for_context(DesignContext::revision_one());
        let style = style(&theme);
        let ui = design::active_typography(Some(theme.typography()), TypographyRole::Ui);
        assert_eq!(
            style.text_styles[&TextStyle::Body].size,
            ui.font_size as f32
        );
        assert!(style.spacing.item_spacing.x > 0.0);
    }

    #[test]
    fn interface_size_scales_proportional_styles_once_and_preserves_monospace() {
        for scheme in [Scheme::Ocean, Scheme::Mono] {
            let base = Theme::for_context(DesignContext {
                scheme,
                ..Default::default()
            });
            let before = style(&base);
            let ui = design::active_typography(Some(base.typography()), TypographyRole::Ui);
            let sized = base
                .clone()
                .with_overlay(crate::theme::Overlay {
                    size: Some(18.0),
                    ..Default::default()
                })
                .unwrap();
            let after = style(&sized);
            for (text, font) in &before.text_styles {
                let ratio = if *text == TextStyle::Monospace {
                    1.0
                } else {
                    18.0 / ui.font_size as f32
                };
                assert!((after.text_styles[text].size - font.size * ratio).abs() < 0.001);
            }
            assert_eq!(
                style(&base.clone().with_overlay(Default::default()).unwrap()).text_styles,
                before.text_styles
            );
        }
    }

    #[test]
    fn interface_size_reaches_native_control_fonts_without_changing_spacing() {
        for scheme in [Scheme::Ocean, Scheme::Mono] {
            let base = Theme::for_context(DesignContext {
                scheme,
                ..Default::default()
            })
            .with_ui(crate::ui_scale::CommonUi {
                text_scale: 1.5,
                density: 0.85,
                ..Default::default()
            });
            let sized = base
                .clone()
                .with_overlay(crate::theme::Overlay {
                    size: Some(18.0),
                    ..Default::default()
                })
                .unwrap();
            let a = crate::chrome::Chrome::for_theme(&base).style;
            let b = crate::chrome::Chrome::for_theme(&sized).style;
            let ratio = f64::from(sized.interface_size_scale());
            for (before, after) in [
                (a.body_size, b.body_size),
                (a.small_size, b.small_size),
                (a.heading_size, b.heading_size),
                (a.button_link_size, b.button_link_size),
                (a.dialog_title_size, b.dialog_title_size),
                (a.panel_pill_size, b.panel_pill_size),
                (a.panel_section_size, b.panel_section_size),
                (a.push_label_size, b.push_label_size),
                (a.tabs_pro_size, b.tabs_pro_size),
                (a.tabs_studio_name_size, b.tabs_studio_name_size),
                (a.tabs_studio_meta_size, b.tabs_studio_meta_size),
                (a.title_size, b.title_size),
                (a.value_number_size, b.value_number_size),
                (a.value_unit_size, b.value_unit_size),
            ] {
                assert!((after - before * ratio).abs() < 0.001);
            }
            assert_eq!(a.mono_size, b.mono_size);
            assert_eq!(a.tool_bar, b.tool_bar);
            assert_eq!(a.menu_row_height, b.menu_row_height);
            assert_eq!(a.field_height, b.field_height);
        }
    }
}
