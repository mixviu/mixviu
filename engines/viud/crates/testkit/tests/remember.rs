// SPDX-License-Identifier: MIT OR Apache-2.0
use comp_model::request::{ExpectPlacement, PlacementKind};
use dispatcher::wayland::xdg::decoration::mode;
use dispatcher::wire::trait_::wire_trait::WireTrait;
use serde_json::json;
use smithay::desktop::Window;
use smithay::output::Scale;
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
use smithay::reexports::wayland_server::Resource;
use smithay::wayland::seat::WaylandFocus;
use std::{path::PathBuf, time::Instant};
use surfaces::SurfaceId;
use testkit::Harness;
use wayland_client::protocol::wl_surface::WlSurface;
use world::camera::transform::translate::slot;
use world::comp::{Placement, TileSlot, geometry};

struct SnapshotFile(PathBuf);

impl Drop for SnapshotFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(self.0.with_extension("json.lock"));
    }
}

fn open(h: &mut Harness, app: &str) -> (SurfaceId, Window) {
    let (_, id, window) = open_surface(h, app);
    (id, window)
}

/// An open window whose title bar viud draws.
fn open_framed(h: &mut Harness, app: &str) -> (SurfaceId, Window) {
    let (surface, id, window) = open_surface(h, app);
    frame(h, &surface, &window);
    (id, window)
}

fn frame(h: &mut Harness, surface: &WlSurface, window: &Window) {
    mode::configure(window.toplevel().unwrap(), Some(Mode::ServerSide));
    h.roundtrip();
    h.client.commit(surface);
    h.roundtrip();
    h.tick_frame();
    assert!(mode::server_side(window.toplevel().unwrap()));
}

fn open_surface(h: &mut Harness, app: &str) -> (WlSurface, SurfaceId, Window) {
    let surface = h.client.create_surface();
    let (_, top) = h.client.toplevel(&surface);
    top.set_app_id(app.into());
    h.client.commit(&surface);
    h.roundtrip();
    let requested = h.client.state.toplevel_configures.last().unwrap().size;
    let (width, height) = if requested == (0, 0) {
        (220, 130)
    } else {
        requested
    };
    h.client.attach(&surface, width, height);
    h.roundtrip();
    h.tick_frame();
    let handle = h.handle_of(&surface);
    let window =
        world::comp::window_for_handle(h.comp(), h.wire.inner.all_world_spaces(), &handle).unwrap();
    (surface, h.record(&handle).unwrap().id(), window)
}

