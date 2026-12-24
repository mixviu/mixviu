// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use dispatcher::state::RedrawReason;
use smithay::desktop::layer_map_for_output;
use smithay::output::{Mode, Scale};
use smithay::reexports::wayland_server::Resource;
use testkit::{Harness, client::protocol_id};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::Layer,
    zwlr_layer_surface_v1::{Anchor, ZwlrLayerSurfaceV1},
};

fn wallpaper() -> (Harness, WlSurface, ZwlrLayerSurfaceV1) {
    let mut h = Harness::new();
    let root = h.client.create_surface();
    let layer = h.client.layer(&root, "wallpaper");
    layer.set_layer(Layer::Background);
    layer.set_size(0, 0);
    layer.set_anchor(Anchor::all());
    root.commit();
    h.roundtrip();
    h.client.attach(&root, 100, 80);
    h.roundtrip();
    h.client.attach(&root, 100, 80);
    h.dispatch_before_drain();
    assert_eq!(h.wire.state.committed[0].1, RedrawReason::Background);
    h.roundtrip();
    h.client.state.layer_configures.clear();
    (h, root, layer)
}

#[test]
fn wallpaper_coverage_uses_the_whole_area_below_a_reserved_panel() {
    use frames::scene::background_visibility::background_covered;
    use smithay::backend::renderer::element::{Id, Kind, solid::SolidColorRenderElement};
    use smithay::backend::renderer::utils::CommitCounter;
    use smithay::utils::Rectangle;

    let (mut h, root, layer) = wallpaper();
    let panel = h.client.create_surface();
    let bar = h.client.layer(&panel, "panel");
    bar.set_anchor(Anchor::TOP | Anchor::LEFT | Anchor::RIGHT);
    bar.set_size(0, 30);
    bar.set_exclusive_zone(30);
    panel.commit();
    h.roundtrip();
    h.client.attach(&panel, 1920, 30);
    h.roundtrip();

    let output = h.wire.inner.output.clone();
    let bounds = Rectangle::from_size((1920, 1080).into());
    let area = Rectangle::new((0, 30).into(), (1920, 1050).into());
    let covered = |opaque: &[_]| {
        let (surface, geometry) = {
            let map = layer_map_for_output(&output);
            let bg = map.layers().find(|l| l.namespace() == "wallpaper").unwrap();
            let geometry = map.layer_geometry(bg).unwrap().to_physical(1);
            (bg.wl_surface().clone(), geometry)
        };
        let element = SolidColorRenderElement::new(
            Id::from_wayland_resource(&surface),
            geometry,
            CommitCounter::default(),
            [0.0, 0.0, 0.0, 1.0],
            Kind::Unspecified,
        );
        background_covered(&output, &surface, bounds, &[element], opaque)
    };
    layer.set_exclusive_zone(0);
    h.client.attach(&root, 1920, 1050);
    h.roundtrip();
    assert!(!covered(&[]));
    assert!(covered(&[area]));
    let gap = Rectangle::new((1, 30).into(), (1919, 1050).into());
    assert!(!covered(&[gap]));
    assert!(!covered(&[]));

    layer.set_anchor(Anchor::TOP | Anchor::LEFT);
    layer.set_size(1, 1);
    h.client.attach(&root, 1, 1);
    h.roundtrip();
    assert!(!covered(&[bounds]));

    layer.set_anchor(Anchor::all());
    layer.set_size(0, 0);
    layer.set_exclusive_zone(-1);
    h.client.attach(&root, 1920, 1080);
    h.roundtrip();
    assert!(!covered(&[area]));
    assert!(covered(&[bounds]));
}

