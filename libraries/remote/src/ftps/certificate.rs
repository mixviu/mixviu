// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::{
    fmt,
    sync::{Arc, Mutex},
};

use rustls::{
    ClientConfig, ClientConnection, DigitallySignedStruct, HandshakeKind, RootCertStore,
    SignatureScheme,
    client::{
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        verify_server_cert_signed_by_trust_anchor, verify_server_name,
    },
    crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
    server::ParsedCertificate,
};
use x509_parser::{extensions::GeneralName, parse_x509_certificate};

use crate::{CertificateCheck, CertificateIdentity, ProviderError, Result, UtcTime};

#[derive(Default)]
struct Observation {
    check: Option<CertificateCheck>,
    rejection: Option<ProviderError>,
    saw_control: bool,
}

struct Verifier {
    roots: Arc<RootCertStore>,
    crypto: Arc<CryptoProvider>,
    pin: Option<[u8; 32]>,
    review: bool,
    observation: Mutex<Observation>,
}

impl fmt::Debug for Verifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FTPS certificate verifier")
    }
}

impl Verifier {
    fn inspect(
        &self,
        leaf: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        now: UnixTime,
    ) -> Result<CertificateCheck> {
        let (rest, certificate) =
            parse_x509_certificate(leaf.as_ref()).map_err(|_| ProviderError::TrustInvalid)?;
        if !rest.is_empty()
            || certificate.signature_algorithm != certificate.tbs_certificate.signature
        {
            return Err(ProviderError::TrustInvalid);
        }
        let parsed = ParsedCertificate::try_from(leaf).map_err(|_| ProviderError::TrustInvalid)?;
        let publicly_signed = verify_server_cert_signed_by_trust_anchor(
            &parsed,
            &self.roots,
            chain,
            now,
            self.crypto.signature_verification_algorithms.all,
        )
        .is_ok();
        let names_match_host = verify_server_name(&parsed, name).is_ok();
        let self_signed = certificate.subject() == certificate.issuer()
            && certificate.verify_signature(None).is_ok();
        let signed_by_peer_issuer = chain.iter().any(|der| {
            parse_x509_certificate(der.as_ref()).is_ok_and(|(rest, issuer)| {
                rest.is_empty()
                    && issuer.subject() == certificate.issuer()
                    && certificate
                        .verify_signature(Some(issuer.public_key()))
                        .is_ok()
            })
        });
        let validity = certificate.validity();
        let now_sec = i64::try_from(now.as_secs()).map_err(|_| ProviderError::TrustInvalid)?;
        let dates_ok =
            (validity.not_before.timestamp()..=validity.not_after.timestamp()).contains(&now_sec);
        let fingerprint_sha256 = ring::digest::digest(&ring::digest::SHA256, leaf.as_ref())
            .as_ref()
            .try_into()
            .map_err(|_| ProviderError::TrustInvalid)?;
        let names = certificate
            .subject_alternative_name()
            .map_err(|_| ProviderError::TrustInvalid)?
            .into_iter()
            .flat_map(|extension| &extension.value.general_names)
            .filter_map(|name| match name {
                GeneralName::DNSName(dns) => Some(bounded(dns)),
                GeneralName::IPAddress(ip) => match *ip {
                    [a, b, c, d] => Some(std::net::Ipv4Addr::new(*a, *b, *c, *d).to_string()),
                    v6 => <[u8; 16]>::try_from(v6)
                        .ok()
                        .map(|ip| std::net::Ipv6Addr::from(ip).to_string()),
                },
                _ => None,
            })
            .take(32)
            .collect();
        Ok(CertificateCheck {
            identity: CertificateIdentity {
                fingerprint_sha256,
                subject: bounded(&certificate.subject().to_string()),
                names,
                valid_from_utc: UtcTime::from_unix_seconds(validity.not_before.timestamp())
                    .map_err(|_| ProviderError::TrustInvalid)?,
                valid_until_utc: UtcTime::from_unix_seconds(validity.not_after.timestamp())
                    .map_err(|_| ProviderError::TrustInvalid)?,
            },
            signature_ok: publicly_signed || self_signed || signed_by_peer_issuer,
            dates_ok,
            names_match_host,
            publicly_trusted: publicly_signed && names_match_host,
        })
    }

