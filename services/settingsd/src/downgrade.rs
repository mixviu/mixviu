// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! `settingsd downgrade --to 4` (design §4.4; theming ADR §5): format 5
//! back to a format-4 record the previous settingsd serves, data first and
//! then the binary. With settingsd stopped:
//!
//! 1. The candidate: the reverse conversion of the current values, so
//!    changes since the migration survive, refused naming the blocking
//!    keys when any value has no format-4 home; or, with `--from-kept`,
//!    the kept record `desktop.format4.conf.mix` byte for byte, losing the
//!    changes since, which the report lists for a manual reapply. The kept
//!    route also serves when the format-5 primary is damaged or gone: the
//!    damaged one is linked aside as `corrupt-<uuid>.conf.mix` and `lost` is
//!    `unavailable`.
//! 2. Proved with the target: staged as primary, backup and writer lock in
//!    a private directory, where the target binary's own `seed --root` must accept it
//!    before either live file is touched.
//! 3. The format-5 files are kept as `desktop.format5.conf.mix` and
//!    `desktop.format5.previous.conf.mix`, then the backup and the primary
//!    are replaced by the candidate.
//!
//! Each step is skipped when its file already holds its output, so an
//! interrupted downgrade finishes when run again; once the primary is
//! format 4, the kept format-5 record is the source.
use crate::format4::{self, Record};
use crate::migration::KEPT;
use crate::store::{self, Accepted, BACKUP, PRIMARY, Store, Stored, encode};
use serde_json::{Value, json};
use settings::*;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

