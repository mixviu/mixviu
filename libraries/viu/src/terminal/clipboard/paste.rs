// SPDX-License-Identifier: MIT OR Apache-2.0
//! Native events only. Driver events already contain the caller's text and
//! are appended after this hook, never interpreted as requests to the OS.
use super::{Clipboard, ReadError, Request};
use egui::{Context, Event, Id, Key, Pos2, RawInput, ViewportId};
use raw_window_handle::HasDisplayHandle;
use std::sync::Arc;

pub(super) struct Pending {
    pub id: u64,
    pub answer: Option<Result<Event, ReadError>>,
    viewport: ViewportId,
    focus: Option<Id>,
    primary: Option<Pos2>,
    cancelled: bool,
    held: Vec<Event>,
}

fn focus_key(viewport: ViewportId) -> Id {
    Id::unique(("viu.paste.focus", viewport))
}

fn changes_target(event: &Event) -> bool {
    matches!(
        event,
        Event::WindowFocused(false)
            | Event::PointerButton { pressed: true, .. }
            | Event::Key {
                key: Key::Tab | Key::Escape,
                pressed: true,
                ..
            }
    )
}

fn focus(ctx: &Context, raw: &RawInput) -> Option<Id> {
    if raw.viewports.len() == 1 {
        ctx.memory(|m| m.focused())
    } else {
        ctx.data(|d| d.get_temp(focus_key(raw.viewport_id)))
            .flatten()
    }
}

impl Clipboard {
    pub fn window(cc: &eframe::CreationContext<'_>) -> Self {
        // Before begin_pass, Memory can still refer to a different child.
        cc.egui_ctx.on_end_pass(
            "paste focus",
            Arc::new(|ui| {
                if ui.input(|i| i.raw.viewports.len() == 1) {
                    return;
                }
                let id = focus_key(ui.ctx().viewport_id());
                ui.memory_mut(|m| {
                    let focused = m.focused();
                    m.data.insert_temp(id, focused);
                });
            }),
        );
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
        let request = Request::Read {
            id,
            primary: primary.is_some(),
            images: primary.is_none(),
        };
        if worker.send(request).is_err() {
            eprintln!("viu: clipboard worker stopped");
            return;
        }
        self.paste = Some(Pending {
            id,
            viewport,
            focus: focus(ctx, raw),
            primary,
            answer: None,
            cancelled: false,
            held: Vec::new(),
        });
    }

    // Take a ready answer before accepting another key. An outstanding read
    // never queues a second one, even if its target has been cancelled.
    fn complete(&mut self, ctx: &Context, raw: &mut RawInput) {
        self.collect();
        let Some(p) = &mut self.paste else { return };
        if !raw.viewports.contains_key(&p.viewport)
            || raw.viewport_id != p.viewport && raw.events.contains(&Event::WindowFocused(true))
            || raw.viewport_id == p.viewport
                && (!raw.focused
                    || raw.events.contains(&Event::WindowFocused(false))
                    || focus(ctx, raw) != p.focus
                    || raw.viewport().close_requested())
        {
            p.cancelled = true;
            p.held.clear();
        }
        if p.answer.is_none() {
            return;
        }
        if p.cancelled {
            self.paste = None;
            return;
        }
        if p.viewport != raw.viewport_id {
            ctx.request_repaint_of(p.viewport);
            return;
        }
        let p = self.paste.take().unwrap();
        // Pointer presses and Tab may transfer focus inside this very pass,
        // before a TextEdit processes any of the frame's text events.
        let event = match (p.primary, p.answer) {
            _ if raw.events.iter().any(changes_target) => None,
            (_, Some(Ok(Event::Paste(text)))) if text.is_empty() => None,
            (Some(pos), Some(Ok(Event::Paste(text)))) => {
                Some(Event::MiddleClickPaste { pos, text })
            }
            (None, Some(Ok(event))) => Some(event),
            _ => None,
        };
        // On failure replay just the typing. Keep its order with respect to
        // this frame's fresh keys, including IME commits and modifier changes.
        raw.events.splice(0..0, event.into_iter().chain(p.held));
    }

    pub fn input(&mut self, ctx: &Context, raw: &mut RawInput, terminal: bool) {
        if self.paste.is_some() {
            self.complete(ctx, raw);
        }
        if self.paste.is_none()
            && !raw.events.iter().any(|e| {
                matches!(
                    e,
                    Event::Key {
                        pressed: true,
                        key: Key::Copy
                            | Key::Cut
                            | Key::Paste
                            | Key::C
                            | Key::V
                            | Key::X
                            | Key::Insert,
                        ..
                    } | Event::PointerButton {
                        button: egui::PointerButton::Middle,
                        pressed: true,
                        ..
                    }
                )
            })
        {
            return;
        }
        for mut event in std::mem::take(&mut raw.events) {
            if let Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } = event
            {
                let command = modifiers.command_only() || modifiers == egui::Modifiers::CTRL;
                if key == Key::Paste
                    || (key == Key::V && command)
                    || (key == Key::Insert && modifiers.shift_only())
                {
                    self.start(ctx, raw, None);
                    continue;
                }
                if key == Key::Copy || (key == Key::C && command) {
                    event = Event::Copy;
                } else if key == Key::Cut || (key == Key::X && command) {
                    event = Event::Cut;
                }
            }
            // Term issues its own PRIMARY request for pane presses.
            if let Event::PointerButton {
                button: egui::PointerButton::Middle,
                pressed: true,
                pos,
                ..
            } = event
                && (!terminal || ctx.text_edit_focused())
            {
                self.start(ctx, raw, Some(pos));
            } else if let Some(p) = &mut self.paste
                && p.viewport == raw.viewport_id
                && !p.cancelled
            {
                match event {
                    _ if changes_target(&event) => {
                        p.cancelled = true;
                        raw.events.append(&mut p.held);
                    }
                    Event::Text(_)
                    | Event::Key { .. }
                    | Event::Ime(_)
                    | Event::ModifiersChanged(_)
                    | Event::Copy
                    | Event::Cut => {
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