#[test]
fn one_geometry_commit_is_classified_once_and_scheduled_before_drain() {
    let (mut h, root, layer) = wallpaper();
    let s = &h.wire.state.redraw;
    let before = (
        s.epoch(),
        s.coverage_revision(),
        s.capture_request_revision(),
    );
    layer.set_margin(0, 1, 0, 0);
    root.commit();
    h.dispatch_before_drain();
    let [(_, reason)] = h.wire.state.committed.as_slice() else {
        panic!("expected exactly one dispatch for one commit");
    };
    assert_eq!(*reason, RedrawReason::Commit);
    let s = &h.wire.state.redraw;
    assert_eq!(s.epoch(), before.0 + 1);
    assert_eq!(s.coverage_revision(), before.1 + 1);
    assert_eq!(s.capture_request_revision(), before.2 + 1);
}

#[test]
fn unmapping_a_cover_accounts_for_capture_and_coverage_before_drain() {
    let mut h = Harness::new();
    let (cover, _xdg, _top) = h.mapped_toplevel(100, 80);
    let before = h.wire.state.redraw.coverage_revision();
    let capture = h.wire.state.redraw.capture_request_revision();
    h.client.attach_null(&cover);
    h.dispatch_before_drain();
    assert_eq!(h.wire.state.committed.len(), 1);
    assert_eq!(h.wire.state.committed[0].1, RedrawReason::Commit);
    assert_ne!(h.wire.state.redraw.coverage_revision(), before);
    assert_ne!(h.wire.state.redraw.capture_request_revision(), capture);
}

#[test]
fn synchronised_child_and_position_only_commits_rearrange_the_parent() {
    let (mut h, root, _layer) = wallpaper();
    let child = h.client.create_surface();
    let sub = h.client.subsurface(&child, &root);
    for (x, width) in [(90, Some(20)), (90, Some(30)), (110, None)] {
        sub.set_position(x, 0);
        if let Some(w) = width {
            h.client.attach(&child, w, 10);
        }
        h.roundtrip();
        let before = h.wire.state.redraw.coverage_revision();
        root.commit();
        h.dispatch_before_drain();
        let (_, reason) = h
            .wire
            .state
            .committed
            .iter()
            .find(|(surface, _)| surface.id().protocol_id() == protocol_id(&root))
            .unwrap();
        assert_eq!(*reason, RedrawReason::Commit);
        assert_ne!(h.wire.state.redraw.coverage_revision(), before);
        h.roundtrip();
        let map = layer_map_for_output(&h.wire.inner.output);
        let layer = map.layers().next().unwrap();
        assert_eq!(layer.bbox().size.w, x + width.unwrap_or(30));
        assert_eq!(map.layer_geometry(layer).unwrap().size.w, 100);
    }
    sub.place_below(&root);
    root.commit();
    h.dispatch_before_drain();
    assert_eq!(h.wire.state.committed[0].1, RedrawReason::Commit);
    h.roundtrip();
    sub.destroy();
    root.commit();
    h.dispatch_before_drain();
    assert_eq!(h.wire.state.committed[0].1, RedrawReason::Commit);
}

#[test]
fn content_commit_delivers_output_resize_and_scale_configures() {
    let (mut h, root, _layer) = wallpaper();
    let output = h.wire.inner.output.clone();
    let mode = Mode {
        size: (912, 608).into(),
        refresh: 60000,
    };
    for scale in [1, 2] {
        output.change_current_state(Some(mode), None, Some(Scale::Integer(scale)), None);
        h.client.attach(&root, 100, 80);
        h.roundtrip();
        assert_eq!(h.client.state.layer_configures.len(), 1);
        h.client.state.layer_configures.clear();
        let before = h.wire.state.redraw.coverage_revision();
        h.client.attach(&root, 100, 80);
        h.roundtrip();
        assert!(h.client.state.layer_configures.is_empty());
        assert_eq!(h.wire.state.redraw.coverage_revision(), before);
        let map = layer_map_for_output(&output);
        let layer = map.layers().next().unwrap().layer_surface();
        let size = layer.with_committed_state(|state| state.unwrap().size);
        assert_eq!(size, Some((912 / scale, 608 / scale).into()));
    }
}
