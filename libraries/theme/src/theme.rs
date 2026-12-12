// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! A compiled MixViu theme: the resolved design for one scheme, style, mode
//! and contrast, together with the context it was compiled for, and how its
//! windows are framed (decorations and caption side, which change no token).
//!
//! The `design` crate's resolved artifact does not record its context, so a
//! consumer that compiled it would otherwise lose the scheme and mode it
//! asked for. [`Theme`] keeps the two together. It is built from the
//! embedded default design, from a full `theme.conf.mix` document, or from
//! the shared selection-only file (`scheme:`, `mode:`, `style:`,
//! `decorations:` and `caption_side:` alone), which is resolved against the
//! embedded design.
//!
//! Transplanted from `libs/appearance/src/theme.rs` (markc/mixos-iced), less
//! the iced font installation.

use std::fmt;
use std::path::{Path, PathBuf};

use design::{
    CaptionSide, Contrast, Decorations, DesignCompileResult, DesignContext, DesignDiagnostic,
    DesignSourceDocument, DesignSourceError, Mode, RequestedDecorations, ResolvedDictionary,
    ResolvedStyle, ResolvedTypography, Scheme, SourceIdentity, UnstampedResolvedDesign,
};

/// The shared theme file, `theme.conf.mix`, in the MixViu etc directory.
pub const THEME_FILE: &str = "theme.conf.mix";

/// Where [`Theme::load`] reads the shared theme: `theme.conf.mix` under
/// `config::path(Dir::Etc)` (`$MIX_ETC`, else `$MIX_ROOT/etc`, else
/// `/etc/mix` for root, else `$XDG_CONFIG_HOME/mix`).
pub fn theme_path() -> PathBuf {
    config::path(config::Dir::Etc).join(THEME_FILE)
}

/// Why a theme could not be built.
#[derive(Debug)]
pub enum Error {
    /// Failure tied to the exact authored bytes validated by this operation.
    Validation { digest: String, error: Box<Error> },
    /// The text is neither a design document nor a selection-only file.
    Source(DesignSourceError),
    /// A selection names a scheme or mode the design does not have.
    Selection { field: &'static str, value: String },
    /// The design did not compile for the requested context.
    Compile(Vec<DesignDiagnostic>),
    /// The theme file could not be read.
    Read {
        path: PathBuf,
        error: std::io::Error,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation { error, .. } => error.fmt(f),
            Self::Source(error) => write!(f, "theme source: {error}"),
            Self::Selection { field, value } => write!(f, "unknown {field} {value:?}"),
            Self::Compile(diagnostics) => {
                write!(f, "theme did not compile:")?;
                for diagnostic in diagnostics {
                    write!(
                        f,
                        " [{} {}: {}]",
                        diagnostic.code, diagnostic.path, diagnostic.message
                    )?;
                }
                Ok(())
            }
            Self::Read { path, error } => write!(f, "read {}: {error}", path.display()),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Validation { error, .. } => Some(error.as_ref()),
            Self::Source(error) => Some(error),
            Self::Read { error, .. } => Some(error),
            Self::Selection { .. } | Self::Compile(_) => None,
        }
    }
}

impl Error {
    /// The original error category, independent of source attribution.
    pub fn kind(&self) -> &Self {
        match self {
            Self::Validation { error, .. } => error.kind(),
            _ => self,
        }
    }
    pub fn source_digest(&self) -> Option<&str> {
        match self {
            Self::Validation { digest, .. } => Some(digest),
            _ => None,
        }
    }
    fn at_source(self, source: &str) -> Self {
        Self::Validation {
            digest: design::source_digest(source),
            error: Box::new(self),
        }
    }
}

/// The session's icon and type choices, laid over a theme's design tokens.
/// Each `None` keeps the design's own value. The design is never patched:
/// the choices travel beside it, so the design file stays the same.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Overlay {
    /// Local style overrides. Settings delivery is added separately.
    pub style: std::collections::BTreeMap<String, design::StyleValueSource>,
    pub chrome: std::collections::BTreeMap<String, design::family::style::StyleColour>,
    pub reduced_motion: bool,
    /// The icon stroke on the 24-unit grid.
    pub stroke: Option<f32>,
    /// The interface family, or `None` for the bundled Inter.
    pub family: Option<String>,
    /// The interface weight (100 to 900 in steps of 100).
    pub weight: Option<u16>,
    /// The interface text size in logical pixels, or `None` for the design's.
    pub size: Option<f32>,
    /// The monospace family, or `None` for the bundled JetBrains Mono.
    pub mono: Option<String>,
}

