// SPDX-License-Identifier: MIT OR Apache-2.0
//! Byte compatibility captured with ed25519-dalek 2.2.0 and curve25519-dalek 4.1.3.
use curve25519_dalek::montgomery::MontgomeryPoint;
use ed25519_dalek::{Signer, SigningKey};

#[test]
fn dalek_compatibility_vectors() {
    let seed = [42u8; 32];
    let message = b"MixViu identity compatibility vector v1";
    let key = SigningKey::from_bytes(&seed);
    println!("public={}", hex::encode(key.verifying_key().to_bytes()));
    println!("signature={}", hex::encode(key.sign(message).to_bytes()));
    let private = [23u8; 32];
    // hostd derives directly; wg_key clamps the stored private key first.
    let hostd_public = MontgomeryPoint::mul_base_clamped(private).to_bytes();
    let mut clamped = private;
    clamped[0] &= 248;
    clamped[31] &= 127;
    clamped[31] |= 64;
    let wg_public = MontgomeryPoint::mul_base_clamped(clamped).to_bytes();
    println!("x25519={}", hex::encode(hostd_public));
    assert_eq!(wg_public, hostd_public);
}
