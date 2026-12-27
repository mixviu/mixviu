// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Hot corners on the viud host.
//!
//! [`Corners`] is the engine-free half: policy's detector and press
//! ownership on one output at a time, in output-local logical coordinates,
//! with the topics it earned queued for the Bus. [`sample`] and [`button`]
//! are the two call-outs seat makes from the pointer path, BEFORE
//! anything is forwarded to a client or to the canvas edge pan. The dwell timer is
//! the host's: it arms a one-shot at [`Corners::next_deadline`] and calls
//! [`Corners::tick`], so nothing polls.
//!
//! Outputs are named by their smithay name here; the Bus host turns the name
//! into the `o_<slug>` key when it publishes.
//!
//! Corner supremacy over pointer constraints: when a corner engages, the
//! human pointer's active
//! constraint is deactivated so a confined game cannot trap the cursor out of
//! the corner; a constraint broken (or, in the engine's `new_constraint`,
//! declined) while a corner is engaged is re-activated by the first real motion
//! sample outside every corner, never by a detector reset. A LOCKED pointer
//! never moves and so never reaches a corner (a known limit); Super+Escape
//! remains the guaranteed fullscreen exit.
//!
//! Not here yet: the hover/flash affordance, with the furniture drawing work.

use dispatcher::wire::trait_::wire_trait::WireTrait;
use std::time::Instant;

pub use policy::corner::{CORNER_CLICK_SLOP_PX, CORNER_DEFAULT_DEADZONE_PX};
use policy::corner::{
    Corner, CornerConfig, CornerDetector, CornerEvent, CornerEvents, CornerPresses, CornerTopic,
    PressFacts,
};
use smithay::utils::{Physical, Point};
use smithay::wayland::pointer_constraints::with_pointer_constraint;

use crate::state::Loop;
use smithay::reexports::wayland_server::backend::ClientId;
use std::collections::BTreeMap;
type PanelClaim = (
    String,
    String,
    Option<ClientId>,
    Option<u64>,
    String,
    String,
    Option<String>,
);
static PANEL_INPUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn enable_panel_input() {
    PANEL_INPUT.store(true, std::sync::atomic::Ordering::Release);
}
pub fn panel_input_enabled() -> bool {
    PANEL_INPUT.load(std::sync::atomic::Ordering::Acquire)
}

/// The corner state of the viud host.
#[derive(Debug)]
pub struct Corners {
    agent: Option<Box<Corners>>,
    config: CornerConfig,
    detector: CornerDetector,
    presses: CornerPresses,
    /// The output the detector samples (smithay name) and its logical size.
    region: Option<(String, (f64, f64))>,
    /// The last sample, output-local logical: the dwell timer and a
    /// release's re-sample sample here again.
    last: Option<(f64, f64)>,
    clock: Instant,
    topics: Vec<CornerTopic>,
    /// Bumped when the configuration changes (a set, or the first entry
    /// ending discovery): the edge pass and `viud.truth` must see it.
    changes: u64,
    /// An injected move with `corners: false` is running: sampling resets
    /// instead (an engaged or dwelling corner is still left).
    suppressed: bool,
    panel_presses: BTreeMap<u32, (PanelClaim, Corner)>,
}

impl Default for Corners {
    fn default() -> Self {
        let config = CornerConfig::default();
        Self {
            agent: None,
            config,
            detector: CornerDetector::new(config, (0.0, 0.0)),
            presses: CornerPresses::default(),
            region: None,
            last: None,
            clock: Instant::now(),
            topics: Vec::new(),
            changes: 0,
            suppressed: false,
            panel_presses: BTreeMap::new(),
        }
    }
}

impl Corners {
    pub fn for_seat(&self, seat: surfaces::SeatKind) -> Option<&Self> {
        match seat {
            surfaces::SeatKind::Human => Some(self),
            surfaces::SeatKind::Agent => self.agent.as_deref(),
        }
    }

    pub fn agent_pressed(&self) -> bool {
        self.agent
            .as_ref()
            .is_some_and(|agent| !agent.presses.is_empty())
    }
    /// The same configuration, with independent detector and press ownership.
    pub fn for_seat_mut(&mut self, seat: surfaces::SeatKind) -> &mut Self {
        if seat == surfaces::SeatKind::Human {
            return self;
        }
        let config = self.config;
        self.agent.get_or_insert_with(|| {
            let mut corners = Self::default();
            corners.set_config(config);
            Box::new(corners)
        })
    }

    pub fn seats_deadline(&self) -> Option<Instant> {
        self.next_deadline()
            .into_iter()
            .chain(self.agent.as_ref().and_then(|agent| agent.next_deadline()))
            .min()
    }

    pub fn tick_seats(&mut self) {
        self.tick();
        if let Some(agent) = self.agent.as_mut() {
            agent.tick();
        }
    }

    pub fn clear_agent(&mut self) {
        if let Some(agent) = self.agent.as_mut() {
            agent.reset();
            agent.presses = CornerPresses::default();
            agent.panel_presses.clear();
        }
    }

    /// Lost authority also cancels corner actions not yet delivered to the Bus.
    /// Pointer-off alone keeps already-earned clicks, just like a device leave.
    pub fn cancel_agent(&mut self) {
        if let Some(agent) = self.agent.as_mut() {
            agent.topics.clear();
        }
        self.clear_agent();
    }

    pub fn config(&self) -> CornerConfig {
        self.config
    }

