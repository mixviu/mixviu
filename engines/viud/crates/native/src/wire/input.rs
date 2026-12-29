// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Input wiring: the libinput source -> compositor lifecycle + redraw
//! scheduling. (Ex wire.rs `start()` libinput closure.)

mod hotplug;
pub(super) use hotplug::resumed;
pub mod map;

mod inventory;
pub use inventory::snapshot as device_snapshot;

#[cfg(feature = "test-support")]
pub mod fixture;

use crate::context::render::NativeRenderContext;
use dispatcher::state::Dispatch;
use dispatcher::wire::tablet as tbl;
use kms::input::loop_::libinput::LibinputSource;
use seat::pointer::restore::TouchCursor;
use smithay::backend::input::{Event, InputEvent};
use smithay::input::tablet::TabletDescriptor;
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::input::event::tablet_pad::{
    ButtonState as PadButtonState, RingAxisSource, StripAxisSource, TabletPadEvent,
};
use smithay::reexports::input::{Device, DeviceCapability};
use std::cell::RefCell;
use std::rc::Rc;
use world::state::Loop;
use world::state::StatusSession;

/// Send test motion through the same lifecycle as a native device.
#[cfg(feature = "test-support")]
pub fn fixture_pointer_motion(state: &mut Loop, dx: i32, dy: i32) {
    let event = seat::inject::Rel {
        time: state.inner.start_time.elapsed().as_millis() as u32,
        dx: f64::from(dx),
        dy: f64::from(dy),
    };
    scenegraph::state::lifecycle::input::<seat::inject::Injected>(
        state,
        &InputEvent::PointerMotion { event },
    );
}

// Lifecycle events still own bookkeeping while the session drops human input.
fn drop_paused_event(paused: bool, lifecycle: bool) -> bool {
    paused && !lifecycle
}

fn remember_device<T: PartialEq>(devices: &mut Vec<T>, device: T) {
    if !devices.contains(&device) {
        devices.push(device);
    }
}

fn forget_device<T: PartialEq>(devices: &mut Vec<T>, device: &T) {
    devices.retain(|d| d != device);
}

/// Drive the external `zwp_tablet_pad_v2` senders from a libinput pad event
/// (delivered via smithay's `SpecialEvent`; see the local smithay patch). Pads are
/// keyed by device sysname, matching `add_pad`.
fn handle_pad(state: &mut Loop, event: &TabletPadEvent) {
    // Local scope so the input-crate `EventTrait::device`/`TabletPadEventTrait::time`
    // don't collide with smithay's `Event::device` used by the touch code above.
    use smithay::reexports::input::event::{EventTrait, tablet_pad::TabletPadEventTrait};
    // Special pad events bypass the generic lifecycle input funnel. Account for
    // human activity and swallow waking edges before mode changes or bindings.
    use world::comp::blank::{self, Edge};
    let edge = match event {
        TabletPadEvent::Button(e) => pad_button_edge(
            e.button_number(),
            e.button_state() == PadButtonState::Pressed,
        ),
        TabletPadEvent::Ring(_) | TabletPadEvent::Strip(_) | TabletPadEvent::Dial(_) => Edge::Other,
        _ => return,
    };
    let _input = pad_input_scope(&mut state.inner.comp, edge);
    world::comp::injection::note_human_activity(state);
    if blank::consume(state, edge) {
        return;
    }
    let key = event.device().sysname().to_string();
    match event {
        TabletPadEvent::Button(e) => {
            pad_mode(state, &key, e);
            let pressed = e.button_state() == PadButtonState::Pressed;
            // Pen click-to-bind: capture this pad button for the settings tab instead
            // of acting on it.
            if pressed && capture_pad(state, &key, e.button_number()) {
                return;
            }
            // Resolve the user's per-button binding (forwards natively when unbound).
            seat::pointer::input::tablet::pad::button(
                state,
                &key,
                e.button_number(),
                pressed,
                e.time(),
            );
        }
        TabletPadEvent::Ring(e) => {
            pad_mode(state, &key, e);
            let finger = e.source() == RingAxisSource::Finger;
            state
                .state
                .tablet
                .pad_ring(&key, e.number(), e.position(), finger, e.time());
        }
        TabletPadEvent::Strip(e) => {
            pad_mode(state, &key, e);
            let finger = e.source() == StripAxisSource::Finger;
            state
                .state
                .tablet
                .pad_strip(&key, e.number(), e.position(), finger, e.time());
        }
        TabletPadEvent::Dial(e) => {
            pad_mode(state, &key, e);
            // libinput reports high-res v120 delta (120 units per detent).
            let v120 = e.dial_v120() as i32;
            match state.inner.preference.pen.dial.clone() {
                // Remap: inject a modifier + wheel scroll (e.g. Alt+Wheel for brush
                // size) into the focused client — for apps without tablet-v2.
                model::environment::preference::base::PenAction::Wheel { mods } => {
                    seat::pointer::input::tablet::inject::wheel(state, &mods, v120, e.time());
                }
                // Default: zoom the world while the Hand tool is on or a pan is in
                // progress; otherwise forward the native dial event to the client.
                _ => {
                    if dial_zoom_active(state) {
                        dial_zoom(state, v120);
                    } else {
                        state
                            .state
                            .tablet
                            .pad_dial(&key, e.number(), v120, e.time());
                    }
                }
            }
        }
        _ => {}
    }
}

