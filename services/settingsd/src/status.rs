// SPDX-License-Identifier: MIT OR Apache-2.0
//! Profile inspection without a writer, recovery or persistent evidence.
use super::*;
use serde_json::json;

/// Exit codes: ready=0, error=1, needs_open=2, fenced=3, missing=4.
pub fn exit_code(report: &Value) -> i32 {
    match report["verdict"].as_str() {
        Some("ready") => 0,
        Some("error") => 1,
        Some("needs_open") => 2,
        Some("fenced") => 3,
        Some("missing") => 4,
        _ => 1,
    }
}

/// Inspect primary and backup independently. A missing primary is never
/// considered ready merely because recovery material is available.
pub fn inspect(root: &Path, binding: &Binding) -> anyhow::Result<Value> {
    let directory = open_directory(root)
        .map_err(|e| anyhow::anyhow!("cannot access profile root {}: {e}", root.display()))?;
    let primary = record(&directory, PRIMARY, binding);
    let backup = record(&directory, BACKUP, binding);
    // Either I/O failure leaves the profile incompletely inspected, even
    // when the other record has a definite verdict.
    let verdict = if primary["verdict"] == "error" || backup["verdict"] == "error" {
        json!("error")
    } else {
        primary["verdict"].clone()
    };
    Ok(json!({
        "binary": {"format": FORMAT,
            "interpretation_revision": crate::design_transition::revision(),
            "registry_version": registry::REGISTRY_VERSION},
        "verdict": verdict, "primary": primary, "backup": backup
    }))
}

fn not_found(e: &anyhow::Error) -> bool {
    e.downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

fn failure_verdict(error: &anyhow::Error) -> &'static str {
    if error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.raw_os_error() != Some(libc::ELOOP))
    {
        "error"
    } else {
        "fenced"
    }
}

// Thread-local fault injection exercises the real reporting path as root too;
// no environment switch or hook exists in production builds.
#[cfg(test)]
thread_local! {
    static IO_FAILURE: std::cell::Cell<Option<(&'static str, &'static str, i32)>> = const { std::cell::Cell::new(None) };
}
#[cfg(test)]
fn injected_io(name: &str, stage: &str) -> anyhow::Result<()> {
    if let Some((file, point, errno)) = IO_FAILURE.with(|fault| fault.get())
        && file == name
        && point == stage
    {
        return Err(std::io::Error::from_raw_os_error(errno).into());
    }
    Ok(())
}

