// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The Wayland side of layer surfaces and the loop that drives them.
//!
//! One calloop loop holds the connection, a channel egui's repaint callbacks
//! send on (from any thread: `Context::request_repaint`), and one-shot
//! timers for delayed repaints. After each dispatch every surface that is
//! due and not waiting on a frame callback draws once.

use std::time::{Duration, Instant};

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::globals::GlobalData;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop::channel::{Channel, Event as ChannelEvent, Sender};
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::reexports::calloop::{EventLoop, LoopHandle, RegistrationToken};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::reexports::client::backend::ObjectId;
use smithay_client_toolkit::reexports::client::globals::registry_queue_init;
use smithay_client_toolkit::reexports::client::protocol::{
    wl_callback, wl_keyboard, wl_output, wl_pointer, wl_seat, wl_surface,
};
use smithay_client_toolkit::reexports::client::{Connection, Dispatch, Proxy, QueueHandle};
use smithay_client_toolkit::reexports::protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::WpCursorShapeDeviceV1;
use smithay_client_toolkit::reexports::protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};
use smithay_client_toolkit::reexports::protocols::wp::viewporter::client::{
    wp_viewport::WpViewport, wp_viewporter::WpViewporter,
};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::keyboard::{
    KeyCode, KeyEvent, KeyboardHandler, Keymap, Keysym, Modifiers, RawModifiers, RepeatInfo,
};
use smithay_client_toolkit::seat::pointer::cursor_shape::CursorShapeManager;
use smithay_client_toolkit::seat::pointer::{
    PointerData, PointerEvent, PointerEventKind, PointerHandler,
};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{
    LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure,
};
use smithay_client_toolkit::{
    delegate_compositor, delegate_keyboard, delegate_layer, delegate_output, delegate_pointer,
    delegate_registry, delegate_seat, registry_handlers,
};

use super::gpu::{Gpu, Skipped, Target};
use super::{
    LayerOptions, LayerProgram, Outputs, SurfaceInfo, input, kinetic, origin, scale, timing,
};

#[cfg(test)]
mod remount;
mod visibility;
use visibility::{Manager, Watcher};

/// A repaint asked for: which surface, and in how long.
type Repaint = (u64, Duration);

// The retry backoff and the frame-callback watchdog (a present that failed
// commits nothing, so its callback never comes; wgpu does not report it)
// are in `timing`, tested there.

/// Key repeat until the compositor says otherwise.
const REPEAT: (Duration, Duration) = (Duration::from_millis(600), Duration::from_millis(40));

struct Surface {
    keyboard_request: Option<bool>,
    input_passthrough: bool,
    input_regions: Option<Vec<(i32, i32, i32, i32)>>,
    margin: (i32, i32, i32, i32),
    visible: bool,
    has_buffer: bool,
    unmapped: bool,
    requested: LayerOptions,
    // Field order is load-bearing: the GPU target (a wgpu surface on this
    // `wl_surface`'s raw pointer) drops before `layer`. Do not reorder.
    // `State.gpu` dropping before `State.surfaces` is safe only because wgpu
    // handles are reference-counted: each target keeps its device alive.
    target: Target,
    id: u64,
    output: Option<wl_output::WlOutput>,
    output_name: Option<String>,
    layer: LayerSurface,
    viewport: Option<WpViewport>,
    fractional: Option<WpFractionalScaleV1>,
    visibility: Option<Watcher>,
    ctx: egui::Context,
    events: Vec<egui::Event>,
    origin: origin::Origin,
    size: (u32, u32),
    scale: f32,
    configured: bool,
    dirty: bool,
    frame_pending: bool,
    last_draw: Option<Instant>,
    /// When the frame callback being waited for was asked for.
    pending_since: Option<Instant>,
    /// The generation of the frame callback being waited for.
    frame_gen: u64,
    /// Frames skipped in a row, and when the next attempt may run: the
    /// retry backs off with each skip, whatever else wakes the loop.
    skips: u32,
    retry_at: Option<Instant>,
    /// The watchdog already redrew once without a callback coming back.
    rescued: bool,
    /// The earliest delayed repaint a timer is armed for, and that timer.
    repaint_at: Option<Instant>,
    kinetic: kinetic::Kinetic,
    timer: super::repaint_timer::RepaintTimer,
    focused: bool,
    started: Instant,
}

impl Drop for Surface {
    fn drop(&mut self) {
        logging::debug!(id = self.id, output = ?self.output_name, "layer viewport released");
        // Protocol objects send their destructors only when asked; the layer
        // surface (dropped after this) destroys itself.
        if let Some(viewport) = self.viewport.take() {
            viewport.destroy();
        }
        if let Some(fractional) = self.fractional.take() {
            fractional.destroy();
        }
        if let Some(watcher) = self.visibility.take() {
            watcher.destroy();
        }
    }
}

struct State<P> {
    gpu: Gpu,
    surfaces: Vec<Surface>,
    registry: RegistryState,
    seat: SeatState,
    outputs: OutputState,
    compositor: CompositorState,
    shell: LayerShell,
    visibility: Option<Manager>,
    fractional: Option<WpFractionalScaleManagerV1>,
    viewporter: Option<WpViewporter>,
    cursor_shapes: Option<CursorShapeManager>,
    /// The callback's seat context; other seats retain their own devices/state.
    input: SeatInput,
    active_seat: Option<wl_seat::WlSeat>,
    parked_inputs: Vec<(wl_seat::WlSeat, SeatInput)>,
    program: P,
    options: LayerOptions,
    repaint: Sender<Repaint>,
    handle: LoopHandle<'static, State<P>>,
    next_id: u64,
    exit: bool,
}

// Input devices, focus, holds and repeat timers belong to one Wayland seat.
struct SeatInput {
    pointer: Option<(wl_pointer::WlPointer, wl_seat::WlSeat)>,
    shape_device: Option<WpCursorShapeDeviceV1>,
    /// The surface the pointer is over.
    pointer_over: Option<ObjectId>,
    cursor: egui::CursorIcon,
    /// The keyboard and the seat it belongs to.
    keyboard: Option<(wl_keyboard::WlKeyboard, wl_seat::WlSeat)>,
    keyboard_focus: Option<ObjectId>,
    modifiers: Modifiers,
    /// Keys held, by raw code, as the logical key their press sent: the
    /// release (which types no text) sends the same one.
    held: Vec<(u32, egui::Key)>,
    /// Key repeat: (delay, interval), or none; the key repeating, its timer,
    /// and whether it types text.
    repeat_info: Option<(Duration, Duration)>,
    repeating: Option<(u32, RegistrationToken, bool)>,
    /// The compositor's keymap: which keys repeat (`repeat=no` keys don't).
    keymap: Option<xkbcommon::xkb::Keymap>,
    /// Pointer buttons held, and where the pointer last was (in points).
    buttons: Vec<egui::PointerButton>,
    last_pos: egui::Pos2,
    /// The surface the held buttons were pressed on: their releases go
    /// there, even after the pointer left it.
    button_target: Option<ObjectId>,
}

impl SeatInput {
    fn over(&self, wl: &ObjectId) -> bool {
        self.pointer_over.as_ref() == Some(wl)
    }

    fn pointer_event(
        &mut self,
        wl: &ObjectId,
        visible: bool,
        kind: &PointerEventKind,
        pos: egui::Pos2,
        zoom: f32,
    ) -> Option<egui::Event> {
        if !visible {
            return None;
        }
        // Egui gets nothing from an unmapped button, so it must not count as
        // the first sign of focus: the next scroll would have no position.
        let button = match *kind {
            PointerEventKind::Press { button, .. } | PointerEventKind::Release { button, .. } => {
                Some(input::button(button)?)
            }
            _ => None,
        };
        // The compositor can keep focus across unmap. Motion, a press or
        // a scroll on this mapping is then the first sign of that focus.
        if !matches!(
            kind,
            PointerEventKind::Leave { .. } | PointerEventKind::Release { .. }
        ) {
            if !self.over(wl) {
                self.pointer_over = Some(wl.clone());
            }
            self.last_pos = pos;
        }
        let modifiers = input::modifiers(&self.modifiers);
        Some(match *kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                egui::Event::PointerMoved(pos)
            }
            PointerEventKind::Leave { .. } => {
                if !self.over(wl) {
                    return None;
                }
                self.pointer_over = None;
                egui::Event::PointerGone
            }
            PointerEventKind::Press { .. } | PointerEventKind::Release { .. } => {
                let button = button?;
                let pressed = matches!(kind, PointerEventKind::Press { .. });
                if pressed {
                    if self.button_target.as_ref() != Some(wl) {
                        self.buttons.clear();
                        self.button_target = Some(wl.clone());
                    }
                    if !self.buttons.contains(&button) {
                        self.buttons.push(button);
                    }
                } else {
                    // A release can outlive the mapping that saw its press.
                    if self.button_target.as_ref() != Some(wl) {
                        return None;
                    }
                    let index = self.buttons.iter().position(|b| *b == button)?;
                    self.buttons.remove(index);
                    if self.buttons.is_empty() {
                        self.button_target = None;
                    }
                }
                egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers,
                }
            }
            PointerEventKind::Axis {
                horizontal,
                vertical,
                source,
                ..
            } => {
                // Wheel detents scroll by lines, continuous motion by points.
                let (unit, delta) = if horizontal.discrete != 0 || vertical.discrete != 0 {
                    (
                        egui::MouseWheelUnit::Line,
                        input::wheel(f64::from(horizontal.discrete), f64::from(vertical.discrete)),
                    )
                } else {
                    (
                        egui::MouseWheelUnit::Point,
                        input::wheel(horizontal.absolute, vertical.absolute) / zoom,
                    )
                };
                egui::Event::MouseWheel {
                    source: input::wheel_source(source),
                    unit,
                    delta,
                    // End would discard this frame's delta. The host owns momentum.
                    phase: egui::TouchPhase::Move,
                    modifiers,
                }
            }
        })
    }

    fn forget_pointer(&mut self, wl: &ObjectId) {
        if self.over(wl) {
            self.pointer_over = None;
        }
        if self.button_target.as_ref() == Some(wl) {
            self.button_target = None;
            self.buttons.clear();
        }
    }
}

