// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use mail_auth::{
    AuthenticatedMessage, DkimOutput, DnsCache, MessageAuthenticator, NoCache, Parameters,
    ResolverCache, TxtRecord,
    crypto::Algorithm,
    dkim::{DkimError, DomainKey, VerifySignature},
    dns::{ToFqdn, TxtRecordParser},
    hickory_resolver::proto::rr::{Name, RData},
};
use rsa::pkcs1::{RsaPublicKeyRef, der::Decode};
use std::{borrow::Borrow, collections::HashMap, hash::Hash, time::Instant};

use crate::mapping::surface_dkim_parse_errors;

pub(crate) async fn prepare_dkim(
    auth: &MessageAuthenticator,
    parsed: &mut AuthenticatedMessage<'_>,
) -> DkimKeys {
    let mut keys = DkimKeys::default();
    for header in parsed.dkim_signatures() {
        if header.header.a == Algorithm::RsaSha256 {
            let name = header.header.domain_key();
            let name = name.to_fqdn();
            if !keys.0.contains_key(name.as_ref()) {
                let key = lookup_key(auth, &name).await;
                keys.0.insert(name.into_owned().into_boxed_str(), key);
            }
        }
    }
    keys.apply_policy(parsed);
    keys
}

pub(crate) async fn verify_dkim<'a>(
    auth: &MessageAuthenticator,
    parsed: &'a AuthenticatedMessage<'a>,
    keys: &'a DkimKeys,
) -> Vec<DkimOutput<'a>> {
    let mut outputs = auth
        .verify_dkim(Parameters::new(parsed).with_cache(keys))
        .await;
    surface_dkim_parse_errors(parsed, &mut outputs);
    outputs
}

struct DkimKey {
    record: TxtRecord,
    rsa_bits: Option<usize>,
}

impl DkimKey {
    fn from_answer(records: &[Vec<u8>]) -> Self {
        let record = DomainKey::parse_records(records);
        let rsa_bits = if record.is_ok() {
            records
                .iter()
                .find(|txt| DomainKey::parse_records(std::slice::from_ref(*txt)).is_ok())
                .and_then(|txt| rsa_key_bits(txt))
        } else {
            None
        };
        Self {
            record: record.into(),
            rsa_bits,
        }
    }
}

// mail-auth's DKIM1 output hides the key modulus. Read it from the same
// answer, then give its parsed record back to the verifier through the cache.
async fn lookup_key(auth: &MessageAuthenticator, name: &str) -> DkimKey {
    let lookup = match Name::from_str_relaxed::<&str>(name) {
        Ok(name) => auth
            .resolver()
            .txt_lookup(name)
            .await
            .map_err(mail_auth::Error::from),
        Err(_) => Err(mail_auth::Error::Parse),
    };
    match lookup {
        Ok(lookup) => {
            let records = lookup
                .answers()
                .iter()
                .filter_map(|record| match &record.data {
                    RData::TXT(txt) if !txt.txt_data.is_empty() => Some(
                        txt.txt_data
                            .iter()
                            .flat_map(|chunk| chunk.iter().copied())
                            .collect(),
                    ),
                    _ => None,
                })
                .collect::<Vec<_>>();
            DkimKey::from_answer(&records)
        }
        Err(error) => DkimKey {
            record: TxtRecord::Error(error),
            rsa_bits: None,
        },
    }
}

fn rsa_key_bits(record: &[u8]) -> Option<usize> {
    let value = record.split(|&byte| byte == b';').find_map(|tag| {
        let (name, value) = std::str::from_utf8(tag).ok()?.split_once('=')?;
        name.trim().eq_ignore_ascii_case("p").then_some(value)
    })?;
    let encoded: Vec<_> = value.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let der = STANDARD
        .decode(&encoded)
        .or_else(|_| STANDARD_NO_PAD.decode(&encoded))
        .ok()?;
    let key = match rsa::pkcs8::SubjectPublicKeyInfoRef::try_from(der.as_slice()) {
        Ok(spki) => RsaPublicKeyRef::from_der(spki.subject_public_key.as_bytes()?).ok()?,
        Err(_) => RsaPublicKeyRef::from_der(&der).ok()?,
    };
    let (first, rest) = key.modulus.as_bytes().split_first()?;
    Some(rest.len() * 8 + 8 - first.leading_zeros() as usize)
}

#[derive(Default)]
pub(crate) struct DkimKeys(HashMap<Box<str>, DkimKey>);

impl DkimKeys {
    fn apply_policy(&self, parsed: &mut AuthenticatedMessage<'_>) {
        parsed.retain_dkim_signatures(|signature| match signature.a {
            Algorithm::Ed25519Sha256 => Ok(()),
            Algorithm::RsaSha256 => {
                let name = signature.domain_key();
                match self.0.get(name.to_fqdn().as_ref()) {
                    Some(key)
                        if !matches!(key.record, TxtRecord::DomainKey(_))
                            || key.rsa_bits.is_some_and(|bits| bits >= 1024) =>
                    {
                        Ok(())
                    }
                    _ => Err(DkimError::UnsupportedKeyType),
                }
            }
            _ => Err(DkimError::UnsupportedAlgorithm),
        });
    }
}

