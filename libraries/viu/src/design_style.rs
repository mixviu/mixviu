// SPDX-License-Identifier: MIT OR Apache-2.0
//! Native design-token projection, adapted from the retained toolkit style and
//! chrome adapters. It renders an application-supplied design context; no app
//! command, settings service, filesystem operation or compositor is owned here.
use design::family::style::{ResolvedStyle, WidgetStroke, Widgets};
use design::{DesignCompileResult, DesignContext, Mode, Scheme, SourceIdentity};
use egui::{Color32, CornerRadius, FontFamily, FontId, Margin, Stroke, TextStyle, Visuals};
use serde_json::Value;
fn colour(c: design::LinearRgba) -> Color32 {
    let [r, g, b, a] = c.to_srgba8();
    Color32::from_rgba_unmultiplied(r, g, b, a)
}
#[cfg(test)]
mod s7_preflight {
    use super::*;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../toolkit/src/s7_visual_tests.rs"
    ));

    #[test]
    fn live_tint_inputs_match_toolkit_roles_without_restarting() {
        use settings::view::View;
        let values = std::collections::BTreeMap::from([
            ("appearance.scheme".into(), serde_json::json!("crimson")),
            ("appearance.ink_tint".into(), serde_json::json!(0.8)),
            ("appearance.border_tint".into(), serde_json::json!(0.8)),
        ]);
        let look = settings::view::Look::of(&values);
        let theme = toolkit::session_look::look(&look, None).unwrap();
        let roles = toolkit::style::roles(&theme);
        let current = resolve(&serde_json::json!({"scheme":"crimson","mode":"dark","style":"adwaita","ink_tint":0.8,"border_tint":0.8})).unwrap();
        assert_eq!(
            current.colours["surface.foreground"],
            colour(roles.colour("ink").unwrap())
        );
        assert_eq!(
            current.colours["control.border"],
            colour(roles.colour("border.strong").unwrap())
        );
        let reset = resolve(&serde_json::json!({"scheme":"crimson","mode":"dark","style":"adwaita","ink_tint":0,"border_tint":0})).unwrap();
        let default =
            resolve(&serde_json::json!({"scheme":"crimson","mode":"dark","style":"adwaita"}))
                .unwrap();
        assert_eq!(reset.colours, default.colours);
        assert_ne!(
            current.colours["surface.foreground"],
            default.colours["surface.foreground"]
        );
        for value in [
            serde_json::json!(-0.1),
            serde_json::json!(1.1),
            serde_json::json!("0.5"),
        ] {
            assert!(resolve(&serde_json::json!({"ink_tint":value})).is_err());
        }
    }

    #[test]
    fn s7_role_look_equality_preflight() {
        for scheme in Scheme::REVISION_ONE {
            for mode in Mode::ALL {
                let current = resolve(&serde_json::json!({
                    "scheme": scheme.name(), "mode": mode.name(), "style": "adwaita",
                }))
                .unwrap();
                let mut snapshot = visual_colours(&current.style.visuals);
                // A resting control's fill is the well, no longer the role.
                let role = snapshot["inactive.bg_fill"];
                // Its parts are held to the frozen inventory below.
                let seen = |key: &str| {
                    let [r, g, b, a] = snapshot[key];
                    Color32::from_rgba_premultiplied(r, g, b, a)
                };
                let well = toolkit::chrome::well(
                    seen("inactive.bg_fill"),
                    seen("panel_fill"),
                    seen("inactive.fg_stroke"),
                );
                assert_eq!(
                    snapshot.insert("inactive.weak_bg_fill".into(), role),
                    Some(well.to_array())
                );
                for (key, value) in &current.colours {
                    snapshot.insert(format!("palette.{key}"), value.to_array());
                }
                // The danger mark seed was added after the frozen S7 inventory.
                assert!(snapshot.remove("palette.desktop.danger.mark").is_some());
                // So was the panel behind a sidebar list.
                assert!(snapshot.remove("palette.sidebar").is_some());
                assert_house_colours("viu", scheme, mode, snapshot);
            }
        }
    }
}
pub fn resolve(value: &Value) -> Result<crate::appearance::ResolvedAppearance, String> {
    if !value.is_object() {
        return Err("design context must be an object".into());
    }
    for key in ["scheme", "mode", "style", "contrast", "accent"] {
        if value.get(key).is_some_and(|v| !v.is_string()) {
            return Err(format!("design {key} must be text"));
        }
    }
    if value.get("body").is_some_and(|v| !v.is_number())
        || value.get("reduced_motion").is_some_and(|v| !v.is_boolean())
    {
        return Err("invalid typography or motion choice".into());
    }
    let mut context = DesignContext {
        role_tints: design::role_tint::Controls::new(
            value
                .get("ink_tint")
                .map_or(Some(0.0), Value::as_f64)
                .ok_or("ink_tint must be a number")?,
            value
                .get("border_tint")
                .map_or(Some(0.0), Value::as_f64)
                .ok_or("border_tint must be a number")?,
        )
        .ok_or("tint must be finite and in 0..1")?,
        scheme: Scheme::from_name(value["scheme"].as_str().unwrap_or("mono"))
            .ok_or("unknown design scheme")?,
        mode: Mode::from_name(value["mode"].as_str().unwrap_or("dark"))
            .ok_or("unknown design mode")?,
        contrast: design::Contrast::from_name(value["contrast"].as_str().unwrap_or("normal"))
            .ok_or("unknown design contrast")?,
        ..Default::default()
    };
    // "own" is how `native_theme::describe` names a theme without a style.
    if let Some(style) = value["style"]
        .as_str()
        .filter(|s| !matches!(*s, "default" | "own"))
    {
        context.style = Some(design::Style::from_name(style).ok_or("unknown design style")?);
    }
    if let Some(accent) = value["accent"].as_str() {
        context.accent = design::AccentChoice::from_name(accent).ok_or("unknown accent")?;
    }
    let document = design::parse_design_source(
        SourceIdentity::new("viu-embedded-design"),
        design::EMBEDDED_DEFAULT_SOURCE,
    )
    .map_err(|e| format!("{e:?}"))?;
    let context = design::desktop_tint::context(&document, context);
    let compiled = design::compile_desktop_context(&document, context.clone());
    let DesignCompileResult::Success(compiled) = compiled else {
        return Err("embedded native design did not compile".into());
    };
    let dictionary = compiled.candidate.dictionary();
    let mut tokens = dictionary
        .style
        .ok_or("compiled design omitted style tokens")?;
    if let Some(roundness) = value.get("roundness") {
        tokens = design::geometry::round(
            tokens,
            design::geometry::Roundness::from_name(
                roundness.as_str().ok_or("roundness must be text")?,
            )
            .ok_or("unknown roundness")?,
        );
    }
    if let Some(density) = value.get("density") {
        let density =
            design::geometry::Density::from_name(density.as_str().ok_or("density must be text")?)
                .ok_or("unknown density")?;
        tokens =
            design::geometry::legacy_lengths(design::geometry::spacing(tokens, density), density);
    }
    let accent = design::resolved_accent(&compiled.candidate)
        .ok_or("compiled design omitted accent")?
        .to_linear();
    let roles = design::roles::Roles::resolve_with_override(
        dictionary,
        context.mode,
        context.contrast,
        design::scale::DEFAULT_STRENGTH,
        accent,
        Some(accent),
    )
    .map_err(str::to_owned)?;
    let mut style = egui::Style {
        visuals: role_visuals(
            &roles,
            &tokens,
            context.mode,
            context.contrast == design::Contrast::High,
        ),
        ..Default::default()
    };
    let spacing = &mut style.spacing;
    spacing.item_spacing = egui::vec2(tokens.item_spacing_x as f32, tokens.item_spacing_y as f32);
    spacing.button_padding = egui::vec2(
        tokens.button_padding_x as f32,
        tokens.button_padding_y as f32,
    );
    spacing.interact_size = egui::Vec2::splat(tokens.interact as f32);
    spacing.window_margin = Margin::same(tokens.window_margin as i8);
    spacing.menu_margin = Margin::same(tokens.menu_margin as i8);
    spacing.slider_width = tokens.slider_width as f32;
    spacing.combo_width = tokens.combo_width as f32;
    spacing.icon_width = tokens.icon_width as f32;
    spacing.tooltip_width = tokens.tooltip_width as f32;
    spacing.menu_width = tokens.menu_min_width as f32;
    spacing.scroll = scroll(&tokens);
    style.interaction.tooltip_delay = tokens.tooltip_delay as f32;
    style.interaction.tooltip_grace_time = tokens.tooltip_grace as f32;
    style.interaction.show_tooltips_only_when_still = true;
    style.animation_time = tokens.animation_time as f32;
    let typography = compiled.candidate.typography();
    let sizes = if tokens.widgets == Widgets::Chrome {
        [
            tokens.body_size,
            tokens.small_size,
            tokens.heading_size,
            tokens.mono_size,
        ]
    } else {
        [
            design::active_typography(Some(typography), design::TypographyRole::Ui).font_size,
            design::active_typography(Some(typography), design::TypographyRole::Small).font_size,
            design::active_typography(Some(typography), design::TypographyRole::UiDisplay)
                .font_size,
            design::active_typography(Some(typography), design::TypographyRole::Mono).font_size,
        ]
    };
    for (key, size, family) in [
        (TextStyle::Body, sizes[0], FontFamily::Proportional),
        (TextStyle::Button, sizes[0], FontFamily::Proportional),
        (TextStyle::Small, sizes[1], FontFamily::Proportional),
        (TextStyle::Heading, sizes[2], FontFamily::Proportional),
        (TextStyle::Monospace, sizes[3], FontFamily::Monospace),
    ] {
        style
            .text_styles
            .insert(key, FontId::new(size as f32, family));
    }
    if let Some(size) = value["body"].as_f64() {
        if !size.is_finite() || !(8.0..=36.0).contains(&size) {
            return Err("body size outside supported range".into());
        }
        let ratio = size as f32 / style.text_styles[&TextStyle::Body].size;
        for (role, font) in &mut style.text_styles {
            if *role != TextStyle::Monospace {
                font.size *= ratio;
            }
        }
    }
    if let Some(scale) = value.get("text_scale") {
        let scale = scale
            .as_f64()
            .filter(|s| s.is_finite() && (0.5..=3.0).contains(s))
            .ok_or("invalid text scale")? as f32;
        for font in style.text_styles.values_mut() {
            font.size *= scale;
        }
    }
    if value["reduced_motion"] == true {
        style.animation_time = 0.0;
        style.scroll_animation = egui::style::ScrollAnimation::none();
        style.visuals.text_cursor.blink = false;
    }
    let mut colours = std::collections::BTreeMap::new();
    // Semantic primitives and terminal entries remain exported for highlighting.
    for (name, value) in &dictionary.colours.primitives {
        colours.insert(name.clone(), colour(*value));
    }
    crate::appearance::terminal_colours(&mut colours, dictionary.terminal.as_ref());
    let palette = toolkit::chrome::Palette::from_roles(&roles);
    for name in toolkit::chrome::Palette::ROLES {
        colours.insert((*name).to_owned(), palette.get(name).unwrap());
    }
    let panel = design::seeds::derived_theme(&context).sidebar();
    colours.insert("sidebar".to_owned(), colour(panel.to_linear()));
    for (name, role) in [
        ("control.border", "border.strong"),
        ("surface.background", "surface"),
        ("surface.foreground", "ink"),
        ("editor.background", "surface"),
    ] {
        colours.insert(name.to_owned(), colour(roles.colour(role).unwrap()));
    }
    let (mut body_weight, mut heading_weight) = if tokens.faces
        == design::family::style::Faces::Fixed
    {
        (400u16, 600u16)
    } else {
        (
            design::active_typography(Some(typography), design::TypographyRole::Ui).weight,
            design::active_typography(Some(typography), design::TypographyRole::UiDisplay).weight,
        )
    };
    if let Some(weight) = value.get("weight") {
        let weight = weight
            .as_f64()
            .filter(|w| w.is_finite() && w.fract() == 0.0)
            .map(|w| w as u64)
            .filter(|w| (100..=900).contains(w) && w % 100 == 0)
            .ok_or("font weight must be 100..900 in steps of 100")? as u16;
        let offset = i32::from(heading_weight) - i32::from(body_weight);
        body_weight = weight;
        heading_weight = (i32::from(weight) + offset).clamp(300, 700) as u16;
    }
    if let Some(font) = style.text_styles.get_mut(&TextStyle::Heading) {
        font.family = FontFamily::Name("viu-heading".into());
    }
    let icon_stroke = value
        .get("icon_stroke")
        .map(|v| {
            v.as_f64()
                .filter(|v| v.is_finite() && (1.0..=3.0).contains(v) && (*v * 4.0).fract() == 0.0)
                .ok_or("icon stroke must be 1..3 in quarter steps")
        })
        .transpose()?
        .unwrap_or_else(|| {
            dictionary
                .metrics
                .get("icon.stroke_width")
                .filter(|m| m.kind == design::ResolvedMetricKind::Px && m.value > 0.0)
                .map_or(1.5, |m| m.value)
        }) as f32;
    Ok(crate::appearance::ResolvedAppearance {
        roles,
        style,
        colours,
        body_weight,
        heading_weight,
        icon_stroke,
        icon_mask: tokens.icon_mask.0,
        frame: crate::window_frame::Metrics {
            height: tokens.title_bar_height as f32,
            caption_width: tokens.caption_width as f32,
            caption_glyph: tokens.caption_glyph as f32,
            title_size: tokens.title_size as f32,
            resize_edge: tokens.resize_edge as f32,
            resize_corner: tokens.resize_corner as f32,
        },
    })
}
/// Egui colour slots are direct role reads. Viu keeps its resting control
/// fill; toolkit intentionally keeps resting controls on the shared surface.
fn role_visuals(
    roles: &design::roles::Roles,
    t: &ResolvedStyle,
    mode: Mode,
    high_contrast: bool,
) -> Visuals {
    let get = |name| colour(roles.colour(name).expect("complete design roles"));
    let surface = get("surface");
    let rgba = egui::Rgba::from(surface);
    let dark = if t.widgets == Widgets::Chrome {
        0.2126 * rgba.r() + 0.7152 * rgba.g() + 0.0722 * rgba.b() <= t.dark_luminance as f32
    } else {
        mode == Mode::Dark
    };
    let mut v = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    v.panel_fill = surface;
    v.window_fill = surface;
    v.window_stroke = Stroke::new(t.hairline_width as f32, get("border"));
    v.extreme_bg_color = surface;
    v.code_bg_color = surface;
    v.text_edit_bg_color = Some(surface);
    v.faint_bg_color = surface;
    v.hyperlink_color = get("accent");
    v.warn_fg_color = get("warning");
    v.error_fg_color = get("danger");
    v.override_text_color = Some(get("ink"));
    v.weak_text_alpha = t.weak_alpha as f32;
    v.weak_text_color = Some(get("ink").gamma_multiply(t.weak_alpha as f32));
    v.disabled_alpha = t.disabled_alpha as f32;
    v.selection.bg_fill = get(if t.selection == design::family::style::Selection::Accent {
        "accent"
    } else {
        "selected"
    });
    v.selection.stroke = Stroke::new(t.hairline_width as f32, get("selected.ink"));
    for (state, fill, border, text) in [
        (&mut v.widgets.noninteractive, "surface", "separator", "ink"),
        (&mut v.widgets.inactive, "control", "border.strong", "ink"),
        (&mut v.widgets.hovered, "hover", "border.strong", "ink"),
        (&mut v.widgets.active, "pressed", "accent", "ink"),
        (&mut v.widgets.open, "hover", "border.strong", "ink"),
    ] {
        state.bg_fill = get(fill);
        state.weak_bg_fill = get(fill);
        state.bg_stroke = Stroke::new(
            t.hairline_width as f32,
            get(if t.widget_stroke == WidgetStroke::Bevel {
                "ink.muted"
            } else {
                border
            }),
        );
        state.fg_stroke.color = get(text);
        state.corner_radius = CornerRadius::same(t.radius_sm);
        state.expansion = 0.0;
    }
    // No separators: the role keeps its colour and paints nothing.
    v.widgets.noninteractive.bg_stroke.width = 0.0;
    v.widgets.inactive.weak_bg_fill = toolkit::chrome::well(get("control"), surface, get("ink"));
    // A control is marked by its fill; high contrast adds the outline.
    if !high_contrast {
        for state in [
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            state.bg_stroke.width = 0.0;
        }
    }
    v.window_corner_radius = CornerRadius::same(t.radius_lg);
    v.menu_corner_radius = CornerRadius::same(t.radius);
    v.window_shadow = egui::Shadow {
        offset: [
            t.window_shadow_offset_x as i8,
            t.window_shadow_offset_y as i8,
        ],
        blur: t.window_shadow_blur as u8,
        spread: t.window_shadow_spread as u8,
        color: get("shadow"),
    };
    v.popup_shadow = egui::Shadow {
        offset: [t.popup_shadow_offset_x as i8, t.popup_shadow_offset_y as i8],
        blur: t.popup_shadow_blur as u8,
        spread: t.popup_shadow_spread as u8,
        color: get("shadow"),
    };
    v.slider_trailing_fill = true;
    v.handle_shape = egui::style::HandleShape::Circle;
    v.striped = false;
    v.indent_has_left_vline = false;
    v
}
/// One scroll-bar mapping for every surface: the toolkit's (see its note on
/// why solid bars are expressed as allocated floating bars).
fn scroll(t: &ResolvedStyle) -> egui::style::ScrollStyle {
    toolkit::style::scroll_style(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_native_scheme_mode_and_style_resolves_without_fallback() {
        for scheme in Scheme::REVISION_ONE {
            for mode in ["dark", "light"] {
                for style in ["default", "adwaita"] {
                    let style = resolve(&json!({"scheme":scheme.name(),"mode":mode,"style":style}))
                        .unwrap()
                        .style;
                    assert!(style.text_styles[&TextStyle::Body].size > 0.0);
                    assert!(style.spacing.interact_size.is_finite());
                }
            }
        }
    }

    #[test]
    fn reduced_motion_steadies_the_text_caret() {
        for (reduced, blink) in [(false, true), (true, false)] {
            let style = resolve(&json!({"reduced_motion": reduced})).unwrap().style;
            assert_eq!(style.visuals.text_cursor.blink, blink);
            assert_eq!(style.animation_time == 0.0, reduced);
        }
    }

    #[test]
    fn bad_context_refuses_and_default_projects_the_live_family() {
        for value in [
            json!(null),
            json!([]),
            json!({"scheme":1}),
            json!({"body":"large"}),
            json!({"weight":550}),
            json!({"icon_stroke":1.1}),
            json!({"scheme":"missing"}),
            json!({"mode":"missing"}),
            json!({"style":"missing"}),
            json!({"contrast":"missing"}),
            json!({"accent":"missing"}),
            json!({"body":0}),
        ] {
            assert!(resolve(&value).is_err(), "{value}");
        }
        let document = design::parse_design_source(
            SourceIdentity::new("test"),
            design::EMBEDDED_DEFAULT_SOURCE,
        )
        .unwrap();
        let DesignCompileResult::Success(compiled) =
            design::compile_desktop_context(&document, DesignContext::default())
        else {
            panic!("default design");
        };
        let style = resolve(&json!({})).unwrap().style;
        let (_, bg, fg) = design::surface::shared(
            &compiled.candidate.dictionary().colours,
            DesignContext::default().mode,
        );
        assert_eq!(style.visuals.panel_fill, colour(bg));
        assert_eq!(style.visuals.text_edit_bg_color, Some(colour(bg)));
        assert_eq!(style.visuals.override_text_color, Some(colour(fg)));
    }

    #[test]
    fn hue_dock_roles_follow_pair_visuals_and_fonts_follow_the_design() {
        for mode in ["dark", "light"] {
            let appearance = resolve(&json!({"scheme":"ocean","mode":mode})).unwrap();
            assert_eq!(
                appearance.colours["dock"],
                appearance.style.visuals.faint_bg_color
            );
            assert_eq!(
                appearance.colours["chrome"],
                appearance.style.visuals.panel_fill
            );
            assert_eq!(appearance.icon_stroke, 1.5);
            let ctx = egui::Context::default();
            crate::appearance::install_style(&ctx, &json!({"mode":mode}), appearance);
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.heading("Heading");
                ui.label("A sanitised name �");
                ui.monospace("012345");
            });
            output.textures_delta.clear();
        }
    }
}
