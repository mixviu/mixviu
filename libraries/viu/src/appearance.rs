// SPDX-License-Identifier: MIT OR Apache-2.0
//! Shared application typography and palette adaptation. The application
//! supplies its chosen mode, accent and metrics; this module owns egui wiring.
use egui::{Color32, FontFamily, FontId, TextStyle};
use serde_json::Value;

/// Match the root page surface, including before scene content is ready.
/// Transparent windows retain the surface's alpha; ordinary windows are opaque.
pub fn clear_color(surface: Color32, transparent: bool) -> [f32; 4] {
    let surface = if transparent {
        surface
    } else {
        let [r, g, b, _] = surface.to_srgba_unmultiplied();
        Color32::from_rgb(r, g, b)
    };
    surface.to_normalized_gamma_f32()
}

/// The panel behind a sidebar list, as Preferences draws it.
pub(crate) fn sidebar_colour(theme: &toolkit::Theme) -> Color32 {
    theme.tuned_colour("dock").unwrap_or_else(|| {
        let derived = design::seeds::derived_theme(theme.context());
        let [r, g, b, a] = derived.sidebar().to_srgba8();
        Color32::from_rgba_unmultiplied(r, g, b, a)
    })
}

/// Framed hosts paint the dock role behind their scene and window furniture.
pub fn root_surface(ctx: &egui::Context, visuals: &egui::Visuals) -> Color32 {
    colour(ctx, "dock").unwrap_or(visuals.panel_fill)
}

pub(crate) fn sidebar_geometry(ctx: &egui::Context) -> Value {
    ctx.data(|d| d.get_temp(egui::Id::unique("viu-sidebar-geometry")))
        .unwrap_or_default()
}

fn remember_sidebar_geometry(ctx: &egui::Context, snapshot: &Value) {
    let state = &snapshot["state"];
    let values = if state["lost"] == true && state["accepted_values"].is_object() {
        &state["accepted_values"]
    } else {
        &state["values"]
    };
    if values.is_object() {
        ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::unique("viu-sidebar-geometry"),
                serde_json::json!({
                    "appearance.density": values["appearance.density"],
                    "appearance.roundness": values["appearance.roundness"],
                }),
            );
        });
    }
}

#[cfg(test)]
mod clear_tests {
    use super::*;

    #[test]
    fn live_session_choice_keeps_house_geometry_for_every_colour_and_mode() {
        let ctx = egui::Context::default();
        let file = toolkit::Theme::embedded();
        let ui = settings::model::CommonUi::default();
        for mode in ["dark", "light"] {
            let snapshot = |scheme: &str| {
                serde_json::json!({"state":{"values":{
                    "appearance.scheme":scheme,"appearance.mode":mode
                }}})
            };
            install_session_choice(
                &ctx,
                &snapshot("adwaita"),
                "prefs",
                &file,
                &ui,
                &serde_json::json!({}),
            )
            .unwrap();
            let reference = session_theme(&ctx).style();
            let spacing = ctx.global_style().spacing.clone();
            assert_eq!(reference.title_bar_height, 38.0);
            assert_eq!(spacing.item_spacing, egui::vec2(8.0, 6.0));
            for scheme in ["ocean", "crimson", "stone", "forest", "sunset", "mono"] {
                install_session_choice(
                    &ctx,
                    &snapshot(scheme),
                    "prefs",
                    &file,
                    &ui,
                    &serde_json::json!({}),
                )
                .unwrap();
                assert_eq!(session_theme(&ctx).style(), reference, "{scheme}/{mode}");
                assert_eq!(ctx.global_style().spacing, spacing, "{scheme}/{mode}");
                assert_eq!(
                    toolkit::chrome::Chrome::of(&ctx).metrics.title_bar_height,
                    38.0
                );
            }
        }
    }

