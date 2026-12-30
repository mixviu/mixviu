// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Renderer-free real Wayland client, exercising the production geometry transaction.
use testkit::Harness;
use world::camera::transform::translate::slot;
use world::window::interface::draw::fullscreen::{fullscreen_set_in_space, pending};
use world::window::interface::record::window::LoopWindow;

#[test]
fn unavailable_output_never_sets_fullscreen_or_replaces_the_restore_rectangle() {
    let mut h = Harness::new();
    let (_, _, _) = h.mapped_toplevel(640, 480);
    let window = h.wire.inner.space.state.elements().next().unwrap().clone();
    let original = h.wire.inner.space.state.element_location(&window).unwrap();
    let size = window.geometry().size;
    let original_size = Some(size);
    slot::set_expected_size(&window, size);
    let host = &mut h.wire.inner;
    // None is exactly the target result when the owning Space has no output
    // geometry. The former floating fallback makes these assertions fail.
    for _ in 0..2 {
        assert!(!fullscreen_set_in_space(
            &mut host.comp,
            &mut host.space.state,
            &window,
            true,
            None,
            false
        ));
        assert!(!window.is_fullscreen());
        assert!(!protocols::window::ident::states(&window).fullscreen);
        assert!(pending(&window));
        assert_eq!(host.space.state.element_location(&window), Some(original));
        assert_eq!(slot::expected_size(&window), original_size);
    }
    assert!(fullscreen_set_in_space(
        &mut host.comp,
        &mut host.space.state,
        &window,
        true,
        Some(((0, 0).into(), (1536, 864).into())),
        false
    ));
    assert!(!pending(&window));
    assert!(window.is_fullscreen());
    assert!(protocols::window::ident::states(&window).fullscreen);
    assert_eq!(
        host.space.state.element_location(&window),
        Some((0, 0).into())
    );
    assert_eq!(slot::expected_size(&window), Some((1536, 864).into()));
    assert!(!fullscreen_set_in_space(
        &mut host.comp,
        &mut host.space.state,
        &window,
        true,
        Some(((0, 0).into(), (1536, 864).into())),
        false
    ));
    assert!(fullscreen_set_in_space(
        &mut host.comp,
        &mut host.space.state,
        &window,
        false,
        None,
        false
    ));
    assert_eq!(host.space.state.element_location(&window), Some(original));
    assert_eq!(slot::expected_size(&window), original_size);
}

#[test]
fn pending_unmap_is_cancelled_before_output_returns_and_does_not_survive_remap() {
    let mut h = Harness::new();
    let (surface, _, top) = h.mapped_toplevel(640, 480);
    let output = h.wire.inner.output.clone();
    h.wire.inner.space.state.unmap_output(&output);
    top.set_fullscreen(None);
    h.roundtrip();
    h.service_lifecycle();
    let window = h.wire.inner.space.state.elements().next().unwrap().clone();
    assert!(pending(&window));
    world::comp::fullscreen::service(&mut h.wire.inner);
    assert!(pending(&window));
    assert!(!window.is_fullscreen());
    h.client.attach_null(&surface);
    h.roundtrip();
    assert!(
        !pending(&window),
        "the real null-buffer commit clears pending immediately"
    );
    h.wire.inner.space.state.map_output(&output, (0, 0));
    world::comp::fullscreen::service(&mut h.wire.inner);
    assert!(!window.is_fullscreen());
    // Remapping xdg requires a new empty commit / configure handshake.
    h.client.commit(&surface);
    h.roundtrip();
    h.client.attach(&surface, 640, 480);
    h.roundtrip();
    h.tick_frame();
    world::comp::fullscreen::service(&mut h.wire.inner);
    assert!(!pending(&window));
    assert!(!window.is_fullscreen());
}

#[test]
fn service_retries_the_pending_set_only_and_unset_cancels_it() {
    for unset in [false, true] {
        let mut h = Harness::new();
        let (_, _, top) = h.mapped_toplevel(640, 480);
        let output = h.wire.inner.output.clone();
        h.wire.inner.space.state.unmap_output(&output);
        top.set_fullscreen(None);
        h.roundtrip();
        h.service_lifecycle();
        let window = h.wire.inner.space.state.elements().next().unwrap().clone();
        assert!(pending(&window));
        if unset {
            top.unset_fullscreen();
            h.roundtrip();
            h.service_lifecycle();
            assert!(!pending(&window));
        }
        h.wire.inner.space.state.map_output(&output, (0, 0));
        world::comp::fullscreen::service(&mut h.wire.inner);
        assert!(!pending(&window));
        assert_eq!(window.is_fullscreen(), !unset);
        if !unset {
            assert_eq!(slot::expected_size(&window), Some((1920, 1080).into()));
            assert_eq!(
                h.wire.inner.space.state.element_location(&window),
                Some((0, 0).into())
            );
        }
    }
}

#[test]
fn activated_fullscreen_in_another_world_has_no_cover_authority() {
    let mut h = Harness::new();
    let (_, _, _) = h.mapped_toplevel(640, 480);
    let window = h.wire.inner.space.state.elements().next().unwrap().clone();
    let host = &mut h.wire.inner;
    fullscreen_set_in_space(
        &mut host.comp,
        &mut host.space.state,
        &window,
        true,
        Some(((0, 0).into(), (1920, 1080).into())),
        false,
    );
    // Negative control: Activated alone is never keyboard focus.
    window.set_activated(true);
    assert!(!world::comp::fullscreen::covers_top(
        &host.space.state,
        &host.output
    ));
    let surface = protocols::window::ident::surface(&window).unwrap();
    protocols::window::ident::set_keyboard_focused(&surface, true);
    fullscreen_set_in_space(
        &mut host.comp,
        &mut host.space.state,
        &window,
        true,
        Some(((0, 0).into(), (1920, 1080).into())),
        false,
    );
    assert!(world::comp::fullscreen::covers_top(
        &host.space.state,
        &host.output
    ));
    protocols::window::ident::allow_fullscreen_cover(&surface, false);
    assert!(
        !world::comp::fullscreen::covers_top(&host.space.state, &host.output),
        "untrusted activation cannot grant cover even with real keyboard focus"
    );
    protocols::window::ident::allow_fullscreen_cover(&surface, true);
    host.space.state.unmap_elem(&window);
    host.other_space.state.map_element(window, (0, 0), false);
    assert!(!world::comp::fullscreen::covers_top(
        &host.space.state,
        &host.output
    ));
}
