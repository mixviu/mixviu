// SPDX-License-Identifier: MIT OR Apache-2.0
use serde_json::json;
use smithay::reexports::wayland_server::Resource;
use smithay::wayland::seat::WaylandFocus;
use testkit::Harness;

#[test]
fn capture_is_bounded_filtered_and_survives_a_host_restart() {
    let mut h = Harness::new();
    let mut surfaces = Vec::new();
    for i in 0..78 {
        let surface = h.client.create_surface();
        let (_, top) = h.client.toplevel(&surface);
        if i != 77 {
            top.set_app_id(if i < 10 {
                "multi".into()
            } else {
                format!("app{i}")
            });
        }
        top.set_title(format!("window{i}"));
        h.client.commit(&surface);
        h.roundtrip();
        h.client.attach(&surface, 80, 60);
        h.roundtrip();
        h.tick_frame();
        surfaces.push((surface, top));
    }
    let excluded = h.record(&h.handle_of(&surfaces[10].0)).unwrap().id();
    h.wire
        .inner
        .comp
        .registry
        .set_band(excluded, surfaces::StackBand::Overlay)
        .unwrap();
    // An agent may drive this client, as it may every native app. That must not
    // keep its windows out of the snapshot.
    let window = world::comp::window_for_handle(
        &h.wire.inner.comp,
        [&h.wire.inner.space, &h.wire.inner.other_space],
        &h.handle_of(&surfaces[11].0),
    )
    .unwrap();
    let owner = window.wl_surface().unwrap().client().unwrap().id();
    let offered = h.wire.state.seat.agent_clients.lock().unwrap();
    assert_eq!(offered.get(&owner), Some(&true));
    drop(offered);
    let capture = || {
        policy_host::remember::capture_windows(
            &h.wire.inner.comp,
            vec![&h.wire.inner.space, &h.wire.inner.other_space],
            &[],
        )
    };
    let value = capture();
    assert_eq!(value.as_object().unwrap().len(), 64);
    assert_eq!(value["multi"].as_array().unwrap().len(), 8);
    assert!(value.get("app10").is_none());
    assert_eq!(value["app11"][0]["workspace"], 1);
    assert_eq!(value["app11"][0]["float_geometry"]["w"], 80);
    assert_eq!(value["app11"][0]["float_geometry"]["h"], 60);
    assert!(value.get("").is_none());
    let path = std::env::temp_dir().join(format!("viud-remember-test-{}.json", std::process::id()));
    let fields = serde_json::Map::from_iter([("remembered_windows".into(), value.clone())]);
    model::environment::preference::base::save_fields_at(&path, fields).unwrap();
    let before = std::fs::read(&path).unwrap();
    // Normal session activity never invokes persistence or publishes a snapshot.
    surfaces[0].1.set_title("final title".into());
    h.roundtrip();
    let handle = h.handle_of(&surfaces[0].0);
    let id = h.record(&handle).unwrap().id();
    let window = world::comp::window_for_handle(
        &h.wire.inner.comp,
        [&h.wire.inner.space, &h.wire.inner.other_space],
        &handle,
    )
    .unwrap();
    h.wire.inner.comp.registry.set_workspace(id, 3).unwrap();
    h.wire.inner.comp.registry.set_keep_above(id, true).unwrap();
    h.wire
        .inner
        .comp
        .registry
        .set_all_workspaces(id, true)
        .unwrap();
    h.wire.inner.comp.set_placement(
        id,
        &window,
        world::comp::Placement::Maximized {
            output: "headless-0".into(),
        },
    );
    let final_state = policy_host::remember::capture_windows(
        &h.wire.inner.comp,
        vec![&h.wire.inner.space, &h.wire.inner.other_space],
        &[],
    );
    assert!(final_state["multi"][0].get("title").is_none());
    assert_eq!(final_state["multi"][0]["workspace"], 3);
    assert_eq!(final_state["multi"][0]["keep_above"], true);
    assert_eq!(final_state["multi"][0]["all_workspaces"], true);
    assert_eq!(final_state["multi"][0]["placement"], "maximized");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    drop(h); // A lost/killed host cannot overwrite the prior snapshot.
    let _next = Harness::new();
    let restored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(restored["remembered_windows"], value);
    // Explicit writes replace the field atomically and preserve other preferences.
    model::environment::preference::base::save_fields_at(
        &path,
        serde_json::Map::from_iter([("workspaces_count".into(), json!(4))]),
    )
    .unwrap();
    let restored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(restored["remembered_windows"], value);
    std::fs::remove_file(&path).unwrap();
    let _ = std::fs::remove_file(path.with_extension("json.lock"));
}
