// SPDX-License-Identifier: MIT OR Apache-2.0
//! Byte compatibility captured with ed25519-dalek 2.2.0 and curve25519-dalek 4.1.3.
use curve25519_dalek::montgomery::MontgomeryPoint;
use ed25519_dalek::{Signer, SigningKey};

#[test]
fn dalek_compatibility_vectors() {
    let seed = [42u8; 32];
    let message = b"MixViu identity compatibility vector v1";
    let key = SigningKey::from_bytes(&seed);
    assert_eq!(
        hex::encode(key.verifying_key().to_bytes()),
        "197f6b23e16c8532c6abc838facd5ea789be0c76b2920334039bfa8b3d368d61"
    );
    let signature = key.sign(message);
    assert_eq!(
        hex::encode(signature.to_bytes()),
        "9007c2e89812b009b95e34e0690ad18163ad3d3f10b6eeb890877d59b8cad8fa31ee43349cf6b9ce51159b31484e80382c818bad696c19c3c57d50f85bd91e0c"
    );
    key.verifying_key()
        .verify_strict(message, &signature)
        .unwrap();
    let private = [23u8; 32];
    // hostd derives directly; wg_key clamps the stored private key first.
    let hostd_public = MontgomeryPoint::mul_base_clamped(private).to_bytes();
    let mut clamped = private;
    clamped[0] &= 248;
    clamped[31] &= 127;
    clamped[31] |= 64;
    let wg_public = MontgomeryPoint::mul_base_clamped(clamped).to_bytes();
    assert_eq!(
        hex::encode(hostd_public),
        "f13fef3efa9598a2a23fc756bf688fe8bbd7f6cf9528bbaef3b4442688f0ab31"
    );
    assert_eq!(wg_public, hostd_public);
}
