// SPDX-License-Identifier: MIT OR Apache-2.0
// Shared with the toolkit follower without linking eframe into the toolkit.
const COMPOSITOR_HIDDEN: &str = "eframe.compositor-hidden";

pub(super) fn key(viewport: egui::ViewportId) -> egui::Id {
    egui::Id::unique((COMPOSITOR_HIDDEN, viewport))
}