#[test]
fn restart_restores_split_and_slots_with_logical_float_geometry_at_a_new_scale() {
    let mut before = Harness::new();
    let output = before.wire.inner.output.name();
    let spec = json!({"slot": "right", "px": 300, "fill": true, "layout": "split"});
    let (left, left_window) = open(&mut before, "example.term");
    let (right, right_window) = open(&mut before, "example.mirror");
    let (_, floating) = open(&mut before, "example.float");
    let host = &mut before.wire.inner;
    let place = |slot| Placement::Tiled {
        slot,
        output: output.clone(),
    };
    for (window, at) in [
        (&left_window, (12, 30)),
        (&right_window, (480, 75)),
        (&floating, (320, 90)),
    ] {
        host.space.state.map_element(window.clone(), at, false);
        slot::set_expected_size(window, (280, 170).into());
    }
    geometry::tiles_split(
        &mut host.comp,
        &host.space.state,
        Some(&output),
        Some(1),
        comp_model::tiling::SplitSpec::parse(&spec).unwrap(),
    )
    .unwrap();
    for (id, window, side) in [
        (left, &left_window, TileSlot::Left),
        (right, &right_window, TileSlot::Right),
    ] {
        geometry::set_placement(
            &mut host.comp,
            &mut host.space.state,
            id,
            window,
            place(side),
        );
    }
    let left_float = host.comp.float_geometry(left).unwrap();
    let right_float = host.comp.float_geometry(right).unwrap();
    let windows = policy_host::remember::capture_windows(
        &host.comp,
        vec![&host.space, &host.other_space],
        &[],
    );
    let (fields, _, _) = policy_host::remember::snapshot_fields(
        windows,
        json!({}),
        1,
        host.comp.saved_tile_splits(),
    );
    let path = SnapshotFile(std::env::temp_dir().join(format!(
        "viud-restart-layout-test-{}.json",
        std::process::id()
    )));
    model::environment::preference::base::save_fields_at(&path.0, fields).unwrap();
    drop(before);

    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path.0).unwrap()).unwrap();
    let mut after = Harness::new();
    let host = &mut after.wire.inner;
    host.output
        .change_current_state(None, None, Some(Scale::Integer(2)), None);
    host.space.state.map_output(&host.output, (0, 0));
    policy_host::remember::restore_fields(
        &mut host.comp,
        &saved["remembered_windows"],
        &saved["remembered_tile_splits"],
    );
    assert_eq!(host.comp.tile_spec(&output, 1).body(), spec);
    // The phone window may map first, with no startup launch hint.
    let (right, right_window) = open(&mut after, "example.mirror");
    let (left, left_window) = open(&mut after, "example.term");
    let (id, window) = open(&mut after, "example.float");
    let host = &mut after.wire.inner;
    assert_eq!(host.comp.placement(left), place(TileSlot::Left));
    assert_eq!(host.comp.placement(right), place(TileSlot::Right));
    // The place comes back as it was; the area it is measured against is the
    // new output's, so the record as a whole is not the old one.
    let place_of = |id| {
        host.comp
            .float_geometry(id)
            .map(|saved| (saved.location, saved.size, saved.output))
    };
    for (id, before) in [(left, left_float), (right, right_float)] {
        let after = place_of(id).unwrap();
        assert_eq!(
            (after.0, after.1, after.2.as_str()),
            (before.location, before.size, before.output.as_str())
        );
    }
    assert_eq!(
        host.comp.float_geometry(left).map(|saved| saved.usable),
        Some(host.space.state.output_geometry(&host.output))
    );
    geometry::refresh_usable(
        &mut host.comp,
        &mut host.space.state,
        &[(left, left_window), (right, right_window)],
    );
    let comp_model::ControlReply::Body(layout) =
        geometry::tiles_get(&host.comp, &host.space.state, Some(&output), Some(1))
    else {
        panic!("restored output has no split");
    };
    assert_eq!(layout["split"]["x"], json!(660.0 / 960.0));
    assert_eq!(host.comp.placement(id), Placement::Floating);
    assert_eq!(
        host.space.state.element_location(&window),
        Some((320, 90).into())
    );
    assert_eq!(window.geometry().size, (280, 170).into());
    let (second, _) = open(&mut after, "example.term");
    assert_eq!(after.comp().placement(second), Placement::Floating);
}

#[test]
fn restored_tile_float_geometry_is_clamped_to_the_current_output() {
    let mut before = Harness::new();
    let output = before.wire.inner.output.name();
    let (left, left_window) = open(&mut before, "example.term");
    let host = &mut before.wire.inner;
    host.space
        .state
        .map_element(left_window.clone(), (400, 300), false);
    slot::set_expected_size(&left_window, (600, 400).into());
    geometry::set_placement(
        &mut host.comp,
        &mut host.space.state,
        left,
        &left_window,
        Placement::Tiled {
            slot: TileSlot::Left,
            output: output.clone(),
        },
    );
    let windows = policy_host::remember::capture_windows(
        &host.comp,
        vec![&host.space, &host.other_space],
        &[],
    );
    let (fields, _, _) = policy_host::remember::snapshot_fields(
        windows,
        json!({}),
        1,
        host.comp.saved_tile_splits(),
    );
    let path = SnapshotFile(std::env::temp_dir().join(format!(
        "viud-restart-clamp-test-{}.json",
        std::process::id()
    )));
    model::environment::preference::base::save_fields_at(&path.0, fields).unwrap();
    drop(before);

    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path.0).unwrap()).unwrap();
    let mut after = Harness::new();
    let host = &mut after.wire.inner;
    // A much larger scale: the saved float rectangle no longer fits.
    host.output
        .change_current_state(None, None, Some(Scale::Integer(4)), None);
    host.space.state.map_output(&host.output, (0, 0));
    policy_host::remember::restore_fields(
        &mut host.comp,
        &saved["remembered_windows"],
        &saved["remembered_tile_splits"],
    );
    let (id, window) = open(&mut after, "example.term");
    let host = &mut after.wire.inner;
    let bounds = host.space.state.output_geometry(&host.output).unwrap();
    let inside = |loc: smithay::utils::Point<i32, smithay::utils::Logical>,
                  size: smithay::utils::Size<i32, smithay::utils::Logical>| {
        loc.x >= bounds.loc.x
            && loc.y >= bounds.loc.y
            && loc.x + size.w <= bounds.loc.x + bounds.size.w
            && loc.y + size.h <= bounds.loc.y + bounds.size.h
    };
    assert!(matches!(host.comp.placement(id), Placement::Tiled { .. }));
    let float = host.comp.float_geometry(id).unwrap();
    assert!(
        inside(float.location, float.size),
        "saved float geometry {float:?} escapes {bounds:?}"
    );
    geometry::set_placement(
        &mut host.comp,
        &mut host.space.state,
        id,
        &window,
        Placement::Floating,
    );
    let loc = host.space.state.element_location(&window).unwrap();
    let size = slot::expected_size(&window).unwrap_or(window.geometry().size);
    assert!(
        inside(loc, size),
        "un-tiled window at {loc:?} {size:?} escapes {bounds:?}"
    );
}

