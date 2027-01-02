// SPDX-License-Identifier: MIT OR Apache-2.0
//! Opaque regions and KWin shadows on the window's own connection. Winit owns socket reads;
//! we dispatch only our guest backend's dedicated queue, never winit's queue.
use std::io::Write;
use std::os::fd::AsFd;
use std::sync::Arc;
use std::time::Duration;

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_region, wl_registry, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop};

#[allow(dead_code, non_camel_case_types, unused_imports, clippy::all)]
mod protocol {
    use wayland_client;
    use wayland_client::protocol::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/shadow.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/shadow.xml");
}
use protocol::org_kde_kwin_shadow::OrgKdeKwinShadow;
use protocol::org_kde_kwin_shadow_manager::OrgKdeKwinShadowManager;

#[derive(Default)]
struct Globals {
    seats: usize,
    compositor: Option<wl_compositor::WlCompositor>,
    manager: Option<OrgKdeKwinShadowManager>,
    shm: Option<wl_shm::WlShm>,
    done: bool,
    retry: Duration,
}

impl Globals {
    // Winit reads the socket, but only a pass dispatches our guest queue.
    // Back off during a slow startup without stranding the final sync.
    fn ready(&mut self, ctx: &egui::Context) -> bool {
        if self.done {
            // Winit merges pointers. On viud the first seat is always
            // seat0. Once a second is advertised, keep treating input as
            // ambiguous even if that seat subsequently goes away.
            let single = egui::Id::unique("toolkit.single-seat");
            ctx.data_mut(|d| d.insert_temp(single, self.seats == 1));
        } else {
            self.retry =
                (self.retry * 2).clamp(Duration::from_millis(16), Duration::from_millis(250));
            ctx.request_repaint_after(self.retry);
        }
        self.done
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for Globals {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => state.compositor = Some(registry.bind(name, 1, qh, ())),
                "org_kde_kwin_shadow_manager" => {
                    state.manager = Some(registry.bind(name, version.min(2), qh, ()))
                }
                "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
                "wl_seat" => state.seats += 1,
                _ => {}
            }
        }
    }
}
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
delegate_noop!(Globals: ignore OrgKdeKwinShadowManager);
delegate_noop!(Globals: ignore OrgKdeKwinShadow);
delegate_noop!(Globals: ignore wl_shm::WlShm);
delegate_noop!(Globals: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Globals: ignore wl_buffer::WlBuffer);
delegate_noop!(Globals: ignore wl_compositor::WlCompositor);
delegate_noop!(Globals: ignore wl_region::WlRegion);

// The native frame pass clears to alpha one and only cuts the corners.
// Regions are in surface coordinates. Round the size down and leave one
// extra logical pixel around the mask for fractional scale and antialiasing.
fn opaque_rects(size: [i32; 2], radius: f32) -> Vec<[i32; 4]> {
    let [w, h] = size;
    if radius == 0.0 {
        return vec![[0, 0, i32::MAX, i32::MAX]];
    }
    let r = radius.ceil() as i32 + 1;
    [[0, r, w, h - 2 * r], [r, 0, w - 2 * r, h]]
        .into_iter()
        .filter(|[_, _, w, h]| *w > 0 && *h > 0)
        .collect()
}

#[derive(Clone, Copy, PartialEq)]
struct ShadowSettings {
    frame: design::frame::Frame,
    radius: f32,
    scale: f32,
    focused: bool,
    size: [u32; 2],
}

// KWin's Shadow::elementSize uses the wl_buffer dimensions as logical pixels;
// shadow.xml has no buffer-scale request. Rasterise at native output scale,
// then filter into the protocol's logical-sized tiles. Sending the native
// buffers directly would enlarge the inward cutout as well as the shadow.
fn protocol_tiles(settings: ShadowSettings) -> design::frame::ShadowPieces {
    let mut tiles = design::frame::shadow_pieces(
        settings.frame.shadow,
        settings.radius,
        settings.scale,
        settings.focused,
        settings.size,
    );
    if settings.scale == 1.0 {
        return tiles;
    }
    tiles.extents = tiles
        .extents
        .map(|v| (v as f32 / settings.scale).round() as i32);
    for piece in &mut tiles.pieces {
        let w = (piece.width as f32 / settings.scale).round().max(1.0) as i32;
        let h = (piece.height as f32 / settings.scale).round().max(1.0) as i32;
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            let sy = ((y as f32 + 0.5) * piece.height as f32 / h as f32 - 0.5).max(0.0);
            for x in 0..w {
                let sx = ((x as f32 + 0.5) * piece.width as f32 / w as f32 - 0.5).max(0.0);
                let sample = |dx: i32, dy: i32, channel: i32| {
                    let x = (sx as i32 + dx).min(piece.width - 1);
                    let y = (sy as i32 + dy).min(piece.height - 1);
                    f32::from(piece.argb[((y * piece.width + x) * 4 + channel) as usize])
                };
                for channel in 0..4 {
                    let a = sample(0, 0, channel) * (1.0 - sx.fract())
                        + sample(1, 0, channel) * sx.fract();
                    let b = sample(0, 1, channel) * (1.0 - sx.fract())
                        + sample(1, 1, channel) * sx.fract();
                    pixels.push((a * (1.0 - sy.fract()) + b * sy.fract()).round() as u8);
                }
            }
        }
        piece.width = w;
        piece.height = h;
        piece.argb = pixels;
    }
    tiles
}

