// SPDX-License-Identifier: MIT OR Apache-2.0
use serde_json::json;
use toolkit::file_drag::Source;

impl super::Host {
    /// Only windows with file rows or a registered drop handler need a device.
    pub(super) fn bind_file_drag(&mut self, ctx: &egui::Context) {
        let id = ctx.viewport_id();
        self.connect_file_drag(ctx, || {
            let context = ctx.clone();
            Source::for_viewport(
                ctx,
                id,
                std::sync::Arc::new(move || context.request_repaint_of(id)),
            )
        });
    }

    pub(super) fn connect_file_drag(
        &mut self,
        ctx: &egui::Context,
        connect: impl FnOnce() -> Option<Source>,
    ) {
        let generation = self.runtime.file_receiver();
        if self.file_drag.as_ref().is_none_or(|s| !s.live())
            && (generation != 0 || crate::tree_table::offers_files(ctx))
        {
            self.file_drag = connect();
        }
        if let Some(source) = &self.file_drag {
            source.set_receiver(generation);
        }
    }

    pub(super) fn files_dropped(&mut self, paths: Vec<String>) {
        self.dispatch(
            "viu.files.dropped".into(),
            json!({"paths":paths}),
            Default::default(),
            None,
        );
    }

    pub(super) fn file_drag_events(&mut self) {
        let generation = self.runtime.file_receiver();
        while self.runtime.has_capacity()
            && let Some(paths) = self
                .file_drag
                .as_ref()
                .and_then(|s| s.dropped_files(generation))
        {
            self.files_dropped(paths);
        }
        // A runtime completion wakes the host when the mailbox drains.
        while self.runtime.has_capacity()
            && let Some(event) = self.file_drag.as_ref().and_then(|s| s.outcomes().next())
        {
            if event.generation != self.runtime.generation() {
                continue;
            }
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
