// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use hickory_resolver::proto::{
    op::{Message, MessageType, OpCode, ResponseCode},
    rr::{
        RData, Record,
        rdata::{A, PTR, TXT},
    },
};
use mail_auth::{
    AuthenticatedMessage, AuthenticationResults,
    arc::ArcSealer,
    crypto::{RsaKey, Sha256},
    headers::HeaderWriter,
};
use maild_auth::{
    Canon, DkimAlgorithm, DkimSignatureOutcome, DkimSignerConfig, Domain, HeaderSpec,
    MailAuthSigner, Signer, VerifierConfig, resolver::DnsResolver,
};
use rustls_pki_types::{PrivateKeyDer, pem::PemObject};
use std::time::Duration;
use tokio::net::UdpSocket;

const ENVELOPE: &str = "alice@example.com";
const HOST: &str = "mx.example.com";
const ARRIVED: i64 = 1_798_797_600;
const DATE: &str = "Fri, 1 Jan 2027 09:59:00 +0000";
const SIGNED_HEADERS: [&str; 9] = [
    "From",
    "To",
    "Cc",
    "Subject",
    "Date",
    "Message-ID",
    "MIME-Version",
    "Content-Type",
    "List-Unsubscribe",
];
const KEY_PEM: &[u8] =
    include_bytes!("../../../crates/maild-auth/tests/fixtures/ring-rsa-test-pkcs8.pem.txt");
const KEY_TXT: &str = include_str!("../../../crates/maild-auth/tests/fixtures/ring-rsa-dkim.txt");

async fn signed_message() -> Vec<u8> {
    let mut bytes = format!(
        "From: Alice <{ENVELOPE}>\r\n\
         To: Bob <bob@example.com>\r\n\
         Subject: Fixture\r\n\
         Date: {DATE}\r\n\
         Message-ID: <fixture@example.com>\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/alternative;\r\n\tboundary=\"fixture\"\r\n\
         List-Unsubscribe: <https://example.com/unsubscribe>\r\n\
         \r\n--fixture\r\nContent-Type: text/plain\r\n\r\nExample\r\n--fixture--\r\n"
    )
    .into_bytes();
    let domain = Domain::new("example.com");
    let signer = MailAuthSigner::new(vec![DkimSignerConfig {
        domain: domain.clone(),
        selector: "dkim".into(),
        algorithm: DkimAlgorithm::RsaSha256,
        private_key_pem: zeroize::Zeroizing::new(KEY_PEM.to_vec()),
        canonicalization: (Canon::Relaxed, Canon::Relaxed),
        headers_to_sign: SIGNED_HEADERS
            .map(|name| HeaderSpec::Single(name.into()))
            .to_vec(),
        active_for_signing: true,
        allow_body_length_tag: false,
    }]);
    signer.sign_dkim(&mut bytes, &domain).await.unwrap();

    let key =
        RsaKey::<Sha256>::from_key_der(PrivateKeyDer::from_pem_slice(KEY_PEM).unwrap()).unwrap();
    let parsed = AuthenticatedMessage::parse(&bytes).unwrap();
    let arc = ArcSealer::from_key(key)
        .domain("example.com")
        .selector("arc")
        .headers(["From", "To", "Subject", "DKIM-Signature"])
        .seal(
            &parsed,
            &AuthenticationResults::new("relay.example.com"),
            &Default::default(),
        )
        .unwrap()
        .to_header();
    let trace = b"Received: from relay.example.com ([192.0.2.10]) by mx.example.com; Fri, 1 Jan 2027 10:00:00 +0000\r\n\
                  Received: from sender.example.com ([192.0.2.1]) by relay.example.com; Fri, 1 Jan 2027 10:00:00 +0000\r\n";
    [trace.as_slice(), arc.as_bytes(), &bytes].concat()
}

fn txt(value: &str) -> RData {
    RData::TXT(TXT::try_new(value.as_bytes().chunks(200)).unwrap())
}

