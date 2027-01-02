// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! egui programs on wlr-layer-shell surfaces: wallpapers, desktops, docks
//! and overlays (the `layer` feature).
//!
//! [`run`] connects to the compositor and gives the program one surface per
//! output (or one the compositor places, [`Outputs::Compositor`]), each with
//! its own egui context. Every surface:
//!
//! - draws through wgpu's GL backend straight on its `wl_surface`, one
//!   device shared by all of them;
//! - follows its output's fractional scale (`wp_fractional_scale_v1` with
//!   `wp_viewporter`), else the integer buffer scale;
//! - takes pointer, scroll and (when the options ask for it) keyboard input,
//!   and sets the pointer's shape from egui's cursor (`wp_cursor_shape_v1`);
//! - draws only when something changed: a configure, a scale, input, or a
//!   repaint egui asked for. A repaint asked from another thread
//!   (`Context::request_repaint`) wakes the loop, and a delayed one is a
//!   timer, never a poll, so an idle surface costs nothing.
//!
//! Outputs coming and going add and drop surfaces as they do.

mod gpu;
mod input;
mod kinetic;
mod origin;
mod repaint_timer;
mod scale;
mod state;
mod timing;

pub use origin::{
    Activation, activation, activation_serial, escape_serial, has_human_keyboard, key_seats,
    other_seat_input, pointer_keyboard, press_serial, set_human_keyboard, set_other_seat_input,
};
pub use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

/// Which surfaces the program gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outputs {
    /// One per output, added and dropped as outputs come and go.
    Each,
    /// One, on the output the compositor picks.
    Compositor,
}

/// Where the surfaces go and what the compositor is told about them.
#[derive(Clone, Debug, PartialEq)]
pub struct LayerOptions {
    pub layer: Layer,
    /// The namespace the compositor sees.
    pub namespace: String,
    pub keyboard: KeyboardInteractivity,
    pub anchor: Anchor,
    /// -1: under every other surface's exclusive zone (a wallpaper); 0: none;
    /// above 0: reserve that much along the anchored edge (a panel).
    pub exclusive_zone: i32,
    /// The size asked for; 0 on an axis anchored at both ends lets the
    /// compositor size it.
    pub size: (u32, u32),
    pub outputs: Outputs,
}

impl LayerOptions {
    /// A wallpaper or desktop: the Background layer, every output, filling
    /// each, under every exclusive zone, no keyboard.
    pub fn background(namespace: &str) -> Self {
        Self {
            layer: Layer::Background,
            namespace: namespace.to_owned(),
            keyboard: KeyboardInteractivity::None,
            anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
            exclusive_zone: -1,
            size: (0, 0),
            outputs: Outputs::Each,
        }
    }
}

/// What a program sees of the surface a pass draws.
#[derive(Clone, Debug, PartialEq)]
pub struct SurfaceInfo {
    /// The output's name (`DP-1`), when the surface is on a known one.
    pub output: Option<String>,
    /// Logical size, from the compositor's configure.
    pub width: u32,
    pub height: u32,
    /// Physical pixels per logical pixel (fractional where supported).
    pub scale: f32,
}

