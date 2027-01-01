// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use serde_json::{Value, json};
use settings::registry::{Values, apply};

fn mail(id: &str) -> Values {
    Values::from([
        (format!("scouts.{id}.title"), json!("New mail")),
        (
            format!("scouts.{id}.subscriptions"),
            json!(["example.mail.arrived"]),
        ),
        (
            format!("scouts.{id}.check"),
            json!({"kind":"match","when":[
                {"path":"folder","op":"eq","value":"inbox"},
                {"path":"counts.unread","op":"changed"}
            ]}),
        ),
    ])
}

fn refused(base: &Values, changes: Values, path: &str) {
    let errors = apply(base, &changes, &[]).expect_err("invalid Scout accepted");
    assert!(
        errors
            .iter()
            .any(|e| e.path == path && !e.message.is_empty()),
        "{path}: {errors:?}"
    );
}

fn reject(leaf: &str, value: Value, expected: &str) {
    refused(
        &mail("new-mail"),
        Values::from([(format!("scouts.new-mail.{leaf}"), value)]),
        &format!("scouts.new-mail.{expected}"),
    );
}

#[test]
fn family_limit() {
    let mut values = Values::new();
    for i in 0..32 {
        values = apply(&values, &mail(&format!("mail-{i}")), &[]).unwrap();
    }
    refused(&values, mail("another"), "scouts");
}

#[test]
fn forbidden_verbs_in_both_lists() {
    for name in [
        "scout.list",
        "agent.start",
        "settings.get",
        "notify.action",
        "comp.input.send",
        "comp.confirm.ask",
    ] {
        for list in ["actions.read", "actions.approve"] {
            reject(list, json!([name]), list);
        }
    }
}

fn disk() -> Values {
    serde_json::from_value(json!({
        "scouts.disk-low.title":"Disk nearly full",
        "scouts.disk-low.schedule.every_s":300,
        "scouts.disk-low.actions.read":["example.disk"],
        "scouts.disk-low.check":{"kind":"match","read":{"verb":"example.disk","params":{"path":"/"}},
            "when":[{"path":"used_pct","op":"gt","value":90}]}
    })).unwrap()
}

fn patch(base: &Values, path: &str, value: Value) -> Values {
    apply(base, &Values::from([(path.into(), value)]), &[]).unwrap()
}

#[test]
fn whole_float_timer_obeys_the_minimum() {
    let key = "scouts.disk-low.schedule.every_s";
    for seconds in [30.0, 59.0] {
        refused(&disk(), Values::from([(key.into(), json!(seconds))]), key);
    }
    assert_eq!(patch(&disk(), key, json!(60.0))[key], 60);
}

#[test]
fn shared_records_defaults_patch_and_reset() {
    let mut both = disk();
    both.extend(mail("new-mail"));
    let values = apply(&Values::new(), &both, &[]).unwrap();
    let filled = settings::topics::prefix_values(&values, "scouts");
    let mut expected = both;
    for id in ["disk-low", "new-mail"] {
        for (key, default) in [
            ("enabled", json!(true)),
            ("schedule.every_s", json!(0)),
            ("subscriptions", json!([])),
            ("actions.read", json!([])),
            ("actions.approve", json!([])),
            ("cooldown_s", json!(300)),
            ("goal", json!("")),
            ("model", json!("local")),
        ] {
            expected
                .entry(format!("scouts.{id}.{key}"))
                .or_insert(default);
        }
    }
    assert_eq!(json!(filled), json!(expected));
    let values = patch(&values, "scouts.disk-low.schedule.every_s", json!(60));
    let values = patch(&values, "scouts.new-mail.enabled", json!(false));
    assert_eq!(values["scouts.disk-low.schedule.every_s"], 60);
    assert_eq!(values["scouts.new-mail.enabled"], false);
    let values = apply(&values, &Values::new(), &["scouts.disk-low.*".into()]).unwrap();
    assert_eq!(settings::topics::prefix_values(&values, "scouts").len(), 10);
    let reset: Vec<_> = values.keys().cloned().collect();
    let values = apply(&values, &Values::new(), &reset).unwrap();
    assert!(settings::topics::prefix_values(&values, "scouts").is_empty());
}

