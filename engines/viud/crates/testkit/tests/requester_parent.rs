// SPDX-License-Identifier: MIT OR Apache-2.0
//! Exercise the chooser's native surface hook on two Wayland clients.
use std::{
    ptr::NonNull,
    sync::Arc,
    time::{Duration, Instant},
};

use comp_model::request::WindowOp;
use dispatcher::wire::trait_::wire_trait::WireTrait;
use egui::{Context, Id, ViewportId};
use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawDisplayHandle,
    RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle, WindowHandle,
};
use testkit::Harness;
use wayland_client::{Connection, Proxy, protocol::wl_surface::WlSurface};
use world::state::Loop;
use world::window::interface::record::window::LoopWindow;
use world::window::lifecycle::event::WindowLifecycleEvent;

// The harness owns these surfaces. Give the toolkit the same borrowed
// handles it gets from winit's native viewport.
struct Native {
    conn: Connection,
    surface: WlSurface,
}

impl HasDisplayHandle for Native {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        let ptr = NonNull::new(self.conn.backend().display_ptr().cast()).unwrap();
        let raw = WaylandDisplayHandle::new(ptr).into();
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }
}

impl HasWindowHandle for Native {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let ptr = NonNull::new(self.surface.id().as_ptr().cast()).unwrap();
        let raw = WaylandWindowHandle::new(ptr).into();
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

type Hook = Arc<
    dyn Fn(&Context, ViewportId, RawWindowHandle, RawDisplayHandle) -> Option<Box<dyn Send + Sync>>
        + Send
        + Sync,
>;

fn while_pumping<T: Send + 'static>(h: &mut Harness, f: impl FnOnce() -> T + Send + 'static) -> T {
    let thread = std::thread::spawn(f);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !thread.is_finished() {
        assert!(
            Instant::now() < deadline,
            "foreign queue round trip timed out"
        );
        h.pump_server();
        std::thread::sleep(Duration::from_millis(1));
    }
    thread.join().unwrap()
}

#[test]
fn foreign_requester_orders_with_its_parent_and_survives_either_close() {
    for close_parent_first in [true, false] {
        let mut h = Harness::new();
        let (parent, parent_xdg, parent_top) = h.mapped_toplevel(128, 96);
        let parent_handle = h.handle_of(&parent);
        let parent_id = h.comp().registry.id_for_handle(&parent_handle).unwrap();
        let record = h.comp().registry.get(parent_id).unwrap();
        let parent_uuid = record.uuid().unwrap();
        let generation = record.generation();
        let (peer, _, _) = h.mapped_toplevel(80, 60);
        let peer_uuid = h.record(&h.handle_of(&peer)).unwrap().uuid().unwrap();
        let native = Arc::new(Native {
            conn: h.client.connection(),
            surface: parent.clone(),
        });
        let export =
            while_pumping(&mut h, move || toolkit::window_parent::Export::new(native)).unwrap();

        let client = h.add_client();
        let child = h.extra_clients[client].create_surface();
        let (child_xdg, child_top) = h.extra_clients[client].toplevel(&child);
        let (ctx, native) = requester(&mut h, client, &child);
        let import = bind(&ctx, &native, export.handle());
        h.extra_clients[client].commit(&child);
        h.roundtrip_client(client);
        h.extra_clients[client].attach(&child, 64, 48);
        h.roundtrip_client(client);
        h.tick_frame();
        let child_handle = h.handle_of_client(client, &child);
        let child_id = h.comp().registry.id_for_handle(&child_handle).unwrap();
        let record = h.comp().registry.get(child_id).unwrap();
        assert!(record.mapped());
        assert_eq!(record.transient_for(), Some(&parent_handle));
        let child_uuid = record.uuid().unwrap();

        let mut lp = h.policy_loop();
        std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
        let space = &mut lp.inner.host_space_mut().state;
        let window = |uuid| {
            space
                .elements()
                .find(|w| w.uuid() == Some(uuid))
                .unwrap()
                .clone()
        };
        let (parent_window, child_window) = (window(parent_uuid), window(child_uuid));
        space.map_element(parent_window.clone(), (200, 160), false);
        lp.inner
            .window_lifecycle_mut()
            .incoming
            .push(WindowLifecycleEvent::InitialMap(child_window.clone()));
        frames::hook::window::interface::drain_lifecycle(&mut lp);
        let space = &lp.inner.host_space().state;
        let parent_bounds = space.element_geometry(&parent_window).unwrap();
        let child_bounds = space.element_geometry(&child_window).unwrap();
        assert_eq!(
            parent_bounds.loc + parent_bounds.loc + parent_bounds.size,
            child_bounds.loc + child_bounds.loc + child_bounds.size,
        );
        for uuid in [parent_uuid, child_uuid, peer_uuid] {
            lp.inner.raise_drawable(uuid);
        }
        world::comp::visibility::sync_tiers(&mut lp);
        assert_eq!(
            lp.inner.drawable_order(),
            vec![peer_uuid, child_uuid, parent_uuid]
        );
        for op in [
            WindowOp::Raise {
                id: parent_id.0,
                generation,
            },
            WindowOp::Focus {
                id: parent_id.0,
                generation,
                raise: true,
            },
        ] {
            lp.inner.raise_drawable(peer_uuid);
            let reply = policy_host::control::window(&mut lp, &op)
                .unwrap()
                .wire_json();
            frames::hook::window::interface::drain_lifecycle(&mut lp);
            assert_eq!(
                lp.inner.drawable_order(),
                vec![child_uuid, parent_uuid, peer_uuid]
            );
            if matches!(op, WindowOp::Focus { .. }) {
                assert_eq!(reply["focused"], true);
            }
        }
        std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);

        if close_parent_first {
            drop(export);
            parent_top.destroy();
            parent_xdg.destroy();
            parent.destroy();
            h.roundtrip();
            h.roundtrip_client(client);
            service_close(&mut h, &mut lp);
            assert!(h.comp().registry.id_for_handle(&parent_handle).is_none());
            let child = h.comp().registry.get(child_id).unwrap();
            assert!(child.mapped());
            assert!(child.transient_for().is_none());
            assert_eq!(lp.inner.drawable_order(), vec![peer_uuid, child_uuid]);
            drop(import);
        } else {
            drop(import);
            child_top.destroy();
            child_xdg.destroy();
            child.destroy();
            h.roundtrip_client(client);
            service_close(&mut h, &mut lp);
            assert!(h.comp().registry.id_for_handle(&child_handle).is_none());
            assert!(h.comp().registry.get(parent_id).unwrap().mapped());
            assert_eq!(lp.inner.drawable_order(), vec![parent_uuid, peer_uuid]);
        }
    }
}

