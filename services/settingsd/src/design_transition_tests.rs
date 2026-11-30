// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use crate::{
    registry_migration as migration,
    store::{self, Accepted, BACKUP, PRIMARY, Store, Stored, encode},
};
use settings::{registry::Values, *};

fn old() -> Accepted {
    crate::test_design::fixture()
}
fn install(record: &Accepted) -> (tempfile::TempDir, String) {
    let root = tempfile::tempdir().unwrap();
    let text = String::from_utf8(encode(record).unwrap()).unwrap();
    std::fs::write(root.path().join(PRIMARY), &text).unwrap();
    (root, text)
}
#[test]
fn design_transition_open_keeps_exact_bytes_reports_every_context_and_rebuilds_mirror() {
    let record = old();
    let (root, text) = install(&record);
    let stale = crate::mirror::Cache::of(&record, "example").unwrap();
    revision_two(|| {
        let preview = crate::migration::dry_run(root.path(), &record.binding, None).unwrap();
        assert_eq!(preview["status"], "would_migrate");
        assert_eq!(
            std::fs::read_to_string(root.path().join(PRIMARY)).unwrap(),
            text
        );
        let (writer, next) = Store::open(root.path(), &record.binding).unwrap();
        assert!(writer.migrated);
        assert_eq!(next.interpretation_revision, 2);
        assert_eq!(next.revision.0, record.revision.0 + 1);
        assert_eq!(next.design_revision.0, record.design_revision.0 + 1);
        assert_eq!(next.values, record.values);
        assert_eq!(next.embedded_source, record.embedded_source);
        assert_eq!(next.effective_map, next.effective().unwrap());
        let kept = "desktop.format6.registry3.design1-2.conf.mix";
        assert_eq!(
            std::fs::read(root.path().join(kept)).unwrap(),
            text.as_bytes()
        );
        let report_bytes = std::fs::read_to_string(
            root.path()
                .join("desktop.format6.registry3.design1-2.migration.mx"),
        )
        .unwrap();
        let report: Value = strict::from_str(&report_bytes).unwrap();
        assert_eq!(
            next.receipts.last().unwrap().request_digest,
            source_digest(&report_bytes)
        );
        assert_eq!(
            report["design_entries"].as_array().unwrap().len(),
            record.effective_map.len()
        );
        let mut stripped = next.effective_map.clone();
        for value in stripped.values_mut() {
            assert!(value.design.non_text.remove("window_border").is_some());
        }
        assert_eq!(
            serde_json::to_vec(&stripped).unwrap(),
            serde_json::to_vec(&record.effective_map).unwrap()
        );
        let mirror_root = tempfile::tempdir().unwrap();
        // Old mirror is discarded and fetched, never transformed in place.
        std::fs::write(
            mirror_root.path().join(crate::mirror::CACHE),
            encode(&stale).unwrap(),
        )
        .unwrap();
        let fresh = crate::mirror::Cache::of(&next, "example").unwrap();
        let (cache, _) =
            crate::mirror::open(mirror_root.path(), &record.binding, "example", || {
                Ok(fresh.clone())
            })
            .unwrap();
        assert_eq!(cache.effective_map, next.effective_map);
        assert_ne!(cache.effective_map, record.effective_map);
        assert_eq!(
            crate::authority::Authority::mirror(&cache)
                .unwrap()
                .accepted
                .effective_map,
            next.effective_map
        );
        println!("DESIGN_RECEIPT={report_bytes}");
    });
}
#[test]
fn design_transition_total_diff_and_negative_controls() {
    let record = old();
    revision_two(|| {
        let after = compile(&record.values, &record.embedded_source).unwrap();
        let table = declared();
        let steps = design::transitions::chain(1, 2, &table).unwrap();
        let source = "custom:example.theme";
        let assert_refused = |before: &BTreeMap<String, Effective>,
                              after: &BTreeMap<String, Effective>,
                              steps: &[&Transition],
                              role: &str| {
            let error = compare(before, after, steps, source)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains(source) && error.contains("context") && error.contains(role),
                "{error}"
            );
        };
        assert_refused(&record.effective_map, &after, &[], "window_border"); // remove declaration
        assert_refused(&after, &after, &steps, "Add over existing");
        let mut changed = after.clone();
        let context = changed.keys().next().unwrap().clone();
        changed
            .get_mut(&context)
            .unwrap()
            .design
            .non_text
            .insert("ring".into(), [0.0; 4]);
        assert_refused(&record.effective_map, &changed, &steps, "ring");
        changed = after.clone();
        changed.get_mut(&context).unwrap().decorations = "unexpected".into();
        assert_refused(&record.effective_map, &changed, &steps, "decorations");
        changed = after.clone();
        changed.remove(&context);
        assert_refused(&record.effective_map, &changed, &steps, &context);
        changed = after.clone();
        changed.insert("unexpected-context".into(), after[&context].clone());
        assert_refused(
            &record.effective_map,
            &changed,
            &steps,
            "unexpected-context",
        );
        let inert = compare(&record.effective_map, &record.effective_map, &steps, source).unwrap();
        assert!(inert.iter().all(|entry| entry["status"] == "inert")); // drop derivation
        println!("NEGATIVE_CONTROLS_RC=0");
    });
}
#[test]
fn design_transition_tampering_precedes_migration_and_keeps_primary() {
    let mut record = old();
    record
        .effective_map
        .values_mut()
        .next()
        .unwrap()
        .decorations = "tampered".into();
    for reseal in [false, true] {
        if reseal {
            record.seal().unwrap();
        }
        let (root, text) = install(&record);
        revision_two(|| {
            let error = Store::open(root.path(), &record.binding)
                .err()
                .unwrap()
                .to_string();
            assert!(
                error.contains(if reseal {
                    "effective map digest"
                } else {
                    "content digest"
                }),
                "{error}"
            );
            assert_eq!(
                std::fs::read_to_string(root.path().join(PRIMARY)).unwrap(),
                text
            );
            assert!(
                !root
                    .path()
                    .join("desktop.format6.registry3.design1-2.conf.mix")
                    .exists()
            );
        });
    }
}
#[test]
fn design_transition_mixed_registry_custom_source_and_backup_recovery() {
    let mut record = old();
    record.registry_version = 2;
    record.values.remove("window.decorations");
    record.values.insert(
        "appearance.source".into(),
        record.embedded_source.clone().into(),
    );
    record.effective_map = record.resolve().unwrap().0;
    record.effective_digest = digest(&record.effective_map).unwrap();
    record.seal().unwrap();
    let (root, text) = install(&record);
    revision_two(|| {
        let (_, next) = Store::open(root.path(), &record.binding).unwrap();
        assert_eq!(
            (next.registry_version, next.interpretation_revision),
            (3, 2)
        );
        assert_eq!(
            next.values["appearance.source"],
            record.values["appearance.source"]
        );
        assert_eq!(next.effective_map["desktop"].decorations, "csd");
        assert_eq!(record.effective_map["desktop"].decorations, "auto");
        std::fs::write(root.path().join(BACKUP), &text).unwrap();
        std::fs::write(root.path().join(PRIMARY), "{ broken").unwrap();
        let (store, recovered) = Store::open(root.path(), &record.binding).unwrap();
        assert!(store.restored);
        assert_eq!(recovered.effective_map, next.effective_map);
    });
}
#[test]
fn design_transition_crash_cuts_resume_idempotently() {
    let record = old();
    for cut in 1..=4 {
        let (root, text) = install(&record);
        revision_two(|| {
            let store = Store::lock(root.path(), false).unwrap();
            assert!(
                migration::on_open_with(&store, record.clone(), &text, |stage| {
                    anyhow::ensure!(stage != cut, "crash cut {cut}");
                    Ok(())
                })
                .is_err()
            );
            drop(store);
            if cut < 4 {
                assert_eq!(
                    std::fs::read_to_string(root.path().join(PRIMARY)).unwrap(),
                    text
                );
            }
            let (_, accepted) = Store::open(root.path(), &record.binding).unwrap();
            assert_eq!(accepted.interpretation_revision, 2);
            assert_eq!(accepted.receipts.len(), record.receipts.len() + 1);
            assert_eq!(
                std::fs::read_to_string(
                    root.path()
                        .join("desktop.format6.registry3.design1-2.conf.mix")
                )
                .unwrap(),
                text
            );
        });
    }
}
#[test]
fn design_transition_reserved_namespace_retention_and_legacy_collision() {
    let mut record = old();
    record.receipts.clear();
    for n in 0..MAX_RECEIPTS {
        record.receipts.push(Receipt {
            operation_id: format!("user-{n}"),
            request_digest: "a".repeat(64),
            incarnation: record.incarnation.clone(),
            revision: record.revision,
            outcome: Outcome::Changed,
        });
    }
    record.seal().unwrap();
    revision_two(|| {
        let text = String::from_utf8(encode(&record).unwrap()).unwrap();
        let (mut next, _) = migration::plan(record.clone(), &text).unwrap();
        assert_eq!(&next.receipts[..MAX_RECEIPTS], &record.receipts);
        store::trim_receipts(&mut next.receipts);
        assert_eq!(next.receipts.len(), MAX_RECEIPTS + 1);
        let root = tempfile::tempdir().unwrap();
        let writer = Store::lock(root.path(), false).unwrap();
        let mut authority = crate::authority::Authority::new(writer, next.clone()).unwrap();
        for id in ["design-1-2-9", "registry-2-3-9", "format-4-6"] {
            let request = ApplyRequest {
                binding: next.binding.clone(),
                expected_incarnation: next.incarnation.clone(),
                expected_revision: next.revision,
                operation_id: id.into(),
                changes: Values::new(),
                reset: vec![],
                request_digest: None,
            };
            assert_eq!(
                authority.validate(&request).unwrap_err()["path"],
                "operation_id"
            );
            assert_eq!(
                authority.apply(request).unwrap_err()["path"],
                "operation_id"
            );
        }
        let internal = next.receipts.last().unwrap().clone();
        authority
            .apply(ApplyRequest {
                binding: next.binding.clone(),
                expected_incarnation: next.incarnation.clone(),
                expected_revision: next.revision,
                operation_id: "user-next".into(),
                changes: Values::new(),
                reset: vec![],
                request_digest: None,
            })
            .unwrap();
        assert!(authority.accepted.receipts.contains(&internal));
        assert_eq!(authority.accepted.receipts.len(), MAX_RECEIPTS + 1);
    });
    let mut legacy: crate::format4::Record = strict::from_str(include_str!(
        "../../../libraries/design/tests/fixtures/sealed-profile.conf.mix"
    ))
    .unwrap();
    legacy.receipts.push(Receipt {
        operation_id: "migrate-v2".into(),
        request_digest: "a".repeat(64),
        incarnation: legacy.incarnation.clone(),
        revision: legacy.revision,
        outcome: Outcome::Changed,
    });
    legacy.seal().unwrap();
    let planned = crate::migration::plan(legacy.clone(), "legacy history").unwrap();
    assert!(
        planned
            .accepted
            .receipts
            .iter()
            .any(|r| r.operation_id == "migrate-v2")
    );
}
#[test]
fn design_transition_size_preflight_preserves_primary_and_writes_no_evidence() {
    let mut record = old();
    let before = strict::to_string_pretty(&record).unwrap().len();
    let receipt = |n| Receipt {
        operation_id: format!("registry-test-{n:05}"),
        request_digest: "a".repeat(64),
        incarnation: record.incarnation.clone(),
        revision: record.revision,
        outcome: Outcome::Changed,
    };
    record.receipts.push(receipt(0));
    let per_receipt = strict::to_string_pretty(&record).unwrap().len() - before;
    let total = (2 * 1024 * 1024 - before) / per_receipt;
    for n in 1..total {
        record.receipts.push(receipt(n));
    }
    record.seal().unwrap();
    record.check(&record.binding).unwrap();
    let (root, text) = install(&record);
    revision_two(|| {
        let error = Store::open(root.path(), &record.binding)
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("limit"), "{error}");
        assert_eq!(
            std::fs::read_to_string(root.path().join(PRIMARY)).unwrap(),
            text
        );
        assert!(
            !root
                .path()
                .join("desktop.format6.registry3.design1-2.conf.mix")
                .exists()
        );
    });
}
#[test]
fn design_transition_rebind_preflights_both_records_and_migrates_old_design() {
    let record = old();
    let (root, text) = install(&record);
    std::fs::write(root.path().join(BACKUP), &text).unwrap();
    let mut target = record.binding.clone();
    target.instance = "renamed".into();
    revision_two(|| {
        let (identity, changed) =
            Store::rebind(root.path(), &record.binding, target.clone()).unwrap();
        assert!(changed);
        assert_eq!(identity.revision.0, record.revision.0 + 1);
        let (_, next) = Store::open(root.path(), &target).unwrap();
        assert_eq!(next.interpretation_revision, 2);
        let backup = Stored::parse(&std::fs::read_to_string(root.path().join(BACKUP)).unwrap())
            .unwrap()
            .servable("backup")
            .unwrap();
        assert_eq!(backup.effective_map, next.effective_map);
    });
}
#[test]
fn design_transition_legacy_fences_before_lock_restore_or_downgrade() {
    let legacy = include_str!("../../../libraries/design/tests/fixtures/sealed-profile.conf.mix");
    let mut format5 = old();
    format5.format = 5;
    format5.registry_version = 2;
    format5.interpretation_revision = 0;
    format5.effective_map.clear();
    format5.seal().unwrap();
    let five = String::from_utf8(encode(&format5).unwrap()).unwrap();
    revision_two(|| {
        for (format, text) in [
            (4, legacy),
            (5, five.as_str()),
            (
                3,
                include_str!("../tests/fixtures/embedded-v0.1.2/desktop.conf.mix"),
            ),
            (
                1,
                include_str!("../tests/fixtures/before-axes/desktop.conf.mix"),
            ),
        ] {
            let root = tempfile::tempdir().unwrap();
            std::fs::write(root.path().join(PRIMARY), text).unwrap();
            std::fs::write(root.path().join(BACKUP), text).unwrap();
            let error = Store::open(root.path(), &format5.binding)
                .err()
                .unwrap()
                .to_string();
            assert!(
                error.contains(&format!("format {format}"))
                    && error.contains(store::BRIDGE_RELEASE),
                "{error}"
            );
            assert!(Stored::parse(text).is_err());
            assert!(!root.path().join(store::LOCK).exists());
            assert_eq!(
                std::fs::read_to_string(root.path().join(PRIMARY)).unwrap(),
                text
            );
            assert_eq!(
                std::fs::read_to_string(root.path().join(BACKUP)).unwrap(),
                text
            );
        }
    });
}