#[test]
fn restart_restores_each_window_title_bar_choice_and_writes_none_without_one() {
    for choice in [Some(false), Some(true), None] {
        let mut before = Harness::new();
        let output = before.wire.inner.output.name();
        let (left, left_window) = open_framed(&mut before, "example.term");
        if let Some(show) = choice {
            decor::title_bar::set_person(&left_window, show);
        }
        let host = &mut before.wire.inner;
        geometry::set_placement(
            &mut host.comp,
            &mut host.space.state,
            left,
            &left_window,
            Placement::Tiled {
                slot: TileSlot::Left,
                output: output.clone(),
            },
        );
        let windows = policy_host::remember::capture_windows(
            &host.comp,
            vec![&host.space, &host.other_space],
            &[],
        );
        let row = &windows["example.term"][0];
        assert_eq!(
            row.get("title_bar").and_then(serde_json::Value::as_bool),
            choice,
            "captured row {row}"
        );
        let (fields, _, _) = policy_host::remember::snapshot_fields(
            windows,
            json!({}),
            1,
            host.comp.saved_tile_splits(),
        );
        let path = SnapshotFile(std::env::temp_dir().join(format!(
            "viud-restart-title-bar-test-{}-{:?}.json",
            std::process::id(),
            choice
        )));
        model::environment::preference::base::save_fields_at(&path.0, fields).unwrap();
        drop(before);

        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path.0).unwrap()).unwrap();
        let mut after = Harness::new();
        let host = &mut after.wire.inner;
        policy_host::remember::restore_fields(
            &mut host.comp,
            &saved["remembered_windows"],
            &saved["remembered_tile_splits"],
        );
        let (id, window) = open_framed(&mut after, "example.term");
        assert_eq!(
            after.comp().placement(id),
            Placement::Tiled {
                slot: TileSlot::Left,
                output
            }
        );
        assert_eq!(decor::title_bar::choices(&window).person, choice);
        let state = if choice == Some(false) {
            "hidden"
        } else {
            "shown"
        };
        assert_eq!(decor::title_bar::state(&window), state);
    }
}

fn expected_tile(app: Option<&str>, title_bar: Option<bool>) -> ExpectPlacement {
    ExpectPlacement {
        remembered: true,
        pid: None,
        app_id: app.map(Into::into),
        workspace: Some(1),
        placement: Some(PlacementKind::Tiled { slot: "left" }),
        output: None,
        geometry: None,
        ordinal: None,
        title_bar,
        keep_above: false,
        all_workspaces: false,
        ttl_ms: 15_000,
    }
}