struct Attached {
    shadow: OrgKdeKwinShadow,
    buffers: Vec<wl_buffer::WlBuffer>,
    settings: ShadowSettings,
}
impl Drop for Attached {
    fn drop(&mut self) {
        // Version 1 has no destroy request; sending one is a protocol error,
        // so a v1 shadow object is left to die with the connection.
        if self.shadow.version() >= 2 {
            self.shadow.destroy();
        }
        for buffer in &self.buffers {
            buffer.destroy();
        }
    }
}

type RegionKey = ([u32; 2], f32, f32);

fn needs_region(ctx: &egui::Context, cached: Option<RegionKey>, key: RegionKey) -> bool {
    // Winit clears the hint on state-only resizes too. Consume the flag
    // even on a cache miss so coalesced resizes cost just one update.
    let resized = egui::Id::unique(("egui-wgpu.resized", egui::ViewportId::ROOT));
    ctx.data_mut(|d| d.remove_temp::<bool>(resized)) == Some(true) || cached != Some(key)
}

struct NativeShadow {
    opaque: Option<RegionKey>,
    attached: Option<Attached>,
    globals: Globals,
    surface: wl_surface::WlSurface,
    registry: wl_registry::WlRegistry,
    queue: EventQueue<Globals>,
    connection: Connection,
    // Drop last: the foreign display and surface stay live through cleanup,
    // including when an egui Context outlives the eframe integration.
    _owner: Arc<winit::window::Window>,
}

pub(crate) fn install(ctx: &egui::Context, window: Arc<winit::window::Window>) {
    let Some(shadow) = NativeShadow::new(window) else {
        return;
    };
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("toolkit.wayland"), true));
    ctx.add_plugin(ShadowOwner(Some(shadow)));
}

// The egui Context can outlive eframe's last window. Release the native
// proxies, then their Window owner, on exit rather than waiting for Context
// destruction: retaining that Window keeps winit's event loop alive.
struct ShadowOwner(Option<NativeShadow>);
impl egui::Plugin for ShadowOwner {
    fn debug_name(&self) -> &'static str {
        "Native shadow owner"
    }
    fn on_end_pass(&mut self, ui: &mut egui::Ui) {
        if let Some(shadow) = &mut self.0 {
            egui::Plugin::on_end_pass(shadow, ui);
        }
    }
    fn on_exit(&mut self, _: &egui::Context) {
        self.0.take();
    }
}

impl NativeShadow {
    fn new(window: Arc<winit::window::Window>) -> Option<Self> {
        let RawDisplayHandle::Wayland(display) = window.display_handle().ok()?.as_raw() else {
            return None;
        };
        let RawWindowHandle::Wayland(handle) = window.window_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: the retained window owns both pointers, and is dropped after
        // every proxy, queue and connection. Never destroy/reassign its surface.
        let backend = unsafe {
            wayland_backend::client::Backend::from_foreign_display(display.display.as_ptr().cast())
        };
        let connection = Connection::from_backend(backend);
        let id = unsafe {
            wayland_backend::client::ObjectId::from_ptr(
                wl_surface::WlSurface::interface(),
                handle.surface.as_ptr().cast(),
            )
            .ok()?
        };
        let surface = wl_surface::WlSurface::from_id(&connection, id).ok()?;
        let queue = connection.new_event_queue();
        let qh = queue.handle();
        let registry = connection.display().get_registry(&qh, ());
        connection.display().sync(&qh, ());
        connection.flush().ok()?;
        Some(Self {
            opaque: None,
            attached: None,
            globals: Globals::default(),
            surface,
            registry,
            queue,
            connection,
            _owner: window,
        })
    }

    fn detach(&mut self) {
        if self.attached.is_some() {
            if let Some(manager) = &self.globals.manager {
                manager.unset(&self.surface);
            }
            self.attached = None;
        }
    }

