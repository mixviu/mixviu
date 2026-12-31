// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The shell's look, prepared on the Bus worker from an accepted settings
//! snapshot and activated as one value after the session fence: the MixViu
//! theme the desktop profile describes (`toolkit::theme::Theme`, the one the
//! apps draw with), its text scale, the panel preferences, and the
//! server-side decoration themes `decor` draws window frames with.
use settings::view::{Accessibility, Appearance, View, Window};
struct Profile {
    window: Window,
    appearance: Appearance,
    accessibility: Accessibility,
}
fn warn_skipped_tune(name: &str, error: &Diagnostic) {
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
    tracing::warn!(
        tune = name,
        code = %error.code,
        reason = %error.message,
        "decor: skipping tune"
    );
}

impl Profile {
    fn read(snapshot: &Snapshot) -> Result<Self, Diagnostic> {
        let mut checked = settings::registry::Values::new();
        for (key, value) in &snapshot.values {
            if !key.starts_with("tune.") {
                checked.insert(key.clone(), value.clone());
            }
        }
        let usable = settings::registry::usable_tunes(
            snapshot
                .values
                .iter()
                .filter(|(key, _)| key.starts_with("tune."))
                .map(|(key, value)| (key.as_str(), value)),
        );
        for (name, error) in &usable.skipped {
            warn_skipped_tune(name, error);
        }
        for (name, value) in usable.accepted {
            checked.insert(format!("tune.{name}"), value);
        }
        settings::registry::validate(&checked)
            .map_err(|errors| errors.into_iter().next().expect("validation error"))?;
        Ok(Self {
            window: Window::of(&checked),
            appearance: Appearance::of(&checked),
            accessibility: Accessibility::of(&checked),
        })
    }
}
use crate::{
    ChromeTheme, Palette,
    layout::{ChromeStyle, DecoFontFamily, DecoFontWeight},
};
use design::{
    CaptionSide, Contrast, DesignContext, Mode, RequestedDecorations, Scheme, TypographyGeneric,
    TypographyRole,
};
use settings::{Diagnostic, Snapshot};
use std::sync::Arc;
use theme::theme::{Overlay, Theme};

/// The effective context the shell draws in.
pub(crate) const CONTEXT: &str = "desktop";

/// The proportional size used to measure and paint shell menus and cards.
pub(crate) fn ui_size(theme: &Theme, text_scale: f32) -> f32 {
    theme::fonts::resolve(theme, theme::fonts::Role::Body, text_scale).size
}

#[derive(Clone, Debug)]
pub struct Look {
    pub theme: Arc<Theme>,
    /// The profile's text scale (`ui.text_scale`), applied to every text style.
    pub text_scale: f32,
    pub window_style: ChromeStyle,
    /// `window.gaps`: the inner gap between tiles, in pixels.
    pub gaps: u32,
    pub snap_edge_px: u32,
    pub snap_window_px: u32,
    chrome: Vec<ChromeTheme>,
}

fn unsupported(path: &str, message: &str) -> Diagnostic {
    Diagnostic::new("unsupported_presentation", path, message)
}

