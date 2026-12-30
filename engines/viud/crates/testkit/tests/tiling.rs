// SPDX-License-Identifier: MIT OR Apache-2.0
//! Parsed Bus commands and real Super key edges drive the shared executor.

use comp_model::reply::ControlReply;
use comp_model::request::{Request, WindowOp, classify};
use comp_model::snapshot::{CompSnapshot, PortSnapshot, ReadScopes, dispatch_read};
use dispatcher::wayland::sessionlock::Phase;
use policy::bindings::BindingAction;
use policy_host::geometry;
use serde_json::{Value, json};
use smithay::desktop::Window;
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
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
    fixture_on(Harness::new())
}

fn fixture_on(
    mut h: Harness,
) -> (
    Harness,
    SurfaceId,
    u64,
    Window,
    wayland_client::protocol::wl_surface::WlSurface,
    wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel,
) {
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
    let (id, generation, window, surface, _) = additional_toplevel(h);
    (id, generation, window, surface)
}

fn additional_toplevel(
    h: &mut Harness,
) -> (
    SurfaceId,
    u64,
    Window,
    wayland_client::protocol::wl_surface::WlSurface,
    wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel,
) {
    use dispatcher::wire::trait_::surface_event::SurfaceHandle;
    let (surface, _, top) = h.mapped_toplevel(640, 480);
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
    (id, generation, window, surface, top)
}

