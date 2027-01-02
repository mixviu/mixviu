// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Data-authored page browser, cards and controls. Policy and writes belong to Mix.
//! Visual tokens adapted from gold prefs cosmic.rs at 8779f3328.
use crate::widgets::Intent;
use design::cosmic_tables::{Density, Roundness};
use egui::{
    Align, Color32, CornerRadius, Layout, Rect, Response, RichText, Sense, Stroke, StrokeKind, Ui,
    pos2, vec2,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use toolkit::tooltip::TooltipResponse;

const EDIT_REPLY_TIMEOUT: f64 = 1.0;
const PLAIN_SECTION_HEADING_SCALE: f32 = 1.1;
const PREVIEW_GAP_SPACES: f32 = 3.0;
const PREVIEW_GAP_SHARE: f32 = 0.1;
const PREVIEW_WINDOW_INSET_SHARE: f32 = 0.1;
const SEGMENT_PADDING_SHARE: f32 = 0.25;
const SLIDER_AVAILABLE_SHARE: f32 = 0.5;
const IMAGE_WINDOW_INSET_SHARE: f32 = 0.17;
const IMAGE_WINDOW_WIDTH_SHARE: f32 = 0.66;
const MAX_AUTHORED_GRID_LENGTH: f64 = 64.0;
const MAX_AUTHORED_ROW_GAP: f64 = 64.0;
const DEFAULT_SLIDER_DIVISIONS: f64 = 20.0;
const MIN_PAINT_WIDTH: f32 = 1.0;

// Project the sizes used by Prefs so copying a Look for a child surface
// carries only the fields the widget needs.
macro_rules! sizes {
    ($($field:ident),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq)]
        struct Sizes {
            $($field: f32,)+
        }

        impl Sizes {
            fn from_style(style: &design::ResolvedStyle) -> Self {
                Self { $($field: style.$field as f32,)+ }
            }
        }
    };
}

sizes! {
    combo_width,
    control_small,
    focus_ring,
    hairline_width,
    icon_small,
    pane_inset,
    settings_item_height,
    settings_label_room,
    row_tall,
    slider_min_width,
    space_lg,
    control,
    space_mid,
    space_wide,
    space_xl,
    space_md,
    space_roomy,
    space_sm,
    space_snug,
    space_xs,
    text_display,
    text_label,
    text_small,
    text_title,
    toggle_box_radius,
    settings_alert_icon,
    settings_append_button_slot,
    settings_card_row_gap,
    settings_card_row_height,
    settings_child_height,
    settings_child_icon_inset,
    settings_child_icon_size,
    settings_child_title_inset,
    settings_child_trailing_inset,
    settings_colour_chip_padding,
    settings_colour_chip_radius,
    settings_colour_width,
    settings_condensed_width,
    settings_control_width,
    settings_drawer_title_size,
    settings_drawer_width,
    settings_form_label_width,
    settings_hex_width,
    settings_image_sample_height,
    settings_image_sample_left,
    settings_image_sample_top,
    settings_image_sample_width,
    settings_image_window_height,
    settings_image_window_top,
    settings_label_min_width,
    settings_number_width,
    settings_order_menu_width,
    settings_page_action_reserve,
    settings_page_heading_height,
    settings_page_width,
    settings_picker_height,
    settings_preview_caption_height,
    settings_preview_height,
    settings_preview_inset,
    settings_preview_sample_height,
    settings_preview_sample_inset,
    settings_preview_sample_radius,
    settings_preview_sample_width,
    settings_preview_top,
    settings_preview_width,
    settings_preview_window_height,
    settings_records_width,
    settings_round_preview_radius,
    settings_scheme_chip_size,
    settings_scheme_label_inset,
    settings_scheme_width_padding,
    settings_section_heading_height,
    settings_sidebar_width,
    settings_slider_slot_width,
    settings_slider_width,
    settings_soft_preview_radius,
    settings_swatch_check_inset,
    settings_swatch_size,
    settings_table_gap_x,
    settings_text_width,
    settings_toggle_width,
}

fn rgba(c: design::SrgbColour) -> Color32 {
    let [r, g, b, a] = c.to_srgba8();
    Color32::from_rgba_unmultiplied(r, g, b, a)
}

fn over(top: Color32, alpha: f32, base: Color32) -> Color32 {
    let mix = |t: u8, b: u8| (f32::from(t) * alpha + f32::from(b) * (1.0 - alpha)).round() as u8;
    Color32::from_rgb(
        mix(top.r(), base.r()),
        mix(top.g(), base.g()),
        mix(top.b(), base.b()),
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Ink {
    background: Color32,
    contrast: design::Contrast,
    text: Option<Color32>,
    icon: Option<Color32>,
    plain_text: Color32,
    plain_value: Color32,
    plain_icon: Color32,
    plain_warning: Color32,
    plain_accent: Color32,
    plain_on_accent: Color32,
}

impl Ink {
    fn strongest(&self) -> Color32 {
        let bg = design::roles::from_bytes(self.background.to_array());
        toolkit::style::colour(design::desktop_palette::tile_ink(bg))
    }

    fn choose(&self, role: &str, tune: Option<Color32>, plain: Color32) -> Color32 {
        tune.filter(|&c| self.readable(c, role))
            .or_else(|| self.readable(plain, role).then_some(plain))
            .unwrap_or_else(|| self.strongest())
    }

    fn readable(&self, colour: Color32, role: &str) -> bool {
        use design::roles::{PAIRS, from_bytes};
        let background = if role == "on.accent" {
            "accent"
        } else {
            "surface"
        };
        let pair = PAIRS
            .iter()
            .find(|p| p.foreground == role && p.background == background)
            .expect("shared contrast pair");
        let drawn = self.background.blend(colour);
        pair.measure(
            from_bytes(drawn.to_array()),
            from_bytes(self.background.to_array()),
        ) >= pair.floor_at(self.contrast)
    }
}

/// What the window draws with: the derived theme's roles, the density's
/// spacing and the roundness tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    ink: Option<Ink>,
    sizes: Sizes,
    pub dark: bool,
    pub window: Color32,
    pub sidebar: Color32,
    pub sidebar_selected: Color32,
    pub card: Color32,
    pub card_hover: Color32,
    pub text: Color32,
    pub icon: Color32,
    pub value: Color32,
    pub accent: Color32,
    pub on_accent: Color32,
    pub button: Color32,
    pub button_hover: Color32,
    pub track_off: Color32,
    pub knob: Color32,
    pub field: Color32,
    pub field_border: Color32,
    pub swatch_border: Color32,
    /// The control tint in effect (neutral 5, re-hued by the tint).
    pub control: Color32,
    pub warning: Color32,
    /// Spacing tokens xxs, xs, s, m, l, xl.
    pub xxs: f32,
    pub xs: f32,
    pub s: f32,
    pub m: f32,
    pub l: f32,
    pub xl: f32,
    /// Radius tokens xs, s, m, xl.
    pub r_xs: f32,
    pub r_s: f32,
    pub r_m: f32,
    pub r_xl: f32,
    pub density: Density,
}

impl Look {
    /// The look at the supplied density and roundness values.
    pub fn of(theme: &toolkit::Theme, values: &Value) -> Self {
        let mut look = Self::untuned(theme, values);
        if theme.overlay().chrome.is_empty() {
            return look;
        }
        let tune = |slot| theme.tuned_colour(slot);
        look.ink = Some(Ink {
            background: look.window,
            contrast: theme.context().contrast,
            text: tune("text"),
            icon: tune("icon"),
            plain_text: look.text,
            plain_value: look.value,
            plain_icon: look.icon,
            plain_warning: look.warning,
            plain_accent: look.accent,
            plain_on_accent: look.on_accent,
        });
        look.window = tune("chrome").unwrap_or(look.window);
        look.sidebar = tune("dock").unwrap_or(look.sidebar);
        look.sidebar_selected = tune("row_selected").unwrap_or(look.sidebar_selected);
        look.card = tune("card").unwrap_or(look.card);
        look.card_hover = tune("hover").unwrap_or(look.card_hover);
        look.accent = tune("accent").unwrap_or(look.accent);
        look.on_accent = tune("primary_text").unwrap_or(look.on_accent);
        // Standard buttons are secondary, as in toolkit::button::PushButton.
        look.button = tune("field").unwrap_or(look.button);
        look.button_hover = tune("hover").unwrap_or(look.button_hover);
        look.field = tune("field").unwrap_or(look.field);
        look.field_border = tune("field_border").unwrap_or(look.field_border);
        look.warning = tune("warning").unwrap_or(look.warning);
        let (fill, mut page) = look.layer(look.window);
        // A translucent window is checked against the actual root in draw.
        if look.window.a() == 255 {
            page.window = fill;
        }
        page
    }

    // A see-through window is checked over the root it is painted on, and gives
    // way to that root, not to an untuned window nobody painted.
    fn over_root(mut self, root: Color32) -> Self {
        let Some(ink) = self.ink.as_mut().filter(|_| self.window.a() < 255) else {
            return self;
        };
        ink.background = root;
        let composite = root.blend(self.window);
        let (fill, mut page) = self.layer(composite);
        if fill != composite {
            page.window = fill;
        }
        page
    }

    // Start from the served tunes on each surface, so a local fallback
    // never discards a readable tune on the next card or control.
    fn on(mut self, fill: Color32) -> Self {
        if let Some(ink) = &mut self.ink {
            ink.background = ink.background.blend(fill);
            self.text = ink.choose("ink", ink.text, ink.plain_text);
            self.value = ink.choose("ink", ink.text, ink.plain_value);
            let icon = ink.icon.filter(|&c| ink.readable(c, "icon")).or(ink.text);
            self.icon = ink.choose("icon", icon, ink.plain_icon);
        }
        self
    }

    // Some mid-tones cannot support the text floor even with black or white.
    // In that case keep the parent surface. Return the paint and inks together.
    pub(crate) fn layer(self, fill: Color32) -> (Color32, Self) {
        let child = self.on(fill);
        if let (Some(parent), Some(ink)) = (self.ink, child.ink)
            && !ink.readable(child.text, "ink")
        {
            let strongest = parent.strongest();
            let bg = if parent.readable(strongest, "ink") {
                parent.background
            } else {
                strongest
            };
            return (bg, self.on(bg));
        }
        (fill, child)
    }

    fn warning_ink(&self) -> Color32 {
        self.ink.map_or(self.warning, |ink| {
            ink.choose("warning", Some(self.warning), ink.plain_warning)
        })
    }

    fn radio_dot(&self) -> Color32 {
        self.ink.map_or(self.on_accent, |mut ink| {
            ink.background = ink.background.blend(self.accent);
            ink.choose("on.accent", Some(self.on_accent), ink.plain_on_accent)
        })
    }

    // A thumbnail can contain any colour. Paint the measured composite
    // opaquely so the pixels underneath cannot change the button contrast.
    pub(crate) fn thumbnail_button(&self) -> (Color32, Color32) {
        let (fill, button) = self.layer(self.button);
        // The cross is an icon, so an icon tune reaches it. Untuned, it keeps
        // the full-strength text colour it has always had.
        button
            .ink
            .map_or((fill, button.text), |ink| (ink.background, button.icon))
    }

    pub(crate) fn link_ink(&self, colour: Color32) -> Color32 {
        self.ink.map_or(colour, |ink| {
            ink.choose("link", Some(colour), ink.plain_accent)
        })
    }

    fn faded(&self, colour: Color32, alpha: f32) -> Color32 {
        let faded = colour.gamma_multiply(alpha);
        if self.ink.is_some_and(|ink| !ink.readable(faded, "ink")) {
            colour
        } else {
            faded
        }
    }

    fn untuned(theme: &toolkit::Theme, values: &Value) -> Self {
        let derived = design::seeds::derived_theme(theme.context());
        let p = &derived.palette;
        let density = match values["appearance.density"].as_str() {
            Some("compact") => Density::Compact,
            Some("spacious") => Density::Spacious,
            _ => Density::Standard,
        };
        let space = density.spacing();
        let radii = match values["appearance.roundness"].as_str() {
            Some("slightly_round") => Roundness::SlightlyRound.corner_radii(),
            // MixViu's Square is 0 on every token (key space F2).
            Some("square") => {
                let mut r = Roundness::Square.corner_radii();
                for token in [
                    &mut r.radius_xs,
                    &mut r.radius_s,
                    &mut r.radius_m,
                    &mut r.radius_l,
                    &mut r.radius_xl,
                ] {
                    *token = [0.0; 4];
                }
                r
            }
            _ => Roundness::Round.corner_radii(),
        };
        // In dark the sidebar is the primary container (five steps over the
        // window), a list card the background component (eight): spec 4
        // measures #272727 and #2E2E2E on #1B1B1B (Fable P10).
        let sidebar = rgba(derived.sidebar());
        let neutral5 = rgba(p.neutral[5]);
        let text = rgba(derived.primary.on);
        Self {
            ink: None,
            // Authored logical points, with density-dependent spacing read
            // separately from the COSMIC table.
            sizes: Sizes::from_style(&theme.raw_style()),
            dark: derived.is_dark,
            window: rgba(derived.background.base),
            sidebar,
            sidebar_selected: over(neutral5, 0.2, sidebar),
            card: rgba(derived.background.component.base),
            card_hover: rgba(derived.background.component.hover),
            control: derived.control(5).map_or(rgba(p.neutral[5]), rgba),
            text,
            icon: text.gamma_multiply(0.95),
            value: rgba(derived.primary.component.on),
            accent: rgba(derived.accent.base),
            on_accent: rgba(derived.accent.on),
            button: rgba(derived.button.base),
            button_hover: rgba(derived.button.hover),
            track_off: rgba(if derived.is_dark {
                p.neutral[6]
            } else {
                p.neutral[5]
            }),
            knob: rgba(p.neutral[2]),
            field: rgba(derived.primary.small_widget),
            field_border: rgba(p.neutral[4]),
            swatch_border: rgba(p.neutral[8]),
            warning: rgba(derived.warning.base),
            xxs: f32::from(space.space_xxs),
            xs: f32::from(space.space_xs),
            s: f32::from(space.space_s),
            m: f32::from(space.space_m),
            l: f32::from(space.space_l),
            xl: f32::from(space.space_xl),
            r_xs: radii.radius_xs[0] as f32,
            r_s: radii.radius_s[0] as f32,
            r_m: radii.radius_m[0] as f32,
            r_xl: radii.radius_xl[0] as f32,
            density,
        }
    }

    /// A one-line row's height (40 compact, 48, 56).
    pub fn row_height(&self) -> f32 {
        f32::from(self.density.settings_heights().row)
    }

    /// A row's side padding (16, 24, 32).
    pub fn row_pad(&self) -> f32 {
        self.m
    }

    fn card_margin(&self) -> egui::Margin {
        egui::Margin::symmetric(self.row_pad() as i8, self.sizes.space_sm.round() as i8)
    }

    pub fn radius(r: f32) -> CornerRadius {
        CornerRadius::same(r.clamp(0.0, 255.0) as u8)
    }
}

// Explicit sizes in a settings page are base sizes, like authored scene text.
pub(crate) fn text_size(ui: &Ui, size: f32) -> f32 {
    size * toolkit::ui_scale::of(ui.ctx()).text_scale as f32
}

pub(crate) fn text_font(ui: &Ui, size: f32) -> egui::FontId {
    egui::FontId::proportional(text_size(ui, size))
}

pub(crate) fn text_height(ui: &Ui, size: f32) -> f32 {
    let font = text_font(ui, size);
    ui.fonts_mut(|fonts| fonts.row_height(&font))
}

/// Paint one line of text, shortened to fit. True when it was shortened.
pub(crate) fn elided_text(
    ui: &Ui,
    rect: Rect,
    align: egui::Align2,
    text: &str,
    font: egui::FontId,
    ink: Color32,
) -> bool {
    let painter = ui.painter_at(rect);
    let mut job =
        egui::text::LayoutJob::single_section(text.into(), egui::TextFormat::simple(font, ink));
    job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width().max(0.0));
    let galley = painter.layout_job(job);
    let elided = galley.elided;
    let bounds = align.align_size_within_rect(galley.size(), rect);
    painter.galley(bounds.min, galley, ink);
    elided
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}
fn parse_colour(value: &str) -> Option<Color32> {
    let hex = value.strip_prefix('#')?;
    if ![6, 8].contains(&hex.len()) || !hex.is_ascii() {
        return None;
    }
    Some(Color32::from_rgba_unmultiplied(
        u8::from_str_radix(&hex[0..2], 16).ok()?,
        u8::from_str_radix(&hex[2..4], 16).ok()?,
        u8::from_str_radix(&hex[4..6], 16).ok()?,
        if hex.len() == 8 {
            u8::from_str_radix(&hex[6..8], 16).ok()?
        } else {
            255
        },
    ))
}
fn array(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}
fn rows(value: &Value) -> impl Iterator<Item = &Value> {
    array(&value["sections"])
        .chain(array(&value["drawer"]["sections"]))
        .flat_map(|s| array(&s["rows"]))
        .flat_map(|row| std::iter::once(row).chain(array(&row["detail_rows"])))
}
pub fn validate(value: &Value) -> Result<(), String> {
    if !value.is_object()
        || !value["title"].is_string()
        || !value["pages"].is_array()
        || array(&value["pages"]).count() > 128
        || !value["sections"].is_array()
    {
        return Err("page browser requires title, pages and sections".into());
    }
    let mut ids = BTreeSet::new();
    for row in rows(value) {
        if text(row, "id").is_empty()
            || !ids.insert(text(row, "id"))
            || !row["title"].is_string()
            || ![
                "toggle",
                "choice",
                "previews",
                "swatches",
                "number",
                "slider",
                "steps",
                "text",
                "link",
                "button",
                "info",
                "plain-row",
                "image",
                "buttons",
                "records",
                "table",
                "notes",
                "multitext",
                "secret",
                "tiles",
                "media-preview",
                "media-chooser",
                "display-picker",
                "file-pick",
                "colour",
                "ordered",
                "pick",
                "pick-list",
                "append-list",
                "colour-editor",
                "scene-fragment",
            ]
            .contains(&text(row, "kind"))
            || array(&row["choices"]).count() > 4096
        {
            return Err("invalid or duplicate browser row".into());
        }
        if row["kind"] == "scene-fragment" {
            crate::scene_fragment::validate(row)?;
        }
    }
    if ids.len() > 512 {
        return Err("browser row budget exceeded".into());
    }
    Ok(())
}
pub fn admit(value: &Value, action: &str, payload: &Value) -> Result<(), String> {
    let mut selected;
    let value = if payload["page"].is_string() && ["edit", "activate", "remove"].contains(&action) {
        if value["searching"] != true {
            return Err("search results are not open".into());
        }
        let group = array(&value["search_groups"])
            .find(|group| group["page"] == payload["page"])
            .ok_or("search result is no longer present")?;
        selected = value.clone();
        selected["sections"] = group["sections"].clone();
        selected["drawer"] = Value::Null;
        &selected
    } else {
        value
    };
    validate(value)?;
    match action {
        "fragment" => {
            let row = rows(value)
                .find(|r| r["id"] == payload["row"])
                .ok_or("unknown fragment row")?;
            if row["kind"] != "scene-fragment"
                || row["shown"] == false
                || !row["blocked"].is_null()
                || !payload["body"].is_object()
                || !array(&row["commands"]).any(|c| c == &payload["command"])
            {
                return Err("fragment event refused".into());
            }
            Ok(())
        }
        "query" if payload.as_str().is_some_and(|q| q.len() <= 65536) => Ok(()),
        "navigate" if array(&value["pages"]).any(|p| p["id"] == payload["page"]) => Ok(()),
        "edit" | "activate" | "remove" => {
            let row = rows(value)
                .find(|r| r["id"] == payload["row"])
                .ok_or("unknown browser row")?;
            if row["shown"] == false || !row["blocked"].is_null() {
                return Err("browser row is disabled".into());
            }
            if action == "remove"
                && !array(&row["choices"])
                    .any(|c| c["value"] == payload["value"] && c["removable"] == true)
            {
                return Err("tile cannot be removed".into());
            }
            if row["kind"] == "file-pick"
                && action == "edit"
                && !payload["value"].as_array().is_some_and(|paths| {
                    paths.len() <= 64
                        && paths
                            .iter()
                            .all(|p| p.as_str().is_some_and(|p| p.starts_with('/')))
                })
            {
                return Err("picker requires absolute paths".into());
            }
            if action == "edit"
                && !row["choices"].is_null()
                && !array(&row["choices"]).any(|c| c["value"] == payload["value"])
            {
                return Err("unknown browser choice".into());
            }
            if action == "edit" {
                match text(row, "kind") {
                    "toggle" if !payload["value"].is_boolean() => {
                        return Err("toggle requires boolean".into());
                    }
                    "number" | "slider" | "steps" if !payload["value"].is_number() => {
                        return Err("number requires number".into());
                    }
                    "text" | "multitext" | "secret" if !payload["value"].is_string() => {
                        return Err("field requires text".into());
                    }
                    _ => {}
                }
                if array(&row["choices"])
                    .any(|c| c["value"] == payload["value"] && c["enabled"] == false)
                {
                    return Err("choice is disabled".into());
                }
            }
            Ok(())
        }
        "drawer.close" => Ok(()),
        "focus.done" if value["focus_row"].is_string() => Ok(()),
        "problem" if payload["message"].is_string() => Ok(()),
        _ => Err("unknown browser action".into()),
    }
}
fn emit(events: &mut Vec<Intent>, id: &str, action: &str, value: Value) {
    events.push(Intent {
        id: id.into(),
        action: action.into(),
        value,
    });
}
// Keep native edits visible until their owner acknowledges them. Replaying an
// older model into TextEdit would otherwise clamp its caret back to zero.
pub(crate) fn typed_text(ctx: &egui::Context, key: egui::Id, accepted: &str) -> String {
    ctx.data_mut(|data| {
        let Some((mut base, mut writes)) = data.get_temp::<(String, Vec<String>)>(key) else {
            return accepted.to_owned();
        };
        if accepted != base {
            if let Some(at) = writes.iter().position(|value| value == accepted) {
                writes.drain(..=at);
                base = accepted.to_owned();
            } else {
                data.remove_temp::<(String, Vec<String>)>(key);
                return accepted.to_owned();
            }
        }
        let shown = writes
            .last()
            .cloned()
            .unwrap_or_else(|| accepted.to_owned());
        if writes.is_empty() {
            data.remove_temp::<(String, Vec<String>)>(key);
        } else {
            data.insert_temp(key, (base, writes));
        }
        shown
    })
}

pub(crate) fn typed_edit(ctx: &egui::Context, key: egui::Id, accepted: &str, edited: &str) {
    let now = ctx.input(|input| input.time);
    ctx.data_mut(|data| {
        data.insert_temp(key.with("edited"), now);
        let (base, mut writes) = data
            .get_temp::<(String, Vec<String>)>(key)
            .unwrap_or_else(|| (accepted.to_owned(), Vec::new()));
        if writes.last().is_none_or(|last| last != edited) {
            if writes.len() == 64 {
                writes.remove(0);
            }
            writes.push(edited.to_owned());
        }
        data.insert_temp(key, (base, writes));
    });
}

