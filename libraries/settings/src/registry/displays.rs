// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! §2.6 `displays.<connector>.*`. viud follows the stored output scale.
use super::{DefaultValue as D, Domain::*, Grammar, KeyDef as K, Kind, Kind::*};

const fn k(path: &'static str, kind: Kind, default: D) -> K {
    K::new(path, kind, default)
        .on("system/displays", &[System])
}

const fn unapplied(path: &'static str, kind: Kind, default: D) -> K {
    k(path, kind, default).used_when("Unapplied: configure this output through viud.")
}

pub(super) const KEYS: &[K] = &[
    unapplied("displays.<connector>.enabled", Bool, D::Bool(true)).constraints(&["C6"]),
    unapplied("displays.<connector>.mirror_of", ConnectorOr(&[]), D::Null).constraints(&["C5"]),
    unapplied(
        "displays.<connector>.mode",
        Str(Grammar::OutputMode, 32),
        D::Null,
    ),
    unapplied(
        "displays.<connector>.vrr",
        Enum(&["always", "auto", "off"]),
        D::Text("auto"),
    ),
    k(
        "displays.<connector>.scale",
        Int {
            min: 50,
            max: 320,
            step: 5,
        },
        D::Null,
    )
    .applied("viud"),
    unapplied(
        "displays.<connector>.rotation",
        Enum(&["normal", "90", "180", "270"]),
        D::Text("normal"),
    ),
    unapplied(
        "displays.<connector>.position",
        Str(Grammar::Position, 32),
        D::Null,
    ),
];
