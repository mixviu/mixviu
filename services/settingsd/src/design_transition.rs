// SPDX-License-Identifier: MIT OR Apache-2.0
//! Total structural comparison, after the stored content and map seals verify.
use design::transitions::Transition;
use serde_json::Value;
use settings::Effective;
use std::collections::BTreeMap;

#[cfg(test)]
#[path = "design_transition_tests.rs"]
mod tests;

pub(crate) fn compare(
    before: &BTreeMap<String, Effective>,
    after: &BTreeMap<String, Effective>,
    steps: &design::transitions::ValidatedChain<'_>,
    source: &str,
) -> anyhow::Result<Vec<Value>> {
    settings::design_transition::compare(before, after, steps, source).map_err(anyhow::Error::msg)
}
pub(crate) fn revision() -> u32 {
    design::INTERPRETATION_REVISION
}
pub(crate) fn declared() -> Vec<Transition> {
    design::transitions::declared()
}
#[cfg(test)]
pub(crate) fn current_design<T>(body: impl FnOnce() -> T) -> T {
    body()
}
pub(crate) fn compile(
    values: &settings::registry::Values,
    source: &str,
) -> anyhow::Result<BTreeMap<String, Effective>> {
    let identity = values
        .get("appearance.source")
        .and_then(Value::as_str)
        .unwrap_or(source);
    let effective =
        settings::resolve::values::resolve_interpreted(values, source).map_err(|e| {
            anyhow::anyhow!(
                "source {}: compilation refused: {e:?}",
                settings::source_digest(identity)
            )
        })?;
    Ok(effective)
}