/// For a box without the focus. An owner that refuses an edit publishes nothing
/// new, so typed text goes once the owner has had a second to answer.
pub(crate) fn typed_left(ctx: &egui::Context, key: egui::Id) {
    let now = ctx.input(|input| input.time);
    let Some(edited) = ctx.data(|data| {
        data.get_temp::<(String, Vec<String>)>(key)?;
        data.get_temp::<f64>(key.with("edited"))
    }) else {
        return;
    };
    let left = EDIT_REPLY_TIMEOUT - (now - edited);
    if left > 0.0 {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(left));
    } else {
        typed_done(ctx, key);
    }
}

/// Show the owner's text again.
pub(crate) fn typed_done(ctx: &egui::Context, key: egui::Id) {
    ctx.data_mut(|data| {
        data.remove_temp::<(String, Vec<String>)>(key);
        data.remove_temp::<f64>(key.with("edited"));
    });
}

fn record(geometry: &mut BTreeMap<String, Rect>, id: &str, suffix: &str, response: &Response) {
    geometry.insert(format!("{id}.{suffix}"), response.rect);
    let key = egui::Id::unique((id, "browser-focus"));
    if response
        .ctx
        .data(|d| d.get_temp::<String>(key))
        .is_some_and(|row| suffix == format!("row.{row}"))
    {
        response.scroll_to_me(Some(Align::Center));
        let asked = response.ctx.data_mut(|d| {
            d.remove_temp::<String>(key);
            d.insert_temp(key.with("done"), true);
            d.get_temp::<String>(key.with("asked"))
        });
        if asked.is_some_and(|asked| first_time(&response.ctx, key.with("served"), asked)) {
            focus_first_control(response, key);
        }
    }
}
/// Call it before a row is drawn: what is registered from here on may be the
/// controls of that row. A page header can lie over a row that is scrolled up.
fn begin_row(ui: &Ui, id: &str, row: &str) {
    let key = egui::Id::unique((id, "browser-focus"));
    if ui.data(|d| d.get_temp::<String>(key)).as_deref() == Some(row) {
        let drawn = ui
            .ctx()
            .viewport(|v| v.this_pass.widgets.get_layer(ui.layer_id()).count());
        ui.data_mut(|d| d.insert_temp(key.with("drawn"), drawn));
    }
}
/// True once for each new `asked`. The model keeps a request for the keyboard
/// for many frames; granting it again would undo a Tab pressed meanwhile.
fn first_time(ctx: &egui::Context, key: egui::Id, asked: String) -> bool {
    ctx.data_mut(|d| {
        let first = d.get_temp::<String>(key).as_ref() != Some(&asked);
        if first {
            d.insert_temp(key, asked);
        }
        first
    })
}
/// Give the keyboard to the first control drawn inside this row, the one that
/// Tab would reach first. A row whose controls are all disabled takes nothing.
fn focus_first_control(row: &Response, key: egui::Id) {
    let drawn = row
        .ctx
        .data_mut(|d| d.remove_temp::<usize>(key.with("drawn")));
    let first = row.ctx.viewport(|v| {
        v.this_pass
            .widgets
            .get_layer(row.layer_id)
            .skip(drawn.unwrap_or(0))
            .find(|w| w.enabled && w.sense.is_focusable() && row.rect.contains(w.rect.center()))
            .map(|w| w.id)
    });
    if let Some(control) = first {
        row.ctx.memory_mut(|m| m.request_focus(control));
        row.ctx.request_repaint();
    }
}
const SIDEBAR_LOOK: &str = "viu.sidebar-look";

fn sidebar_card(ui: &mut Ui, id: &str, card: Rect, look: Look, focused: bool) -> (Ui, Look) {
    let (fill, look) = look.layer(look.sidebar);
    let surface = toolkit::pane_scroll::paint_surface(ui, card, Look::radius(look.r_s), fill);
    if focused {
        let chrome = toolkit::chrome::Chrome::of(ui.ctx());
        ui.painter().rect_stroke(
            card,
            Look::radius(look.r_s),
            Stroke::new(chrome.style.focus_ring as f32, chrome.palette.accent),
            StrokeKind::Inside,
        );
    }
    let mut side = ui.new_child(
        egui::UiBuilder::new()
            .id_salt((id, "sidebar"))
            .max_rect(card)
            .layout(Layout::top_down(Align::Min))
            .ui_stack_info(surface.with_tag_value(SIDEBAR_LOOK, look)),
    );
    side.spacing_mut().item_spacing.y = look.xxs.max(look.sizes.space_sm);
    (side, look)
}

pub(crate) fn sidebar_look(ui: &Ui) -> Option<Look> {
    ui.stack().iter().find_map(|entry| {
        entry
            .tags()
            .get_any(SIDEBAR_LOOK)?
            .downcast_ref::<Look>()
            .copied()
    })
}

/// Draws a side list's card, and returns the heading's rectangle if it has one.
pub(crate) fn sidebar_section(
    ui: &mut Ui,
    id: &str,
    focused: bool,
    title: Option<&str>,
    draw: impl FnOnce(&mut Ui),
) -> Option<Rect> {
    let theme = crate::appearance::session_theme(ui.ctx());
    let root = crate::appearance::root_surface(ui.ctx(), ui.visuals());
    let look = Look::of(&theme, &crate::appearance::sidebar_geometry(ui.ctx())).over_root(root);
    let area = ui.available_rect_before_wrap();
    let (mut side, look) = sidebar_card(ui, id, area, look, focused);
    let padding = f32::from(toolkit::panel::inset(ui));
    let scroll = &mut side.spacing_mut().scroll;
    scroll.bar_width = scroll.bar_width.min(padding);
    scroll.floating_width = scroll.floating_width.min(scroll.bar_width);
    let heading = if let Some(title) = title {
        let ink = look.ink.map_or(side.visuals().text_color(), |_| look.text);
        let mut list = sidebar_list(&mut side);
        let heading = toolkit::panel::heading(&mut list, title, ink);
        draw(&mut list);
        Some(heading)
    } else {
        draw(&mut side);
        None
    };
    ui.advance_cursor_after_rect(area);
    heading
}

fn sidebar_list(ui: &mut Ui) -> Ui {
    let card = ui.available_rect_before_wrap();
    let padding = f32::from(toolkit::panel::inset(ui)).min(card.width() / 2.0);
    ui.new_child(egui::UiBuilder::new().max_rect(card.shrink2(vec2(padding, 0.0))))
}

pub(crate) fn sidebar_row_inks(
    ui: &Ui,
    rect: Rect,
    look: Look,
    selected: bool,
    hovered: bool,
) -> (Color32, Color32, Color32) {
    use toolkit::collection;
    let hover = ui.visuals().widgets.hovered.weak_bg_fill;
    let (fill, row) = if !selected && hovered {
        look.layer(hover)
    } else {
        (hover, look)
    };
    collection::row_surface(ui, rect, selected, hovered && fill == hover);
    let row_ink = |secondary| {
        let shared = collection::row_ink(ui, selected, secondary);
        match row.ink {
            Some(ink) if !selected && secondary => {
                if ink.icon.is_some() || !ink.readable(shared, "icon") {
                    row.icon
                } else {
                    shared
                }
            }
            Some(_) if !selected => row.text,
            _ => shared,
        }
    };
    let icon = if look.ink.is_some_and(|ink| ink.icon.is_some()) {
        row_ink(true)
    } else {
        collection::sidebar_icon(ui, look.sidebar, selected)
    };
    (row_ink(false), row_ink(true), icon)
}

pub(crate) fn draw(
    ui: &mut Ui,
    id: &str,
    value: &Value,
    geometry: &mut BTreeMap<String, Rect>,
    events: &mut Vec<Intent>,
) -> Response {
    let area = ui.available_rect_before_wrap();
    let focus_key = egui::Id::unique((id, "browser-focus"));
    ui.ctx().data_mut(|d| {
        if let Some(row) = value["focus_row"].as_str() {
            d.insert_temp(focus_key, row.to_owned());
            // The row stays in the model until its owner has heard
            // `focus.done`; the keyboard moves once for each opening.
            d.insert_temp(
                focus_key.with("asked"),
                format!("{} {row}", value["query_epoch"]),
            );
        } else {
            d.remove_temp::<String>(focus_key);
        }
    });
    crate::media_gallery::begin(ui, id);
    let theme = crate::appearance::session_theme(ui.ctx());
    let root = crate::appearance::root_surface(ui.ctx(), ui.visuals());
    let look = Look::of(&theme, &value["settings"]).over_root(root);
    // Paint from the installed session theme, as the title band does. A
    // model revision can arrive independently of an effective auto-mode or
    // window theme change; it cannot be a palette invalidation key.
    ui.painter().rect_filled(area, 0.0, look.window);
    let condensed = area.width() < look.sizes.settings_condensed_width;
    let mut content = area;
    if !condensed || value["sidebar_open"] == true {
        let inset = look.sizes.pane_inset;
        let card = Rect::from_min_max(
            pos2(area.left() + inset, area.top()),
            pos2(
                area.left() + inset + look.sizes.settings_sidebar_width,
                area.bottom() - inset,
            ),
        );
        let (mut panel, look) = sidebar_card(ui, id, card, look, false);
        let mut side = sidebar_list(&mut panel);
        let inner = side.max_rect();
        let accepted_query = text(value, "query");
        let query_key = egui::Id::unique((
            ui.ctx().viewport_id(),
            id,
            "query-draft",
            value["query_epoch"].as_f64().unwrap_or(0.0).to_bits(),
        ));
        let mut query = typed_text(ui.ctx(), query_key, accepted_query);
        let body = egui::TextStyle::Body.resolve(side.style()).size;
        let field = toolkit::field::text_height(side.ctx(), body, 1);
        let (band, _) = toolkit::panel::header_band_for(&mut side, field);
        let mut search_row = toolkit::panel::header_row(&mut side, band);
        let r = search_row
            .scope(|ui| {
                let field_fill = theme.tuned_colour("field").unwrap_or(look.window);
                let (fill, search) = look.layer(field_fill);
                let ink = search.text;
                ui.visuals_mut().weak_text_color = Some(ink);
                ui.visuals_mut().text_edit_bg_color = Some(fill);
                if look.ink.is_some() {
                    ui.visuals_mut().override_text_color = Some(ink);
                }
                let field = toolkit::field::text_edit(
                    &mut query,
                    text(value, "search_hint"),
                    ui.available_width(),
                )
                .id_salt((id, "query"))
                .search(true)
                .clear_label(text(value, "search_clear"));
                ui.add(field)
            })
            .inner;
        record(geometry, id, "search", &r);
        let search_key = egui::Id::unique((id, "search-focus"));
        if value["search_focus"] != true {
            ui.ctx().data_mut(|d| d.remove_temp::<String>(search_key));
        } else if first_time(ui.ctx(), search_key, value["search_serial"].to_string()) {
            r.request_focus();
        }
        if r.changed() && side.is_enabled() {
            typed_edit(side.ctx(), query_key, accepted_query, &query);
            emit(events, id, "query", json!(query));
        }
        if r.has_focus() && side.input(|i| i.key_pressed(egui::Key::Escape)) {
            typed_edit(side.ctx(), query_key, accepted_query, "");
            emit(events, id, "query", json!(""));
            r.surrender_focus();
        }
        egui::ScrollArea::vertical()
            .id_salt((id, "pages-scroll"))
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(&mut side, |ui| {
                use toolkit::collection;
                let metrics = collection::sidebar_metrics(ui);
                ui.spacing_mut().item_spacing.y = 0.0;
                for p in array(&value["pages"]).filter(|p| p["parent"].is_null()) {
                    let (rect, r) = ui.allocate_exact_size(
                        vec2(
                            inner.width(),
                            collection::height(ui, collection::metrics(ui)),
                        ),
                        Sense::click(),
                    );
                    let selected = p["id"] == value["root"];
                    let (ink, _, icon_ink) =
                        sidebar_row_inks(ui, rect, look, selected, r.hovered());
                    let mut content = collection::sidebar_content(rect, metrics);
                    if let Some(glyph) = crate::icons::Icon::from_name(text(p, "icon")) {
                        let slot = Rect::from_center_size(
                            content.left_center() + vec2(metrics.icon / 2.0, 0.0),
                            egui::Vec2::splat(metrics.icon),
                        );
                        crate::icons::image_of(ui.ctx(), glyph, metrics.icon, icon_ink)
                            .paint_at(ui, slot);
                        content.min.x = (slot.right() + metrics.gap).min(content.right());
                    }
                    collection::label(
                        ui,
                        content,
                        text(p, "title"),
                        collection::row_font(ui, selected),
                        ink,
                        false,
                    );
                    if r.has_focus() {
                        collection::row_focus(ui, rect);
                    }
                    record(geometry, id, &format!("page.{}", text(p, "id")), &r);
                    r.widget_info(|| {
                        egui::WidgetInfo::selected(
                            egui::Role::Tab,
                            ui.is_enabled(),
                            p["id"] == value["root"],
                            text(p, "title"),
                        )
                    });
                    if r.clicked() {
                        emit(events, id, "navigate", json!({"page":p["id"]}));
                    }
                }
            });
        content.min.x =
            area.left() + (2.0 * look.sizes.pane_inset + look.sizes.settings_sidebar_width);
    }
    if value["drawer"].is_object() {
        let width = (look.sizes.settings_drawer_width + 2.0 * look.l).min(content.width());
        let rect = Rect::from_min_max(pos2(content.right() - width, content.top()), content.max);
        // Native right panels reserve one point at their edge before handing
        // the remaining rectangle to the drawer's own padding.
        let inner = Rect::from_min_max(
            pos2(rect.left() + look.sizes.hairline_width, rect.top()),
            rect.max,
        );
        let mut drawer = ui.new_child(
            egui::UiBuilder::new()
                .id_salt((id, "drawer"))
                .ui_stack_info(
                    toolkit::pane_scroll::boundary(rect.right())
                        .with_frame(egui::Frame::NONE.fill(look.window)),
                )
                .max_rect(inner.shrink2(vec2(look.l, look.s)))
                .layout(Layout::top_down(Align::Min)),
        );
        drawer.horizontal(|ui| {
            let font = toolkit::fonts::bound(
                ui.ctx(),
                toolkit::fonts::heading(text_size(ui, look.sizes.settings_drawer_title_size)),
            );
            ui.label(
                RichText::new(text(&value["drawer"], "title"))
                    .font(font)
                    .color(look.text),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(
                        toolkit::button::IconButton::new(toolkit::Icon::X)
                            .size(look.sizes.icon_small)
                            .tooltip(text(value, "drawer_close")),
                    )
                    .clicked()
                {
                    emit(events, id, "drawer.close", Value::Null);
                }
            });
        });
        drawer.add_space(look.m);
        if value["drawer"]["scroll"] == false {
            cards(
                &mut drawer,
                id,
                &value["drawer"]["sections"],
                &look,
                geometry,
                events,
            );
        } else {
            toolkit::pane_scroll::show(
                &mut drawer,
                egui::ScrollArea::vertical().id_salt((id, "drawer-scroll")),
                |ui| {
                    cards(
                        ui,
                        id,
                        &value["drawer"]["sections"],
                        &look,
                        geometry,
                        events,
                    );
                },
            );
        }
        content.max.x = rect.left();
    }
    let side = if condensed { look.s } else { look.l };
    let width = (content.width() - 2.0 * side).clamp(0.0, look.sizes.settings_page_width);
    let column = Rect::from_min_max(
        pos2(content.center().x - width / 2.0, content.top()),
        pos2(content.center().x + width / 2.0, content.bottom()),
    );
    let mut body = ui.new_child(
        egui::UiBuilder::new()
            .id_salt((id, "body"))
            .ui_stack_info(
                toolkit::pane_scroll::boundary(content.right())
                    .with_frame(egui::Frame::NONE.fill(look.window)),
            )
            .max_rect(column)
            .layout(Layout::top_down(Align::Min)),
    );
    body.set_width(width);
    if value["searching"] == true && !text(value, "query").trim().is_empty() {
        toolkit::pane_scroll::show(
            &mut body,
            egui::ScrollArea::vertical()
                .id_salt((id, "results"))
                .auto_shrink([false, false]),
            |ui| {
                if array(&value["search_groups"]).next().is_none() {
                    ui.label(
                        RichText::new(text(value, "search_empty"))
                            .size(text_size(ui, look.sizes.text_title))
                            .color(look.text),
                    );
                }
                for group in array(&value["search_groups"]) {
                    if let Some(parent) = group["parent_title"].as_str() {
                        ui.horizontal(|ui| {
                            ui.add_space(look.sizes.space_snug);
                            ui.label(
                                RichText::new(parent)
                                    .size(text_size(ui, look.sizes.text_title))
                                    .color(look.text),
                            );
                        });
                    }
                    let link = ui.add(
                        egui::Label::new(
                            RichText::new(text(group, "title"))
                                .size(text_size(ui, look.sizes.text_title))
                                .color(look.text),
                        )
                        .sense(Sense::click()),
                    );
                    link.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Link, true, text(group, "title"))
                    });
                    if link.clicked() {
                        emit(
                            events,
                            id,
                            "navigate",
                            json!({"page":group["page"],"row":group["row"]}),
                        );
                    }
                    ui.add_space(look.sizes.space_mid + look.xs);
                    for section in array(&group["sections"]) {
                        let before = events.len();
                        ui.horizontal(|ui| {
                            ui.add_space(look.l);
                            ui.vertical(|ui| {
                                cards(ui, id, &json!([section]), &look, geometry, events);
                            });
                        });
                        for event in &mut events[before..] {
                            if event.value.is_object() {
                                event.value["page"] = group["page"].clone();
                            }
                        }
                        ui.add_space(look.m);
                    }
                    ui.add_space(look.m);
                }
            },
        );
    } else {
        if !value["parent"].is_null() {
            let r = body
                .horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = look.sizes.space_sm;
                    ui.add(crate::icons::image_of(
                        ui.ctx(),
                        crate::icons::Icon::from_name("chevron-left").unwrap(),
                        look.sizes.icon_small,
                        look.text,
                    ));
                    ui.add(
                        egui::Label::new(
                            RichText::new(text(value, "parent_title"))
                                .color(look.text)
                                .size(text_size(ui, look.sizes.text_title)),
                        )
                        .sense(Sense::click()),
                    )
                })
                .inner;
            r.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::Role::Link,
                    ui.is_enabled(),
                    text(value, "parent_title"),
                )
            });
            record(geometry, id, "back", &r);
            if r.clicked() {
                emit(events, id, "navigate", json!({"page":value["parent"]}));
            }
            body.add_space(look.sizes.space_snug);
        }
        let title = body.painter().layout_no_wrap(
            text(value, "title").into(),
            toolkit::fonts::bound(
                body.ctx(),
                toolkit::fonts::heading(text_size(&body, look.sizes.text_display)),
            ),
            look.text,
        );
        let title_width = title.size().x;
        let extra_height = look
            .sizes
            .control_small
            .max(text_height(&body, look.sizes.text_title));
        let (rect, _) = body.allocate_exact_size(
            vec2(
                width,
                look.sizes.settings_page_heading_height.max(title.size().y),
            ),
            Sense::hover(),
        );
        body.painter().galley(
            pos2(rect.left(), rect.center().y - title.size().y / 2.0),
            title,
            look.text,
        );
        let extras_width: f32 = array(&value["extras"])
            .map(|e| {
                body.painter()
                    .layout_no_wrap(
                        text(e, "label").into(),
                        text_font(&body, look.sizes.text_title),
                        look.text,
                    )
                    .size()
                    .x
                    + look.sizes.settings_page_action_reserve
            })
            .sum();
        if extras_width > 0.0 {
            let slot = if title_width + look.l + extras_width <= width {
                rect
            } else {
                body.allocate_exact_size(
                    vec2(width, look.sizes.settings_item_height.max(extra_height)),
                    Sense::hover(),
                )
                .0
            };
            body.scope_builder(
                egui::UiBuilder::new()
                    .max_rect(slot)
                    .layout(Layout::right_to_left(Align::Center)),
                |ui| {
                    ui.spacing_mut().item_spacing.x = look.sizes.space_md;
                    for extra in array(&value["extras"])
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                    {
                        if extra["link"] == true {
                            let ink = if extra["enabled"] == true {
                                look.accent
                            } else {
                                look.accent.gamma_multiply(0.5)
                            };
                            let ink = look.link_ink(ink);
                            let galley = ui.painter().layout_no_wrap(
                                text(extra, "label").into(),
                                text_font(ui, look.sizes.text_title),
                                ink,
                            );
                            let (rect, response) = ui.allocate_exact_size(
                                vec2(galley.size().x + look.sizes.space_wide, extra_height),
                                Sense::hover(),
                            );
                            ui.painter().galley(
                                pos2(rect.left(), rect.center().y - galley.size().y / 2.0),
                                galley,
                                ink,
                            );
                            toolkit::button::paint_icon(
                                ui,
                                toolkit::Icon::MoveUpRight,
                                pos2(rect.right() - look.sizes.icon_small / 2.0, rect.center().y),
                                look.sizes.icon_small,
                                ink,
                            );
                            response.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::Role::Link,
                                    extra["enabled"] == true,
                                    text(extra, "label"),
                                )
                            });
                        } else {
                            ui.add_enabled_ui(extra["enabled"] == true, |ui| {
                                standard_button(ui, text(extra, "label"), &look);
                            });
                        }
                    }
                },
            );
        }
        body.add_space(look.m);
        if value["scroll_content"] == false {
            cards(&mut body, id, &value["sections"], &look, geometry, events);
        } else {
            toolkit::pane_scroll::show(
                &mut body,
                egui::ScrollArea::vertical()
                    .id_salt((id, "page", text(value, "page")))
                    .auto_shrink([false, false]),
                |ui| {
                    let width = ui.available_width();
                    // Keep the rows' automatic IDs stable as notices come and go.
                    ui.scope(|ui| {
                        for notice in array(&value["notices"]).filter_map(Value::as_str) {
                            browser_notice(ui, &look, notice);
                        }
                        if let Some(notice) = value["notice"].as_str().filter(|s| !s.is_empty()) {
                            browser_notice(ui, &look, notice);
                        }
                    });
                    if value["pending"].is_object() {
                        let (fill, look) = look.layer(look.card);
                        egui::Frame::NONE
                            .fill(fill)
                            .corner_radius(Look::radius(look.r_s))
                            .inner_margin(look.card_margin())
                            .show(ui, |ui| {
                                ui.set_width((width - 2.0 * look.row_pad()).max(0.0));
                                ui.set_min_height(look.sizes.settings_card_row_height);
                                ui.spacing_mut().item_spacing.y = 0.0;
                                ui.vertical(|ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(text(&value["pending"], "title"))
                                                .size(text_size(ui, look.sizes.text_title))
                                                .color(look.text),
                                        )
                                        .wrap(),
                                    );
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(text(&value["pending"], "description"))
                                                .size(text_size(ui, look.sizes.text_small))
                                                .color(look.text),
                                        )
                                        .wrap(),
                                    );
                                });
                            });
                    }
                    for (index, p) in array(&value["children"]).enumerate() {
                        if index > 0 {
                            ui.add_space(look.s);
                        }
                        let (rect, r) = ui.allocate_exact_size(
                            vec2(
                                width,
                                (look.sizes.settings_child_height + 2.0 * look.s).max(
                                    2.0 * (look.sizes.hairline_width
                                        + text_height(ui, look.sizes.text_title)),
                                ),
                            ),
                            Sense::click(),
                        );
                        let fill = if r.hovered() {
                            look.card_hover
                        } else {
                            look.card
                        };
                        let (fill, look) = look.layer(fill);
                        ui.painter().rect_filled(rect, Look::radius(look.r_s), fill);
                        if let Some(glyph) = toolkit::Icon::from_name(text(p, "icon")) {
                            toolkit::button::paint_icon(
                                ui,
                                glyph,
                                pos2(
                                    rect.left() + look.m + look.sizes.settings_child_icon_inset,
                                    rect.center().y,
                                ),
                                look.sizes.settings_child_icon_size,
                                look.icon,
                            );
                        }
                        let x = rect.left() + look.m + look.sizes.settings_child_title_inset;
                        let right =
                            (rect.right() - look.m - look.sizes.settings_child_trailing_inset)
                                .max(x);
                        elided_text(
                            ui,
                            Rect::from_min_max(
                                pos2(x, rect.top()),
                                pos2(right, rect.center().y - look.sizes.hairline_width),
                            ),
                            egui::Align2::LEFT_BOTTOM,
                            text(p, "title"),
                            text_font(ui, look.sizes.text_title),
                            look.text,
                        );
                        if !text(p, "description").is_empty() {
                            elided_text(
                                ui,
                                Rect::from_min_max(
                                    pos2(x, rect.center().y + look.sizes.hairline_width),
                                    pos2(right, rect.bottom()),
                                ),
                                egui::Align2::LEFT_TOP,
                                text(p, "description"),
                                text_font(ui, look.sizes.text_small),
                                look.text,
                            );
                        }
                        toolkit::button::paint_icon(
                            ui,
                            toolkit::Icon::ChevronRight,
                            pos2(
                                rect.right() - look.m - look.sizes.settings_child_icon_inset,
                                rect.center().y,
                            ),
                            look.sizes.settings_child_icon_size,
                            look.icon,
                        );
                        r.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::Role::Link,
                                ui.is_enabled(),
                                text(p, "title"),
                            )
                        });
                        focus_ring(ui, &r, rect, look.r_s, &look);
                        record(geometry, id, &format!("child.{}", text(p, "id")), &r);
                        if r.clicked() {
                            emit(events, id, "navigate", json!({"page":p["id"]}));
                        }
                    }
                    cards(ui, id, &value["sections"], &look, geometry, events);
                    if value["end_space"] == true {
                        ui.add_space(look.m);
                    }
                },
            );
        }
    }
    if ui
        .ctx()
        .data_mut(|d| d.remove_temp::<bool>(focus_key.with("done")))
        .unwrap_or(false)
    {
        emit(events, id, "focus.done", Value::Null);
    }
    crate::media_gallery::finish(ui, id, events);
    ui.allocate_rect(area, Sense::hover())
}
fn cards(
    ui: &mut Ui,
    id: &str,
    sections: &Value,
    look: &Look,
    geometry: &mut BTreeMap<String, Rect>,
    events: &mut Vec<Intent>,
) {
    for (section_index, section) in array(sections).enumerate() {
        if section["shown"] == false {
            continue;
        }
        if let Some(fraction) = section["height_fraction"].as_f64() {
            let height = ui.available_height() * fraction.clamp(0.0, 1.0) as f32;
            let mut inner = section.clone();
            inner["height_fraction"] = Value::Null;
            ui.allocate_ui(vec2(ui.available_width(), height), |ui| {
                ui.vertical(|ui| cards(ui, id, &json!([inner]), look, geometry, events));
            });
            continue;
        }
        if section["native_plain"] == true {
            if section_index > 0 {
                ui.add_space(look.l);
            }
            for (index, row) in array(&section["rows"])
                .filter(|r| r["shown"] != false && r["embedded"] != true)
                .enumerate()
            {
                if index > 0 {
                    ui.add_space(look.l);
                }
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width());
                    if crate::media_gallery::draws(text(row, "kind")) {
                        ui.add_enabled_ui(row["blocked"].is_null(), |ui| {
                            crate::media_gallery::draw(ui, id, row, look, geometry, events);
                        });
                        return;
                    }
                    // The shared button row has no place for a title of its own.
                    if text(row, "kind") == "buttons" && !text(row, "title").is_empty() {
                        toolkit::panel::section_label(ui, text(row, "title"));
                        ui.add_space(look.xs);
                    }
                    draw_inline_row(ui, id, row, look, geometry, events);
                });
            }
            continue;
        }
        if section["panel_group"] == true {
            toolkit::panel::group(
                ui,
                text(section, "id"),
                &[text(section, "title")],
                |ui, _| {
                    for row in array(&section["rows"]).filter(|r| r["shown"] != false) {
                        draw_inline_row(ui, id, row, look, geometry, events);
                    }
                },
            );
            continue;
        }
        if section["plain"] == true {
            if let Some(title) = section["title"].as_str() {
                if section_index > 0 {
                    toolkit::bars::hairline(ui);
                }
                ui.add_space(ui.spacing().item_spacing.y);
                let size = egui::TextStyle::Body.resolve(ui.style()).size;
                let font = toolkit::fonts::bound(
                    ui.ctx(),
                    toolkit::fonts::heading(size * PLAIN_SECTION_HEADING_SCALE),
                );
                ui.label(RichText::new(title).font(font).strong());
                ui.add_space(ui.spacing().item_spacing.y);
            }
            for row in array(&section["rows"]).filter(|r| r["shown"] != false) {
                if text(row, "kind") == "append-list" {
                    append_list(ui, id, row, look, geometry, events);
                } else if ["tiles", "media-preview", "file-pick"].contains(&text(row, "kind")) {
                    crate::media_gallery::draw(ui, id, row, look, geometry, events);
                } else {
                    draw_inline_row(ui, id, row, look, geometry, events);
                }
            }
            continue;
        }
        if section_index > 0 {
            ui.add_space(
                if array(sections)
                    .nth(section_index - 1)
                    .is_some_and(|s| s["native_plain"] == true)
                {
                    look.l
                } else {
                    look.m
                },
            );
        }
        if section["standalone"] == true {
            for row in array(&section["rows"]).filter(|r| r["shown"] != false) {
                begin_row(ui, id, text(row, "id"));
                let response = ui
                    .add_enabled_ui(row["blocked"].is_null(), |ui| {
                        standard_button(ui, text(row, "title"), look)
                    })
                    .inner;
                record(geometry, id, &format!("row.{}", text(row, "id")), &response);
                if response.clicked() {
                    emit(events, id, "activate", json!({"row":row["id"]}));
                }
            }
            continue;
        }
        if let Some(title) = section["title"].as_str() {
            let galley = ui.painter().layout_no_wrap(
                title.into(),
                toolkit::fonts::bound(
                    ui.ctx(),
                    toolkit::fonts::heading(text_size(ui, look.sizes.text_title)),
                ),
                look.text,
            );
            let (rect, _) = ui.allocate_exact_size(
                vec2(
                    galley.size().x,
                    look.sizes
                        .settings_section_heading_height
                        .max(galley.size().y),
                ),
                Sense::hover(),
            );
            ui.painter().galley(
                pos2(rect.left(), rect.center().y - galley.size().y / 2.0),
                galley,
                look.text,
            );
            ui.add_space(look.xs);
        }
        if let Some(notice) = section["notice"].as_str() {
            browser_notice(ui, look, notice);
            if array(&section["rows"]).next().is_none() {
                continue;
            }
        }
        let visible: Vec<_> = array(&section["rows"])
            .filter(|r| r["shown"] != false)
            .collect();
        let quiet = visible.len() > 1
            && visible
                .iter()
                .all(|r| r.get("reason").unwrap_or(&r["blocked"]).is_string());
        if quiet {
            let mut said = BTreeSet::new();
            for row in &visible {
                if let Some(reason) = row.get("reason").unwrap_or(&row["blocked"]).as_str()
                    && said.insert(reason)
                {
                    browser_notice(ui, look, reason);
                }
            }
        }
        let (fill, card) = look.layer(look.card);
        egui::Frame::NONE
            .fill(fill)
            .corner_radius(Look::radius(look.r_s))
            .show(ui, |ui| {
                let look = &card;
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 0.0;
                for (index, row) in array(&section["rows"])
                    .filter(|r| r["shown"] != false)
                    .filter(|r| {
                        r["kind"] != "ordered"
                            || array(&r["items"]).next().is_some()
                            || r.get("reason").unwrap_or(&r["blocked"]).is_string()
                    })
                    .enumerate()
                {
                    if index > 0 {
                        ui.add_space(look.sizes.settings_card_row_gap);
                    }
                    if quiet {
                        let mut row = row.clone();
                        row["reason"] = Value::Null;
                        draw_row(ui, id, &row, look, geometry, events);
                    } else {
                        draw_row(ui, id, row, look, geometry, events);
                    }
                }
            });
        for row in &visible {
            if row["kind"] == "ordered" && row["add_label"].is_string() {
                ui.add_space(look.xs);
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    if ui
                        .add_enabled_ui(
                            row["blocked"].is_null()
                                && array(&row["items"]).count()
                                    < row["max_items"].as_u64().unwrap_or(64) as usize,
                            |ui| standard_button(ui, text(row, "add_label"), look),
                        )
                        .inner
                        .clicked()
                    {
                        emit(events, id, "activate", json!({"row":row["id"]}));
                    }
                });
            }
        }
    }
}
fn browser_notice(ui: &mut Ui, look: &Look, notice: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.add(crate::icons::image_of(
            ui.ctx(),
            crate::icons::Icon::from_name("circle-alert").unwrap(),
            look.sizes.icon_small,
            look.warning_ink(),
        ));
        ui.label(
            RichText::new(notice)
                .size(text_size(ui, look.sizes.text_small))
                .color(look.text),
        );
    });
    ui.add_space(look.xs);
}
struct Labels {
    title: std::sync::Arc<egui::Galley>,
    description: Option<std::sync::Arc<egui::Galley>>,
    reason: Option<std::sync::Arc<egui::Galley>>,
}
impl Labels {
    fn new(ui: &Ui, row: &Value, look: &Look, width: f32) -> Self {
        let lay = |s: &str, size, width: f32| {
            ui.painter().layout(
                s.into(),
                text_font(ui, size),
                look.text,
                width.max(MIN_PAINT_WIDTH),
            )
        };
        Self {
            title: lay(text(row, "title"), look.sizes.text_title, width),
            description: row["description"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|s| lay(s, look.sizes.text_small, width)),
            reason: row
                .get("reason")
                .unwrap_or(&row["blocked"])
                .as_str()
                .map(|s| lay(s, look.sizes.text_small, width - look.sizes.icon_small)),
        }
    }
    fn height(&self, look: &Look) -> f32 {
        self.title.size().y
            + self
                .description
                .as_ref()
                .map_or(0.0, |g| look.sizes.space_xs + g.size().y)
            + self
                .reason
                .as_ref()
                .map_or(0.0, |g| look.sizes.space_xs + g.size().y)
    }
    fn paint(self, ui: &Ui, look: &Look, mut at: egui::Pos2) {
        let height = self.title.size().y;
        ui.painter().galley(at, self.title, look.text);
        at.y += height + look.sizes.space_xs;
        if let Some(g) = self.description {
            let h = g.size().y;
            ui.painter().galley(at, g, look.text);
            at.y += h + look.sizes.space_xs;
        }
        if let Some(g) = self.reason {
            toolkit::button::paint_icon(
                ui,
                toolkit::Icon::CircleAlert,
                at + vec2(look.sizes.space_snug, look.sizes.space_md),
                look.sizes.settings_alert_icon,
                look.warning_ink(),
            );
            ui.painter()
                .galley(at + vec2(look.sizes.icon_small, 0.0), g, look.text);
        }
    }
}
fn focus_ring(ui: &Ui, response: &Response, rect: Rect, radius: f32, look: &Look) {
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(look.sizes.hairline_width),
            Look::radius(radius),
            Stroke::new(look.sizes.hairline_width, look.accent),
            StrokeKind::Outside,
        );
    }
}
/// The height of a [`standard_button`]: a drawn line is rounded up, so this is too.
fn standard_button_height(ui: &Ui, look: &Look) -> f32 {
    let line = design::geometry::even_min(text_height(ui, look.sizes.text_title));
    f32::from(look.density.settings_heights().button).max(line)
}

