// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! One immutable disk snapshot. Associated data always comes from the original bytes.
use crate::{
    Error, Result,
    codec::{self, Items, Reader, Table},
    crypto::{self, ITERATIONS, Key, Keys},
};
use zeroize::Zeroizing;
const MAGIC: &[u8; 8] = b"MXSECRET";
const WRAP: usize = 59;
const HEADER: usize = 107;
pub const MAX: usize = HEADER + 12 + codec::TABLE + 16 + codec::BODY;
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    Passphrase = 1,
    KeyFile = 2,
}
impl Mode {
    pub fn read(r: &mut Reader<'_>) -> Result<Self> {
        if r.take(8)? != MAGIC || r.array::<2>()? != 1u16.to_le_bytes() {
            return Err(Error::Tampered);
        }
        match r.array()? {
            [1] => Ok(Self::Passphrase),
            [2] => Ok(Self::KeyFile),
            _ => Err(Error::Tampered),
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Passphrase => "passphrase",
            Self::KeyFile => "key-file",
        }
    }
}
pub struct Image {
    pub bytes: Vec<u8>,
    pub mode: Mode,
    pub rounds: u32,
    pub salt: [u8; 32],
    pub generation: u64,
    pub table: Table,
    prefix: usize,
    nonce: [u8; 12],
}
impl Image {
    pub fn parse(bytes: Vec<u8>) -> Result<Self> {
        let mut r = Reader(&bytes);
        let mode = Mode::read(&mut r)?;
        let rounds = u32::from_le_bytes(r.array()?);
        if !(100_000..=10_000_000).contains(&rounds) {
            return Err(Error::Tampered);
        }
        let salt = r.array()?;
        r.take(60)?;
        let generation = r.number()?;
        if generation == 0 {
            return Err(Error::Tampered);
        }
        let table = codec::read_table(r.field(codec::TABLE)?)?;
        let prefix = bytes.len() - r.0.len();
        let nonce = r.array()?;
        if r.field(codec::BODY)?.len() < 16 {
            return Err(Error::Tampered);
        }
        r.finish()?;
        Ok(Self {
            bytes,
            mode,
            rounds,
            salt,
            generation,
            table,
            prefix,
            nonce,
        })
    }
    pub fn unwrap_master(&self, kek: &Key) -> Result<Key> {
        let bytes = &self.bytes;
        let plain = crypto::open(
            kek,
            bytes[47..WRAP].try_into().unwrap(),
            &bytes[..WRAP],
            &bytes[WRAP..HEADER],
        )
        .map_err(|_| match self.mode {
            Mode::KeyFile => Error::KeyMissing,
            Mode::Passphrase => Error::WrongPassphrase,
        })?;
        let mut master = Key::default();
        master.copy_from_slice(&plain);
        Ok(master)
    }
    pub fn unlock(&self, kek: &Key) -> Result<(Keys, Items)> {
        let keys = Keys::new(self.unwrap_master(kek)?)?;
        let items = self.decrypt(&keys.body)?;
        Ok((keys, items))
    }
    pub fn decrypt(&self, key: &Key) -> Result<Items> {
        let plain = crypto::open(
            key,
            self.nonce,
            &self.bytes[..self.prefix],
            &self.bytes[self.prefix + 16..],
        )?;
        codec::read_body(&plain, &self.table)
    }
    pub fn update(&self, keys: &Keys, table: &Table, items: &Items) -> Result<Self> {
        Self::write(
            self.bytes[..HEADER].to_vec(),
            keys,
            self.generation,
            table,
            items,
        )
    }
    pub fn fresh(
        mode: Mode,
        salt: [u8; 32],
        kek: &Key,
        generation: u64,
        table: &Table,
        items: &Items,
    ) -> Result<(Self, Keys)> {
        let keys = Keys::new(crypto::new_key()?)?;
        let mut bytes = MAGIC.to_vec();
        bytes.extend(1u16.to_le_bytes());
        bytes.push(mode as u8);
        bytes.extend(ITERATIONS.to_le_bytes());
        bytes.extend(salt);
        let nonce = crypto::random()?;
        bytes.extend(nonce);
        let mut wrapped = Zeroizing::new(Vec::with_capacity(48));
        wrapped.extend_from_slice(keys.master.as_ref());
        crypto::seal(kek, nonce, &bytes, &mut wrapped)?;
        bytes.extend_from_slice(&wrapped);
        Ok((Self::write(bytes, &keys, generation, table, items)?, keys))
    }
    fn write(
        mut bytes: Vec<u8>,
        keys: &Keys,
        generation: u64,
        table: &Table,
        items: &Items,
    ) -> Result<Self> {
        let (clear, mut body) = codec::encode(table, items)?;
        bytes.extend(
            generation
                .checked_add(1)
                .ok_or(Error::Invalid)?
                .to_le_bytes(),
        );
        codec::field(&mut bytes, &clear);
        let nonce = crypto::random()?;
        crypto::seal(&keys.body, nonce, &bytes, &mut body)?;
        bytes.extend(nonce);
        codec::field(&mut bytes, &body);
        Self::parse(bytes)
    }
}
impl Drop for Image {
    fn drop(&mut self) {
        for attrs in self.table.values_mut() {
            codec::wipe_attrs(attrs)
        }
    }
}
