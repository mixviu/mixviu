// SPDX-License-Identifier: MIT OR Apache-2.0
//! Winit uses the same device id for every Wayland pointer. Observe the same
//! events on the window's guest queue before egui acts on the merged input.
use super::*;
use std::collections::HashMap;
use wayland_client::WEnum;
use wayland_client::protocol::{wl_pointer, wl_seat};

#[derive(Default)]
pub(super) struct Seats {
    bindings: HashMap<u32, Seat>,
    shared: bool,
    by_surface: HashMap<u32, Activity>,
}

struct Seat {
    seat: wl_seat::WlSeat,
    personal: bool,
    pointer: Option<wl_pointer::WlPointer>,
    focus: Option<u32>,
    position: egui::Pos2,
}

impl Seat {
    fn release_pointer(&mut self) {
        self.focus = None;
        if let Some(pointer) = self.pointer.take()
            && pointer.version() >= 3
        {
            pointer.release();
        }
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        self.release_pointer();
        if self.seat.version() >= 5 {
            self.seat.release();
        }
    }
}

impl Seats {
    pub(super) fn bind(
        &mut self,
        registry: &wl_registry::WlRegistry,
        name: u32,
        version: u32,
        qh: &QueueHandle<Globals>,
    ) {
        self.shared |= !self.bindings.is_empty();
        self.bindings.insert(
            name,
            Seat {
                seat: registry.bind(name, version.min(5), qh, name),
                personal: false,
                pointer: None,
                focus: None,
                position: egui::Pos2::ZERO,
            },
        );
    }

    pub(super) fn remove(&mut self, name: u32) {
        self.bindings.remove(&name);
    }
}

#[derive(Default)]
struct Activity {
    other: bool,
    moves: usize,
    buttons: usize,
    position: egui::Pos2,
}

impl Activity {
    // Winit dispatches pointer frames before redraw. A socket read can
    // still split a frame, or either queue can get ahead. Require a match
    // for this batch, including the position egui will actually hit-test.
    fn matches(&self, input: &egui::RawInput, zoom: f32) -> bool {
        if self.other {
            return false;
        }
        let mut moves = 0;
        let mut buttons = 0;
        let mut last = None;
        for event in &input.events {
            match event {
                egui::Event::PointerMoved(pos) => {
                    moves += 1;
                    last = Some(*pos);
                }
                egui::Event::PointerButton { pos, .. } => {
                    buttons += 1;
                    last = Some(*pos);
                }
                _ => {}
            }
        }
        moves == self.moves
            && buttons == self.buttons
            && last
                .is_some_and(|pos| (pos.to_vec2() * zoom - self.position.to_vec2()).length() < 0.01)
    }
}

impl Globals {
    pub(super) fn begin_input(
        &mut self,
        queue: &mut EventQueue<Self>,
        ctx: &egui::Context,
        input: &egui::RawInput,
        root: u32,
    ) {
        // Only winit reads the socket. Never wait for a second copy.
        let ready = queue.dispatch_pending(self).is_ok() && self.done;
        let viewport = input.viewport_id;
        let surface = if viewport == egui::ViewportId::ROOT {
            Some(root)
        } else {
            let key = crate::window_id(viewport, "toolkit.wayland-surface");
            ctx.data(|d| d.get_temp::<u32>(key))
        };
        let batch = surface.and_then(|id| self.seats.by_surface.remove(&id));
        // A single-seat compositor need not use viud's seat name.
        let personal = ready
            && if self.seats.shared {
                batch.is_some_and(|b| b.matches(input, ctx.zoom_factor()))
            } else {
                self.seats.bindings.len() == 1
            };
        let key = crate::other_seat_input_id().with(viewport);
        ctx.data_mut(|d| d.insert_temp(key, !personal));
    }
}

impl Dispatch<wl_seat::WlSeat, u32> for Globals {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        id: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let Some(data) = state.seats.bindings.get_mut(id).filter(|s| &s.seat == seat) else {
            return;
        };
        match event {
            wl_seat::Event::Name { name } => data.personal = name == "seat0",
            wl_seat::Event::Capabilities {
                capabilities: WEnum::Value(caps),
            } => {
                if caps.contains(wl_seat::Capability::Pointer) {
                    data.pointer
                        .get_or_insert_with(|| seat.get_pointer(qh, *id));
                } else {
                    data.release_pointer();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, u32> for Globals {
    fn event(
        state: &mut Self,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(seat) = state
            .seats
            .bindings
            .get_mut(id)
            .filter(|s| s.pointer.as_ref() == Some(pointer))
        else {
            return;
        };
        let button = match event {
            wl_pointer::Event::Enter {
                surface,
                surface_x,
                surface_y,
                ..
            } => {
                seat.focus = Some(surface.id().protocol_id());
                seat.position = egui::pos2(surface_x as f32, surface_y as f32);
                false
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                seat.position = egui::pos2(surface_x as f32, surface_y as f32);
                false
            }
            wl_pointer::Event::Button { .. } => true,
            wl_pointer::Event::Leave { surface, .. } => {
                seat.focus = None;
                state.seats.by_surface.remove(&surface.id().protocol_id());
                return;
            }
            _ => return,
        };
        if let Some(surface) = seat.focus {
            let batch = state.seats.by_surface.entry(surface).or_default();
            batch.other |= !seat.personal;
            batch.position = seat.position;
            batch.buttons += usize::from(button);
            batch.moves += usize::from(!button);
        }
    }
}

#[test]
fn seat_choice_rejects_split_batches_and_matches_in_surface_coordinates() {
    let mut batch = Activity {
        moves: 1,
        position: egui::pos2(90.0, 60.0),
        ..Default::default()
    };
    let mut raw = egui::RawInput::default();
    let pos = egui::pos2(60.0, 40.0);
    assert!(!batch.matches(&raw, 1.5));
    raw.events.push(egui::Event::PointerMoved(pos));
    assert!(batch.matches(&raw, 1.5));
    assert!(!batch.matches(&raw, 1.0));
    raw.events.push(egui::Event::PointerButton {
        pos,
        pressed: true,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    });
    assert!(!batch.matches(&raw, 1.5));
    batch.buttons = 1;
    assert!(batch.matches(&raw, 1.5));
    batch.other = true;
    assert!(!batch.matches(&raw, 1.5));
}
