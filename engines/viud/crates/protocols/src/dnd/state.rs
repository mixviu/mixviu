// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;

#[derive(Default)]
pub struct SeatDrag {
    pub icon: Option<WlSurface>,
    /// Includes iconless drags: a grab permits the source to set the cursor
    /// even when the pointer is over another client's target.
    pub active: bool,
}

/// Protocol lifetime and artwork belong to the invoking seat.
#[derive(Default)]
pub struct DNDState {
    human: SeatDrag,
    agent: SeatDrag,
}

impl DNDState {
    pub fn for_seat(&self, seat: surfaces::SeatKind) -> &SeatDrag {
        match seat {
            surfaces::SeatKind::Human => &self.human,
            surfaces::SeatKind::Agent => &self.agent,
        }
    }

    pub fn for_seat_mut(&mut self, seat: surfaces::SeatKind) -> &mut SeatDrag {
        match seat {
            surfaces::SeatKind::Human => &mut self.human,
            surfaces::SeatKind::Agent => &mut self.agent,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use surfaces::SeatKind::{Agent, Human};

    #[test]
    fn iconless_drags_have_independent_lifetimes() {
        let mut state = DNDState::default();
        state.for_seat_mut(Human).active = true;
        state.for_seat_mut(Agent).active = true;
        *state.for_seat_mut(Agent) = SeatDrag::default();
        assert!(state.for_seat(Human).active);
        assert!(!state.for_seat(Agent).active);
        state.for_seat_mut(Agent).active = true;
        *state.for_seat_mut(Human) = SeatDrag::default();
        assert!(state.for_seat(Agent).active);
        assert!(!state.for_seat(Human).active);
    }
}
