// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use aes::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit, block_padding::Pkcs7};
use crypto_bigint::{Encoding, U256, U1024, const_monty_params, modular::ConstMontyForm};
use ring::{
    hkdf,
    rand::{SecureRandom, SystemRandom},
};
use zeroize::Zeroizing;

const_monty_params!(
    Oakley,
    U1024,
    concat!(
        "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74",
        "020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F1437",
        "4FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED",
        "EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE65381FFFFFFFFFFFFFFFF",
    )
);
type Group = ConstMontyForm<Oakley, { U1024::LIMBS }>;
type Encryptor = cbc::Encryptor<aes::Aes128>;
type Decryptor = cbc::Decryptor<aes::Aes128>;
type Key = Zeroizing<[u8; 16]>;

#[derive(Clone, Copy, Debug)]
pub(super) struct CryptoError;

pub(super) fn exchange(peer: &[u8]) -> Result<([u8; 128], Key), CryptoError> {
    let peer = peer_key(peer)?;
    let mut bytes = Zeroizing::new([0; 32]);
    let random = SystemRandom::new();
    let exponent = loop {
        random.fill(&mut *bytes).map_err(|_| CryptoError)?;
        let candidate = Zeroizing::new(U256::from_be_bytes(*bytes));
        if *candidate > U256::ONE {
            break candidate;
        }
    };
    let (public, key) = derive(&exponent, peer)?;
    Ok((public, key))
}

fn peer_key(bytes: &[u8]) -> Result<U1024, CryptoError> {
    let mut padded = [0; 128];
    let start = padded.len().checked_sub(bytes.len()).ok_or(CryptoError)?;
    padded[start..].copy_from_slice(bytes);
    let peer = U1024::from_be_bytes(padded);
    let upper = Group::MODULUS.as_ref().wrapping_sub(&U1024::ONE);
    if peer <= U1024::ONE || peer >= upper {
        return Err(CryptoError);
    }
    Ok(peer)
}

struct AesKeyLength;
impl hkdf::KeyType for AesKeyLength {
    fn len(&self) -> usize {
        16
    }
}

// The exponentiation covers the type's full width. Production uses U256.
fn derive<const LIMBS: usize>(
    exponent: &crypto_bigint::Uint<LIMBS>,
    peer: U1024,
) -> Result<([u8; 128], Key), CryptoError> {
    let public = Group::new(&U1024::from(2u8)).pow(exponent).retrieve();
    let shared = Zeroizing::new(Group::new(&peer).pow(exponent));
    let integer = Zeroizing::new(shared.retrieve());
    let bytes = Zeroizing::new(integer.to_be_bytes());
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &[]).extract(&*bytes);
    let mut key = Zeroizing::new([0; 16]);
    prk.expand(&[], AesKeyLength)
        .map_err(|_| CryptoError)?
        .fill(&mut *key)
        .map_err(|_| CryptoError)?;
    Ok((public.to_be_bytes(), key))
}

pub(super) fn seal(
    key: &[u8; 16],
    value: &[u8],
) -> Result<([u8; 16], Zeroizing<Vec<u8>>), CryptoError> {
    let mut iv = [0; 16];
    SystemRandom::new().fill(&mut iv).map_err(|_| CryptoError)?;
    Ok((iv, encrypt(key, &iv, value)?))
}

fn encrypt(key: &[u8; 16], iv: &[u8; 16], value: &[u8]) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    let mut bytes = Zeroizing::new(vec![0; value.len().checked_add(16).ok_or(CryptoError)?]);
    let size = Encryptor::new(key.into(), iv.into())
        .encrypt_padded_b2b::<Pkcs7>(value, &mut bytes)
        .map_err(|_| CryptoError)?
        .len();
    bytes.truncate(size);
    Ok(bytes)
}

pub(super) fn open(
    key: &[u8; 16],
    iv: &[u8],
    mut bytes: Zeroizing<Vec<u8>>,
) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    let size = Decryptor::new_from_slices(key, iv)
        .map_err(|_| CryptoError)?
        .decrypt_padded::<Pkcs7>(&mut bytes)
        .map_err(|_| CryptoError)?
        .len();
    bytes.truncate(size);
    Ok(bytes)
}

#[cfg(test)]
#[path = "secrets_crypto_tests.rs"]
mod tests;