fn pad_input_scope(
    comp: &mut world::comp::CompState,
    edge: world::comp::blank::Edge,
) -> world::comp::panels::input::Scope {
    use world::comp::blank::{Edge, Hold};
    use world::comp::panels::input::{Kind, Scope};
    Scope::with_deliberation(
        comp,
        Kind::Revoke,
        matches!(
            edge,
            Edge::Press(Hold::PadButton(_)) | Edge::Release(Hold::PadButton(_))
        ),
    )
}

fn pad_button_edge(button: u32, pressed: bool) -> world::comp::blank::Edge {
    use world::comp::blank::{Edge, Hold};
    if pressed {
        Edge::Press(Hold::PadButton(button))
    } else {
        Edge::Release(Hold::PadButton(button))
    }
}

/// Should the dial zoom now? Reuses the pen input layer's check — true in the Hand
/// tool (canvas grab OR touch pane) AND while any canvas pan is in progress.
fn dial_zoom_active(state: &Loop) -> bool {
    seat::pointer::input::tablet::dial_zoom_active(state)
}

/// If the settings Pen tab is armed to capture a pad button, record this one and
/// disarm (drained to the UI by the reconciler). Returns `true` when captured.
fn capture_pad(state: &mut Loop, device: &str, button: u32) -> bool {
    use world::driver::settings::base::{PenCapture, SETTINGS, SETTINGS_MUT};
    if state.inner.kernel.get(&SETTINGS).pen_capture != PenCapture::Pad {
        return false;
    }
    let st = state.inner.kernel.get_mut(&SETTINGS_MUT);
    st.pen_capture = PenCapture::None;
    st.pen_captured_pad = Some((device.to_string(), button));
    true
}

/// Zoom the canvas from a dial detent by synthesizing a cursor-anchored mouse-wheel
/// scroll on the world input bus (one detent ≈ one wheel step). The camera system
/// only zooms a non-finger axis while it owns the gesture — which is exactly the
/// Hand grab — so this is gated on `hand_active` by the caller.
fn dial_zoom(state: &mut Loop, v120: i32) {
    use slots::input::event::base::InputEvent;
    let Some(pointer) = state.state.seat.seat.get_pointer() else {
        return;
    };
    let loc = pointer.current_location();
    let ev = InputEvent::PointerAxis {
        horizontal: 0.0,
        vertical: v120 as f64 / 120.0,
        x: loc.x,
        y: loc.y,
        finger: false,
        momentum: false,
        from_touch: false,
    };
    let _ = seat::input::drive::route(state, ev);
}