impl Overlay {
    /// The overlay a profile's appearance names. A value outside its range
    /// degrades to `None` (the design's own), so a bad stored value cannot
    /// break a theme.
    pub fn from_appearance(appearance: &settings::model::Appearance) -> Self {
        Self::from_choices(
            appearance.icon_stroke,
            appearance.font_family.as_deref(),
            appearance.font_weight,
            appearance.font_size,
            appearance.mono_family.as_deref(),
        )
    }

    /// [`Self::from_appearance`] from the choices themselves, as both the
    /// format-4 appearance and key space v2's `Look` carry them.
    pub fn from_choices(
        icon_stroke: Option<f64>,
        font_family: Option<&str>,
        font_weight: Option<u16>,
        font_size: Option<f64>,
        mono_family: Option<&str>,
    ) -> Self {
        let stroke = icon_stroke.filter(|s| {
            s.is_finite()
                && (settings::model::ICON_STROKE_MIN..=settings::model::ICON_STROKE_MAX).contains(s)
                && (s / settings::model::ICON_STROKE_STEP).fract() == 0.0
        });
        let weight = font_weight.filter(|w| (100..=900).contains(w) && w % 100 == 0);
        let family = |name: Option<&str>| name.filter(|n| !n.trim().is_empty()).map(str::to_owned);
        let size = font_size
            .filter(|s| {
                s.is_finite()
                    && (settings::model::FONT_SIZE_MIN..=settings::model::FONT_SIZE_MAX).contains(s)
            })
            .map(|s| s as f32);
        Self {
            stroke: stroke.map(|s| s as f32),
            family: family(font_family),
            weight,
            size,
            mono: family(mono_family),
            ..Self::default()
        }
    }
}

/// The resolved design for one context, and how its windows are framed.
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    document: std::sync::Arc<DesignSourceDocument>,
    source_digest: String,
    load_error: Option<String>,
    load_source_digest: Option<String>,
    source_path: Option<PathBuf>,
    ui: settings::model::CommonUi,
    context: DesignContext,
    design: UnstampedResolvedDesign,
    style: ResolvedStyle,
    decorations: RequestedDecorations,
    captions: CaptionSide,
    menu_style: design::MenuStyle,
    menu_side: design::MenuSide,
    band: design::title_band::Settings,
    overlay: Overlay,
    overlay_style: Option<ResolvedStyle>,
    desktop_tint: bool,
}

/// The selection a selection-only file or a full document's legacy record
/// makes; every axis optional.
#[derive(Default)]
struct Selection {
    scheme: Option<String>,
    mode: Option<String>,
    style: Option<String>,
    decorations: Option<String>,
    caption_side: Option<String>,
}

impl Theme {
    /// The embedded default design in the default selection: mono, dark,
    /// normal contrast, the scheme's own style; automatic decorations with
    /// the captions at the right.
    pub fn embedded() -> Self {
        Self::for_context(DesignContext::default())
    }

    /// The embedded default design compiled for `context` (scheme, style,
    /// mode, contrast), with the default decorations.
    ///
    /// # Panics
    /// The embedded design claims every scheme, mode and contrast and the
    /// compiler compiles each claimed context before it returns one, so a
    /// failure here is a broken build, not a runtime condition.
    pub fn for_context(context: DesignContext) -> Self {
        let document = embedded_document();
        let context = design::desktop_tint::context(&document, context);
        let mut theme = Self::compile_inner(&document, context, true)
            .expect("the embedded default design compiles");
        theme.source_digest = design::source_digest(design::EMBEDDED_DEFAULT_SOURCE);
        theme
    }

    /// A theme from `source`: a full design document (its own `scheme:`,
    /// `mode:`, `style:`, `decorations:` and `caption_side:` select the
    /// context and framing), or the shared selection-only file
    /// holding nothing but `scheme:`, `mode:`, `style:`, `decorations:` and
    /// `caption_side:`, resolved against the embedded design. `identity`
    /// names the source in diagnostics.
    pub fn from_source(identity: &str, source: &str) -> Result<Self, Error> {
        Self::from_source_inner(identity, source)
            .map(|mut theme| {
                theme.source_digest = design::source_digest(source);
                theme
            })
            .map_err(|error| error.at_source(source))
    }

