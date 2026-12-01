// SPDX-License-Identifier: MIT OR Apache-2.0
//! Profile inspection without a writer, recovery or persistent evidence.
use super::*;
use serde_json::json;

/// Exit codes: ready=0, needs_open=2, fenced=3, missing=4.
pub fn exit_code(report: &Value) -> i32 {
    match report["verdict"].as_str() {
        Some("ready") => 0,
        Some("needs_open") => 2,
        Some("missing") => 4,
        _ => 3,
    }
}

/// Inspect primary and backup independently. A missing primary is never
/// considered ready merely because recovery material is available.
pub fn inspect(root: &Path, binding: &Binding) -> anyhow::Result<Value> {
    let directory = match open_directory(root) {
        Ok(directory) => Some(directory),
        Err(e) if not_found(&e) => None,
        Err(e) => return Err(e),
    };
    let primary = record(directory.as_ref(), PRIMARY, binding);
    let backup = record(directory.as_ref(), BACKUP, binding);
    Ok(json!({
        "binary": {"format": FORMAT,
            "interpretation_revision": crate::design_transition::revision(),
            "registry_version": registry::REGISTRY_VERSION},
        "verdict": primary["verdict"], "primary": primary, "backup": backup
    }))
}

fn not_found(e: &anyhow::Error) -> bool {
    e.downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

fn record(directory: Option<&File>, name: &str, binding: &Binding) -> Value {
    let mut report = json!({"present": false, "format": null,
        "interpretation_revision": null, "registry_version": null,
        "binding": null, "incarnation": null, "revision": null,
        "content_check": null, "can_open": false, "verdict": "missing"});
    let Some(directory) = directory else {
        return report;
    };
    let file = match open_in(directory, name, libc::O_RDONLY) {
        Ok(file) => file,
        Err(e) if not_found(&e) => return report,
        Err(e) => {
            report["present"] = Value::Null;
            report["verdict"] = json!("fenced");
            report["error"] = json!(e.to_string());
            return report;
        }
    };
    report["present"] = json!(true);
    report["verdict"] = json!("fenced");
    let checked = (|| -> anyhow::Result<()> {
        let text = String::from_utf8(read_bytes(file)?)?;
        let fields: Value = integral(strict::from_str(&text)?);
        for key in [
            "format",
            "interpretation_revision",
            "registry_version",
            "binding",
            "incarnation",
            "revision",
        ] {
            report[key] = fields[key].clone();
        }
        // Legacy records have no interpretation revision or registry header;
        // null means absent, rather than claiming a sealed version.
        let stored = Stored::parse_record(&text)?;
        let content = match &stored {
            Stored::Current(r) => r.check_content(binding),
            Stored::Format4(r) => r.check(binding),
        };
        report["content_check"] = json!(content.is_ok());
        content?;
        header_fence(&text)?;
        stored.check(binding)?;
        let needs_open = stored.needs_migration();
        stored.servable(&text)?;
        report["can_open"] = json!(true);
        report["verdict"] = json!(if needs_open { "needs_open" } else { "ready" });
        Ok(())
    })();
    if let Err(e) = checked {
        report["error"] = json!(e.to_string());
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::time::SystemTime;

    fn snapshot(root: &Path) -> BTreeMap<PathBuf, (Vec<u8>, SystemTime)> {
        std::fs::read_dir(root)
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                let metadata = std::fs::metadata(&path).unwrap();
                (
                    path.clone(),
                    (std::fs::read(path).unwrap(), metadata.modified().unwrap()),
                )
            })
            .collect()
    }

    fn prove(root: &Path, binding: &Binding, verdict: &str, code: i32) -> Value {
        let before = snapshot(root);
        let report = inspect(root, binding).unwrap();
        assert_eq!(
            snapshot(root),
            before,
            "status changed file set, bytes or mtime"
        );
        assert!(!root.join(LOCK).exists(), "status created writer.lock");
        assert_eq!(report["verdict"], verdict, "{report}");
        assert_eq!(exit_code(&report), code);
        report
    }

    #[test]
    fn status_read_only_proof() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let binding = Binding {
            instance: "example".into(),
            profile: "default".into(),
        };
        prove(root, &binding, "missing", 4);
        let mut accepted = crate::test_design::fixture();
        let write = |record: &Accepted| {
            std::fs::write(root.join(PRIMARY), encode(record).unwrap()).unwrap()
        };
        write(&accepted);
        let report = prove(root, &binding, "ready", 0);
        assert_eq!(report["primary"]["interpretation_revision"], 1);
        assert_eq!(report["primary"]["content_check"], true);
        assert_eq!(report["backup"]["present"], false);
        crate::test_design::revision_two(|| {
            prove(root, &binding, "needs_open", 2);
        });
        accepted.format = 5;
        accepted.registry_version = 2;
        accepted.seal().unwrap();
        write(&accepted);
        prove(root, &binding, "needs_open", 2);
        crate::test_design::revision_two(|| {
            let report = prove(root, &binding, "fenced", 3);
            assert!(
                report["primary"]["error"]
                    .as_str()
                    .unwrap()
                    .contains(BRIDGE_RELEASE)
            );
            assert_eq!(report["primary"]["content_check"], true);
        });
        accepted.format = FORMAT;
        accepted.registry_version = registry::REGISTRY_VERSION;
        accepted.interpretation_revision = 2;
        accepted.seal().unwrap();
        write(&accepted);
        prove(root, &binding, "fenced", 3);
        std::fs::rename(root.join(PRIMARY), root.join(BACKUP)).unwrap();
        let report = prove(root, &binding, "missing", 4);
        assert_eq!(report["backup"]["present"], true);
        accepted.interpretation_revision = 1;
        accepted.seal().unwrap();
        std::fs::write(root.join(BACKUP), encode(&accepted).unwrap()).unwrap();
        let report = prove(root, &binding, "missing", 4);
        assert_eq!(report["backup"]["can_open"], true);
        write(&accepted);
        accepted.content_digest = "damaged".into();
        write(&accepted);
        let report = prove(root, &binding, "fenced", 3);
        assert_eq!(report["primary"]["content_check"], false);
    }
}