/// Announce a pad event's mode-group mode to the focused client (deduped in the
/// sender). Sent before the button/ring/strip/dial event so a mode-toggle button's
/// switch reaches the client ahead of the button that caused it.
fn pad_mode<E>(state: &mut Loop, key: &str, e: &E)
where
    E: smithay::reexports::input::event::tablet_pad::TabletPadEventTrait,
{
    let group = e.mode_group().index() as usize;
    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
    state
        .state
        .tablet
        .pad_mode_switch(key, group, e.mode(), serial, e.time());
}

pub fn register(
    event_loop: &LoopHandle<'static, Loop>,
    libinput_source: LibinputSource,
    ctx_rc: Rc<RefCell<NativeRenderContext>>,
) {
    hotplug::register(
        event_loop,
        ctx_rc.borrow().libinput_context.clone(),
        ctx_rc.borrow().libinput_dispatch.clone(),
    );
    event_loop
        .insert_source(libinput_source, move |event, _, state| {
            let _input = world::comp::panels::input::Scope::device(&mut state.inner.comp, &event);
            inventory::observe(&event);
            let lifecycle = matches!(
                &event,
                InputEvent::DeviceAdded { .. } | InputEvent::DeviceRemoved { .. }
            );
            if drop_paused_event(
                matches!(state.inner.status_session, StatusSession::Paused),
                lifecycle,
            ) {
                return;
            }
            let cursor_before = (
                state.inner.pointer().motion,
                state.inner.cursor_output.clone(),
                state.inner.saved_cursor.is_some(),
                state.state.seat.force_cursor,
            );
            // Per-device libinput settings (tap-to-click); track keyboards (LED
            // mirroring) and touch devices (settings claim list).
            match &event {
                InputEvent::DeviceAdded { device } => {
                    let mut device = device.clone();
                    kms::input::libinput::config::on_device_added(&mut device, &Default::default());
                    // A graphics tablet exposes tool and/or pad capabilities on
                    // (usually distinct) evdev nodes; advertise each to clients.
                    // Done first — the keyboard/touch branches below MOVE `device`.
                    if device.has_capability(DeviceCapability::TabletTool)
                        || device.has_capability(DeviceCapability::TabletPad)
                    {
                        let dh = state.inner.loader.display_handle.clone();
                        if device.has_capability(DeviceCapability::TabletTool) {
                            state
                                .state
                                .tablet
                                .add_tablet::<Dispatch>(&dh, &TabletDescriptor::from(&device));
                        }
                        if device.has_capability(DeviceCapability::TabletPad) {
                            let key = device.sysname().to_string();
                            state.state.tablet.add_pad::<Dispatch>(
                                &dh,
                                key,
                                tbl::pad_desc_from_device(&device),
                            );
                        }
                    }
                    if device.has_capability(DeviceCapability::Keyboard) {
                        if let Some(keyboard) = state.state.seat.seat.get_keyboard() {
                            device.led_update(keyboard.led_state().into());
                        }
                        remember_device(&mut state.state.seat.keyboards, device.clone());
                    }
                    // NOT `else if`: a single evdev node can advertise both Keyboard and
                    // Touch (some touch panels expose keyboard-ish keys for their bezel
                    // buttons), and chaining would drop such a device from the touch
                    // claim list — it would then never appear in the settings UI and
                    // could not be mapped to an output.
                    if device.has_capability(DeviceCapability::Touch) {
                        remember_device(&mut state.state.seat.touch_devices, device);
                        crate::wire::input::map::write_touch_snapshot(state);
                    }
                }
                InputEvent::DeviceRemoved { device } => {
                    forget_device(&mut state.state.seat.keyboards, device);
                    forget_device(&mut state.state.seat.touch_devices, device);
                    if device.has_capability(DeviceCapability::TabletTool) {
                        state
                            .state
                            .tablet
                            .remove_tablet(&TabletDescriptor::from(device));
                        if !state.state.tablet.has_tablets() {
                            state.state.tablet.clear_tools();
                        }
                        seat::pointer::input::tablet::revoke::flush(state, 0);
                    }
                    if device.has_capability(DeviceCapability::TabletPad) {
                        state.state.tablet.remove_pad(device.sysname());
                    }
                    crate::wire::input::map::write_touch_snapshot(state);
                }
                InputEvent::Special(pad_event) => {
                    // zwp_tablet_pad_v2 events arrive via the SpecialEvent channel.
                    handle_pad(state, pad_event);
                    return;
                }
                _ => {}
            }
            if lifecycle {
                return;
            }
            // A touch must land on the touch device's OWN display: resolve its
            // output via libinput `output_name`, pin the cursor there, else discard.
            let touch_device: Option<Device> = match &event {
                InputEvent::TouchDown { event } => Some(event.device()),
                InputEvent::TouchMotion { event } => Some(event.device()),
                InputEvent::TouchUp { event } => Some(event.device()),
                InputEvent::TouchCancel { event } => Some(event.device()),
                InputEvent::TouchFrame { event } => Some(event.device()),
                _ => None,
            };
            if let Some(device) = touch_device {
                let Some(key) = crate::wire::input::map::touch_output(state, &device) else {
                    // Mapping can reject delivery, but a real touch still
                    // wakes the panel and resets human idle time.
                    world::comp::injection::note_human_activity(state);
                    let _ = world::comp::blank::device_input(state, &event);
                    return;
                };
                // Entering touch mode: hide + snapshot the shared cursor, then hand
                // the single active output to the touched panel.
                state.touch_enter();
                state.inner.cursor_output = Some(key.clone());
                state.inner.output_views_mut().set_current(&key);
            }
            // A real pointer/mouse event ends touch mode: restore the cursor where
            // it was (position + monitor) before this event is routed.
            state.touch_restore_if_pointer(&event);
            // When DARK (no output), only keyboard events run the full pipeline so
            // the always-on fixed shortcuts (VT switch, volume, media) still work;
            // pointer/touch/gesture processing is dropped (no display to interact with).
            let dark = *state.inner.kernel.get(&drivers::lid::base::DISPLAY_OFF)
                || ctx_rc.borrow().pipe().drm_output.is_none();
            if !dark || matches!(event, InputEvent::Keyboard { .. }) {
                scenegraph::state::lifecycle::input(state, &event);
            }
            // Display request queues (lid apply, settings mode change, activate/
            // deactivate reconcile) and the lock engage are NOT drained here —
            // draining them on the libinput source made them depend on input
            // arriving. They run input-independently via the control-plane ping
            // (`wire.entry`, woken by `ping_control()`, which drains apply / mode /
            // reconcile / lock-engage on its own loop iteration).
            // Routing an input event does not itself change pixels. Window,
            // camera and UI mutations have their own redraw producers. KMS
            // additionally owns the cursor, including its touch hide/restore.
            let cursor_after = (
                state.inner.pointer().motion,
                state.inner.cursor_output.clone(),
                state.inner.saved_cursor.is_some(),
                state.state.seat.force_cursor,
            );
            if !dark && cursor_before != cursor_after {
                state
                    .state
                    .schedule_redraw(protocols::redraw::schedule::RedrawReason::Cursor);
            }
        })
        .unwrap();
}