impl Default for SeatInput {
    fn default() -> Self {
        Self {
            pointer: None,
            shape_device: None,
            pointer_over: None,
            cursor: egui::CursorIcon::Default,
            keyboard: None,
            keyboard_focus: None,
            modifiers: Modifiers::default(),
            held: Vec::new(),
            repeat_info: Some(REPEAT),
            repeating: None,
            keymap: None,
            buttons: Vec::new(),
            last_pos: egui::Pos2::ZERO,
            button_target: None,
        }
    }
}

pub(super) fn run<P: LayerProgram + 'static>(
    options: LayerOptions,
    mut program: P,
) -> Result<(), String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("wayland: {e}"))?;
    let (globals, queue) =
        registry_queue_init::<State<P>>(&conn).map_err(|e| format!("registry: {e}"))?;
    let qh = queue.handle();
    let mut event_loop: EventLoop<'static, State<P>> =
        EventLoop::try_new().map_err(|e| format!("event loop: {e}"))?;
    let handle = event_loop.handle();
    WaylandSource::new(conn.clone(), queue)
        .insert(handle.clone())
        .map_err(|e| format!("wayland source: {e}"))?;
    let (repaint, requests): (Sender<Repaint>, Channel<Repaint>) =
        smithay_client_toolkit::reexports::calloop::channel::channel();
    handle
        .insert_source(requests, |event, _, state: &mut State<P>| {
            if let ChannelEvent::Msg((id, delay)) = event {
                if id == u64::MAX {
                    for surface in &mut state.surfaces {
                        surface.dirty = true;
                    }
                } else {
                    state.request(id, delay);
                }
            }
        })
        .map_err(|e| format!("repaint channel: {e}"))?;
    let control = repaint.clone();
    program.set_waker(std::sync::Arc::new(move || {
        let _ = control.send((u64::MAX, Duration::ZERO));
    }));

    let gpu = Gpu::new(conn.backend().display_ptr().cast())?;
    let mut state = State {
        gpu,
        surfaces: Vec::new(),
        registry: RegistryState::new(&globals),
        seat: SeatState::new(&globals, &qh),
        outputs: OutputState::new(&globals, &qh),
        compositor: CompositorState::bind(&globals, &qh)
            .map_err(|e| format!("wl_compositor: {e}"))?,
        shell: LayerShell::bind(&globals, &qh).map_err(|e| format!("layer shell: {e}"))?,
        visibility: globals.bind(&qh, 1..=1, GlobalData).ok(),
        fractional: globals.bind(&qh, 1..=1, GlobalData).ok(),
        viewporter: globals.bind(&qh, 1..=1, GlobalData).ok(),
        cursor_shapes: CursorShapeManager::bind(&globals, &qh).ok(),
        input: SeatInput::default(),
        active_seat: None,
        parked_inputs: Vec::new(),
        program,
        options,
        repaint,
        handle,
        next_id: 0,
        exit: false,
    };
    if state.options.outputs == Outputs::Compositor {
        state.add_surface(&qh, None)?;
    }
    while !state.exit {
        let wait = state.next_wake();
        event_loop
            .dispatch(wait, &mut state)
            .map_err(|e| format!("dispatch: {e}"))?;
        state.expire_frames();
        state.program.service();
        state.presentations(&qh);
        state.draw_due(&qh);
        if state.program.should_close() {
            break;
        }
    }
    Ok(())
}

