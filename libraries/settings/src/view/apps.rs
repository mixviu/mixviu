// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! `apps_default.*` (xdg-export), `apps_startup.*` (apps-startup), and X11.
use super::{Reader, View};
use crate::registry::CATEGORIES;
use std::collections::BTreeMap;

/// Executable basenames offered viud's second seat on their next connection.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentSeat {
    pub default: bool,
    pub allow: Vec<String>,
    pub deny: Vec<String>,
}
impl View for AgentSeat {
    fn read(r: &Reader) -> Self {
        Self {
            default: r.bool("agent_seat.default"),
            allow: r.texts("agent_seat.allow"),
            deny: r.texts("agent_seat.deny"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Applications {
    /// Desktop-entry ids by category; a category not listed keeps what
    /// `mimeapps.list` holds.
    pub defaults: BTreeMap<String, String>,
    /// Desktop-entry ids started with the session.
    pub startup: Vec<String>,
    pub restore: bool,
    /// Per desktop-id launch hints; absent means the normal launch policy.
    pub startup_place: BTreeMap<String, serde_json::Value>,
}

impl View for Applications {
    fn read(r: &Reader) -> Self {
        Self {
            defaults: CATEGORIES
                .iter()
                .filter_map(|c| Some((c.to_string(), r.opt_text(&format!("apps_default.{c}"))?)))
                .collect(),
            startup: r.texts("apps_startup.entries"),
            restore: r.bool("apps_startup.restore"),
            startup_place: r
                .values()
                .keys()
                .filter_map(|path| {
                    Some((
                        path.strip_prefix("apps_startup.place.")?.to_owned(),
                        r.value(path),
                    ))
                })
                .collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Xwayland {
    /// `none`, `modifiers`, `combinations` or `all`.
    pub global_shortcuts: String,
    pub mouse_events: bool,
    /// `gaming`, `applications` or `compatibility`.
    pub scaling: String,
    /// `none` or a connector.
    pub primary_output: String,
}

impl View for Xwayland {
    fn read(r: &Reader) -> Self {
        Self {
            global_shortcuts: r.text("xwayland.global_shortcuts"),
            mouse_events: r.bool("xwayland.mouse_events"),
            scaling: r.text("xwayland.scaling"),
            primary_output: r.text("xwayland.primary_output"),
        }
    }
}
