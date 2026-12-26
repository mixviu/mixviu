// SPDX-License-Identifier: MIT OR Apache-2.0
//! App Menu admission through the production compositor control path.
use comp_model::request::{WindowCommand, WindowOp, parse_window_command};
use dispatcher::wire::trait_::wire_trait::WireTrait;
use serde_json::{Value, json};
use smithay::utils::IsAlive;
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

#[test]
fn app_pick_revalidates_the_live_window_and_popup() {
    let actions = Rc::new(RefCell::new(Vec::new()));
    let captured = actions.clone();
    decor::window::menu_services(["term".into(), "calc".into()].into_iter().collect());
    decor::window::action_emitter(move |service, viewport, command| {
        captured
            .borrow_mut()
            .push(json!([service, viewport, command]));
        true
    });

    for case in [
        "current",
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
        let menu = open(&mut lp, id.0);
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
        let args =
            json!({"id":id.0,"generation":generation,"menu_serial":serial,"command":"file.open"});
        let WindowCommand::Op(op) = parse_window_command("comp.window.action", &args).unwrap()
        else {
            panic!("window action must parse");
        };
        let (rc, body) = policy_host::control::window(&mut lp, &op)
            .unwrap()
            .into_wire();
        let body: Value = serde_json::from_str(&body).unwrap();
        if case == "current" {
            assert_eq!(rc, 0, "{body}");
            assert_eq!(body["queued"], true);
            assert_eq!(*actions.borrow(), [json!(["term", "child", "file.open"])]);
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
