// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Files live in private directories under a single process lock.
use crate::{
    Error, Result,
    crypto::{self, Key},
    format::{Image, MAX, Mode},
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
    let m = path.symlink_metadata()?;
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
        .open(path)?;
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
    pub static FAIL_REMOVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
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
fn read_image(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    private(path, false)?
        .take(MAX as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

enum ArchiveUse {
    Unneeded,
    Uncertain,
    Match(PathBuf),
}

// Only a recognised passphrase header rules out a dependency without
// authenticating the body. Any failure leaves the answer uncertain.
fn opens_archive(mut file: impl Read, key: &Key) -> Result<bool> {
    let mut prefix = [0; 11];
    file.read_exact(&mut prefix)?;
    if Mode::read(&mut crate::codec::Reader(&prefix))? == Mode::Passphrase {
        return Ok(false);
    }
    let mut bytes = prefix.to_vec();
    file.take((MAX + 1 - prefix.len()) as u64)
        .read_to_end(&mut bytes)?;
    Image::parse(bytes)?.unlock(key)?;
    Ok(true)
}

#[test]
fn archive_collision_keeps_both_keys_and_allows_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let disk = Disk::new(tmp.path().join("store"), tmp.path().join("keys")).unwrap();
    let key = disk.initial_key().unwrap();
    let path = disk.key_dir.join("login.key.lost-1");
    fs::write(&path, [1; 32]).unwrap();
    assert_eq!(disk.archive_key(&path), Err(Error::Busy));
    assert!(fs::read(&path).unwrap() == [1; 32]);
    assert!(disk.key_read().unwrap() == key);
    disk.archive_key(&disk.spare_key_path().unwrap()).unwrap();
    assert!(!disk.key().exists());
}

#[test]
fn passphrase_archive_reads_only_mode_prefix() {
    let mut file = std::io::Cursor::new(b"MXSECRET\x01\x00\x01unread body");
    assert!(!opens_archive(&mut file, &Key::default()).unwrap());
    assert_eq!(file.position(), 11);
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
        discard_temp(&dir.join("login.pending"))?;
        if key_dir.exists() && directory(&key_dir).is_ok() {
            for name in ["login.key.pending", "login.pending"] {
                let _ = discard_temp(&key_dir.join(name));
            }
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
    pub fn read(&self) -> Result<Option<Vec<u8>>> {
        let path = self.login();
        present(&path)?.then(|| read_image(&path)).transpose()
    }
    pub fn key_read(&self) -> Result<Key> {
        directory(&self.key_dir)?;
        let read = || -> Result<Key> {
            let mut f = private(&self.key(), false)?;
            if f.metadata()?.len() != 32 {
                return Err(Error::KeyMissing);
            }
            let mut key = Key::default();
            f.read_exact(key.as_mut())?;
            Ok(key)
        };
        read().map_err(|_| Error::KeyMissing)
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
            let ArchiveUse::Match(path) = self.archive_use(&key)? else {
                return Ok(key);
            };
            self.archive_key(&path)?;
        }
        let key = crypto::new_key()?;
        self.key_write(&key)?;
        Ok(key)
    }
    fn archive_use(&self, key: &Key) -> Result<ArchiveUse> {
        let mut usage = ArchiveUse::Unneeded;
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(stamp) = name.to_str().and_then(|s| s.strip_prefix("login.mx.lost-")) else {
                continue;
            };
            if stamp.parse::<u64>().is_err() {
                continue;
            }
            let lost_key = self.key_dir.join(format!("login.key.lost-{stamp}"));
            if present(&lost_key)? {
                continue;
            }
            if !entry.file_type()?.is_file() {
                usage = ArchiveUse::Uncertain;
                continue;
            }
            match private(&entry.path(), false).and_then(|file| opens_archive(file, key)) {
                Ok(true) => return Ok(ArchiveUse::Match(lost_key)),
                Ok(false) => {}
                Err(_) => usage = ArchiveUse::Uncertain,
            }
        }
        Ok(usage)
    }
    fn archive_key(&self, path: &Path) -> Result<()> {
        // An interrupted reset may have missed the collection directory sync.
        sync_rename(&self.login())?;
        checkpoint();
        // No rename has yet committed in this cleanup. A refused move is retryable.
        archive(&self.key(), path, false)
    }
    fn spare_key_path(&self) -> Result<PathBuf> {
        let mut stamp = datetime::Utc::now().timestamp_millis();
        loop {
            let path = self.key_dir.join(format!("login.key.lost-{stamp}"));
            if !present(&path)? && !present(&self.dir.join(format!("login.mx.lost-{stamp}")))? {
                return Ok(path);
            }
            stamp += 1;
        }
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
        if !present(&self.key())? {
            return Ok(false);
        }
        let meta = self.key().symlink_metadata()?;
        if !meta.is_file() || meta.uid() != uid() {
            return Err(Error::Unsafe);
        }
        Ok(true)
    }
    pub fn key_remove(&self) -> Result<()> {
        #[cfg(test)]
        if FAIL_REMOVE.with(|f| f.replace(false)) {
            return Err(Error::Io);
        }
        if !self.key_present()? {
            return Ok(());
        }
        let usage = match self.key_read() {
            Ok(key) => self.archive_use(&key)?,
            Err(_) => ArchiveUse::Uncertain,
        };
        match usage {
            ArchiveUse::Match(path) => self.archive_key(&path),
            ArchiveUse::Uncertain => self.archive_key(&self.spare_key_path()?),
            ArchiveUse::Unneeded => {
                fs::remove_file(self.key())?;
                checkpoint();
                sync_parent(&self.key())?;
                checkpoint();
                Ok(())
            }
        }
    }
    pub fn save(&self, bytes: &[u8], existing: bool) -> Result<()> {
        replace(&self.login(), bytes, existing)
    }
    pub fn reset(&self, key_file: bool) -> Result<()> {
        let path = self.login();
        let stamp = datetime::Utc::now().timestamp_millis();
        let lost = self.dir.join(format!("login.mx.lost-{stamp}"));
        let lost_key = self.key_dir.join(format!("login.key.lost-{stamp}"));
        let move_key = self.key_present()?;
        if present(&lost)? || (move_key && present(&lost_key)?) {
            return Err(Error::Busy);
        }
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
