// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
// The region, agent-control and agent-seat argument parsers, the engine-free
// request tests, and the classify, error_code and key-order tests at the end.
// The long-admission test reads `LongOp::admission_timeout` directly.

use super::*;

#[test]
fn tiles_split_refuses_invalid_specs_with_the_accepted_forms() {
    for spec in [
        json!(null),
        json!({}),
        json!({"fraction":0.09}),
        json!({"fraction":0.91}),
        json!({"fraction":0.5,"slot":"left"}),
        json!({"fraction":0.5,"layout":"tree"}),
        json!({"fraction":0.5,"fill":"true"}),
        json!({"slot":"top_left","px":200}),
        json!({"slot":"right","px":0}),
        json!({"slot":"right","px":9.5}),
        json!({"slot":"right","px":2147483648_u64}),
        json!({"slot":"right","aspect":0}),
        json!({"slot":"right","aspect":"auto"}),
        json!({"slot":"right","aspect":"client","px":200}),
        json!({"aspect":"client"}),
        json!({"slot":"right","aspect":0.45,"px":200}),
        json!({"slot":"right","aspect":0.45,"typo":true}),
    ] {
        let (_, body) = classify("comp.tiles.split", &json!({"spec":spec}), false)
            .expect_err("invalid split accepted");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["error"], "invalid_argument");
        assert_eq!(body["hint"], crate::tiling::SPLIT_FORMS);
    }
}

#[test]
fn fullscreen_recovery_is_focused_and_accepts_no_client_target() {
    assert!(matches!(
        parse_window_command("comp.window.exit_fullscreen", &json!({})).unwrap(),
        WindowCommand::Op(WindowOp::ExitFullscreen)
    ));
    assert!(parse_window_command("comp.window.exit_fullscreen", &json!({"id":1})).is_err());
}

#[test]
fn composition_transform_is_atomic_strict_and_invertible() {
    let body = json!({"id":7,"generation":3,
        "scale":{"factor":0.5,"anchor":{"x":100,"y":80}},
        "translate":{"x":20,"y":-10}});
    let WindowCommand::Op(WindowOp::Place(spec)) =
        parse_window_command("comp.window.place", &body).unwrap()
    else {
        panic!("place");
    };
    let mut visual = VisualAttributes::default();
    visual.update(&spec);
    assert_eq!(
        visual.inverse(LogicalOffset { x: 170.0, y: 110.0 }),
        Some(LogicalOffset { x: 200.0, y: 160.0 })
    );
    for invalid in [
        json!({"factor":-1,"anchor":{"x":0,"y":0}}),
        json!({"factor":65,"anchor":{"x":0,"y":0}}),
        json!({"factor":1e-310,"anchor":{"x":0,"y":0}}),
        json!({"factor":1}),
        json!({"factor":1,"anchor":{"x":0,"y":0,"z":0}}),
    ] {
        assert!(
            parse_window_command(
                "comp.window.place",
                &json!({"id":7,"generation":3,"scale":invalid})
            )
            .is_err()
        );
    }
    let WindowCommand::Op(WindowOp::Place(reset)) = parse_window_command(
        "comp.window.place",
        &json!({"id":7,"generation":3,"scale":null,"translate":null}),
    )
    .unwrap() else {
        panic!("place");
    };
    visual.update(&reset);
    assert_eq!(visual, VisualAttributes::default());
    visual.scale.factor = 0.0;
    assert!(visual.inverse(LogicalOffset::default()).is_none());
    for factor in [1e-310, 1e-7, f64::NAN, f64::INFINITY] {
        visual.scale.factor = factor;
        assert!(
            visual
                .inverse(LogicalOffset {
                    x: 100.0,
                    y: -100.0
                })
                .is_none()
        );
    }
    visual.scale.factor = 1e-6;
    assert!(
        visual
            .inverse(LogicalOffset { x: 1.0, y: 2.0 })
            .unwrap()
            .x
            .is_finite()
    );
    assert!(
        visual
            .inverse(LogicalOffset {
                x: f64::MAX,
                y: 0.0
            })
            .is_none()
    );
}

#[test]
fn placement_commands_have_strict_arguments_and_distinct_classes() {
    use crate::catalogue::{CommandFamily, command_family, read_only};
    for placement in ["floating", "maximized", "tiled"] {
        let mut body = json!({"id":7,"generation":3,"placement":placement});
        if placement == "tiled" {
            body["slot"] = json!("top_left");
        }
        assert!(matches!(
            classify("comp.window.place_as", &body, false),
            Ok(Request::Window(WindowOp::PlaceAs { .. }))
        ));
    }
    for slot in [Value::Null, json!("bogus"), json!(1)] {
        let err = classify(
            "comp.window.place_as",
            &json!({"id":7,"generation":3,"placement":"tiled","slot":slot}),
            false,
        )
        .unwrap_err();
        assert_eq!(
            serde_json::from_str::<Value>(&err.1).unwrap()["error"],
            "invalid_argument"
        );
    }
    for body in [
        json!({"id":7,"generation":3,"placement":"tiled"}),
        json!({"id":7,"generation":3,"placement":"floating","slot":"left"}),
    ] {
        assert!(classify("comp.window.place_as", &body, false).is_err());
    }
    for direction in ["left", "right", "up", "down"] {
        assert!(matches!(
            classify(
                "comp.window.tile_key",
                &json!({"id":7,"generation":3,"direction":direction}),
                false
            ),
            Ok(Request::Window(WindowOp::TileKey { .. }))
        ));
    }
    for (command, body) in [
        (
            "comp.window.place_as",
            json!({"id":7,"placement":"floating"}),
        ),
        (
            "comp.window.tile_key",
            json!({"id":7,"generation":3,"direction":"north"}),
        ),
        ("comp.window.tile_key", json!({"id":7,"direction":"left"})),
        ("comp.tiles.get", json!({"workspace":0})),
        ("comp.tiles.get", json!({"workspace":1,"typo":true})),
    ] {
        assert!(classify(command, &body, false).is_err(), "{command} {body}");
    }
    assert!(matches!(
        classify("comp.tiles.get", &json!({}), false),
        Ok(Request::Window(WindowOp::TilesGet { .. }))
    ));
    assert_eq!(
        command_family("comp.tiles.get"),
        Some(CommandFamily::Direct)
    );
    assert!(read_only("comp.tiles.get"));
    assert!(!read_only("comp.window.place_as"));
    assert!(!read_only("comp.window.tile_key"));
}
use crate::reply::{validate_service_name, with_error_code};
use crate::snapshot::ReadScopes;
use surfaces::WindowTargetError;

#[test]
fn region_arguments_are_strict_and_leave_reply_margin() {
    for args in [
        json!({"timeout_ms":0}),
        json!({"timeout_ms":55_001}),
        json!({"timeout_ms":2.5}),
        json!({"output":""}),
        json!({"region":{}}),
    ] {
        assert!(parse_region_select(&args).is_err(), "{args}");
    }
    let op = parse_region_select(&json!({"output":"Output-1","timeout_ms":55_000})).unwrap();
    assert_eq!(op.budget(), Duration::from_secs(59));
    assert!(op.budget() < LONG_COMMAND_MAX);
    let reply_budget = Duration::from_secs(55) + REGION_CLEANUP_BUDGET;
    assert_eq!(reply_budget, Duration::from_secs(58));
    assert_eq!(op.budget(), reply_budget + Duration::from_secs(1));
    assert_eq!(
        op.budget().min(LONG_COMMAND_MAX) + LONG_COMMAND_SLACK,
        reply_budget + Duration::from_secs(2)
    );
    assert!(
        matches!(parse_region_select(&json!({})).unwrap(),LongOp::RegionSelect {output:None,timeout} if timeout==Duration::from_secs(30))
    );
}

#[test]
fn state_commands_are_registered_fenced_and_strict() {
    for (command, state, enabled) in [
        ("comp.window.maximize", WindowState::Maximized, true),
        ("comp.window.unmaximize", WindowState::Maximized, false),
        ("comp.window.fullscreen", WindowState::Fullscreen, true),
        ("comp.window.unfullscreen", WindowState::Fullscreen, false),
    ] {
        assert_eq!(window_command(command), Some(command));
        assert_eq!(
            parse_window_command(command, &json!({"id":7,"generation":3})),
            Ok(WindowCommand::Op(WindowOp::State {
                id: 7,
                generation: 3,
                state,
                enabled,
                output: None
            }))
        );
        for args in [
            json!({}),
            json!({"id":7}),
            json!({"id":7,"generation":null}),
            json!({"id":7,"generation":3,"typo":true}),
        ] {
            assert!(
                parse_window_command(command, &args).is_err(),
                "{command}: {args}"
            );
        }
        let output = json!({"id":7,"generation":3,"output":"Output-1"});
        assert_eq!(
            parse_window_command(command, &output).is_ok(),
            matches!(command, "comp.window.fullscreen" | "comp.window.maximize")
        );
    }
    assert!(
        parse_window_command(
            "comp.window.fullscreen",
            &json!({"id":7,"generation":3,"output":""})
        )
        .is_err()
    );
}

#[test]
fn maximize_output_is_optional_and_strict() {
    assert_eq!(
        parse_window_command(
            "comp.window.maximize",
            &json!({"id":7,"generation":3,"output":"o_secondary"})
        ),
        Ok(WindowCommand::Op(WindowOp::State {
            id: 7,
            generation: 3,
            state: WindowState::Maximized,
            enabled: true,
            output: Some("o_secondary".into())
        }))
    );
    for output in [json!(""), json!(false), json!(3)] {
        assert!(
            parse_window_command(
                "comp.window.maximize",
                &json!({"id":7,"generation":3,"output":output})
            )
            .is_err()
        );
    }
}