#[test]
fn required_fields_and_wake_sources() {
    for leaf in ["title", "check", "subscriptions"] {
        reject(leaf, Value::Null, leaf);
    }
    for (leaf, value, missing) in [
        ("enabled", json!(true), "title"),
        ("title", json!("News"), "check"),
    ] {
        refused(
            &Values::new(),
            Values::from([(format!("scouts.a.{leaf}"), value)]),
            &format!("scouts.a.{missing}"),
        );
    }
    reject("schedule.every_s", json!(60), "check.read");
    refused(
        &disk(),
        Values::from([("scouts.disk-low.actions.read".into(), json!([]))]),
        "scouts.disk-low.check.read.verb",
    );
    let changes = Values::from([
        ("scouts.disk-low.schedule.every_s".into(), json!(0)),
        (
            "scouts.disk-low.subscriptions".into(),
            json!(["example.disk.changed"]),
        ),
    ]);
    apply(&disk(), &changes, &[]).unwrap();
}

#[test]
fn identifiers_and_profiles() {
    for id in ["a", "disk-9", &"x".repeat(32)] {
        apply(&Values::new(), &mail(id), &[]).unwrap();
        patch(&mail("new-mail"), "scouts.new-mail.model", json!(id));
    }
    for id in [
        "",
        "9a",
        "-x",
        "X",
        "xA",
        "a_b",
        "a.b",
        "é",
        &"x".repeat(33),
    ] {
        refused(&Values::new(), mail(id), &format!("scouts.{id}.title"));
        reject("model", json!(id), "model");
    }
}

#[test]
fn text_bytes_flags_and_seconds() {
    for (leaf, value) in [
        ("title", json!("x")),
        ("title", json!("é".repeat(40))),
        ("goal", json!("")),
        ("goal", json!("é".repeat(1000))),
        ("enabled", json!(false)),
        ("enabled", json!(true)),
        ("cooldown_s", json!(0)),
        ("cooldown_s", json!(86400)),
        ("schedule.every_s", json!(0)),
    ] {
        patch(&mail("new-mail"), &format!("scouts.new-mail.{leaf}"), value);
    }
    for seconds in [60, 604800] {
        patch(&disk(), "scouts.disk-low.schedule.every_s", json!(seconds));
    }
    for (leaf, value) in [
        ("title", json!("")),
        ("title", json!(format!("{}x", "é".repeat(40)))),
        ("goal", json!(format!("{}x", "é".repeat(1000)))),
        ("goal", json!(false)),
        ("enabled", json!(1)),
        ("enabled", json!("true")),
        ("cooldown_s", json!(-1)),
        ("cooldown_s", json!(86401)),
        ("cooldown_s", json!(1.1)),
        ("schedule.every_s", json!(-1)),
        ("schedule.every_s", json!(1)),
        ("schedule.every_s", json!(59)),
        ("schedule.every_s", json!(604801)),
        ("schedule.every_s", json!(60.5)),
    ] {
        reject(leaf, value, leaf);
    }
}

#[test]
fn bounded_lists_and_exact_topics() {
    for (leaf, n) in [
        ("subscriptions", 8),
        ("actions.read", 16),
        ("actions.approve", 8),
    ] {
        let mut names: Vec<_> = (1..n).map(|i| format!("example.action{i}")).collect();
        names.push("example.disk".into());
        let (base, id) = if leaf == "subscriptions" {
            (disk(), "disk-low")
        } else {
            (mail("new-mail"), "new-mail")
        };
        let path = format!("scouts.{id}.{leaf}");
        patch(&base, &path, json!([]));
        patch(&base, &path, json!(names));
        names.push("one.more".into());
        reject(leaf, json!(names), leaf);
        reject(leaf, json!("example.disk"), leaf);
        reject(leaf, json!([1]), leaf);
    }
    for topics in [
        json!([""]),
        json!(["*"]),
        json!(["example.*"]),
        json!(["example.?"]),
        json!(["scout.error"]),
        json!(["a.b", "a.b"]),
    ] {
        reject("subscriptions", topics, "subscriptions");
    }
}

#[test]
fn command_names_and_exclusions() {
    for list in ["actions.read", "actions.approve"] {
        let path = format!("scouts.new-mail.{list}");
        for name in [
            "a.b",
            "a.b-c.d_9",
            "scouts.list",
            "notify.action.get",
            &format!("a.{}", "x".repeat(94)),
        ] {
            patch(&mail("new-mail"), &path, json!([name]));
        }
        for name in [
            "",
            "a",
            ".b",
            "a.",
            "a..b",
            "A.b",
            "a.3",
            "a._b",
            "a.-b",
            "a.*",
            "a.b/c",
            &format!("a.{}", "x".repeat(95)),
        ] {
            reject(list, json!([name]), list);
        }
    }
    reject(
        "actions.read",
        json!(["example.app.execute"]),
        "actions.read",
    );
    patch(
        &mail("new-mail"),
        "scouts.new-mail.actions.approve",
        json!(["example.execute"]),
    );
    refused(
        &disk(),
        Values::from([(
            "scouts.disk-low.actions.approve".into(),
            json!(["example.disk"]),
        )]),
        "scouts.disk-low.actions.approve",
    );
}