fn tile_events(h: &mut Harness) -> Vec<Value> {
    use comp_model::observation::ObservationRecord;
    let locked = h.wire.state.session_lock.phase().active();
    let host = &mut h.wire.inner;
    host.comp
        .observe_tiles(&host.space.state, locked)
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

fn tile_left(h: &mut Harness, id: SurfaceId, generation: u64, window: &Window) {
    assert_eq!(
        command(
            h,
            window,
            "comp.window.place_as",
            json!({"id":id.0,"generation":generation,"placement":"tiled","slot":"left"})
        )["placement"],
        "left"
    );
}

#[test]
fn a_tile_closed_under_lock_is_reported_once_after_unlock() {
    let (mut h, id, generation, window, _, top) = fixture();
    tile_left(&mut h, id, generation, &window);
    refresh_tiles(&mut h, &[(id, window)]);
    let published = tile_events(&mut h);
    assert_eq!(published.len(), 1);
    assert_eq!(published[0]["windows"][0]["id"], id.0);

    let lock = h.client.lock_session();
    h.roundtrip();
    assert_eq!(h.wire.state.session_lock.phase(), Phase::Locking);
    top.destroy();
    h.roundtrip();
    h.service_lifecycle();
    assert_eq!(h.comp().placement(id), Placement::Floating);
    refresh_tiles(&mut h, &[]);
    assert!(
        tile_events(&mut h).is_empty(),
        "tiles changed under an accepted lock"
    );

    let session = &mut h.wire.state.session_lock;
    session.mark_built("testkit-0");
    session.mark_presented("testkit-0");
    assert!(session.confirm_if_presented(["testkit-0"]));
    h.roundtrip();
    lock.unlock_and_destroy();
    h.roundtrip();
    assert_eq!(h.wire.state.session_lock.phase(), Phase::Unlocked);
    refresh_tiles(&mut h, &[]);
    let mut expected = published[0].clone();
    expected["windows"] = json!([]);
    assert_eq!(tile_events(&mut h), [expected]);
    refresh_tiles(&mut h, &[]);
    assert!(tile_events(&mut h).is_empty());
}

#[test]
fn an_unchanged_tile_is_quiet_across_lock_and_unlock() {
    let (mut h, id, generation, window, _, _) = fixture();
    tile_left(&mut h, id, generation, &window);
    let windows = [(id, window)];
    refresh_tiles(&mut h, &windows);
    assert_eq!(tile_events(&mut h).len(), 1);

    let lock = h.client.lock_session();
    h.roundtrip();
    let session = &mut h.wire.state.session_lock;
    session.mark_built("testkit-0");
    session.mark_presented("testkit-0");
    assert!(session.confirm_if_presented(["testkit-0"]));
    h.roundtrip();
    refresh_tiles(&mut h, &windows);
    assert!(tile_events(&mut h).is_empty());

    lock.unlock_and_destroy();
    h.roundtrip();
    assert_eq!(h.wire.state.session_lock.phase(), Phase::Unlocked);
    refresh_tiles(&mut h, &windows);
    assert!(tile_events(&mut h).is_empty());
}

#[test]
fn client_split_hugs_the_reply_without_requesting_another_resize() {
    let (mut h, right, generation, phone, surface, _) = fixture();
    let (left, left_generation, term, _, term_top) = additional_toplevel(&mut h);
    let windows = [(left, term.clone()), (right, phone.clone())];
    h.client.attach(&surface, 180, 400);
    h.roundtrip();
    tile_left(&mut h, left, left_generation, &term);
    command(
        &mut h,
        &phone,
        "comp.window.place_as",
        json!({"id":right.0,"generation":generation,"placement":"tiled","slot":"right"}),
    );
    let split = json!({"spec":{"slot":"right","aspect":"client","fill":true}});
    let reply = command(&mut h, &phone, "comp.tiles.split", split.clone());
    assert_eq!(reply["spec"]["aspect"], "client");
    refresh_tiles(&mut h, &windows);
    h.roundtrip();
    assert_eq!(slot::decided_size(&phone), Some((486, 1080).into()));
    assert_eq!(slot::decided_size(&term), Some((1434, 1080).into()));
    assert_eq!(tile_events(&mut h).len(), 1);
    let configures = |h: &Harness| h.client.state.toplevel_configures.len();
    let count = configures(&h);
    for expected in [1, 0] {
        h.client.attach(&surface, 484, 1078);
        h.roundtrip();
        refresh_tiles(&mut h, &windows);
        h.roundtrip();
        assert_eq!(tile_events(&mut h).len(), expected);
        // The first reply reconfigures only the neighbour. Repaints are quiet
        // for both toplevels.
        assert_eq!(configures(&h), count + 1);
        assert_eq!(
            h.client.state.toplevel_configures[count].toplevel,
            testkit::client::protocol_id(&term_top)
        );
        assert_eq!(slot::decided_size(&phone), Some((484, 1078).into()));
        assert_eq!(slot::decided_size(&term), Some((1436, 1080).into()));
        assert_eq!(
            h.wire.inner.space.state.element_location(&phone),
            Some((1436, 0).into())
        );
        let view = command(&mut h, &phone, "comp.tiles.get", json!({}));
        assert_eq!(view["split"]["x"], 1436.0 / 1920.0);
        assert_eq!(view["spec"], reply["spec"]);
    }
    command(&mut h, &phone, "comp.tiles.split", split);
    refresh_tiles(&mut h, &windows);
    assert!(tile_events(&mut h).is_empty());
    h.wire.inner.comp.reserved.insert(
        "testkit-0".into(),
        world::comp::usable::Reserved {
            top: 541,
            ..Default::default()
        },
    );
    refresh_tiles(&mut h, &windows);
    assert_eq!(slot::decided_size(&phone), Some((242, 539).into()));
    assert_eq!(tile_events(&mut h).len(), 1);
}

#[test]
fn client_split_keeps_the_seam_when_every_reply_is_one_pixel_wider() {
    check_wider_replies(1, 0);
}

#[test]
fn client_split_stops_chasing_two_pixel_overshoots() {
    check_wider_replies(2, 3);
}

fn check_wider_replies(extra: i32, settle: usize) {
    use testkit::client::protocol_id;

    let (mut h, right, generation, phone, surface, top) = fixture();
    let (left, left_generation, term, _) = second_window(&mut h);
    let windows = [(left, term.clone()), (right, phone.clone())];
    h.client.attach(&surface, 180, 400);
    h.roundtrip();
    tile_left(&mut h, left, left_generation, &term);
    command(
        &mut h,
        &phone,
        "comp.window.place_as",
        json!({"id":right.0,"generation":generation,"placement":"tiled","slot":"right"}),
    );
    let before = command(
        &mut h,
        &phone,
        "comp.tiles.split",
        json!({"spec":{"slot":"right","aspect":"client","fill":true}}),
    );
    refresh_tiles(&mut h, &windows);
    h.roundtrip();
    assert_eq!(before["split"]["x"], 1434.0 / 1920.0);
    let mut count = h.client.state.toplevel_configures.len();
    let mut resting = before["split"].clone();
    for reply in 0..settle + 6 {
        let request = h
            .client
            .state
            .toplevel_configures
            .iter()
            .rfind(|event| event.toplevel == protocol_id(&top))
            .unwrap()
            .size;
        h.client.attach(&surface, request.0 + extra, request.1);
        h.roundtrip();
        refresh_tiles(&mut h, &windows);
        h.roundtrip();
        let view = command(&mut h, &phone, "comp.tiles.get", json!({}));
        if reply < settle {
            count = h.client.state.toplevel_configures.len();
            resting = view["split"].clone();
        } else {
            assert_eq!(view["split"], resting);
            assert_eq!(h.client.state.toplevel_configures.len(), count);
        }
    }
    if settle == 0 {
        assert_eq!(slot::decided_size(&phone), Some((486, 1080).into()));
    } else {
        h.wire.inner.comp.reserved.insert(
            "testkit-0".into(),
            world::comp::usable::Reserved {
                top: 540,
                ..Default::default()
            },
        );
        refresh_tiles(&mut h, &windows);
        let view = command(&mut h, &phone, "comp.tiles.get", json!({}));
        assert_ne!(view["split"], resting);
    }
}

#[test]
fn client_split_stops_chasing_alternating_sizes() {
    check_alternating_sizes(1);
}

/// The second frame of each size matches the configure that the first one
/// caused. That agreement must not buy the client another round.
#[test]
fn client_split_stops_chasing_alternating_sizes_with_repeated_frames() {
    check_alternating_sizes(2);
}

/// A client that takes any size answers a fill with the whole area. That says
/// nothing about its shape, so the seam is back when the neighbour is.
#[test]
fn client_split_keeps_its_shape_through_a_fill() {
    let (mut h, right, generation, video, surface, _) = fixture();
    let (left, left_generation, term, _) = second_window(&mut h);
    let windows = [(left, term.clone()), (right, video.clone())];
    h.client.attach(&surface, 180, 400);
    h.roundtrip();
    tile_left(&mut h, left, left_generation, &term);
    command(
        &mut h,
        &video,
        "comp.window.place_as",
        json!({"id":right.0,"generation":generation,"placement":"tiled","slot":"right"}),
    );
    command(
        &mut h,
        &video,
        "comp.tiles.split",
        json!({"spec":{"slot":"right","aspect":"client","fill":true}}),
    );
    refresh_tiles(&mut h, &windows);
    h.roundtrip();
    let target = json!({"id":left.0,"generation":left_generation});
    // The second answer is rounded up to a whole video block.
    for height in [1080, 1088] {
        command(&mut h, &term, "comp.window.minimize", target.clone());
        refresh_tiles(&mut h, &windows);
        h.roundtrip();
        assert_eq!(slot::decided_size(&video), Some((1920, 1080).into()));
        h.client.attach(&surface, 1920, height);
        h.roundtrip();
        refresh_tiles(&mut h, &windows);
        command(&mut h, &term, "comp.window.restore", target.clone());
        // The second refresh still finds the buffer of the fill.
        for _ in 0..2 {
            refresh_tiles(&mut h, &windows);
            h.roundtrip();
            assert_eq!(slot::decided_size(&video), Some((486, 1080).into()));
            h.wire.inner.comp.settings_changed("stack", "comp.window");
        }
        h.client.attach(&surface, 486, 1080);
        h.roundtrip();
        refresh_tiles(&mut h, &windows);
        let view = command(&mut h, &video, "comp.tiles.get", json!({}));
        assert_eq!(view["split"]["x"], 1434.0 / 1920.0);
    }
}

fn check_alternating_sizes(frames: usize) {
    let (mut h, right, generation, phone, surface, _) = fixture();
    let (left, other_generation, term, _) = second_window(&mut h);
    let windows = [(right, phone.clone()), (left, term.clone())];
    h.client.attach(&surface, 180, 400);
    h.roundtrip();
    tile_left(&mut h, left, other_generation, &term);
    command(
        &mut h,
        &phone,
        "comp.window.place_as",
        json!({"id":right.0,"generation":generation,"placement":"tiled","slot":"right"}),
    );
    command(
        &mut h,
        &phone,
        "comp.tiles.split",
        json!({"spec":{"slot":"right","aspect":"client"}}),
    );
    refresh_tiles(&mut h, &windows);
    h.roundtrip();
    let mut resting = Value::Null;
    let mut moved = Value::Null;
    let mut count = 0;
    for (reply, (w, hgt)) in [(450, 1000), (486, 1080)]
        .into_iter()
        .cycle()
        .take(10)
        .enumerate()
    {
        for _ in 0..frames {
            h.client.attach(&surface, w, hgt);
            h.roundtrip();
            refresh_tiles(&mut h, &windows);
            h.roundtrip();
        }
        let view = command(&mut h, &phone, "comp.tiles.get", json!({}));
        if reply == 0 {
            moved = view["split"].clone();
        }
        if reply < 4 {
            resting = view["split"].clone();
            count = h.client.state.toplevel_configures.len();
        } else {
            assert_eq!(view["split"], resting);
            assert_eq!(h.client.state.toplevel_configures.len(), count);
        }
    }
    assert_ne!(moved, resting, "the first size must move the seam");
}

#[test]
fn client_split_follows_three_rotations_after_confirmed_fits() {
    let (mut h, id, generation, phone, surface, _) = fixture();
    h.client.attach(&surface, 300, 400);
    h.roundtrip();
    tile_left(&mut h, id, generation, &phone);
    command(
        &mut h,
        &phone,
        "comp.tiles.split",
        json!({"spec":{"slot":"left","aspect":"client"}}),
    );
    let windows = [(id, phone.clone())];
    refresh_tiles(&mut h, &windows);
    h.roundtrip();
    for (w, hgt, expected) in [(400, 300, 1440), (300, 400, 810), (400, 300, 1440)] {
        h.client.attach(&surface, w, hgt);
        h.roundtrip();
        refresh_tiles(&mut h, &windows);
        let view = command(&mut h, &phone, "comp.tiles.get", json!({}));
        assert_eq!(view["split"]["x"], f64::from(expected) / 1920.0);
        assert_eq!(slot::decided_size(&phone), Some((expected, 1080).into()));
        h.roundtrip();
        h.client.attach(&surface, expected, 1080);
        h.roundtrip();
        refresh_tiles(&mut h, &windows);
    }
}

/// A phone mirror scales its native buffer and never commits the size it was
/// asked for, so no reply ever confirms a fit. Each shape is `(w, h)` with the
/// size the tile must get.
fn check_unconfirmed_shapes(slot: &str, axis: &str, shapes: [[(i32, i32); 2]; 2]) {
    let (mut h, id, generation, phone, surface, _) = fixture();
    h.client.attach(&surface, shapes[0][0].0, shapes[0][0].1);
    h.roundtrip();
    command(
        &mut h,
        &phone,
        "comp.window.place_as",
        json!({"id":id.0,"generation":generation,"placement":"tiled","slot":slot}),
    );
    command(
        &mut h,
        &phone,
        "comp.tiles.split",
        json!({"spec":{"slot":slot,"aspect":"client"}}),
    );
    let windows = [(id, phone.clone())];
    for [(w, hgt), fitted] in shapes.into_iter().cycle().take(8) {
        // A video repeats frames of one size between two turns.
        for _ in 0..2 {
            h.client.attach(&surface, w, hgt);
            h.roundtrip();
            refresh_tiles(&mut h, &windows);
            h.roundtrip();
        }
        assert_eq!(slot::decided_size(&phone), Some(fitted.into()));
        let view = command(&mut h, &phone, "comp.tiles.get", json!({}));
        let seam = if axis == "x" {
            f64::from(fitted.0) / 1920.0
        } else {
            f64::from(fitted.1) / 1080.0
        };
        assert_eq!(view["split"][axis], seam);
    }
}

#[test]
fn client_split_follows_every_rotation_without_a_confirmed_fit() {
    check_unconfirmed_shapes(
        "left",
        "x",
        [[(300, 400), (810, 1080)], [(400, 300), (1440, 1080)]],
    );
}

#[test]
fn client_split_follows_new_shapes_on_a_top_tile() {
    // Both are landscape: only the ratio says that the shape changed.
    check_unconfirmed_shapes(
        "top",
        "y",
        [[(1600, 400), (1920, 480)], [(1600, 600), (1920, 720)]],
    );
}

#[test]
fn client_split_follows_a_rotation_after_the_fit_is_pinned() {
    let (mut h, id, generation, phone, surface, _) = fixture();
    h.client.attach(&surface, 300, 400);
    h.roundtrip();
    tile_left(&mut h, id, generation, &phone);
    command(
        &mut h,
        &phone,
        "comp.tiles.split",
        json!({"spec":{"slot":"left","aspect":"client"}}),
    );
    let windows = [(id, phone.clone())];
    refresh_tiles(&mut h, &windows);
    h.roundtrip();
    // The overshoots use up the budget and pin the fit at 814. Both rotations
    // after that are followed.
    for (w, hgt, expected) in [
        (812, 1080, 812),
        (814, 1080, 814),
        (816, 1080, 814),
        (818, 1080, 814),
        (400, 300, 1440),
        (300, 400, 810),
    ] {
        h.client.attach(&surface, w, hgt);
        h.roundtrip();
        refresh_tiles(&mut h, &windows);
        h.roundtrip();
        assert_eq!(
            slot::decided_size(&phone),
            Some((expected, 1080).into()),
            "after a {w}x{hgt} buffer"
        );
    }
}

#[test]
fn pending_client_fit_survives_a_fullscreen_buffer_on_exit() {
    use world::window::interface::draw::fullscreen::fullscreen_set_in_space;

    let (mut h, id, generation, phone, surface, _) = fixture();
    tile_left(&mut h, id, generation, &phone);
    h.wire.inner.comp.restore_tile_splits(&json!([
        {"output":"testkit-0","workspace":1,"spec":{"slot":"left","aspect":"client"}}
    ]));
    let windows = [(id, phone.clone())];
    // At 600 px the 1920x1080 buffer has a valid seam of its own (1067 px),
    // so taking its ratio by mistake would show.
    h.wire.inner.comp.reserved.insert(
        "testkit-0".into(),
        world::comp::usable::Reserved {
            top: 480,
            ..Default::default()
        },
    );
    for enabled in [true, false] {
        let host = &mut h.wire.inner;
        assert!(fullscreen_set_in_space(
            &mut host.comp,
            &mut host.space.state,
            &phone,
            enabled,
            enabled.then_some(((0, 0).into(), (1920, 1080).into())),
            false,
        ));
        host.comp.settings_changed("stack", "comp.window");
        h.roundtrip();
        h.client.attach(&surface, 1920, 1080);
        h.roundtrip();
        refresh_tiles(&mut h, &windows);
    }
    let view = command(&mut h, &phone, "comp.tiles.get", json!({}));
    assert_eq!(view["split"]["x"], 0.5);
    h.client.attach(&surface, 180, 400);
    h.roundtrip();
    refresh_tiles(&mut h, &windows);
    assert_eq!(slot::decided_size(&phone), Some((270, 600).into()));
}

#[test]
fn client_fit_survives_a_fullscreen_buffer_on_exit() {
    use world::window::interface::draw::fullscreen::fullscreen_set_in_space;

    let (mut h, id, generation, phone, surface, _) = fixture();
    h.client.attach(&surface, 180, 400);
    h.roundtrip();
    tile_left(&mut h, id, generation, &phone);
    let before = command(
        &mut h,
        &phone,
        "comp.tiles.split",
        json!({"spec":{"slot":"left","aspect":"client"}}),
    );
    let windows = [(id, phone.clone())];
    refresh_tiles(&mut h, &windows);
    h.roundtrip();
    assert_eq!(slot::decided_size(&phone), Some((486, 1080).into()));
    h.client.attach(&surface, 484, 1078);
    h.roundtrip();
    refresh_tiles(&mut h, &windows);
    assert_eq!(slot::decided_size(&phone), Some((484, 1078).into()));

    for enabled in [true, false] {
        let host = &mut h.wire.inner;
        assert!(fullscreen_set_in_space(
            &mut host.comp,
            &mut host.space.state,
            &phone,
            enabled,
            enabled.then_some(((0, 0).into(), (1920, 1080).into())),
            false,
        ));
        host.comp.settings_changed("stack", "comp.window");
        h.roundtrip();
        // The exit ack can commit the fullscreen buffer before the tiled
        // redraw arrives.
        h.client.attach(&surface, 1920, 1080);
        h.roundtrip();
        refresh_tiles(&mut h, &windows);
    }
    assert_eq!(before["spec"]["aspect"], "client");
    assert_eq!(phone.geometry().size, (1920, 1080).into());
    assert_eq!(slot::decided_size(&phone), Some((484, 1078).into()));
    let view = command(&mut h, &phone, "comp.tiles.get", json!({}));
    assert_eq!(view["split"]["x"], 484.0 / 1920.0);
    h.roundtrip();
    assert_eq!(
        h.client.state.toplevel_configures.last().unwrap().size,
        (484, 1078)
    );
    h.client.attach(&surface, 484, 1078);
    h.roundtrip();
    refresh_tiles(&mut h, &windows);
    assert_eq!(slot::decided_size(&phone), Some((484, 1078).into()));
}

#[test]
fn client_growth_reserves_the_neighbours_minimum_and_recovers_from_zero_height() {
    use world::comp::usable::Reserved;

    let (mut h, left, generation, term, term_surface, top) = fixture();
    let (right, other_generation, phone, surface) = second_window(&mut h);
    let windows = [(left, term.clone()), (right, phone.clone())];
    top.set_min_size(640, 0);
    h.client.commit(&term_surface);
    h.client.attach(&surface, 180, 400);
    h.roundtrip();
    tile_left(&mut h, left, generation, &term);
    command(
        &mut h,
        &phone,
        "comp.window.place_as",
        json!({"id":right.0,"generation":other_generation,"placement":"tiled","slot":"right"}),
    );
    let reply = command(
        &mut h,
        &phone,
        "comp.tiles.split",
        json!({"spec":{"slot":"right","aspect":"client","fill":true}}),
    );
    assert_eq!(reply["spec"]["aspect"], "client");
    refresh_tiles(&mut h, &windows);
    assert_eq!(slot::decided_size(&phone), Some((486, 1080).into()));
    tile_events(&mut h);

    // A wider ratio first fits, then exceeds the neighbour's budget, then
    // exceeds the whole output. The last two share one realised seam.
    for (width, height, expected, events) in [
        (600, 720, 900, 1),
        (960, 720, 1280, 1),
        (1620, 726, 1280, 0),
    ] {
        h.client.attach(&surface, width, height);
        h.roundtrip();
        refresh_tiles(&mut h, &windows);
        assert_eq!(slot::decided_size(&phone), Some((expected, 1080).into()));
        assert_eq!(
            slot::decided_size(&term),
            Some((1920 - expected, 1080).into())
        );
        let view = command(&mut h, &phone, "comp.tiles.get", json!({}));
        assert_eq!(view["split"]["x"], f64::from(1920 - expected) / 1920.0);
        assert_eq!(tile_events(&mut h).len(), events);
    }
    // A rounding fill neighbour must not take over the seam.
    h.roundtrip();
    let count = h.client.state.toplevel_configures.len();
    h.client.attach(&term_surface, 638, 1078);
    h.roundtrip();
    refresh_tiles(&mut h, &windows);
    h.roundtrip();
    assert!(tile_events(&mut h).is_empty());
    assert_eq!(h.client.state.toplevel_configures.len(), count);
    assert_eq!(slot::decided_size(&term), Some((640, 1080).into()));

    // A hint-only commit also changes the limit, in either direction.
    for minimum in [720, 640] {
        top.set_min_size(minimum, 0);
        h.client.commit(&term_surface);
        h.roundtrip();
        refresh_tiles(&mut h, &windows);
        assert_eq!(slot::decided_size(&term), Some((minimum, 1080).into()));
        assert_eq!(
            slot::decided_size(&phone),
            Some((1920 - minimum, 1080).into())
        );
        assert_eq!(tile_events(&mut h).len(), 1);
    }

    h.wire.inner.comp.reserved.insert(
        "testkit-0".into(),
        Reserved {
            bottom: 1080,
            ..Default::default()
        },
    );
    refresh_tiles(&mut h, &windows);
    assert_eq!(slot::decided_size(&phone), Some((960, 1).into()));
    assert_eq!(tile_events(&mut h).len(), 1);
    refresh_tiles(&mut h, &windows);
    assert!(tile_events(&mut h).is_empty());
    h.wire.inner.comp.reserved.clear();
    refresh_tiles(&mut h, &windows);
    assert_eq!(slot::decided_size(&phone), Some((1280, 1080).into()));
}

#[test]
fn client_and_same_side_quarter_raise_the_shared_minimum() {
    let (mut h, right, generation, phone, surface, phone_top) = fixture();
    let (quarter, q_generation, editor, q_surface, editor_top) = additional_toplevel(&mut h);
    let (left, left_generation, term, _) = second_window(&mut h);
    let windows = [
        (right, phone.clone()),
        (quarter, editor.clone()),
        (left, term.clone()),
    ];
    h.client.attach(&surface, 180, 400);
    h.roundtrip();
    tile_left(&mut h, left, left_generation, &term);
    for (id, generation, window, slot) in [
        (right, generation, &phone, "right"),
        (quarter, q_generation, &editor, "bottom_right"),
    ] {
        command(
            &mut h,
            window,
            "comp.window.place_as",
            json!({"id":id.0,"generation":generation,"placement":"tiled","slot":slot}),
        );
    }
    let reply = command(
        &mut h,
        &phone,
        "comp.tiles.split",
        json!({"spec":{"slot":"right","aspect":"client","fill":true}}),
    );
    assert_eq!(reply["spec"]["aspect"], "client");
    refresh_tiles(&mut h, &windows);
    assert_eq!(slot::decided_size(&phone), Some((486, 1080).into()));
    tile_events(&mut h);

    for (source_min, quarter_min, expected) in [(0, 700, 700), (830, 700, 830), (0, 0, 486)] {
        phone_top.set_min_size(source_min, 0);
        editor_top.set_min_size(quarter_min, 0);
        h.client.commit(&surface);
        h.client.commit(&q_surface);
        h.roundtrip();
        refresh_tiles(&mut h, &windows);
        let seam = 1920 - expected;
        assert_eq!(slot::decided_size(&phone), Some((expected, 1080).into()));
        assert_eq!(slot::decided_size(&editor), Some((expected, 540).into()));
        assert_eq!(slot::decided_size(&term), Some((seam, 1080).into()));
        assert_eq!(
            h.wire.inner.space.state.element_location(&editor),
            Some((seam, 540).into())
        );
        let view = command(&mut h, &term, "comp.tiles.get", json!({}));
        assert_eq!(view["split"]["x"], f64::from(seam) / 1920.0);
        assert_eq!(tile_events(&mut h).len(), 1);
    }
}

#[test]
fn incompatible_minima_hold_the_last_valid_layout_until_recovery() {
    use dispatcher::wire::trait_::surface_event::InteractiveSource;
    use world::comp::Interactive;
    use world::comp::usable::Reserved;

    let (mut h, left, generation, phone, surface, phone_top) = fixture();
    let (right, other_generation, term, term_surface, term_top) = additional_toplevel(&mut h);
    let (new, new_generation, newcomer, _) = second_window(&mut h);
    let windows = [(left, phone.clone()), (right, term.clone())];
    h.client.attach(&surface, 180, 400);
    h.roundtrip();
    tile_left(&mut h, left, generation, &phone);
    command(
        &mut h,
        &term,
        "comp.window.place_as",
        json!({"id":right.0,"generation":other_generation,"placement":"tiled","slot":"right"}),
    );
    let reply = command(
        &mut h,
        &phone,
        "comp.tiles.split",
        json!({"spec":{"slot":"left","aspect":"client","fill":true}}),
    );
    assert_eq!(reply["spec"]["aspect"], "client");
    refresh_tiles(&mut h, &windows);
    h.roundtrip();
    assert_eq!(slot::decided_size(&phone), Some((486, 1080).into()));
    tile_events(&mut h);

    let mut grab = Interactive {
        id: new,
        edges: 0,
        source: InteractiveSource::Client,
        delta: (-180.0, 0.0),
        start: None,
        pointer_start: (180.0, 540.0).into(),
        anchor: None,
        updated: true,
        ended: false,
        cancelled: false,
        last_size: None,
    };
    let step = |h: &mut Harness, grab: &mut Interactive| {
        let host = &mut h.wire.inner;
        geometry::apply_interactive(&mut host.comp, &mut host.space.state, &newcomer, grab);
    };
    step(&mut h, &mut grab);
    assert!(h.comp().drag.as_ref().unwrap().armed.is_some());
    h.roundtrip();
    let count = h.client.state.toplevel_configures.len();

    // Neither the requested extent nor the half split can satisfy both.
    for (minimum, other) in [(700, 1300), (700, i32::MAX), (i32::MAX, 1300)] {
        phone_top.set_min_size(minimum, 0);
        term_top.set_min_size(other, 0);
        h.client.commit(&surface);
        h.client.commit(&term_surface);
        h.roundtrip();
        refresh_tiles(&mut h, &windows);
        h.roundtrip();
        assert_eq!(h.client.state.toplevel_configures.len(), count);
        assert_eq!(slot::decided_size(&phone), Some((486, 1080).into()));
        assert_eq!(slot::decided_size(&term), Some((1434, 1080).into()));
        assert_eq!(
            h.wire.inner.space.state.element_location(&term),
            Some((486, 0).into())
        );
        let view = command(&mut h, &phone, "comp.tiles.get", json!({}));
        assert_eq!(view["split"], reply["split"]);
        assert!(tile_events(&mut h).is_empty());
    }

    // Release the armed drop without new motion after the layout is held.
    grab.ended = true;
    step(&mut h, &mut grab);
    let drop_placement = h.comp().placement(new);
    let refused = command(
        &mut h,
        &newcomer,
        "comp.window.place_as",
        json!({"id":new.0,"generation":new_generation,"placement":"tiled","slot":"top_right"}),
    );
    assert_eq!(refused["error"], "tile_layout_held");
    assert!(refused["hint"].as_str().unwrap().contains("floating"));
    assert_eq!(drop_placement, Placement::Floating);
    assert_eq!(h.comp().placement(new), Placement::Floating);

    // Launch hints also go through the first-map path while held.
    expect_client(&mut h, "top_right");
    let expected = h.client.create_surface();
    let (_, top) = h.client.toplevel(&expected);
    top.set_app_id("phone".into());
    h.client.commit(&expected);
    h.roundtrip();
    let id = h.record(&h.handle_of(&expected)).unwrap().id();
    assert_eq!(h.comp().placement(id), Placement::Floating);
    h.client.attach(&expected, 640, 480);
    h.roundtrip();
    h.tick_frame();
    assert!(h.comp().registry.get(id).unwrap().mapped());

    // An unavailable cross axis also needs a validated fallback, even if
    // the output width changed since the previous valid split.
    h.wire.inner.comp.reserved.insert(
        "testkit-0".into(),
        Reserved {
            right: 200,
            bottom: 1080,
            ..Default::default()
        },
    );
    refresh_tiles(&mut h, &windows);
    assert!(tile_events(&mut h).is_empty());
    let view = command(&mut h, &phone, "comp.tiles.get", json!({}));
    assert_eq!(view["split"], reply["split"]);
    h.wire.inner.comp.reserved.clear();
    phone_top.set_min_size(620, 0);
    term_top.set_min_size(1300, 0);
    h.client.commit(&surface);
    h.client.commit(&term_surface);
    h.roundtrip();
    refresh_tiles(&mut h, &windows);
    assert_eq!(slot::decided_size(&phone), Some((620, 1080).into()));
    assert_eq!(slot::decided_size(&term), Some((1300, 1080).into()));
    assert_eq!(tile_events(&mut h).len(), 1);
}

#[test]
fn held_tile_can_be_dragged_back_to_its_original_slot() {
    use dispatcher::wire::trait_::surface_event::InteractiveSource;
    use world::comp::Interactive;

    let (mut h, id, generation, window, surface, top) = fixture();
    tile_left(&mut h, id, generation, &window);
    command(
        &mut h,
        &window,
        "comp.tiles.split",
        json!({"spec":{"slot":"left","aspect":"client"}}),
    );
    let windows = [(id, window.clone())];
    refresh_tiles(&mut h, &windows);
    let original = h.comp().placement(id);
    let size = slot::decided_size(&window);
    let location = h.wire.inner.space.state.element_location(&window);
    top.set_min_size(2000, 0);
    h.client.commit(&surface);
    h.roundtrip();
    refresh_tiles(&mut h, &windows);

    let mut grab = Interactive {
        id,
        edges: 0,
        source: InteractiveSource::Client,
        delta: (-180.0, 0.0),
        start: None,
        pointer_start: (180.0, 540.0).into(),
        anchor: None,
        updated: true,
        ended: false,
        cancelled: false,
        last_size: None,
    };
    let step = |h: &mut Harness, grab: &mut Interactive| {
        let host = &mut h.wire.inner;
        geometry::apply_interactive(&mut host.comp, &mut host.space.state, &window, grab);
    };
    step(&mut h, &mut grab);
    assert_eq!(h.comp().placement(id), Placement::Floating);
    grab.ended = true;
    step(&mut h, &mut grab);
    assert_eq!(h.comp().placement(id), original);
    assert_eq!(slot::decided_size(&window), size);
    assert_eq!(h.wire.inner.space.state.element_location(&window), location);
}

#[test]
fn workspace_send_into_a_held_client_split_floats_the_arrival() {
    let (mut h, id, generation, window, _, _) = fixture();
    tile_left(&mut h, id, generation, &window);
    let (target, target_generation, phone, surface, top) = additional_toplevel(&mut h);
    h.wire.inner.comp.registry.set_workspace(target, 2).unwrap();
    tile_left(&mut h, target, target_generation, &phone);
    command(
        &mut h,
        &phone,
        "comp.tiles.split",
        json!({"workspace":2,"spec":{"slot":"left","aspect":"client"}}),
    );
    let windows = [(id, window.clone()), (target, phone.clone())];
    refresh_tiles(&mut h, &windows);
    top.set_min_size(2000, 0);
    h.client.commit(&surface);
    h.roundtrip();
    refresh_tiles(&mut h, &windows);

    let mut lp = h.policy_loop();
    std::mem::swap(&mut h.wire.inner.comp, &mut lp.inner.comp);
    let Request::Window(op) = classify(
        "comp.window.send_to_workspace",
        &json!({"id":id.0,"generation":generation,"index":2}),
        false,
    )
    .unwrap() else {
        panic!("expected workspace send");
    };
    let reply = policy_host::control::window(&mut lp, &op)
        .unwrap()
        .wire_json();
    assert_eq!(lp.inner.comp.registry.get(id).unwrap().workspace(), Some(2));
    assert_eq!(lp.inner.comp.placement(id), Placement::Floating);
    assert_eq!(reply["reason"], "tile_layout_held");
}

#[test]
fn moving_a_tile_to_a_held_output_places_it_there_floating() {
    let (mut h, id, generation, window, _, _) = fixture_on(Harness::two_outputs());
    tile_left(&mut h, id, generation, &window);
    let (target, other_generation, phone, surface, top) = additional_toplevel(&mut h);
    command(
        &mut h,
        &phone,
        "comp.window.place_as",
        json!({"id":target.0,"generation":other_generation,"placement":"tiled","slot":"left","output":"testkit-1"}),
    );
    command(
        &mut h,
        &phone,
        "comp.tiles.split",
        json!({"output":"testkit-1","spec":{"slot":"left","aspect":"client"}}),
    );
    let windows = [(id, window.clone()), (target, phone)];
    refresh_tiles(&mut h, &windows);
    top.set_min_size(2000, 0);
    h.client.commit(&surface);
    h.roundtrip();
    refresh_tiles(&mut h, &windows);

    let reply = command(
        &mut h,
        &window,
        "comp.window.place_as",
        json!({"id":id.0,"generation":generation,"placement":"tiled","slot":"right","output":"testkit-1"}),
    );
    assert_eq!(reply["reason"], "tile_layout_held");
    assert_eq!(reply["output"], "o_testkit_1");
    assert_eq!(h.comp().placement(id), Placement::Floating);
    let location = h.wire.inner.space.state.element_location(&window).unwrap();
    assert!(location.x >= 1920);
}

#[test]
fn decorated_client_with_a_gap_accepts_content_without_a_configure() {
    use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
    use smithay::utils::Rectangle;
    use testkit::client::protocol_id;

    let (mut h, id, generation, phone, surface, top) = fixture();
    decor::window::install(decor::ChromeTheme::from_source(
        decor::ChromeStyle::Win11,
        None,
    ));
    let server = phone.toplevel().unwrap();
    server.with_pending_state(|state| state.decoration_mode = Some(Mode::ServerSide));
    server.send_configure();
    h.roundtrip();
    h.client.attach(&surface, 180, 400);
    h.roundtrip();
    decor::title_bar::set_person(&phone, true);
    assert!(!decor::title_bar::hidden(&phone));
    h.wire.inner.comp.set_tile_gap(9);
    tile_left(&mut h, id, generation, &phone);
    let reply = command(
        &mut h,
        &phone,
        "comp.tiles.split",
        json!({"spec":{"slot":"left","aspect":"client"}}),
    );
    let windows = [(id, phone.clone())];
    refresh_tiles(&mut h, &windows);
    h.roundtrip();
    let seam = (reply["split"]["x"].as_f64().unwrap() * 1920.0).round() as i32;
    let outer = Rectangle::new((0, 0).into(), (seam - 4, 1080).into());
    let content = decor::window::content_area(&phone, outer);
    assert!(content.loc.y > 0 && content.size.h < 1080);
    assert_eq!(slot::decided_size(&phone), Some(content.size));
    let configures = |h: &Harness| {
        h.client
            .state
            .toplevel_configures
            .iter()
            .filter(|event| event.toplevel == protocol_id(&top))
            .count()
    };
    let before = configures(&h);
    let answer = (content.size.w - 2, content.size.h - 2);
    h.client.attach(&surface, answer.0, answer.1);
    h.roundtrip();
    refresh_tiles(&mut h, &windows);
    h.roundtrip();
    assert_eq!(slot::decided_size(&phone), Some(answer.into()));
    assert_eq!(configures(&h), before);
    let view = command(&mut h, &phone, "comp.tiles.get", json!({}));
    assert_eq!(view["split"]["x"], f64::from(seam - 2) / 1920.0);

    // Two usable pixels minus the leading four-pixel gap share leaves
    // negative room. Subtracting MAX from it must saturate in debug too.
    let tiny = Rectangle::new((0, 0).into(), (2, 1080).into());
    assert!(decor::window::content_area(&phone, tiny).size.w - 4 < 0);
    h.wire.inner.comp.reserved.insert(
        "testkit-0".into(),
        world::comp::usable::Reserved {
            right: 1918,
            ..Default::default()
        },
    );
    top.set_min_size(i32::MAX, 0);
    h.client.commit(&surface);
    h.roundtrip();
    refresh_tiles(&mut h, &windows);
    h.roundtrip();
    assert_eq!(slot::decided_size(&phone), Some(answer.into()));
    assert_eq!(configures(&h), before);
}

#[test]
fn vertical_client_takes_its_committed_height_and_leaves_the_remainder() {
    for (side, opposite, seam, video_y) in [("top", "bottom", 478, 0), ("bottom", "top", 602, 602)]
    {
        let (mut h, id, generation, video, surface, _) = fixture();
        let (neighbour, other_generation, other, _) = second_window(&mut h);
        h.client.attach(&surface, 400, 100);
        h.roundtrip();
        for (id, generation, window, slot) in [
            (id, generation, &video, side),
            (neighbour, other_generation, &other, opposite),
        ] {
            command(
                &mut h,
                window,
                "comp.window.place_as",
                json!({"id":id.0,"generation":generation,"placement":"tiled","slot":slot}),
            );
        }
        let windows = [(neighbour, other.clone()), (id, video.clone())];
        command(
            &mut h,
            &video,
            "comp.tiles.split",
            json!({"spec":{"slot":side,"aspect":"client"}}),
        );
        refresh_tiles(&mut h, &windows);
        assert_eq!(slot::decided_size(&video), Some((1920, 480).into()));
        h.client.attach(&surface, 1912, 478);
        h.roundtrip();
        refresh_tiles(&mut h, &windows);
        assert_eq!(slot::decided_size(&video), Some((1912, 478).into()));
        assert_eq!(slot::decided_size(&other), Some((1920, 602).into()));
        assert_eq!(
            h.wire.inner.space.state.element_location(&video),
            Some((0, video_y).into())
        );
        let view = command(&mut h, &video, "comp.tiles.get", json!({}));
        assert_eq!(view["split"]["y"], f64::from(seam) / 1080.0);
    }
}

fn expect_client(h: &mut Harness, slot: &'static str) {
    use comp_model::request::{ExpectPlacement, PlacementKind};

    h.wire.inner.comp.expected.admit(ExpectPlacement {
        remembered: false,
        keep_above: false,
        all_workspaces: false,
        geometry: None,
        ordinal: None,
        pid: None,
        app_id: Some("phone".into()),
        workspace: Some(1),
        placement: Some(PlacementKind::Tiled { slot }),
        output: None,
        ttl_ms: 15000,
        title_bar: None,
    });
}

#[test]
fn pending_top_and_bottom_clients_validate_height_before_the_first_buffer() {
    for (slot, opposite) in [("top", "bottom"), ("bottom", "top")] {
        let (mut h, id, generation, term, term_surface, term_top) = fixture();
        term_top.set_min_size(0, 600);
        h.client.commit(&term_surface);
        h.roundtrip();
        command(
            &mut h,
            &term,
            "comp.window.place_as",
            json!({"id":id.0,"generation":generation,"placement":"tiled","slot":opposite}),
        );
        expect_client(&mut h, slot);
        let surface = h.client.create_surface();
        let (_, top) = h.client.toplevel(&surface);
        top.set_app_id("phone".into());
        h.client.commit(&surface);
        h.roundtrip();
        let split = json!({"spec":{"slot":slot,"aspect":"client"}});
        let refused = command(&mut h, &term, "comp.tiles.split", split.clone());
        assert_eq!(refused["error"], "split_too_narrow");
        assert_eq!(refused["available"], 540);
        term_top.set_min_size(0, 540);
        h.client.commit(&term_surface);
        h.roundtrip();
        let view = command(&mut h, &term, "comp.tiles.split", split);
        assert_eq!(view["split"]["y"], 0.5);
        assert_eq!(view["spec"]["slot"], slot);
    }
}

#[test]
fn client_split_waits_for_an_expected_tiles_first_buffer() {
    let (mut h, left, generation, term, _, _) = fixture();
    tile_left(&mut h, left, generation, &term);
    let split = json!({"spec":{"slot":"right","aspect":"client","fill":true}});
    let refused = command(&mut h, &term, "comp.tiles.split", split.clone());
    assert_eq!(refused["error"], "empty_slot");
    assert!(
        refused["hint"]
            .as_str()
            .unwrap()
            .contains("comp.window.place_as")
    );
    expect_client(&mut h, "right");
    let surface = h.client.create_surface();
    let (_, top) = h.client.toplevel(&surface);
    top.set_app_id("phone".into());
    h.client.commit(&surface);
    h.roundtrip();
    let right = h.record(&h.handle_of(&surface)).unwrap().id();
    let reply = command(&mut h, &term, "comp.tiles.split", split);
    assert_eq!(reply["split"]["x"], 0.5);
    refresh_tiles(&mut h, &[(left, term.clone())]);
    assert_eq!(slot::decided_size(&term), Some((1920, 1080).into()));
    assert_eq!(tile_events(&mut h).len(), 1);

    h.client.attach(&surface, 180, 400);
    h.roundtrip();
    h.tick_frame();
    let phone = h
        .wire
        .inner
        .space
        .state
        .elements()
        .find(|w| **w != term)
        .unwrap()
        .clone();
    refresh_tiles(&mut h, &[(left, term.clone()), (right, phone.clone())]);
    assert_eq!(slot::decided_size(&term), Some((1434, 1080).into()));
    assert_eq!(slot::decided_size(&phone), Some((486, 1080).into()));
    assert_eq!(tile_events(&mut h).len(), 1);
}

#[test]
fn restored_client_split_fits_after_the_client_maps() {
    let (mut first, id, generation, window, surface, _) = fixture();
    first.client.attach(&surface, 180, 400);
    first.roundtrip();
    tile_left(&mut first, id, generation, &window);
    let before = command(
        &mut first,
        &window,
        "comp.tiles.split",
        json!({"spec":{"slot":"left","aspect":"client"}}),
    );
    assert_eq!(before["split"]["x"], 486.0 / 1920.0);
    let saved = first.comp().saved_tile_splits();
    drop(first);

    let mut h = Harness::new();
    h.wire.inner.comp.restore_tile_splits(&saved);
    refresh_tiles(&mut h, &[]);
    expect_client(&mut h, "left");
    let surface = h.client.create_surface();
    let (_, top) = h.client.toplevel(&surface);
    top.set_app_id("phone".into());
    h.client.commit(&surface);
    h.roundtrip();
    h.client.attach(&surface, 180, 400);
    h.roundtrip();
    h.tick_frame();
    let id = h.record(&h.handle_of(&surface)).unwrap().id();
    let window = h.wire.inner.space.state.elements().next().unwrap().clone();
    refresh_tiles(&mut h, &[(id, window.clone())]);
    let after = command(&mut h, &window, "comp.tiles.get", json!({}));
    assert_eq!(after["spec"], before["spec"]);
    assert_eq!(after["split"], before["split"]);
    assert_eq!(slot::decided_size(&window), Some((486, 1080).into()));
}

#[test]
fn split_query_reports_the_rounded_fraction() {
    let (mut h, _, _, window, _, _) = fixture();
    let reply = command(
        &mut h,
        &window,
        "comp.tiles.split",
        json!({"spec":{"fraction":0.333}}),
    );
    assert_eq!(reply["spec"]["fraction"], 0.333);
    assert_eq!(reply["split"]["x"], 640.0 / 1920.0);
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
    let events = tile_events(&mut h);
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
        tile_events(&mut h).is_empty(),
        "repeating a split must not emit a delta"
    );
    let target = json!({"id":left.0,"generation":left_generation});
    for fill in [true, false] {
        command(&mut h, &right_window, "comp.tiles.split", split(fill));
        refresh_tiles(&mut h, &windows);
        assert_eq!(tile_events(&mut h).len(), usize::from(!fill));
        command(&mut h, &left_window, "comp.window.minimize", target.clone());
        refresh_tiles(&mut h, &windows);
        let events = tile_events(&mut h);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["windows"].as_array().unwrap().len(), 1);
        assert_eq!(
            events[0]["windows"][0]["rect"]["width"],
            if fill { 1920 } else { 486 }
        );
        command(&mut h, &left_window, "comp.window.restore", target.clone());
        refresh_tiles(&mut h, &windows);
        let events = tile_events(&mut h);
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
    let events = tile_events(&mut h);
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0]["windows"][1]["rect"],
        json!({"x":1468,"y":0,"width":452,"height":1003})
    );
    refresh_tiles(&mut h, &windows);
    assert!(tile_events(&mut h).is_empty());
}