    fn attach(&mut self, settings: ShadowSettings) -> std::io::Result<()> {
        let Some(manager) = &self.globals.manager else {
            return Ok(());
        };
        let Some(shm) = &self.globals.shm else {
            return Ok(());
        };
        let tiles = protocol_tiles(settings);
        let path = std::env::temp_dir().join(format!("mix-shadow-{}", uuid::Uuid::new_v4()));
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        std::fs::remove_file(path)?;
        for piece in &tiles.pieces {
            file.write_all(&piece.argb)?;
        }
        let size = tiles.pieces.iter().map(|p| p.argb.len() as i32).sum();
        let qh = self.queue.handle();
        let pool = shm.create_pool(file.as_fd(), size, &qh, ());
        let mut offset = 0;
        let buffers: Vec<_> = tiles
            .pieces
            .iter()
            .map(|piece| {
                let (w, h, pixels) = (&piece.width, &piece.height, &piece.argb);
                let buffer =
                    pool.create_buffer(offset, *w, *h, w * 4, wl_shm::Format::Argb8888, &qh, ());
                offset += pixels.len() as i32;
                buffer
            })
            .collect();
        pool.destroy();
        let shadow = manager.create(&self.surface, &qh, ());
        shadow.attach_top(&buffers[0]);
        shadow.attach_top_right(&buffers[1]);
        shadow.attach_right(&buffers[2]);
        shadow.attach_bottom_right(&buffers[3]);
        shadow.attach_bottom(&buffers[4]);
        shadow.attach_bottom_left(&buffers[5]);
        shadow.attach_left(&buffers[6]);
        shadow.attach_top_left(&buffers[7]);
        let [left, top, right, bottom] = tiles.extents.map(f64::from);
        shadow.set_left_offset(left);
        shadow.set_top_offset(top);
        shadow.set_right_offset(right);
        shadow.set_bottom_offset(bottom);
        shadow.commit();
        // Winit's next surface commit applies this state. Do not commit its
        // surface here: doing so could consume frame callbacks or pending state.
        self.attached = Some(Attached {
            shadow,
            buffers,
            settings,
        });
        Ok(())
    }
}

impl egui::Plugin for NativeShadow {
    fn debug_name(&self) -> &'static str {
        "KWin shadow"
    }

    fn on_end_pass(&mut self, ui: &mut egui::Ui) {
        if ui.ctx().viewport_id() != egui::ViewportId::ROOT {
            return;
        }
        if self.queue.dispatch_pending(&mut self.globals).is_err() {
            return;
        }
        if !self.globals.ready(ui.ctx()) {
            return;
        }
        let visible = ui.input(|i| {
            !i.viewport().maximized.unwrap_or(false) && !i.viewport().fullscreen.unwrap_or(false)
        }) && crate::chrome::Chrome::of(ui.ctx()).decorations
            == design::Decorations::Client;
        let frame = crate::chrome::Chrome::of(ui.ctx()).frame;
        let scale = ui
            .input(|i| i.viewport().native_pixels_per_point.unwrap_or(1.0))
            .clamp(0.5, 8.0);
        let size = (ui.ctx().content_rect().size() * ui.ctx().pixels_per_point()).round();
        let settings = ShadowSettings {
            frame,
            scale,
            radius: crate::window_frame::radius(ui.ctx(), frame),
            focused: ui.input(|i| i.viewport().focused.unwrap_or(i.focused)),
            size: [size.x.max(1.0) as u32, size.y.max(1.0) as u32],
        };
        // Only the native wgpu frame pass guarantees an opaque foundation.
        // Winit resets the hint on resize, so cache physical dimensions too.
        let frame_key = egui::Id::unique(("egui-wgpu.window-frame", egui::ViewportId::ROOT));
        let framed = ui.ctx().data(|d| {
            d.get_temp::<(f32, f32, [f32; 4], [f32; 4])>(frame_key)
                .is_some()
        });
        let key = (settings.size, scale, settings.radius);
        if !framed {
            if self.opaque.take().is_some() {
                self.surface.set_opaque_region(None);
            }
        } else if needs_region(ui.ctx(), self.opaque, key)
            && let Some(compositor) = &self.globals.compositor
        {
            let region = compositor.create_region(&self.queue.handle(), ());
            let logical = settings.size.map(|v| (v as f32 / scale).floor() as i32);
            for [x, y, w, h] in opaque_rects(logical, settings.radius) {
                region.add(x, y, w, h);
            }
            self.surface.set_opaque_region(Some(&region));
            region.destroy();
            self.opaque = Some(key);
        }
        if !visible
            || self
                .attached
                .as_ref()
                .is_some_and(|a| a.settings != settings)
        {
            self.detach();
        }
        if visible
            && self.attached.is_none()
            && let Err(error) = self.attach(settings)
        {
            logging::debug!("KWin shadow: {error}");
        }
        let _ = self.connection.flush();
    }
    fn on_exit(&mut self, _: &egui::Context) {
        self.detach();
        let _ = self.connection.flush();
    }
}

