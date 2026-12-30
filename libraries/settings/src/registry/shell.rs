// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! §2.4 `shell.panels.<panel>.*` (Desktop › Panel, Dock): `top` is COSMIC's
//! Panel, `bottom` its Dock and Quoin's panel.
use super::{DefaultValue as D, Domain::*, Grammar, KeyDef as K, Kind, Kind::*};

/// `shell.panels.<panel>.thickness`: the five sizes (COSMIC's XS to XL), in
/// pixels (F9).
pub const PANEL_THICKNESS_STEPS: &[i64] = &[32, 40, 56, 64, 80];

/// The step nearest `px`, ties up (F9): what a free size becomes.
pub fn snap_panel_thickness(px: u32) -> u32 {
    let px = i64::from(px);
    let mut best = PANEL_THICKNESS_STEPS[0];
    for &step in PANEL_THICKNESS_STEPS {
        if px.abs_diff(step) <= px.abs_diff(best) {
            best = step;
        }
    }
    best as u32
}

const fn k(path: &'static str, kind: Kind, default: D) -> K {
    K::new(path, kind, default).on("desktop/panels", &[Shell])
}
const fn applets(path: &'static str) -> K {
    k(
        path,
        List(&Str(Grammar::Applet, 64), 0, 32),
        D::Owner("Quoin's current order"),
    )
}

pub(super) const KEYS: &[K] = &[
    k(
        "shell.edges.<edge>.mode",
        Enum(&["hidden", "pinned", "docked"]),
        D::Null,
    )
    .applied("viu")
    .tier("internal")
    .used_when("Panel mode for this edge. Null uses the scene default. Currently inactive."),
    // Empty declaration retains admission order; unlisted live pages follow it.
    k(
        "shell.panels.<panel>.pages",
        List(&Str(Grammar::Page, 256), 0, 32),
        D::Json("[]"),
    )
    .constraints(&["panel_pages"]),
    k(
        "shell.panels.<panel>.enabled",
        Bool,
        D::ByCapture(&[
            ("top", D::Bool(false)),
            ("bottom", D::Bool(true)),
            ("left", D::Bool(false)),
            ("right", D::Bool(false)),
        ]),
    )
    .constraints(&["panel_edges"]),
    k(
        "shell.panels.<panel>.edge",
        Enum(super::EDGES),
        D::ByCapture(&[
            ("top", D::Text("top")),
            ("bottom", D::Text("bottom")),
            ("left", D::Text("left")),
            ("right", D::Text("right")),
        ]),
    )
    .constraints(&["panel_edges"]),
    k(
        "shell.panels.<panel>.mode",
        Enum(&["dock", "overlay"]),
        D::Text("dock"),
    ),
    k("shell.panels.<panel>.autohide", Bool, D::Bool(false)),
    k(
        "shell.panels.<panel>.output",
        ConnectorOr(&["all"]),
        D::Text("all"),
    )
    .constraints(&["C7"]),
    k(
        "shell.panels.<panel>.gap",
        Bool,
        D::ByCapture(&[
            ("top", D::Bool(false)),
            ("bottom", D::Null),
            ("left", D::Null),
            ("right", D::Null),
        ]),
    )
    .tier("main"),
    k("shell.panels.<panel>.extend", Bool, D::Bool(true)),
    k(
        "shell.panels.<panel>.appearance",
        Enum(&["match", "light", "dark"]),
        D::Text("match"),
    ),
    k(
        "shell.panels.<horizontal_panel>.thickness",
        OneOf(PANEL_THICKNESS_STEPS),
        D::ByCapture(&[("top", D::Int(32)), ("bottom", D::Int(40))]),
    ),
    // The live host seeds 440 px: round(440 / 1920 * 100) = 23%.
    k(
        "shell.panels.left.width_pct",
        Int {
            min: 5,
            max: 50,
            step: 1,
        },
        D::Int(23),
    )
    .constraints(&["panel_width_pct"]),
    k(
        "shell.panels.right.width_pct",
        Int {
            min: 5,
            max: 50,
            step: 1,
        },
        D::Int(23),
    )
    .constraints(&["panel_width_pct"]),
    k(
        "shell.panels.<panel>.opacity",
        Number {
            min: 0.0,
            max: 1.0,
            step: 0.0,
        },
        D::Number(1.0),
    ),
    applets("shell.panels.<panel>.applets.start"),
    applets("shell.panels.<panel>.applets.center"),
    applets("shell.panels.<panel>.applets.end"),
];