#[test]
fn state_waits_parse_and_name_the_committed_condition() {
    for until in [
        WaitUntil::Maximized,
        WaitUntil::Unmaximized,
        WaitUntil::Fullscreen,
        WaitUntil::Unfullscreen,
    ] {
        assert!(matches!(parse_window_command("comp.window.wait", &json!({
            "match":{"id":7,"generation":3}, "until":until.name(),
        })), Ok(WindowCommand::Long(LongOp::Wait(spec))) if spec.until == until));
    }
}

#[test]
fn targeted_input_is_strict_and_sequences_share_the_parser() {
    for (command, mut args) in [
        ("comp.input.key", json!({"key":"a"})),
        ("comp.input.key", json!({"text":"hello"})),
        ("comp.input.pointer.button", json!({"button":"left"})),
    ] {
        args["seat"] = json!("human");
        args["window"] = json!({"id":7,"generation":3});
        assert!(matches!(
            parse_input_op(command, &args),
            Ok(InputOp::Targeted {
                id: 7,
                generation: 3,
                raise: true,
                ..
            })
        ));
        args["raise"] = json!(false);
        assert!(matches!(
            parse_input_op(command, &args),
            Ok(InputOp::Targeted { raise: false, .. })
        ));
        assert!(parse_sequence(&json!({"steps":[{"command":command,"args":args}]})).is_ok());
        for window in [
            json!({"id":7}),
            json!({"generation":3}),
            json!({"id":7,"generation":3,"raise":true}),
            json!(7),
        ] {
            args["window"] = window;
            assert!(parse_input_op(command, &args).is_err(), "{command}: {args}");
        }
        args.as_object_mut().unwrap().remove("window");
        assert!(
            parse_input_op(command, &args).is_err(),
            "raise needs window"
        );
    }
}

#[test]
fn seat_defaults_raise_policy_and_release_all_are_explicit() {
    let bare = parse_input_op("comp.input.key", &json!({"key":"a","raise":true}))
        .unwrap_err()
        .wire_json();
    let human = parse_input_op(
        "comp.input.key",
        &json!({"seat":"human","key":"a","raise":true}),
    )
    .unwrap_err()
    .wire_json();
    assert_eq!(bare, human);
    assert_eq!(bare["range"], "requires window");
    let window = json!({"id":1,"generation":2});
    assert!(matches!(
        parse_input_op(
            "comp.input.key",
            &json!({"window":window,"key":"a","seat":"human"})
        )
        .unwrap(),
        InputOp::Targeted { raise: true, .. }
    ));
    let InputOp::OnSeat { seat, op } =
        parse_input_op("comp.input.key", &json!({"window":window,"key":"a"})).unwrap()
    else {
        panic!("default agent wrapper")
    };
    assert_eq!(seat, SeatKind::Agent);
    assert!(matches!(*op, InputOp::Targeted { raise: false, .. }));
    assert!(
        parse_input_op(
            "comp.input.key",
            &json!({"window":window,"key":"a","raise":true})
        )
        .is_err()
    );
    let InputOp::OnSeat { seat, op } = parse_input_op(
        "comp.input.key",
        &json!({"window":window,"key":"a","seat":"agent"}),
    )
    .unwrap() else {
        panic!("agent wrapper")
    };
    assert_eq!(seat, SeatKind::Agent);
    assert!(matches!(*op, InputOp::Targeted { raise: false, .. }));
    assert!(
        parse_input_op(
            "comp.input.key",
            &json!({"window":window,"key":"a","seat":"agent","raise":true})
        )
        .is_err()
    );
    for seat in [json!(null), json!(false), json!("other")] {
        assert!(parse_input_op("comp.input.key", &json!({"key":"a","seat":seat})).is_err());
    }
    assert_eq!(
        parse_input_op("comp.input.release_all", &json!({})).unwrap(),
        InputOp::ReleaseAll
    );
    assert_eq!(
        parse_input_op("comp.input.release_all", &json!({"seat":"human"})).unwrap(),
        InputOp::OnSeat {
            seat: SeatKind::Human,
            op: Box::new(InputOp::ReleaseAll)
        }
    );
    assert_eq!(
        parse_input_op("comp.input.release_all", &json!({"seat":"agent"})).unwrap(),
        InputOp::OnSeat {
            seat: SeatKind::Agent,
            op: Box::new(InputOp::ReleaseAll)
        }
    );
    assert_eq!(
        parse_input_op("comp.input.release_all", &Value::Null).unwrap(),
        InputOp::ReleaseAll
    );
}

#[test]
fn every_delivery_command_defaults_to_agent_and_bare_sequence_cleanup_stays_both() {
    assert_eq!(DEFAULT_INPUT_SEAT, SeatKind::Agent);
    for (command, args) in [
        ("comp.input.key", json!({"key":"a"})),
        ("comp.input.key", json!({"text":"a"})),
        ("comp.input.pointer.move", json!({"x":1,"y":2})),
        ("comp.input.pointer.button", Value::Null),
        ("comp.input.pointer.scroll", json!({"dy":15})),
    ] {
        assert!(
            matches!(
                parse_input_op(command, &args).unwrap(),
                InputOp::OnSeat {
                    seat: SeatKind::Agent,
                    ..
                }
            ),
            "{command}"
        );
    }
    let LongOp::Sequence(steps) = parse_sequence(&json!({"steps":[
        {"command":"comp.input.key","args":{"text":"a"}},
        {"command":"comp.input.key","args":{"text":"b","seat":"human"}},
        {"command":"comp.input.release_all"}
    ]}))
    .unwrap() else {
        panic!("default sequence")
    };
    assert!(matches!(
        steps[0].op,
        InputOp::OnSeat {
            seat: SeatKind::Agent,
            ..
        }
    ));
    assert_eq!(steps[1].op, InputOp::Text("b".into()));
    assert_eq!(steps[2].op, InputOp::ReleaseAll);
}

#[test]
fn sequence_seat_is_inherited_and_each_step_can_override_it() {
    let LongOp::SeatedSequence { seat, steps } = parse_sequence(&json!({"seat":"agent","steps":[
        {"command":"comp.input.key","args":{"text":"a"}},
        {"command":"comp.input.key","args":{"text":"b","seat":"human"}},
        {"command":"comp.input.release_all"}
    ]}))
    .unwrap() else {
        panic!("seated sequence")
    };
    assert_eq!(seat, SeatKind::Agent);
    assert!(matches!(
        steps[0].op,
        InputOp::OnSeat {
            seat: SeatKind::Agent,
            ..
        }
    ));
    assert_eq!(steps[1].op, InputOp::Text("b".into()));
    assert!(matches!(
        steps[2].op,
        InputOp::OnSeat {
            seat: SeatKind::Agent,
            ..
        }
    ));
}

/// The command-to-scope mapping is the only production path into the
/// scoped snapshot: pin it,
/// and pin that a list prefix and its scope agree at segment boundaries.
#[test]
fn read_scope_names_each_snapshot_commands_subtree() {
    let list = |prefix: &str| read_scope("comp.props.list", &json!({ "prefix": prefix }));
    assert_eq!(list("windows"), Some("windows".to_string()));
    assert_eq!(list("windows.s3"), Some("windows.s3".to_string()));
    assert_eq!(list("windows.s"), Some("windows.s".to_string()));
    assert_eq!(
        read_scope("comp.props.list", &json!({})),
        None,
        "no prefix: whole tree"
    );
    assert_eq!(
        read_scope("comp.props.get", &json!({ "path": "windows.s3.visible" })),
        Some("windows.s3.visible".to_string())
    );
    assert_eq!(
        read_scope("comp.props.describe", &json!({ "path": "windows.s3" })),
        Some("windows.s3".to_string())
    );
    assert_eq!(
        read_scope("comp.info", &json!({})),
        Some("info".to_string())
    );
    assert_eq!(read_scope("comp.windows.list", &json!({})), None);
    assert_eq!(
        read_scope("comp.session.get", &json!({})),
        Some("session".to_string())
    );
    // A scope reaches its own subtree and no sibling; a mid-segment
    // prefix scopes nothing, exactly as the list itself matches nothing.
    let mut scopes = ReadScopes::Paths(Vec::new());
    scopes.add(list("windows.s3").as_deref());
    assert!(scopes.wants("windows.s3.presentation"));
    assert!(!scopes.wants("windows.s30.presentation"));
    let mut partial = ReadScopes::Paths(Vec::new());
    partial.add(list("windows.s").as_deref());
    assert!(!partial.wants("windows.s3.presentation"));
}

#[test]
fn session_get_is_a_snapshot_read_and_refuses_malformed_json() {
    for args in [Value::Null, json!({})] {
        assert!(matches!(
            classify("comp.session.get", &args, false),
            Ok(Request::Read {
                command: "comp.session.get",
                scope: Some(scope),
            }) if scope == "session"
        ));
    }
    assert!(classify("comp.session.get", &Value::Null, true).is_err());
    assert!(classify("comp-nested.session.get", &json!({}), false).is_err());
}

#[test]
fn service_name_validation_matches_abp_grammar() {
    for valid in ["comp", "comp-nested", "a0"] {
        assert!(validate_service_name(valid).is_ok(), "{valid}");
    }
    for invalid in ["c", "Comp", "comp_nested", "-comp", "comp-é"] {
        assert!(validate_service_name(invalid).is_err(), "{invalid}");
    }
}

