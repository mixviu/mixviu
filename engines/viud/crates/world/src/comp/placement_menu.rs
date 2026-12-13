// SPDX-License-Identifier: MIT OR Apache-2.0
//! Placement requests use the observation outbox; the scene owns the menu.
use crate::state::Loop;
use dispatcher::wire::trait_::wire_trait::WireTrait;
use serde_json::{Value, json};
use surfaces::SurfaceId;

pub fn request(lp: &Loop, id: SurfaceId) -> Option<Value> {
    if super::session_lock::active(lp) {
        return None;
    }
    let comp = &lp.inner.comp;
    let record = comp.registry.resolve_window_target(id.0, None).ok()?;
    let window = super::window_for_handle(comp, lp.inner.all_world_spaces(), record.handle())?;
    let space = &super::live_window_space(comp, lp.inner.all_world_spaces(), &window)?.state;
    let loc = space.element_location(&window)?;
    let output = super::fullscreen::output_in_space(space, &window, None)?;
    let ext = decor::window::extents(&window).unwrap_or_default();
    let size = crate::camera::transform::translate::slot::expected_size(&window)
        .unwrap_or_else(|| window.geometry().size);
    let icon = decor::window::decorated(&window)
        .then(|| decor::window::layout(&window, decor::layout::vec2(size.w as f32, size.h as f32)))
        .flatten()
        .and_then(|layout| layout.app_icon);
    let (x, y) = icon.map_or((loc.x as f32, loc.y as f32), |rect| {
        (
            loc.x as f32 - ext.left + rect.x,
            loc.y as f32 - ext.top + rect.y + rect.h,
        )
    });
    let payload = json!({"id":id.0,"keep_above":record.keep_above(),
        "all_workspaces":record.all_workspaces(),
        "anchor":{"x":x,"y":y,
            "output":comp_model::snapshot::output_key(&output.name())}});
    comp.queue_placement_menu(payload.clone());
    Some(payload)
}
