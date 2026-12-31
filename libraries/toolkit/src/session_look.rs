// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The session's look as settingsd holds it, turned into a [`Theme`]. Pure:
//! no Bus and no I/O. The app reads the desktop profile (for example with
//! `settings::follow::Follower`) and hands its appearance here.
//!
//! The appearance names the embedded design's scheme, style, mode and
//! contrast, and the framing (decorations, caption side). When it names a
//! design package of its own (`source`), or a name this build does not know,
//! the app's session design stands. `theme_or` still applies the independent
//! framing and font choices, so a newer or custom desktop never breaks an older app.
//!
//! Key space v2's follower view, [`settings::view::Look`], is drawn by
//! [`look`] and [`look_or`] in R5's order: the axes (the app's overrides,
//! the resolved mode), the compile with the accent and the derived scheme's
//! tints, `design::geometry` (roundness, density), the font choices, then
//! the session's `tune.*`, which beat the geometry they override. Apps
//! following the profile draw through [`follow_look`]. The format-4 entry
//! points ([`theme`], [`theme_or`], [`follow`]) remain for the tests that
//! hold the v2 look to today's theme.
use crate::theme::{Overlay, Theme};
use design::{
    CaptionSide, Contrast, DesignContext, Mode, RequestedDecorations as Decorations, Scheme, Style,
};
use settings::model::Appearance;
use settings::view::{Framing, Look};

/// The theme `appearance` describes, or `None` when this build cannot draw
/// it (a design package of its own, or an unknown name): keep the session
/// theme then.
pub fn theme(appearance: &Appearance) -> Option<Theme> {
    if appearance.source.is_some() {
        return None;
    }
    let style = match &appearance.style {
        None => None,
        Some(name) => Some(Style::from_name(name)?),
    };
    let context = DesignContext {
        role_tints: design::role_tint::Controls::new(appearance.ink_tint, appearance.border_tint)?,
        scheme: Scheme::from_name(&appearance.scheme)?,
        mode: Mode::from_name(&appearance.mode)?,
        contrast: Contrast::from_name(&appearance.contrast)?,
        style,
        ..DesignContext::default()
    };
    let decorations = Decorations::from_name(&appearance.decorations)?;
    let captions = CaptionSide::resolve(&appearance.caption_side);
    // The icon and type choices ride on the theme, so every app that installs
    // this look draws with them; a choice left unset keeps the design's value.
    Theme::for_context(context)
        .framed(decorations, captions)
        .with_menus(
            design::MenuStyle::resolve(&appearance.menu_style),
            design::MenuSide::resolve(&appearance.menu_side),
        )
        .with_band(band(appearance))
        .with_overlay(Overlay::from_appearance(appearance))
        .ok()
}

/// [`theme`], or the session's design with the profile's framing when the
/// appearance cannot be drawn.
pub fn theme_or(appearance: &Appearance, session: &Theme) -> Theme {
    follow(appearance, false, session)
}

/// Follow a summary's appearance. Summaries omit the source itself, so the
/// separate `custom_source` flag keeps the file's design while applying the
/// profile's framing, menus, band and font choices.
pub fn follow(appearance: &Appearance, custom_source: bool, session: &Theme) -> Theme {
    let selected = if custom_source {
        None
    } else {
        theme(appearance)
    };
    selected.unwrap_or_else(|| {
        // Framing is independent of the design package: an unsupported
        // source must still follow the session's requested decorations.
        let selected = Overlay::from_appearance(appearance);
        let mut overlay = session.overlay().clone();
        overlay.weight = selected.weight;
        overlay.size = selected.size;
        session
            .clone()
            .framed(
                Decorations::from_name(&appearance.decorations)
                    .unwrap_or(session.requested_decorations()),
                CaptionSide::resolve(&appearance.caption_side),
            )
            .with_menus(
                design::MenuStyle::resolve(&appearance.menu_style),
                design::MenuSide::resolve(&appearance.menu_side),
            )
            .with_band(band(appearance))
            .with_overlay(overlay)
            .expect("the session's style overlay is already valid")
    })
}

pub fn band(appearance: &Appearance) -> design::title_band::Settings {
    design::title_band::Settings::from_names(
        &appearance.title_align,
        &appearance.actions_align,
        &appearance.actions_place,
        &appearance.window_style,
    )
}

/// The title band `framing` names.
pub fn band_of(framing: &Framing) -> design::title_band::Settings {
    design::title_band::Settings::from_names(
        &framing.title_align,
        &framing.actions_align,
        &framing.actions_place,
        &framing.style,
    )
}