#[test]
fn window_command_arguments_parse_with_both_or_neither_target_fields() {
    assert_eq!(
        parse_window_op("comp.window.restore", &Value::Null),
        Ok(WindowOp::Restore {
            target: None,
            activate: true
        })
    );
    assert_eq!(
        parse_window_op("comp.window.restore", &json!({})),
        Ok(WindowOp::Restore {
            target: None,
            activate: true
        })
    );
    assert_eq!(
        parse_window_op("comp.window.restore", &json!({"id": 7, "generation": 3})),
        Ok(WindowOp::Restore {
            target: Some((7, 3)),
            activate: true
        })
    );
    assert_eq!(
        parse_window_op(
            "comp.window.restore",
            &json!({"id": 7, "generation": 3, "activate": false})
        ),
        Ok(WindowOp::Restore {
            target: Some((7, 3)),
            activate: false
        })
    );
    assert!(
        parse_window_op("comp.window.restore", &json!({"activate": "no"})).is_err(),
        "activate is a bool"
    );
    assert!(
        parse_window_op(
            "comp.window.minimize",
            &json!({"id": 7, "generation": 3, "activate": false})
        )
        .is_err(),
        "minimize takes no activate"
    );
    assert_eq!(
        parse_window_op("comp.window.minimize", &json!({"id": 7, "generation": 3})),
        Ok(WindowOp::Minimize {
            id: 7,
            generation: 3
        })
    );
    for (command, args, field) in [
        ("comp.window.restore", json!({"id": 7}), "generation"),
        ("comp.window.restore", json!({"generation": 3}), "id"),
        (
            "comp.window.restore",
            json!({"id": "7", "generation": 3}),
            "id",
        ),
        (
            "comp.window.restore",
            json!({"id": 7, "generation": -1}),
            "generation",
        ),
        ("comp.window.restore", json!([7, 3]), "args"),
        ("comp.window.minimize", json!({}), "id"),
        ("comp.window.minimize", json!({"id": 7}), "generation"),
    ] {
        let Err(reply) = parse_window_op(command, &args) else {
            panic!("{command} {args} must be refused");
        };
        let (rc, body) = reply.into_wire();
        let body = serde_json::from_str::<Value>(&body).unwrap();
        assert_eq!(rc, 10, "{command} {args}");
        assert_eq!(body["error"], "invalid_value", "{command} {args}");
        assert_eq!(body["path"], field, "{command} {args}");
    }
}

#[test]
fn stats_command_arguments_name_a_window_or_a_source() {
    let window = StatsTarget::Window {
        id: 7,
        generation: 3,
    };
    assert_eq!(
        parse_stats_op("comp.window.stats", &json!({"id": 7, "generation": 3})),
        Ok(WindowOp::Stats {
            target: window.clone(),
            samples: STATS_RING,
        })
    );
    assert_eq!(
        parse_stats_op(
            "comp.window.stats",
            &json!({"source": "scene", "registration": 2, "samples": 0})
        ),
        Ok(WindowOp::Stats {
            target: StatsTarget::Source {
                id: "scene".into(),
                registration: Some(2),
            },
            samples: 0,
        })
    );
    assert_eq!(
        parse_stats_op("comp.window.stats.reset", &Value::Null),
        Ok(WindowOp::StatsReset { target: None })
    );
    assert_eq!(
        parse_stats_op(
            "comp.window.stats.reset",
            &json!({"id": 7, "generation": 3})
        ),
        Ok(WindowOp::StatsReset {
            target: Some(window)
        })
    );
    assert_eq!(
        parse_stats_op("comp.window.stats.reset", &json!({"source": "scene"})),
        Ok(WindowOp::StatsReset {
            target: Some(StatsTarget::Source {
                id: "scene".into(),
                registration: None,
            })
        })
    );
    for (command, args, field) in [
        (
            "comp.window.stats",
            json!({"id": 7, "generation": 3, "source": "scene"}),
            "source",
        ),
        ("comp.window.stats", json!({}), "id"),
        ("comp.window.stats", json!({"id": 7}), "generation"),
        ("comp.window.stats", json!({"source": "Bad.Id"}), "source"),
        ("comp.window.stats", json!({"source": 7}), "source"),
        (
            "comp.window.stats",
            json!({"source": "scene", "samples": 513}),
            "samples",
        ),
        (
            "comp.window.stats",
            json!({"id": 7, "generation": 3, "registration": 1}),
            "registration",
        ),
        (
            "comp.window.stats.reset",
            json!({"registration": 1}),
            "source",
        ),
        ("comp.window.stats.reset", json!({"generation": 3}), "id"),
        ("comp.window.stats.reset", json!([1]), "args"),
    ] {
        let Err(reply) = parse_stats_op(command, &args) else {
            panic!("{command} {args} must be refused");
        };
        let (rc, body) = reply.into_wire();
        let body = serde_json::from_str::<Value>(&body).unwrap();
        assert_eq!(rc, 10, "{command} {args}");
        assert_eq!(body["error"], "invalid_value", "{command} {args}");
        assert_eq!(body["path"], field, "{command} {args}");
    }
    let reply = parse_stats_op("comp.window.stats.reset", &json!({"samples": 1}))
        .expect_err("reset takes no samples");
    let body = serde_json::from_str::<Value>(&reply.into_wire().1).unwrap();
    assert_eq!(body["error"], "invalid_args");
    assert_eq!(body["field"], "samples");
}

#[test]
fn window_command_unknown_fields_are_refused_by_name() {
    for command in ["comp.window.restore", "comp.window.minimize"] {
        let reply = parse_window_op(command, &json!({"id": 7, "gen": 3}))
            .expect_err("a typo must not be ignored");
        let (rc, body) = reply.into_wire();
        assert_eq!(rc, 10);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            if command == "comp.window.restore" {
                json!({"error": "invalid_args", "field": "gen", "allowed": ["id", "generation", "activate"]})
            } else {
                json!({"error": "invalid_args", "field": "gen", "allowed": ["id", "generation"]})
            },
            "{command}"
        );
    }
}

#[test]
fn menu_serial_binds_the_extended_action_id_to_a_popup() {
    let command = "é".repeat(APP_MENU_STRING_BYTES / 2);
    let args = json!({"id":7,"generation":3,"menu_serial":8,"command":command});
    assert_eq!(
        parse_window_command("comp.window.action", &args),
        Ok(WindowCommand::Op(WindowOp::Action {
            id: 7,
            generation: 3,
            command: command.clone(),
            menu_serial: Some(8),
            asked_by: ActionSender::default(),
        }))
    );
    let mut driven = args.clone();
    driven["driver"] = json!("local:example");
    assert!(matches!(
        parse_window_command("comp.window.action", &driven),
        Ok(WindowCommand::Op(WindowOp::Action { asked_by, .. }))
            if asked_by.driver.as_deref() == Some("local:example")
    ));
    for invalid in [json!(7), json!(""), json!("a\nb"), json!("x".repeat(257))] {
        driven["driver"] = invalid;
        assert!(parse_window_command("comp.window.action", &driven).is_err());
    }
    let mut without_serial = args.clone();
    without_serial
        .as_object_mut()
        .unwrap()
        .remove("menu_serial");
    assert!(parse_window_command("comp.window.action", &without_serial).is_err());
    for invalid in [format!("{command}x"), "file\n.open".into(), String::new()] {
        let mut args = args.clone();
        args["command"] = json!(invalid);
        assert!(parse_window_command("comp.window.action", &args).is_err());
    }
}

