// SPDX-License-Identifier: MIT OR Apache-2.0
//! The painter's guard owns the native surface registration. Interested
//! surfaces on the same display keep one shared worker alive.
use super::*;
use egui::{Context, Id, ViewportId};
use std::sync::Mutex;

struct Surface {
    id: u32,
    display: usize,
    conn: Connection,
    token: Arc<()>,
    engine: Option<Arc<Engine>>,
}

type Registry = Arc<Mutex<HashMap<ViewportId, Surface>>>;
pub struct SurfaceGuard {
    registry: Registry,
    viewport: ViewportId,
    token: Arc<()>,
}

fn registry(ctx: &Context) -> Registry {
    ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<Registry>(Id::unique("toolkit.file-surfaces"))
            .clone()
    })
}

impl Drop for SurfaceGuard {
    fn drop(&mut self) {
        let mut surfaces = self.registry.lock().unwrap();
        // A replacement surface can arrive before the old guard drops.
        if surfaces
            .get(&self.viewport)
            .is_none_or(|s| !Arc::ptr_eq(&s.token, &self.token))
        {
            return;
        }
        let old = surfaces.remove(&self.viewport);
        // Joining the last worker must happen outside the registry lock.
        drop(surfaces);
        drop(old);
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        if let Some(engine) = self.engine.take() {
            engine.detach(self.id, None);
        }
    }
}

/// # Safety
/// Drop the guard before the native window or display can be destroyed.
pub unsafe fn register_surface(
    ctx: &Context,
    viewport: ViewportId,
    window: RawWindowHandle,
    display: RawDisplayHandle,
) -> Option<SurfaceGuard> {
    let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(window)) = (display, window)
    else {
        return None;
    };
    let id = unsafe {
        wayland_client::backend::ObjectId::from_ptr(
            WlSurface::interface(),
            window.surface.as_ptr().cast(),
        )
        .ok()?
    };
    let backend = unsafe {
        wayland_backend::client::Backend::from_foreign_display(display.display.as_ptr().cast())
    };
    let token = Arc::new(());
    let surface = Surface {
        id: id.protocol_id(),
        display: display.display.as_ptr() as usize,
        conn: Connection::from_backend(backend),
        token: token.clone(),
        engine: None,
    };
    let registry = registry(ctx);
    let old = registry.lock().unwrap().insert(viewport, surface);
    drop(old);
    ctx.request_repaint_of(viewport);
    if viewport != ViewportId::ROOT {
        ctx.request_repaint_of(ViewportId::ROOT);
    }
    Some(SurfaceGuard {
        registry,
        viewport,
        token,
    })
}

impl Source {
    /// Subscribe only once a native surface and an interested app both exist.
    pub fn for_viewport(
        ctx: &Context,
        viewport: ViewportId,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Option<Self> {
        let registry = registry(ctx);
        let mut surfaces = registry.lock().unwrap();
        let surface = surfaces.get(&viewport)?;
        let id = surface.id;
        let engine = surfaces
            .values()
            .filter(|s| s.display == surface.display)
            .find_map(|s| s.engine.clone())
            .or_else(|| Engine::spawn(surface.conn.clone()).map(Arc::new))?;
        surfaces.get_mut(&viewport)?.engine = Some(engine.clone());
        let (answers, rx) = mpsc::channel();
        let (drops, incoming) = mpsc::sync_channel(8);
        let route = Arc::new(Route {
            surface: id,
            answers,
            drops,
            wake,
            receiver: AtomicU64::new(0),
            alive: AtomicBool::new(true),
        });
        engine.detach(id, None);
        engine.routes.lock().unwrap().insert(id, route.clone());
        Some(Self {
            route,
            rx,
            drops: incoming,
            engine: Arc::downgrade(&engine),
        })
    }

    pub fn live(&self) -> bool {
        self.route.alive.load(Ordering::Acquire)
    }
}

impl Engine {
    fn detach(&self, id: u32, owner: Option<&Arc<Route>>) {
        let mut routes = self.routes.lock().unwrap();
        if routes
            .get(&id)
            .is_some_and(|route| owner.is_none_or(|r| Arc::ptr_eq(r, route)))
            && let Some(route) = routes.remove(&id)
        {
            route.alive.store(false, Ordering::Release);
            let _ = self.tx.send(Command::Close(route));
        }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        if let Some(engine) = self.engine.upgrade() {
            engine.detach(self.route.surface, Some(&self.route));
        }
    }
}
