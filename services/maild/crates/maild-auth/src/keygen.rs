// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! DKIM keypair generation — RSA-2048 (PKCS1 PEM) and Ed25519 (PKCS8 PEM).
//!
//! Thin wrapper around `mail_auth::dkim::generate::DkimKeyPair` that
//! emits the on-disk shapes [`crate::signer::sign_with_config`] expects
//! to read back, plus the matching `_domainkey` DNS TXT record snippet.
//!
//! Output materials:
//! - `private_pem`: ready to drop into `mix:var/maild/dkim/...`
//! - `public_b64`: raw base64 (no DKIM wrapping), exposed so callers
//!   can rebuild a custom TXT record if `dns_txt_record` doesn't fit.
//! - `dns_txt_record`: the full `v=DKIM1;... p=...` value that goes
//!   into the `<selector>._domainkey.<domain>` TXT record.
//!
//! `t=s` is NOT included by default: the signer's parent-label walk-up
//! (`MailAuthSigner::lookup_active`) signs subdomain mail with the
//! org-domain key, which `t=s` would reject. Callers that pin one
//! selector to one exact domain can append `; t=s` themselves.

use crate::error::{Error, Result};
use crate::types::DkimAlgorithm;
use mail_auth::dkim::generate::DkimKeyPair;
use rsa::{pkcs1::DecodeRsaPublicKey, pkcs8::EncodePublicKey};
use zeroize::Zeroizing;

/// Maild requires at least 1024 bits for RSA per RFC 8301 §3.2. Mail-auth
/// 0.17.3's `generate_rsa` delegates to RSA without enforcing this DKIM floor.
/// Key generation is capped at 4096 bits and defaults to 2048 bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySpec {
    Rsa { bits: usize },
    Ed25519,
}

#[derive(Clone)]
pub struct DkimKeyMaterial {
    pub algorithm: DkimAlgorithm,
    pub private_pem: Zeroizing<String>,
    pub public_b64: String,
    pub dns_txt_record: String,
}

impl std::fmt::Debug for DkimKeyMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DkimKeyMaterial")
            .field("algorithm", &self.algorithm)
            .field("public_b64", &self.public_b64)
            .field("dns_txt_record", &self.dns_txt_record)
            .finish_non_exhaustive()
    }
}

/// Generate a fresh keypair using mail-auth's RustCrypto backend.
pub fn generate(spec: KeySpec) -> Result<DkimKeyMaterial> {
    match spec {
        KeySpec::Rsa { bits } => {
            if bits < 1024 {
                return Err(Error::KeyLoad(format!(
                    "RSA key size {bits} is below the 1024-bit floor"
                )));
            }
            if bits > 4096 {
                return Err(Error::KeyLoad(format!(
                    "RSA key size {bits} exceeds the 4096-bit maximum"
                )));
            }
            let (private, public) = DkimKeyPair::generate_rsa(bits)
                .map_err(|_| Error::KeyLoad(format!("RSA key generation failed for {bits} bits")))?
                .into_inner();
            let private = Zeroizing::new(private);
            let private_pem = pem_encode("RSA PRIVATE KEY", &private);
            let key = rsa::PublicKey::from_pkcs1_der(&public)
                .map_err(|e| Error::KeyLoad(format!("RSA public key: {e}")))?;
            let public = key
                .to_public_key_der()
                .map_err(|e| Error::KeyLoad(format!("RSA SPKI: {e}")))?;
            let public_b64 = base64_encode(public.as_bytes());
            let dns_txt_record = format!("v=DKIM1; k=rsa; p={public_b64}");
            Ok(DkimKeyMaterial {
                algorithm: DkimAlgorithm::RsaSha256,
                private_pem,
                public_b64,
                dns_txt_record,
            })
        }
        KeySpec::Ed25519 => {
            let (private, public) = DkimKeyPair::generate_ed25519()
                .map_err(|_| Error::KeyLoad("Ed25519 key generation failed".into()))?
                .into_inner();
            let private = Zeroizing::new(private);
            let private_pem = pem_encode("PRIVATE KEY", &private);
            let public_b64 = base64_encode(&public);
            let dns_txt_record = format!("v=DKIM1; k=ed25519; p={public_b64}");
            Ok(DkimKeyMaterial {
                algorithm: DkimAlgorithm::Ed25519Sha256,
                private_pem,
                public_b64,
                dns_txt_record,
            })
        }
    }
}

