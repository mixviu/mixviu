// SPDX-License-Identifier: MIT OR Apache-2.0
//! Lab client scene runtime. The evaluator is created and retained on its worker.
// Checking Send + Sync through retained views now reaches wgpu's device graph.
#![recursion_limit = "256"]

/// Register this engine's existing build stamp before any startup mode reads settings.
pub fn register_build_snapshot() {
    let _ = buildinfo::build_info!();
}

/// Build and process identity shared by native applications and the shell host.
pub fn registration_provenance() -> bus::RegisterProvenance {
    native_registration::provenance()
}

pub mod annotation;
mod app_crash;
pub mod app_facilities;
pub mod app_host;
pub mod appearance;
pub mod bundle;
pub mod capture;
mod child_windows;
pub mod chooser;
pub mod chooser_host;
pub mod clipboard;
pub mod command_palette;
pub mod composition;
mod cuboids;

pub mod debug;
mod debug_recent;
pub mod design_admission;
mod design_style;
mod design_validation;
mod dialog_form;
pub mod documents;
pub mod editor;
pub mod elide;
pub mod field;
pub mod file_data;
pub mod flex;
pub mod fonts;
pub mod furniture_palette;
pub mod gold_frame;
pub mod hosting;
pub mod http;
pub mod http_stream;
pub mod icons;
pub mod image_view;
pub mod jobs;
pub mod launch;
pub mod list_cells;
mod local_ui;
pub mod macro_host;
pub mod native_bus;
mod native_events;
pub mod native_menu;
mod native_primitives;
mod native_registration;
mod native_theme;
pub mod navigation_list;
pub mod notice_queue;
pub mod picture;
pub mod press;
pub mod raster;
pub mod raster_decode;
pub mod raster_fill;
pub mod raster_fit;
#[cfg(test)]
mod registry_tests;
mod sse;
pub mod svg_image;
pub mod video;

mod drag_label;
mod drag_paths;
pub mod lengths;
pub(crate) mod model_patch;
pub mod preparation;
pub mod rich;
pub mod runtime;
pub mod scene_layout;
pub mod session;
mod shortcuts;
mod startup;
pub mod templates;
pub mod terminal;
pub mod thumbnail;
pub mod timers;
pub mod tree_table;
pub mod view;
mod widget_rects;
pub mod widgets;
pub mod window_frame;

pub mod calls;
pub mod decorations;
pub mod input;
pub use toolkit::layer;
pub mod platform;
pub mod ui_state;

pub mod editor_controls;
pub mod file_previews;
pub mod file_tiles;
pub mod header_controls;
mod media_gallery;
pub mod media_preview;
mod scene_fragment;
pub mod settings_browser;

pub mod process;

pub mod time_series;

mod backdrop;
pub mod dashboard;
pub mod data_panels;
mod drawing;
pub mod network_map;
mod numbers;
pub mod saved_state;
mod spans;

#[cfg(test)]
#[path = "../../../tests/lib/binaries.rs"]
mod test_binaries;