    fn from_source_inner(identity: &str, source: &str) -> Result<Self, Error> {
        let (document, selection) =
            match design::parse_design_source(SourceIdentity::new(identity), source) {
                Ok(document) => {
                    let selection = Selection {
                        scheme: document.legacy.scheme.clone(),
                        mode: document.legacy.mode.clone(),
                        style: document.presentation.style.clone(),
                        decorations: document.presentation.decorations.clone(),
                        caption_side: document.presentation.caption_side.clone(),
                    };
                    (document, selection)
                }
                Err(error) => {
                    let Some(selection) = selection_only(source) else {
                        return Err(Error::Source(error));
                    };
                    (embedded_document(), selection)
                }
            };
        let mut context = DesignContext {
            scheme: axis(selection.scheme.as_deref(), "scheme", Scheme::from_name)?,
            mode: axis(selection.mode.as_deref(), "mode", Mode::from_name)?,
            contrast: Contrast::default(),
            style: selection
                .style
                .as_deref()
                .map(|name| {
                    design::Style::from_name(name).ok_or_else(|| Error::Selection {
                        field: "style",
                        value: name.to_owned(),
                    })
                })
                .transpose()?,
            app: None,
            accent: design::AccentChoice::Auto,
            tints: design::Tints::default(),
            role_tints: design::role_tint::Controls::ZERO,
        };
        // Selection files use today's embedded source; historical full
        // documents preserve their authored axes and sealed identities.
        if document.v1 == embedded_document().v1 {
            context.scheme = context.scheme.current();
        }
        let mut theme = Self::compile(&document, context)?;
        theme.decorations = axis(
            selection.decorations.as_deref(),
            "decorations",
            RequestedDecorations::from_name,
        )?;
        theme.captions = axis(
            selection.caption_side.as_deref(),
            "caption_side",
            CaptionSide::from_name,
        )?;
        Ok(theme)
    }

    /// `source` (a full design document, or a selection-only file over the
    /// embedded design) compiled at `context`, the selection a caller has
    /// already resolved (settingsd's effective scheme, mode, style and
    /// contrast), whatever the source itself selects. Default framing.
    pub fn from_source_in(
        identity: &str,
        source: &str,
        context: DesignContext,
    ) -> Result<Self, Error> {
        Self::from_source_in_inner(identity, source, context)
            .map(|mut theme| {
                theme.source_digest = design::source_digest(source);
                theme
            })
            .map_err(|error| error.at_source(source))
    }

    fn from_source_in_inner(
        identity: &str,
        source: &str,
        mut context: DesignContext,
    ) -> Result<Self, Error> {
        let document = match design::parse_design_source(SourceIdentity::new(identity), source) {
            Ok(document) => document,
            Err(error) => {
                if selection_only(source).is_none() {
                    return Err(Error::Source(error));
                }
                embedded_document()
            }
        };
        if document.v1 == embedded_document().v1 {
            context.scheme = context.scheme.current();
        }
        Self::compile(&document, context)
    }