    /// `comp.input.pointer.move {corners: false}` (comp
    /// `InjectionState::suppress_corners`), for the duration of one move.
    pub fn set_suppressed(&mut self, suppressed: bool) {
        self.suppressed = suppressed;
    }

    /// Configuration changes so far (see the field).
    pub fn changes(&self) -> u64 {
        self.changes
    }

    /// The output the detector is on (smithay name).
    pub fn output(&self) -> Option<&str> {
        self.region.as_ref().map(|(name, _)| name.as_str())
    }

    pub fn engaged(&self) -> Option<Corner> {
        self.detector.engaged_corner()
    }

    /// The hotspot the pointer is in, dwelled or not.
    pub fn contact(&self) -> Option<Corner> {
        self.detector.contact_corner()
    }

    /// Buttons the corners own (pressed on an engaged corner, not yet released).
    pub fn owned_buttons(&self) -> Vec<u32> {
        self.presses.owned().collect()
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.clock.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// When the pending dwell completes; `None` while nothing is pending.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.detector
            .next_deadline_ms()
            .map(|ms| self.clock + std::time::Duration::from_millis(ms))
    }

    /// The topics earned since the last call, in order.
    pub fn take_topics(&mut self) -> Vec<CornerTopic> {
        std::mem::take(&mut self.topics)
    }

    /// One pointer sample on `output` (logical `size`), at `local` (output
    /// logical) after an attempted motion of `attempted` (the outward push
    /// a pinned cursor still makes). Returns whether the pointer is in a
    /// hotspot, dwelled or not: corner bands win over the canvas edge pan.
    pub fn sample(
        &mut self,
        output: &str,
        size: (f64, f64),
        local: (f64, f64),
        attempted: (f64, f64),
        session_lock: bool,
    ) -> bool {
        if session_lock {
            self.reset();
            return false;
        }
        if self
            .region
            .as_ref()
            .is_none_or(|(name, region_size)| name != output || *region_size != size)
        {
            self.reset();
            self.region = Some((output.to_string(), size));
            let events = self.detector.reconfigure(self.config, size);
            self.emit(events);
        }
        let before = self.detector.contact_corner();
        let events = self.detector.sample(self.now_ms(), local, attempted);
        if PANEL_INPUT.load(std::sync::atomic::Ordering::Acquire) {
            let after = self.detector.contact_corner();
            if after != before
                && let Some(corner) = after
            {
                self.topics.push(CornerTopic::Input {
                    output: output.into(),
                    corner,
                    phase: "engaged",
                    button: None,
                    consumed: false,
                });
            }
            for event in events.iter().flatten() {
                if let CornerEvent::Entered { corner, .. } = event {
                    self.topics.push(CornerTopic::Input {
                        output: output.into(),
                        corner: *corner,
                        phase: "dwelled",
                        button: None,
                        consumed: false,
                    });
                }
            }
        }
        self.emit(events);
        self.presses.pointer_moved(local, CORNER_CLICK_SLOP_PX);
        self.last = Some(local);
        self.detector.contact_corner().is_some()
    }

    /// The dwell timer fired: sample the resting pointer again.
    pub fn tick(&mut self) {
        let (Some((output, size)), Some(local)) = (self.region.clone(), self.last) else {
            return;
        };
        self.sample(&output, size, local, (0.0, 0.0), false);
    }

    /// The pointer left every output (or corners were suppressed): leave
    /// any engaged corner and cancel owed clicks; ownership stays.
    pub fn reset(&mut self) {
        self.presses.cancel_all();
        let events = self.detector.reset();
        self.emit(events);
        self.region = None;
        self.last = None;
    }

    /// A button went down. Returns whether the corners consume it (the press,
    /// and later its release, never reach a client).
    pub fn press(&mut self, button: u32, modifiers: Vec<&'static str>, session_lock: bool) -> bool {
        self.press_with_contact(button, modifiers, session_lock, false)
    }
    fn press_with_contact(
        &mut self,
        button: u32,
        modifiers: Vec<&'static str>,
        session_lock: bool,
        panel: bool,
    ) -> bool {
        let engaged = self.region.as_ref().and_then(|(output, _)| {
            Some((
                output.clone(),
                if panel {
                    self.detector.contact_corner()?
                } else {
                    self.detector.engaged_corner()?
                },
                self.detector.engaged_dwell_ms().unwrap_or(0),
            ))
        });
        self.presses.consume_press(
            button,
            PressFacts {
                session_lock,
                engaged,
                position: self.last.unwrap_or_default(),
                modifiers,
            },
        )
    }

    /// A button came up. Returns whether the corners consume it; a click still
    /// owed is re-checked against the corner at the pointer first.
    pub fn release(&mut self, button: u32) -> bool {
        if !self.presses.owns(button) {
            return false;
        }
        if self.presses.owes_click(button) {
            self.tick();
        }
        if let Some(topics) = self.presses.consume_release(button) {
            self.topics.extend(topics);
        }
        true
    }

    /// `props.set input.corners.*`: a change
    /// to a detection leaf ends any engagement.
    pub fn set_config(&mut self, config: CornerConfig) {
        if let Some(agent) = self.agent.as_mut() {
            agent.set_config(config);
        }
        if config == self.config {
            return;
        }
        self.config = config;
        self.changes = self.changes.wrapping_add(1);
        let size = self.region.as_ref().map_or((0.0, 0.0), |(_, size)| *size);
        let events = self.detector.reconfigure(config, size);
        self.emit(events);
    }

