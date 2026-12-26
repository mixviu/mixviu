// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! What a drag puts on the Bus, through the production edge pass.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use comp_model::observation::{ObservationRecord, PropValue};
use comp_model::snapshot::{InteractiveSnapshot, PortSnapshot};
use dispatcher::wayland::grab::interactive;
use dispatcher::wire::trait_::surface_event::InteractiveSource;
use dispatcher::wire::trait_::wire_trait::WireTrait;
use policy_host::moves::INTERVAL;
use policy_host::{Edges, Identity};
use smithay::desktop::Window;
use smithay::input::pointer::MotionEvent;
use smithay::reexports::calloop::EventLoop;
use smithay::utils::SERIAL_COUNTER;
use testkit::Harness;
use world::comp::Interactive;
use world::state::{Loader, Loop, Orchestrator};

fn identity() -> Identity {
    Identity {
        service: Arc::from("comp"),
        version: Arc::from("0"),
        backend: "nested",
        engine: "test",
        instance: Arc::from("test"),
        binding_profile: "nested",
        port: PortSnapshot {
            level: "ok",
            event_seq: 0,
            lost_count: 0,
            queue_depth: 0,
            reply_timeouts: 0,
            publish_timeouts: 0,
            slug_collisions: 0,
            broker: "test",
        },
    }
}

/// Every published `windows.*.x`: the old value, the new one and the cause.
fn window_x(records: &[ObservationRecord]) -> Vec<(PropValue, PropValue, &'static str)> {
    records
        .iter()
        .filter_map(|record| match record {
            ObservationRecord::PropsChanged {
                path,
                old,
                new,
                cause,
                ..
            } if path.starts_with("windows.") && path.ends_with(".x") => {
                Some((old.clone(), new.clone(), *cause))
            }
            _ => None,
        })
        .collect()
}

fn drag_loop(h: &mut Harness) -> (Loop, EventLoop<'static, Loop>, Window) {
    let event_loop: EventLoop<'static, Loop> = EventLoop::try_new().unwrap();
    let kernel = Default::default();
    let worlds = world::world::manager::WorldManager::new(
        world::kind::build::base::spatial(
            world::world::manager::MAIN_WORLD,
            "main",
            vec![
                Box::new(world::camera::system::base::CameraSystem),
                Box::new(world::window::system::base::WindowSystem),
                Box::new(world::surface::system::base::SurfaceSystem),
                Box::new(world::canvas::system::base::CanvasSystem),
                Box::new(world::seat::system::pointer::base::PointerSystem),
            ],
            &kernel,
        ),
        world::kind::build::base::overlay(world::world::manager::KERNEL, "kernel", vec![], &kernel),
        &kernel,
    );
    let dh = h.wire.state.output.display_handle.clone();
    let inner = Orchestrator::new(
        world::environment::type_::base::Environment {
            gpu: String::new(),
            desktop_name: "testkit".into(),
        },
        false,
        Loader {
            socket_name: "testkit-policy".into(),
            display_handle: dh.clone(),
            loop_signal: event_loop.get_signal(),
        },
        kernel,
        worlds,
    );
    let mut lp = Loop::new(inner, &dh, None, event_loop.handle());
    let output = h.wire.inner.output.clone();
    let window: Window = h.wire.inner.space.state.elements().next().unwrap().clone();
    std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
    let space = &mut lp.inner.host_space_mut().state;
    space.map_output(&output, (0, 0));
    // Keep this drag away from the snap bands and tiling zones.
    space.map_element(window.clone(), (400, 300), false);
    space.refresh();
    (lp, event_loop, window)
}

fn motion(lp: &mut Loop, x: i32) {
    let pointer = lp.state.seat.seat.get_pointer().unwrap();
    pointer.motion(
        &mut lp.state,
        None,
        &MotionEvent {
            location: (450.0 + f64::from(x), 350.0).into(),
            serial: SERIAL_COUNTER.next_serial(),
            time: 0,
        },
    );
    lp.flush_surface_events();
    policy_host::control::apply_interactive(lp);
    lp.inner.host_space_mut().state.refresh();
    lp.inner.comp.causes.note("windows", "comp.window");
}

// The engine spends its cause notes after every pass, held or not.
fn observe(edges: &mut Edges, lp: &mut Loop) -> Vec<ObservationRecord> {
    let records = edges.pass(lp, identity);
    lp.inner.comp.causes.clear();
    records
}

