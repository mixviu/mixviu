// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! How a text editor reads and saves a file. `edit` holds text and does no
//! I/O; this crate holds the file half, once, for every editor.
//!
//! # Reading
//! [`read`] opens regular files only (never a pipe or device, which could
//! block), bounded, and returns the [`Base`] the text came from.
//!
//! # Saving
//! [`save`] replaces the file atomically: a private temporary file beside it
//! gets the bytes, then the original's owner, group, mode and extended
//! attributes (ACLs included), is synced, and is renamed over it. A failure
//! leaves the original as it was. Before the rename the file is compared, by
//! content, with the [`Base`] the caller read; any difference refuses.
//!
//! When replacing would change something the caller did not ask for (the owner
//! cannot be kept, the file has other hard links, the directory is not
//! writable) the save refuses with [`SaveError::NeedsInPlace`] and writes
//! nothing. [`save_in_place`] then does it the other way, only when the person
//! has agreed: a crash or full disk during that write can damage the file, so
//! the caller keeps its own copy of the text first. Where there is nobody to
//! ask, [`save_or_write_over`] does both.
//!
//! Replacing needs the directory's permission, not the file's: a caller that
//! should respect a read-only file asks [`can_write`] first.
//!
//! Honest limit: this is a replacement with a checked precondition, not a
//! file-system compare-and-swap. A writer landing between the last check and
//! the rename is overwritten.

mod attributes;

use std::ffi::{CString, OsStr, OsString};
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// What a file's `stat` says about which version of it this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stat {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub mtime_ns: i128,
}

impl Stat {
    pub fn of(meta: &Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.size(),
            mtime_ns: i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec()),
        }
    }
}

/// The version of a file some text was read from or saved as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Base {
    pub stat: Stat,
    pub blake3: [u8; 32],
}

impl Base {
    pub fn new(stat: Stat, bytes: &[u8]) -> Self {
        Self {
            stat,
            blake3: *blake3::hash(bytes).as_bytes(),
        }
    }

    /// The same file holding the same bytes. A changed time alone (`touch`,
    /// a restored backup of the same content) is not a change.
    fn same(&self, now: &Base) -> bool {
        self.stat.dev == now.stat.dev && self.stat.ino == now.stat.ino && self.blake3 == now.blake3
    }
}

/// What the caller believes is on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expect {
    /// Nothing: a new file, created without replacing one that appeared.
    Absent,
    /// The version the text came from.
    Base(Base),
    /// Whatever is there; the person chose to overwrite it.
    Anything,
}

/// Why an atomic replacement would not leave the file as the person knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InPlace {
    /// Its directory does not let this user replace it.
    Directory,
    /// It has other names, which would keep the old text.
    HardLinks,
    /// This user cannot give the new file the same owner or group.
    Owner,
    /// Its ACL or another extended attribute cannot be copied.
    Attributes,
    /// Something is mounted on it, so nothing can be renamed over it.
    Mount,
}

impl InPlace {
    pub fn why(self) -> &'static str {
        match self {
            Self::Directory => "its folder is not writable",
            Self::HardLinks => "it has other hard links",
            Self::Owner => "its owner cannot be kept",
            Self::Attributes => "its permissions list cannot be copied",
            Self::Mount => "it is a mount point",
        }
    }
}