    fn emit(&mut self, events: CornerEvents) {
        let Some((output, _)) = self.region.clone() else {
            return;
        };
        for event in events.into_iter().flatten() {
            match event {
                CornerEvent::Left { .. } => self.presses.cancel_all(),
                // The first reveal of any kind ends the discovery flash.
                CornerEvent::Entered { .. } if self.config.discovery => {
                    self.config.discovery = false;
                    self.changes = self.changes.wrapping_add(1);
                }
                CornerEvent::Entered { .. } => {}
            }
        }
        self.topics
            .extend(CornerTopic::from_events(&output, events));
    }
}

/// The seat motion call-out: `position` is the cursor in the physical
/// screen space of the output it is on (`screen`, that output's physical
/// size), `attempted` the physical motion it tried to make. Returns whether
/// the pointer is in a corner hotspot.
pub fn sample(
    lp: &mut Loop,
    position: Point<f64, Physical>,
    screen: (f64, f64),
    attempted: (f64, f64),
) -> bool {
    if lp.inner.comp.corners.suppressed {
        lp.inner.comp.corners.reset();
        return false;
    }
    let Some((name, scale)) = cursor_output(lp) else {
        lp.inner.comp.corners.reset();
        return false;
    };
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let locked = super::session_lock::active(lp);
    let was_engaged = lp.inner.comp.corners.engaged().is_some();
    let hot = lp.inner.comp.corners.sample(
        &name,
        (screen.0 / scale, screen.1 / scale),
        (position.x / scale, position.y / scale),
        (attempted.0 / scale, attempted.1 / scale),
        locked,
    );
    sync_constraint_state(lp, was_engaged);
    hot
}

fn sync_constraint_state(lp: &mut Loop, was_engaged: bool) {
    let engaged = lp.inner.comp.corners.engaged().is_some();
    lp.state.seat.corner_engaged = engaged;
    if engaged && !was_engaged {
        break_constraint(lp);
        lp.state.seat.constraint_deferred = true;
    } else if !engaged && !lp.state.seat.fullscreen_edge && lp.state.seat.constraint_deferred {
        lp.state.seat.constraint_deferred = false;
        activate_pending_constraint(lp);
    }
}

/// The human pointer's focused
/// surface's ACTIVE constraint is deactivated (the corner wins).
fn break_constraint(lp: &mut Loop) {
    let Some(pointer) = lp.state.seat.seat.get_pointer() else {
        return;
    };
    let Some(surface) = pointer.current_focus() else {
        return;
    };
    // The engine's own deactivate (vendored smithay's takes the state, the
    // surface and the pointer), which also routes the unlock hint as every
    // other deactivation does. A no-op without an active constraint.
    lp.state.deactivate_constraint_for(&surface, &pointer);
}

/// The focused surface's
/// pending constraint is activated, under the same conditions the engine's
/// `new_constraint` activates one (the surface has the keyboard, the hand
/// tool is not suspending constraints).
fn activate_pending_constraint(lp: &mut Loop) {
    if lp.state.seat.constraints_suspended {
        return;
    }
    let Some(pointer) = lp.state.seat.seat.get_pointer() else {
        return;
    };
    let Some(surface) = pointer.current_focus() else {
        return;
    };
    if !lp.state.seat.is_keyboard_focused(&surface) {
        return;
    }
    with_pointer_constraint(&surface, &pointer, |constraint| {
        if let Some(constraint) = constraint
            && !constraint.is_active()
        {
            constraint.activate();
        }
    });
}

fn panel_claim(panels: &super::panels::Panels, output: &str, corner: Corner) -> Option<PanelClaim> {
    let edge = corner.summoned_edge();
    let holder = panels.holders.get(&(output.into(), edge.into()))?;
    if holder.stalled || holder.reporter.is_none() {
        return None;
    }
    Some((
        output.into(),
        edge.into(),
        holder.owner.clone(),
        holder.generation,
        holder.reporter.clone()?,
        holder.surface.clone(),
        holder.reporter_connection.clone(),
    ))
}

// Relative motion leaves the accumulator on the inclusive output extent, but
// samples corners just inside it. Use that same half-open sample
// for buttons, or re-sampling a stationary right/bottom edge resets the corner.
/// Clamp a physical sample inside the output, including partial logical pixels.
/// Shared by motion and button sampling; the hardware accumulator stays intact.
pub fn clamp_to_last_output_pixel(
    point: Point<f64, Physical>,
    screen: (f64, f64),
) -> Point<f64, Physical> {
    // Wide enough to stay inside once divided by the scale: the next float
    // below 3840 divided by 1.75 can round back to the edge itself.
    const INSET: f64 = 1.0 / 1024.0;
    Point::from((
        point.x.clamp(0.0, (screen.0 - INSET).max(0.0)),
        point.y.clamp(0.0, (screen.1 - INSET).max(0.0)),
    ))
}

/// Early ownership is compositor authority, bound to a live panel incarnation.
/// Every owned release is consumed even after departure, disconnect or lock;
/// losing the claim cancels the action, never the ownership of the release.
pub fn panel_button(lp: &mut Loop, button: u32, pressed: bool) -> bool {
    panel_button_on(lp, surfaces::SeatKind::Human, button, pressed)
}

