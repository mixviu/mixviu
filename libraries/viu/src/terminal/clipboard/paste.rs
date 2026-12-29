// SPDX-License-Identifier: MIT OR Apache-2.0
//! Native events only. Driver events already contain the caller's text and
//! are appended after this hook, never interpreted as requests to the OS.
use super::{Clipboard, ReadError, Request};
use crate::terminal::selection_worker::READ_TIMEOUT;
use egui::{Context, Event, Id, Key, Pos2, RawInput, ViewportId};
use raw_window_handle::HasDisplayHandle;
use std::{sync::Arc, time::Instant};

pub(super) struct Pending {
    pub id: u64,
    pub answer: Option<Result<Event, ReadError>>,
    viewport: ViewportId,
    focus: Option<Id>,
    primary: Option<Pos2>,
    cancelled: bool,
    held: Vec<Event>,
    deadline: Instant,
}

fn focus_key(viewport: ViewportId) -> Id {
    Id::unique(("viu.paste.focus", viewport))
}

fn focus(ctx: &Context, viewport: ViewportId) -> Option<Id> {
    ctx.memory(|m| m.data.get_temp(focus_key(viewport)).unwrap_or_else(|| m.focused()))
}

impl Clipboard {
    pub fn window(cc: &eframe::CreationContext<'_>) -> Self {
        // Before begin_pass, Memory can still refer to a different child.
        cc.egui_ctx.on_end_pass("paste focus", Arc::new(|ui| {
            let id = focus_key(ui.ctx().viewport_id());
            ui.memory_mut(|m| {
                let focused = m.focused();
                m.data.insert_temp(id, focused);
            });
        }));
        let ctx = cc.egui_ctx.clone();
        let window = cc.winit_window().cloned();
        // SAFETY: the worker retains the window (and its display) in wake.
        unsafe {
            Self::new(
                cc.display_handle().ok().map(|h| h.as_raw()),
                Arc::new(move || {
                    let _keep_alive = &window;
                    ctx.request_repaint_of(ViewportId::ROOT);
                }),
            )
        }
    }

    fn start(&mut self, ctx: &Context, raw: &RawInput, primary: Option<Pos2>) {
        if self.pending.is_some() || self.paste.is_some() || !raw.focused {
            return;
        }
        let Some(worker) = &self.worker else { return };
        self.next += 1;
        let id = self.next;
        let viewport = raw.viewport_id;
        let request = Request::Read { id, primary: primary.is_some(), images: primary.is_none() };
        if worker.send(request).is_err() {
            eprintln!("viu: clipboard worker stopped");
            return;
        }
        self.paste = Some(Pending {
            id, viewport, focus: focus(ctx, viewport), primary,
            answer: None, cancelled: false, held: Vec::new(),
            deadline: Instant::now() + READ_TIMEOUT,
        });
        ctx.request_repaint_after_for(READ_TIMEOUT, viewport);
    }

    // Take a ready answer before accepting another key. An outstanding read
    // never queues a second one, even if its target has been cancelled.
    fn complete(&mut self, ctx: &Context, raw: &mut RawInput) {
        self.collect();
        let Some(p) = &mut self.paste else { return };
        if !raw.viewports.contains_key(&p.viewport) || raw.viewport_id == p.viewport &&
            (!raw.focused || raw.events.contains(&Event::WindowFocused(false)) ||
             focus(ctx, p.viewport) != p.focus || raw.viewport().close_requested()) {
            p.cancelled = true;
            p.held.clear();
        }
        if p.answer.is_none() {
            if Instant::now() < p.deadline { return; }
            eprintln!("viu: clipboard read timed out");
            p.answer = Some(Err(ReadError::TimedOut));
        }
        if p.cancelled {
            self.paste = None;
            return;
        }
        if p.viewport != raw.viewport_id {
            ctx.request_repaint_of(p.viewport);
            return;
        }
        let mut p = self.paste.take().unwrap();
        let event = match (p.primary, p.answer) {
            (_, Some(Ok(Event::Paste(text)))) if text.is_empty() => None,
            (Some(pos), Some(Ok(Event::Paste(text)))) => Some(Event::MiddleClickPaste { pos, text }),
            (None, Some(Ok(event))) => Some(event),
            _ => None,
        };
        // On failure replay just the typing. Keep its order with respect to
        // this frame's fresh keys, including IME commits and modifier changes.
        raw.events.splice(0..0, event.into_iter().chain(p.held.drain(..)));
    }

    pub fn input(&mut self, ctx: &Context, raw: &mut RawInput, terminal: bool) {
        if self.paste.is_some() {
            self.complete(ctx, raw);
        }
        if raw.events.is_empty() { return; }
        let mut events = std::mem::take(&mut raw.events);
        for mut event in events.drain(..) {
            if let Event::Key { key, pressed: true, modifiers, .. } = event {
                match key {
                    Key::V if modifiers.command_only() => {
                        self.start(ctx, raw, None);
                        continue;
                    }
                    Key::Insert if modifiers.shift_only() => {
                        self.start(ctx, raw, None);
                        continue;
                    }
                    Key::Paste => {
                        self.start(ctx, raw, None);
                        continue;
                    }
                    Key::C if modifiers.command_only() => event = Event::Copy,
                    Key::X if modifiers.command_only() => event = Event::Cut,
                    Key::Copy => event = Event::Copy,
                    Key::Cut => event = Event::Cut,
                    _ => {}
                }
            }
            if let Event::PointerButton { button: egui::PointerButton::Middle, pressed: true, pos, .. } = event
                && !terminal {
                self.start(ctx, raw, Some(pos));
            } else if let Some(p) = &mut self.paste && p.viewport == raw.viewport_id && !p.cancelled {
                match event {
                    Event::WindowFocused(false) | Event::PointerButton { pressed: true, .. } |
                    Event::Key { key: Key::Tab | Key::Escape, pressed: true, .. } => {
                        p.cancelled = true;
                        raw.events.append(&mut p.held);
                    }
                    Event::Text(_) | Event::Key { .. } | Event::Ime(_) | Event::ModifiersChanged(_) |
                    Event::Copy | Event::Cut => {
                        p.held.push(event);
                        continue;
                    }
                    _ => {}
                }
            }
            raw.events.push(event);
        }
    }
}
