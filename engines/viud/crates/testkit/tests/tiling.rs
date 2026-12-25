// SPDX-License-Identifier: MIT OR Apache-2.0
//! Parsed Bus commands and real Super key edges drive the shared executor.

use comp_model::reply::ControlReply;
use comp_model::request::{Request, WindowOp, classify};
use policy::bindings::BindingAction;
use policy_host::geometry;
use serde_json::{Value, json};
use smithay::desktop::Window;
use surfaces::SurfaceId;
use testkit::Harness;
use world::camera::transform::translate::slot;
use world::comp::Placement;
use world::window::interface::record::window::LoopWindow;

fn fixture() -> (
    Harness,
    SurfaceId,
    u64,
    Window,
    wayland_client::protocol::wl_surface::WlSurface,
    wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel,
) {
    let mut h = Harness::new();
    let (surface, _, top) = h.mapped_toplevel(640, 480);
    let id = h
        .comp()
        .registry
        .id_for_handle(&h.handle_of(&surface))
        .unwrap();
    let generation = h.comp().registry.get(id).unwrap().generation();
    let window = h.wire.inner.space.state.elements().next().unwrap().clone();
    h.wire
        .inner
        .space
        .state
        .map_element(window.clone(), (123, 87), false);
    slot::set_expected_size(&window, (640, 480).into());
    (h, id, generation, window, surface, top)
}

/// The production host resolves the owning world; this fixture has one Space.
fn command(h: &mut Harness, window: &Window, name: &str, body: Value) -> Value {
    let op = match classify(name, &body, false) {
        Ok(Request::Window(op)) => op,
        Err((_, body)) => return serde_json::from_str(&body).unwrap(),
        _ => panic!("not a window operation: {name}"),
    };
    operation(h, window, op)
}

fn operation(h: &mut Harness, window: &Window, op: WindowOp) -> Value {
    use dispatcher::wire::trait_::wire_trait::WireTrait;
    if let WindowOp::State {
        state: comp_model::request::WindowState::Fullscreen,
        enabled,
        ..
    } = op
    {
        h.wire.inner.fullscreen_request(window.clone(), enabled);
        h.service_lifecycle();
        h.roundtrip();
        return json!({});
    }
    let host = &mut h.wire.inner;
    let reply = match op {
        WindowOp::PlaceAs {
            id,
            generation,
            placement,
            output,
        } => geometry::place_as(
            &mut host.comp,
            &mut host.space.state,
            window,
            id,
            generation,
            placement,
            output.as_deref(),
        ),
        WindowOp::TileKey {
            id,
            generation,
            direction,
        } => geometry::tile_key(
            &mut host.comp,
            &mut host.space.state,
            window,
            id,
            generation,
            direction,
        ),
        WindowOp::TilesGet { output, workspace } => {
            geometry::tiles_get(&host.comp, &host.space.state, output.as_deref(), workspace)
        }
        WindowOp::TilesSplit {
            output,
            workspace,
            spec,
        } => {
            match geometry::tiles_split(
                &mut host.comp,
                &host.space.state,
                output.as_deref(),
                workspace,
                spec,
            ) {
                Ok(()) => {
                    geometry::tiles_get(&host.comp, &host.space.state, output.as_deref(), workspace)
                }
                Err(reply) => reply,
            }
        }
        WindowOp::Minimize { id, generation } => {
            let (reply, effects) =
                policy::window::set_minimized(&mut host.comp.registry, id, generation, true)
                    .unwrap();
            assert!(effects.contains(&policy::Effect::Minimize(SurfaceId(id))));
            host.comp.note_minimized(SurfaceId(id), true);
            reply
        }
        WindowOp::Restore { target, activate } => {
            let (id, generation) = target.unwrap_or_else(|| {
                let id = host.comp.lifo_restore_candidate().unwrap();
                (id.0, host.comp.registry.get(id).unwrap().generation())
            });
            let (reply, effects) =
                policy::window::restore(&mut host.comp.registry, id, generation, activate).unwrap();
            for effect in effects {
                match effect {
                    policy::Effect::Restore(id) | policy::Effect::Unminimize(id) => {
                        host.comp.note_minimized(id, false);
                    }
                    policy::Effect::MarkDirty { .. } => {}
                    _ => panic!("unexpected un-minimise effect: {effect:?}"),
                }
            }
            reply
        }
        _ => panic!("unexpected operation: {op:?}"),
    };
    reply.wire_json()
}

