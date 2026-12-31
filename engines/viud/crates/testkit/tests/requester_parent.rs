// SPDX-License-Identifier: MIT OR Apache-2.0
//! Exercise the chooser's native surface hook on two Wayland clients.
use std::{ptr::NonNull, sync::Arc};

use comp_model::request::WindowOp;
use egui::{Context, Id, ViewportId};
use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawDisplayHandle,
    RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle, WindowHandle,
};
use testkit::Harness;
use wayland_client::{Connection, Proxy, protocol::wl_surface::WlSurface};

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

fn while_pumping<T: Send + 'static>(
    h: &mut Harness,
    f: impl FnOnce() -> T + Send + 'static,
) -> T {
    let thread = std::thread::spawn(f);
    assert!(h.pump_until(|_| thread.is_finished()));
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
        let native = Arc::new(Native { conn: h.client.connection(), surface: parent.clone() });
        let export = while_pumping(&mut h, move || toolkit::window_parent::Export::new(native)).unwrap();

        let client = h.add_client();
        let child = h.extra_clients[client].create_surface();
        let (child_xdg, child_top) = h.extra_clients[client].toplevel(&child);
        let (ctx, native) = requester(&mut h, client, &child);
        let (_request, import) = bind(&ctx, &native, export.handle());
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
        for uuid in [parent_uuid, child_uuid] {
            lp.inner.raise_drawable(uuid);
        }
        world::comp::visibility::sync_tiers(&mut lp);
        let order = |lp: &world::state::Loop| lp.inner.drawable_order();
        assert_eq!(order(&lp), vec![child_uuid, parent_uuid]);
        for op in [
            WindowOp::Raise { id: parent_id.0, generation },
            WindowOp::Focus { id: parent_id.0, generation, raise: true },
        ] {
            policy_host::control::window(&mut lp, &op).unwrap();
            assert_eq!(order(&lp), vec![child_uuid, parent_uuid]);
        }
        std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
        drop(lp);

        if close_parent_first {
            drop(export);
            parent_top.destroy();
            parent_xdg.destroy();
            parent.destroy();
            h.roundtrip();
            h.roundtrip_client(client);
            h.tick_frame();
            assert!(h.comp().registry.id_for_handle(&parent_handle).is_none());
            let child = h.comp().registry.get(child_id).unwrap();
            assert!(child.mapped());
            assert!(child.transient_for().is_none());
            drop(import);
        } else {
            drop(import);
            child_top.destroy();
            child_xdg.destroy();
            child.destroy();
            h.roundtrip_client(client);
            h.tick_frame();
            assert!(h.comp().registry.id_for_handle(&child_handle).is_none());
            assert!(h.comp().registry.get(parent_id).unwrap().mapped());
        }
    }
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
    while_pumping(h, move || toolkit::window_parent::install_importer(&context, display_owner));
    (ctx, native)
}

fn bind(ctx: &Context, native: &Native, parent: &str) -> (Option<toolkit::window_parent::ParentRequest>, Option<Box<dyn Send + Sync>>) {
    let id = ViewportId::ROOT;
    let request = toolkit::window_parent::ParentRequest::new(ctx, id, parent);
    let hook = ctx.data(|data| data.get_temp::<Hook>(Id::unique("toolkit.native-corner-owner"))).unwrap();
    let guard = hook(ctx, id, native.window_handle().unwrap().as_raw(), native.display_handle().unwrap().as_raw());
    (request, guard)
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
            let global = h.wire.state.xdg_foreign_state.xdg_foreign_state.importer_global();
            h.display.handle().remove_global::<dispatcher::state::Dispatch>(global);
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