    /// The theme in the file at `path`: `None` when there is no file, an
    /// error when there is one that does not read, parse or compile.
    pub fn read(path: &Path) -> Result<Option<Self>, Error> {
        let source = match std::fs::read_to_string(path) {
            Ok(source) => source,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(Error::Read {
                    path: path.to_path_buf(),
                    error,
                });
            }
        };
        let mut theme = Self::from_source(&path.display().to_string(), &source)?;
        theme.source_path = Some(path.to_owned());
        Ok(Some(theme))
    }

    /// The shared theme file ([`theme_path`]), or the embedded default when
    /// there is none or it is unusable. A caller that wants the reason uses
    /// [`Theme::read`].
    pub fn load() -> Self {
        let path = theme_path();
        Self::load_from(&path)
    }

    /// The same logged fallback as [`Self::load`], with an explicit source path.
    pub fn load_from(path: &Path) -> Self {
        match Self::read(path) {
            Ok(Some(theme)) => theme,
            Ok(None) => Self::embedded(),
            Err(error) => {
                // Never silently: the session asked for a theme it is not getting.
                eprintln!(
                    "toolkit: theme {}: {error}; using the embedded theme",
                    path.display()
                );
                let mut fallback = Self::embedded();
                fallback.load_error = Some(error.to_string());
                fallback.source_path = Some(path.to_owned());
                fallback.load_source_digest = error.source_digest().map(str::to_owned);
                fallback
            }
        }
    }

    pub fn compile(document: &DesignSourceDocument, context: DesignContext) -> Result<Self, Error> {
        Self::compile_inner(document, context, false)
    }

    fn compile_inner(
        document: &DesignSourceDocument,
        context: DesignContext,
        desktop_tint: bool,
    ) -> Result<Self, Error> {
        let compiled = if desktop_tint {
            design::compile_desktop_context(document, context.clone())
        } else {
            design::compile_design_context(document, context.clone())
        };
        match compiled {
            DesignCompileResult::Success(success) => {
                // Old custom sources without a style family retain pair
                // geometry derived from their own metrics. Moving the shipped
                // hue bindings to the house form must not shrink those sources.
                let style = match success.candidate.dictionary().style {
                    Some(style) => style,
                    None => {
                        let mut fallback = context.clone();
                        if fallback.style.is_none() && !fallback.scheme.is_chrome_scheme() {
                            fallback.style = Some(design::Style::Plain);
                        }
                        Self::for_context(fallback).style
                    }
                };
                Ok(Self {
                    document: std::sync::Arc::new(document.clone()),
                    source_digest: design::document_digest(document),
                    load_error: None,
                    load_source_digest: None,
                    source_path: None,
                    ui: settings::model::CommonUi::default(),
                    context,
                    design: success.candidate,
                    style,
                    decorations: RequestedDecorations::default(),
                    captions: CaptionSide::default(),
                    menu_style: design::MenuStyle::default(),
                    menu_side: design::MenuSide::default(),
                    band: Default::default(),
                    overlay: Overlay::default(),
                    overlay_style: None,
                    desktop_tint,
                })
            }
            DesignCompileResult::Fatal(failure) => Err(Error::Compile(failure.diagnostics)),
        }
    }

    /// The immutable authored source whose requested context was validated.
    pub fn source_document(&self) -> std::sync::Arc<DesignSourceDocument> {
        self.document.clone()
    }

    pub fn source_digest(&self) -> &str {
        &self.source_digest
    }

    /// Non-fatal file-load failure retained when startup uses the embedded look.
    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    pub fn load_source_digest(&self) -> Option<&str> {
        self.load_source_digest.as_deref()
    }

    pub fn source_path(&self) -> Option<&Path> {
        self.source_path.as_deref()
    }

    /// This (session) theme with an app's own choice laid over it, as the
    /// Theme menu ([`crate::theme_menu`]) makes it. With no colour axis
    /// chosen the current artifact is retained. A chosen colour axis compiles
    /// this source in the new context before use; a failure leaves `self`
    /// intact. Each axis left `None` keeps this theme's selection.
    /// The session's theme file is never touched.
    pub fn with_choice(&self, choice: &Choice) -> Result<Self, Error> {
        let mut theme =
            if choice.scheme.is_none() && choice.style.is_none() && choice.mode.is_none() {
                self.clone()
            } else {
                let context = DesignContext {
                    scheme: choice.scheme.unwrap_or(self.scheme()),
                    mode: choice.mode.unwrap_or(self.mode()),
                    style: choice.style.unwrap_or(self.context.style),
                    ..self.context.clone()
                };
                let mut theme = if let Some(path) = &self.source_path {
                    let source = std::fs::read_to_string(path).map_err(|error| Error::Read {
                        path: path.clone(),
                        error,
                    })?;
                    Self::from_source_in(&path.display().to_string(), &source, context)?
                } else {
                    let context = if self.desktop_tint {
                        design::desktop_tint::context(&self.document, context)
                    } else {
                        context
                    };
                    Self::compile_inner(&self.document, context, self.desktop_tint).map_err(
                        |error| Error::Validation {
                            digest: self.source_digest.clone(),
                            error: Box::new(error),
                        },
                    )?
                };
                if self.source_path.is_none() {
                    theme.source_digest = self.source_digest.clone();
                }
                theme.source_path = self.source_path.clone();
                theme.decorations = self.decorations;
                theme.captions = self.captions;
                theme.menu_style = self.menu_style;
                theme.menu_side = self.menu_side;
                theme.band = self.band;
                theme.ui = self.ui.clone();
                // A rebuilt design drops the session's choices; carry them across.
                theme.with_overlay(self.overlay.clone())?
            };
        theme.decorations = choice.decorations.unwrap_or(theme.decorations);
        theme.captions = choice.captions.unwrap_or(theme.captions);
        Ok(theme)
    }

    /// `self` with `decorations` and `captions`.
    pub fn framed(
        mut self,
        decorations: impl Into<RequestedDecorations>,
        captions: CaptionSide,
    ) -> Self {
        self.decorations = decorations.into();
        self.captions = captions;
        self
    }

    /// The session's menu form and button position.
    pub fn with_menus(mut self, style: design::MenuStyle, side: design::MenuSide) -> Self {
        self.menu_style = style;
        self.menu_side = side;
        self
    }

    pub fn with_band(mut self, band: design::title_band::Settings) -> Self {
        self.band = band;
        self
    }
    pub fn band(&self) -> design::title_band::Settings {
        self.band
    }

    pub fn menu_style(&self) -> design::MenuStyle {
        self.menu_style
    }

    pub fn menu_side(&self) -> design::MenuSide {
        self.menu_side
    }

    /// `self` with the session's icon and type choices laid over it.
    pub fn with_overlay(mut self, overlay: Overlay) -> Result<Self, Error> {
        for role in overlay.chrome.keys() {
            if !design::family::chrome::ROLES.contains(&role.as_str()) {
                return Err(Error::Selection {
                    field: "chrome role",
                    value: role.clone(),
                });
            }
        }
        self.overlay_style = None;
        let style = self
            .raw_style()
            .with_values(&overlay.style)
            .map_err(Error::Compile)?;
        self.overlay = overlay;
        self.overlay_style = Some(style);
        Ok(self)
    }

    /// The session's icon and type choices on this theme.
    pub fn overlay(&self) -> &Overlay {
        &self.overlay
    }

    pub fn context(&self) -> &DesignContext {
        &self.context
    }

    pub fn scheme(&self) -> Scheme {
        self.context.scheme
    }

    pub fn mode(&self) -> Mode {
        self.context.mode
    }

    pub fn contrast(&self) -> Contrast {
        self.context.contrast
    }

    /// The style axis: `None` is the scheme's own style.
    pub fn style_axis(&self) -> Option<design::Style> {
        self.context.style
    }

    /// Who draws the title bar.
    pub fn decorations(&self) -> Decorations {
        self.decoration_resolution().mode
    }

    pub fn requested_decorations(&self) -> RequestedDecorations {
        self.decorations
    }

    pub fn decoration_resolution(&self) -> design::decorations::Resolution {
        design::decorations::resolve_with_actions(None, self.decorations, self.band.place)
    }

    /// Where a client-side title bar puts its caption buttons.
    pub fn captions(&self) -> CaptionSide {
        self.captions
    }

    pub fn dictionary(&self) -> &ResolvedDictionary {
        self.design.dictionary()
    }

    pub fn typography(&self) -> &ResolvedTypography {
        self.design.typography()
    }

    /// The chrome's forms and lengths (the design's style family).
    pub fn style(&self) -> ResolvedStyle {
        crate::ui_scale::interface_tokens(
            crate::ui_scale::tokens(self.raw_style(), &self.ui),
            f64::from(self.interface_size_scale()),
        )
    }

    /// The session's interface size relative to the design's own UI size.
    pub fn interface_size_scale(&self) -> f32 {
        let ui = design::active_typography(Some(self.typography()), design::TypographyRole::Ui);
        self.overlay
            .size
            .map_or(1.0, |size| size / ui.font_size as f32)
    }

    /// Desktop accessibility and layout choices. Per-app overrides require
    /// Summary.apps and are deliberately not applied here.
    pub fn with_ui(mut self, ui: settings::model::CommonUi) -> Self {
        self.ui = crate::ui_scale::clamped(ui);
        self
    }

    pub fn ui(&self) -> &settings::model::CommonUi {
        &self.ui
    }

    pub fn raw_style(&self) -> ResolvedStyle {
        if let Some(style) = self.overlay_style {
            return style;
        }
        let mut style = self.style;
        if self.dictionary().style.is_none() {
            // Sources predating style families keep deriving pair geometry
            // from their own design metrics before an overlay is applied.
            let dictionary = self.dictionary();
            let step = |index: usize| {
                dictionary
                    .scales
                    .get("spacing")
                    .and_then(|s| s.get(index))
                    .copied()
            };
            if let (Some(xs), Some(sm)) = (step(1), step(2)) {
                style.item_spacing_x = sm;
                style.item_spacing_y = xs.max(sm * 0.75);
            }
            if let (Some(sm), Some(md)) = (step(2), step(4)) {
                style.button_padding_x = md + sm / 2.0;
                style.button_padding_y = sm;
                style.window_margin = md.round();
                style.menu_margin = (md * 0.75).round();
            }
            if let Some(xl) = step(9) {
                style.interact = xl;
            }
            let px = |name: &str| {
                dictionary
                    .metrics
                    .get(name)
                    .filter(|metric| metric.kind == design::ResolvedMetricKind::Px)
                    .map(|metric| metric.value)
            };
            if let Some(radius) = px("radius") {
                style.radius_sm = radius.round() as u8;
                style.radius = (radius * 2.0 / 3.0).round() as u8;
                style.radius_lg = (radius * 2.0).round() as u8;
            }
            if let Some(width) = px("button.border_width") {
                style.hairline_width = width;
            }
        }
        style
    }

    /// The resolved design.
    pub fn design(&self) -> &UnstampedResolvedDesign {
        &self.design
    }

    /// The accent this theme draws ([`design::accent_for`] in its style's
    /// widgets): the selection and accent fills, and what a desktop portal
    /// reports.
    pub fn accent(&self) -> Option<design::SrgbColour> {
        design::accent_for(self.dictionary(), self.style.widgets)
    }
}