fn standard_button(ui: &mut Ui, text: &str, look: &Look) -> Response {
    let height = standard_button_height(ui, look);
    // The fill (and hence the ink) is known only after hover testing.
    let colour = if look.ink.is_some() {
        Color32::PLACEHOLDER
    } else {
        look.text
    };
    let galley =
        ui.painter()
            .layout_no_wrap(text.into(), text_font(ui, look.sizes.text_title), colour);
    let (rect, response) = ui.allocate_exact_size(
        vec2(
            galley.size().x + look.sizes.space_xl,
            height.max(galley.size().y),
        ),
        Sense::click(),
    );
    let fill = if !ui.is_enabled() {
        look.button.gamma_multiply(0.5)
    } else if response.hovered() {
        look.button_hover
    } else {
        look.button
    };
    let (fill, button) = look.layer(fill);
    ui.painter()
        .rect_filled(rect, Look::radius(look.r_xl), fill);
    let ink = button.text;
    ui.painter().galley(
        rect.center() - galley.size() / 2.0,
        galley,
        if ui.is_enabled() {
            ink
        } else {
            button.faded(ink, 0.65)
        },
    );
    focus_ring(ui, &response, rect, look.r_xl, look);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), text));
    response
}
fn radio_rows(
    ui: &mut Ui,
    id: &str,
    row: &Value,
    look: &Look,
    geometry: &mut BTreeMap<String, Rect>,
    events: &mut Vec<Intent>,
) {
    let key = text(row, "id");
    if let Some(reason) = row.get("reason").unwrap_or(&row["blocked"]).as_str() {
        egui::Frame::NONE
            .inner_margin(look.card_margin())
            .show(ui, |ui| browser_notice(ui, look, reason));
        ui.add_space(look.sizes.settings_card_row_gap);
    }
    for (index, choice) in array(&row["choices"]).enumerate() {
        if index > 0 {
            ui.add_space(look.sizes.settings_card_row_gap);
        }
        let selected = choice["value"] == row["value"];
        let response = egui::Frame::NONE
            .inner_margin(look.card_margin())
            .show(ui, |ui| {
                ui.set_min_height(look.sizes.settings_card_row_height);
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let side = toolkit::toggle::box_of(ui.ctx());
                    let (mark, _) = ui.allocate_exact_size(vec2(side, side), Sense::hover());
                    ui.add_space(look.xs);
                    if text(choice, "description").is_empty() {
                        ui.label(
                            RichText::new(text(choice, "label"))
                                .size(text_size(ui, look.sizes.text_title))
                                .color(look.text),
                        );
                    } else {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = look.sizes.space_xs;
                            ui.label(
                                RichText::new(text(choice, "label"))
                                    .size(text_size(ui, look.sizes.text_title))
                                    .color(look.text),
                            );
                            if let Some(description) =
                                choice["description"].as_str().filter(|s| !s.is_empty())
                            {
                                ui.label(
                                    RichText::new(description)
                                        .size(text_size(ui, look.sizes.text_small))
                                        .color(look.text),
                                );
                            }
                        });
                    }
                    mark
                })
                .inner
            });
        let mark = response.inner;
        let response = response.response;
        let click = ui
            .add_enabled_ui(row["blocked"].is_null(), |ui| {
                let click = ui.interact(
                    response.rect,
                    response.id.with((key, index)),
                    Sense::click(),
                );
                click.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::Role::RadioButton,
                        ui.is_enabled(),
                        selected,
                        text(choice, "label"),
                    )
                });
                toolkit::toggle::paint_radio(
                    ui,
                    mark,
                    &click,
                    selected,
                    Some(toolkit::toggle::RadioAppearance {
                        selected: look.accent,
                        well: look.field,
                        outline: look.swatch_border,
                        hover: look.text,
                        dot: look.radio_dot(),
                    }),
                );
                click
            })
            .inner;
        record(geometry, id, &format!("row.{key}.choice.{index}"), &click);
        if selected {
            record(geometry, id, &format!("row.{key}"), &response);
        }
        if click.clicked() && row["blocked"].is_null() && !selected {
            emit(
                events,
                id,
                "edit",
                json!({"row":key,"value":choice["value"]}),
            );
        }
    }
}
fn draw_row(
    ui: &mut Ui,
    id: &str,
    row: &Value,
    look: &Look,
    geometry: &mut BTreeMap<String, Rect>,
    events: &mut Vec<Intent>,
) {
    if row["kind"] == "plain-row" {
        egui::Frame::NONE
            .inner_margin(look.card_margin())
            .show(ui, |ui| {
                ui.set_min_height(look.sizes.settings_card_row_height);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(text(row, "title"))
                            .size(text_size(ui, look.sizes.text_title))
                            .color(look.text),
                    );
                });
            });
        return;
    }
    begin_row(ui, id, text(row, "id"));
    if row["kind"] == "choice" && row["presentation"] == "radio" {
        radio_rows(ui, id, row, look, geometry, events);
        return;
    }
    if row["kind"] == "ordered" {
        draw_ordered(ui, id, row, look, geometry, events);
        return;
    }
    let key = text(row, "id");
    let kind = text(row, "kind");
    let mut edited = None;
    let response = egui::Frame::NONE
        .inner_margin(look.card_margin())
        .show(ui, |ui| {
            let width = ui.available_width();
            ui.set_width(width);
            let stacked = row["presentation"] != "dropdown"
                && matches!(kind, "choice" | "previews" | "swatches" | "image");
            let control_width = match kind {
                "toggle" => look.sizes.settings_toggle_width,
                "link" => look.sizes.icon_small,
                "colour" => {
                    if row["auto_link"] == true && row["value"] == "auto" {
                        text_width(ui, text(row, "auto_label"), look.sizes.text_title)
                            + look.sizes.settings_label_room
                    } else {
                        look.sizes.settings_colour_width
                    }
                }
                "number" => look.sizes.settings_number_width,
                "slider" | "steps" => look.sizes.settings_slider_slot_width,
                // One long choice must not push the control under its label.
                "choice" if !stacked => dropdown_width(ui, row).min(
                    (width - look.xs - look.sizes.settings_label_min_width)
                        .max(look.sizes.combo_width),
                ),
                "buttons" => {
                    let widths = array(&row["choices"]).map(|item| row_button(item).width(ui));
                    (widths.map(|width| width + look.xs).sum::<f32>() - look.xs).max(0.0)
                }
                "pick" => {
                    text_width(ui, text(row, "display_value"), look.sizes.text_title)
                        + look.sizes.settings_label_room
                }
                "info" => text_width(ui, text(row, "value"), look.sizes.text_title),
                _ => look.sizes.settings_control_width,
            };
            let beside =
                !stacked && width - control_width - look.xs >= look.sizes.settings_label_min_width;
            if beside {
                let labels = Labels::new(ui, row, look, width - control_width - look.xs);
                let height = labels.height(look);
                let (rect, _) = ui.allocate_exact_size(
                    vec2(width, height.max(look.sizes.settings_card_row_height)),
                    Sense::hover(),
                );
                labels.paint(ui, look, pos2(rect.left(), rect.center().y - height / 2.0));
                // Tab follows drawing order, so buttons are drawn left to right.
                let (left, layout) = if kind == "buttons" {
                    (
                        rect.right() - control_width,
                        Layout::left_to_right(Align::Center),
                    )
                } else {
                    (
                        rect.right() - control_width - look.xs,
                        Layout::right_to_left(Align::Center),
                    )
                };
                let slot = Rect::from_min_max(pos2(left, rect.top()), rect.max);
                ui.scope_builder(egui::UiBuilder::new().max_rect(slot).layout(layout), |ui| {
                    ui.add_enabled_ui(row["blocked"].is_null(), |ui| {
                        edited = draw_control(ui, id, row, look, geometry, events);
                    });
                });
            } else {
                if kind != "previews" || !row.get("reason").unwrap_or(&row["blocked"]).is_null() {
                    let labels = Labels::new(ui, row, look, width);
                    let (rect, _) =
                        ui.allocate_exact_size(vec2(width, labels.height(look)), Sense::hover());
                    labels.paint(ui, look, rect.min);
                    ui.add_space(look.xs);
                }
                let control = |ui: &mut Ui| {
                    ui.add_enabled_ui(row["blocked"].is_null(), |ui| {
                        edited = draw_control(ui, id, row, look, geometry, events);
                    });
                };
                if kind == "buttons" {
                    ui.horizontal_wrapped(control);
                } else {
                    ui.horizontal(control);
                }
            }
        })
        .response;
    if kind == "link" || kind == "pick" {
        let click = ui
            .add_enabled_ui(row["blocked"].is_null(), |ui| {
                ui.interact(response.rect, response.id.with("go"), Sense::click())
            })
            .inner;
        click.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::Role::Link,
                row["blocked"].is_null(),
                text(row, "title"),
            )
        });
        if click.clicked() && row["blocked"].is_null() {
            emit(events, id, "activate", json!({"row":key}));
        }
        focus_ring(ui, &click, response.rect, look.r_s, look);
    }
    // After the click of the row itself, so that a link can take the keyboard too.
    record(geometry, id, &format!("row.{key}"), &response);
    if let Some(value) = edited {
        emit(events, id, "edit", json!({"row":key,"value":value}));
    }
}
fn draw_control(
    ui: &mut Ui,
    id: &str,
    row: &Value,
    look: &Look,
    geometry: &mut BTreeMap<String, Rect>,
    events: &mut Vec<Intent>,
) -> Option<Value> {
    let key = text(row, "id");
    let mut edit = None;
    match text(row, "kind") {
        "previews" => {
            let gap = (look.xl * PREVIEW_GAP_SPACES).min(ui.available_width() * PREVIEW_GAP_SHARE);
            let width = look
                .sizes
                .settings_preview_width
                .min((ui.available_width() - gap) / 2.0)
                .max(MIN_PAINT_WIDTH);
            let (area, _) = ui.allocate_exact_size(
                vec2(
                    ui.available_width(),
                    look.sizes.settings_preview_height
                        + look
                            .sizes
                            .settings_preview_caption_height
                            .max(look.sizes.space_md + text_height(ui, look.sizes.text_title)),
                ),
                Sense::hover(),
            );
            let left = area.center().x - width - gap / 2.0;
            for (index, choice) in array(&row["choices"]).enumerate() {
                let dark = choice["value"] == "dark";
                let palette = if dark {
                    &design::cosmic_tables::DARK_PALETTE
                } else {
                    &design::cosmic_tables::LIGHT_PALETTE
                };
                let rect = Rect::from_min_size(
                    pos2(left + index as f32 * (width + gap), area.top()),
                    vec2(width, look.sizes.settings_preview_height),
                );
                let r = ui.interact(rect, ui.scope_id().with((id, key, index)), Sense::click());
                ui.painter()
                    .rect_filled(rect, Look::radius(look.r_s), rgba(palette.gray_1));
                let inset = (rect.width() * PREVIEW_WINDOW_INSET_SHARE)
                    .min(look.sizes.settings_preview_inset);
                let inner = Rect::from_min_size(
                    rect.min + vec2(inset, look.sizes.settings_preview_top),
                    vec2(
                        rect.width() - 2.0 * inset,
                        look.sizes.settings_preview_window_height,
                    ),
                );
                ui.painter().rect_filled(
                    inner,
                    Look::radius(look.r_s),
                    rgba(palette.neutral[if dark { 2 } else { 1 }]),
                );
                ui.painter().rect_filled(
                    Rect::from_min_size(
                        inner.min + egui::Vec2::splat(look.sizes.settings_preview_sample_inset),
                        vec2(
                            look.sizes.settings_preview_sample_width,
                            look.sizes.settings_preview_sample_height,
                        ),
                    ),
                    Look::radius(look.r_xs),
                    look.accent,
                );
                // The palette can advance before the settings model refresh.
                let selected = dark == look.dark;
                if selected {
                    ui.painter().rect_stroke(
                        rect,
                        Look::radius(look.r_s),
                        Stroke::new(look.sizes.focus_ring, look.accent),
                        StrokeKind::Inside,
                    );
                }
                ui.painter().text(
                    pos2(rect.center().x, rect.bottom() + look.sizes.space_md),
                    egui::Align2::CENTER_TOP,
                    text(choice, "label"),
                    text_font(ui, look.sizes.text_title),
                    look.text,
                );
                r.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::Role::RadioButton,
                        ui.is_enabled(),
                        selected,
                        text(choice, "label"),
                    )
                });
                focus_ring(ui, &r, rect, look.r_s, look);
                record(geometry, id, &format!("row.{key}.choice.{index}"), &r);
                if r.clicked() && !selected {
                    edit = Some(choice["value"].clone());
                }
            }
        }
        "swatches" => {
            let palette = if row["resolved_dark"].as_bool().unwrap_or(look.dark) {
                &design::cosmic_tables::DARK_PALETTE
            } else {
                &design::cosmic_tables::LIGHT_PALETTE
            };
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(look.m, look.m);
                for (index, choice) in array(&row["choices"]).enumerate() {
                    let (rect, r) = ui.allocate_exact_size(
                        egui::Vec2::splat(look.sizes.settings_swatch_size),
                        Sense::click(),
                    );
                    let colour = palette
                        .swatch(text(choice, "palette"))
                        .map(rgba)
                        .or_else(|| parse_colour(text(choice, "colour")))
                        .unwrap_or(look.accent);
                    ui.painter()
                        .rect_filled(rect, Look::radius(look.r_s), colour);
                    let selected = choice["value"] == row["value"];
                    if selected {
                        toolkit::button::paint_icon(
                            ui,
                            toolkit::Icon::Check,
                            rect.left_bottom()
                                + vec2(
                                    look.sizes.settings_swatch_check_inset,
                                    -look.sizes.settings_swatch_check_inset,
                                ),
                            look.sizes.icon_small,
                            Color32::WHITE,
                        );
                    }
                    r.widget_info(|| {
                        egui::WidgetInfo::selected(
                            egui::Role::RadioButton,
                            ui.is_enabled(),
                            selected,
                            text(choice, "label"),
                        )
                    });
                    focus_ring(ui, &r, rect, look.r_s, look);
                    record(geometry, id, &format!("row.{key}.choice.{index}"), &r);
                    if r.clicked() && !selected {
                        edit = Some(choice["value"].clone());
                    }
                }
                if let Some(name) = row["custom_label"].as_str() {
                    let (rect, r) = ui.allocate_exact_size(
                        egui::Vec2::splat(look.sizes.settings_swatch_size),
                        Sense::click(),
                    );
                    if let Some(colour) = parse_colour(text(row, "value")) {
                        ui.painter()
                            .rect_filled(rect, Look::radius(look.r_s), colour);
                    } else {
                        ui.painter().rect_stroke(
                            rect,
                            Look::radius(look.r_s),
                            Stroke::new(look.sizes.hairline_width, look.swatch_border),
                            StrokeKind::Inside,
                        );
                        toolkit::button::paint_icon(
                            ui,
                            toolkit::Icon::Plus,
                            rect.center(),
                            look.sizes.icon_small,
                            look.icon,
                        );
                    }
                    r.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), name)
                    });
                    record(geometry, id, &format!("row.{key}.custom"), &r);
                    if r.clicked() {
                        emit(events, id, "activate", json!({"row":key}));
                    }
                }
            });
        }
        "choice" if row["presentation"] == "colour-grid" => {
            let grid = &row["grid"];
            let length = |group: &str, name: &str, default: f32| {
                grid[group][name]
                    .as_f64()
                    .filter(|n| n.is_finite() && *n > 0.0 && *n <= MAX_AUTHORED_GRID_LENGTH)
                    .map_or(default, |n| n as f32)
            };
            let chip = length("chip", "height", look.sizes.space_roomy);
            let chip_width = length("chip", "width", look.sizes.space_roomy);
            let count = |group: &str, name: &str, default: usize| {
                grid[group][name]
                    .as_u64()
                    .filter(|n| (1..=8).contains(n))
                    .map_or(default, |n| n as usize)
            };
            let columns = count("layout", "columns", 2);
            let rows = count("column", "rows", 3);
            let font_size = length("name", "size", look.sizes.text_small);
            let height = length("item", "height", look.sizes.settings_item_height)
                .max(text_height(ui, font_size));
            let padding = length("item", "padding", look.sizes.settings_colour_chip_padding);
            let radius = length("item", "radius", look.sizes.settings_colour_chip_radius);
            let gap = length("layout", "gap", look.sizes.space_snug);
            let row_gap = length("column", "gap", look.sizes.space_sm);
            let outline = length("item", "outline_width", look.sizes.hairline_width);
            let theme = crate::appearance::session_theme(ui.ctx());
            let (raised, accent) =
                design::desktop_tint::grid_treatment(theme.dictionary(), theme.context());
            let (raised, accent) = (
                toolkit::style::colour(raised),
                toolkit::style::colour(accent),
            );
            let choices = array(&row["choices"]).collect::<Vec<_>>();
            let each = ((ui.available_width() - gap * columns.saturating_sub(1) as f32)
                / columns as f32)
                .max(MIN_PAINT_WIDTH);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for col in 0..columns {
                    ui.vertical(|ui| {
                        ui.set_width(each);
                        ui.spacing_mut().item_spacing.y = row_gap;
                        for (index, choice) in
                            choices.iter().enumerate().skip(col * rows).take(rows)
                        {
                            let selected = choice["value"] == row["value"];
                            let (rect, r) =
                                ui.allocate_exact_size(vec2(each, height), Sense::click());
                            let ink = if selected || r.hovered() {
                                let fill = if selected { raised } else { look.card_hover };
                                let (fill, item) = look.layer(fill);
                                ui.painter().rect_filled(rect, Look::radius(radius), fill);
                                item.text
                            } else {
                                look.text
                            };
                            if let Some((fill, _)) = scheme_swatch(
                                text(choice, "value"),
                                row["resolved_dark"].as_bool().unwrap_or(look.dark),
                            ) {
                                let chip_rect = Rect::from_center_size(
                                    pos2(rect.left() + padding + chip_width / 2.0, rect.center().y),
                                    vec2(chip_width, chip),
                                );
                                ui.painter()
                                    .rect_filled(chip_rect, Look::radius(radius), fill);
                            }
                            ui.painter().text(
                                pos2(rect.left() + padding + chip_width + gap, rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                text(choice, "label"),
                                text_font(ui, font_size),
                                ink,
                            );
                            if selected {
                                ui.painter().rect_stroke(
                                    rect,
                                    Look::radius(radius),
                                    Stroke::new(outline, accent),
                                    StrokeKind::Inside,
                                );
                            }
                            r.widget_info(|| {
                                egui::WidgetInfo::selected(
                                    egui::Role::RadioButton,
                                    ui.is_enabled(),
                                    selected,
                                    text(choice, "label"),
                                )
                            });
                            focus_ring(ui, &r, rect, radius, look);
                            record(geometry, id, &format!("row.{key}.choice.{index}"), &r);
                            if r.clicked() && !selected {
                                edit = Some(choice["value"].clone());
                            }
                        }
                    });
                }
            });
        }
        "choice" if row["presentation"] == "schemes" => {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(look.xs, look.xs);
                for (index, choice) in array(&row["choices"]).enumerate() {
                    let selected = choice["value"] == row["value"];
                    let fill = if selected {
                        look.sidebar_selected
                    } else {
                        look.field
                    };
                    let (fill, item) = look.layer(fill);
                    let ink = item.text;
                    let galley = ui.painter().layout_no_wrap(
                        text(choice, "label").into(),
                        text_font(ui, look.sizes.text_label),
                        ink,
                    );
                    let (rect, r) = ui.allocate_exact_size(
                        vec2(
                            (galley.size().x + look.sizes.settings_scheme_width_padding)
                                .min(ui.max_rect().width()),
                            look.sizes.settings_item_height.max(galley.size().y),
                        ),
                        Sense::click(),
                    );
                    ui.painter()
                        .rect_filled(rect, Look::radius(look.r_xl), fill);
                    if let Some((fill, ink)) = scheme_swatch(
                        text(choice, "value"),
                        row["resolved_dark"].as_bool().unwrap_or(look.dark),
                    ) {
                        let chip = Rect::from_center_size(
                            pos2(rect.left() + look.sizes.space_lg, rect.center().y),
                            egui::Vec2::splat(look.sizes.settings_scheme_chip_size),
                        );
                        ui.painter().rect_filled(
                            chip,
                            Look::radius(look.sizes.toggle_box_radius),
                            fill,
                        );
                        if let Some(ink) = ink {
                            ui.painter().rect_filled(
                                Rect::from_min_max(pos2(chip.center().x, chip.top()), chip.max),
                                Look::radius(look.sizes.toggle_box_radius),
                                ink,
                            );
                        }
                    }
                    ui.painter().galley(
                        pos2(
                            rect.left() + look.sizes.settings_scheme_label_inset,
                            rect.center().y - galley.size().y / 2.0,
                        ),
                        galley,
                        ink,
                    );
                    if selected {
                        ui.painter().rect_stroke(
                            rect,
                            Look::radius(look.r_xl),
                            Stroke::new(look.sizes.hairline_width, look.accent),
                            StrokeKind::Inside,
                        );
                    }
                    r.widget_info(|| {
                        egui::WidgetInfo::selected(
                            egui::Role::RadioButton,
                            ui.is_enabled(),
                            selected,
                            text(choice, "label"),
                        )
                    });
                    focus_ring(ui, &r, rect, look.r_xl, look);
                    record(geometry, id, &format!("row.{key}.choice.{index}"), &r);
                    if r.clicked() && !selected {
                        edit = Some(choice["value"].clone());
                    }
                }
            });
        }
        "choice" if row["presentation"] == "segmented" => {
            let height = look
                .sizes
                .control
                .max(text_height(ui, look.sizes.text_title));
            let (rect, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
            let (fill, field) = look.layer(look.field);
            ui.painter()
                .rect_filled(rect, Look::radius(look.r_xl), fill);
            let (selection, active) = field.layer(look.sidebar_selected);
            let each = rect.width() / array(&row["choices"]).count().max(1) as f32;
            for (index, choice) in array(&row["choices"]).enumerate() {
                let r = Rect::from_min_size(
                    pos2(rect.left() + each * index as f32, rect.top()),
                    vec2(each, height),
                );
                let response = ui.interact(r, ui.scope_id().with((id, key, index)), Sense::click());
                let selected = choice["value"] == row["value"];
                if selected {
                    ui.painter().rect_filled(
                        r.shrink(look.sizes.hairline_width),
                        Look::radius(look.r_xl),
                        selection,
                    );
                }
                let title = if selected {
                    format!("✓ {}", text(choice, "label"))
                } else {
                    text(choice, "label").to_owned()
                };
                elided_text(
                    ui,
                    r.shrink2(vec2(look.xs.min(r.width() * SEGMENT_PADDING_SHARE), 0.0)),
                    egui::Align2::CENTER_CENTER,
                    &title,
                    text_font(ui, look.sizes.text_title),
                    if selected { active.text } else { field.text },
                );
                response.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::Role::RadioButton,
                        ui.is_enabled(),
                        selected,
                        text(choice, "label"),
                    )
                });
                record(
                    geometry,
                    id,
                    &format!("row.{key}.choice.{index}"),
                    &response,
                );
                if response.clicked() && !selected {
                    edit = Some(choice["value"].clone());
                }
            }
        }
        "choice" if row["presentation"] == "images" => {
            images(
                ui,
                id,
                row,
                &array(&row["choices"]).collect::<Vec<_>>(),
                look,
                events,
                geometry,
            );
        }
        "choice" if row["presentation"] != "dropdown" => {
            ui.horizontal_wrapped(|ui| {
                for (index, choice) in array(&row["choices"]).enumerate() {
                    let r =
                        ui.selectable_label(choice["value"] == row["value"], text(choice, "label"));
                    record(geometry, id, &format!("row.{key}.choice.{index}"), &r);
                    if r.clicked() {
                        edit = Some(choice["value"].clone());
                    }
                }
            });
        }
        "toggle" => {
            let value = row["value"].as_bool().unwrap_or(false);
            let r = cosmic_switch(ui, value, look, text(row, "title"));
            record(geometry, id, &format!("row.{key}.control"), &r);
            if toolkit::toggle::flipped(&r) {
                edit = Some(json!(!value));
            }
        }
        "number" => {
            let min = row["min"].as_f64().unwrap_or(0.0);
            let max = row["max"].as_f64().unwrap_or(100.0);
            let value = row["value"]
                .as_f64()
                .filter(|v| v.is_finite())
                .unwrap_or(min)
                .round()
                .clamp(min, max);
            let step = row["step"].as_f64().unwrap_or(1.0);
            ui.spacing_mut().item_spacing.x = look.sizes.space_sm;
            let plus = cosmic_icon_button(
                ui,
                toolkit::Icon::Plus,
                value < max,
                &format!("{} +", text(row, "title")),
                look,
            );
            ui.label(
                RichText::new(value.to_string())
                    .size(text_size(ui, look.sizes.text_title))
                    .color(look.value),
            );
            let minus = cosmic_icon_button(
                ui,
                toolkit::Icon::Minus,
                value > min,
                &format!("{} −", text(row, "title")),
                look,
            );
            record(geometry, id, &format!("row.{key}.plus"), &plus);
            record(geometry, id, &format!("row.{key}.minus"), &minus);
            if plus.clicked() {
                edit = Some(json!((value + step).min(max)));
            }
            if minus.clicked() {
                edit = Some(json!((value - step).max(min)));
            }
        }
        "steps" => {
            let steps: Vec<_> = array(&row["steps"]).collect();
            if !steps.is_empty() {
                let current = steps
                    .iter()
                    .position(|v| **v == row["value"])
                    .unwrap_or(steps.len() / 2) as f64;
                if let Some(next) = cosmic_slider(
                    ui,
                    (id, key),
                    current,
                    (0.0, (steps.len() - 1) as f64),
                    1.0,
                    false,
                    row["start"].as_str(),
                    row["end"].as_str(),
                    text(row, "title"),
                    look,
                ) {
                    edit =
                        Some(steps[(next.round().max(0.0) as usize).min(steps.len() - 1)].clone());
                }
            }
        }
        "slider" => {
            let scale = row["scale"].as_f64().unwrap_or(1.0);
            let value = row["value"]
                .as_f64()
                .unwrap_or(row["min"].as_f64().unwrap_or(0.0));
            let range = (
                row["min"].as_f64().unwrap_or(0.0),
                row["max"].as_f64().unwrap_or(100.0),
            );
            if let Some(next) = cosmic_slider(
                ui,
                (id, key),
                value * scale,
                (range.0 * scale, range.1 * scale),
                row["step"].as_f64().unwrap_or(0.0) * scale,
                row["show_value"] == true,
                row["start"].as_str(),
                row["end"].as_str(),
                text(row, "title"),
                look,
            ) {
                edit = Some(json!(
                    ((next / scale * 1e6).round() / 1e6).clamp(range.0, range.1)
                ));
            }
        }
        "text" => {
            let mut value = text(row, "value").to_owned();
            let r = ui.add(
                toolkit::field::text_edit(&mut value, "", look.sizes.settings_text_width)
                    .id_salt((id, key)),
            );
            record(geometry, id, &format!("row.{key}.control"), &r);
            if r.changed() && ui.is_enabled() {
                edit = Some(json!(value));
            }
        }
        "choice" => {
            let current = chosen_label(row);
            let chrome = toolkit::chrome::Chrome::of(ui.ctx());
            let pad = chrome.style.space_md as f32;
            let icon = chrome.style.icon_width as f32;
            let trailing = pad + icon + pad;
            let width = dropdown_width(ui, row).min(ui.available_width() - look.xs);
            let font = toolkit::button::label_font(ui.ctx());
            let text_height = ui.fonts_mut(|fonts| fonts.row_height(&font));
            let (rect, r) = ui.allocate_exact_size(
                vec2(width, (chrome.style.control as f32).max(text_height)),
                Sense::click(),
            );
            let item = if r.hovered() {
                let (fill, item) = look.layer(look.card_hover);
                ui.painter()
                    .rect_filled(rect, chrome.style.control_radius as f32, fill);
                item
            } else {
                *look
            };
            let ink = if ui.is_enabled() {
                item.value
            } else {
                item.faded(item.value, 0.65)
            };
            toolkit::button::paint_icon(
                ui,
                toolkit::Icon::ChevronDown,
                pos2(rect.right() - pad - icon / 2.0, rect.center().y),
                icon,
                ink,
            );
            let elided = elided_text(
                ui,
                Rect::from_min_max(
                    pos2(rect.left() + pad, rect.top()),
                    pos2(rect.right() - trailing, rect.bottom()),
                ),
                egui::Align2::RIGHT_CENTER,
                current,
                font.clone(),
                ink,
            );
            if r.has_focus() && r.enabled() {
                toolkit::chrome::control_focus_ring(
                    ui,
                    rect,
                    chrome.style.control_radius as f32,
                    &chrome,
                );
            }
            r.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::Role::ComboBox,
                    ui.is_enabled(),
                    false,
                    text(row, "title"),
                )
            });
            let menu = toolkit::menu::button_popup(ui, &r).show(|ui| {
                ui.set_min_width(width);
                for choice in array(&row["choices"]) {
                    let selected = choice["value"] == row["value"];
                    let label = RichText::new(text(choice, "label")).font(font.clone());
                    if toolkit::selectable(ui, selected, label).clicked() && !selected {
                        edit = Some(choice["value"].clone());
                        ui.close();
                    }
                }
            });
            record(geometry, id, &format!("row.{key}.control"), &r);
            // The menu lists every name in full, where the tooltip goes.
            if elided && menu.is_none() {
                r.with_tooltip(current);
            }
        }
        "buttons" => {
            ui.spacing_mut().item_spacing.x = look.xs;
            for (index, item) in array(&row["choices"]).enumerate() {
                let r = ui.add_enabled(item["enabled"] != false, row_button(item));
                record(geometry, id, &format!("row.{key}.choice.{index}"), &r);
                if r.clicked() {
                    edit = Some(item["value"].clone());
                }
            }
        }
        "pick" => {
            ui.add(crate::icons::image_of(
                ui.ctx(),
                crate::icons::Icon::from_name("chevron-right").unwrap(),
                look.sizes.icon_small,
                look.icon,
            ));
            ui.label(
                RichText::new(text(row, "display_value"))
                    .size(text_size(ui, look.sizes.text_title))
                    .color(look.value),
            );
        }
        "colour" => {
            let auto = row["auto_link"] == true && row["value"] == "auto";
            let (rect, r) = ui.allocate_exact_size(
                vec2(
                    if auto {
                        text_width(ui, text(row, "auto_label"), look.sizes.text_title)
                            + look.sizes.settings_label_room
                    } else {
                        look.sizes.settings_colour_width
                    },
                    if auto {
                        look.sizes
                            .control_small
                            .max(text_height(ui, look.sizes.text_title))
                    } else {
                        look.sizes.control_small
                    },
                ),
                Sense::click(),
            );
            if auto {
                toolkit::button::paint_icon(
                    ui,
                    toolkit::Icon::ChevronRight,
                    pos2(rect.right() - look.sizes.icon_small / 2.0, rect.center().y),
                    look.sizes.icon_small,
                    look.icon,
                );
                ui.painter().text(
                    pos2(
                        rect.right() - (look.sizes.icon_small + look.sizes.space_sm),
                        rect.center().y,
                    ),
                    egui::Align2::RIGHT_CENTER,
                    text(row, "auto_label"),
                    text_font(ui, look.sizes.text_title),
                    look.value,
                );
            } else {
                let colour =
                    parse_colour(text(row, "value")).unwrap_or(match text(row, "colour_role") {
                        "window" => look.window,
                        "card" => look.card,
                        "text" => look.text,
                        "control" => look.control,
                        _ => look.accent,
                    });
                ui.painter()
                    .rect_filled(rect, Look::radius(look.r_xs), colour);
                ui.painter().rect_stroke(
                    rect,
                    Look::radius(look.r_xs),
                    Stroke::new(look.sizes.hairline_width, look.swatch_border),
                    StrokeKind::Inside,
                );
            }
            focus_ring(ui, &r, rect, look.r_xs, look);
            r.widget_info(|| {
                egui::WidgetInfo::labeled(
                    if auto {
                        egui::Role::Link
                    } else {
                        egui::Role::Button
                    },
                    ui.is_enabled(),
                    text(row, "title"),
                )
            });
            record(geometry, id, &format!("row.{key}.control"), &r);
            if r.clicked() {
                emit(events, id, "activate", json!({"row":key}));
            }
        }
        "link" => {
            ui.add(crate::icons::image_of(
                ui.ctx(),
                crate::icons::Icon::from_name("chevron-right").unwrap(),
                look.sizes.icon_small,
                look.icon,
            ));
        }
        "button" => {
            let r = ui.button(text(row, "title"));
            record(geometry, id, &format!("row.{key}.control"), &r);
            if r.clicked() {
                emit(events, id, "activate", json!({"row":key}));
            }
        }
        _ => {
            ui.label(row["value"].as_str().map(str::to_owned).unwrap_or_else(|| {
                if row["value"].is_null() {
                    String::new()
                } else {
                    row["value"].to_string()
                }
            }));
        }
    }
    edit
}
fn scheme_swatch(name: &str, dark: bool) -> Option<(Color32, Option<Color32>)> {
    type Cache = std::collections::HashMap<
        (design::Scheme, design::Mode),
        Option<(Color32, Option<Color32>)>,
    >;
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Cache>> = std::sync::OnceLock::new();
    let scheme = design::Scheme::from_name(name)?;
    let mode = if dark {
        design::Mode::Dark
    } else {
        design::Mode::Light
    };
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *cache.entry((scheme, mode)).or_insert_with(|| {
        let theme = toolkit::Theme::for_context(design::DesignContext {
            scheme,
            mode,
            ..Default::default()
        });
        theme.accent().map(|accent| {
            let [r, g, b, _] = accent.to_srgba8();
            (
                Color32::from_rgb(r, g, b),
                theme.dictionary().colours.pairs.get("primary").map(|pair| {
                    let [r, g, b, a] = pair.rendered_foreground.to_srgba8();
                    Color32::from_rgba_unmultiplied(r, g, b, a)
                }),
            )
        })
    })
}