fn configure_decoration(
    h: &mut Harness,
    window: &Window,
    surface: &wayland_client::protocol::wl_surface::WlSurface,
    mode: Mode,
) {
    dispatcher::wayland::xdg::decoration::mode::configure(window.toplevel().unwrap(), Some(mode));
    h.roundtrip();
    h.client.commit(surface);
    h.roundtrip();
}

#[test]
fn hidden_and_client_title_bars_remove_the_tile_gap() {
    let (mut h, left, _, left_window, left_surface, _) = fixture();
    let (right, _, right_window, right_surface) = second_window(&mut h);
    let windows = [(left, left_window.clone()), (right, right_window.clone())];
    // An SSD mode supplies a title bar. Keep chrome metrics out of this test
    // so the content rectangles measure the tile gap directly.
    for (window, surface) in [
        (&left_window, &left_surface),
        (&right_window, &right_surface),
    ] {
        configure_decoration(&mut h, window, surface, Mode::ServerSide);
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
    for (show, gap) in [
        ([true, true], 9),
        ([true, false], 4),
        ([false, true], 5),
        ([false, false], 0),
    ] {
        for ((_, window), show) in windows.iter().zip(show) {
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

    h.wire.inner.comp.set_tile_gap(8);
    decor::title_bar::set_person(&left_window, true);
    decor::title_bar::set_person(&right_window, true);
    refresh_tiles(&mut h, &windows);
    let space = &h.wire.inner.space.state;
    let left_rect = slot::rect(space, &left_window).unwrap();
    let right_rect = slot::rect(space, &right_window).unwrap();
    assert_eq!(right_rect.loc.x - left_rect.loc.x - left_rect.size.w, 8);

    configure_decoration(&mut h, &left_window, &left_surface, Mode::ClientSide);
    decor::title_bar::set_person(&right_window, false);
    assert_eq!(decor::title_bar::state(&left_window), "client");
    assert_eq!(decor::title_bar::state(&right_window), "hidden");
    refresh_tiles(&mut h, &windows);
    let space = &h.wire.inner.space.state;
    let left = slot::rect(space, &left_window).unwrap();
    let right = slot::rect(space, &right_window).unwrap();
    assert_eq!(left.loc.x + left.size.w, right.loc.x);
    assert_eq!(right.loc.x + right.size.w, 1920);
}

#[test]
fn fill_tracks_workspace_output_fullscreen_maximise_and_close() {
    use dispatcher::wire::trait_::wire_trait::WireTrait;

    let (mut h, right, right_generation, right_window, _, right_top) =
        fixture_on(Harness::two_outputs());
    let (left, left_generation, left_window, _) = second_window(&mut h);
    let windows = [(left, left_window.clone()), (right, right_window.clone())];
    let place_right = |h: &mut Harness, placement, output| {
        let mut args = json!({"id":right.0,"generation":right_generation,
            "placement":placement,"output":output});
        if placement == "tiled" {
            args["slot"] = json!("right");
        }
        command(h, &right_window, "comp.window.place_as", args)
    };
    let assert_width = |h: &mut Harness, width| {
        refresh_tiles(h, &windows);
        let events = tile_events(h);
        let event = events
            .iter()
            .find(|event| event["output"] == "o_testkit_0" && event["workspace"] == 1)
            .expect("primary tiles changed");
        let rows = event["windows"].as_array().unwrap();
        assert_eq!(rows.len(), if width == 1920 { 1 } else { 2 });
        let row = rows.iter().find(|row| row["id"] == left.0).unwrap();
        assert_eq!(row["rect"]["width"], width);
    };
    assert_eq!(
        command(
            &mut h,
            &left_window,
            "comp.window.place_as",
            json!({
                "id":left.0,"generation":left_generation,"placement":"tiled","slot":"left",
                "output":"testkit-0"
            })
        )["placement"],
        "left"
    );
    assert_eq!(
        place_right(&mut h, "tiled", "testkit-0")["placement"],
        "right"
    );
    assert_eq!(
        command(
            &mut h,
            &left_window,
            "comp.tiles.split",
            json!({
                "output":"testkit-0","spec":{"fraction":0.5,"fill":true}
            })
        )["spec"]["fill"],
        true
    );
    assert_width(&mut h, 960);

    h.wire.inner.comp.registry.set_workspace(right, 2).unwrap();
    assert_width(&mut h, 1920);
    h.wire.inner.comp.registry.set_workspace(right, 1).unwrap();
    assert_width(&mut h, 960);

    assert_eq!(
        place_right(&mut h, "tiled", "testkit-1")["output"],
        "o_testkit_1"
    );
    assert_width(&mut h, 1920);
    assert_eq!(
        place_right(&mut h, "tiled", "testkit-0")["output"],
        "o_testkit_0"
    );
    assert_width(&mut h, 960);

    for enabled in [true, false] {
        h.wire
            .inner
            .fullscreen_request(right_window.clone(), enabled);
        h.service_lifecycle();
        h.roundtrip();
        assert_eq!(right_window.is_fullscreen(), enabled);
        assert_width(&mut h, if enabled { 1920 } else { 960 });
    }

    assert_eq!(
        place_right(&mut h, "maximized", "testkit-0")["placement"],
        "maximized"
    );
    assert_width(&mut h, 1920);
    assert_eq!(
        place_right(&mut h, "tiled", "testkit-0")["placement"],
        "right"
    );
    assert_width(&mut h, 960);

    right_top.destroy();
    h.roundtrip();
    h.service_lifecycle();
    assert_eq!(h.comp().placement(right), Placement::Floating);
    assert_width(&mut h, 1920);
}

#[test]
fn a_floating_dialog_leaves_fill_alone_but_a_second_tile_in_the_same_slot_blocks_it() {
    let (mut h, left, generation, window, _, top) = fixture();
    let (dialog, _, dialog_top) = h.mapped_toplevel(320, 240);
    dialog_top.set_parent(Some(&top));
    h.client.commit(&dialog);
    h.roundtrip();
    let dialog_id = h
        .comp()
        .registry
        .id_for_handle(&h.handle_of(&dialog))
        .unwrap();
    let dialog_window = h
        .wire
        .inner
        .space
        .state
        .elements()
        .find(|w| **w != window)
        .unwrap()
        .clone();
    h.wire
        .inner
        .space
        .state
        .map_element(dialog_window.clone(), (1200, 120), false);
    let windows = [(left, window.clone()), (dialog_id, dialog_window.clone())];
    command(
        &mut h,
        &window,
        "comp.window.place_as",
        json!({
            "id":left.0,"generation":generation,"placement":"tiled","slot":"left"
        }),
    );
    assert_eq!(
        command(
            &mut h,
            &window,
            "comp.tiles.split",
            json!({
                "spec":{"fraction":0.5,"fill":true}
            })
        )["spec"]["fill"],
        true
    );
    refresh_tiles(&mut h, &windows);
    assert_eq!(h.comp().placement(dialog_id), Placement::Floating);
    assert_eq!(slot::decided_size(&window).unwrap().w, 1920);
    assert_eq!(
        h.wire
            .inner
            .space
            .state
            .element_location(&dialog_window)
            .unwrap()
            .x,
        1200
    );

    let generation = h.comp().registry.get(dialog_id).unwrap().generation();
    assert_eq!(
        command(
            &mut h,
            &dialog_window,
            "comp.window.place_as",
            json!({
                "id":dialog_id.0,"generation":generation,"placement":"tiled","slot":"left"
            })
        )["placement"],
        "left"
    );
    refresh_tiles(&mut h, &windows);
    assert_eq!(slot::decided_size(&window).unwrap().w, 960);
    assert_eq!(slot::decided_size(&dialog_window).unwrap().w, 960);
}

#[test]
fn output_removal_retires_even_a_split_without_visible_tiles() {
    use comp_model::tiling::SplitSpec;

    let (mut h, id, generation, window, _, _) = fixture_on(Harness::two_outputs());
    let windows = [(id, window.clone())];
    let output = h
        .wire
        .inner
        .space
        .state
        .outputs()
        .find(|output| output.name() == "testkit-1")
        .unwrap()
        .clone();
    let args = |workspace| json!({"output":"testkit-1","workspace":workspace});
    for workspace in [1, 2] {
        let mut split = args(workspace);
        split["spec"] = json!({"fraction":0.3});
        assert_eq!(
            command(&mut h, &window, "comp.tiles.split", split)["spec"]["fraction"],
            0.3
        );
    }
    command(
        &mut h,
        &window,
        "comp.window.place_as",
        json!({
            "id":id.0,"generation":generation,"placement":"tiled","slot":"right","output":"testkit-1"
        }),
    );
    refresh_tiles(&mut h, &windows);
    let events = tile_events(&mut h);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["windows"][0]["id"], id.0);
    assert_eq!(events[1]["windows"], json!([]));

    h.wire.inner.space.state.unmap_output(&output);
    refresh_tiles(&mut h, &windows);
    assert_eq!(h.comp().placement(id), Placement::Floating);
    let events = tile_events(&mut h);
    assert_eq!(events.len(), 2);
    for (event, workspace) in events.iter().zip([1, 2]) {
        assert_eq!(
            *event,
            json!({"output":"o_testkit_1","workspace":workspace,
            "spec":SplitSpec::default().body(),"windows":[]})
        );
    }

    h.wire.inner.space.state.map_output(&output, (1920, 0));
    refresh_tiles(&mut h, &windows);
    assert!(tile_events(&mut h).is_empty());
    for workspace in [1, 2] {
        let query = command(&mut h, &window, "comp.tiles.get", args(workspace));
        assert_eq!(query["spec"], SplitSpec::default().body());
        assert_eq!(query["slots"]["right"], json!([]));
    }
}

#[test]
fn split_checks_the_minimum_of_a_mapped_tile_outside_the_current_space() {
    let (mut h, id, generation, window, surface, top) = fixture();
    top.set_min_size(600, 0);
    h.client.commit(&surface);
    h.roundtrip();
    assert_eq!(
        command(
            &mut h,
            &window,
            "comp.window.place_as",
            json!({
                "id":id.0,"generation":generation,"placement":"tiled","slot":"left"
            })
        )["placement"],
        "left"
    );
    let host = &mut h.wire.inner;
    host.comp.registry.set_workspace(id, 2).unwrap();
    host.space.state.unmap_elem(&window);
    assert!(host.comp.registry.get(id).unwrap().mapped());
    let before = command(&mut h, &window, "comp.tiles.get", json!({"workspace":2}));
    let reply = command(
        &mut h,
        &window,
        "comp.tiles.split",
        json!({
            "workspace":2,"spec":{"slot":"right","px":1500}
        }),
    );
    assert_eq!(reply["error"], "split_too_narrow");
    assert_eq!(reply["id"], id.0);
    assert_eq!(
        command(&mut h, &window, "comp.tiles.get", json!({"workspace":2})),
        before
    );
}

#[test]
fn default_split_can_be_restored_with_a_wide_tile() {
    let (mut h, id, generation, window, surface, top) = fixture();
    assert_eq!(
        command(
            &mut h,
            &window,
            "comp.tiles.split",
            json!({"spec":{"fraction":0.7}}),
        )["spec"]["fraction"],
        0.7
    );
    top.set_min_size(1000, 0);
    h.client.commit(&surface);
    h.roundtrip();
    tile_left(&mut h, id, generation, &window);

    let reply = command(
        &mut h,
        &window,
        "comp.tiles.split",
        json!({"spec":{"fraction":0.5}}),
    );
    assert_eq!(
        reply["spec"],
        comp_model::tiling::SplitSpec::default().body()
    );
    assert_eq!(reply["slots"]["left"][0]["id"], id.0);
}

#[test]
fn fill_split_checks_the_usable_width_of_a_lone_tile() {
    let (mut h, id, generation, window, surface, top) = fixture();
    top.set_min_size(1000, 0);
    h.client.commit(&surface);
    h.roundtrip();
    tile_left(&mut h, id, generation, &window);

    let reply = command(
        &mut h,
        &window,
        "comp.tiles.split",
        json!({"spec":{"fraction":0.5,"fill":true}}),
    );
    assert_eq!(reply["spec"]["fill"], true);
    refresh_tiles(&mut h, &[(id, window)]);
    let events = tile_events(&mut h);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["windows"][0]["rect"]["width"], 1920);
}

fn fill_workspace_two(h: &mut Harness, id: SurfaceId, generation: u64, window: &Window) {
    h.wire.inner.comp.registry.set_workspace(id, 2).unwrap();
    tile_left(h, id, generation, window);
    assert_eq!(
        command(
            h,
            window,
            "comp.tiles.split",
            json!({"workspace":2,"spec":{"fraction":0.5,"fill":true}}),
        )["spec"]["fill"],
        true
    );
}

fn right_tile_on_workspace_two(h: &mut Harness) -> (SurfaceId, u64, Window) {
    let (id, generation, window, _) = second_window(h);
    h.wire.inner.comp.registry.set_workspace(id, 2).unwrap();
    assert_eq!(
        command(
            h,
            &window,
            "comp.window.place_as",
            json!({"id":id.0,"generation":generation,"placement":"tiled","slot":"right"}),
        )["placement"],
        "right"
    );
    (id, generation, window)
}

fn switch_workspace(h: &mut Harness, to: u32) {
    use policy::workspaces::{DefaultOutput, WorkspaceTarget};

    let comp = &mut h.wire.inner.comp;
    let output = comp.default_output.get_or_insert_with(|| DefaultOutput {
        key: "o_testkit_0".into(),
        name: "testkit-0".into(),
    });
    comp.workspaces
        .switch(
            &comp.registry,
            Some(output),
            None,
            WorkspaceTarget::Index(to),
            false,
            None,
        )
        .unwrap();
    comp.workspaces_changed();
    assert_eq!(comp.current_workspace(), to);
}

#[test]
fn workspace_fill_keeps_both_client_sizes_on_switch() {
    let (mut h, left, generation, left_window, _, _) = fixture();
    fill_workspace_two(&mut h, left, generation, &left_window);
    let (right, _, right_window) = right_tile_on_workspace_two(&mut h);
    let windows = [(left, left_window), (right, right_window)];

    switch_workspace(&mut h, 2);
    refresh_tiles(&mut h, &windows);
    h.roundtrip();
    let sizes = || {
        windows
            .each_ref()
            .map(|(_, window)| slot::decided_size(window))
    };
    let split_sizes = [Some((960, 1080).into()); 2];
    assert_eq!(sizes(), split_sizes);
    let shown = tile_events(&mut h);
    assert_eq!(shown[0]["windows"].as_array().unwrap().len(), 2);
    let mut configure_count = h.client.state.toplevel_configures.len();

    for workspace in [1, 2] {
        switch_workspace(&mut h, workspace);
        refresh_tiles(&mut h, &windows);
        h.roundtrip();
        let configures = &h.client.state.toplevel_configures;
        for configure in &configures[configure_count..] {
            assert_eq!(configure.size, (960, 1080));
        }
        configure_count = configures.len();
        assert_eq!(sizes(), split_sizes);
        let events = tile_events(&mut h);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["workspace"], 2);
        assert_eq!(
            events[0]["windows"].as_array().unwrap().len(),
            if workspace == 2 { 2 } else { 0 }
        );
    }
}

