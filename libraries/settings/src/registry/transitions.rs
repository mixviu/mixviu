// SPDX-License-Identifier: MIT OR Apache-2.0
//! Append-only registry data migrations. Historical resolver support must be
//! retained for removed names until their sealed interpretations can be checked.
use super::Values;
use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Policy {
    Adopt,
    Pin,
}
#[derive(Clone, Debug)]
pub struct DefaultChange {
    pub key: &'static str,
    pub old: Value,
    pub new: Value,
    pub policy: Policy,
}
#[derive(Clone, Debug)]
pub struct Remap {
    pub key: &'static str,
    pub old: Value,
    pub new: Value,
}
#[derive(Clone, Debug)]
pub struct Transition {
    pub from: u32,
    pub defaults: Vec<DefaultChange>,
    pub remaps: Vec<Remap>,
    pub retired: Vec<&'static str>,
}
#[derive(Clone, Debug, Serialize)]
pub struct Entry {
    pub from: u32,
    pub to: u32,
    pub code: &'static str,
    pub key: String,
    pub old: Value,
    pub new: Value,
}
pub fn declared() -> Vec<Transition> {
    vec![Transition {
        from: 2,
        defaults: vec![DefaultChange {
            key: "window.decorations",
            old: "auto".into(),
            new: "csd".into(),
            policy: Policy::Adopt,
        }],
        remaps: vec![],
        retired: vec![],
    }]
}
/// Require every intervening version, exactly once and in order.
pub fn chain(from: u32, to: u32, table: &[Transition]) -> Result<Vec<&Transition>, String> {
    if from < 2 || from > to {
        return Err(format!("registry {from} cannot open under registry {to}"));
    }
    (from..to)
        .map(|v| {
            let matches: Vec<_> = table.iter().filter(|t| t.from == v).collect();
            if matches.len() == 1 {
                Ok(matches[0])
            } else {
                Err(format!(
                    "registry transition {v} -> {} missing or duplicated",
                    v + 1
                ))
            }
        })
        .collect()
}
/// Fill old defaults only where the stored map was absent. Reverse order
/// handles multiple changes to the same key across skipped versions.
pub fn historical(values: &Values, steps: &[&Transition]) -> Values {
    let mut result = values.clone();
    for step in steps.iter().rev() {
        for change in &step.defaults {
            if !values.contains_key(change.key) {
                result.insert(change.key.into(), change.old.clone());
            }
        }
    }
    result
}
pub fn apply(values: &mut Values, steps: &[&Transition]) -> Vec<Entry> {
    let mut report = Vec::new();
    for step in steps {
        let mut record = |code, key: &str, old, new| {
            report.push(Entry {
                from: step.from,
                to: step.from + 1,
                code,
                key: key.into(),
                old,
                new,
            })
        };
        for change in &step.defaults {
            // Sources are immutable inputs, never migration destinations.
            if change.key == "appearance.source" {
                continue;
            }
            if !values.contains_key(change.key) {
                if change.policy == Policy::Pin {
                    values.insert(change.key.into(), change.old.clone());
                }
                record(
                    if change.policy == Policy::Pin {
                        "pinned"
                    } else {
                        "adopted"
                    },
                    change.key,
                    change.old.clone(),
                    change.new.clone(),
                );
            }
        }
        for remap in &step.remaps {
            if remap.key != "appearance.source" && values.get(remap.key) == Some(&remap.old) {
                values.insert(remap.key.into(), remap.new.clone());
                record(
                    crate::migrate::REPLACED,
                    remap.key,
                    remap.old.clone(),
                    remap.new.clone(),
                );
            }
        }
        for key in &step.retired {
            if *key != "appearance.source"
                && let Some(old) = values.remove(*key)
            {
                record(crate::migrate::RETIRED, key, old, Value::Null);
            }
        }
    }
    report
}
