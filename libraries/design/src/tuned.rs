// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The pair floors on what a follower draws: the compiled roles with the
//! session's tunes laid over them. Pure, so a follower (once per theme build)
//! and a settings validator measure and repair the same thing.
//!
//! The floors are [`PAIRS`], and the repair is the compiler's own pass. Only
//! tuned values move: the compiled colours already meet every floor. A tune
//! that meets its floors comes back byte for byte.
//!
//! Two things are drawn that the role table does not name, and both are held
//! to a floor only as far as the untuned design meets it, so neither asks
//! more of a tune than the shipped look gives:
//!
//! - the window, sidebar and card backgrounds of a settings page
//!   ([`crate::seeds::derived_theme`]), which count as surfaces;
//! - the alpha tokens that fade text, and the icon mask.

use crate::family::style::{ResolvedStyle, StyleColour};
use crate::roles::{ContrastPair, PAIRS, PairKind, Repair, Role, Roles, from_bytes, gamma, ratio};
use crate::{Contrast, DesignContext, LinearRgba};
use std::collections::{BTreeMap, BTreeSet};

/// Every chrome role a follower draws: its tune role, its tunable name and
/// the design role it shows when untuned.
pub const CHROME_SLOTS: &[(&str, &str, &str)] = &[
    ("chrome", "chrome.chrome", "surface"),
    ("canvas", "chrome.canvas", "surface"),
    ("canvas_dot", "chrome.canvas_dot", "separator"),
    ("dock", "chrome.dock", "surface"),
    ("card", "chrome.card", "surface"),
    ("card_border", "chrome.card_border", "border"),
    ("tab_strip", "chrome.tab_strip", "surface"),
    ("field", "chrome.field", "surface"),
    ("field_border", "chrome.field_border", "border.strong"),
    ("hover", "chrome.hover", "hover"),
    ("pressed", "chrome.pressed", "pressed"),
    ("row_selected", "chrome.row_selected", "selected"),
    ("text", "chrome.text", "ink"),
    ("text_dim", "chrome.text_dim", "ink.muted"),
    ("text_faint", "chrome.text_faint", "ink.faint"),
    ("icon", "chrome.icon", "icon"),
    ("accent", "chrome.accent", "accent"),
    ("accent_soft", "chrome.accent_soft", "selected"),
    ("accent_border", "chrome.accent_border", "accent"),
    ("accent_text", "chrome.accent_text", "selected.ink"),
    ("menu_highlight", "chrome.menu_highlight", "highlight"),
    (
        "menu_highlight_text",
        "chrome.menu_highlight_text",
        "highlight.ink",
    ),
    ("separator", "chrome.separator", "separator"),
    ("shadow", "chrome.shadow", "shadow"),
    ("scrim", "chrome.scrim", "scrim"),
    ("primary_bg", "chrome.primary_bg", "accent"),
    ("primary_text", "chrome.primary_text", "on.accent"),
    ("danger", "chrome.danger", "danger"),
    ("warning", "chrome.warning", "warning"),
    ("caption_close", "chrome.caption_close", "danger"),
    (
        "caption_close_text",
        "chrome.caption_close_text",
        "on.accent",
    ),
];

/// The design role the chrome role `slot` shows when untuned.
pub fn role_of(slot: &str) -> Option<&'static str> {
    CHROME_SLOTS
        .iter()
        .find(|(name, _, _)| *name == slot)
        .map(|(_, _, role)| *role)
}

const WEAK: &str = "style.weak_alpha";
const PRIMARY_HOVER: &str = "style.primary_hover_alpha";
const PRIMARY_PRESS: &str = "style.primary_press_alpha";
const ICON_MASK: &str = "style.icon_mask";

/// The style tokens that change what a pair looks like: weak text, the
/// primary button's hovered and pressed fill, and the icon tint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Alphas {
    pub weak: f64,
    pub primary_hover: f64,
    pub primary_press: f64,
    pub icon_mask: StyleColour,
}

impl Alphas {
    pub fn of(style: &ResolvedStyle) -> Self {
        Self {
            weak: style.weak_alpha,
            primary_hover: style.primary_hover_alpha,
            primary_press: style.primary_press_alpha,
            icon_mask: style.icon_mask,
        }
    }
}

/// One floor and what is drawn against it. Chrome roles are named by their
/// tunable (`chrome.text`), settings-page backgrounds as `container.*`,
/// everything else by design role.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
pub struct Measured {
    pub foreground: &'static str,
    pub background: &'static str,
    pub floor: f64,
    pub ratio: f64,
}

