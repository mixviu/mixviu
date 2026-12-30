// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Scout definitions. The Mix service reads the filled keys topic. No
//! desktop view or render domain depends on these settings.
use super::{DefaultValue as D, Grammar, KeyDef, Kind::*, Values};
use crate::Diagnostic;
use serde_json::{Value, json};
use std::collections::BTreeSet;

const MAX_BYTES: usize = 6144;
pub(super) const OPS: &[&str] = &["eq", "ne", "lt", "gt", "contains", "changed"];
pub(super) const ID_HINT: &str = "Use [a-z][a-z0-9-]{0,31} for the id, e.g. scouts.disk-low.title";
const COMMAND: super::Kind = Str(Grammar::Command, 96);

const fn key(path: &'static str, kind: super::Kind, default: D, usage: &'static str) -> KeyDef {
    KeyDef::new(path, kind, default)
        .page("scouts")
        .mix()
        .export_only()
        .used_when(usage)
}

pub(super) const KEYS: &[KeyDef] = &[
    key(
        "scouts.<id>.title",
        Str(Grammar::Text, 80),
        D::None,
        "Required name on lists and cards, 1 to 80 bytes",
    ),
    key(
        "scouts.<id>.enabled",
        Bool,
        D::Bool(true),
        "Pause the Scout when false",
    ),
    key(
        "scouts.<id>.schedule.every_s",
        Int {
            min: 0,
            max: 604800,
            step: 1,
        },
        D::Int(0),
        "Seconds between reads, 60 to 604800 or 0 for no timer",
    ),
    key(
        "scouts.<id>.subscriptions",
        List(&Str(Grammar::Topic, MAX_BYTES), 0, 8),
        D::Json("[]"),
        "Distinct exact topics outside scout.*, required without a timer",
    ),
    key(
        "scouts.<id>.check",
        ScoutCheck,
        D::None,
        "Required match conditions on the event or read reply. A timer requires a read",
    ),
    key(
        "scouts.<id>.cooldown_s",
        Int {
            min: 0,
            max: 86400,
            step: 1,
        },
        D::Int(300),
        "Minimum seconds between escalations",
    ),
    key(
        "scouts.<id>.goal",
        Str(Grammar::Text, 2000),
        D::Text(""),
        "What to ask the model on escalation",
    ),
    key(
        "scouts.<id>.actions.read",
        List(&COMMAND, 0, 16),
        D::Json("[]"),
        "Commands the Scout may query without asking, excluding *.execute",
    ),
    key(
        "scouts.<id>.actions.approve",
        List(&COMMAND, 0, 8),
        D::Json("[]"),
        "Commands requiring approval each time, separate from reads",
    ),
    key(
        "scouts.<id>.model",
        Str(Grammar::ScoutId, 32),
        D::Text("local"),
        "Model profile for escalation",
    ),
];

pub(super) fn id(s: &str) -> bool {
    s.len() <= 32
        && s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(super) fn command(s: &str) -> bool {
    s.contains('.')
        && s.split('.').all(|part| {
            part.starts_with(|c: char| c.is_ascii_lowercase())
                && part.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_')
                })
        })
}

