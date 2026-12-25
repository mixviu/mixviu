// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! What a drag puts on the Bus, through the production edge pass.

use std::sync::Arc;
use std::time::{Duration, Instant};

use comp_model::observation::{ObservationRecord, PropValue};
use comp_model::snapshot::PortSnapshot;
use dispatcher::wire::trait_::wire_trait::WireTrait;
use policy_host::moves::INTERVAL;
use policy_host::{Edges, Identity};
use smithay::desktop::Window;
use smithay::reexports::calloop::EventLoop;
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

#[test]
fn a_drag_publishes_a_few_positions_a_second_and_always_the_last_one() {
    let mut h = Harness::new();
    let (surface, _, _) = h.mapped_toplevel(640, 480);
    let id = {
        let handle = h.handle_of(&surface);
        h.comp().registry.id_for_handle(&handle).unwrap()
    };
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
    space.map_element(window.clone(), (0, 0), false);
    space.refresh();

    let move_to = |lp: &mut Loop, x: i32| {
        let space = &mut lp.inner.host_space_mut().state;
        space.map_element(window.clone(), (x, 0), false);
        space.refresh();
        lp.inner.comp.settings_changed("windows", "comp.window");
    };
    // The engine spends its cause notes after every pass, held or not.
    let pass = |edges: &mut Edges, lp: &mut Loop| {
        let records = edges.pass(lp, identity);
        lp.inner.comp.causes.clear();
        window_x(&records)
    };

    let mut edges = Edges::new();
    edges.watch(&lp, identity(), true);
    pass(&mut edges, &mut lp);

    let grab = || Interactive {
        id,
        edges: 0,
        float_on_resize: false,
        delta: (0.0, 0.0),
        start: None,
        pointer_start: (0.0, 0.0).into(),
        anchor: None,
        updated: false,
        ended: false,
        cancelled: false,
        last_size: None,
    };
    lp.inner.comp.interactive = Some(grab());
    let started = Instant::now();
    let mut heard = Vec::new();
    for x in 1..=60 {
        move_to(&mut lp, x);
        heard.extend(pass(&mut edges, &mut lp));
    }
    let intervals = started.elapsed().as_millis() / INTERVAL.as_millis();
    assert_eq!(heard[0].1, PropValue::F32(1.0), "the first move is prompt");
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
    assert_eq!(heard.last().unwrap().1, PropValue::F32(60.0));
    assert!(edges.deadline().is_none());

    // Moved again, then released in the same pass: no wait.
    move_to(&mut lp, 61);
    pass(&mut edges, &mut lp);
    move_to(&mut lp, 62);
    heard.extend(pass(&mut edges, &mut lp));
    lp.inner.comp.interactive = None;
    heard.extend(pass(&mut edges, &mut lp));
    let last = heard.last().unwrap();
    assert_eq!(last.1, PropValue::F32(62.0));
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