impl<P: LayerProgram + 'static> State<P> {
    fn presentations(&mut self, qh: &QueueHandle<Self>) {
        let mut hidden = Vec::new();
        let human_focus = self.human_keyboard_focus().cloned();
        for surface in &mut self.surfaces {
            let info = SurfaceInfo {
                output: surface.output_name.clone(),
                width: surface.size.0,
                height: surface.size.1,
                scale: surface.scale,
            };
            origin::set_human_keyboard(
                &surface.ctx,
                human_focus.as_ref() == Some(&surface.layer.wl_surface().id()),
            );
            let desired = self.program.presentation(&surface.ctx, &info);
            if desired.keyboard_request != surface.keyboard_request {
                if let Some(acquire) = desired.keyboard_request {
                    self.program.keyboard_request(&info, acquire);
                }
                surface.keyboard_request = desired.keyboard_request;
            }
            let input_changed = desired.input_passthrough != surface.input_passthrough
                || desired.input_regions != surface.input_regions;
            if input_changed {
                if desired.input_passthrough || desired.input_regions.is_some() {
                    let region = smithay_client_toolkit::compositor::Region::new(&self.compositor)
                        .expect("tooltip input region");
                    if !desired.input_passthrough {
                        for &(x, y, width, height) in
                            desired.input_regions.as_deref().unwrap_or(&[])
                        {
                            region.add(x, y, width, height);
                        }
                    }
                    surface
                        .layer
                        .wl_surface()
                        .set_input_region(Some(region.wl_region()));
                } else {
                    surface.layer.wl_surface().set_input_region(None);
                }
                surface.input_passthrough = desired.input_passthrough;
                surface.input_regions = desired.input_regions;
                // Batch with the remap configuration below. After detach the
                // layer-shell state is reset: committing a new input region
                // before restoring anchors would commit an invalid 0x0 layer.
            }
            let mut next = surface.requested.clone();
            if let Some(zone) = desired.exclusive_zone {
                next.exclusive_zone = zone;
            }
            if let Some(size) = desired.size {
                next.size = size;
            }
            if let Some(layer) = desired.layer {
                next.layer = layer;
            }
            next.anchor = desired.anchor.unwrap_or(self.options.anchor);
            if !desired.visible {
                hidden.push(surface.id);
                if surface.visible {
                    // A surface hidden before its first buffer has not been
                    // unmapped by the server. Keep its initial configure;
                    // otherwise showing it waits for a configure never owed.
                    if surface.has_buffer {
                        surface.layer.wl_surface().attach(None, 0, 0);
                        surface.layer.commit();
                    }
                    hide_buffer(
                        &mut surface.has_buffer,
                        &mut surface.unmapped,
                        &mut surface.configured,
                    );
                    surface.visible = false;
                    surface.frame_pending = false;
                    surface.pending_since = None;
                    surface.frame_gen = surface.frame_gen.wrapping_add(1);
                    let wl = surface.layer.wl_surface().id();
                    self.input.forget_pointer(&wl);
                    for (_, input) in &mut self.parked_inputs {
                        input.forget_pointer(&wl);
                    }
                    hide_input(
                        &surface.ctx,
                        &mut surface.kinetic,
                        &mut surface.events,
                        &mut surface.repaint_at,
                        &mut surface.dirty,
                    );
                    surface.origin.dropped();
                    visibility::inferred(
                        &mut self.program,
                        &surface.ctx,
                        surface.visibility.is_some(),
                        false,
                    );
                }
                surface.requested = next;
                continue;
            }
            let margin = desired.margin.unwrap_or(surface.margin);
            if !surface.visible || next != surface.requested || margin != surface.margin {
                surface.layer.set_layer(next.layer);
                surface.layer.set_anchor(next.anchor);
                surface.layer.set_exclusive_zone(next.exclusive_zone);
                surface.layer.set_keyboard_interactivity(next.keyboard);
                surface.layer.set_size(next.size.0, next.size.1);
                surface
                    .layer
                    .set_margin(margin.0, margin.1, margin.2, margin.3);
                surface.margin = margin;
                surface.layer.commit();
                if next.layer == super::Layer::Background {
                    if surface.visibility.is_none() {
                        surface.visibility = self.visibility.as_ref().map(|manager| {
                            manager.get_visibility(surface.layer.wl_surface(), qh, surface.id)
                        });
                    }
                } else if let Some(watcher) = surface.visibility.take() {
                    watcher.destroy();
                }
                if surface.unmapped || next.size != surface.requested.size {
                    surface.configured = false;
                }
                surface.visible = true;
                surface.unmapped = false;
                surface.dirty = true;
                surface.requested = next;
                visibility::inferred(
                    &mut self.program,
                    &surface.ctx,
                    surface.visibility.is_some(),
                    true,
                );
            } else if input_changed {
                // Present the new pixels and input policy together: switching
                // to transparent backing must not expose clicks while the
                // previous opaque buffer is still on screen.
                surface.dirty = true;
            }
        }
        for id in hidden {
            self.arm_timer(id);
        }
    }
    fn add_surface(
        &mut self,
        qh: &QueueHandle<Self>,
        output: Option<wl_output::WlOutput>,
    ) -> Result<(), String> {
        let wl = self.compositor.create_surface(qh);
        let layer = self.shell.create_layer_surface(
            qh,
            wl,
            self.options.layer,
            Some(self.options.namespace.clone()),
            output.as_ref(),
        );
        layer.set_anchor(self.options.anchor);
        layer.set_exclusive_zone(self.options.exclusive_zone);
        layer.set_keyboard_interactivity(self.options.keyboard);
        layer.set_size(self.options.size.0, self.options.size.1);
        let id = self.next_id;
        self.next_id += 1;
        // Fractional scaling needs both protocols: the scale, and a viewport
        // to show the larger buffer at the logical size. Otherwise the
        // integer buffer scale applies.
        let (fractional, viewport) = match (&self.fractional, &self.viewporter) {
            (Some(f), Some(v)) => (
                Some(f.get_fractional_scale(layer.wl_surface(), qh, id)),
                Some(v.get_viewport(layer.wl_surface(), qh, GlobalData)),
            ),
            _ => (None, None),
        };
        layer.commit();
        let target = self.gpu.target(layer.wl_surface().id().as_ptr().cast())?;
        let ctx = egui::Context::default();
        let sender = self.repaint.clone();
        ctx.set_request_repaint_callback(move |info| {
            let _ = sender.send((id, info.delay));
        });
        self.program.setup(&ctx);
        let visibility = self
            .visibility
            .as_ref()
            .filter(|_| self.options.layer == super::Layer::Background)
            .map(|manager| manager.get_visibility(layer.wl_surface(), qh, id));
        let output_name = output
            .as_ref()
            .and_then(|o| self.outputs.info(o))
            .and_then(|i| i.name);
        logging::debug!(id, namespace = %self.options.namespace, output = ?output_name, "layer viewport created");
        self.surfaces.push(Surface {
            input_passthrough: false,
            input_regions: None,
            keyboard_request: None,
            margin: (0, 0, 0, 0),
            visible: true,
            has_buffer: false,
            unmapped: false,
            requested: self.options.clone(),
            target,
            id,
            output,
            output_name,
            layer,
            viewport,
            fractional,
            visibility,
            ctx,
            events: Vec::new(),
            origin: origin::Origin::default(),
            size: (0, 0),
            scale: 1.0,
            configured: false,
            dirty: true,
            frame_pending: false,
            last_draw: None,
            pending_since: None,
            frame_gen: 0,
            skips: 0,
            retry_at: None,
            rescued: false,
            repaint_at: None,
            kinetic: kinetic::Kinetic::default(),
            timer: super::repaint_timer::RepaintTimer::default(),
            focused: false,
            started: Instant::now(),
        });
        Ok(())
    }

    /// Drop the surfaces `gone` names, cancelling their timers.
    fn drop_surfaces(&mut self, gone: impl Fn(&Surface) -> bool) {
        let removed: Vec<ObjectId> = self
            .surfaces
            .iter()
            .filter(|s| gone(s))
            .map(|s| s.layer.wl_surface().id())
            .collect();
        let seats: Vec<_> = self
            .active_seat
            .iter()
            .cloned()
            .chain(self.parked_inputs.iter().map(|(seat, _)| seat.clone()))
            .collect();
        for seat in seats {
            self.select_seat(&seat);
            // A surface that goes takes its keyboard focus, key repeat and
            // pointer state with it: no leave event need follow.
            if self
                .input
                .keyboard_focus
                .as_ref()
                .is_some_and(|f| removed.contains(f))
            {
                self.input.keyboard_focus = None;
                self.input.held.clear();
                self.stop_repeat();
            }
            for wl in &removed {
                self.input.forget_pointer(wl);
            }
        }
        let handle = self.handle.clone();
        let program = &mut self.program;
        self.surfaces.retain_mut(|s| {
            if gone(s) {
                s.timer.cancel(&handle);
                program.removed(
                    &s.ctx,
                    &SurfaceInfo {
                        output: s.output_name.clone(),
                        width: s.size.0,
                        height: s.size.1,
                        scale: s.scale,
                    },
                );
                false
            } else {
                true
            }
        });
    }

    fn surface_mut(&mut self, id: u64) -> Option<&mut Surface> {
        self.surfaces.iter_mut().find(|s| s.id == id)
    }

    fn by_wl(&mut self, wl: &ObjectId) -> Option<&mut Surface> {
        self.surfaces
            .iter_mut()
            .find(|s| s.layer.wl_surface().id() == *wl)
    }

    /// A repaint egui asked for: now, or by a one-shot timer.
    fn request(&mut self, id: u64, delay: Duration) {
        let strict = self.program.strict_frame_callbacks();
        let Some(delay) = self
            .surfaces
            .iter()
            .find(|s| s.id == id && s.visible)
            .and_then(|s| self.program.repaint_delay(&s.ctx, delay))
        else {
            return;
        };
        let Some(s) = self.surface_mut(id) else {
            return;
        };
        if delay.is_zero() {
            if !strict {
                s.retry_at = None;
            }
            // Now: any delayed repaint is moot.
            s.dirty = true;
            s.repaint_at = None;
            self.arm_timer(id);
            return;
        }
        // egui uses Duration::MAX for "not until something happens".
        let Some(at) = Instant::now().checked_add(delay) else {
            return;
        };
        s.repaint_at = Some(s.repaint_at.map_or(at, |old| old.min(at)));
        self.arm_timer(id);
    }

    fn arm_timer(&mut self, id: u64) {
        let handle = self.handle.clone();
        let Some(s) = self.surface_mut(id) else {
            return;
        };
        let at = kinetic::deadline(s.repaint_at, s.kinetic.deadline());
        let armed = s.timer.arm(&handle, at, move |state: &mut Self| {
            let now = Instant::now();
            let modifiers = input::modifiers(&state.input.modifiers);
            let allowed = state.surfaces.iter().find(|s| s.id == id).is_some_and(|s| {
                state
                    .program
                    .repaint_delay(&s.ctx, Duration::ZERO)
                    .is_some()
            });
            if let Some(s) = state.surface_mut(id) {
                s.timer.fired();
                if s.repaint_at.is_some_and(|at| at <= now) {
                    s.repaint_at = None;
                    s.dirty |= allowed;
                }
                if !allowed || !s.visible {
                    s.repaint_at = None;
                    s.dirty = false;
                }
                tick_fling(
                    &mut s.kinetic,
                    &mut s.events,
                    now,
                    modifiers,
                    allowed && s.visible,
                    &mut s.dirty,
                );
            }
            state.arm_timer(id);
        });
        if !armed {
            failed_timer(
                &mut s.kinetic,
                &mut s.events,
                &mut s.repaint_at,
                s.visible,
                &mut s.dirty,
            );
        }
    }

    /// Size and scale changed: resize the swapchain and the viewport.
    fn reconfigure(&mut self, id: u64) {
        let Some(at) = self.surfaces.iter().position(|s| s.id == id) else {
            return;
        };
        let s = &mut self.surfaces[at];
        // A scale may arrive before the first configure: keep it until a
        // size does (a 0x0 viewport destination is a protocol error).
        if s.size.0 == 0 || s.size.1 == 0 {
            return;
        }
        let px = scale::buffer_size(s.size, s.scale);
        if let Some(viewport) = &s.viewport {
            viewport.set_destination(s.size.0 as i32, s.size.1 as i32);
        }
        self.gpu.configure(&mut s.target, px);
        s.dirty = true;
    }

    /// How long the loop may block: until a skipped frame retries, or a
    /// frame callback's watchdog runs out; otherwise until an event.
    fn next_wake(&self) -> Option<Duration> {
        let now = Instant::now();
        timing::shortest(
            self.surfaces
                .iter()
                .map(|s| {
                    if s.frame_pending {
                        timing::surface_wait(s.pending_since, None, now)
                    } else if s.visible && s.configured && s.dirty {
                        // A skipped frame waits for its retry deadline.
                        timing::surface_wait(
                            None,
                            timing::draw_at(s.last_draw, self.program.frame_interval(), s.retry_at),
                            now,
                        )
                    } else {
                        None
                    }
                })
                .chain(std::iter::once(
                    self.program
                        .wake_deadline()
                        .map(|at| at.saturating_duration_since(now)),
                )),
        )
    }

    /// Stop waiting on frame callbacks that never came.
    fn expire_frames(&mut self) {
        let now = Instant::now();
        for s in &mut self.surfaces {
            if s.frame_pending && s.pending_since.is_some_and(|t| timing::expired(t, now)) {
                visibility::inferred(&mut self.program, &s.ctx, s.visibility.is_some(), false);
                s.frame_pending = false;
                s.pending_since = None;
                // Wallpaper rescues once and leaves future data events
                // unblocked. A live view probes with wallpaper at a low rate
                // until a real callback confirms visibility again.
                if let Some(delay) =
                    timing::callback_recovery(self.program.strict_frame_callbacks(), s.rescued)
                {
                    s.retry_at = Some(now + delay);
                    s.rescued = true;
                    s.dirty = true;
                }
            }
        }
    }

    fn draw_due(&mut self, qh: &QueueHandle<Self>) {
        let now = Instant::now();
        let due: Vec<u64> = self
            .surfaces
            .iter()
            .filter(|s| s.visible && s.configured && s.dirty && !s.frame_pending)
            .filter(|s| {
                timing::draw_at(s.last_draw, self.program.frame_interval(), s.retry_at)
                    .is_none_or(|t| t <= now)
            })
            .map(|s| s.id)
            .collect();
        for id in due {
            self.draw(qh, id);
        }
    }

    /// One egui pass on one surface, painted and presented.
    fn draw(&mut self, qh: &QueueHandle<Self>, id: u64) {
        let baseline_start = Instant::now();
        let max_texture_side = self.gpu.max_texture_side();
        let Some(at) = self.surfaces.iter().position(|s| s.id == id) else {
            return;
        };
        let s = &mut self.surfaces[at];
        s.dirty = false;
        s.last_draw = Some(Instant::now());
        // egui lays out in points: logical pixels over its zoom factor.
        let zoom = s.ctx.zoom_factor();
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(s.size.0 as f32 / zoom, s.size.1 as f32 / zoom),
            )),
            max_texture_side,
            time: Some(s.started.elapsed().as_secs_f64()),
            events: std::mem::take(&mut s.events),
            focused: s.focused,
            ..egui::RawInput::default()
        };
        raw.viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(s.scale);
        let info = SurfaceInfo {
            output: s.output_name.clone(),
            width: s.size.0,
            height: s.size.1,
            scale: s.scale,
        };
        let program = &mut self.program;
        s.origin.begin(&s.ctx);
        let output = s.ctx.run_ui(raw, |ui| program.show(ui, &info));
        s.origin.end(&s.ctx);
        let cursor = output.platform_output.cursor_icon;
        let wl = s.layer.wl_surface().clone();
        // Each frame callback carries its frame's generation: a late one
        // from an earlier present never clears a newer frame's wait.
        s.frame_gen += 1;
        let generation = s.frame_gen;
        let painted = self.gpu.paint(&mut s.target, output, &s.ctx, || {
            // The present commits the surface: the frame callback goes in
            // with it, so the next pass waits for this one to be shown.
            wl.frame(qh, (id, generation));
        });
        match painted {
            Ok(()) => {
                self.gpu
                    .record_baseline(&s.ctx, baseline_start.elapsed().as_secs_f64(), &info);
                s.has_buffer = true;
                s.frame_pending = true;
                s.pending_since = Some(Instant::now());
                s.skips = 0;
                s.retry_at = None;
                self.program.presented(&info);
            }
            Err(skipped) => {
                self.program.paint_skipped(&info);
                // Either way it draws again on its own deadline, backing off
                // (50 ms doubling to 1 s) while it keeps being skipped.
                s.dirty = true;
                s.retry_at = Some(Instant::now() + timing::retry_after(s.skips));
                s.skips = s.skips.saturating_add(1);
                if matches!(skipped, Skipped::Reconfigure) {
                    self.reconfigure(id);
                }
            }
        }
        if self.input.over(&wl.id()) && cursor != self.input.cursor {
            self.input.cursor = cursor;
            self.set_cursor();
        }
    }

    fn set_cursor(&self) {
        // Cursor requests require the actual enter serial, even when the
        // first event after a remap was motion or a button.
        if let Some(device) = &self.input.shape_device
            && let Some((pointer, _)) = &self.input.pointer
            && let Some(data) = pointer.data::<PointerData>()
            && let Some(serial) = data.latest_enter_serial()
        {
            device.set_shape(serial, input::shape(self.input.cursor));
        }
    }

    fn push_to(&mut self, wl: &ObjectId, event: egui::Event) {
        self.push_input(wl, event, None);
    }

    fn push_input(&mut self, wl: &ObjectId, event: egui::Event, button: Option<u32>) {
        if kinetic::Kinetic::interrupts(&event) {
            self.cancel_kinetic();
        }
        // A host-controlled background must not acquire a continuous render
        // loop merely because the pointer moves over an otherwise idle plot.
        if !self.input_allowed(wl) {
            return;
        }
        let seat = self
            .active_seat
            .as_ref()
            .and_then(|seat| self.seat.info(seat))
            .and_then(|info| info.name);
        if let Some(s) = self.by_wl(wl) {
            s.origin.queued(seat.as_deref(), &event, button);
            s.events.push(event);
            s.dirty = true;
        }
    }

    fn input_allowed(&self, wl: &ObjectId) -> bool {
        self.surfaces
            .iter()
            .find(|s| s.layer.wl_surface().id() == *wl)
            .is_some_and(|s| {
                s.visible && self.program.repaint_delay(&s.ctx, Duration::ZERO).is_some()
            })
    }

    fn key(&mut self, event: &KeyEvent, pressed: bool, repeat: bool) {
        // Accepted policy: keys also drop live drag samples. A key in the
        // release frame therefore suppresses that gesture's pending fling.
        self.cancel_kinetic();
        let Some(focus) = self.input.keyboard_focus.clone() else {
            return;
        };
        let modifiers = input::modifiers(&self.input.modifiers);
        let text = event.utf8.as_deref();
        let code = event.raw_code;
        // A key sends the logical key its press resolved to, for its repeats
        // and its release too: a release types no text, and the modifiers
        // may have changed since the press.
        let logical = if pressed && !repeat {
            let key = input::key(event.keysym.raw(), text);
            self.input.held.retain(|(c, _)| *c != code);
            if let Some(key) = key {
                self.input.held.push((code, key));
            }
            key
        } else if pressed {
            self.input
                .held
                .iter()
                .find(|(c, _)| *c == code)
                .map(|(_, k)| *k)
        } else {
            let at = self.input.held.iter().position(|(c, _)| *c == code);
            at.map(|at| self.input.held.remove(at).1)
        };
        if let Some(key) = logical {
            self.push_to(
                &focus,
                egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat,
                    modifiers,
                },
            );
        }
        if pressed && let Some(text) = input::typed(text, &self.input.modifiers) {
            self.push_to(&focus, egui::Event::Text(text));
        }
    }

    fn cancel_kinetic(&mut self) {
        let ids: Vec<_> = self
            .surfaces
            .iter_mut()
            .map(|s| {
                cancel_fling(&mut s.kinetic, &mut s.events, s.visible, &mut s.dirty);
                s.id
            })
            .collect();
        for id in ids {
            self.arm_timer(id);
        }
    }
}

