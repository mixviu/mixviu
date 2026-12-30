// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The window-only element builder for Bus captures and recordings: one window
//! drawn without the compositor's own chrome.

use smithay::backend::renderer::element::AsRenderElements;
use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::{ImportAll, ImportMem, Renderer, Texture};
use smithay::desktop::Window;
use smithay::utils::{Physical, Point, Rectangle, Scale};

/// Bus takes reuse the recorder's native window-only element builder. No
/// server decoration, shadow, backdrop or overlay enters this picture.
pub fn bus_window_elements<R>(
    renderer: &mut R,
    window: &Window,
    scale: f64,
) -> Result<world::window::draw::frame::scene::WindowCapture<R>, String>
where
    R: Renderer + ImportAll + ImportMem + dispatcher::frame::SceneDispatch,
    R::TextureId: Texture + Clone + 'static,
{
    use world::window::draw::element::{
        ClampOpaque, Element, ElementWindowSurface, RawElement, Untransformed,
    };
    if !scale.is_finite() || scale <= 0.0 {
        return Err("invalid window capture scale".into());
    }
    let bounds: Rectangle<i32, Physical> =
        window.bbox_with_popups().to_physical_precise_round(scale);
    let size = bounds.size;
    if size.w <= 0 || size.h <= 0 {
        return Err("window target has no content".into());
    }
    let windows = [(window.clone(), Point::from((-bounds.loc.x, -bounds.loc.y)))];
    let built = build_window_elements(renderer, &windows, Scale::from(scale));
    let elements = built
        .into_iter()
        .flatten()
        .map(|inner| {
            Element::Plain(Untransformed::Plain(RawElement::Window(ClampOpaque {
                inner: ElementWindowSurface {
                    inner,
                    zoom: scale,
                    bundle_owned: false,
                },
                screen: size,
                bundle_owned: false,
            })))
        })
        .collect();
    Ok((elements, size))
}

/// Build the per-window render elements(each call needs `&mut renderer`; the
/// elements hold buffer handles, not a renderer borrow, so they outlive this).
fn build_window_elements<R>(
    renderer: &mut R,
    windows: &[(Window, Point<i32, Physical>)],
    scale_s: Scale<f64>,
) -> Vec<Vec<WaylandSurfaceRenderElement<R>>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Texture + Clone + 'static,
{
    let mut built = Vec::with_capacity(windows.len());
    for (w, loc) in windows {
        built.push(w.render_elements(renderer, *loc, scale_s, 1.0));
    }
    built
}