#[test]
fn restored_title_bar_choice_sizes_the_tile_when_the_app_id_is_early_or_late() {
    decor::window::install(decor::ChromeTheme::from_source(
        decor::ChromeStyle::Win11,
        None,
    ));
    for late in [false, true] {
        let tile = |choice: Option<bool>| {
            let mut h = Harness::new();
            let mut row = json!({"open_at_shutdown": true, "workspace": 1,
                "placement": "tiled", "slot": "left"});
            if let Some(show) = choice {
                row["title_bar"] = json!(show);
            }
            policy_host::remember::restore_fields(
                &mut h.wire.inner.comp,
                &json!({"example.term": [row]}),
                &json!(null),
            );
            let (surface, id, window) = if late {
                let surface = h.client.create_surface();
                let (_, top) = h.client.toplevel(&surface);
                h.client.commit(&surface);
                h.roundtrip();
                top.set_app_id("example.term".into());
                h.client.attach(&surface, 220, 130);
                h.roundtrip();
                let handle = h.handle_of(&surface);
                let window = world::comp::window_for_handle(
                    h.comp(),
                    h.wire.inner.all_world_spaces(),
                    &handle,
                )
                .unwrap();
                let host = &mut h.wire.inner;
                world::comp::expected::prepare_map(&mut host.comp, &host.space.state, &window);
                h.tick_frame();
                (surface, h.record(&handle).unwrap().id(), window)
            } else {
                open_surface(&mut h, "example.term")
            };
            frame(&mut h, &surface, &window);
            assert!(
                matches!(h.comp().placement(id), Placement::Tiled { .. }),
                "late {late}"
            );
            // The host makes this pass on every dispatch; the harness has none.
            let host = &mut h.wire.inner;
            geometry::refresh_usable(
                &mut host.comp,
                &mut host.space.state,
                &[(id, window.clone())],
            );
            h.roundtrip();
            let host = &h.wire.inner;
            let area = geometry::placement_area(&host.comp, &host.space.state, id, &window);
            let size = area.unwrap().size;
            let told = h.client.state.toplevel_configures.last().unwrap().size;
            assert_eq!(told, (size.w, size.h), "late {late}, choice {choice:?}");
            (decor::title_bar::state(&window), size.h)
        };
        let (shown, with_bar) = tile(None);
        let (hidden, without_bar) = tile(Some(false));
        assert_eq!((shown, hidden), ("shown", "hidden"), "late {late}");
        assert!(
            without_bar > with_bar,
            "late {late}: {without_bar} against {with_bar}"
        );
    }
}

/// A place saved at the top of the screen, as `comp.windows.snapshot` writes
/// it, opens clear of a bar that docked since: the place is applied against
/// today's usable area.
#[test]
fn a_saved_place_opens_clear_of_a_bar_docked_since_it_was_saved() {
    let mut h = Harness::new();
    let output = h.wire.inner.output.name();
    h.wire.inner.comp.reserved.insert(
        output,
        world::comp::usable::Reserved {
            top: 40,
            ..Default::default()
        },
    );
    policy_host::remember::restore_fields(
        &mut h.wire.inner.comp,
        &json!({"example.term": [{"open_at_shutdown": true, "workspace": 1,
            "float_geometry": {"x": 500, "y": 4, "w": 340, "h": 200}}]}),
        &json!(null),
    );
    let (_, window) = open(&mut h, "example.term");
    let host = &h.wire.inner;
    assert_eq!(
        host.space.state.element_location(&window),
        Some((500, 40).into())
    );
}

#[test]
fn a_choice_wins_over_app_memory_and_is_saved_even_where_viud_draws_no_frame() {
    let app = "example.title-bar-memory";
    decor::title_bar::remember(app, true).unwrap();
    for (choice, state) in [(None, "hidden"), (Some(true), "shown")] {
        let mut h = Harness::new();
        h.wire
            .inner
            .comp
            .expected
            .admit(expected_tile(Some(app), choice));
        let (_, window) = open_framed(&mut h, app);
        assert_eq!(decor::title_bar::state(&window), state);
        let host = &h.wire.inner;
        let saved = policy_host::remember::capture_windows(&host.comp, vec![&host.space], &[]);
        assert_eq!(
            saved[app][0].get("title_bar").and_then(|v| v.as_bool()),
            choice
        );
    }
    decor::title_bar::remember(app, false).unwrap();

    // viud draws no title bar here, as when the preference is off for a while:
    // the choice does nothing now, and a restart must not lose it.
    let mut h = Harness::new();
    h.wire
        .inner
        .comp
        .expected
        .admit(expected_tile(Some(app), Some(false)));
    let (_, window) = open(&mut h, app);
    assert_eq!(decor::title_bar::state(&window), "client");
    let host = &h.wire.inner;
    let saved = policy_host::remember::capture_windows(&host.comp, vec![&host.space], &[]);
    assert_eq!(saved[app][0]["title_bar"], json!(false), "{saved}");
}

