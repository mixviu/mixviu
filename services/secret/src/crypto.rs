// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The only key derivation and AEAD boundary. No application or transport types.
use crate::{Error, Result};
use ring::{
    aead, hkdf, pbkdf2,
    rand::{SecureRandom, SystemRandom},
};
use std::num::NonZeroU32;
use zeroize::{Zeroize, Zeroizing};

pub type Key = Zeroizing<[u8; 32]>;
pub const ITERATIONS: u32 = 600_000;

pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    fill(&mut bytes)?;
    Ok(bytes)
}
fn fill(bytes: &mut [u8]) -> Result<()> {
    SystemRandom::new().fill(bytes).map_err(|_| Error::Crypto)
}
pub fn new_key() -> Result<Key> {
    let mut key = Key::default();
    fill(key.as_mut())?;
    Ok(key)
}

pub async fn derive(pass: Zeroizing<Vec<u8>>, salt: [u8; 32], rounds: u32) -> Result<Key> {
    if !(100_000..=10_000_000).contains(&rounds) {
        return Err(Error::Tampered);
    }
    tokio::task::spawn_blocking(move || {
        let mut key = Key::default();
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            NonZeroU32::new(rounds).unwrap(),
            &salt,
            &pass,
            key.as_mut(),
        );
        key
    })
    .await
    .map_err(|_| Error::Crypto)
}

pub struct Keys {
    pub master: Key,
    pub body: Key,
}
impl Keys {
    pub fn new(master: Key) -> Result<Self> {
        let mut body = Key::default();
        hkdf::Salt::new(hkdf::HKDF_SHA256, &[])
            .extract(master.as_ref())
            .expand(&[b"mixviu secret body v1"], hkdf::HKDF_SHA256)
            .and_then(|okm| okm.fill(body.as_mut()))
            .map_err(|_| Error::Crypto)?;
        Ok(Self { master, body })
    }
}
impl Drop for Keys {
    fn drop(&mut self) {
        self.master.zeroize();
        self.body.zeroize();
        #[cfg(test)]
        WIPED.with(|v| v.set(self.master.iter().chain(self.body.iter()).all(|x| *x == 0)));
    }
}
#[cfg(test)]
thread_local! {pub static WIPED:std::cell::Cell<bool> = const {std::cell::Cell::new(false)};}

fn cipher(key: &Key) -> Result<aead::LessSafeKey> {
    aead::UnboundKey::new(&aead::AES_256_GCM, key.as_ref())
        .map(aead::LessSafeKey::new)
        .map_err(|_| Error::Crypto)
}
pub fn seal(key: &Key, nonce: [u8; 12], ad: &[u8], bytes: &mut Vec<u8>) -> Result<()> {
    cipher(key)?
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(ad),
            bytes,
        )
        .map_err(|_| Error::Crypto)
}
pub fn open(key: &Key, nonce: [u8; 12], ad: &[u8], bytes: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let mut out = Zeroizing::new(bytes.to_vec());
    let n = cipher(key)?
        .open_in_place(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(ad),
            &mut out,
        )
        .map_err(|_| Error::Tampered)?
        .len();
    out.truncate(n);
    Ok(out)
}