#[cfg(test)]
#[test]
fn design_transition_revision_two_fences_downgrade_before_lock_or_target_proof() {
    let root = tempfile::tempdir().unwrap();
    let binding = Binding {
        profile: "default".into(),
        instance: "example".into(),
    };
    crate::test_design::revision_two(|| {
        let error = downgrade(root.path(), &binding, 4, false, |_, _| {
            panic!("target proof must not run")
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains("format 4") && error.contains(store::BRIDGE_RELEASE));
        assert!(!root.path().join(store::LOCK).exists());
    });
}

pub const KEPT5: &str = "desktop.format5.conf.mix";
pub const KEPT5_PREVIOUS: &str = "desktop.format5.previous.conf.mix";
/// The receipt the reverse conversion leaves in the format-4 record.
pub const RECEIPT: &str = "format-6-4";
const STAGE: &str = "downgrade-stage";
/// The exact record retained immediately before the S6 registry migration.
const THEMING_KEPT: &str = "desktop.format6.registry6.conf.mix";

/// The target settingsd's own check of a staged candidate: `seed --root`.
pub fn seed_with(target: &Path) -> impl Fn(&Path, &Binding) -> anyhow::Result<()> + '_ {
    move |stage, binding| {
        let output = std::process::Command::new(target)
            .arg("seed")
            .arg("--root")
            .arg(stage)
            .args([
                "--instance",
                &binding.instance,
                "--profile",
                &binding.profile,
            ])
            .output()
            .map_err(|e| anyhow::anyhow!("{}: {e}", target.display()))?;
        anyhow::ensure!(
            output.status.success(),
            "{} seed refused the candidate: {}",
            target.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(())
    }
}

fn import_warning(source: &Accepted) -> Option<String> {
    let groups: Vec<_> = source
        .values
        .keys()
        .filter_map(|key| key.strip_prefix(import::PREFIX))
        .collect();
    if groups.is_empty() {
        return None;
    }
    Some(format!(
        "Downgrading discards import records for {}, so imports can run again and overwrite explicit defaults or resets after an upgrade.",
        groups.join(", ")
    ))
}

/// Downgrade the profile at `root` to format `to` (only 4 exists), proving
/// the candidate with `prove` (in production [`seed_with`] the target).
pub fn downgrade(
    root: &Path,
    binding: &Binding,
    to: u32,
    from_kept: bool,
    prove: impl Fn(&Path, &Binding) -> anyhow::Result<()>,
) -> anyhow::Result<Value> {
    anyhow::ensure!(
        to > 5 || crate::design_transition::revision() <= 1,
        "downgrade to format {to} is unavailable at interpretation revision {}; restore the gold snapshot with its matching binary (bridge release {})",
        crate::design_transition::revision(),
        store::BRIDGE_RELEASE
    );
    anyhow::ensure!(
        to == format4::FORMAT,
        "settingsd downgrades only to format 4"
    );
    let store = Store::lock(root, false)?;
    // Restoring the immediately preceding registry wins over reconstructing
    // an older format. The target binary proves that it can read those bytes.
    let kept_name = if store.root().join(THEMING_KEPT).exists() {
        THEMING_KEPT
    } else {
        KEPT
    };
    let source = format5_source(&store, binding);
    let warning = match &source {
        Ok((accepted, _, false)) => import_warning(accepted),
        _ => None,
    };
    // The format-5 text to keep, None when it is already kept (a resumed run)
    // or there is none to keep.
    let (candidate, mut report, keep) = if from_kept || store.root().join(kept_name).exists() {
        // The kept record is for when the live files are damaged too: a
        // format-5 record that does not read only loses the report of what
        // changed since the migration.
        let source = source
            .map_err(|e| eprintln!("settingsd: no format-5 record to compare ({e})"))
            .ok();
        let (candidate, report) = from_kept_record(
            &store,
            binding,
            source.as_ref().map(|(accepted, ..)| accepted),
            kept_name,
        )?;
        let keep = source.and_then(|(_, text, resumed)| (!resumed).then_some(text));
        (candidate, report, keep)
    } else {
        let (accepted, text, resumed) = source?;
        let (candidate, report) = reverse(&accepted, &text)?;
        (candidate, report, (!resumed).then_some(text))
    };
    // Refuse locally detectable incompatibilities before creating the stage.
    check_candidate(&candidate, binding)
        .map_err(|e| anyhow::anyhow!("format-4 downgrade candidate refused before staging: {e}"))?;
    if let Some(warning) = warning {
        eprintln!("settingsd: warning: {warning}");
        report["warning"] = warning.into();
    }
    // Prove it with the target before either live file is touched.
    let stage = store.root().join(STAGE);
    if stage.exists() {
        std::fs::remove_dir_all(&stage)?;
    }
    std::fs::DirBuilder::new().mode(0o700).create(&stage)?;
    // Primary, backup and an established writer lock: a profile, so even a
    // target that would create one where no lock exists only opens it.
    let staged = (|| {
        for name in [PRIMARY, BACKUP] {
            write_private(&stage.join(name), &candidate)?;
        }
        write_private(&stage.join(store::LOCK), b"")?;
        prove(&stage, binding)
    })();
    std::fs::remove_dir_all(&stage)?;
    staged?;
    // Keep format 5, then replace backup and primary; each skipped when done.
    match keep {
        Some(text) => store.keep(KEPT5, text.as_bytes())?,
        // A primary that is not a readable format-5 record, nor yet the
        // candidate, is evidence: keep its inode before it is replaced.
        None => {
            if let Ok(bytes) = store.read(PRIMARY)
                && bytes != candidate
                && !matches!(
                    std::str::from_utf8(&bytes).map(Stored::parse),
                    Ok(Ok(Stored::Current(_)))
                )
            {
                store.link(
                    PRIMARY,
                    &format!("corrupt-{}.conf.mix", uuid::Uuid::now_v7()),
                )?;
            }
        }
    }
    if let Ok(backup) = store.read_text(BACKUP)
        && backup.as_bytes() != candidate
        && matches!(Stored::parse(&backup), Ok(Stored::Current(_)))
    {
        store.keep(KEPT5_PREVIOUS, backup.as_bytes())?;
    }
    let mut changed = false;
    for name in [BACKUP, PRIMARY] {
        if store.read(name).ok().as_deref() != Some(candidate.as_slice()) {
            store.replace(name, &candidate)?;
            changed = true;
        }
    }
    report["status"] = if changed { "downgraded" } else { "unchanged" }.into();
    report["requested_to"] = to.into();
    report["to"] = match Stored::parse(std::str::from_utf8(&candidate)?)? {
        Stored::Format4(record) => record.format.into(),
        Stored::Current(record) => record.format.into(),
    };
    report["kept"] = json!([KEPT5, KEPT5_PREVIOUS]);
    Ok(report)
}

/// The format-5 record to downgrade, its text, and whether this is a resumed
/// run: the primary, or, once the primary is the candidate, the record the
/// downgrade kept.
fn format5_source(store: &Store, binding: &Binding) -> anyhow::Result<(Accepted, String, bool)> {
    let primary = store.read_text(PRIMARY)?;
    let (source, text, resumed) = match Stored::parse(&primary)? {
        Stored::Current(accepted) => {
            if accepted.registry_version < 7
                && store.root().join(THEMING_KEPT).exists()
                && store.read(THEMING_KEPT)? == primary.as_bytes()
                && store.root().join(KEPT5).exists()
            {
                let kept = store.read_text(KEPT5)?;
                let Stored::Current(original) = Stored::parse(&kept)? else {
                    anyhow::bail!("{KEPT5} is not an accepted record");
                };
                (original, kept, true)
            } else {
                (accepted, primary, false)
            }
        }
        Stored::Format4(_) => {
            let kept = store.read_text(KEPT5).map_err(|e| {
                anyhow::anyhow!("{PRIMARY} is already format 4 and {KEPT5} is unreadable ({e})")
            })?;
            match Stored::parse(&kept)? {
                Stored::Current(accepted) => (accepted, kept, true),
                Stored::Format4(_) => anyhow::bail!("{KEPT5} is not a format-5 record"),
            }
        }
    };
    source.check(binding)?;
    Ok((source, text, resumed))
}

/// The reverse conversion of `source`: refused while any value has no
/// format-4 home. Revisions advance by one and a [`RECEIPT`] receipt
/// records the step, so fenced writers see a normal next revision.
fn reverse(source: &Accepted, text: &str) -> anyhow::Result<(Vec<u8>, Value)> {
    let reversed = settings::migrate::reverse(&source.values);
    anyhow::ensure!(
        reversed.blocking.is_empty(),
        "format 4 cannot hold {}; set them back to their defaults, or downgrade --from-kept (losing every change since the migration)",
        reversed.blocking.join(", ")
    );
    let next = |revision: Revision| {
        revision
            .0
            .checked_add(1)
            .map(Revision)
            .ok_or_else(|| anyhow::anyhow!("accepted revision exhausted"))
    };
    let revision = next(source.revision)?;
    let mut receipts = source.receipts.clone();
    let operation_id = store::receipt_id(RECEIPT, &receipts);
    receipts.push(Receipt {
        operation_id,
        request_digest: settings::source_digest(text),
        incarnation: source.incarnation.clone(),
        revision,
        outcome: Outcome::Changed,
    });
    trim_legacy_receipts(&mut receipts);
    // Pre-S4 compilers require every scheme binding to name an authored
    // style. Materialise the retained bundles before projecting the built-in
    // form to the older spelling. Project only our shipped pin; an authored
    // appearance.source remains opaque.
    let embedded_source = if source.embedded_source == settings::EMBEDDED_DEFAULT_SOURCE {
        let mut document: serde_json::Value = strict::from_str(&source.embedded_source)?;
        let family = &mut document["design"]["v1"]["families"]["style"];
        for binding in family["schemes"].as_object_mut().unwrap().values_mut() {
            *binding = "adwaita".into();
        }
        family["styles"]["adwaita"] = serde_json::to_value(design::form::Form::Mixviu.tokens())?;
        strict::to_string_pretty(&document)?
    } else {
        source.embedded_source.clone()
    };
    let effective = v1::resolve_with_embedded(&reversed.desktop, &embedded_source)
        .map_err(|e| anyhow::anyhow!("the format-4 record does not resolve: {e:?}"))?;
    let mut record = Record {
        schema: SCHEMA,
        format: format4::FORMAT,
        binding: source.binding.clone(),
        incarnation: source.incarnation.clone(),
        revision,
        design_revision: next(source.design_revision)?,
        desktop: reversed.desktop,
        embedded_source,
        effective_digest: settings::digest(&effective)?,
        receipts,
        content_digest: String::new(),
    };
    record.seal()?;
    record.check(&source.binding)?;
    record.effective()?;
    Ok((
        encode(&record)?,
        json!({"route":"reverse","revision":record.revision}),
    ))
}

/// Old binaries cap the total, without separate allowances for migrations.
fn trim_legacy_receipts(receipts: &mut Vec<Receipt>) {
    while receipts.len() > MAX_RECEIPTS {
        // Legacy aliases can be user IDs; only reserved prefixes prove ownership.
        let index = receipts
            .iter()
            .position(|r| store::internal_operation(&r.operation_id))
            .unwrap_or(0);
        receipts.remove(index);
    }
}

fn check_candidate(bytes: &[u8], binding: &Binding) -> anyhow::Result<()> {
    let record = match Stored::parse(std::str::from_utf8(bytes)?)? {
        Stored::Format4(record) => record,
        Stored::Current(record) => {
            anyhow::ensure!(record.registry_version < 7, "kept target must predate S6");
            record.check(binding)?;
            record.effective()?;
            return Ok(());
        }
    };
    anyhow::ensure!(
        record.receipts.len() <= MAX_RECEIPTS,
        "target's total receipt limit {MAX_RECEIPTS} exceeded"
    );
    record.check(binding)?;
    let (record, _) = (*record).upgrade()?;
    record.effective()?;
    Ok(())
}

/// The kept format-4 record, unchanged, and the values set since the
/// migration that it does not have.
fn from_kept_record(
    store: &Store,
    binding: &Binding,
    source: Option<&Accepted>,
    name: &str,
) -> anyhow::Result<(Vec<u8>, Value)> {
    let text = store
        .read_text(name)
        .map_err(|e| anyhow::anyhow!("--from-kept needs {name}: {e}"))?;
    let kept = match Stored::parse(&text)? {
        Stored::Format4(kept) => kept,
        Stored::Current(kept) => {
            check_candidate(text.as_bytes(), binding)?;
            return Ok((
                text.into_bytes(),
                json!({"route":"from_kept", "kept_record":name, "revision":kept.revision, "registry":kept.registry_version}),
            ));
        }
    };
    kept.check(binding)
        .map_err(|e| anyhow::anyhow!("{KEPT}: {e}"))?;
    let revision = kept.revision;
    let (upgraded, _) = (*kept).upgrade()?;
    // What changed since the migration, when both sides read: otherwise
    // the report says it is unavailable rather than guessing.
    let then = settings::migrate::migrate(&upgraded.desktop)
        .map(|m| store::canonical(m.values))
        .ok();
    let lost = match (then, source) {
        (Some(then), Some(source)) => Value::Array(
            then.keys()
                .chain(source.values.keys())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .filter(|path| then.get(*path) != source.values.get(*path))
                .map(|path| {
                    json!({"path":path,"kept":then.get(path),"current":source.values.get(path)})
                })
                .collect(),
        ),
        _ => "unavailable".into(),
    };
    Ok((
        text.into_bytes(),
        json!({"route":"from_kept","revision":revision,"lost":lost}),
    ))
}

fn write_private(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theming_kept_registry_six_restores_exact_bytes_and_is_repeatable() {
        let root = tempfile::tempdir().unwrap();
        let binding = Binding {
            instance: "example".into(),
            profile: "default".into(),
        };
        let mut before = Accepted::initial(binding.clone(), registry::Values::new()).unwrap();
        before.registry_version = 6;
        before.embedded_source =
            include_str!("../tests/fixtures/2026-12-11-before-610-scroll.theme.conf.mix").into();
        before.values = registry::Values::from([("appearance.scheme".into(), json!("adwaita"))]);
        before.effective_map = before.resolve().unwrap().0;
        before.effective_digest = settings::digest(&before.effective_map).unwrap();
        before.seal().unwrap();
        let original = encode(&before).unwrap();
        let (after, _) =
            crate::registry_migration::plan(before, std::str::from_utf8(&original).unwrap())
                .unwrap();
        let migrated = encode(&after).unwrap();
        std::fs::write(root.path().join(PRIMARY), &migrated).unwrap();
        std::fs::write(root.path().join(BACKUP), &migrated).unwrap();
        std::fs::write(root.path().join(THEMING_KEPT), &original).unwrap();
        for _ in 0..2 {
            let report = downgrade(root.path(), &binding, 4, false, |stage, binding| {
                let bytes = std::fs::read(stage.join(PRIMARY))?;
                anyhow::ensure!(bytes == original, "pre-S6 bytes changed");
                check_candidate(&bytes, binding)
            })
            .unwrap();
            assert_eq!(report["to"], 6);
            assert_eq!(std::fs::read(root.path().join(PRIMARY)).unwrap(), original);
            assert_eq!(std::fs::read(root.path().join(BACKUP)).unwrap(), original);
        }
    }

    #[test]
    fn theming_downgrade_prefers_kept_record_byte_for_byte() {
        let original = include_bytes!("../tests/fixtures/before-axes/desktop.conf.mix");
        let Stored::Format4(kept) = Stored::parse(std::str::from_utf8(original).unwrap()).unwrap()
        else {
            panic!("format 4 fixture")
        };
        let root = tempfile::tempdir().unwrap();
        let accepted = Accepted::initial(kept.binding.clone(), registry::Values::new()).unwrap();
        std::fs::write(root.path().join(PRIMARY), encode(&accepted).unwrap()).unwrap();
        std::fs::write(root.path().join(KEPT), original).unwrap();
        downgrade(root.path(), &kept.binding, 4, false, |stage, binding| {
            let bytes = std::fs::read(stage.join(PRIMARY))?;
            anyhow::ensure!(bytes == original, "kept bytes changed");
            check_candidate(&bytes, binding)
        })
        .unwrap();
        assert_eq!(std::fs::read(root.path().join(PRIMARY)).unwrap(), original);
        assert_eq!(std::fs::read(root.path().join(BACKUP)).unwrap(), original);
    }

    #[test]
    fn theming_without_kept_projects_adwaita_and_all_six_known_schemes() {
        for scheme in ["ocean", "crimson", "stone", "forest", "sunset", "mono"] {
            assert!(design::Scheme::AUTHORED.iter().any(|s| s.name() == scheme));
            let values = registry::apply(
                &registry::Values::new(),
                &registry::Values::from([("appearance.scheme".into(), json!(scheme))]),
                &[],
            )
            .unwrap();
            let source = Accepted::initial(
                Binding {
                    instance: "example".into(),
                    profile: "default".into(),
                },
                values,
            )
            .unwrap();
            let (bytes, _) = reverse(&source, "example").unwrap();
            check_candidate(&bytes, &source.binding).unwrap();
            let Stored::Format4(projected) =
                Stored::parse(std::str::from_utf8(&bytes).unwrap()).unwrap()
            else {
                panic!("format 4 projection")
            };
            assert_eq!(projected.desktop.appearance.scheme, scheme);
            // This is the pre-S4 compiler's binding invariant: it cannot
            // inject built-in forms into the authored style dictionary.
            let doc = design::parse_design_source(
                design::SourceIdentity::new("format4-projection"),
                &projected.embedded_source,
            )
            .unwrap();
            let family = doc.v1.families.style.as_ref().unwrap();
            assert!(
                family
                    .schemes
                    .values()
                    .all(|name| family.styles.contains_key(name))
            );
            assert_eq!(
                projected.desktop.appearance.style.as_deref(),
                Some("adwaita")
            );
            projected.effective().unwrap();
        }
    }

    #[test]
    fn kept_legacy_candidate_uses_the_targets_upgrade_before_effective_check() {
        let bytes = include_bytes!("../tests/fixtures/before-axes/desktop.conf.mix");
        let binding = Binding {
            instance: "fixture".into(),
            profile: "default".into(),
        };
        check_candidate(bytes, &binding).unwrap();
    }

    fn heavy_source(users: usize) -> Accepted {
        let mut source = Accepted::initial(
            Binding {
                instance: "example".into(),
                profile: "default".into(),
            },
            registry::Values::from([("appearance.scheme".into(), "studio".into())]),
        )
        .unwrap();
        for id in (0..users)
            .map(|n| format!("user-{n}"))
            .chain(["migrate-v2".into(), "downgrade-4".into()])
            .chain((0..store::MAX_MIGRATION_RECEIPTS).map(|n| format!("design-1-2-{n}")))
        {
            source.receipts.push(Receipt {
                operation_id: id,
                request_digest: "a".repeat(64),
                incarnation: source.incarnation.clone(),
                revision: source.revision,
                outcome: Outcome::Changed,
            });
        }
        source.seal().unwrap();
        source.check(&source.binding).unwrap();
        source
    }

    #[test]
    fn downgrade_receipts_obey_the_legacy_total_cap_before_target_proof() {
        for users in [MAX_RECEIPTS - 3, MAX_RECEIPTS - 2, MAX_RECEIPTS] {
            let source = heavy_source(users);
            let bytes = encode(&source).unwrap();
            let (candidate, _) = reverse(&source, std::str::from_utf8(&bytes).unwrap()).unwrap();
            let record: Record =
                strict::from_str(std::str::from_utf8(&candidate).unwrap()).unwrap();
            assert!(
                record.receipts.len() <= MAX_RECEIPTS,
                "downgrade total receipt cap violated"
            );
            assert_eq!(record.receipts.len(), MAX_RECEIPTS);
            let dropped_users = (users + 2).saturating_sub(MAX_RECEIPTS);
            assert_eq!(
                record.receipts[..users + 2 - dropped_users],
                source.receipts[dropped_users..users + 2]
            );
            if users + 2 < MAX_RECEIPTS {
                assert_eq!(record.receipts.last().unwrap().operation_id, RECEIPT);
            } else {
                assert!(!record.receipts.iter().any(|r| r.operation_id == RECEIPT));
            }
            let root = tempfile::tempdir().unwrap();
            for name in [PRIMARY, BACKUP] {
                std::fs::write(root.path().join(name), &bytes).unwrap();
            }
            downgrade(root.path(), &source.binding, 4, false, |stage, binding| {
                for name in [PRIMARY, BACKUP] {
                    let staged: Record =
                        strict::from_str(&std::fs::read_to_string(stage.join(name))?)?;
                    assert!(
                        staged.receipts.len() <= MAX_RECEIPTS,
                        "staged legacy total receipt cap violated"
                    );
                    staged.check(binding)?;
                    staged.effective()?;
                }
                Ok(())
            })
            .unwrap();
            assert_eq!(std::fs::read(root.path().join(KEPT5)).unwrap(), bytes);
            assert_eq!(
                std::fs::read(root.path().join(KEPT5_PREVIOUS)).unwrap(),
                bytes
            );
        }
        let mut users = heavy_source(MAX_RECEIPTS).receipts[..MAX_RECEIPTS].to_vec();
        users.push(Receipt {
            operation_id: "latest-user".into(),
            ..users[0].clone()
        });
        trim_legacy_receipts(&mut users);
        assert_eq!(users[0].operation_id, "user-1");
        assert_eq!(users.last().unwrap().operation_id, "latest-user");
    }

    #[test]
    fn incompatible_kept_candidate_is_refused_before_staging() {
        let source = heavy_source(MAX_RECEIPTS);
        let (candidate, _) = reverse(&source, "example").unwrap();
        let mut record: Record =
            strict::from_str(std::str::from_utf8(&candidate).unwrap()).unwrap();
        record.receipts.push(Receipt {
            operation_id: "format-historical".into(),
            ..source.receipts[0].clone()
        });
        record.seal().unwrap();
        let root = tempfile::tempdir().unwrap();
        let bytes = encode(&source).unwrap();
        std::fs::write(root.path().join(PRIMARY), &bytes).unwrap();
        std::fs::write(root.path().join(KEPT), encode(&record).unwrap()).unwrap();
        let error = downgrade(root.path(), &source.binding, 4, true, |_, _| {
            panic!("must not stage target proof")
        })
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("before staging") && error.contains("total receipt limit"),
            "{error}"
        );
        assert!(!root.path().join(STAGE).exists());
        assert_eq!(std::fs::read(root.path().join(PRIMARY)).unwrap(), bytes);
    }
}
