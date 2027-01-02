// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Inbound verification surface — DNS-coupled implementation.
//!
//! The pipeline is intentionally serial (with timeouts), not parallel:
//! DMARC depends on SPF + DKIM outputs, ARC reads the same parsed
//! `AuthenticatedMessage`, and the cost is dominated by one or two
//! TXT/MX/PTR round-trips per check. Going parallel buys little wall-
//! time and complicates timeout accounting.
//!
//! Every external lookup is wrapped in `tokio::time::timeout` so that
//! a slow or malicious authoritative server cannot hold the SMTP
//! transaction past the per-check budget. On timeout we report the
//! check as `TempError` (per RFC convention) and continue.
//!
//! The composer uses `mail_auth::AuthenticationResults` for the wire-
//! format string, while we keep parallel structured fields on
//! `AuthResultsHeader` so callers (maild, JMAP) can route on
//! verdicts without reparsing the rendered string.

use crate::ar_trim::trim_forged_authentication_results;
use crate::auth_results::{with_dmarc_result, with_dmarc_timeout};
use crate::dkim_verify::{prepare_dkim, verify_dkim};
use crate::error::{Error, Result};
use crate::mapping::{map_arc, map_dkim, map_iprev, map_spf_result};
use crate::resolver::DnsResolver;
use crate::types::*;
use mail_auth::{
    AuthenticatedMessage, AuthenticationResults, DkimOutput, DkimResult, DnsCache, DnsError,
    IprevOutput, IprevResult as MaIprevResult, MessageAuthenticator, NoCache, Parameters,
    SpfOutput, SpfResult as MaSpfResult, dmarc::verify::DmarcParameters,
    spf::verify::SpfParameters,
};
use std::net::IpAddr;
use std::sync::Arc;
use tokio::time::{Instant, timeout, timeout_at};

#[allow(async_fn_in_trait)]
pub trait Verifier: Send + Sync {
    /// Run all five checks against an inbound message at DATA time.
    /// `message` is the raw RFC 5322 byte stream including headers
    /// and CRLFs; the verifier strips any forged
    /// `Authentication-Results: <our-host-identity>;` lines before
    /// parsing or composing the new header (RFC 8601 §5).
    async fn verify(
        &self,
        peer_ip: IpAddr,
        envelope_from: &str,
        helo: &str,
        message: &[u8],
    ) -> Result<VerifyResult>;

    /// Pre-DATA SPF check; lets maild::smtp reject obvious abuse at
    /// MAIL FROM time without buffering the body. Empty
    /// `envelope_from` falls back to the HELO identity per RFC 7208
    /// §2.4 and is reported as `SpfCheck::Helo`.
    async fn verify_spf_only(
        &self,
        peer_ip: IpAddr,
        envelope_from: &str,
        helo: &str,
    ) -> Result<SpfCheck>;
}

pub struct MailAuthVerifier {
    resolver: Arc<DnsResolver>,
    config: VerifierConfig,
}

impl MailAuthVerifier {
    pub fn new(resolver: Arc<DnsResolver>, config: VerifierConfig) -> Self {
        Self { resolver, config }
    }

    fn auth(&self) -> &MessageAuthenticator {
        self.resolver.auth()
    }

    /// Run an SPF check, branching on whether MAIL FROM is empty (per
    /// RFC 7208 §2.4 the HELO identity becomes the SPF identity in
    /// that case).
    async fn run_spf<'a, C: DnsCache + 'a>(
        &'a self,
        peer_ip: IpAddr,
        envelope_from: &'a str,
        helo: &'a str,
        cache: &'a C,
    ) -> (SpfBranch, SpfParameters<'a>) {
        let host_identity = self.config.host_identity.as_str();
        let helo_only = envelope_from.is_empty();
        let (domain, params) = if helo_only {
            (helo, SpfParameters::helo(peer_ip, helo, host_identity))
        } else {
            // Use the MAIL FROM identity for both SPF and DMARC alignment.
            (
                extract_domain(envelope_from),
                SpfParameters::mail_from(peer_ip, helo, host_identity, envelope_from),
            )
        };
        // Production retains the shared Hickory resolver cache. The old SPF
        // path used that cache and supplied no separate mail-auth cache.
        let future = self
            .auth()
            .verify_spf(Parameters::new(params).with_cache(cache));
        let output = timeout(self.config.spf_timeout, future)
            .await
            .unwrap_or_else(|_| {
                SpfOutput::new(domain.to_string()).with_result(MaSpfResult::TempError)
            });
        let domain = domain.to_string();
        let branch = if helo_only {
            SpfBranch::Helo { domain, output }
        } else {
            SpfBranch::MailFrom { domain, output }
        };
        (branch, params)
    }
}

