// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! `window.*`: viud's chrome and behaviour, and the framing the toolkit and
//! viud decor share.
use super::{Reader, View};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Window {
    /// Temporary evaluation form for vertical menus that cannot cascade.
    pub narrow_form: String,
    pub hint_shown: bool,
    /// The active window outline, in pixels.
    pub active_hint: u32,
    /// `accent` or `#rrggbb`.
    pub hint_colour: String,
    /// The inner gap in pixels; the outer gap is always 0.
    pub gaps: u32,
    pub snap_edge_px: u32,
    pub snap_window_px: u32,
    pub controls: Controls,
    pub clip_floating: bool,
    pub clip_tiled: bool,
    pub shadow_tiled: bool,
    /// `launcher`, `workspaces`, `applications` or `none`.
    pub super_key: String,
    pub edge_gravity: bool,
    pub focus_follows_cursor: bool,
    /// `anywhere` or `titlebar`.
    pub raise_on_click: String,
    /// Used only while `focus_follows_cursor` (C2).
    pub focus_delay_ms: u32,
    pub cursor_follows_focus: bool,
    pub framing: Framing,
    /// Entries are validated individually by the compositor.
    pub rules: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Controls {
    pub minimize: bool,
    pub maximize: bool,
}

/// The eight framing keys moved from `appearance.*`. The design names are
/// as authored: unknown names are retained and render as the default, so a
/// consumer resolves them with `design::WindowStyle::resolve` and friends.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Framing {
    /// `auto`, `csd` or `ssd`.
    pub decorations: String,
    pub caption_side: String,
    pub style: String,
    pub menu_style: String,
    pub menu_side: String,
    pub actions_place: String,
    pub actions_align: String,
    pub title_align: String,
}

impl View for Framing {
    fn read(r: &Reader) -> Self {
        Self {
            decorations: r.text("window.decorations"),
            caption_side: r.text("window.caption_side"),
            style: r.text("window.style"),
            menu_style: r.text("window.menu_style"),
            menu_side: r.text("window.menu_side"),
            actions_place: r.text("window.actions_place"),
            actions_align: r.text("window.actions_align"),
            title_align: r.text("window.title_align"),
        }
    }
}

impl View for Window {
    fn read(r: &Reader) -> Self {
        Self {
            narrow_form: r.text("menu.narrow_form"),
            hint_shown: r.bool("window.hint_shown"),
            active_hint: r.uint("window.active_hint"),
            hint_colour: r.text("window.hint_colour"),
            gaps: super::appearance::window_gaps(r),
            snap_edge_px: r.uint("window.snap.edge_px"),
            snap_window_px: r.uint("window.snap.window_px"),
            controls: Controls {
                minimize: r.bool("window.controls.minimize"),
                maximize: r.bool("window.controls.maximize"),
            },
            clip_floating: r.bool("window.clip_floating"),
            clip_tiled: r.bool("window.clip_tiled"),
            shadow_tiled: r.bool("window.shadow_tiled"),
            super_key: r.text("window.super_key"),
            edge_gravity: r.bool("window.edge_gravity"),
            focus_follows_cursor: r.bool("window.focus_follows_cursor"),
            raise_on_click: r.text("window.raise_on_click"),
            focus_delay_ms: r.uint("window.focus_delay_ms"),
            cursor_follows_focus: r.bool("window.cursor_follows_focus"),
            framing: View::read(r),
            rules: r.value("windows.rules"),
        }
    }
}

#[cfg(test)]
mod focus_tests {
    use super::*;
    #[test]
    fn focus_defaults_and_the_four_independent_policy_combinations() {
        let default = Window::of(&Default::default());
        assert!(default.focus_follows_cursor);
        assert_eq!(default.focus_delay_ms, 250);
        assert_eq!(default.raise_on_click, "titlebar");
        for follows in [false, true] {
            for raise in ["anywhere", "titlebar"] {
                let values = std::collections::BTreeMap::from([
                    (
                        "window.focus_follows_cursor".into(),
                        serde_json::json!(follows),
                    ),
                    ("window.raise_on_click".into(), serde_json::json!(raise)),
                ]);
                let view = Window::of(&values);
                assert_eq!(view.focus_follows_cursor, follows);
                assert_eq!(view.raise_on_click, raise);
            }
        }
    }
}
