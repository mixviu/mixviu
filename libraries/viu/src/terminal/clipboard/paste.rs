// SPDX-License-Identifier: MIT OR Apache-2.0
//! Native events only. Driver events already contain the caller's text and
//! are appended after this hook, never interpreted as requests to the OS.
use super::{Clipboard, ReadError, Request};
use crate::terminal::{selection_worker::READ_TIMEOUT, view::pane_target};
use egui::{Context, Event, Id, Key, Pos2, RawInput, ViewportId};
use raw_window_handle::HasDisplayHandle;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Default)]
struct PastePass {
    deadline: Option<Instant>,
    replay: Option<(ViewportId, Id, Option<Id>, usize)>,
}

impl egui::Plugin for PastePass {
    fn debug_name(&self) -> &'static str {
        "paste"
    }

    fn on_begin_pass(&mut self, ui: &mut egui::Ui) {
        if let Some((viewport, old, _, count)) = self.replay
            && viewport == ui.ctx().viewport_id()
        {
            // A programmatic focus change already took effect. Route the
            // earlier batch to its field for this pass only.
            if ui.ctx().read_response(old).is_some() {
                ui.memory_mut(|m| m.request_focus(old));
            } else {
                // Key state has been updated. Don't type into another field.
                ui.input_mut(|i| {
                    let mut index = 0;
                    i.events.retain(|e| {
                        index += 1;
                        index > count
                            || matches!(
                                e,
                                Event::Key { pressed: false, .. } | Event::ModifiersChanged(_)
                            )
                    });
                });
                self.replay = None;
            }
        }
    }

    fn on_end_pass(&mut self, ui: &mut egui::Ui) {
        let viewport = ui.ctx().viewport_id();
        if let Some((owner, old, new, _)) = self.replay
            && owner == viewport
        {
            ui.memory_mut(|m| {
                if let Some(id) = new {
                    m.request_focus(id);
                } else {
                    m.surrender_focus(old);
                }
            });
            self.replay = None;
        }
        // The first batch after a child opens needs the previous root focus.
        ui.memory_mut(|m| {
            let focused = m.focused();
            m.data.insert_temp(focus_key(viewport), focused);
        });
        // egui keeps only the earliest wake. Preserve the same absolute
        // deadline across intervening frames without requesting a poll.
        if let Some(at) = self.deadline {
            ui.ctx().request_repaint_after_for(
                at.saturating_duration_since(Instant::now()),
                ViewportId::ROOT,
            );
        }
    }
}

pub(super) fn deadline() -> Instant {
    Instant::now() + READ_TIMEOUT + Duration::from_millis(250)
}

pub(super) struct Pending {
    pub id: u64,
    pub answer: Option<Result<Event, ReadError>>,
    viewport: ViewportId,
    deadline: Instant,
    focus: Option<Id>,
    primary: Option<Pos2>,
    cancelled: bool,
    held: Vec<Event>,
}

fn focus_key(viewport: ViewportId) -> Id {
    Id::unique(("viu.paste.focus", viewport))
}

fn state_event(event: &Event) -> bool {
    matches!(
        event,
        Event::Key { pressed: false, .. }
            | Event::PointerButton { pressed: false, .. }
            | Event::ModifiersChanged(_)
            | Event::WindowFocused(false)
    )
}