fn restore_focused(h: &mut Harness, id: SurfaceId, generation: u64, window: &Window) {
    if let Some(op) = geometry::restore_focused_op(h.comp(), id, generation, window) {
        operation(h, window, op);
    }
}

fn second_window(
    h: &mut Harness,
) -> (
    SurfaceId,
    u64,
    Window,
    wayland_client::protocol::wl_surface::WlSurface,
) {
    use dispatcher::wire::trait_::surface_event::SurfaceHandle;
    let (surface, _, _) = h.mapped_toplevel(640, 480);
    let handle = h.handle_of(&surface);
    let id = h.comp().registry.id_for_handle(&handle).unwrap();
    let generation = h.comp().registry.get(id).unwrap().generation();
    let window = h
        .wire
        .inner
        .space
        .state
        .elements()
        .find(|window| SurfaceHandle::of_window(window).as_ref() == Some(&handle))
        .unwrap()
        .clone();
    (id, generation, window, surface)
}

fn tile_events(h: &Harness) -> Vec<Value> {
    use comp_model::observation::ObservationRecord;
    h.comp()
        .take_placement_events()
        .into_iter()
        .filter_map(|record| match record {
            ObservationRecord::TilesChanged { payload, .. } => Some(payload),
            _ => None,
        })
        .collect()
}

fn refresh_tiles(h: &mut Harness, windows: &[(SurfaceId, Window)]) {
    let host = &mut h.wire.inner;
    geometry::refresh_usable(&mut host.comp, &mut host.space.state, windows);
}

#[test]
fn aspect_split_reflows_and_emits_only_changed_tiles() {
    let (mut h, left, left_generation, left_window, left_surface, left_top) = fixture();
    let (right, right_generation, right_window, _) = second_window(&mut h);
    let windows = [(left, left_window.clone()), (right, right_window.clone())];
    let split = |fill| {
        json!({"output":"testkit-0", "workspace":1,
        "spec":{"slot":"right","aspect":0.45,"fill":fill}})
    };
    for (id, generation, window, slot) in [
        (left, left_generation, &left_window, "left"),
        (right, right_generation, &right_window, "right"),
    ] {
        assert_eq!(
            command(
                &mut h,
                window,
                "comp.window.place_as",
                json!({
                    "id":id.0, "generation":generation, "placement":"tiled", "slot":slot
                })
            )["placement"],
            slot
        );
    }
    let spec = command(&mut h, &right_window, "comp.tiles.split", split(true))["spec"].clone();
    assert_eq!(
        spec,
        json!({"slot":"right","aspect":0.45,"fill":true,"layout":"split"})
    );
    refresh_tiles(&mut h, &windows);
    let events = tile_events(&h);
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0],
        json!({
            "output":"o_testkit_0", "workspace":1, "spec":spec,
            "windows":[
                {"id":left.0,"slot":"left","rect":{"x":0,"y":0,"width":1434,"height":1080}},
                {"id":right.0,"slot":"right","rect":{"x":1434,"y":0,"width":486,"height":1080}}
            ]
        })
    );
    command(&mut h, &right_window, "comp.tiles.split", split(true));
    refresh_tiles(&mut h, &windows);
    assert!(
        tile_events(&h).is_empty(),
        "repeating a split must not emit a delta"
    );
    let target = json!({"id":left.0,"generation":left_generation});
    for fill in [true, false] {
        command(&mut h, &right_window, "comp.tiles.split", split(fill));
        refresh_tiles(&mut h, &windows);
        assert_eq!(tile_events(&h).len(), usize::from(!fill));
        command(&mut h, &left_window, "comp.window.minimize", target.clone());
        refresh_tiles(&mut h, &windows);
        let events = tile_events(&h);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["windows"].as_array().unwrap().len(), 1);
        assert_eq!(
            events[0]["windows"][0]["rect"]["width"],
            if fill { 1920 } else { 486 }
        );
        command(&mut h, &left_window, "comp.window.restore", target.clone());
        refresh_tiles(&mut h, &windows);
        let events = tile_events(&h);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["windows"][1]["rect"]["width"], 486);
    }
    left_top.set_min_size(600, 0);
    h.client.commit(&left_surface);
    h.roundtrip();
    let too_narrow = command(
        &mut h,
        &right_window,
        "comp.tiles.split",
        json!({
            "spec":{"slot":"right","px":1500}
        }),
    );
    assert_eq!(too_narrow["error"], "split_too_narrow");
    assert!(too_narrow["hint"].as_str().unwrap().contains("fraction"));

    h.wire.inner.comp.reserved.insert(
        "testkit-0".into(),
        world::comp::usable::Reserved {
            bottom: 77,
            ..Default::default()
        },
    );
    refresh_tiles(&mut h, &windows);
    let events = tile_events(&h);
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0]["windows"][1]["rect"],
        json!({"x":1468,"y":0,"width":452,"height":1003})
    );
    refresh_tiles(&mut h, &windows);
    assert!(tile_events(&h).is_empty());
}

