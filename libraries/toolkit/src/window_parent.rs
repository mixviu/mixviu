// SPDX-License-Identifier: MIT OR Apache-2.0
//! xdg-foreign for native toplevels on winit's Wayland connection.
use egui::{Context, Id, ViewportId};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use std::sync::{Arc, Mutex};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::ObjectId,
    delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_registry::WlRegistry, wl_surface::WlSurface},
};
use wayland_protocols::xdg::foreign::zv2::client::{
    zxdg_exported_v2::{self, ZxdgExportedV2},
    zxdg_exporter_v2::ZxdgExporterV2,
    zxdg_imported_v2::ZxdgImportedV2,
    zxdg_importer_v2::ZxdgImporterV2,
};

#[derive(Default)]
struct Events {
    handle: Option<String>,
}

delegate_noop!(Events: ignore ZxdgExporterV2);
delegate_noop!(Events: ignore ZxdgImporterV2);
// The compositor clears the parent on revocation. Destroy the import when
// its viewport closes, including imports that were rejected or revoked.
delegate_noop!(Events: ignore ZxdgImportedV2);

impl Dispatch<WlRegistry, GlobalListContents> for Events {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZxdgExportedV2, ()> for Events {
    fn event(
        state: &mut Self,
        _: &ZxdgExportedV2,
        event: zxdg_exported_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_exported_v2::Event::Handle { handle } = event {
            state.handle = Some(format!("wayland:{handle}"));
        }
    }
}

type DisplayOwner = Arc<dyn HasDisplayHandle + Send + Sync>;

fn connection(owner: &DisplayOwner) -> Option<Connection> {
    let RawDisplayHandle::Wayland(display) = owner.display_handle().ok()?.as_raw() else {
        return None;
    };
    // SAFETY: every caller retains the native display owner until after
    // dropping the borrowed connection and its protocol objects.
    let backend = unsafe {
        wayland_backend::client::Backend::from_foreign_display(display.display.as_ptr().cast())
    };
    Some(Connection::from_backend(backend))
}

// The live raw handle is borrowed from the same display as conn.
unsafe fn surface(conn: &Connection, raw: RawWindowHandle) -> Option<WlSurface> {
    let RawWindowHandle::Wayland(raw) = raw else {
        return None;
    };
    let id =
        unsafe { ObjectId::from_ptr(WlSurface::interface(), raw.surface.as_ptr().cast()) }.ok()?;
    WlSurface::from_id(conn, id).ok()
}

/// Keeps a handle valid for the lifetime of a native app window.
pub struct Export {
    handle: String,
    object: ZxdgExportedV2,
    conn: Connection,
    _owner: DisplayOwner,
}

impl Export {
    pub fn new(
        window: Arc<impl HasDisplayHandle + HasWindowHandle + Send + Sync + 'static>,
    ) -> Option<Self> {
        let raw = window.window_handle().ok()?.as_raw();
        let owner: DisplayOwner = window;
        let conn = connection(&owner)?;
        // SAFETY: raw belongs to the live toplevel retained by owner.
        let surface = unsafe { surface(&conn, raw) }?;
        let (globals, mut queue) = registry_queue_init::<Events>(&conn).ok()?;
        let qh = queue.handle();
        let exporter: ZxdgExporterV2 = globals.bind(&qh, 1..=1, ()).ok()?;
        let object = exporter.export_toplevel(&surface, &qh, ());
        exporter.destroy();
        let mut events = Events::default();
        let handle = queue.roundtrip(&mut events).ok().and(events.handle);
        match handle {
            Some(handle) => Some(Self {
                handle,
                object,
                conn,
                _owner: owner,
            }),
            None => {
                object.destroy();
                let _ = conn.flush();
                None
            }
        }
    }

    pub fn handle(&self) -> &str {
        &self.handle
    }
}

impl Drop for Export {
    fn drop(&mut self) {
        self.object.destroy();
        let _ = self.conn.flush();
    }
}

struct Importer {
    object: ZxdgImporterV2,
    queue: Mutex<EventQueue<Events>>,
    conn: Connection,
    _owner: DisplayOwner,
}

impl Drop for Importer {
    fn drop(&mut self) {
        self.object.destroy();
        let _ = self.conn.flush();
    }
}

pub(crate) struct Import {
    object: ZxdgImportedV2,
    importer: Arc<Importer>,
}

impl Drop for Import {
    fn drop(&mut self) {
        self.object.destroy();
        let _ = self.importer.conn.flush();
    }
}

fn importer_key() -> Id {
    Id::unique("toolkit.window-parent.importer")
}

/// Bind once for a host that opens requester viewports on this display.
pub fn install_importer(ctx: &Context, window: Arc<impl HasDisplayHandle + Send + Sync + 'static>) {
    let owner: DisplayOwner = window;
    if let Some(conn) = connection(&owner)
        && let Ok((globals, queue)) = registry_queue_init::<Events>(&conn)
        && let Ok(object) = globals.bind(&queue.handle(), 1..=1, ())
    {
        ctx.data_mut(|data| {
            data.insert_temp(
                importer_key(),
                Arc::new(Importer {
                    object,
                    queue: Mutex::new(queue),
                    conn,
                    _owner: owner,
                }),
            );
        });
    }
}

fn parent_key(viewport: ViewportId) -> Id {
    Id::unique(("toolkit.window-parent.request", viewport))
}

/// Associates an incoming parent handle with a single native viewport.
pub fn set_parent(ctx: &Context, viewport: ViewportId, parent: &str) {
    if let Some(handle) = parent.strip_prefix("wayland:")
        && !handle.is_empty()
        && parent.len() <= 256
        && !handle.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        ctx.data_mut(|data| data.insert_temp(parent_key(viewport), handle.to_owned()));
    }
}

/// Forget the capability when the requester retires.
pub fn clear_parent(ctx: &Context, viewport: ViewportId) {
    ctx.data_mut(|data| data.remove::<String>(parent_key(viewport)));
}

/// Called by the painter's native owner hook, before the first buffer.
///
/// # Safety
/// The viewport's handles must belong to the live native window.
pub(crate) unsafe fn bind(
    ctx: &Context,
    viewport: ViewportId,
    raw: RawWindowHandle,
    display: RawDisplayHandle,
) -> Option<Import> {
    let (importer, handle) = ctx.data(|data| {
        Some((
            data.get_temp::<Arc<Importer>>(importer_key())?,
            data.get_temp::<String>(parent_key(viewport))?,
        ))
    })?;
    let RawDisplayHandle::Wayland(display) = display else {
        return None;
    };
    if importer
        .conn
        .backend()
        .display_ptr()
        .cast::<std::ffi::c_void>()
        != display.display.as_ptr()
    {
        return None;
    }
    let surface = unsafe { surface(&importer.conn, raw) }?;
    let object = {
        let mut queue = importer.queue.lock().unwrap();
        // Drain prior invalidation events without reading winit's queue.
        queue.dispatch_pending(&mut Events::default()).ok()?;
        let object = importer.object.import_toplevel(handle, &queue.handle(), ());
        object.set_parent_of(&surface);
        let _ = importer.conn.flush();
        object
    };
    Some(Import { object, importer })
}