#[cfg(test)]
mod colour_grid_tests {
    use super::*;

    #[test]
    fn colour_chips_use_the_family_seed_as_the_panel_previews_do() {
        let document = design::parse_design_source(
            design::SourceIdentity::new("colour-chip-input"),
            design::EMBEDDED_DEFAULT_SOURCE,
        )
        .unwrap();
        for scheme in design::Scheme::REVISION_ONE {
            for mode in design::Mode::ALL {
                let design::DesignCompileResult::Success(authored) = design::compile_design_context(
                    &document,
                    design::DesignContext {
                        scheme,
                        mode,
                        ..Default::default()
                    },
                ) else {
                    panic!("authored family")
                };
                assert_eq!(
                    scheme_swatch(scheme.name(), mode == design::Mode::Dark)
                        .unwrap()
                        .0
                        .to_array(),
                    design::desktop_palette::family_colour(
                        scheme,
                        authored.candidate.dictionary().colours.primitives["palette.accent.default"],
                        false,
                    ).to_srgba8()
                );
            }
        }
    }

    #[test]
    fn colour_choices_keep_two_columns_of_three_and_route_the_clicked_scheme() {
        for mode in design::Mode::ALL {
            let ctx = egui::Context::default();
            let theme = toolkit::Theme::for_context(design::DesignContext {
                mode,
                ..Default::default()
            });
            crate::appearance::install_theme(&ctx, &theme).unwrap();
            let look = Look::of(&theme, &Value::Null);
            let row = json!({"id":"scheme","title":"Colour","kind":"choice","presentation":"colour-grid","value":"mono","blocked":null,
                "grid":{"chip":{"height":12,"width":12},"item":{"height":28,"padding":5,"radius":6,"outline_width":1},"name":{"size":12},"layout":{"columns":2,"gap":6},"column":{"rows":3,"gap":4}},
                "choices":[{"value":"ocean","label":"Ocean"},{"value":"crimson","label":"Crimson"},{"value":"stone","label":"Stone"},{"value":"forest","label":"Forest"},{"value":"sunset","label":"Sunset"},{"value":"mono","label":"Mono"}]});
            let mut geometry = BTreeMap::new();
            let mut events = Vec::new();
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 200.0))),
                    ..Default::default()
                },
                |ui| {
                    draw_control(ui, "browser", &row, &look, &mut geometry, &mut events);
                },
            );
            output.textures_delta.clear();
            let rects: Vec<_> = (0..6)
                .map(|i| geometry[&format!("browser.row.scheme.choice.{i}")])
                .collect();
            for col in 0..2 {
                for i in col * 3..col * 3 + 3 {
                    assert_eq!(rects[i].height(), 28.0);
                    assert_eq!(rects[i].left(), rects[col * 3].left());
                    if i % 3 > 0 {
                        assert_eq!(rects[i].top() - rects[i - 1].bottom(), 4.0);
                    }
                }
            }
            assert_eq!(rects[3].left() - rects[0].right(), 6.0);
            let point = rects[3].center();
            let mut edited = None;
            for pressed in [true, false] {
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            egui::Pos2::ZERO,
                            vec2(400.0, 200.0),
                        )),
                        events: vec![
                            egui::Event::PointerMoved(point),
                            egui::Event::PointerButton {
                                pos: point,
                                button: egui::PointerButton::Primary,
                                pressed,
                                modifiers: Default::default(),
                            },
                        ],
                        ..Default::default()
                    },
                    |ui| {
                        edited =
                            draw_control(ui, "browser", &row, &look, &mut geometry, &mut events)
                                .or(edited.take());
                    },
                );
                output.textures_delta.clear();
            }
            assert_eq!(edited, Some(json!("forest")));
        }
    }
}