/// A floor the authored tunes broke, and the ratio drawn instead.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
pub struct Held {
    pub foreground: &'static str,
    pub background: &'static str,
    pub floor: f64,
    pub authored: f64,
    pub served: f64,
}

/// What a follower draws for the tunes it was given.
#[derive(Clone, Debug, PartialEq)]
pub struct Tuned {
    /// Every tuned chrome role, as authored unless a floor moved it.
    pub chrome: BTreeMap<String, StyleColour>,
    pub alphas: Alphas,
    pub held: Vec<Held>,
}

/// Every floor the tunes take part in, measured as drawn. `design` is the
/// untuned style's tokens. Empty when nothing is tuned.
pub fn measure(
    roles: &Roles,
    context: &DesignContext,
    chrome: &BTreeMap<String, StyleColour>,
    design: Alphas,
    alphas: Alphas,
) -> Vec<Measured> {
    let page = Page::new(roles, context);
    let active = active(chrome);
    if active.is_empty() && design == alphas {
        return Vec::new();
    }
    let mut rows = page.colour_rows(&active);
    rows.extend(page.alpha_rows(&active, design, alphas));
    rows
}

/// Lay the tunes over `roles` and hold them to the floors.
pub fn repair(
    roles: &Roles,
    context: &DesignContext,
    chrome: &BTreeMap<String, StyleColour>,
    design: Alphas,
    alphas: Alphas,
) -> Tuned {
    let page = Page::new(roles, context);
    let authored = active(chrome);
    let mut authored_rows = page.colour_rows(&authored);
    authored_rows.extend(page.alpha_rows(&authored, design, alphas));

    let served_chrome = page.repair_colours(chrome);
    let served = active(&served_chrome);
    let served_alphas = page.repair_alphas(&served, design, alphas);
    let mut served_rows = page.colour_rows(&served);
    served_rows.extend(page.alpha_rows(&served, design, served_alphas));

    let held = authored_rows
        .iter()
        .filter(|row| row.ratio < row.floor)
        .filter_map(|row| {
            served_rows
                .iter()
                .find(|s| s.foreground == row.foreground && s.background == row.background)
                .map(|s| Held {
                    foreground: row.foreground,
                    background: row.background,
                    floor: row.floor,
                    authored: row.ratio,
                    served: s.ratio,
                })
        })
        .collect();
    Tuned {
        chrome: served_chrome,
        alphas: served_alphas,
        held,
    }
}

/// The tuned chrome roles by tunable name.
type Active = BTreeMap<&'static str, LinearRgba>;

fn active(chrome: &BTreeMap<String, StyleColour>) -> Active {
    CHROME_SLOTS
        .iter()
        .filter_map(|(slot, name, _)| chrome.get(*slot).map(|c| (*name, from_bytes(c.0))))
        .collect()
}

fn slot(name: &str) -> Option<&'static (&'static str, &'static str, &'static str)> {
    CHROME_SLOTS.iter().find(|(_, tune, _)| *tune == name)
}

/// `top` over an opaque `bottom`, blended as the renderer blends: in gamma
/// space.
fn over(top: LinearRgba, bottom: LinearRgba) -> LinearRgba {
    if top.alpha >= 1.0 {
        return top;
    }
    gamma(
        bottom,
        LinearRgba { alpha: 1.0, ..top },
        top.alpha.max(0.0) as f32,
    )
}

fn faded(colour: LinearRgba, alpha: f64) -> LinearRgba {
    LinearRgba {
        alpha: colour.alpha * alpha,
        ..colour
    }
}

/// An icon is painted in the mask colour and tinted with the text colour.
fn masked(ink: LinearRgba, mask: StyleColour) -> LinearRgba {
    let ink = ink.to_srgba8();
    from_bytes(std::array::from_fn(|i| {
        ((u16::from(ink[i]) * u16::from(mask.0[i]) + 127) / 255) as u8
    }))
}

fn pair_floor(foreground: &str, background: &str, contrast: Contrast) -> f64 {
    PAIRS
        .iter()
        .find(|p| p.foreground == foreground && p.background == background)
        .expect("a floor the pair table names")
        .floor_at(contrast)
}

