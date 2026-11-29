// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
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
    let original_size = Some(window.geometry().size);
    slot::set_expected_size(&window, original_size.unwrap());
    let host = &mut h.wire.inner;
    // None is exactly the target result when the owning Space has no output
    // geometry. The former floating fallback makes these assertions fail.
    for _ in 0..2 {
        assert!(!fullscreen_set_in_space(
            &host.comp,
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
        &host.comp,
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
        &host.comp,
        &mut host.space.state,
        &window,
        true,
        Some(((0, 0).into(), (1536, 864).into())),
        false
    ));
    assert!(fullscreen_set_in_space(
        &host.comp,
        &mut host.space.state,
        &window,
        false,
        None,
        false
    ));
    assert_eq!(host.space.state.element_location(&window), Some(original));
    assert_eq!(slot::expected_size(&window), original_size);
}
