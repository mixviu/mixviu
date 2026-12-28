// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Files live in private directories under a single process lock.
use crate::{Error, Result, crypto::Key, format::MAX};
use std::{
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
fn discard_temp(path: &Path) -> Result<()> {
    let temp = path.with_extension("pending");
    if temp.try_exists()? {
        private(&temp, false)?;
        fs::remove_file(&temp)?;
        sync_parent(&temp)?;
    }
    Ok(())
}
fn replace(path: &Path, bytes: &[u8]) -> Result<()> {
    let temp = path.with_extension("pending");
    discard_temp(path)?;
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
    fs::rename(&temp, path)?;
    checkpoint();
    // After rename the caller must adopt the new snapshot even on a
    // directory sync failure. Exit before another operation can use stale state.
    if sync_parent(path).is_err() {
        std::process::exit(1)
    }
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
        discard_temp(&dir.join("login.mx"))?;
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
        match path.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            other => {
                other?;
            }
        }
        let mut bytes = Vec::new();
        private(&path, false)?
            .take(MAX as u64 + 1)
            .read_to_end(&mut bytes)?;
        Ok(Some(bytes))
    }
    pub fn key_read(&self) -> Result<Key> {
        let read = || -> Result<Key> {
            directory(&self.key_dir)?;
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
    pub fn key_write(&self, key: &Key) -> Result<()> {
        directory(&self.key_dir)?;
        if fs::canonicalize(&self.key_dir)? == fs::canonicalize(&self.dir)? {
            return Err(Error::Unsafe);
        }
        replace(&self.key(), key.as_ref())
    }
    pub fn key_remove(&self) -> Result<()> {
        if !self.key_dir.try_exists()? {
            return Ok(());
        }
        directory(&self.key_dir)?;
        discard_temp(&self.key())?;
        if self.key().try_exists()? {
            private(&self.key(), false)?;
            fs::remove_file(self.key())?;
            checkpoint();
            sync_parent(&self.key())?;
            checkpoint();
        }
        Ok(())
    }
    pub fn save(&self, bytes: &[u8]) -> Result<()> {
        replace(&self.login(), bytes)
    }
    pub fn reset(&self) -> Result<()> {
        let path = self.login();
        let lost = self.dir.join(format!(
            "login.mx.lost-{}",
            datetime::Utc::now().timestamp_millis()
        ));
        if lost.try_exists()? {
            return Err(Error::Busy);
        }
        fs::rename(&path, &lost)?;
        sync_parent(&path)?;
        Ok(())
    }
}