#[test]
fn a_drag_publishes_a_few_positions_a_second_and_always_the_last_one() {
    let mut h = Harness::new();
    let (surface, _, _) = h.mapped_toplevel(640, 480);
    let handle = h.handle_of(&surface);
    let id = h.comp().registry.id_for_handle(&handle).unwrap();
    let (mut lp, _event_loop, window) = drag_loop(&mut h);

    let move_to = |lp: &mut Loop, x: i32| {
        let space = &mut lp.inner.host_space_mut().state;
        space.map_element(window.clone(), (400 + x, 300), false);
        space.refresh();
        lp.inner.comp.settings_changed("windows", "comp.window");
    };
    let pass = |edges: &mut Edges, lp: &mut Loop| window_x(&observe(edges, lp));

    let mut edges = Edges::new();
    edges.watch(&lp, identity(), true);
    pass(&mut edges, &mut lp);

    let grab = || Interactive {
        id,
        edges: 0,
        source: InteractiveSource::Client,
        delta: (0.0, 0.0),
        start: None,
        pointer_start: (0.0, 0.0).into(),
        anchor: None,
        updated: false,
        ended: false,
        cancelled: false,
        last_size: None,
    };
    let interactive_path = format!("windows.s{}.interactive", id.0);
    let active = PropValue::Interactive(Some(InteractiveSnapshot {
        op: "move",
        edges: 0,
        seat: "human",
        source: "shortcut",
    }));
    let absent = PropValue::Interactive(None);
    let assert_interactive = |records: Vec<ObservationRecord>, before, after| {
        let changes: Vec<_> = records
            .into_iter()
            .filter_map(|record| match record {
                ObservationRecord::PropsChanged { path, old, new, .. }
                    if path == interactive_path =>
                {
                    Some((old, new))
                }
                _ => None,
            })
            .collect();
        assert_eq!(changes, [(before, after)]);
    };
    const BTN_LEFT: u32 = 0x110;
    motion(&mut lp, 0);
    assert!(interactive::start_shortcut(
        &mut lp.state,
        &window,
        0,
        BTN_LEFT
    ));
    lp.flush_surface_events();
    policy_host::control::apply_interactive(&mut lp);
    assert_interactive(observe(&mut edges, &mut lp), absent.clone(), active.clone());
    let started = Instant::now();
    let mut heard = Vec::new();
    let mut window_deltas = 0;
    for x in 1..=60 {
        motion(&mut lp, x);
        let records = observe(&mut edges, &mut lp);
        for record in &records {
            if let ObservationRecord::PropsChanged { path, .. } = record
                && let Some(leaf) = path
                    .strip_prefix("windows.")
                    .and_then(|path| path.split('.').nth(1))
            {
                assert!(matches!(leaf, "x" | "window_x"), "motion published {path}");
                window_deltas += 1;
            }
        }
        heard.extend(window_x(&records));
    }
    assert_eq!(
        window_deltas,
        2 * heard.len(),
        "only the two X geometry leaves change"
    );
    let intervals = started.elapsed().as_millis() / INTERVAL.as_millis();
    assert_eq!(
        heard[0].1,
        PropValue::F32(401.0),
        "the first move is prompt"
    );
    assert!(
        heard.len() as u128 <= 1 + intervals,
        "60 moves published {} positions in {intervals} intervals: a drag changes a leaf that \
         policy_host::moves does not hold",
        heard.len()
    );

    // The pointer rests: the timer's pass publishes with no further change.
    if let Some(due) = edges.deadline() {
        std::thread::sleep(
            due.saturating_duration_since(Instant::now()) + Duration::from_millis(1),
        );
        heard.extend(pass(&mut edges, &mut lp));
    }
    assert_eq!(heard.last().unwrap().1, PropValue::F32(460.0));
    assert!(edges.deadline().is_none());

    // Moved again, then released in the same pass: no wait.
    motion(&mut lp, 61);
    pass(&mut edges, &mut lp);
    motion(&mut lp, 62);
    heard.extend(pass(&mut edges, &mut lp));
    interactive::release_shortcut(&mut lp.state, BTN_LEFT, SERIAL_COUNTER.next_serial(), 0);
    lp.flush_surface_events();
    policy_host::control::apply_interactive(&mut lp);
    let records = observe(&mut edges, &mut lp);
    heard.extend(window_x(&records));
    assert_interactive(records, active, absent);
    let last = heard.last().unwrap();
    assert_eq!(last.1, PropValue::F32(462.0));
    assert_eq!(last.2, "comp.window", "a held change keeps its cause");
    assert!(edges.deadline().is_none());

    // Released with nothing held, then grabbed again at once: the new drag's
    // first move does not wait for the old one's interval.
    for x in [70, 71] {
        lp.inner.comp.interactive = Some(grab());
        move_to(&mut lp, x);
        assert_eq!(pass(&mut edges, &mut lp).len(), 1, "x={x}");
        lp.inner.comp.interactive = None;
        assert!(pass(&mut edges, &mut lp).is_empty());
    }

    // No grab: a command's moves are never held.
    for x in 100..105 {
        move_to(&mut lp, x);
        assert_eq!(pass(&mut edges, &mut lp).len(), 1, "x={x}");
    }
}