/// An app's own theme choice over the session's, as [`Theme::with_choice`]
/// lays it on and the Theme menu ([`crate::theme_menu`]) edits it. `None` on
/// an axis follows the session; [`Choice::default`] is no choice at all, and
/// returns the session theme itself, a custom design included.
///
/// `style` has three states:
///
/// | value | meaning | Theme menu row |
/// |---|---|---|
/// | `None` | follow the session's style | Session style |
/// | `Some(None)` | the scheme's own style, whatever the session's | Scheme's own style |
/// | `Some(Some(style))` | that style | Plain, Pro, Studio or Classic style |
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Choice {
    /// The palette; `None` follows the session.
    pub scheme: Option<Scheme>,
    /// The chrome style: see the table above.
    pub style: Option<Option<design::Style>>,
    /// Light or dark; `None` follows the session.
    pub mode: Option<Mode>,
    /// Who draws the title bar; `None` follows the session.
    pub decorations: Option<RequestedDecorations>,
    /// The caption side; `None` follows the session.
    pub captions: Option<CaptionSide>,
}

fn embedded_document() -> DesignSourceDocument {
    design::parse_design_source(
        SourceIdentity::new("embedded"),
        design::EMBEDDED_DEFAULT_SOURCE,
    )
    .expect("the embedded default design parses")
}

