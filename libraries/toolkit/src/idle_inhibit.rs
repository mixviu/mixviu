// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Hold one Wayland idle inhibitor (`zwp_idle_inhibit_manager_v1`) per window
//! surface while something in that window needs the screen kept on.
//!
//! Uses a dedicated `wl_event_queue` on the window's foreign `wl_display`,
//! never touching winit's queue. The native surface registration is owned by
//! the painter's `SurfaceGuard` and dropped before the `wgpu::Surface` (which
//! retains the `winit::window::Window`), so a late lease drop after the window
//! closes can never touch a destroyed `wl_surface` or `wl_display`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[cfg(target_os = "linux")]
use std::{
    os::fd::AsRawFd,
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
#[cfg(target_os = "linux")]
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::WaylandError,
    delegate_noop,
    protocol::{wl_callback, wl_registry, wl_surface},
};

#[cfg(target_os = "linux")]
#[allow(dead_code, non_camel_case_types, unused_imports, clippy::all)]
mod protocol {
    use wayland_client;
    use wayland_client::protocol::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/idle-inhibit-unstable-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/idle-inhibit-unstable-v1.xml");
}

#[cfg(target_os = "linux")]
use protocol::{
    zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1,
    zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
};

#[cfg(target_os = "linux")]
const REGISTRY_BUDGET: Duration = Duration::from_millis(200);

#[cfg(target_os = "linux")]
#[derive(Default)]
struct Globals {
    manager: Option<ZwpIdleInhibitManagerV1>,
    manager_name: Option<u32>,
    done: bool,
}

#[cfg(target_os = "linux")]
impl Dispatch<wl_registry::WlRegistry, ()> for Globals {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == "zwp_idle_inhibit_manager_v1" => {
                if let Some(old) = state.manager.take() {
                    old.destroy();
                }
                state.manager = Some(registry.bind(name, version.min(1), qh, ()));
                state.manager_name = Some(name);
            }
            wl_registry::Event::GlobalRemove { name } if state.manager_name == Some(name) => {
                if let Some(old) = state.manager.take() {
                    old.destroy();
                }
                state.manager_name = None;
            }
            _ => {}
        }
    }
}

#[cfg(target_os = "linux")]
impl Dispatch<wl_callback::WlCallback, ()> for Globals {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.done = true;
    }
}

#[cfg(target_os = "linux")]
delegate_noop!(Globals: ignore ZwpIdleInhibitManagerV1);
#[cfg(target_os = "linux")]
delegate_noop!(Globals: ignore ZwpIdleInhibitorV1);

#[cfg(target_os = "linux")]
struct BoundSurface {
    token: Arc<()>,
    inhibitor: Option<ZwpIdleInhibitorV1>,
    globals: Globals,
    surface: wl_surface::WlSurface,
    registry: wl_registry::WlRegistry,
    queue: EventQueue<Globals>,
    connection: Connection,
}

#[cfg(target_os = "linux")]
impl BoundSurface {
    fn ensure_ready(&mut self) -> bool {
        if self.globals.done {
            let _ = self.queue.dispatch_pending(&mut self.globals);
            return true;
        }
        let _ = self.connection.flush();
        let deadline = Instant::now() + REGISTRY_BUDGET;
        loop {
            if self.queue.dispatch_pending(&mut self.globals).is_err() {
                return false;
            }
            if self.globals.done {
                return true;
            }
            let Some(guard) = self.queue.prepare_read() else {
                continue;
            };
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                // Dropping `guard` cancels the prepared read on libwayland.
                return false;
            }
            let timeout_ms = remaining.as_millis().clamp(1, i32::MAX as u128) as i32;
            let mut pfd = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `pfd` is a valid single `pollfd` for the duration of `poll`.
            let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if rc <= 0 {
                if rc < 0
                    && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                {
                    continue;
                }
                return false;
            }
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(err)) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => return false,
            }
        }
    }

    fn acquire(&mut self, logged_no_global: &mut bool) -> bool {
        if self.inhibitor.is_some() {
            return true;
        }
        if !self.ensure_ready() {
            if !*logged_no_global {
                *logged_no_global = true;
                logging::debug!("idle inhibit unavailable: timed out waiting for Wayland registry");
            }
            return false;
        }
        let Some(manager) = &self.globals.manager else {
            if !*logged_no_global {
                *logged_no_global = true;
                logging::debug!(
                    "idle inhibit unavailable: compositor does not advertise zwp_idle_inhibit_manager_v1"
                );
            }
            return false;
        };
        let qh = self.queue.handle();
        let inhibitor = manager.create_inhibitor(&self.surface, &qh, ());
        let _ = self.connection.flush();
        self.inhibitor = Some(inhibitor);
        true
    }

    fn release(&mut self) {
        if let Some(inhibitor) = self.inhibitor.take() {
            inhibitor.destroy();
            let _ = self.connection.flush();
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for BoundSurface {
    fn drop(&mut self) {
        self.release();
        if let Some(manager) = self.globals.manager.take() {
            manager.destroy();
        }
        let _ = self
            .connection
            .backend()
            .destroy_object(&self.registry.id());
        let _ = self.connection.flush();
    }
}

#[derive(Default)]
struct SlotState {
    holders: usize,
    #[cfg(target_os = "linux")]
    surface: Option<BoundSurface>,
    logged_unavailable: bool,
    logged_no_global: bool,
}

#[derive(Default)]
struct Slot {
    state: Mutex<SlotState>,
}

type Registry = Arc<Mutex<HashMap<egui::ViewportId, Arc<Slot>>>>;

fn slot_for(ctx: &egui::Context, viewport: egui::ViewportId) -> Arc<Slot> {
    let registry = ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<Registry>(egui::Id::unique("toolkit.idle-inhibit"))
            .clone()
    });
    registry
        .lock()
        .unwrap()
        .entry(viewport)
        .or_default()
        .clone()
}

