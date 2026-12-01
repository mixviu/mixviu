// SPDX-License-Identifier: MIT OR Apache-2.0
//! Total comparison of sealed effective maps against declared additions.
use crate::Effective;
use design::transitions::{Operation, ValidatedChain};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub fn compare(
    before: &BTreeMap<String, Effective>,
    after: &BTreeMap<String, Effective>,
    steps: &ValidatedChain<'_>,
    source: &str,
) -> Result<Vec<Value>, String> {
    for context in before.keys().chain(after.keys()) {
        if !before.contains_key(context) || !after.contains_key(context) {
            return Err(format!(
                "source {source}: context {context} role <context> changed"
            ));
        }
    }
    let mut entries = Vec::new();
    for (context, old) in before {
        let old = serde_json::to_value(old).map_err(|e| e.to_string())?;
        let mut new = serde_json::to_value(&after[context]).map_err(|e| e.to_string())?;
        for step in steps.iter() {
            for Operation::Add { map, role } in &step.operations {
                let path = format!("/design/{map}/{role}");
                if old.pointer(&path).is_some() {
                    return Err(format!(
                        "source {source}: context {context} role design.{map}.{role}: Add over existing role"
                    ));
                }
                let value = new["design"][*map]
                    .as_object_mut()
                    .and_then(|map| map.remove(*role));
                entries.push(json!({"from":step.from,"to":step.from+1,"context":context,
                    "path":format!("design.{map}.{role}"),"operation":"Add",
                    "status":if value.is_some() {"added"} else {"inert"},"before":null,"after":value}));
            }
        }
        if let Some(path) = difference(&old, &new, "") {
            return Err(format!(
                "source {source}: context {context} role {path}: declared transitions do not explain difference"
            ));
        }
    }
    Ok(entries)
}
fn difference(before: &Value, after: &Value, path: &str) -> Option<String> {
    if serde_json::to_vec(before).ok() == serde_json::to_vec(after).ok() {
        return None;
    }
    if let (Some(a), Some(b)) = (before.as_object(), after.as_object()) {
        for key in a.keys().chain(b.keys()) {
            let next = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            match (a.get(key), b.get(key)) {
                (Some(a), Some(b)) => {
                    if let Some(path) = difference(a, b, &next) {
                        return Some(path);
                    }
                }
                _ => return Some(next),
            }
        }
    }
    if let (Some(a), Some(b)) = (before.as_array(), after.as_array()) {
        if a.len() != b.len() {
            return Some(path.into());
        }
        for (index, (a, b)) in a.iter().zip(b).enumerate() {
            if let Some(path) = difference(a, b, &format!("{path}[{index}]")) {
                return Some(path);
            }
        }
    }
    Some(path.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use design::transitions::{Transition, chain};
    #[test]
    fn total_add_comparison_names_offenders_and_records_inert() {
        let mut old = crate::resolve::values::resolve_interpreted(
            &Default::default(),
            crate::EMBEDDED_DEFAULT_SOURCE,
        )
        .unwrap();
        for value in old.values_mut() {
            value.design.non_text.remove("window_border");
        }
        let step = Transition {
            from: 1,
            operations: vec![Operation::Add {
                map: "non_text",
                role: "window_border",
            }],
        };
        let table = [step];
        let steps = chain(1, 2, &table).unwrap();
        let empty = chain(1, 1, &[]).unwrap();
        let mut new = old.clone();
        for value in new.values_mut() {
            value
                .design
                .non_text
                .insert("window_border".into(), [0.5; 4]);
        }
        assert_eq!(
            compare(&old, &new, &steps, "example").unwrap().len(),
            old.len()
        );
        assert!(
            compare(&old, &new, &empty, "example")
                .unwrap_err()
                .contains("window_border")
        );
        assert!(
            compare(&new, &new, &steps, "example")
                .unwrap_err()
                .contains("Add over existing")
        );
        assert!(
            compare(&old, &old, &steps, "example")
                .unwrap()
                .iter()
                .all(|e| e["status"] == "inert")
        );
        new.get_mut("desktop").unwrap().decorations = "changed".into();
        let error = compare(&old, &new, &steps, "example").unwrap_err();
        assert!(
            error.contains("example") && error.contains("desktop") && error.contains("decorations")
        );
        new.remove("desktop");
        assert!(
            compare(&old, &new, &steps, "example")
                .unwrap_err()
                .contains("<context>")
        );
    }
}
