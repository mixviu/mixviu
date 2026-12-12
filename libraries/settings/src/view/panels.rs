// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! Four panel records. Side widths are percentages; bars retain pixel steps.
use super::{Reader, View};

#[derive(Clone, Debug, PartialEq)]
pub struct Panels {
    pub top: Panel,
    pub bottom: Panel,
    pub left: Panel,
    pub right: Panel,
}

impl Panels {
    /// The panel by its record id.
    pub fn get(&self, id: &str) -> Option<&Panel> {
        match id {
            "top" => Some(&self.top),
            "bottom" => Some(&self.bottom),
            "left" => Some(&self.left),
            "right" => Some(&self.right),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Panel {
    pub pages: Vec<String>,
    pub enabled: bool,
    /// `top`, `bottom`, `left` or `right`.
    pub edge: String,
    /// `dock` (an exclusive zone) or `overlay`.
    pub mode: String,
    pub autohide: bool,
    /// `all` or a connector.
    pub output: String,
    pub gap: bool,
    /// Effective floating inset in logical pixels; zero when gaps are off.
    pub gap_px: u32,
    pub extend: bool,
    /// `match`, `light` or `dark`.
    pub appearance: String,
    /// Bars: one of 32, 40, 56, 64, 80 pixels. Sides: 0, with width_pct set.
    pub thickness: u32,
    /// Side records request integer percentages of output logical width.
    pub width_pct: Option<u32>,
    pub opacity: f64,
    pub applets: Applets,
}

/// Applet ids per section. None is Quoin's own order (the default is the
/// owner's, not the registry's).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Applets {
    pub start: Option<Vec<String>>,
    pub center: Option<Vec<String>>,
    pub end: Option<Vec<String>>,
}

fn panel(r: &Reader, id: &str) -> Panel {
    let key = |leaf: &str| format!("shell.panels.{id}.{leaf}");
    let applets = |section: &str| {
        r.authored(&key(&format!("applets.{section}")))
            .map(|v| super::strings(&v))
    };
    let gap = r
        .opt_bool(&key("gap"))
        .unwrap_or_else(|| super::appearance::gap_defaults(r).1);
    let gap_px = if gap {
        match super::appearance::window_gaps(r) {
            0 => 8,
            px => px,
        }
    } else {
        0
    };
    Panel {
        pages: super::strings(&r.value(&key("pages"))),
        enabled: r.bool(&key("enabled")),
        edge: r.text(&key("edge")),
        mode: r.text(&key("mode")),
        autohide: r.bool(&key("autohide")),
        output: r.text(&key("output")),
        gap,
        gap_px,
        extend: r.bool(&key("extend")),
        appearance: r.text(&key("appearance")),
        thickness: if matches!(id, "left" | "right") {
            0
        } else {
            r.uint(&key("thickness"))
        },
        width_pct: matches!(id, "left" | "right").then(|| r.uint(&key("width_pct"))),
        opacity: r.number(&key("opacity")),
        applets: Applets {
            start: applets("start"),
            center: applets("center"),
            end: applets("end"),
        },
    }
}

impl View for Panels {
    fn read(r: &Reader) -> Self {
        Self {
            top: panel(r, "top"),
            bottom: panel(r, "bottom"),
            left: panel(r, "left"),
            right: panel(r, "right"),
        }
    }
}
