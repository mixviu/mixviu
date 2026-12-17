// SPDX-License-Identifier: MIT OR Apache-2.0
//! Local panic evidence; only its metadata envelope crosses the Bus next launch.
use serde_json::{Value, json};
use std::{
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Once,
        atomic::{AtomicI64, Ordering},
    },
};

fn directory(app: &str) -> Option<PathBuf> {
    if app.is_empty()
        || !app
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        || app == "."
        || app == ".."
    {
        return None;
    }
    Some(
        paths::try_root(paths::Root::Var)
            .ok()?
            .join("apps")
            .join(app)
            .join("crashes"),
    )
}

fn sanitise_hostname(hostname: &str) -> String {
    let node: String = hostname
        .trim()
        .chars()
        .take(255)
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    if node.is_empty() {
        "unknown".into()
    } else {
        node
    }
}

fn record(app: &str, hostname: &str, trace: String) -> Value {
    let now = datetime::Utc::now();
    let seq = next_sequence(now.timestamp_micros());
    json!({"message":"<redacted>","backtrace":trace,
        "row":{"ts_utc":now.to_rfc3339(),
            "node":sanitise_hostname(hostname),
            "source":app,"seq":seq,"kind":"crash",
            "class":"operator","ref":null,"data":{"pid":std::process::id()}}})
}

fn next_sequence(now: i64) -> i64 {
    static LAST: AtomicI64 = AtomicI64::new(0);
    let previous = LAST
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |last| {
            Some(now.max(last + 1))
        })
        .expect("sequence update always supplies a value");
    now.max(previous + 1)
}

pub fn install(app: &str) {
    static INSTALL: Once = Once::new();
    let dir = directory(app);
    let app = app.to_owned();
    INSTALL.call_once(move || {
        // Do not chain the default hook: it prints the unredacted panic payload.
        std::panic::set_hook(Box::new(move |_| {
            if let Some(dir) = &dir {
                let hostname = std::fs::read_to_string("/etc/hostname").unwrap_or_default();
                let _ = save(
                    dir,
                    &record(
                        &app,
                        &hostname,
                        std::backtrace::Backtrace::force_capture().to_string(),
                    ),
                );
            }
            let _ = writeln!(
                std::io::stderr().lock(),
                "internal error; local crash record requested"
            );
        }));
    });
}

fn make_private(dir: &Path) -> std::io::Result<()> {
    let dir = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir)?;
    if dir.metadata()?.permissions().mode() & 0o7777 != 0o700 {
        dir.set_permissions(std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn save(dir: &Path, value: &Value) -> std::io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    make_private(dir)?;
    let seq = value["row"]["seq"]
        .as_i64()
        .ok_or_else(|| std::io::Error::other("invalid crash record sequence"))?;
    let name = format!("{}-{seq}.pending.json", std::process::id());
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(dir.join(name))?;
    serde_json::to_writer(&mut file, value)?;
    file.sync_all()
}

pub fn pending(app: &str) -> std::collections::VecDeque<(PathBuf, Value)> {
    directory(app)
        .filter(|dir| make_private(dir).is_ok())
        .map(|dir| pending_in(app, &dir))
        .unwrap_or_default()
}

fn pending_in(app: &str, dir: &Path) -> std::collections::VecDeque<(PathBuf, Value)> {
    let mut result = std::collections::VecDeque::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return result;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.to_string_lossy().ends_with(".pending.json") {
            continue;
        }
        // Never project arbitrary log fields or text into disclosure metadata.
        if let Ok(file) = std::fs::File::open(&path)
            && let Ok(value) =
                serde_json::from_reader::<_, Value>(std::io::Read::take(file, 1024 * 1024))
            && let Some(row) = project(app, &value["row"])
        {
            result.push_back((path, row));
        }
    }
    result
        .make_contiguous()
        .sort_by_key(|(_, row)| row["seq"].as_i64().unwrap_or(0));
    result
}

fn project(app: &str, row: &Value) -> Option<Value> {
    if row["source"] != app || row["kind"] != "crash" {
        return None;
    }
    let ts = row["ts_utc"].as_str()?;
    let node = row["node"].as_str()?;
    let seq = row["seq"].as_i64()?;
    let pid = u32::try_from(row["data"]["pid"].as_u64()?).ok()?;
    // Older records can have an empty node if /etc/hostname could not be read.
    if ts.len() > 64
        || datetime::DateTime::parse_from_rfc3339(ts).is_err()
        || (!node.is_empty() && sanitise_hostname(node) != node)
        || seq <= 0
        || pid == 0
    {
        return None;
    }
    Some(
        json!({"ts_utc":ts,"node":node,"source":app,"seq":seq,"kind":"crash",
        "class":"operator","ref":null,"data":{"pid":pid}}),
    )
}