#[test]
fn hidden_title_bars_remove_the_tile_gap() {
    use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
    let (mut h, left, _, left_window, left_surface, _) = fixture();
    let (right, _, right_window, right_surface) = second_window(&mut h);
    let windows = [(left, left_window.clone()), (right, right_window.clone())];
    // An SSD mode supplies a title bar. Keep chrome metrics out of this test
    // so the content rectangles measure the tile gap directly.
    for (window, surface) in [
        (&left_window, &left_surface),
        (&right_window, &right_surface),
    ] {
        let top = window.toplevel().unwrap();
        top.with_pending_state(|state| {
            state.decoration_mode = Some(Mode::ServerSide);
        });
        top.send_configure();
        h.roundtrip();
        h.client.commit(surface);
        h.roundtrip();
    }
    h.wire.inner.comp.set_tile_gap(9);
    for (id, window, tile) in [
        (left, &left_window, world::comp::TileSlot::Left),
        (right, &right_window, world::comp::TileSlot::Right),
    ] {
        let host = &mut h.wire.inner;
        geometry::set_placement(
            &mut host.comp,
            &mut host.space.state,
            id,
            window,
            Placement::Tiled {
                slot: tile,
                output: "testkit-0".into(),
            },
        );
    }
    for (show, gap) in [(true, 9), (false, 0)] {
        for (_, window) in &windows {
            decor::title_bar::set_person(window, show);
            assert_eq!(decor::title_bar::hidden(window), !show);
        }
        refresh_tiles(&mut h, &windows);
        let space = &h.wire.inner.space.state;
        let left_end = space.element_location(&left_window).unwrap().x
            + slot::decided_size(&left_window).unwrap().w;
        let right_start = space.element_location(&right_window).unwrap().x;
        assert_eq!(right_start - left_end, gap);
        assert_eq!(space.element_location(&left_window).unwrap().x, 0);
        assert_eq!(
            right_start + slot::decided_size(&right_window).unwrap().w,
            1920
        );
    }
}

