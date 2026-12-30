// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The window's side of the clipboard and primary selection.
//!
//! egui writes the clipboard but knows no primary selection, and a
//! terminal needs both: a finished selection becomes PRIMARY, a middle
//! click pastes it. The Wayland work runs on its own worker
//! ([`super::selection_worker`]); this side only sends requests and takes answers
//! over channels, so no clipboard transfer can ever block a frame. One read
//! is outstanding at a time: another while it runs is refused at once.

mod paste;
use super::selection_worker::{Answer, ReadError, Request, WRITE_ANSWER};
use smithay_client_toolkit as sctk;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

/// A finished read: the pane it was for and its text, or why there is none.
pub type Pasted = (u64, Result<String, ReadError>);

pub struct Clipboard {
    worker: Option<sctk::reexports::calloop::channel::Sender<Request>>,
    rx: Receiver<Answer>,
    wake: Arc<dyn Fn() + Send + Sync>,
    /// The read in flight: its id and the pane it pastes into.
    pending: Option<(u64, u64, std::time::Instant)>,
    next: u64,
    paste: Option<paste::Pending>,
    // An answered child may have stopped drawing. It no longer owns the worker.
    ready: HashMap<egui::ViewportId, paste::Pending>,
    later: HashMap<egui::ViewportId, Vec<egui::Event>>,
    /// Completed platform and OSC 52 reads, including local refusals.
    completed: Vec<Pasted>,
}

impl Clipboard {
    /// A clipboard on `display`, if it is a Wayland display.
    ///
    /// # Safety
    /// `display` must outlive the returned clipboard (eframe's window
    /// display does: the app is dropped before it).
    pub unsafe fn new(
        display: Option<raw_window_handle::RawDisplayHandle>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let (tx, rx) = channel();
        let worker = match display {
            Some(raw_window_handle::RawDisplayHandle::Wayland(handle)) => {
                // SAFETY: the caller keeps the display alive.
                unsafe {
                    super::selection_worker::spawn(
                        handle.display.as_ptr(),
                        tx.clone(),
                        wake.clone(),
                    )
                }
            }
            _ => None,
        };
        Self {
            worker,
            rx,
            wake,
            pending: None,
            next: 0,
            paste: None,
            ready: HashMap::new(),
            later: HashMap::new(),
            completed: Vec::new(),
        }
    }

    /// No platform clipboard: writes go through egui, reads answer nothing.
    pub fn none() -> Self {
        // SAFETY: no display.
        unsafe { Self::new(None, Arc::new(|| {})) }
    }

    /// A clipboard whose requests go to `worker`, and the sender its
    /// answers come back on (tests).
    #[cfg(test)]
    pub fn with_worker(
        worker: sctk::reexports::calloop::channel::Sender<Request>,
    ) -> (Self, std::sync::mpsc::Sender<Answer>) {
        let (tx, rx) = channel();
        let mut clipboard = Self::none();
        clipboard.worker = Some(worker);
        clipboard.rx = rx;
        (clipboard, tx)
    }

    /// Write the clipboard (through egui when there is no Wayland worker)
    /// or the primary selection. Never blocks.
    pub fn write(&self, ctx: &egui::Context, text: String, primary: bool) {
        match &self.worker {
            Some(worker) => {
                let _ = worker.send(Request::Write { text, primary });
            }
            None if !primary => ctx.copy_text(text),
            None => {}
        }
    }

    /// Read the clipboard or the primary selection for `pane`; the text
    /// arrives through [`Clipboard::take`]. A read while one is in flight is
    /// answered [`ReadError::Busy`] at once.
    pub fn read(&mut self, pane: u64, primary: bool) {
        self.next += 1;
        let id = self.next;
        if self.pending.is_some() || self.paste.is_some() {
            self.refuse(pane, Err(ReadError::Busy));
            return;
        }
        let Some(worker) = &self.worker else {
            self.refuse(pane, Err(ReadError::Empty));
            return;
        };
        if worker
            .send(Request::Read {
                id,
                primary,
                images: false,
            })
            .is_err()
        {
            self.refuse(
                pane,
                Err(ReadError::Failed("the clipboard worker stopped".into())),
            );
            return;
        }
        self.pending = Some((id, pane, paste::deadline()));
    }

    /// Answer a read for `pane` here, without the worker.
    fn refuse(&mut self, pane: u64, result: Result<String, ReadError>) {
        self.completed.push((pane, result));
        (self.wake)();
    }