/// Only deltas are queued momentum. A pending Cancel must never cancel itself.
fn is_momentum(event: &egui::Event) -> bool {
    matches!(
        event,
        egui::Event::MouseWheel {
            source: egui::MouseWheelSource::Momentum,
            phase: egui::TouchPhase::Move,
            ..
        }
    )
}

fn cancel_fling(
    kinetic: &mut kinetic::Kinetic,
    events: &mut Vec<egui::Event>,
    visible: bool,
    dirty: &mut bool,
) {
    let active = kinetic.deadline().is_some() || events.iter().any(is_momentum);
    kinetic.cancel();
    events.retain(|e| !is_momentum(e));
    if active {
        if !events.contains(&cancel_scroll()) {
            events.push(cancel_scroll());
        }
        *dirty |= visible;
    }
}

fn hide_input(
    ctx: &egui::Context,
    kinetic: &mut kinetic::Kinetic,
    events: &mut Vec<egui::Event>,
    repaint_at: &mut Option<Instant>,
    dirty: &mut bool,
) {
    // The context survives unmap. A leave may never arrive, PointerGone
    // keeps buttons down, and synthesising a release could click the widget.
    ctx.input_mut(|input| input.pointer = Default::default());
    ctx.stop_dragging();
    cancel_fling(kinetic, events, false, dirty);
    // Preserve the one Cancel for egui to consume on reshow, clearing other
    // pending input. Later interrupts leave this queue and dirty bit untouched.
    events.retain(|e| *e == cancel_scroll());
    *repaint_at = None;
    *dirty = false;
}