enum SpfBranch {
    MailFrom { domain: String, output: SpfOutput },
    Helo { domain: String, output: SpfOutput },
}

impl SpfBranch {
    fn domain(&self) -> &str {
        match self {
            SpfBranch::MailFrom { domain, .. } | SpfBranch::Helo { domain, .. } => domain,
        }
    }

    fn output(&self) -> &SpfOutput {
        match self {
            SpfBranch::MailFrom { output, .. } | SpfBranch::Helo { output, .. } => output,
        }
    }
    fn to_check(&self) -> SpfCheck {
        match self {
            SpfBranch::MailFrom { domain, output } => SpfCheck::MailFrom {
                result: map_spf_result(output.result()),
                domain: domain.clone(),
            },
            SpfBranch::Helo { domain, output } => SpfCheck::Helo {
                result: map_spf_result(output.result()),
                domain: domain.clone(),
            },
        }
    }
    fn to_fields(&self) -> SpfFields {
        match self {
            SpfBranch::MailFrom { domain, output } => SpfFields {
                result: map_spf_result(output.result()),
                identity: domain.clone(),
                identity_kind: SpfIdentityKind::MailFrom,
            },
            SpfBranch::Helo { domain, output } => SpfFields {
                result: map_spf_result(output.result()),
                identity: domain.clone(),
                identity_kind: SpfIdentityKind::Helo,
            },
        }
    }
}

fn extract_domain(addr: &str) -> &str {
    addr.rsplit_once('@').map(|(_, d)| d).unwrap_or(addr)
}

fn dns_deadline_error() -> mail_auth::Error {
    mail_auth::Error::Dns(DnsError::Resolver("DNS lookup deadline exceeded".into()))
}

fn dkim_timeout_outputs<'a>(parsed: &'a AuthenticatedMessage<'a>) -> Vec<DkimOutput<'a>> {
    let result = DkimResult::TempError(dns_deadline_error());
    let mut outputs = parsed
        .dkim_signatures()
        .iter()
        .map(|header| DkimOutput::from(result.clone()).with_signature(&header.header))
        .collect::<Vec<_>>();
    outputs.extend(
        parsed
            .errors()
            .iter()
            .filter(|header| header.name.eq_ignore_ascii_case(b"DKIM-Signature"))
            .map(|_| DkimOutput::from(result.clone())),
    );
    if outputs.is_empty() {
        outputs.push(result.into());
    }
    outputs
}