    /// The names come from the palette itself, not from compiling a design. A
    /// resolved design has more names; those the palette knows are its list.
    #[test]
    fn the_palette_lists_every_role_a_resolved_design_shares_with_it() {
        let ctx = egui::Context::default();
        install_theme(&ctx, &toolkit::Theme::embedded()).unwrap();
        let palette = toolkit::chrome::Chrome::of(&ctx).palette;
        let shared = resolve(&serde_json::json!({}))
            .unwrap()
            .colours
            .into_keys()
            .filter_map(|role| palette.get(&role).map(|colour| (role, colour)))
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(palette_colours(&palette), shared);
    }

    #[test]
    fn clear_matches_installed_page_surface_in_both_modes() {
        let ctx = egui::Context::default();
        let mut surfaces = Vec::new();
        for mode in [design::Mode::Light, design::Mode::Dark] {
            let theme = toolkit::Theme::embedded()
                .with_choice(&toolkit::theme::Choice {
                    mode: Some(mode),
                    ..Default::default()
                })
                .unwrap();
            install_theme(&ctx, &theme).unwrap();
            // No egui pass has run: this also checks the initial window style.
            let visuals = &ctx.global_style().visuals;
            let page = root_surface(&ctx, visuals);
            assert_eq!(page, colour(&ctx, "dock").unwrap());
            let expected = page.to_normalized_gamma_f32();
            assert_eq!(clear_color(page, false), expected);
            assert_eq!(clear_color(page, true), expected);
            assert_eq!(
                clear_color(visuals.panel_fill, false),
                visuals.panel_fill.to_normalized_gamma_f32()
            );
            assert_eq!(expected[3], 1.0);
            assert_ne!(
                expected,
                Color32::from_rgba_unmultiplied(12, 12, 12, 180).to_normalized_gamma_f32()
            );
            surfaces.push(expected);
        }
        assert_ne!(surfaces[0], surfaces[1]);
    }

    #[test]
    fn only_transparent_windows_retain_surface_alpha() {
        let visuals = egui::Visuals {
            panel_fill: Color32::from_rgba_unmultiplied(120, 160, 200, 180),
            ..egui::Visuals::light()
        };
        assert_eq!(
            clear_color(visuals.panel_fill, true),
            visuals.panel_fill.to_normalized_gamma_f32()
        );
        assert_eq!(clear_color(visuals.panel_fill, false)[3], 1.0);
    }
}
// Keep the choice latch keyed identically across install and overlay calls.
#[allow(deprecated)]
fn local_choice_key() -> egui::Id {
    egui::Id::unique("viu-local-choice")
}
pub fn session_theme(ctx: &egui::Context) -> toolkit::Theme {
    ctx.data(|d| d.get_temp::<toolkit::Theme>(egui::Id::unique("viu-session-theme")))
        .unwrap_or_else(toolkit::Theme::embedded)
}

fn text_theme_key(mode: design::Mode) -> egui::Id {
    match mode {
        design::Mode::Light => egui::Id::unique("viu-light-text-theme"),
        design::Mode::Dark => egui::Id::unique("viu-dark-text-theme"),
    }
}

fn forget_text_themes(d: &mut egui::util::IdTypeMap) {
    d.remove::<toolkit::Theme>(text_theme_key(design::Mode::Light));
    d.remove::<toolkit::Theme>(text_theme_key(design::Mode::Dark));
}

/// Resolve the installed scheme in light mode without changing the window look.
pub(crate) fn light_text_theme(ctx: &egui::Context) -> toolkit::Theme {
    text_theme(ctx, design::Mode::Light)
}