#[test]
fn workspace_fill_refuses_a_split_below_the_background_tiles_minimum() {
    let (mut h, left, generation, window, surface, top) = fixture();
    top.set_min_size(600, 0);
    h.client.commit(&surface);
    h.roundtrip();
    fill_workspace_two(&mut h, left, generation, &window);
    let (right, _, _) = right_tile_on_workspace_two(&mut h);
    assert_eq!(h.comp().current_workspace(), 1);
    assert!(h.comp().hidden_id(left) && h.comp().hidden_id(right));

    let reply = command(
        &mut h,
        &window,
        "comp.tiles.split",
        json!({"workspace":2,"spec":{"slot":"left","px":400,"fill":true}}),
    );
    assert_eq!(reply["error"], "split_too_narrow");
    assert_eq!(reply["id"], left.0);
}

#[test]
fn workspace_fill_keeps_a_lone_tile_full_on_switch() {
    let (mut h, id, generation, window, _, _) = fixture();
    fill_workspace_two(&mut h, id, generation, &window);
    let windows = [(id, window)];

    for workspace in [2, 1, 2] {
        switch_workspace(&mut h, workspace);
        refresh_tiles(&mut h, &windows);
        assert_eq!(slot::decided_size(&windows[0].1), Some((1920, 1080).into()));
    }
}