#[test]
fn late_app_id_cannot_override_pid_hint_or_consume_its_app_rows() {
    let mut h = Harness::new();
    let output = h.wire.inner.output.name();
    let saved = json!({"example.term": [
        {"open_at_shutdown": true, "workspace": 1, "placement": "tiled", "slot": "left", "output": "removed"},
        {"open_at_shutdown": true, "workspace": 1, "placement": "tiled", "slot": "right"}
    ]});
    policy_host::remember::restore_fields(&mut h.wire.inner.comp, &saved, &json!(null));
    h.wire.inner.comp.expected.admit(ExpectPlacement {
        remembered: false,
        pid: Some(std::process::id()),
        app_id: None,
        workspace: Some(2),
        placement: Some(PlacementKind::Maximized),
        output: None,
        geometry: None,
        ordinal: None,
        title_bar: None,
        keep_above: false,
        all_workspaces: false,
        ttl_ms: 15_000,
    });
    let surface = h.client.create_surface();
    let (_, top) = h.client.toplevel(&surface);
    h.client.commit(&surface);
    h.roundtrip();
    let handle = h.handle_of(&surface);
    let record = h.record(&handle).unwrap();
    let id = record.id();
    assert!(record.app_id().is_none());
    assert_eq!(record.workspace(), Some(2));
    let configure = h.client.state.toplevel_configures.last().unwrap();
    assert!(configure.states.contains(&1)); // xdg Maximized
    let size = configure.size;

    top.set_app_id("example.term".into());
    h.client.attach(&surface, size.0, size.1);
    h.roundtrip();
    let window =
        world::comp::window_for_handle(h.comp(), h.wire.inner.all_world_spaces(), &handle).unwrap();
    let host = &mut h.wire.inner;
    world::comp::expected::prepare_map(&mut host.comp, &host.space.state, &window);
    h.tick_frame();
    assert_eq!(h.record(&handle).unwrap().workspace(), Some(2));
    assert_eq!(
        h.comp().placement(id),
        Placement::Maximized {
            output: output.clone()
        }
    );
    for slot in [TileSlot::Left, TileSlot::Right] {
        let (id, _) = open(&mut h, "example.term");
        assert_eq!(
            h.comp().placement(id),
            Placement::Tiled {
                slot,
                output: output.clone()
            }
        );
    }
}

#[test]
fn old_window_places_remain_available_without_arming_a_restart_restore() {
    let mut h = Harness::new();
    let file = json!({"remembered_windows": {"example.term": [
        {"workspace": 3, "placement": "tiled", "slot": "right"}
    ]}});
    let saved = &file["remembered_windows"];
    policy_host::remember::restore_fields(
        &mut h.wire.inner.comp,
        saved,
        &file["remembered_tile_splits"],
    );
    let splits = h.comp().saved_tile_splits();
    assert_eq!(splits, json!([]));
    let (id, _) = open(&mut h, "example.term");
    assert_eq!(h.comp().placement(id), Placement::Floating);
    assert_ne!(h.comp().registry.get(id).unwrap().workspace(), Some(3));
    let (fields, replaced, kept) =
        policy_host::remember::snapshot_fields(json!({}), saved.clone(), 1, splits);
    assert!(!replaced);
    assert_eq!(kept, 1);
    assert_eq!(&fields["remembered_windows"], saved);
}

#[test]
fn shutdown_saves_live_and_never_seen_splits_with_or_without_a_fresh_apps_snapshot() {
    use model::environment::preference::base::read_field;
    use policy_host::remember::{at_shutdown, read, store};

    let h = Harness::new();
    let mut lp = h.policy_loop();
    let output = h.wire.inner.output.name();
    let splits = |fraction| {
        json!([
            {"output": output, "workspace": 1,
             "spec": {"layout": "split", "fraction": fraction, "fill": false}},
            {"output": "testkit-1", "workspace": 1,
             "spec": {"layout": "split", "fraction": 0.4, "fill": false}}
        ])
    };
    let open = json!({"example.term": [{"workspace": 1, "placement": "tiled", "slot": "left"}]});
    let (fields, _, _) = policy_host::remember::snapshot_fields(open, json!({}), 42, json!([]));
    let windows = fields["remembered_windows"].clone();
    store(windows.clone()).unwrap();

    let (comp, space) = lp.inner.comp_space_mut();
    comp.restore_tile_splits(&splits(0.7));
    assert_eq!(space.outputs().count(), 1);
    geometry::refresh_usable(comp, space, &[]);
    at_shutdown(&lp).unwrap();
    assert_eq!(read(), windows);
    assert_eq!(read_field("remembered_tile_splits"), Some(splits(0.7)));

    lp.inner.comp.places_saved = Some(Instant::now());
    let (comp, space) = lp.inner.comp_space_mut();
    geometry::tiles_split(
        comp,
        space,
        Some(&output),
        Some(1),
        comp_model::tiling::SplitSpec::parse(&json!({"fraction": 0.6})).unwrap(),
    )
    .unwrap();
    at_shutdown(&lp).unwrap();
    assert_eq!(read(), windows);
    assert_eq!(read_field("remembered_tile_splits"), Some(splits(0.6)));
}

