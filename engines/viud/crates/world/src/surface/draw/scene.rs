// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use crate::state::CoordinateTrait;
use crate::state::Loop;
use dispatcher::state::RedrawReason;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::utils::{Physical, Point, Size};
use ui_surface::{UiRenderElement, UiSpace};

/// Returns `(world, screen)` UI render-element vecs:
/// - `world`  — `UiSpace::World`, SCENE layer (drawn below windows);
/// - `screen` — `UiSpace::Screen`, SCENE layer (drawn above windows).
pub fn scene(
    _loop: &mut Loop,
    renderer: &mut GlesRenderer,
    size: Size<i32, Physical>,
) -> (Vec<UiRenderElement>, Vec<UiRenderElement>) {
    // Right now explicit. Later on render scene when it accepts Gles only.
    // let (ui_elements) = scene_gles::scene_gles(state, gles_renderer);

    let (mut ui_elements, mut ui_elements_screen): (Vec<UiRenderElement>, Vec<UiRenderElement>) =
        (vec![], vec![]);

    let scale = _loop.size_ctx_all().scale;
    // Hoist the camera + GPU reads before the surface-registry borrow: surface_mut()
    // borrows the whole Orchestrator, so other inner fields must be read first.
    let camera_transform = _loop.inner.camera().transform.clone();
    let gpu = _loop.inner.environment.gpu.clone();
    let mut wants_frame = false;
    if let Some(ref mut registry) = _loop.inner.surface_mut().registry {
        let transform = ui_surface::Transform {
            zoom: camera_transform.zoom,
            position: Point::new(
                camera_transform.position.x * scale,
                camera_transform.position.y * scale,
            ),
        };

        // Requires gles renderer on every frame. Temporary. should store it instead.
        let res = registry
            .render_all(
                gpu.as_str(),
                renderer,
                transform,
                size.to_f64(),
                crate::scene::layer::base::Layer::SCENE.bits(),
            )
            .unwrap_or_default();

        for item in res {
            match item.space {
                UiSpace::World => {
                    ui_elements.push(item);
                }
                UiSpace::Screen => {
                    ui_elements_screen.push(item);
                }
            }
        }

        // Any instance still dirty or mid-animation wants another frame.
        wants_frame = registry.wants_frame();
    }

    // Keep the vblank cycle alive while UI is animating, so time-based
    // animations advance frame-to-frame (mirrors the parallax background's
    // self-scheduling). Done after the registry borrow is released.
    if wants_frame {
        _loop.schedule_redraw_post_vblank(RedrawReason::Ui);
    }

    (ui_elements, ui_elements_screen)
}