#[test]
fn step_eight_window_commands_parse_and_refuse_by_field() {
    assert_eq!(
        parse_window_command(
            "comp.window.action",
            &json!({"id":7,"generation":3,"command":"file.save"})
        ),
        Ok(WindowCommand::Op(WindowOp::Action {
            id: 7,
            generation: 3,
            command: "file.save".into(),
            menu_serial: None,
            asked_by: ActionSender::default(),
        }))
    );
    for args in [
        json!({"id":7,"generation":3}),
        json!({"id":7,"command":"file.save"}),
        json!({"id":7,"generation":3,"command":""}),
        json!({"id":7,"generation":3,"command":"file.save","enabled":true}),
    ] {
        assert!(parse_window_command("comp.window.action", &args).is_err());
    }
    assert_eq!(
        parse_window_command("comp.window.menu", &json!({"id": 7, "generation": 3})),
        Ok(WindowCommand::Op(WindowOp::Menu {
            id: 7,
            generation: 3,
            location: None,
        }))
    );
    for args in [
        json!({"id":7}),
        json!({"generation":3}),
        json!({"id":7,"generation":3,"side":"left"}),
    ] {
        assert!(parse_window_command("comp.window.menu", &args).is_err());
    }
    assert_eq!(
        parse_window_command("comp.window.focus", &json!({"id": 7, "generation": 3})),
        Ok(WindowCommand::Op(WindowOp::Focus {
            id: 7,
            generation: 3,
            raise: true
        }))
    );
    assert_eq!(
        parse_window_command(
            "comp.window.focus",
            &json!({"id": 7, "generation": 3, "raise": false})
        ),
        Ok(WindowCommand::Op(WindowOp::Focus {
            id: 7,
            generation: 3,
            raise: false
        }))
    );
    assert_eq!(
        parse_window_command("comp.window.raise", &json!({"id": 7, "generation": 3})),
        Ok(WindowCommand::Op(WindowOp::Raise {
            id: 7,
            generation: 3
        }))
    );
    assert_eq!(
        parse_window_command("comp.window.close", &json!({"id": 7, "generation": 3})),
        Ok(WindowCommand::Op(WindowOp::Close {
            id: 7,
            generation: 3
        }))
    );
    assert_eq!(
        parse_window_command(
            "comp.window.close",
            &json!({"id": 7, "generation": 3, "force": true})
        ),
        Ok(WindowCommand::Long(LongOp::ForceClose {
            id: 7,
            generation: 3,
            timeout: CLOSE_FORCE_DEFAULT
        }))
    );
    assert_eq!(
        parse_window_command(
            "comp.window.close",
            &json!({"id": 7, "generation": 3, "force": true, "timeout_ms": 250})
        ),
        Ok(WindowCommand::Long(LongOp::ForceClose {
            id: 7,
            generation: 3,
            timeout: Duration::from_millis(250)
        }))
    );
    assert_eq!(
        parse_window_command(
            "comp.window.place",
            &json!({"id": 7, "generation": 3, "output": "o_x", "x": 10, "height": 300})
        ),
        Ok(WindowCommand::Op(WindowOp::Place(PlaceSpec {
            id: 7,
            generation: 3,
            output: Some("o_x".into()),
            x: Some(10.0),
            y: None,
            width: None,
            height: Some(300),
            opacity: None,
            z: None,
            visible: None,
            clip: None,
            scale: None,
            translate: None,
        })))
    );
    assert_eq!(
        parse_window_command(
            "comp.window.wait",
            &json!({"match": {"app_id": "a", "title_contains": "b"}, "until": "presented"})
        ),
        Ok(WindowCommand::Long(LongOp::Wait(WaitSpec {
            window: WindowMatch {
                app_id: Some("a".into()),
                title_contains: Some("b".into()),
                ..WindowMatch::default()
            },
            until: WaitUntil::Presented,
            timeout: WINDOW_WAIT_DEFAULT,
        })))
    );
    assert_eq!(
        parse_window_command(
            "comp.window.wait",
            &json!({
                "match": {"id": 7},
                "until": "size",
                "width": 500,
                "height": 300,
                "timeout_ms": 60_000,
            })
        ),
        Ok(WindowCommand::Long(LongOp::Wait(WaitSpec {
            window: WindowMatch {
                id: Some(7),
                ..WindowMatch::default()
            },
            until: WaitUntil::Size {
                width: 500,
                height: 300
            },
            timeout: LONG_COMMAND_MAX,
        })))
    );

    for (command, args, path) in [
        ("comp.window.focus", json!({"id": 7}), "generation"),
        (
            "comp.window.focus",
            json!({"id": 7, "generation": 3, "raise": 1}),
            "raise",
        ),
        ("comp.window.raise", json!({"generation": 3}), "id"),
        (
            "comp.window.close",
            json!({"id": 7, "generation": 3, "timeout_ms": 5}),
            "timeout_ms",
        ),
        (
            "comp.window.close",
            json!({"id": 7, "generation": 3, "force": true, "timeout_ms": 60_001}),
            "timeout_ms",
        ),
        ("comp.window.place", json!({"id": 7, "generation": 3}), "x"),
        (
            "comp.window.place",
            json!({"id": 7, "generation": 3, "width": 0}),
            "width",
        ),
        (
            "comp.window.place",
            json!({"id": 7, "generation": 3, "y": "1"}),
            "y",
        ),
        ("comp.window.wait", json!({"until": "mapped"}), "match"),
        (
            "comp.window.wait",
            json!({"match": {}, "until": "mapped"}),
            "match",
        ),
        (
            "comp.window.wait",
            json!({"match": {"generation": 3}, "until": "mapped"}),
            "match.id",
        ),
        ("comp.window.wait", json!({"match": {"id": 7}}), "until"),
        (
            "comp.window.wait",
            json!({"match": {"id": 7}, "until": "resized"}),
            "until",
        ),
        (
            "comp.window.wait",
            json!({"match": {"id": 7}, "until": "size", "width": 5}),
            "width",
        ),
        (
            "comp.window.wait",
            json!({"match": {"id": 7}, "until": "mapped", "height": 5}),
            "width",
        ),
        (
            "comp.window.wait",
            json!({"match": {"id": 7}, "until": "mapped", "timeout_ms": 0}),
            "timeout_ms",
        ),
    ] {
        let body = refusal(parse_window_command(command, &args).expect_err("refused"));
        assert_eq!(body["error"], "invalid_value", "{command} {args}: {body}");
        assert_eq!(body["path"], path, "{command} {args}: {body}");
    }
    for (command, args, field) in [
        (
            "comp.window.focus",
            json!({"id": 7, "generation": 3, "rise": true}),
            "rise",
        ),
        (
            "comp.window.close",
            json!({"id": 7, "generation": 3, "kill": true}),
            "kill",
        ),
        (
            "comp.window.place",
            json!({"id": 7, "generation": 3, "w": 5}),
            "w",
        ),
        (
            "comp.window.wait",
            json!({"match": {"appid": "x"}, "until": "mapped"}),
            "match.appid",
        ),
        (
            "comp.window.wait",
            json!({"match": {"id": 1}, "until": "mapped", "for": 1}),
            "for",
        ),
    ] {
        let body = refusal(parse_window_command(command, &args).expect_err("typo refused"));
        assert_eq!(body["error"], "invalid_args", "{command}");
        assert_eq!(body["field"], field, "{command}");
    }
}

/// `comp.workspace.switch` / `comp.window.send_to_workspace`: `index`
/// is `>= 1`, `next` or `prev` (0 is `invalid_value` at the parser),
/// `wrap` defaults on, `follow` off, and a typo is refused by name.
#[test]
fn workspace_commands_parse_and_refuse_by_field() {
    assert!(window_command("comp.workspace.switch").is_some());
    assert!(window_command("comp.window.send_to_workspace").is_some());
    assert_eq!(
        parse_window_command("comp.workspace.switch", &json!({"index": "next"})),
        Ok(WindowCommand::Op(WindowOp::SwitchWorkspace {
            output: None,
            index: WorkspaceIndex::Next,
            wrap: true,
        }))
    );
    assert_eq!(
        parse_window_command(
            "comp.workspace.switch",
            &json!({"index": 3, "output": "o_x", "wrap": false})
        ),
        Ok(WindowCommand::Op(WindowOp::SwitchWorkspace {
            output: Some("o_x".into()),
            index: WorkspaceIndex::Absolute(3),
            wrap: false,
        }))
    );
    assert_eq!(
        parse_window_command("comp.workspace.switch", &json!({"index": "prev"})),
        Ok(WindowCommand::Op(WindowOp::SwitchWorkspace {
            output: None,
            index: WorkspaceIndex::Prev,
            wrap: true,
        }))
    );
    assert_eq!(
        parse_window_command(
            "comp.window.send_to_workspace",
            &json!({"id": 7, "generation": 3, "index": 2})
        ),
        Ok(WindowCommand::Op(WindowOp::SendToWorkspace {
            id: 7,
            generation: 3,
            index: WorkspaceIndex::Absolute(2),
            follow: false,
        }))
    );
    assert_eq!(
        parse_window_command(
            "comp.window.send_to_workspace",
            &json!({"id": 7, "generation": 3, "index": "prev", "follow": true})
        ),
        Ok(WindowCommand::Op(WindowOp::SendToWorkspace {
            id: 7,
            generation: 3,
            index: WorkspaceIndex::Prev,
            follow: true,
        }))
    );
    for (command, args, path) in [
        ("comp.workspace.switch", json!({}), "index"),
        ("comp.workspace.switch", json!({"index": 0}), "index"),
        ("comp.workspace.switch", json!({"index": -1}), "index"),
        ("comp.workspace.switch", json!({"index": 1.5}), "index"),
        (
            "comp.workspace.switch",
            json!({"index": "sideways"}),
            "index",
        ),
        (
            "comp.workspace.switch",
            json!({"index": 1, "wrap": "no"}),
            "wrap",
        ),
        (
            "comp.workspace.switch",
            json!({"index": 1, "output": ""}),
            "output",
        ),
        (
            "comp.workspace.switch",
            json!({"index": 1, "output": 3}),
            "output",
        ),
        (
            "comp.window.send_to_workspace",
            json!({"id": 7, "index": 2}),
            "generation",
        ),
        (
            "comp.window.send_to_workspace",
            json!({"generation": 3, "index": 2}),
            "id",
        ),
        (
            "comp.window.send_to_workspace",
            json!({"id": 7, "generation": 3}),
            "index",
        ),
        (
            "comp.window.send_to_workspace",
            json!({"id": 7, "generation": 3, "index": 0}),
            "index",
        ),
        (
            "comp.window.send_to_workspace",
            json!({"id": 7, "generation": 3, "index": 2, "follow": 1}),
            "follow",
        ),
    ] {
        let body = refusal(parse_window_command(command, &args).expect_err("refused"));
        assert_eq!(body["error"], "invalid_value", "{command} {args}: {body}");
        assert_eq!(body["path"], path, "{command} {args}: {body}");
    }
    let body = refusal(
        parse_window_command(
            "comp.window.send_to_workspace",
            &json!({"id": 7, "index": 2}),
        )
        .expect_err("refused"),
    );
    assert_eq!(body["range"], "required (read windows.s<id>.generation)");
    for (command, args, field) in [
        (
            "comp.workspace.switch",
            json!({"index": 1, "wrap_around": true}),
            "wrap_around",
        ),
        (
            "comp.window.send_to_workspace",
            json!({"id": 7, "generation": 3, "index": 2, "output": "o_x"}),
            "output",
        ),
    ] {
        let body = refusal(parse_window_command(command, &args).expect_err("typo refused"));
        assert_eq!(body["error"], "invalid_args", "{command}");
        assert_eq!(body["field"], field, "{command}");
    }
}