/// Resolve the installed scheme in `mode` without changing the window look,
/// so a per-document light or dark override keeps the chosen scheme.
pub(crate) fn text_theme(ctx: &egui::Context, mode: design::Mode) -> toolkit::Theme {
    let key = text_theme_key(mode);
    if let Some(theme) = ctx.data(|d| d.get_temp::<toolkit::Theme>(key)) {
        return theme;
    }
    let current = ctx
        .data(|d| d.get_temp::<toolkit::Theme>(egui::Id::unique("viu-resolved-theme")))
        .unwrap_or_else(|| session_theme(ctx));
    let theme = if current.mode() == mode {
        current
    } else {
        current
            .with_choice(&toolkit::theme::Choice {
                mode: Some(mode),
                ..Default::default()
            })
            .unwrap_or(current)
    };
    ctx.data_mut(|d| d.insert_temp(key, theme.clone()));
    theme
}
/// Panel aliases shared with the scene engine on the pre-S2 baseline.
/// Keep these paint-time lookups: cached scene text must follow live mode.
pub fn scene_colour(theme: &toolkit::Theme, role: &str) -> Option<Color32> {
    if !matches!(role, "panel.background" | "panel.foreground") {
        return None;
    }
    let (_, background, foreground) =
        design::surface::shared(&theme.dictionary().colours, theme.mode());
    let value = match role {
        "panel.background" => background,
        "panel.foreground" => foreground,
        _ => return None,
    };
    let [r, g, b, a] = value.to_srgba8();
    Some(Color32::from_rgba_unmultiplied(r, g, b, a))
}
/// Report the installed mode axis, which can differ from a style's chrome
/// luminance. For example, Pro chrome can stay dark in light mode.
pub fn session_update(ctx: &egui::Context, snapshot: &Value) -> Value {
    let mut update = snapshot.clone();
    update["appearance"]["mode"] = session_theme(ctx).mode().name().into();
    update
}
#[derive(Clone)]
pub struct ResolvedAppearance {
    pub roles: design::roles::Roles,
    pub style: egui::Style,
    pub colours: std::collections::BTreeMap<String, Color32>,
    pub body_weight: u16,
    pub heading_weight: u16,
    pub icon_stroke: f32,
    pub icon_mask: [u8; 4],
    pub frame: crate::window_frame::Metrics,
}