async fn serve_dns(socket: UdpSocket, stalled: &[&str]) {
    let mut buffer = [0; 4096];
    loop {
        let (size, peer) = socket.recv_from(&mut buffer).await.unwrap();
        let request = Message::from_vec(&buffer[..size]).unwrap();
        let query = &request.queries.as_slice()[0];
        let name = query.name().to_utf8();
        let record = match name.as_str() {
            "1.2.0.192.in-addr.arpa." => Some((
                "iprev",
                RData::PTR(PTR("sender.example.com.".parse().unwrap())),
            )),
            "sender.example.com." => Some(("iprev", RData::A(A("192.0.2.1".parse().unwrap())))),
            "dkim._domainkey.example.com." => Some(("dkim", txt(KEY_TXT.trim_end()))),
            "example.com." => Some(("spf", txt("v=spf1 ip4:192.0.2.1 -all"))),
            "_dmarc.example.com." => Some(("dmarc", txt("v=DMARC1; p=reject; psd=n"))),
            "arc._domainkey.example.com." => Some(("arc", txt(KEY_TXT.trim_end()))),
            _ => None,
        };
        let mut reply = Message::new(request.metadata.id, MessageType::Response, OpCode::Query);
        reply.metadata.recursion_available = true;
        reply.add_queries([query.clone()]);
        if let Some((check, record)) = record {
            if stalled.contains(&check) {
                continue;
            }
            reply.add_answer(Record::from_rdata(query.name().clone(), 60, record));
        } else {
            reply.metadata.response_code = ResponseCode::NXDomain;
        }
        socket
            .send_to(&reply.to_vec().unwrap(), peer)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn check_deadlines_are_independent() {
    const CHECKS: [&str; 5] = ["iprev", "dkim", "spf", "dmarc", "arc"];
    let bytes = signed_message().await;
    for stalled in [
        &[][..],
        &["iprev"],
        &["dkim"],
        &["spf"],
        &["dmarc"],
        &["arc"],
        &CHECKS,
    ] {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let resolver =
            Arc::new(DnsResolver::with_test_resolver(socket.local_addr().unwrap()).unwrap());
        let server = tokio::spawn(serve_dns(socket, stalled));
        let deadline = Duration::from_millis(100);
        let verifier = maild_auth::MailAuthVerifier::new(
            resolver,
            VerifierConfig {
                host_identity: HOST.into(),
                iprev_timeout: deadline,
                dkim_timeout: deadline,
                spf_timeout: deadline,
                dmarc_timeout: deadline,
                arc_timeout: deadline,
                ..Default::default()
            },
        );
        let verify = verifier
            .verify(
                "192.0.2.1".parse().unwrap(),
                ENVELOPE,
                "sender.example.com",
                &bytes,
            )
            .await
            .unwrap();
        server.abort();
        let header = &verify.authentication_results_header;
        for check in CHECKS {
            let expected = if stalled.contains(&check) {
                "temperror"
            } else {
                "pass"
            };
            assert!(
                header
                    .rendered
                    .contains(&format!("\r\n\t{check}={expected}")),
                "{stalled:?}: {}",
                header.rendered
            );
        }
        assert_eq!(
            verify.first_non_spf_timeout,
            stalled.iter().copied().find(|&s| s != "spf")
        );

        let iprev = if stalled.contains(&"iprev") {
            IprevOutcome::TempError
        } else {
            IprevOutcome::Pass
        };
        assert_eq!(verify.iprev.result, iprev);
        assert_eq!(header.iprev.as_ref().unwrap().result, iprev);
        let (dkim, signature) = if stalled.contains(&"dkim") {
            (DkimOutcome::TempError, DkimSignatureOutcome::TempError)
        } else {
            (DkimOutcome::Pass, DkimSignatureOutcome::Pass)
        };
        assert_eq!(verify.dkim.overall, dkim);
        assert_eq!(verify.dkim.signatures.len(), 1);
        assert_eq!(verify.dkim.signatures[0].result, signature);
        assert_eq!(header.dkim[0].result, signature);
        let spf = if stalled.contains(&"spf") {
            SpfResult::TempError
        } else {
            SpfResult::Pass
        };
        assert!(matches!(verify.spf, SpfCheck::MailFrom { result, .. } if result == spf));
        assert_eq!(header.spf.as_ref().unwrap().result, spf);
        let dmarc = if stalled.contains(&"dmarc") {
            "temperror"
        } else {
            "pass"
        };
        assert_eq!(verify.dmarc.outcome.result_word(), dmarc);
        assert_eq!(header.dmarc.as_ref().unwrap().result.result_word(), dmarc);
        let arc = if stalled.contains(&"arc") {
            ArcChainValidation::TempError
        } else {
            ArcChainValidation::Pass
        };
        assert_eq!(verify.arc.chain_validation, arc);
        assert_eq!(
            verify.arc.oldest_pass_chain,
            arc == ArcChainValidation::Pass
        );
        assert_eq!(header.arc.as_ref().unwrap().result, arc);

        let expected = match stalled {
            ["dkim"] => Some(VerificationMethod::Spf),
            all if all.len() == CHECKS.len() => {
                assert!(!header.rendered.contains("=pass"), "{}", header.rendered);
                assert!(!verify.dmarc.report_record.spf_aligned);
                assert!(!verify.dmarc.report_record.dkim_aligned);
                None
            }
            _ => Some(VerificationMethod::Dkim),
        };
        let received = ingress_message(&IngressAuth::ExternalUnverified, HOST, &bytes, &verify);
        assert_eq!(
            mx_verified_from(&verify, ENVELOPE, &received, &bytes, ARRIVED),
            expected.map(|how| VerifiedFrom {
                address: ENVELOPE.into(),
                how
            }),
            "{stalled:?}",
        );
    }
}

type WarningFields = Vec<(String, String)>;

#[derive(Clone, Default)]
struct Warnings(Arc<std::sync::Mutex<Vec<WarningFields>>>);

impl tracing::Subscriber for Warnings {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.is_event() && *metadata.level() <= tracing::Level::INFO
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        #[derive(Default)]
        struct Fields(WarningFields);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.push((field.name().into(), format!("{value:?}")));
            }
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        let level = event.metadata().level().to_string();
        fields.0.push(("level".into(), level));
        self.0.lock().unwrap().push(fields.0);
    }
}