fn restart_fling(
    kinetic: &mut kinetic::Kinetic,
    events: &mut Vec<egui::Event>,
    finger: Option<bool>,
    delta: egui::Vec2,
    stop: [bool; 2],
    visible: bool,
    dirty: &mut bool,
) {
    if kinetic::Kinetic::restarts(finger, delta, stop)
        && (kinetic.deadline().is_some() || events.iter().any(is_momentum))
    {
        // Cancel the coast and its egui tail, but preserve samples from any
        // axis still moving under the finger (a diagonal gesture).
        let live = if delta != egui::Vec2::ZERO && finger != Some(false) {
            kinetic.live_drag()
        } else {
            kinetic::Kinetic::default()
        };
        cancel_fling(kinetic, events, visible, dirty);
        *kinetic = live;
    }
}

fn tick_fling(
    kinetic: &mut kinetic::Kinetic,
    events: &mut Vec<egui::Event>,
    now: Instant,
    modifiers: egui::Modifiers,
    can_draw: bool,
    dirty: &mut bool,
) {
    if !can_draw {
        cancel_fling(kinetic, events, false, dirty);
        return;
    }
    let delta = kinetic.step(now);
    if delta != egui::Vec2::ZERO {
        events.push(egui::Event::MouseWheel {
            source: egui::MouseWheelSource::Momentum,
            unit: egui::MouseWheelUnit::Point,
            delta,
            phase: egui::TouchPhase::Move,
            modifiers,
        });
        *dirty = true;
    }
}

fn failed_timer(
    kinetic: &mut kinetic::Kinetic,
    events: &mut Vec<egui::Event>,
    repaint_at: &mut Option<Instant>,
    visible: bool,
    dirty: &mut bool,
) {
    *repaint_at = None;
    cancel_fling(kinetic, events, visible, dirty);
    // A visible surface can service the failed repaint immediately.
    *dirty |= visible;
}

fn cancel_scroll() -> egui::Event {
    egui::Event::MouseWheel {
        source: egui::MouseWheelSource::Momentum,
        unit: egui::MouseWheelUnit::Point,
        delta: egui::Vec2::ZERO,
        phase: egui::TouchPhase::Cancel,
        modifiers: egui::Modifiers::NONE,
    }
}

/// Only detaching a previously attached buffer unmaps the protocol surface.
fn hide_buffer(has_buffer: &mut bool, unmapped: &mut bool, configured: &mut bool) {
    if *has_buffer {
        *has_buffer = false;
        *unmapped = true;
        *configured = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_fling(t: Instant) -> kinetic::Kinetic {
        let mut k = kinetic::Kinetic::default();
        k.axis(0, t, Some(true), egui::Vec2::splat(10.0), [false; 2]);
        k.axis(
            16,
            t + kinetic::FRAME,
            None,
            egui::Vec2::splat(10.0),
            [false; 2],
        );
        k.axis(16, t + kinetic::FRAME, None, egui::Vec2::ZERO, [true; 2]);
        k
    }

    fn momentum_event(delta: egui::Vec2) -> egui::Event {
        egui::Event::MouseWheel {
            source: egui::MouseWheelSource::Momentum,
            unit: egui::MouseWheelUnit::Point,
            delta,
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        }
    }

    fn interrupts() -> [egui::Event; 3] {
        [
            egui::Event::PointerGone,
            egui::Event::Key {
                key: egui::Key::A,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::PointerButton {
                pos: egui::Pos2::ZERO,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }

    #[test]
    fn hidden_cancel_is_quiet_under_repeated_interrupts() {
        let mut event_loop: EventLoop<'static, usize> = EventLoop::try_new().unwrap();
        let handle = event_loop.handle();
        let mut timer = super::super::repaint_timer::RepaintTimer::default();
        let mut k = test_fling(Instant::now());
        let mut events = vec![momentum_event(egui::Vec2::splat(4.0))];
        let mut dirty = true;
        let mut repaint_at = Some(Instant::now() + Duration::from_secs(2));
        assert!(timer.arm(
            &handle,
            kinetic::deadline(repaint_at, k.deadline()),
            |fired| *fired += 1
        ));
        assert!(timer.is_armed());
        hide_input(
            &egui::Context::default(),
            &mut k,
            &mut events,
            &mut repaint_at,
            &mut dirty,
        );
        assert!(timer.arm(
            &handle,
            kinetic::deadline(repaint_at, k.deadline()),
            |fired| *fired += 1
        ));
        let hidden_events = events.clone();
        assert_eq!(hidden_events, vec![cancel_scroll()]);
        for _ in 0..20 {
            for event in interrupts() {
                assert!(kinetic::Kinetic::interrupts(&event));
                cancel_fling(&mut k, &mut events, false, &mut dirty);
                assert!(timer.arm(
                    &handle,
                    kinetic::deadline(repaint_at, k.deadline()),
                    |fired| *fired += 1
                ));
                assert!(!dirty);
                assert_eq!(events, hidden_events);
                assert!(!timer.is_armed());
            }
        }
        let mut fired = 0;
        event_loop.dispatch(Duration::ZERO, &mut fired).unwrap();
        assert_eq!(fired, 0);
    }

    #[test]
    fn settled_and_consumed_momentum_does_not_dirty_an_unrelated_surface() {
        let mut k = test_fling(Instant::now());
        let mut events = Vec::new();
        while let Some(at) = k.deadline() {
            events.push(momentum_event(k.step(at)));
        }
        // The draw path transfers all pending events into egui's RawInput.
        let _consumed = std::mem::take(&mut events);
        let mut dirty = false;
        for event in interrupts() {
            assert!(kinetic::Kinetic::interrupts(&event));
            cancel_fling(&mut k, &mut events, true, &mut dirty);
            assert!(!dirty);
            assert!(events.is_empty());
            assert_eq!(k.deadline(), None);
        }
    }

    #[test]
    fn zero_delta_restarts_purge_queued_movement_before_cancel() {
        for finger in [Some(true), Some(false)] {
            let mut k = test_fling(Instant::now());
            let mut events = vec![momentum_event(egui::Vec2::splat(4.0))];
            let mut dirty = false;
            let delta = egui::Vec2::ZERO;
            assert!(kinetic::Kinetic::restarts(finger, delta, [false; 2]));
            restart_fling(
                &mut k,
                &mut events,
                finger,
                delta,
                [false; 2],
                true,
                &mut dirty,
            );
            k.axis(32, Instant::now(), finger, delta, [false; 2]);
            assert_eq!(events, vec![cancel_scroll()]);
            assert!(!events.iter().any(is_momentum));
            assert!(dirty);
            assert_eq!(k.deadline(), None);
        }
    }

    #[test]
    fn ordinary_finger_updates_keep_velocity_samples_until_release() {
        let t = Instant::now();
        let mut k = kinetic::Kinetic::default();
        let mut events = Vec::new();
        let mut dirty = false;
        for ms in [0, 16] {
            let delta = egui::Vec2::splat(10.0);
            restart_fling(
                &mut k,
                &mut events,
                Some(true),
                delta,
                [false; 2],
                true,
                &mut dirty,
            );
            k.axis(
                ms,
                t + Duration::from_millis(u64::from(ms)),
                Some(true),
                delta,
                [false; 2],
            );
        }
        k.axis(16, t + kinetic::FRAME, None, egui::Vec2::ZERO, [true; 2]);
        assert!(k.deadline().is_some());
        assert!(events.is_empty());
        assert!(!dirty);
    }

    #[test]
    fn diagonal_restart_cancels_x_but_y_flings_from_live_samples() {
        let t = Instant::now();
        let mut k = kinetic::Kinetic::default();
        let mut events = Vec::new();
        let mut dirty = false;
        k.axis(0, t, Some(true), egui::Vec2::splat(10.0), [false; 2]);
        k.axis(
            16,
            t + Duration::from_millis(16),
            None,
            egui::Vec2::splat(10.0),
            [true, false],
        );
        assert!(k.deadline().is_some());
        let delta = egui::vec2(0.0, 12.0);
        restart_fling(
            &mut k,
            &mut events,
            None,
            delta,
            [false; 2],
            true,
            &mut dirty,
        );
        assert_eq!(events, vec![cancel_scroll()]);
        assert_eq!(k.deadline(), None);
        k.axis(32, t + Duration::from_millis(32), None, delta, [false; 2]);
        // Release immediately after this one update: losing the sample from
        // t=16 would leave y with no velocity and fail to start its fling.
        let release = t + Duration::from_millis(33);
        k.axis(33, release, None, egui::Vec2::ZERO, [false, true]);
        let at = k.deadline().unwrap();
        let coast = k.step(at);
        assert_eq!(coast.x, 0.0);
        let expected = 0.5 * 750.0 * (1.0 - (-(at - release).as_secs_f32() / 0.5).exp());
        assert!((coast.y - expected).abs() < 0.0001);
    }

    #[test]
    fn denied_or_hidden_timer_tick_cancels_queued_and_delivered_momentum() {
        let t = Instant::now();
        for queued in [false, true] {
            let mut k = test_fling(t);
            let at = k.deadline().unwrap();
            let delta = k.step(at);
            let mut events = if queued {
                vec![momentum_event(delta)]
            } else {
                Vec::new()
            };
            let mut dirty = false;
            tick_fling(
                &mut k,
                &mut events,
                at + kinetic::FRAME,
                egui::Modifiers::NONE,
                false,
                &mut dirty,
            );
            assert_eq!(events, vec![cancel_scroll()]);
            assert_eq!(k.deadline(), None);
            assert!(!dirty);
            tick_fling(
                &mut k,
                &mut events,
                at + kinetic::FRAME,
                egui::Modifiers::NONE,
                false,
                &mut dirty,
            );
            assert_eq!(events, vec![cancel_scroll()]);
            assert!(!dirty);
        }
    }

    #[test]
    fn timer_registration_failure_cancels_queued_and_delivered_momentum() {
        let t = Instant::now();
        for visible in [false, true] {
            for queued in [false, true] {
                let mut k = test_fling(t);
                let at = k.deadline().unwrap();
                let delta = k.step(at);
                let mut events = if queued {
                    vec![momentum_event(delta)]
                } else {
                    Vec::new()
                };
                let mut repaint_at = Some(at + Duration::from_secs(1));
                let mut dirty = false;
                failed_timer(&mut k, &mut events, &mut repaint_at, visible, &mut dirty);
                assert_eq!(events, vec![cancel_scroll()]);
                assert_eq!(k.deadline(), None);
                assert_eq!(repaint_at, None);
                assert_eq!(dirty, visible);
            }
        }
    }

    #[test]
    fn leave_a_enter_b_cancels_only_a_once_and_disarms_its_timer() {
        let mut event_loop: EventLoop<'static, usize> = EventLoop::try_new().unwrap();
        let handle = event_loop.handle();
        let mut surfaces = [
            (
                test_fling(Instant::now()),
                Vec::new(),
                false,
                super::super::repaint_timer::RepaintTimer::default(),
            ),
            (
                kinetic::Kinetic::default(),
                Vec::new(),
                false,
                super::super::repaint_timer::RepaintTimer::default(),
            ),
        ];
        let at = surfaces[0].0.deadline();
        assert!(surfaces[0].3.arm(&handle, at, |fired| *fired += 1));
        // Repeated leaves cancel globally via push_to. Enter's PointerMoved does not produce
        // synthetic scroll input; real pointer input is forwarded separately.
        for event in [
            egui::Event::PointerGone,
            egui::Event::PointerGone,
            egui::Event::PointerMoved(egui::Pos2::ZERO),
        ] {
            if kinetic::Kinetic::interrupts(&event) {
                for (k, events, dirty, timer) in &mut surfaces {
                    cancel_fling(k, events, true, dirty);
                    assert!(timer.arm(&handle, k.deadline(), |fired| *fired += 1));
                }
            }
        }
        assert_eq!(surfaces[0].1, vec![cancel_scroll()]);
        assert!(surfaces[0].2);
        assert!(surfaces[1].1.is_empty());
        assert!(!surfaces[1].2);
        assert!(
            surfaces
                .iter()
                .all(|(k, _, _, timer)| k.deadline().is_none() && !timer.is_armed())
        );
        let mut fired = 0;
        event_loop.dispatch(Duration::ZERO, &mut fired).unwrap();
        assert_eq!(fired, 0);
    }

    #[test]
    fn cancel_clears_egui_smoothing_tail() {
        let ctx = egui::Context::default();
        let mut delta = egui::Vec2::ZERO;
        let events = vec![
            egui::Event::MouseWheel {
                source: egui::MouseWheelSource::Momentum,
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 100.0),
                phase: egui::TouchPhase::Move,
                modifiers: egui::Modifiers::NONE,
            },
            cancel_scroll(),
        ];
        ctx.run_ui(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |ui| {
                delta = ui.input(|i| i.smooth_scroll_delta());
            },
        )
        .drop_without_applying_deltas();
        assert_eq!(delta, egui::Vec2::ZERO);
        ctx.run_ui(egui::RawInput::default(), |ui| {
            delta = ui.input(|i| i.smooth_scroll_delta());
        })
        .drop_without_applying_deltas();
        assert_eq!(delta, egui::Vec2::ZERO);
    }

    #[test]
    fn hiding_before_first_buffer_preserves_initial_configure() {
        let (mut buffer, mut unmapped, mut configured) = (false, false, true);
        hide_buffer(&mut buffer, &mut unmapped, &mut configured);
        assert_eq!((buffer, unmapped, configured), (false, false, true));
    }

    #[test]
    fn hiding_attached_buffer_requires_fresh_configure() {
        let (mut buffer, mut unmapped, mut configured) = (true, false, true);
        hide_buffer(&mut buffer, &mut unmapped, &mut configured);
        assert_eq!((buffer, unmapped, configured), (false, true, false));
    }
}

impl<P: LayerProgram + 'static> CompositorHandler for State<P> {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        // The integer scale, only when the fractional one is unavailable.
        let Some(s) = self.by_wl(&surface.id()) else {
            return;
        };
        if s.fractional.is_some() {
            return;
        }
        let factor = new_factor.max(1);
        if s.scale != factor as f32 {
            s.scale = factor as f32;
            surface.set_buffer_scale(factor);
            let id = s.id;
            self.reconfigure(id);
        }
    }

    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _: u32,
    ) {
        // Frame callbacks arrive through the generation-keyed dispatch
        // below, not here.
        let _ = surface;
    }

    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
        self.cancel_kinetic();
    }
}