#[test]
fn bus_restore_only_unminimises_constrained_and_fullscreen_windows() {
    use dispatcher::wire::trait_::wire_trait::WireTrait;
    for placement in ["maximized", "tiled"] {
        for fullscreen in [false, true] {
            for activate in [false, true] {
                let (mut h, id, generation, window, _, _) = fixture();
                let target = json!({"id":id.0,"generation":generation});
                let mut placement_args =
                    json!({"id":id.0,"generation":generation,"placement":placement});
                if placement == "tiled" {
                    placement_args["slot"] = json!("left");
                }
                command(&mut h, &window, "comp.window.place_as", placement_args);
                if fullscreen {
                    h.wire.inner.fullscreen_request(window.clone(), true);
                    h.service_lifecycle();
                    h.roundtrip();
                }
                let before = h.comp().placement(id);
                let float = h.comp().float_geometry(id);
                let location = h.wire.inner.space.state.element_location(&window);
                let size = slot::decided_size(&window);
                h.comp().take_placement_events();
                command(&mut h, &window, "comp.window.minimize", target.clone());
                assert!(h.comp().hidden_id(id));
                let reply = command(
                    &mut h,
                    &window,
                    "comp.window.restore",
                    json!({"id":id.0,"generation":generation,"activate":activate}),
                );
                assert_eq!(reply["changed"], true);
                assert_eq!(reply["minimized"], false);
                assert!(!h.comp().hidden_id(id));
                assert_eq!(h.comp().placement(id), before);
                assert_eq!(h.comp().float_geometry(id), float);
                assert_eq!(window.is_fullscreen(), fullscreen);
                assert_eq!(h.wire.inner.space.state.element_location(&window), location);
                assert_eq!(slot::decided_size(&window), size);
                assert!(h.comp().take_placement_events().is_empty());
                let again = command(&mut h, &window, "comp.window.restore", target);
                assert_eq!(again["changed"], false);
                assert_eq!(h.comp().placement(id), before);
            }
        }
    }
}

#[test]
fn super_shift_m_keeps_lifo_order_and_constrained_placement() {
    let (mut h, a, generation, first, surface, _) = fixture();
    command(
        &mut h,
        &first,
        "comp.window.place_as",
        json!({"id":a.0,"generation":generation,"placement":"maximized"}),
    );
    let (second_surface, _, _) = h.mapped_toplevel(320, 240);
    let b = h
        .comp()
        .registry
        .id_for_handle(&h.handle_of(&second_surface))
        .unwrap();
    let generation_b = h.comp().registry.get(b).unwrap().generation();
    let second = h
        .wire
        .inner
        .space
        .state
        .elements()
        .find(|w| **w != first)
        .unwrap()
        .clone();
    command(
        &mut h,
        &second,
        "comp.window.place_as",
        json!({"id":b.0,"generation":generation_b,"placement":"tiled","slot":"right"}),
    );
    let before = [h.comp().placement(a), h.comp().placement(b)];
    for (id, generation, window) in [(a, generation, &first), (b, generation_b, &second)] {
        command(
            &mut h,
            window,
            "comp.window.minimize",
            json!({"id":id.0,"generation":generation}),
        );
    }
    h.wire.inner.comp.bindings.ensure("headless");
    h.focus_keyboard(&surface);
    for (expected, window) in [(b, &second), (a, &first)] {
        h.key(125 + 8, true, false); // Left Super
        h.key(42 + 8, true, false); // Left Shift
        assert!(h.key(50 + 8, true, false)); // M
        assert!(h.key(50 + 8, false, false));
        h.key(42 + 8, false, false);
        h.key(125 + 8, false, false);
        assert_eq!(
            h.wire.inner.comp.bindings.take_pending(),
            [BindingAction::RestoreMostRecentlyMinimized]
        );
        let reply = command(&mut h, window, "comp.window.restore", json!({}));
        assert_eq!(reply["id"], expected.0);
        assert!(!h.comp().hidden_id(expected));
        assert_eq!([h.comp().placement(a), h.comp().placement(b)], before);
    }
    assert!(h.comp().lifo_restore_candidate().is_none());
}