#[cfg(test)]
mod startup_fallback_tests {
    use super::*;

    #[test]
    fn requested_failure_keeps_logged_embedded_fallback_and_diagnostic() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("source.mix");
        let good = design::EMBEDDED_DEFAULT_SOURCE;
        std::fs::write(&path, good).unwrap();
        let valid = Theme::load_from(&path);
        assert_eq!(valid.scheme(), Scheme::Ocean);
        assert_eq!(valid.mode(), Mode::Light);
        assert!(valid.load_error().is_none());
        let needle = "when: { scheme: \"ocean\", mode: \"light\" },\n        semantics: {\n          pairs: {";
        assert_eq!(good.matches(needle).count(), 1);
        let bad = good.replace(needle, &format!("{needle} base: {{ surface: \"palette.background.1\", foreground: \"missing.startup-control\" }},"));
        std::fs::write(&path, &bad).unwrap();
        assert!(Theme::read(&path).is_err());
        let fallback = Theme::load_from(&path);
        assert_eq!(fallback.scheme(), Scheme::Mono);
        assert_eq!(fallback.mode(), Mode::Dark);
        assert!(
            fallback
                .load_error()
                .unwrap()
                .contains("missing.startup-control")
        );
        assert_eq!(
            fallback.load_source_digest(),
            Some(design::source_digest(&bad).as_str())
        );
    }
}

/// The selection in a file that holds only selection keys, each a string.
fn selection_only(source: &str) -> Option<Selection> {
    let value = config::parse(source).ok()?;
    let config::Value::Map(fields) = &value else {
        return None;
    };
    let mut selection = Selection::default();
    for (key, value) in fields {
        let config::Value::String(text) = value else {
            return None;
        };
        let slot = match key.as_str() {
            "scheme" => &mut selection.scheme,
            "mode" => &mut selection.mode,
            "style" => &mut selection.style,
            "decorations" => &mut selection.decorations,
            "caption_side" => &mut selection.caption_side,
            _ => return None,
        };
        *slot = Some(text.clone());
    }
    (!fields.is_empty()).then_some(selection)
}