pub fn panel_button_on(
    lp: &mut Loop,
    seat: surfaces::SeatKind,
    button: u32,
    pressed: bool,
) -> bool {
    if !PANEL_INPUT.load(std::sync::atomic::Ordering::Acquire) {
        return false;
    }
    let pointer = seat_pointer(lp, seat);
    let locked = super::session_lock::active(lp);
    let modifiers = super::injection::seat(lp, seat)
        .and_then(|seat| seat.get_keyboard())
        .map(|keyboard| {
            let state = keyboard.modifier_state();
            [
                (state.shift, "shift"),
                (state.ctrl, "ctrl"),
                (state.alt, "alt"),
                (state.logo, "super"),
            ]
            .into_iter()
            .filter_map(|(on, name)| on.then_some(name))
            .collect()
        })
        .unwrap_or_default();
    let was_engaged = lp.inner.comp.corners.for_seat_mut(seat).engaged().is_some();
    let comp = &mut lp.inner.comp;
    let corners = comp.corners.for_seat_mut(seat);
    let before = corners.topics.len();
    let consumed = resample_and_claim(
        corners,
        pointer,
        button,
        pressed,
        locked,
        modifiers,
        |output, corner| panel_claim(&comp.panels, output, corner),
    );
    // This topic is queued only after the owned release passes the click
    // and live panel claim checks, before the Bus can deliver it to Quoin.
    for topic in &corners.topics[before..] {
        if let CornerTopic::Input {
            output,
            corner,
            phase: "clicked",
            ..
        } = topic
            && let Some((output, edge, owner, generation, reporter, surface, reporter_connection)) =
                panel_claim(&comp.panels, output, *corner)
        {
            let layer = comp.panels.holders[&(output.clone(), edge.clone())]
                .id
                .and_then(|id| comp.registry.get(id))
                .filter(|record| record.role() == surfaces::SurfaceRole::Layer)
                .map(|record| (record.id(), record.generation()));
            comp.panels.corner_focus.insert(
                (output, edge, seat),
                super::panels::CornerFocusClick {
                    serial: smithay::utils::SERIAL_COUNTER.next_serial(),
                    reporter,
                    reporter_connection,
                    generation,
                    surface,
                    owner,
                    layer,
                    claimed: false,
                },
            );
        }
    }
    sync_seat_constraint(lp, seat, was_engaged);
    consumed
}

struct ButtonPointer {
    output: String,
    size: (f64, f64),
    scale: f64,
    local: Point<f64, Physical>,
}

fn seat_pointer(lp: &Loop, seat: surfaces::SeatKind) -> Option<ButtonPointer> {
    if seat == surfaces::SeatKind::Human {
        let point = lp.inner.pointer().motion;
        let output = select_pointer_output(
            lp.inner.space_state().state.outputs(),
            lp.inner.cursor_output.as_deref(),
        )?;
        return button_pointer(&output, Point::from((point.x, point.y)));
    }
    let (x, y) = lp.inner.comp.injection.agent_pointer?;
    let space = &lp.inner.host_space().state;
    for output in space.outputs() {
        let geometry = space.output_geometry(output)?;
        if geometry.to_f64().contains(Point::from((x, y))) {
            let scale = output.current_scale().fractional_scale();
            return button_pointer(
                output,
                Point::from((
                    (x - f64::from(geometry.loc.x)) * scale,
                    (y - f64::from(geometry.loc.y)) * scale,
                )),
            );
        }
    }
    None
}

/// Agent coordinates stay in host Space; only the detector sample is output-local.
pub fn sample_agent(lp: &mut Loop) -> bool {
    let seat = surfaces::SeatKind::Agent;
    let pointer = seat_pointer(lp, seat);
    let locked = super::session_lock::active(lp);
    let corners = lp.inner.comp.corners.for_seat_mut(seat);
    let was_engaged = corners.engaged().is_some();
    let hot = if let Some(pointer) = pointer.filter(|_| !corners.suppressed) {
        let local = clamp_to_last_output_pixel(pointer.local, pointer.size);
        corners.sample(
            &pointer.output,
            (
                pointer.size.0 / pointer.scale,
                pointer.size.1 / pointer.scale,
            ),
            (local.x / pointer.scale, local.y / pointer.scale),
            (0.0, 0.0),
            locked,
        )
    } else {
        corners.reset();
        false
    };
    sync_seat_constraint(lp, seat, was_engaged);
    hot
}

fn sync_seat_constraint(lp: &mut Loop, seat: surfaces::SeatKind, was_engaged: bool) {
    if seat == surfaces::SeatKind::Human {
        sync_constraint_state(lp, was_engaged);
        return;
    }
    let engaged = lp.inner.comp.corners.for_seat_mut(seat).engaged().is_some();
    lp.state.seat.agent_corner_engaged = engaged;
    let Some(handle) = super::injection::seat(lp, seat) else {
        return;
    };
    let Some(pointer) = handle.get_pointer() else {
        return;
    };
    let Some(surface) = pointer.current_focus() else {
        return;
    };
    if engaged && !was_engaged {
        lp.state.deactivate_constraint_for(&surface, &pointer);
        lp.state.seat.agent_constraint_deferred = true;
    } else if !engaged
        && lp.state.seat.agent_constraint_deferred
        && handle
            .get_keyboard()
            .and_then(|k| k.current_focus())
            .as_ref()
            == Some(&surface)
    {
        lp.state.seat.agent_constraint_deferred = false;
        with_pointer_constraint(&surface, &pointer, |constraint| {
            if let Some(constraint) = constraint
                && !constraint.is_active()
            {
                constraint.activate();
            }
        });
    }
}

