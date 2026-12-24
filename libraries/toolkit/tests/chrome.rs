// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Offscreen snapshots of the chrome schemes (wgpu): the title bar with File
//! open, the keyboard four rows down on a submenu row and Right pressed into
//! its submenu, in each chrome scheme and mode; and the caption buttons'
//! hover fills. Regenerate with `UPDATE_SNAPSHOTS=1` and look at the images
//! before committing them.

#[path = "support/fixture.rs"]
mod fixture;

use design::{Mode, Scheme};
use egui::Key;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;

fn window(scheme: Scheme, mode: Mode) -> Harness<'static, fixture::Fixture> {
    let builder = test_harness::configure(Harness::builder())
        .with_size(egui::vec2(760.0, 340.0))
        .wgpu();
    fixture::harness(builder, &fixture::theme(scheme, mode))
}

fn submenu_open(scheme: Scheme, mode: Mode, name: &str) {
    let mut h = window(scheme, mode);
    h.get_by_label("File").click();
    h.run();
    for key in [
        Key::ArrowDown,
        Key::ArrowDown,
        Key::ArrowDown,
        Key::ArrowDown,
        Key::ArrowRight,
    ] {
        h.key_press(key);
        h.run();
    }
    h.snapshot(name);
}

fn caption_hover(scheme: Scheme, mode: Mode, caption: &str, name: &str) {
    let mut h = window(scheme, mode);
    let at = h.get_by_label(caption).rect().center();
    h.hover_at(at);
    h.run_steps(40);
    h.snapshot(name);
}

#[test]
fn chrome_ocean_dark() {
    submenu_open(Scheme::Ocean, Mode::Dark, "chrome_ocean_dark");
}

#[test]
fn chrome_ocean_light() {
    submenu_open(Scheme::Ocean, Mode::Light, "chrome_ocean_light");
}

#[test]
fn chrome_forest_dark() {
    submenu_open(Scheme::Forest, Mode::Dark, "chrome_forest_dark");
}

#[test]
fn chrome_forest_light() {
    submenu_open(Scheme::Forest, Mode::Light, "chrome_forest_light");
}

#[test]
fn chrome_mono() {
    submenu_open(Scheme::Mono, Mode::Light, "chrome_mono");
}

/// View › Theme open in Pro Medium Gray, Forest chosen: the check-row
/// gutter and tick.
#[test]
fn theme_submenu_ocean_light() {
    let builder = test_harness::configure(Harness::builder())
        .with_size(egui::vec2(760.0, 520.0))
        .wgpu();
    let mut h = fixture::harness(builder, &fixture::theme(Scheme::Ocean, Mode::Light));
    h.state_mut().theme = toolkit::theme_menu::Choice {
        scheme: Some(Scheme::Forest),
        ..Default::default()
    };
    h.get_by_label("View").click();
    h.run();
    for key in [Key::ArrowDown, Key::ArrowDown, Key::ArrowRight] {
        h.key_press(key);
        h.run();
    }
    h.snapshot("theme_submenu_ocean_light");
}

#[test]
fn caption_close_hover_ocean_light() {
    caption_hover(
        Scheme::Ocean,
        Mode::Light,
        "Close",
        "caption_close_hover_ocean_light",
    );
}

#[test]
fn caption_minimize_hover_forest_light() {
    caption_hover(
        Scheme::Forest,
        Mode::Light,
        "Minimize",
        "caption_minimize_hover_forest_light",
    );
}

#[path = "support/harness.rs"]
mod test_harness;
