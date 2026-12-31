// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The MixViu design-token system: the closed family schemas, the resolved
//! design model, and the compiler that turns a strict-data design source into
//! a resolved design for one scheme, mode and contrast.
//!
//! The crate is headless: it has no renderer dependency, and every rendering
//! adapter lives in its consumer. A consumer compiles a source with
//! [`parse_design_source`] and [`compile_design`], or starts from the embedded
//! default ([`EMBEDDED_DEFAULT_SOURCE`]), then reads colours, metrics,
//! typography and the button table off the resolved design.
//!
//! The context-free mapping compiler is deliberately not a public entry point:
//! ```compile_fail
//! use design::MappingCompileFailure;
//! ```
//! ```compile_fail
//! use design::compile_button_mapping;
//! ```
//! A compiled candidate exposes its artifact through read-only accessors:
//! ```compile_fail
//! fn mutate_candidate(candidate: &mut design::UnstampedResolvedDesign) {
//!     candidate.dictionary.colours.pairs.clear();
//! }
//! ```
//! Compiled pair policies likewise cannot be fabricated by consumers:
//! ```compile_fail
//! let _ = design::PairSubstitutionPolicy {
//!     slot: 0,
//!     decisions: std::collections::BTreeMap::new(),
//! };
//! ```

/// The revision-1 strict-data default design embedded into every build.
pub const EMBEDDED_DEFAULT_SOURCE: &str = include_str!("defaults/revision-1.theme.conf.mix");

/// Text field geometry from the Craft Pro Compact control and body tokens.
pub mod text_field;
pub const EMBEDDED_DEFAULT_REVISION: DesignRevision = DesignRevision::FIRST;

mod accent;
mod axis;
mod colour;
mod colour_model;
pub mod compat;

/// Maximum pointer travel for a title-bar double-click, in logical pixels.
/// Shared by client and server decorations.
pub const DOUBLE_CLICK_DISTANCE: f32 = 5.0;
pub mod collection;
mod compiler;
mod context;
pub mod cosmic_tables;
pub mod decorations;
pub mod derive;
mod design_model;
pub mod desktop_palette;
pub mod desktop_tint;
mod diagnostic;
mod equivalence;
pub mod family;
pub mod form;
pub mod frame;
pub mod geometry;
pub mod size_names;
mod mapping;
mod mapping_model;
pub mod palette;
pub mod palette_recipe;
mod projection;
mod recipe;
mod recipe_compiler;
pub mod roles;
pub mod scale;
pub mod seeds;
mod source;
mod state;
pub mod surface;
#[cfg(feature = "test-design")]
pub mod test_design;
pub mod title_band;
pub mod tooltip;
#[cfg(test)]
mod trial;
mod tunable;
pub mod tuned;
mod typography;

pub use tunable::{Tunable, TunableRange, tunables};

pub use accent::{SrgbColour, accent_for, resolved_accent, resolved_accent_of};
pub use colour::{ColourCompileFailure, compile_colour_tokens};
pub use colour_model::{
    FocusRingProvenance, LinearRgba, NON_TEXT_NAMES, ResolvedColours, ResolvedNonTextColour,
    ResolvedPair, TEXT_PAIR_NAMES, contrast_ratio,
};
pub use compiler::{compile_design, compile_design_context, compile_desktop_context};

/// Identity of source bytes for admission and runtime diagnostics.
pub fn source_digest(source: &str) -> String {
    use sha2::Digest;
    format!("{:x}", sha2::Sha256::digest(source.as_bytes()))
}

/// Identity of authored content, including programmatic edits to parsed sources.
/// Paths and diagnostic labels are deliberately excluded. This is a digest of
/// the parsed content rather than formatting, so whitespace edits share identity.
pub fn document_digest(document: &DesignSourceDocument) -> String {
    source_digest(&format!(
        "{:?}{:?}{:?}",
        document.legacy, document.v1, document.presentation
    ))
}
pub use context::{
    AccentChoice, CaptionSide, Colour8, Contrast, Decorations, DesignContext, MenuSide, MenuStyle,
    Mode, RequestedDecorations, Scheme, Style, Swatch, Tints, WindowStyle,
};
pub use context::{ActionsAlign, ActionsPlace, TitleAlign};
pub mod role_tint;
pub use design_model::{
    AuthoredMetric, DesignApplyDecision, DesignApplyTransition, DesignCompileFailure,
    DesignCompileOutcome, DesignCompileResult, DesignCompileStatus, DesignCompileSuccess,
    DesignProvenance, DesignRevision, DesignValueId, INTERPRETATION_REVISION,
    PairOverrideDisposition, PairOverrideRoute, ResolvedDesign, ResolvedDictionary, ResolvedMetric,
    ResolvedMetricKind, ResolvedTables, ResolvedTypography, ResolvedTypographyRef, SourceIdentity,
    UnstampedResolvedDesign, ValueProvenance, apply_compiled_design,
};
pub use diagnostic::{CompileSuccess, DesignDiagnostic, DiagnosticSeverity};
pub use equivalence::parse_legacy_v0_hex_colour;
pub use family::button::{ButtonPart, ButtonSize, ButtonVariant};
pub use family::chrome::ResolvedChrome;
pub use family::style::ResolvedStyle;
pub use family::{FAMILY_SCHEMAS, FamilyId, FamilyPart, FamilySchema};
pub use mapping_model::{
    BUTTON_CELL_COUNT, BUTTON_TYPOGRAPHY_COUNT, ButtonCellKey, ButtonProperty, ButtonTypographyKey,
    ButtonTypographyTable, ResolvedButtonCell, ResolvedButtonTable, ResolvedTypeRecord,
    ResolvedTypographyAssignment,
};
pub use projection::{DesignReadProjection, ReadButton, ReadMetric, ReadPair, ReadType};
pub use recipe::{
    DerivationRecipe, PairRefDecision, PairRefExclusion, PairSubstitutionPolicy, REGISTRY,
    RecipeBinding, RecipeImplicitBinding, RecipeImplicitInput, RecipeMovement, RecipeOutput,
    RecipePairDomain, RecipeParam, RecipeSignature, RecipeSubstitutionDomainConstraint,
};
pub use source::{
    AuthoredPairSource, ButtonInheritanceSource, ButtonMappingSource, ChromeDeriveSource,
    ChromeMappingSource, ColourSpace, CoveragePolicy, DerivationCallSource, DesignSourceDocument,
    DesignSourceError, DesignSourceErrorCode, DesignV1Source, FamilyMappingsSource,
    LegacyTypographySource, LegacyV0Source, MappingRuleSource, MappingSelectorSource,
    MappingValueSource, MetricSource, ModifierAxis, ModifierBlockSource, NonTextColourSource,
    OklchSource, PRESENTATION_KEYS, PairPart, PairSource, PresentationSelection, PrimitiveSource,
    RecipeArgumentSource, SemanticSource, SourceKind, StyleFamilySource, StyleValueSource,
    TaggedMetricSource, TypeRecordSource, TypographySource, V0CrosswalkExpressionSource,
    V0MappingProperty, V0PairMember, parse_design_source, parse_legacy_v0_source,
};
pub use state::{InteractionState, StyleStateKey};
pub use typography::{
    TypographyGeneric, TypographyRole, active_typography, default_typography, family_font_weight,
};

pub mod transitions;

pub mod text_pane;