#[derive(Debug)]
pub enum SaveError {
    /// The file is not the one the text came from.
    Changed,
    /// The file the text came from is gone.
    Gone,
    /// A file appeared where a new one was to be created.
    Appeared,
    /// Nothing was written; see [`save_in_place`].
    NeedsInPlace(InPlace),
    /// A symbolic link to a file that does not exist.
    DanglingLink,
    /// A folder or link on the way was swapped: the path leads elsewhere now.
    Moved,
    NotRegular(&'static str),
    Io(io::Error),
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Changed => f.write_str("the file changed on disk since it was read"),
            Self::Gone => f.write_str("the file was deleted since it was read"),
            Self::Appeared => f.write_str("a file with that name was created meanwhile"),
            Self::NeedsInPlace(why) => {
                write!(f, "the file cannot be replaced safely: {}", why.why())
            }
            Self::DanglingLink => f.write_str("the link points to a file that does not exist"),
            Self::Moved => f.write_str("its path leads to another place than before"),
            Self::NotRegular(what) => f.write_str(what),
            Self::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for SaveError {}

impl From<io::Error> for SaveError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// A committed save. `durable` is false when the directory could not be
/// synced: the file is saved, but a power cut now might bring the old one back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Saved {
    pub base: Base,
    pub durable: bool,
}

/// Follow symbolic links to the file a save must replace. A missing file
/// resolves through its directory; a link to nothing is refused, and so is a
/// missing folder (`name/`), which is not a file to create.
pub fn resolve(path: &Path) -> Result<PathBuf, SaveError> {
    match std::fs::canonicalize(path) {
        Ok(p) => return Ok(p),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
        Err(_) => {}
    }
    let typed = path.as_os_str().as_bytes();
    if typed.ends_with(b"/") || typed.ends_with(b"/.") {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no such folder").into());
    }
    if std::fs::symlink_metadata(path).is_ok() {
        return Err(SaveError::DanglingLink);
    }
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    Ok(std::fs::canonicalize(parent)?.join(name))
}

fn not_regular(meta: &Metadata) -> Option<&'static str> {
    if meta.is_dir() {
        Some("is a directory")
    } else if !meta.is_file() {
        Some("is a pipe, socket or device, not a regular file")
    } else {
        None
    }
}

/// Read a whole regular file of at most `max` bytes, with the version read.
///
/// Opening a device can itself do something and opening a pipe waits for its
/// writer, so the path is held first (`O_PATH`) and only then opened, through
/// the held descriptor: whatever is put at the path meanwhile is not opened.
pub fn read(path: &Path, max: u64) -> Result<(Base, Vec<u8>), SaveError> {
    read_held(&hold(path)?, path, max)
}

/// Hold what `path` names now without opening it.
fn hold(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH)
        .open(path)
}

fn read_held(held: &File, path: &Path, max: u64) -> Result<(Base, Vec<u8>), SaveError> {
    if let Some(what) = not_regular(&held.metadata()?) {
        return Err(SaveError::NotRegular(what));
    }
    let file = match File::open(format!("/proc/self/fd/{}", held.as_raw_fd())) {
        // The held file exists, so this is a missing /proc (a chroot). Open the
        // path again and see that it is still the same regular file.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
                .open(path)?;
            let (was, now) = (held.metadata()?, file.metadata()?);
            if (was.dev(), was.ino()) != (now.dev(), now.ino()) {
                return Err(SaveError::Changed);
            }
            file
        }
        opened => opened?,
    };
    read_open(&file, max)
}

fn read_open(file: &File, max: u64) -> Result<(Base, Vec<u8>), SaveError> {
    // A file that grew or shrank meanwhile is read again: the version of its
    // bytes is their size too. What lives in /proc never gets there, nor does
    // a log that is always written to.
    for _ in 0..3 {
        let (base, bytes) = read_once(file, max)?;
        if base.stat.size == bytes.len() as u64 {
            return Ok((base, bytes));
        }
    }
    let (mut base, bytes) = read_once(file, max)?;
    base.stat.size = bytes.len() as u64;
    Ok((base, bytes))
}

fn read_once(file: &File, max: u64) -> Result<(Base, Vec<u8>), SaveError> {
    // Taken before the bytes: after a write during the read, the file no
    // longer has this version, so whoever compares the two reads it again.
    let stat = Stat::of(&file.metadata()?);
    let too_large = || {
        io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!("the file is larger than {} MB", max / (1024 * 1024)),
        )
    };
    if stat.size > max {
        return Err(too_large().into());
    }
    let mut bytes = Vec::with_capacity(stat.size as usize);
    // Positioned reads leave the descriptor's offset alone.
    let mut from = At { file, offset: 0 };
    (&mut from)
        .take(max.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(too_large().into());
    }
    Ok((Base::new(stat, &bytes), bytes))
}

struct At<'a> {
    file: &'a File,
    offset: u64,
}