#[test]
fn resize_motion_only_publishes_geometry_after_resizing_starts() {
    const BTN_MIDDLE: u32 = 0x112;
    const RIGHT: u32 = 8;

    let mut h = Harness::new();
    let (surface, _, _) = h.mapped_toplevel(640, 480);
    let id = h
        .comp()
        .registry
        .id_for_handle(&h.handle_of(&surface))
        .unwrap();
    let (mut lp, _event_loop, window) = drag_loop(&mut h);
    let mut edges = Edges::new();
    edges.watch(&lp, identity(), true);
    observe(&mut edges, &mut lp);
    let prefix = format!("windows.s{}.", id.0);
    let window_changes = |edges: &mut Edges, lp: &mut Loop| {
        observe(edges, lp)
            .into_iter()
            .filter_map(|record| match record {
                ObservationRecord::PropsChanged { path, old, new, .. } => path
                    .strip_prefix(&prefix)
                    .map(|leaf| (leaf.to_owned(), (old, new))),
                _ => None,
            })
            .collect::<BTreeMap<_, _>>()
    };
    let active = PropValue::Interactive(Some(InteractiveSnapshot {
        op: "resize",
        edges: RIGHT,
        seat: "human",
        source: "shortcut",
    }));
    let absent = PropValue::Interactive(None);

    motion(&mut lp, 0);
    assert!(interactive::start_shortcut(
        &mut lp.state,
        &window,
        RIGHT,
        BTN_MIDDLE
    ));
    lp.flush_surface_events();
    policy_host::control::apply_interactive(&mut lp);
    assert_eq!(
        window_changes(&mut edges, &mut lp),
        BTreeMap::from([("interactive".to_owned(), (absent.clone(), active.clone()))])
    );

    let started = Instant::now();
    let mut widths = Vec::new();
    for x in 1..=60 {
        motion(&mut lp, x);
        // Ack the configure and attach the corresponding buffer before observing
        // so even a client that repaints on every motion exercises geometry deltas.
        std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
        h.roundtrip();
        let size = h.client.state.toplevel_configures.last().unwrap().size;
        assert_eq!(size, (640 + x, 480));
        h.client.attach(&surface, size.0, size.1);
        h.roundtrip();
        std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);

        let mut changes = window_changes(&mut edges, &mut lp);
        if x == 1 {
            assert_eq!(
                changes.remove("resizing"),
                Some((PropValue::Bool(false), PropValue::Bool(true)))
            );
        }
        if let Some((_, width)) = changes.remove("width") {
            assert_eq!(changes.remove("window_width").unwrap().1, width);
            widths.push(width);
        }
        assert!(changes.is_empty(), "motion {x} published {changes:?}");
    }
    assert_eq!(widths.first(), Some(&PropValue::F32(641.0)));
    let intervals = started.elapsed().as_millis() / INTERVAL.as_millis();
    assert!(
        widths.len() as u128 <= 1 + intervals,
        "60 motions published {} widths in {intervals} intervals",
        widths.len()
    );

    interactive::release_shortcut(&mut lp.state, BTN_MIDDLE, SERIAL_COUNTER.next_serial(), 0);
    lp.flush_surface_events();
    policy_host::control::apply_interactive(&mut lp);
    let mut changes = window_changes(&mut edges, &mut lp);
    assert_eq!(changes.remove("interactive"), Some((active, absent)));
    assert_eq!(
        changes.remove("resizing"),
        Some((PropValue::Bool(true), PropValue::Bool(false)))
    );
    if let Some((_, width)) = changes.remove("width") {
        assert_eq!(changes.remove("window_width").unwrap().1, width);
        widths.push(width);
    }
    assert!(changes.is_empty(), "release published {changes:?}");
    assert_eq!(widths.last(), Some(&PropValue::F32(700.0)));
    assert!(edges.deadline().is_none());
}