/// An egui program drawn on layer surfaces.
pub trait LayerProgram {
    /// End the host after a pass (for example after an application quit action).
    fn should_close(&self) -> bool {
        false
    }
    /// Wake presentation state even before a hidden surface has run egui.
    /// This is event-driven and does not request continuous rendering.
    fn set_waker(&mut self, _wake: std::sync::Arc<dyn Fn() + Send + Sync>) {}
    /// One-shot behaviour deadline, independent of surface visibility or
    /// frame callbacks. None leaves the loop blocked until an external event.
    fn wake_deadline(&self) -> Option<std::time::Instant> {
        None
    }
    /// Service behaviour after an event/deadline, including with zero outputs.
    /// This hook does not draw or request a frame callback.
    fn service(&mut self) {}
    /// A changed one-shot presentation request. Forward through the host's
    /// authenticated panel Bus contract; this never changes interactivity.
    fn keyboard_request(&mut self, _surface: &SurfaceInfo, _acquire: bool) {}
    /// The compositor completed this surface's frame callback.
    fn frame(&mut self, _surface: &SurfaceInfo, _time_ms: u32) {}
    /// Client presentation requested after a repaint wake, before any draw.
    /// Hidden surfaces detach their buffer and stop drawing/callback waits.
    /// Input routing and exclusive-zone enforcement remain compositor-owned.
    fn presentation(&mut self, _ctx: &egui::Context, _surface: &SurfaceInfo) -> LayerPresentation {
        LayerPresentation::default()
    }
    /// Per-surface compositor visibility for backgrounds on viud. On other
    /// compositors, inferred from frame callback withholding and resumption.
    fn visibility(&mut self, _ctx: &egui::Context, _visible: bool) {}
    /// Optional host policy for egui requests, including internally generated
    /// requests from widgets. A hidden or idle host can suppress them entirely.
    fn repaint_delay(
        &self,
        _ctx: &egui::Context,
        delay: std::time::Duration,
    ) -> Option<std::time::Duration> {
        Some(delay)
    }
    /// Keep waiting when a compositor withholds callbacks (for hidden views).
    fn strict_frame_callbacks(&self) -> bool {
        false
    }
    /// Minimum interval between passes; applies to event bursts as well as timers.
    fn frame_interval(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }
    /// Once per surface, on its context, before its first pass: fonts and
    /// style ([`crate::install`]).
    fn setup(&mut self, ctx: &egui::Context);
    /// One pass on one surface.
    fn show(&mut self, ui: &mut egui::Ui, surface: &SurfaceInfo);
    /// A pass on `surface` was painted and presented (a skipped frame calls
    /// nothing).
    fn presented(&mut self, surface: &SurfaceInfo) {
        let _ = surface;
    }
    /// The pass drew UI but its buffer was not submitted.
    fn paint_skipped(&mut self, _surface: &SurfaceInfo) {}
    /// The surface is going away. Drop textures and wake handles owned by its
    /// context here; output removal does not necessarily produce a last pass.
    fn removed(&mut self, ctx: &egui::Context, surface: &SurfaceInfo) {
        let _ = (ctx, surface);
    }
}

#[derive(Clone, Debug)]
pub struct LayerPresentation {
    /// One-shot keyboard request/release through `keyboard_request`. Repeated
    /// identical values are coalesced; None rearms the next request.
    pub keyboard_request: Option<bool>,
    /// Empty Wayland input region, for passive cards drawn above other clients.
    pub input_passthrough: bool,
    /// Optional output-local logical pointer rectangles. An empty list passes
    /// every pointer event through; keyboard policy remains in LayerOptions.
    pub input_regions: Option<Vec<(i32, i32, i32, i32)>>,
    pub margin: Option<(i32, i32, i32, i32)>,
    pub visible: bool,
    pub exclusive_zone: Option<i32>,
    pub size: Option<(u32, u32)>,
    pub layer: Option<Layer>,
    pub anchor: Option<Anchor>,
}
impl Default for LayerPresentation {
    fn default() -> Self {
        Self {
            keyboard_request: None,
            input_passthrough: false,
            input_regions: None,
            visible: true,
            exclusive_zone: None,
            size: None,
            layer: None,
            anchor: None,
            margin: None,
        }
    }
}

/// Run `program` until the connection ends. With [`Outputs::Compositor`] it
/// also ends when the compositor closes the one surface; with
/// [`Outputs::Each`] surfaces come and go with outputs and it keeps running
/// with none (end it with a signal).
pub fn run<P: LayerProgram + 'static>(options: LayerOptions, program: P) -> Result<(), String> {
    state::run(options, program)
}