/// The theme `look` describes for `app` (`None` is the desktop), or `None`
/// when this build cannot draw it (a design source of its own, or a name
/// it does not know): keep the session theme then ([`look_or`]).
pub fn look(look: &Look, app: Option<&str>) -> Option<Theme> {
    let appearance = &look.appearance;
    if appearance.source.is_some() {
        return None;
    }
    // R5 step 1: the axes, an app's overrides over the desktop's.
    let overlay = app.and_then(|id| look.apps.0.get(id));
    let scheme = overlay
        .and_then(|o| o.scheme.as_deref())
        .unwrap_or(&appearance.scheme);
    let scheme = Scheme::from_name(scheme)?;
    let mode = match overlay.and_then(|o| o.mode.as_deref()) {
        Some(name) => Mode::from_name(name)?,
        None => Mode::from_name(look.mode().0.name())?,
    };
    // A requested high contrast cannot be cancelled by an app.
    let contrast = match overlay.and_then(|o| o.contrast.as_deref()) {
        Some(name) if appearance.contrast != "high" => name,
        _ => &appearance.contrast,
    };
    let style = Some(design::form::Form::from_name(&appearance.form)?.style());
    // Step 2: resolve the family, then compile its live tint in for_context.
    // Retired wire tint/accent fields cannot override the family's seeds.
    let context = DesignContext {
        scheme,
        mode,
        contrast: Contrast::from_name(contrast)?,
        style,
        // The app axis, as resolution's `look_context` passes it. The
        // embedded design claims no app axis, so today this compiles as no
        // app; a design that claims it is a source of its own, which this
        // build does not draw (above).
        app: app.map(str::to_owned),
        ..DesignContext::default()
    };
    let context = theme::session_context::colours(context, appearance)?;
    let framing = &look.framing;
    let decorations = Decorations::from_name(&framing.decorations)?;
    let theme = Theme::for_context(context)
        .framed(decorations, CaptionSide::resolve(&framing.caption_side))
        .with_menus(
            design::MenuStyle::resolve(&framing.menu_style),
            design::MenuSide::resolve(&framing.menu_side),
        )
        .with_band(band_of(framing))
        .with_ui(ui(look, app));
    Some(lay(theme, fonts(look), look))
}

/// [`look`], or, when the look cannot be drawn, the session's design with
/// everything else the look says, built as [`look`] builds it: the framing,
/// menus and band, the ui (text scale, motion, density), the font choices,
/// the geometry and the tunes, laid over the session's own style.
pub fn look_or(look: &Look, app: Option<&str>, session: &Theme) -> Theme {
    self::look(look, app).unwrap_or_else(|| {
        let framing = &look.framing;
        let theme = session
            .clone()
            .framed(
                Decorations::from_name(&framing.decorations)
                    .unwrap_or(session.requested_decorations()),
                CaptionSide::resolve(&framing.caption_side),
            )
            .with_menus(
                design::MenuStyle::resolve(&framing.menu_style),
                design::MenuSide::resolve(&framing.menu_side),
            )
            .with_band(band_of(framing))
            .with_ui(ui(look, app));
        // The session's own style and chrome overrides stay beneath the
        // look's geometry and tunes.
        let mut base = fonts(look);
        base.style = session.overlay().style.clone();
        base.chrome = session.overlay().chrome.clone();
        base.reduced_motion = session.overlay().reduced_motion;
        lay(theme, base, look)
    })
}

/// The session's design with the look's framing, menus, band and font
/// choices, and nothing else: what a profile that names a design source of
/// its own keeps. A font choice the overlay refuses (the look is Bus data)
/// leaves the session's own font: it never panics.
pub fn framed_session(look: &Look, session: &Theme) -> Theme {
    let selected = fonts(look);
    let mut overlay = session.overlay().clone();
    overlay.weight = selected.weight;
    overlay.size = selected.size;
    let framing = &look.framing;
    let framed = session
        .clone()
        .framed(
            Decorations::from_name(&framing.decorations).unwrap_or(session.requested_decorations()),
            CaptionSide::resolve(&framing.caption_side),
        )
        .with_menus(
            design::MenuStyle::resolve(&framing.menu_style),
            design::MenuSide::resolve(&framing.menu_side),
        )
        .with_band(band_of(framing));
    framed.clone().with_overlay(overlay).unwrap_or(framed)
}

/// What an app following the profile draws (`settings::follow`): `look`
/// for `app` over its `session` design, or, when the profile names a design
/// source of its own (`custom_source`), the session design with the look's
/// framing and font choices. Either way with the look's ui ([`ui`]).
pub fn follow_look(look: &Look, app: Option<&str>, custom_source: bool, session: &Theme) -> Theme {
    let mut theme = if custom_source {
        framed_session(look, session).with_ui(ui(look, app))
    } else {
        look_or(look, app, session)
    };
    theme.1 = crate::menu::NarrowForm::from_name(&look.narrow_form);
    theme
}

/// The one call a shell makes for its session theme: [`follow_look`] while
/// it holds settingsd's `look`, else its theme `file` with the ui it last
/// followed (`last_ui`). The ui is applied exactly once either way.
pub fn session_theme(
    look: Option<&Look>,
    app: Option<&str>,
    custom_source: bool,
    file: &Theme,
    last_ui: &settings::model::CommonUi,
) -> Theme {
    match look {
        Some(look) => follow_look(look, app, custom_source, file),
        None => file.clone().with_ui(last_ui.clone()),
    }
}

