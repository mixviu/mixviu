// SPDX-License-Identifier: MIT OR Apache-2.0
use comp_model::request::{ExpectPlacement, PlacementKind};
use testkit::Harness;

#[test]
fn expired_hint_does_not_change_first_configure() {
    let mut h = Harness::new();
    h.wire.inner.comp.expected.admit(ExpectPlacement {
        geometry: None,
        ordinal: None,
        pid: None,
        app_id: Some("expired".into()),
        workspace: Some(4),
        placement: Some(PlacementKind::Maximized),
        output: None,
        ttl_ms: 1000,
    });
    std::thread::sleep(std::time::Duration::from_millis(1010));
    let surface = h.client.create_surface();
    let (_, top) = h.client.toplevel(&surface);
    top.set_app_id("expired".into());
    h.client.commit(&surface);
    h.roundtrip();
    assert_eq!(h.client.state.toplevel_configures.len(), 1);
    assert!(!h.client.state.toplevel_configures[0].states.contains(&1));
    assert_ne!(
        h.record(&h.handle_of(&surface)).unwrap().workspace(),
        Some(4)
    );
}

#[test]
fn forked_app_matches_app_id_before_first_configure() {
    let mut h = Harness::new();
    h.wire.inner.comp.expected.admit(ExpectPlacement {
        geometry: None,
        ordinal: None,
        pid: Some(u32::MAX), // Firefox and Thunderbird fork: pid alone cannot match.
        app_id: Some("firefox".into()),
        workspace: Some(4),
        placement: Some(PlacementKind::Maximized),
        output: None,
        ttl_ms: 15000,
    });
    let surface = h.client.create_surface();
    let (_, top) = h.client.toplevel(&surface);
    top.set_app_id("firefox".into());
    h.client.commit(&surface);
    h.roundtrip();
    assert_eq!(h.client.state.toplevel_configures.len(), 1);
    assert!(h.client.state.toplevel_configures[0].states.contains(&1)); // xdg Maximized
    assert_eq!(
        h.record(&h.handle_of(&surface)).unwrap().workspace(),
        Some(4)
    );
    h.client.attach(&surface, 800, 600);
    h.roundtrip();
    h.tick_frame();
    assert_eq!(
        h.record(&h.handle_of(&surface)).unwrap().workspace(),
        Some(4)
    );
    let other = h.client.create_surface();
    let (_, top) = h.client.toplevel(&other);
    top.set_app_id("other".into());
    h.client.commit(&other);
    h.roundtrip();
    assert!(
        !h.client
            .state
            .toplevel_configures
            .last()
            .unwrap()
            .states
            .contains(&1)
    );
}
