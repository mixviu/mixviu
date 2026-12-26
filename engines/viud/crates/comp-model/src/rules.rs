// SPDX-License-Identifier: MIT OR Apache-2.0
//! Persistent first-map placement, using the one-shot launch placement payload.
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
};

use serde_json::{Value, json};

use crate::{
    observation::SetValidationError,
    reply::ControlReply,
    request::{ExpectPlacement, WindowCommand, WindowOp, parse_window_command},
};

/// The longest `output` a rule may name, as the launch parser has it for
/// `app_id`, and the most of a refused name that is listed and logged.
const MAX_NAME_BYTES: usize = 256;

const HINT: &str = "Correct windows.rules in settingsd, for example [{\"app_id\":\"example.mail\",\"workspace\":1}].";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rules {
    valid: Vec<(Value, ExpectPlacement)>,
    skipped: Vec<Value>,
}

thread_local! {
    // Installed by the compositor's settings consumer on the engine thread.
    // `None` until the first settings snapshot has arrived.
    static CURRENT: RefCell<Option<Rules>> = RefCell::default();
    // Rule outputs already reported as missing, until the rules change.
    static MISSING_OUTPUTS: RefCell<BTreeSet<String>> = RefCell::default();
}

impl Rules {
    pub fn parse(value: &Value) -> Self {
        let mut rules = Self::default();
        let mut first = BTreeMap::new();
        for (index, entry) in value.as_array().into_iter().flatten().enumerate() {
            let app_id = entry.get("app_id").and_then(Value::as_str);
            let mut skip = |field: String, reason: String, hint: &str| {
                rules.skipped.push(json!({
                    "index": index, "app_id": app_id.map(shortened),
                    "field": shortened(&field), "reason": reason, "hint": hint,
                }));
            };
            match parse_rule(entry) {
                Ok(spec) => match first.get(&spec.app_id) {
                    Some(winner) => skip(
                        "app_id".into(),
                        format!("duplicate: rule {winner} already matches this app_id"),
                        "Only the first rule for an app_id applies. Merge this one into it or remove it from windows.rules.",
                    ),
                    None => {
                        first.insert(spec.app_id.clone(), index);
                        rules.valid.push((entry.clone(), spec));
                    }
                },
                Err((field, reason)) => skip(field, reason.to_owned(), HINT),
            }
        }
        rules
    }

    pub fn install(self, mut warn: impl FnMut(&Value)) {
        CURRENT.with_borrow_mut(|current| {
            if current.as_ref() != Some(&self) {
                self.skipped.iter().for_each(&mut warn);
                MISSING_OUTPUTS.with_borrow_mut(BTreeSet::clear);
                *current = Some(self);
            }
        });
    }
}

/// The `comp.rules.list` reply.
pub fn list() -> ControlReply {
    CURRENT.with_borrow(|rules| {
        let Some(rules) = rules else {
            return ControlReply::refused(
                "rules_not_loaded",
                json!({"hint":"windows.rules has not arrived from settingsd yet. Check that settingsd is running, then call comp.rules.list again; settings.get reads the stored value."}),
            );
        };
        let valid: Vec<_> = rules.valid.iter().map(|(entry, _)| entry).collect();
        ControlReply::Body(json!({"rules": valid, "skipped": rules.skipped}))
    })
}

