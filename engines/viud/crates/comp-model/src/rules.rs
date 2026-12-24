// SPDX-License-Identifier: MIT OR Apache-2.0
//! Persistent first-map placement, using the one-shot launch placement payload.
use std::cell::RefCell;

use serde_json::{Value, json};

use crate::{
    observation::SetValidationError,
    reply::ControlReply,
    request::{ExpectPlacement, WindowCommand, WindowOp, parse_window_command},
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rules {
    valid: Vec<(Value, ExpectPlacement)>,
    skipped: Vec<Value>,
}

thread_local! {
    // Installed by the compositor's settings consumer on the engine thread.
    static CURRENT: RefCell<Rules> = RefCell::default();
}

impl Rules {
    pub fn parse(value: &Value) -> Self {
        let mut rules = Self::default();
        for (index, entry) in value.as_array().into_iter().flatten().enumerate() {
            match parse_rule(entry) {
                Ok(spec) => rules.valid.push((entry.clone(), spec)),
                Err((field, reason)) => rules.skipped.push(json!({
                    "index": index, "app_id": entry.get("app_id").and_then(Value::as_str),
                    "field": field, "reason": reason,
                    "hint": "Correct windows.rules in settingsd, for example [{\"app_id\":\"example.mail\",\"workspace\":1}].",
                })),
            }
        }
        rules
    }

    pub fn install(self, mut warn: impl FnMut(&Value)) {
        CURRENT.with_borrow_mut(|current| {
            if *current != self {
                self.skipped.iter().for_each(&mut warn);
                *current = self;
            }
        });
    }
}

pub fn list() -> Value {
    CURRENT.with_borrow(|rules| {
        let valid: Vec<_> = rules.valid.iter().map(|(entry, _)| entry).collect();
        json!({"rules": valid, "skipped": rules.skipped})
    })
}

pub fn matching(app_id: &str, count: u32) -> Option<ExpectPlacement> {
    CURRENT.with_borrow(|rules| {
        let (entry, spec) = rules
            .valid
            .iter()
            .find(|(_, spec)| spec.app_id.as_deref() == Some(app_id))?;
        let mut spec = spec.clone();
        spec.workspace = entry.get("workspace").map(|ws| {
            ws.as_u64()
                .unwrap_or(u64::from(count))
                .min(u64::from(count)) as u32
        });
        Some(spec)
    })
}

fn parse_rule(entry: &Value) -> Result<ExpectPlacement, (String, &'static str)> {
    let bad = |field: &str, reason| (field.to_owned(), reason);
    let mut hint = entry
        .as_object()
        .cloned()
        .ok_or_else(|| bad("entry", "expected a map"))?;
    let allowed = [
        "app_id",
        "workspace",
        "placement",
        "output",
        "geometry",
        "keep_above",
        "all_workspaces",
    ];
    if let Some(field) = hint.keys().find(|field| !allowed.contains(&field.as_str())) {
        return Err(bad(field, "unknown field"));
    }
    if let Some(ws) = hint.remove("workspace")
        && ws.as_str() != Some("last")
        && ws.as_u64().is_none_or(|n| n == 0)
    {
        return Err(bad("workspace", "expected a positive integer or last"));
    }
    let placement = hint.get("placement");
    if placement.is_some_and(|p| !matches!(p.as_str(), Some("floating" | "maximized"))) {
        return Err(bad("placement", "expected floating or maximized"));
    }
    if let Some(geometry) = hint.get_mut("geometry") {
        if entry["placement"] == "maximized" {
            return Err(bad("geometry", "geometry requires floating placement"));
        }
        let g = geometry
            .as_object()
            .filter(|g| {
                g.len() == 4
                    && ["x", "y", "width", "height"]
                        .iter()
                        .all(|k| g.contains_key(*k))
            })
            .ok_or_else(|| bad("geometry", "expected x, y, width and height"))?;
        *geometry = json!({"x":g["x"],"y":g["y"],"w":g["width"],"h":g["height"]});
    }
    for field in ["keep_above", "all_workspaces", "output"] {
        if hint.get(field).is_some_and(Value::is_null) {
            return Err(bad(field, "null is not a valid value"));
        }
    }
    match parse_window_command("comp.window.expect", &Value::Object(hint)) {
        Ok(WindowCommand::Op(WindowOp::Expect(spec))) => Ok(spec),
        Err(ControlReply::Validation(SetValidationError::InvalidValue { path, range, .. })) => {
            Err((path, range))
        }
        _ => Err(bad("entry", "invalid launch placement")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_query_names_the_working_call_on_refusal() {
        for args in [json!({"path":"windows.rules"}), json!([])] {
            let reply = parse_window_command("comp.rules.list", &args)
                .unwrap_err()
                .wire_json();
            let hint = reply["hint"].as_str().unwrap();
            assert!(hint.contains("comp.rules.list with {}"));
        }
        assert!(matches!(
            parse_window_command("comp.rules.list", &json!({})),
            Ok(WindowCommand::Op(WindowOp::ListRules))
        ));
    }
}
