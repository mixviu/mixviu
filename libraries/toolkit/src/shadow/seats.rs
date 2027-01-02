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
}

struct Seat {
    seat: wl_seat::WlSeat,
    personal: bool,
    pointer: Option<wl_pointer::WlPointer>,
    focus: Option<u32>,
    position: egui::Pos2,
    pending: bool,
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
                pending: false,
            },
        );
    }

    pub(super) fn remove(&mut self, name: u32) {
        self.bindings.remove(&name);
    }
}

fn last_position(input: &egui::RawInput) -> Option<egui::Pos2> {
    use egui::Event::{PointerButton, PointerMoved};
    input.events.iter().rev().find_map(|event| match event {
        PointerMoved(pos) | PointerButton { pos, .. } => Some(*pos),
        _ => None,
    })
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
        // A single-seat compositor need not use viud's seat name.
        let personal = ready
            && if self.seats.shared {
                // A split frame can reach this queue first. Keep the event
                // until winit catches up, but never reuse a confirmed match.
                surface.zip(last_position(input)).is_some_and(|(id, pos)| {
                    let pos = pos.to_vec2() * ctx.zoom_factor();
                    self.seats.bindings.values_mut().any(|seat| {
                        seat.focus == Some(id)
                            && (seat.position.to_vec2() - pos).length() < 0.01
                            && std::mem::take(&mut seat.pending)
                    })
                })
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
        match event {
            wl_pointer::Event::Enter {
                surface,
                surface_x,
                surface_y,
                ..
            } => {
                seat.focus = Some(surface.id().protocol_id());
                seat.position = egui::pos2(surface_x as f32, surface_y as f32);
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                seat.position = egui::pos2(surface_x as f32, surface_y as f32);
            }
            wl_pointer::Event::Button { .. } => {}
            wl_pointer::Event::Leave { .. } => {
                seat.focus = None;
                return;
            }
            _ => return,
        }
        if state.seats.shared
            && let Some(surface) = seat.focus
        {
            // Only the last pointer on this surface can confirm a hover.
            for (name, seat) in &mut state.seats.bindings {
                if seat.focus == Some(surface) {
                    seat.pending = name == id && seat.personal;
                }
            }
        }
    }
}
