// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use crate::{
    registry_migration as migration,
    store::{self, Accepted, BACKUP, PRIMARY, Store, Stored, encode},
};
use settings::{registry::Values, *};

fn historical_map(record: &Accepted) -> BTreeMap<String, Effective> {
    let mut map = record.resolve().unwrap().0;
    for value in map.values_mut() {
        value.design.non_text.remove("window_border");
        value.design.pairs.remove("content");
    }
    map
}

fn old() -> Accepted {
    crate::test_design::fixture()
}

#[test]
fn design_transition_real_compiler_adds_only_declared_paths() {
    let record = old();
    let after = compile(&record.values, &record.embedded_source).unwrap();
    let table = design::transitions::declared();
    let steps = design::transitions::chain(1, design::INTERPRETATION_REVISION, &table)
        .expect("transition for design.pairs.content");
    let entries = compare(&record.effective_map, &after, &steps, "format6-revision1").unwrap();
    assert_eq!(entries.len(), record.effective_map.len() * 2);
    println!("REAL_COMPARATOR={entries:?}");
}

#[test]
fn design_transition_revision_two_to_three_adds_only_content() {
    let text = include_str!("../../../libraries/design/tests/fixtures/format6-revision2.conf.mix");
    let Stored::Current(before) = Stored::parse(text).unwrap() else {
        panic!("format 6 revision 2")
    };
    before.check_stored(&before.binding).unwrap();
    assert_eq!(before.interpretation_revision, 2);
    let after = compile(&before.values, &before.embedded_source).unwrap();
    let table = declared();
    let steps =
        design::transitions::chain(2, 3, &table).expect("transition for design.pairs.content");
    let entries = compare(&before.effective_map, &after, &steps, "format6-revision2").unwrap();
    assert_eq!(entries.len(), before.effective_map.len());
    assert!(
        entries
            .iter()
            .all(|entry| entry["path"] == "design.pairs.content" && entry["status"] == "added")
    );
    let mut stripped = after.clone();
    for value in stripped.values_mut() {
        assert!(value.design.pairs.remove("content").is_some());
    }
    assert_eq!(
        serde_json::to_vec(&stripped).unwrap(),
        serde_json::to_vec(&before.effective_map).unwrap()
    );
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join(PRIMARY), text).unwrap();
    let (writer, migrated) = Store::open(root.path(), &before.binding).unwrap();
    assert!(writer.migrated);
    assert_eq!(migrated.interpretation_revision, 3);
    assert_eq!(migrated.effective_map, after);
    assert_eq!(
        std::fs::read(
            root.path()
                .join("desktop.format6.registry3.design2-3.conf.mix")
        )
        .unwrap(),
        text.as_bytes()
    );
    println!("REVISION_TWO_TO_THREE_COMPARATOR={entries:?}");
}