impl ResolverCache<Box<str>, TxtRecord> for DkimKeys {
    fn get<Q>(&self, name: &Q) -> Option<TxtRecord>
    where
        Box<str>: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.0.get(name).map(|key| key.record.clone())
    }

    fn remove<Q>(&self, _: &Q) -> Option<TxtRecord>
    where
        Box<str>: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        None
    }

    fn insert(&self, _: Box<str>, _: TxtRecord, _: Instant) {}
}

impl DnsCache for DkimKeys {
    type Txt = Self;
    type Mx = NoCache;
    type Ipv4 = NoCache;
    type Ipv6 = NoCache;
    type Ptr = NoCache;

    fn txt(&self) -> Option<&Self::Txt> {
        Some(self)
    }

    fn mx(&self) -> Option<&Self::Mx> {
        None
    }

    fn ipv4(&self) -> Option<&Self::Ipv4> {
        None
    }

    fn ipv6(&self) -> Option<&Self::Ipv6> {
        None
    }

    fn ptr(&self) -> Option<&Self::Ptr> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        mapping::map_dkim,
        types::{DkimOutcome, DkimSignatureOutcome},
    };
    use mail_auth::AuthenticationResults;

    const MESSAGE: &[u8] = b"From: alice@example.org\r\nTo: bob@example.org\r\n\
        Subject: hello\r\nDate: Tue, 19 May 2026 10:00:00 +1000\r\n\r\nhello world\r\n";
    const RSA_TXT: &[u8] = include_bytes!("../tests/fixtures/ring-rsa-dkim.txt");
    const KEY_NAME: &str = "2026a._domainkey.example.org.";

    #[tokio::test]
    async fn unsupported_dkim_algorithms_do_not_count_as_message_dkim() {
        for algorithm in ["rsa-sha1", "mldsa44", "unknown-sha256"] {
            let header = format!(
                "DKIM-Signature: v=1; a={algorithm}; d=example.org; s=old; h=from; bh=AAAA; b=AAAA\r\n"
            );
            let raw = [header.as_bytes(), MESSAGE].concat();
            let auth = MessageAuthenticator::new_cloudflare().unwrap();
            let mut parsed = AuthenticatedMessage::parse(&raw).unwrap();
            let keys = prepare_dkim(&auth, &mut parsed).await;
            let outputs = verify_dkim(&auth, &parsed, &keys).await;
            let aggregate = map_dkim(&outputs, 10);
            assert_eq!(aggregate.overall, DkimOutcome::None, "{algorithm}");
            assert_eq!(aggregate.signatures.len(), 1, "{algorithm}");
            assert_eq!(
                aggregate.signatures[0].result,
                DkimSignatureOutcome::Neutral
            );
            let ar = AuthenticationResults::new("mail.example.org").with_dkim_results(&outputs, "");
            assert!(
                ar.to_string()
                    .contains("dkim=neutral (unsupported algorithm)")
            );
        }
    }

    #[tokio::test]
    async fn rsa_sha1_does_not_hide_a_valid_rsa_sha256_signature() {
        let sha256 = include_str!("../tests/fixtures/ring-rsa-dkim.header").replace('\n', "\r\n");
        let sha1 =
            b"DKIM-Signature: v=1; a=rsa-sha1; d=example.org; s=old; h=from; bh=AAAA; b=AAAA\r\n";
        let raw = [sha1.as_slice(), sha256.as_bytes(), MESSAGE].concat();
        let auth = MessageAuthenticator::new_cloudflare().unwrap();
        let mut parsed = AuthenticatedMessage::parse(&raw).unwrap();
        let keys = DkimKeys([(KEY_NAME.into(), DkimKey::from_answer(&[RSA_TXT.to_vec()]))].into());
        keys.apply_policy(&mut parsed);
        let outputs = verify_dkim(&auth, &parsed, &keys).await;
        let aggregate = map_dkim(&outputs, 10);
        assert_eq!(aggregate.overall, DkimOutcome::Pass);
        assert_eq!(aggregate.signatures.len(), 2);
        assert_eq!(
            aggregate.signatures[0].result,
            DkimSignatureOutcome::Neutral
        );
        assert_eq!(aggregate.signatures[1].result, DkimSignatureOutcome::Pass);
    }

    #[test]
    fn dkim_rsa_verification_rejects_a_key_below_the_floor() {
        // Public negative-test key from mail-auth 0.17.3 resources/dkim2/dns.json.
        let txt = b"v=DKIM1; k=rsa; p=MGgCYQC8oN38V2aIqYaPAi6GgoQakrsC/DwyBhPjv79wj3cLte/\
            E1xI77Yy9aAdHJQYeG24pbvBSpOIiapPjCmiG2GcpSVipheWacB52nJ9EK/Yhk3Jh1XLz+4HflAcWAuq1xHsCAwEAAQ==";
        let key = DkimKey::from_answer(&[txt.to_vec(), RSA_TXT.to_vec()]);
        assert_eq!(key.rsa_bits, Some(768));
        let keys = DkimKeys([(KEY_NAME.into(), key)].into());
        let sha256 = include_str!("../tests/fixtures/ring-rsa-dkim.header").replace('\n', "\r\n");
        let raw = [sha256.as_bytes(), MESSAGE].concat();
        let mut parsed = AuthenticatedMessage::parse(&raw).unwrap();
        assert_eq!(parsed.dkim_signatures().len(), 1);
        keys.apply_policy(&mut parsed);
        assert!(parsed.dkim_signatures().is_empty());
    }
}
