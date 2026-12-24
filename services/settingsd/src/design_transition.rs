// SPDX-License-Identifier: MIT OR Apache-2.0
//! Total structural comparison, after the stored content and map seals verify.
#[cfg(test)]
use design::transitions::Operation;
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
    #[cfg(test)]
    if crate::test_design::active() {
        return 2;
    }
    design::INTERPRETATION_REVISION
}
pub(crate) fn declared() -> Vec<Transition> {
    #[cfg(test)]
    if crate::test_design::active() {
        return vec![Transition {
            from: 1,
            operations: vec![Operation::Add {
                map: "non_text",
                role: "window_border",
            }],
        }];
    }
    design::transitions::declared()
}
#[cfg(test)]
pub(crate) fn revision_two<T>(body: impl FnOnce() -> T) -> T {
    crate::test_design::revision_two(body)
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
    #[cfg(test)]
    let effective = crate::test_design::project(effective);
    Ok(effective)
}

/// Removed inputs remain readable only while authenticating an older registry.
pub(crate) fn compile_historical(
    values: &settings::registry::Values,
    source: &str,
) -> anyhow::Result<BTreeMap<String, Effective>> {
    let effective = settings::resolve::values::resolve_historical(values, source)
        .map_err(|e| anyhow::anyhow!("historical compilation refused: {e:?}"))?;
    #[cfg(test)]
    let effective = crate::test_design::project(effective);
    Ok(effective)
}