impl<P: LayerProgram + 'static> OutputHandler for State<P> {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }

    fn new_output(&mut self, _: &Connection, qh: &QueueHandle<Self>, output: wl_output::WlOutput) {
        if self.options.outputs == Outputs::Each
            && let Err(error) = self.add_surface(qh, Some(output))
        {
            eprintln!("toolkit::layer: no surface for a new output: {error}");
        }
    }

    fn update_output(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        let name = self.outputs.info(&output).and_then(|i| i.name);
        for s in &mut self.surfaces {
            if s.output.as_ref() == Some(&output) && s.output_name != name {
                s.output_name = name.clone();
                s.dirty = true;
            }
        }
    }

    fn output_destroyed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        self.drop_surfaces(|s| s.output.as_ref() == Some(&output));
    }
}

impl<P: LayerProgram + 'static> LayerShellHandler for State<P> {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        let wl = layer.wl_surface().id();
        self.drop_surfaces(|s| s.layer.wl_surface().id() == wl);
        if self.surfaces.is_empty() && self.options.outputs == Outputs::Compositor {
            self.exit = true;
        }
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        let asked = self.options.size;
        let Some(s) = self.by_wl(&layer.wl_surface().id()) else {
            return;
        };
        let (mut width, mut height) = configure.new_size;
        if width == 0 {
            width = asked.0;
        }
        if height == 0 {
            height = asked.1;
        }
        if width == 0 || height == 0 {
            logging::info!(output = ?s.output_name, ?asked, size = ?configure.new_size, "layer configure refused: zero size");
            return;
        }
        s.configured = true;
        s.dirty = true;
        // A configure asks for a redraw: don't wait on a frame callback the
        // compositor may withhold (a hidden or powered-down output).
        s.frame_pending = false;
        s.pending_since = None;
        // A configure is a fresh start: whatever made frames skip may be
        // gone, so draw now rather than wait out the backoff.
        s.skips = 0;
        s.retry_at = None;
        s.rescued = false;
        if (width, height) != s.size {
            s.size = (width, height);
            let id = s.id;
            self.reconfigure(id);
        }
    }
}

impl<P: LayerProgram + 'static> SeatHandler for State<P> {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer {
            self.attach_pointer(qh, &seat);
        }
        if capability == Capability::Keyboard {
            self.attach_keyboard(qh, &seat);
        }
    }

    fn remove_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        self.select_seat(&seat);
        // Only the seat that owns a device takes it away.
        if capability == Capability::Pointer {
            self.drop_pointer(&seat);
        }
        if capability == Capability::Keyboard {
            self.drop_keyboard(&seat);
        }
        self.adopt_devices(qh, &seat);
    }

    fn remove_seat(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
        self.select_seat(&seat);
        self.drop_pointer(&seat);
        self.drop_keyboard(&seat);
        self.input = SeatInput::default();
        self.active_seat = None;
        self.parked_inputs.retain(|(owner, _)| owner != &seat);
        self.adopt_devices(qh, &seat);
    }
}