pub fn tick_seats(lp: &mut Loop) {
    let human = lp.inner.comp.corners.engaged().is_some();
    let agent = lp
        .inner
        .comp
        .corners
        .for_seat_mut(surfaces::SeatKind::Agent)
        .engaged()
        .is_some();
    lp.inner.comp.corners.tick_seats();
    sync_constraint_state(lp, human);
    sync_seat_constraint(lp, surfaces::SeatKind::Agent, agent);
}

fn button_pointer(
    output: &smithay::output::Output,
    local: Point<f64, Physical>,
) -> Option<ButtonPointer> {
    Some(ButtonPointer {
        output: output.name(),
        size: super::output_scale::physical_size(output)?,
        scale: output.current_scale().fractional_scale(),
        local,
    })
}

// Both press and release take this path. The seat uses its return value to
// stop routing before any client; tests exercise this same ownership boundary.
fn resample_and_claim(
    corners: &mut Corners,
    pointer: Option<ButtonPointer>,
    button: u32,
    pressed: bool,
    locked: bool,
    modifiers: Vec<&'static str>,
    mut claim_for: impl FnMut(&str, Corner) -> Option<PanelClaim>,
) -> bool {
    let sampled = if let Some(pointer) = pointer.filter(|_| !corners.suppressed) {
        let scale = if pointer.scale.is_finite() && pointer.scale > 0.0 {
            pointer.scale
        } else {
            1.0
        };
        let local = clamp_to_last_output_pixel(pointer.local, pointer.size);
        corners.sample(
            &pointer.output,
            (pointer.size.0 / scale, pointer.size.1 / scale),
            (local.x / scale, local.y / scale),
            (0.0, 0.0),
            locked,
        );
        true
    } else {
        corners.reset();
        false
    };
    if !pressed {
        let Some((claim, corner)) = corners.panel_presses.remove(&button) else {
            return false;
        };
        if !claim_for(&claim.0, corner).is_some_and(|now| {
            now.0 == claim.0
                && now.1 == claim.1
                && now.3 == claim.3
                && now.4 == claim.4
                && now.5 == claim.5
                && now.6 == claim.6
                && (claim.2.is_none() || now.2 == claim.2)
        }) || locked
        {
            corners.presses.cancel(button);
        }
        let clicked = corners.presses.owes_click(button);
        corners.release(button);
        // Reset keeps ownership but cancels the action. Without a live sample
        // there is no new corner input observation to publish for this release.
        if !sampled {
            return true;
        }
        if clicked {
            corners.topics.push(CornerTopic::Input {
                output: claim.0.clone(),
                corner,
                phase: "clicked",
                button: Some(button),
                consumed: true,
            });
        }
        corners.topics.push(CornerTopic::Input {
            output: claim.0,
            corner,
            phase: "released",
            button: Some(button),
            consumed: true,
        });
        return true;
    }
    if corners.panel_presses.contains_key(&button) {
        return true;
    }
    let Some(corner) = corners.contact() else {
        return false;
    };
    let Some(output) = corners.output().map(str::to_owned) else {
        return false;
    };
    // The global hotspot is viud's even while its renderer is starting or
    // disconnected. A missing live claim cancels the resulting action on
    // release; it must never turn the early press into an application click.
    let claim = claim_for(&output, corner).unwrap_or_else(|| {
        (
            output.clone(),
            corner.summoned_edge().into(),
            None,
            None,
            String::new(),
            String::new(),
            None,
        )
    });
    if !corners.press_with_contact(button, modifiers, locked, true) {
        return false;
    }
    corners.panel_presses.insert(button, (claim, corner));
    corners.topics.push(CornerTopic::Input {
        output,
        corner,
        phase: "consumed",
        button: Some(button),
        consumed: true,
    });
    true
}

/// The seat button call-out. Returns whether the corners consumed the button.
pub fn button(lp: &mut Loop, button: u32, pressed: bool) -> bool {
    button_on(lp, surfaces::SeatKind::Human, button, pressed)
}

pub fn button_on(lp: &mut Loop, seat: surfaces::SeatKind, button: u32, pressed: bool) -> bool {
    if !pressed {
        return lp.inner.comp.corners.for_seat_mut(seat).release(button);
    }
    // Read at the press; the release may hold different modifiers.
    let modifiers = super::injection::seat(lp, seat)
        .and_then(|seat| seat.get_keyboard())
        .map(|keyboard| {
            let state = keyboard.modifier_state();
            [
                (state.shift, "shift"),
                (state.ctrl, "ctrl"),
                (state.alt, "alt"),
                (state.logo, "super"),
            ]
            .into_iter()
            .filter_map(|(active, name)| active.then_some(name))
            .collect()
        })
        .unwrap_or_default();
    let locked = super::session_lock::active(lp);
    lp.inner
        .comp
        .corners
        .for_seat_mut(seat)
        .press(button, modifiers, locked)
}

/// The output the cursor is on: its smithay name and scale.
fn cursor_output(lp: &Loop) -> Option<(String, f64)> {
    let output = select_pointer_output(
        lp.inner.space_state().state.outputs(),
        lp.inner.cursor_output.as_deref(),
    )?;
    Some((output.name(), output.current_scale().fractional_scale()))
}

