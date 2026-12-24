// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use wayland_client::{Connection, Dispatch, QueueHandle};

use super::{GlobalData, LayerProgram, State};

#[allow(dead_code, non_camel_case_types, unused_imports, clippy::all)]
mod protocol {
    use wayland_client;
    use wayland_client::protocol::*;
    mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!(
            "../../engines/viud/crates/dispatcher/protocols/mixviu-surface-visibility-v1.xml"
        );
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!(
        "../../engines/viud/crates/dispatcher/protocols/mixviu-surface-visibility-v1.xml"
    );
}

pub(super) use protocol::mixviu_surface_visibility_manager_v1::MixviuSurfaceVisibilityManagerV1 as Manager;
use protocol::mixviu_surface_visibility_v1::Event;
pub(super) use protocol::mixviu_surface_visibility_v1::MixviuSurfaceVisibilityV1 as Watcher;

pub(super) fn inferred(
    program: &mut impl LayerProgram,
    ctx: &egui::Context,
    authoritative: bool,
    visible: bool,
) {
    if !authoritative {
        program.visibility(ctx, visible);
    }
}

fn apply(program: &mut impl LayerProgram, ctx: &egui::Context, event: Event) {
    let Event::Visibility { visible, .. } = event;
    program.visibility(ctx, visible != 0);
}

impl<P: LayerProgram + 'static> Dispatch<Manager, GlobalData> for State<P> {
    fn event(
        _: &mut Self,
        _: &Manager,
        _: <Manager as wayland_client::Proxy>::Event,
        _: &GlobalData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl<P: LayerProgram + 'static> Dispatch<Watcher, u64> for State<P> {
    fn event(
        state: &mut Self,
        watcher: &Watcher,
        event: Event,
        id: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(surface) = state.surface_mut(*id)
            && surface.visibility.as_ref() == Some(watcher)
        {
            let ctx = surface.ctx.clone();
            apply(&mut state.program, &ctx, event);
        }
    }
}

#[cfg(test)]
mod tests;
