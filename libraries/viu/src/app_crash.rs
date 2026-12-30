// SPDX-License-Identifier: MIT OR Apache-2.0
//! Local panic evidence; only its metadata envelope crosses the Bus next launch.
use serde_json::{Value, json};
use std::{
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Mutex, Once,
        atomic::{AtomicI64, Ordering},
    },
    time::{Duration, Instant},
};

/// A panic that repeats, such as a handler that fails on every tick, is
/// recorded once in this time. The clock is monotonic: setting the date
/// neither repeats a record nor holds one back.
const REPEAT: Duration = Duration::from_secs(60);
/// Places remembered at once. Past this the oldest is forgotten, and recorded
/// again if it comes back: better than losing a panic at a new place.
const PLACES: usize = 32;
/// Longest file path that a row may name.
const PATH_MAX: usize = 200;

/// Where a panic happened and how it got there, to compare with the next one.
/// It stays in the local record; a row holds `public_place` at most. The calls
/// are part of it, so a caught panic does not hide one at the same line that
/// came another way and ended the app. The thread is not: a job that starts a
/// new one each time would never repeat, and a worker already differs from the
/// main thread by its calls.
#[derive(PartialEq)]
struct Place {
    at: Option<String>,
    trace: String,
}

/// The places recorded lately, oldest first.
#[derive(Default)]
struct Recent(Vec<(Place, Instant)>);

impl Recent {
    /// True unless this panic was recorded within the last minute.
    fn due(&self, place: &Place, now: Instant) -> bool {
        !self
            .0
            .iter()
            .any(|(p, at)| p == place && now.saturating_duration_since(*at) < REPEAT)
    }
    /// Counts from a record that is safely on disk. Until then every panic
    /// there is due: threads that fail at once may each record it, but none is
    /// lost to a save that fails or never finishes.
    fn saved(&mut self, place: Place, now: Instant) {
        self.0.retain(|(p, _)| *p != place);
        if self.0.len() == PLACES {
            self.0.remove(0);
        }
        self.0.push((place, now));
    }
}

/// The place as other programs may see it: our own source, which the compiler
/// names by a relative path, and the standard library from its crate on. Any
/// other path, such as a dependency's, starts with folders of the machine that
/// built the program, and nothing in it says for certain where those end. It
/// has no public place.
fn public_place(at: &str) -> Option<String> {
    let at = match at.strip_prefix("/rustc/") {
        Some(rest) => {
            let (hash, file) = rest.split_once('/')?;
            if hash.len() != 40 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            file.strip_prefix("library/")?
        }
        None => at,
    };
    is_public_place(at).then(|| at.to_owned())
}

/// True for `file.rs:line:column` with a plain relative path. Checked again
/// when the record is read, so that a changed one can't carry other text.
fn is_public_place(at: &str) -> bool {
    let mut parts = at.rsplitn(3, ':');
    let number = |part: Option<&str>| part.is_some_and(|n| n.parse::<u32>().is_ok());
    number(parts.next())
        && number(parts.next())
        && parts.next().is_some_and(|file| {
            file.len() <= PATH_MAX
                && file.ends_with(".rs")
                && file.split('/').all(|part| !part.is_empty() && part != "..")
                && file
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.+/".contains(&b))
        })
}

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

fn record(app: &str, hostname: &str, place: &Place) -> Value {
    let now = datetime::Utc::now();
    let seq = next_sequence(now.timestamp_micros());
    let mut data = json!({"pid":std::process::id()});
    if let Some(at) = place.at.as_deref().and_then(public_place) {
        data["at"] = json!(at);
    }
    json!({"message":"<redacted>","at":place.at,"backtrace":place.trace,
        "row":{"ts_utc":now.to_rfc3339(),
            "node":sanitise_hostname(hostname),
            "source":app,"seq":seq,"kind":"crash",
            "class":"operator","ref":null,"data":data}})
}

fn next_sequence(now: i64) -> i64 {
    static LAST: AtomicI64 = AtomicI64::new(0);
    let previous = LAST
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |last| {
            Some(now.max(last + 1))
        })
        .expect("sequence update always supplies a value");
    now.max(previous + 1)
}