/// `comp.workspaces.set_count {count, persist?}` and
/// `comp.workspace.rename {index, name, persist?}`: `persist` defaults on;
/// a count outside 1..=16, a relative or zero index, a missing or
/// non-string name and a typo are refused by field. `comp.workspaces.list`
/// is a read scoped to `workspaces`.
#[test]
fn workspace_count_and_rename_parse_and_refuse_by_field() {
    assert_eq!(
        parse_window_command("comp.workspaces.set_count", &json!({"count": 6})),
        Ok(WindowCommand::Op(WindowOp::SetWorkspaceCount {
            count: 6,
            persist: true,
        }))
    );
    assert_eq!(
        parse_window_command(
            "comp.workspaces.set_count",
            &json!({"count": 16, "persist": false})
        ),
        Ok(WindowCommand::Op(WindowOp::SetWorkspaceCount {
            count: 16,
            persist: false,
        }))
    );
    assert_eq!(
        parse_window_command(
            "comp.workspace.rename",
            &json!({"index": 2, "name": "Mail"})
        ),
        Ok(WindowCommand::Op(WindowOp::RenameWorkspace {
            index: 2,
            name: "Mail".into(),
            persist: true,
        }))
    );
    assert_eq!(
        parse_window_command(
            "comp.workspace.rename",
            &json!({"index": 1, "name": "", "persist": false})
        ),
        Ok(WindowCommand::Op(WindowOp::RenameWorkspace {
            index: 1,
            name: String::new(),
            persist: false,
        }))
    );
    for (command, args, path) in [
        ("comp.workspaces.set_count", json!({}), "count"),
        ("comp.workspaces.set_count", json!({"count": 0}), "count"),
        ("comp.workspaces.set_count", json!({"count": 17}), "count"),
        ("comp.workspaces.set_count", json!({"count": "4"}), "count"),
        (
            "comp.workspaces.set_count",
            json!({"count": 4, "persist": "yes"}),
            "persist",
        ),
        ("comp.workspace.rename", json!({"name": "x"}), "index"),
        (
            "comp.workspace.rename",
            json!({"index": 0, "name": "x"}),
            "index",
        ),
        (
            "comp.workspace.rename",
            json!({"index": "next", "name": "x"}),
            "index",
        ),
        ("comp.workspace.rename", json!({"index": 1}), "name"),
        (
            "comp.workspace.rename",
            json!({"index": 1, "name": 3}),
            "name",
        ),
    ] {
        let body = refusal(parse_window_command(command, &args).expect_err("refused"));
        assert_eq!(body["error"], "invalid_value", "{command} {args}: {body}");
        assert_eq!(body["path"], path, "{command} {args}: {body}");
    }
    for (command, args, field) in [
        (
            "comp.workspaces.set_count",
            json!({"count": 4, "keep": true}),
            "keep",
        ),
        (
            "comp.workspace.rename",
            json!({"index": 1, "name": "x", "label": "y"}),
            "label",
        ),
    ] {
        let body = refusal(parse_window_command(command, &args).expect_err("typo refused"));
        assert_eq!(body["error"], "invalid_args", "{command}");
        assert_eq!(body["field"], field, "{command}");
    }
    assert_eq!(
        read_scope("comp.workspaces.list", &json!({})),
        Some("workspaces".to_string())
    );
}

#[test]
fn set_generation_is_accepted_only_on_window_leaves() {
    let (path, value, generation) =
        parse_set(&json!({"path": "windows.s7.minimized", "value": true, "generation": 3}))
            .expect("fenced window write parses");
    assert_eq!(
        (path.as_str(), value, generation),
        ("windows.s7.minimized", json!(true), Some(3))
    );
    let (_, _, generation) =
        parse_set(&json!({"path": "windows.s7.band", "value": "bottom"})).unwrap();
    assert_eq!(generation, None, "the fence is optional");
    for args in [
        json!({"path": "input.corners.enabled", "value": true, "generation": 3}),
        json!({"path": "windows.s7.minimized", "value": true, "generation": "3"}),
    ] {
        let Err((rc, body)) = parse_set(&args) else {
            panic!("{args} must be refused");
        };
        let body = serde_json::from_str::<Value>(&body).unwrap();
        assert_eq!(rc, 10);
        assert_eq!(body["error"], "invalid_value");
        assert_eq!(body["path"], "generation");
    }
}

fn move_op(target: PointerMoveTarget) -> InputOp {
    InputOp::PointerMove {
        target,
        corners: true,
    }
}

fn refusal(reply: ControlReply) -> Value {
    let (rc, body) = reply.into_wire();
    assert_eq!(rc, 10, "{body}");
    serde_json::from_str(&body).unwrap()
}

#[test]
fn input_commands_parse_every_documented_form() {
    assert_eq!(
        parse_input_op(
            "comp.input.pointer.move",
            &json!({"seat": "human", "x": 40, "y": 30.5})
        ),
        Ok(move_op(PointerMoveTarget::Output {
            output: None,
            x: 40.0,
            y: 30.5
        }))
    );
    assert_eq!(
        parse_input_op(
            "comp.input.pointer.move",
            &json!({"seat": "human", "output": "o_nested", "x": 1, "y": 2})
        ),
        Ok(move_op(PointerMoveTarget::Output {
            output: Some("o_nested".into()),
            x: 1.0,
            y: 2.0
        }))
    );
    assert_eq!(
        parse_input_op(
            "comp.input.pointer.move",
            &json!({"seat": "human", "dx": -3})
        ),
        Ok(move_op(PointerMoveTarget::Relative { dx: -3.0, dy: 0.0 }))
    );
    assert_eq!(
        parse_input_op(
            "comp.input.pointer.move",
            &json!({"seat": "human", "window": {"id": 7, "generation": 3}, "x": 4, "y": 5, "require_hit": true})
        ),
        Ok(move_op(PointerMoveTarget::Window {
            id: 7,
            generation: 3,
            x: 4.0,
            y: 5.0,
            require_hit: true
        }))
    );
    assert_eq!(
        parse_input_op("comp.input.pointer.button", &json!({"seat": "human"})),
        Ok(InputOp::PointerButton {
            button: BTN_LEFT,
            action: PressAction::Both
        })
    );
    assert_eq!(
        parse_input_op(
            "comp.input.pointer.button",
            &json!({"seat": "human", "button": "right", "action": "press"})
        ),
        Ok(InputOp::PointerButton {
            button: BTN_RIGHT,
            action: PressAction::Press
        })
    );
    assert_eq!(
        parse_input_op(
            "comp.input.pointer.button",
            &json!({"seat": "human", "button": 0x113, "action": "release"})
        ),
        Ok(InputOp::PointerButton {
            button: 0x113,
            action: PressAction::Release
        })
    );
    // A wheel derives detents (15 units = 120); a finger has none and a
    // missing axis stays missing.
    assert_eq!(
        parse_input_op(
            "comp.input.pointer.scroll",
            &json!({"seat": "human", "dy": 15})
        ),
        Ok(InputOp::PointerScroll {
            dx: None,
            dy: Some(15.0),
            source: ScrollSource::Wheel,
            v120: (None, Some(120))
        })
    );
    assert_eq!(
        parse_input_op(
            "comp.input.pointer.scroll",
            &json!({"seat": "human", "dx": 0, "source": "finger"})
        ),
        Ok(InputOp::PointerScroll {
            dx: Some(0.0),
            dy: None,
            source: ScrollSource::Finger,
            v120: (None, None)
        })
    );
    assert_eq!(
        parse_input_op(
            "comp.input.pointer.scroll",
            &json!({"seat": "human", "dy": 10, "v120": {"dy": -240}})
        ),
        Ok(InputOp::PointerScroll {
            dx: None,
            dy: Some(10.0),
            source: ScrollSource::Wheel,
            v120: (None, Some(-240))
        })
    );
    assert_eq!(
        parse_input_op(
            "comp.input.key",
            &json!({"seat": "human", "key": "q", "modifiers": ["super", "shift"]})
        ),
        Ok(InputOp::Key {
            key: KeySpec::Name("q".into()),
            action: PressAction::Both,
            modifiers: vec![
                KeySpec::Name("Super_L".into()),
                KeySpec::Name("Shift_L".into())
            ],
        })
    );
    assert_eq!(
        parse_input_op(
            "comp.input.key",
            &json!({"seat": "human", "key": 28, "action": "press"})
        ),
        Ok(InputOp::Key {
            key: KeySpec::Evdev(28),
            action: PressAction::Press,
            modifiers: Vec::new(),
        })
    );
    assert_eq!(
        parse_input_op("comp.input.key", &json!({"seat": "human", "text": "ok\n"})),
        Ok(InputOp::Text("ok\n".into()))
    );
    assert_eq!(
        parse_input_op("comp.input.release_all", &json!({})),
        Ok(InputOp::ReleaseAll)
    );
}

#[test]
fn input_commands_refuse_ambiguous_and_out_of_range_arguments() {
    for (command, args, path) in [
        ("comp.input.pointer.move", json!({"x": 1}), "y"),
        (
            "comp.input.pointer.move",
            json!({"x": 1, "y": 2, "dx": 1}),
            "dx",
        ),
        (
            "comp.input.pointer.move",
            json!({"x": 1, "y": 2, "require_hit": true}),
            "require_hit",
        ),
        (
            "comp.input.pointer.move",
            json!({"window": {"id": 7}, "x": 1, "y": 2}),
            "window.generation",
        ),
        (
            "comp.input.pointer.move",
            json!({"window": {"id": 7, "generation": 1}, "dx": 1, "x": 1, "y": 2}),
            "window",
        ),
        ("comp.input.pointer.move", json!({"x": "1", "y": 2}), "x"),
        ("comp.input.pointer.move", json!({"x": 1e9, "y": 2}), "x"),
        (
            "comp.input.pointer.button",
            json!({"button": "back"}),
            "button",
        ),
        ("comp.input.pointer.button", json!({"button": 30}), "button"),
        (
            "comp.input.pointer.button",
            json!({"action": "tap"}),
            "action",
        ),
        ("comp.input.pointer.scroll", json!({}), "dy"),
        (
            "comp.input.pointer.scroll",
            json!({"dy": 1, "source": "finger", "v120": {"dy": 120}}),
            "v120",
        ),
        (
            "comp.input.pointer.scroll",
            json!({"dy": 1, "v120": {"dx": 120}}),
            "v120.dx",
        ),
        ("comp.input.key", json!({}), "key"),
        ("comp.input.key", json!({"key": ""}), "key"),
        ("comp.input.key", json!({"key": 0}), "key"),
        (
            "comp.input.key",
            json!({"key": "a", "action": "click"}),
            "action",
        ),
        (
            "comp.input.key",
            json!({"key": "a", "modifiers": ["hyper"]}),
            "modifiers",
        ),
        ("comp.input.key", json!({"text": "a", "key": "b"}), "text"),
        ("comp.input.key", json!({"text": ""}), "text"),
        ("comp.input.key", json!({"text": "x".repeat(4097)}), "text"),
        ("comp.input.release_all", json!([1]), "args"),
    ] {
        let Err(reply) = parse_input_op(command, &args) else {
            panic!("{command} {args} must be refused");
        };
        let body = refusal(reply);
        assert_eq!(body["error"], "invalid_value", "{command} {args}: {body}");
        assert_eq!(body["path"], path, "{command} {args}: {body}");
    }
    for (command, args, field) in [
        (
            "comp.input.pointer.move",
            json!({"x": 1, "y": 2, "screen": 0}),
            "screen",
        ),
        (
            "comp.input.pointer.move",
            json!({"window": {"id": 7, "generation": 1, "gen": 1}, "x": 1, "y": 2}),
            "window.gen",
        ),
        ("comp.input.pointer.button", json!({"btn": "left"}), "btn"),
        (
            "comp.input.pointer.scroll",
            json!({"dy": 1, "discrete": 1}),
            "discrete",
        ),
        ("comp.input.key", json!({"key": "a", "mods": []}), "mods"),
        ("comp.input.release_all", json!({"all": true}), "all"),
    ] {
        let body = refusal(parse_input_op(command, &args).expect_err("typo refused"));
        assert_eq!(body["error"], "invalid_args", "{command}");
        assert_eq!(body["field"], field, "{command}");
    }
}

