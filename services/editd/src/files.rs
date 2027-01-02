// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Load, save and disk identities (plan §4.7).
//!
//! # Contract: two identities per buffer (frozen)
//! - `base` — the disk content the buffer's `saved_rev` corresponds to; set at
//!   load, save and clean reload. A DIRTY buffer never advances `base` from an
//!   observation (an observation whose content hash equals `base` may refresh
//!   its inode/mtime).
//! - `observed` — the latest identity the watcher saw.
//!
//! # Contract: save
//! How a file is read and replaced is `edit-disk`'s, the same code as `mix
//! edit` and the in-process documents; this module fixes what the save expects
//! and words its refusals. Plain save → the buffer's `base` if it has one, else
//! `Absent`; `force` → `Anything`. Save-as → reserve the destination with the
//! router (`path_open` if taken), then [`save_as_expect`]: absent → `Absent`;
//! present without `force` → CONFLICT `exists`; present with `force` → what is
//! there now, so nothing newer is overwritten. Then the `expect_rev` check
//! (scratch without path → `scratch_needs_path`) and [`save`]; a destination
//! that is not what was expected → CONFLICT `disk_modified`. Record `base`,
//! `mark_saved`; save-as then commits the rebind through the router.
//!
//! A save keeps owner, group, mode, attributes and hard links. Where replacing
//! the file would lose one of them it is written over instead, and the reply's
//! `warning` says so.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use edit_disk::SaveError;
pub use edit_disk::{Base as DiskIdentity, Expect, Stat};

use edit::buffer::{Buffer, FileMeta};
use edit::error::{ErrorCode, reason};
use edit::limits::MAX_BUFFER_BYTES;
use edit::wire::Refusal;

use crate::refusal::{RefusalExt, from_core, io_error, refusal};

/// A loaded file.
pub struct Loaded {
    pub buffer: Buffer,
    pub meta: FileMeta,
    pub canonical: PathBuf,
    pub base: DiskIdentity,
}

/// Outcome of a committed save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    pub base: DiskIdentity,
    pub file_bytes: usize,
    pub durable: bool,
    pub warning: Option<String>,
}

/// Largest file accepted: the text limit plus a UTF-8 BOM.
const MAX_FILE_BYTES: u64 = MAX_BUFFER_BYTES as u64 + 3;

fn bad_path(message: impl Into<String>) -> Refusal {
    refusal(ErrorCode::InvalidArgument, Some(reason::BAD_PATH), message)
}

/// Resolve `~/` against `HOME`, require absolute, canonicalise (`bad_path`).
///
/// An existing path resolves to its canonical target (symlinks followed). A
/// missing file resolves through its canonical parent, so `create: true` and
/// save-as bind the same spelling a later open of the created file will. A
/// DANGLING symlink resolves to the link's own path, where a save is refused.
///
/// Both the given spelling and the result must JSON-encode within
/// `PATH_MAX_ENCODED_BYTES` (they are repeated in replies, props and events).
pub fn resolve_path(path: &str) -> Result<PathBuf, Refusal> {
    let max = crate::limits::PATH_MAX_ENCODED_BYTES;
    let too_long =
        |what: &str, n: usize| bad_path(format!("{what} encodes to {n} bytes; the limit is {max}"));
    let given = crate::events::encoded_len(&path);
    if given > max {
        return Err(too_long("the path", given));
    }
    let resolved = resolve_unbounded(path)?;
    let shown = resolved.display().to_string();
    let n = crate::events::encoded_len(&shown);
    if n > max {
        return Err(too_long("the resolved path", n));
    }
    Ok(resolved)
}