pub fn install(app: &str) {
    static INSTALL: Once = Once::new();
    static RECENT: Mutex<Recent> = Mutex::new(Recent(Vec::new()));
    let dir = directory(app);
    let app = app.to_owned();
    INSTALL.call_once(move || {
        // Do not chain the default hook: it prints the unredacted panic payload.
        std::panic::set_hook(Box::new(move |info| {
            let place = Place {
                at: info.location().map(ToString::to_string),
                trace: std::backtrace::Backtrace::force_capture().to_string(),
            };
            let recent = || RECENT.lock().unwrap_or_else(|e| e.into_inner());
            if !recent().due(&place, Instant::now()) {
                return;
            }
            let saved = dir.as_ref().is_some_and(|dir| {
                let hostname = std::fs::read_to_string("/etc/hostname").unwrap_or_default();
                save(dir, &record(&app, &hostname, &place)).is_ok()
            });
            if saved {
                recent().saved(place, Instant::now());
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
    let mut data = json!({"pid":pid});
    // Older records have none, nor has a path without a public place.
    let at = &row["data"]["at"];
    if !at.is_null() {
        data["at"] = json!(at.as_str().filter(|at| is_public_place(at))?);
    }
    Some(
        json!({"ts_utc":ts,"node":node,"source":app,"seq":seq,"kind":"crash",
        "class":"operator","ref":null,"data":data}),
    )
}

pub fn acknowledged(path: &Path) {
    // Retain the backtrace locally, but stop republishing after a broker ack.
    let _ = std::fs::rename(path, path.with_extension("reported"));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unplaced(trace: &str) -> Place {
        Place {
            at: None,
            trace: trace.into(),
        }
    }

    #[test]
    fn a_row_names_known_source_and_the_local_record_the_full_place() {
        let longest = format!("{}.rs", "a".repeat(PATH_MAX - 3));
        let too_long = format!("a{longest}");
        for (file, public) in [
            ("libraries/viu/src/run.rs", Some("libraries/viu/src/run.rs")),
            (
                "/home/user/.cargo/registry/src/index.crates.io-1949/taffy-0.15.1/src/compute/src/mod.rs",
                None,
            ),
            (
                "/home/user/.cargo/git/checkouts/rio-0db7/932c1a7/corcovado/src/sys/dlsym.rs",
                None,
            ),
            (
                "/rustc/20ddd01716a87c0fcf06ae4752d85a4abc15bcdf/library/core/src/option.rs",
                Some("core/src/option.rs"),
            ),
            (
                "/rustc/20ddd01716a87c0fcf06ae4752d85a4abc15bcdf/user/library/private.rs",
                None,
            ),
            ("/rustc/user/library/private.rs", None),
            (
                "/home/user/.rustup/toolchains/stable/lib/rustlib/src/rust/library/alloc/src/vec/mod.rs",
                None,
            ),
            (longest.as_str(), Some(longest.as_str())),
            (too_long.as_str(), None),
            ("/home/user/src/private-client/secret.rs", None),
            ("/home/user/rustc/1/library/private.rs", None),
            ("../private/src/lib.rs", None),
            ("libraries/a private name.rs", None),
            ("", None),
        ] {
            let at = format!("{file}:12:5");
            let place = Place {
                at: Some(at.clone()),
                ..unplaced("")
            };
            let value = record("example", "desk.example", &place);
            assert_eq!(value["at"], at);
            let row = project("example", &value["row"]).unwrap();
            assert_eq!(row, value["row"]);
            let public = public.map(|file| format!("{file}:12:5"));
            assert_eq!(row["data"]["at"].as_str(), public.as_deref());
        }
    }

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
            let value = record("example", hostname, &unplaced(""));
            assert_eq!(value["row"]["node"], expected);
            assert_eq!(project("example", &value["row"]).unwrap(), value["row"]);
        }
        let mut legacy = record("example", "", &unplaced(""));
        legacy["row"]["node"] = json!("");
        assert_eq!(project("example", &legacy["row"]).unwrap(), legacy["row"]);
    }

    #[test]
    fn panic_payload_is_never_recorded_or_disclosed() {
        let value = record("example", "desk.example", &unplaced("example::handler\n"));
        assert_eq!(value["message"], "<redacted>");
        assert_eq!(value["row"]["kind"], "crash");
        assert!(value["row"].get("backtrace").is_none());
        assert_eq!(value["row"]["data"].as_object().unwrap().len(), 1);
    }

    #[test]
    fn restart_reports_only_metadata_and_ack_retains_local_evidence() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut value = record("example", "desk.example", &unplaced("private backtrace"));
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
        let value = record("example", "desk.example", &unplaced(""));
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
            ("/row/data", json!({"pid":1,"at":"a private note:1:1"})),
            ("/row/data", json!({"pid":1,"at":"/home/user/src/a.rs:1:1"})),
            ("/row/data", json!({"pid":1,"at":"src/a.rs"})),
            ("/row/data", json!({"pid":1,"at":"src/a.rs:private:1"})),
            ("/row/data", json!({"pid":1,"at":"src/a.rs:1:4294967296"})),
            ("/row/data", json!({"pid":1,"at":"src/a.rs:4294967296:1"})),
            ("/row/data", json!({"pid":1,"at":"notes/private.txt:1:1"})),
            ("/row/data", json!({"pid":1,"at":["src/a.rs:1:1"]})),
            (
                "/row/data",
                json!({"pid":1,"at":format!("{}.rs:1:1", "a".repeat(PATH_MAX))}),
            ),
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
                    let mut value = record("example", "desk.example", &unplaced(""));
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
    fn a_repeating_panic_is_due_once_a_minute() {
        let place = |line: u32| Place {
            at: Some(format!("handler.rs:{line}:1")),
            trace: "called from a timer".into(),
        };
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut recent = Recent::default();
        // Due until a record is saved, however often it is asked.
        assert!(recent.due(&place(1), start));
        assert!(recent.due(&place(1), start));
        recent.saved(place(1), start);
        assert!(!recent.due(&place(1), start));
        assert!(!recent.due(&place(1), at(59)));
        // Another place has its own minute.
        assert!(recent.due(&place(2), at(1)));
        // So has the same line reached by other calls.
        let other = Place {
            trace: "called from a button".into(),
            ..place(1)
        };
        assert!(recent.due(&other, at(1)));
        recent.saved(place(2), at(1));
        assert!(!recent.due(&place(1), at(59)));
        // The next minute counts from the new record.
        assert!(recent.due(&place(1), at(60)));
        recent.saved(place(1), at(61));
        assert!(!recent.due(&place(1), at(120)));
        assert!(recent.due(&place(1), at(121)));
        for line in 10..110 {
            recent.saved(place(line), at(121));
        }
        assert_eq!(recent.0.len(), PLACES);
        assert!(!recent.due(&place(109), at(122)));
        assert!(recent.due(&place(10), at(122)));
    }

    #[test]
    fn installed_hook_redacts_panics_even_without_a_valid_app_id() {
        const APP: &str = "VIU_CRASH_HOOK_TEST_APP";
        const PAYLOAD: &str = "private panic payload marker";
        if let Ok(app) = std::env::var(APP) {
            install(&app);
            #[inline(never)]
            fn fail() {
                panic!("{PAYLOAD}")
            }
            // The same failure three times leaves one record. Another call to
            // the function that fails leaves its own.
            let again = || {
                fail();
            };
            for _ in 0..3 {
                assert!(std::panic::catch_unwind(again).is_err());
            }
            assert!(std::panic::catch_unwind(fail).is_err());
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
                assert_eq!(pending.len(), 2);
                // The line and column of `fail` above, found in this file.
                let (line, column) = include_str!("app_crash.rs")
                    .lines()
                    .enumerate()
                    .find_map(|(i, text)| {
                        (text.trim() == r#"panic!("{PAYLOAD}")"#)
                            .then(|| (i + 1, text.find("panic!").unwrap() + 1))
                    })
                    .unwrap();
                let at = format!("libraries/viu/src/app_crash.rs:{line}:{column}");
                for (_, row) in &pending {
                    assert_eq!(row["data"]["at"], at);
                }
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
