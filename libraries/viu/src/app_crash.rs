// SPDX-License-Identifier: MIT OR Apache-2.0
//! Local panic evidence; only its metadata envelope crosses the Bus next launch.
use serde_json::{Value, json};
use std::{io::Write, path::PathBuf, sync::Once};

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
        paths::path(paths::Dir::Var)
            .join("apps")
            .join(app)
            .join("crashes"),
    )
}

fn record(app: &str, trace: String) -> Value {
    let now = datetime::Utc::now();
    json!({"message":"<redacted>","backtrace":trace,
        "row":{"ts_utc":now.to_rfc3339(),
            "node":std::fs::read_to_string("/etc/hostname").unwrap_or_default().trim(),
            "source":app,"seq":now.timestamp_micros(),"kind":"crash",
            "class":"operator","ref":null,"data":{"pid":std::process::id()}}})
}

pub fn install(app: &str) {
    static INSTALL: Once = Once::new();
    let Some(dir) = directory(app) else {
        return;
    };
    let app = app.to_owned();
    INSTALL.call_once(move || {
        // Do not chain the default hook: it prints the unredacted panic payload.
        std::panic::set_hook(Box::new(move |_| {
            let _ = save(
                &dir,
                &record(&app, std::backtrace::Backtrace::force_capture().to_string()),
            );
            let _ = writeln!(
                std::io::stderr().lock(),
                "internal error; local crash record requested"
            );
        }));
    });
}

fn save(dir: &std::path::Path, value: &Value) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let name = format!(
        "{}-{}.pending.json",
        std::process::id(),
        datetime::Utc::now().timestamp_micros()
    );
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
        .map(|dir| pending_in(app, &dir))
        .unwrap_or_default()
}

fn pending_in(app: &str, dir: &std::path::Path) -> std::collections::VecDeque<(PathBuf, Value)> {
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
            && value["row"]["source"] == app
            && value["row"]["kind"] == "crash"
        {
            let row = &value["row"];
            result.push_back((
                path,
                json!({"ts_utc":row["ts_utc"],"node":row["node"],
                "source":app,"seq":row["seq"],"kind":"crash","class":"operator",
                "ref":null,"data":{"pid":row["data"]["pid"].as_u64()}}),
            ));
        }
    }
    result
        .make_contiguous()
        .sort_by_key(|(_, row)| row["seq"].as_i64().unwrap_or(0));
    result
}

pub fn acknowledged(path: &std::path::Path) {
    // Retain the backtrace locally, but stop republishing after a broker ack.
    let _ = std::fs::rename(path, path.with_extension("reported"));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn panic_payload_is_never_recorded_or_disclosed() {
        let value = record("example", "example::handler\n".into());
        assert_eq!(value["message"], "<redacted>");
        assert_eq!(value["row"]["kind"], "crash");
        assert!(value["row"].get("backtrace").is_none());
        assert_eq!(value["row"]["data"].as_object().unwrap().len(), 1);
    }

    #[test]
    fn restart_reports_only_metadata_and_ack_retains_local_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let mut value = record("example", "private backtrace".into());
        value["row"]["data"]["text"] = json!("private document");
        save(dir.path(), &value).unwrap();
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
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(path.with_extension("reported"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}
