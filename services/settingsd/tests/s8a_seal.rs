// SPDX-License-Identifier: MIT OR Apache-2.0
//! Revision-1 stores keep their main interpretation across the S8a rename.
use serde_json::json;
use settings::{Binding, digest, registry::Values};
use settingsd::store::{Accepted, Store};

const BEFORE: &str = include_str!("fixtures/2026-12-12-before-s8a.theme.conf.mix");

#[test]
fn main_sealed_store_seeds_twice_without_rewriting() {
    for scheme in ["ocean", "crimson", "stone", "forest", "sunset", "mono"] {
        for mode in ["dark", "light"] {
            let dir = tempfile::tempdir().unwrap();
            let binding = Binding {
                instance: "example".into(),
                profile: "default".into(),
            };
            let values = Values::from([
                ("appearance.scheme".into(), json!(scheme)),
                ("appearance.mode".into(), json!(mode)),
            ]);
            let mut record = Accepted::initial(binding.clone(), values.clone()).unwrap();
            record.embedded_source = BEFORE.into();
            // Main's registry-7 view selects Adwaita unconditionally. The
            // historical resolver retains that compiler selection and wire
            // spelling, without depending on today's house-form view.
            let mut historical = values;
            historical.insert("appearance.style".into(), json!("adwaita"));
            record.effective_map =
                settings::resolve::values::resolve_historical(&historical, BEFORE).unwrap();
            record.effective_digest = digest(&record.effective_map).unwrap();
            record.interpretation_revision = 1;
            record.seal().unwrap();
            let original = strict::to_string_pretty(&record).unwrap();
            std::fs::write(dir.path().join("desktop.conf.mix"), &original).unwrap();
            for _ in 0..2 {
                let output = std::process::Command::new(env!("CARGO_BIN_EXE_settingsd"))
                    .args(["seed", "--instance", "example", "--root"])
                    .arg(dir.path())
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{scheme}/{mode}: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                let (store, accepted) = Store::open(dir.path(), &binding).unwrap();
                assert!(!store.migrated);
                assert_eq!(accepted.effective().unwrap(), record.effective_map);
                assert_eq!(
                    std::fs::read_to_string(dir.path().join("desktop.conf.mix")).unwrap(),
                    original
                );
                drop(store);
            }
        }
    }
}
