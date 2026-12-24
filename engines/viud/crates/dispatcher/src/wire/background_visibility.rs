// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

#[allow(dead_code, non_camel_case_types, unused_imports, clippy::all)]
mod protocol {
    use smithay::reexports::wayland_server;
    use wayland_server::protocol::*;
    mod __interfaces {
        use smithay::reexports::wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/mixviu-surface-visibility-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/mixviu-surface-visibility-v1.xml");
}

use std::sync::Mutex;

use comp_model::snapshot::{LayerVisibility, LayerVisibilityReason};
use protocol::mixviu_surface_visibility_manager_v1::{
    self as manager, MixviuSurfaceVisibilityManagerV1,
};
use protocol::mixviu_surface_visibility_v1::{self as watch, MixviuSurfaceVisibilityV1};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
};
use smithay::wayland::compositor::with_states;

type Server = crate::state::Dispatch;

#[derive(Default)]
struct Slot {
    visibility: Option<LayerVisibility>,
    watchers: Vec<Weak<MixviuSurfaceVisibilityV1>>,
}

pub fn create_global(display: &DisplayHandle) {
    display.create_global::<Server, MixviuSurfaceVisibilityManagerV1, ()>(1, ());
}

pub fn get(surface: &WlSurface) -> Option<LayerVisibility> {
    with_states(surface, |states| {
        states
            .data_map
            .get::<Mutex<Slot>>()?
            .lock()
            .unwrap()
            .visibility
    })
}

/// Report all state changes to the snapshot and only boolean edges to clients.
pub fn set(surface: &WlSurface, visibility: LayerVisibility) -> bool {
    with_states(surface, |states| {
        states
            .data_map
            .insert_if_missing_threadsafe(Mutex::<Slot>::default);
        let mut slot = states
            .data_map
            .get::<Mutex<Slot>>()
            .unwrap()
            .lock()
            .unwrap();
        let previous = slot.visibility.replace(visibility);
        if previous.unwrap_or_else(unmapped).visible != visibility.visible {
            slot.watchers.retain(|watcher| {
                let Ok(watcher) = watcher.upgrade() else {
                    return false;
                };
                send(&watcher, visibility);
                true
            });
        }
        previous != Some(visibility)
    })
}

fn unmapped() -> LayerVisibility {
    LayerVisibility::new(LayerVisibilityReason::Unmapped)
}

fn send(watcher: &MixviuSurfaceVisibilityV1, state: LayerVisibility) {
    let reason = match state.reason {
        LayerVisibilityReason::Exposed => watch::Reason::Exposed,
        LayerVisibilityReason::Covered => watch::Reason::Covered,
        LayerVisibilityReason::OutputOff => watch::Reason::OutputOff,
        LayerVisibilityReason::Blanked => watch::Reason::Blanked,
        LayerVisibilityReason::Parked => watch::Reason::Parked,
        LayerVisibilityReason::Locked => watch::Reason::Locked,
        LayerVisibilityReason::Unmapped => watch::Reason::Unmapped,
        LayerVisibilityReason::Concealed => watch::Reason::Concealed,
    };
    watcher.visibility(u32::from(state.visible), reason);
}

impl GlobalDispatch<MixviuSurfaceVisibilityManagerV1, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        id: New<MixviuSurfaceVisibilityManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(id, ());
    }
}

impl Dispatch<MixviuSurfaceVisibilityManagerV1, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &MixviuSurfaceVisibilityManagerV1,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::GetVisibility { id, surface } = request {
            let watcher = init.init(id, surface.downgrade());
            with_states(&surface, |states| {
                states
                    .data_map
                    .insert_if_missing_threadsafe(Mutex::<Slot>::default);
                let mut slot = states
                    .data_map
                    .get::<Mutex<Slot>>()
                    .unwrap()
                    .lock()
                    .unwrap();
                send(&watcher, slot.visibility.unwrap_or_else(unmapped));
                slot.watchers.push(watcher.downgrade());
            });
        }
    }
}

impl Dispatch<MixviuSurfaceVisibilityV1, Weak<WlSurface>> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &MixviuSurfaceVisibilityV1,
        _: watch::Request,
        _: &Weak<WlSurface>,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(
        _: &mut Self,
        _: smithay::reexports::wayland_server::backend::ClientId,
        watcher: &MixviuSurfaceVisibilityV1,
        surface: &Weak<WlSurface>,
    ) {
        if let Ok(surface) = surface.upgrade() {
            with_states(&surface, |states| {
                if let Some(slot) = states.data_map.get::<Mutex<Slot>>() {
                    slot.lock()
                        .unwrap()
                        .watchers
                        .retain(|entry| entry.id() != watcher.id());
                }
            });
        }
    }
}