pub(super) fn topic(s: &str) -> bool {
    !s.is_empty()
        && !s.contains(['*', '?'])
        && !s.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn error(path: &str, message: &str) -> Diagnostic {
    Diagnostic::new("validation_failed", path, message)
}

pub(super) fn leaf(
    pattern: &str,
    path: &str,
    checked: Result<Value, Diagnostic>,
) -> Result<Value, Diagnostic> {
    let value = checked.map_err(|mut e| {
        let example = match pattern {
            "scouts.<id>.title" => "\"New mail\"",
            "scouts.<id>.enabled" => "true",
            "scouts.<id>.schedule.every_s" => return period_error(path),
            "scouts.<id>.cooldown_s" => "300",
            "scouts.<id>.subscriptions" => "[\"example.mail.arrived\"]",
            "scouts.<id>.goal" => "\"Summarise the mail\"",
            "scouts.<id>.model" => "\"local\" matching [a-z][a-z0-9-]{0,31}",
            "scouts.<id>.check" => return e,
            _ => "[\"example.disk\"] with each segment matching [a-z][a-z0-9_-]*",
        };
        e.message.push_str(&format!(". Try {example}"));
        e
    })?;
    match pattern {
        "scouts.<id>.title" if value == "" => {
            return Err(error(path, "A title is required, e.g. \"New mail\""));
        }
        "scouts.<id>.schedule.every_s" if matches!(value.as_i64(), Some(1..=59)) => {
            return Err(period_error(path));
        }
        "scouts.<id>.subscriptions" => {
            let mut seen = BTreeSet::new();
            for name in strings(&value) {
                if name.starts_with("scout.") {
                    return Err(error(
                        path,
                        "A Scout cannot wake itself. Use a topic outside scout.*, e.g. example.mail.arrived",
                    ));
                }
                if !seen.insert(name) {
                    return Err(error(
                        path,
                        "Repeated topic. List each once, e.g. [\"example.mail.arrived\"]",
                    ));
                }
            }
        }
        "scouts.<id>.actions.read" | "scouts.<id>.actions.approve" => {
            for name in strings(&value) {
                if name == "notify.action"
                    || [
                        "scout.",
                        "agent.",
                        "settings.",
                        "comp.input.",
                        "comp.confirm.",
                    ]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
                {
                    return Err(error(
                        path,
                        &format!(
                            "Scouts cannot name {name}. Use an allowed command, e.g. example.disk"
                        ),
                    ));
                }
                if pattern.ends_with(".read") && name.ends_with(".execute") {
                    return Err(error(
                        path,
                        "Reads cannot use *.execute. Name a query, e.g. example.disk",
                    ));
                }
            }
        }
        _ => {}
    }
    Ok(value)
}

fn period_error(path: &str) -> Diagnostic {
    error(path, "Use 0 or 60 to 604800 whole seconds, e.g. 300")
}

fn strings(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

fn fields(path: &str, value: &Value, allowed: &[&str], example: &str) -> Result<(), Diagnostic> {
    let Some(map) = value.as_object() else {
        return Err(error(path, &format!("Expected an object, e.g. {example}")));
    };
    if let Some(key) = map.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(error(
            &format!("{path}.{key}"),
            &format!("Unknown field. Try {example}"),
        ));
    }
    Ok(())
}

const ROW: &str = r#"{"path":"used_pct","op":"gt","value":90}"#;
const MATCH: &str = r#"{"kind":"match","when":[{"path":"folder","op":"changed"}]}"#;
const READ: &str = r#"{"verb":"example.disk","params":{}}"#;

pub(super) fn check(path: &str, value: &Value) -> Result<Value, Diagnostic> {
    fields(path, value, &["kind", "read", "when"], MATCH)?;
    if value["kind"] != "match" {
        return Err(error(
            &format!("{path}.kind"),
            "Expected check kind \"match\"",
        ));
    }
    if let Some(read) = value.get("read") {
        let path = format!("{path}.read");
        fields(&path, read, &["verb", "params"], READ)?;
        if !read["verb"].is_string() {
            return Err(error(
                &format!("{path}.verb"),
                "Name a read command, e.g. example.disk",
            ));
        }
        if read.get("params").is_some_and(|p| !p.is_object()) {
            return Err(error(
                &format!("{path}.params"),
                "Expected a parameter object, e.g. {}",
            ));
        }
    }
    let rows = value["when"]
        .as_array()
        .filter(|rows| (1..=8).contains(&rows.len()))
        .ok_or_else(|| {
            error(
                &format!("{path}.when"),
                &format!("Expected 1 to 8 rows, e.g. [{ROW}]"),
            )
        })?;
    for (i, row) in rows.iter().enumerate() {
        let path = format!("{path}.when[{i}]");
        fields(&path, row, &["path", "op", "value"], ROW)?;
        if !row["path"]
            .as_str()
            .is_some_and(|s| s.split('.').all(|key| !key.is_empty()))
        {
            return Err(error(
                &format!("{path}.path"),
                "Join non-empty object keys with dots, e.g. counts.unread",
            ));
        }
        let op = row["op"]
            .as_str()
            .filter(|op| OPS.contains(op))
            .ok_or_else(|| error(&format!("{path}.op"), "Expected a known operator, e.g. eq"))?;
        let value = row.get("value");
        let bad = match op {
            "changed" if value.is_some() => {
                Some(r#"changed takes no value. Try {"path":"folder","op":"changed"}"#)
            }
            "changed" => None,
            "gt" | "lt" if !row["value"].is_number() => Some("Supply a numeric value, e.g. 90"),
            "contains" if !row["value"].is_string() => Some("Supply a text value, e.g. \"inbox\""),
            _ if !matches!(
                value,
                Some(Value::String(_) | Value::Number(_) | Value::Bool(_))
            ) =>
            {
                Some("Supply a text, number or boolean value, e.g. true")
            }
            _ => None,
        };
        if let Some(reason) = bad {
            return Err(error(&format!("{path}.value"), reason));
        }
    }
    let mut normal = value.clone();
    numbers(path, &mut normal)?;
    Ok(normal)
}

// Strict data reads numbers back as floats. Restore integer spelling for
// the store seal, including in arbitrary nested read parameters. Check
// integers before casting so 2^53 + 1 cannot round down to the limit.
fn numbers(path: &str, value: &mut Value) -> Result<(), Diagnostic> {
    const MAX: u64 = 1 << 53;
    match value {
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            if !f.is_finite()
                || f.abs() > MAX as f64
                || n.as_i64().is_some_and(|i| i.unsigned_abs() > MAX)
            {
                return Err(error(
                    path,
                    "Expected a finite number within ±2^53, e.g. 90",
                ));
            }
            if f.fract() == 0.0 {
                *value = Value::from(f as i64);
            }
        }
        Value::Array(items) => {
            for (i, item) in items.iter_mut().enumerate() {
                numbers(&format!("{path}[{i}]"), item)?;
            }
        }
        Value::Object(items) => {
            for (key, item) in items {
                numbers(&format!("{path}.{key}"), item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn validate(values: &Values, changes: &Values) -> Vec<Diagnostic> {
    // Include explicit writes of defaults even though the sparse map
    // elides them. Null and prefix resets alone never create a Scout.
    let ids: BTreeSet<_> = values
        .keys()
        .chain(changes.iter().filter(|(_, v)| !v.is_null()).map(|(k, _)| k))
        .filter_map(|k| k.strip_prefix("scouts.")?.split_once('.').map(|(id, _)| id))
        .collect();
    ids.into_iter()
        .filter_map(|id| record(values, id).err())
        .collect()
}

fn record(values: &Values, id: &str) -> Result<(), Diagnostic> {
    let base = format!("scouts.{id}");
    let mut data = json!({});
    for def in KEYS {
        let leaf = def.path.strip_prefix("scouts.<id>.").unwrap();
        let path = format!("{base}.{leaf}");
        let Some(value) = super::effective(values, &path) else {
            let example = if leaf == "title" {
                "\"New mail\""
            } else {
                MATCH
            };
            return Err(error(
                &path,
                &format!("Missing {leaf}. Include it in settings.apply, e.g. {example}"),
            ));
        };
        if let Some((group, field)) = leaf.split_once('.') {
            data[group][field] = value;
        } else {
            data[leaf] = value;
        }
    }
    let check = &data["check"];
    if data["schedule"]["every_s"] == 0 {
        if data["subscriptions"] == json!([]) {
            return Err(error(
                &format!("{base}.subscriptions"),
                "Without a timer supply at least one topic, e.g. [\"example.mail.arrived\"]",
            ));
        }
    } else if check.get("read").is_none() {
        return Err(error(
            &format!("{base}.check.read"),
            &format!("Timers require a read, e.g. {READ}"),
        ));
    }
    let reads = &data["actions"]["read"];
    let approved = &data["actions"]["approve"];
    if strings(approved).any(|name| strings(reads).any(|read| name == read)) {
        return Err(error(
            &format!("{base}.actions.approve"),
            "A command cannot be in both lists. Remove duplicates, e.g. use []",
        ));
    }
    if let Some(read) = check.get("read")
        && !strings(reads).any(|name| read["verb"] == name)
    {
        return Err(error(
            &format!("{base}.check.read.verb"),
            "Use a command in actions.read, e.g. add example.disk and read example.disk",
        ));
    }
    // Object key order does not affect compact JSON length.
    if data.to_string().len() > MAX_BYTES {
        return Err(error(
            &base,
            "Filled Scout exceeds 6144 bytes. Shorten its fields, e.g. use an empty goal \"\"",
        ));
    }
    Ok(())
}
