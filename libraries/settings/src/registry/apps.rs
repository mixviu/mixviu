// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! Application defaults, one-shot startup placement and X11 settings.
use super::{DefaultValue as D, Domain::*, Grammar, KeyDef as K, Kind, Kind::*};

const DESKTOP_ID: Kind = Str(Grammar::DesktopId, 255);

const fn xwayland(path: &'static str, kind: Kind, default: D) -> K {
    K::new(path, kind, default).on("applications/x11", &[Input])
}

pub(super) const KEYS: &[K] = &[
    K::new("agent_seat.default", Bool, D::Bool(false))
        .on("applications/agent-seat", &[Input])
        .applied("viud"),
    K::new(
        "agent_seat.allow",
        List(&Str(Grammar::DirName, 255), 0, 256),
        D::Json("[\"viu\"]"),
    )
    .on("applications/agent-seat", &[Input])
    .applied("viud"),
    K::new(
        "agent_seat.deny",
        List(&Str(Grammar::DirName, 255), 0, 256),
        D::Json("[]"),
    )
    .on("applications/agent-seat", &[Input])
    .applied("viud"),
    K::new("apps_default.<category>", DESKTOP_ID, D::Null)
        .on("applications/default", &[System])
        .applied("xdg-export"),
    K::new(
        "apps_startup.entries",
        List(&DESKTOP_ID, 0, 64),
        D::Json("[]"),
    )
    .on("applications/startup", &[System])
    .applied("apps-startup"),
    K::new("apps_startup.restore", Bool, D::Bool(true))
        .on("applications/startup", &[System])
        .applied("apps-startup"),
    K::new("apps_startup.place.<desktop_id>", StartupPlacement, D::Null)
        .on("applications/startup", &[System])
        .applied("apps-startup"),
    xwayland(
        "xwayland.global_shortcuts",
        Enum(&["none", "modifiers", "combinations", "all"]),
        D::Text("none"),
    ),
    xwayland("xwayland.mouse_events", Bool, D::Bool(false)),
    xwayland(
        "xwayland.scaling",
        Enum(&["gaming", "applications", "compatibility"]),
        D::Text("applications"),
    ),
    xwayland(
        "xwayland.primary_output",
        ConnectorOr(&["none"]),
        D::Text("none"),
    ),
];
