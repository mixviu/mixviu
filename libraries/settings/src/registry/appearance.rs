// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! §2.2 `appearance.*` (Desktop › Appearance).
use super::{DefaultValue as D, Domain, Domain::*, Grammar, KeyDef as K, Kind, Kind::*};

const PAGE: &str = "desktop/appearance";
const EXPERIMENTAL: &str = "desktop/appearance/experimental";
const LOOK: &[Domain] = &[Paint, Text, Layout, Resources];

const fn k(path: &'static str, kind: Kind, default: D, domains: &'static [Domain]) -> K {
    K::new(path, kind, default).on(PAGE, domains).tier("main")
}
/// The six colour families. Historical names are accepted by `theming::scheme`.
pub const SCHEMES: &[&str] = &["ocean", "crimson", "stone", "forest", "sunset", "mono"];

pub(super) const KEYS: &[K] = &[
    k(
        "appearance.mode",
        Enum(&["dark", "light", "auto"]),
        D::Text("dark"),
        LOOK,
    ),
    k("appearance.scheme", Enum(SCHEMES), D::Text("mono"), LOOK),
    k("appearance.ink_tint", Number { min: 0.0, max: 1.0, step: 0.0 }, D::Number(0.0), &[Paint])
        .used_when("Tinting semantic ink towards the base hue; 0 retains the recipe, 1 requests maximum chroma"),
    k("appearance.border_tint", Number { min: 0.0, max: 1.0, step: 0.0 }, D::Number(0.0), &[Paint])
        .used_when("Tinting semantic outlines towards the base hue; contrast floors take priority"),
    K::new(
        "appearance.form",
        Enum(design::form::Form::NAMES),
        D::Text("mixviu"),
    )
    .on("", LOOK)
    .tier("internal"),
    k(
        "appearance.contrast",
        Enum(&["normal", "high"]),
        D::Text("normal"),
        &[Paint],
    )
    .tier("accessibility"),
    k(
        "appearance.roundness",
        Enum(&["round", "slightly_round", "square"]),
        D::Text("round"),
        &[Layout, Paint],
    )
    .tier("advanced"),
    k(
        "appearance.density",
        Enum(&["compact", "comfortable", "spacious"]),
        D::Text("comfortable"),
        &[Layout],
    ),
    k(
        "appearance.font_family",
        Str(Grammar::Plain, 128),
        D::Null,
        &[Text, Layout, Resources],
    ),
    k(
        "appearance.font_weight",
        Int {
            min: 100,
            max: 900,
            step: 100,
        },
        D::Null,
        &[Text, Layout, Resources],
    )
    .page(EXPERIMENTAL)
    .tier("experimental")
    .mixos(),
    k(
        "appearance.font_size",
        Number {
            min: crate::model::FONT_SIZE_MIN,
            max: crate::model::FONT_SIZE_MAX,
            step: 0.0,
        },
        D::Null,
        &[Text, Layout, Resources],
    )
    .page(EXPERIMENTAL)
    .tier("experimental")
    .mixos(),
    k(
        "appearance.mono_family",
        Str(Grammar::Plain, 128),
        D::Null,
        &[Text, Layout, Resources],
    ),
    k(
        "appearance.mono_size",
        Number {
            min: 6.0,
            max: 48.0,
            step: 0.0,
        },
        D::TextPaneSize,
        &[Text, Layout, Resources],
    )
    .used_when("Drawing Term and Ced text; per-window zoom is added afterwards")
    .page(EXPERIMENTAL)
    .tier("experimental"),
    k(
        "appearance.icon_stroke",
        Number {
            min: crate::model::ICON_STROKE_MIN,
            max: crate::model::ICON_STROKE_MAX,
            step: crate::model::ICON_STROKE_STEP,
        },
        D::Null,
        &[Paint],
    )
    .page(EXPERIMENTAL)
    .tier("experimental")
    .mixos(),
    k(
        "appearance.icon_theme",
        Str(Grammar::DirName, 64),
        D::Text("breeze"),
        &[Export],
    )
    .export_only()
    .tier("export"),
    k("appearance.export_toolkits", Bool, D::Bool(true), &[Export]).tier("export"),
    k("appearance.export_desktop", Bool, D::Bool(true), &[Export]).tier("export"),
    k(
        "appearance.source",
        Str(Grammar::Source, crate::MAX_SOURCE_BYTES),
        D::Null,
        LOOK,
    )
    .mixos()
    .tier("internal"),
];