/// Colours of the currently installed look, including scene-local choices.
pub(crate) fn roles(ctx: &egui::Context) -> std::sync::Arc<design::roles::Roles> {
    ctx.data(|d| d.get_temp(egui::Id::unique("viu-design-roles")))
        .unwrap_or_else(|| std::sync::Arc::new(toolkit::style::roles(&session_theme(ctx))))
}
pub fn colour(ctx: &egui::Context, name: &str) -> Option<Color32> {
    if name == "selection.background" {
        return Some(ctx.global_style().visuals.selection.bg_fill);
    }
    match name {
        "control.well" => return Some(toolkit::chrome::Chrome::of(ctx).palette.well()),
        "control.well.hover" => return Some(toolkit::chrome::Chrome::of(ctx).palette.well_hover()),
        "control.selected" | "control.selected.hover" | "control.selected.ink" => {
            let selection = roles(ctx).control_selection();
            return Some(toolkit::style::colour(match name {
                "control.selected" => selection.fill,
                "control.selected.hover" => selection.hover,
                _ => selection.ink,
            }));
        }
        "control.outline" if !toolkit::chrome::Chrome::of(ctx).high_contrast => return None,
        _ => {}
    }
    let name = if name == "control.outline" {
        "control.border"
    } else {
        name
    };
    let colours = ctx.data(|d| {
        d.get_temp::<std::sync::Arc<std::collections::BTreeMap<String, Color32>>>(egui::Id::unique(
            "viu-design-colours",
        ))
    });
    let installed = colours.and_then(|colours| colours.get(name).copied());
    installed.or_else(|| {
        // The other panel roles, as the scene engine resolves them,
        // with or without an installed look.
        let [r, g, b, a] = roles(ctx).panel(name.strip_prefix("panel.")?)?.to_srgba8();
        Some(Color32::from_rgba_unmultiplied(r, g, b, a))
    })
}
fn accent_button_colours(
    colours: &mut std::collections::BTreeMap<String, Color32>,
    theme: &toolkit::Theme,
) {
    let [r, g, b, a] =
        design::surface::control_border(&theme.dictionary().colours, theme.mode()).to_srgba8();
    colours.insert(
        "control.border".into(),
        Color32::from_rgba_unmultiplied(r, g, b, a),
    );
    let mut seeds = design::seeds::seeds_of(theme.dictionary())
        .unwrap_or_else(|| design::seeds::seeds_for(theme.context()));
    seeds.accent = theme.accent();
    let button =
        design::derive::derive(&seeds, theme.mode(), theme.contrast(), &Default::default())
            .accent_button;
    for (role, value) in [
        ("accent_button", button.base),
        ("accent_button_hover", button.hover),
        ("accent_button_text", button.on),
    ] {
        let [r, g, b, a] = value.to_srgba8();
        colours.insert(role.into(), Color32::from_rgba_unmultiplied(r, g, b, a));
    }
}
pub fn install(ctx: &egui::Context) {
    crate::fonts::install(ctx, 400, 600);
    crate::icons::install(ctx);
}
/// Follow the same complete look contract as the gold applications, including
/// app overrides, auto mode, geometry, font choices and tunables.
pub fn install_session(
    ctx: &egui::Context,
    snapshot: &Value,
    app: &str,
    file: &toolkit::Theme,
    last_ui: &settings::model::CommonUi,
) -> Result<settings::model::CommonUi, String> {
    let (theme, ui) = session_base(snapshot, app, file, last_ui)?;
    install_theme(ctx, &theme)?;
    remember_sidebar_geometry(ctx, snapshot);
    ctx.data_mut(|d| {
        d.insert_temp(egui::Id::unique("viu-session-theme"), theme);
        d.remove::<Value>(local_choice_key());
    });
    Ok(ui)
}
pub fn session_base(
    snapshot: &Value,
    app: &str,
    file: &toolkit::Theme,
    last_ui: &settings::model::CommonUi,
) -> Result<(toolkit::Theme, settings::model::CommonUi), String> {
    use settings::view::View;
    let lost = snapshot["state"]["lost"] == true;
    let raw = if lost && snapshot["state"]["accepted_values"].is_object() {
        &snapshot["state"]["accepted_values"]
    } else {
        &snapshot["state"]["values"]
    };
    // The first snapshot, before the session worker has published anything:
    // the theme file is the whole base, and a local choice applies over it.
    if !raw.is_object() {
        return Ok((file.clone(), last_ui.clone()));
    }
    let values: settings::registry::Values =
        serde_json::from_value(raw.clone()).map_err(|e| e.to_string())?;
    let look = settings::view::Look::of(&values);
    let theme = toolkit::session_look::session_theme(
        // Active values (notably keys) clear on loss; appearance alone keeps
        // the separately retained accepted snapshot, also on new outputs.
        if lost && values.is_empty() {
            None
        } else {
            Some(&look)
        },
        Some(app),
        look.appearance.source.is_some(),
        file,
        last_ui,
    );
    let ui = if lost {
        last_ui.clone()
    } else {
        toolkit::session_look::ui(&look, Some(app))
    };
    Ok((theme, ui))
}
pub fn install_session_choice(
    ctx: &egui::Context,
    snapshot: &Value,
    app: &str,
    file: &toolkit::Theme,
    last_ui: &settings::model::CommonUi,
    choice: &Value,
) -> Result<settings::model::CommonUi, String> {
    checked_session_choice(ctx, snapshot, app, file, last_ui, choice).map_err(|e| e.to_string())
}
pub(crate) fn checked_session_choice(
    ctx: &egui::Context,
    snapshot: &Value,
    app: &str,
    file: &toolkit::Theme,
    last_ui: &settings::model::CommonUi,
    choice: &Value,
) -> Result<settings::model::CommonUi, crate::native_theme::Failure> {
    use crate::native_theme::Failure;
    let (base, ui) = session_base(snapshot, app, file, last_ui).map_err(Failure::Adapter)?;
    let empty = serde_json::json!({});
    let choice = if choice.is_null() { &empty } else { choice };
    let theme = base
        .with_choice(&crate::native_theme::choice(choice).map_err(Failure::Argument)?)
        .map_err(Failure::from)?;
    install_theme(ctx, &theme).map_err(Failure::Adapter)?;
    remember_sidebar_geometry(ctx, snapshot);
    ctx.data_mut(|d| {
        d.remove::<Value>(local_choice_key());
    });
    Ok(ui)
}
/// The scheme's own terminal palette (`families.terminal.<scheme>.<mode>`) as
/// `terminal.background`, `terminal.foreground` and `terminal.ansi.0`..`15`.
/// A scheme without one adds nothing, and the terminal keeps its fallbacks.
pub(crate) fn terminal_colours(
    colours: &mut std::collections::BTreeMap<String, Color32>,
    terminal: Option<&design::compat::Terminal>,
) {
    let Some(terminal) = terminal else { return };
    let hex = |text: &str| {
        design::Colour8::from_hex(text).map(|c| Color32::from_rgb(c.0[0], c.0[1], c.0[2]))
    };
    for (name, text) in [
        ("terminal.background", &terminal.background),
        ("terminal.foreground", &terminal.foreground),
    ] {
        if let Some(colour) = hex(text) {
            colours.insert(name.into(), colour);
        }
    }
    for (index, text) in terminal.ansi.iter().enumerate() {
        if let Some(colour) = hex(text) {
            colours.insert(format!("terminal.ansi.{index}"), colour);
        }
    }
}

