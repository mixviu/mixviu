// SPDX-License-Identifier: MIT OR Apache-2.0
//! Placement requests use the observation outbox; the scene owns the menu.
use crate::state::Loop;
use dispatcher::wire::trait_::wire_trait::WireTrait;
use serde_json::{Value, json};
use surfaces::SurfaceId;

pub fn request(lp: &Loop, id: SurfaceId) -> Option<Value> {
    let comp = &lp.inner.comp;
    let record = comp.registry.resolve_window_target(id.0, None).ok()?;
    let window = super::window_for_handle(comp, lp.inner.all_world_spaces(), record.handle())?;
    request_for(lp, id, &window, None)
}

pub fn request_for(
    lp: &Loop,
    id: SurfaceId,
    window: &smithay::desktop::Window,
    location: Option<(i32, i32)>,
) -> Option<Value> {
    if super::session_lock::active(lp) {
        return None;
    }
    let comp = &lp.inner.comp;
    let record = comp.registry.get(id)?;
    let space = &super::live_window_space(comp, lp.inner.all_world_spaces(), window)?.state;
    let loc = space.element_location(window)?;
    let client_anchor = location.and_then(|(x, y)| {
        let surface = protocols::window::ident::surface(window)?;
        let map = crate::camera::transform::translate::map::surface_map(space, &surface)?;
        Some(map.to_world((f64::from(x), f64::from(y)).into()))
    });
    let output = client_anchor
        .and_then(|point| {
            space.outputs().find(|output| {
                space.output_geometry(output).is_some_and(|g| g.to_f64().contains(point))
            }).cloned()
        })
        .or_else(|| super::fullscreen::output_in_space(space, window, None))?;
    let origin = space.output_geometry(&output)?.loc;
    let ext = decor::window::extents(window).unwrap_or_default();
    let size = crate::camera::transform::translate::slot::expected_size(window)
        .unwrap_or_else(|| window.geometry().size);
    let icon = decor::window::decorated(window)
        .then(|| decor::window::layout(window, decor::layout::vec2(size.w as f32, size.h as f32)))
        .flatten()
        .and_then(|layout| layout.app_icon);
    let (x, y) = icon.map_or((loc.x as f32, loc.y as f32), |rect| {
        (
            loc.x as f32 - ext.left + rect.x,
            loc.y as f32 - ext.top + rect.y + rect.h,
        )
    });
    let (x, y) = client_anchor.map_or((f64::from(x), f64::from(y)), |p| (p.x, p.y));
    let output_key = comp_model::snapshot::output_key(&output.name());
    let payload = json!({"id":id.0,"generation":record.generation(),"keep_above":record.keep_above(),
        "all_workspaces":record.all_workspaces(),
        "maximized":comp.placement(id).maximized(),
        "workspaces":comp.workspaces.names_list(),
        "current_workspace":comp.workspaces.current_for(Some(&output_key)),
        "anchor":{"x":x-f64::from(origin.x),"y":y-f64::from(origin.y),
            "output":output_key}});
    comp.queue_placement_menu(payload.clone());
    Some(payload)
}