    fn enforce(&self, check: &CertificateCheck, first: bool) -> Result<()> {
        if !self.review
            && self
                .pin
                .is_some_and(|pin| pin != check.identity.fingerprint_sha256)
        {
            return Err(ProviderError::TrustChanged);
        }
        if !check.acceptable() || (!first && self.pin.is_none() && !check.trusted_without_pin()) {
            return Err(ProviderError::TrustInvalid);
        }
        Ok(())
    }
}

fn bounded(text: &str) -> String {
    text.chars()
        .take(256)
        .map(|c| if c.is_control() { '\u{fffd}' } else { c })
        .collect()
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        leaf: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        _ocsp: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let mut observation = self.observation.lock().unwrap_or_else(|e| e.into_inner());
        let first = !observation.saw_control;
        observation.saw_control = true;
        let result = self.inspect(leaf, chain, name, now).and_then(|check| {
            let result = self.enforce(&check, first);
            observation.check = Some(check);
            result
        });
        observation.rejection = result.err();
        if observation.rejection.is_some() {
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            signed,
            &self.crypto.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            signed,
            &self.crypto.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.crypto
            .signature_verification_algorithms
            .supported_schemes()
    }
}

pub(super) struct Tls {
    config: Arc<ClientConfig>,
    verifier: Arc<Verifier>,
    name: ServerName<'static>,
    pub version: &'static rustls::SupportedProtocolVersion,
}

impl Tls {
    pub fn new(
        host: &str,
        pin: Option<&CertificateIdentity>,
        roots: Arc<RootCertStore>,
        review: bool,
        version: &'static rustls::SupportedProtocolVersion,
    ) -> Result<Self> {
        let name = ServerName::try_from(host.to_owned()).map_err(|_| ProviderError::Argument)?;
        #[expect(deprecated, reason = "Use the workspace's admitted ring provider")]
        let crypto = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = Arc::new(Verifier {
            roots,
            crypto: crypto.clone(),
            pin: pin.map(|pin| pin.fingerprint_sha256),
            review,
            observation: Mutex::default(),
        });
        let config = ClientConfig::builder_with_provider(crypto)
            .with_protocol_versions(&[version])
            .map_err(|_| ProviderError::ProtectionRequired)?
            .dangerous()
            .with_custom_certificate_verifier(verifier.clone())
            .with_no_client_auth();
        // Keep a private resumption cache per control session. Reuse this
        // exact config and ServerName on each of its data connections.
        Ok(Self {
            config: Arc::new(config),
            verifier,
            name,
            version,
        })
    }

    pub fn connection(&self) -> Result<ClientConnection> {
        let mut observation = self
            .verifier
            .observation
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        observation.rejection = None;
        ClientConnection::new(self.config.clone(), self.name.clone())
            .map_err(|_| ProviderError::ProtectionRequired)
    }

    pub fn check(&self) -> Result<CertificateCheck> {
        self.verifier
            .observation
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .check
            .clone()
            .ok_or(ProviderError::TrustInvalid)
    }

    pub fn rejection(&self) -> Option<ProviderError> {
        self.verifier
            .observation
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rejection
    }

    pub fn check_data(&self, tls: &ClientConnection) -> Result<()> {
        if tls.handshake_kind() == Some(HandshakeKind::Resumed) {
            let (leaf, chain) = tls
                .peer_certificates()
                .and_then(<[_]>::split_first)
                .ok_or(ProviderError::TrustInvalid)?;
            let check = self
                .verifier
                .inspect(leaf, chain, &self.name, UnixTime::now())?;
            self.verifier.enforce(&check, false)?;
        }
        Ok(())
    }
}