/// Input ownership is about to be lost. Send releases before closing devices,
/// while grabs and focused clients can still consume them.
pub(super) fn release_held(state: &mut world::state::Loop) {
    seat::keyboard::input::keyboard::release_held_keys(state);
    // The releases of the keys that bindings and a window menu took go to the
    // other VT, or are lost with the devices. After the call above, which still
    // has to know that no client saw those keys.
    state.inner.comp.bindings.reset_holds();
    // A Super/Alt drag ends. The presses the shortcuts took keep their
    // counts: no client saw them, so Smithay holds none of them and the loop
    // below synthesizes no release for them, and a real release after the
    // switch back is still consumed. One that went to the other VT leaves a
    // count that the device's next press of that button clears.
    dispatcher::wayland::grab::interactive::cancel_shortcut(
        &mut state.state,
        world::seat::event_time_ms(),
    );
    seat::pointer::input::tablet::revoke::flush(state, 0);
    if let Some(pointer) = state.state.seat.seat.get_pointer() {
        for button in pointer.current_pressed() {
            world::seat::send_button(
                &pointer,
                &mut state.state,
                &smithay::input::pointer::ButtonEvent {
                    serial: smithay::utils::SERIAL_COUNTER.next_serial(),
                    time: world::seat::event_time_ms(),
                    button,
                    state: smithay::backend::input::ButtonState::Released,
                },
            );
        }
        pointer.frame(&mut state.state);
    }
    seat::modifier::clear::clear_held_modifiers(state);
}