fn cosmic_switch(ui: &mut Ui, mut on: bool, look: &Look, name: &str) -> Response {
    use toolkit::toggle::{Switch, SwitchAppearance};
    ui.add(
        Switch::new(&mut on, "")
            .accessible_label(name)
            .appearance(SwitchAppearance {
                on: look.accent,
                off: look.track_off,
                hover: look.swatch_border,
                thumb: look.knob,
            }),
    )
}

/// A compact two-column form, authored by the application. It shares native
/// input, accessibility and stable identities with the card controls above.
fn draw_inline_row(
    ui: &mut Ui,
    id: &str,
    row: &Value,
    look: &Look,
    geometry: &mut BTreeMap<String, Rect>,
    events: &mut Vec<Intent>,
) {
    if row["kind"] == "scene-fragment" {
        crate::scene_fragment::draw(ui, id, row, events);
        return;
    }
    let key = text(row, "id");
    begin_row(ui, id, key);
    let mut edit = None;
    let response = ui
        .push_id((id, key), |ui| {
            ui.add_enabled_ui(row["blocked"].is_null(), |ui| {
                if text(row, "kind") == "colour-editor" {
                    colour_editor(ui, id, row, look, events);
                } else if text(row, "kind") == "pick-list" {
                    let filter_id = ui.make_persistent_id((id, key, "pick-filter"));
                    let mut query = ui
                        .data(|d| d.get_temp::<String>(filter_id))
                        .unwrap_or_default();
                    if toolkit::field::search(
                        ui,
                        &mut query,
                        text(row, "search_hint"),
                        ui.available_width(),
                    )
                    .changed()
                    {
                        ui.data_mut(|d| d.insert_temp(filter_id, query.clone()));
                    }
                    ui.add_space(look.s);
                    let choices: Vec<_> = array(&row["choices"])
                        .enumerate()
                        .filter(|(_, c)| {
                            text(c, "label")
                                .to_lowercase()
                                .contains(&query.to_lowercase())
                                && (!c["value"].is_null() || query.is_empty())
                        })
                        .collect();
                    egui::ScrollArea::vertical()
                        .id_salt((id, key, "pick-scroll"))
                        .show(ui, |ui| {
                            let (fill, card) = look.layer(look.card);
                            egui::Frame::NONE
                                .fill(fill)
                                .corner_radius(Look::radius(look.r_s))
                                .show(ui, |ui| {
                                    let look = &card;
                                    ui.set_width(ui.available_width());
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    for (position, (index, choice)) in choices.iter().enumerate() {
                                        if position > 0 {
                                            ui.add_space(look.sizes.settings_card_row_gap);
                                        }
                                        let (rect, r) = ui.allocate_exact_size(
                                            vec2(
                                                ui.available_width(),
                                                look.sizes
                                                    .row_tall
                                                    .max(text_height(ui, look.sizes.text_title)),
                                            ),
                                            Sense::click(),
                                        );
                                        let selected = choice["value"] == row["value"];
                                        let left = rect.left() + look.m;
                                        let right = rect.right()
                                            - look.m
                                            - if selected {
                                                look.sizes.icon_small + look.xs
                                            } else {
                                                0.0
                                            };
                                        elided_text(
                                            ui,
                                            Rect::from_min_max(
                                                pos2(left, rect.top()),
                                                pos2(right.max(left), rect.bottom()),
                                            ),
                                            egui::Align2::LEFT_CENTER,
                                            text(choice, "label"),
                                            text_font(ui, look.sizes.text_title),
                                            look.text,
                                        );
                                        if selected {
                                            toolkit::button::paint_icon(
                                                ui,
                                                toolkit::Icon::Check,
                                                rect.right_center()
                                                    - vec2(
                                                        look.m + look.sizes.icon_small / 2.0,
                                                        0.0,
                                                    ),
                                                look.sizes.icon_small,
                                                look.link_ink(look.accent),
                                            );
                                        }
                                        r.widget_info(|| {
                                            egui::WidgetInfo::selected(
                                                egui::Role::RadioButton,
                                                ui.is_enabled(),
                                                selected,
                                                text(choice, "label"),
                                            )
                                        });
                                        record(
                                            geometry,
                                            id,
                                            &format!("row.{key}.choice.{index}"),
                                            &r,
                                        );
                                        if r.clicked() && !selected {
                                            edit = Some(choice["value"].clone());
                                        }
                                    }
                                });
                        });
                } else if text(row, "kind") == "info" {
                    if row["separator_before"] == true {
                        toolkit::bars::hairline(ui);
                    }
                    if row["section_label"] == true {
                        toolkit::panel::section_label(ui, text(row, "value"));
                        return;
                    }
                    let mut label = RichText::new(row["value"].as_str().unwrap_or(""));
                    label = if row["strong"] == true {
                        label.strong()
                    } else if row["normal"] == true {
                        label
                    } else {
                        label.weak()
                    };
                    if row["error"] == true {
                        label = label.color(ui.visuals().error_fg_color);
                    }
                    ui.add(egui::Label::new(label).wrap());
                } else if text(row, "kind") == "table" {
                    let mut draw = |ui: &mut Ui| {
                        egui::Grid::new((id, key, "table"))
                            .num_columns(array(&row["columns"]).count())
                            .striped(true)
                            .spacing([look.sizes.settings_table_gap_x, look.sizes.space_snug])
                            .show(ui, |ui| {
                                for column in array(&row["columns"]) {
                                    toolkit::panel::section_label(
                                        ui,
                                        column.as_str().unwrap_or(""),
                                    );
                                }
                                ui.end_row();
                                for (index, item) in array(&row["choices"]).enumerate() {
                                    let r = toolkit::selectable(
                                        ui,
                                        item["value"] == row["value"],
                                        text(item, "label"),
                                    );
                                    record(geometry, id, &format!("row.{key}.choice.{index}"), &r);
                                    if r.clicked() {
                                        edit = Some(item["value"].clone());
                                    }
                                    for cell in array(&item["cells"]) {
                                        let mut label = RichText::new(text(cell, "text"));
                                        if cell["mono"] == true {
                                            label = label.monospace();
                                        }
                                        if cell["weak"] == true {
                                            label = label.weak();
                                        }
                                        if cell["tone"] == "warning" {
                                            label = label.color(ui.visuals().warn_fg_color);
                                        }
                                        if cell["tone"] == "error" {
                                            label = label.color(ui.visuals().error_fg_color);
                                        }
                                        ui.label(label).with_tooltip(text(cell, "hint"));
                                    }
                                    ui.end_row();
                                }
                            });
                    };
                    if row["scroll"] == true {
                        egui::ScrollArea::vertical()
                            .id_salt((id, key, "scroll"))
                            .auto_shrink(false)
                            .show(ui, draw);
                    } else {
                        draw(ui);
                    }
                } else if text(row, "kind") == "notes" {
                    if !text(row, "tag").is_empty() {
                        ui.horizontal(|ui| {
                            ui.strong(text(row, "tag"));
                            if let Some(date) = row["published"].as_str() {
                                ui.label(RichText::new(date).weak());
                            }
                            if let Some(url) = row["url"].as_str() {
                                ui.hyperlink_to(RichText::new(url).small(), url);
                            }
                        });
                    }
                    for block in array(&row["blocks"]) {
                        if block["kind"] == "space" {
                            ui.add_space(ui.spacing().item_spacing.y);
                            continue;
                        }
                        let mut label = RichText::new(text(block, "text"));
                        if block["kind"] == "heading" {
                            label = label.strong();
                        }
                        if block["weak"] == true {
                            label = label.weak();
                        }
                        if block["error"] == true {
                            label = label.color(ui.visuals().error_fg_color);
                        }
                        ui.add(egui::Label::new(label).wrap());
                    }
                } else if text(row, "kind") == "choice" && row["standalone"] == true {
                    edit = inline_choices(ui, id, row, geometry);
                } else if text(row, "kind") == "records" {
                    if row["split"] == true {
                        toolkit::bars::hairline(ui);
                    }
                    ui.horizontal_top(|ui| {
                        ui.vertical(|ui| {
                            if row["split"] == true {
                                ui.set_width(look.sizes.settings_records_width);
                                toolkit::panel::section_label(ui, text(row, "title"));
                            }
                            if array(&row["choices"]).next().is_none() {
                                ui.label(RichText::new(text(row, "empty")).weak());
                            }
                            for (index, item) in array(&row["choices"]).enumerate() {
                                let r = toolkit::selectable(
                                    ui,
                                    item["value"] == row["value"],
                                    if item["weak"] == true {
                                        RichText::new(text(item, "label")).weak()
                                    } else {
                                        RichText::new(text(item, "label"))
                                    },
                                );
                                record(geometry, id, &format!("row.{key}.choice.{index}"), &r);
                                if r.clicked() {
                                    edit = Some(item["value"].clone());
                                }
                                ui.label(RichText::new(text(item, "detail")).small().weak());
                                ui.add_space(ui.spacing().item_spacing.y);
                            }
                            if let Some(label) = row["new_label"].as_str() {
                                toolkit::selectable(ui, true, label);
                            }
                        });
                        if row["split"] == true {
                            ui.add_space(ui.spacing().item_spacing.x * 2.0);
                            ui.vertical(|ui| {
                                ui.set_width(ui.available_width());
                                if array(&row["detail_rows"]).next().is_some() {
                                    for detail in
                                        array(&row["detail_rows"]).filter(|r| r["shown"] != false)
                                    {
                                        draw_inline_row(ui, id, detail, look, geometry, events);
                                    }
                                } else {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(text(row, "empty_detail")).weak(),
                                        )
                                        .wrap(),
                                    );
                                }
                            });
                        }
                    });
                } else if text(row, "kind") == "buttons" {
                    ui.horizontal_wrapped(|ui| {
                        for (index, item) in array(&row["choices"]).enumerate() {
                            let mut button = |ui: &mut Ui| {
                                let r = ui.add_enabled(item["enabled"] != false, row_button(item));
                                record(geometry, id, &format!("row.{key}.choice.{index}"), &r);
                                if r.clicked() {
                                    edit = Some(item["value"].clone());
                                }
                            };
                            if item["align"] == "right" {
                                ui.with_layout(Layout::right_to_left(Align::Center), button);
                            } else {
                                button(ui);
                            }
                        }
                        if let Some(note) = row["trailing_text"].as_str() {
                            ui.add(egui::Label::new(RichText::new(note).weak()).wrap());
                        }
                    });
                    if row["separator_after"] == true {
                        toolkit::bars::hairline(ui);
                    }
                } else {
                    egui::Grid::new("form-row")
                        .num_columns(2)
                        .spacing([look.sizes.space_roomy, look.sizes.space_mid])
                        .show(ui, |ui| {
                            let title = ui
                                .allocate_ui_with_layout(
                                    vec2(
                                        if text(row, "title").is_empty() {
                                            0.0
                                        } else {
                                            look.sizes.settings_form_label_width
                                        },
                                        ui.spacing().interact_size.y,
                                    ),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        if !text(row, "title").is_empty() {
                                            ui.set_min_width(look.sizes.settings_form_label_width);
                                            ui.style_mut().wrap_mode =
                                                Some(egui::TextWrapMode::Wrap);
                                            ui.label(text(row, "title"));
                                        }
                                    },
                                )
                                .response;
                            ui.vertical(|ui| {
                                ui.set_width(ui.available_width());
                                ui.label_inputs_by(title.id, |ui| match text(row, "kind") {
                                    "colour" => {
                                        let (r, value) = colour_picker(ui, row, look);
                                        record(geometry, id, &format!("row.{key}.control"), &r);
                                        edit = value;
                                    }
                                    "pick" => {
                                        let (r, value) = picker(ui, id, row, look);
                                        record(geometry, id, &format!("row.{key}.control"), &r);
                                        edit = value;
                                    }
                                    "toggle" => {
                                        let mut v = row["value"].as_bool().unwrap_or(false);
                                        let r = ui.add(toolkit::toggle::Toggle::new(&mut v, ""));
                                        r.widget_info(|| {
                                            egui::WidgetInfo::selected(
                                                egui::Role::CheckBox,
                                                ui.is_enabled(),
                                                v,
                                                text(row, "title"),
                                            )
                                        });
                                        record(geometry, id, &format!("row.{key}.control"), &r);
                                        if r.changed() && ui.is_enabled() {
                                            edit = Some(json!(v));
                                        }
                                    }
                                    "choice" => {
                                        if row["presentation"] == "dropdown" {
                                            let (r, value) = picker(ui, id, row, look);
                                            record(geometry, id, &format!("row.{key}.control"), &r);
                                            edit = value;
                                            return;
                                        }
                                        edit = inline_choices(ui, id, row, geometry);
                                    }
                                    "number" => {
                                        let (r, value) = numeric(ui, id, row);
                                        record(geometry, id, &format!("row.{key}.control"), &r);
                                        edit = value;
                                    }
                                    "text" | "multitext" | "secret" => {
                                        let field_id = ui.make_persistent_id("field");
                                        let secret = text(row, "kind") == "secret";
                                        let keep = secret || row["commit"] == true;
                                        if secret {
                                            let epoch = ui.make_persistent_id("secret-epoch");
                                            let current = row["epoch"].as_u64().unwrap_or(0);
                                            ui.ctx().data_mut(|d| {
                                                if d.get_temp::<u64>(epoch) != Some(current) {
                                                    d.insert_temp(epoch, current);
                                                    d.insert_temp(field_id, String::new());
                                                }
                                            });
                                        }
                                        let mut v = if keep {
                                            ui.ctx()
                                                .data_mut(|d| d.get_temp::<String>(field_id))
                                                .unwrap_or_else(|| text(row, "value").into())
                                        } else {
                                            text(row, "value").into()
                                        };
                                        let field = toolkit::field::text_edit(
                                            &mut v,
                                            text(row, "hint"),
                                            ui.available_width(),
                                        )
                                        .id(field_id)
                                        .password(secret)
                                        .invalid(
                                            row["invalid"] == true
                                                || !text(row, "error").is_empty(),
                                        );
                                        let r = if text(row, "kind") == "multitext" {
                                            let rows =
                                                row["lines"].as_u64().unwrap_or(3).clamp(1, 32);
                                            let output = field.multiline(rows as usize).show(ui);
                                            crate::widgets::multiline_page_keys(ui, output, &v)
                                        } else {
                                            ui.add(field)
                                        };
                                        record(geometry, id, &format!("row.{key}.control"), &r);
                                        let commit = r.lost_focus()
                                            || (r.has_focus()
                                                && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                                        if r.changed() || (keep && commit) {
                                            if keep {
                                                ui.ctx().data_mut(|d| {
                                                    d.insert_temp(field_id, v.clone())
                                                });
                                            }
                                            if row["commit"] != true || commit {
                                                edit = Some(json!(v));
                                            }
                                        }
                                    }
                                    _ => {
                                        ui.label(text(row, "value"));
                                    }
                                });
                                if let Some(error) = row["error"].as_str() {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(error)
                                                .small()
                                                .color(ui.visuals().error_fg_color),
                                        )
                                        .wrap(),
                                    );
                                }
                                if !text(row, "description").is_empty() {
                                    let label = RichText::new(text(row, "description")).weak();
                                    ui.label(if row["description_small"] == true {
                                        label.small()
                                    } else {
                                        label
                                    });
                                }
                            });
                            ui.end_row();
                        });
                }
            });
        })
        .response;
    record(geometry, id, &format!("row.{key}"), &response);
    if let Some(value) = edit {
        emit(events, id, "edit", json!({"row":key,"value":value}));
    }
    if let Some(gap) = row["space_after"].as_f64() {
        ui.add_space(gap.clamp(0.0, MAX_AUTHORED_ROW_GAP) as f32);
    }
}

fn inline_choices(
    ui: &mut Ui,
    id: &str,
    row: &Value,
    geometry: &mut BTreeMap<String, Rect>,
) -> Option<Value> {
    let mut edited = None;
    ui.horizontal_wrapped(|ui| {
        for (index, item) in array(&row["choices"]).enumerate() {
            let selected = item["value"] == row["value"];
            let response = ui
                .add_enabled_ui(item["enabled"] != false, |ui| {
                    if row["presentation"] == "radio" {
                        toolkit::toggle::radio(ui, selected, text(item, "label"))
                    } else {
                        toolkit::tabs::segment(ui, selected, text(item, "label"))
                    }
                })
                .inner;
            record(
                geometry,
                id,
                &format!("row.{}.choice.{index}", text(row, "id")),
                &response,
            );
            if response.clicked() {
                edited = Some(item["value"].clone());
            }
        }
    });
    edited
}
fn append_list(
    ui: &mut Ui,
    id: &str,
    row: &Value,
    look: &Look,
    geometry: &mut BTreeMap<String, Rect>,
    events: &mut Vec<Intent>,
) {
    let key = text(row, "id");
    let filter_id = ui.make_persistent_id((id, key, "append-filter"));
    let more_id = filter_id.with("more");
    let mut query = ui
        .data(|d| d.get_temp::<String>(filter_id))
        .unwrap_or_default();
    let search = toolkit::field::search(
        ui,
        &mut query,
        text(row, "search_hint"),
        ui.available_width(),
    );
    record(geometry, id, &format!("row.{key}.search"), &search);
    if search.changed() {
        ui.data_mut(|d| d.insert_temp(filter_id, query.clone()));
    }
    ui.add_space(look.s);
    let mut extended = ui.data(|d| d.get_temp::<bool>(more_id)).unwrap_or(false);
    // The optional switch and the choices occupy separate cards on the
    // same parent. Composite once for both, never over the search field.
    let (fill, card) = look.layer(look.card);
    let look = &card;
    if row["extended"] == true {
        egui::Frame::NONE
            .fill(fill)
            .corner_radius(Look::radius(look.r_s))
            .show(ui, |ui| {
                egui::Frame::NONE
                    .inner_margin(look.card_margin())
                    .show(ui, |ui| {
                        ui.set_min_height(look.sizes.settings_card_row_height);
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let r = cosmic_switch(ui, extended, look, text(row, "more_label"));
                                record(geometry, id, &format!("row.{key}.more"), &r);
                                if toolkit::toggle::flipped(&r) {
                                    extended = !extended;
                                    ui.data_mut(|d| d.insert_temp(more_id, extended));
                                }
                                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(text(row, "more_label"))
                                            .size(text_size(ui, look.sizes.text_title))
                                            .color(look.text),
                                    );
                                });
                            });
                        });
                    });
            });
        ui.add_space(look.s);
    }
    let query = query.trim().to_lowercase();
    let choices: Vec<_> = array(&row["choices"])
        .enumerate()
        .filter(|(i, c)| {
            (extended || *i < row["primary_count"].as_u64().unwrap_or(0) as usize)
                && text(c, "label").to_lowercase().contains(&query)
        })
        .collect();
    egui::Frame::NONE
        .fill(fill)
        .corner_radius(Look::radius(look.r_s))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            if choices.is_empty() {
                egui::Frame::NONE
                    .inner_margin(look.card_margin())
                    .show(ui, |ui| {
                        ui.set_min_height(look.sizes.settings_card_row_height);
                        ui.label(
                            RichText::new(text(row, "empty_label"))
                                .size(text_size(ui, look.sizes.text_title))
                                .color(look.text),
                        );
                    });
            }
            for (position, (index, choice)) in choices.iter().enumerate() {
                if position > 0 {
                    ui.add_space(look.sizes.settings_card_row_gap);
                }
                let (rect, _) = ui.allocate_exact_size(
                    vec2(
                        ui.available_width(),
                        // A row out of view has no button, and is as high.
                        look.sizes
                            .settings_child_height
                            .max(standard_button_height(ui, look)),
                    ),
                    Sense::hover(),
                );
                if !ui.is_rect_visible(rect) {
                    continue;
                }
                let indent = if choice["value"]
                    .as_array()
                    .and_then(|a| a.last())
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
                {
                    look.l
                } else {
                    0.0
                };
                let have = array(&row["value"]).any(|v| v == &choice["value"]);
                let full =
                    array(&row["value"]).count() >= row["max_items"].as_u64().unwrap_or(8) as usize;
                let word = text(row, if have { "added_label" } else { "add_label" });
                let slot = Rect::from_min_max(
                    pos2(
                        rect.right() - look.sizes.settings_append_button_slot,
                        rect.top(),
                    ),
                    rect.max - vec2(look.m, 0.0),
                );
                let button = ui
                    .scope_builder(
                        egui::UiBuilder::new()
                            .max_rect(slot)
                            .layout(Layout::right_to_left(Align::Center)),
                        |ui| {
                            let r = ui
                                .add_enabled_ui(row["blocked"].is_null() && !have && !full, |ui| {
                                    standard_button(ui, word, look)
                                })
                                .inner;
                            r.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::Role::Button,
                                    ui.is_enabled() && !have && !full,
                                    format!("{word} {}", text(choice, "label")),
                                )
                            });
                            record(geometry, id, &format!("row.{key}.choice.{index}"), &r);
                            if r.clicked() {
                                emit(
                                    events,
                                    id,
                                    "edit",
                                    json!({"row":key,"value":choice["value"]}),
                                );
                            }
                            r
                        },
                    )
                    .inner;
                let left = rect.left() + look.m + indent;
                let right = (slot.left().min(button.rect.left()) - look.xs).max(left);
                elided_text(
                    ui,
                    Rect::from_min_max(pos2(left, rect.top()), pos2(right, rect.bottom())),
                    egui::Align2::LEFT_CENTER,
                    text(choice, "label"),
                    text_font(ui, look.sizes.text_title),
                    look.text,
                );
            }
        });
}
fn numeric(ui: &mut Ui, id: &str, row: &Value) -> (Response, Option<Value>) {
    let current = row["value"].as_f64().unwrap_or(0.0);
    let key = ui.make_persistent_id((id, text(row, "id"), "numeric"));
    let mut value = ui.data(|d| d.get_temp::<f64>(key)).unwrap_or(current);
    let range = row["min"].as_f64().unwrap_or(0.0)..=row["max"].as_f64().unwrap_or(100.0);
    let mut commit = false;
    let response = ui
        .horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let escaped = ui.input(|i| i.key_pressed(egui::Key::Escape));
                let field = ui.add(
                    toolkit::field::ValueField::new(&mut value, range.clone())
                        .unit(text(row, "unit")),
                );
                field.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::Role::TextInput,
                        ui.is_enabled(),
                        text(row, "title"),
                    )
                });
                let cancelled = field.lost_focus() && escaped;
                if cancelled {
                    ui.data_mut(|d| d.remove::<f64>(key));
                    value = current;
                } else if field.has_focus() || field.dragged() {
                    ui.data_mut(|d| d.insert_temp(key, value));
                }
                if !cancelled && (field.lost_focus() || field.drag_stopped()) {
                    commit = true;
                }
                if row["slider"] == true {
                    let slider = ui.add(
                        toolkit::slider::Slider::new(&mut value, range).label(text(row, "title")),
                    );
                    if slider.dragged() {
                        ui.data_mut(|d| d.insert_temp(key, value));
                    } else if slider.drag_stopped() || slider.changed() {
                        commit = true;
                    }
                }
            });
        })
        .response;
    if !commit || !ui.is_enabled() {
        return (response, None);
    }
    ui.data_mut(|d| d.remove::<f64>(key));
    let scale = 10f64.powi(row["places"].as_i64().unwrap_or(0).clamp(0, 6) as i32);
    let rounded = (value * scale).round() / scale;
    (
        response,
        (rounded != (current * scale).round() / scale).then(|| json!(rounded)),
    )
}