#[test]
fn workspace_fill_expands_when_its_background_neighbour_is_minimised() {
    let (mut h, left, generation, left_window, _, _) = fixture();
    fill_workspace_two(&mut h, left, generation, &left_window);
    let (right, right_generation, right_window) = right_tile_on_workspace_two(&mut h);
    let windows = [(left, left_window), (right, right_window)];
    switch_workspace(&mut h, 2);
    refresh_tiles(&mut h, &windows);
    assert_eq!(slot::decided_size(&windows[0].1), Some((960, 1080).into()));

    switch_workspace(&mut h, 1);
    refresh_tiles(&mut h, &windows);
    assert_eq!(
        command(
            &mut h,
            &windows[1].1,
            "comp.window.minimize",
            json!({"id":right.0,"generation":right_generation}),
        )["changed"],
        true
    );
    refresh_tiles(&mut h, &windows);
    assert_eq!(slot::decided_size(&windows[0].1), Some((1920, 1080).into()));
    switch_workspace(&mut h, 2);
    refresh_tiles(&mut h, &windows);
    assert_eq!(slot::decided_size(&windows[0].1), Some((1920, 1080).into()));
}

#[test]
fn tile_event_and_window_list_report_the_content_rect_with_a_title_bar() {
    use smithay::utils::Rectangle;

    let (mut h, id, generation, window, surface, _) = fixture();
    decor::window::install(decor::ChromeTheme::from_source(
        decor::ChromeStyle::Win11,
        None,
    ));
    configure_decoration(&mut h, &window, &surface, Mode::ServerSide);
    decor::title_bar::set_person(&window, true);
    assert!(!decor::title_bar::hidden(&window));
    h.wire.inner.comp.set_tile_gap(0);
    tile_left(&mut h, id, generation, &window);
    refresh_tiles(&mut h, &[(id, window.clone())]);
    let events = tile_events(&mut h);
    assert_eq!(events.len(), 1);
    let event_rect = &events[0]["windows"][0]["rect"];
    let outer = Rectangle::new((0, 0).into(), (960, 1080).into());
    let content = decor::window::content_area(&window, outer);
    assert!(content.loc.y > outer.loc.y);
    assert!(content.size.h < outer.size.h);
    assert_eq!(
        *event_rect,
        json!({"x":content.loc.x,"y":content.loc.y,
            "width":content.size.w,"height":content.size.h})
    );

    let mut lp = h.policy_loop();
    std::mem::swap(&mut h.wire.inner.comp, &mut lp.inner.comp);
    let snapshot = snapshot(&lp);
    let (rc, body) = dispatch_read(&snapshot, "comp.windows.list", &json!({}));
    assert_eq!(rc, 0);
    let list: Value = serde_json::from_str(&body).unwrap();
    let row = &list["windows"][0];
    assert_eq!(row["id"], id.0);
    for (field, window_field) in [
        ("y", "window_y"),
        ("height", "window_height"),
        ("x", "window_x"),
        ("width", "window_width"),
    ] {
        assert_eq!(row[window_field].as_f64(), event_rect[field].as_f64());
    }
}