#[test]
fn client_interpretation_refetch_cache_mirror_and_fallback_match_migrated_authority() {
    use settings::{cache, consumer::Consumer, fallback::PresentationKind};
    let mut record = old();
    record.registry_version = 2;
    record.values.remove("window.decorations");
    record.effective_map = historical_map(&record);
    record.effective_digest = digest(&record.effective_map).unwrap();
    record.seal().unwrap();
    let stale = crate::mirror::Cache::of(&record, "example").unwrap();
    let (root, _) = install(&record);
    let (writer, accepted) = Store::open(root.path(), &record.binding).unwrap();
    assert_ne!(accepted.effective_map, record.effective_map);
    assert_ne!(
        accepted.effective_map,
        settings::resolve::values::resolve(&Values::new(), EMBEDDED_DEFAULT_SOURCE).unwrap()
    );
    let authority = crate::authority::Authority::new(writer, accepted.clone()).unwrap();
    let current =
        settings::compact::decode(serde_json::to_value(authority.snapshot_v3().unwrap()).unwrap())
            .unwrap();
    assert_eq!(
        current.interpretation_revision,
        design::INTERPRETATION_REVISION
    );
    let mut client = Consumer::for_shell(record.binding.clone()).unwrap();
    let subscribe = client.connected(1).unwrap();
    let read = client.complete(&subscribe, Ok(None)).unwrap();
    client.complete(&read, Ok(Some(current.clone())));
    assert!(client.acknowledge(&client.pending().unwrap().clone()));
    let cache_root = tempfile::tempdir().unwrap();
    let mut cache_writer = cache::Writer::open(cache_root.path(), &client).unwrap();
    cache_writer.write(&client.cache_save().unwrap()).unwrap();
    let candidate = cache::load(cache_root.path(), &client).unwrap();
    assert_eq!(candidate.snapshot().effective, accepted.effective_map);

    let mut future = current.clone();
    future.interpretation_revision = design::INTERPRETATION_REVISION + 1;
    assert!(client.observe(1, future).is_none());
    assert_eq!(client.applied(), Some(&current));
    assert!(client.retry_deadline().is_none());
    assert_eq!(
        cache::load(cache_root.path(), &client).unwrap().snapshot(),
        &current
    );
    let read = client.refresh().unwrap();
    client.complete(&read, Ok(Some(current.clone())));
    assert!(client.is_confirmed());

    let mirror_root = tempfile::tempdir().unwrap();
    std::fs::write(
        mirror_root.path().join(crate::mirror::CACHE),
        encode(&stale).unwrap(),
    )
    .unwrap();
    let (mirror, origin) =
        crate::mirror::open(mirror_root.path(), &record.binding, "example", || {
            crate::mirror::Cache::of(&accepted, "example")
        })
        .unwrap();
    assert!(matches!(origin, crate::mirror::Origin::Rebuilt { .. }));
    let mirrored = crate::authority::Authority::mirror(&mirror).unwrap();
    assert_eq!(mirrored.snapshot.effective, accepted.effective_map);
    let mut offline = Consumer::for_shell(record.binding.clone()).unwrap();
    let request = offline.fallback_request().unwrap();
    let prepared = request
        .prepare(Some(candidate), |snapshot, _, _| {
            assert_eq!(snapshot.effective, accepted.effective_map);
            Ok(())
        })
        .unwrap();
    assert_eq!(prepared.kind(), PresentationKind::Cached);
    assert!(offline.complete_fallback(&request, Ok(prepared)));
    assert!(offline.acknowledge(&offline.pending().unwrap().clone()));
    assert_eq!(offline.applied().unwrap().effective, accepted.effective_map);
    assert!(offline.current().is_none());
    assert!(offline.cache_save().is_none());
}
fn contents(root: &tempfile::TempDir, name: &str) -> String {
    String::from_utf8(bytes(root, name)).unwrap()
}
fn bytes(root: &tempfile::TempDir, name: &str) -> Vec<u8> {
    std::fs::read(root.path().join(name)).unwrap()
}
fn request(record: &Accepted, id: &str) -> ApplyRequest {
    ApplyRequest {
        binding: record.binding.clone(),
        expected_incarnation: record.incarnation.clone(),
        expected_revision: record.revision,
        operation_id: id.into(),
        changes: Values::new(),
        reset: vec![],
        request_digest: None,
    }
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
    current_design(|| {
        let preview = crate::migration::dry_run(root.path(), &record.binding, None).unwrap();
        assert_eq!(preview["status"], "would_migrate");
        assert_eq!(contents(&root, PRIMARY), text);
        let (writer, next) = Store::open(root.path(), &record.binding).unwrap();
        assert!(writer.migrated);
        assert_eq!(next.interpretation_revision, 3);
        assert_eq!(next.revision.0, record.revision.0 + 1);
        assert_eq!(next.design_revision.0, record.design_revision.0 + 1);
        assert_eq!(next.values, record.values);
        assert_eq!(next.embedded_source, record.embedded_source);
        assert_eq!(next.effective_map, next.effective().unwrap());
        let kept = "desktop.format6.registry3.design1-3.conf.mix";
        assert_eq!(bytes(&root, kept), text.as_bytes());
        let report_bytes = contents(&root, "desktop.format6.registry3.design1-3.migration.mx");
        let report: Value = strict::from_str(&report_bytes).unwrap();
        assert_eq!(
            next.receipts.last().unwrap().request_digest,
            source_digest(&report_bytes)
        );
        assert_eq!(
            report["design_entries"].as_array().unwrap().len(),
            record.effective_map.len() * 2
        );
        let mut stripped = next.effective_map.clone();
        for value in stripped.values_mut() {
            assert!(value.design.non_text.remove("window_border").is_some());
            assert!(value.design.pairs.remove("content").is_some());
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
    current_design(|| {
        let after = compile(&record.values, &record.embedded_source).unwrap();
        let table = declared();
        let steps = design::transitions::chain(1, 3, &table).unwrap();
        let source = "custom:example.theme";
        let assert_refused = |before: &BTreeMap<String, Effective>,
                              after: &BTreeMap<String, Effective>,
                              steps: &design::transitions::ValidatedChain<'_>,
                              role: &str| {
            let error = compare(before, after, steps, source)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains(source) && error.contains("context") && error.contains(role),
                "{error}"
            );
        };
        assert_refused(
            &record.effective_map,
            &after,
            &design::transitions::chain(1, 1, &[]).unwrap(),
            "window_border",
        ); // remove declaration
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
        current_design(|| {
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
            assert_eq!(contents(&root, PRIMARY), text);
            assert!(
                !root
                    .path()
                    .join("desktop.format6.registry3.design1-3.conf.mix")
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
    record.effective_map = historical_map(&record);
    record.effective_digest = digest(&record.effective_map).unwrap();
    record.seal().unwrap();
    let mut backup_record = record.clone();
    backup_record.registry_version = 3;
    backup_record.effective_map = historical_map(&backup_record);
    backup_record.effective_digest = digest(&backup_record.effective_map).unwrap();
    backup_record.seal().unwrap();
    let backup_text = String::from_utf8(encode(&backup_record).unwrap()).unwrap();
    let (root, _) = install(&record);
    current_design(|| {
        let (_, next) = Store::open(root.path(), &record.binding).unwrap();
        assert_eq!(
            (next.registry_version, next.interpretation_revision),
            (3, 3)
        );
        assert_eq!(
            next.values["appearance.source"],
            record.values["appearance.source"]
        );
        assert_eq!(next.effective_map["desktop"].decorations, "csd");
        assert_eq!(record.effective_map["desktop"].decorations, "auto");
        std::fs::write(root.path().join(BACKUP), &backup_text).unwrap();
        std::fs::write(root.path().join(PRIMARY), "{ broken").unwrap();
        let (store, recovered) = Store::open(root.path(), &record.binding).unwrap();
        assert!(store.restored);
        assert_eq!(recovered.effective_map, next.effective_map);
        let Stored::Current(backup) = Stored::parse(&contents(&root, BACKUP)).unwrap() else {
            panic!("backup")
        };
        assert_eq!(
            backup.interpretation_revision, 3,
            "backup design step must persist before recovery"
        );
        assert_eq!(backup.effective_map, recovered.effective_map);
        assert!(
            backup
                .receipts
                .last()
                .unwrap()
                .operation_id
                .starts_with("design-1-3-")
        );
        assert_eq!(
            bytes(
                &root,
                "desktop.previous.format6.registry3.design1-3.conf.mix"
            ),
            backup_text.as_bytes()
        );
    });
}
#[test]
fn design_transition_crash_cuts_resume_idempotently() {
    let record = old();
    for cut in 1..=4 {
        let (root, text) = install(&record);
        current_design(|| {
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
                assert_eq!(contents(&root, PRIMARY), text);
            }
            let (_, accepted) = Store::open(root.path(), &record.binding).unwrap();
            assert_eq!(accepted.interpretation_revision, 3);
            assert_eq!(accepted.receipts.len(), record.receipts.len() + 1);
            assert_eq!(
                bytes(&root, "desktop.format6.registry3.design1-3.conf.mix"),
                text.as_bytes()
            );
        });
    }
}
#[test]
fn design_transition_combined_backup_crash_cuts_and_write_once_evidence() {
    let mut record = old();
    record.registry_version = 2;
    record.values.remove("window.decorations");
    record.effective_map = historical_map(&record);
    record.effective_digest = digest(&record.effective_map).unwrap();
    record.revision.0 += 2;
    record.seal().unwrap();
    let mut backup = record.clone();
    backup.revision.0 -= 1;
    backup.seal().unwrap();
    let backup_text = String::from_utf8(encode(&backup).unwrap()).unwrap();
    // Four primary evidence writes, four backup evidence writes, both sides
    // of backup and primary rename. Each prefix is independently restartable.
    for cut in 1..=12 {
        let (root, text) = install(&record);
        std::fs::write(root.path().join(BACKUP), &backup_text).unwrap();
        current_design(|| {
            let writer = Store::lock(root.path(), false).unwrap();
            assert!(
                migration::on_open_with(&writer, record.clone(), &text, |stage| {
                    anyhow::ensure!(stage != cut, "combined crash {cut}");
                    Ok(())
                })
                .is_err(),
                "cut {cut}"
            );
            drop(writer);
            let (writer, accepted) = Store::open(root.path(), &record.binding).unwrap();
            assert_eq!(accepted.interpretation_revision, 3);
            let Stored::Current(previous) = Stored::parse(&contents(&root, BACKUP)).unwrap() else {
                panic!("backup")
            };
            assert_eq!(previous.interpretation_revision, 3);
            assert!(
                previous
                    .receipts
                    .last()
                    .unwrap()
                    .operation_id
                    .starts_with("design-1-3-")
            );
            let mut evidence = Vec::new();
            for (prefix, original) in [("desktop", &text), ("desktop.previous", &backup_text)] {
                for interval in ["registry2", "registry2.design1-3"] {
                    let name = format!("{prefix}.format6.{interval}.conf.mix");
                    assert_eq!(contents(&root, &name), *original);
                    evidence.push((name.clone(), bytes(&root, &name)));
                    let report = name.replace(".conf.mix", ".migration.mx");
                    evidence.push((report.clone(), bytes(&root, &report)));
                }
            }
            drop(writer);
            // A different, valid older input must use digest-named copies.
            let mut later = record.clone();
            later.revision.0 += 10;
            later.seal().unwrap();
            std::fs::write(root.path().join(PRIMARY), encode(&later).unwrap()).unwrap();
            std::fs::write(root.path().join(BACKUP), encode(&later).unwrap()).unwrap();
            drop(Store::open(root.path(), &record.binding).unwrap());
            for (name, original) in evidence {
                assert_eq!(bytes(&root, &name), original);
            }
            std::fs::write(root.path().join(PRIMARY), "{ corrupt").unwrap();
            let (_, recovered) = Store::open(root.path(), &record.binding).unwrap();
            assert_eq!(recovered.effective_map, accepted.effective_map);
        });
    }
}
#[test]
fn design_transition_reserved_namespace_retention_and_legacy_collision() {
    let mut record = old();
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
    let history = record.receipts.len();
    current_design(|| {
        let text = String::from_utf8(encode(&record).unwrap()).unwrap();
        let (mut next, _) = migration::plan(record.clone(), &text).unwrap();
        assert_eq!(&next.receipts[..history], &record.receipts);
        store::trim_receipts(&mut next.receipts);
        assert_eq!(next.receipts.len(), history + 1);
        let root = tempfile::tempdir().unwrap();
        let writer = Store::lock(root.path(), false).unwrap();
        let mut authority = crate::authority::Authority::new(writer, next.clone()).unwrap();
        for id in ["design-1-3-9", "registry-2-3-9", "format-4-6"] {
            let request = request(&next, id);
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
        authority.apply(request(&next, "user-next")).unwrap();
        assert!(authority.accepted.receipts.contains(&internal));
        assert_eq!(authority.accepted.receipts.len(), history + 1);
        assert!(
            authority
                .accepted
                .receipts
                .iter()
                .any(|r| r.operation_id == "migrate-v2")
        );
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
    if design::INTERPRETATION_REVISION > 1 {
        let text = String::from_utf8(encode(&legacy).unwrap()).unwrap();
        assert!(
            Stored::parse(&text)
                .err()
                .unwrap()
                .to_string()
                .contains(store::BRIDGE_RELEASE)
        );
        return;
    }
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
    let accounts: Vec<_> = (0..8).map(|a| serde_json::json!({"id":format!("acct-{a}"),"name":"Example","url":"https://mail.example.org","email":"me@example.org","identities":(0..16).map(|i| serde_json::json!({"id":format!("identity-{i}"),"name":"Example","address":format!("sender-{i}@example.org"),"signature":"x".repeat(4096)})).collect::<Vec<_>>()})).collect();
    record
        .values
        .insert("email.accounts".into(), accounts.into());
    record.effective_map = historical_map(&record);
    record.effective_digest = digest(&record.effective_map).unwrap();
    record.seal().unwrap();
    record.check_stored(&record.binding).unwrap();
    let (root, text) = install(&record);
    current_design(|| {
        let error = Store::open(root.path(), &record.binding)
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("inline budget"), "{error}");
        assert_eq!(contents(&root, PRIMARY), text);
        assert!(
            !root
                .path()
                .join("desktop.format6.registry3.design1-3.conf.mix")
                .exists()
        );
    });
}
#[test]
fn design_transition_rebind_preflights_both_records_and_migrates_old_design() {
    let mut record = old();
    record.registry_version = 2;
    record.values.remove("window.decorations");
    record.effective_map = historical_map(&record);
    record.effective_digest = digest(&record.effective_map).unwrap();
    record.seal().unwrap();
    let (root, text) = install(&record);
    std::fs::write(root.path().join(BACKUP), &text).unwrap();
    let mut target = record.binding.clone();
    target.instance = "renamed".into();
    current_design(|| {
        let (identity, changed) =
            Store::rebind(root.path(), &record.binding, target.clone()).unwrap();
        assert!(changed);
        for prefix in ["desktop", "desktop.previous"] {
            for interval in ["registry2", "registry2.design1-3"] {
                let stem = format!("{prefix}.format6.{interval}");
                assert_eq!(bytes(&root, &format!("{stem}.conf.mix")), text.as_bytes());
                assert!(root.path().join(format!("{stem}.migration.mx")).exists());
            }
        }
        assert_eq!(identity.revision.0, record.revision.0 + 1);
        let (_, next) = Store::open(root.path(), &target).unwrap();
        assert_eq!(next.interpretation_revision, 3);
        let backup = Stored::parse(&contents(&root, BACKUP))
            .unwrap()
            .servable("backup")
            .unwrap();
        assert_eq!(backup.effective_map, next.effective_map);
    });
}

#[test]
fn design_transition_report_only_retry_keeps_both_reports() {
    let record = old();
    let (root, text) = install(&record);
    current_design(|| {
        let store = Store::lock(root.path(), false).unwrap();
        let stem = "desktop.format6.registry3.design1-3";
        let report_name = format!("{stem}.migration.mx");
        let earlier = b"{ schema: 1, interrupted: true }";
        std::fs::write(root.path().join(&report_name), earlier).unwrap();
        let (next, report) = migration::plan(record.clone(), &text).unwrap();
        let expected = encode(&report).unwrap();
        migration::on_open_with(&store, record.clone(), &text, |_| Ok(())).unwrap();
        let alternate = format!(
            "{stem}.report-{}.migration.mx",
            source_digest(std::str::from_utf8(&expected).unwrap())
        );
        assert_eq!(bytes(&root, &report_name), earlier);
        assert_eq!(bytes(&root, &alternate), expected);
        assert_eq!(
            next.receipts.last().unwrap().request_digest,
            source_digest(std::str::from_utf8(&expected).unwrap())
        );
        drop(store);
        // Retry with the original input, as after a crash before primary rename.
        std::fs::write(root.path().join(PRIMARY), &text).unwrap();
        drop(Store::open(root.path(), &record.binding).unwrap());
        assert_eq!(bytes(&root, &report_name), earlier);
        assert_eq!(bytes(&root, &alternate), expected);
    });
}

#[test]
fn design_transition_migration_receipts_are_bounded_without_losing_user_history() {
    let record = old();
    let user = Receipt {
        operation_id: "user-history".into(),
        request_digest: "a".repeat(64),
        incarnation: record.incarnation.clone(),
        revision: record.revision,
        outcome: Outcome::Changed,
    };
    let mut receipts = vec![user.clone()];
    for prefix in ["design-", "registry-", "format-"] {
        let mut historical_user = user.clone();
        historical_user.operation_id = format!("{prefix}historical-user");
        assert!(store::internal_operation(&historical_user.operation_id));
        receipts.push(historical_user);
    }
    for id in ["migrate-v2", "downgrade-4"] {
        let mut legacy = user.clone();
        legacy.operation_id = id.into();
        receipts.push(legacy);
    }
    for cycle in 0..store::MAX_MIGRATION_RECEIPTS * 4 {
        for direction in ["format-4-6", "format-6-4"] {
            let mut internal = user.clone();
            internal.operation_id = format!("{direction}-{cycle}");
            receipts.push(internal.clone());
            store::trim_receipts(&mut receipts);
            assert!(
                receipts
                    .iter()
                    .filter(|r| store::internal_operation(&r.operation_id))
                    .count()
                    <= store::MAX_MIGRATION_RECEIPTS,
                "migration receipt bound violated"
            );
            assert!(receipts.contains(&internal));
            assert!(receipts.contains(&user));
        }
    }
    assert_eq!(receipts.len(), store::MAX_MIGRATION_RECEIPTS + 3);
    let mut legacy: crate::format4::Record = strict::from_str(include_str!(
        "../../../libraries/design/tests/fixtures/sealed-profile.conf.mix"
    ))
    .unwrap();
    for receipt in &mut receipts {
        receipt.incarnation = legacy.incarnation.clone();
        receipt.revision = legacy.revision;
    }
    legacy.receipts = receipts.clone();
    legacy.seal().unwrap();
    let imported = if design::INTERPRETATION_REVISION > 1 {
        let text = String::from_utf8(encode(&legacy).unwrap()).unwrap();
        assert!(
            Stored::parse(&text)
                .err()
                .unwrap()
                .to_string()
                .contains(store::BRIDGE_RELEASE)
        );
        let mut accepted = record.clone();
        accepted.receipts = receipts.clone();
        accepted
    } else {
        crate::migration::plan(legacy, "receipt bound fixture")
            .unwrap()
            .accepted
    };
    assert_eq!(imported.receipts.len(), store::MAX_MIGRATION_RECEIPTS + 3);
    for receipt in receipts
        .iter()
        .filter(|r| !store::internal_operation(&r.operation_id))
    {
        assert!(imported.receipts.contains(receipt));
    }
    let mut old_design = record;
    old_design.receipts = imported.receipts;
    for receipt in &mut old_design.receipts {
        receipt.incarnation = old_design.incarnation.clone();
        receipt.revision = old_design.revision;
    }
    old_design.seal().unwrap();
    current_design(|| {
        let text = String::from_utf8(encode(&old_design).unwrap()).unwrap();
        let next = migration::plan(old_design.clone(), &text).unwrap().0;
        assert_eq!(next.receipts.len(), store::MAX_MIGRATION_RECEIPTS + 3);
        assert!(
            next.receipts
                .last()
                .unwrap()
                .operation_id
                .starts_with("design-1-3-")
        );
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
    current_design(|| {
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
            assert!(
                Store::seed(root.path(), format5.binding.clone(), true)
                    .err()
                    .unwrap()
                    .to_string()
                    .contains(store::BRIDGE_RELEASE)
            );
            assert!(!root.path().join(store::LOCK).exists());
            assert_eq!(contents(&root, PRIMARY), text);
            assert_eq!(contents(&root, BACKUP), text);
        }
    });
}
