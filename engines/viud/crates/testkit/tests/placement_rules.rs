// SPDX-License-Identifier: MIT OR Apache-2.0
//! A rule or a remembered place shapes the window's first configure.
use comp_model::request::{ExpectPlacement, PlacementKind, RestoreGeometry};
use testkit::Harness;
use testkit::client::ToplevelConfigure;

/// `xdg_toplevel.state.maximized`
const MAXIMIZED: u32 = 1;

fn install(rules: serde_json::Value) {
    comp_model::rules::Rules::parse(&rules).install(|entry| panic!("{entry}"));
}

/// A saved session place, as `apps.launch` offers it at login.
fn remembered(app: &str) -> ExpectPlacement {
    ExpectPlacement {
        remembered: true,
        keep_above: false,
        all_workspaces: false,
        pid: None,
        app_id: Some(app.into()),
        workspace: Some(3),
        placement: Some(PlacementKind::Floating),
        output: None,
        ttl_ms: 15000,
        ordinal: Some(1),
        geometry: Some(RestoreGeometry {
            x: 120,
            y: 80,
            w: 900,
            h: 560,
        }),
    }
}

/// Open a window up to its map, as a client does: initial commit, then a
/// buffer of the configured size. Returns every configure it was sent and the
/// workspace it landed on.
fn open(h: &mut Harness, app: &str) -> (Vec<ToplevelConfigure>, Option<u32>) {
    let surface = h.client.create_surface();
    let (_, top) = h.client.toplevel(&surface);
    top.set_app_id(app.into());
    let seen = h.client.state.toplevel_configures.len();
    h.client.commit(&surface);
    h.roundtrip();
    let first = h.client.state.toplevel_configures.last().unwrap().size;
    let size = if first == (0, 0) { (300, 200) } else { first };
    h.client.attach(&surface, size.0, size.1);
    h.roundtrip();
    h.tick_frame();
    h.roundtrip();
    let workspace = h.record(&h.handle_of(&surface)).unwrap().workspace();
    (
        h.client.state.toplevel_configures[seen..].to_vec(),
        workspace,
    )
}

#[test]
fn a_remembered_place_shapes_the_first_configure() {
    let mut h = Harness::new();
    h.wire.inner.comp.expected.admit(remembered("saved"));
    let (configures, workspace) = open(&mut h, "saved");
    assert_eq!(configures.len(), 1, "{configures:?}");
    assert_eq!(configures[0].size, (900, 560));
    assert_eq!(workspace, Some(3));
}

#[test]
fn a_remembered_maximised_window_is_first_configured_maximised() {
    let mut h = Harness::new();
    let mut saved = remembered("saved");
    saved.placement = Some(PlacementKind::Maximized);
    h.wire.inner.comp.expected.admit(saved);
    let (configures, workspace) = open(&mut h, "saved");
    assert_eq!(configures.len(), 1, "{configures:?}");
    assert!(configures[0].states.contains(&MAXIMIZED), "{configures:?}");
    assert_eq!(workspace, Some(3));
}

#[test]
fn a_rule_shapes_the_first_configure() {
    let mut h = Harness::new();
    install(serde_json::json!([
        {"app_id":"ruled","workspace":4,"geometry":{"x":96,"y":88,"width":780,"height":500}},
        {"app_id":"big","workspace":2,"placement":"maximized"}
    ]));
    let (configures, workspace) = open(&mut h, "ruled");
    assert_eq!(configures.len(), 1, "{configures:?}");
    assert_eq!(configures[0].size, (780, 500));
    assert_eq!(workspace, Some(4));

    let (configures, workspace) = open(&mut h, "big");
    assert_eq!(configures.len(), 1, "{configures:?}");
    assert!(configures[0].states.contains(&MAXIMIZED), "{configures:?}");
    assert_eq!(workspace, Some(2));
}

#[test]
fn a_rule_replaces_a_remembered_place_before_the_first_configure() {
    let mut h = Harness::new();
    install(serde_json::json!([{"app_id":"both","placement":"maximized"}]));
    h.wire.inner.comp.expected.admit(remembered("both"));
    let (configures, workspace) = open(&mut h, "both");
    assert_eq!(configures.len(), 1, "{configures:?}");
    assert!(configures[0].states.contains(&MAXIMIZED), "{configures:?}");
    assert_ne!(configures[0].size, (900, 560));
    assert_ne!(workspace, Some(3), "nothing of the saved place survives");
}