fn snapshot(lp: &world::state::Loop) -> CompSnapshot {
    let identity = policy_host::Identity {
        service: "comp-testkit".into(),
        version: "test".into(),
        backend: "nested",
        engine: "testkit",
        instance: "test".into(),
        binding_profile: "nested",
        port: PortSnapshot {
            level: "ready",
            event_seq: 0,
            lost_count: 0,
            queue_depth: 0,
            reply_timeouts: 0,
            publish_timeouts: 0,
            slug_collisions: 0,
            broker: "testkit",
        },
    };
    policy_host::project(lp, identity, &ReadScopes::All)
}

fn check_painted_corners(window: &Window, owned: bool, radius: f32) {
    use smithay::backend::renderer::pixman::PixmanRenderer;
    use smithay::utils::Rectangle;

    let rect = Rectangle::new((20, 50).into(), (640, 480).into());
    let paint = decor::render::elements(
        &mut PixmanRenderer::new().unwrap(),
        window,
        window.is_fullscreen(),
        rect,
        (640, 480).into(),
        1.0,
        Rectangle::from_size((720, 600).into()),
        decor::render::Pass::Presented,
        1.0,
    );
    assert_eq!(paint.outline_radius, radius);
    assert_eq!(paint.shadow_radius, radius);
    assert_eq!(paint.front.is_empty(), window.is_fullscreen());
    assert_eq!(paint.back.is_empty(), window.is_fullscreen());
    if owned && radius > 0.0 {
        let clip = paint.clip.unwrap();
        assert_eq!(clip.radius, radius);
        if !decor::window::decorated(window) {
            assert_eq!(clip.rect, rect);
        }
    } else {
        assert!(paint.clip.is_none());
    }
}