impl Read for At<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.file.read_at(buf, self.offset)?;
        self.offset += n as u64;
        Ok(n)
    }
}

/// Open the directory at `path`, which [`resolve`] found to hold no link: one
/// there now was put there since, and is refused. A kernel or sandbox without
/// that call follows it.
fn open_dir(path: &Path, flags: libc::c_int) -> io::Result<File> {
    let flags = libc::O_DIRECTORY | libc::O_CLOEXEC | flags;
    let name = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: plain data, for which zero is valid.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = flags as u64;
    how.resolve = libc::RESOLVE_NO_SYMLINKS;
    // SAFETY: the name is NUL-terminated, and both it and `how`, whose size is
    // given, outlive the call.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            libc::AT_FDCWD,
            name.as_ptr(),
            &raw const how,
            std::mem::size_of::<libc::open_how>(),
        )
    };
    if fd >= 0 {
        // SAFETY: a fresh descriptor nobody else owns.
        return Ok(unsafe { File::from_raw_fd(fd as libc::c_int) });
    }
    let e = io::Error::last_os_error();
    if !matches!(e.raw_os_error(), Some(libc::ENOSYS | libc::EPERM)) {
        return Err(e);
    }
    OpenOptions::new().read(true).custom_flags(flags).open(path)
}

/// A directory held open, so that every step of a save acts on the same one.
#[derive(Debug)]
struct Dir(File);

impl Dir {
    fn of(path: &Path) -> Result<(Self, OsString), SaveError> {
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
        let parent = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        let dir = match open_dir(parent, 0) {
            // A directory that may be used but not listed.
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => open_dir(parent, libc::O_PATH),
            opened => opened,
        };
        match dir {
            Ok(dir) => Ok((Self(dir), name.to_os_string())),
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => Err(SaveError::Moved),
            Err(e) => Err(e.into()),
        }
    }

    /// What is at `name` right now: which inode, and when it last changed in
    /// any way (bytes, mode, owner, links, attributes).
    fn stat(&self, name: &OsStr) -> io::Result<Now> {
        let name = CString::new(name.as_bytes())?;
        // SAFETY: stat is plain data that the call fills in, and the name is
        // NUL-terminated and outlives it.
        let st = unsafe {
            let mut st: libc::stat = std::mem::zeroed();
            let fd = self.0.as_raw_fd();
            if libc::fstatat(fd, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) != 0 {
                return Err(io::Error::last_os_error());
            }
            st
        };
        Ok(Now {
            dev: st.st_dev,
            ino: st.st_ino,
            size: st.st_size as u64,
            mode: st.st_mode,
            owner: (st.st_uid, st.st_gid),
            links: st.st_nlink,
            changed: (st.st_ctime, st.st_ctime_nsec),
        })
    }

