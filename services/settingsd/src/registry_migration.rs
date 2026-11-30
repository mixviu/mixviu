// SPDX-License-Identifier: MIT OR Apache-2.0
//! Registry data migration; content and old interpretation verified before writes.
use crate::store::{Accepted, FORMAT, PRIMARY, Store, encode};
use serde_json::{Value, json};
use settings::{
    registry::{self, transitions as t},
    *,
};

pub fn plan(record: Accepted, text: &str) -> anyhow::Result<(Accepted, Value)> {
    let planned = plan_with(record, text, registry::REGISTRY_VERSION, &t::declared())?;
    planned.0.check(&planned.0.binding)?;
    Ok(planned)
}
fn plan_with(
    mut record: Accepted,
    text: &str,
    target: u32,
    table: &[t::Transition],
) -> anyhow::Result<(Accepted, Value)> {
    record.check(&record.binding)?;
    let steps = t::chain(record.registry_version, target, table).map_err(anyhow::Error::msg)?;
    let historical = t::historical(&record.values, &steps);
    let old = resolve::values::resolve_interpreted(&historical, &record.embedded_source)
        .map_err(|e| anyhow::anyhow!("old registry interpretation unsupported: {e:?}"))?;
    anyhow::ensure!(
        record.effective_digest == settings::digest(&old)?,
        "accepted interpretation changed; declared transitions do not explain it"
    );
    if record.format == FORMAT && record.registry_version == target {
        record.effective()?;
        return Ok((record, Value::Null));
    }
    let from = record.registry_version;
    let old_seal = record.content_digest.clone();
    let entries = t::apply(&mut record.values, &steps);
    record.format = FORMAT;
    record.registry_version = target;
    record.revision = Revision(
        record
            .revision
            .0
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("revision exhausted"))?,
    );
    let (effective, _) = record.resolve()?;
    if old != effective {
        record.design_revision = Revision(
            record
                .design_revision
                .0
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("design revision exhausted"))?,
        );
    }
    record.effective_digest = settings::digest(&effective)?;
    record.interpretation_revision = design::INTERPRETATION_REVISION;
    record.effective_map = effective.clone();
    let source_digest = settings::source_digest(text);
    let prefix = format!("registry-{from}-{target}-{}", record.revision.0);
    let operation_id = (0..=record.receipts.len())
        .map(|n| {
            if n == 0 {
                prefix.clone()
            } else {
                format!("{prefix}-{n}")
            }
        })
        .find(|id| !record.receipts.iter().any(|r| r.operation_id == *id))
        .expect("more candidate ids than existing receipts");
    record.receipts.push(Receipt {
        operation_id,
        request_digest: source_digest.clone(),
        incarnation: record.incarnation.clone(),
        revision: record.revision,
        outcome: Outcome::Changed,
    });
    if record.receipts.len() > MAX_RECEIPTS {
        record.receipts.remove(0);
    }
    record.seal()?;
    // Pinning the source does not pin its registry inputs. Record a resolution
    // change without rewriting either source, including the embedded source.
    let report = json!({"schema":1,"from_registry":from,"to_registry":target,
        "source_digest":source_digest,"old_content_digest":old_seal,
        "new_content_digest":record.content_digest,"entries":entries,
        "sources":{"embedded_rewritten":false,"appearance_rewritten":false,
            "resolution_changed":old != effective}});
    Ok((record, report))
}
pub(crate) fn on_open(store: &Store, record: Accepted, text: &str) -> anyhow::Result<Accepted> {
    let (accepted, report) = plan(record.clone(), text)?;
    preserve(store, &record, text, &report, PRIMARY)?;
    store.migrate_backup(&record.binding)?;
    store.replace(PRIMARY, &encode(&accepted)?)?;
    Ok(accepted)
}
/// The first input keeps the traditional rollback name. Different later
/// inputs use their interval and byte digest; neither can replace the first.
pub(crate) fn preserve(
    store: &Store,
    record: &Accepted,
    text: &str,
    report: &Value,
    name: &str,
) -> anyhow::Result<()> {
    let prefix = name.strip_suffix(".conf.mix").expect("profile document");
    let stem = format!(
        "{prefix}.format{}.registry{}",
        record.format, record.registry_version
    );
    preserve_interval(store, stem, registry::REGISTRY_VERSION, text, report)
}
pub(crate) fn preserve_interval(
    store: &Store,
    mut stem: String,
    target: u32,
    text: &str,
    report: &Value,
) -> anyhow::Result<()> {
    if store.exists(&format!("{stem}.conf.mix"))?
        && store.read(&format!("{stem}.conf.mix"))? != text.as_bytes()
    {
        stem = format!("{stem}.to{}.{}", target, settings::source_digest(text));
    }
    let kept = format!("{stem}.conf.mix");
    anyhow::ensure!(
        !store.exists(&kept)? || store.read(&kept)? == text.as_bytes(),
        "kept migration input differs"
    );
    store.keep(&format!("{stem}.conf.mix"), text.as_bytes())?;
    store.keep(&format!("{stem}.migration.mx"), &encode(&report)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{BACKUP, Stored};
    use std::path::Path;

    fn old(values: registry::Values) -> Accepted {
        let mut record = Accepted::initial(
            Binding {
                profile: "example".into(),
                instance: "example".into(),
            },
            registry::Values::new(),
        )
        .unwrap();
        record.format = 5;
        record.registry_version = 2;
        record.interpretation_revision = 0;
        record.effective_map.clear();
        record.values = values;
        record.effective_digest = settings::digest(&record.resolve().unwrap().0).unwrap();
        record.seal().unwrap();
        record
    }
    fn text(record: &Accepted) -> String {
        // Format 5 never wrote a registry_version field.
        let mut value = serde_json::to_value(record).unwrap();
        for field in [
            "registry_version",
            "interpretation_revision",
            "effective_map",
        ] {
            value.as_object_mut().unwrap().remove(field);
        }
        String::from_utf8(encode(&value).unwrap()).unwrap()
    }
    fn install(root: &Path, record: &Accepted) -> String {
        crate::store::create_directory(root).unwrap();
        let text = text(record);
        std::fs::write(root.join(PRIMARY), &text).unwrap();
        text
    }
    #[test]
    fn adopt_keep_reseal_and_restore_format5_reader() {
        let dir = tempfile::tempdir().unwrap();
        let record = old(registry::Values::new());
        let before = install(dir.path(), &record);
        let preview = crate::migration::dry_run(dir.path(), &record.binding, None).unwrap();
        assert_eq!(preview["status"], "would_migrate");
        assert_eq!(
            std::fs::read_to_string(dir.path().join(PRIMARY)).unwrap(),
            before
        );
        let (store, next) = Store::open(dir.path(), &record.binding).unwrap();
        assert!(store.migrated);
        assert_eq!(
            crate::migration::dry_run(dir.path(), &record.binding, None).unwrap()["status"],
            "current"
        );
        assert_eq!((next.format, next.registry_version), (6, 3));
        assert_eq!(
            next.interpretation_revision,
            design::INTERPRETATION_REVISION
        );
        assert_eq!(next.effective_map, next.effective().unwrap());
        assert!(!next.values.contains_key("window.decorations"));
        assert_eq!(
            registry::effective(&next.values, "window.decorations"),
            Some("csd".into())
        );
        next.check(&record.binding).unwrap();
        next.effective().unwrap();
        let kept = "desktop.format5.registry2.conf.mix";
        assert_eq!(
            std::fs::read_to_string(dir.path().join(kept)).unwrap(),
            before
        );
        let report: Value = strict::from_str(
            &std::fs::read_to_string(dir.path().join("desktop.format5.registry2.migration.mx"))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(report["entries"][0]["code"], "adopted");
        drop(store);
        std::fs::copy(dir.path().join(kept), dir.path().join(PRIMARY)).unwrap();
        let Stored::Current(restored) =
            Stored::parse(&std::fs::read_to_string(dir.path().join(PRIMARY)).unwrap()).unwrap()
        else {
            panic!("format 5 reader");
        };
        assert_eq!(restored.format, 5);
        assert_eq!(restored.content_digest, record.content_digest);
        restored.check(&record.binding).unwrap(); // original format-5 digest tuple
        restored.effective().unwrap(); // original registry-2 interpretation
        assert!(!dir.path().join(BACKUP).exists());
    }
    #[test]
    fn format6_seals_map_and_interpretation_revision() {
        let record = Accepted::initial(
            old(registry::Values::new()).binding,
            registry::Values::new(),
        )
        .unwrap();
        assert_eq!(
            record.interpretation_revision,
            design::INTERPRETATION_REVISION
        );
        assert_eq!(record.effective_map, record.effective().unwrap());
        let roundtrip =
            Stored::parse(&String::from_utf8(encode(&record).unwrap()).unwrap()).unwrap();
        roundtrip.check(&record.binding).unwrap();
        let mut altered = record.clone();
        altered
            .effective_map
            .values_mut()
            .next()
            .unwrap()
            .decorations = "ssd".into();
        assert!(
            altered
                .check(&record.binding)
                .unwrap_err()
                .to_string()
                .contains("content digest")
        );
        altered.seal().unwrap(); // The map also has its own effective digest.
        assert!(
            altered
                .check(&record.binding)
                .unwrap_err()
                .to_string()
                .contains("effective map digest")
        );
        assert!(altered.effective().is_err());
        let mut cache = crate::mirror::Cache::of(&record, "example").unwrap();
        cache.effective_map.clear();
        cache.seal().unwrap();
        assert!(cache.check(&record.binding, "example").is_err());
        let mut changed = record.clone();
        changed.interpretation_revision += 1;
        assert!(
            changed
                .check(&record.binding)
                .unwrap_err()
                .to_string()
                .contains("content digest")
        );
        changed.seal().unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(PRIMARY), encode(&changed).unwrap()).unwrap();
        std::fs::write(dir.path().join(BACKUP), encode(&record).unwrap()).unwrap();
        let before = std::fs::read(dir.path().join(PRIMARY)).unwrap();
        assert!(
            Store::open(dir.path(), &record.binding)
                .err()
                .unwrap()
                .to_string()
                .contains("interpretation revision 2")
        );
        assert_eq!(std::fs::read(dir.path().join(PRIMARY)).unwrap(), before);
        for error in [
            changed.check(&record.binding).unwrap_err(),
            changed.effective().unwrap_err(),
        ] {
            let message = error.to_string();
            assert!(
                message.contains("interpretation revision 2")
                    && message.contains("current interpretation revision 1"),
                "{message}"
            );
        }
    }
    #[test]
    fn explicit_auto_and_pin() {
        let explicit = old(registry::Values::from([(
            "window.decorations".into(),
            "auto".into(),
        )]));
        let (next, report) = plan(explicit.clone(), &text(&explicit)).unwrap();
        assert_eq!(next.values["window.decorations"], "auto");
        assert_eq!(report["entries"], json!([]));
        let absent = old(registry::Values::new());
        let mut table = t::declared();
        table[0].defaults[0].policy = t::Policy::Pin;
        let (next, report) = plan_with(absent.clone(), &text(&absent), 3, &table).unwrap();
        assert_eq!(next.values["window.decorations"], "auto");
        assert_eq!(report["entries"][0]["code"], "pinned");
        assert_eq!(absent.resolve().unwrap().0, next.resolve().unwrap().0);
        assert_eq!(absent.design_revision, next.design_revision);
    }
    #[test]
    fn format5_mirror_is_kept_and_rebuilt_as_a_cache_miss() {
        let record = old(registry::Values::new());
        record.effective().unwrap();
        let mut cache = crate::mirror::Cache::of(&record, "example").unwrap();
        cache.format = 5;
        // Exact format-5 mirror content tuple and fields, as shipped.
        cache.content_digest = settings::digest(&(
            (
                cache.schema,
                &cache.binding,
                &cache.authority,
                &cache.incarnation,
                cache.revision,
                cache.design_revision,
                &cache.values,
                &cache.embedded_source,
                &cache.effective_digest,
            ),
            5_u32,
        ))
        .unwrap();
        let mut legacy = serde_json::to_value(&cache).unwrap();
        for field in [
            "registry_version",
            "interpretation_revision",
            "effective_map",
        ] {
            legacy.as_object_mut().unwrap().remove(field);
        }
        let bytes = encode(&legacy).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(crate::mirror::CACHE), &bytes).unwrap();
        let current = Accepted::initial(record.binding.clone(), registry::Values::new()).unwrap();
        let fresh = crate::mirror::Cache::of(&current, "example").unwrap();
        let (rebuilt, origin) =
            crate::mirror::open(dir.path(), &record.binding, "example", || Ok(fresh.clone()))
                .unwrap();
        assert_eq!(rebuilt, fresh);
        let crate::mirror::Origin::Rebuilt {
            refused: Some(kept),
        } = origin
        else {
            panic!("cache miss")
        };
        assert_eq!(std::fs::read(dir.path().join(kept)).unwrap(), bytes);
        let (_, origin) = crate::mirror::open(dir.path(), &record.binding, "example", || {
            panic!("fresh cache must open")
        })
        .unwrap();
        assert_eq!(origin, crate::mirror::Origin::Cached);
    }
    #[test]
    fn explicit_csd_opens_from_disk_as_primary_or_backup() {
        for backup in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let record = old(registry::Values::from([(
                "window.decorations".into(),
                "csd".into(),
            )]));
            let before = install(dir.path(), &record);
            let Stored::Current(parsed) = Stored::parse(&before).unwrap() else {
                panic!("legacy")
            };
            assert_eq!(parsed.values["window.decorations"], "csd");
            parsed.check(&record.binding).unwrap();
            parsed.effective().unwrap();
            if backup {
                std::fs::write(dir.path().join(BACKUP), &before).unwrap();
                std::fs::write(dir.path().join(PRIMARY), "{").unwrap();
            }
            let (store, accepted) = Store::open(dir.path(), &record.binding).unwrap();
            assert!(store.migrated);
            assert_eq!(store.restored, backup);
            assert_eq!((accepted.format, accepted.registry_version), (FORMAT, 3));
            assert!(!accepted.values.contains_key("window.decorations"));
            assert_eq!(accepted.effective().unwrap()["desktop"].decorations, "csd");
            let reopened =
                Stored::parse(&std::fs::read_to_string(dir.path().join(PRIMARY)).unwrap()).unwrap();
            reopened.check(&record.binding).unwrap();
            reopened.servable("").unwrap();
            let prefix = if backup {
                "desktop.previous"
            } else {
                "desktop"
            };
            assert_eq!(
                std::fs::read_to_string(
                    dir.path()
                        .join(format!("{prefix}.format5.registry2.conf.mix"))
                )
                .unwrap(),
                before
            );
            let report: Value = strict::from_str(
                &std::fs::read_to_string(
                    dir.path()
                        .join(format!("{prefix}.format5.registry2.migration.mx")),
                )
                .unwrap(),
            )
            .unwrap();
            assert_eq!(report["entries"][0]["code"], "sparsified");
            assert_eq!(report["entries"][0]["old"], "csd");
        }
    }
    #[test]
    fn migrated_backup_recovers_and_writes_without_replacing_original_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let record = old(registry::Values::new());
        let before = install(dir.path(), &record);
        let backup = old(registry::Values::from([(
            "window.decorations".into(),
            "csd".into(),
        )]));
        std::fs::write(dir.path().join(BACKUP), text(&backup)).unwrap();
        let (store, accepted) = Store::open(dir.path(), &record.binding).unwrap();
        assert!(store.migrated);
        let backup_text = std::fs::read_to_string(dir.path().join(BACKUP)).unwrap();
        let Stored::Current(migrated) = Stored::parse(&backup_text).unwrap() else {
            panic!("backup")
        };
        assert_eq!((migrated.format, migrated.registry_version), (FORMAT, 3));
        migrated.check(&record.binding).unwrap();
        migrated.effective().unwrap();
        drop(store);
        std::fs::write(dir.path().join(PRIMARY), "{").unwrap();
        let (mut store, restored) = Store::open(dir.path(), &record.binding).unwrap();
        assert!(store.restored);
        assert_eq!(restored.format, FORMAT);
        let mut next = restored.clone();
        next.revision = Revision(restored.revision.0 + 1);
        next.seal().unwrap();
        store.commit(&restored, &next).unwrap();
        drop(store);
        let (store, reopened) = Store::open(dir.path(), &record.binding).unwrap();
        assert!(!store.migrated);
        assert_eq!(reopened.format, FORMAT);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("desktop.format5.registry2.conf.mix")).unwrap(),
            before
        );
        // A different later migration input cannot replace the first rollback.
        drop(store);
        let later = old(registry::Values::from([(
            "window.decorations".into(),
            "ssd".into(),
        )]));
        let later_text = install(dir.path(), &later);
        let (_store, _) = Store::open(dir.path(), &later.binding).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("desktop.format5.registry2.conf.mix")).unwrap(),
            before
        );
        let interval = format!(
            "desktop.format5.registry2.to3.{}.conf.mix",
            settings::source_digest(&later_text)
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join(interval)).unwrap(),
            later_text
        );
        assert_ne!(accepted.content_digest, reopened.content_digest);
    }
    #[test]
    fn recovery_keeps_the_verified_format4_backup_before_conversion() {
        let dir = tempfile::tempdir().unwrap();
        let binding = old(registry::Values::new()).binding;
        let record = crate::format4::Record::initial(binding.clone(), Desktop::default()).unwrap();
        let before = encode(&record).unwrap();
        std::fs::write(dir.path().join(PRIMARY), "{").unwrap();
        std::fs::write(dir.path().join(BACKUP), &before).unwrap();
        let (store, accepted) = Store::open(dir.path(), &binding).unwrap();
        assert!(store.restored && store.migrated);
        assert_eq!(accepted.format, FORMAT);
        accepted.check(&binding).unwrap();
        accepted.effective().unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("desktop.previous.format4.conf.mix")).unwrap(),
            before
        );
        let backup =
            Stored::parse(&std::fs::read_to_string(dir.path().join(BACKUP)).unwrap()).unwrap();
        assert_eq!(backup.format(), FORMAT);
        backup.check(&binding).unwrap();
    }
    #[test]
    fn legacy_serialization_and_write_boundary_cannot_emit_hybrid_records() {
        let dir = tempfile::tempdir().unwrap();
        let record = old(registry::Values::new());
        let encoded: Value =
            strict::from_str(&String::from_utf8(encode(&record).unwrap()).unwrap()).unwrap();
        for field in [
            "registry_version",
            "interpretation_revision",
            "effective_map",
        ] {
            assert!(encoded.get(field).is_none());
        }
        let Stored::Current(parsed) =
            Stored::parse(&String::from_utf8(encode(&record).unwrap()).unwrap()).unwrap()
        else {
            panic!("legacy")
        };
        assert_eq!(parsed.content_digest, record.content_digest);
        parsed.check(&record.binding).unwrap();
        let (mut store, current) =
            Store::create(dir.path(), record.binding.clone(), registry::Values::new()).unwrap();
        let before = std::fs::read(dir.path().join(PRIMARY)).unwrap();
        assert!(store.commit(&record, &current).is_err());
        assert!(store.commit(&current, &record).is_err());
        assert_eq!(std::fs::read(dir.path().join(PRIMARY)).unwrap(), before);
        assert!(!dir.path().join(BACKUP).exists());
    }
    #[test]
    fn explicit_csd_is_verified_then_sparsified() {
        let record = old(registry::Values::from([(
            "window.decorations".into(),
            "csd".into(),
        )]));
        record.check(&record.binding).unwrap();
        record.effective().unwrap();
        let (next, report) = plan(record.clone(), &text(&record)).unwrap();
        assert!(!next.values.contains_key("window.decorations"));
        assert_eq!(next.effective().unwrap(), record.effective().unwrap());
        assert_eq!(next.design_revision, record.design_revision);
        assert_eq!(
            report["entries"],
            json!([{"from":2,"to":3,"code":"sparsified","key":"window.decorations","old":"csd","new":null}])
        );
    }
    #[test]
    fn a_user_receipt_cannot_collide_with_the_migration_receipt() {
        let mut record = old(registry::Values::new());
        record.receipts.push(Receipt {
            operation_id: "registry-2-3-2".into(),
            request_digest: "a".repeat(64),
            incarnation: record.incarnation.clone(),
            revision: record.revision,
            outcome: Outcome::Changed,
        });
        record.seal().unwrap();
        let (next, _) = plan(record.clone(), &text(&record)).unwrap();
        assert_eq!(next.receipts.len(), 2);
        assert_eq!(next.receipts[0].operation_id, "registry-2-3-2");
        assert_eq!(next.receipts[1].operation_id, "registry-2-3-2-1");
        next.check(&record.binding).unwrap();
    }
    #[test]
    fn rebinding_format5_preserves_its_original_shape_and_seal() {
        let dir = tempfile::tempdir().unwrap();
        let record = old(registry::Values::new());
        install(dir.path(), &record);
        let mut to = record.binding.clone();
        to.instance = "renamed".into();
        Store::rebind(dir.path(), &record.binding, to.clone()).unwrap();
        let text = std::fs::read_to_string(dir.path().join(PRIMARY)).unwrap();
        let value: Value = strict::from_str(&text).unwrap();
        assert!(value.get("registry_version").is_none());
        let restored = Stored::parse(&text).unwrap();
        restored.check(&to).unwrap();
        let Stored::Current(restored) = restored else {
            panic!("format 5")
        };
        assert_eq!(restored.format, 5);
        restored.effective().unwrap();
    }
    #[test]
    fn corruption_and_missing_transition_refused() {
        let mut record = old(registry::Values::new());
        assert!(plan_with(record.clone(), &text(&record), 3, &[]).is_err());
        record
            .values
            .insert("window.decorations".into(), "ssd".into());
        assert!(
            plan(record.clone(), &text(&record))
                .unwrap_err()
                .to_string()
                .contains("content digest")
        );
        record.seal().unwrap(); // content-valid, unexplained effective mismatch
        assert!(
            plan(record.clone(), &text(&record))
                .unwrap_err()
                .to_string()
                .contains("do not explain")
        );
        let dir = tempfile::tempdir().unwrap();
        install(dir.path(), &record);
        assert!(Store::open(dir.path(), &record.binding).is_err());
    }
    #[test]
    fn custom_and_embedded_sources_are_pinned_and_reported() {
        let record = old(registry::Values::from([(
            "appearance.source".into(),
            settings::EMBEDDED_DEFAULT_SOURCE.into(),
        )]));
        let (next, report) = plan(record.clone(), &text(&record)).unwrap();
        assert_eq!(next.embedded_source, record.embedded_source);
        assert_eq!(
            next.values["appearance.source"],
            record.values["appearance.source"]
        );
        assert_eq!(report["sources"]["embedded_rewritten"], false);
        assert_eq!(report["sources"]["appearance_rewritten"], false);
        assert_eq!(
            report["sources"]["resolution_changed"],
            record.effective_digest != next.effective_digest
        );
        println!("REGISTRY_RECEIPT={report}");
    }
    #[test]
    fn newer_registry_is_fenced_before_restore() {
        let dir = tempfile::tempdir().unwrap();
        let mut record = Accepted::initial(
            old(registry::Values::new()).binding,
            registry::Values::new(),
        )
        .unwrap();
        record.registry_version = 4;
        record.seal().unwrap();
        let backup = old(registry::Values::new());
        backup.check(&record.binding).unwrap();
        backup.effective().unwrap();
        let backup_text = text(&backup);
        std::fs::write(dir.path().join(BACKUP), &backup_text).unwrap();
        std::fs::write(dir.path().join(PRIMARY), encode(&record).unwrap()).unwrap();
        let before = std::fs::read(dir.path().join(PRIMARY)).unwrap();
        let error = Store::open(dir.path(), &record.binding)
            .err()
            .unwrap()
            .to_string();
        assert!(
            error.contains("registry 4") && error.contains("registry 3"),
            "{error}"
        );
        assert_eq!(std::fs::read(dir.path().join(PRIMARY)).unwrap(), before);
        assert_eq!(
            std::fs::read_to_string(dir.path().join(BACKUP)).unwrap(),
            backup_text
        );
    }
    #[test]
    fn two_steps_remap_retire_and_sources_untouched() {
        let mut table = t::declared();
        table.push(t::Transition {
            from: 3,
            defaults: vec![],
            remaps: vec![t::Remap {
                key: "window.decorations",
                old: "auto".into(),
                new: "ssd".into(),
            }],
            retired: vec!["apps.example.scheme"],
        });
        let record = old(registry::Values::from([
            ("window.decorations".into(), "auto".into()),
            ("apps.example.scheme".into(), "breeze".into()),
        ]));
        let (next, report) = plan_with(record.clone(), &text(&record), 4, &table).unwrap();
        assert_eq!(next.registry_version, 4);
        assert_eq!(next.values["window.decorations"], "ssd");
        assert!(!next.values.contains_key("apps.example.scheme"));
        assert_eq!(report["entries"][0]["code"], settings::migrate::REPLACED);
        assert_eq!(report["entries"][1]["code"], settings::migrate::RETIRED);
        assert_eq!(next.embedded_source, record.embedded_source);
        assert_eq!(
            next.values.get("appearance.source"),
            record.values.get("appearance.source")
        );
    }
}