#[test]
fn square_corners_change_clip_ownership_only_on_transitions() {
    use comp_model::diff::collect_snapshot_diff;
    use comp_model::observation::PendingPropChanges;
    use world::window::interface::data::WindowFullscreen;

    for mode in [Mode::ClientSide, Mode::ServerSide] {
        let (mut h, id, _, window, surface, _) = fixture();
        configure_decoration(&mut h, &window, &surface, mode);
        let mut lp = h.policy_loop();
        std::mem::swap(&mut h.wire.inner.comp, &mut lp.inner.comp);
        let ssd = mode == Mode::ServerSide;
        decor::title_bar::set_person(&window, true);
        let mut theme = decor::ChromeTheme::from_source(decor::ChromeStyle::Win11, None);
        let radius = theme.deco.metrics.corner_radius;
        assert!(radius > 0.0);
        theme.clip_floating = false;
        decor::window::install(theme.clone());
        let mut previous = snapshot(&lp);
        let (key, row) = previous.windows.first_key_value().unwrap();
        assert_eq!(row.content_clipped, ssd);
        assert!(!row.square_corners);
        let path = format!("windows.{key}.content_clipped");
        let shape_path = format!("windows.{key}.square_corners");
        let mut count = 0;
        let mut shapes = 0;
        let mut check = |lp: &world::state::Loop, owned: bool, square: bool, radius: f32| {
            check_painted_corners(&window, owned, radius);
            for _ in 0..10 {
                let next = snapshot(lp);
                let before = previous.windows.values().next().unwrap();
                let after = next.windows.values().next().unwrap();
                assert_eq!(after.content_clipped, owned);
                assert_eq!(after.square_corners, square);
                let mut changes = PendingPropChanges::new();
                collect_snapshot_diff(&previous, &next, "comp.window", &mut changes);
                let changed = changes.contains_key(&path);
                assert_eq!(changed, before.content_clipped != owned);
                count += usize::from(changed);
                let shape_changed = changes.contains_key(&shape_path);
                assert_eq!(shape_changed, before.square_corners != square);
                shapes += usize::from(shape_changed);
                previous = next;
            }
        };

        // SSD clips even with floating client clipping disabled.
        check(&lp, ssd, false, radius);
        let tile = Placement::Tiled {
            slot: world::comp::TileSlot::Left,
            output: "testkit-0".into(),
        };
        for placement in [
            tile.clone(),
            Placement::Maximized {
                output: "testkit-0".into(),
            },
        ] {
            lp.inner.comp.set_placement(id, &window, placement);
            check(&lp, true, true, 0.0);
            lp.inner
                .comp
                .set_placement(id, &window, Placement::Floating);
            check(&lp, ssd, false, radius);
        }
        // The compositor applies fullscreen before a client ACK.
        window.set_fullscreen(Some(WindowFullscreen {
            restore_loc: (123, 87).into(),
            restore_size: (640, 480).into(),
            usable: None,
        }));
        check(&lp, true, true, 0.0);
        window.set_fullscreen(None);
        check(&lp, ssd, false, radius);
        if ssd {
            decor::title_bar::set_person(&window, false);
            check(&lp, true, true, 0.0);
            decor::title_bar::set_person(&window, true);
            check(&lp, true, false, radius);
        }
        theme.clip_floating = true;
        decor::window::install(theme.clone());
        // With clipping enabled, tiling changes only the shape for CSD too.
        check(&lp, true, false, radius);
        lp.inner.comp.set_placement(id, &window, tile);
        check(&lp, true, true, 0.0);
        lp.inner
            .comp
            .set_placement(id, &window, Placement::Floating);
        check(&lp, true, false, radius);
        theme.deco.metrics.corner_radius = 0.0;
        decor::window::install(theme);
        check(&lp, true, false, 0.0);
        // Three CSD round trips and one theme handover. SSD stays owned.
        assert_eq!(count, if ssd { 0 } else { 7 });
        assert_eq!(shapes, if ssd { 10 } else { 8 });
    }
}