#[test]
fn bus_placement_slots_saved_geometry_topics_and_query() {
    let (mut h, id, generation, window, _, _) = fixture();
    h.wire.inner.comp.tiling.edge_tiling = false; // keys and Bus remain enabled
    assert!(h.comp().float_snapshot(id).is_none());
    for tile in world::comp::TileSlot::ALL {
        let body = json!({"id": id.0, "generation": generation, "placement": "tiled", "slot": tile.name()});
        let reply = command(&mut h, &window, "comp.window.place_as", body.clone());
        assert_eq!(reply["placement"], tile.name());
        assert_eq!(reply["maximized"], false);
        assert_eq!(reply["changed"], true);
        assert_eq!(
            reply["float_geometry"],
            json!({"x":123,"y":87,"w":640,"h":480,"output":"o_testkit_0"})
        );
        let events = h.comp().take_placement_events();
        assert_eq!(events.len(), 1);
        let event = events[0].clone().with_event_seq(19);
        assert_eq!(event.topic_suffix(), "window.placement.changed");
        let wire: Value = serde_json::from_str(&event.wire().body).unwrap();
        assert_eq!(
            wire,
            json!({"id":id.0,"generation":generation,"placement":tile.name(),"output":"o_testkit_0","event_seq":19})
        );
        assert_eq!(
            command(&mut h, &window, "comp.window.place_as", body)["changed"],
            false
        );
        assert!(h.comp().take_placement_events().is_empty());
        let query = command(
            &mut h,
            &window,
            "comp.tiles.get",
            json!({"output":"testkit-0"}),
        );
        assert_eq!(query["split"], json!({"x":0.5,"y":0.5}));
        assert_eq!(
            query["slots"][tile.name()],
            json!([{"id":id.0,"generation":generation}])
        );
        let other = command(
            &mut h,
            &window,
            "comp.tiles.get",
            json!({"output":"o_testkit_0", "workspace":2}),
        );
        assert_eq!(other["slots"][tile.name()], json!([]));
    }
    let saved = h.comp().float_geometry(id);
    let reply = command(
        &mut h,
        &window,
        "comp.window.place_as",
        json!({"id":id.0,"generation":generation,"placement":"maximized"}),
    );
    assert_eq!(reply["maximized"], true);
    assert_eq!(h.comp().float_geometry(id), saved);
    let reply = command(
        &mut h,
        &window,
        "comp.window.tile_key",
        json!({"id":id.0,"generation":generation,"direction":"up"}),
    );
    assert_eq!(reply["placement"], "top");
    assert_eq!(h.comp().float_geometry(id), saved);
    let host = &mut h.wire.inner;
    // comp.window.unmaximize uses this same executor, including from a tile.
    geometry::set_maximized(&mut host.comp, &mut host.space.state, id, &window, false);
    assert_eq!(host.comp.placement(id), Placement::Floating);
    assert_eq!(
        host.space.state.element_location(&window),
        Some((123, 87).into())
    );
    assert_eq!(slot::decided_size(&window), Some((640, 480).into()));
    assert_eq!(host.comp.float_geometry(id), saved);
    assert_eq!(
        command(
            &mut h,
            &window,
            "comp.window.place_as",
            json!({"id":id.0,"generation":generation,"placement":"floating"})
        )["changed"],
        false
    );
}