    fn open(&self, name: &OsStr, flags: libc::c_int, mode: libc::c_uint) -> io::Result<File> {
        let name = CString::new(name.as_bytes())?;
        // SAFETY: the name is NUL-terminated and outlives the call.
        let fd = unsafe {
            libc::openat(
                self.0.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY,
                mode,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a fresh descriptor nobody else owns.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    fn remove(&self, name: &OsStr) {
        if let Ok(name) = CString::new(name.as_bytes()) {
            // SAFETY: as in `open`.
            unsafe { libc::unlinkat(self.0.as_raw_fd(), name.as_ptr(), 0) };
        }
    }

    /// `new` must not replace a file that appeared meanwhile.
    fn rename(&self, from: &OsStr, to: &OsStr, new: bool) -> io::Result<()> {
        let (from, to) = (CString::new(from.as_bytes())?, CString::new(to.as_bytes())?);
        let fd = self.0.as_raw_fd();
        let done = |rc: i64| {
            if rc == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        };
        // SAFETY: both names are NUL-terminated and outlive the calls.
        unsafe {
            if !new {
                return done(libc::renameat(fd, from.as_ptr(), fd, to.as_ptr()).into());
            }
            let renamed = done(libc::syscall(
                libc::SYS_renameat2,
                fd,
                from.as_ptr(),
                fd,
                to.as_ptr(),
                libc::RENAME_NOREPLACE,
            ));
            match renamed {
                Err(e)
                    if matches!(
                        e.raw_os_error(),
                        Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)
                    ) =>
                {
                    // A link also refuses an existing name; then drop ours.
                    done(libc::linkat(fd, from.as_ptr(), fd, to.as_ptr(), 0).into())?;
                    libc::unlinkat(fd, from.as_ptr(), 0);
                    Ok(())
                }
                other => other,
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Now {
    dev: u64,
    ino: u64,
    size: u64,
    /// These show in `changed` too, but its clock moves in steps.
    mode: u32,
    owner: (u32, u32),
    links: u64,
    changed: (i64, i64),
}

impl Now {
    fn of(meta: &Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.size(),
            mode: meta.mode(),
            owner: (meta.uid(), meta.gid()),
            links: meta.nlink(),
            changed: (meta.ctime(), meta.ctime_nsec()),
        }
    }
}

/// The temporary file, removed unless it became the real one.
struct Temp<'a> {
    dir: &'a Dir,
    name: OsString,
    file: File,
    armed: bool,
}

impl Temp<'_> {
    /// Whether its name still leads to the file made for this save.
    fn is_ours(&self) -> io::Result<bool> {
        let (made, now) = (self.file.metadata()?, self.dir.stat(&self.name)?);
        Ok((made.dev(), made.ino()) == (now.dev, now.ino))
    }
}

impl Drop for Temp<'_> {
    fn drop(&mut self) {
        if self.armed && self.is_ours().unwrap_or(false) {
            self.dir.remove(&self.name);
        }
    }
}

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// A file checked against what the caller expected.
struct Found {
    file: File,
    /// Its bytes; empty when anything was expected.
    bytes: Vec<u8>,
    /// From before they were read: a write during the read shows against it.
    at: Now,
}

/// Open what is at `name` now and check it against `expect`. `None`: nothing
/// is there, as expected.
fn current(
    dir: &Dir,
    name: &OsStr,
    flags: libc::c_int,
    expect: &Expect,
) -> Result<Option<Found>, SaveError> {
    let opened = match dir.open(name, flags, 0) {
        // Its user may write it but not read it. Nothing is to be compared, so
        // that does not matter.
        Err(e)
            if e.kind() == io::ErrorKind::PermissionDenied
                && flags == libc::O_RDONLY
                && matches!(expect, Expect::Anything) =>
        {
            dir.open(name, libc::O_WRONLY, 0)
        }
        opened => opened,
    };
    let file = match opened {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return match expect {
                Expect::Base(_) => Err(SaveError::Gone),
                Expect::Absent | Expect::Anything => Ok(None),
            };
        }
        // `O_NOFOLLOW` on a link: the resolved file became one.
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Err(SaveError::Changed),
        Err(e) => return Err(e.into()),
    };
    let meta = file.metadata()?;
    if let Some(what) = not_regular(&meta) {
        return Err(SaveError::NotRegular(what));
    }
    let at = Now::of(&meta);
    let found = |file, bytes| Ok(Some(Found { file, bytes, at }));
    match expect {
        Expect::Absent => Err(SaveError::Appeared),
        Expect::Anything => found(file, Vec::new()),
        Expect::Base(base) => {
            let size = base.stat.size;
            small_enough(size)?;
            // One byte more is already a difference.
            match read_open(&file, size) {
                Ok((now, bytes)) if base.same(&now) => found(file, bytes),
                Ok(_) => Err(SaveError::Changed),
                Err(SaveError::Io(e)) if e.kind() == io::ErrorKind::FileTooLarge => {
                    Err(SaveError::Changed)
                }
                Err(e) => Err(e),
            }
        }
    }
}

/// Whether this process may write to `path`, as the system sees it: root may
/// write a read-only file. [`save`] replaces the file and so never meets its
/// write permission; an editor asks this first.
pub fn can_write(path: &Path) -> bool {
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: the path is NUL-terminated and outlives the call.
    unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::W_OK, libc::AT_EACCESS) == 0 }
}

