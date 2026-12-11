// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! Toolkit adapter over egui-free theme values.
use design::{CaptionSide, DesignContext, RequestedDecorations};
use std::path::Path;
pub use theme::theme::{Choice, Error, Overlay, THEME_FILE, theme_path};
#[derive(Clone, Debug, PartialEq)]
pub struct Theme(theme::Theme, pub(crate) crate::menu::NarrowForm);
impl From<theme::Theme> for Theme {
    fn from(theme: theme::Theme) -> Self {
        Self(theme, crate::menu::NarrowForm::default())
    }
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
        self.0.with_choice(choice).map(|theme| Self(theme, self.1))
    }
    pub fn framed(
        self,
        decorations: impl Into<RequestedDecorations>,
        captions: CaptionSide,
    ) -> Self {
        Self(self.0.framed(decorations, captions), self.1)
    }
    pub fn with_menus(self, style: design::MenuStyle, side: design::MenuSide) -> Self {
        Self(self.0.with_menus(style, side), self.1)
    }
    pub fn with_band(self, band: design::title_band::Settings) -> Self {
        Self(self.0.with_band(band), self.1)
    }
    pub fn with_overlay(self, overlay: Overlay) -> Result<Self, Error> {
        self.0.with_overlay(overlay).map(|t| Self(t, self.1))
    }
    pub fn with_ui(self, ui: settings::model::CommonUi) -> Self {
        Self(self.0.with_ui(ui), self.1)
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
    fn custom_source_selection_floor_fallback_is_named_in_every_context() {
        let mut document = embedded_document();
        document.v1.families.style = None;
        let mut diagnostics = Vec::new();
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
                    assert!(selected.fallback, "{scheme:?}/{mode:?}/{contrast:?}");
                    let diagnostic = selected.diagnostic.expect("custom-source floor diagnostic");
                    assert_eq!(diagnostic.code, "custom-selection-floor-fallback");
                    assert_eq!((diagnostic.mode, diagnostic.contrast), (mode, contrast));
                    assert!(diagnostic.surface_fill_ratio < 1.2);
                    assert!(diagnostic.hover_step_ratio < 1.1);
                    assert!(
                        diagnostic.ink_ratio
                            >= if contrast == design::Contrast::High {
                                7.0
                            } else {
                                4.5
                            }
                    );
                    assert_eq!(
                        selected.ink.colour,
                        if mode == design::Mode::Dark {
                            design::LinearRgba::WHITE
                        } else {
                            design::LinearRgba::BLACK
                        }
                    );
                    assert_eq!(roles.colour("selected.ink"), Some(selected.ink.colour));
                    let best = (0..=2)
                        .map(|i| {
                            design::roles::ratio(roles.scale.neutral[0], roles.scale.accent[i])
                        })
                        .fold(0.0, f64::max);
                    assert_eq!(diagnostic.surface_fill_ratio, best);
                    // The strict search must still reject these same ramps.
                    assert!(
                        design::roles::selection(
                            &roles.scale,
                            mode,
                            contrast,
                            roles.colour("hover").unwrap()
                        )
                        .is_err()
                    );
                    diagnostics.push(format!("{scheme:?}/{mode:?}/{contrast:?}: {diagnostic:?}"));
                }
            }
        }
        assert_eq!(diagnostics.len(), 24);
        println!("CUSTOM_SELECTION_DIAGNOSTICS\n{}", diagnostics.join("\n"));
    }
}
