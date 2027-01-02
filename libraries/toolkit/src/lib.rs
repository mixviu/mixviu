// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! toolkit: the shared shell for MixViu egui applications (AGENTS.md §4.1).
//!
//! - [`theme`]: the resolved design for one scheme, mode and contrast;
//! - [`theme_menu`]: the View › Theme submenu that picks it, in every app;
//! - [`style`]: that design as an egui style (colours, spacing, radii, type);
//! - [`chrome`]: title-bar and menu colours and geometry, and the whole
//!   style of the chrome schemes (`pro`, `studio`, `classic`);
//! - [`menu`]: menu bars and menus with shared pointer/keyboard navigation;
//! - `layer` (feature `layer`): egui programs on wlr-layer-shell surfaces
//!   (wallpapers, desktops, docks), one per output;
//! - [`fonts`]: the embedded Inter and JetBrains Mono faces, chosen by weight;
//! - [`icons`]: Lucide icons, stroke weight and colour from the theme;
//! - [`action`]: the command registry menus, shortcuts and Bus commands come from;
//! - [`drive`]: the UI-level Bus commands every app shares (widget tree, injected
//!   pointer and keys, menus, window commands, captures);
//! - [`strings`]: Fluent catalogues for every user-visible string;
//! - [`titlebar`]: the client-side title bar (icon, menus, title, right-hand
//!   controls, window buttons, drag and resize), for windows opened with
//!   [`titlebar::viewport`].
//!
//! The chrome components, each drawn to the chrome specification in every
//! chrome scheme (and in the hue schemes from their own style):
//!
//! - [`bars`]: options bar, status bar, tool bar, icon rail, dividers;
//! - [`button`]: icon buttons, primary and secondary push buttons, links;
//! - [`panel`]: dock panel groups (Pro tab strips, Studio cards and pills),
//!   section labels, the drop line;
//! - [`tabs`]: tab overflow and document tabs;
//! - [`field`]: numeric value fields, text and search fields;
//! - [`toggle`]: checkboxes and switches;
//! - [`combo`]: combo boxes;
//! - [`slider`]: sliders and slider rows;
//! - [`canvas`]: the canvas surround and its scrollbars;
//! - [`graph`]: small painted histories, theme hues, meters and hover readouts;
//! - [`tooltip`]: tooltip wording;
//! - [`dialog`]: modal dialogs and their button rows.
//!
//! An application calls [`install`] once on its context, keeps its behaviour
//! in a headless engine, holds its UI state in one serialisable struct and
//! dispatches every action through its [`command::Registry`].

pub mod action;
pub mod bars;
pub mod button;
pub mod canvas;
pub mod chrome;
pub mod collection;
pub mod combo;
pub mod content;
pub mod datatable;
/// Shared process-local logging and live debug controls.
pub use logging::debug;
pub mod choose;
pub mod decorations;
pub mod dialog;
pub mod drive;
mod drive_stats;
pub mod executed;
pub mod field;
pub mod file_chooser;
#[cfg(all(target_os = "linux", feature = "layer"))]
pub mod file_drag;
#[cfg(all(target_os = "linux", feature = "shadow"))]
mod shadow;
mod window_frame;
#[cfg(target_os = "linux")]
pub mod window_parent;
pub use choose::choose;
pub use window_frame::WindowFrameState;
pub mod fonts;
pub mod graph;
pub mod header_form;
pub mod icons;
pub mod keymap;
#[cfg(feature = "layer")]
pub mod layer;
pub mod macros;
pub mod markdown;
pub mod menu;
pub mod panel;
pub mod progress;
pub mod saved;
pub mod scene_motion;
pub mod scrollbar;
pub mod search;
pub mod session_look;
pub mod slider;
pub mod space;
pub mod strings;
pub mod style;
pub mod tabs;
pub mod text;
pub mod theme;
pub mod theme_menu;
pub mod titlebar;
pub mod toggle;
pub mod tooltip;
pub mod ui_scale;
pub mod window;

pub use action::{Action, Registry};
pub use button::selectable;
pub use icons::Icon;
pub use strings::Strings;
pub use theme::Theme;

/// Prepare `ctx` for a MixViu application: `theme`'s style and fonts, and the
/// image loaders the icons need.
pub fn install(ctx: &egui::Context, theme: &Theme) {
    scene_motion::install(ctx);
    egui_extras::install_image_loaders(ctx);
    style::apply(ctx, theme);
    titlebar::install(ctx);
}

// The layer host marks each pass. A plain winit window has no such mark.
fn other_seat_input_id() -> egui::Id {
    egui::Id::unique("toolkit-other-seat-input")
}

/// Widget and runtime keys shared by one viewport, never its siblings.
pub(crate) fn window_id(
    viewport: egui::ViewportId,
    name: impl std::hash::Hash + std::fmt::Debug,
) -> egui::Id {
    egui::Id::unique((viewport, name))
}

#[cfg(test)]
#[path = "../tests/support/harness.rs"]
mod test_harness;

/// Dialog contract snapshots keep their historical Studio geometry and colours.
/// These fixtures test interaction/layout, not the current default selection.
#[cfg(test)]
pub(crate) fn historical_snapshot_theme() -> Theme {
    Theme::for_context(design::DesignContext {
        scheme: design::Scheme::Studio,
        ..Default::default()
    })
}
