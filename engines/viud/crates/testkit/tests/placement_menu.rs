// SPDX-License-Identifier: MIT OR Apache-2.0
//! App Menu admission through the production compositor control path.
use comp_model::{
    observation::ObservationRecord,
    request::{WindowCommand, WindowOp, parse_window_command},
};
use dispatcher::wire::trait_::wire_trait::WireTrait;
use serde_json::{Value, json};
use smithay::{
    input::keyboard::ModifiersState,
    utils::{IsAlive, SERIAL_COUNTER},
};
use std::{cell::RefCell, rc::Rc};
use surfaces::SurfaceRole;
use testkit::Harness;
use world::state::Loop;

fn open(lp: &mut Loop, id: u64) -> Value {
    let reply = policy_host::control::window(lp, &WindowOp::PlacementMenu { id })
        .unwrap()
        .wire_json();
    assert_eq!(reply["open"], true, "{reply}");
    assert_eq!(reply["app"], json!({"service":"term","viewport":"child"}));
    reply
}

fn menu_event(lp: &Loop) -> Value {
    let events = lp.inner.comp.take_placement_events();
    let [ObservationRecord::PlacementRequested { payload, .. }] = events.as_slice() else {
        panic!("expected one menu event");
    };
    payload.clone()
}

#[test]
fn app_pick_revalidates_the_live_window_and_popup() {
    let actions = Rc::new(RefCell::new(Vec::new()));
    let captured = actions.clone();
    decor::window::menu_services(["term".into(), "calc".into()].into_iter().collect());
    decor::window::action_emitter(move |service, viewport, command, caller| {
        captured
            .borrow_mut()
            .push(json!([service, viewport, command, caller]));
        true
    });

    for case in [
        "current",
        "keyboard",
        "driven",
        "other program",
        "panel reporter",
        "serial",
        "generation",
        "live generation",
        "app",
        "closed",
        "replaced",
    ] {
        actions.borrow_mut().clear();
        let mut h = Harness::new();
        let (surface, xdg, top) = h.mapped_toplevel(300, 180);
        top.set_app_id("mix.term.child".into());
        h.roundtrip();
        let handle = h.handle_of(&surface);
        let id = h.comp().registry.id_for_handle(&handle).unwrap();
        let window =
            world::comp::window_for_handle(h.comp(), h.wire.inner.all_world_spaces(), &handle)
                .unwrap();
        let mut lp = h.policy_loop();
        std::mem::swap(&mut h.wire.inner.comp, &mut lp.inner.comp);
        lp.inner.comp.registry.set_workspace(id, 1).unwrap();
        let keyboard = lp.state.seat.seat.get_keyboard().unwrap();
        let root = protocols::window::ident::surface(&window).unwrap();
        let menu = if case == "keyboard" {
            lp.state.focus_keyboard_guarded(
                &keyboard,
                Some(root.clone()),
                SERIAL_COUNTER.next_serial(),
            );
            lp.inner.comp.bindings.ensure("kms-live");
            assert!(world::comp::bindings::key(
                &mut lp,
                57,
                true,
                Some(policy::bindings::keysym::SPACE),
                &ModifiersState {
                    alt: true,
                    ..Default::default()
                },
            ));
            assert!(keyboard.is_grabbed());
            assert!(keyboard.current_focus().is_none());
            let payload = menu_event(&lp);
            assert_eq!(payload["open"], true);
            payload
        } else {
            open(&mut lp, id.0)
        };
        let mut serial = menu["serial"].as_u64().unwrap();
        let mut generation = menu["generation"].as_u64().unwrap();
        match case {
            "serial" => serial += 1,
            "generation" => generation += 1,
            "live generation" => {
                let registry = &mut lp.inner.comp.registry;
                let (current_id, current_generation) = registry
                    .take_role(handle, SurfaceRole::Toplevel, None)
                    .unwrap();
                assert_eq!(current_id, id);
                assert_ne!(current_generation, generation);
                registry.set_mapped(id, true).unwrap();
            }
            "app" => {
                std::mem::swap(&mut h.wire.inner.comp, &mut lp.inner.comp);
                top.set_app_id("mix.calc.other".into());
                h.roundtrip();
                std::mem::swap(&mut h.wire.inner.comp, &mut lp.inner.comp);
                assert_eq!(
                    decor::window::app_menu_target(&window),
                    Some(("calc".into(), "other".into()))
                );
            }
            "closed" => {
                top.destroy();
                xdg.destroy();
                surface.destroy();
                h.roundtrip();
                assert!(!window.alive());
                // Keep the last live registry in the policy loop. Destruction
                // must be fenced even before the lifecycle updates that row.
                assert!(lp.inner.comp.registry.get(id).unwrap().mapped());
            }
            "replaced" => {
                let replacement = open(&mut lp, id.0);
                assert_eq!(replacement["generation"], generation);
                assert_ne!(replacement["serial"], serial);
            }
            _ => {}
        }
        let mut args =
            json!({"id":id.0,"generation":generation,"menu_serial":serial,"command":"file.open"});
        if matches!(case, "driven" | "other program" | "panel reporter") {
            args["driver"] = json!("local:agent");
        }
        let WindowCommand::Op(mut op) = parse_window_command("comp.window.action", &args).unwrap()
        else {
            panic!("window action must parse");
        };
        // Reporting a panel does not make a program the shell.
        if case == "panel reporter" {
            let mut panel = world::comp::panels::Holders::new("example-panel".into(), None);
            panel.reporter = Some("example".into());
            panel.reporter_connection = Some("connection-a".into());
            lp.inner
                .comp
                .panels
                .holders
                .insert(("example-output".into(), "top".into()), panel);
        }
        let WindowOp::Action { asked_by, .. } = &mut op else {
            panic!("window action must parse");
        };
        // The shell's undriven pick is the person's click, with or without a panel.
        asked_by.sender = if matches!(case, "other program" | "panel reporter") {
            "example".into()
        } else {
            "shell".into()
        };
        let (rc, body) = policy_host::control::window(&mut lp, &op)
            .unwrap()
            .into_wire();
        let body: Value = serde_json::from_str(&body).unwrap();
        let caller = match case {
            "current" | "keyboard" => Some(Value::Null),
            "driven" => Some(json!("local:agent")),
            // Neither can speak for the person, nor name somebody else.
            "other program" | "panel reporter" => Some(json!("local:example")),
            _ => None,
        };
        if let Some(caller) = caller {
            assert_eq!(rc, 0, "{body}");
            assert_eq!(body["queued"], true);
            assert_eq!(
                *actions.borrow(),
                [json!(["term", "child", "file.open", caller])]
            );
            if case == "keyboard" {
                assert!(!keyboard.is_grabbed());
                assert_eq!(keyboard.current_focus(), Some(root));
                assert_eq!(
                    menu_event(&lp),
                    json!({"open": false, "id": id.0, "serial": serial})
                );
            }
        } else {
            assert_eq!(rc, 10, "{case}: {body}");
            assert_eq!(body["error"], "menu_unavailable", "{case}");
            assert!(
                body["hint"].as_str().is_some_and(|hint| !hint.is_empty()),
                "{case}"
            );
            assert!(actions.borrow().is_empty(), "{case} must queue no action");
        }
    }
}