fn with_rows(rows: Value) -> Value {
    json!({"kind":"match","when":rows})
}

#[test]
fn match_shape_and_paths() {
    let row = json!({"path":"a.b","op":"changed"});
    for n in [1, 8] {
        patch(
            &mail("new-mail"),
            "scouts.new-mail.check",
            with_rows(json!(vec![&row; n])),
        );
    }
    for n in [0, 9] {
        reject("check", with_rows(json!(vec![&row; n])), "check.when");
    }
    for path in ["", ".a", "a.", "a..b"] {
        reject(
            "check",
            with_rows(json!([{"path":path,"op":"changed"}])),
            "check.when[0].path",
        );
    }
    for (check, path) in [
        (json!(false), "check"),
        (json!({"kind":"script"}), "check.kind"),
        (json!({"kind":"match"}), "check.when"),
        (json!({"kind":"match","extra":1}), "check.extra"),
        (
            json!({"kind":"match","read":{"extra":1}}),
            "check.read.extra",
        ),
        (json!({"kind":"match","read":{}}), "check.read.verb"),
        (
            json!({"kind":"match","read":{"verb":"a.b","params":[]}}),
            "check.read.params",
        ),
        (with_rows(json!([{"extra":true}])), "check.when[0].extra"),
        (with_rows(json!([{"op":"eq"}])), "check.when[0].path"),
        (
            with_rows(json!([{"path":"a","op":"bad"}])),
            "check.when[0].op",
        ),
    ] {
        reject("check", check, path);
    }
}

#[test]
fn operands_and_exact_numbers() {
    let check = |op: &str, value: Value| with_rows(json!([{"path":"a","op":op,"value":value}]));
    for (op, value) in [
        ("eq", json!(true)),
        ("ne", json!("")),
        ("contains", json!("text")),
        ("gt", json!(0.5)),
        ("lt", json!(-(1_i64 << 53))),
        ("eq", json!(1_i64 << 53)),
    ] {
        patch(&mail("new-mail"), "scouts.new-mail.check", check(op, value));
    }
    for op in ["eq", "ne", "lt", "gt", "contains"] {
        reject(
            "check",
            with_rows(json!([{"path":"a","op":op}])),
            "check.when[0].value",
        );
    }
    for (op, value) in [
        ("changed", json!(null)),
        ("changed", json!(true)),
        ("lt", json!("0")),
        ("gt", json!(true)),
        ("contains", json!(1)),
        ("eq", json!(null)),
        ("ne", json!([])),
        ("eq", json!({})),
        ("eq", json!((1_i64 << 53) + 1)),
        ("lt", json!(-(1_i64 << 53) - 1)),
        ("gt", json!(1e30)),
    ] {
        reject("check", check(op, value), "check.when[0].value");
    }
    let mut bad = disk();
    bad.get_mut("scouts.disk-low.check").unwrap()["read"]["params"]["nested"] =
        json!([(1_i64 << 53) + 1]);
    refused(
        &Values::new(),
        bad,
        "scouts.disk-low.check.read.params.nested[0]",
    );
}

#[test]
fn compact_filled_record_budget() {
    let mut data = json!({
        "title":"New mail","enabled":true,"schedule":{"every_s":0},
        "subscriptions":["example.mail.arrived"],"cooldown_s":300,
        "goal":"","actions":{"read":[],"approve":[]},"model":"local",
        "check":with_rows(json!([{"path":"folder","op":"eq","value":""}]))
    });
    let room = 6144 - data.to_string().len();
    data["check"]["when"][0]["value"] = json!("x".repeat(room));
    assert_eq!(data.to_string().len(), 6144);
    patch(
        &mail("new-mail"),
        "scouts.new-mail.check",
        data["check"].clone(),
    );
    data["check"]["when"][0]["value"] = json!("x".repeat(room + 1));
    refused(
        &mail("new-mail"),
        Values::from([("scouts.new-mail.check".into(), data["check"].clone())]),
        "scouts.new-mail",
    );
}
