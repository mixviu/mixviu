// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Lucide icons: unmodified upstream SVGs (Lucide 1.54.0, ISC; NOTICE),
//! rendered through egui's SVG loader.
//!
//! **Stroke weight is a token.** Lucide draws every icon on a 24 px grid with
//! `stroke-width="2"`. [`stroke_width`] reads the design metric
//! `icon.stroke_width` and falls back to [`DEFAULT_STROKE`]; each icon's
//! stroke is normalised to the logical draw size when the image is built.
//! A lighter icon set is a design change, not an asset change.
//!
//! **Colour comes from the theme.** Upstream SVGs stroke in `currentColor`.
//! The loader has no current colour, so the stroke is rendered as a white
//! mask (`style.icon_mask`) and tinted at draw time with the widget's text colour.
//! The mask is a rendering device, not a UI colour: every visible colour is
//! the tint.

#[cfg(test)]
use crate::theme::Theme;
use egui::{Color32, Image, ImageSource, Vec2};
use std::borrow::Cow;

pub use icons::Icon;
pub use icons::REFERENCE_SIZE;
/// The stroke used when the design authors none: the shipped baseline, which
/// matches the `icon.stroke_width` token (1.5 on the 24-unit grid).
pub use theme::icons::{DEFAULT_STROKE, stroke_width};

fn stroke_key() -> egui::Id {
    egui::Id::unique("toolkit.icon-stroke")
}

/// Make `stroke` the width [`stroke_of`] returns on `ctx` (done by
/// [`crate::install`] from the theme).
pub fn install(ctx: &egui::Context, stroke: f32) {
    let style_key = egui::Id::unique("toolkit.icon-style");
    let style = (
        stroke.to_bits(),
        crate::chrome::Chrome::of(ctx).style.icon_mask.0,
    );
    let old = ctx.data(|d| d.get_temp::<(u32, [u8; 4])>(style_key));
    if old != Some(style) {
        forget_uris(ctx, "toolkit.icon-uris");
    }
    ctx.data_mut(|d| d.insert_temp(style_key, style));
    ctx.data_mut(|d| d.insert_temp(stroke_key(), stroke));
}

/// Track only icon URIs owned by this adapter, so style changes release all
/// loader levels without evicting application artwork.
pub fn track_uri(ctx: &egui::Context, owner: &'static str, uri: &str) {
    ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<std::collections::BTreeSet<String>>(egui::Id::unique(owner))
            .insert(uri.to_owned());
    });
}

pub fn forget_uris(ctx: &egui::Context, owner: &'static str) {
    let uris = ctx.data_mut(|d| {
        std::mem::take(
            d.get_temp_mut_or_default::<std::collections::BTreeSet<String>>(egui::Id::unique(
                owner,
            )),
        )
    });
    for uri in uris {
        ctx.forget_image(&uri);
    }
}

/// The icon stroke width installed on `ctx`, else [`DEFAULT_STROKE`]: the
/// toolkit's own widgets draw their icons with it.
pub fn stroke_of(ctx: &egui::Context) -> f32 {
    ctx.data(|d| d.get_temp(stroke_key()))
        .unwrap_or(DEFAULT_STROKE)
}

/// Procedural captions retain their authored baseline width, and follow the
/// same session stroke as SVG icons. They paint each frame without a cache.
pub fn caption_stroke(ctx: &egui::Context, baseline: f32) -> f32 {
    baseline * (stroke_of(ctx) / DEFAULT_STROKE)
}

/// `icon`'s SVG source with its stroke at `stroke` and coloured `style.icon_mask`.
pub fn source(icon: Icon, stroke: f32) -> String {
    icons::render(icon, stroke, icons::Paint::Mask)
}

/// `icon` as an egui image `size` points square, stroked at `stroke` and
/// tinted `colour`.
pub fn image(icon: Icon, stroke: f32, size: f32, colour: Color32) -> Image<'static> {
    let draw_size = icons::draw_size(size);
    let size = icons::logical_size(size);
    let mask = mask_string(crate::style::default_tokens().icon_mask);
    let uri = format!(
        "bytes://lucide/{}@{stroke}@{size}@{}.svg",
        icon.name(),
        mask.trim_start_matches('#')
    );
    let bytes = icons::render_sized(icon, stroke, size, icons::Paint::Mask).into_bytes();
    Image::new(ImageSource::Bytes {
        uri: Cow::Owned(uri),
        bytes: bytes.into(),
    })
    .fit_to_exact_size(Vec2::splat(draw_size))
    .tint(mask_tint(
        colour,
        crate::style::default_tokens().icon_mask.0,
    ))
}

/// The installed stroke and mask, resolved for the context being drawn.
pub fn image_of(ctx: &egui::Context, icon: Icon, size: f32, colour: Color32) -> Image<'static> {
    let draw_size = icons::draw_size(size);
    let size = icons::logical_size(size);
    let stroke = stroke_of(ctx);
    let mask = mask_string(crate::chrome::Chrome::of(ctx).style.icon_mask);
    let uri = format!(
        "bytes://lucide/{}@{stroke}@{size}@{}.svg",
        icon.name(),
        mask.trim_start_matches('#')
    );
    let bytes = icons::render_sized(icon, stroke, size, icons::Paint::Mask).into_bytes();
    track_uri(ctx, "toolkit.icon-uris", &uri);
    Image::new(ImageSource::Bytes {
        uri: Cow::Owned(uri),
        bytes: bytes.into(),
    })
    .fit_to_exact_size(Vec2::splat(draw_size))
    .tint(mask_tint(
        colour,
        crate::chrome::Chrome::of(ctx).style.icon_mask.0,
    ))
}