/// The compiled side of one theme: what the tunes are measured against.
struct Page<'a> {
    roles: &'a Roles,
    contrast: Contrast,
    surface: LinearRgba,
    containers: [(&'static str, LinearRgba); 3],
}

impl<'a> Page<'a> {
    fn new(roles: &'a Roles, context: &DesignContext) -> Self {
        let surface = roles.values["surface"].colour;
        let derived = crate::seeds::derived_theme(context);
        let container = |colour: crate::SrgbColour| over(colour.to_linear(), surface);
        Self {
            roles,
            contrast: context.contrast,
            surface,
            containers: [
                ("container.window", container(derived.background.base)),
                ("container.sidebar", container(derived.primary.base)),
                (
                    "container.card",
                    container(derived.background.component.base),
                ),
            ],
        }
    }

    fn compiled(&self, role: &str) -> LinearRgba {
        self.roles.values[role].colour
    }

    /// Translucent tunes are measured blended: a fill over the surface, then
    /// its ink over the fill.
    fn drawn(&self, pair: &ContrastPair, foreground: LinearRgba, background: LinearRgba) -> f64 {
        let background = over(background, self.surface);
        pair.measure(over(foreground, background), background)
    }

    fn values(&self, active: &Active) -> BTreeMap<&'static str, Role> {
        let fixed = |colour| Role { colour, step: None };
        let mut values = self.roles.values.clone();
        values.extend(self.containers.map(|(name, colour)| (name, fixed(colour))));
        values.extend(active.iter().map(|(name, colour)| (*name, fixed(*colour))));
        values
    }

    /// [`PAIRS`] over everything that shows each role, keeping the pairs with
    /// a tuned end.
    fn pairs(&self, active: &Active) -> Vec<ContrastPair> {
        let showing = |role: &'static str| {
            std::iter::once(role).chain(
                active
                    .keys()
                    .copied()
                    .filter(move |name| slot(name).is_some_and(|(_, _, r)| *r == role)),
            )
        };
        let mut pairs = Vec::new();
        for pair in PAIRS {
            let floor = pair.floor_at(self.contrast);
            let with = |foreground, background, floor| ContrastPair {
                foreground,
                background,
                floor,
                high_floor: floor,
                kind: pair.kind,
            };
            for foreground in showing(pair.foreground) {
                let tuned = active.contains_key(foreground);
                for background in showing(pair.background) {
                    if tuned || active.contains_key(background) {
                        pairs.push(with(foreground, background, floor));
                    }
                }
                if tuned && pair.background == "surface" && pair.kind == PairKind::Contrast {
                    for (name, colour) in self.containers {
                        let untuned = ratio(self.compiled(pair.foreground), colour);
                        pairs.push(with(foreground, name, floor.min(untuned)));
                    }
                }
            }
        }
        pairs
    }

    fn colour_rows(&self, active: &Active) -> Vec<Measured> {
        let values = self.values(active);
        self.pairs(active)
            .iter()
            .map(|pair| Measured {
                foreground: pair.foreground,
                background: pair.background,
                floor: pair.floor_at(self.contrast),
                ratio: self.drawn(
                    pair,
                    values[pair.foreground].colour,
                    values[pair.background].colour,
                ),
            })
            .collect()
    }

    /// The compiler's floor pass, moving only tuned roles. A tune that no
    /// move can save gives way to the compiled colour, which meets its
    /// floors: a tuned fill first, so a good ink tune survives a bad fill.
    fn repair_colours(
        &self,
        chrome: &BTreeMap<String, StyleColour>,
    ) -> BTreeMap<String, StyleColour> {
        let authored = active(chrome);
        let mut live = authored.clone();
        let values = loop {
            let pairs = self.pairs(&live);
            let mut values = self.values(&live);
            let repaired = Repair {
                pairs: &pairs,
                measure: &|p, f, b| self.drawn(p, f, b),
                movable: &|name| live.contains_key(name),
                passing_only: true,
            }
            .run(&mut values, self.contrast);
            if pairs.is_empty() || repaired.is_ok() {
                break values;
            }
            let failing: Vec<_> = pairs
                .iter()
                .filter(|p| {
                    self.drawn(p, values[p.foreground].colour, values[p.background].colour)
                        < p.floor_at(self.contrast)
                })
                .collect();
            let mut give_way: BTreeSet<_> = failing
                .iter()
                .map(|p| p.background)
                .filter(|name| live.contains_key(name))
                .collect();
            if give_way.is_empty() {
                give_way = failing
                    .iter()
                    .map(|p| p.foreground)
                    .filter(|name| live.contains_key(name))
                    .collect();
            }
            if give_way.is_empty() {
                live.clear();
            } else {
                live.retain(|name, _| !give_way.contains(name));
            }
        };
        authored
            .iter()
            .map(|(name, was)| {
                let (slot, _, role) = slot(name).expect("an active chrome role");
                let colour = if !live.contains_key(name) {
                    StyleColour(self.compiled(role).to_srgba8())
                } else if values[name].colour == *was {
                    chrome[*slot]
                } else {
                    StyleColour(values[name].colour.to_srgba8())
                };
                ((*slot).to_owned(), colour)
            })
            .collect()
    }

    /// The floors the alpha tokens and the icon mask bear on. The surfaces
    /// are the role surface, each tuned surface and the page containers.
    fn alpha_rows(&self, active: &Active, design: Alphas, alphas: Alphas) -> Vec<Measured> {
        let colour = |name: &'static str, role: &str| {
            active
                .get(name)
                .copied()
                .unwrap_or_else(|| self.compiled(role))
        };
        let text = colour("chrome.text", "ink");
        let primary_bg = colour("chrome.primary_bg", "accent");
        let primary_text = colour("chrome.primary_text", "on.accent");
        let ink = self.compiled("ink");
        let surfaces: Vec<(&'static str, LinearRgba, LinearRgba)> =
            std::iter::once(("surface", self.surface, self.surface))
                .chain(
                    active
                        .iter()
                        .filter(|(name, _)| {
                            slot(name).is_some_and(|(_, _, role)| *role == "surface")
                        })
                        .map(|(name, fill)| (*name, over(*fill, self.surface), self.surface)),
                )
                .chain(self.containers.map(|(name, fill)| (name, fill, fill)))
                .collect();
        let weak_floor = pair_floor("ink.faint", "surface", self.contrast);
        let primary_floor = pair_floor("on.accent", "accent", self.contrast);
        let icon_floor = pair_floor("icon", "surface", self.contrast);

        let weak = |text, alpha, bg| ratio(over(faded(text, alpha), bg), bg);
        let primary = |fill, label, alpha, bg| {
            let fill = over(faded(fill, alpha), bg);
            ratio(over(label, fill), fill)
        };
        let icon = |text, mask, bg| ratio(over(masked(text, mask), bg), bg);

        let mut rows = Vec::new();
        for (background, drawn, compiled) in surfaces {
            let mut row = |foreground, floor: f64, untuned: f64, ratio| {
                rows.push(Measured {
                    foreground,
                    background,
                    floor: floor.min(untuned),
                    ratio,
                });
            };
            row(
                WEAK,
                weak_floor,
                weak(ink, design.weak, compiled),
                weak(text, alphas.weak, drawn),
            );
            for (name, was, now) in [
                (PRIMARY_HOVER, design.primary_hover, alphas.primary_hover),
                (PRIMARY_PRESS, design.primary_press, alphas.primary_press),
            ] {
                row(
                    name,
                    primary_floor,
                    primary(
                        self.compiled("accent"),
                        self.compiled("on.accent"),
                        was,
                        compiled,
                    ),
                    primary(primary_bg, primary_text, now, drawn),
                );
            }
            row(
                ICON_MASK,
                icon_floor,
                icon(ink, design.icon_mask, compiled),
                icon(text, alphas.icon_mask, drawn),
            );
        }
        rows
    }

    /// Raise a fade until it meets its floors; a mask that fails them gives
    /// way to the design's own.
    fn repair_alphas(&self, active: &Active, design: Alphas, authored: Alphas) -> Alphas {
        let passes = |alphas: Alphas, name: &str| {
            self.alpha_rows(active, design, alphas)
                .iter()
                .filter(|row| row.foreground == name)
                .all(|row| row.ratio >= row.floor)
        };
        let raised = |from: f64, name: &str, with: &dyn Fn(f64) -> Alphas| {
            (0..=100)
                .map(|step| (from + f64::from(step) / 100.0).min(1.0))
                .find(|alpha| passes(with(*alpha), name))
                .unwrap_or(1.0)
        };
        let mut served = authored;
        served.weak = raised(authored.weak, WEAK, &|weak| Alphas { weak, ..served });
        served.primary_hover = raised(authored.primary_hover, PRIMARY_HOVER, &|primary_hover| {
            Alphas {
                primary_hover,
                ..served
            }
        });
        served.primary_press = raised(authored.primary_press, PRIMARY_PRESS, &|primary_press| {
            Alphas {
                primary_press,
                ..served
            }
        });
        if !passes(served, ICON_MASK) {
            served.icon_mask = design.icon_mask;
        }
        served
    }
}

#[cfg(test)]
#[path = "tuned_tests.rs"]
mod tests;