/// R5 step 7 for `app`, and the density step's multiplier, which
/// `ui_scale` lays over the legacy lengths (step 2a's density half, until
/// the toolkit applies the step itself). It is the only place the density
/// scales them: [`lay`] sets no legacy length.
pub fn ui(look: &Look, app: Option<&str>) -> settings::model::CommonUi {
    let overlay = app.and_then(|id| look.apps.0.get(id));
    settings::model::CommonUi {
        density: look.appearance.density.multiplier(),
        text_scale: overlay
            .and_then(|o| o.text_scale)
            .unwrap_or(look.text_scale),
        reduced_motion: look.reduced_motion,
    }
}

fn fonts(look: &Look) -> Overlay {
    let a = &look.appearance;
    Overlay::from_choices(
        a.icon_stroke,
        a.font_family.as_deref(),
        a.font_weight,
        a.font_size,
        a.mono_family.as_deref(),
    )
}

/// The geometry's tokens over `raw` (R5 step 2a): the roundness preset's
/// radii and the density's new `spacing_*` and `header_padding_*` tokens,
/// as the tokens that differ from `raw`. No legacy length: `ui_scale`
/// scales those by the density's multiplier ([`ui`]), exactly as
/// `design::geometry::legacy_lengths` would.
fn geometry_tokens(
    look: &Look,
    raw: design::ResolvedStyle,
) -> std::collections::BTreeMap<String, design::StyleValueSource> {
    let geometry = look.geometry();
    let shaped = design::geometry::spacing(
        design::geometry::round(raw, geometry.roundness),
        geometry.density,
    );
    let before = raw.values();
    shaped
        .values()
        .into_iter()
        .filter(|(name, value)| before.get(name) != Some(value))
        .collect()
}

fn warn_skipped_tune(name: &str, reason: &str) {
    static SEEN: std::sync::OnceLock<std::sync::Mutex<std::collections::BTreeSet<String>>> =
        std::sync::OnceLock::new();
    let mut seen = SEEN
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if seen.contains(name) || seen.len() >= 1024 {
        return;
    }
    seen.insert(name.to_owned());
    logging::warn!(tune = name, reason, "session look: skipping tune");
}

/// The session's tunes (R5 step 4) as overlay entries, filtered to the
/// tunes this build knows and accepts. Unknown or invalid tunes are skipped
/// individually and logged once per name, never discarding the rest.
fn tunes(look: &Look) -> Overlay {
    let usable = settings::registry::usable_tunes(
        look.tune
            .0
            .iter()
            .map(|(name, value)| (name.as_str(), value)),
    );
    for (name, error) in &usable.skipped {
        warn_skipped_tune(name, &format!("{}: {}", error.code, error.message));
    }
    let mut overlay = Overlay::default();
    overlay.style = usable.style();
    for (name, value) in &usable.accepted {
        if let Some(role) = name.strip_prefix("chrome.") {
            let Some(colour) = value
                .as_str()
                .and_then(|hex| design::parse_legacy_v0_hex_colour(hex).ok())
            else {
                continue;
            };
            overlay
                .chrome
                .insert(role.to_owned(), design::family::style::StyleColour(colour));
        }
    }
    overlay
}

