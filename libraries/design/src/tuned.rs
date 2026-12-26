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
//! One untuned token moves: the weak fade, upward only and only while
//! `chrome.text` is a live tune, because weak text is that tune faded. A
//! tuned fill beside it is then kept too. Every ink floor is at least the weak
//! floor, so a fade that passes always exists for an ink that passes.
//!
//! Two things are drawn that the role table does not name, and both are held
//! to a floor only as far as the untuned design meets it, so neither asks
//! more of a tune than the shipped look gives:
//!
//! - the window, sidebar and card backgrounds of a settings page
//!   ([`crate::seeds::derived_theme`]), which count as surfaces;
//! - the alpha tokens that fade text, and the icon mask.

use crate::family::style::{ResolvedStyle, StyleColour};
use crate::roles::{
    ContrastPair, PAIRS, PairKind, Repair, Role, Roles, from_bytes, mul_byte, over_opaque,
    premultiplied, ratio,
};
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
const WINDOW: &str = "chrome.chrome";
const CARD: &str = "chrome.card";
const FIELD: &str = "chrome.field";
const HOVER: &str = "chrome.hover";
const MENU_HIGHLIGHT: &str = "chrome.menu_highlight";
const SETTINGS_WINDOW: usize = 0;
const SETTINGS_SIDEBAR: usize = 1;
const SETTINGS_CARD: usize = 2;

/// Chrome fills that the settings browser paints directly on its containers.
fn settings_parents(fill: &str) -> &'static [usize] {
    match fill {
        // Popups can cover any container. The sidebar's collection rows
        // and the body controls also paint the toolkit hover fill.
        CARD | HOVER => &[SETTINGS_WINDOW, SETTINGS_SIDEBAR, SETTINGS_CARD],
        MENU_HIGHLIGHT => &[SETTINGS_SIDEBAR],
        // Body fields, selectable controls and primary buttons. The
        // sidebar's search box overrides the toolkit field fill.
        FIELD | "chrome.accent" | "chrome.accent_soft" | "chrome.primary_bg" => {
            &[SETTINGS_WINDOW, SETTINGS_CARD]
        }
        _ => &[],
    }
}

/// Chrome fills inside a toolkit card, including settings popup contents.
fn settings_popup_child(fill: &str) -> bool {
    matches!(fill, FIELD | HOVER | "chrome.accent" | "chrome.accent_soft")
}

fn chrome_card_child(fill: &str) -> bool {
    settings_popup_child(fill) || fill == MENU_HIGHLIGHT
}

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
    /// The slots that ended at the compiled colour instead of the tune, given
    /// up or walked all the way there. Nothing of the tune is left in them, so
    /// a page with a design colour of its own uses that.
    pub gave_way: BTreeSet<&'static str>,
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

    let mut live: BTreeSet<_> = authored.keys().copied().collect();
    let (served_chrome, served_alphas) = loop {
        let served_chrome = page.repair_colours(chrome, &authored, &mut live);
        let served = active(&served_chrome);
        // Weak text is the text colour faded, so a tuned text colour may
        // take a stronger fade than the design gives its own ink.
        let ink_tuned = live.contains("chrome.text");
        match page.repair_alphas(&served, design, alphas, ink_tuned) {
            Ok(served_alphas) => break (served_chrome, served_alphas),
            Err(row) => page.give_way_for_alpha(row, &served, design, &mut live),
        }
    };
    let served = active(&served_chrome);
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
    let gave_way = authored
        .keys()
        .filter_map(|name| slot(name))
        .filter(|(slot, _, role)| {
            served_chrome[*slot] != chrome[*slot]
                && served_chrome[*slot].0 == page.compiled(role).to_srgba8()
        })
        .map(|(slot, _, _)| *slot)
        .collect();
    Tuned {
        chrome: served_chrome,
        gave_way,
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
    over_opaque(premultiplied(top), bottom)
}

fn faded(colour: LinearRgba, alpha: f64) -> [u8; 4] {
    let alpha = alpha as f32;
    premultiplied(colour).map(|byte| (f32::from(byte) * alpha + 0.5) as u8)
}

