// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use serde_json::{Value, json};
use settings::registry::{Values, apply};

fn mail(id: &str) -> Values {
    Values::from([
        (format!("scouts.{id}.title"), json!("New mail")),
        (format!("scouts.{id}.subscriptions"), json!(["example.mail.arrived"])),
        (format!("scouts.{id}.check"), json!({"kind":"match","when":[
            {"path":"folder","op":"eq","value":"inbox"},
            {"path":"counts.unread","op":"changed"}
        ]})),
    ])
}

fn refused(base: &Values, changes: Values, path: &str) {
    let errors = apply(base, &changes, &[]).expect_err("invalid Scout accepted");
    assert!(errors.iter().any(|e| e.path == path && !e.message.is_empty()), "{path}: {errors:?}");
}

fn reject(leaf: &str, value: Value, expected: &str) {
    refused(&mail("new-mail"), Values::from([(format!("scouts.new-mail.{leaf}"), value)]), &format!("scouts.new-mail.{expected}"));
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
    for name in ["scout.list", "agent.start", "settings.get", "notify.action", "comp.input.send", "comp.confirm.ask"] {
        for list in ["actions.read", "actions.approve"] {
            reject(list, json!([name]), list);
        }
    }
}