#[test]
fn sequence_parses_delays_and_names_the_failing_step() {
    let Ok(LongOp::Sequence(steps)) = parse_sequence(&json!({
        "interval_ms": 10,
        "steps": [
            {"command": "comp.input.pointer.button", "args": {"action": "press"}, "delay_ms": 0},
            {"command": "comp.input.pointer.move", "args": {"dx": 5}},
            {"command": "comp.input.release_all"},
        ],
    })) else {
        panic!("sequence parses");
    };
    assert_eq!(
        steps
            .iter()
            .map(|step| (step.command, step.delay))
            .collect::<Vec<_>>(),
        [
            ("comp.input.pointer.button", Duration::ZERO),
            ("comp.input.pointer.move", Duration::from_millis(10)),
            ("comp.input.release_all", Duration::from_millis(10)),
        ]
    );
    assert_eq!(LongOp::Sequence(steps).budget(), Duration::from_millis(20));

    let body = refusal(
        parse_sequence(&json!({"steps": [
            {"command": "comp.input.key", "args": {"key": "a"}},
            {"command": "comp.input.key", "args": {"key": "a", "action": "hold"}},
        ]}))
        .expect_err("bad step refused"),
    );
    assert_eq!(body["path"], "steps[1].args.action");
    let body = refusal(
        parse_sequence(&json!({"steps": [{"command": "comp.input.key", "args": {"k": 1}}]}))
            .expect_err("bad step field refused"),
    );
    assert_eq!(body["field"], "steps[0].args.k");
    for (args, path) in [
        (json!({"steps": []}), "steps"),
        (
            json!({"steps": [{"command": "comp.window.focus"}]}),
            "steps.command",
        ),
        (
            json!({"steps": [{"command": "comp.input.sequence"}]}),
            "steps.command",
        ),
        (
            json!({"steps": [
                {"command": "comp.input.release_all", "delay_ms": 40_000},
                {"command": "comp.input.release_all", "delay_ms": 30_000},
            ]}),
            "steps",
        ),
        (
            json!({"steps": [{"command": "comp.input.release_all"}], "interval_ms": -1}),
            "interval_ms",
        ),
    ] {
        let body = refusal(parse_sequence(&args).expect_err("refused"));
        assert_eq!(body["path"], path, "{args}");
    }
    let too_many = vec![json!({"command": "comp.input.release_all"}); SEQUENCE_MAX_STEPS + 1];
    let body = refusal(parse_sequence(&json!({"steps": too_many})).expect_err("capped"));
    assert_eq!(body["path"], "steps");
    let body = refusal(
        parse_sequence(&json!({"steps": [{"command": "comp.input.release_all", "wait": 1}]}))
            .expect_err("unknown step field"),
    );
    assert_eq!(body["field"], "steps[0].wait");
}

#[test]
fn one_command_is_capped_at_4096_injected_events() {
    let text = "a".repeat(TEXT_MAX_CHARS);
    let step = json!({"command": "comp.input.key", "args": {"text": text}});
    // 4 x 256 x 4 = 4096 fits exactly; one more event does not.
    let Ok(LongOp::Sequence(steps)) = parse_sequence(&json!({"steps": vec![step.clone(); 4]}))
    else {
        panic!("exactly at the cap parses");
    };
    assert_eq!(
        steps
            .iter()
            .map(|step| step.op.event_bound())
            .sum::<usize>(),
        MAX_EVENTS_PER_COMMAND
    );
    let mut over = vec![step; 4];
    over.push(json!({"command": "comp.input.pointer.move", "args": {"dx": 1}}));
    let body = refusal(parse_sequence(&json!({"steps": over})).expect_err("over the cap"));
    assert_eq!(body["path"], "steps");
    assert!(body["range"].as_str().unwrap().contains("4096"), "{body}");
    let body = refusal(
        parse_input_op(
            "comp.input.key",
            &json!({"text": "a".repeat(TEXT_MAX_CHARS + 1)}),
        )
        .expect_err("text over the cap"),
    );
    assert_eq!(body["path"], "text");
    assert_eq!(
        parse_input_op(
            "comp.input.pointer.move",
            &json!({"seat": "human", "dx": 1, "corners": false})
        ),
        Ok(InputOp::PointerMove {
            target: PointerMoveTarget::Relative { dx: 1.0, dy: 0.0 },
            corners: false
        })
    );
    let body = refusal(
        parse_window_command(
            "comp.window.wait",
            &json!({"match": {"id": 7, "app_id": "a"}, "until": "mapped"}),
        )
        .expect_err("id with names"),
    );
    assert_eq!(body["path"], "match");
}

#[test]
fn long_admission_budget_is_the_command_deadline_plus_slack() {
    let op = LongOp::Sequence(vec![SequenceStep {
        command: "comp.input.release_all",
        op: InputOp::ReleaseAll,
        delay: Duration::from_millis(1500),
    }]);
    assert_eq!(
        op.admission_timeout(),
        Duration::from_millis(1500) + LONG_COMMAND_SLACK
    );
    // The cap applies before the slack.
    let long = LongOp::Wait(WaitSpec {
        window: WindowMatch {
            id: Some(1),
            ..WindowMatch::default()
        },
        until: WaitUntil::Mapped,
        timeout: Duration::from_secs(600),
    });
    assert_eq!(
        long.admission_timeout(),
        LONG_COMMAND_MAX + LONG_COMMAND_SLACK
    );
}

