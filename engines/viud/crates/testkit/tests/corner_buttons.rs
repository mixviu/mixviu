// SPDX-License-Identifier: MIT OR Apache-2.0
//! Production Loop adapter, without a GPU, backend or desktop session.
use dispatcher::wire::trait_::wire_trait::WireTrait;
use policy::corner::{Corner, CornerTopic};
use smithay::backend::input::KeyState;
use smithay::input::keyboard::Keycode;
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::calloop::EventLoop;
use world::comp::corners::{enable_panel_input, panel_button};
use world::state::{Loader, Loop, Orchestrator};

#[test]
fn panel_button_uses_cursor_output_raw_accumulator_and_press_modifiers() {
    // Reuse idle_inhibit's renderer-free production Loop construction. Harness
    // supplies only its in-process display; no client windows are created.
    let h = testkit::Harness::new();
    let event_loop: EventLoop<'static, Loop> = EventLoop::try_new().unwrap();
    let kernel = Default::default();
    let worlds = world::world::manager::WorldManager::new(
        world::kind::build::base::spatial(
            world::world::manager::MAIN_WORLD,
            "main",
            vec![Box::new(world::seat::system::pointer::base::PointerSystem)],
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
            socket_name: "testkit-corners".into(),
            display_handle: dh.clone(),
            loop_signal: event_loop.get_signal(),
        },
        kernel,
        worlds,
    );
    let mut lp = Loop::new(inner, &dh, None, event_loop.handle());
    let cursor = Output::new(
        "cursor".into(),
        PhysicalProperties {
            size: (600, 340).into(),
            subpixel: Subpixel::Unknown,
            make: "Example".into(),
            model: "Panel".into(),
            serial_number: "cursor".into(),
        },
    );
    cursor.change_current_state(
        Some(Mode {
            size: (3840, 2160).into(),
            refresh: 60000,
        }),
        None,
        Some(Scale::Fractional(2.5)),
        Some((0, 0).into()),
    );
    let render = &h.wire.inner.output;
    lp.inner.host_space_mut().state.map_output(render, (0, 0));
    lp.inner
        .host_space_mut()
        .state
        .map_output(&cursor, (1920, 0));
    lp.inner.cursor_output = Some(world::state::output_key(&cursor));
    // Deliberately different from cursor_output, with a different mode/scale.
    lp.inner.render_output = Some(world::state::output_key(render));
    let mut holder = world::comp::panels::Holders::new("panel".into(), None);
    holder.reporter = Some("shell".into());
    holder.generation = Some(1);
    lp.inner
        .comp
        .panels
        .holders
        .insert(("cursor".into(), "top".into()), holder);
    lp.inner.pointer_mut().motion = (3840.0, 0.0).into();

    // This test has its own process, so the production startup gate is isolated.
    assert!(!panel_button(&mut lp, 0x110, true));
    assert!(lp.inner.comp.corners.take_topics().is_empty());
    enable_panel_input();
    let keyboard = lp.state.seat.seat.get_keyboard().expect("Loop keyboard");
    for shift in [false, true] {
        if shift {
            keyboard.input_intercept(
                &mut lp.state,
                Keycode::new(50),
                KeyState::Pressed,
                |_, _, _| (),
            );
            assert!(keyboard.modifier_state().shift);
        }
        assert!(
            panel_button(&mut lp, 0x110, true),
            "seat must stop client routing"
        );
        // Shift released before the mouse release must not change its action.
        if shift {
            keyboard.input_intercept(
                &mut lp.state,
                Keycode::new(50),
                KeyState::Released,
                |_, _, _| (),
            );
        }
        assert!(panel_button(&mut lp, 0x110, false));
        let topics = lp.inner.comp.corners.take_topics();
        let clicks: Vec<_> = topics
            .iter()
            .filter_map(|topic| match topic {
                CornerTopic::ClickedV2 {
                    output,
                    corner,
                    modifiers,
                    ..
                } => Some((output.as_str(), *corner, modifiers.as_slice())),
                _ => None,
            })
            .collect();
        let modifiers: &[&str] = if shift { &["shift"] } else { &[] };
        assert_eq!(clicks, [("cursor", Corner::TopRight, modifiers)]);
        assert!(!panel_button(&mut lp, 0x110, false));
        assert!(lp.inner.comp.corners.take_topics().is_empty());
    }
}