/// Keep `bytes` beside `path` as `NAME.save`, or the first free
/// `NAME.save.N`: unsaved text when the terminal goes away, and the text during
/// [`save_in_place`]. Readable by this user only, as the original may be.
pub fn save_copy(path: &Path, bytes: &[u8]) -> Result<SpareCopy, SaveError> {
    let (dir, name) = Dir::of(path)?;
    // Most file systems allow 255 bytes: leave room for the ending.
    // Whole characters, or nobody could type the name this reports.
    let mut keep = name.len().min(240);
    while keep < name.len() && keep > 0 && name.as_bytes()[keep] & 0xc0 == 0x80 {
        keep -= 1;
    }
    let name = OsStr::from_bytes(&name.as_bytes()[..keep]);
    for n in 0..1000 {
        let mut copy = name.to_os_string();
        copy.push(".save");
        if n > 0 {
            copy.push(format!(".{n}"));
        }
        match dir.open(&copy, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, 0o600) {
            Ok(mut file) => {
                let written = file.write_all(bytes).and_then(|()| file.sync_all());
                if let Err(e) = written {
                    dir.remove(&copy);
                    return Err(e.into());
                }
                return Ok(SpareCopy {
                    path: path.with_file_name(&copy),
                    dir,
                    name: copy,
                });
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free name for a copy",
    )
    .into())
}

/// A copy of the text from [`save_copy`]. It stays unless removed.
#[derive(Debug)]
pub struct SpareCopy {
    pub path: PathBuf,
    dir: Dir,
    name: OsString,
}

impl SpareCopy {
    pub fn remove(self) {
        self.dir.remove(&self.name);
    }
}

/// Replace `path` (from [`resolve`]) with `bytes`, or create it. See the crate
/// documentation for what is kept and when this refuses.
pub fn save(path: &Path, bytes: &[u8], expect: &Expect) -> Result<Saved, SaveError> {
    save_with(path, bytes, expect, |_| {})
}

/// [`save`] for a caller with nobody to ask. Where replacing the file would
/// change its owner, links or attributes, this writes over the file itself and
/// says which; the text is kept beside it meanwhile, and stays there if the
/// write fails, which the error then says. A file this user may not write keeps
/// its refusal.
pub fn save_or_write_over(
    path: &Path,
    bytes: &[u8],
    expect: &Expect,
) -> Result<(Saved, Option<InPlace>), SaveError> {
    save_or_write_over_with(path, bytes, expect, |_| {})
}

fn save_or_write_over_with(
    path: &Path,
    bytes: &[u8],
    expect: &Expect,
    hook: impl Fn(Step),
) -> Result<(Saved, Option<InPlace>), SaveError> {
    match save(path, bytes, expect) {
        Err(SaveError::NeedsInPlace(
            why @ (InPlace::Owner | InPlace::HardLinks | InPlace::Attributes),
        )) if can_write(path) => {
            // All that can refuse comes before the copy, which would be left
            // behind. Reading too: the old bytes may have to be put back.
            let there = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(path)?;
            small_enough(there.metadata()?.len())?;
            drop(there);
            let copy = save_copy(path, bytes)?;
            let written = save_in_place_with(path, bytes, expect, hook);
            if let Err(SaveError::Io(e)) = written {
                let kept = format!("{e}; the new text is in {}", copy.path.display());
                return Err(io::Error::new(e.kind(), kept).into());
            }
            copy.remove();
            written.map(|saved| (saved, Some(why)))
        }
        saved => saved.map(|saved| (saved, None)),
    }
}

/// Where a test can get between the steps of a save.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Just before the last check.
    Check,
    /// Just after the rename.
    Renamed,
    /// Just after writing over the file itself.
    WrittenOver,
    /// Just after reading that back.
    ReadBack,
}