/// An icon is painted in the mask colour and tinted with the text colour.
fn masked(ink: LinearRgba, mask: StyleColour) -> [u8; 4] {
    let ink = premultiplied(ink);
    let mask = premultiplied(from_bytes(mask.0));
    std::array::from_fn(|i| mul_byte(ink[i], mask[i]))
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
        Self {
            roles,
            contrast: context.contrast,
            surface,
            containers: [
                ("container.window", derived.background.base.to_linear()),
                ("container.sidebar", derived.primary.base.to_linear()),
                (
                    "container.card",
                    derived.background.component.base.to_linear(),
                ),
            ],
        }
    }

    fn compiled(&self, role: &str) -> LinearRgba {
        self.roles.values[role].colour
    }

    fn settings_surfaces(&self, window: LinearRgba) -> [LinearRgba; 3] {
        let page = over(self.containers[0].1, window);
        [
            page,
            over(self.containers[1].1, page),
            over(self.containers[2].1, page),
        ]
    }

    /// The least favourable colour is measured across the places that
    /// paint this fill, including controls inside a translucent popup.
    fn backgrounds(
        &self,
        name: &str,
        fill: LinearRgba,
        colour: &dyn Fn(&str) -> LinearRgba,
    ) -> impl Iterator<Item = LinearRgba> + use<> {
        let mut fills = [None; 8];
        fills[0] = Some(fill);
        if fill.alpha < 1.0 {
            let window = over(colour(WINDOW), self.surface);
            fills[0] = Some(
                if let Some(i) = self.containers.iter().position(|(n, _)| *n == name) {
                    self.settings_surfaces(window)[i]
                } else if name != WINDOW && name.starts_with("chrome.") {
                    over(fill, window)
                } else {
                    over(fill, self.surface)
                },
            );
            let parents = settings_parents(name);
            if !parents.is_empty() {
                let settings = self.settings_surfaces(window);
                for (slot, &parent) in fills[1..4].iter_mut().zip(parents) {
                    *slot = Some(over(fill, settings[parent]));
                }
            }
            if chrome_card_child(name) {
                let card = colour(CARD);
                fills[4] = Some(over(fill, over(card, window)));
                if card.alpha < 1.0 && settings_popup_child(name) {
                    for (slot, bg) in fills[5..].iter_mut().zip(self.settings_surfaces(window)) {
                        *slot = Some(over(fill, over(card, bg)));
                    }
                }
            }
        }
        fills.into_iter().flatten()
    }

    fn drawn(&self, pair: &ContrastPair, colour: &dyn Fn(&str) -> LinearRgba) -> f64 {
        let foreground = colour(pair.foreground);
        self.backgrounds(pair.background, colour(pair.background), colour)
            .map(|bg| pair.measure(over(foreground, bg), bg))
            .fold(f64::INFINITY, f64::min)
    }

    fn backdrop(&self, pair: &ContrastPair, name: &str, fill: LinearRgba) -> bool {
        fill.alpha < 1.0
            && match name {
                CARD => chrome_card_child(pair.background),
                WINDOW => {
                    (pair.background.starts_with("chrome.") && pair.background != WINDOW)
                        || (self.containers[0].1.alpha < 1.0
                            && self.containers.iter().any(|(n, _)| *n == pair.background))
                }
                _ => false,
            }
    }

    fn values(&self, active: &Active) -> BTreeMap<&'static str, Role> {
        let fixed = |colour| Role { colour, step: None };
        let mut values = self.roles.values.clone();
        values.extend([WINDOW, CARD].map(|name| (name, fixed(self.surface))));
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
                if pair.background == "surface" && pair.kind == PairKind::Contrast {
                    for ((name, fill), bg) in self
                        .containers
                        .into_iter()
                        .zip(self.settings_surfaces(self.surface))
                    {
                        if tuned || (active.contains_key(WINDOW) && fill.alpha < 1.0) {
                            let untuned = ratio(over(self.compiled(pair.foreground), bg), bg);
                            pairs.push(with(foreground, name, floor.min(untuned)));
                        }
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
                ratio: self.drawn(pair, &|name| values[name].colour),
            })
            .collect()
    }

    /// The compiler's floor pass, moving only tuned roles. A tune that no
    /// move can save gives way to the compiled colour, which meets its
    /// floors: a tuned fill first, so a good ink tune survives a bad fill.
    fn repair_colours(
        &self,
        chrome: &BTreeMap<String, StyleColour>,
        authored: &Active,
        live: &mut BTreeSet<&'static str>,
    ) -> BTreeMap<String, StyleColour> {
        let pairs = self.pairs(authored);
        let fallback = |name| {
            let (_, _, role) = slot(name).expect("an active chrome role");
            self.compiled(role)
        };
        let values = loop {
            let initial = authored
                .iter()
                .map(|(&name, &colour)| {
                    (
                        name,
                        if live.contains(name) {
                            colour
                        } else {
                            fallback(name)
                        },
                    )
                })
                .collect();
            let mut values = self.values(&initial);
            let repaired = Repair {
                pairs: &pairs,
                measure: &|p, colour| self.drawn(p, colour),
                backdrop: &|pair, name, fill| self.backdrop(pair, name, fill),
                movable: &|name| live.contains(name),
                passing_only: true,
            }
            .run(&mut values, self.contrast);
            if pairs.is_empty() || repaired.is_ok() {
                break values;
            }
            let failing: Vec<_> = pairs
                .iter()
                .filter(|p| self.drawn(p, &|name| values[name].colour) < p.floor_at(self.contrast))
                .collect();
            let mut give_way: BTreeSet<_> = failing
                .iter()
                .map(|p| p.background)
                .filter(|name| live.contains(name))
                .collect();
            if give_way.is_empty() {
                give_way = failing
                    .iter()
                    .map(|p| p.foreground)
                    .filter(|name| live.contains(name))
                    .collect();
            }
            // A compiled card child is opaque, so only the window can still be a backdrop.
            if give_way.is_empty()
                && live.contains(WINDOW)
                && failing
                    .iter()
                    .any(|p| self.backdrop(p, WINDOW, values[p.background].colour))
            {
                give_way.insert(WINDOW);
            }
            assert!(!give_way.is_empty(), "compiled colours meet their floors");
            live.retain(|name| !give_way.contains(name));
        };
        authored
            .iter()
            .map(|(name, was)| {
                let (slot, _, _) = slot(name).expect("an active chrome role");
                let colour = if values[name].colour == *was {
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
        let colour = |name: &str, role: &str| {
            active
                .get(name)
                .copied()
                .unwrap_or_else(|| self.compiled(role))
        };
        let text = colour("chrome.text", "ink");
        let primary_bg = colour("chrome.primary_bg", "accent");
        let primary_text = colour("chrome.primary_text", "on.accent");
        let ink = self.compiled("ink");
        let window = over(colour(WINDOW, "surface"), self.surface);
        let surfaces = std::iter::once(("surface", self.surface, self.surface))
            .chain(
                active
                    .iter()
                    .filter(|(name, _)| slot(name).is_some_and(|(_, _, role)| *role == "surface"))
                    .map(|(name, fill)| (*name, *fill, self.surface)),
            )
            .chain(
                self.containers
                    .into_iter()
                    .zip(self.settings_surfaces(window))
                    .zip(self.settings_surfaces(self.surface))
                    .map(|(((name, _), drawn), compiled)| (name, drawn, compiled)),
            );
        let weak_floor = pair_floor("ink.faint", "surface", self.contrast);
        let primary_floor = pair_floor("on.accent", "accent", self.contrast);
        let icon_floor = pair_floor("icon", "surface", self.contrast);

        let weak = |text, alpha, bg| ratio(over_opaque(faded(text, alpha), bg), bg);
        let primary = |fill, label, alpha, bg| {
            let fill = over_opaque(faded(fill, alpha), bg);
            ratio(over(label, fill), fill)
        };
        let icon = |text, mask, bg| ratio(over_opaque(masked(text, mask), bg), bg);

        let mut rows = Vec::new();
        for (background, drawn, compiled) in surfaces {
            let drawn = || self.backgrounds(background, drawn, &|name| colour(name, "surface"));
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
                drawn()
                    .map(|bg| weak(text, alphas.weak, bg))
                    .fold(f64::INFINITY, f64::min),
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
                    drawn()
                        .map(|bg| primary(primary_bg, primary_text, now, bg))
                        .fold(f64::INFINITY, f64::min),
                );
            }
            row(
                ICON_MASK,
                icon_floor,
                icon(ink, design.icon_mask, compiled),
                drawn()
                    .map(|bg| icon(text, alphas.icon_mask, bg))
                    .fold(f64::INFINITY, f64::min),
            );
        }
        rows
    }

    /// Raise a tuned fade until it passes, and the weak fade of a tuned text
    /// colour too: the user chose the colour, and the fade follows it. If no
    /// candidate passes, try the design token and return the failing row if
    /// even that cannot pass.
    fn repair_alphas(
        &self,
        active: &Active,
        design: Alphas,
        authored: Alphas,
        ink_tuned: bool,
    ) -> Result<Alphas, Measured> {
        let failure = |alphas: Alphas, name: &str| {
            self.alpha_rows(active, design, alphas)
                .into_iter()
                .find(|row| row.foreground == name && row.ratio < row.floor)
        };
        let raised = |from: f64, original: f64, name: &str, with: &dyn Fn(f64) -> Alphas| {
            if (from != original || (ink_tuned && name == WEAK))
                && let Some(alpha) = (0..=100)
                    .map(|step| (from + f64::from(step) / 100.0).min(1.0))
                    .find(|alpha| failure(with(*alpha), name).is_none())
            {
                return Ok(alpha);
            }
            failure(with(original), name).map_or(Ok(original), Err)
        };
        let mut served = authored;
        served.weak = raised(authored.weak, design.weak, WEAK, &|weak| Alphas {
            weak,
            ..served
        })?;
        served.primary_hover = raised(
            authored.primary_hover,
            design.primary_hover,
            PRIMARY_HOVER,
            &|primary_hover| Alphas {
                primary_hover,
                ..served
            },
        )?;
        served.primary_press = raised(
            authored.primary_press,
            design.primary_press,
            PRIMARY_PRESS,
            &|primary_press| Alphas {
                primary_press,
                ..served
            },
        )?;
        if failure(served, ICON_MASK).is_some() {
            served.icon_mask = design.icon_mask;
            if let Some(row) = failure(served, ICON_MASK) {
                return Err(row);
            }
        }
        Ok(served)
    }

    fn give_way_for_alpha(
        &self,
        row: Measured,
        served: &Active,
        design: Alphas,
        live: &mut BTreeSet<&'static str>,
    ) {
        let primary = matches!(row.foreground, PRIMARY_HOVER | PRIMARY_PRESS);
        let first = if primary {
            "chrome.primary_bg"
        } else {
            "chrome.text"
        };
        let parent_card = chrome_card_child(row.background).then_some(CARD);
        let parent_window =
            (row.background != "surface" && row.background != WINDOW).then_some(WINDOW);
        let candidates = std::iter::once(first)
            .chain(primary.then_some("chrome.primary_text"))
            .chain([row.background])
            .chain(parent_card)
            .chain(parent_window)
            .filter(|name| live.contains(name));
        let fallback = candidates
            .clone()
            .next()
            .unwrap_or_else(|| panic!("compiled alpha tokens meet their capped floors: {row:?}"));
        // The failed row was measured at the design token. Keep its
        // background in the trial even when it is the tune being replaced.
        let ink_last = (!primary && live.contains(first)).then_some(first);
        let cleared = candidates
            .filter(|name| Some(*name) != ink_last)
            .chain(ink_last)
            .filter_map(slot)
            .find(|&&(_, name, role)| {
                let mut trial = served.clone();
                trial.insert(name, from_bytes(self.compiled(role).to_srgba8()));
                self.alpha_rows(&trial, design, design)
                    .into_iter()
                    .any(|check| {
                        check.foreground == row.foreground
                            && check.background == row.background
                            && check.ratio >= check.floor
                    })
            })
            .map(|(_, name, _)| *name);
        live.remove(cleared.unwrap_or(fallback));
    }
}

#[cfg(test)]
#[path = "tuned_tests.rs"]
mod tests;