fn record(directory: &File, name: &str, binding: &Binding) -> Value {
    let mut report = json!({"present": false, "format": null,
        "interpretation_revision": null, "registry_version": null,
        "binding": null, "incarnation": null, "revision": null,
        "content_check": null, "can_open": false, "verdict": "missing"});
    let opened = (|| {
        #[cfg(test)]
        injected_io(name, "open")?;
        open_in(directory, name, libc::O_RDONLY)
    })();
    let file = match opened {
        Ok(file) => file,
        Err(e) if not_found(&e) => return report,
        Err(e) => {
            report["present"] = Value::Null;
            report["verdict"] = json!(failure_verdict(&e));
            report["error"] = json!(e.to_string());
            return report;
        }
    };
    report["present"] = json!(true);
    report["verdict"] = json!("fenced");
    let checked = (|| -> anyhow::Result<()> {
        #[cfg(test)]
        injected_io(name, "read")?;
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
        report["verdict"] = json!(failure_verdict(&e));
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
                let metadata = std::fs::symlink_metadata(&path).unwrap();
                let bytes = if metadata.is_symlink() {
                    std::fs::read_link(&path)
                        .unwrap()
                        .as_os_str()
                        .as_encoded_bytes()
                        .to_vec()
                } else {
                    std::fs::read(&path).unwrap()
                };
                (path.clone(), (bytes, metadata.modified().unwrap()))
            })
            .collect()
    }

    fn prove(root: &Path, binding: &Binding, verdict: &str, code: i32) -> Value {
        let before = snapshot(root);
        let root_mtime = std::fs::metadata(root).unwrap().modified().unwrap();
        let report = inspect(root, binding).unwrap();
        assert_eq!(
            snapshot(root),
            before,
            "status changed file set, bytes or mtime"
        );
        assert_eq!(
            std::fs::metadata(root).unwrap().modified().unwrap(),
            root_mtime,
            "status changed root directory mtime"
        );
        assert!(!root.join(LOCK).exists(), "status created writer.lock");
        assert_eq!(
            report["verdict"], verdict,
            "status verdict differs: {report}"
        );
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
        let mut accepted = crate::test_design::current_fixture();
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
        accepted = crate::test_design::fixture();
        accepted.format = 5;
        accepted.registry_version = 2;
        accepted.effective_digest = settings::digest(&accepted.resolve().unwrap().0).unwrap();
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
        // Future-header controls need genuinely current values, not legacy
        // values merely relabelled with the new registry version.
        accepted = crate::test_design::current_fixture();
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
        assert_eq!(report["backup"]["can_open"], true, "{report}");
        write(&accepted);
        accepted.content_digest = "damaged".into();
        write(&accepted);
        let report = prove(root, &binding, "fenced", 3);
        assert_eq!(report["primary"]["content_check"], false);
    }

    #[test]
    fn status_invalid_records_and_backup_are_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let accepted = crate::test_design::current_fixture();
        let binding = &accepted.binding;
        let primary = root.join(PRIMARY);
        let target = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(target.path(), encode(&accepted).unwrap()).unwrap();
        let target_before = (
            std::fs::read(target.path()).unwrap(),
            target.as_file().metadata().unwrap().modified().unwrap(),
        );
        std::os::unix::fs::symlink(target.path(), &primary).unwrap();
        let report = prove(root, binding, "fenced", 3);
        assert_eq!(
            report["primary"]["format"],
            Value::Null,
            "symlink must not be followed"
        );
        assert_eq!(
            (
                std::fs::read(target.path()).unwrap(),
                target.as_file().metadata().unwrap().modified().unwrap()
            ),
            target_before
        );
        std::fs::remove_file(&primary).unwrap();
        std::fs::write(&primary, vec![b' '; MAX_STORE_BYTES as usize + 1]).unwrap();
        let report = prove(root, binding, "fenced", 3);
        assert!(
            report["primary"]["error"]
                .as_str()
                .unwrap()
                .contains("limit exceeded")
        );
        std::fs::write(&primary, [0xff]).unwrap();
        let report = prove(root, binding, "fenced", 3);
        assert!(
            report["primary"]["error"]
                .as_str()
                .unwrap()
                .contains("utf-8")
        );
        std::fs::write(&primary, encode(&accepted).unwrap()).unwrap();
        std::fs::write(root.join(BACKUP), "broken").unwrap();
        let report = prove(root, binding, "ready", 0);
        assert_eq!(report["backup"]["present"], true);
        assert_eq!(report["backup"]["verdict"], "fenced");
        assert_eq!(report["backup"]["can_open"], false);
        assert!(report["backup"]["error"].is_string());
        assert_eq!(exit_code(&json!({"verdict":"unknown"})), 1);
        assert_eq!(exit_code(&json!({})), 1);
    }

    #[test]
    fn status_io_errors_are_not_verdicts() {
        let dir = tempfile::tempdir().unwrap();
        let accepted = crate::test_design::current_fixture();
        for name in [PRIMARY, BACKUP] {
            std::fs::write(dir.path().join(name), encode(&accepted).unwrap()).unwrap();
        }
        struct ClearFault;
        impl Drop for ClearFault {
            fn drop(&mut self) {
                IO_FAILURE.with(|fault| fault.set(None));
            }
        }
        let _clear = ClearFault;
        for name in [PRIMARY, BACKUP] {
            for stage in ["open", "read"] {
                for errno in [
                    libc::EACCES,
                    libc::EPERM,
                    libc::EMFILE,
                    libc::EIO,
                    libc::ELOOP,
                ] {
                    IO_FAILURE.with(|fault| fault.set(Some((name, stage, errno))));
                    let verdict = if errno == libc::ELOOP {
                        "fenced"
                    } else {
                        "error"
                    };
                    let overall = if errno == libc::ELOOP && name == BACKUP {
                        "ready"
                    } else {
                        verdict
                    };
                    let code = if overall == "ready" {
                        0
                    } else if overall == "fenced" {
                        3
                    } else {
                        1
                    };
                    let report = prove(dir.path(), &accepted.binding, overall, code);
                    let (failed, other) = if name == PRIMARY {
                        ("primary", "backup")
                    } else {
                        ("backup", "primary")
                    };
                    assert_eq!(
                        report[failed]["verdict"], verdict,
                        "I/O is not a fenced verdict: {report}"
                    );
                    assert_eq!(report[failed]["can_open"], false);
                    assert!(
                        report[failed]["error"]
                            .as_str()
                            .unwrap()
                            .contains(&std::io::Error::from_raw_os_error(errno).to_string())
                    );
                    assert_eq!(
                        report[failed]["present"],
                        if stage == "open" {
                            Value::Null
                        } else {
                            json!(true)
                        }
                    );
                    assert_eq!(report[other]["verdict"], "ready");
                }
            }
        }
        IO_FAILURE.with(|fault| fault.set(None));
    }
}
