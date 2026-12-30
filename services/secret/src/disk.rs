// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Files live in private directories under a single process lock.
use crate::{
    Error, Result,
    crypto::{self, Key},
    format::MAX,
};
use std::{
    ffi::CString,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub fn uid() -> u32 {
    // SAFETY: geteuid takes no arguments and has no preconditions.
    unsafe { libc::geteuid() }
}
pub fn directory(path: &Path) -> Result<()> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => sync_parent(path)?,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    check_directory(path.symlink_metadata()?)
}
fn check_directory(m: fs::Metadata) -> Result<()> {
    if !m.is_dir() || m.uid() != uid() || m.mode() & 0o7777 != 0o700 {
        return Err(Error::Unsafe);
    }
    Ok(())
}
pub fn private(path: &Path, create: bool) -> Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .write(create)
        .create(create)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| {
            if e.kind() == ErrorKind::PermissionDenied || e.raw_os_error() == Some(libc::ELOOP) {
                Error::Unsafe
            } else {
                Error::Io
            }
        })?;
    let m = f.metadata()?;
    if !m.is_file() || m.uid() != uid() || m.mode() & 0o7777 != 0o600 || m.nlink() != 1 {
        return Err(Error::Unsafe);
    }
    Ok(f)
}
fn sync_parent(path: &Path) -> Result<()> {
    File::open(path.parent().ok_or(Error::Unsafe)?)?.sync_all()?;
    Ok(())
}
fn checkpoint() {
    #[cfg(test)]
    crate::crash::checkpoint()
}
fn discard_temp(temp: &Path) -> Result<()> {
    if temp.try_exists()? {
        private(temp, false)?;
        fs::remove_file(temp)?;
        sync_parent(temp)?;
    }
    Ok(())
}
#[cfg(test)]
thread_local! {
    pub static FAIL_SYNC_AT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static FAIL_MOVE_AT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static FAIL_READ: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub static FAIL_KEY_READ: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
fn sync_rename(path: &Path) -> Result<()> {
    #[cfg(test)]
    if FAIL_SYNC_AT.with(|n| n.replace(n.get().saturating_sub(1)) == 1) {
        return Err(Error::DirectorySync);
    }
    sync_parent(path).map_err(|_| Error::DirectorySync)
}
// The key directory can outlive a collection. Even a racing creator must
// never lose its existing key between our existence check and the rename.
fn move_new(src: &Path, dst: &Path) -> Result<()> {
    #[cfg(test)]
    if FAIL_MOVE_AT.with(|n| n.replace(n.get().saturating_sub(1)) == 1) {
        return Err(Error::Io);
    }
    let name = |p: &Path| CString::new(p.as_os_str().as_encoded_bytes()).map_err(|_| Error::Unsafe);
    let (from, to) = (name(src)?, name(dst)?);
    // SAFETY: both C strings stay live across the syscall.
    if unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    } != 0
    {
        let e = std::io::Error::last_os_error();
        return Err(if e.kind() == ErrorKind::AlreadyExists {
            Error::Busy
        } else {
            Error::Io
        });
    }
    Ok(())
}
fn archive(src: &Path, dst: &Path, second: bool) -> Result<()> {
    move_new(src, dst).map_err(|e| if second { Error::ResetIncomplete } else { e })?;
    checkpoint();
    sync_rename(dst)?;
    checkpoint();
    Ok(())
}
fn present(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

#[test]
fn retirement_skips_taken_names() {
    let tmp = tempfile::tempdir().unwrap();
    let disk = Disk::new(tmp.path().join("store"), tmp.path().join("keys")).unwrap();
    let key = disk.initial_key().unwrap();
    let taken = disk.key_dir.join("login.key.lost-1");
    fs::write(&taken, [1; 32]).unwrap();
    let check = crate::tests::key_check(tmp.path());
    disk.retire_from(1).unwrap();
    check();
    assert!(fs::read(taken).unwrap() == [1; 32]);
    assert!(fs::read(disk.key_dir.join("login.key.lost-2")).unwrap() == key[..]);
    assert!(!disk.key().exists());
}

fn replace(path: &Path, bytes: &[u8], existing: bool) -> Result<()> {
    let temp = path.with_added_extension("pending");
    discard_temp(&temp)?;
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temp)?;
    checkpoint();
    f.write_all(bytes)?;
    checkpoint();
    f.sync_all()?;
    checkpoint();
    if existing {
        fs::rename(&temp, path)?;
    } else {
        move_new(&temp, path)?;
    }
    checkpoint();
    sync_rename(path)?;
    checkpoint();
    Ok(())
}
pub struct Disk {
    guard: File,
    pub dir: PathBuf,
    pub key_dir: PathBuf,
}
impl Drop for Disk {
    fn drop(&mut self) {
        // A concurrent fork can briefly share the file description before
        // close-on-exec. Release explicitly so an immediate reopen succeeds.
        let _ = self.guard.unlock();
    }
}
impl Disk {
    pub fn new(dir: PathBuf, key_dir: PathBuf) -> Result<Self> {
        if dir == key_dir {
            return Err(Error::Unsafe);
        }
        directory(&dir)?;
        let guard = private(&dir.join(".lock"), true)?;
        guard.try_lock().map_err(|_| Error::Busy)?;
        discard_temp(&dir.join("login.mx.pending"))?;
        if key_dir.exists() && directory(&key_dir).is_ok() {
            let _ = discard_temp(&key_dir.join("login.key.pending"));
        }
        Ok(Self {
            guard,
            dir,
            key_dir,
        })
    }
    fn login(&self) -> PathBuf {
        self.dir.join("login.mx")
    }
    fn key(&self) -> PathBuf {
        self.key_dir.join("login.key")
    }
    /// A new store can create a missing key directory only under a writable Etc.
    pub fn check_key_parent(&self) -> Result<()> {
        if present(&self.key_dir)? {
            return Ok(());
        }
        let parent = self.key_dir.parent().ok_or(Error::Unsafe)?;
        let parent =
            CString::new(parent.as_os_str().as_encoded_bytes()).map_err(|_| Error::Unsafe)?;
        // SAFETY: parent is a live, NUL-terminated path. Use this process's effective IDs.
        if unsafe {
            libc::faccessat(
                libc::AT_FDCWD,
                parent.as_ptr(),
                libc::W_OK | libc::X_OK,
                libc::AT_EACCESS,
            )
        } == 0
        {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        Err(
            if error.kind() == ErrorKind::PermissionDenied
                || error.raw_os_error() == Some(libc::EROFS)
            {
                Error::Unsafe
            } else {
                Error::Io
            },
        )
    }
    pub fn login_present(&self) -> Result<bool> {
        present(&self.login())
    }
    pub fn read(&self) -> Result<Option<Vec<u8>>> {
        let path = self.login();
        let meta = match path.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
        if !meta.is_file() {
            return Err(Error::Unsafe);
        }
        #[cfg(test)]
        if FAIL_READ.with(|v| v.get()) {
            return Err(Error::Io);
        }
        let mut bytes = Vec::new();
        private(&path, false)?
            .take(MAX as u64 + 1)
            .read_to_end(&mut bytes)?;
        Ok(Some(bytes))
    }
    pub fn key_read(&self) -> Result<Key> {
        let missing_key = |e: std::io::Error| {
            if e.kind() == ErrorKind::NotFound {
                Error::KeyMissing
            } else {
                e.into()
            }
        };
        check_directory(self.key_dir.symlink_metadata().map_err(missing_key)?)?;
        let path = self.key();
        if path.symlink_metadata().map_err(missing_key)?.is_symlink() {
            return Err(Error::KeyMissing);
        }
        let mut f = private(&path, false)?;
        if f.metadata()?.len() != 32 {
            return Err(Error::KeyMissing);
        }
        let mut key = Key::default();
        #[cfg(test)]
        if FAIL_KEY_READ.with(|v| v.get()) {
            return Err(Error::Io);
        }
        f.read_exact(key.as_mut())?;
        Ok(key)
    }
    pub fn initial_key(&self) -> Result<Key> {
        directory(&self.key_dir)?;
        if fs::canonicalize(&self.key_dir)? == fs::canonicalize(&self.dir)? {
            return Err(Error::Unsafe);
        }
        if present(&self.key()).map_err(|_| Error::KeyMissing)? {
            let key = self.key_read()?;
            // A previous first use may have died just after rename.
            private(&self.key(), false)?.sync_all()?;
            sync_parent(&self.key())?;
            return Ok(key);
        }
        let key = crypto::new_key()?;
        self.key_write(&key)?;
        Ok(key)
    }
    pub fn key_write(&self, key: &Key) -> Result<()> {
        directory(&self.key_dir)?;
        if fs::canonicalize(&self.key_dir)? == fs::canonicalize(&self.dir)? {
            return Err(Error::Unsafe);
        }
        replace(&self.key(), key.as_ref(), false)
    }
    fn key_present(&self) -> Result<bool> {
        if !present(&self.key_dir)? {
            return Ok(false);
        }
        directory(&self.key_dir)?;
        match self.key().symlink_metadata() {
            Ok(meta) if meta.is_file() && meta.uid() == uid() => Ok(true),
            Ok(_) => Err(Error::Unsafe),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
    pub fn old_keys(&self) -> Option<usize> {
        match self.key_dir.symlink_metadata() {
            Ok(m) if m.is_dir() && m.uid() == uid() => {}
            Err(e) if e.kind() == ErrorKind::NotFound => return Some(0),
            _ => return None,
        }
        let mut count = 0;
        let entries = match fs::read_dir(&self.key_dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => return Some(0),
            Err(_) => return None,
        };
        for entry in entries {
            let entry = entry.ok()?;
            if entry
                .file_name()
                .as_encoded_bytes()
                .starts_with(b"login.key.lost-")
                && entry.file_type().ok()?.is_file()
            {
                count += 1;
            }
        }
        Some(count)
    }
    pub fn retire_key(&self) -> Result<()> {
        if self.key_present()? {
            self.retire_from(datetime::Utc::now().timestamp_millis())?;
        }
        Ok(())
    }
    fn retire_from(&self, mut stamp: i64) -> Result<()> {
        loop {
            let dst = self.key_dir.join(format!("login.key.lost-{stamp}"));
            match archive(&self.key(), &dst, false) {
                Err(Error::Busy) => stamp += 1,
                result => return result,
            }
        }
    }
    pub fn save(&self, bytes: &[u8], existing: bool) -> Result<()> {
        replace(&self.login(), bytes, existing)
    }
    pub fn reset(&self, key_file: bool) -> Result<()> {
        let path = self.login();
        let move_key = self.key_present()?;
        let mut stamp = datetime::Utc::now().timestamp_millis();
        let (lost, lost_key) = loop {
            let store = self.dir.join(format!("login.mx.lost-{stamp}"));
            let key = self.key_dir.join(format!("login.key.lost-{stamp}"));
            if !present(&store)? && !present(&key)? {
                break (store, key);
            }
            stamp += 1;
        };
        // Retire an obsolete key before the passphrase store can become
        // absent. A live key must stay put until its store is archived.
        if move_key && !key_file {
            archive(&self.key(), &lost_key, false)?;
            return archive(&path, &lost, true);
        }
        archive(&path, &lost, false)?;
        if move_key {
            archive(&self.key(), &lost_key, true)?;
        }
        Ok(())
    }
}