#[test]
fn tile_configures_stay_positive_with_tiny_areas_and_large_gaps() {
    use testkit::client::protocol_id;
    use world::comp::usable::Reserved;

    for explicit in [false, true] {
        let (mut h, id, generation, window, _, top) = fixture();
        h.wire.inner.comp.set_tile_gap(9);
        let split = json!({"spec":{"slot":"right","px":1500}});
        if explicit {
            assert_eq!(
                command(&mut h, &window, "comp.tiles.split", split.clone())["spec"]["px"],
                1500
            );
        }
        assert_eq!(
            command(
                &mut h,
                &window,
                "comp.window.place_as",
                json!({
                    "id":id.0,"generation":generation,"placement":"tiled","slot":"bottom_right"
                })
            )["placement"],
            "bottom_right"
        );
        for remaining in [2, 1, 0] {
            h.wire.inner.comp.reserved.insert(
                "testkit-0".into(),
                Reserved {
                    right: 1920 - remaining,
                    bottom: 1080 - remaining,
                    ..Default::default()
                },
            );
            refresh_tiles(&mut h, &[(id, window.clone())]);
            h.roundtrip();
            assert_eq!(slot::decided_size(&window), Some((1, 1).into()));
            let configure = h
                .client
                .state
                .toplevel_configures
                .iter()
                .rev()
                .find(|event| event.toplevel == protocol_id(&top))
                .unwrap();
            assert_eq!(configure.size, (1, 1));
        }
        if explicit {
            tile_events(&mut h);
            assert_eq!(
                command(&mut h, &window, "comp.tiles.split", split.clone())["spec"]["px"],
                1500
            );
            refresh_tiles(&mut h, &[(id, window.clone())]);
            assert!(tile_events(&mut h).is_empty());
            let mut fresh = split;
            fresh["workspace"] = json!(2);
            assert_eq!(
                command(&mut h, &window, "comp.tiles.split", fresh)["error"],
                "split_out_of_range"
            );
        }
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