fn axis<T: Default>(
    name: Option<&str>,
    field: &'static str,
    from_name: fn(&str) -> Option<T>,
) -> Result<T, Error> {
    match name {
        None => Ok(T::default()),
        Some(name) => from_name(name).ok_or_else(|| Error::Selection {
            field,
            value: name.to_owned(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_selection_survives_theme_merging_and_live_changes() {
        use design::decorations::{Resolver, SessionFacts, with_resolver};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let resolver = Arc::new(Resolver::new(
            move || {
                counted.fetch_add(1, Ordering::Relaxed);
                SessionFacts {
                    wayland: true,
                    desktops: "KDE".into(),
                    decoration_global: Some(true),
                }
            },
            || None,
            |_| {},
        ));
        with_resolver(resolver, || {
            let session = Theme::from_source("test", "decorations: \"auto\"\n").unwrap();
            let mut choice = Choice {
                decorations: Some(RequestedDecorations::Client),
                ..Choice::default()
            };
            assert_eq!(
                session.with_choice(&choice).unwrap().decorations(),
                Decorations::Client
            );
            assert_eq!(calls.load(Ordering::Relaxed), 0);
            choice.decorations = Some(RequestedDecorations::Auto);
            let automatic = session.with_choice(&choice).unwrap();
            assert_eq!(
                automatic.requested_decorations(),
                RequestedDecorations::Auto
            );
            assert_eq!(automatic.decorations(), Decorations::Server);
            let titlebar = automatic
                .clone()
                .with_band(design::title_band::Settings::from_names(
                    "auto", "right", "titlebar", "mac",
                ));
            assert_eq!(titlebar.decorations(), Decorations::Client);
            assert_eq!(titlebar.decoration_resolution().reason, "rule3b");
            assert_eq!(automatic.decoration_resolution().reason, "rule3");
            choice.decorations = Some(RequestedDecorations::Client);
            assert_eq!(
                session.with_choice(&choice).unwrap().decorations(),
                Decorations::Client
            );
            choice.decorations = None;
            assert_eq!(
                session.with_choice(&choice).unwrap().decorations(),
                Decorations::Server
            );
            assert_eq!(calls.load(Ordering::Relaxed), 1);
        });
    }

    #[test]
    fn embedded_theme_is_mono_dark() {
        let theme = Theme::embedded();
        assert_eq!(theme.scheme(), Scheme::Mono);
        assert_eq!(theme.mode(), Mode::Dark);
        assert_eq!(theme.contrast(), Contrast::Normal);
        assert_eq!(theme.context().app, None);
        assert!(theme.dictionary().colours.pairs.contains_key("base"));
    }

    #[test]
    fn every_shipped_context_compiles() {
        for scheme in Scheme::ALL {
            for mode in Mode::ALL {
                let theme = Theme::for_context(DesignContext {
                    scheme,
                    mode,
                    ..DesignContext::default()
                });
                assert_eq!((theme.scheme(), theme.mode()), (scheme, mode));
            }
        }
    }

    #[test]
    fn a_choice_overlays_the_session_theme_and_no_choice_keeps_it() {
        let session = Theme::for_context(DesignContext {
            scheme: Scheme::Pro,
            mode: Mode::Dark,
            contrast: Contrast::High,
            ..DesignContext::default()
        });
        assert_eq!(
            session.with_choice(&Choice::default()).unwrap(),
            session,
            "no choice: the session theme itself, unchanged"
        );
        let forest = session
            .with_choice(&Choice {
                scheme: Some(Scheme::Forest),
                ..Choice::default()
            })
            .unwrap();
        assert_eq!(
            (forest.scheme(), forest.mode(), forest.contrast()),
            (Scheme::Forest, Mode::Dark, Contrast::High)
        );
        let light = session
            .with_choice(&Choice {
                mode: Some(Mode::Light),
                ..Choice::default()
            })
            .unwrap();
        assert_eq!(
            (light.scheme(), light.mode(), light.contrast()),
            (Scheme::Mono, Mode::Light, Contrast::High)
        );
    }

    /// The style axis and the framing overlay independently: a style alone
    /// recompiles in this theme's scheme and mode; decorations alone keep
    /// this theme's design.
    #[test]
    fn a_choice_sets_the_style_and_framing_axes() {
        let session = Theme::for_context(DesignContext {
            scheme: Scheme::Forest,
            mode: Mode::Light,
            ..DesignContext::default()
        });
        let studio = session
            .with_choice(&Choice {
                style: Some(Some(design::Style::Studio)),
                ..Choice::default()
            })
            .unwrap();
        assert_eq!(
            (studio.scheme(), studio.mode(), studio.style_axis()),
            (Scheme::Forest, Mode::Light, Some(design::Style::Studio))
        );
        assert_eq!(
            studio.style(),
            Theme::for_context(DesignContext {
                style: Some(design::Style::Studio),
                ..DesignContext::default()
            })
            .style()
        );
        let own = studio
            .with_choice(&Choice {
                style: Some(None),
                ..Choice::default()
            })
            .unwrap();
        assert_eq!(own.style(), session.style(), "the scheme's own style again");
        let framed = session
            .with_choice(&Choice {
                decorations: Some(RequestedDecorations::Server),
                captions: Some(CaptionSide::Left),
                ..Choice::default()
            })
            .unwrap();
        assert_eq!(
            (framed.decorations(), framed.captions()),
            (Decorations::Server, CaptionSide::Left)
        );
        assert_eq!(
            framed.dictionary(),
            session.dictionary(),
            "the design is the session's"
        );
        let kept = framed
            .with_choice(&Choice {
                scheme: Some(Scheme::Ocean),
                ..Choice::default()
            })
            .unwrap();
        assert_eq!(
            (kept.decorations(), kept.captions()),
            (Decorations::Server, CaptionSide::Left),
            "a recompile keeps the framing"
        );
    }

    #[test]
    fn a_selection_file_sets_every_axis() {
        let theme = Theme::from_source(
            "test",
            "scheme: \"forest\"\nstyle: \"pro\"\nmode: \"dark\"\ndecorations: \"ssd\"\ncaption_side: \"left\"\n",
        )
        .unwrap();
        assert_eq!(
            (theme.scheme(), theme.style_axis(), theme.mode()),
            (Scheme::Forest, Some(design::Style::Pro), Mode::Dark)
        );
        assert_eq!(
            (theme.decorations(), theme.captions()),
            (Decorations::Server, CaptionSide::Left)
        );
        let plain = Theme::from_source("test", "scheme: \"pro\"\n").unwrap();
        assert_eq!(plain.scheme(), Scheme::Mono);
        assert_eq!(
            (plain.style_axis(), plain.decorations(), plain.captions()),
            (None, Decorations::Client, CaptionSide::Auto)
        );
        let bad = Theme::from_source("test", "style: \"neon\"\n").unwrap_err();
        assert_eq!(bad.to_string(), "unknown style \"neon\"");
        assert!(matches!(
            Theme::from_source("test", "decorations: \"both\"\n")
                .unwrap_err()
                .kind(),
            Error::Selection {
                field: "decorations",
                ..
            }
        ));
    }

    /// A full theme document takes the presentation keys beside its own
    /// scheme and mode; an invalid value is an error, never a silent default.
    #[test]
    fn a_full_document_takes_every_presentation_key() {
        let full = |extra: &str| format!("{extra}{}", design::EMBEDDED_DEFAULT_SOURCE);
        let theme = Theme::from_source(
            "test",
            &full("style: \"classic\"\ndecorations: \"ssd\"\ncaption_side: \"left\"\n"),
        )
        .unwrap();
        assert_eq!(
            (theme.scheme(), theme.mode()),
            (Scheme::Ocean, Mode::Light),
            "the document's own selection"
        );
        assert_eq!(theme.style_axis(), Some(design::Style::Classic));
        assert_eq!(
            theme.style(),
            Theme::embedded().style(),
            "retired style names use the house form"
        );
        assert_eq!(
            (theme.decorations(), theme.captions()),
            (Decorations::Server, CaptionSide::Left)
        );
        let plain = Theme::from_source("test", design::EMBEDDED_DEFAULT_SOURCE).unwrap();
        assert_eq!(
            (plain.style_axis(), plain.decorations(), plain.captions()),
            (None, Decorations::Client, CaptionSide::Auto)
        );
        for (extra, field) in [
            ("style: \"neon\"\n", "style"),
            ("decorations: \"both\"\n", "decorations"),
            ("caption_side: \"top\"\n", "caption_side"),
        ] {
            let error = Theme::from_source("test", &full(extra)).unwrap_err();
            assert!(
                matches!(error.kind(), Error::Selection { field: f, .. } if *f == field),
                "{extra}: {error}"
            );
        }
        assert!(matches!(
            Theme::from_source("test", &full("style: 4\n"))
                .unwrap_err()
                .kind(),
            Error::Source(_)
        ));
    }

    #[test]
    fn selection_only_file_selects_against_the_embedded_design() {
        let theme = Theme::from_source("test", "scheme: \"forest\"\nmode: \"dark\"\n").unwrap();
        assert_eq!((theme.scheme(), theme.mode()), (Scheme::Forest, Mode::Dark));
        let partial = Theme::from_source("test", "mode: \"light\"\n").unwrap();
        assert_eq!(
            (partial.scheme(), partial.mode()),
            (Scheme::Mono, Mode::Light),
            "an absent axis takes the default"
        );
    }

    #[test]
    fn a_design_without_a_style_family_keeps_its_metric_geometry() {
        let mut document = embedded_document();
        document.v1.families.style = None;
        let context = DesignContext {
            scheme: Scheme::Ocean,
            ..DesignContext::default()
        };
        let theme = Theme::compile(&document, context.clone()).unwrap();
        assert_eq!(theme.dictionary().style, None);
        let style = theme.style();
        assert_eq!(style.radius, 4, "the source's six-pixel radius metric");
        assert_eq!(style.window_margin, 8.0, "the source's spacing scale");
        assert_eq!(style.widgets, design::family::style::Widgets::Chrome);
        assert_eq!(
            style.scroll_bars,
            Theme::for_context(context).style().scroll_bars
        );
    }

    #[test]
    fn bad_sources_are_reported() {
        let unknown = Theme::from_source("test", "scheme: \"neon\"\n").unwrap_err();
        assert_eq!(unknown.to_string(), "unknown scheme \"neon\"");
        let extra =
            Theme::from_source("test", "scheme: \"ocean\"\nsurface: \"#ffffff\"\n").unwrap_err();
        assert!(matches!(extra.kind(), Error::Source(_)), "{extra}");
        assert!(matches!(
            Theme::from_source("test", "{{{").unwrap_err().kind(),
            Error::Source(_)
        ));
    }

    #[test]
    fn read_distinguishes_missing_from_broken() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(THEME_FILE);
        assert!(Theme::read(&path).unwrap().is_none());
        std::fs::write(&path, "scheme: \"stone\"\nmode: \"light\"\n").unwrap();
        assert_eq!(Theme::read(&path).unwrap().unwrap().scheme(), Scheme::Stone);
        std::fs::write(&path, "mode: \"dusk\"\n").unwrap();
        assert!(matches!(
            Theme::read(&path).unwrap_err().kind(),
            Error::Selection { field: "mode", .. }
        ));
    }
}