fn picker(ui: &mut Ui, id: &str, row: &Value, look: &Look) -> (Response, Option<Value>) {
    let key = text(row, "id");
    let mut picked = None;
    let current = array(&row["choices"])
        .find(|c| c["value"] == row["value"])
        .map(|c| text(c, "label").to_owned())
        .unwrap_or_else(|| row["value"].as_str().unwrap_or(text(row, "title")).into());
    let response = egui::ComboBox::from_id_salt((id, key, "pick"))
        .selected_text(current)
        .show_ui(ui, |ui| {
            let query_id = ui.make_persistent_id("filter");
            let mut query = ui
                .ctx()
                .data_mut(|d| d.get_temp::<String>(query_id))
                .unwrap_or_default();
            if array(&row["choices"]).count() > 20 {
                let r = toolkit::field::search(ui, &mut query, "", ui.spacing().text_edit_width);
                r.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::TextInput, ui.is_enabled(), "Search")
                });
                ui.ctx()
                    .data_mut(|d| d.insert_temp(query_id, query.clone()));
            }
            let choices: Vec<_> = array(&row["choices"])
                .filter(|c| {
                    text(c, "label")
                        .to_lowercase()
                        .contains(&query.to_lowercase())
                })
                .collect();
            egui::ScrollArea::vertical()
                .max_height(look.sizes.settings_picker_height)
                .show_rows(ui, look.sizes.control_small, choices.len(), |ui, range| {
                    for index in range {
                        let item = choices[index];
                        let r =
                            ui.selectable_label(item["value"] == row["value"], text(item, "label"));
                        if r.clicked() {
                            picked = Some(item["value"].clone());
                            ui.close();
                        }
                    }
                });
        })
        .response;
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::ComboBox, ui.is_enabled(), text(row, "title"))
    });
    (response, picked)
}
fn colour_picker(ui: &mut Ui, row: &Value, look: &Look) -> (Response, Option<Value>) {
    let mut value = parse_colour(text(row, "value")).unwrap_or(look.accent);
    let mut rgb = [value.r(), value.g(), value.b()];
    let response = ui
        .horizontal(|ui| {
            let r = ui.color_edit_button_srgb(&mut rgb);
            let mut changed = if r.changed() && ui.is_enabled() {
                value = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
                Some(json!(format!(
                    "#{:02x}{:02x}{:02x}",
                    value.r(),
                    value.g(),
                    value.b()
                )))
            } else {
                None
            };
            if row["auto_link"] == true && ui.small_button("Auto").clicked() {
                changed = Some(Value::Null);
            }
            (r, changed)
        })
        .inner;
    response.0.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), text(row, "title"))
    });
    response
}
fn draw_ordered(
    ui: &mut Ui,
    id: &str,
    row: &Value,
    look: &Look,
    geometry: &mut BTreeMap<String, Rect>,
    events: &mut Vec<Intent>,
) {
    let key = text(row, "id");
    let items: Vec<_> = array(&row["items"]).collect();
    let list = ui.add_enabled_ui(row["blocked"].is_null(), |ui| {
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                ui.add_space(look.sizes.settings_card_row_gap);
            }
            egui::Frame::NONE
                .inner_margin(look.card_margin())
                .show(ui, |ui| {
                    ui.set_min_height(look.sizes.settings_card_row_height);
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let more = cosmic_icon_button(
                                ui,
                                toolkit::Icon::EllipsisVertical,
                                true,
                                text(item, "label"),
                                look,
                            );
                            record(geometry, id, &format!("row.{key}.{index}.more"), &more);
                            toolkit::menu::button_popup(ui, &more).show(|ui| {
                                ui.set_min_width(look.sizes.settings_order_menu_width);
                                for (action, title, enabled) in [
                                    ("up", text(row, "move_up"), index > 0),
                                    ("down", text(row, "move_down"), index + 1 < items.len()),
                                    (
                                        "remove",
                                        text(row, "remove_label"),
                                        items.len()
                                            > row["min_items"].as_u64().unwrap_or(0) as usize,
                                    ),
                                ] {
                                    if action == "remove" {
                                        ui.separator();
                                    }
                                    let r = ui
                                        .add_enabled_ui(enabled, |ui| {
                                            toolkit::selectable(ui, false, title)
                                        })
                                        .inner;
                                    record(
                                        geometry,
                                        id,
                                        &format!("row.{key}.{index}.{action}"),
                                        &r,
                                    );
                                    if r.clicked() {
                                        let mut values: Vec<Value> = items
                                            .iter()
                                            .map(|item| item["value"].clone())
                                            .collect();
                                        match action {
                                            "up" => values.swap(index, index - 1),
                                            "down" => values.swap(index, index + 1),
                                            _ => {
                                                values.remove(index);
                                            }
                                        }
                                        emit(events, id, "edit", json!({"row":key,"value":values}));
                                        ui.close();
                                    }
                                }
                            });
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.label(
                                    RichText::new(text(item, "label"))
                                        .size(text_size(ui, look.sizes.text_title))
                                        .color(look.text),
                                );
                            });
                        });
                    });
                });
        }
    });
    record(geometry, id, &format!("row.{key}"), &list.response);
}

#[allow(clippy::too_many_arguments)]
fn cosmic_slider(
    ui: &mut Ui,
    salt: (&str, &str),
    value: f64,
    range: (f64, f64),
    step: f64,
    show_value: bool,
    start: Option<&str>,
    end: Option<&str>,
    name: &str,
    look: &Look,
) -> Option<f64> {
    let id = ui.scope_id().with(("slider", salt));
    let held: Option<f64> = ui.data(|d| d.get_temp(id));
    let shown = held.unwrap_or(value);
    let mut out = None;
    ui.spacing_mut().item_spacing.x = look.xs;
    // Read left to right: the value, the start label, the rail, the end
    // label, whichever way the row lays it out.
    let rtl = ui.layout().prefer_right_to_left();
    let text = |ui: &mut Ui, s: String| {
        ui.label(
            RichText::new(s)
                .size(text_size(ui, look.sizes.text_title))
                .color(look.text),
        );
    };
    let value_text = show_value.then(|| format!("{shown:.0}"));
    if rtl {
        if let Some(end) = end {
            text(ui, end.to_owned());
        }
    } else {
        if let Some(v) = &value_text {
            text(ui, v.clone());
        }
        if let Some(start) = start {
            text(ui, start.to_owned());
        }
    }
    // Beside its labels the rail is COSMIC's 250; stacked under them it
    // spans the row, its end label at the card padding.
    let width = if rtl {
        look.sizes
            .settings_slider_width
            .min(ui.available_width() * SLIDER_AVAILABLE_SHARE)
            .max(look.sizes.combo_width)
    } else {
        let end_width = end.map_or(0.0, |e| text_width(ui, e, look.sizes.text_title) + look.xs);
        (ui.available_width() - end_width).max(look.sizes.slider_min_width)
    };

    let span = range.1 - range.0;
    let mut next = shown;
    let mut slider = toolkit::slider::Slider::new(&mut next, range.0..=range.1)
        .width(width)
        .label(name)
        .vertical_arrows();
    slider = if step > 0.0 {
        slider.snap(step)
    } else {
        slider.step(span / DEFAULT_SLIDER_DIVISIONS)
    };
    let response = ui.add(slider);
    // The slider follows the pointer on press, before egui classifies the
    // gesture as a click or drag. Keep that preview local until release.
    if response.dragged() || response.is_pointer_button_down_on() {
        ui.data_mut(|d| d.insert_temp(id, next));
    } else {
        ui.data_mut(|d| d.remove::<f64>(id));
        if response.drag_stopped() || response.clicked() || response.changed() {
            out = Some(next);
        }
    }
    if rtl {
        if let Some(start) = start {
            text(ui, start.to_owned());
        }
        if let Some(v) = value_text {
            text(ui, v);
        }
    } else if let Some(end) = end {
        text(ui, end.to_owned());
    }
    out.filter(|v| (v - value).abs() > f64::EPSILON)
}

fn text_width(ui: &Ui, text: &str, base_size: f32) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_owned(), text_font(ui, base_size), Color32::WHITE)
        .size()
        .x
}

fn row_button(item: &Value) -> toolkit::button::PushButton {
    if item["primary"] == true {
        toolkit::button::PushButton::primary(text(item, "label"))
    } else {
        toolkit::button::PushButton::secondary(text(item, "label"))
    }
}

/// The chosen label, or the value itself when no choice has it.
fn chosen_label(row: &Value) -> &str {
    array(&row["choices"])
        .find(|c| c["value"] == row["value"])
        .map_or(text(row, "value"), |c| text(c, "label"))
}

/// A dropdown wide enough for any of its choices.
fn dropdown_width(ui: &Ui, row: &Value) -> f32 {
    let style = toolkit::chrome::Chrome::of(ui.ctx()).style;
    let font = toolkit::button::label_font(ui.ctx());
    array(&row["choices"])
        .map(|c| text(c, "label"))
        .chain([chosen_label(row)])
        .map(|label| {
            ui.painter()
                .layout_no_wrap(label.to_owned(), font.clone(), Color32::PLACEHOLDER)
                .size()
                .x
        })
        .fold(0.0_f32, f32::max)
        + 3.0 * style.space_md as f32
        + style.icon_width as f32
}

fn images(
    ui: &mut Ui,
    id: &str,
    row: &Value,
    options: &[&Value],
    look: &Look,
    events: &mut Vec<Intent>,
    geometry: &mut BTreeMap<String, Rect>,
) {
    let key = text(row, "id");
    let count = options.len().max(1) as f32;
    let gap = look.xs;
    // Below three cells' width the images shrink to fit, never clip.
    let cell = look
        .sizes
        .settings_preview_width
        .min((ui.available_width() - gap * (count - 1.0)) / count)
        .max(MIN_PAINT_WIDTH);
    let total = cell * count + gap * (count - 1.0);
    let (area, _) = ui.allocate_exact_size(
        vec2(
            ui.available_width(),
            look.sizes.settings_preview_height
                + look
                    .sizes
                    .settings_preview_caption_height
                    .max(look.sizes.space_md + text_height(ui, look.sizes.text_title)),
        ),
        Sense::hover(),
    );
    let left = area.center().x - total / 2.0;
    for (i, option) in options.iter().enumerate() {
        let selected = option["value"] == row["value"];
        let text = text(option, "label").to_owned();
        let radius = match option["value"].as_str() {
            Some("round") => look.sizes.settings_round_preview_radius,
            Some("slightly_round") => look.sizes.settings_soft_preview_radius,
            _ => 0.0,
        };
        let rect = Rect::from_min_size(
            pos2(left + i as f32 * (cell + gap), area.min.y),
            vec2(cell, look.sizes.settings_preview_height),
        );
        let response = ui.interact(rect, ui.scope_id().with(("image", key, i)), Sense::click());
        ui.painter()
            .rect_filled(rect, Look::radius(look.r_s), look.window);
        let window = Rect::from_min_size(
            rect.min
                + vec2(
                    cell * IMAGE_WINDOW_INSET_SHARE,
                    look.sizes.settings_image_window_top,
                ),
            vec2(
                cell * IMAGE_WINDOW_WIDTH_SHARE,
                look.sizes.settings_image_window_height,
            ),
        );
        ui.painter()
            .rect_filled(window, Look::radius(radius), look.card);
        ui.painter().rect_filled(
            Rect::from_min_size(
                window.min
                    + vec2(
                        look.sizes.settings_image_sample_left,
                        look.sizes.settings_image_sample_top,
                    ),
                vec2(
                    look.sizes.settings_image_sample_width,
                    look.sizes.settings_image_sample_height,
                ),
            ),
            Look::radius(radius.min(look.sizes.settings_preview_sample_radius)),
            look.accent,
        );
        if selected {
            ui.painter().rect_stroke(
                rect,
                Look::radius(look.r_s),
                Stroke::new(look.sizes.focus_ring, look.accent),
                StrokeKind::Inside,
            );
        }
        focus_ring(ui, &response, rect, look.r_s, look);
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::RadioButton, ui.is_enabled(), selected, &text)
        });
        record(geometry, id, &format!("row.{key}.choice.{i}"), &response);
        if response.clicked() && !selected && ui.is_enabled() {
            emit(
                events,
                id,
                "edit",
                json!({"row":key,"value":option["value"]}),
            );
        }
        ui.painter().text(
            pos2(rect.center().x, rect.max.y + look.sizes.space_md),
            egui::Align2::CENTER_TOP,
            &text,
            text_font(ui, look.sizes.text_title),
            look.text,
        );
    }
}

fn colour_editor(ui: &mut Ui, id: &str, row: &Value, look: &Look, events: &mut Vec<Intent>) {
    if row["submit_label"].is_string() {
        colour_adder(ui, id, row, look, events);
        return;
    }
    let key = text(row, "id");
    let alpha = row["alpha"] == true;
    let stored = parse_colour(text(row, "value"));
    let held_id = ui.make_persistent_id((id, key, "picking"));
    let mut picking = ui
        .data(|d| d.get_temp::<Color32>(held_id))
        .or(stored)
        .unwrap_or(look.accent);
    if egui::widgets::color_picker::color_picker_color32(
        ui,
        &mut picking,
        if alpha {
            egui::widgets::color_picker::Alpha::OnlyBlend
        } else {
            egui::widgets::color_picker::Alpha::Opaque
        },
    ) {
        ui.data_mut(|d| d.insert_temp(held_id, picking));
    }
    if ui.input(|i| i.pointer.any_released())
        && let Some(held) = ui.data(|d| d.get_temp::<Color32>(held_id))
        && Some(held) != stored
    {
        ui.data_mut(|d| d.remove_temp::<Color32>(held_id));
        emit(
            events,
            id,
            "edit",
            json!({"row":key,"value":colour_hex(held,alpha)}),
        );
    }
    ui.add_space(look.s);
    let hex_id = held_id.with("hex");
    let mut value = ui
        .data(|d| d.get_temp::<String>(hex_id))
        .unwrap_or_else(|| text(row, "value").to_owned());
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(text(row, "hex_label"))
                .size(text_size(ui, look.sizes.text_small))
                .color(look.text),
        );
        let edit = ui.add(
            toolkit::field::text_edit(&mut value, "", look.sizes.settings_hex_width)
                .id_salt(hex_id),
        );
        if edit.changed() {
            ui.data_mut(|d| d.insert_temp(hex_id, value.clone()));
        }
        if edit.lost_focus() && ui.data(|d| d.get_temp::<String>(hex_id)).is_some() {
            ui.data_mut(|d| d.remove_temp::<String>(hex_id));
            if let Some(colour) = parse_colour(value.trim()) {
                emit(
                    events,
                    id,
                    "edit",
                    json!({"row":key,"value":colour_hex(colour,alpha)}),
                );
            } else {
                emit(
                    events,
                    id,
                    "problem",
                    json!({"message":row["invalid_label"]}),
                );
            }
        }
    });
    ui.add_space(look.m);
    if standard_button(ui, text(row, "reset_label"), look).clicked() {
        ui.data_mut(|d| {
            d.remove_temp::<Color32>(held_id);
            d.remove_temp::<String>(hex_id);
        });
        emit(
            events,
            id,
            "edit",
            json!({"row":key,"value":row["auto_value"]}),
        );
    }
}
fn colour_adder(ui: &mut Ui, id: &str, row: &Value, look: &Look, events: &mut Vec<Intent>) {
    let held_id = ui.make_persistent_id((id, text(row, "id"), "adding"));
    let mut picking = ui
        .data(|d| d.get_temp::<Color32>(held_id))
        .unwrap_or(look.accent);
    if egui::widgets::color_picker::color_picker_color32(
        ui,
        &mut picking,
        egui::widgets::color_picker::Alpha::Opaque,
    ) {
        ui.data_mut(|d| d.insert_temp(held_id, picking));
    }
    ui.add_space(look.s);
    let hex_id = held_id.with("hex");
    if ui.data(|d| d.get_temp::<Color32>(held_id))
        != ui.data(|d| d.get_temp::<Color32>(hex_id.with("at")))
    {
        ui.data_mut(|d| {
            d.remove_temp::<String>(hex_id);
            d.insert_temp(hex_id.with("at"), picking);
        });
    }
    let mut value = ui
        .data(|d| d.get_temp::<String>(hex_id))
        .unwrap_or_else(|| colour_hex(picking, false));
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(text(row, "hex_label"))
                .size(text_size(ui, look.sizes.text_small))
                .color(look.text),
        );
        let r = ui.add(
            toolkit::field::text_edit(&mut value, "", look.sizes.settings_hex_width)
                .id_salt(hex_id),
        );
        if r.changed() {
            ui.data_mut(|d| {
                d.insert_temp(hex_id, value.clone());
                if let Some(colour) = parse_colour(value.trim()) {
                    d.insert_temp(held_id, colour);
                }
            });
        }
    });
    ui.add_space(look.m);
    if standard_button(ui, text(row, "submit_label"), look).clicked() {
        ui.data_mut(|d| {
            d.remove_temp::<Color32>(held_id);
            d.remove_temp::<String>(hex_id);
        });
        emit(
            events,
            id,
            "edit",
            json!({"row":row["id"],"value":colour_hex(picking,false)}),
        );
    }
}
fn colour_hex(colour: Color32, alpha: bool) -> String {
    let [r, g, b, a] = colour.to_srgba_unmultiplied();
    if alpha && a < 255 {
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    } else {
        format!("#{r:02x}{g:02x}{b:02x}")
    }
}
fn cosmic_icon_button(
    ui: &mut Ui,
    icon: toolkit::Icon,
    enabled: bool,
    name: &str,
    look: &Look,
) -> Response {
    let enabled = enabled && ui.is_enabled();
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) =
        ui.allocate_exact_size(egui::Vec2::splat(look.sizes.control_small), sense);
    let ink = if response.hovered() && enabled {
        let (fill, button) = look.layer(look.button_hover);
        ui.painter()
            .circle_filled(rect.center(), look.sizes.control_small / 2.0, fill);
        button.value
    } else if enabled {
        look.value
    } else {
        look.faded(look.value, 0.5)
    };
    toolkit::button::paint_icon(ui, icon, rect.center(), look.sizes.icon_small, ink);
    focus_ring(ui, &response, rect, look.r_xl, look);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, name));
    response
}

#[cfg(test)]
mod look_tests {
    use super::*;
    use design::family::style::StyleColour;
    use design::{Contrast, DesignContext, Mode, Scheme};
    use toolkit::Theme;

