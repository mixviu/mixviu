// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! `comp.input.*` single commands.
//!
//! - HUMAN seat: an injected event goes through the engine's own pointer and keyboard
//!   handlers via seat's synthetic backend ([`seat::inject`]), so it
//!   meets the same bindings, corners, edge pan and focus policy as a device.
//!   A `{window}`-targeted button skips the device hit-test: the focus command
//!   already applied the raise policy.
//! - AGENT seat (`agent`): keys and buttons enter the seat-parametric
//!   synthetic handlers, with independent binding and corner ownership. Hits use
//!   the engine's `surface_under_filtered` in host-Space coordinates.
//!   The agent pointer has compositor-owned cursor artwork; its
//!   position is what injection last put there. Refusals are policy
//!   `agent`'s, fed the facts read here.
//!   App windows opt in through settingsd's `agent_seat.*`; shell layers are public.
//!   Extents use the device policy and teleport geometry before hit admission,
//!   retaining the agent's own zone. Camera edge-pan is disabled for both seats
//!   while the engine's camera is pinned to identity; edges cross or clamp.
//!   Executable policy changes apply the next
//!   time the app starts. A window without the advertised seat refuses
//!   `seat_unavailable`, never falls back to seat0. Read `windows.*.agent_seat`.
//!
//! The full-mesh-access law: no command here checks who is calling. What stays
//! is correctness: `{id, generation}` freshness, grab and continuity checks
//! (`target_changed`), and the bounds of the coordinates.
//!
//! Coordinates: `{output, x, y}` is output-local logical. The
//! human pointer lives in the engine's physical screen space (output-local × scale);
//! the agent pointer and `{window}` coordinates in the host Space's, which is
//! what `windows.*` and `outputs.*` report.
//!
//! `comp.input.sequence` runs on the viud host's driver through
//! [`run_step`]; [`clear_agent`] handles lost input authority;
//! `input.seats` is [`project_seats`].

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{Value, json};
use smithay::backend::input::{AxisSource, KeyState};
use smithay::desktop::PopupKeyboardGrab;
use smithay::input::keyboard::{FilterResult, Keycode, Keysym, xkb};
use smithay::input::pointer::{AxisFrame, ButtonEvent, ClickGrab, MotionEvent};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Physical, Point, SERIAL_COUNTER};
use smithay::wayland::input_method::InputMethodSeat as _;
use smithay::wayland::seat::WaylandFocus;

use comp_model::reply::ControlReply;
use comp_model::request::{
    InputOp, KeySpec, PointerMoveTarget, PressAction, ScrollSource, WindowOp,
};
use comp_model::snapshot::{
    OutputSnapshot, SeatFocusSnapshot, SeatPointerSnapshot, SeatSnapshot, output_key,
};
use dispatcher::state::Dispatch;
use dispatcher::wayland::grab::paired::PopupPointerGrab;
use dispatcher::wire::trait_::surface_event::SurfaceHandle;
use dispatcher::wire::trait_::wire_trait::WireTrait;
use policy::agent::{
    AgentSeatFacts, AgentTarget, AgentTargetedFacts, AgentTargetedPlan, Hold, HumanTargetedFacts,
    HumanTargetedPlan, agent_preflight, agent_refusal, agent_targeted_preflight,
    human_targeted_preflight, release_order, target_unfocusable,
};
use surfaces::{SeatKind, SurfaceId, SurfaceRole};
use world::camera::transform::translate::transform::Transform;
use world::state::CoordinateTrait;
use world::state::Loop;
use world::surface::interface::hit::{SurfaceHit, surface_under_filtered};
use world::window::interface::draw::visible::DrawWindow;

/// `comp.input.*` (one command). A refused target injects nothing.
pub fn input(lp: &mut Loop, op: &InputOp) -> ControlReply {
    if matches!(op, InputOp::ReleaseAll) {
        // Bare `release_all` cleans both seats' injected holds.
        release_injected(lp, SeatKind::Agent);
        let mut reply = payload(lp, SeatKind::Human, op, None);
        if let ControlReply::Body(body) = &mut reply {
            body["seat"] = json!("both");
        }
        return reply;
    }
    let (seat, op) = match op {
        InputOp::OnSeat { seat, op } => (*seat, op.as_ref()),
        _ => (SeatKind::Human, op),
    };
    let mut reply = payload(lp, seat, op, None);
    match &mut reply {
        ControlReply::Body(body) | ControlReply::Refused { detail: body, .. } => {
            body["seat"] = json!(seat.name());
        }
        _ => {
            return ControlReply::WithInputSeat {
                seat,
                reply: Box::new(reply),
            };
        }
    }
    reply
}

/// One step of a `comp.input.sequence` run: the single-command path, with the
/// run as the owner of what it presses.
pub fn run_step(lp: &mut Loop, run: u64, op: &InputOp) -> ControlReply {
    lp.inner.comp.injection.current_run = Some(run);
    let reply = input(lp, op);
    lp.inner.comp.injection.current_run = None;
    reply
}

/// A run ended early (refused step, cleared, or its caller gone): give up
/// its holds and release the ones no other owner still holds.
pub fn release_run(lp: &mut Loop, run: u64) {
    let time = now_ms(lp);
    for seat in [SeatKind::Human, SeatKind::Agent] {
        let orphaned = lp
            .inner
            .comp
            .injection
            .holds_mut(seat)
            .drop_owner(Some(run));
        release_holds(lp, seat, orphaned, time);
    }
}

/// A session lock is beginning: the client that still holds the keyboard gets
/// the releases of every held non-modifier key now, before the lock takes
/// focus away, so it does not come back to a stuck key. The host calls this
/// before `world::comp::session_lock::service`.
pub fn release_keys_for_lock(lp: &mut Loop) {
    if world::comp::session_lock::entering(lp) {
        seat::keyboard::input::keyboard::release_held_keys(lp);
    }
}

/// A lock given up before the policy entered it: the main pointer finds what
/// is under it now, as `retarget_pointer` does when a lock the policy saw
/// ends (viud's `lock_ended`, which never fires for this one). Stays owed
/// until the routing can run. The host calls this before
/// `world::comp::session_lock::service`.
pub fn retarget_after_given_up_lock(lp: &mut Loop) {
    seat::pointer::input::settle_lock_retarget(lp);
}

/// Input authority was lost (a VT switch / session pause): the agent seat
/// lets go of every key and button,
/// drops its grabs and focus, and forgets where its pointer was. The host
/// bumps the agent epoch and answers the agent's runs `input_cleared`.
pub fn clear_agent(lp: &mut Loop) {
    dismiss_agent_popups(lp);
    lp.inner.comp.corners.cancel_agent();
    lp.state.seat.agent_corner_engaged = false;
    lp.state.seat.agent_constraint_deferred = false;
    lp.state.seat.agent_unlock_restoration_location = None;
    lp.state.deferred.retain(|event| {
        !matches!(
            event,
            dispatcher::state::deferred::Deferred::PointerRestore {
                seat: SeatKind::Agent,
                ..
            }
        )
    });
    lp.inner
        .comp
        .panels
        .focus_owed
        .retain(|_, claim| claim.2 != SeatKind::Agent);
    lp.inner
        .comp
        .panels
        .corner_focus
        .retain(|(_, _, seat), _| *seat != SeatKind::Agent);
    let Some(agent) = lp.state.seat.agent.clone() else {
        lp.inner.comp.bindings.clear_agent();
        return;
    };
    let time = now_ms(lp);
    if let Some(keyboard) = agent.get_keyboard() {
        keyboard.unset_grab(&mut lp.state);
        for key in keyboard.pressed_keys() {
            let bindings = lp.inner.comp.bindings.for_seat_mut(SeatKind::Agent);
            let swallowed = bindings.user.is_swallowed(key.raw())
                || bindings
                    .state()
                    .is_some_and(|state| state.is_intercepted(key.raw()));
            keyboard.input::<(), _>(
                &mut lp.state,
                key,
                KeyState::Released,
                SERIAL_COUNTER.next_serial(),
                time,
                |_, _, _| {
                    if swallowed {
                        FilterResult::Intercept(())
                    } else {
                        FilterResult::Forward
                    }
                },
            );
        }
        lp.state
            .focus_keyboard(&keyboard, None, SERIAL_COUNTER.next_serial());
    }
    pointer_off(lp);
    lp.inner.comp.bindings.clear_agent();
    lp.inner.comp.injection.agent = Default::default();
}

