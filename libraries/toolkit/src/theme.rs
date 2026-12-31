// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Toolkit adapter over egui-free theme values.
use design::{CaptionSide, DesignContext, RequestedDecorations};
use std::path::Path;
use std::sync::{Arc, OnceLock};
pub use theme::theme::{Choice, Error, Overlay, THEME_FILE, theme_path};
#[derive(Clone, Debug, PartialEq)]
pub struct Theme(theme::Theme, pub(crate) crate::menu::NarrowForm, Repaired);
impl From<theme::Theme> for Theme {
    fn from(theme: theme::Theme) -> Self {
        Self(
            theme,
            crate::menu::NarrowForm::default(),
            Repaired::default(),
        )
    }
}
/// The floor repair of one built theme. Every method that changes the theme
/// builds a new value, so it starts empty; it takes no part in equality.
#[derive(Clone, Debug, Default)]
struct Repaired(Arc<OnceLock<Option<design::tuned::Tuned>>>);
#[cfg(all(debug_assertions, feature = "test-work"))]
thread_local! {
    /// Equal themes reach this final field of the derived comparison.
    pub static FULL_COMPARISONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
impl PartialEq for Repaired {
    fn eq(&self, _: &Self) -> bool {
        #[cfg(all(debug_assertions, feature = "test-work"))]
        FULL_COMPARISONS.update(|n| n + 1);
        true
    }
}
#[cfg(test)]
thread_local! {
    static REPAIRS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
impl std::ops::Deref for Theme {
    type Target = theme::Theme;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl Theme {
    pub fn embedded() -> Self {
        Self::from(theme::Theme::embedded())
    }
    pub fn for_context(context: DesignContext) -> Self {
        Self::from(theme::Theme::for_context(context))
    }
    pub fn from_source(identity: &str, source: &str) -> Result<Self, Error> {
        theme::Theme::from_source(identity, source).map(Self::from)
    }
    pub fn from_source_in(
        identity: &str,
        source: &str,
        context: DesignContext,
    ) -> Result<Self, Error> {
        theme::Theme::from_source_in(identity, source, context).map(Self::from)
    }
    pub fn read(path: &Path) -> Result<Option<Self>, Error> {
        theme::Theme::read(path).map(|t| t.map(Self::from))
    }
    pub fn load() -> Self {
        Self::from(theme::Theme::load())
    }
    pub fn load_from(path: &Path) -> Self {
        Self::from(theme::Theme::load_from(path))
    }
    pub fn with_choice(&self, choice: &Choice) -> Result<Self, Error> {
        self.0
            .with_choice(choice)
            .map(|theme| Self(theme, self.1, Repaired::default()))
    }
    pub fn framed(
        self,
        decorations: impl Into<RequestedDecorations>,
        captions: CaptionSide,
    ) -> Self {
        let theme = self.0.framed(decorations, captions);
        Self(theme, self.1, Repaired::default())
    }
    pub fn with_menus(self, style: design::MenuStyle, side: design::MenuSide) -> Self {
        Self(self.0.with_menus(style, side), self.1, Repaired::default())
    }
    pub fn with_band(self, band: design::title_band::Settings) -> Self {
        Self(self.0.with_band(band), self.1, Repaired::default())
    }
    pub fn with_overlay(self, overlay: Overlay) -> Result<Self, Error> {
        self.0
            .with_overlay(overlay)
            .map(|theme| Self(theme, self.1, Repaired::default()))
    }
    pub fn with_ui(self, ui: settings::model::CommonUi) -> Self {
        Self(self.0.with_ui(ui), self.1, Repaired::default())
    }

    /// Only explicit chrome colours, after the same cached repair as Chrome.
    /// Adapters with their own untuned colours keep them for absent slots, and
    /// for a tune that gave way: its served value is the desktop's, not theirs.
    pub fn tuned_colour(&self, slot: &str) -> Option<egui::Color32> {
        self.tuned()
            .filter(|tuned| !tuned.gave_way.contains(slot))?
            .chrome
            .get(slot)
            .copied()
            .map(crate::style::token_colour)
    }

    /// The session's tunes held to the pair floors (`design::tuned`), worked
    /// out once for this theme. `None` when nothing that bears on a floor is
    /// tuned: the design's own colours are then drawn untouched.
    pub(crate) fn tuned(&self) -> Option<&design::tuned::Tuned> {
        self.2
            .0
            .get_or_init(|| {
                let chrome = &self.0.overlay().chrome;
                let untuned = self
                    .0
                    .clone()
                    .with_overlay(Overlay::default())
                    .expect("an empty theme overlay is valid")
                    .raw_style();
                let design = design::tuned::Alphas::of(&untuned);
                let alphas = design::tuned::Alphas::of(&self.0.raw_style());
                if chrome.is_empty() && design == alphas {
                    return None;
                }
                #[cfg(test)]
                REPAIRS.set(REPAIRS.get() + 1);
                let repaired = design::tuned::repair(
                    &crate::style::roles(self),
                    self.0.context(),
                    chrome,
                    design,
                    alphas,
                );
                Some(repaired)
            })
            .as_ref()
    }
}
impl editor::palette::Theme for Theme {
    fn surface_pair(&self) -> (egui::Color32, egui::Color32) {
        let roles = crate::style::roles(self);
        (
            crate::style::colour(roles.colour("surface").unwrap()),
            crate::style::colour(roles.colour("ink").unwrap()),
        )
    }
    fn editor_colour(&self, role: &str) -> egui::Color32 {
        crate::style::colour(
            crate::style::roles(self)
                .colour(role)
                .expect("editor semantic role"),
        )
    }
}

#[cfg(test)]
#[path = "tuned_tests.rs"]
mod tuned_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use design::{DesignContext, DesignSourceDocument, SourceIdentity};
    fn embedded_document() -> DesignSourceDocument {
        design::parse_design_source(
            SourceIdentity::new("embedded"),
            design::EMBEDDED_DEFAULT_SOURCE,
        )
        .unwrap()
    }
    impl Theme {
        fn compile(doc: &DesignSourceDocument, ctx: DesignContext) -> Result<Self, Error> {
            theme::Theme::compile(doc, ctx).map(Self::from)
        }
    }
    /// A custom design with no style family keeps deriving the hue
    /// schemes' title bar and menus from its own spacing and radius: the
    /// embedded style's fixed lengths would shrink its hit targets.
    #[test]
    fn a_custom_design_without_a_style_family_derives_its_chrome_geometry() {
        let mut document = embedded_document();
        document.v1.families.style = None;
        document.v1.primitives.scales.get_mut("spacing").unwrap()[9] =
            design::MetricSource::px(48.0);
        document
            .v1
            .primitives
            .metrics
            .insert("radius".into(), design::MetricSource::px(10.0));
        let theme = Theme::compile(&document, DesignContext::revision_one()).unwrap();
        let m = crate::chrome::Chrome::for_theme(&theme).metrics;
        // One 48 pt control, and a 3 pt item gap above and below it.
        assert_eq!(
            (m.menu_row_height, m.menu_title_height, m.title_bar_height),
            (48.0, 48.0, 54.0)
        );
        assert_eq!((m.menu_row_padding.x, m.menu_min_width), (32.0, 384.0));
        assert_eq!(
            (m.radius_sm, m.radius, m.radius_lg, m.menu_highlight_radius),
            (10, 7, 20, 10)
        );
        // Explicit style tokens stay authoritative.
        let mut styled = embedded_document();
        styled.v1.primitives.scales.get_mut("spacing").unwrap()[9] = design::MetricSource::px(48.0);
        let theme = Theme::compile(&styled, DesignContext::revision_one()).unwrap();
        assert_eq!(
            crate::chrome::Chrome::for_theme(&theme)
                .metrics
                .title_bar_height,
            38.0
        );
    }

    #[test]
    fn custom_source_selection_repairs_every_context() {
        let mut document = embedded_document();
        document.v1.families.style = None;
        for scheme in design::Scheme::ALL {
            for mode in design::Mode::ALL {
                for contrast in [design::Contrast::Normal, design::Contrast::High] {
                    let theme = Theme::compile(
                        &document,
                        DesignContext {
                            scheme,
                            mode,
                            contrast,
                            ..Default::default()
                        },
                    )
                    .unwrap();
                    let roles = crate::style::roles(&theme);
                    let selected = roles.selection;
                    assert!(
                        selected.diagnostic.is_none(),
                        "{scheme:?}/{mode:?}/{contrast:?}"
                    );
                    let strict = design::roles::selection(
                        &roles.scale,
                        mode,
                        contrast,
                        roles.colour("hover").unwrap(),
                    )
                    .unwrap();
                    assert!(strict.diagnostic.is_none());
                    let floor = if contrast == design::Contrast::High {
                        7.0
                    } else {
                        4.5
                    };
                    for fill in [selected.fill, selected.hover] {
                        assert!(design::roles::ratio(selected.ink.colour, fill.colour) >= floor);
                    }
                    assert!(
                        design::roles::ratio(roles.scale.neutral[0], selected.fill.colour) >= 1.2
                    );
                    for pair in design::roles::PAIRS {
                        assert!(
                            pair.measure(
                                roles.colour(pair.foreground).unwrap(),
                                roles.colour(pair.background).unwrap()
                            ) >= pair.floor_at(contrast),
                            "{scheme:?}/{mode:?}/{contrast:?} {}/{}",
                            pair.foreground,
                            pair.background
                        );
                    }
                }
            }
        }
    }
}