    /// The reads that have finished, oldest first.
    pub fn take(&mut self, ctx: &egui::Context) -> Vec<Pasted> {
        self.collect();
        // Host logic runs even when a hidden root skips the egui pass.
        if let Some((_, _, deadline)) = self.pending {
            ctx.request_repaint_after_for(
                deadline.saturating_duration_since(std::time::Instant::now()),
                egui::ViewportId::ROOT,
            );
        }
        std::mem::take(&mut self.completed)
    }

    fn collect(&mut self) {
        use std::sync::mpsc::TryRecvError;
        loop {
            let answer = match self.rx.try_recv() {
                Ok(answer) => answer,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    let failed = || ReadError::Failed("the clipboard worker stopped".into());
                    if let Some((_, pane, _)) = self.pending.take() {
                        self.completed.push((pane, Err(failed())));
                    }
                    if let Some(paste) = &mut self.paste {
                        paste.answer.get_or_insert_with(|| Err(failed()));
                    }
                    break;
                }
            };
            if let Some(paste) = &mut self.paste
                && paste.id == answer.id
            {
                paste.answer = Some(answer.result);
                continue;
            }
            let result = answer.result.and_then(|event| match event {
                egui::Event::Paste(text) => Ok(text),
                _ => Err(ReadError::Empty),
            });
            // A refused copy: not a read, so it ends no pending one.
            if answer.id == WRITE_ANSWER {
                self.completed.push((WRITE_ANSWER, result));
                continue;
            }
            match self.pending {
                Some((id, pane, _)) if id == answer.id => {
                    self.pending = None;
                    self.completed.push((pane, result));
                }
                // A stray answer (the worker refused a read the window
                // never counted): nothing to paste.
                _ => {}
            }
        }
        // A frame can start late even though the worker answered in time.
        if let Some((_, pane, _)) = self
            .pending
            .take_if(|(_, _, deadline)| std::time::Instant::now() >= *deadline)
        {
            eprintln!("viu: clipboard read timed out waiting for worker");
            self.completed.push((pane, Err(ReadError::TimedOut)));
        }
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        if let Some(worker) = &self.worker {
            let _ = worker.send(Request::Exit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review finding: a read in flight must never make the window wait.
    /// A second read is refused at once, and a write still goes through.
    #[test]
    fn a_read_in_flight_never_blocks_the_window() {
        let (worker, requests) = sctk::reexports::calloop::channel::channel();
        let (mut clipboard, answers) = Clipboard::with_worker(worker);
        let ctx = egui::Context::default();
        clipboard.read(7, true);
        clipboard.read(8, false);
        assert_eq!(clipboard.take(&ctx), vec![(8, Err(ReadError::Busy))]);
        clipboard.write(&ctx, "copied".into(), false);
        let sent: Vec<Request> = std::iter::from_fn(|| requests.try_recv().ok()).collect();
        assert!(matches!(
            &sent[..],
            [
                Request::Read {
                    id: 1,
                    primary: true,
                    images: false
                },
                Request::Write { primary: false, .. }
            ]
        ));
        // The worker's answer arrives later and pastes into the first pane.
        answers
            .send(Answer {
                id: 1,
                result: Ok(egui::Event::Paste("text".into())),
            })
            .unwrap();
        assert_eq!(clipboard.take(&ctx), vec![(7, Ok("text".into()))]);
        clipboard.read(9, false);
        assert!(clipboard.take(&ctx).is_empty(), "a new read may start");
    }

    /// A copy the worker refused (no keyboard focus) is reported, not
    /// dropped, and does not end the read in flight.
    #[test]
    fn a_refused_copy_is_reported_without_ending_a_read() {
        let (worker, _requests) = sctk::reexports::calloop::channel::channel();
        let (mut clipboard, answers) = Clipboard::with_worker(worker);
        let ctx = egui::Context::default();
        clipboard.read(7, false);
        answers
            .send(Answer {
                id: WRITE_ANSWER,
                result: Err(ReadError::NoFocus),
            })
            .unwrap();
        assert_eq!(
            clipboard.take(&ctx),
            vec![(WRITE_ANSWER, Err(ReadError::NoFocus))]
        );
        answers
            .send(Answer {
                id: 1,
                result: Ok(egui::Event::Paste("text".into())),
            })
            .unwrap();
        assert_eq!(clipboard.take(&ctx), vec![(7, Ok("text".into()))]);
    }
}