/// [`save`] with a hook run at each [`Step`] (tests race it).
fn save_with(
    path: &Path,
    bytes: &[u8],
    expect: &Expect,
    hook: impl Fn(Step),
) -> Result<Saved, SaveError> {
    let (dir, name) = Dir::of(path)?;
    let original = current(&dir, &name, libc::O_RDONLY, expect)?;
    let meta = match &original {
        Some(found) => {
            let meta = found.file.metadata()?;
            if meta.nlink() > 1 {
                return Err(SaveError::NeedsInPlace(InPlace::HardLinks));
            }
            Some(meta)
        }
        None => None,
    };

    // Private until the original's own mode is put back; a new file gets the
    // usual mode for this user from the kernel.
    let mode = if original.is_some() { 0o600 } else { 0o666 };
    let mut temp = loop {
        let candidate = OsString::from(format!(
            ".mix-edit-{}-{}.tmp",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        match dir.open(
            &candidate,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            mode,
        ) {
            Ok(file) => {
                break Temp {
                    dir: &dir,
                    name: candidate,
                    file,
                    armed: true,
                };
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e)
                if original.is_some()
                    && matches!(
                        e.raw_os_error(),
                        Some(libc::EACCES | libc::EPERM | libc::EROFS)
                    ) =>
            {
                return Err(SaveError::NeedsInPlace(InPlace::Directory));
            }
            Err(e) => return Err(e.into()),
        }
    };
    temp.file.write_all(bytes)?;
    if let (Some(original), Some(meta)) = (&original, &meta) {
        keep_identity(&original.file, meta, &temp.file)?;
    }
    temp.file.sync_all()?;
    // This inode's own metadata: a later look at the path could see another
    // writer's file and take its version for ours.
    let made = temp.file.metadata()?;
    let base = Base::new(Stat::of(&made), bytes);

    hook(Step::Check);
    // The bytes again, then one last look that also sees what reading them
    // cannot: another save meanwhile, a new link, a new mode.
    current(&dir, &name, libc::O_RDONLY, expect)?;
    match (&meta, dir.stat(&name)) {
        (Some(meta), Ok(now)) if now == Now::of(meta) => {}
        (Some(_), Ok(_)) => return Err(SaveError::Changed),
        (Some(_), Err(e)) if e.kind() == io::ErrorKind::NotFound => return Err(SaveError::Gone),
        (None, Err(e)) if e.kind() == io::ErrorKind::NotFound => {}
        (None, Ok(_)) => return Err(SaveError::Appeared),
        (_, Err(e)) => return Err(e.into()),
    }
    // And the name to be renamed must still be our own file, as we left it.
    if dir.stat(&temp.name)? != Now::of(&made) {
        return Err(io::Error::other("another program changed the temporary file").into());
    }
    dir.rename(&temp.name, &name, original.is_none())
        .map_err(|e| match e.raw_os_error() {
            Some(libc::EEXIST) => SaveError::Appeared,
            Some(libc::EBUSY) => SaveError::NeedsInPlace(InPlace::Mount),
            // A sticky directory: the file may be written but not replaced.
            Some(libc::EPERM | libc::EACCES) if original.is_some() => {
                SaveError::NeedsInPlace(InPlace::Directory)
            }
            _ => e.into(),
        })?;
    temp.armed = false;
    hook(Step::Renamed);
    Ok(Saved {
        base,
        durable: dir.0.sync_all().is_ok(),
    })
}

/// Give `to` the owner, group, extended attributes and mode of `from`, or
/// refuse. Order matters: changing the owner clears set-ID bits, and an ACL
/// and the mode share bits.
fn keep_identity(from: &File, meta: &Metadata, to: &File) -> Result<(), SaveError> {
    let made = to.metadata()?;
    if (made.uid(), made.gid()) != (meta.uid(), meta.gid()) {
        // SAFETY: a plain call on a descriptor we own.
        let rc = unsafe { libc::fchown(to.as_raw_fd(), meta.uid(), meta.gid()) };
        if rc != 0 {
            return Err(SaveError::NeedsInPlace(InPlace::Owner));
        }
    }
    attributes::copy(from, to).map_err(|_| SaveError::NeedsInPlace(InPlace::Attributes))?;
    let mode = meta.permissions().mode() & 0o7777;
    if to.metadata()?.permissions().mode() & 0o7777 != mode {
        // Some file systems (a FUSE configuration mount) refuse any chmod.
        to.set_permissions(std::fs::Permissions::from_mode(mode))
            .map_err(|_| SaveError::NeedsInPlace(InPlace::Attributes))?;
    }
    let made = to.metadata()?;
    if (made.uid(), made.gid()) != (meta.uid(), meta.gid()) {
        return Err(SaveError::NeedsInPlace(InPlace::Owner));
    }
    if made.permissions().mode() & 0o7777 != mode {
        return Err(SaveError::NeedsInPlace(InPlace::Attributes));
    }
    Ok(())
}

/// Write over the existing file itself, keeping its inode and so its owner,
/// links and attributes, except the privileges (set-ID bits, capabilities) that
/// the kernel drops on any write. Not atomic: only after [`SaveError::NeedsInPlace`],
/// with the person's agreement and a copy of the text kept elsewhere. Space is
/// reserved first, and a failed write puts the old bytes back if it can.
/// After any [`SaveError::Io`] the file may hold anything, so the caller must
/// keep that copy and say where it is; after any other error it is untouched.
pub fn save_in_place(path: &Path, bytes: &[u8], expect: &Expect) -> Result<Saved, SaveError> {
    save_in_place_with(path, bytes, expect, |_| {})
}

/// The largest file an exact edit reads, or a save compares or writes over: its
/// old bytes are held in memory meanwhile.
pub const MAX_IN_MEMORY: u64 = 256 * 1024 * 1024;

fn small_enough(size: u64) -> io::Result<()> {
    if size > MAX_IN_MEMORY {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            "the file there is too large to be saved over safely",
        ));
    }
    Ok(())
}