/// The theme an accepted snapshot describes: its own design source when the
/// profile carries one, otherwise the embedded design, either way at the
/// effective scheme, style, mode and contrast settingsd accepted, framed as
/// the profile asks (`window.*`). The style and the source are the authored
/// `appearance.*` values; the font overlay still reads the format-4
/// appearance, the one toolkit constructor scene-host can reach.
fn theme_of(snapshot: &Snapshot, profile: &Profile) -> Result<Theme, Diagnostic> {
    let framing = &profile.window.framing;
    let effective = snapshot.effective.get(CONTEXT).ok_or_else(|| {
        Diagnostic::new(
            "missing_context",
            "effective",
            "Snapshot has no desktop context",
        )
    })?;
    let decorations = RequestedDecorations::from_name(&framing.decorations)
        .ok_or_else(|| unsupported("window.decorations", "Unknown decorations"))?;
    let captions = CaptionSide::resolve(&framing.caption_side);
    let style = Some(
        design::form::Form::from_name(&profile.appearance.form)
            .ok_or_else(|| unsupported("appearance.form", "Unknown form"))?
            .style(),
    );
    let context = DesignContext {
        scheme: Scheme::from_name(&effective.scheme)
            .ok_or_else(|| unsupported("appearance.scheme", "Unknown scheme"))?,
        mode: Mode::from_name(&effective.mode)
            .ok_or_else(|| unsupported("appearance.mode", "Unknown mode"))?,
        contrast: Contrast::from_name(&effective.contrast)
            .ok_or_else(|| unsupported("appearance.contrast", "Unknown contrast"))?,
        style,
        ..DesignContext::default()
    };
    let context = theme::session_context::colours(context, &profile.appearance)
        .ok_or_else(|| unsupported("appearance", "Invalid session colours"))?;
    let theme = match &profile.appearance.source {
        Some(source) => {
            Theme::from_source_in("settings:desktop", source, context).map_err(|error| {
                unsupported(
                    "appearance.source",
                    &format!("Design does not compile: {error:?}"),
                )
            })?
        }
        None => Theme::for_context(context),
    };
    let theme = overlay_or_design(
        theme,
        Overlay::from_appearance(&snapshot.desktop.appearance),
    );
    Ok(theme
        .framed(decorations, captions)
        .with_menus(
            design::MenuStyle::resolve(&framing.menu_style),
            design::MenuSide::resolve(&framing.menu_side),
        )
        .with_band(design::title_band::Settings::from_names(
            &framing.title_align,
            &framing.actions_align,
            &framing.actions_place,
            &framing.style,
        )))
}

/// An invalid optional overlay must never discard the accepted design.
fn overlay_or_design(theme: Theme, overlay: Overlay) -> Theme {
    match theme.clone().with_overlay(overlay) {
        Ok(overlaid) => overlaid,
        Err(error) => {
            static WARN: std::sync::Once = std::sync::Once::new();
            WARN.call_once(
                || tracing::warn!(%error, "scene host: ignoring invalid appearance overlay"),
            );
            theme
        }
    }
}

/// Build the whole look from an accepted snapshot (on the worker).
pub fn build(snapshot: &Snapshot) -> Result<Look, Diagnostic> {
    snapshot.check_interpretation()?;
    let profile = Profile::read(snapshot)?;
    let theme = theme_of(snapshot, &profile)?;
    let window_style = ChromeStyle::resolve(&profile.window.framing.style);
    let text_scale = (profile.accessibility.text_scale as f32).clamp(0.5, 3.0);
    let title = design::active_typography(Some(theme.typography()), TypographyRole::UiDisplay);
    let resolved = theme::fonts::resolve(&theme, theme::fonts::Role::Title, text_scale);
    // settingsd seals runtime geometry inputs into each effective context.
    // Its values view (followed by toolkit) resolves this same authored key.
    let roundness = snapshot
        .effective
        .get(CONTEXT)
        .and_then(|effective| design::geometry::Roundness::from_name(&effective.roundness))
        .ok_or_else(|| unsupported("appearance.roundness", "Unknown roundness"))?;
    let family = match title.generic {
        TypographyGeneric::Monospace => DecoFontFamily::Monospace,
        _ if title.family.is_empty() || title.family == "Inter" => DecoFontFamily::SystemUi,
        _ => DecoFontFamily::Named(title.family.clone()),
    };
    let chrome = ChromeStyle::ALL
        .into_iter()
        .map(|style| {
            let mut chrome = ChromeTheme::from_read(
                style,
                theme.dictionary(),
                &crate::theme::roles(&theme),
                family.clone(),
                DecoFontWeight(resolved.weight),
                resolved.size,
            );
            chrome.menu_style = theme.menu_style();
            chrome.menu_side = theme.menu_side();
            chrome.band = theme.band();
            chrome.captions = theme.captions();
            chrome.action_style = theme.style();
            // Use the same geometry token as the toolkit's client frame.
            // The dictionary alone does not contain the session's overlays.
            chrome.deco.metrics.corner_radius =
                design::geometry::round(theme.style(), roundness).radius_lg as f32;
            chrome.clip_floating = profile.window.clip_floating;
            chrome.action_stroke = theme::icons::stroke_width(&theme);
            chrome
        })
        .collect();
    Ok(Look {
        theme: Arc::new(theme),
        text_scale,
        window_style,
        gaps: profile.window.gaps,
        snap_edge_px: profile.window.snap_edge_px,
        snap_window_px: profile.window.snap_window_px,
        chrome,
    })
}