fn service_close(h: &mut Harness, lp: &mut Loop) {
    let host = &mut h.wire.inner;
    std::mem::swap(&mut lp.inner.comp, &mut host.comp);
    lp.inner
        .window_lifecycle_mut()
        .incoming
        .append(&mut host.lifecycle[host.active_world]);
    lp.inner.host_space_mut().state.refresh();
    frames::hook::window::interface::drain_lifecycle(lp);
    world::comp::visibility::sync_tiers(lp);
    std::mem::swap(&mut lp.inner.comp, &mut host.comp);
}

fn requester(h: &mut Harness, client: usize, surface: &WlSurface) -> (Context, Arc<Native>) {
    let ctx = Context::default();
    let native = Arc::new(Native {
        conn: h.extra_clients[client].connection(),
        surface: surface.clone(),
    });
    toolkit::decorations::initialise_window(&ctx, Some(native.clone()));
    let display_owner = native.clone();
    let context = ctx.clone();
    while_pumping(h, move || {
        toolkit::window_parent::install_importer(&context, display_owner)
    });
    (ctx, native)
}

fn bind(ctx: &Context, native: &Native, parent: &str) -> Option<Box<dyn Send + Sync>> {
    let id = ViewportId::ROOT;
    toolkit::window_parent::set_parent(ctx, id, parent);
    let hook = ctx
        .data(|data| data.get_temp::<Hook>(Id::unique("toolkit.native-corner-owner")))
        .unwrap();
    hook(
        ctx,
        id,
        native.window_handle().unwrap().as_raw(),
        native.display_handle().unwrap().as_raw(),
    )
}

#[test]
fn requester_still_maps_when_parent_is_unusable() {
    for (parent, missing_protocol) in [
        ("", false),
        ("wayland:", false),
        ("wayland:bad handle", false),
        ("x11:42", false),
        ("wayland:unknown", false),
        ("wayland:unused", true),
    ] {
        let mut h = Harness::new();
        if missing_protocol {
            let global = h
                .wire
                .state
                .xdg_foreign_state
                .xdg_foreign_state
                .importer_global();
            h.wire
                .state
                .output
                .display_handle
                .remove_global::<dispatcher::state::Dispatch>(global);
        }
        let client = h.add_client();
        let surface = h.extra_clients[client].create_surface();
        let (_xdg, _top) = h.extra_clients[client].toplevel(&surface);
        let (ctx, native) = requester(&mut h, client, &surface);
        let _guards = bind(&ctx, &native, parent);
        h.extra_clients[client].commit(&surface);
        h.roundtrip_client(client);
        h.extra_clients[client].attach(&surface, 64, 48);
        h.roundtrip_client(client);
        h.tick_frame();
        let handle = h.handle_of_client(client, &surface);
        let record = h.record(&handle).unwrap();
        assert!(record.mapped());
        assert!(record.transient_for().is_none());
    }
}