#[test]
fn refused_reply_carries_code_and_detail() {
    assert_eq!(
        ControlReply::refused("occluded", json!({"id": 7, "error": "ignored"})).into_wire(),
        (10, Arc::from(r#"{"error":"occluded","id":7}"#))
    );
    assert_eq!(
        ControlReply::refused("busy", Value::Null).into_wire(),
        (10, Arc::from(r#"{"error":"busy"}"#))
    );
}

#[test]
fn window_wait_accepts_a_pid_filter() {
    let parsed = parse_window_command(
        "comp.window.wait",
        &json!({"match":{"app_id":"dev.mix.example","pid":123},"until":"mapped"}),
    )
    .unwrap();
    let WindowCommand::Long(LongOp::Wait(spec)) = parsed else {
        panic!("wait");
    };
    assert_eq!(spec.window.pid, Some(123));
}

// ---- The dispatcher's routing, lifted into `classify`. ----

fn refused_body((rc, body): (u8, Arc<str>)) -> Value {
    assert_eq!(rc, 10, "{body}");
    serde_json::from_str(&body).unwrap()
}

/// On the routing alone: ping answers whatever the body, and each family
/// refuses a malformed body its own way.
#[test]
fn classify_refuses_a_malformed_body_per_family_and_ping_ignores_it() {
    assert!(body_is_malformed("{"));
    assert!(!body_is_malformed(""));
    assert!(!body_is_malformed("{}"));
    assert!(matches!(
        classify("comp.ping", &Value::Null, true),
        Ok(Request::Ping)
    ));
    assert_eq!(PING_BODY, r#"{"pong":true}"#);
    for command in [
        "comp.props.watch",
        "comp.pointer.watch",
        "comp.props.get",
        "comp.windows.list",
    ] {
        let body = refused_body(classify(command, &Value::Null, true).unwrap_err());
        assert_eq!(body, json!({"error": "unknown_path"}), "{command}");
    }
    let body = refused_body(classify("comp.props.set", &Value::Null, true).unwrap_err());
    assert_eq!(
        body,
        json!({"error": "invalid_value", "path": null, "expected": "JSON property value", "range": "descriptor"})
    );
    for (command, range) in [
        ("comp.window.focus", "{id, generation}"),
        ("comp.region.select", "{output?, timeout_ms?}"),
        ("comp.input.sequence", "{steps, interval_ms?}"),
        ("comp.input.key", "command arguments"),
        ("comp.panel.hold", "{output, edge, surface, ...}"),
    ] {
        let body = refused_body(classify(command, &Value::Null, true).unwrap_err());
        assert_eq!(body["error"], "invalid_value", "{command}");
        assert_eq!(body["path"], "args", "{command}");
        assert_eq!(body["range"], range, "{command}");
    }
}

#[test]
fn classify_routes_every_family_and_keeps_commands_literal() {
    assert!(matches!(
        classify(
            "comp.window.focus",
            &json!({"id": 7, "generation": 3}),
            false
        ),
        Ok(Request::Window(WindowOp::Focus {
            id: 7,
            generation: 3,
            raise: true
        }))
    ));
    assert!(matches!(
        classify(
            "comp.window.wait",
            &json!({"match": {"id": 7}, "until": "mapped"}),
            false
        ),
        Ok(Request::Long(LongOp::Wait(_)))
    ));
    assert!(matches!(
        classify("comp.region.select", &json!({}), false),
        Ok(Request::Long(LongOp::RegionSelect { .. }))
    ));
    assert!(matches!(
        classify(
            "comp.input.sequence",
            &json!({"steps": [{"command": "comp.input.release_all"}]}),
            false
        ),
        Ok(Request::Long(LongOp::Sequence(_)))
    ));
    assert!(matches!(
        classify("comp.input.key", &json!({"key": "a"}), false),
        Ok(Request::Input(InputOp::OnSeat {
            seat: SeatKind::Agent,
            ..
        }))
    ));
    let Ok(Request::Panel(panel)) = classify(
        "comp.panel.mode",
        &json!({"output": "DP-1", "edge": "left", "surface": "quoin", "mode": "hidden"}),
        false,
    ) else {
        panic!("panel mode routes");
    };
    assert_eq!(panel.sender, "", "the transport stamps the sender");
    let Ok(Request::Set {
        path, generation, ..
    }) = classify(
        "comp.props.set",
        &json!({"path": "windows.s7.minimized", "value": true, "generation": 3}),
        false,
    )
    else {
        panic!("a fenced set routes");
    };
    assert_eq!(
        (path.as_str(), generation),
        ("windows.s7.minimized", Some(3))
    );
    // The ingress gate runs before admission.
    let body = refused_body(
        classify(
            "comp.props.set",
            &json!({"path": "windows.s7.title", "value": "x"}),
            false,
        )
        .unwrap_err(),
    );
    assert_eq!(body, json!({"error": "read_only"}));
    let Ok(Request::Read { command, scope }) = classify(
        "comp.props.get",
        &json!({"path": "windows.s3.visible"}),
        false,
    ) else {
        panic!("reads route");
    };
    assert_eq!(
        (command, scope.as_deref()),
        ("comp.props.get", Some("windows.s3.visible"))
    );
    for unknown in [
        "comp-nested.panel.hold",
        "comp.nope",
        "noded.props.get",
        "comp.input.sequence.x",
    ] {
        assert_eq!(
            refused_body(classify(unknown, &Value::Null, false).unwrap_err()),
            json!({
                "error_code": "UNKNOWN_COMMAND",
                "message": format!("unknown command {unknown}"),
                "command": unknown,
            }),
            "{unknown}"
        );
    }
}

#[test]
fn every_refusal_gains_error_code_and_success_is_untouched() {
    let (rc, body) = with_error_code(10, Arc::from(r#"{"error":"stale_target","id":7}"#));
    assert_eq!(rc, 10);
    assert_eq!(
        body.as_ref(),
        r#"{"error":"stale_target","error_code":"stale_target","id":7}"#
    );
    let ok: Arc<str> = Arc::from(r#"{"error":"not a refusal"}"#);
    assert!(Arc::ptr_eq(&with_error_code(0, Arc::clone(&ok)).1, &ok));
    let already: Arc<str> = Arc::from(r#"{"error":"a","error_code":"b"}"#);
    assert_eq!(with_error_code(10, Arc::clone(&already)).1, already);
    let not_json: Arc<str> = Arc::from("busy");
    assert_eq!(with_error_code(10, Arc::clone(&not_json)).1, not_json);
    assert_eq!(
        ControlReply::WindowTarget {
            id: 7,
            error: WindowTargetError::StaleTarget {
                requested: 3,
                current: 4
            },
        }
        .wire_json(),
        json!({"error": "stale_target", "error_code": "stale_target", "id": 7, "generation": 3, "current": 4})
    );
    for (error, code) in [
        (WindowTargetError::UnknownWindow, "unknown_window"),
        (WindowTargetError::NotManaged, "not_managed"),
        (WindowTargetError::NotMapped, "not_mapped"),
    ] {
        assert_eq!(
            ControlReply::WindowTarget { id: 9, error }.into_wire(),
            (10, Arc::from(format!(r#"{{"error":"{code}","id":9}}"#)))
        );
        assert_eq!(error.code(), code);
    }
}

/// Byte-identity guard: the frozen wire relies on serde_json's sorted maps.
/// A dependency that turns on `preserve_order` anywhere in the graph would
/// reorder every reply body; this test fails first.
#[test]
fn wire_object_keys_stay_sorted() {
    let (_, body) = ControlReply::Window {
        id: 7,
        generation: 3,
        title: None,
        app_id: Some(Arc::from("org.example.App")),
        minimized: false,
        changed: true,
    }
    .into_wire();
    assert_eq!(
        body.as_ref(),
        r#"{"app_id":"org.example.App","changed":true,"generation":3,"id":7,"minimized":false,"title":null}"#
    );
    let (_, body) = ControlReply::InvalidArgs {
        field: "gen".into(),
        allowed: &["id", "generation"],
    }
    .into_wire();
    assert_eq!(
        body.as_ref(),
        r#"{"allowed":["id","generation"],"error":"invalid_args","field":"gen"}"#
    );
}

/// The wire-limit rule alone (the byte measurement itself needs the Bus
/// framing and stays with the transport).
#[test]
fn an_oversized_reply_becomes_too_large_with_its_code() {
    let body: Arc<str> = Arc::from("x");
    assert_eq!(
        crate::reply::enforce_wire_limit(crate::reply::MAX_REPLY_WIRE_BYTES, 0, Arc::clone(&body)),
        (0, body)
    );
    let (rc, body) =
        crate::reply::enforce_wire_limit(crate::reply::MAX_REPLY_WIRE_BYTES + 1, 0, Arc::from("x"));
    assert_eq!(rc, 10);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({
            "error": "too_large",
            "error_code": "too_large",
            "limit_bytes": crate::reply::MAX_REPLY_BODY_BYTES,
            "hint": "read a subtree",
        })
    );
    assert_eq!(crate::reply::MAX_REPLY_WIRE_BYTES, 8 * 1024 * 1024);
}

#[test]
fn agent_admissions_are_recognised_for_the_epoch_fence() {
    assert!(
        parse_input_op("comp.input.key", &json!({"key": "a"}))
            .unwrap()
            .uses_agent()
    );
    assert!(
        !parse_input_op("comp.input.key", &json!({"key": "a", "seat": "human"}))
            .unwrap()
            .uses_agent()
    );
    assert!(
        !parse_input_op("comp.input.release_all", &Value::Null)
            .unwrap()
            .uses_agent()
    );
    assert!(
        parse_sequence(&json!({"steps": [{"command": "comp.input.key", "args": {"text": "a"}}]}))
            .unwrap()
            .uses_agent()
    );
    assert!(
        !parse_sequence(&json!({"steps": [{"command": "comp.input.release_all"}]}))
            .unwrap()
            .uses_agent()
    );
    assert_eq!(
        input_cleared_reply().into_wire(),
        (
            10,
            Arc::from(r#"{"error":"input_cleared","released":true,"seat":"agent"}"#)
        )
    );
}
#[test]
fn debug_commands_are_live_direct_requests_under_literal_names() {
    for name in ["comp.debug", "comp.debug.set", "comp.debug.recent"] {
        // Body validation belongs to the shared logging controller, which
        // receives the original bytes, including a malformed envelope.
        assert!(matches!(
            classify(name, &Value::Null, true),
            Ok(Request::Debug)
        ));
    }
    assert!(crate::catalogue::read_only("comp.debug"));
    assert!(crate::catalogue::read_only("comp.debug.recent"));
    assert!(!crate::catalogue::read_only("comp.debug.set"));
    assert!(classify("comp-nested.debug", &json!({}), false).is_err());
}
#[test]
fn placement_visual_validation_and_resets() {
    let parse = |extra: Value| {
        let mut args = json!({"id":7,"generation":3});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        parse_window_command("comp.window.place", &args)
    };
    for x in [i32::MIN as f64, i32::MAX as f64] {
        assert!(parse(json!({"clip":{"x":x,"y":0,"width":0,"height":0}})).is_ok());
    }
    for x in [i32::MIN as f64 - 1.0, i32::MAX as f64 + 1.0] {
        assert!(parse(json!({"clip":{"x":x,"y":0,"width":0,"height":0}})).is_err());
    }
    for args in [
        json!({"opacity":-0.01}),
        json!({"opacity":1.01}),
        json!({"opacity":"0.5"}),
        json!({"visible":0}),
        json!({"z":1.5}),
        json!({"z":1.0}),
        json!({"z":2147483648_i64}),
        json!({"clip":{"x":0,"y":0,"width":-1,"height":5}}),
        json!({"clip":{"x":0,"y":0,"width":5,"height":5,"typo":0}}),
    ] {
        assert!(parse(args).is_err());
    }
    let WindowCommand::Op(WindowOp::Place(spec)) =
        parse(json!({"opacity":0.5,"z":-2,"visible":false,
        "clip":{"x":-5,"y":2,"width":30,"height":0}}))
        .unwrap()
    else {
        panic!()
    };
    let mut visual = VisualAttributes::default();
    visual.update(&spec);
    assert_eq!(visual.opacity, 0.5);
    assert_eq!(visual.z, -2);
    assert!(!visual.visible);
    assert_eq!(visual.clip.unwrap().x, -5.0);
    let WindowCommand::Op(WindowOp::Place(spec)) = parse(json!({"x":2})).unwrap() else {
        panic!()
    };
    visual.update(&spec);
    assert_eq!(visual.opacity, 0.5, "omission preserves state");
    let WindowCommand::Op(WindowOp::Place(spec)) =
        parse(json!({"opacity":null,"z":null,"visible":null,"clip":null})).unwrap()
    else {
        panic!()
    };
    visual.update(&spec);
    assert_eq!(visual, VisualAttributes::default());
}
#[test]
fn display_blank_requires_a_boolean_and_no_extra_arguments() {
    for on in [true, false] {
        assert_eq!(
            parse_window_command("comp.display.blank", &json!({"on": on})).unwrap(),
            WindowCommand::Op(WindowOp::DisplayBlank { on })
        );
    }
    for args in [
        json!({}),
        json!({"on": null}),
        json!({"on": 1}),
        json!({"on": true, "extra": true}),
    ] {
        assert!(parse_window_command("comp.display.blank", &args).is_err());
    }
}

#[test]
fn pointer_off_is_agent_only_and_has_a_closed_schema() {
    assert_eq!(
        parse_input_op("comp.input.pointer.off", &json!({})).unwrap(),
        InputOp::OnSeat {
            seat: SeatKind::Agent,
            op: Box::new(InputOp::PointerOff)
        }
    );
    assert_eq!(
        parse_input_op("comp.input.pointer.off", &json!({"seat":"agent"})).unwrap(),
        InputOp::OnSeat {
            seat: SeatKind::Agent,
            op: Box::new(InputOp::PointerOff)
        }
    );
    for args in [
        json!({"x":1}),
        json!({"seat":"human"}),
        json!({"seat":null}),
        json!({"window":{"id":1,"generation":1}}),
        json!({"hidden":true}),
    ] {
        assert!(parse_input_op("comp.input.pointer.off", &args).is_err());
        assert!(
            parse_sequence(&json!({"steps":[
                {"command":"comp.input.pointer.off","args":args}
            ]}))
            .is_err()
        );
    }
    // Validation is atomic: an earlier valid human step is never admitted
    // when a later inherited-human off violates the closed contract.
    assert!(
        parse_sequence(&json!({"seat":"human","steps":[
            {"command":"comp.input.pointer.move","args":{"x":10,"y":20}},
            {"command":"comp.input.pointer.off"}
        ]}))
        .is_err()
    );
    assert!(
        parse_sequence(&json!({"seat":"agent","steps":[
            {"command":"comp.input.pointer.off","args":{"seat":"agent"}}
        ]}))
        .is_ok()
    );
    let actions = crate::catalogue::actions();
    let off = actions["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "comp.input.pointer.off")
        .unwrap();
    assert_eq!(off["schema"]["additionalProperties"], false);
    assert_eq!(
        off["schema"]["$defs"]["AgentPointerSeat"]["enum"],
        json!(["agent"])
    );
}
#[test]
fn expected_placement_bounds() {
    for body in [
        json!({"app_id":"firefox", "workspace":4,"placement":"maximized"}),
        json!({"pid":42,"placement":"tiled","slot":"left","ttl_ms":60000}),
    ] {
        assert!(matches!(
            classify("comp.window.expect", &body, false),
            Ok(Request::Window(WindowOp::Expect(_)))
        ));
    }
    for body in [
        json!({}),
        json!({"pid":0}),
        json!({"app_id":""}),
        json!({"pid":42,"ttl_ms":999}),
        json!({"pid":42,"ttl_ms":60001}),
        json!({"pid":42,"workspace":0}),
        json!({"pid":42,"placement":"tiled"}),
        json!({"pid":42,"placement":"maximized","slot":"left"}),
        json!({"pid":42,"typo":1}),
    ] {
        assert!(
            classify("comp.window.expect", &body, false).is_err(),
            "{body}"
        );
    }
}
#[test]
fn remember_and_restore_arguments_are_closed_and_bounded() {
    use super::*;
    for command in [
        "comp.windows.snapshot",
        "comp.windows.remembered",
        "comp.windows.forget",
    ] {
        assert!(classify(command, &serde_json::json!({}), false).is_ok());
        assert!(classify(command, &serde_json::json!({"typo":true}), false).is_err());
        assert!(classify(command, &serde_json::json!({}), true).is_err());
    }
    assert!(
        classify(
            "comp.windows.snapshot",
            &serde_json::json!({"app_id":"app"}),
            false
        )
        .is_err()
    );
    for ordinal in [0, 9] {
        assert!(
            classify(
                "comp.window.expect",
                &serde_json::json!({"app_id":"app","ordinal":ordinal}),
                false
            )
            .is_err()
        );
    }
    for geometry in [
        serde_json::json!({"x":0,"y":0,"w":0,"h":1}),
        serde_json::json!({"x":0,"y":0,"w":1,"h":1,"extra":0}),
        serde_json::json!({"x":1.5,"y":0,"w":1,"h":1}),
    ] {
        assert!(
            classify(
                "comp.window.expect",
                &serde_json::json!({"app_id":"app","geometry":geometry}),
                false
            )
            .is_err()
        );
    }
    assert!(
        classify(
            "comp.window.expect",
            &serde_json::json!({"app_id":"app","ordinal":8,"geometry":{"x":-10,"y":0,"w":1,"h":1}}),
            false
        )
        .is_ok()
    );
}
#[test]
fn placement_flags_have_closed_toggle_contracts_and_discovery_schemas() {
    assert!(matches!(
        classify("comp.window.placement_menu", &json!({"id":7}), false),
        Ok(Request::Window(WindowOp::PlacementMenu { id: 7 }))
    ));
    let record = crate::observation::ObservationRecord::PlacementRequested {
        payload: json!({"id":7,"keep_above":true,"all_workspaces":false,"anchor":{"x":42,"y":80,"output":"o_test"}}), event_seq:0,
    }.with_event_seq(9);
    assert_eq!(record.topic_suffix(), "window.menu.changed");
    let wire = record.wire();
    let body: serde_json::Value = serde_json::from_str(&wire.body).unwrap();
    assert_eq!(body["keep_above"], true);
    assert_eq!(body["anchor"]["x"], 42);
    assert_eq!(body["event_seq"], 9);
    for (command, above) in [
        ("comp.window.keep_above", true),
        ("comp.window.all_workspaces", false),
    ] {
        for on in [None, Some(true), Some(false)] {
            let mut args = json!({"id":7});
            if let Some(on) = on {
                args["on"] = json!(on);
            }
            assert!(
                matches!(classify(command, &args, false), Ok(Request::Window(WindowOp::PlacementFlag { id:7, keep_above, on: actual, generation: None })) if keep_above == above && actual == on)
            );
        }
        for bad in [
            json!({}),
            json!({"id":0}),
            json!({"id":7,"on":null}),
            json!({"id":7,"on":1}),
            json!({"id":7,"typo":true}),
        ] {
            assert!(classify(command, &bad, false).is_err());
        }
        let actions = crate::catalogue::actions();
        let action = actions["actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == command)
            .unwrap();
        assert_eq!(action["schema"]["required"], json!(["id"]));
    }
    let Ok(Request::Window(WindowOp::Expect(spec))) = classify(
        "comp.window.expect",
        &json!({"app_id":"app","keep_above":true,"all_workspaces":true}),
        false,
    ) else {
        panic!("restore flags")
    };
    assert!(spec.keep_above && spec.all_workspaces);
}
#[test]
fn launch_token_routes_as_a_window_intent_and_requires_panel_identity() {
    use crate::catalogue::{CommandClass, command_class};

    let verb = "comp.launch.token";
    assert_eq!(command_class(verb), Some(CommandClass::Window));
    let args = json!({"output":"DP-1","edge":"left","surface":"viu-panel-left","generation":2});
    let Ok(Request::Panel(panel)) = classify(verb, &args, false) else {
        panic!("launch token request did not route");
    };
    assert!(panel.launch && !panel.keyboard);
    assert_eq!(panel.generation, Some(2));
    assert!(panel.sender.is_empty() && panel.sender_connection.is_none());
    for (field, value) in [
        ("output", Value::Null),
        ("edge", json!("centre")),
        ("surface", json!("")),
        ("generation", Value::Null),
        ("seat", json!("human")),
        ("sender", json!("shell")),
        ("acquire", json!(false)),
        ("release_serial", json!(-1)),
        ("release_serial", json!(1_u64 << 32)),
    ] {
        let mut bad = args.clone();
        bad[field] = value;
        let reply = refused_body(classify(verb, &bad, false).unwrap_err());
        assert_eq!(reply["field"], field, "{bad}: {reply}");
    }
    let mut release = args.clone();
    release["release_serial"] = json!(u32::MAX);
    let Ok(Request::Panel(panel)) = classify(verb, &release, false) else {
        panic!("a launch that names its press did not route");
    };
    assert_eq!(panel.release_serial, Some(u32::MAX));
    // Mode reports never release the keyboard.
    release["mode"] = json!("docked");
    assert!(classify("comp.panel.mode", &release, false).is_err());
}

#[test]
fn panel_focus_only_accepts_a_release_serial_on_give_back() {
    let verb = "comp.panel.focus";
    let mut args = json!({"output":"DP-1","edge":"top","surface":"viu-panel-top",
        "generation":2,"acquire":false,"release_serial":0});
    let Ok(Request::Panel(panel)) = classify(verb, &args, false) else {
        panic!("a close naming its press did not route");
    };
    assert_eq!(panel.release_serial, Some(0));
    for serial in [json!(-1), json!(1_u64 << 32), json!("12")] {
        args["release_serial"] = serial;
        assert!(classify(verb, &args, false).is_err());
    }
    args["release_serial"] = json!(9);
    args["acquire"] = json!(true);
    assert!(classify(verb, &args, false).is_err());
}