impl Look {
    pub fn chrome(&self, style: ChromeStyle) -> ChromeTheme {
        self.chrome
            .iter()
            .find(|theme| theme.deco.style == style)
            .expect("every chrome style was prepared")
            .clone()
    }

    /// The scene palette with the shared scheme surface for pages and dialogs.
    pub fn palette(&self, dialog: bool) -> Palette {
        page(&self.theme, dialog)
    }
}

/// [`Look::palette`] for any theme.
pub(crate) fn page(theme: &Theme, dialog: bool) -> Palette {
    let _ = dialog;
    Palette::from_roles(&crate::theme::roles(theme))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepted_settings_reach_native_chrome_without_toolkit() {
        let mut desktop = settings::Desktop::default();
        desktop.appearance.mode = "light".into();
        desktop.ui.text_scale = 1.5;
        let values = settings::migrate::migrate(&desktop).unwrap().values;
        let mut snapshot = Snapshot {
            schema: settings::SCHEMA,
            interpretation_revision: settings::interpretation_revision(),
            binding: settings::Binding {
                instance: "test".into(),
                profile: "test".into(),
            },
            incarnation: "test".into(),
            revision: settings::Revision(1),
            design_revision: settings::Revision(1),
            source_digest: settings::source_digest(settings::EMBEDDED_DEFAULT_SOURCE),
            effective: settings::resolve::values::resolve(
                &values,
                settings::EMBEDDED_DEFAULT_SOURCE,
            )
            .unwrap(),
            desktop: settings::migrate::reverse(&values).desktop,
            values,
        };
        let look = build(&snapshot).unwrap();
        assert_eq!(look.theme.mode(), Mode::Light);
        assert_eq!(look.text_scale, 1.5);
        assert_eq!(
            look.theme.accent(),
            Theme::for_context(look.theme.context().clone()).accent()
        );
        for scheme in ["ocean", "crimson", "stone", "forest", "sunset", "mono"] {
            snapshot.values.remove("appearance.scheme");
            if scheme != "mono" {
                snapshot
                    .values
                    .insert("appearance.scheme".into(), scheme.into());
            }
            snapshot.effective = settings::resolve::values::resolve(
                &snapshot.values,
                settings::EMBEDDED_DEFAULT_SOURCE,
            )
            .unwrap();
            let updated = build(&snapshot).unwrap();
            // The seal retains the authored interpretation; live tinting
            // takes the corrected live family seed rather than the sealed hue.
            let document = design::parse_design_source(
                design::SourceIdentity::new("family-accent-input"),
                settings::EMBEDDED_DEFAULT_SOURCE,
            )
            .unwrap();
            let design::DesignCompileResult::Success(authored) = design::compile_design_context(
                &document,
                DesignContext {
                    scheme: Scheme::from_name(scheme).unwrap(),
                    mode: Mode::Light,
                    ..Default::default()
                },
            ) else {
                panic!("authored family")
            };
            assert_eq!(updated.theme.scheme().name(), scheme);
            assert_eq!(
                updated.theme.accent().unwrap().to_srgba8(),
                design::desktop_palette::family_colour(
                    Scheme::from_name(scheme).unwrap(),
                    authored.candidate.dictionary().colours.primitives["palette.accent.default"],
                    false,
                )
                .to_srgba8()
            );
        }
        for style in ChromeStyle::ALL {
            let chrome = look.chrome(style);
            assert_eq!(chrome.deco.style, style);
            assert!(chrome.deco.metrics.title_size_px > 0.0);
            assert_eq!(
                chrome.action_style.double_click_seconds(),
                look.theme.style().double_click_seconds(),
            );
        }
        for roundness in ["square", "round"] {
            snapshot.values.remove("appearance.roundness");
            if roundness != "round" {
                snapshot
                    .values
                    .insert("appearance.roundness".into(), roundness.into());
            }
            snapshot
                .values
                .insert("window.clip_floating".into(), false.into());
            snapshot.effective = settings::resolve::values::resolve(
                &snapshot.values,
                settings::EMBEDDED_DEFAULT_SOURCE,
            )
            .unwrap();
            let look = build(&snapshot).unwrap();
            for style in ChromeStyle::ALL {
                let chrome = look.chrome(style);
                assert_eq!(
                    chrome.deco.metrics.corner_radius > 0.0,
                    roundness == "round"
                );
                assert!(!chrome.clip_floating);
            }
        }
        snapshot
            .values
            .insert("appearance.scheme".into(), "crimson".into());
        snapshot.effective =
            settings::resolve::values::resolve(&snapshot.values, settings::EMBEDDED_DEFAULT_SOURCE)
                .unwrap();
        let before_tint = build(&snapshot).unwrap();
        snapshot
            .values
            .insert("appearance.ink_tint".into(), 0.8.into());
        snapshot
            .values
            .insert("appearance.border_tint".into(), 0.8.into());
        snapshot.effective =
            settings::resolve::values::resolve(&snapshot.values, settings::EMBEDDED_DEFAULT_SOURCE)
                .unwrap();
        let after_tint = build(&snapshot).unwrap();
        for style in ChromeStyle::ALL {
            let before = before_tint.chrome(style);
            let after = after_tint.chrome(style);
            assert_ne!(
                before.deco.colors.title_text_focused,
                after.deco.colors.title_text_focused
            );
            assert_ne!(
                before.palette.outline_focused,
                after.palette.outline_focused
            );
            if before.deco.colors.border_focused.a > 0.0 {
                assert_ne!(
                    before.deco.colors.border_focused,
                    after.deco.colors.border_focused
                );
            } else {
                assert_eq!(after.deco.colors.border_focused.a, 0.0);
            }
            assert_eq!(
                after.deco.colors.title_text_focused,
                after.palette.base.foreground
            );
        }
        for revision in [0, design::INTERPRETATION_REVISION + 1] {
            snapshot.interpretation_revision = revision;
            assert_eq!(
                build(&snapshot).unwrap_err().code,
                "unsupported_interpretation"
            );
        }
    }

    fn test_snapshot(edit: impl FnOnce(&mut settings::registry::Values)) -> Snapshot {
        let mut values = settings::registry::Values::from([
            ("appearance.scheme".into(), "forest".into()),
            ("appearance.mode".into(), "light".into()),
            ("window.gaps".into(), 12.into()),
            ("tune.style.radius".into(), 5.into()),
            ("tune.chrome.accent".into(), "#336699".into()),
        ]);
        let effective =
            settings::resolve::values::resolve(&values, settings::EMBEDDED_DEFAULT_SOURCE).unwrap();
        let desktop = settings::migrate::reverse(&values).desktop;
        edit(&mut values);
        Snapshot {
            schema: settings::SCHEMA,
            interpretation_revision: settings::interpretation_revision(),
            binding: settings::Binding {
                instance: "test".into(),
                profile: "test".into(),
            },
            incarnation: "test".into(),
            revision: settings::Revision(1),
            design_revision: settings::Revision(1),
            source_digest: settings::source_digest(settings::EMBEDDED_DEFAULT_SOURCE),
            effective,
            desktop,
            values,
        }
    }

    fn capture_warns<F: FnOnce()>(f: F) -> Vec<String> {
        use std::sync::{Arc, Mutex};
        use tracing::{Event, Metadata, Subscriber, field::Visit, span};

        #[derive(Default)]
        struct Capture(Arc<Mutex<Vec<String>>>);

        struct Collector(String);
        impl Visit for Collector {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if !self.0.is_empty() {
                    self.0.push(' ');
                }
                self.0.push_str(&format!("{}={value:?}", field.name()));
            }
        }

        impl Subscriber for Capture {
            fn enabled(&self, meta: &Metadata<'_>) -> bool {
                *meta.level() <= tracing::Level::WARN
            }
            fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
                span::Id::from_u64(1)
            }
            fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
            fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
            fn event(&self, event: &Event<'_>) {
                if *event.metadata().level() <= tracing::Level::WARN {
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
        tracing::subscriber::with_default(subscriber, f);
        lines.lock().unwrap().clone()
    }

    #[test]
    fn unknown_tune_is_skipped_alone_and_known_settings_apply() {
        let mut snapshot = test_snapshot(|values| {
            values.insert("tune.style.no_such_size_decor".into(), 32.into());
        });
        let first = capture_warns(|| {
            let look = build(&snapshot).expect("unknown tune must not reject snapshot");
            assert_eq!(look.theme.scheme(), Scheme::Forest);
            assert_eq!(look.theme.mode(), Mode::Light);
            assert_eq!(look.gaps, 12);
        });
        assert_eq!(
            first
                .iter()
                .filter(|m| m.contains("style.no_such_size_decor"))
                .count(),
            1,
            "unknown tune must log once: {first:?}"
        );
        snapshot.revision = settings::Revision(2);
        snapshot.values.insert("window.gaps".into(), 16.into());
        let second = capture_warns(|| {
            let look = build(&snapshot).expect("subsequent snapshot succeeds");
            assert_eq!(look.gaps, 16);
        });
        assert_eq!(
            second
                .iter()
                .filter(|m| m.contains("style.no_such_size_decor"))
                .count(),
            0,
            "unknown tune must not re-log on subsequent changes: {second:?}"
        );

        let chrome_snapshot = test_snapshot(|values| {
            values.insert("tune.chrome.no_such_role_decor".into(), "#112233".into());
        });
        let look = build(&chrome_snapshot).expect("unknown chrome tune must not reject snapshot");
        assert_eq!(look.theme.scheme(), Scheme::Forest);
        assert_eq!(look.gaps, 12);

        // Unknown keys outside tune.* stay rejected as today.
        let outside = test_snapshot(|values| {
            values.insert("appearance.no_such_key".into(), 1.into());
        });
        assert_eq!(build(&outside).unwrap_err().code, "validation_failed");
    }

    #[test]
    fn out_of_range_tune_is_skipped_alone_and_known_settings_apply() {
        let mut snapshot = test_snapshot(|values| {
            values.insert("tune.style.space_md".into(), 9999.into());
        });
        let first = capture_warns(|| {
            let look = build(&snapshot).expect("out-of-range tune must not reject snapshot");
            assert_eq!(look.theme.scheme(), Scheme::Forest);
            assert_eq!(look.theme.mode(), Mode::Light);
            assert_eq!(look.gaps, 12);
        });
        assert_eq!(
            first
                .iter()
                .filter(|m| m.contains("style.space_md"))
                .count(),
            1,
            "out-of-range tune must log once: {first:?}"
        );
        snapshot.revision = settings::Revision(2);
        let second = capture_warns(|| {
            let look = build(&snapshot).expect("subsequent snapshot succeeds");
            assert_eq!(look.gaps, 12);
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