pub fn matching(app_id: &str, count: u32) -> Option<ExpectPlacement> {
    CURRENT.with_borrow(|rules| {
        let (entry, spec) = rules
            .as_ref()?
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

/// True the first time a rule's `output` matches no output, so it is logged
/// once rather than at every new window.
pub fn first_missing_output(name: &str) -> bool {
    MISSING_OUTPUTS.with_borrow_mut(|seen| seen.insert(name.to_owned()))
}

fn shortened(text: &str) -> String {
    if text.len() <= MAX_NAME_BYTES {
        return text.to_owned();
    }
    format!("{}…", &text[..text.floor_char_boundary(MAX_NAME_BYTES)])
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
    // The launch parser also accepts a pid alone, which a rule cannot match.
    if hint
        .get("app_id")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        return Err(bad("app_id", "expected a non-empty string"));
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
    if hint
        .get("output")
        .and_then(Value::as_str)
        .is_some_and(|name| name.len() > MAX_NAME_BYTES)
    {
        return Err(bad("output", "expected at most 256 bytes"));
    }
    // A floating window without geometry opens where it would without a rule.
    if hint.contains_key("output")
        && !hint.contains_key("geometry")
        && entry["placement"] != "maximized"
    {
        return Err(bad(
            "output",
            "output needs placement maximized or a geometry",
        ));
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

    fn listed() -> Value {
        list().wire_json()
    }

    fn load(value: Value) -> Value {
        Rules::parse(&value).install(|_| {});
        listed()
    }

    #[test]
    fn rules_query_names_the_refused_key_and_the_working_call() {
        for (args, field) in [
            (json!({"path":"windows.rules"}), "path"),
            (json!([]), "args"),
        ] {
            let reply = parse_window_command("comp.rules.list", &args)
                .unwrap_err()
                .wire_json();
            assert_eq!(reply["error"], "invalid_args", "{reply}");
            assert_eq!(reply["field"], field, "{reply}");
            let hint = reply["hint"].as_str().unwrap();
            assert!(hint.contains(field), "{hint}");
            assert!(hint.contains("comp.rules.list with {}"), "{hint}");
        }
        assert!(matches!(
            parse_window_command("comp.rules.list", &json!({})),
            Ok(WindowCommand::Op(WindowOp::ListRules))
        ));
    }

    #[test]
    fn unloaded_rules_are_not_reported_as_no_rules() {
        let reply = listed();
        assert_eq!(reply["error"], "rules_not_loaded", "{reply}");
        assert!(reply["hint"].as_str().unwrap().contains("comp.rules.list"));
        assert!(reply.get("rules").is_none(), "{reply}");
        assert_eq!(load(json!([])), json!({"rules":[],"skipped":[]}));
    }

    #[test]
    fn a_bad_entry_is_skipped_by_field_and_the_rest_apply() {
        let geometry = |x: Value, y: Value, width: Value, height: Value| json!({"app_id":"bad","geometry":{"x":x,"y":y,"width":width,"height":height}});
        let cases = [
            (json!("bad"), "entry"),
            (json!({"workspace":2}), "app_id"),
            (json!({"app_id":null}), "app_id"),
            (json!({"app_id":""}), "app_id"),
            (json!({"app_id":7}), "app_id"),
            (json!({"app_id":"x".repeat(257)}), "app_id"),
            (json!({"app_id":"bad","pid":1}), "pid"),
            (json!({"app_id":"bad","workspace":0}), "workspace"),
            (json!({"app_id":"bad","workspace":-1}), "workspace"),
            (json!({"app_id":"bad","workspace":1.5}), "workspace"),
            (json!({"app_id":"bad","workspace":"2"}), "workspace"),
            (json!({"app_id":"bad","placement":"tiled"}), "placement"),
            (json!({"app_id":"bad","placement":true}), "placement"),
            (json!({"app_id":"bad","geometry":[1,2,3,4]}), "geometry"),
            (
                json!({"app_id":"bad","geometry":{"x":1,"y":2,"w":3,"h":4}}),
                "geometry",
            ),
            (
                json!({"app_id":"bad","geometry":{"x":1,"y":2,"width":3}}),
                "geometry",
            ),
            (
                geometry(json!(0), json!(0), json!(0), json!(100)),
                "geometry",
            ),
            (
                geometry(json!(0), json!(0), json!(100), json!(-1)),
                "geometry",
            ),
            (
                geometry(json!("0"), json!(0), json!(100), json!(100)),
                "geometry",
            ),
            (
                geometry(json!(0), json!(0), json!(10.5), json!(100)),
                "geometry",
            ),
            (
                geometry(json!(0), json!(0), json!(1u64 << 40), json!(100)),
                "geometry",
            ),
            (
                json!({"app_id":"bad","placement":"maximized","geometry":{"x":0,"y":0,"width":1,"height":1}}),
                "geometry",
            ),
            (json!({"app_id":"bad","output":5}), "output"),
            (json!({"app_id":"bad","output":null}), "output"),
            (json!({"app_id":"bad","output":"example-1"}), "output"),
            (
                json!({"app_id":"bad","output":"example-1","placement":"floating","workspace":2}),
                "output",
            ),
            (json!({"app_id":"bad","keep_above":"yes"}), "keep_above"),
            (json!({"app_id":"bad","all_workspaces":1}), "all_workspaces"),
        ];
        for (entry, field) in cases {
            let reply = load(json!([entry, {"app_id":"good","workspace":2}]));
            assert_eq!(reply["skipped"].as_array().unwrap().len(), 1, "{entry}");
            assert_eq!(reply["skipped"][0]["index"], 0, "{entry}");
            assert_eq!(reply["skipped"][0]["field"], field, "{entry} {reply}");
            assert!(reply["skipped"][0]["hint"].is_string(), "{entry}");
            assert_eq!(
                reply["rules"],
                json!([{"app_id":"good","workspace":2}]),
                "{entry}"
            );
            assert!(matching("bad", 4).is_none(), "{entry}");
            assert_eq!(matching("good", 4).unwrap().workspace, Some(2));
        }
    }

    #[test]
    fn a_refused_entry_is_listed_with_its_text_cut_short() {
        // 255 bytes, then a two-byte letter across the limit.
        let long = format!("{}{}", "a".repeat(255), "é".repeat(100_000));
        let cut = format!("{}…", "a".repeat(255));
        for (entry, app_id, field) in [
            (json!({"app_id":&long}), json!(&cut), "app_id"),
            (
                json!({"app_id":"a","placement":"maximized","output":&long}),
                json!("a"),
                "output",
            ),
            (json!({"app_id":"a",&long:1}), json!("a"), cut.as_str()),
        ] {
            let reply = load(json!([entry, {"app_id":"b".repeat(256)}]));
            assert_eq!(reply["skipped"].as_array().unwrap().len(), 1);
            assert_eq!(reply["skipped"][0]["app_id"], app_id);
            assert_eq!(reply["skipped"][0]["field"], field);
            assert_eq!(reply["rules"].as_array().unwrap().len(), 1);
        }
    }

    #[test]
    fn a_later_duplicate_is_listed_as_skipped() {
        let reply = load(json!([
            {"app_id":"app","workspace":0},
            {"app_id":"app","workspace":2},
            {"app_id":"app","workspace":3}
        ]));
        assert_eq!(reply["rules"], json!([{"app_id":"app","workspace":2}]));
        assert_eq!(reply["skipped"][1]["index"], 2);
        assert_eq!(reply["skipped"][1]["field"], "app_id");
        assert_eq!(
            reply["skipped"][1]["reason"],
            "duplicate: rule 1 already matches this app_id"
        );
        assert_eq!(matching("app", 4).unwrap().workspace, Some(2));
    }

    #[test]
    fn an_unknown_output_is_kept_and_reported_once_per_rule_set() {
        let rules = json!([{"app_id":"app","output":"example-gone","placement":"maximized"}]);
        let reply = load(rules.clone());
        assert_eq!(reply["rules"], rules);
        assert_eq!(
            matching("app", 4).unwrap().output.as_deref(),
            Some("example-gone")
        );
        assert!(first_missing_output("example-gone"));
        assert!(!first_missing_output("example-gone"));
        // An identical snapshot changes nothing.
        load(rules);
        assert!(!first_missing_output("example-gone"));
        load(json!([]));
        assert!(first_missing_output("example-gone"));
    }
}