/// Foreground, background and the sixteen ANSI colours, as RGB.
pub(crate) type TerminalPalette = ([u8; 3], [u8; 3], [[u8; 3]; 16]);

/// The terminal palette from the installed design, or `None` when the
/// scheme has none.
pub(crate) fn terminal_palette(ctx: &egui::Context) -> Option<TerminalPalette> {
    let rgb = |name: &str| colour(ctx, name).map(|c| [c.r(), c.g(), c.b()]);
    let mut ansi = [[0; 3]; 16];
    for (index, slot) in ansi.iter_mut().enumerate() {
        *slot = rgb(&format!("terminal.ansi.{index}"))?;
    }
    Some((
        rgb("terminal.foreground")?,
        rgb("terminal.background")?,
        ansi,
    ))
}

pub(crate) fn theme_installed(ctx: &egui::Context, theme: &toolkit::Theme) -> bool {
    // Both writers of the resolved theme run toolkit::install before recording
    // it. Toolkit tracks the result of loading the optional faces separately.
    let key = egui::util::id_type_map::RawKey::new::<toolkit::Theme>(egui::Id::unique(
        "viu-resolved-theme",
    ));
    ctx.data(|d| {
        d.get_temp_raw(key)
            .and_then(|value| value.downcast_ref::<toolkit::Theme>())
            == Some(theme)
    })
}

/// Every colour role of the installed palette, by name.
fn palette_colours(
    palette: &toolkit::chrome::Palette,
) -> std::collections::BTreeMap<String, Color32> {
    toolkit::chrome::Palette::ROLES
        .iter()
        .filter_map(|role| Some(((*role).to_owned(), palette.get(role)?)))
        .collect()
}

pub fn install_theme(ctx: &egui::Context, theme: &toolkit::Theme) -> Result<(), String> {
    crate::design_validation::observe(ctx, theme);
    toolkit::install(ctx, theme);
    let editor_palette = editor::Palette::from_theme(theme);
    // Normal clients have the same presentation in debug and release builds.
    // Fractional spacing is valid; egui's development overlay is opt-in.
    #[cfg(debug_assertions)]
    for theme in [egui::Theme::Light, egui::Theme::Dark] {
        ctx.style_mut_of(theme, |style| style.debug.show_unaligned = false);
    }
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("viu-session-theme"), theme.clone()));
    let chrome = toolkit::chrome::Chrome::of(ctx);
    let mut colours = palette_colours(&chrome.palette);
    accent_button_colours(&mut colours, theme);
    terminal_colours(&mut colours, theme.dictionary().terminal.as_ref());
    colours.insert("sidebar".into(), sidebar_colour(theme));
    for role in ["panel.background", "panel.foreground"] {
        colours.insert(role.into(), scene_colour(theme, role).unwrap());
    }
    colours.insert("editor.background".into(), editor_palette.background);
    colours.insert(
        "editor.light-background".into(),
        editor::Palette::from_theme(toolkit::content::light_theme()).background,
    );
    let m = chrome.metrics;
    ctx.data_mut(|d| {
        d.insert_temp(
            egui::Id::unique("viu-design-roles"),
            std::sync::Arc::new(toolkit::style::roles(theme)),
        );
        d.insert_temp(egui::Id::unique("viu-resolved-theme"), theme.clone());
        forget_text_themes(d);
        d.insert_temp(egui::Id::unique("viu-gold-editor-palette"), editor_palette);
        d.insert_temp(egui::Id::unique("viu-gold-fonts"), true);
        d.insert_temp(
            egui::Id::unique("viu-design-colours"),
            std::sync::Arc::new(colours),
        );
        d.insert_temp(
            egui::Id::unique("viu-window-metrics"),
            crate::window_frame::Metrics {
                height: m.title_bar_height,
                caption_width: m.caption_width,
                caption_glyph: m.caption_glyph,
                title_size: m.title_size,
                resize_edge: m.resize_edge,
                resize_corner: m.resize_corner,
            },
        );
    });
    crate::icons::install_style(
        ctx,
        toolkit::icons::stroke_width(theme),
        chrome.style.icon_mask.0,
    );
    Ok(())
}

