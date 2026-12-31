// SPDX-License-Identifier: MIT OR Apache-2.0
//! Synthetic samples for the native compositor input lifecycle.

use seat::inject::{InjectedDevice, Key};
use smithay::backend::input::{
    AbsolutePositionEvent, Event, InputBackend, InputEvent, KeyState, ProximityState,
    TabletToolAxisEvent, TabletToolCapabilities, TabletToolDescriptor, TabletToolEvent,
    TabletToolProximityEvent, TabletToolType, TouchDownEvent, TouchEvent, TouchFrameEvent,
    TouchMotionEvent, TouchSlot, TouchUpEvent, UnusedEvent,
};
use world::state::{CoordinateTrait, Loop};

pub fn contact(state: &mut Loop, action: u8, position: (u16, u16)) -> bool {
    if matches!(action, b'k' | b'K' | b'r') {
        let time = state.inner.start_time.elapsed().as_millis() as u32;
        for key_state in [KeyState::Pressed, KeyState::Released] {
            if (action == b'K' && key_state == KeyState::Released)
                || (action == b'r' && key_state == KeyState::Pressed)
            {
                continue;
            }
            let event = Key {
                time,
                code: smithay::input::keyboard::Keycode::new(38), // a (XKB)
                state: key_state,
            };
            scenegraph::state::lifecycle::input::<seat::inject::Injected>(
                state,
                &InputEvent::Keyboard { event },
            );
        }
        return true;
    }
    let (width, height) = state.size_ctx_all().screen_size_physical;
    let mut event = Sample {
        time: state.inner.start_time.elapsed().as_millis() as u64 * 1000,
        x: f64::from(position.0) / width,
        y: f64::from(position.1) / height,
        pressure: 0.0,
    };
    let input = match action {
        b'p' => {
            state.inner.preference.pen.below_threshold_cursor = true;
            state.inner.preference.pen.tip_threshold = 0.5;
            InputEvent::TabletToolProximity { event }
        }
        b'd' | b'u' => {
            event.pressure = if action == b'd' { 1.0 } else { 0.0 };
            InputEvent::TabletToolAxis { event }
        }
        b'h' => {
            event.pressure = 0.25;
            InputEvent::TabletToolAxis { event }
        }
        b't' => InputEvent::TouchDown { event },
        b'm' => {
            event.x += 10.0 / width;
            InputEvent::TouchMotion { event }
        }
        b'e' => InputEvent::TouchUp { event },
        _ => return false,
    };
    scenegraph::state::lifecycle::input::<Fixture>(state, &input);
    if matches!(action, b't' | b'm' | b'e') {
        scenegraph::state::lifecycle::input::<Fixture>(state, &InputEvent::TouchFrame { event });
    }
    true
}

enum Fixture {}

#[derive(Clone, Copy)]
struct Sample {
    time: u64,
    x: f64,
    y: f64,
    pressure: f64,
}

impl Event<Fixture> for Sample {
    fn time(&self) -> u64 {
        self.time
    }

    fn device(&self) -> InjectedDevice {
        InjectedDevice
    }
}

impl AbsolutePositionEvent<Fixture> for Sample {
    fn x(&self) -> f64 {
        self.x
    }

    fn y(&self) -> f64 {
        self.y
    }

    fn x_transformed(&self, width: i32) -> f64 {
        self.x * f64::from(width)
    }

    fn y_transformed(&self, height: i32) -> f64 {
        self.y * f64::from(height)
    }
}

impl TouchEvent<Fixture> for Sample {
    fn slot(&self) -> TouchSlot {
        Some(0).into()
    }
}

impl TouchDownEvent<Fixture> for Sample {}
impl TouchMotionEvent<Fixture> for Sample {}
impl TouchUpEvent<Fixture> for Sample {}
impl TouchFrameEvent<Fixture> for Sample {}

impl TabletToolProximityEvent<Fixture> for Sample {
    fn state(&self) -> ProximityState {
        ProximityState::In
    }
}

impl TabletToolAxisEvent<Fixture> for Sample {}

impl TabletToolEvent<Fixture> for Sample {
    fn tool(&self) -> TabletToolDescriptor {
        TabletToolDescriptor {
            tool_type: TabletToolType::Pen,
            hardware_serial: 1,
            hardware_id_wacom: 0,
            capabilities: TabletToolCapabilities::PRESSURE,
        }
    }

    fn pressure(&self) -> f64 {
        self.pressure
    }

    fn pressure_has_changed(&self) -> bool {
        true
    }

    fn delta_x(&self) -> f64 {
        0.0
    }
    fn delta_y(&self) -> f64 {
        0.0
    }
    fn distance(&self) -> f64 {
        0.0
    }
    fn distance_has_changed(&self) -> bool {
        false
    }
    fn slider_position(&self) -> f64 {
        0.0
    }
    fn slider_has_changed(&self) -> bool {
        false
    }
    fn tilt_x(&self) -> f64 {
        0.0
    }
    fn tilt_x_has_changed(&self) -> bool {
        false
    }
    fn tilt_y(&self) -> f64 {
        0.0
    }
    fn tilt_y_has_changed(&self) -> bool {
        false
    }
    fn rotation(&self) -> f64 {
        0.0
    }
    fn rotation_has_changed(&self) -> bool {
        false
    }
    fn wheel_delta(&self) -> f64 {
        0.0
    }
    fn wheel_delta_discrete(&self) -> i32 {
        0
    }
    fn wheel_has_changed(&self) -> bool {
        false
    }
}

impl InputBackend for Fixture {
    type Device = InjectedDevice;
    type TouchDownEvent = Sample;
    type TouchMotionEvent = Sample;
    type TouchUpEvent = Sample;
    type TouchFrameEvent = Sample;
    type TouchCancelEvent = UnusedEvent;
    type TabletToolAxisEvent = Sample;
    type TabletToolProximityEvent = Sample;
    type TabletToolTipEvent = UnusedEvent;
    type TabletToolButtonEvent = UnusedEvent;
    type KeyboardKeyEvent = UnusedEvent;
    type PointerAxisEvent = UnusedEvent;
    type PointerButtonEvent = UnusedEvent;
    type PointerMotionEvent = UnusedEvent;
    type PointerMotionAbsoluteEvent = UnusedEvent;
    type GestureSwipeBeginEvent = UnusedEvent;
    type GestureSwipeUpdateEvent = UnusedEvent;
    type GestureSwipeEndEvent = UnusedEvent;
    type GesturePinchBeginEvent = UnusedEvent;
    type GesturePinchUpdateEvent = UnusedEvent;
    type GesturePinchEndEvent = UnusedEvent;
    type GestureHoldBeginEvent = UnusedEvent;
    type GestureHoldEndEvent = UnusedEvent;
    type SwitchToggleEvent = UnusedEvent;
    type SpecialEvent = ();
}