#[test]
fn exact_domain_passes_warn_once_when_dkim_cannot_establish_verified_from() {
    let mut verify =
        synthesize_temperror_verify(HOST, "192.0.2.1".parse().unwrap(), ENVELOPE, HOST);
    verify.dkim.overall = DkimOutcome::Pass;
    let signature = maild_auth::DkimSignatureResult {
        d: "example.com".into(),
        s: "dkim".into(),
        signed_headers: SIGNED_HEADERS.map(String::from).to_vec(),
        result: DkimSignatureOutcome::Pass,
    };
    verify.dkim.signatures = vec![signature.clone(), signature.clone()];
    verify.spf = SpfCheck::MailFrom {
        result: SpfResult::Pass,
        domain: "example.com".into(),
    };
    let warnings = Warnings::default();
    tracing::subscriber::with_default(warnings.clone(), || {
        for (from, date, extra, reason, expected) in [
            (
                ENVELOPE,
                DATE,
                "Cc : bob@example.com\r\n",
                "header lines read in two ways",
                Some(VerificationMethod::Spf),
            ),
            (
                ENVELOPE,
                "soon",
                "",
                "no readable date",
                Some(VerificationMethod::Spf),
            ),
            (
                ENVELOPE,
                "Fri, 25 Dec 2026 09:59:00 +0000",
                "",
                "date out of range",
                Some(VerificationMethod::Spf),
            ),
            (
                ENVELOPE,
                DATE,
                "Content-Disposition: attachment\r\n",
                "a shown line not signed (Content-Disposition)",
                Some(VerificationMethod::Spf),
            ),
            (
                "alice@example.com, bob@example.com",
                DATE,
                "",
                "no single From address",
                None,
            ),
        ] {
            let mail =
                format!("From: {from}\r\nSubject: Fixture\r\nDate: {date}\r\n{extra}\r\nBody");
            assert_eq!(
                mx_verified_from(&verify, ENVELOPE, mail.as_bytes(), mail.as_bytes(), ARRIVED)
                    .map(|proof| proof.how),
                expected,
                "{reason}",
            );
            let mut events = warnings.0.lock().unwrap();
            let [event] = events.as_slice() else {
                panic!("{reason}: {events:?}")
            };
            assert_eq!(event.len(), 4, "{event:?}");
            let level = if reason.contains("not signed") {
                "INFO"
            } else {
                "WARN"
            };
            assert!(
                event.contains(&("level".into(), level.into())),
                "{event:?}"
            );
            assert!(
                event.contains(&("domain".into(), "\"example.com\"".into())),
                "{event:?}"
            );
            assert!(
                event.contains(&("reason".into(), format!("\"{reason}\""))),
                "{event:?}"
            );
            assert_eq!(
                event.iter().find(|(name, _)| name == "message").unwrap().1,
                "passing DKIM signature did not establish verifiedFrom",
            );
            events.clear();
        }
        let mail = format!("From: {ENVELOPE}\r\nDate: {DATE}\r\n\r\nBody");
        let mut other = signature;
        other.d = "relay.example.com".into();
        verify.dkim.signatures = vec![other];
        let method = |result: &VerifyResult| {
            mx_verified_from(result, ENVELOPE, mail.as_bytes(), mail.as_bytes(), ARRIVED)
                .map(|proof| proof.how)
        };
        assert_eq!(method(&verify), Some(VerificationMethod::Spf));
        verify.dkim.signatures.clear();
        verify.dkim.overall = DkimOutcome::None;
        assert_eq!(method(&verify), Some(VerificationMethod::Spf));
        assert!(warnings.0.lock().unwrap().is_empty());
    });
}