/// Painter-owned registration guard for one native Wayland window surface.
/// Dropping it destroys any active inhibitor before the window or display closes.
#[cfg(target_os = "linux")]
pub struct SurfaceGuard {
    slot: Arc<Slot>,
    token: Arc<()>,
}

#[cfg(target_os = "linux")]
impl Drop for SurfaceGuard {
    fn drop(&mut self) {
        let mut state = self.slot.state.lock().unwrap();
        // A replacement surface can arrive before the old guard drops.
        if state
            .surface
            .as_ref()
            .is_none_or(|s| !Arc::ptr_eq(&s.token, &self.token))
        {
            return;
        }
        // Tear down inhibitor, manager, registry and queue while the native
        // window and display are still alive.
        drop(state.surface.take());
    }
}

/// Register a native window surface for idle inhibition.
///
/// # Safety
/// Drop the returned guard before the native window or display can be destroyed.
#[cfg(target_os = "linux")]
pub unsafe fn register_surface(
    ctx: &egui::Context,
    viewport: egui::ViewportId,
    window: RawWindowHandle,
    display: RawDisplayHandle,
) -> Option<SurfaceGuard> {
    let slot = slot_for(ctx, viewport);
    let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(window)) = (display, window)
    else {
        let mut state = slot.state.lock().unwrap();
        if !state.logged_unavailable {
            state.logged_unavailable = true;
            logging::debug!("idle inhibit unavailable: window is not on a Wayland display");
        }
        return None;
    };
    let surface_id = unsafe {
        wayland_client::backend::ObjectId::from_ptr(
            wl_surface::WlSurface::interface(),
            window.surface.as_ptr().cast(),
        )
        .ok()?
    };
    let backend = unsafe {
        wayland_backend::client::Backend::from_foreign_display(display.display.as_ptr().cast())
    };
    let connection = Connection::from_backend(backend);
    let surface = wl_surface::WlSurface::from_id(&connection, surface_id).ok()?;
    let queue = connection.new_event_queue();
    let qh = queue.handle();
    let registry = connection.display().get_registry(&qh, ());
    connection.display().sync(&qh, ());
    let _ = connection.flush();

    let token = Arc::new(());
    let mut bound = BoundSurface {
        token: token.clone(),
        inhibitor: None,
        globals: Globals::default(),
        surface,
        registry,
        queue,
        connection,
    };

    let mut state = slot.state.lock().unwrap();
    drop(state.surface.take());
    if state.holders > 0 {
        let mut logged = state.logged_no_global;
        bound.acquire(&mut logged);
        state.logged_no_global = logged;
    }
    state.surface = Some(bound);
    drop(state);

    Some(SurfaceGuard { slot, token })
}

/// Thread-safe handle to a single viewport's idle-inhibit slot.
/// Obtain once from an `egui::Context` and use from any thread without locking
/// the UI context.
#[derive(Clone)]
pub struct WindowInhibitor {
    slot: Arc<Slot>,
}

/// Active request keeping a window's screen awake until dropped.
/// Multiple leases for the same window share one compositor inhibitor.
pub struct Lease {
    slot: Arc<Slot>,
}

impl WindowInhibitor {
    /// Hold the window's idle inhibitor until the returned [`Lease`] is dropped.
    pub fn hold(&self) -> Lease {
        {
            let mut state = self.slot.state.lock().unwrap();
            state.holders += 1;
            #[cfg(target_os = "linux")]
            {
                let mut logged = state.logged_no_global;
                if let Some(surface) = state.surface.as_mut() {
                    surface.acquire(&mut logged);
                    state.logged_no_global = logged;
                } else if !state.logged_unavailable {
                    state.logged_unavailable = true;
                    logging::debug!("idle inhibit unavailable: no Wayland surface for viewport");
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                if !state.logged_unavailable {
                    state.logged_unavailable = true;
                    logging::debug!("idle inhibit unavailable: not on a Wayland display");
                }
            }
        }
        Lease {
            slot: self.slot.clone(),
        }
    }
}

impl Lease {
    /// Whether an idle inhibitor is currently held on the window's Wayland surface.
    pub fn is_active(&self) -> bool {
        let state = self.slot.state.lock().unwrap();
        #[cfg(target_os = "linux")]
        {
            state
                .surface
                .as_ref()
                .is_some_and(|s| s.inhibitor.is_some())
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = state;
            false
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut state = self.slot.state.lock().unwrap();
        state.holders = state.holders.saturating_sub(1);
        #[cfg(target_os = "linux")]
        if state.holders == 0
            && let Some(surface) = state.surface.as_mut()
        {
            surface.release();
        }
    }
}

/// Look up (or create) the idle-inhibit handle for `viewport`.
pub fn for_viewport(ctx: &egui::Context, viewport: egui::ViewportId) -> WindowInhibitor {
    WindowInhibitor {
        slot: slot_for(ctx, viewport),
    }
}

/// Hold one idle inhibitor for `viewport` until the returned [`Lease`] is dropped.
pub fn hold(ctx: &egui::Context, viewport: egui::ViewportId) -> Lease {
    for_viewport(ctx, viewport).hold()
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