/// Derive the DNS key from the installed PEM, without generating a new key.
pub fn public_record(pem: &[u8]) -> Result<String> {
    use rsa::{pkcs1::DecodeRsaPrivateKey, pkcs8::DecodePrivateKey};
    use rustls_pki_types::{PrivateKeyDer, pem::PemObject};
    let der = Zeroizing::new(
        PrivateKeyDer::from_pem_slice(pem)
            .map_err(|_| Error::KeyLoad("invalid private PEM".into()))?,
    );
    if crate::signer::detect_der_algorithm(&der)? == DkimAlgorithm::Ed25519Sha256 {
        let PrivateKeyDer::Pkcs8(der) = &*der else {
            return Err(Error::KeyLoad("Ed25519 requires PKCS8".into()));
        };
        let key =
            mail_auth::crypto::Ed25519Key::from_pkcs8_maybe_unchecked_der(der.secret_pkcs8_der())
                .map_err(|_| Error::KeyLoad("invalid Ed25519 private key".into()))?;
        return Ok(format!(
            "v=DKIM1; k=ed25519; p={}",
            base64_encode(&key.public_key())
        ));
    }
    let key = match &*der {
        PrivateKeyDer::Pkcs1(der) => rsa::PrivateKey::from_pkcs1_der(der.secret_pkcs1_der())
            .map_err(|_| Error::KeyLoad("invalid PKCS1 RSA private key".into()))?,
        PrivateKeyDer::Pkcs8(der) => rsa::PrivateKey::from_pkcs8_der(der.secret_pkcs8_der())
            .map_err(|_| Error::KeyLoad("invalid PKCS8 RSA private key".into()))?,
        _ => return Err(Error::KeyLoad("unsupported RSA private key".into())),
    };
    let public = key
        .to_public_key()
        .to_public_key_der()
        .map_err(|e| Error::KeyLoad(e.to_string()))?;
    Ok(format!(
        "v=DKIM1; k=rsa; p={}",
        base64_encode(public.as_bytes())
    ))
}

/// Compare the published key bytes and algorithm; TXT chunks are joined by DNS.
/// RSA must be SPKI: a legacy PKCS1 record is reported as a mismatch.
pub fn record_matches(pem: &[u8], txt: &str) -> Result<bool> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    fn tags(txt: &str) -> Option<std::collections::BTreeMap<&str, &str>> {
        let mut tags = std::collections::BTreeMap::new();
        for tag in txt.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            let (name, value) = tag.split_once('=')?;
            if tags.insert(name.trim(), value.trim()).is_some() {
                return None;
            }
        }
        Some(tags)
    }
    let expected = public_record(pem)?;
    let Some(want) = tags(&expected) else {
        unreachable!()
    };
    let Some(got) = tags(txt) else {
        return Ok(false);
    };
    let decode = |value: Option<&&str>| {
        value.and_then(|s| {
            STANDARD
                .decode(
                    s.chars()
                        .filter(|c| !c.is_ascii_whitespace())
                        .collect::<String>(),
                )
                .ok()
        })
    };
    Ok(got.get("v").is_none_or(|v| *v == "DKIM1")
        && got.get("k").copied().unwrap_or("rsa") == want["k"]
        && decode(got.get("p")).is_some_and(|key| Some(key) == decode(want.get("p"))))
}

/// Wrap DER bytes in a 64-char-wrapped PEM envelope. `label` is the
/// `-----BEGIN <label>-----` content (e.g. `"RSA PRIVATE KEY"` for
/// PKCS1, `"PRIVATE KEY"` for PKCS8). Matches OpenSSL's output so
/// `rustls_pki_types::PrivateKeyDer::from_pem_slice` round-trips.
fn pem_encode(label: &str, der: &[u8]) -> Zeroizing<String> {
    use std::fmt::Write as _;
    let b64 = Zeroizing::new(base64_encode(der));
    let mut out = Zeroizing::new(String::with_capacity(
        b64.len() + b64.len().div_ceil(64) + label.len() * 2 + 32,
    ));
    writeln!(out, "-----BEGIN {label}-----").unwrap();
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap());
        out.push('\n');
    }
    writeln!(out, "-----END {label}-----").unwrap();
    out
}