impl<P: LayerProgram + 'static> State<P> {
    fn select_seat(&mut self, seat: &wl_seat::WlSeat) {
        if self.active_seat.as_ref() == Some(seat) {
            return;
        }
        let mut incoming = self
            .parked_inputs
            .iter()
            .position(|(owner, _)| owner == seat)
            .map(|index| self.parked_inputs.swap_remove(index).1)
            .unwrap_or_default();
        std::mem::swap(&mut self.input, &mut incoming);
        if let Some(previous) = self.active_seat.replace(seat.clone()) {
            self.parked_inputs.push((previous, incoming));
        }
    }

    fn select_pointer(&mut self, pointer: &wl_pointer::WlPointer) -> bool {
        let seat = std::iter::once(&self.input)
            .chain(self.parked_inputs.iter().map(|(_, input)| input))
            .find_map(|input| {
                input
                    .pointer
                    .as_ref()
                    .filter(|(device, _)| device == pointer)
                    .map(|(_, seat)| seat.clone())
            });
        if let Some(seat) = seat {
            self.select_seat(&seat);
            true
        } else {
            false
        }
    }

    fn select_keyboard(&mut self, keyboard: &wl_keyboard::WlKeyboard) -> bool {
        let seat = std::iter::once(&self.input)
            .chain(self.parked_inputs.iter().map(|(_, input)| input))
            .find_map(|input| {
                input
                    .keyboard
                    .as_ref()
                    .filter(|(device, _)| device == keyboard)
                    .map(|(_, seat)| seat.clone())
            });
        if let Some(seat) = seat {
            self.select_seat(&seat);
            true
        } else {
            false
        }
    }

    fn keyboard_focused(&self, surface: &ObjectId) -> bool {
        std::iter::once(&self.input)
            .chain(self.parked_inputs.iter().map(|(_, input)| input))
            .any(|input| input.keyboard_focus.as_ref() == Some(surface))
    }

    fn human_keyboard_focus(&self) -> Option<&ObjectId> {
        self.active_seat
            .iter()
            .map(|seat| (seat, &self.input))
            .chain(self.parked_inputs.iter().map(|(seat, input)| (seat, input)))
            .find_map(|(seat, input)| {
                let focus = input.keyboard_focus.as_ref()?;
                (self.seat.info(seat)?.name.as_deref() == Some(origin::HUMAN_SEAT)).then_some(focus)
            })
    }

    fn attach_pointer(&mut self, qh: &QueueHandle<Self>, seat: &wl_seat::WlSeat) {
        self.select_seat(seat);
        if self.input.pointer.is_some() {
            return;
        }
        if let Ok(pointer) = self.seat.get_pointer(qh, seat) {
            if let Some(shapes) = &self.cursor_shapes {
                self.input.shape_device = Some(shapes.get_shape_device(&pointer, qh));
            }
            self.input.pointer = Some((pointer, seat.clone()));
        }
    }

    fn attach_keyboard(&mut self, qh: &QueueHandle<Self>, seat: &wl_seat::WlSeat) {
        self.select_seat(seat);
        if self.input.keyboard.is_some()
            || self.options.keyboard == super::KeyboardInteractivity::None
        {
            return;
        }
        // Repeat is ours (one loop timer), not sctk's: it ends with the
        // key, the focus or the keyboard, whichever goes first.
        self.input.keyboard = self
            .seat
            .get_keyboard::<Self, Self>(qh, seat, None)
            .ok()
            .map(|keyboard| (keyboard, seat.clone()));
    }

    /// Bind every remaining seat's devices; existing bindings are retained.
    fn adopt_devices(&mut self, qh: &QueueHandle<Self>, gone: &wl_seat::WlSeat) {
        for seat in self.seat.seats() {
            if &seat == gone {
                continue;
            }
            let Some(info) = self.seat.info(&seat) else {
                continue;
            };
            if info.has_pointer {
                self.attach_pointer(qh, &seat);
            }
            if info.has_keyboard {
                self.attach_keyboard(qh, &seat);
            }
        }
    }

    /// Release the pointer if `seat` owns it: buttons it holds are released
    /// where it last was (egui keeps them down through `PointerGone`).
    fn drop_pointer(&mut self, seat: &wl_seat::WlSeat) {
        if !self
            .input
            .pointer
            .as_ref()
            .is_some_and(|(_, owner)| owner == seat)
        {
            return;
        }
        self.cancel_kinetic();
        if let Some(device) = self.input.shape_device.take() {
            device.destroy();
        }
        if let Some((pointer, _)) = self.input.pointer.take() {
            pointer.release();
        }
        let held = std::mem::take(&mut self.input.buttons);
        let over = self.input.pointer_over.take();
        // Releases go where the buttons were pressed, even if the pointer
        // has left that surface since.
        let released_on = self.input.button_target.take().or_else(|| over.clone());
        if let Some(target) = released_on.clone() {
            let modifiers = input::modifiers(&self.input.modifiers);
            for button in held {
                self.push_to(
                    &target,
                    egui::Event::PointerButton {
                        pos: self.input.last_pos,
                        button,
                        pressed: false,
                        modifiers,
                    },
                );
            }
        }
        // egui takes a release's position as the pointer's: the surface the
        // releases went to, and the one under the pointer, both see it go.
        let mut gone: Vec<ObjectId> = Vec::new();
        if let Some(target) = released_on {
            gone.push(target);
        }
        if let Some(over) = over
            && !gone.contains(&over)
        {
            gone.push(over);
        }
        for surface in gone {
            self.push_to(&surface, egui::Event::PointerGone);
        }
    }

    /// Release the keyboard if `seat` owns it, with its focus, held keys and
    /// repeat.
    fn drop_keyboard(&mut self, seat: &wl_seat::WlSeat) {
        if !self
            .input
            .keyboard
            .as_ref()
            .is_some_and(|(_, owner)| owner == seat)
        {
            return;
        }
        self.stop_repeat();
        self.input.keymap = None;
        if let Some((keyboard, _)) = self.input.keyboard.take() {
            keyboard.release();
        }
        self.input.held.clear();
        self.input.modifiers = Modifiers::default();
        if let Some(focus) = self.input.keyboard_focus.take() {
            let focused = self.keyboard_focused(&focus);
            self.push_to(&focus, egui::Event::WindowFocused(focused));
            if let Some(s) = self.by_wl(&focus) {
                s.focused = focused;
            }
        }
    }

    /// Repeat `event`'s key while it stays held, at the compositor's rate.
    fn start_repeat(&mut self, event: &KeyEvent) {
        // A modifier press leaves a repeat running (it stops on the next
        // modifier change, below); repeat disabled ends it.
        if event.keysym.is_modifier_key() {
            return;
        }
        // A key the keymap marks `repeat=no` never repeats (and, like a
        // modifier, leaves a running repeat alone). Evdev codes are 8 below
        // XKB's. With no keymap yet (a compositor out of protocol order)
        // keys repeat, unlike sctk's default: deliberate, as before.
        if self
            .input
            .keymap
            .as_ref()
            .is_some_and(|k| !k.key_repeats(KeyCode::new(event.raw_code + 8)))
        {
            return;
        }
        self.stop_repeat();
        let Some((delay, interval)) = self.input.repeat_info else {
            return;
        };
        let code = event.raw_code;
        // Text, not a control character (Backspace, Return and Delete carry
        // those): only text goes stale when modifiers change.
        let types = event
            .utf8
            .as_deref()
            .is_some_and(|t| !t.is_empty() && !t.chars().any(char::is_control));
        let event = event.clone();
        let Some(seat) = self.active_seat.clone() else {
            return;
        };
        let armed = self
            .handle
            .insert_source(Timer::from_duration(delay), move |_, _, state| {
                state.select_seat(&seat);
                if state
                    .input
                    .repeating
                    .as_ref()
                    .is_some_and(|(c, _, _)| *c == code)
                {
                    state.key(&event, true, true);
                    TimeoutAction::ToDuration(interval)
                } else {
                    TimeoutAction::Drop
                }
            });
        if let Ok(timer) = armed {
            self.input.repeating = Some((code, timer, types));
        }
    }

    fn stop_repeat(&mut self) {
        if let Some((_, timer, _)) = self.input.repeating.take() {
            self.handle.remove(timer);
        }
    }
}

