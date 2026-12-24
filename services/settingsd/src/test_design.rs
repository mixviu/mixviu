// SPDX-License-Identifier: MIT OR Apache-2.0
//! Thread-local test compiler, never a production interpretation override.
use crate::store::{Accepted, Stored};
use settings::Effective;
use std::collections::BTreeMap;

thread_local! { static ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
pub(crate) fn active() -> bool {
    ACTIVE.with(|v| v.get())
}
pub(crate) fn revision_two<T>(body: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            ACTIVE.with(|v| v.set(self.0));
        }
    }
    let _reset = Reset(ACTIVE.with(|v| v.replace(true)));
    body()
}
pub(crate) fn project(mut effective: BTreeMap<String, Effective>) -> BTreeMap<String, Effective> {
    if active() {
        for value in effective.values_mut() {
            let border = design::test_design::window_border(
                value.design.non_text["ring"],
                value.design.pairs["card"].rendered_surface,
            );
            value.design.non_text.insert("window_border".into(), border);
        }
    }
    effective
}
/// The revision-1 fixture migrated to the current registry, so a store test
/// that expects `ready` keeps passing through future registry bumps.
pub(crate) fn current_fixture() -> Accepted {
    let record = fixture();
    let text = String::from_utf8(crate::store::encode(&record).unwrap()).unwrap();
    crate::registry_migration::plan(record, &text).unwrap().0
}
pub(crate) fn fixture() -> Accepted {
    let stored = Stored::parse(include_str!(
        "../../../libraries/design/tests/fixtures/format6-revision1.conf.mix"
    ))
    .unwrap();
    stored
        .check(&settings::Binding {
            instance: "example".into(),
            profile: "default".into(),
        })
        .unwrap();
    let Stored::Current(record) = stored else {
        panic!("format 6")
    };
    record
}
#[test]
fn revision_one_fixture_seal_survives_current_types_and_test_compiler_adds_only_border() {
    let record = fixture();
    assert_eq!(record.format, 6);
    assert_eq!(record.interpretation_revision, 1);
    assert_eq!(
        settings::digest(&record.effective_map).unwrap(),
        record.effective_digest
    );
    assert_ne!(record.values, settings::registry::Values::new());
    assert_eq!(project(record.effective_map.clone()), record.effective_map);
    let mut after = revision_two(|| project(record.effective_map.clone()));
    for (context, value) in &mut after {
        assert_eq!(
            value.design.non_text.remove("window_border").unwrap(),
            design::test_design::window_border(
                record.effective_map[context].design.non_text["ring"],
                record.effective_map[context].design.pairs["card"].rendered_surface
            )
        );
    }
    assert_eq!(
        serde_json::to_vec(&after).unwrap(),
        serde_json::to_vec(&record.effective_map).unwrap()
    );
    assert!(!active());
}