    #[test]
    fn prefs_geometry_at_each_density() {
        for (density, row_height, row_pad, button_height, child_height) in [
            ("compact", 40.0, 16.0, 24.0, 56.0),
            ("standard", 48.0, 24.0, 32.0, 72.0),
            ("spacious", 56.0, 32.0, 48.0, 88.0),
        ] {
            let ctx = egui::Context::default();
            let theme = Theme::embedded();
            crate::appearance::install_theme(&ctx, &theme).unwrap();
            let value = json!({
                "title": "Appearance",
                "settings": {"appearance.density": density},
                "children": [{"id":"child", "title":"Child page"}],
                "sections": [
                    {"rows": [
                        {"id":"info", "title":"Info", "kind":"info"},
                        {"id":"swatches", "title":"Colour", "kind":"swatches", "choices":[
                            {"value":"blue", "colour":"#336699"},
                            {"value":"red", "colour":"#993333"}
                        ]}
                    ]},
                    {"standalone":true, "rows":[{"id":"save", "title":"Save"}]}
                ]
            });
            let look = Look::of(&theme, &value["settings"]);
            let mut geometry = BTreeMap::new();
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1400.0, 720.0))),
                    ..Default::default()
                },
                |ui| {
                    draw(ui, "prefs", &value, &mut geometry, &mut Vec::new());
                },
            )
            .drop_without_applying_deltas();
            let child = geometry["prefs.child.child"];
            let info = geometry["prefs.row.info"];
            let swatches = geometry["prefs.row.swatches"];
            let chip = geometry["prefs.row.swatches.choice.0"];
            let second = geometry["prefs.row.swatches.choice.1"];
            for (name, actual, expected) in [
                ("density row height", look.row_height(), row_height),
                ("row side padding", chip.left() - swatches.left(), row_pad),
                (
                    "standalone button",
                    geometry["prefs.row.save"].height(),
                    button_height,
                ),
                ("page width", child.width(), 800.0),
                ("child card height", child.height(), child_height),
                ("info card height", info.height(), 40.0),
                ("card row gap", swatches.top() - info.bottom(), 1.0),
                ("swatch width", chip.width(), 48.0),
                ("swatch height", chip.height(), 48.0),
                ("swatch gap", second.left() - chip.right(), row_pad),
            ] {
                assert_eq!(actual, expected, "{density} {name}");
            }
        }
    }

    fn with_text(colour: Color32) -> Theme {
        tuned(Mode::Dark, &[("text", colour)])
    }

    fn tuned(mode: Mode, colours: &[(&str, Color32)]) -> Theme {
        let mut overlay = toolkit::theme::Overlay::default();
        for &(slot, colour) in colours {
            overlay
                .chrome
                .insert(slot.into(), StyleColour(colour.to_srgba_unmultiplied()));
        }
        Theme::for_context(DesignContext {
            mode,
            ..Default::default()
        })
        .with_overlay(overlay)
        .unwrap()
    }

    fn check_inks(look: Look, background: Color32) {
        let ink = look.ink.expect("surface tunes need page contrast checks");
        assert_eq!(ink.background, background);
        assert!(ink.readable(look.text, "ink"), "{look:?}");
        assert!(ink.readable(look.value, "ink"), "{look:?}");
        assert!(ink.readable(look.icon, "icon"), "{look:?}");
    }

    fn check_card(mode: Mode, fill: Color32) {
        let theme = tuned(mode, &[("card", fill)]);
        let look = Look::of(&theme, &Value::Null);
        // The shared repair can move the authored fill. Exercise the served
        // card and the opposite-polarity surface independently.
        check_inks(look.on(look.card), look.window.blend(look.card));
        check_inks(look.on(fill), fill);
    }

    #[test]
    fn light_card_alone_in_dark_mode() {
        check_card(Mode::Dark, Color32::WHITE);
    }

    #[test]
    fn dark_card_alone_in_light_mode() {
        check_card(Mode::Light, Color32::BLACK);
    }

    #[test]
    fn mid_grey_hover_alone() {
        let theme = tuned(Mode::Dark, &[("hover", Color32::from_gray(128))]);
        let look = Look::of(&theme, &Value::Null);
        let (fill, hover) = look.layer(look.card_hover);
        check_inks(hover, look.window.blend(fill));
        let (fill, card) = look.layer(look.card);
        let bg = look.window.blend(fill);
        let (fill, hover) = card.layer(card.card_hover);
        check_inks(hover, bg.blend(fill));
        // Neither black nor white can reach the ink floor on this local fill.
        let (fill, hover) = card.layer(Color32::from_gray(128));
        assert_eq!(fill, bg);
        check_inks(hover, bg);
    }

    #[test]
    fn failing_icon_tries_passing_text_before_plain_icon() {
        let yellow = Color32::from_rgb(255, 215, 95);
        let theme = tuned(
            Mode::Dark,
            &[("icon", Color32::from_gray(160)), ("text", yellow)],
        );
        let look = Look::of(&theme, &Value::Null);
        let card = look.on(Color32::from_gray(80));
        let ink = card.ink.unwrap();
        assert!(!ink.readable(ink.icon.unwrap(), "icon"));
        assert!(ink.readable(yellow, "icon"));
        assert_eq!(card.icon, yellow);
    }

    #[test]
    fn unreadable_plain_fallback_is_checked_too() {
        let look = Look::of(&with_text(Color32::WHITE), &Value::Null);
        check_inks(look.on(Color32::WHITE), Color32::WHITE);
    }

    #[test]
    fn preferences_follows_tuned_text() {
        let yellow = Color32::from_rgb(255, 215, 95);
        let theme = with_text(yellow);
        let chrome = toolkit::chrome::Chrome::for_theme(&theme);
        assert_eq!(chrome.palette.text, yellow);
        for values in [Value::Null, json!({"appearance.density": "compact"})] {
            let look = Look::of(&theme, &values);
            assert_eq!(look.text, yellow);
            assert_eq!(look.value, yellow);
            assert_eq!(look.icon, yellow);
            let card = look.on(look.card);
            assert_eq!(card.text, yellow);
            assert_eq!(card.value, yellow);
            assert_eq!(card.icon, yellow);
        }
    }

    #[test]
    fn tuned_page_paints_heading_search_and_card_text() {
        let yellow = Color32::from_rgb(255, 215, 95);
        let ctx = egui::Context::default();
        crate::appearance::install_theme(&ctx, &with_text(yellow)).unwrap();
        let value = json!({"title":"Preferences", "search_hint":"Search preferences",
            "children":[{"id":"child", "title":"Appearance", "description":"Colours"}]});
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1040.0, 680.0))),
                ..Default::default()
            },
            |ui| {
                draw(ui, "browser", &value, &mut BTreeMap::new(), &mut Vec::new());
            },
        );
        output.textures_delta.clear();
        for label in ["Preferences", "Search preferences", "Appearance", "Colours"] {
            let ink = output.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.job.text == label => {
                    Some(t.galley.job.sections[0].format.color)
                }
                _ => None,
            });
            assert_eq!(ink, Some(yellow), "{label}");
        }
        output.drop_without_applying_deltas();
    }

    #[test]
    fn untuned_preferences_preserve_every_field() {
        for scheme in Scheme::ALL.into_iter().chain([Scheme::Mix]) {
            for mode in Mode::ALL {
                for contrast in Contrast::ALL {
                    let theme = Theme::for_context(DesignContext {
                        scheme,
                        mode,
                        contrast,
                        ..Default::default()
                    });
                    for values in [
                        Value::Null,
                        json!({"appearance.density": "compact", "appearance.roundness": "square"}),
                    ] {
                        assert_eq!(
                            Look::of(&theme, &values),
                            Look::untuned(&theme, &values),
                            "{scheme:?} {mode:?} {contrast:?}"
                        );
                    }
                }
            }
        }
    }

    /// Fixed values, so a change to the untuned page shows up here.
    #[test]
    fn untuned_preferences_keep_their_colours() {
        for (mode, expected) in [
            (
                Mode::Dark,
                [
                    "2e2e2eff", "3b3b3bff", "434343ff", "12121240", "ffffffff", "f2f2f2f2",
                    "ffffffff",
                ],
            ),
            (
                Mode::Light,
                [
                    "f2f2f2ff", "ecececff", "dadadaff", "36363640", "121212ff", "111111f2",
                    "070707ff",
                ],
            ),
        ] {
            let theme = Theme::for_context(DesignContext {
                mode,
                ..Default::default()
            });
            let look = Look::of(&theme, &Value::Null);
            let drawn = [
                look.window,
                look.sidebar,
                look.card,
                look.field,
                look.text,
                look.icon,
                look.value,
            ]
            .map(|c| c.to_array().map(|b| format!("{b:02x}")).concat());
            assert_eq!(drawn, expected, "{mode:?}");
        }
    }

    #[test]
    fn unreadable_see_through_window_gives_way_to_the_root() {
        let theme = tuned(Mode::Dark, &[("card", Color32::WHITE)]);
        let mut look = Look::of(&theme, &Value::Null);
        // Over black this is a mid-grey that no ink can be read on.
        look.window = Color32::from_rgba_unmultiplied(160, 160, 160, 200);
        let page = look.over_root(Color32::BLACK);
        assert_eq!(page.window, Color32::BLACK);
        check_inks(page, Color32::BLACK);
        // Over white it is light enough, so the tune stays.
        let page = look.over_root(Color32::WHITE);
        assert_eq!(page.window, look.window);
        check_inks(page, Color32::WHITE.blend(look.window));
    }

    /// A white card in dark mode cannot carry the weak text, so it gives way.
    /// The cards then keep their own colour and do not melt into the window.
    #[test]
    fn a_card_tune_that_gives_way_leaves_the_page_its_own_cards() {
        let theme = tuned(Mode::Dark, &[("card", Color32::WHITE)]);
        assert_eq!(theme.tuned_colour("card"), None);
        let plain = Look::untuned(&theme, &Value::Null);
        let look = Look::of(&theme, &Value::Null);
        assert_eq!(look.card, plain.card);
        assert_ne!(look.card, look.window);
        assert_eq!(look.layer(look.card).0, plain.card);
    }

    #[test]
    fn close_button_takes_an_icon_tune_and_is_unchanged_without_one() {
        let green = Color32::from_rgb(120, 255, 160);
        let plain = Look::of(&tuned(Mode::Dark, &[]), &Value::Null);
        assert_eq!(plain.thumbnail_button(), (plain.button, plain.text));
        let theme = tuned(Mode::Dark, &[("icon", green)]);
        let look = Look::of(&theme, &Value::Null);
        assert_eq!(look.thumbnail_button().1, green);
    }

    #[test]
    fn unreadable_card_ink_falls_back_only_on_that_surface() {
        let theme = with_text(Color32::from_rgb(255, 215, 95));
        let plain = Look::untuned(&theme, &Value::Null);
        let mut look = Look::of(&theme, &Value::Null);
        // Supply a local fill after the theme repair, as a page control can.
        look.card = Color32::from_gray(80);
        let card = look.on(look.card);
        assert_ne!(look.text, plain.text);
        assert!(card.ink.unwrap().readable(plain.text, "ink"));
        assert_eq!(card.text, plain.text);
        assert_eq!(card.value, plain.value);
        assert_eq!(card.on(look.window).text, look.text);
    }

    #[test]
    fn preferences_use_served_chrome_colours() {
        let theme = with_text(Color32::BLACK);
        let mut overlay = theme.overlay().clone();
        for slot in ["card", "field", "hover", "icon", "accent"] {
            overlay
                .chrome
                .insert(slot.into(), StyleColour(Color32::BLACK.to_array()));
        }
        let theme = theme.with_overlay(overlay).unwrap();
        let p = toolkit::chrome::Chrome::for_theme(&theme).palette;
        let look = Look::of(&theme, &Value::Null);
        assert_ne!(p.text, Color32::BLACK);
        assert_eq!(look.text, p.text);
        assert_eq!(look.icon, p.icon);
        assert_eq!(look.card, p.card);
        assert_eq!(look.field, p.field);
        assert_eq!(look.button, p.field);
        assert_eq!(look.card_hover, p.hover);
        assert_eq!(look.button_hover, p.hover);
        assert_eq!(look.accent, p.accent);
    }
}

#[cfg(test)]
mod choice_control_tests {
    use super::*;

    #[test]
    fn cosmic_switch_paints_disabled_track_and_thumb_at_the_token_alpha() {
        let ctx = egui::Context::default();
        let theme = toolkit::Theme::embedded();
        crate::appearance::install_theme(&ctx, &theme).unwrap();
        let look = Look::of(&theme, &Value::Null);
        let chrome = toolkit::chrome::Chrome::of(&ctx);
        let alpha = chrome.style.disabled_alpha as f32;
        let track_size = toolkit::toggle::track_of(&ctx);

        for (on, track) in [(true, look.accent), (false, look.track_off)] {
            for (enabled, expected_alpha) in [(true, 1.0), (false, alpha)] {
                let output = ctx.run_ui(egui::RawInput::default(), |ui| {
                    ui.visuals_mut().disabled_alpha = 1.0;
                    ui.add_enabled_ui(enabled, |ui| {
                        assert_eq!(
                            cosmic_switch(ui, on, &look, "Automatic time").enabled(),
                            enabled
                        );
                    });
                });
                assert!(output.shapes.iter().any(|shape| matches!(
                    &shape.shape,
                    egui::Shape::Rect(rect) if rect.rect.size() == track_size
                        && rect.fill == track.gamma_multiply(expected_alpha)
                )));
                assert!(output.shapes.iter().any(|shape| matches!(
                    &shape.shape,
                    egui::Shape::Circle(circle)
                        if circle.fill == look.knob.gamma_multiply(expected_alpha)
                )));
                output.drop_without_applying_deltas();
            }
        }
    }

    #[test]
    fn a_card_row_of_buttons_draws_them_in_order_and_reports_the_click() {
        let ctx = egui::Context::default();
        let theme = toolkit::Theme::embedded();
        crate::appearance::install_theme(&ctx, &theme).unwrap();
        let look = Look::of(&theme, &Value::Null);
        for page in [560.0, 240.0] {
            let row = json!({"id":"sound.test","title":"Test sound","kind":"buttons","blocked":null,
                "choices":[{"value":"test","label":"Test"},{"value":"stop","label":"Stop","enabled":false}]});
            let mut geometry = BTreeMap::new();
            let mut events = Vec::new();
            let mut at = egui::Pos2::ZERO;
            for pressed in [None, Some(true), Some(false)] {
                let mut input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(page, 200.0))),
                    ..Default::default()
                };
                if let Some(pressed) = pressed {
                    input.events = vec![
                        egui::Event::PointerMoved(at),
                        egui::Event::PointerButton {
                            pos: at,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: Default::default(),
                        },
                    ];
                }
                ctx.run_ui(input, |ui| {
                    draw_row(ui, "browser", &row, &look, &mut geometry, &mut events)
                })
                .drop_without_applying_deltas();
                at = geometry["browser.row.sound.test.choice.0"].center();
            }
            let test = geometry["browser.row.sound.test.choice.0"];
            let stop = geometry["browser.row.sound.test.choice.1"];
            assert!(test.right() < stop.left(), "{page}: {test} {stop}");
            assert!(
                stop.right() <= page - look.row_pad() + 1.0,
                "{page}: {stop}"
            );
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].action, "edit");
            assert_eq!(events[0].value, json!({"row":"sound.test","value":"test"}));
        }
    }

    #[test]
    fn a_card_row_of_buttons_wraps_when_narrow_and_tabs_in_reading_order() {
        let theme = toolkit::Theme::embedded();
        let look = Look::of(&theme, &Value::Null);
        let row = json!({"id":"list","title":"List","kind":"buttons","blocked":null,"choices":[
            {"value":"a","label":"Previous pictures"},{"value":"b","label":"Next pictures"},
            {"value":"c","label":"Add a folder"}]});
        for (page, lines) in [(900.0, 1), (240.0, 3)] {
            let ctx = egui::Context::default();
            crate::appearance::install_theme(&ctx, &theme).unwrap();
            let mut geometry = BTreeMap::new();
            let mut events = Vec::new();
            let mut focused = Vec::new();
            for key in [
                None,
                Some(egui::Key::Tab),
                Some(egui::Key::Tab),
                Some(egui::Key::Tab),
            ] {
                let mut input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(page, 400.0))),
                    ..Default::default()
                };
                if let Some(tab) = key {
                    for (key, pressed) in [
                        (tab, true),
                        (tab, false),
                        (egui::Key::Space, true),
                        (egui::Key::Space, false),
                    ] {
                        input.events.push(egui::Event::Key {
                            key,
                            physical_key: None,
                            pressed,
                            repeat: false,
                            modifiers: Default::default(),
                        });
                    }
                }
                ctx.run_ui(input, |ui| {
                    draw_row(ui, "browser", &row, &look, &mut geometry, &mut events)
                })
                .drop_without_applying_deltas();
                focused.extend(ctx.memory(|memory| memory.focused()));
            }
            focused.dedup();
            assert_eq!(focused.len(), 3, "{page}: {focused:?}");
            let buttons = [0, 1, 2].map(|i| geometry[&format!("browser.row.list.choice.{i}")]);
            let whole = geometry["browser.row.list"];
            for button in buttons {
                assert!(whole.contains_rect(button), "{page}: {button} in {whole}");
                assert!(
                    button.right() <= page - look.row_pad() + 1.0,
                    "{page}: {button}"
                );
            }
            let mut tops = buttons.map(|b| b.top() as i32).to_vec();
            tops.dedup();
            assert_eq!(tops.len(), lines, "{page}: {buttons:?}");
            let order = events
                .iter()
                .map(|e| e.value["value"].as_str().unwrap())
                .collect::<Vec<_>>();
            assert!(order.starts_with(&["a", "b"]), "{page}: {order:?}");
            if lines == 1 {
                // Flush with the other controls' right edge, evenly spaced.
                let right = whole.right() - look.row_pad();
                assert!((buttons[2].right() - right).abs() < 1.0, "{buttons:?}");
                assert!((buttons[1].left() - buttons[0].right() - look.xs).abs() < 1.0);
            }
        }
    }

    #[test]
    fn a_shortened_dropdown_name_shows_in_full_on_hover() {
        let theme = toolkit::Theme::embedded();
        let look = Look::of(&theme, &Value::Null);
        let long = "Built-in Audio Digital Stereo (HDMI) [LG ULTRAFINE] on the desk";
        for (name, hovering, open, shown) in [
            (long, true, false, true),
            (long, false, false, false),
            (long, true, true, false),
            ("Speakers", true, false, false),
        ] {
            let ctx = egui::Context::default();
            crate::appearance::install_theme(&ctx, &theme).unwrap();
            let row = json!({"id":"output","title":"Preferred output","kind":"choice",
                "presentation":"dropdown","value":"x","blocked":null,
                "choices":[{"value":"x","label":name}]});
            let mut geometry = BTreeMap::new();
            let mut frame = |time: f64, events: Vec<egui::Event>| {
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            egui::Pos2::ZERO,
                            vec2(560.0, 400.0),
                        )),
                        time: Some(time),
                        events,
                        ..Default::default()
                    },
                    |ui| draw_row(ui, "browser", &row, &look, &mut geometry, &mut Vec::new()),
                );
                let shapes = std::mem::take(&mut output.shapes);
                output.drop_without_applying_deltas();
                let tips = shapes.iter().filter(|clipped| {
                    matches!(&clipped.shape, egui::Shape::Text(text)
                        if text.galley.text() == name && !text.galley.elided)
                });
                (
                    geometry["browser.row.output.control"].center(),
                    tips.count(),
                )
            };
            let at = frame(0.0, Vec::new()).0;
            let button = |pressed| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            let place = if hovering { at } else { pos2(2.0, 390.0) };
            frame(0.1, vec![egui::Event::PointerMoved(place)]);
            if open {
                frame(0.2, vec![button(true)]);
                frame(0.3, vec![button(false)]);
                // Leave and come back, so the press no longer holds it off.
                frame(0.4, vec![egui::Event::PointerMoved(pos2(2.0, 390.0))]);
                frame(0.9, vec![egui::Event::PointerMoved(at)]);
            }
            frame(1.0, Vec::new());
            let count = frame(2.0, Vec::new()).1;
            assert_eq!(egui::Popup::is_any_open(&ctx), open);
            // The menu, when open, and an unshortened control each show it once.
            let others = usize::from(open || name != long);
            assert_eq!(
                count,
                others + usize::from(shown),
                "{name} {hovering} {open}"
            );
        }
    }

    #[test]
    fn a_dropdown_with_a_long_choice_stays_at_the_right_of_its_row() {
        let ctx = egui::Context::default();
        let theme = toolkit::Theme::embedded();
        crate::appearance::install_theme(&ctx, &theme).unwrap();
        let look = Look::of(&theme, &Value::Null);
        let long = "Built-in Audio Digital Stereo (HDMI) [LG ULTRAFINE] on the desk";
        let id = "alsa_output.pci-0000_00_1f.3.hdmi-stereo-extra1.and-much-longer-still";
        for (page, choice) in [
            (560.0, long),
            (420.0, long),
            (300.0, long),
            (560.0, "Speakers"),
        ] {
            for value in ["", id] {
                let row = json!({"id":"output","title":"Preferred output","kind":"choice",
                    "presentation":"dropdown","value":value,"blocked":null,"choices":[
                    {"value":"","label":"No preferred output"},{"value":id,"label":choice}]});
                let mut geometry = BTreeMap::new();
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(page, 200.0))),
                        ..Default::default()
                    },
                    |ui| draw_row(ui, "browser", &row, &look, &mut geometry, &mut Vec::new()),
                )
                .drop_without_applying_deltas();
                let whole = geometry["browser.row.output"];
                let control = geometry["browser.row.output.control"];
                let right = whole.right() - look.row_pad();
                let seen = format!("{page} {choice}: {control} in {whole}");
                assert!(control.right() <= right + 1.0, "{seen}");
                assert!(control.width() >= 100.0, "{seen}");
                // The narrow page has no room beside the label.
                if page > 400.0 {
                    assert!((control.right() - right).abs() < 1.0, "{seen}");
                    assert!(control.left() - whole.left() >= 200.0, "{seen}");
                    assert!(whole.height() < 48.0, "{seen}");
                } else {
                    assert!(control.left() - whole.left() < 200.0, "{seen}");
                    assert!(whole.height() >= 48.0, "{seen}");
                }
                // A short name is not stretched by its device id.
                assert!(choice == long || control.width() < 220.0, "{seen}");
            }
        }
    }

    #[test]
    fn radio_row_emits_one_edit_from_mark_label_and_keyboard() {
        let ctx = egui::Context::default();
        let theme = toolkit::Theme::embedded();
        crate::appearance::install_theme(&ctx, &theme).unwrap();
        let look = Look::of(&theme, &Value::Null);
        let row = json!({
            "id": "numlock", "kind": "choice", "presentation": "radio", "value": "on",
            "choices": [{"value":"on","label":"On"}, {"value":"off","label":"Off"}]
        });
        let side = toolkit::toggle::box_of(&ctx);
        let frame = |input| {
            let mut events = Vec::new();
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 200.0))),
                    events: input,
                    ..Default::default()
                },
                |ui| {
                    draw_row(
                        ui,
                        "browser",
                        &row,
                        &look,
                        &mut BTreeMap::new(),
                        &mut events,
                    );
                },
            );
            let mark = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect) if rect.rect.width() == side && rect.fill == look.field => {
                    Some(rect.rect.center())
                }
                _ => None,
            });
            let label = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == "Off" => {
                    Some(text.pos + text.galley.size() / 2.0)
                }
                _ => None,
            });
            output.drop_without_applying_deltas();
            (events, mark, label)
        };
        let assert_edit = |events: Vec<Intent>| {
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].id, "browser");
            assert_eq!(events[0].action, "edit");
            assert_eq!(events[0].value, json!({"row":"numlock","value":"off"}));
        };
        let (_, mark, label) = frame(Vec::new());
        let key = |key| {
            [true, false]
                .map(|pressed| egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                })
                .to_vec()
        };
        for _ in 0..2 {
            assert!(frame(key(egui::Key::Tab)).0.is_empty());
        }
        assert_edit(frame(key(egui::Key::Space)).0);

        for pos in [
            mark.expect("unselected mark painted"),
            label.expect("choice label painted"),
        ] {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            frame(vec![egui::Event::PointerMoved(pos)]);
            assert!(frame(vec![button(true)]).0.is_empty());
            assert_edit(frame(vec![button(false)]).0);
        }
    }
}