impl Verifier for MailAuthVerifier {
    async fn verify(
        &self,
        peer_ip: IpAddr,
        envelope_from: &str,
        helo: &str,
        message: &[u8],
    ) -> Result<VerifyResult> {
        let host_identity = self.config.host_identity.clone();
        let mut first_non_spf_timeout = None;

        // 1. Strip forged Authentication-Results headers claiming our
        //    identity (RFC 8601 §5). Done first so subsequent ARC
        //    parsing sees only authentic A-R lines.
        let (trimmed, _removed) = trim_forged_authentication_results(message, &host_identity);

        // 2. iprev — independent of message body.
        let iprev_out =
            match timeout(self.config.iprev_timeout, self.auth().verify_iprev(peer_ip)).await {
                Ok(out) => out,
                Err(_) => {
                    first_non_spf_timeout = Some("iprev");
                    IprevOutput {
                        result: MaIprevResult::TempError(dns_deadline_error()),
                        ptr: None,
                    }
                }
            };
        let iprev_mapped = map_iprev(&iprev_out, peer_ip);

        // 3. Parse the message for DKIM / ARC headers and From: domain.
        let mut parsed = AuthenticatedMessage::parse(&trimmed)
            .ok_or_else(|| Error::Internal("AuthenticatedMessage::parse failed".into()))?;

        // 4. DKIM
        let dkim_deadline = Instant::now() + self.config.dkim_timeout;
        let dkim_keys = timeout_at(dkim_deadline, prepare_dkim(self.auth(), &mut parsed)).await;
        let dkim_outputs = match &dkim_keys {
            Ok(keys) => timeout_at(dkim_deadline, verify_dkim(self.auth(), &parsed, keys))
                .await
                .ok(),
            Err(_) => None,
        };
        let dkim_timed_out = dkim_outputs.is_none();
        let dkim_outputs = dkim_outputs.unwrap_or_else(|| {
            first_non_spf_timeout.get_or_insert("dkim");
            dkim_timeout_outputs(&parsed)
        });
        let mut dkim_mapped = map_dkim(&dkim_outputs, self.config.max_dkim_signatures);
        if dkim_timed_out {
            dkim_mapped.overall = DkimOutcome::TempError;
        }

        // 5. SPF
        let (spf_branch, spf_params) = self.run_spf(peer_ip, envelope_from, helo, &NoCache).await;

        // 6. DMARC walks DNS to find policy and alignment. Use the same SPF
        //    identity, including HELO for a null reverse-path (RFC 7489 §4.1
        //    and RFC 7208 §2.4).
        let dmarc_params = DmarcParameters::new(
            &parsed,
            &dkim_outputs,
            spf_branch.domain(),
            spf_branch.output(),
        );
        let dmarc_out = timeout(
            self.config.dmarc_timeout,
            self.auth().verify_dmarc(dmarc_params),
        )
        .await;
        if dmarc_out.is_err() {
            first_non_spf_timeout.get_or_insert("dmarc");
        }

        // 7. ARC
        let arc_out = match timeout(self.config.arc_timeout, self.auth().verify_arc(&parsed)).await
        {
            Ok(out) => out,
            Err(_) => {
                first_non_spf_timeout.get_or_insert("arc");
                DkimResult::TempError(dns_deadline_error()).into()
            }
        };
        let arc_mapped = map_arc(&arc_out, self.config.max_arc_instances);

        // 8. Compose Authentication-Results header. `mail_auth`
        //    renders the wire-format string; we capture structured
        //    field views so consumers don't reparse.
        let header_from_for_dkim = parsed.from_addresses().first().map_or("", String::as_str);
        let ar = AuthenticationResults::new(&host_identity)
            .with_iprev_result(&iprev_out, peer_ip)
            .with_dkim_results(&dkim_outputs, header_from_for_dkim)
            .with_spf_result(spf_branch.output(), &spf_params)
            .with_arc_result(&arc_out, peer_ip);
        let (dmarc_mapped, rendered) = match &dmarc_out {
            Ok(out) => with_dmarc_result(ar, out, peer_ip),
            Err(_) => with_dmarc_timeout(ar, peer_ip),
        };

        let dkim_fields: Vec<DkimFields> = dkim_mapped
            .signatures
            .iter()
            .map(|s| DkimFields {
                result: s.result,
                d: s.d.clone(),
                s: s.s.clone(),
            })
            .collect();

        let dmarc_fields = Some(DmarcFields {
            result: dmarc_mapped.outcome.clone(),
            header_from: dmarc_out
                .as_ref()
                .map_or("", |out| out.domain())
                .to_string(),
        });

        let arc_fields = Some(ArcFields {
            result: arc_mapped.chain_validation,
            smtp_client_ip: Some(peer_ip),
        });

        let iprev_fields = Some(IprevFields {
            result: iprev_mapped.result,
            policy_iprev: Some(peer_ip),
        });

        let header = AuthResultsHeader {
            host_identity: host_identity.clone(),
            rendered,
            spf: Some(spf_branch.to_fields()),
            iprev: iprev_fields,
            dkim: dkim_fields,
            dmarc: dmarc_fields,
            arc: arc_fields,
        };

        Ok(VerifyResult {
            first_non_spf_timeout,
            spf: spf_branch.to_check(),
            iprev: iprev_mapped,
            dkim: dkim_mapped,
            dmarc: dmarc_mapped,
            arc: arc_mapped,
            authentication_results_header: header,
        })
    }