#[test]
fn split_restore_waits_for_staggered_discovery_and_retires_known_removals() {
    use comp_model::observation::ObservationRecord;
    use comp_model::tiling::SplitSpec;

    let mut h = Harness::two_outputs();
    let host = &mut h.wire.inner;
    let output = host.output.name();
    let late = host
        .space
        .state
        .outputs()
        .find(|output| output.name() == "testkit-1")
        .unwrap()
        .clone();
    host.space.state.unmap_output(&late);
    host.other_space.state.unmap_output(&late);
    let late_name = late.name();
    let row = |name: &str, spec| json!({"output": name, "workspace": 1, "spec": spec});
    let spec = json!({"fraction": 0.7});
    let long_name = "x".repeat(257);
    let mut rows = vec![
        row(&output, spec.clone()),
        row(&output, json!({"fraction": 0.6})),
        row(&late_name, json!({"fraction": 0.3})),
        row("bad-spec", json!({"fraction": 0.6, "extra": true})),
        row("bad\nname", spec.clone()),
        row(&long_name, spec.clone()),
        row(" ", spec.clone()),
    ];
    rows.extend((0..256).map(|i| row(&format!("missing-{i}"), spec.clone())));
    host.comp.restore_tile_splits(&json!(rows));
    let saved = host.comp.saved_tile_splits();
    let saved = saved.as_array().unwrap();
    assert_eq!(saved.len(), 251);
    assert!(saved.iter().all(|r| {
        r["output"] == output
            || r["output"] == late_name
            || r["output"].as_str().unwrap().starts_with("missing-")
    }));
    assert_eq!(host.comp.tile_spec(&output, 1).body()["fraction"], 0.7);
    geometry::refresh_usable(&mut host.comp, &mut host.space.state, &[]);
    assert_eq!(host.comp.observe_tiles(&host.space.state, false).len(), 1);

    host.space.state.map_output(&late, (1920, 0));
    geometry::refresh_usable(&mut host.comp, &mut host.space.state, &[]);
    let comp_model::ControlReply::Body(layout) =
        geometry::tiles_get(&host.comp, &host.space.state, Some(&late_name), Some(1))
    else {
        panic!("late output has no layout");
    };
    assert_eq!(layout["spec"]["fraction"], 0.3);
    assert_eq!(host.comp.observe_tiles(&host.space.state, false).len(), 1);

    host.space.state.unmap_output(&late);
    geometry::refresh_usable(&mut host.comp, &mut host.space.state, &[]);
    let saved = host.comp.saved_tile_splits();
    assert!(
        saved
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["output"] != late_name)
    );
    assert_eq!(host.comp.tile_spec(&late_name, 1), SplitSpec::default());
    let events = host.comp.observe_tiles(&host.space.state, false);
    let [ObservationRecord::TilesChanged { payload, .. }] = events.as_slice() else {
        panic!("expected one removal observation");
    };
    assert_eq!(
        *payload,
        json!({"output": "o_testkit_1", "workspace": 1,
               "spec": SplitSpec::default().body(), "windows": []})
    );
}

#[test]
fn split_snapshot_prefers_usable_outputs_at_the_row_limit() {
    let mut h = Harness::new();
    let host = &mut h.wire.inner;
    let output = host.output.name();
    let rows: Vec<_> = (0..256)
        .map(|i| {
            json!({"output": format!("pending-{i:03}"), "workspace": 1,
                        "spec": {"fraction": 0.4}})
        })
        .collect();
    host.comp.restore_tile_splits(&json!(rows));
    geometry::refresh_usable(&mut host.comp, &mut host.space.state, &[]);
    geometry::tiles_split(
        &mut host.comp,
        &host.space.state,
        Some(&output),
        Some(1),
        comp_model::tiling::SplitSpec::parse(&json!({"fraction": 0.6})).unwrap(),
    )
    .unwrap();
    let saved = host.comp.saved_tile_splits();
    assert_eq!(saved.as_array().unwrap().len(), 256);
    assert_eq!(saved[0]["output"], output);
    assert_eq!(saved[0]["spec"]["fraction"], 0.6);
    assert_eq!(saved[1]["output"], "pending-000");
}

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
