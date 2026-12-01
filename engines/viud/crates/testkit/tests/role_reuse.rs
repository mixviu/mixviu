// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
use smithay::utils::IsAlive;
use testkit::{Harness, client::protocol_id};

#[test]
fn batched_successor_gets_initial_configure_before_dead_window_refresh() {
    let mut h = Harness::new();
    h.wire.inner.defer_dead_window_refresh = true;
    let (surface, xdg, top) = h.mapped_toplevel(64, 48);
    let retired = h.wire.inner.space.state.elements().next().unwrap().clone();
    h.client.state.xdg_configures.clear();

    // One client batch, no roundtrip or frame between teardown and recreation.
    h.client.attach_null(&surface);
    top.destroy();
    xdg.destroy();
    let (successor, _top) = h.client.toplevel(&surface);
    h.client.commit(&surface);
    h.roundtrip();

    assert!(!retired.alive());
    assert!(h.wire.inner.space.state.elements().any(|w| w == &retired));
    assert!(
        h.client
            .state
            .xdg_configures
            .iter()
            .any(|(id, _)| *id == protocol_id(&successor)),
        "successor must receive its own initial configure while retired Window remains"
    );
    let live = protocols::window::find::in_space(
        &h.wire.inner.space.state,
        retired.toplevel().unwrap().wl_surface(),
    )
    .unwrap();
    assert!(live.alive());
    assert_ne!(live, retired);
    assert!(
        live.toplevel().unwrap().is_initial_configure_sent(),
        "retired role's buffer history must not reset the successor's configure"
    );
    let old_event = protocols::window::find::Shell::Xdg(retired.toplevel().unwrap().clone());
    assert_eq!(
        protocols::window::find::window_of(h.wire.inner.space.state.elements(), &old_event),
        Some(retired)
    );
    // ACK precedes attach on the wire; the successor must be allowed to map.
    h.client.attach(&surface, 64, 48);
    h.roundtrip();
}

#[test]
fn batched_layer_successor_gets_initial_configure() {
    let mut h = Harness::new();
    let surface = h.client.create_surface();
    let layer = h.client.layer(&surface, "original");
    h.client.commit(&surface);
    h.roundtrip();
    h.client.attach(&surface, 100, 30);
    h.roundtrip();
    h.client.attach_null(&surface);
    layer.destroy();
    h.client.state.layer_configures.clear();
    let successor = h.client.layer(&surface, "successor");
    h.client.commit(&surface);
    h.roundtrip();
    assert!(
        h.client
            .state
            .layer_configures
            .iter()
            .any(|(id, _)| *id == protocol_id(&successor)),
        "successor layer role must receive its own initial configure"
    );
}