fn mask_tint(colour: Color32, mask: [u8; 4]) -> Color32 {
    let [r, g, b, a] = icons::tint(colour.to_array(), mask);
    Color32::from_rgba_premultiplied(r, g, b, a)
}

fn mask_string(mask: design::family::style::StyleColour) -> String {
    let [r, g, b, a] = mask.0;
    format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bad_sizes_load_and_animated_sizes_have_bounded_identities() {
        let ctx = egui::Context::default();
        egui_extras::install_image_loaders(&ctx);
        let mut themed = std::collections::BTreeSet::new();
        let mut explicit = std::collections::BTreeSet::new();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for size in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN, 0.0, -1.0] {
                let expected = icons::logical_size(size);
                for glyph in [
                    image(Icon::Bell, DEFAULT_STROKE, size, Color32::WHITE),
                    image_of(ui.ctx(), Icon::Bell, size, Color32::WHITE),
                ] {
                    assert!(glyph.load_for_size(ui.ctx(), Vec2::splat(expected)).is_ok());
                }
            }
            for step in 0..10_000 {
                let size = step as f32 / 100.0;
                explicit.insert(
                    image(Icon::Bell, DEFAULT_STROKE, size, Color32::WHITE)
                        .uri()
                        .unwrap()
                        .to_owned(),
                );
                themed.insert(
                    image_of(ui.ctx(), Icon::Bell, size, Color32::WHITE)
                        .uri()
                        .unwrap()
                        .to_owned(),
                );
            }
        });
        output.textures_delta.clear();
        assert_eq!(explicit.len(), 113);
        assert_eq!(themed.len(), 113);
    }

    #[test]
    fn logical_sizes_have_distinct_loader_identity_and_reuse_their_textures() {
        let ctx = egui::Context::default();
        egui_extras::install_image_loaders(&ctx);
        let mut identities = Vec::new();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for size in [16.0, 24.0, 16.0] {
                let glyph = image_of(ui.ctx(), Icon::Bell, size, Color32::WHITE);
                let explicit = image(Icon::Bell, DEFAULT_STROKE, size, Color32::WHITE);
                assert_eq!(glyph.uri(), explicit.uri());
                assert!(glyph.load_for_size(ui.ctx(), Vec2::splat(size)).is_ok());
                identities.push((
                    glyph.uri().unwrap().to_owned(),
                    ctx.tex_manager().read().num_allocated(),
                ));
            }
        });
        output.textures_delta.clear();
        assert_ne!(identities[0].0, identities[1].0);
        assert_eq!(identities[0].0, identities[2].0);
        assert_eq!(identities[1].1, identities[2].1);
    }

    #[test]
    fn mask_change_same_stroke_releases_old_uris_and_textures() {
        let ctx = egui::Context::default();
        egui_extras::install_image_loaders(&ctx);
        let mut chrome = crate::chrome::Chrome::for_theme(&Theme::embedded());
        let mut counts = Vec::new();
        for step in 0..4 {
            std::sync::Arc::make_mut(&mut chrome.style).icon_mask.0 = [255, 255, 255, 255 - step];
            crate::chrome::install(&ctx, &chrome);
            install(&ctx, DEFAULT_STROKE);
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let image = image_of(ui.ctx(), Icon::Bell, 20.0, Color32::WHITE);
                assert!(image.load_for_size(ui.ctx(), Vec2::splat(20.0)).is_ok());
            });
            output.textures_delta.clear();
            counts.push(ctx.tex_manager().read().num_allocated());
            assert_eq!(
                ctx.data(
                    |d| d.get_temp::<std::collections::BTreeSet<String>>(egui::Id::unique(
                        "toolkit.icon-uris"
                    ))
                )
                .unwrap()
                .len(),
                1
            );
        }
        assert!(counts.iter().all(|count| *count == counts[0]), "{counts:?}");
    }

    #[test]
    fn every_icon_is_an_unmodified_lucide_stroke_svg() {
        for icon in Icon::ALL {
            let svg = icon.svg();
            assert!(svg.contains("viewBox=\"0 0 24 24\""), "{}", icon.name());
            assert!(svg.contains("stroke=\"currentColor\""), "{}", icon.name());
            assert!(svg.contains("stroke-width=\"2\""), "{}", icon.name());
        }
    }

    #[test]
    fn stroke_and_colour_are_rewritten() {
        let svg = source(Icon::Play, 1.25);
        assert!(svg.contains("stroke-width=\"1.25\""));
        assert!(svg.contains("stroke=\"#ffffffff\""));
        assert!(!svg.contains("currentColor"));
        let image = image(Icon::Play, 1.25, 16.0, Color32::WHITE);
        let uri = image.uri().unwrap();
        assert!(uri.ends_with("@ffffffff.svg"));
        assert!(
            !uri.contains('#'),
            "a URI fragment hides the SVG extension from the loader"
        );
    }

    #[test]
    fn the_shipped_design_uses_lucide_default_stroke() {
        // The approved baseline: the shipped token is 1.5 on the 24-unit grid.
        assert_eq!(stroke_width(&Theme::embedded()), DEFAULT_STROKE);
    }
}