pub fn acknowledged(path: &Path) {
    // Retain the backtrace locally, but stop republishing after a broker ack.
    let _ = std::fs::rename(path, path.with_extension("reported"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_sanitises_hostname_before_projection() {
        let long = "é".repeat(256);
        let capped = "-".repeat(255);
        for (hostname, expected) in [
            ("Desk-1_test.example", "Desk-1_test.example"),
            ("  desk name\n", "desk-name"),
            ("café.example\n", "caf-.example"),
            ("desk.example\n", "desk.example"),
            ("", "unknown"),
            (" \t\n", "unknown"),
            (long.as_str(), capped.as_str()),
        ] {
            let value = record("example", hostname, String::new());
            assert_eq!(value["row"]["node"], expected);
            assert_eq!(project("example", &value["row"]).unwrap(), value["row"]);
        }
        let mut legacy = record("example", "", String::new());
        legacy["row"]["node"] = json!("");
        assert_eq!(project("example", &legacy["row"]).unwrap(), legacy["row"]);
    }

    #[test]
    fn panic_payload_is_never_recorded_or_disclosed() {
        let value = record("example", "desk.example", "example::handler\n".into());
        assert_eq!(value["message"], "<redacted>");
        assert_eq!(value["row"]["kind"], "crash");
        assert!(value["row"].get("backtrace").is_none());
        assert_eq!(value["row"]["data"].as_object().unwrap().len(), 1);
    }

    #[test]
    fn restart_reports_only_metadata_and_ack_retains_local_evidence() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut value = record("example", "desk.example", "private backtrace".into());
        value["row"]["data"]["text"] = json!("private document");
        save(dir.path(), &value).unwrap();
        assert_eq!(
            dir.path().metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
        let pending = pending_in("example", dir.path());
        assert_eq!(pending.len(), 1);
        let (path, row) = &pending[0];
        let wire = row.to_string();
        assert!(!wire.contains("private"));
        assert_eq!(row["data"].as_object().unwrap().len(), 1);
        assert!(pending_in("other-app", dir.path()).is_empty());
        assert_eq!(pending_in("example", dir.path()).len(), 1, "no ack, retry");
        acknowledged(path);
        assert!(pending_in("example", dir.path()).is_empty());
        assert!(
            std::fs::read_to_string(path.with_extension("reported"))
                .unwrap()
                .contains("private backtrace")
        );
        assert_eq!(
            std::fs::metadata(path.with_extension("reported"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test]
    fn pending_records_with_invalid_metadata_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let value = record("example", "desk.example", String::new());
        save(dir.path(), &value).unwrap();
        let invalid = [
            ("/row/ts_utc", json!({"text":"user text"})),
            ("/row/ts_utc", json!("x".repeat(65))),
            ("/row/ts_utc", json!("invalid timestamp")),
            ("/row/node", json!(["desk"])),
            ("/row/node", json!("a".repeat(256))),
            ("/row/node", json!("desk\ncontrol")),
            ("/row/seq", json!("1")),
            ("/row/seq", json!(1.5)),
            ("/row/data/pid", json!({"pid":1})),
            ("/row/data/pid", json!(u64::MAX)),
        ];
        for (i, (field, bad)) in invalid.into_iter().enumerate() {
            let mut corrupt = value.clone();
            *corrupt.pointer_mut(field).unwrap() = bad;
            std::fs::write(
                dir.path().join(format!("invalid-{i}.pending.json")),
                corrupt.to_string(),
            )
            .unwrap();
        }
        let pending = pending_in("example", dir.path());
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].1, value["row"]);
    }

    #[test]
    fn concurrent_records_get_distinct_sequences_and_files() {
        let dir = tempfile::tempdir().unwrap();
        let timestamp = datetime::Utc::now().timestamp_micros();
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    let mut value = record("example", "desk.example", String::new());
                    barrier.wait();
                    value["row"]["seq"] = json!(next_sequence(timestamp));
                    save(dir.path(), &value).unwrap();
                });
            }
        });
        let records = pending_in("example", dir.path());
        assert_eq!(records.len(), 8);
        let sequences: Vec<_> = records
            .iter()
            .map(|(_, row)| row["seq"].as_i64().unwrap())
            .collect();
        assert!(sequences.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn installed_hook_redacts_panics_even_without_a_valid_app_id() {
        const APP: &str = "VIU_CRASH_HOOK_TEST_APP";
        const PAYLOAD: &str = "private panic payload marker";
        if let Ok(app) = std::env::var(APP) {
            install(&app);
            assert!(std::panic::catch_unwind(|| panic!("{PAYLOAD}")).is_err());
            return;
        }
        for app in ["example", "../invalid"] {
            let dir = tempfile::tempdir().unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "app_crash::tests::installed_hook_redacts_panics_even_without_a_valid_app_id",
                    "--nocapture",
                ])
                .env(APP, app)
                .env("MIX_VAR", dir.path())
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{stderr}");
            assert!(stderr.contains("internal error"), "{stderr}");
            assert!(!stderr.contains(PAYLOAD), "{stderr}");
            let crashes = dir.path().join("apps/example/crashes");
            if app == "example" {
                let pending = pending_in(app, &crashes);
                assert_eq!(pending.len(), 1);
                let value: Value =
                    serde_json::from_slice(&std::fs::read(&pending[0].0).unwrap()).unwrap();
                assert_eq!(value["message"], "<redacted>");
                assert!(
                    value["backtrace"]
                        .as_str()
                        .is_some_and(|trace| !trace.is_empty())
                );
                assert!(!value.to_string().contains(PAYLOAD));
            } else {
                assert!(!dir.path().join("apps").exists());
                assert!(!dir.path().join("invalid").exists());
            }
        }
    }
}