impl<P: LayerProgram + 'static> PointerHandler for State<P> {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        if !self.select_pointer(pointer) {
            return;
        }
        for event in events {
            let wl = event.surface.id();
            let Some(surface) = self.by_wl(&wl) else {
                continue;
            };
            // Logical pixels to egui points, at that surface's zoom.
            let zoom = surface.ctx.zoom_factor();
            let visible = surface.visible;
            let pos = egui::pos2(
                event.position.0 as f32 / zoom,
                event.position.1 as f32 / zoom,
            );
            let was_over = self.input.over(&wl);
            let Some(input) = self
                .input
                .pointer_event(&wl, visible, &event.kind, pos, zoom)
            else {
                // A button that means nothing to egui still stops a running scroll.
                if matches!(event.kind, PointerEventKind::Press { .. }) {
                    self.cancel_kinetic();
                }
                continue;
            };
            if matches!(event.kind, PointerEventKind::Enter { .. })
                || (!was_over && self.input.over(&wl))
            {
                self.input.cursor = egui::CursorIcon::Default;
                self.set_cursor();
                // Unlike PointerButton, MouseWheel has no position in egui.
                if matches!(input, egui::Event::MouseWheel { .. }) {
                    self.push_to(&wl, egui::Event::PointerMoved(pos));
                }
            }
            if let PointerEventKind::Axis {
                time,
                horizontal,
                vertical,
                source,
            } = event.kind
                && let egui::Event::MouseWheel { delta, .. } = input
                && self.input_allowed(&wl)
                && let Some(s) = self.by_wl(&wl)
            {
                let finger = source.map(|s| s == wl_pointer::AxisSource::Finger);
                restart_fling(
                    &mut s.kinetic,
                    &mut s.events,
                    finger,
                    delta,
                    [horizontal.stop, vertical.stop],
                    s.visible,
                    &mut s.dirty,
                );
                s.kinetic.axis(
                    time,
                    Instant::now(),
                    finger,
                    delta,
                    [horizontal.stop, vertical.stop],
                );
                let id = s.id;
                self.arm_timer(id);
            }
            let button = match event.kind {
                PointerEventKind::Press { serial, .. }
                | PointerEventKind::Release { serial, .. } => Some(serial),
                _ => None,
            };
            self.push_input(&wl, input, button);
        }
    }
}

impl<P: LayerProgram + 'static> KeyboardHandler for State<P> {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        keyboard: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        serial: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
        if !self.select_keyboard(keyboard) {
            return;
        }
        self.input.keyboard_focus = Some(surface.id());
        let human = self
            .active_seat
            .as_ref()
            .and_then(|seat| self.seat.info(seat))
            .and_then(|info| info.name)
            .as_deref()
            == Some(origin::HUMAN_SEAT);
        let allowed = self.input_allowed(&surface.id());
        if let Some(s) = self.by_wl(&surface.id()) {
            if human {
                s.origin.human_entered(serial);
            }
            s.focused = true;
            s.events.push(egui::Event::WindowFocused(true));
            s.dirty |= allowed;
        }
    }

    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        keyboard: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _: u32,
    ) {
        if !self.select_keyboard(keyboard) {
            return;
        }
        if self.input.keyboard_focus.as_ref() == Some(&surface.id()) {
            self.input.keyboard_focus = None;
            // Keys held now are released elsewhere: their releases never come.
            self.input.held.clear();
            self.stop_repeat();
        }
        let allowed = self.input_allowed(&surface.id());
        let focused = self.keyboard_focused(&surface.id());
        if let Some(s) = self.by_wl(&surface.id()) {
            s.focused = focused;
            s.events.push(egui::Event::WindowFocused(focused));
            s.dirty |= allowed;
        }
    }

    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        keyboard: &wl_keyboard::WlKeyboard,
        serial: u32,
        event: KeyEvent,
    ) {
        if !self.select_keyboard(keyboard) {
            return;
        }
        if let Some(focus) = self.input.keyboard_focus.clone()
            && self.input_allowed(&focus)
            && let Some(surface) = self.by_wl(&focus)
        {
            let key = input::key(event.keysym.raw(), event.utf8.as_deref());
            surface.origin.key_pressed(key, serial);
        }
        self.key(&event, true, false);
        if self.input.keyboard_focus.is_some() {
            self.start_repeat(&event);
        }
    }

    fn repeat_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        keyboard: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        if !self.select_keyboard(keyboard) {
            return;
        }
        // Compositor repeats replace our local timer.
        self.stop_repeat();
        self.key(&event, true, true);
    }

    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        keyboard: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        if !self.select_keyboard(keyboard) {
            return;
        }
        if self
            .input
            .repeating
            .as_ref()
            .is_some_and(|(code, _, _)| *code == event.raw_code)
        {
            self.stop_repeat();
        }
        self.key(&event, false, false);
    }

    fn update_keymap(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        keyboard: &wl_keyboard::WlKeyboard,
        keymap: Keymap<'_>,
    ) {
        if !self.select_keyboard(keyboard) {
            return;
        }
        use xkbcommon::xkb;
        // A running repeat was armed under the old keymap: it stops.
        self.stop_repeat();
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        self.input.keymap = xkb::Keymap::new_from_string(
            &context,
            keymap.as_string(),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        );
    }

    fn update_repeat_info(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        keyboard: &wl_keyboard::WlKeyboard,
        info: RepeatInfo,
    ) {
        if !self.select_keyboard(keyboard) {
            return;
        }
        // New settings apply from the next press; a running repeat stops.
        self.stop_repeat();
        self.input.repeat_info = match info {
            RepeatInfo::Repeat { rate, delay } => Some((
                Duration::from_millis(u64::from(delay)),
                Duration::from_secs(1) / rate.get(),
            )),
            RepeatInfo::Disable => None,
        };
    }

    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        keyboard: &wl_keyboard::WlKeyboard,
        _: u32,
        modifiers: Modifiers,
        _: RawModifiers,
        _: u32,
    ) {
        if !self.select_keyboard(keyboard) {
            return;
        }
        self.input.modifiers = modifiers;
        // A repeating key that types text would keep typing what it typed
        // under the old modifiers: stop it. Backspace, arrows and the like
        // repeat on.
        if self
            .input
            .repeating
            .as_ref()
            .is_some_and(|(_, _, types)| *types)
        {
            self.stop_repeat();
        }
        if let Some(focus) = self.input.keyboard_focus.clone() {
            let m = input::modifiers(&modifiers);
            self.push_to(&focus, egui::Event::ModifiersChanged(m));
        }
    }
}

impl<P: LayerProgram + 'static> ProvidesRegistryState for State<P> {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

// The fractional-scale and viewporter objects: only `preferred_scale` is an
// event, keyed by the surface id it was made for.
impl<P: LayerProgram + 'static> Dispatch<WpFractionalScaleManagerV1, GlobalData> for State<P> {
    fn event(
        _: &mut Self,
        _: &WpFractionalScaleManagerV1,
        _: <WpFractionalScaleManagerV1 as Proxy>::Event,
        _: &GlobalData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl<P: LayerProgram + 'static> Dispatch<WpFractionalScaleV1, u64> for State<P> {
    fn event(
        state: &mut Self,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        id: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale: value } = event
            && let Some(s) = state.surface_mut(*id)
        {
            let scale = scale::from_120ths(value);
            if s.scale != scale {
                s.scale = scale;
                state.reconfigure(*id);
            }
        }
    }
}

impl<P: LayerProgram + 'static> Dispatch<wl_callback::WlCallback, (u64, u64)> for State<P> {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        &(id, generation): &(u64, u64),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { callback_data } = event
            && let Some(s) = state.surface_mut(id)
            && s.frame_gen == generation
        {
            s.frame_pending = false;
            s.pending_since = None;
            s.rescued = false;
            let ctx = s.ctx.clone();
            let info = SurfaceInfo {
                output: s.output_name.clone(),
                width: s.size.0,
                height: s.size.1,
                scale: s.scale,
            };
            s.retry_at = None;
            let authoritative = s.visibility.is_some();
            visibility::inferred(&mut state.program, &ctx, authoritative, true);
            state.program.frame(&info, callback_data);
        }
    }
}

impl<P: LayerProgram + 'static> Dispatch<WpViewporter, GlobalData> for State<P> {
    fn event(
        _: &mut Self,
        _: &WpViewporter,
        _: <WpViewporter as Proxy>::Event,
        _: &GlobalData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl<P: LayerProgram + 'static> Dispatch<WpViewport, GlobalData> for State<P> {
    fn event(
        _: &mut Self,
        _: &WpViewport,
        _: <WpViewport as Proxy>::Event,
        _: &GlobalData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_compositor!(@<P: LayerProgram + 'static> State<P>);
delegate_output!(@<P: LayerProgram + 'static> State<P>);
delegate_layer!(@<P: LayerProgram + 'static> State<P>);
delegate_seat!(@<P: LayerProgram + 'static> State<P>);
delegate_pointer!(@<P: LayerProgram + 'static> State<P>);
delegate_keyboard!(@<P: LayerProgram + 'static> State<P>);
delegate_registry!(@<P: LayerProgram + 'static> State<P>);