fn select_pointer_output<'a>(
    outputs: impl Iterator<Item = &'a smithay::output::Output>,
    key: Option<&str>,
) -> Option<smithay::output::Output> {
    let mut first = None;
    for output in outputs {
        if key == Some(crate::state::output_key(output).as_str()) {
            return Some(output.clone());
        }
        if first.is_none() {
            first = Some(output.clone());
        }
    }
    first
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn agent_dwell_and_corner_click_ownership_do_not_arm_the_human_detector() {
        use surfaces::SeatKind;
        let mut corners = Corners::default();
        let mut config = corners.config();
        config.dwell_ms = 0;
        corners.set_config(config);
        let agent = corners.for_seat_mut(SeatKind::Agent);
        assert!(agent.sample("example", (1280.0, 720.0), (1.0, 1.0), (0.0, 0.0), false));
        std::thread::sleep(std::time::Duration::from_millis(2));
        corners.tick_seats();
        assert!(corners.engaged().is_none());
        assert!(corners.owned_buttons().is_empty());
        assert!(corners.take_topics().is_empty());
        for (button, name) in [(0x110, "left"), (0x111, "right")] {
            let agent = corners.for_seat_mut(SeatKind::Agent);
            assert_eq!(agent.engaged(), Some(Corner::TopLeft));
            assert!(agent.press(button, vec![], false));
            assert!(
                !corners.release(button),
                "human release cannot end an agent press"
            );
            let agent = corners.for_seat_mut(SeatKind::Agent);
            assert_eq!(agent.owned_buttons(), [button]);
            assert!(agent.release(button));
            let clicks: Vec<_> = agent.take_topics().into_iter().filter(|topic| {
                matches!(topic, CornerTopic::ClickedV2 { button, .. } if *button == name)
            }).collect();
            assert_eq!(clicks.len(), 1);
            let event = clicks
                .into_iter()
                .next()
                .unwrap()
                .into_record_on(7, SeatKind::Agent);
            let body: serde_json::Value = serde_json::from_str(&event.wire().body).unwrap();
            assert_eq!(body["seat"], "agent");
            assert_eq!(body["button"], name);
            assert_eq!(body["event_seq"], 7);
        }
        assert!(corners.engaged().is_none());
        assert!(corners.owned_buttons().is_empty());
    }
    fn output(name: &str, size: (i32, i32), scale: f64) -> smithay::output::Output {
        use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
        let output = Output::new(
            name.into(),
            PhysicalProperties {
                size: (600, 340).into(),
                subpixel: Subpixel::Unknown,
                make: "Example".into(),
                model: "Panel".into(),
                serial_number: name.into(),
            },
        );
        output.change_current_state(
            Some(Mode {
                size: size.into(),
                refresh: 60000,
            }),
            None,
            Some(Scale::Fractional(scale)),
            Some((0, 0).into()),
        );
        output
    }

    fn claim(output: &str, corner: Corner) -> Option<PanelClaim> {
        Some((
            output.into(),
            corner.summoned_edge().into(),
            None,
            Some(1),
            "shell".into(),
            "surface".into(),
            None,
        ))
    }

    fn drive(
        corners: &mut Corners,
        output: &smithay::output::Output,
        local: (f64, f64),
        pressed: bool,
        modifiers: Vec<&'static str>,
    ) -> bool {
        // Same raw-accumulator adapter and resample/claim function as panel_button.
        resample_and_claim(
            corners,
            button_pointer(output, Point::from(local)),
            0x110,
            pressed,
            false,
            modifiers,
            claim,
        )
    }

    fn assert_click(topics: &[CornerTopic], output: &str, corner: Corner, modifiers: &[&str]) {
        let clicks: Vec<_> = topics
            .iter()
            .filter_map(|topic| match topic {
                CornerTopic::ClickedV2 {
                    output,
                    corner,
                    modifiers,
                    ..
                } => Some((output.as_str(), *corner, modifiers.as_slice())),
                _ => None,
            })
            .collect();
        assert_eq!(clicks, [(output, corner, modifiers)]);
        assert_eq!(
            topics
                .iter()
                .filter(|topic| matches!(topic, CornerTopic::Clicked { .. }))
                .count(),
            usize::from(modifiers.is_empty())
        );
    }

    #[test]
    fn boundary_button_resample_keeps_all_four_corner_clicks() {
        for (scale, logical) in [
            (1.0, (3840.0, 2160.0)),
            (1.5, (2560.0, 1440.0)),
            (2.0, (1920.0, 1080.0)),
            (2.5, (1536.0, 864.0)),
            (3.0, (1280.0, 720.0)),
        ] {
            let output = output("test", (3840, 2160), scale);
            for inset in [0.0, 1.0] {
                for (local, corner) in [
                    ((inset, inset), Corner::TopLeft),
                    ((3840.0 - inset, inset), Corner::TopRight),
                    ((inset, 2160.0 - inset), Corner::BottomLeft),
                    ((3840.0 - inset, 2160.0 - inset), Corner::BottomRight),
                ] {
                    for modifiers in [Vec::new(), vec!["shift"]] {
                        let mut corners = Corners::default();
                        // Repeated physical clicks are complete press/release cycles.
                        for _ in 0..2 {
                            assert!(
                                drive(&mut corners, &output, local, true, modifiers.clone()),
                                "seat must stop client routing: scale={scale} {local:?}"
                            );
                            assert_eq!(corners.region.as_ref().unwrap().1, logical);
                            assert!(drive(&mut corners, &output, local, false, Vec::new()));
                            assert_click(&corners.take_topics(), "test", corner, &modifiers);
                            assert!(!drive(&mut corners, &output, local, false, Vec::new()));
                            assert!(corners.take_topics().is_empty());
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn dwelled_boundary_release_resamples_before_emitting_click() {
        let output = output("test", (3840, 2160), 2.5);
        let mut corners = Corners::default();
        // Re-sample the resting pointer through the production entry, then
        // advance its clock instead of sleeping to complete the hover dwell.
        assert!(!drive(
            &mut corners,
            &output,
            (3839.0, 0.0),
            false,
            Vec::new()
        ));
        corners.clock -= std::time::Duration::from_secs(1);
        assert!(!drive(
            &mut corners,
            &output,
            (3839.0, 0.0),
            false,
            Vec::new()
        ));
        assert_eq!(corners.engaged(), Some(Corner::TopRight));
        assert!(drive(
            &mut corners,
            &output,
            (3840.0, 0.0),
            true,
            Vec::new()
        ));
        assert!(drive(
            &mut corners,
            &output,
            (3840.0, 0.0),
            false,
            Vec::new()
        ));
        assert_click(&corners.take_topics(), "test", Corner::TopRight, &[]);
    }

    #[test]
    fn reset_release_keeps_ownership_without_mode_or_when_suppressed() {
        for suppressed in [false, true] {
            let output = output("test", (3840, 2160), 2.5);
            let mut corners = Corners::default();
            assert!(drive(
                &mut corners,
                &output,
                (3840.0, 0.0),
                true,
                Vec::new()
            ));
            corners.take_topics();
            corners.set_suppressed(suppressed);
            // A fresh output with no mode makes the production adapter return
            // None. The other case reaches the suppressed filter with Some.
            let modeless =
                smithay::output::Output::new("modeless".into(), output.physical_properties());
            let pointer = button_pointer(
                if suppressed { &output } else { &modeless },
                (3840.0, 0.0).into(),
            );
            assert_eq!(pointer.is_some(), suppressed);
            assert!(resample_and_claim(
                &mut corners,
                pointer,
                0x110,
                false,
                false,
                Vec::new(),
                claim
            ));
            assert!(corners.panel_presses.is_empty());
            assert!(corners.owned_buttons().is_empty());
            assert!(corners.take_topics().is_empty());
            let pointer = button_pointer(
                if suppressed { &output } else { &modeless },
                (3840.0, 0.0).into(),
            );
            assert!(!resample_and_claim(
                &mut corners,
                pointer,
                0x110,
                false,
                false,
                Vec::new(),
                claim
            ));
            assert!(corners.take_topics().is_empty());
        }
    }

    #[test]
    fn duplicate_press_without_release_is_suppressed() {
        let output = output("test", (3840, 2160), 2.5);
        let mut corners = Corners::default();
        let local = (3840.0, 2160.0);
        assert!(drive(&mut corners, &output, local, true, vec!["shift"]));
        assert!(drive(&mut corners, &output, local, true, Vec::new()));
        assert!(drive(&mut corners, &output, local, false, Vec::new()));
        assert_click(
            &corners.take_topics(),
            "test",
            Corner::BottomRight,
            &["shift"],
        );
    }

    #[test]
    fn side_by_side_outputs_keep_corner_samples_local_to_cursor_output() {
        for scale in [1.0, 1.5, 2.0, 2.5, 3.0] {
            let left = output("left", (3840, 2160), scale);
            let right = output("right", (1920, 1080), 1.0);
            let mut space = smithay::desktop::Space::<smithay::desktop::Window>::default();
            space.map_output(&left, (0, 0));
            space.map_output(&right, ((3840.0 / scale) as i32, 0));
            assert_eq!(
                space.output_geometry(&left).unwrap().size.w,
                space.output_geometry(&right).unwrap().loc.x
            );
            let mut corners = Corners::default();
            // The inclusive shared edge still belongs to left until teleport
            // changes cursor_output AND the accumulator to right's local entry.
            for (key, local, expected) in [
                ("left", (3840.0, 0.0), Some(Corner::TopRight)),
                ("left", (3840.0, 2160.0), Some(Corner::BottomRight)),
                ("left", (2000.0, 2160.0), None),
                ("right", (0.0, 0.0), Some(Corner::TopLeft)),
                ("right", (1.0, 500.0), None),
                ("right", (1920.0, 1080.0), Some(Corner::BottomRight)),
            ] {
                let selected = select_pointer_output(space.outputs(), Some(key)).unwrap();
                assert_eq!(selected.name(), key);
                let consumed = drive(&mut corners, &selected, local, true, Vec::new());
                assert_eq!(consumed, expected.is_some(), "{key} {local:?}");
                assert_eq!(
                    drive(&mut corners, &selected, local, false, Vec::new()),
                    consumed
                );
                let topics = corners.take_topics();
                if let Some(corner) = expected {
                    assert_click(&topics, key, corner, &[]);
                } else {
                    assert!(
                        !topics
                            .iter()
                            .any(|topic| matches!(topic, CornerTopic::ClickedV2 { .. }))
                    );
                }
            }
            // Departure to the neighbour during a press cancels left's action,
            // but its release is still consumed and cannot reach right's client.
            assert!(drive(
                &mut corners,
                &left,
                (3840.0, 2160.0),
                true,
                Vec::new()
            ));
            assert!(drive(&mut corners, &right, (1.0, 500.0), false, Vec::new()));
            assert!(
                !corners
                    .take_topics()
                    .iter()
                    .any(|topic| matches!(topic, CornerTopic::ClickedV2 { .. }))
            );
        }
    }

    #[test]
    fn panel_authority_owns_a_fast_click_before_dwell_and_its_release() {
        let mut corners = Corners::default();
        corners.sample("test", (1000.0, 800.0), (2.0, 2.0), (0.0, 0.0), false);
        assert!(corners.contact().is_some());
        assert!(corners.engaged().is_none());
        assert!(
            !corners.press(0x110, Vec::new(), false),
            "legacy dwell-only path remains unchanged"
        );
        assert!(corners.press_with_contact(0x110, Vec::new(), false, true));
        assert!(corners.release(0x110));
        assert!(
            corners
                .take_topics()
                .iter()
                .any(|topic| matches!(topic, CornerTopic::Clicked { dwell_ms: 0, .. }))
        );
    }
    #[test]
    fn lost_panel_claim_cancels_action_but_keeps_release_owned() {
        let mut corners = Corners::default();
        corners.sample("test", (1000.0, 800.0), (2.0, 2.0), (0.0, 0.0), false);
        assert!(corners.press_with_contact(0x110, Vec::new(), false, true));
        corners.presses.cancel(0x110);
        assert!(corners.release(0x110));
        assert!(
            !corners
                .take_topics()
                .iter()
                .any(|topic| matches!(topic, CornerTopic::Clicked { .. }))
        );
        assert!(!corners.release(0x110));
    }

    const SIZE: (f64, f64) = (1_000.0, 800.0);

    fn entered(topics: &[CornerTopic]) -> Vec<(String, Corner)> {
        topics
            .iter()
            .filter_map(|topic| match topic {
                CornerTopic::Entered { output, corner, .. } => Some((output.clone(), *corner)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn outward_push_engages_and_a_click_is_owned() {
        let mut corners = Corners::default();
        assert!(
            corners.sample("DP-1", SIZE, (2.0, 2.0), (0.0, 0.0), false),
            "in the hotspot"
        );
        assert!(corners.engaged().is_none(), "not dwelled yet");
        assert!(corners.next_deadline().is_some(), "a dwell is pending");
        // Same position, a later sample with an outward push: early engage.
        std::thread::sleep(std::time::Duration::from_millis(2));
        corners.sample("DP-1", SIZE, (2.0, 2.0), (0.0, 0.0), false);
        std::thread::sleep(std::time::Duration::from_millis(2));
        corners.sample("DP-1", SIZE, (2.0, 2.0), (-3.0, 0.0), false);
        assert_eq!(corners.engaged(), Some(Corner::TopLeft));
        assert_eq!(
            entered(&corners.take_topics()),
            [("DP-1".to_string(), Corner::TopLeft)]
        );
        assert!(
            corners.press(0x110, Vec::new(), false),
            "an engaged press is consumed"
        );
        assert!(corners.release(0x110));
        let topics = corners.take_topics();
        assert!(matches!(
            topics.as_slice(),
            [CornerTopic::Clicked { .. }, CornerTopic::ClickedV2 { .. }]
        ));
        assert!(!corners.release(0x110), "not owned any more");
    }

    #[test]
    fn leaving_the_hotspot_leaves_and_cancels_the_owed_click() {
        let mut corners = Corners::default();
        corners.sample("DP-1", SIZE, (998.0, 798.0), (0.0, 0.0), false);
        std::thread::sleep(std::time::Duration::from_millis(2));
        corners.sample("DP-1", SIZE, (998.0, 798.0), (0.0, 0.0), false);
        std::thread::sleep(std::time::Duration::from_millis(2));
        corners.sample("DP-1", SIZE, (998.0, 798.0), (2.0, 2.0), false);
        assert_eq!(corners.engaged(), Some(Corner::BottomRight));
        assert!(corners.press(0x110, Vec::new(), false));
        assert!(!corners.sample("DP-1", SIZE, (500.0, 400.0), (0.0, 0.0), false));
        let topics = corners.take_topics();
        assert!(topics.iter().any(|topic| matches!(
            topic,
            CornerTopic::Left {
                corner: Corner::BottomRight,
                ..
            }
        )));
        assert!(corners.release(0x110), "still owned");
        assert!(
            corners.take_topics().is_empty(),
            "but the click was cancelled"
        );
    }

    #[test]
    fn config_changes_count_and_the_first_entry_ends_discovery() {
        let mut corners = Corners::default();
        let config = CornerConfig {
            discovery: true,
            ..CornerConfig::default()
        };
        corners.set_config(config);
        corners.set_config(config);
        assert_eq!(corners.changes(), 1, "an unchanged set is not a change");
        corners.sample("DP-1", SIZE, (2.0, 2.0), (0.0, 0.0), false);
        std::thread::sleep(std::time::Duration::from_millis(2));
        corners.sample("DP-1", SIZE, (2.0, 2.0), (0.0, 0.0), false);
        std::thread::sleep(std::time::Duration::from_millis(2));
        corners.sample("DP-1", SIZE, (2.0, 2.0), (-1.0, 0.0), false);
        assert_eq!(corners.engaged(), Some(Corner::TopLeft));
        assert!(!corners.config().discovery);
        assert_eq!(corners.changes(), 2);
    }

    #[test]
    fn an_unengaged_press_is_not_consumed_and_another_output_resets() {
        let mut corners = Corners::default();
        assert!(!corners.press(0x110, Vec::new(), false));
        assert!(!corners.release(0x110));
        corners.sample("DP-1", SIZE, (2.0, 2.0), (0.0, 0.0), false);
        assert_eq!(corners.output(), Some("DP-1"));
        corners.sample("HDMI-A-1", SIZE, (500.0, 400.0), (0.0, 0.0), false);
        assert_eq!(corners.output(), Some("HDMI-A-1"));
        assert!(corners.contact().is_none());
    }
}