/// `theme` with `base` (the font choices, and any overrides beneath the
/// look), then the geometry over `theme`'s style, then the tunes, which
/// beat the geometry. Unknown or invalid tunes are skipped individually; if
/// the combined style overlay still fails a cross-token constraint, each
/// tune is applied on its own so only the offending one is skipped.
fn lay(theme: Theme, base: Overlay, look: &Look) -> Theme {
    let mut geometry = base.clone();
    geometry
        .style
        .extend(geometry_tokens(look, theme.raw_style()));
    let tunes = tunes(look);
    let mut tuned = geometry.clone();
    tuned.style.extend(tunes.style.clone());
    tuned.chrome.extend(tunes.chrome.clone());
    if let Ok(laid) = theme.clone().with_overlay(tuned) {
        return laid;
    }
    let mut current = if theme.clone().with_overlay(geometry.clone()).is_ok() {
        geometry
    } else if theme.clone().with_overlay(base.clone()).is_ok() {
        base
    } else {
        Overlay::default()
    };
    for (token, value) in tunes.style {
        let mut trial = current.clone();
        trial.style.insert(token.clone(), value.clone());
        match theme.clone().with_overlay(trial) {
            Ok(_) => {
                current.style.insert(token, value);
            }
            Err(error) => {
                warn_skipped_tune(&format!("style.{token}"), &error.to_string());
            }
        }
    }
    for (role, colour) in tunes.chrome {
        let mut trial = current.clone();
        trial.chrome.insert(role.clone(), colour);
        match theme.clone().with_overlay(trial) {
            Ok(_) => {
                current.chrome.insert(role, colour);
            }
            Err(error) => {
                warn_skipped_tune(&format!("chrome.{role}"), &error.to_string());
            }
        }
    }
    theme.clone().with_overlay(current).unwrap_or(theme)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_corner_style_updates_fields_and_client_mask_on_the_same_context() {
        use settings::view::View;
        let ctx = egui::Context::default();
        for scheme in ["breeze", "mix"] {
            for roundness in ["round", "square", "round"] {
                let values = std::collections::BTreeMap::from([
                    ("appearance.scheme".into(), scheme.into()),
                    ("appearance.roundness".into(), roundness.into()),
                    ("window.decorations".into(), "csd".into()),
                ]);
                let theme = look(&Look::of(&values), None).unwrap();
                crate::install(&ctx, &theme);
                let rounded = roundness == "round";
                assert_eq!(crate::field::Style::of(&ctx).radius > 0, rounded);
                assert_eq!(crate::chrome::Chrome::of(&ctx).frame.radius > 0.0, rounded);
            }
        }
    }

    fn appearance(scheme: &str) -> Appearance {
        Appearance {
            scheme: scheme.into(),
            ..Appearance::default()
        }
    }

    #[test]
    fn every_axis_reaches_the_theme() {
        let a = Appearance {
            ink_tint: 0.0,
            border_tint: 0.0,
            scheme: "forest".into(),
            style: Some("pro".into()),
            mode: "light".into(),
            contrast: "high".into(),
            decorations: "ssd".into(),
            caption_side: "left".into(),
            window_style: "win11".into(),
            menu_style: "titlebar".into(),
            menu_side: "right".into(),
            title_align: "auto".into(),
            actions_align: "right".into(),
            actions_place: "row".into(),
            icon_stroke: None,
            font_family: None,
            font_weight: None,
            font_size: None,
            mono_family: None,
            source: None,
        };
        let theme = theme(&a).expect("drawable");
        assert_eq!(theme.scheme(), Scheme::Forest);
        assert_eq!(theme.style_axis(), Some(Style::Pro));
        assert_eq!(theme.mode(), Mode::Light);
        assert_eq!(theme.contrast(), Contrast::High);
        assert_eq!(theme.decorations(), design::Decorations::Server);
        assert_eq!(theme.captions(), CaptionSide::Left);
        assert_eq!(theme.menu_style(), design::MenuStyle::Titlebar);
        assert_eq!(theme.menu_side(), design::MenuSide::Right);
    }

    #[test]
    fn unsupported_designs_still_follow_the_session_framing() {
        let appearance = Appearance {
            source: Some("{}".into()),
            decorations: "ssd".into(),
            ..Appearance::default()
        };
        let session = Theme::embedded();
        let framed = theme_or(&appearance, &session);
        assert_eq!(framed.dictionary(), session.dictionary());
        assert_eq!(framed.decorations(), design::Decorations::Server);
    }

    #[test]
    fn a_font_size_reaches_the_overlay_only_in_range() {
        use crate::theme::Overlay;
        let sized = |size: f64| Appearance {
            font_size: Some(size),
            ..Appearance::default()
        };
        assert_eq!(Overlay::from_appearance(&sized(14.0)).size, Some(14.0));
        assert_eq!(Overlay::from_appearance(&sized(30.0)).size, None);
        assert_eq!(Overlay::from_appearance(&Appearance::default()).size, None);
    }

    #[test]
    fn the_retired_format_four_default_selects_mono() {
        let theme = theme(&Appearance::default()).expect("drawable");
        assert_eq!(theme.scheme(), Scheme::Mono);
        assert_eq!(theme.mode(), Mode::Dark);
    }

    #[test]
    fn unknown_names_and_own_packages_keep_the_session_theme() {
        let session = Theme::for_context(DesignContext {
            scheme: Scheme::Ocean,
            ..DesignContext::default()
        });
        for a in [
            appearance("no-such-scheme"),
            Appearance {
                style: Some("no-such-style".into()),
                ..appearance("forest")
            },
            Appearance {
                source: Some("{}".into()),
                ..appearance("forest")
            },
        ] {
            assert!(theme(&a).is_none(), "{a:?}");
            assert_eq!(theme_or(&a, &session).scheme(), Scheme::Ocean);
        }
    }

    #[test]
    fn font_choices_survive_an_unsupported_design() {
        let session = Theme::embedded()
            .with_overlay(Overlay {
                reduced_motion: true,
                ..Default::default()
            })
            .unwrap();
        for mut appearance in [
            appearance("no-such-scheme"),
            Appearance {
                source: Some("{}".into()),
                ..Appearance::default()
            },
        ] {
            appearance.font_weight = Some(700);
            appearance.font_size = Some(18.0);
            let chosen = theme_or(&appearance, &session);
            assert_eq!(chosen.overlay().weight, Some(700));
            assert_eq!(chosen.overlay().size, Some(18.0));
            assert!(chosen.overlay().reduced_motion);
        }
    }

    #[test]
    fn summary_source_flag_preserves_design_and_file_overlay() {
        let session = Theme::for_context(DesignContext {
            scheme: Scheme::Ocean,
            mode: Mode::Light,
            ..Default::default()
        })
        .with_overlay(Overlay {
            reduced_motion: true,
            stroke: Some(3.0),
            ..Default::default()
        })
        .unwrap();
        for (weight, size) in [(None, None), (Some(700), Some(18.0))] {
            let appearance = Appearance {
                scheme: "forest".into(),
                font_weight: weight,
                font_size: size,
                ..Default::default()
            };
            for custom_source in [false, true] {
                let chosen = follow(&appearance, custom_source, &session);
                let expected = if custom_source {
                    session.clone()
                } else {
                    theme(&appearance).unwrap()
                };
                assert_eq!(chosen.dictionary(), expected.dictionary());
                assert_eq!(chosen.context(), expected.context());
                assert_eq!(chosen.overlay().weight, weight);
                assert_eq!(chosen.overlay().size, size.map(|v| v as f32));
                assert_eq!(chosen.overlay().stroke, expected.overlay().stroke);
                assert_eq!(
                    chosen.overlay().reduced_motion,
                    expected.overlay().reduced_motion
                );
            }
        }
    }

    #[test]
    fn unset_choices_leave_the_design_alone() {
        let plain = theme(&appearance("forest")).unwrap();
        assert_eq!(plain.overlay(), &Overlay::default());
        assert_eq!(
            crate::icons::stroke_width(&plain),
            crate::icons::stroke_width(&Theme::for_context(DesignContext {
                scheme: Scheme::Forest,
                ..DesignContext::default()
            })),
        );
    }

    #[test]
    fn a_chosen_stroke_and_weight_reach_the_theme() {
        let a = Appearance {
            icon_stroke: Some(2.5),
            font_weight: Some(500),
            ..appearance("forest")
        };
        let theme = theme(&a).unwrap();
        assert_eq!(crate::icons::stroke_width(&theme), 2.5);
        assert_eq!(theme.overlay().weight, Some(500));
    }

    fn look_of(changes: &[(&str, serde_json::Value)]) -> Look {
        use settings::view::View;
        let changes = changes
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect();
        let values =
            settings::registry::apply(&settings::registry::Values::new(), &changes, &[]).unwrap();
        Look::of(&values)
    }

    #[test]
    fn checker_matches_application_geometry_with_old_and_invalid_tunes() {
        use settings::view::View;
        for step in design::geometry::Density::ALL {
            let values = settings::registry::Values::from([
                ("appearance.density".into(), step.name().into()),
                ("appearance.roundness".into(), "square".into()),
                ("tune.style.collection_row".into(), 34.into()),
                ("tune.style.control".into(), 0.into()),
                ("tune.style.space_md".into(), 9.into()),
            ]);
            let app = look(&Look::of(&values), None).unwrap().style();
            let keys = [
                "collection_row",
                "row",
                "control",
                "space_md",
                "control_radius",
            ]
            .map(String::from);
            let answer =
                settings::resolve::values::sizes(&values, settings::EMBEDDED_DEFAULT_SOURCE, &keys)
                    .unwrap();
            assert_eq!(app.row, design::geometry::even(34. * step.multiplier()));
            assert_eq!(answer["collection_row"], app.row);
            assert_eq!(answer["row"], app.row);
            assert_eq!(answer["control"], app.control);
            assert_eq!(answer["space_md"], app.space_md);
            assert_eq!(answer["control_radius"], f64::from(app.control_radius));
        }
    }

    #[test]
    fn the_default_look_is_mono_and_round() {
        let theme = look(&look_of(&[]), None).expect("drawable");
        assert_eq!(theme.scheme(), Scheme::Mono);
        assert_eq!(theme.mode(), Mode::Dark);
        let style = theme.style();
        let [_, xs, s, m, _, xl] = design::geometry::Roundness::Round.radii();
        assert_eq!(
            (
                style.radius_sm,
                style.radius,
                style.radius_lg,
                style.radius_pill
            ),
            (xs, s, m, xl)
        );
        assert_eq!(theme.ui().density, 1.0);
    }

    /// The tokens the geometry may set: the six COSMIC radii, the legacy
    /// radii they drive, the ten spacing tokens and the header padding.
    const GEOMETRY_TOKENS: &[&str] = &[
        "radius_0",
        "radius_xs",
        "radius_s",
        "radius_m",
        "radius_l",
        "radius_xl",
        "radius_sm",
        "radius",
        "radius_lg",
        "control_radius",
        "radius_pill",
        "spacing_none",
        "spacing_xxxs",
        "spacing_xxs",
        "spacing_xs",
        "spacing_s",
        "spacing_m",
        "spacing_l",
        "spacing_xl",
        "spacing_xxl",
        "spacing_xxxl",
        "header_padding_top",
        "header_padding_right",
        "header_padding_bottom",
        "header_padding_left",
    ];

    /// The tokens of `a` and `b` that differ, by name.
    fn changed(a: design::ResolvedStyle, b: design::ResolvedStyle) -> Vec<String> {
        let (a, b) = (a.values(), b.values());
        a.keys()
            .filter(|k| a.get(*k) != b.get(*k))
            .cloned()
            .collect()
    }

    /// Under an authored scheme at the defaults (accent `auto`, `round`,
    /// `comfortable`), for every style, the look draws today's design, and
    /// today's style but for geometry tokens only (F2: "the same look
    /// except corner radii"), with the radii exactly the `round` preset.
    #[test]
    #[ignore = "slow: nightly"]
    fn slow_nightly_an_authored_scheme_at_the_defaults_is_today_s_theme_but_for_radii() {
        let [r0, xs, s, m, l, xl] = design::geometry::Roundness::Round.radii();
        let styles = [Some(Style::Adwaita)];
        for style in styles {
            for scheme in Scheme::REVISION_ONE {
                let mut a = appearance(scheme.name());
                a.style = style.map(|s| s.name().to_owned());
                let today = theme(&a).unwrap();
                let changes: Vec<(&str, serde_json::Value)> =
                    vec![("appearance.scheme", scheme.name().into())];
                let next = look(&look_of(&changes), None).expect("drawable");
                let case = format!("{scheme:?} {style:?}");
                assert_eq!(next.dictionary(), today.dictionary(), "{case}");
                assert_eq!(next.accent(), today.accent(), "{case}");
                let (old, new) = (today.style(), next.style());
                for token in changed(old, new) {
                    assert!(GEOMETRY_TOKENS.contains(&token.as_str()), "{case}: {token}");
                }
                assert_eq!(
                    [
                        new.radius_0,
                        new.radius_xs,
                        new.radius_s,
                        new.radius_m,
                        new.radius_l,
                        new.radius_xl
                    ],
                    [r0, xs, s, m, l, xl],
                    "{case}"
                );
                assert_eq!(
                    (new.radius_sm, new.radius, new.radius_lg, new.radius_pill),
                    (xs, s, m, xl),
                    "{case}"
                );
            }
        }
    }

    /// The geometry overlay sets no legacy length at any density: those
    /// scale once, by `ui_scale`'s multiplier.
    #[test]
    fn density_scales_the_legacy_lengths_once() {
        for density in design::geometry::Density::ALL {
            let l = look_of(&[("appearance.density", density.name().into())]);
            let theme = look(&l, None).unwrap();
            for token in theme.overlay().style.keys() {
                assert!(
                    GEOMETRY_TOKENS.contains(&token.as_str()),
                    "{density:?}: {token}"
                );
            }
            let plain = look(&look_of(&[]), None).unwrap();
            assert_eq!(
                theme.style().control,
                design::geometry::even(plain.raw_style().control * density.multiplier()),
                "{density:?}"
            );
        }
    }

    /// The app axis reaches the compile context, as resolution passes it.
    #[test]
    fn the_app_reaches_the_design_context() {
        let l = look_of(&[]);
        let term = look(&l, Some("term")).unwrap();
        assert_eq!(term.context().app.as_deref(), Some("term"));
        assert_eq!(look(&l, None).unwrap().context().app, None);
        // The embedded design claims no app axis, so the app compiles as
        // none (a design that claims it is a source of its own: not drawn).
        assert_eq!(term.dictionary(), look(&l, None).unwrap().dictionary());
    }

    /// A tune the style refuses costs only the tunes, never the geometry or
    /// the fonts; one with no token form is skipped.
    #[test]
    fn a_bad_tune_is_dropped_not_the_look() {
        let mut l = look_of(&[
            ("appearance.roundness", "square".into()),
            ("appearance.font_weight", 700.into()),
        ]);
        l.tune
            .0
            .insert("style.radius".into(), "not a radius".into());
        l.tune
            .0
            .insert("style.widgets".into(), serde_json::json!([1]));
        let theme = look(&l, None).expect("still drawn");
        assert_eq!(theme.style().radius, 0, "square stands");
        assert_eq!(theme.overlay().weight, Some(700));
    }

    #[test]
    fn the_family_accent_and_mode_reach_the_theme() {
        for mode in [Mode::Dark, Mode::Light] {
            let theme = look(
                &look_of(&[
                    ("appearance.scheme", "forest".into()),
                    ("appearance.mode", mode.name().into()),
                ]),
                None,
            )
            .unwrap();
            let expected = Theme::for_context(DesignContext {
                scheme: Scheme::Forest,
                mode,
                style: Some(Style::Adwaita),
                ..Default::default()
            });
            assert_eq!(theme.mode(), mode);
            assert_eq!(theme.accent(), expected.accent());
        }
        let auto = look_of(&[
            ("appearance.mode", "auto".into()),
            ("state.appearance.daylight", true.into()),
        ]);
        assert_eq!(look(&auto, None).unwrap().mode(), Mode::Light);
    }

    #[test]
    fn retired_wire_tints_and_accents_do_not_override_the_family() {
        for scheme in ["mono", "forest"] {
            let base = look_of(&[("appearance.scheme", scheme.into())]);
            let mut old_wire = base.clone();
            old_wire.appearance.window_bg = Some("#203040".into());
            old_wire.appearance.accent = settings::view::Accent::Colour("#ff0000".into());
            old_wire.appearance.style = Some("classic".into());
            assert_eq!(
                look(&base, None).unwrap().dictionary(),
                look(&old_wire, None).unwrap().dictionary()
            );
        }
    }

    /// R5: a tune beats the roundness it overrides; density scales the
    /// legacy lengths through the step's multiplier.
    #[test]
    fn a_tune_beats_the_geometry() {
        let theme = look(
            &look_of(&[
                ("appearance.roundness", "square".into()),
                ("appearance.density", "compact".into()),
                ("tune.style.radius", 5.into()),
            ]),
            None,
        )
        .unwrap();
        let style = theme.style();
        assert_eq!((style.radius, style.radius_sm), (5, 0));
        assert_eq!(theme.ui().density, 0.85);
        let plain = look(&look_of(&[]), None).unwrap();
        assert_eq!(
            style.control,
            design::geometry::even(plain.raw_style().control * 0.85),
            "the legacy lengths scale once"
        );
    }

    #[test]
    fn an_app_override_applies_to_that_app_only() {
        let l = look_of(&[
            ("apps.term.mode", "light".into()),
            ("apps.term.text_scale", serde_json::json!(1.5)),
            ("appearance.contrast", "high".into()),
            ("apps.term.contrast", "normal".into()),
        ]);
        let term = look(&l, Some("term")).unwrap();
        assert_eq!(term.mode(), Mode::Light);
        assert_eq!(term.ui().text_scale, 1.5);
        assert_eq!(term.contrast(), Contrast::High, "high cannot be cancelled");
        let desktop = look(&l, None).unwrap();
        assert_eq!(desktop.mode(), Mode::Dark);
        assert_eq!(desktop.ui().text_scale, 1.0);
    }

    /// The shells' one entry point: the look while settingsd's is held (ui
    /// set once, from the look), else the file theme with the last ui.
    #[test]
    fn the_session_theme_is_the_look_or_the_file_with_the_last_ui() {
        let file = Theme::for_context(DesignContext {
            scheme: Scheme::Ocean,
            ..DesignContext::default()
        });
        let l = look_of(&[
            ("appearance.density", serde_json::json!("compact")),
            ("accessibility.text_scale", serde_json::json!(1.5)),
        ]);
        let last = settings::model::CommonUi {
            text_scale: 1.25,
            ..Default::default()
        };
        let held = session_theme(Some(&l), Some("dopus"), false, &file, &last);
        assert_eq!(
            held.dictionary(),
            look_or(&l, Some("dopus"), &file).dictionary()
        );
        assert_eq!((held.ui().density, held.ui().text_scale), (0.85, 1.5));
        let custom = session_theme(Some(&l), Some("dopus"), true, &file, &last);
        assert_eq!(custom.dictionary(), file.dictionary());
        assert_eq!(custom.ui(), held.ui());
        let missing = session_theme(None, Some("dopus"), false, &file, &last);
        assert_eq!(missing.dictionary(), file.dictionary());
        assert_eq!(missing.ui().text_scale, 1.25);
    }

    /// The look is Bus data: an off-grid font weight or size never panics a
    /// shell; the custom-source path keeps the session's font instead.
    #[test]
    fn off_grid_font_choices_fall_back_to_the_session_font() {
        use settings::view::View;
        let file = Theme::embedded();
        let values = settings::registry::Values::from([
            ("appearance.font_weight".to_owned(), serde_json::json!(450)),
            ("appearance.font_size".to_owned(), serde_json::json!(999.0)),
        ]);
        let l = Look::of(&values);
        let framed = framed_session(&l, &file);
        assert_eq!(framed.overlay().weight, file.overlay().weight);
        assert_eq!(framed.overlay().size, file.overlay().size);
        let drawn = follow_look(&l, Some("dopus"), false, &file);
        assert_eq!(drawn.overlay().weight, None);
        assert_eq!(drawn.overlay().size, None);
    }

    /// A look the build cannot draw keeps the session's design and takes
    /// everything else the look says, as `look` would: framing, ui, every
    /// font choice, geometry and tunes, over the session's own style.
    #[test]
    fn a_look_with_its_own_source_keeps_the_session_design() {
        let source = design::EMBEDDED_DEFAULT_SOURCE.to_owned();
        let l = look_of(&[
            ("appearance.source", source.into()),
            ("window.decorations", "ssd".into()),
            ("appearance.font_weight", 700.into()),
            ("appearance.font_family", "Noto Sans".into()),
            ("appearance.icon_stroke", serde_json::json!(2.5)),
            ("appearance.roundness", "square".into()),
            ("appearance.density", "compact".into()),
            ("accessibility.text_scale", serde_json::json!(1.25)),
            ("accessibility.reduced_motion", true.into()),
            ("tune.style.radius_lg", 3.into()),
        ]);
        assert!(look(&l, None).is_none());
        let session = Theme::for_context(DesignContext {
            scheme: Scheme::Ocean,
            ..DesignContext::default()
        });
        let chosen = look_or(&l, None, &session);
        assert_eq!(chosen.dictionary(), session.dictionary());
        assert_eq!(chosen.decorations(), design::Decorations::Server);
        let overlay = chosen.overlay();
        assert_eq!(overlay.weight, Some(700));
        assert_eq!(overlay.family.as_deref(), Some("Noto Sans"));
        assert_eq!(overlay.stroke, Some(2.5));
        let ui = chosen.ui();
        assert_eq!(
            (ui.density, ui.text_scale, ui.reduced_motion),
            (0.85, 1.25, true)
        );
        let style = chosen.style();
        assert_eq!((style.radius, style.radius_sm, style.radius_lg), (0, 0, 3));
    }

    #[test]
    fn out_of_range_choices_degrade_to_the_design() {
        let bad = Appearance {
            icon_stroke: Some(2.1),
            font_weight: Some(350),
            ..appearance("forest")
        };
        let overlay = Overlay::from_appearance(&bad);
        assert_eq!(overlay, Overlay::default());
        assert!(theme(&bad).is_some(), "a bad choice never breaks the theme");
    }

    fn capture_warns<F: FnOnce()>(f: F) -> Vec<String> {
        use logging::tracing::{Event, Metadata, Subscriber, field::Visit, span};
        use std::sync::{Arc, Mutex};

        #[derive(Default)]
        struct Capture(Arc<Mutex<Vec<String>>>);

        struct Collector(String);
        impl Visit for Collector {
            fn record_debug(
                &mut self,
                field: &logging::tracing::field::Field,
                value: &dyn std::fmt::Debug,
            ) {
                if !self.0.is_empty() {
                    self.0.push(' ');
                }
                self.0.push_str(&format!("{}={value:?}", field.name()));
            }
        }

        impl Subscriber for Capture {
            fn enabled(&self, meta: &Metadata<'_>) -> bool {
                *meta.level() <= logging::tracing::Level::WARN
            }
            fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
                span::Id::from_u64(1)
            }
            fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
            fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
            fn event(&self, event: &Event<'_>) {
                if *event.metadata().level() <= logging::tracing::Level::WARN {
                    let mut collector = Collector(String::new());
                    event.record(&mut collector);
                    self.0.lock().unwrap().push(collector.0);
                }
            }
            fn enter(&self, _: &span::Id) {}
            fn exit(&self, _: &span::Id) {}
        }

        let lines = Arc::new(Mutex::new(Vec::new()));
        let subscriber = Capture(lines.clone());
        logging::tracing::subscriber::with_default(subscriber, f);
        lines.lock().unwrap().clone()
    }

    #[test]
    fn unknown_tune_is_skipped_alone_and_known_tunes_apply() {
        let mut l = look_of(&[
            ("tune.style.radius", 5.into()),
            ("tune.chrome.accent", "#336699".into()),
        ]);
        l.tune
            .0
            .insert("style.no_such_size_toolkit".into(), 32.into());
        let first = capture_warns(|| {
            let theme = look(&l, None).expect("drawable");
            assert_eq!(theme.style().radius, 5, "known size tune must apply");
            assert_eq!(
                theme.tuned_colour("accent"),
                Some(egui::Color32::from_rgb(0x33, 0x66, 0x99)),
                "known colour tune must apply"
            );
        });
        assert_eq!(
            first
                .iter()
                .filter(|m| m.contains("style.no_such_size_toolkit"))
                .count(),
            1,
            "unknown tune must log once: {first:?}"
        );
        // A later settings change does not log the same skipped name again.
        l.appearance.mode = "light".into();
        let second = capture_warns(|| {
            let theme = look(&l, None).expect("drawable");
            assert_eq!(theme.style().radius, 5);
            assert_eq!(
                theme.tuned_colour("accent"),
                Some(egui::Color32::from_rgb(0x33, 0x66, 0x99))
            );
        });
        assert_eq!(
            second
                .iter()
                .filter(|m| m.contains("style.no_such_size_toolkit"))
                .count(),
            0,
            "unknown tune must not re-log on subsequent changes: {second:?}"
        );

        let mut l = look_of(&[
            ("tune.style.radius", 5.into()),
            ("tune.chrome.accent", "#336699".into()),
        ]);
        l.tune
            .0
            .insert("chrome.no_such_role_toolkit".into(), "#112233".into());
        let theme = look(&l, None).expect("drawable");
        assert_eq!(theme.style().radius, 5);
        assert_eq!(
            theme.tuned_colour("accent"),
            Some(egui::Color32::from_rgb(0x33, 0x66, 0x99))
        );
    }

    #[test]
    fn out_of_range_tune_is_skipped_alone_and_known_tunes_apply() {
        let base_space_md = look(&look_of(&[]), None).unwrap().style().space_md;
        let mut l = look_of(&[
            ("tune.style.radius", 5.into()),
            ("tune.chrome.accent", "#336699".into()),
        ]);
        l.tune.0.insert("style.space_md".into(), 9999.into());
        let first = capture_warns(|| {
            let theme = look(&l, None).expect("drawable");
            assert_eq!(theme.style().radius, 5, "known size tune must apply");
            assert_eq!(
                theme.tuned_colour("accent"),
                Some(egui::Color32::from_rgb(0x33, 0x66, 0x99)),
                "known colour tune must apply"
            );
            assert_eq!(theme.style().space_md, base_space_md);
        });
        assert_eq!(
            first
                .iter()
                .filter(|m| m.contains("style.space_md"))
                .count(),
            1,
            "out-of-range tune must log once: {first:?}"
        );
        l.appearance.mode = "light".into();
        let second = capture_warns(|| {
            let theme = look(&l, None).expect("drawable");
            assert_eq!(theme.style().radius, 5);
        });
        assert_eq!(
            second
                .iter()
                .filter(|m| m.contains("style.space_md"))
                .count(),
            0,
            "out-of-range tune must not re-log on subsequent changes: {second:?}"
        );
    }
}