fn inactive(raw: &RawInput, viewport: ViewportId) -> bool {
    raw.viewports.get(&viewport).is_none_or(|info| {
        info.visible() == Some(false) || info.focused == Some(false) || info.close_requested()
    }) || if viewport == raw.viewport_id {
        !raw.focused || raw.events.contains(&Event::WindowFocused(false))
    } else {
        raw.events.contains(&Event::WindowFocused(true))
    }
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
    // Before begin_pass, Memory can still refer to a different child.
    pub(crate) fn install(ctx: &Context) {
        ctx.plugin_or_default::<PastePass>();
    }

    pub fn window(cc: &eframe::CreationContext<'_>) -> Self {
        let Some(window) = cc.winit_window().cloned() else {
            return Self::none();
        };
        let ctx = cc.egui_ctx.clone();
        Self::install(&ctx);
        // SAFETY: the worker retains the window (and its display) in wake.
        unsafe {
            Self::new(
                cc.display_handle().ok().map(|h| h.as_raw()),
                Arc::new(move || {
                    let _keep_alive = &window;
                    // Root drains platform answers and forwards child wakes.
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
        let deadline = deadline();
        ctx.plugin_or_default::<PastePass>().lock().deadline = Some(deadline);
        self.paste = Some(Pending {
            id,
            deadline,
            viewport,
            focus: focus(ctx, raw),
            primary,
            answer: None,
            cancelled: false,
            held: Vec::new(),
        });
    }

    fn defer(&mut self, ctx: &Context, raw: &mut RawInput, events: Vec<Event>) {
        // Blur must clear key state in this pass, after the earlier typing.
        if inactive(raw, raw.viewport_id) || events.contains(&Event::WindowFocused(false)) {
            raw.events.extend(events.into_iter().filter(state_event));
            return;
        }
        self.later.insert(raw.viewport_id, events);
        ctx.request_repaint_of(raw.viewport_id);
    }

    fn deliver(&mut self, ctx: &Context, raw: &mut RawInput, p: &mut Pending) {
        let current = focus(ctx, raw);
        let changed = p.primary.is_none() && current != p.focus;
        p.cancelled |= changed || !raw.focused;
        // While waiting, handle a click or Tab in input order below. A
        // ready result must also check this pass before injecting anything.
        if p.answer.is_some() && raw.events.iter().any(changes_target) {
            p.cancelled = true;
        }
        if !p.held.is_empty() && changed {
            let events = std::mem::take(&mut raw.events);
            self.defer(ctx, raw, events);
            if let Some(old) = p.focus {
                ctx.plugin_or_default::<PastePass>().lock().replay =
                    Some((p.viewport, old, current, p.held.len()));
            }
        } else if p.cancelled
            && !p.held.is_empty()
            && let Some(index) = raw
                .events
                .iter()
                .position(|e| changes_target(e) && !matches!(e, Event::WindowFocused(false)))
        {
            // egui applies Escape and pointer focus before a TextEdit
            // sees the batch. Finish earlier typing in its own pass.
            let events = raw.events.split_off(index);
            self.defer(ctx, raw, events);
        }
        if !p.cancelled && p.answer.is_none() {
            return;
        }
        let event = match (p.primary, p.answer.take()) {
            _ if p.cancelled => None,
            (_, Some(Ok(Event::Paste(text)))) if text.is_empty() => None,
            (Some(pos), Some(Ok(Event::Paste(text)))) => {
                Some(Event::MiddleClickPaste { pos, text })
            }
            (None, Some(Ok(event))) => Some(event),
            _ => None,
        };
        raw.events
            .splice(0..0, event.into_iter().chain(p.held.drain(..)));
    }

    fn complete(&mut self, ctx: &Context, raw: &mut RawInput) {
        self.ready.retain(|id, result| {
            let Some(info) = raw.viewports.get(id) else {
                return false;
            };
            result.cancelled |= inactive(raw, *id);
            !info.close_requested()
        });
        if let Some(mut p) = self.ready.remove(&raw.viewport_id) {
            self.deliver(ctx, raw, &mut p);
        }
        if self.paste.is_none() {
            return;
        }
        self.collect();
        let mut p = self.paste.take().unwrap();
        if p.answer.is_none() && Instant::now() >= p.deadline {
            eprintln!("viu: clipboard read timed out waiting for worker");
            p.answer = Some(Err(ReadError::TimedOut));
        }
        let done = p.answer.is_some();
        if done {
            ctx.plugin_or_default::<PastePass>().lock().deadline = None;
        }
        if raw
            .viewports
            .get(&p.viewport)
            .is_some_and(|info| !info.close_requested())
        {
            p.cancelled |= inactive(raw, p.viewport);
            if raw.viewport_id == p.viewport {
                self.deliver(ctx, raw, &mut p);
            } else if done {
                // A hidden child may never run again. Park its result
                // separately so the next window can read immediately.
                ctx.request_repaint_of(p.viewport);
                self.ready.insert(p.viewport, p);
                return;
            }
        } else {
            p.cancelled = true;
            p.held.clear();
        }
        if !done {
            self.paste = Some(p);
        }
    }

    pub fn input(&mut self, ctx: &Context, raw: &mut RawInput) {
        if self.pending.is_some() {
            self.collect();
        }
        if !self.later.is_empty() {
            self.later.retain(|id, events| {
                if inactive(raw, *id) {
                    events.retain(state_event);
                }
                !events.is_empty() && raw.viewports.contains_key(id)
            });
            if let Some(events) = self.later.remove(&raw.viewport_id) {
                raw.events.splice(0..0, events);
            }
        }
        if self.paste.is_some() || !self.ready.is_empty() {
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
        let mut events = std::mem::take(&mut raw.events).into_iter();
        while let Some(mut event) = events.next() {
            if let Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } = event
            {
                let command = modifiers.command_only() || modifiers == egui::Modifiers::CTRL;
                let ctrl_v = key == Key::V && command;
                if key == Key::Paste || ctrl_v || (key == Key::Insert && modifiers.shift_only()) {
                    let target = focus(ctx, raw);
                    if target.is_none() || ctrl_v && pane_target(ctx, raw.viewport_id, target, None)
                    {
                        // An app shortcut or a literal ^V, even during a read.
                        raw.events.push(event);
                        continue;
                    }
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
                && !pane_target(ctx, raw.viewport_id, None, Some(pos))
                && self.paste.is_none()
            {
                self.start(ctx, raw, Some(pos));
            } else if let Some(p) = &mut self.paste
                && p.viewport == raw.viewport_id
                && !p.cancelled
            {
                match event {
                    _ if changes_target(&event) => {
                        p.cancelled = true;
                        if !p.held.is_empty() {
                            raw.events.append(&mut p.held);
                            if !matches!(event, Event::WindowFocused(false)) {
                                self.defer(
                                    ctx,
                                    raw,
                                    std::iter::once(event).chain(events).collect(),
                                );
                                break;
                            }
                        }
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