#[test]
fn placement_refusals_leave_geometry_and_float_record_untouched() {
    let (mut h, id, generation, window, surface, top) = fixture();
    // Client-owned min/max hints reach the real protocol cache.
    top.set_min_size(640, 480);
    top.set_max_size(640, 480);
    h.client.commit(&surface);
    h.roundtrip();
    for (placement, error) in [("tiled", "not_resizable"), ("maximized", "not_maximizable")] {
        let mut body = json!({"id":id.0,"generation":generation,"placement":placement});
        if placement == "tiled" {
            body["slot"] = json!("left");
        }
        assert_eq!(
            command(&mut h, &window, "comp.window.place_as", body)["error"],
            error
        );
    }
    for (name, body, expected) in [
        (
            "comp.window.place_as",
            json!({"id":id.0,"generation":generation,"placement":"tiled"}),
            "invalid_argument",
        ),
        (
            "comp.window.place_as",
            json!({"id":id.0,"generation":generation,"placement":"floating","output":"absent"}),
            "unknown_output",
        ),
        (
            "comp.window.tile_key",
            json!({"id":id.0,"generation":generation,"direction":"up"}),
            "not_resizable",
        ),
        (
            "comp.tiles.get",
            json!({"output":"absent"}),
            "unknown_output",
        ),
        (
            "comp.tiles.get",
            json!({"workspace":999}),
            "invalid_argument",
        ),
    ] {
        assert_eq!(command(&mut h, &window, name, body)["error"], expected);
    }
    assert!(h.comp().float_geometry(id).is_none());
    assert!(h.comp().take_placement_events().is_empty());
    assert_eq!(
        h.wire.inner.space.state.element_location(&window),
        Some((123, 87).into())
    );
    top.set_min_size(0, 0);
    top.set_max_size(800, 600);
    h.client.commit(&surface);
    h.roundtrip();
    assert_eq!(
        command(
            &mut h,
            &window,
            "comp.window.place_as",
            json!({"id":id.0,"generation":generation,"placement":"maximized"})
        )["error"],
        "not_maximizable"
    );
    top.set_max_size(0, 0);
    h.client.commit(&surface);
    h.roundtrip();
    for name in ["comp.window.place_as", "comp.window.tile_key"] {
        let mut body = json!({"id":id.0,"generation":generation+1});
        if name.ends_with("place_as") {
            body["placement"] = json!("floating");
        } else {
            body["direction"] = json!("left");
        }
        assert!(command(&mut h, &window, name, body).get("error").is_some());
    }
    use dispatcher::wire::trait_::wire_trait::WireTrait;
    h.wire.inner.fullscreen_request(window.clone(), true);
    h.service_lifecycle();
    for name in ["comp.window.place_as", "comp.window.tile_key"] {
        let mut body = json!({"id":id.0,"generation":generation});
        if name.ends_with("place_as") {
            body["placement"] = json!("floating");
        } else {
            body["direction"] = json!("left");
        }
        assert_eq!(
            command(&mut h, &window, name, body)["error"],
            "invalid_state"
        );
    }
    assert!(h.comp().float_geometry(id).is_none());
}

#[test]
fn tile_key_crosses_to_mirrored_slot_and_stops_at_outer_edge() {
    use smithay::output::{Output, PhysicalProperties, Subpixel};
    let (mut h, id, generation, window, _, _) = fixture();
    let output = Output::new(
        "east".into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "test".into(),
            model: "test".into(),
            serial_number: String::new(),
        },
    );
    output.change_current_state(h.wire.inner.output.current_mode(), None, None, None);
    h.wire.inner.space.state.map_output(&output, (1920, 0));
    let body = |direction| json!({"id":id.0,"generation":generation,"direction":direction});
    assert_eq!(
        command(&mut h, &window, "comp.window.tile_key", body("right"))["placement"],
        "right"
    );
    let saved = h.comp().float_geometry(id);
    let crossed = command(&mut h, &window, "comp.window.tile_key", body("right"));
    assert_eq!(crossed["placement"], "left");
    assert_eq!(crossed["output"], "o_east");
    assert_eq!(h.comp().float_geometry(id), saved);
    command(&mut h, &window, "comp.window.tile_key", body("right"));
    h.comp().take_placement_events();
    assert_eq!(
        command(&mut h, &window, "comp.window.tile_key", body("right"))["changed"],
        false
    );
    assert!(h.comp().take_placement_events().is_empty());
}