impl Drop for NativeShadow {
    fn drop(&mut self) {
        self.detach();
        if let Some(manager) = &self.globals.manager
            && manager.version() >= 2
        {
            manager.destroy();
        }
        let _ = self
            .connection
            .backend()
            .destroy_object(&self.registry.id());
        let _ = self.connection.flush();
    }
}

#[cfg(test)]
#[path = "shadow/seat_tests.rs"]
mod seat_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_size_configure_restores_opaque_region_once() {
        let ctx = egui::Context::default();
        let key = ([1920, 1080], 1.0, 0.0);
        let cached = Some(key);
        assert!(!needs_region(&ctx, cached, key));
        // Winit emits Resized even when only RESIZING changed.
        let resized = egui::Id::unique(("egui-wgpu.resized", egui::ViewportId::ROOT));
        ctx.data_mut(|d| d.insert_temp(resized, true));
        assert!(needs_region(&ctx, cached, key));
        assert!(!needs_region(&ctx, cached, key));
    }

    #[test]
    fn only_a_complete_single_seat_registry_identifies_the_pointer() {
        let ctx = egui::Context::default();
        let key = egui::Id::unique("toolkit.single-seat");
        let single = || ctx.data(|d| d.get_temp::<bool>(key));
        let mut globals = Globals {
            seats: 1,
            ..Default::default()
        };
        assert!(!globals.ready(&ctx));
        assert_eq!(single(), None);
        globals.done = true;
        assert!(globals.ready(&ctx));
        assert_eq!(single(), Some(true));
        globals.seats += 1;
        assert!(globals.ready(&ctx));
        assert_eq!(single(), Some(false));
    }

    #[test]
    fn late_sync_keeps_scheduling_until_region_can_be_sent() {
        let ctx = egui::Context::default();
        let mut globals = Globals::default();
        let mut elapsed = Duration::ZERO;
        let mut sent = false;
        for _ in 0..32 {
            let out = ctx.run_ui(egui::RawInput::default(), |ui| {
                if globals.ready(ui.ctx()) {
                    sent = needs_region(ui.ctx(), None, ([1920, 1080], 1.0, 0.0));
                }
            });
            let delay = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
            out.drop_without_applying_deltas();
            if sent {
                assert_eq!(delay, Duration::MAX);
                break;
            }
            assert!(delay <= Duration::from_millis(250));
            elapsed += delay;
            globals.done = elapsed > Duration::from_millis(500);
        }
        assert!(sent);
    }

    #[test]
    fn opaque_frame_excludes_corners_and_covers_square_windows() {
        let contains = |radius, x, y| {
            opaque_rects([100, 60], radius)
                .into_iter()
                .any(|[l, t, w, h]| x >= l && x - l < w && y >= t && y - t < h)
        };
        for (x, y) in [(0, 0), (99, 0), (0, 59), (99, 59)] {
            assert!(!contains(8.5, x, y));
            assert!(contains(0.0, x, y));
        }
        assert!(contains(8.5, 50, 0));
        assert!(contains(8.5, 0, 30));
        assert!(opaque_rects([8, 8], 8.5).is_empty());
    }

    #[test]
    fn protocol_geometry_stays_logical_at_every_native_scale() {
        for style in design::WindowStyle::ALL {
            let frame = design::frame::Frame {
                radius: design::frame::corner_radius(style, None),
                shadow: design::frame::ShadowSpec::for_style(style),
                ..Default::default()
            };
            let settings = ShadowSettings {
                frame,
                radius: frame.radius,
                scale: 1.0,
                focused: true,
                size: [640, 480],
            };
            let reference = protocol_tiles(settings);
            for scale in [1.0, 1.5, 2.0] {
                let tiles = protocol_tiles(ShadowSettings {
                    scale,
                    size: [(640.0 * scale) as u32, (480.0 * scale) as u32],
                    ..settings
                });
                assert_eq!(tiles.extents, reference.extents);
                for (a, b) in tiles.pieces.iter().zip(&reference.pieces) {
                    assert_eq!((a.width, a.height), (b.width, b.height));
                    assert_eq!(a.argb.len(), (a.width * a.height * 4) as usize);
                    assert!(a.argb.iter().any(|v| *v > 0));
                }
            }
        }
    }
}