/// A window choice overlays the live session theme, as in gold clients.
pub fn local_mode(ctx: &egui::Context, name: &str) -> Result<(), String> {
    let mode = match name {
        "dark" => design::Mode::Dark,
        "light" => design::Mode::Light,
        _ => return Err("invalid local mode".into()),
    };
    local_choice(ctx, &serde_json::json!({"mode":mode.name()}))
}
pub fn local_choice(ctx: &egui::Context, value: &Value) -> Result<(), String> {
    let key = local_choice_key();
    if ctx.data(|d| d.get_temp::<Value>(key)).as_ref() == Some(value) {
        return Ok(());
    }
    let choice = toolkit::theme::Choice {
        scheme: value["theme"].as_str().and_then(design::Scheme::from_name),
        mode: value["mode"].as_str().and_then(design::Mode::from_name),
        style: value["style"].as_str().map(design::Style::from_name),
        decorations: value["decorations"]
            .as_str()
            .and_then(design::RequestedDecorations::from_name),
        captions: value["captions"]
            .as_str()
            .and_then(design::CaptionSide::from_name),
    };
    let theme = ctx
        .data(|d| d.get_temp::<toolkit::Theme>(egui::Id::unique("viu-session-theme")))
        .unwrap_or_else(toolkit::Theme::load);
    let theme = theme.with_choice(&choice).map_err(|e| e.to_string())?;
    crate::design_validation::observe(ctx, &theme);
    toolkit::install(ctx, &theme);
    let palette = editor::Palette::from_theme(&theme);
    let chrome = toolkit::chrome::Chrome::of(ctx);
    let mut colours = palette_colours(&chrome.palette);
    accent_button_colours(&mut colours, &theme);
    terminal_colours(&mut colours, theme.dictionary().terminal.as_ref());
    colours.insert("sidebar".into(), sidebar_colour(&theme));
    for role in ["panel.background", "panel.foreground"] {
        colours.insert(role.into(), scene_colour(&theme, role).unwrap());
    }
    colours.insert("editor.background".into(), palette.background);
    colours.insert(
        "editor.light-background".into(),
        editor::Palette::from_theme(toolkit::content::light_theme()).background,
    );
    ctx.data_mut(|d| {
        d.insert_temp(key, value.clone());
        d.insert_temp(
            egui::Id::unique("viu-design-roles"),
            std::sync::Arc::new(toolkit::style::roles(&theme)),
        );
        d.insert_temp(egui::Id::unique("viu-resolved-theme"), theme);
        forget_text_themes(d);
        d.insert_temp(egui::Id::unique("viu-gold-editor-palette"), palette);
        d.insert_temp(
            egui::Id::unique("viu-design-colours"),
            std::sync::Arc::new(colours),
        );
    });
    Ok(())
}
pub fn apply(ctx: &egui::Context, description: &Value, accent: [u8; 3]) {
    let mut style = egui::Style {
        visuals: if description["mode"] == "light" {
            egui::Visuals::light()
        } else {
            egui::Visuals::dark()
        },
        ..Default::default()
    };
    let body = description["body"]
        .as_f64()
        .unwrap_or(14.666667)
        .clamp(8.0, 36.0) as f32;
    for (text, size, family) in [
        (TextStyle::Body, body, FontFamily::Proportional),
        (TextStyle::Button, body, FontFamily::Proportional),
        (TextStyle::Small, 12.0, FontFamily::Proportional),
        (TextStyle::Heading, body * 1.35, FontFamily::Proportional),
        (TextStyle::Monospace, body, FontFamily::Monospace),
    ] {
        style.text_styles.insert(text, FontId::new(size, family));
    }
    let sizes = toolkit::chrome::Chrome::of(ctx).style;
    style.spacing.item_spacing = egui::vec2(sizes.space_snug as f32, sizes.space_sm as f32);
    style.spacing.interact_size.y = sizes.control_small as f32;
    style.visuals.selection.bg_fill = Color32::from_rgb(accent[0], accent[1], accent[2]);
    style.visuals.selection.stroke = egui::Stroke::new(1.0, Color32::WHITE);
    let theme = if description["mode"] == "light" {
        egui::Theme::Light
    } else {
        egui::Theme::Dark
    };
    ctx.set_theme(theme);
    ctx.set_style_of(theme, style);
}