#[cfg(test)]
mod button_tests;

#[cfg(test)]
mod pad_blank_tests {
    use super::pad_button_edge;
    use world::comp::blank::{BlankPolicy, Edge};

    #[test]
    fn pad_buttons_invalidate_corner_clicks_through_the_special_event_route() {
        use smithay::utils::SERIAL_COUNTER;
        use world::comp::panels::{
            CornerFocusClick,
            input::{Kind, Scope},
        };
        let mut comp = world::comp::CompState::default();
        let current = |comp: &world::comp::CompState, click: &CornerFocusClick| {
            comp.panels.corner_is_current(
                click,
                world::comp::injection::SeatKind::Human,
                None,
                None,
            )
        };
        for pressed in [true, false] {
            let click = CornerFocusClick {
                serial: SERIAL_COUNTER.next_serial(),
                reporter: "shell".into(),
                reporter_connection: None,
                generation: None,
                surface: "panel".into(),
                owner: None,
                layer: None,
                claimed: false,
            };
            let _device = Scope::device(
                &mut comp,
                &super::InputEvent::<seat::inject::Injected>::Special(()),
            );
            {
                let _ring = super::pad_input_scope(&mut comp, Edge::Other);
                assert!(current(&comp, &click));
            }
            let _button = super::pad_input_scope(&mut comp, pad_button_edge(3, pressed));
            assert_eq!(world::comp::panels::input::kind(), Some(Kind::Revoke));
            assert!(!current(&comp, &click));
        }
    }

    #[test]
    fn paused_removals_then_resumed_additions_keep_each_device_once() {
        let mut keyboards = vec![1, 2];
        let mut touch = vec![2];
        for device in [1, 2] {
            assert!(!super::drop_paused_event(true, true));
            super::forget_device(&mut keyboards, &device);
            super::forget_device(&mut touch, &device);
        }
        assert!(keyboards.is_empty() && touch.is_empty());
        assert!(super::drop_paused_event(true, false));
        for _ in 0..2 {
            for device in [1, 2] {
                assert!(!super::drop_paused_event(false, true));
                super::remember_device(&mut keyboards, device);
                if device == 2 {
                    super::remember_device(&mut touch, device);
                }
            }
        }
        assert_eq!(keyboards, [1, 2]);
        assert_eq!(touch, [2]);
    }

    #[test]
    fn waking_pad_button_and_its_release_do_not_pass_to_bindings() {
        let mut policy = BlankPolicy::default();
        policy.blanked = true;
        assert!(policy.consume_edge(pad_button_edge(3, true)));
        policy.blanked = false;
        assert!(policy.consume_edge(pad_button_edge(3, false)));
        assert!(!policy.consume_edge(pad_button_edge(3, true)));
    }

    #[test]
    fn waking_pad_ring_strip_or_dial_does_not_reach_its_action() {
        let mut policy = BlankPolicy::default();
        policy.blanked = true;
        assert!(policy.consume_edge(Edge::Other));
        policy.blanked = false;
        assert!(!policy.consume_edge(Edge::Other));
    }
}
