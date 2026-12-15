// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use smithay::utils::IsAlive;
use testkit::{Harness, client::protocol_id};

fn assert_mapped(h: &Harness, surface: &wayland_client::protocol::wl_surface::WlSurface) {
    assert!(h.record(&h.handle_of(surface)).unwrap().mapped());
    assert!(h.client.protocol_error().is_none());
}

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
    assert!(
        world::window::lifecycle::event::WindowLifecycleEvent::DragSettled(
            retired.toplevel().unwrap().wl_surface().clone(),
        )
        .targets(&retired)
    );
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
    assert_eq!(
        world::comp::window_for_handle(
            h.comp(),
            [&h.wire.inner.space, &h.wire.inner.other_space],
            &h.handle_of(&surface),
        ),
        Some(live.clone()),
        "fresh Bus/capture lookup must search past the retired Window"
    );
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
    h.tick_frame();
    assert_mapped(&h, &surface);
    assert!(live.alive());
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
    h.client.destroy_layer(&layer);
    assert!(h.client.state.layer_configures.is_empty());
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
    h.client.attach(&surface, 100, 30);
    h.roundtrip();
    assert_mapped(&h, &surface);
    let map = smithay::desktop::layer_map_for_output(&h.wire.inner.output);
    let live = map.layers().find(|l| l.namespace() == "successor").unwrap();
    assert!(live.alive());
}

#[test]
fn same_role_second_unmap_preserves_buffer_history_even_if_map_is_repeated() {
    use dispatcher::state::deferred::{Deferred, Mapped};
    let mut h = Harness::new();
    let (surface, _, _) = h.mapped_toplevel(64, 48);
    let window = h.wire.inner.space.state.elements().next().unwrap().clone();
    h.client.attach_null(&surface);
    h.roundtrip();
    assert!(!h.record(&h.handle_of(&surface)).unwrap().mapped());
    assert!(!window.toplevel().unwrap().is_initial_configure_sent());
    // A same-role show starts with an empty commit/configure/ACK.
    h.client.commit(&surface);
    h.roundtrip();
    h.client.attach(&surface, 64, 48);
    h.roundtrip();
    assert_mapped(&h, &surface);
    assert_eq!(h.wire.inner.space.state.elements().count(), 1);
    assert_eq!(h.wire.inner.space.state.elements().next(), Some(&window));
    // Production emits Mapped::Xdg only from new_toplevel. Inject a replay to
    // pin the identity guard independently of that producer's current behaviour.
    h.wire
        .state
        .deferred
        .push(Deferred::WindowMapped(Mapped::Xdg(window.clone())));
    h.roundtrip();
    assert_mapped(&h, &surface);
    h.client.attach_null(&surface);
    h.roundtrip();
    assert!(!h.record(&h.handle_of(&surface)).unwrap().mapped());
    assert!(
        !window.toplevel().unwrap().is_initial_configure_sent(),
        "second null must retain the same-role unmap edge after repeated map notification"
    );
}

#[test]
fn successor_with_recycled_numeric_toplevel_id_has_distinct_resource_identity() {
    use smithay::reexports::wayland_server::Resource;
    let mut h = Harness::new();
    h.wire.inner.defer_dead_window_refresh = true;
    let (surface, xdg, top) = h.mapped_toplevel(64, 48);
    let old_id = protocol_id(&top);
    let retired = h.wire.inner.space.state.elements().next().unwrap().clone();
    let old_resource = retired.toplevel().unwrap().xdg_toplevel().clone();
    h.client.attach_null(&surface);
    top.destroy();
    xdg.destroy();
    h.roundtrip(); // receive delete_id so the client allocator may recycle it
    for _ in 0..4 {
        let (xdg, top) = h.client.toplevel(&surface);
        h.client.commit(&surface);
        h.roundtrip();
        if protocol_id(&top) == old_id {
            let live = protocols::window::find::in_space(
                &h.wire.inner.space.state,
                retired.toplevel().unwrap().wl_surface(),
            )
            .unwrap();
            let resource = live.toplevel().unwrap().xdg_toplevel();
            assert_eq!(resource.id().protocol_id(), old_resource.id().protocol_id());
            assert_ne!(resource, &old_resource);
            assert_eq!(
                protocols::window::find::window_of(
                    h.wire.inner.space.state.elements(),
                    &protocols::window::find::Shell::Xdg(live.toplevel().unwrap().clone()),
                ),
                Some(live.clone()),
                "recycled numeric id must route the successor event past the retired resource"
            );
            assert_eq!(
                protocols::window::find::window_of(
                    h.wire.inner.space.state.elements(),
                    &protocols::window::find::Shell::Xdg(retired.toplevel().unwrap().clone()),
                ),
                Some(retired)
            );
            h.client.attach(&surface, 64, 48);
            h.roundtrip();
            h.tick_frame();
            assert_mapped(&h, &surface);
            assert!(live.alive());
            return;
        }
        top.destroy();
        xdg.destroy();
        h.roundtrip();
    }
    panic!("allocator did not recycle the retired toplevel's numeric id");
}

#[test]
fn batched_popup_successor_configures_and_maps() {
    let mut h = Harness::new();
    let (_, parent, _) = h.mapped_toplevel(64, 48);
    let surface = h.client.create_surface();
    let (xdg, popup) = h.client.popup(&surface, &parent);
    h.client.commit(&surface);
    h.roundtrip();
    h.client.attach(&surface, 20, 20);
    h.roundtrip();
    assert_mapped(&h, &surface);
    h.client.attach_null(&surface);
    popup.destroy();
    xdg.destroy();
    h.client.state.xdg_configures.clear();
    let (successor, _) = h.client.popup(&surface, &parent);
    h.client.commit(&surface);
    h.roundtrip();
    assert!(
        h.client
            .state
            .xdg_configures
            .iter()
            .any(|(id, _)| *id == protocol_id(&successor))
    );
    h.client.attach(&surface, 20, 20);
    h.roundtrip();
    assert_mapped(&h, &surface);
}
