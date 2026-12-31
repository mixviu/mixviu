// SPDX-License-Identifier: MIT OR Apache-2.0
//! Scene pictures. The host supplies the admitted source and owns its texture.
use crate::{flex::number, icons::logical_size, templates::text};
use egui::{Color32, Image, Painter, Rect, TextureId, Vec2, pos2, vec2};
use scene::Node;

/// Inline icons can take their width from the height. A flex box instead
/// defaults each unspecified axis independently to the design icon size.
pub fn extent(node: &Node, square: Option<f32>) -> Vec2 {
    let w = number(node, "w");
    let h = number(node, "h");
    if let Some(side) = square {
        return vec2(w.unwrap_or(side), h.unwrap_or(side));
    }
    let bounded = |v: f32| v.clamp(0., 1e6);
    let source = text(node, "src");
    let raster = source.starts_with("raster:");
    let icon = source.starts_with("icon:");
    let width = w.unwrap_or_else(|| {
        if raster {
            320.
        } else if icon {
            h.unwrap_or(24.)
        } else {
            200.
        }
    });
    vec2(
        bounded(width),
        bounded(h.unwrap_or(if raster { 180. } else { width })),
    )
}

/// Invalid layout geometry must never turn into an unbounded SVG request.
pub fn placement(rect: Rect) -> Rect {
    if rect.is_finite() {
        return rect;
    }
    let finite = |v: f32| if v.is_finite() { v } else { 0. };
    Rect::from_min_size(
        pos2(finite(rect.min.x), finite(rect.min.y)),
        Vec2::splat(crate::icons::REFERENCE_SIZE),
    )
}

/// Only catalogue strokes use half-point buckets. Keep the actual draw
/// rectangle intact, even when an animation reuses the same texture.
pub fn svg_size(size: Vec2, ppp: f32, catalogue: bool) -> (u32, u32, f32) {
    let axis = |v| if catalogue { logical_size(v) } else { v };
    let (w, h) = (axis(size.x), axis(size.y));
    let pixels = |v: f32| (v * ppp).ceil().max(1.) as u32;
    (pixels(w), pixels(h), logical_size(w.min(h)))
}

/// Untinted artwork must retain its original colours.
fn tint(ink: Option<Color32>) -> Color32 {
    ink.unwrap_or(Color32::WHITE)
}

pub fn image(source: Image<'_>, size: Vec2, ink: Option<Color32>) -> Image<'_> {
    source.fit_to_exact_size(size).tint(tint(ink))
}

/// Paint the complete texture at the exact fractional placement. Passing
/// this through Image::paint_at snaps the UV mapping at non-integer scales.
pub fn paint_at(painter: &Painter, rect: Rect, texture: TextureId, ink: Option<Color32>) {
    let uv = Rect::from_min_max(pos2(0., 0.), pos2(1., 1.));
    painter.image(texture, rect, uv, tint(ink));
}