fn save_in_place_with(
    path: &Path,
    bytes: &[u8],
    expect: &Expect,
    hook: impl Fn(Step),
) -> Result<Saved, SaveError> {
    let (dir, name) = Dir::of(path)?;
    let Found {
        file,
        bytes: mut old,
        at,
    } = current(&dir, &name, libc::O_RDWR, expect)?.ok_or(SaveError::Gone)?;
    if matches!(expect, Expect::Anything) {
        small_enough(at.size)?;
        old = read_open(&file, MAX_IN_MEMORY)?.1;
    }
    hook(Step::Check);
    if dir.stat(&name)? != at {
        return Err(SaveError::Changed);
    }
    if bytes.len() > old.len() {
        // SAFETY: a plain call on a descriptor we own. Advisory: a file system
        // without it reports so, and the write itself then decides.
        let rc = unsafe { libc::posix_fallocate(file.as_raw_fd(), 0, bytes.len() as libc::off_t) };
        if matches!(rc, libc::ENOSPC | libc::EDQUOT | libc::EFBIG) {
            let _ = file.set_len(old.len() as u64);
            return Err(io::Error::from_raw_os_error(rc).into());
        }
    }
    let put = |bytes: &[u8]| -> io::Result<()> {
        file.write_all_at(bytes, 0)?;
        file.set_len(bytes.len() as u64)?;
        file.sync_all()
    };
    if let Err(e) = put(bytes) {
        return Err(match put(&old) {
            Ok(()) => e.into(),
            Err(again) => io::Error::other(format!(
                "{e}; putting the old text back also failed ({again}), so the file is damaged"
            ))
            .into(),
        });
    }
    hook(Step::WrittenOver);
    // Our bytes, still at that name: a writer meanwhile must not be taken for
    // us, and text in a file nobody can reach is not saved.
    let raced = || {
        io::Error::other(
            "another program changed or replaced the file while it was being written, \
             so look at what is there now",
        )
    };
    let written = Now::of(&file.metadata()?);
    let base = match read_open(&file, bytes.len() as u64) {
        Ok((base, now)) if now == bytes => base,
        Err(SaveError::Io(e)) if e.kind() != io::ErrorKind::FileTooLarge => return Err(e.into()),
        _ => return Err(raced().into()),
    };
    hook(Step::ReadBack);
    // A write during that read shows here.
    if dir.stat(&name).map_err(|_| raced())? != written {
        return Err(raced().into());
    }
    Ok(Saved {
        base,
        durable: true,
    })
}

#[cfg(test)]
mod tests;
