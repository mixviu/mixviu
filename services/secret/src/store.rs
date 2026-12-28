// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use crate::{
    Error, Result,
    codec::{Items, Table},
    crypto::{self, ITERATIONS, Keys},
    disk::Disk,
    format::{Image, Mode},
    history::History,
};
use std::path::PathBuf;
use zeroize::Zeroizing;

pub struct Store {
    pub(crate) history: History,
    disk: Disk,
    pub(crate) image: Option<Image>,
    pub(crate) open: Option<(Keys, Items)>,
    fault: Option<Error>,
    pub(crate) move_refused: bool,
    pub(crate) old_keys: Option<usize>,
    pub(crate) reloads: u64,
}
impl Store {
    /// The parent directories must already exist. No Bus registration occurs
    /// until key-file auto-unlock has completed or a fault has been recorded.
    pub fn load(dir: PathBuf, key_dir: PathBuf) -> Result<Self> {
        let disk = Disk::new(dir, key_dir)?;
        let mut store = Self {
            history: History::new(disk.dir.join("history")),
            old_keys: disk.old_keys(),
            reloads: 0,
            move_refused: false,
            disk,
            image: None,
            open: None,
            fault: None,
        };
        let _ = store.reload(store.disk.read());
        store.history.lifecycle("start", store.state());
        Ok(store)
    }
    // Keep the process lock and audit trail across recovery. Never use a
    // previous table or protection mode to interpret the replacement file.
    fn reload(&mut self, bytes: Result<Option<Vec<u8>>>) -> Result<()> {
        self.reloads = self.reloads.wrapping_add(1);
        self.lock();
        self.image = None;
        self.fault = None;
        self.image = bytes
            .and_then(|bytes| bytes.map(Image::parse).transpose())
            .inspect_err(|e| self.fault = Some(*e))?;
        if self.image.is_none() {
            self.disk
                .check_key_parent()
                .inspect_err(|e| self.fault = Some(*e))?;
        }
        if self.mode() == Mode::KeyFile {
            self.open_key()?;
        }
        Ok(())
    }
    pub(crate) fn check_absence(&mut self) -> Result<()> {
        if self.image.is_none() {
            if self.fault == Some(Error::Changed) {
                return Err(Error::Changed);
            }
            if self.fault.is_none() {
                self.disk
                    .login_present()
                    .and_then(|present| {
                        if present {
                            Err(Error::Changed)
                        } else {
                            self.disk.check_key_parent()
                        }
                    })
                    .inspect_err(|e| self.fault = Some(*e))?;
            }
        }
        Ok(())
    }
    pub(crate) fn refresh_for_unlock(&mut self) -> Result<()> {
        if self.fatal() {
            return Err(self.fault.unwrap());
        }
        let bytes = self.disk.read();
        let current = self.image.as_ref().map(|i| i.bytes.as_slice());
        let same_bytes = bytes.as_ref().is_ok_and(|b| b.as_deref() == current);
        if same_bytes && current.is_some() && self.fault == Some(Error::Tampered) {
            return Err(Error::Tampered);
        }
        if self.fault.is_some() || !same_bytes {
            self.count_keys();
            return self.reload(bytes);
        }
        if let Some(image) = &self.image
            && image.mode == Mode::KeyFile
            && self.open.is_some()
        {
            self.check_key(image).inspect_err(|e| {
                self.lock();
                self.fault = Some(*e);
                self.count_keys();
            })?;
        }
        Ok(())
    }
    pub fn state(&self) -> &'static str {
        match (self.fault, &self.image, &self.open) {
            (Some(Error::Tampered), _, _) => "damaged",
            (Some(e), _, _) => e.code(),
            (_, None, _) => "absent",
            (_, _, None) => "locked",
            _ => "unlocked",
        }
    }
    pub(crate) fn mode(&self) -> Mode {
        self.image.as_ref().map_or(Mode::KeyFile, |i| i.mode)
    }
    pub(crate) fn generation(&self) -> u64 {
        self.image.as_ref().map_or(0, |i| i.generation)
    }
    pub fn lock(&mut self) {
        self.open = None;
    }
    pub(crate) fn table(&self) -> Result<Option<&Table>> {
        if let Some(e) = self.fault
            && e != Error::KeyMissing
        {
            return Err(e);
        }
        Ok(self.image.as_ref().map(|i| &i.table))
    }
    pub(crate) fn items(&self) -> Result<&Items> {
        self.open
            .as_ref()
            .map(|o| &o.1)
            .ok_or(self.fault.unwrap_or(Error::Locked))
    }
    fn verify(&mut self, key: &crypto::Key) -> Result<()> {
        let image = self.image.as_ref().ok_or(Error::Tampered)?;
        match image.unlock(key) {
            Ok(open) => {
                self.open = Some(open);
                self.fault = None;
                if image.mode == Mode::Passphrase {
                    let _ = self.retire_key();
                    if let Some(error) = self.fault {
                        return Err(error);
                    }
                }
                Ok(())
            }
            Err(e) => {
                if e != Error::WrongPassphrase {
                    self.fault = Some(e)
                }
                Err(e)
            }
        }
    }
    pub fn unlock_key(&mut self) -> Result<()> {
        self.refresh_for_unlock()?;
        self.open_key()
    }
    pub(crate) fn open_key(&mut self) -> Result<()> {
        if self.mode() != Mode::KeyFile {
            return Err(Error::Invalid);
        }
        if self.open.is_some() || self.image.is_none() {
            return Ok(());
        }
        self.disk
            .key_read()
            .and_then(|key| self.verify(&key))
            .inspect_err(|e| {
                self.fault = Some(*e);
                self.count_keys();
            })
    }
    pub async fn unlock_passphrase(&mut self, pass: Zeroizing<Vec<u8>>) -> Result<()> {
        self.refresh_for_unlock()?;
        let image = self.image.as_ref().ok_or(Error::Locked)?;
        if self.open.is_some() || image.mode != Mode::Passphrase {
            return Err(Error::Invalid);
        }
        let key = crypto::derive(pass, image.salt, image.rounds).await?;
        let result = self.verify(&key);
        let outcome = result.as_ref().map_or_else(|e| e.code(), |_| "ok");
        self.history.lifecycle("secret.unlock", outcome);
        result
    }
    fn check_files(&self) -> Result<()> {
        if self.disk.read()?.as_deref() != self.image.as_ref().map(|i| i.bytes.as_slice()) {
            return Err(Error::Changed);
        }
        if let Some(image) = &self.image
            && image.mode == Mode::KeyFile
        {
            self.check_key(image)?;
        }
        Ok(())
    }
    fn check_key(&self, image: &Image) -> Result<()> {
        image.unwrap_master(&self.disk.key_read()?).map(drop)
    }
    fn unchanged(&mut self) -> Result<()> {
        self.check_files()
            .map_err(|e| match e {
                Error::KeyMissing => Error::Changed,
                _ => e,
            })
            .inspect_err(|e| {
                self.lock();
                self.fault = Some(*e);
                self.count_keys();
            })
    }
    pub(crate) fn count_keys(&mut self) {
        self.old_keys = self.disk.old_keys();
    }
    fn retire_key(&mut self) -> Result<()> {
        let result = self.written(self.disk.retire_key());
        self.move_refused = result.is_err() && !self.fatal();
        self.count_keys();
        result
    }
    pub(crate) fn fatal(&self) -> bool {
        matches!(
            self.fault,
            Some(Error::DirectorySync | Error::ResetIncomplete)
        )
    }
    fn written<T>(&mut self, result: Result<T>) -> Result<T> {
        if let Err(e @ (Error::DirectorySync | Error::ResetIncomplete)) = result {
            self.lock();
            self.fault = Some(e);
        }
        result
    }
    pub(crate) fn commit(&mut self, table: Table, items: Items) -> Result<()> {
        if let Some(e) = self.fault {
            return Err(e);
        }
        self.unchanged()?;
        if let (Some(image), Some((keys, _))) = (&self.image, &self.open) {
            let next = image.update(keys, &table, &items)?;
            self.written(self.disk.save(&next.bytes, true))?;
            self.image = Some(next);
            self.open.as_mut().unwrap().1 = items;
        } else if self.image.is_none() && !items.is_empty() {
            let key = self.written(self.disk.initial_key())?;
            let (next, keys) =
                Image::fresh(Mode::KeyFile, crypto::random()?, &key, 0, &table, &items)?;
            self.written(self.disk.save(&next.bytes, false))?;
            self.image = Some(next);
            self.open = Some((keys, items));
        } else {
            return Err(Error::Locked);
        }
        Ok(())
    }
    /// Enable or change a passphrase with Some, disable with None.
    /// The previous master is retired before any further item writes.
    pub async fn change_protection(&mut self, pass: Option<Zeroizing<Vec<u8>>>) -> Result<()> {
        let generation = self.generation();
        let image = self.image.as_ref().ok_or(Error::Locked)?;
        let (_, items) = self.open.as_ref().ok_or(Error::Locked)?;
        let salt = crypto::random()?;
        let (mode, kek) = match pass {
            Some(pass) if !pass.is_empty() => {
                if image.mode == Mode::Passphrase {
                    let old = crypto::derive(pass.clone(), image.salt, image.rounds).await?;
                    if image.unwrap_master(&old).is_ok() {
                        return Err(Error::Invalid);
                    }
                }
                (
                    Mode::Passphrase,
                    crypto::derive(pass, salt, ITERATIONS).await?,
                )
            }
            None if image.mode == Mode::Passphrase => (Mode::KeyFile, crypto::new_key()?),
            _ => return Err(Error::Invalid),
        };
        let (next, new_keys) = Image::fresh(mode, salt, &kek, generation, &image.table, items)?;
        self.unchanged()?;
        if mode == Mode::KeyFile {
            self.retire_key()?;
            self.written(self.disk.key_write(&kek))?;
        }
        self.written(self.disk.save(&next.bytes, true))?;
        self.image = Some(next);
        self.open.as_mut().unwrap().0 = new_keys;
        if mode == Mode::Passphrase {
            // The new image is committed. Latch a fatal sync failure without
            // inviting a retry of the protection change.
            let _ = self.retire_key();
        }
        self.history.lifecycle("change_protection", "ok");
        Ok(())
    }
    pub(crate) fn reset(&mut self) -> Result<()> {
        if self.state() == "absent" {
            return Err(Error::Missing);
        }
        if self.fatal() {
            return Err(self.fault.unwrap());
        }
        let result = self.written(self.disk.reset(self.mode() == Mode::KeyFile));
        self.count_keys();
        result?;
        self.move_refused = false;
        self.lock();
        self.image = None;
        self.fault = None;
        Ok(())
    }
}