/// Release only the agent pointer. Keyboard focus, keys and run ownership survive.
pub fn pointer_off(lp: &mut Loop) {
    lp.inner.comp.corners.clear_agent();
    lp.state.seat.agent_corner_engaged = false;
    lp.state.seat.agent_constraint_deferred = false;
    lp.state.seat.agent_unlock_restoration_location = None;
    lp.state.deferred.retain(|event| {
        !matches!(
            event,
            dispatcher::state::deferred::Deferred::PointerRestore {
                seat: SeatKind::Agent,
                ..
            }
        )
    });
    // Popup grabs need protocol dismissal before removing their pointer and
    // keyboard halves. Cancel a live drag before releases can authorise a drop.
    dismiss_agent_popups(lp);
    let time = now_ms(lp);
    if let Some(pointer) = agent_pointer(lp)
        && (lp.inner.comp.injection.agent_pointer.is_some()
            || pointer.current_focus().is_some()
            || !pointer.current_pressed().is_empty()
            || pointer.is_grabbed())
    {
        if let Some(surface) = pointer.current_focus() {
            lp.state.deactivate_constraint_for(&surface, &pointer);
        }
        pointer.unset_grab_without_focus_restore(&mut lp.state, SERIAL_COUNTER.next_serial(), time);
        for button in pointer.current_pressed() {
            world::seat::send_button(
                &pointer,
                &mut lp.state,
                &ButtonEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    button,
                    state: button_state(false),
                },
            );
        }
        let location = pointer.current_location();
        pointer.motion(
            &mut lp.state,
            None,
            &MotionEvent {
                location,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        pointer.frame(&mut lp.state);
    }
    let injection = &mut lp.inner.comp.injection;
    injection.agent.take_kind(false);
    injection.agent_pointer_input_at = None;
    injection.agent_placement = None;
    // A drawn agent arrow goes with it.
    if injection.agent_pointer.take().is_some() {
        lp.state
            .schedule_redraw(dispatcher::state::RedrawReason::AgentInput);
    }
}

/// No deadline while a press or any (including implicit or popup) grab is active.
pub fn pointer_idle_deadline(lp: &Loop) -> Option<std::time::Instant> {
    let injection = &lp.inner.comp.injection;
    injection.agent_pointer?;
    let pointer = agent_pointer(lp)?;
    injection.agent_pointer_deadline(
        !pointer.current_pressed().is_empty() || lp.inner.comp.corners.agent_pressed(),
        pointer.is_grabbed(),
    )
}

pub fn expire_agent_pointer(lp: &mut Loop) {
    if pointer_idle_deadline(lp).is_some_and(|deadline| deadline <= std::time::Instant::now()) {
        pointer_off(lp);
    }
}

/// Inject one op on one seat, then reply with
/// the `input_seq` minted for it and where it went.
fn payload(
    lp: &mut Loop,
    seat: SeatKind,
    op: &InputOp,
    target_window: Option<(u64, u64)>,
) -> ControlReply {
    let previous = lp.state.seat.human_input_dispatch;
    lp.state.seat.human_input_dispatch = seat == SeatKind::Human;
    // A multi-edge injection can fail after forwarding an initial modifier.
    let before = lp.state.hover.last_press.clone();
    let reply = payload_inner(lp, seat, op, target_window);
    if seat == SeatKind::Human && !matches!(reply, ControlReply::Body(_)) {
        lp.state.hover.last_press = before;
    }
    lp.state.seat.human_input_dispatch = previous;
    reply
}

fn payload_inner(
    lp: &mut Loop,
    seat: SeatKind,
    op: &InputOp,
    target_window: Option<(u64, u64)>,
) -> ControlReply {
    if matches!(op, InputOp::PointerOff) {
        if seat != SeatKind::Agent {
            return ControlReply::refused("seat_unavailable", json!({"reason":"agent_only"}));
        }
        let injected_at_us = world::comp::injection::monotonic_us();
        pointer_off(lp);
        let input_seq = lp.inner.comp.injection.next_seq();
        return ControlReply::Body(json!({
            "input_seq": input_seq,
            "injected_at_us": injected_at_us,
            "pointer": null,
            "target": null,
            "targeted": null,
            "completed_events": 0,
        }));
    }
    // The headless human seat cannot accept synthetic device
    // input. Refuse before targeting/focus or any device handler; cleanup is
    // still safe and must remain available.
    if seat == SeatKind::Human
        && !matches!(op, InputOp::ReleaseAll | InputOp::OnSeat { .. })
        && lp.inner.comp.injection.backend == world::comp::injection::BackendInput::Headless
    {
        return ControlReply::refused("seat_unavailable", json!({"reason":"no_sources"}));
    }
    if seat == SeatKind::Agent {
        let cleanup = cleanup_input(op);
        if !cleanup {
            let handle = seat_of(lp, seat);
            let recipient = match op {
                InputOp::Key { .. } | InputOp::Text(_) => handle
                    .and_then(|s| s.get_keyboard())
                    .and_then(|k| k.current_focus()),
                InputOp::PointerButton { .. } | InputOp::PointerScroll { .. } => handle
                    .and_then(|s| s.get_pointer())
                    .and_then(|p| p.current_focus()),
                _ => None,
            };
            if let Some(surface) = recipient
                && let Err(reply) = agent_yield(lp, &surface)
            {
                return reply;
            }
        }
        let window = match op {
            InputOp::Targeted { id, generation, .. }
            | InputOp::PointerMove {
                target: PointerMoveTarget::Window { id, generation, .. },
                ..
            } => Some((*id, *generation)),
            _ => None,
        };
        if let Some((id, generation)) = window
            && let Some(sid) = window_record(lp, id, generation)
            && let Some(window) = crate::control::window_of(lp, sid)
            && let Some(surface) = window.wl_surface()
            && let Err(reply) = require_agent_seat(lp, &surface)
        {
            return reply;
        }
        if !cleanup
            && let Some((id, generation)) = window
            && let Some(sid) = window_record(lp, id, generation)
            && let Some(window) = crate::control::window_of(lp, sid)
            && let Some(surface) = window.wl_surface()
            && let Err(reply) = agent_yield(lp, &surface)
        {
            return reply;
        }
        let facts = agent_seat_facts(lp);
        // Off is authoritative even if the seat retains a focus record.
        // A held button prevents idle-off; explicit off releases all holds.
        // Thus a release refused here cannot strand a held button.
        if target_window.is_none()
            && !facts.session_lock
            && lp.inner.comp.injection.agent_pointer.is_none()
            && matches!(
                op,
                InputOp::PointerButton { .. } | InputOp::PointerScroll { .. }
            )
        {
            return ControlReply::refused(
                "no_pointer_target",
                json!({
                    "message":"agent pointer is off; untargeted button and scroll have no surface",
                    "hint":"send comp.input.pointer.move with window, x and y first; a pointer.button that names its window still works and presses at the window centre"
                }),
            );
        }
        // Global bindings and reserved corners do not require a client focus.
        // Client delivery retains the existing opt-in and binding checks.
        let policy_target = matches!(op, InputOp::Key { .. }) && facts.keyboard_target.is_none()
            || matches!(op, InputOp::PointerButton { .. })
                && lp
                    .inner
                    .comp
                    .corners
                    .for_seat_mut(SeatKind::Agent)
                    .contact()
                    .is_some();
        if !policy_target && let Err(reply) = agent_preflight(op, &facts) {
            return reply;
        }
        // A stationary pointer may have a new surface/input region beneath
        // it. Match the native button path: refresh after preflight, before press,
        // preserving implicit and explicit grabs (including chorded buttons).
        if let InputOp::PointerButton { action, .. } = op
            && target_window.is_none()
            && press_states(*action).contains(&true)
            && agent_pointer(lp).is_some_and(|pointer| !pointer.is_grabbed())
            && let Some(position) = lp.inner.comp.injection.agent_pointer
        {
            let hit = match agent_hit(lp, None, position) {
                Ok(hit) => hit,
                Err(reply) => return reply,
            };
            let current = agent_pointer(lp).and_then(|pointer| pointer.current_focus());
            if hit.as_ref().map(|(surface, _)| surface) != current.as_ref() {
                let time = now_ms(lp);
                agent_motion(lp, hit, position, time);
            }
        }
    }
    let time = now_ms(lp);
    let injected_at_us = world::comp::injection::monotonic_us();
    let mut key_result: (Option<&'static str>, usize, Option<(u64, u64)>) = (None, 0, None);
    let mut button_delivery = None;
    let keyboard = match op {
        InputOp::PointerOff => unreachable!("cleanup handled before preflight"),
        InputOp::OnSeat { .. } => return input(lp, op),
        InputOp::Targeted {
            id,
            generation,
            raise,
            op,
        } => {
            return match seat {
                SeatKind::Agent => agent_targeted(lp, *id, *generation, *raise, op),
                SeatKind::Human => human_targeted(lp, *id, *generation, *raise, op),
            };
        }
        InputOp::PointerMove { target, corners } => {
            let moved = match seat {
                SeatKind::Agent => {
                    lp.inner
                        .comp
                        .corners
                        .for_seat_mut(seat)
                        .set_suppressed(!corners);
                    let moved = move_agent_pointer(lp, target, time);
                    lp.inner
                        .comp
                        .corners
                        .for_seat_mut(seat)
                        .set_suppressed(false);
                    moved
                }
                SeatKind::Human => move_human_pointer(lp, target, *corners, time),
            };
            if let Err(reply) = moved {
                return reply;
            }
            false
        }
        InputOp::PointerButton { button, action } => {
            let expected = target_window.or_else(|| {
                (seat == SeatKind::Agent)
                    .then(|| delivery_target(lp, seat, false))
                    .flatten()
            });
            for pressed in press_states(*action) {
                if seat == SeatKind::Agent
                    && *pressed
                    && expected.is_some()
                    && delivery_target(lp, seat, false) != expected
                {
                    return ControlReply::refused("target_changed", json!({}));
                }
                button_delivery = delivery_target(lp, seat, false);
                match (seat, target_window) {
                    (seat, Some((id, generation))) => {
                        targeted_button(lp, seat, id, generation, *button, *pressed, time);
                        button_delivery = delivery_target(lp, seat, false);
                    }
                    _ => inject_button(lp, seat, *button, *pressed, time),
                }
            }
            false
        }
        InputOp::PointerScroll {
            dx,
            dy,
            source,
            v120,
        } => {
            inject_scroll(lp, seat, *dx, *dy, *source, *v120, time);
            false
        }
        InputOp::Key {
            key,
            action,
            modifiers,
        } => {
            let index = keymap_index(lp, seat);
            let Some((keycode, shifted)) = resolve_key(&index, key) else {
                return unknown_key(key);
            };
            let mut held = Vec::with_capacity(modifiers.len() + 1);
            for modifier in modifiers {
                let Some((modifier, _)) = resolve_key(&index, modifier) else {
                    return unknown_key(modifier);
                };
                held.push(modifier);
            }
            if shifted {
                let shift = KeySpec::Name("Shift_L".into());
                let Some((shift, _)) = resolve_key(&index, &shift) else {
                    return unknown_key(&shift);
                };
                if !held.contains(&shift) {
                    held.push(shift);
                }
            }
            let mut events = Vec::new();
            if *action != PressAction::Release {
                for modifier in &held {
                    events.push((*modifier, true, false));
                }
            }
            for pressed in press_states(*action) {
                events.push((keycode, *pressed, true));
            }
            if *action != PressAction::Press {
                for modifier in held.iter().rev() {
                    events.push((*modifier, false, false));
                }
            }
            let delivery = target_window.or_else(|| {
                (seat == SeatKind::Agent)
                    .then(|| delivery_target(lp, seat, true))
                    .flatten()
            });
            key_result = inject_keys(lp, seat, events, delivery, time);
            true
        }
        InputOp::Text(text) => {
            // An input method holding the keyboard would compose the keys
            // into something else; typed text must arrive as sent.
            if seat_of(lp, seat).is_some_and(|handle| handle.input_method().keyboard_grabbed()) {
                return ControlReply::refused("ime_active", json!({}));
            }
            let index = keymap_index(lp, seat);
            let shift = resolve_key(&index, &KeySpec::Name("Shift_L".into()));
            let mut keys = Vec::with_capacity(text.len());
            for (position, character) in text.chars().enumerate() {
                // XKB's Return keysym reads back as carriage return.
                let lookup = if character == '\n' { '\r' } else { character };
                match index.by_char.get(&u32::from(lookup)) {
                    Some((keycode, false)) => keys.push((*keycode, None)),
                    Some((keycode, true)) if shift.is_some() => {
                        keys.push((*keycode, shift.map(|(shift, _)| shift)));
                    }
                    _ => {
                        return ControlReply::refused(
                            "unmappable",
                            json!({"char": character.to_string(), "index": position}),
                        );
                    }
                }
            }
            let mut events = Vec::new();
            for (keycode, shift) in keys {
                if let Some(shift) = shift {
                    events.push((shift, true, false));
                }
                events.push((keycode, true, true));
                events.push((keycode, false, true));
                if let Some(shift) = shift {
                    events.push((shift, false, false));
                }
            }
            let delivery = target_window.or_else(|| {
                (seat == SeatKind::Agent)
                    .then(|| delivery_target(lp, seat, true))
                    .flatten()
            });
            key_result = inject_keys(lp, seat, events, delivery, time);
            true
        }
        InputOp::ReleaseAll => {
            release_injected(lp, seat);
            false
        }
    };
    if seat == SeatKind::Agent
        && matches!(
            op,
            InputOp::PointerMove { .. }
                | InputOp::PointerButton { .. }
                | InputOp::PointerScroll { .. }
        )
    {
        lp.inner.comp.injection.agent_pointer_input_at = Some(std::time::Instant::now());
    }
    let input_seq = lp.inner.comp.injection.next_seq();
    let target = if keyboard {
        key_result.2
    } else if target_window.is_some() {
        button_delivery
    } else {
        button_delivery.or_else(|| delivery_target(lp, seat, false))
    };
    // The window the input reached (its root
    // toplevel) times its first update committed afterwards, within a
    // second, as input-to-present. `input_seq` is minted just above, so it
    // is strictly increasing by construction.
    let window = target.and_then(|(id, _)| {
        let root = root_of(lp, SurfaceId(id));
        lp.inner
            .comp
            .registry
            .get(root)
            .filter(|record| record.role().managed_toplevel())
            .map(|record| (record.id().0, record.generation()))
    });
    lp.inner.comp.presentation.stats.mark_input(
        window,
        ledger::presentation_stats::InputMark {
            seat,
            input_seq,
            injected_at_us,
        },
    );
    let pointer = pointer_position(lp, seat);
    let body = json!({
        "input_seq": input_seq,
        "injected_at_us": injected_at_us,
        "pointer": pointer.map(|(output, _, x, y)| json!({"output": output, "x": x, "y": y})),
        "target": target.map(|(id, generation)| json!({"id": id, "generation": generation})),
        "targeted": target_window.map(|(id, generation)| json!({"id": id, "generation": generation})),
        "completed_events": key_result.1,
    });
    match key_result.0 {
        Some(reason) => ControlReply::refused(reason, body),
        None => ControlReply::Body(body),
    }
}

// ── the human seat ───────────────────────────────────────────────────────────

/// The refusal ladder, then `comp.window.focus`
/// (with `raise`), then the op with the focus verified.
fn human_targeted(
    lp: &mut Loop,
    id: u64,
    generation: u64,
    raise: bool,
    op: &InputOp,
) -> ControlReply {
    let window =
        window_record(lp, id, generation).and_then(|sid| crate::control::window_of(lp, sid));
    let human = lp.state.seat.seat.clone();
    let facts = HumanTargetedFacts {
        region_select: false,
        session_lock: world::comp::session_lock::active(lp),
        exclusive_layer: exclusive_layer(lp),
        current_workspace: lp.inner.comp.current_workspace(),
        input_presentable: true,
        visible: window
            .as_ref()
            .is_some_and(|window| crate::control::drawn(lp, window)),
        keyboard_grab: human
            .get_keyboard()
            .is_some_and(|keyboard| keyboard.is_grabbed())
            || human.input_method().keyboard_grabbed(),
        pointer_grab: lp.inner.comp.interactive.is_some()
            || (human
                .get_pointer()
                .is_some_and(|pointer| pointer.is_grabbed())
                && delivery_target(lp, SeatKind::Human, false) != Some((id, generation))),
    };
    let plan = human_targeted_preflight(&lp.inner.comp.registry, id, generation, op, &facts);
    match plan {
        Err(reply) => reply,
        Ok(HumanTargetedPlan::Release) => payload(lp, SeatKind::Human, op, Some((id, generation))),
        Ok(HumanTargetedPlan::FocusThenDeliver) => {
            let focused = crate::control::window(
                lp,
                &WindowOp::Focus {
                    id,
                    generation,
                    raise,
                },
            );
            if !matches!(&focused, Some(ControlReply::Body(body)) if body["focused"] == true)
                || delivery_target(lp, SeatKind::Human, true) != Some((id, generation))
            {
                return target_unfocusable(id, generation, "focus_refused");
            }
            // No event-loop yield between the fence, the focus and the injection.
            payload(lp, SeatKind::Human, op, Some((id, generation)))
        }
    }
}

/// The button goes to the named window
/// without the device hit-test (which would raise it regardless of `raise`).
fn targeted_button(
    lp: &mut Loop,
    seat: SeatKind,
    id: u64,
    generation: u64,
    button: u32,
    pressed: bool,
    time: u32,
) {
    if swallow_blank(
        lp,
        seat,
        world::comp::blank::Edge::injected_button(button, pressed),
    ) {
        return;
    }
    // A retarget a given-up lock owes the main pointer comes first.
    seat::pointer::input::settle_lock_retarget(lp);
    let Some(pointer) = seat_of(lp, seat).and_then(|handle| handle.get_pointer()) else {
        return;
    };
    if pressed && !pointer.is_grabbed() {
        let Some(sid) = window_record(lp, id, generation) else {
            return;
        };
        let Some(window) = crate::control::window_of(lp, sid) else {
            return;
        };
        // The session lock's rule at delivery: no enter on a non-lock window.
        let Some(surface) = window
            .wl_surface()
            .map(|surface| surface.into_owned())
            .filter(|surface| lp.state.lock_admits(surface))
        else {
            return;
        };
        let Some(origin) = surface_origin(lp, &window) else {
            return;
        };
        let location = pointer.current_location();
        pointer.motion(
            &mut lp.state,
            Some((surface, origin)),
            &MotionEvent {
                location,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        pointer.frame(&mut lp.state);
    }
    // The session lock's rule at delivery (seat paths do the same).
    if let Some(handle) = seat_of(lp, seat) {
        lp.state.keep_seat_off_clients(&handle);
    }
    note_hold(lp, seat, Hold::Button(button), pressed);
    injected(lp, seat);
    world::seat::send_button(
        &pointer,
        &mut lp.state,
        &ButtonEvent {
            serial: SERIAL_COUNTER.next_serial(),
            time,
            button,
            state: button_state(pressed),
        },
    );
    pointer.frame(&mut lp.state);
}

/// A pointer move on the human seat, delivered through the engine's pointer
/// path (corners, edge pan, focus).
fn move_human_pointer(
    lp: &mut Loop,
    target: &PointerMoveTarget,
    corners: bool,
    time: u32,
) -> Result<(), ControlReply> {
    if swallow_blank(lp, SeatKind::Human, world::comp::blank::Edge::Other) {
        return Ok(());
    }
    let moved = match target {
        PointerMoveTarget::Relative { dx, dy } => Moved::By(*dx, *dy),
        PointerMoveTarget::Output { output, x, y } => {
            let (_, row, x, y) = output_row(lp, output.as_deref(), *x, *y)?;
            // The cursor goes to that output (the engine keeps one cursor output).
            let name = row.name.clone();
            let key = lp
                .inner
                .space_state()
                .state
                .outputs()
                .find(|candidate| candidate.name() == name)
                .map(world::state::output_key);
            if key.is_some() {
                lp.inner.cursor_output = key;
            }
            Moved::To(Point::from((x * row.scale, y * row.scale)))
        }
        PointerMoveTarget::Window {
            id,
            generation,
            x,
            y,
            require_hit,
        } => {
            let world = window_point(lp, *id, *generation, *x, *y)?;
            if *require_hit {
                check_hit(lp, *id, *x, *y, world)?;
            }
            let transform: Transform =
                (Point::<f64, Logical>::from(world), lp.size_ctx_all()).into();
            Moved::To(transform.into())
        }
    };
    // A region selection holds the seat: the move is its.
    if let Some(run) = lp
        .inner
        .comp
        .region
        .run
        .as_ref()
        .filter(|run| run.result.is_none())
    {
        let at = match moved {
            Moved::By(dx, dy) => (run.pointer.0 + dx, run.pointer.1 + dy),
            Moved::To(position) => (position.x / run.scale, position.y / run.scale),
        };
        world::comp::region::motion(lp, at);
        injected(lp, SeatKind::Human);
        return Ok(());
    }
    lp.inner.comp.corners.set_suppressed(!corners);
    match moved {
        Moved::By(dx, dy) => seat::inject::pointer_by(lp, dx, dy, time),
        Moved::To(position) => seat::inject::pointer_to(lp, position, time),
    }
    lp.inner.comp.corners.set_suppressed(false);
    injected(lp, SeatKind::Human);
    Ok(())
}

enum Moved {
    By(f64, f64),
    To(Point<f64, Physical>),
}

/// `{window}` + `require_hit`: the point must be on an output and reach that
/// window (`off_output` / `occluded` otherwise).
fn check_hit(lp: &Loop, id: u64, x: f64, y: f64, world: (f64, f64)) -> Result<(), ControlReply> {
    let (rows, _, _) = crate::project::project_outputs(lp);
    let on_output = rows.values().any(|row| {
        (f64::from(row.x)..f64::from(row.x) + f64::from(row.width)).contains(&world.0)
            && (f64::from(row.y)..f64::from(row.y) + f64::from(row.height)).contains(&world.1)
    });
    if !on_output {
        return Err(ControlReply::refused(
            "off_output",
            json!({"id": id, "x": x, "y": y}),
        ));
    }
    let under = human_root_at(lp, world);
    if under.map(|(under, _)| under) != Some(id) {
        return Err(ControlReply::refused(
            "occluded",
            json!({
                "id": id,
                "under": under.map(|(id, generation)| json!({"id": id, "generation": generation})),
            }),
        ));
    }
    Ok(())
}

/// The root window record a human pointer at `world` would reach (client
/// content or its chrome).
fn human_root_at(lp: &Loop, world: (f64, f64)) -> Option<(u64, u64)> {
    let hit = surface_under_filtered(lp, Point::from(world), &|hit| visible_hit(lp, hit))?;
    let id = match hit.surface() {
        Some(surface) => record_of(lp, surface)?,
        None => SurfaceHandle::of_window(hit.window()?)
            .and_then(|handle| lp.inner.comp.registry.id_for_handle(&handle))?,
    };
    let root = root_of(lp, id);
    let record = lp.inner.comp.registry.get(root)?;
    Some((record.id().0, record.generation()))
}

// ── the agent seat ───────────────────────────────────────────────────────────

/// A `{window}`-targeted op on the agent seat.
fn agent_targeted(
    lp: &mut Loop,
    id: u64,
    generation: u64,
    raise: bool,
    op: &InputOp,
) -> ControlReply {
    let Some(agent) = lp.state.seat.agent.clone() else {
        return ControlReply::Busy;
    };
    let keyboard_op = matches!(op, InputOp::Key { .. } | InputOp::Text(_));
    let window =
        window_record(lp, id, generation).and_then(|sid| crate::control::window_of(lp, sid));
    let surface = window
        .as_ref()
        .and_then(|window| window.wl_surface().map(|surface| surface.into_owned()));
    let pointer_on_target = delivery_target(lp, SeatKind::Agent, false) == Some((id, generation));
    // Resolve every pointer check before changing either device's focus.
    let position = lp
        .inner
        .comp
        .injection
        .agent_pointer
        .filter(|_| pointer_on_target)
        .or_else(|| window.as_ref().and_then(|window| window_center(lp, window)));
    let root = window_record(lp, id, generation);
    let hit = match (keyboard_op, root, position) {
        (false, Some(root), Some(position)) => agent_hit(lp, Some(root), position).ok().flatten(),
        _ => None,
    };
    let facts = AgentTargetedFacts {
        session_lock: world::comp::session_lock::active(lp),
        target: surface
            .as_ref()
            .and_then(|surface| agent_target(lp, surface)),
        keyboard_grabbed: agent
            .get_keyboard()
            .is_some_and(|keyboard| keyboard.is_grabbed()),
        // A popup grab whose delivery target is the named window keeps its
        // keyboard focus.
        matching_popup: agent
            .get_keyboard()
            .and_then(|keyboard| {
                keyboard.with_grab(|_, grab| grab.is::<PopupKeyboardGrab<Dispatch>>())
            })
            .unwrap_or(false)
            && delivery_target(lp, SeatKind::Agent, true) == Some((id, generation)),
        pointer_grabbed: agent
            .get_pointer()
            .is_some_and(|pointer| pointer.is_grabbed()),
        pointer_on_target,
        hit: hit
            .as_ref()
            .and_then(|(surface, _)| agent_target(lp, surface)),
    };
    let plan = agent_targeted_preflight(&lp.inner.comp.registry, id, generation, raise, op, &facts);
    match plan {
        Err(reply) => reply,
        Ok(AgentTargetedPlan::Release) => payload(lp, SeatKind::Agent, op, Some((id, generation))),
        Ok(AgentTargetedPlan::Deliver {
            focus_keyboard,
            move_pointer,
        }) => {
            if raise {
                match crate::control::window(lp, &WindowOp::Raise { id, generation }) {
                    Some(ControlReply::Body(_)) => {}
                    Some(reply) => return reply,
                    None => return ControlReply::Busy,
                }
            }
            if focus_keyboard
                && let (Some(keyboard), Some(surface)) = (agent.get_keyboard(), surface)
            {
                lp.state
                    .focus_keyboard(&keyboard, Some(surface), SERIAL_COUNTER.next_serial());
            }
            if move_pointer && let (Some(hit), Some(position)) = (hit, position) {
                agent_motion(lp, Some(hit), position, now_ms(lp));
            }
            payload(lp, SeatKind::Agent, op, Some((id, generation)))
        }
    }
}

/// Move the agent pointer.
fn move_agent_pointer(
    lp: &mut Loop,
    target: &PointerMoveTarget,
    time: u32,
) -> Result<(), ControlReply> {
    let (hit, position, placement) = resolve_agent_motion(lp, target)?;
    let previous_placement = lp.inner.comp.injection.agent_placement;
    match target {
        PointerMoveTarget::Relative { dx, dy } => {
            agent_motion_delta(lp, hit, position, time, Some((*dx, *dy)))
        }
        _ => agent_motion(lp, hit, position, time),
    }
    lp.inner.comp.injection.agent_placement =
        if lp.inner.comp.injection.agent_pointer == Some(position) {
            placement
        } else {
            // A client constraint kept the pointer in its original zone.
            previous_placement
        };
    injected(lp, SeatKind::Agent);
    Ok(())
}

/// One agent pointer step of a `comp.motion.run` glide, to output-local
/// `(x, y)` on `output` (the default output when `None`). It is the agent
/// seat's own output move, so a grab or an unknown output refuses here as it
/// would for a single `comp.input.pointer.move`.
pub fn glide_step(lp: &mut Loop, output: Option<&str>, x: f64, y: f64) -> Result<(), ControlReply> {
    let target = PointerMoveTarget::Output {
        output: output.map(str::to_string),
        x,
        y,
    };
    let time = now_ms(lp);
    move_agent_pointer(lp, &target, time)
}

/// Where an agent move lands and what it hits,
/// without moving anything (the delivery and the coalescing preview share
/// it, so a discarded preview never changes focus).
fn resolve_agent_motion(
    lp: &Loop,
    target: &PointerMoveTarget,
) -> Result<AgentMotion, ControlReply> {
    let pointer = agent_pointer(lp).ok_or(ControlReply::Busy)?;
    let (root, position) = match target {
        PointerMoveTarget::Window {
            id,
            generation,
            x,
            y,
            ..
        } => {
            let sid =
                window_record(lp, *id, *generation).ok_or_else(|| stale(lp, *id, *generation))?;
            let window = crate::control::window_of(lp, sid);
            let surface = window
                .as_ref()
                .and_then(|window| window.wl_surface().map(|surface| surface.into_owned()));
            policy::agent::validate_agent_surface(
                surface
                    .as_ref()
                    .and_then(|surface| agent_target(lp, surface)),
                false,
                false,
            )?;
            (Some(sid), window_point(lp, *id, *generation, *x, *y)?)
        }
        PointerMoveTarget::Relative { dx, dy } => {
            let (x, y) = lp
                .inner
                .comp
                .injection
                .agent_pointer
                .ok_or_else(|| agent_refusal("no_pointer_target"))?;
            (None, (x + dx, y + dy))
        }
        PointerMoveTarget::Output { output, x, y } => {
            let (_, row, x, y) = output_row(lp, output.as_deref(), *x, *y)?;
            (None, (f64::from(row.x) + x, f64::from(row.y) + y))
        }
    };
    let (extent_position, placement) = seat::pointer::input::extent::agent_position(
        lp,
        Point::from(position),
        matches!(target, PointerMoveTarget::Relative { .. }),
    );
    let position = (extent_position.x, extent_position.y);
    let click_grab = pointer
        .with_grab(|_, grab| grab.is::<ClickGrab<Dispatch>>())
        .unwrap_or(false);
    let popup_grab = pointer
        .with_grab(|_, grab| grab.is::<PopupPointerGrab<Dispatch>>())
        .unwrap_or(false);
    if pointer.is_grabbed() {
        if let Some((surface, _)) = pointer.grab_start_data().and_then(|start| start.focus) {
            agent_yield(lp, &surface)?;
        }
        if !click_grab && !popup_grab && !lp.state.dnd.for_seat(SeatKind::Agent).active {
            return Err(agent_refusal("pointer_grab"));
        }
        // Click and popup grabs keep routing on this seat. An explicitly
        // named window must still belong to the grab's original root. A DnD
        // grab may cross to another admitted target instead.
        let start = pointer
            .grab_start_data()
            .and_then(|start| start.focus)
            .and_then(|(focus, _)| record_of(lp, &focus))
            .map(|id| root_of(lp, id));
        if !lp.state.dnd.for_seat(SeatKind::Agent).active
            && start.is_none_or(|start| root.is_some_and(|root| root != start))
        {
            return Err(agent_refusal("pointer_grab"));
        }
    }
    let hit = agent_hit(lp, root, position)?;
    if root.is_some() && hit.is_none() {
        return Err(agent_refusal("chrome_target"));
    }
    if let Some((surface, _)) = &hit {
        policy::agent::validate_agent_surface(agent_target(lp, surface), false, false)?;
    }
    Ok((hit, position, placement))
}

/// Two adjacent agent moves with the same
/// coordinate contract that land on the same surface fold into one (relative
/// deltas add up; absolute targets keep the later one). Grabs are ordering
/// barriers. Previews only: nothing moves.
pub fn coalesce_agent_motion(lp: &Loop, previous: &InputOp, next: &InputOp) -> Option<InputOp> {
    if agent_pointer(lp).is_none_or(|pointer| pointer.is_grabbed()) {
        return None;
    }
    let motion = |op: &InputOp| match op {
        InputOp::OnSeat {
            seat: SeatKind::Agent,
            op,
        } => match op.as_ref() {
            // Corner velocity and press slop need every sample. Only a caller
            // explicitly suppressing corners permits motion coalescing.
            InputOp::PointerMove {
                target,
                corners: false,
            } => Some(target.clone()),
            _ => None,
        },
        _ => None,
    };
    let previous = motion(previous)?;
    let next = motion(next)?;
    let combined = match (&previous, &next) {
        (
            PointerMoveTarget::Relative { dx, dy },
            PointerMoveTarget::Relative { dx: nx, dy: ny },
        ) => PointerMoveTarget::Relative {
            dx: dx + nx,
            dy: dy + ny,
        },
        (
            PointerMoveTarget::Window {
                id,
                generation,
                require_hit,
                ..
            },
            PointerMoveTarget::Window {
                id: next_id,
                generation: next_generation,
                require_hit: next_hit,
                ..
            },
        ) if (id, generation, require_hit) == (next_id, next_generation, next_hit) => next.clone(),
        (
            PointerMoveTarget::Output { output, .. },
            PointerMoveTarget::Output {
                output: next_output,
                ..
            },
        ) if output == next_output => next.clone(),
        _ => return None,
    };
    let (before, before_position, _) = resolve_agent_motion(lp, &previous).ok()?;
    let (after, after_position, _) = resolve_agent_motion(lp, &combined).ok()?;
    if let (
        PointerMoveTarget::Relative { dx, dy },
        PointerMoveTarget::Relative { dx: cx, dy: cy },
    ) = (&previous, &combined)
    {
        let (x, y) = lp.inner.comp.injection.agent_pointer?;
        if before_position != (x + dx, y + dy) || after_position != (x + cx, y + cy) {
            return None;
        }
    }
    if before.as_ref()?.0 != after.as_ref()?.0 {
        return None;
    }
    Some(InputOp::OnSeat {
        seat: SeatKind::Agent,
        op: Box::new(InputOp::PointerMove {
            target: combined,
            corners: false,
        }),
    })
}

/// Resolve the Wayland surface at a host-Space point. Compositor pixels
/// without a Wayland surface yield no client focus. A named root restricts
/// the hit to that root (or refuses `chrome_target`).
/// The agent seat's hit: the surface under the point and its surface-local position.
type AgentHit = (WlSurface, Point<f64, Logical>);
/// Where an agent move lands (host Space) and what it hits there.
type AgentMotion = (Option<AgentHit>, (f64, f64), Option<u64>);

fn agent_hit(
    lp: &Loop,
    root: Option<SurfaceId>,
    position: (f64, f64),
) -> Result<Option<AgentHit>, ControlReply> {
    let carried_root = lp
        .state
        .toplevel_drag
        .carried_surface(SeatKind::Agent)
        .as_ref()
        .and_then(|surface| record_of(lp, surface))
        .map(|id| root_of(lp, id));
    let hit = surface_under_filtered(lp, Point::from(position), &|hit| {
        if carried_root.is_some_and(|carried| {
            hit.surface()
                .and_then(|s| record_of(lp, s))
                .is_some_and(|id| root_of(lp, id) == carried)
        }) || !visible_hit(lp, hit)
        {
            return false;
        }
        match root {
            None => true,
            Some(root) => hit
                .surface()
                .and_then(|surface| record_of(lp, surface))
                .is_some_and(|id| root_of(lp, id) == root),
        }
    });
    match hit {
        None => Ok(None),
        Some(hit) => match (hit.surface(), hit.position_motion()) {
            (Some(surface), Some(origin)) => {
                require_agent_seat(lp, surface)?;
                agent_yield(lp, surface)?;
                Ok(Some((surface.clone(), origin)))
            }
            _ => Ok(None),
        },
    }
}

fn agent_yield(lp: &Loop, surface: &WlSurface) -> Result<(), ControlReply> {
    if lp.state.seat.agent_yielded(surface) {
        Err(ControlReply::refused(
            "human_input",
            json!({"seat":"agent","yield_ms":500}),
        ))
    } else {
        Ok(())
    }
}

fn cleanup_input(op: &InputOp) -> bool {
    match op {
        InputOp::ReleaseAll
        | InputOp::PointerOff
        | InputOp::Key {
            action: PressAction::Release,
            ..
        }
        | InputOp::PointerButton {
            action: PressAction::Release,
            ..
        } => true,
        InputOp::Targeted { op, .. } | InputOp::OnSeat { op, .. } => cleanup_input(op),
        _ => false,
    }
}

fn agent_motion(
    lp: &mut Loop,
    focus: Option<(WlSurface, Point<f64, Logical>)>,
    position: (f64, f64),
    time: u32,
) {
    agent_motion_delta(lp, focus, position, time, None);
}

fn agent_motion_delta(
    lp: &mut Loop,
    focus: Option<(WlSurface, Point<f64, Logical>)>,
    position: (f64, f64),
    time: u32,
    relative: Option<(f64, f64)>,
) {
    if relative.is_none() {
        lp.inner.comp.injection.agent_placement = None;
    }
    lp.inner.comp.injection.agent_pointer_input_at = Some(std::time::Instant::now());
    lp.state
        .schedule_redraw(dispatcher::state::RedrawReason::AgentInput);
    seat::inject::pointer_at_on(
        lp,
        SeatKind::Agent,
        Point::from(position),
        focus,
        relative.map(Point::from),
        time,
    );
}

/// Convert wlcs screen coordinates with the compositor's native camera transform.
#[cfg(feature = "wlcs")]
pub fn wlcs_world_point(lp: &Loop, x: f64, y: f64) -> Point<f64, Logical> {
    // wlcs uses top-left screen pixels; the native Space is centre-anchored.
    let context = lp.size_ctx_all();
    let transform: Transform = (
        Point::<f64, smithay::utils::Physical>::from((x * context.scale, y * context.scale)),
        context,
    )
        .into();
    transform.into_storage_point_f64()
}

#[cfg(feature = "wlcs")]
/// Native agent touch injection for the optional wlcs adapter. It shares the
/// agent's output bounds, visible-surface hit test, clock and activity lane.
/// Touch focus continuity is maintained by Smithay; the adapter checks slots.
pub fn agent_touch(
    lp: &mut Loop,
    slot: u32,
    phase: &str,
    x: f64,
    y: f64,
) -> Result<(), ControlReply> {
    use smithay::input::touch::{DownEvent, MotionEvent as TouchMotion, UpEvent};
    if world::comp::session_lock::active(lp) {
        return Err(ControlReply::Locked);
    }
    let Some(touch) = lp.state.seat.agent.as_ref().and_then(|s| s.get_touch()) else {
        return Err(agent_refusal("touch_unavailable"));
    };
    let time = now_ms(lp);
    let serial = SERIAL_COUNTER.next_serial();
    let slot = Some(slot).into();
    if phase != "touch_down"
        && touch
            .grab_start_data()
            .and_then(|start| start.focus)
            .is_none_or(|(surface, _)| !surface.is_alive())
    {
        return Err(agent_refusal("touch_focus_lost"));
    }
    if phase == "touch_up" {
        touch.up(&mut lp.state, &UpEvent { slot, serial, time });
    } else {
        let (_, _, x, y) = output_row(lp, None, x, y)?;
        let point = wlcs_world_point(lp, x, y);
        let position = (point.x, point.y);
        if phase == "touch_down" {
            let focus =
                agent_hit(lp, None, position)?.ok_or_else(|| agent_refusal("touch_no_target"))?;
            touch.down(
                &mut lp.state,
                Some(focus),
                &DownEvent {
                    slot,
                    location: position.into(),
                    serial,
                    time,
                },
            );
        } else {
            if touch.current_focus(slot).is_some_and(|(surface, _)| {
                world::surface::interface::hit::grabbed_surface_suppressed(lp, &surface)
            }) {
                touch.cancel(&mut lp.state);
                return Ok(());
            }
            let focus = touch.current_focus(slot).and_then(|(surface, _)| {
                world::surface::interface::hit::grabbed_surface_origin(
                    lp,
                    &surface,
                    position.into(),
                )
                .map(|origin| (surface, origin))
            });
            touch.motion(
                &mut lp.state,
                focus,
                &TouchMotion {
                    slot,
                    location: position.into(),
                    time,
                },
            );
        }
    }
    touch.frame(&mut lp.state);
    injected(lp, SeatKind::Agent);
    Ok(())
}

/// The agent preflight's facts.
fn agent_seat_facts(lp: &Loop) -> AgentSeatFacts {
    let Some(agent) = lp.state.seat.agent.as_ref() else {
        return AgentSeatFacts::default();
    };
    let keyboard = agent.get_keyboard();
    let pointer = agent.get_pointer();
    AgentSeatFacts {
        session_lock: world::comp::session_lock::active(lp),
        keyboard_grab: keyboard
            .as_ref()
            .and_then(|keyboard| {
                keyboard.with_grab(|_, grab| !grab.is::<PopupKeyboardGrab<Dispatch>>())
            })
            .unwrap_or(false),
        pointer_grab: pointer
            .as_ref()
            .and_then(|pointer| {
                pointer.with_grab(|_, grab| {
                    !grab.is::<PopupPointerGrab<Dispatch>>()
                        && !grab.is::<ClickGrab<Dispatch>>()
                        && !lp.state.dnd.for_seat(SeatKind::Agent).active
                })
            })
            .unwrap_or(false),
        popup_pointer_grab: pointer
            .as_ref()
            .and_then(|pointer| {
                pointer.with_grab(|_, grab| grab.is::<PopupPointerGrab<Dispatch>>())
            })
            .unwrap_or(false),
        keyboard_target: keyboard
            .as_ref()
            .and_then(|keyboard| keyboard.current_focus())
            .map(|surface| agent_target(lp, &surface)),
        pointer_target: pointer
            .as_ref()
            .and_then(|pointer| pointer.current_focus())
            .map(|surface| agent_target(lp, &surface)),
    }
}

/// The agent target facts for `surface` (its root's record).
pub(crate) fn agent_seat_offered(lp: &Loop, surface: &WlSurface) -> bool {
    surface.client().is_some_and(|client| {
        if protocols::layershell::osd::compositor_state(&client).is_some() {
            return protocols::layershell::osd::authorized(
                &client,
                &lp.state.output.display_handle,
            );
        }
        if client
            .get_data::<smithay::xwayland::XWaylandClientData>()
            .is_some()
        {
            return false;
        }
        if record_of(lp, surface)
            .and_then(|id| lp.inner.comp.registry.get(root_of(lp, id)))
            .is_some_and(|record| matches!(record.role(), SurfaceRole::Layer))
        {
            return true;
        }
        lp.state
            .seat
            .agent_clients
            .lock()
            .unwrap()
            .get(&client.id())
            .copied()
            .unwrap_or(false)
    })
}

fn require_agent_seat(lp: &Loop, surface: &WlSurface) -> Result<(), ControlReply> {
    if agent_seat_offered(lp, surface) {
        return Ok(());
    }
    let window = record_of(lp, surface).map(|id| root_of(lp, id).0);
    // X11 windows: no setting changes this, so name none.
    if surface.client().is_some_and(|client| {
        client
            .get_data::<smithay::xwayland::XWaylandClientData>()
            .is_some()
    }) {
        return Err(ControlReply::refused(
            "seat_unavailable",
            json!({
                "seat": "agent", "window": window, "setting": null, "settings": [],
                "reason": "X11 windows (Xwayland) never receive the agent seat"
            }),
        ));
    }
    let executable = surface.client().and_then(|client| {
        let pid = client
            .get_credentials(&lp.state.output.display_handle)
            .ok()?
            .pid;
        std::fs::read_link(format!("/proc/{pid}/exe")).ok()
    });
    let name = executable
        .as_ref()
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str())
        .map(|name| name.strip_suffix(" (deleted)").unwrap_or(name));
    let settings = comp_model::agent_seat::refusal_settings(name);
    Err(ControlReply::refused(
        "seat_unavailable",
        json!({
            "seat": "agent", "window": window, "setting": settings[0], "settings": settings,
            "reason": "Change the named agent seat settings, then restart the app"
        }),
    ))
}

fn agent_target(lp: &Loop, surface: &WlSurface) -> Option<AgentTarget> {
    let id = record_of(lp, surface)?;
    let root = root_of(lp, id);
    let record = lp.inner.comp.registry.get(root)?;
    let client = surface.client();
    let agent = lp.state.seat.agent.as_ref();
    let bound = |keyboard: bool| {
        let (Some(client), Some(agent)) = (client.as_ref(), agent) else {
            return false;
        };
        if keyboard {
            agent
                .get_keyboard()
                .is_some_and(|handle| handle.client_keyboards(client).next().is_some())
        } else {
            agent
                .get_pointer()
                .is_some_and(|handle| handle.client_pointers(client).next().is_some())
        }
    };
    Some(AgentTarget {
        x11: matches!(record.role(), SurfaceRole::X11 { .. }),
        root_mapped: record.mapped(),
        tree_mapped: tree_mapped(lp, id),
        // viud has no presentation ledger yet: a mapped surface is presentable
        // (as in `control::window_facts`).
        input_presentable: true,
        has_client: client.is_some(),
        keyboard_bound: bound(true),
        pointer_bound: bound(false),
    })
}

// ── delivery ─────────────────────────────────────────────────────────────────

fn inject_button(lp: &mut Loop, seat: SeatKind, button: u32, pressed: bool, time: u32) {
    if swallow_blank(
        lp,
        seat,
        world::comp::blank::Edge::injected_button(button, pressed),
    ) {
        return;
    }
    // A region selection takes the human seat's buttons.
    if seat == SeatKind::Human && world::comp::region::button(lp, button, pressed) {
        injected(lp, seat);
        return;
    }
    if seat == SeatKind::Human && pressed {
        world::comp::injection::note_press(lp, true);
    }
    note_hold(lp, seat, Hold::Button(button), pressed);
    injected(lp, seat);
    seat::inject::button_on(lp, seat, button, pressed, time);
}

#[allow(clippy::too_many_arguments)]
fn inject_scroll(
    lp: &mut Loop,
    seat: SeatKind,
    dx: Option<f64>,
    dy: Option<f64>,
    source: ScrollSource,
    v120: (Option<i32>, Option<i32>),
    time: u32,
) {
    if swallow_blank(lp, seat, world::comp::blank::Edge::Other) {
        return;
    }
    injected(lp, seat);
    let source = match source {
        ScrollSource::Wheel => AxisSource::Wheel,
        ScrollSource::Finger => AxisSource::Finger,
        ScrollSource::Continuous => AxisSource::Continuous,
    };
    match seat {
        SeatKind::Human => seat::inject::scroll(
            lp,
            seat::inject::Scroll {
                time,
                horizontal: dx,
                vertical: dy,
                v120,
                source,
            },
        ),
        SeatKind::Agent => {
            let mut frame = AxisFrame::new(time).source(source);
            let mut carries_anything = false;
            for (axis, amount, v120) in [
                (smithay::backend::input::Axis::Horizontal, dx, v120.0),
                (smithay::backend::input::Axis::Vertical, dy, v120.1),
            ] {
                let Some(amount) = amount else { continue };
                let stops =
                    amount == 0.0 && matches!(source, AxisSource::Finger | AxisSource::Continuous);
                if !stops && amount == 0.0 && v120.is_none_or(|value| value == 0) {
                    continue;
                }
                carries_anything = true;
                frame = frame.value(axis, amount);
                if let Some(value) = v120 {
                    frame = frame.v120(axis, value);
                }
                if stops {
                    frame = frame.stop(axis);
                }
            }
            if carries_anything && let Some(pointer) = agent_pointer(lp) {
                // An owed retarget first, then the session lock's rule at
                // delivery (seat paths do the same).
                seat::pointer::input::settle_lock_retarget(lp);
                if let Some(agent) = seat_of(lp, SeatKind::Agent) {
                    lp.state.keep_seat_off_clients(&agent);
                }
                pointer.axis(&mut lp.state, frame);
                pointer.frame(&mut lp.state);
            }
        }
    }
}

/// Check continuity before every press; a failure
/// releases what this call pressed. Returns `(failure, completed events,
/// delivery target)`.
fn inject_keys(
    lp: &mut Loop,
    seat: SeatKind,
    events: Vec<(Keycode, bool, bool)>,
    target: Option<(u64, u64)>,
    time: u32,
) -> (Option<&'static str>, usize, Option<(u64, u64)>) {
    let mut pressed_here = BTreeSet::new();
    let mut completed = 0;
    let mut delivery = None;
    let mut payload_seen = false;
    let mut failure = None;
    for (keycode, pressed, required) in events {
        if pressed && target.is_some() && delivery_target(lp, seat, true) != target {
            failure = Some("target_changed");
            break;
        }
        let was_held = lp
            .inner
            .comp
            .injection
            .holds_mut(seat)
            .owners_of(Hold::Key(keycode.raw()))
            > 0;
        let (handled, delivered) = inject_key(lp, seat, keycode, pressed, time);
        completed += 1;
        if required && (pressed || !payload_seen) {
            if delivered.is_some() {
                delivery = delivered;
            }
            payload_seen = true;
        }
        if pressed {
            if !was_held {
                pressed_here.insert(keycode.raw());
            }
            if required && !was_held && !handled {
                failure = Some("no_keyboard_target");
                break;
            }
        } else {
            pressed_here.remove(&keycode.raw());
        }
    }
    if failure.is_some() {
        release_holds(
            lp,
            seat,
            pressed_here.into_iter().map(Hold::Key).collect(),
            time,
        );
    }
    (failure, completed, delivery)
}

/// One key edge on a seat. Returns whether something took it and the
/// window it was delivered to.
fn inject_key(
    lp: &mut Loop,
    seat: SeatKind,
    keycode: Keycode,
    pressed: bool,
    time: u32,
) -> (bool, Option<(u64, u64)>) {
    if swallow_blank(
        lp,
        seat,
        world::comp::blank::Edge::injected_key(keycode.raw(), pressed),
    ) {
        return (true, None);
    }
    // A region selection takes the human seat's keys: handled, no target.
    if seat == SeatKind::Human && world::comp::region::key(lp, keycode.raw(), pressed) {
        injected(lp, seat);
        return (true, None);
    }
    if seat == SeatKind::Human && pressed {
        world::comp::injection::note_press(lp, false);
    }
    note_hold(lp, seat, Hold::Key(keycode.raw()), pressed);
    injected(lp, seat);
    let ui_held = seat == SeatKind::Human && ui_keyboard_held(lp);
    lp.inner.comp.bindings.for_seat_mut(seat).last_edge = None;
    seat::inject::key_on(lp, seat, keycode, pressed, time);
    if let Some(edge) = lp.inner.comp.bindings.for_seat_mut(seat).last_edge
        && (edge.took || edge.modifier)
    {
        return (
            true,
            if edge.took {
                None
            } else {
                delivery_target(lp, seat, true)
            },
        );
    }
    if ui_held {
        return (true, scene_keyboard_target(lp));
    }
    let focused = seat_of(lp, seat)
        .and_then(|handle| handle.get_keyboard())
        .is_some_and(|keyboard| keyboard.current_focus().is_some());
    (focused, delivery_target(lp, seat, true))
}

/// `release_all` on one seat: everything injection holds there, and only
/// that; the agent's popups are dismissed too.
fn release_injected(lp: &mut Loop, seat: SeatKind) {
    let holds = lp.inner.comp.injection.holds_mut(seat).take_all();
    let time = now_ms(lp);
    release_holds(lp, seat, holds, time);
    if seat == SeatKind::Human {
        lp.inner.comp.blank.clear_injected_holds();
    }
    if seat == SeatKind::Agent {
        dismiss_agent_popups(lp);
        // Both bare (both-seat) and explicitly agent-scoped release_all
        // start a fresh idle window after giving up a long-held button.
        lp.inner.comp.injection.agent_pointer_input_at = Some(std::time::Instant::now());
    }
}

/// End the agent seat's popup grab and dismiss its popups.
fn dismiss_agent_popups(lp: &mut Loop) {
    let root = lp
        .state
        .agent_popup_grab
        .take()
        .and_then(|mut grab| grab.ungrab(smithay::desktop::PopupUngrabStrategy::All));
    let Some(agent) = lp.state.seat.agent.clone() else {
        return;
    };
    if let Some(keyboard) = agent.get_keyboard()
        && keyboard
            .with_grab(|_, grab| grab.is::<PopupKeyboardGrab<Dispatch>>())
            .unwrap_or(false)
    {
        keyboard.unset_grab(&mut lp.state);
        // PopupKeyboardGrab::unset does not restore focus. Match Smithay's
        // normal popup dismissal, returning it to the parent without keys up.
        lp.state
            .focus_keyboard(&keyboard, root, SERIAL_COUNTER.next_serial());
    }
    if let Some(pointer) = agent.get_pointer()
        && pointer
            .with_grab(|_, grab| grab.is::<PopupPointerGrab<Dispatch>>())
            .unwrap_or(false)
    {
        let time = now_ms(lp);
        pointer.unset_grab_without_focus_restore(&mut lp.state, SERIAL_COUNTER.next_serial(), time);
    }
}

/// Release the given holds the seat still has pressed: keys newest code
/// first, then buttons (policy `release_order`).
fn release_holds(lp: &mut Loop, seat: SeatKind, holds: Vec<Hold>, time: u32) {
    let Some(handle) = seat_of(lp, seat) else {
        return;
    };
    let pressed_keys = handle
        .get_keyboard()
        .map(|keyboard| keyboard.pressed_keys())
        .unwrap_or_default();
    let pressed_buttons = handle
        .get_pointer()
        .map(|pointer| pointer.current_pressed())
        .unwrap_or_default();
    for hold in release_order(&holds, |_| false) {
        match hold {
            Hold::Key(raw) if pressed_keys.contains(&Keycode::new(raw)) => {
                inject_key(lp, seat, Keycode::new(raw), false, time);
            }
            Hold::Button(button) if pressed_buttons.contains(&button) => {
                inject_button(lp, seat, button, false, time);
            }
            _ => {}
        }
    }
}

/// One injected event went through a seat: counted for a
/// sequence's yield and recorded as that seat's activity (an injected human
/// event counts as human input).
fn swallow_blank(lp: &mut Loop, seat: SeatKind, edge: world::comp::blank::Edge) -> bool {
    if seat == SeatKind::Human && world::comp::blank::consume(lp, edge) {
        injected(lp, seat);
        return true;
    }
    false
}

fn injected(lp: &mut Loop, seat: SeatKind) {
    let injection = &mut lp.inner.comp.injection;
    injection.events = injection.events.wrapping_add(1);
    match seat {
        // Human injection is human activity: the clock and every seat's idle
        // notification. The agent's moves only its own clock.
        SeatKind::Human => world::comp::injection::note_human_activity(lp),
        SeatKind::Agent => injection.note_activity(seat),
    }
}

/// Record an injected press or release, owned by the running sequence (or
/// `None`, a single command).
fn note_hold(lp: &mut Loop, seat: SeatKind, hold: Hold, pressed: bool) {
    let injection = &mut lp.inner.comp.injection;
    let owner = injection.current_run;
    injection.holds_mut(seat).note(owner, hold, pressed);
}

// ── lookups ──────────────────────────────────────────────────────────────────

fn seat_of(lp: &Loop, seat: SeatKind) -> Option<smithay::input::Seat<Dispatch>> {
    match seat {
        SeatKind::Human => Some(lp.state.seat.seat.clone()),
        SeatKind::Agent => lp.state.seat.agent.clone(),
    }
}

fn agent_pointer(lp: &Loop) -> Option<smithay::input::pointer::PointerHandle<Dispatch>> {
    lp.state
        .seat
        .agent
        .as_ref()
        .and_then(|agent| agent.get_pointer())
}

/// The registry record of a surface (an Xwayland surface resolves to its X
/// window's record).
fn record_of(lp: &Loop, surface: &WlSurface) -> Option<SurfaceId> {
    lp.inner
        .comp
        .registry
        .id_for_handle(&SurfaceHandle::resolve(surface))
}

/// A record's root (its parents walked up).
fn root_of(lp: &Loop, mut id: SurfaceId) -> SurfaceId {
    let registry = &lp.inner.comp.registry;
    for _ in 0..64 {
        match registry.get(id).and_then(|record| record.parent()) {
            Some(parent) => id = parent,
            None => break,
        }
    }
    id
}

/// The record and every ancestor are mapped and not dormant.
fn tree_mapped(lp: &Loop, mut id: SurfaceId) -> bool {
    let registry = &lp.inner.comp.registry;
    for _ in 0..64 {
        let Some(record) = registry.get(id) else {
            return false;
        };
        if !record.mapped() || record.role() == SurfaceRole::Dormant {
            return false;
        }
        match record.parent() {
            Some(parent) => id = parent,
            None => return true,
        }
    }
    false
}

/// `{id, generation}` of the root of whatever the seat now delivers to:
/// keyboard focus for keys, pointer focus otherwise.
fn delivery_target(lp: &Loop, seat: SeatKind, keyboard: bool) -> Option<(u64, u64)> {
    let handle = seat_of(lp, seat)?;
    let surface = if keyboard {
        handle.get_keyboard()?.current_focus()
    } else {
        handle.get_pointer()?.current_focus()
    }?;
    let id = record_of(lp, &surface)?;
    if seat == SeatKind::Agent && !tree_mapped(lp, id) {
        return None;
    }
    lp.inner
        .comp
        .registry
        .get(root_of(lp, id))
        .filter(|record| seat == SeatKind::Human || record.mapped())
        .map(|record| (record.id().0, record.generation()))
}

/// Whether a compositor UI surface holds the human keyboard (the UI
/// registry's keyboard focus): keys go to it ahead of the seat's client.
fn ui_keyboard_held(lp: &Loop) -> bool {
    lp.inner
        .surface()
        .registry
        .as_ref()
        .is_some_and(|registry| registry.keyboard_focus().is_some())
}

/// The scene surface holding the keyboard as `{id, generation}` (its
/// comp.props row), when the UI focus is a scene's; `None` for another
/// compositor UI surface (it has no row).
fn scene_keyboard_target(lp: &Loop) -> Option<(u64, u64)> {
    let scenes = &lp.inner.comp.scenes;
    let id = scenes.focus?;
    scenes
        .rows
        .iter()
        .find(|row| row.id == id)
        .map(|row| (id.0, row.generation))
}

/// A live `{id, generation}` window's record.
fn window_record(lp: &Loop, id: u64, generation: u64) -> Option<SurfaceId> {
    lp.inner
        .comp
        .registry
        .resolve_window_target(id, Some(generation))
        .ok()
        .map(|record| record.id())
}

fn stale(lp: &Loop, id: u64, generation: u64) -> ControlReply {
    match lp
        .inner
        .comp
        .registry
        .resolve_window_target(id, Some(generation))
    {
        Err(error) => ControlReply::WindowTarget { id, error },
        Ok(_) => ControlReply::Busy,
    }
}

/// Window-local `(x, y)` (from the window-geometry origin) in the host Space.
fn window_point(
    lp: &Loop,
    id: u64,
    generation: u64,
    x: f64,
    y: f64,
) -> Result<(f64, f64), ControlReply> {
    let sid = window_record(lp, id, generation).ok_or_else(|| stale(lp, id, generation))?;
    let origin = crate::control::window_of(lp, sid)
        .and_then(|window| lp.inner.host_space().state.element_location(&window))
        .ok_or(ControlReply::WindowTarget {
            id,
            error: surfaces::WindowTargetError::NotMapped,
        })?;
    Ok((f64::from(origin.x) + x, f64::from(origin.y) + y))
}

/// The middle of a window's geometry, in the host Space.
fn window_center(lp: &Loop, window: &smithay::desktop::Window) -> Option<(f64, f64)> {
    let origin = lp.inner.host_space().state.element_location(window)?;
    let size = window.geometry().size;
    Some((
        f64::from(origin.x) + f64::from(size.w) / 2.0,
        f64::from(origin.y) + f64::from(size.h) / 2.0,
    ))
}

/// Where a window's root surface sits in the host Space (its geometry origin
/// less the geometry offset): the pointer-focus origin.
fn surface_origin(lp: &Loop, window: &smithay::desktop::Window) -> Option<Point<f64, Logical>> {
    let location = lp.inner.host_space().state.element_location(window)?;
    Some((location - window.geometry().loc).to_f64())
}

/// Re-run the human pointer's hit-test where it stands: stacking or visibility moved
/// what is under the cursor, so focus follows without the cursor moving.
pub fn retarget_pointer(lp: &mut Loop) {
    try_retarget_pointer(lp);
}

/// Finish a scale change for the human pointer once the session can take it:
/// a paused or locked one, or a held constraint, leaves it pending.
pub fn service_scaled_pointer(lp: &mut Loop) {
    if lp.inner.output_scales.pointer_pending {
        lp.inner.output_scales.pointer_pending = !seat::pointer::input::retarget_scaled(lp);
    }
}

pub fn retarget_scaled_pointers(lp: &mut Loop) {
    service_scaled_pointer(lp);
    if let Some(position) = lp.inner.comp.injection.agent_pointer
        && let Some(pointer) = agent_pointer(lp)
        && !world::comp::session_lock::active(lp)
    {
        let focus = agent_hit(lp, None, position).ok().flatten();
        pointer.motion(
            &mut lp.state,
            focus,
            &smithay::input::pointer::MotionEvent {
                location: Point::from(position),
                serial: SERIAL_COUNTER.next_serial(),
                time: world::seat::event_time_ms(),
            },
        );
        pointer.frame(&mut lp.state);
    }
}

/// Revoke established seat focus as well as future hit tests when a window is
/// explicitly hidden. Popup focus resolves through the same root as injection.
pub fn hide_window(lp: &mut Loop, id: SurfaceId) {
    let time = now_ms(lp);
    if let Some(record) = lp.inner.comp.registry.get(id) {
        dispatcher::wayland::grab::interactive::cancel_for(&mut lp.state, record.handle(), time);
    }
    for seat in [SeatKind::Human, SeatKind::Agent] {
        let Some(handle) = seat_of(lp, seat) else {
            continue;
        };
        let keyboard_here = delivery_target(lp, seat, true)
            .is_some_and(|(target, _)| root_of(lp, SurfaceId(target)) == id)
            || handle
                .get_keyboard()
                .and_then(|k| k.grab_start_data())
                .and_then(|s| s.focus)
                .and_then(|s| record_of(lp, &s))
                .is_some_and(|target| root_of(lp, target) == id);
        let pointer_here = delivery_target(lp, seat, false)
            .is_some_and(|(target, _)| root_of(lp, SurfaceId(target)) == id)
            || handle
                .get_pointer()
                .and_then(|p| p.grab_start_data())
                .and_then(|s| s.focus)
                .and_then(|(s, _)| record_of(lp, &s))
                .is_some_and(|target| root_of(lp, target) == id);
        if keyboard_here {
            if let Some(keyboard) = handle.get_keyboard() {
                keyboard.unset_grab(&mut lp.state);
                lp.state
                    .focus_keyboard(&keyboard, None, SERIAL_COUNTER.next_serial());
            }
        }
        if pointer_here {
            if let Some(pointer) = handle.get_pointer() {
                pointer.unset_grab_without_focus_restore(
                    &mut lp.state,
                    SERIAL_COUNTER.next_serial(),
                    time,
                );
                pointer.motion(
                    &mut lp.state,
                    None,
                    &smithay::input::pointer::MotionEvent {
                        location: pointer.current_location(),
                        serial: SERIAL_COUNTER.next_serial(),
                        time,
                    },
                );
                pointer.frame(&mut lp.state);
            }
        }
        if let Some(touch) = handle.get_touch() {
            let touch_here = touch.current_focuses().iter().any(|surface| {
                record_of(lp, surface).is_some_and(|target| root_of(lp, target) == id)
            });
            if touch_here {
                touch.cancel(&mut lp.state);
                touch.unset_grab(&mut lp.state);
            }
        }
    }
    let targets: std::collections::HashSet<_> = lp
        .inner
        .comp
        .registry
        .surface_rows()
        .filter_map(|record| {
            let target = root_of(lp, record.id());
            (target == id).then(|| record.handle().clone())
        })
        .collect();
    lp.state.tablet.clear_surface_focus(
        |surface| targets.contains(&SurfaceHandle::resolve(surface)),
        SERIAL_COUNTER.next_serial(),
        time,
    );
    seat::pointer::input::tablet::revoke::flush(lp, time);
}

/// Return whether routing ran so deferred scene work survives a parked seat.
pub fn try_retarget_pointer(lp: &mut Loop) -> bool {
    seat::pointer::input::retarget_stationary(lp)
}

/// A hit the draw would show (hidden windows take no pointer).
fn visible_hit(lp: &Loop, hit: &SurfaceHit) -> bool {
    hit.window().is_none_or(|window| window.visible(lp))
}

/// `{output, x, y}`: the output's row (by key or name; `None` is the default
/// output) and the resolved point. The backend chooses strict bounds (session)
/// or clamping (headless); unknown names always refuse `unknown_output`.
fn output_row(
    lp: &Loop,
    output: Option<&str>,
    x: f64,
    y: f64,
) -> Result<(String, OutputSnapshot, f64, f64), ControlReply> {
    let (rows, _, _) = crate::project::project_outputs(lp);
    let row = match output {
        Some(requested) => rows
            .into_iter()
            .find(|(key, row)| key == requested || row.name == requested),
        None => rows.into_iter().find(|(_, row)| row.default),
    };
    let Some((key, row)) = row else {
        return Err(ControlReply::refused(
            "unknown_output",
            json!({"output": output}),
        ));
    };
    let Some((x, y)) = lp
        .inner
        .comp
        .injection
        .backend
        .output_position(x, y, row.width, row.height)
    else {
        return Err(ControlReply::refused(
            "out_of_bounds",
            json!({"output": key, "x": x, "y": y, "width": row.width, "height": row.height}),
        ));
    };
    Ok((key, row, x, y))
}

/// The seat's pointer as `(output key, output name, output-local x, y)`.
/// The human cursor is unreported while the session is paused.
fn pointer_position(lp: &Loop, seat: SeatKind) -> Option<(String, String, f64, f64)> {
    match seat {
        SeatKind::Human => {
            if matches!(lp.inner.status_session, world::state::StatusSession::Paused) {
                return None;
            }
            // The engine's cursor: physical pixels on the cursor's output.
            let key = lp.inner.cursor_output.clone();
            let space = &lp.inner.space_state().state;
            let output = space
                .outputs()
                .find(|output| key.as_ref() == Some(&world::state::output_key(output)))
                .or_else(|| space.outputs().next())?;
            let scale = output.current_scale().fractional_scale();
            let motion = lp.inner.pointer().motion;
            let name = output.name();
            Some((output_key(&name), name, motion.x / scale, motion.y / scale))
        }
        SeatKind::Agent => {
            let (x, y) = lp.inner.comp.injection.agent_pointer?;
            let (rows, _, _) = crate::project::project_outputs(lp);
            rows.into_iter().find_map(|(key, row)| {
                let local = (x - f64::from(row.x), y - f64::from(row.y));
                ((0.0..f64::from(row.width)).contains(&local.0)
                    && (0.0..f64::from(row.height)).contains(&local.1))
                .then(|| (key, row.name.clone(), local.0, local.1))
            })
        }
    }
}

/// The human cursor as `(output name, output-local x, y)` for
/// `pointer.changed`; `None` while it is off every output or the session is
/// paused.
pub fn human_pointer(lp: &Loop) -> Option<(String, f64, f64)> {
    pointer_position(lp, SeatKind::Human).map(|(_, name, x, y)| (name, x, y))
}

/// `input.seats`: each seat's advertised name, its
/// keyboard and pointer focus records, its pointer on an output (by name),
/// and its last input.
pub(crate) fn project_seats(lp: &Loop) -> BTreeMap<&'static str, SeatSnapshot> {
    use dispatcher::wayland::seat::factory::{AGENT_SEAT, PRIMARY_SEAT};
    let focus = |surface: Option<WlSurface>| {
        surface
            .and_then(|surface| record_of(lp, &surface))
            .and_then(|id| lp.inner.comp.registry.get(id))
            .map(|record| SeatFocusSnapshot {
                id: record.id().0,
                generation: record.generation(),
            })
    };
    [
        (SeatKind::Human, PRIMARY_SEAT),
        (SeatKind::Agent, AGENT_SEAT),
    ]
    .into_iter()
    .filter_map(|(kind, name)| {
        let seat = seat_of(lp, kind)?;
        Some((
            kind.name(),
            SeatSnapshot {
                colour: (kind == SeatKind::Agent)
                    .then_some(world::seat::pointer::texture::pointer_load::AGENT_COLOUR),
                label: (kind == SeatKind::Agent).then_some("Agent"),
                name,
                keyboard_focus: focus(
                    seat.get_keyboard()
                        .and_then(|keyboard| keyboard.current_focus()),
                ),
                pointer_focus: focus(
                    seat.get_pointer()
                        .and_then(|pointer| pointer.current_focus()),
                ),
                // No coordinates under a session lock.
                pointer: pointer_position(lp, kind)
                    .filter(|_| !world::comp::session_lock::active(lp))
                    .map(|(_, output, x, y)| SeatPointerSnapshot { output, x, y }),
                last_input_us: lp.inner.comp.injection.last_input_us(kind),
            },
        ))
    })
    .collect()
}

/// An exclusive-keyboard layer surface on Overlay or Top (seat
/// `keyboard::exclusive_layer`).
pub(crate) fn exclusive_layer(lp: &Loop) -> bool {
    // The latch is the one answer: Top/Overlay, unconcealed, mapped.
    world::comp::latch::active(lp)
}

fn button_state(pressed: bool) -> smithay::backend::input::ButtonState {
    if pressed {
        smithay::backend::input::ButtonState::Pressed
    } else {
        smithay::backend::input::ButtonState::Released
    }
}

fn press_states(action: PressAction) -> &'static [bool] {
    match action {
        PressAction::Press => &[true],
        PressAction::Release => &[false],
        PressAction::Both => &[true, false],
    }
}

fn now_ms(_lp: &Loop) -> u32 {
    world::seat::event_time_ms()
}

fn unknown_key(key: &KeySpec) -> ControlReply {
    let key: Value = match key {
        KeySpec::Name(name) => json!(name),
        KeySpec::Evdev(code) => json!(code),
    };
    ControlReply::refused("unknown_key", json!({ "key": key }))
}

/// Keysym and character lookups against the seat's live keymap, verified
/// against an XKB state carrying the seat's locked modifiers and layout.
struct KeymapIndex {
    by_sym: HashMap<u32, (Keycode, bool)>,
    by_char: HashMap<u32, (Keycode, bool)>,
}

fn keymap_index(lp: &mut Loop, seat: SeatKind) -> KeymapIndex {
    let empty = || KeymapIndex {
        by_sym: HashMap::new(),
        by_char: HashMap::new(),
    };
    let Some(keyboard) = seat_of(lp, seat).and_then(|handle| handle.get_keyboard()) else {
        return empty();
    };
    keyboard.with_xkb_state(&mut lp.state, |context| {
        let xkb = context
            .xkb()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        build_keymap_index(&xkb)
    })
}

fn build_keymap_index(keyboard: &smithay::input::keyboard::Xkb) -> KeymapIndex {
    // SAFETY: the references (and the scratch states' keymap ref-counts) live
    // only inside this call, under the keyboard's xkb lock.
    let (keymap, live) = unsafe { (keyboard.keymap(), keyboard.state()) };
    let locked = live.serialize_mods(xkb::STATE_MODS_LOCKED);
    let layout = live.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE);
    let shift_index = keymap.mod_get_index(xkb::MOD_NAME_SHIFT);
    let shift = if shift_index == xkb::MOD_INVALID {
        0
    } else {
        1 << shift_index
    };
    let mut index = KeymapIndex {
        by_sym: HashMap::new(),
        by_char: HashMap::new(),
    };
    let (min, max) = (keymap.min_keycode().raw(), keymap.max_keycode().raw());
    for uses_shift in [false, true] {
        if uses_shift && shift == 0 {
            continue;
        }
        let mut state = xkb::State::new(keymap);
        state.update_mask(if uses_shift { shift } else { 0 }, 0, locked, 0, 0, layout);
        for raw in min..=max {
            let keycode = Keycode::new(raw);
            let sym = state.key_get_one_sym(keycode);
            if sym == Keysym::NoSymbol {
                continue;
            }
            index
                .by_sym
                .entry(sym.raw())
                .or_insert((keycode, uses_shift));
            let character = xkb::keysym_to_utf32(sym);
            if character != 0 {
                index
                    .by_char
                    .entry(character)
                    .or_insert((keycode, uses_shift));
            }
        }
    }
    index
}

fn keysym_by_name(name: &str) -> Option<Keysym> {
    [xkb::KEYSYM_NO_FLAGS, xkb::KEYSYM_CASE_INSENSITIVE]
        .into_iter()
        .map(|flags| xkb::keysym_from_name(name, flags))
        .find(|sym| *sym != Keysym::NoSymbol)
}

/// A key as `(keycode, needs shift)`, without sending anything.
fn resolve_key(index: &KeymapIndex, key: &KeySpec) -> Option<(Keycode, bool)> {
    match key {
        KeySpec::Evdev(code) => Some((Keycode::new(code + 8), false)),
        KeySpec::Name(name) => index.by_sym.get(&keysym_by_name(name)?.raw()).copied(),
    }
}
