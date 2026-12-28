// SPDX-License-Identifier: MIT OR Apache-2.0
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use serde_json::json;
use toolkit::file_drag::Source;

impl super::Host {
    /// Bind before the first press, only in windows with an opted-in row.
    pub(super) fn bind_file_drag(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        if let (Ok(display), Ok(window)) = (frame.display_handle(), frame.window_handle()) {
            // SAFETY: the host joins the worker before eframe drops its root window.
            unsafe {self.connect_file_drag(ctx,display.as_raw(),window.as_raw(),super::owner_wake(ctx.clone()))}
        }
    }

    pub(super) unsafe fn connect_file_drag(&mut self,ctx:&egui::Context,display:raw_window_handle::RawDisplayHandle,window:raw_window_handle::RawWindowHandle,wake:std::sync::Arc<dyn Fn()+Send+Sync>){
        if self.file_drag.is_none() && crate::tree_table::offers_files(ctx) {
            self.file_drag=unsafe{Source::new(display,window,wake)};
        }
    }

    pub(super) fn file_drag_events(&mut self) {
        // A runtime completion wakes the host when the mailbox drains.
        while self.runtime.has_capacity()
            && let Some(event) = self.file_drag.as_ref().and_then(|s| s.outcomes().next())
        {
            let result = if event.dropped {
                "dropped"
            } else {
                "cancelled"
            };
            self.dispatch(
                "viu.files.drag_ended".into(),
                json!({"result":result,"paths":event.paths}),
                Default::default(),
                None,
            );
        }
    }
}