#[cfg(test)]
#[test]
fn settings_slider_commits_on_release() {
    let ctx = egui::Context::default();
    let theme = toolkit::Theme::embedded();
    crate::appearance::install_theme(&ctx, &theme).unwrap();
    let look = Look::of(&theme, &Value::Null);
    let mut target = egui::Pos2::ZERO;
    let mut frame = |events| {
        let mut change = None;
        let raw = egui::RawInput {
            events,
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 200.0))),
            ..Default::default()
        };
        let output = ctx.run_ui(raw, |ui| {
            target = ui.cursor().min + vec2(ui.available_width() * 0.75, 12.0);
            change = cosmic_slider(
                ui,
                ("browser", "repeat-delay"),
                25.0,
                (0.0, 100.0),
                1.0,
                false,
                None,
                None,
                "Repeat delay",
                &look,
            );
        });
        output.drop_without_applying_deltas();
        (target, change)
    };
    let (target, _) = frame(Vec::new());
    frame(vec![egui::Event::PointerMoved(target)]);
    let button = |pressed| egui::Event::PointerButton {
        pos: target,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    assert_eq!(frame(vec![button(true)]).1, None);
    let (_, committed) = frame(vec![button(false)]);
    assert!(committed.is_some_and(|value| value > 25.0));
    assert_eq!(frame(Vec::new()).1, None);
}

#[cfg(test)]
mod search_input_tests {
    use super::*;

    fn light_frames(check: impl Fn(&Look, &egui::FullOutput)) {
        for scheme in [
            design::Scheme::Mix,
            design::Scheme::Ocean,
            design::Scheme::Sunset,
        ] {
            for live in [false, true] {
                let ctx = egui::Context::default();
                // Keep the former refresh key to prove the renderer ignores it.
                let value = json!({"title":"Settings","pages":[],"sections":[],
                    "search_hint":"Search preferences","look_refresh_key":[true,"comfortable","round"]});
                for mode in if live {
                    vec![design::Mode::Dark, design::Mode::Light]
                } else {
                    vec![design::Mode::Light]
                } {
                    let snapshot = json!({"state":{"values":{"appearance.scheme":scheme.name(),"appearance.mode":mode.name()}}});
                    crate::appearance::install_session(
                        &ctx,
                        &snapshot,
                        "prefs",
                        &toolkit::Theme::embedded(),
                        &Default::default(),
                    )
                    .unwrap();
                    let theme = crate::appearance::session_theme(&ctx);
                    let look = Look::of(&theme, &Value::Null);
                    let mut output = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(
                                egui::Pos2::ZERO,
                                vec2(1040.0, 680.0),
                            )),
                            ..Default::default()
                        },
                        |ui| {
                            draw(ui, "browser", &value, &mut BTreeMap::new(), &mut Vec::new());
                        },
                    );
                    output.textures_delta.clear();
                    if mode == design::Mode::Light {
                        check(&look, &output);
                    }
                    output.drop_without_applying_deltas();
                }
            }
        }
    }

    #[test]
    fn mode_ring_follows_palette_with_stale_settings() {
        light_frames(|look, _| {
            let ctx = egui::Context::default();
            let row = json!({"id":"mode","kind":"previews","value":"dark","resolved_dark":true,
                "choices":[{"value":"dark","label":"Dark"},{"value":"light","label":"Light"}]});
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                draw_control(
                    ui,
                    "browser",
                    &row,
                    look,
                    &mut BTreeMap::new(),
                    &mut Vec::new(),
                );
            });
            output.textures_delta.clear();
            let rings: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Rect(r)
                        if r.stroke.width == 2.0 && r.stroke.color == look.accent =>
                    {
                        Some(r.rect)
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(rings.len(), 1);
            let tiles: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Rect(r) if r.rect.height() == 100.0 && r.stroke.width == 0.0 => {
                        Some(r.rect)
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(tiles.len(), 2);
            assert_eq!(
                rings[0], tiles[1],
                "ring must be on Light despite stale Dark model"
            );
            output.textures_delta.clear();
            output.drop_without_applying_deltas();
        });
    }
    fn contrast(a: Color32, b: Color32) -> f32 {
        let luminance = |c: Color32| {
            let c = egui::Rgba::from(c);
            0.2126 * c.r() + 0.7152 * c.g() + 0.0722 * c.b()
        };
        let (a, b) = (luminance(b.blend(a)), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn prefs_and_the_scenes_share_one_sidebar_in_every_scheme() {
        for scheme in design::Scheme::REVISION_ONE {
            for mode in design::Mode::ALL {
                let theme = toolkit::Theme::for_context(design::DesignContext {
                    scheme,
                    mode,
                    ..Default::default()
                });
                let look = Look::of(&theme, &Value::Null);
                assert_eq!(
                    look.sidebar,
                    crate::appearance::sidebar_colour(&theme),
                    "{scheme:?} {mode:?}"
                );
                let selected = toolkit::chrome::Chrome::for_theme(&theme)
                    .palette
                    .menu_highlight;
                assert!(
                    contrast(selected, look.sidebar) >= 1.19,
                    "{scheme:?} {mode:?}"
                );
            }
        }
    }

    #[test]
    fn look_walk_sidebar_scroll_fade_uses_the_painted_card_colour() {
        let ctx = egui::Context::default();
        let theme = toolkit::Theme::embedded();
        crate::appearance::install_theme(&ctx, &theme).unwrap();
        let root = Color32::from_rgb(11, 22, 33);
        let parent = Color32::from_rgba_unmultiplied(150, 20, 60, 96);
        let fill = Color32::from_rgba_unmultiplied(20, 120, 180, 128);
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(300., 200.))),
                ..Default::default()
            },
            |ui| {
                egui::Frame::new().fill(root).show(ui, |ui| {
                    ui.spacing_mut().scroll.fade.strength = 1.0;
                    ui.spacing_mut().scroll.fade.size = 12.0;
                    egui::Frame::new().fill(parent).show(ui, |ui| {
                        let mut look = Look::of(&theme, &Value::Null);
                        look.sidebar = fill;
                        let card = ui.available_rect_before_wrap();
                        let (mut side, _) = sidebar_card(ui, "test", card, look, false);
                        toolkit::pane_scroll::show(
                            &mut side,
                            egui::ScrollArea::vertical().max_height(card.height()),
                            |ui| {
                                let row = Rect::from_min_size(card.min, vec2(card.width(), 30.0));
                                toolkit::collection::row_surface(ui, row, true, false);
                                ui.allocate_space(vec2(100., 800.));
                            },
                        );
                        ui.advance_cursor_after_rect(card);
                    });
                });
            },
        );
        let shapes = std::mem::take(&mut output.shapes);
        output.drop_without_applying_deltas();
        assert!(
            shapes
                .iter()
                .any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill == fill))
        );
        let expected = root.blend(parent.blend(fill));
        assert_ne!(expected, root.blend(fill));
        assert!(
            shapes.iter().any(|s| {
                matches!(&s.shape, egui::Shape::Mesh(mesh) if mesh.vertices.iter().any(|v| v.color == expected))
            }),
            "missing scroll fade in {expected:?}"
        );
    }

    #[test]
    fn the_search_field_keeps_its_whole_height_at_every_text_scale() {
        for text_scale in [1.0, 1.5, 2.0, 3.0] {
            let theme = toolkit::Theme::embedded().with_ui(settings::model::CommonUi {
                text_scale,
                ..Default::default()
            });
            let ctx = egui::Context::default();
            crate::appearance::install_theme(&ctx, &theme).unwrap();
            let mut geometry = BTreeMap::new();
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1000., 900.))),
                ..Default::default()
            };
            let output = ctx.run_ui(input, |ui| {
                draw(
                    ui,
                    "prefs",
                    &json!({"root":"one","search_hint":"Find a setting","pages":[
                        {"id":"one","title":"One","icon":"folder","parent":null}
                    ]}),
                    &mut geometry,
                    &mut Vec::new(),
                );
            });
            let (ink, clip) = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(t) if t.galley.text() == "Find a setting" => {
                        let ink = Rect::from_min_size(t.pos, t.galley.size());
                        Some((ink.y_range(), shape.clip_rect.expand(1.0).y_range()))
                    }
                    _ => None,
                })
                .expect("the hint");
            output.drop_without_applying_deltas();
            assert!(
                clip.contains(ink.min) && clip.contains(ink.max),
                "{text_scale}: {ink:?} in {clip:?}"
            );
            let (search, row) = (geometry["prefs.search"], geometry["prefs.page.one"]);
            assert!(
                search.bottom() <= row.top(),
                "{text_scale}: {search:?} {row:?}"
            );
        }
    }

    #[test]
    fn pane_sidebar_card_and_row_match_prefs() {
        for mode in design::Mode::ALL {
            for density in toolkit::ui_scale::DENSITY_STEPS {
                for text_scale in [1.0, 1.5] {
                    check_sidebar(mode, density, text_scale);
                }
            }
        }
    }

    fn check_sidebar(mode: design::Mode, density: f64, text_scale: f64) {
        let theme = toolkit::Theme::for_context(design::DesignContext {
            mode,
            ..Default::default()
        })
        .with_ui(settings::model::CommonUi {
            text_scale,
            density,
            ..Default::default()
        });
        let render = |prefs: bool| {
            let ctx = egui::Context::default();
            crate::appearance::install_theme(&ctx, &theme).unwrap();
            let mut geometry = BTreeMap::new();
            let mut events = Vec::new();
            let output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1000., 600.))),
                        ..Default::default()
                    },
                    |ui| {
                        if prefs {
                            draw(ui, "prefs", &json!({"root":"one","pages":[
                                {"id":"one","title":"One","icon":"folder","parent":null}
                            ]}), &mut geometry, &mut events);
                        } else {
                            ui.set_width(280.0);
                            sidebar_section(ui, "places", false, Some("Accounts"), |ui| {
                                let widget = crate::widgets::Widget::new("folders", "tree-table", "Accounts", Value::Null)
                                    .with_properties(json!({"style":"outline","row_layout":"sides"}));
                                let value = json!({"rows":[{"key":"one","cells":["One"],"icon":"folder","selected":true}]});
                                crate::tree_table::draw(ui, &widget, &value, &mut geometry, &mut events);
                            });
                        }
                    },
                );
            let card = output
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    egui::Shape::Rect(r) if r.rect.width() == 280.0 && r.rect.height() > 500.0 => {
                        Some((r.rect, r.fill, r.corner_radius))
                    }
                    _ => None,
                })
                .expect("a sidebar card");
            let row = geometry[if prefs {
                "prefs.page.one"
            } else {
                "folders.key.one"
            }];
            let style = &toolkit::chrome::Chrome::of(&ctx).style;
            assert_eq!(row.left() - card.0.left(), style.pane_inset as f32);
            assert_eq!(row.top() - card.0.top(), style.pane_header as f32);
            if prefs {
                let search = geometry["prefs.search"];
                assert_eq!(search.left(), row.left());
                let centre = card.0.top() + style.pane_header as f32 / 2.0;
                assert!((search.center().y - centre).abs() <= 0.5);
            }
            let selected = output
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    egui::Shape::Rect(r)
                        if row.contains_rect(r.rect) && r.rect.height() == row.height() =>
                    {
                        Some((r.fill, r.corner_radius))
                    }
                    _ => None,
                })
                .expect("a selected sidebar row");
            output.drop_without_applying_deltas();
            (card.1, card.2, row.size(), selected)
        };
        assert_eq!(render(false), render(true), "{mode:?}");
    }

    #[test]
    fn light_body_follows_live_session_and_fresh_start() {
        light_frames(|look, output| {
            assert!(!look.dark);
            assert!(contrast(look.text, look.window) >= 4.5);
            assert!(contrast(look.text, look.sidebar) >= 4.5);
            let fills: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Rect(r) if r.rect.width() > 900.0 => Some(r.fill),
                    _ => None,
                })
                .collect();
            assert!(
                fills.contains(&look.window),
                "body retained a previous palette: {fills:?}"
            );
        });
    }

    #[test]
    fn search_placeholder_contrasts_with_its_painted_background() {
        light_frames(|_look, output| {
            let hint = output
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.job.text == "Search preferences" => Some(t),
                    _ => None,
                })
                .expect("search hint painted");
            let background = output.shapes.iter().take_while(|s| !matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == "Search preferences")).filter_map(|s| match &s.shape { egui::Shape::Rect(r) if r.rect.contains(hint.pos) && r.fill.a() == 255 => Some(r.fill), _ => None }).last().expect("painted search background");
            for section in &hint.galley.job.sections {
                assert!(
                    contrast(section.format.color, background) >= 4.5,
                    "placeholder {:?} on {:?}",
                    section.format.color,
                    background
                );
            }
        });
    }

    /// The list would jump while it scrolls if a row grew as it came into view.
    #[test]
    fn an_add_list_is_as_high_out_of_view() {
        let choices: Vec<_> = (0..6)
            .map(|i| json!({"value": [i.to_string(), ""], "label": format!("Layout {i}")}))
            .collect();
        let row = json!({"id":"layouts","value":[],"choices":choices,"primary_count":6,
            "add_label":"Add","added_label":"Added","search_hint":"Find","blocked":null});
        for density in ["compact", "standard", "spacious"] {
            for (child, text_scale) in [(None, 1.0), (Some(20.0), 1.0), (None, 3.0)] {
                let mut overlay = toolkit::theme::Overlay::default();
                if let Some(height) = child {
                    overlay.style.insert(
                        "settings_child_height".into(),
                        design::StyleValueSource::Number(height),
                    );
                }
                let theme = toolkit::Theme::embedded()
                    .with_overlay(overlay)
                    .unwrap()
                    .with_ui(settings::model::CommonUi {
                        text_scale,
                        ..Default::default()
                    });
                let ctx = egui::Context::default();
                crate::appearance::install_theme(&ctx, &theme).unwrap();
                let look = Look::of(&theme, &json!({"appearance.density": density}));
                let height = |shown: bool| {
                    let (mut height, mut geometry) = (0.0, BTreeMap::new());
                    ctx.run_ui(egui::RawInput::default(), |ui| {
                        if !shown {
                            ui.set_clip_rect(Rect::NOTHING);
                        }
                        height = ui
                            .scope(|ui| {
                                append_list(ui, "p", &row, &look, &mut geometry, &mut Vec::new());
                            })
                            .response
                            .rect
                            .height();
                    })
                    .drop_without_applying_deltas();
                    assert_eq!(geometry.contains_key("p.row.layouts.choice.0"), shown);
                    height
                };
                assert_eq!(
                    height(true),
                    height(false),
                    "{density}, row {child:?}, text {text_scale}"
                );
            }
        }
    }

    /// A row opened by name (`page.open`, a search result) has the keyboard,
    /// whatever its control is, and gets it once for each opening.
    #[test]
    fn an_opened_row_has_the_keyboard_once() {
        let ctx = egui::Context::default();
        crate::appearance::install(&ctx);
        crate::icons::install(&ctx);
        let choices = json!([{"value":"a","label":"A"},{"value":"b","label":"B"}]);
        let mut value = json!({"query":"","query_epoch":0,"pages":[],"title":"Settings","sections":[
            {"title":"One","rows":[
                {"id":"toggle","title":"Toggle","kind":"toggle","value":true,"blocked":null},
                {"id":"slider","title":"Slider","kind":"slider","value":2,"min":0,"max":9,"blocked":null},
                {"id":"number","title":"Number","kind":"number","value":2,"min":0,"max":9,"blocked":null},
                {"id":"text","title":"Text","kind":"text","value":"x","blocked":null},
                {"id":"list","title":"List","kind":"choice","presentation":"dropdown","value":"a","choices":choices,"blocked":null},
                {"id":"link","title":"Link","kind":"link","blocked":null},
                {"id":"off","title":"Off","kind":"toggle","value":true,"blocked":"Not here"},
                {"id":"no-link","title":"No link","kind":"link","blocked":"Not here"}]},
            {"title":"Two","rows":[
                {"id":"radio","title":"","kind":"choice","presentation":"radio","value":"b","choices":choices,"blocked":null}]},
            {"title":"Three","rows":[
                {"id":"ordered","title":"","kind":"ordered","items":choices,"blocked":null}]}]});
        let frame = |value: &Value| {
            let mut geometry = BTreeMap::new();
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1040.0, 900.0))),
                    ..Default::default()
                },
                |ui| {
                    draw(ui, "browser", value, &mut geometry, &mut Vec::new());
                },
            )
            .drop_without_applying_deltas();
            let held = ctx.memory(|m| m.focused()).map(|id| {
                ctx.viewport(|v| v.prev_pass.widgets.get(id).copied())
                    .expect("the control with the keyboard is drawn")
                    .rect
            });
            (geometry, held)
        };
        let release = || {
            ctx.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            })
        };
        assert_eq!(frame(&value).1, None);
        let opened = [
            "toggle", "slider", "number", "text", "list", "link", "radio", "ordered",
        ];
        for (epoch, row) in opened.into_iter().enumerate() {
            value["query_epoch"] = json!(epoch + 1);
            value["focus_row"] = json!(row);
            frame(&value);
            let (geometry, held) = frame(&value);
            let held = held.unwrap_or_else(|| panic!("{row}: nothing has the keyboard"));
            let whole = geometry[&format!("browser.row.{row}")];
            assert!(whole.contains(held.center()), "{row}: {held} in {whole}");
        }
        // The same opening, still in the model: the keyboard may leave.
        release();
        frame(&value);
        assert_eq!(frame(&value).1, None);
        // The same row, opened again.
        value["query_epoch"] = json!(20);
        frame(&value);
        assert!(frame(&value).1.is_some());
        // A row that cannot be used takes nothing.
        for (epoch, row) in [(21, "off"), (22, "no-link")] {
            release();
            value["query_epoch"] = json!(epoch);
            value["focus_row"] = json!(row);
            frame(&value);
            assert_eq!(frame(&value).1, None, "{row}");
        }
        // The way back to the parent page is drawn before the rows, and a row
        // that is scrolled up lies under it.
        let row = |n: usize| json!({"id":format!("r{n}"),"title":"Row","kind":"toggle","value":true,"blocked":null});
        value["parent"] = json!("up");
        value["parent_title"] = json!("Up");
        value["scroll_content"] = json!(true);
        value["sections"] = json!([{"title":"Many","rows":(0..60).map(row).collect::<Vec<_>>()}]);
        value["query_epoch"] = json!(30);
        value["focus_row"] = json!("r59");
        for _ in 0..90 {
            frame(&value);
        }
        let (geometry, _) = frame(&value);
        let back = geometry["browser.back"].center();
        let under = (0..60)
            .find(|n| {
                geometry[&format!("browser.row.r{n}")]
                    .y_range()
                    .contains(back.y)
            })
            .expect("a row lies under the way back");
        value["query_epoch"] = json!(31);
        value["focus_row"] = json!(format!("r{under}"));
        for _ in 0..90 {
            frame(&value);
        }
        let (geometry, held) = frame(&value);
        let whole = geometry[&format!("browser.row.r{under}")];
        assert!(
            whole.contains(held.unwrap().center()),
            "{held:?} in {whole}"
        );
    }

    /// The search command gives the box the keyboard once: Tab leaves it, and
    /// the command brings it back.
    #[test]
    fn tab_leaves_the_search_box_after_the_search_command() {
        let ctx = egui::Context::default();
        crate::appearance::install(&ctx);
        crate::icons::install(&ctx);
        let mut value = json!({"query":"","search_focus":true,"search_serial":1,"sections":[],
            "pages":[{"id":"one","title":"One","parent":null}],"title":"Settings"});
        let frame = |value: &Value, tab: bool| {
            let mut geometry = BTreeMap::new();
            let events = [true, false].into_iter().filter(|_| tab);
            ctx.run_ui(
                egui::RawInput {
                    events: events
                        .map(|pressed| egui::Event::Key {
                            key: egui::Key::Tab,
                            physical_key: None,
                            pressed,
                            repeat: false,
                            modifiers: egui::Modifiers::NONE,
                        })
                        .collect(),
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1040.0, 680.0))),
                    ..Default::default()
                },
                |ui| {
                    draw(ui, "browser", value, &mut geometry, &mut Vec::new());
                },
            )
            .drop_without_applying_deltas();
            ctx.memory(|m| m.focused()).is_some_and(|id| {
                ctx.viewport(|v| v.prev_pass.widgets.get(id).copied())
                    .is_some_and(|w| w.rect.intersects(geometry["browser.search"]))
            })
        };
        frame(&value, false);
        assert!(
            frame(&value, false),
            "the command gives the box the keyboard"
        );
        frame(&value, true);
        assert!(!frame(&value, false), "Tab leaves the box");
        value["search_serial"] = json!(2);
        frame(&value, false);
        assert!(frame(&value, false), "the command, given again");
    }

    #[test]
    fn search_keeps_caret_through_delayed_and_partial_owner_acknowledgements() {
        let ctx = egui::Context::default();
        crate::appearance::install(&ctx);
        crate::icons::install(&ctx);
        let mut value =
            json!({"query":"","search_focus":true,"pages":[],"sections":[],"title":"Settings"});
        let frame = |value: &Value, input: Vec<egui::Event>| {
            let mut events = Vec::new();
            ctx.run_ui(
                egui::RawInput {
                    events: input,
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1040.0, 680.0))),
                    ..Default::default()
                },
                |ui| {
                    draw(ui, "browser", value, &mut BTreeMap::new(), &mut events);
                },
            )
            .drop_without_applying_deltas();
            events
        };
        frame(&value, vec![]);
        frame(&value, vec![egui::Event::Text("den".into())]);
        frame(&value, vec![]);
        let second = frame(&value, vec![egui::Event::Text("sity".into())]);
        assert!(
            second
                .iter()
                .any(|event| event.action == "query" && event.value == "density")
        );
        value["query"] = json!("den");
        frame(&value, vec![]);
        value["query"] = json!("density");
        frame(&value, vec![]);
        let third = frame(&value, vec![egui::Event::Text("!".into())]);
        assert!(
            third
                .iter()
                .any(|event| event.action == "query" && event.value == "density!")
        );
        value["query_epoch"] = json!(1);
        value["query"] = json!("");
        frame(&value, vec![]);
        let reset = frame(&value, vec![egui::Event::Text("new".into())]);
        assert!(
            reset
                .iter()
                .any(|event| event.action == "query" && event.value == "new")
        );
        value["query"] = json!("new");
        frame(&value, vec![]);
        for _ in 0..2 {
            frame(&value, vec![egui::Event::Text("x".into())]);
            let backspace = [true, false]
                .into_iter()
                .map(|pressed| egui::Event::Key {
                    key: egui::Key::Backspace,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                })
                .collect();
            frame(&value, backspace);
        }
        frame(&value, vec![egui::Event::Text("y".into())]);
        for accepted in ["newx", "new", "newx", "new", "newy"] {
            value["query"] = json!(accepted);
            frame(&value, vec![]);
        }
        let cycled = frame(&value, vec![egui::Event::Text("!".into())]);
        assert!(
            cycled
                .iter()
                .any(|event| event.action == "query" && event.value == "newy!")
        );
        value["query_epoch"] = json!(2.0);
        value["query"] = json!("");
        frame(&value, vec![]);
        frame(&value, vec![egui::Event::Text("pending".into())]);
        value["query_epoch"] = json!(3.0);
        frame(&value, vec![]);
        let fresh = frame(&value, vec![egui::Event::Text("fresh".into())]);
        assert!(
            fresh
                .iter()
                .any(|event| event.action == "query" && event.value == "fresh")
        );
    }
}