    async fn verify_spf_only(
        &self,
        peer_ip: IpAddr,
        envelope_from: &str,
        helo: &str,
    ) -> Result<SpfCheck> {
        let (branch, _) = self.run_spf(peer_ip, envelope_from, helo, &NoCache).await;
        Ok(branch.to_check())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mapping::{map_dmarc, naive_org_domain};

    #[tokio::test]
    async fn dmarc_record_lookup_distinguishes_transient_from_absent() {
        use crate::test_dns::OfflineDns;
        use mail_auth::{DnsError, TxtRecord, hickory_resolver::proto::op::ResponseCode};

        let auth = MessageAuthenticator::new_cloudflare().unwrap();
        let message = AuthenticatedMessage::parse(b"From: a@example.org\r\n\r\nbody").unwrap();
        for (error, expected) in [
            (DnsError::Resolver("SERVFAIL".into()), "temperror"),
            (DnsError::Resolver("timeout".into()), "temperror"),
            (DnsError::RecordNotFound(ResponseCode::NXDomain), "none"),
            (DnsError::RecordNotFound(ResponseCode::NoError), "none"),
        ] {
            let dns = OfflineDns {
                records: Default::default(),
                fallback: Some(TxtRecord::Error(mail_auth::Error::Dns(error))),
            };
            for result in [MaSpfResult::Pass, MaSpfResult::TempError] {
                let spf = SpfOutput::new("example.org".into()).with_result(result);
                let params = DmarcParameters::new(&message, &[], "example.org", &spf);
                let out = auth
                    .verify_dmarc(Parameters::new(params).with_cache(&dns))
                    .await;
                let (mapped, header) = with_dmarc_result(
                    AuthenticationResults::new("mail.example.org"),
                    &out,
                    "192.0.2.1".parse().unwrap(),
                );
                assert_eq!(mapped.outcome.result_word(), expected);
                assert!(header.contains(&format!("\tdmarc={expected} ")), "{header}");
            }
        }
    }

    #[test]
    fn extract_domain_from_address() {
        assert_eq!(extract_domain("alice@example.org"), "example.org");
        assert_eq!(extract_domain("example.org"), "example.org");
        assert_eq!(extract_domain(""), "");
    }

    #[tokio::test]
    async fn offline_dmarc_keeps_distinct_organisational_domains_unaligned() {
        use crate::test_dns::OfflineDns;
        use mail_auth::{DnsError, TxtRecord, dmarc::DmarcRecord, dns::TxtRecordParser};

        let record = TxtRecord::Dmarc(Arc::new(
            DmarcRecord::parse(b"v=DMARC1; p=reject; psd=n").unwrap(),
        ));
        let dns = OfflineDns {
            records: [
                ("_dmarc.tenant-a.example.org.".into(), record.clone()),
                ("_dmarc.tenant-b.example.org.".into(), record),
            ]
            .into(),
            fallback: Some(TxtRecord::Error(mail_auth::Error::Dns(
                DnsError::InvalidRecordType,
            ))),
        };
        let raw = b"From: author@tenant-a.example.org\r\n\r\nhello\r\n";
        let parsed = AuthenticatedMessage::parse(raw).unwrap();
        let sender = "tenant-b.example.org";
        let spf = SpfOutput::new(sender.to_string()).with_result(MaSpfResult::Pass);
        let params = DmarcParameters::new(&parsed, &[], sender, &spf);
        let output = MessageAuthenticator::new_cloudflare()
            .unwrap()
            .verify_dmarc(Parameters::new(params).with_cache(&dns))
            .await;
        // The former two-label alignment compared example.org on both legs.
        assert_eq!(naive_org_domain(output.domain()), naive_org_domain(sender));
        let mapped = map_dmarc(&output, "192.0.2.1".parse().unwrap(), "example.org".into());
        assert!(matches!(
            mapped.outcome,
            DmarcOutcome::Fail {
                policy: DmarcPolicy::Reject,
                ..
            }
        ));
        assert!(!mapped.report_record.spf_aligned);
    }

    #[tokio::test]
    async fn offline_spf_identities_and_dmarc_subdomain_alignment() {
        use crate::resolver::ResolverChoice;
        use crate::test_dns::OfflineDns;
        use mail_auth::{
            DnsError, TxtRecord, dmarc::DmarcRecord, dns::TxtRecordParser, spf::SpfRecord,
        };

        let ip = "192.0.2.1".parse().unwrap();
        let verifier = MailAuthVerifier::new(
            Arc::new(DnsResolver::new(ResolverChoice::Cloudflare).unwrap()),
            VerifierConfig::default(),
        );
        let spf = TxtRecord::Spf(Arc::new(
            SpfRecord::parse(b"v=spf1 ip4:192.0.2.1 -all").unwrap(),
        ));
        let policy = TxtRecord::Dmarc(Arc::new(DmarcRecord::parse(b"v=DMARC1; p=reject").unwrap()));
        let mut dns = OfflineDns {
            records: [
                ("mx.example.org.".into(), spf.clone()),
                ("sender.example.org.".into(), spf),
                ("_dmarc.example.org.".into(), policy),
            ]
            .into(),
            fallback: Some(TxtRecord::Error(mail_auth::Error::Dns(
                DnsError::InvalidRecordType,
            ))),
        };
        let raw = b"From: alice@news.example.org\r\n\r\nhello\r\n";
        let parsed = AuthenticatedMessage::parse(raw).unwrap();
        for (envelope, helo, kind) in [
            ("", "mx.example.org", SpfIdentityKind::Helo),
            (
                "alice@sender.example.org",
                "mx.unrelated.example",
                SpfIdentityKind::MailFrom,
            ),
        ] {
            let (spf, params) = verifier.run_spf(ip, envelope, helo, &dns).await;
            let fields = spf.to_fields();
            assert_eq!(fields.result, SpfResult::Pass);
            assert_eq!(fields.identity_kind, kind);
            let dmarc = DmarcParameters::new(&parsed, &[], spf.domain(), spf.output());
            let output = verifier
                .auth()
                .verify_dmarc(Parameters::new(dmarc).with_cache(&dns))
                .await;
            assert!(matches!(
                map_dmarc(&output, ip, "example.org".into()).outcome,
                DmarcOutcome::Pass
            ));
            let rendered = AuthenticationResults::new("mail.example.org")
                .with_spf_result(spf.output(), &params)
                .with_dmarc_result(&output)
                .to_string();
            assert!(rendered.contains("dmarc=pass"));
            let identity = if envelope.is_empty() {
                "smtp.helo="
            } else {
                "smtp.mailfrom="
            };
            assert!(rendered.contains(identity));
        }

        dns.fallback = Some(TxtRecord::Error(mail_auth::Error::Dns(DnsError::Resolver(
            "offline DNS timeout".into(),
        ))));
        let (spf, _) = verifier.run_spf(ip, "", "mx.unrelated.example", &dns).await;
        assert_eq!(spf.to_fields().result, SpfResult::TempError);
        let dmarc = DmarcParameters::new(&parsed, &[], spf.domain(), spf.output());
        let output = verifier
            .auth()
            .verify_dmarc(Parameters::new(dmarc).with_cache(&dns))
            .await;
        assert!(matches!(
            output.result(),
            mail_auth::DmarcResult::TempError(_)
        ));
        assert!(matches!(
            map_dmarc(&output, ip, "example.org".into()).outcome,
            DmarcOutcome::TempError
        ));

        for raw in [
            b"From: a@example.org\r\nFrom: b@other.example\r\n\r\nhello\r\n".as_slice(),
            b"From: <a@[192.0.2.1]>\r\n\r\nhello\r\n",
        ] {
            let malformed = AuthenticatedMessage::parse(raw).unwrap();
            let dmarc = DmarcParameters::new(&malformed, &[], spf.domain(), spf.output());
            let output = verifier
                .auth()
                .verify_dmarc(Parameters::new(dmarc).with_cache(&dns))
                .await;
            assert_eq!(output.result(), mail_auth::DmarcResult::None);
            assert!(output.domain().is_empty());
        }
    }
}