fn resolve_unbounded(path: &str) -> Result<PathBuf, Refusal> {
    let expanded = if let Some(rest) = path.strip_prefix("~/") {
        let home = std::env::var_os("HOME")
            .ok_or_else(|| bad_path("HOME is not set, so ~/ cannot be resolved"))?;
        PathBuf::from(home).join(rest)
    } else {
        PathBuf::from(path)
    };
    if !expanded.is_absolute() {
        return Err(bad_path("path must be absolute or start with ~/"));
    }
    if expanded.file_name().is_none() {
        return Err(bad_path(format!("{path} does not name a file")));
    }
    if let Ok(canonical) = std::fs::canonicalize(&expanded) {
        return Ok(canonical);
    }
    // Missing (or dangling): resolve the parent, keep the final name.
    let name = expanded
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    match expanded.parent().map(std::fs::canonicalize) {
        Some(Ok(parent)) => Ok(parent.join(name)),
        _ => Ok(expanded),
    }
}

/// The current `stat` of `path` (following symlinks), `None` when absent.
pub fn stat(path: &Path) -> std::io::Result<Option<Stat>> {
    match std::fs::metadata(path) {
        Ok(meta) => Ok(Some(Stat::of(&meta))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// The file's bytes and the version they are. Blocking.
pub fn read(path: &Path) -> Result<(DiskIdentity, Vec<u8>), SaveError> {
    edit_disk::read(path, MAX_FILE_BYTES)
}

/// Bounded load. Blocking: call from `spawn_blocking`.
pub fn load(canonical: &Path) -> Result<Loaded, Refusal> {
    let shown = canonical.display().to_string();
    let (base, bytes) = read(canonical).map_err(|e| read_error(canonical, e))?;
    let (buffer, meta) = Buffer::from_bytes(&bytes).map_err(|e| {
        let mut r = from_core(e, None).with("path", shown.clone());
        if r.reason.as_deref() == Some(reason::NOT_UTF8) {
            r.message = format!("{shown} is not valid UTF-8 ({})", r.message);
        }
        r
    })?;
    Ok(Loaded {
        buffer,
        meta,
        canonical: canonical.to_path_buf(),
        base,
    })
}

/// A failed read. A path that is no regular file, whenever that was seen, is
/// `bad_path` with a hint.
pub fn read_error(path: &Path, e: SaveError) -> Refusal {
    let shown = path.display().to_string();
    match e {
        SaveError::NotRegular(what) => not_regular(&shown, what),
        SaveError::Io(e) if e.kind() == ErrorKind::NotFound => file_not_found(&shown),
        SaveError::Io(e) if e.kind() == ErrorKind::FileTooLarge => {
            let size = std::fs::metadata(path).map_or(MAX_FILE_BYTES + 1, |m| m.len());
            too_large(&shown, size)
        }
        SaveError::Io(e) => io_error(&format!("reading {shown}"), &e).with("path", shown),
        e => io_error(&format!("reading {shown}"), &std::io::Error::other(e)).with("path", shown),
    }
}

fn not_regular(shown: &str, what: &str) -> Refusal {
    bad_path(format!("{shown} {what}"))
        .with("path", shown)
        .with(
            "hint",
            "Only regular files open in the editor. Choose a regular file.",
        )
}

pub fn file_not_found(shown: &str) -> Refusal {
    refusal(
        ErrorCode::NotFound,
        Some(reason::FILE_NOT_FOUND),
        format!("{shown} does not exist; pass create:true to start it"),
    )
    .with("path", shown.to_string())
}

fn too_large(shown: &str, size: u64) -> Refusal {
    refusal(
        ErrorCode::ResourceLimit,
        Some(reason::TOO_LARGE),
        format!("{shown} is {size} bytes; the limit is {MAX_BUFFER_BYTES}"),
    )
    .with("path", shown.to_string())
}

/// What a save-as expects at `dest`, or why it may not go there. Blocking.
pub fn save_as_expect(dest: &Path, force: bool) -> Result<Expect, Refusal> {
    let found = match read(dest) {
        Ok((base, _)) => Expect::Base(base),
        Err(SaveError::Io(e)) if e.kind() == ErrorKind::NotFound => return Ok(Expect::Absent),
        // Too large to be one of ours, and still there to be replaced.
        Err(SaveError::Io(e)) if e.kind() == ErrorKind::FileTooLarge => Expect::Anything,
        Err(e) => return Err(read_error(dest, e)),
    };
    if force {
        return Ok(found);
    }
    let shown = dest.display().to_string();
    Err(refusal(
        ErrorCode::Conflict,
        Some(reason::EXISTS),
        format!("{shown} exists; pass force:true to overwrite it"),
    )
    .with("path", shown))
}

/// Test hook (ced E1 plan §6 E1c): saves into these directories report
/// `durable: false`, as if syncing the directory had failed. Empty outside
/// tests.
#[doc(hidden)]
pub static FAIL_DIR_FSYNC: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

fn sync_fails(dir: &Path) -> bool {
    FAIL_DIR_FSYNC
        .lock()
        .is_ok_and(|dirs| dirs.iter().any(|d| d == dir))
}

/// Save `bytes` to `dest`. Blocking.
///
/// `dest` is followed again, so a file that became a link since it was opened
/// is saved where the link points, as every other editor here does.
pub fn save(dest: &Path, bytes: &[u8], expect: Expect) -> Result<Saved, Refusal> {
    let shown = dest.display().to_string();
    let dir = dest
        .parent()
        .ok_or_else(|| bad_path(format!("{shown} does not name a file")))?;
    let (saved, written_over) = edit_disk::resolve(dest)
        .and_then(|target| edit_disk::save_or_write_over(&target, bytes, &expect))
        .map_err(|e| save_error(&shown, e))?;
    let durable = saved.durable && !sync_fails(dir);
    let warning = if !durable {
        Some(format!("saved, but {} could not be synced", dir.display()))
    } else {
        written_over.map(|why| {
            format!(
                "saved by writing over the file, not by replacing it: {}",
                why.why()
            )
        })
    };
    Ok(Saved {
        base: saved.base,
        file_bytes: bytes.len(),
        durable,
        warning,
    })
}

fn save_error(shown: &str, e: SaveError) -> Refusal {
    let conflict = |what: &str| {
        refusal(
            ErrorCode::Conflict,
            Some(reason::DISK_MODIFIED),
            format!("{shown} {what}; pass force:true to overwrite"),
        )
    };
    match e {
        SaveError::Changed => conflict("changed on disk since it was loaded"),
        SaveError::Gone => conflict("was deleted on disk since it was loaded"),
        SaveError::Appeared => conflict("was created on disk before the save"),
        SaveError::Moved => refusal(
            ErrorCode::Conflict,
            None,
            format!("{shown} was not saved: a folder on its path was swapped meanwhile"),
        ),
        SaveError::NotRegular(what) => return not_regular(shown, what),
        SaveError::DanglingLink => bad_path(format!(
            "{shown} is a link to a file that does not exist; save under another name"
        )),
        SaveError::NeedsInPlace(why) => refusal(
            ErrorCode::IoError,
            None,
            format!(
                "{shown} was not saved: {}, and you may not write to the file itself",
                why.why()
            ),
        ),
        SaveError::Io(e) => io_error(&format!("writing {shown}"), &e),
    }
    .with("path", shown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn names(dir: &Path) -> Vec<String> {
        let mut out: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        out.sort();
        out
    }

    fn identity(path: &Path) -> DiskIdentity {
        read(path).unwrap().0
    }

    #[test]
    fn resolve_path_rules() {
        assert_eq!(
            resolve_path("rel/x").unwrap_err().reason.as_deref(),
            Some("bad_path")
        );
        let dir = tempfile::tempdir().unwrap();
        let canonical_dir = std::fs::canonicalize(dir.path()).unwrap();
        let missing = dir.path().join("new.txt");
        assert_eq!(
            resolve_path(missing.to_str().unwrap()).unwrap(),
            canonical_dir.join("new.txt")
        );
        let target = dir.path().join("t.txt");
        std::fs::write(&target, "x").unwrap();
        let link = dir.path().join("l.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(
            resolve_path(link.to_str().unwrap()).unwrap(),
            canonical_dir.join("t.txt")
        );
    }

    fn fifo(path: &Path) {
        let name = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: `name` is a valid NUL-terminated path for the whole call.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    }

    /// Run `f` on its own thread: a read that waits for a writer would never
    /// return, so the wait is bounded here.
    fn within<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(f()));
        rx.recv_timeout(std::time::Duration::from_secs(5))
            .expect("the read waited for a writer")
    }

    #[test]
    fn a_pipe_or_device_is_refused_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join("pipe");
        fifo(&pipe);
        for path in [pipe, PathBuf::from("/dev/null"), dir.path().to_path_buf()] {
            let shown = path.display().to_string();
            let Err(err) = within(move || load(&path)) else {
                panic!("{shown} loaded");
            };
            assert_eq!(err.reason.as_deref(), Some("bad_path"), "{shown}");
            assert_eq!(err.context["path"], shown);
            let hint = err.context["hint"].as_str().unwrap();
            // A path pasted into a command could run something.
            assert!(hint.contains("regular file") && !hint.contains(&shown));
        }
    }

    #[test]
    fn a_system_error_is_not_taken_for_a_wrong_kind_of_file() {
        let number = std::io::Error::from_raw_os_error(libc::EINVAL);
        // The same kind, and no error number: the path never got to the system.
        let nul = std::fs::metadata("/tmp/a\0b").unwrap_err();
        assert_eq!(nul.kind(), ErrorKind::InvalidInput);
        for e in [number, nul] {
            let err = read_error(Path::new("/proc/example"), e.into());
            assert_ne!(err.reason.as_deref(), Some("bad_path"));
            assert!(!err.context.contains_key("hint"));
        }
    }

    #[test]
    fn a_file_replaced_by_a_pipe_is_not_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("a.txt");
        std::fs::write(&dest, "old").unwrap();
        let base = identity(&dest);
        std::fs::remove_file(&dest).unwrap();
        fifo(&dest);
        for expect in [Expect::Base(base), Expect::Anything] {
            let dest = dest.clone();
            let err = within(move || save(&dest, b"new", expect)).unwrap_err();
            assert_eq!(err.reason.as_deref(), Some("bad_path"));
        }
        let probe = dest.clone();
        let err = within(move || save_as_expect(&probe, true)).unwrap_err();
        assert_eq!(err.reason.as_deref(), Some("bad_path"));
        assert_eq!(names(dir.path()), ["a.txt"]);
    }

    #[test]
    fn save_new_file_absent_precondition_and_no_temp_left() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("a.txt");
        let saved = save(&dest, b"hello\n", Expect::Absent).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"hello\n");
        assert_eq!(saved.file_bytes, 6);
        assert!(saved.durable);
        assert_eq!(saved.warning, None);
        assert_eq!(saved.base, identity(&dest));
        assert_eq!(names(dir.path()), ["a.txt"]);
    }

    #[test]
    fn save_absent_refuses_when_created_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("a.txt");
        std::fs::write(&dest, "someone else").unwrap();
        let err = save(&dest, b"mine", Expect::Absent).unwrap_err();
        assert_eq!(err.reason.as_deref(), Some("disk_modified"));
        assert_eq!(std::fs::read(&dest).unwrap(), b"someone else");
        assert_eq!(names(dir.path()), ["a.txt"]);
    }

    #[test]
    fn save_preserves_mode_and_symlink_and_revalidates() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("t.sh");
        std::fs::write(&target, "old").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o750)).unwrap();
        let link = dir.path().join("link.sh");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let canonical = resolve_path(link.to_str().unwrap()).unwrap();
        let base = identity(&canonical);
        save(&canonical, b"new", Expect::Base(base)).unwrap();
        assert_eq!(std::fs::read(&link).unwrap(), b"new");
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o7777,
            0o750
        );

        // The old base no longer matches: refused, file untouched.
        let err = save(&canonical, b"stale", Expect::Base(base)).unwrap_err();
        assert_eq!(err.reason.as_deref(), Some("disk_modified"));
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        // A plain forced save skips the comparison.
        save(&canonical, b"forced", Expect::Anything).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"forced");
        assert_eq!(names(dir.path()), ["link.sh", "t.sh"]);

        // The file became a link since it was opened: forcing follows it.
        let moved = dir.path().join("moved.sh");
        std::fs::rename(&target, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &target).unwrap();
        save(&canonical, b"through", Expect::Anything).unwrap();
        assert_eq!(std::fs::read(&moved).unwrap(), b"through");
        // To nothing: refused, and the link stays.
        std::fs::remove_file(&moved).unwrap();
        let err = save(&canonical, b"lost", Expect::Anything).unwrap_err();
        assert_eq!(err.reason.as_deref(), Some("bad_path"));
        assert!(std::fs::symlink_metadata(&target).unwrap().is_symlink());
    }

    #[test]
    fn a_hard_linked_file_keeps_its_links_and_the_reply_says_how() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("a.txt");
        let other = dir.path().join("b.txt");
        std::fs::write(&dest, "old").unwrap();
        std::fs::hard_link(&dest, &other).unwrap();
        let saved = save(&dest, b"new", Expect::Base(identity(&dest))).unwrap();
        assert!(saved.warning.unwrap().contains("hard links"));
        assert!(saved.durable);
        assert_eq!(std::fs::read(&other).unwrap(), b"new");
        // The watcher compares with this, or it would see our save as another's.
        assert_eq!(saved.base.stat, stat(&dest).unwrap().unwrap());
        assert_eq!(names(dir.path()), ["a.txt", "b.txt"]);
    }

    #[test]
    fn a_save_as_expects_what_is_there_now() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("a.txt");
        assert_eq!(save_as_expect(&dest, false).unwrap(), Expect::Absent);
        std::fs::write(&dest, "theirs").unwrap();
        let err = save_as_expect(&dest, false).unwrap_err();
        assert_eq!(err.reason.as_deref(), Some("exists"));
        let now = Expect::Base(identity(&dest));
        assert_eq!(save_as_expect(&dest, true).unwrap(), now);
        // Larger than the editor opens: still there, still replaceable.
        let big = std::fs::File::create(&dest).unwrap();
        big.set_len(MAX_FILE_BYTES + 1).unwrap();
        let err = save_as_expect(&dest, false).unwrap_err();
        assert_eq!(err.reason.as_deref(), Some("exists"));
        assert_eq!(save_as_expect(&dest, true).unwrap(), Expect::Anything);
    }

    #[test]
    fn overlong_paths_are_bad_path() {
        let long = format!("/tmp/{}", "\u{1}".repeat(200)); // 6 encoded bytes each
        let err = resolve_path(&long).unwrap_err();
        assert_eq!(err.reason.as_deref(), Some("bad_path"));
        assert!(
            crate::refusal::render(&err).1.len() < 4096,
            "the refusal does not echo the path"
        );
    }

    #[test]
    fn save_into_missing_directory_is_io_error() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("nope").join("a.txt");
        let err = save(&dest, b"x", Expect::Absent).unwrap_err();
        assert_eq!(err.error_code, ErrorCode::IoError);
        assert!(err.context.contains_key("errno"));
    }

    #[test]
    fn load_refuses_missing_directory_and_oversize_before_the_core() {
        let dir = tempfile::tempdir().unwrap();
        let err = load(&dir.path().join("missing")).err().unwrap();
        assert_eq!(
            (err.error_code, err.reason.as_deref()),
            (ErrorCode::NotFound, Some("file_not_found"))
        );
        let err = load(dir.path()).err().unwrap();
        assert_eq!(err.reason.as_deref(), Some("bad_path"));
        let big = dir.path().join("big");
        let file = std::fs::File::create(&big).unwrap();
        file.set_len(MAX_FILE_BYTES + 1).unwrap();
        let err = load(&big).err().unwrap();
        assert_eq!(
            (err.error_code, err.reason.as_deref()),
            (ErrorCode::ResourceLimit, Some("too_large"))
        );
    }
}