/// Resolve before committing a scene update so a bad design leaves the live
/// model, geometry and style intact.
pub fn resolve(description: &Value) -> Result<ResolvedAppearance, String> {
    crate::design_style::resolve(description)
}

pub fn install_style(ctx: &egui::Context, description: &Value, appearance: ResolvedAppearance) {
    let editor_palette = editor::Palette::from_theme(&appearance.roles);
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("viu-gold-fonts"), false));
    crate::fonts::install(ctx, appearance.body_weight, appearance.heading_weight);
    crate::icons::install_style(ctx, appearance.icon_stroke, appearance.icon_mask);
    let theme = if description["mode"] == "light" {
        egui::Theme::Light
    } else {
        egui::Theme::Dark
    };
    let style = appearance.style.clone();
    ctx.data_mut(|d| {
        d.insert_temp(
            egui::Id::unique("viu-design-roles"),
            std::sync::Arc::new(appearance.roles),
        );
        d.insert_temp(egui::Id::unique("viu-gold-editor-palette"), editor_palette);
        d.insert_temp(egui::Id::unique("viu-window-metrics"), appearance.frame);
        d.insert_temp(
            egui::Id::unique("viu-design-colours"),
            std::sync::Arc::new(appearance.colours),
        )
    });
    ctx.set_theme(theme);
    ctx.set_style_of(egui::Theme::Light, style.clone());
    ctx.set_style_of(egui::Theme::Dark, style);
}

pub fn theme_choice(value: &Value) -> Result<toolkit::theme::Choice, String> {
    let mut choice = toolkit::theme::Choice::default();
    if value.is_null() {
        return Ok(choice);
    }
    let fields = value.as_object().ok_or("theme choice must be an object")?;
    for (key, value) in fields {
        if value.is_null() {
            continue;
        }
        let name = value
            .as_str()
            .ok_or("theme choice axes must be names or null")?;
        match key.as_str() {
            "scheme" => {
                choice.scheme = Some(design::Scheme::from_name(name).ok_or("unknown scheme")?)
            }
            "mode" => choice.mode = Some(design::Mode::from_name(name).ok_or("unknown mode")?),
            "style" => {
                choice.style = Some(if name == "own" {
                    None
                } else {
                    Some(design::Style::from_name(name).ok_or("unknown style")?)
                })
            }
            "decorations" => {
                choice.decorations = Some(
                    design::RequestedDecorations::from_name(name).ok_or("unknown decorations")?,
                )
            }
            "captions" => choice.captions = Some(design::CaptionSide::resolve(name)),
            _ => return Err("unknown theme choice axis".into()),
        }
    }
    Ok(choice)
}