fn base64_encode(bytes: &[u8]) -> String {
    const ALPHA: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let (chunks, remainder) = bytes.as_chunks::<3>();
    for c in chunks {
        let n = (u32::from(c[0]) << 16) | (u32::from(c[1]) << 8) | u32::from(c[2]);
        for shift in [18, 12, 6, 0] {
            out.push(ALPHA[((n >> shift) & 0x3f) as usize] as char);
        }
    }
    match remainder.len() {
        1 => {
            let n = u32::from(remainder[0]) << 16;
            out.push(ALPHA[((n >> 18) & 0x3f) as usize] as char);
            out.push(ALPHA[((n >> 12) & 0x3f) as usize] as char);
            out.push_str("==");
        }
        2 => {
            let n = (u32::from(remainder[0]) << 16) | (u32::from(remainder[1]) << 8);
            out.push(ALPHA[((n >> 18) & 0x3f) as usize] as char);
            out.push(ALPHA[((n >> 12) & 0x3f) as usize] as char);
            out.push(ALPHA[((n >> 6) & 0x3f) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::signer::{MailAuthSigner, Signer};
    use crate::types::{Canon, DkimSignerConfig, Domain, HeaderSpec, default_signed_headers};

    pub(crate) async fn result_for_printed_record(
        txt: &str,
        message: &[u8],
    ) -> mail_auth::DkimResult {
        use crate::test_dns::OfflineDns;
        use mail_auth::{
            AuthenticatedMessage, MessageAuthenticator, Parameters, TxtRecord, dkim::DomainKey,
            dns::TxtRecordParser,
        };
        let cache = OfflineDns {
            records: Default::default(),
            fallback: Some(TxtRecord::DomainKey(std::sync::Arc::new(
                DomainKey::parse(txt.as_bytes()).unwrap(),
            ))),
        };
        let parsed = AuthenticatedMessage::parse(message).unwrap();
        let auth = MessageAuthenticator::new_cloudflare().unwrap();
        let outcomes = auth
            .verify_dkim(Parameters::new(&parsed).with_cache(&cache))
            .await;
        assert_eq!(outcomes.len(), 1);
        outcomes[0].result().clone()
    }

    #[test]
    fn printed_rsa_spki_parses_independently_and_verifies_generated_signature() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        use rsa::{
            pkcs1::DecodeRsaPrivateKey,
            pkcs8::DecodePublicKey,
            sha2::{Digest, Sha256},
        };
        use x509_parser::prelude::FromDer;
        let mat = generate(KeySpec::Rsa { bits: 2048 }).unwrap();
        let encoded = mat.dns_txt_record.split("p=").nth(1).unwrap();
        let der = STANDARD.decode(encoded).unwrap();
        let (remaining, parsed) = x509_parser::x509::SubjectPublicKeyInfo::from_der(&der).unwrap();
        assert!(remaining.is_empty());
        assert_eq!(
            parsed.algorithm.algorithm.to_id_string(),
            "1.2.840.113549.1.1.1"
        );
        assert!(parsed.parsed().is_ok());
        let private = rsa::PrivateKey::from_pkcs1_pem(&mat.private_pem).unwrap();
        fn assert_zeroize_on_drop<T: zeroize::ZeroizeOnDrop>(_: &T) {}
        assert_zeroize_on_drop(&private);
        let digest = Sha256::digest(b"generated DKIM key round trip");
        let signature = private
            .sign(rsa::Pkcs1v15Sign::new_unprefixed(), &digest)
            .unwrap();
        let public = rsa::PublicKey::from_public_key_der(&der).unwrap();
        public
            .verify(rsa::Pkcs1v15Sign::new_unprefixed(), &digest, &signature)
            .unwrap();
        assert!(record_matches(mat.private_pem.as_bytes(), &mat.dns_txt_record).unwrap());
        let wrong = generate(KeySpec::Rsa { bits: 2048 }).unwrap();
        assert!(!record_matches(mat.private_pem.as_bytes(), &wrong.dns_txt_record).unwrap());
        assert!(!record_matches(mat.private_pem.as_bytes(), "v=DKIM1; p=").unwrap());
    }

    #[test]
    fn rsa_2048_round_trips_into_signer() {
        let mat = generate(KeySpec::Rsa { bits: 2048 }).expect("keygen");
        assert!(
            mat.private_pem
                .starts_with("-----BEGIN RSA PRIVATE KEY-----")
        );
        assert!(
            mat.private_pem
                .trim_end()
                .ends_with("-----END RSA PRIVATE KEY-----")
        );
        assert!(mat.dns_txt_record.starts_with("v=DKIM1; k=rsa; p="));
        assert!(!mat.public_b64.is_empty());

        // Feed the freshly-minted key straight into the signer — proves
        // the PEM envelope matches what `PrivateKeyDer::from_pem_slice`
        // accepts and the key works end-to-end.
        let cfg = DkimSignerConfig {
            domain: Domain::new("example.org"),
            selector: "k1".into(),
            algorithm: mat.algorithm,
            private_key_pem: Zeroizing::new(mat.private_pem.as_bytes().to_vec()),
            canonicalization: (Canon::Relaxed, Canon::Relaxed),
            headers_to_sign: default_signed_headers(),
            active_for_signing: true,
            allow_body_length_tag: false,
        };
        let signer = MailAuthSigner::new(vec![cfg]);
        let mut msg = b"From: a@example.org\r\nTo: b@example.org\r\n\
            Subject: t\r\nDate: Tue, 19 May 2026 10:00:00 +1000\r\n\r\nhi\r\n"
            .to_vec();
        tokio_test_block_on(signer.sign_dkim(&mut msg, &Domain::new("example.org")))
            .expect("sign with generated rsa key");
        assert!(msg.starts_with(b"DKIM-Signature: "));
        assert_eq!(
            tokio_test_block_on(result_for_printed_record(&mat.dns_txt_record, &msg)),
            mail_auth::DkimResult::Pass
        );
    }

    #[test]
    fn ed25519_round_trips_into_signer() {
        let mat = generate(KeySpec::Ed25519).expect("keygen");
        assert!(mat.private_pem.starts_with("-----BEGIN PRIVATE KEY-----"));
        assert!(mat.dns_txt_record.starts_with("v=DKIM1; k=ed25519; p="));
        use base64::Engine;
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&mat.public_b64)
                .unwrap()
                .len(),
            32
        );
        assert!(record_matches(mat.private_pem.as_bytes(), &mat.dns_txt_record).unwrap());

        let cfg = DkimSignerConfig {
            domain: Domain::new("example.org"),
            selector: "ed1".into(),
            algorithm: mat.algorithm,
            private_key_pem: Zeroizing::new(mat.private_pem.as_bytes().to_vec()),
            canonicalization: (Canon::Relaxed, Canon::Relaxed),
            headers_to_sign: vec![
                HeaderSpec::Oversign("From".into()),
                HeaderSpec::Single("Subject".into()),
            ],
            active_for_signing: true,
            allow_body_length_tag: false,
        };
        let signer = MailAuthSigner::new(vec![cfg]);
        let mut msg = b"From: a@example.org\r\nSubject: t\r\n\r\nhi\r\n".to_vec();
        tokio_test_block_on(signer.sign_dkim(&mut msg, &Domain::new("example.org")))
            .expect("sign with generated ed25519 key");
        assert!(msg.starts_with(b"DKIM-Signature: "));
        assert_eq!(
            tokio_test_block_on(result_for_printed_record(&mat.dns_txt_record, &msg)),
            mail_auth::DkimResult::Pass
        );
    }

    #[test]
    fn rsa_below_floor_rejected() {
        let err = generate(KeySpec::Rsa { bits: 512 }).unwrap_err();
        match err {
            Error::KeyLoad(m) => assert!(m.contains("512"), "msg: {m}"),
            other => panic!("expected KeyLoad, got {other:?}"),
        }
    }

    #[test]
    fn rsa_keygen_accepts_4096_and_refuses_8192() {
        let err = generate(KeySpec::Rsa { bits: 8192 }).unwrap_err();
        assert!(matches!(
            err,
            Error::KeyLoad(message) if message.contains("4096-bit maximum")
        ));
        let key = generate(KeySpec::Rsa { bits: 4096 }).unwrap();
        assert_eq!(key.algorithm, DkimAlgorithm::RsaSha256);
    }

    #[test]
    fn private_key_errors_and_debug_omit_key_material() {
        let marker = "private-key-test-marker";
        let invalid_pem = pem_encode("RSA PRIVATE KEY", marker.as_bytes());
        let err = public_record(invalid_pem.as_bytes())
            .unwrap_err()
            .to_string();
        assert!(err.contains("invalid PKCS1 RSA private key"));
        assert!(!err.contains(marker));
        assert!(!err.contains(&base64_encode(marker.as_bytes())));
        assert!(!err.contains("BEGIN RSA PRIVATE KEY"));

        let material = generate(KeySpec::Ed25519).unwrap();
        let debug = format!("{material:?}");
        assert!(!debug.contains(material.private_pem.lines().nth(1).unwrap()));
        assert!(!debug.contains("BEGIN PRIVATE KEY"));
    }

    #[test]
    fn pem_lines_wrap_at_64_chars() {
        let der = vec![0xAB; 200];
        let pem = pem_encode("TEST", &der);
        for line in pem.lines() {
            if line.starts_with("-----") {
                continue;
            }
            assert!(line.len() <= 64, "line too long: {line:?} ({})", line.len());
        }
    }

    #[test]
    fn base64_encode_matches_known_vector() {
        // RFC 4648 vectors.
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    /// Tiny synchronous executor for the few tokio-typed sign_dkim
    /// calls — keeps this module free of #[tokio::test] when only the
    /// signer is async.
    fn tokio_test_block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(f)
    }
}
