// SPDX-License-Identifier: MIT OR Apache-2.0
//! Total structural comparison, after the stored content and map seals verify.
use design::transitions::{Operation, Transition};
use serde_json::{Value, json};
use settings::Effective;
use std::collections::BTreeMap;

#[cfg(test)]
#[path = "design_transition_tests.rs"]
mod tests;

pub(crate) fn compare(before: &BTreeMap<String, Effective>, after: &BTreeMap<String, Effective>,
    steps: &[&Transition], source: &str) -> anyhow::Result<Vec<Value>> {
    for context in before.keys().chain(after.keys()) {
        anyhow::ensure!(before.contains_key(context) && after.contains_key(context),
            "source {source}: context {context} role <context> changed");
    }
    let mut entries = Vec::new();
    for (context, old) in before {
        let old = serde_json::to_value(old)?;
        let mut new = serde_json::to_value(&after[context])?;
        for step in steps {
            for Operation::Add { map, role } in &step.operations {
                let path = format!("/design/{map}/{role}");
                anyhow::ensure!(old.pointer(&path).is_none(),
                    "source {source}: context {context} role design.{map}.{role}: Add over existing role");
                let value = new["design"][*map].as_object_mut().and_then(|map| map.remove(*role));
                entries.push(json!({"from":step.from,"to":step.from+1,"context":context,
                    "path":format!("design.{map}.{role}"),"operation":"Add",
                    "status":if value.is_some() {"added"} else {"inert"},"before":null,"after":value}));
            }
        }
        if let Some(path) = difference(&old, &new, "") {
            anyhow::bail!("source {source}: context {context} role {path}: declared transitions do not explain difference");
        }
    }
    Ok(entries)
}
fn difference(before: &Value, after: &Value, path: &str) -> Option<String> {
    if serde_json::to_vec(before).ok() == serde_json::to_vec(after).ok() { return None; }
    if let (Some(a), Some(b)) = (before.as_object(), after.as_object()) {
        for key in a.keys().chain(b.keys()) {
            let next = if path.is_empty() { key.clone() } else { format!("{path}.{key}") };
            match (a.get(key), b.get(key)) {
                (Some(a), Some(b)) => if let Some(path) = difference(a, b, &next) { return Some(path); },
                _ => return Some(next),
            }
        }
    }
    if let (Some(a), Some(b)) = (before.as_array(), after.as_array()) {
        if a.len() != b.len() { return Some(path.into()); }
        for (index,(a,b)) in a.iter().zip(b).enumerate() {
            if let Some(path) = difference(a,b,&format!("{path}[{index}]")) { return Some(path); }
        }
    }
    Some(path.into())
}
pub(crate) fn revision() -> u32 {
    #[cfg(test)]
    if TEST_REVISION.with(|v| v.get()) { return 2; }
    design::INTERPRETATION_REVISION
}
pub(crate) fn declared() -> Vec<Transition> {
    #[cfg(test)]
    if TEST_REVISION.with(|v| v.get()) {
        return vec![Transition { from: 1, operations: vec![Operation::Add { map: "non_text", role: "window_border" }] }];
    }
    design::transitions::declared()
}
#[cfg(test)]
thread_local! { static TEST_REVISION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
#[cfg(test)]
pub(crate) fn revision_two<T>(body: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset { fn drop(&mut self) { TEST_REVISION.with(|v| v.set(self.0)); } }
    let _reset = Reset(TEST_REVISION.with(|v| v.replace(true)));
    body()
}
pub(crate) fn compile(values: &settings::registry::Values, source: &str) -> anyhow::Result<BTreeMap<String, Effective>> {
    let identity = values.get("appearance.source").and_then(Value::as_str).unwrap_or(source);
    let effective = settings::resolve::values::resolve_interpreted(values, source)
        .map_err(|e| anyhow::anyhow!("source {}: compilation refused: {e:?}", settings::source_digest(identity)))?;
    #[cfg(test)]
    let mut effective = effective;
    #[cfg(test)]
    if TEST_REVISION.with(|v| v.get()) {
        for value in effective.values_mut() {
            let v = design::transitions::test_window_border(value.design.non_text["ring"], value.design.pairs["card"].rendered_surface);
            value.design.non_text.insert("window_border".into(), v);
        }
    }
    Ok(effective)
}