#[test]
fn real_super_key_injection_tiles_then_restores_and_toggles_maximize() {
    let (mut h, id, generation, window, surface, _) = fixture();
    h.wire.inner.comp.bindings.ensure("headless");
    h.focus_keyboard(&surface);
    // XKB keycodes: evdev + 8. These are real Left Super chords, never RCtrl.
    for (code, expected) in [
        (105 + 8, "left"),
        (103 + 8, "top_left"),
        (14 + 8, "floating"),
        (104 + 8, "maximized"),
        (104 + 8, "floating"),
    ] {
        h.key(125 + 8, true, false);
        assert!(h.key(code, true, false));
        assert!(h.key(code, false, false));
        h.key(125 + 8, false, false);
        let actions = h.wire.inner.comp.bindings.take_pending();
        assert_eq!(actions.len(), 1);
        let host = &mut h.wire.inner;
        match actions[0] {
            BindingAction::TileFocused(direction) => {
                geometry::tile_key(
                    &mut host.comp,
                    &mut host.space.state,
                    &window,
                    id.0,
                    generation,
                    direction,
                );
            }
            BindingAction::RestoreFocused => {
                if let Some(op) = geometry::restore_focused_op(&host.comp, id, generation, &window)
                {
                    operation(&mut h, &window, op);
                }
            }
            BindingAction::ToggleMaximizeFocused => {
                let enabled = !host.comp.placement(id).maximized();
                geometry::place_as(
                    &mut host.comp,
                    &mut host.space.state,
                    &window,
                    id.0,
                    generation,
                    if enabled {
                        comp_model::request::PlacementKind::Maximized
                    } else {
                        comp_model::request::PlacementKind::Floating
                    },
                    None,
                );
            }
            _ => panic!("unexpected binding"),
        }
        let host = &h.wire.inner;
        assert_eq!(host.comp.placement(id).name(), expected);
        if expected == "floating" {
            assert_eq!(
                host.space.state.element_location(&window),
                Some((123, 87).into())
            );
            assert_eq!(slot::decided_size(&window), Some((640, 480).into()));
        }
    }
}

#[test]
fn restore_exits_fullscreen_before_untiling_and_unmaximize_keeps_the_float() {
    use dispatcher::wire::trait_::wire_trait::WireTrait;
    let (mut h, id, generation, window, _, _) = fixture();
    command(
        &mut h,
        &window,
        "comp.window.place_as",
        json!({"id":id.0,"generation":generation,"placement":"tiled","slot":"bottom_right"}),
    );
    let saved = h.comp().float_geometry(id);
    h.wire.inner.fullscreen_request(window.clone(), true);
    h.service_lifecycle();
    assert!(matches!(
        geometry::restore_focused_op(h.comp(), id, generation, &window),
        Some(WindowOp::State {
            state: comp_model::request::WindowState::Fullscreen,
            enabled: false,
            ..
        })
    ));
    restore_focused(&mut h, id, generation, &window);
    assert!(!window.is_fullscreen());
    assert_eq!(h.comp().placement(id).name(), "bottom_right");
    restore_focused(&mut h, id, generation, &window);
    let host = &mut h.wire.inner;
    assert_eq!(host.comp.placement(id), Placement::Floating);
    assert_eq!(host.comp.float_geometry(id), saved);
    assert_eq!(
        host.space.state.element_location(&window),
        Some((123, 87).into())
    );
    geometry::set_maximized(&mut host.comp, &mut host.space.state, id, &window, true);
    geometry::set_maximized(&mut host.comp, &mut host.space.state, id, &window, false);
    assert!(geometry::restore_focused_op(&host.comp, id, generation, &window).is_none());
    assert_eq!(host.comp.float_geometry(id), saved);
    assert_eq!(slot::decided_size(&window), Some((640, 480).into()));
    geometry::set_maximized(&mut host.comp, &mut host.space.state, id, &window, true);
    restore_focused(&mut h, id, generation, &window);
    assert_eq!(h.comp().placement(id), Placement::Floating);
    assert_eq!(h.comp().float_geometry(id), saved);
    assert_eq!(slot::decided_size(&window), Some((640, 480).into()));
}
