// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use crate::state::{Dispatch, RedrawReason};
use smithay::desktop::{
    LayerSurface as SmithayLayerSurface, WindowSurfaceType, layer_map_for_output,
};
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::shell::wlr_layer::{Layer, LayerSurface, WlrLayerShellState};

pub fn shell_state(dispatch: &mut Dispatch) -> &mut WlrLayerShellState {
    &mut dispatch.layershell.wlr
}

pub fn new_layer_surface(
    space: &protocols::space::state::SpaceState,
    surface: LayerSurface,
    output: Option<WlOutput>,
    _layer: Layer,
    namespace: String,
    // The monitor the user is currently on — used when the client passes NULL
    // output (spec: compositor picks, conventionally the focused monitor). Falls
    // back to the first output only if no current output is resolvable.
    current_output: Option<Output>,
) {
    info!("new layer surface namespace={namespace:?}");

    let target_output: Option<Output> = output
        .as_ref()
        .and_then(Output::from_resource)
        .or(current_output)
        .or_else(|| space.state.outputs().next().cloned());

    let Some(output) = target_output else {
        warn!(
            "no output available for layer surface; closing, {:?}",
            output
        );
        return;
    };

    let desktop_layer = SmithayLayerSurface::new(surface.clone(), namespace);
    let mut layer_map = layer_map_for_output(&output);
    layer_map
        .map_layer(&desktop_layer)
        .unwrap_or_else(|e| abort!("failed to map layer surface: {e:?}"));
    drop(layer_map);
    protocols::fractional::state::emit_to_surfaces(
        output.current_scale().fractional_scale(),
        [surface.wl_surface()],
    );

    // `map_layer` runs smithay's `arrange()`, which computes this surface's geometry from
    // the client's anchor / requested size / margin / exclusive-zone and stores it (read
    // back via `LayerMap::layer_geometry`, used by the draw + hit paths). `arrange()`
    // deliberately does NOT send the INITIAL configure (the spec requires it in response to
    // the first commit), so we send it here — carrying the anchored size arrange just set
    // on the pending state. A dimension the client left 0 stays 0 (its choice / stretch).
    surface.send_configure();
}

#[derive(Clone, Copy, PartialEq)]
struct LayerLayout {
    mode: Option<smithay::output::Mode>,
    scale: f64,
    transform: smithay::utils::Transform,
}

pub fn output_scale_changed(output: &Output) {
    let mut layer_map = layer_map_for_output(output);
    // The scale goes first: a client that draws as soon as it is configured
    // must already know it.
    let scale = output.current_scale().fractional_scale();
    for layer in layer_map.layers() {
        protocols::fractional::state::emit_to_surfaces(scale, [layer.wl_surface()]);
    }
    layer_map.arrange();
}

/// Re-run smithay's layer arrangement for whichever output owns `surface`, if it is a
/// mapped layer surface. Called on potential changes so a client's LIVE anchor / size / margin /
/// exclusive-zone change repositions the surface and re-reserves exclusive space. Returns
/// whether a layer was re-arranged (so the caller can schedule a redraw).
pub fn arrange_on_commit(
    space: &protocols::space::state::SpaceState,
    surface: &WlSurface,
    reason: RedrawReason,
) -> bool {
    let mut arranged = false;
    for output in space.state.outputs() {
        let mut layer_map = layer_map_for_output(output);
        // `layer_for_surface` borrows the map immutably; `is_some()` drops that borrow
        // before we take the mutable `arrange()` borrow.
        if let Some(layer) = layer_map
            .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
            .cloned()
        {
            // Changing output state alone does not run LayerMap::arrange.
            // Only skip a video frame if the map still fits this output.
            let layout = LayerLayout {
                mode: output.current_mode(),
                scale: output.current_scale().fractional_scale(),
                transform: output.current_transform(),
            };
            let last = output
                .user_data()
                .get_or_insert(std::cell::Cell::<Option<LayerLayout>>::default);
            if reason == RedrawReason::Background
                && last.get() == Some(layout)
                && !layer.layer_surface().has_pending_changes()
            {
                continue;
            }
            layer_map.arrange();
            last.set(Some(layout));
            // A null-buffer unmap resets the layer role's initial handshake.
            // arrange() supplies geometry but deliberately leaves the initial
            // configure to the compositor, including on a remap commit.
            layer.layer_surface().send_pending_configure();
            arranged = true;
        }
    }
    arranged
}

pub fn layer_destroyed(space: &protocols::space::state::SpaceState, surface: LayerSurface) {
    for output in space.state.outputs() {
        let mut layer_map = layer_map_for_output(output);
        let to_unmap = layer_map
            .layers()
            .find(|l| l.layer_surface() == &surface)
            .cloned();
        if let Some(desktop_layer) = to_unmap {
            layer_map.unmap_layer(&desktop_layer);
        }
    }
}
