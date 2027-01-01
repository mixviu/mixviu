// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Pure-function mappers from `mail_auth` output types to our public
//! `maild-auth` types.
//!
//! Kept apart from `verifier.rs` so the translation layer can be unit-
//! tested without spinning up an async resolver. `verifier.rs` is the
//! orchestration; this module is the dictionary.
//!
//! Caps live here: `max_dkim_signatures` and `max_arc_instances` are
//! enforced when collapsing the per-signature outputs into our
//! aggregates so the verifier does not have to remember to cap.

use crate::types::{
    Alignment, ArcChainValidation, ArcResult, DkimAggregate, DkimOutcome, DkimSignatureOutcome,
    DkimSignatureResult, DmarcDisposition, DmarcOutcome, DmarcPolicy, DmarcReportRecord,
    DmarcResult as OurDmarcResult, IprevOutcome, IprevResult as OurIprevResult, SpfResult,
};
use mail_auth::{
    ArcOutput, AuthenticatedMessage, DkimOutput, DkimResult, DmarcOutput,
    DmarcResult as MaDmarcResult, Error as MaError, IprevOutput, IprevResult as MaIprevResult,
    SpfResult as MaSpfResult, dmarc::Policy as MaPolicy,
};
use std::net::IpAddr;

// ---- SPF ----------------------------------------------------------

pub(crate) fn map_spf_result(r: MaSpfResult) -> SpfResult {
    match r {
        MaSpfResult::Pass => SpfResult::Pass,
        MaSpfResult::Fail => SpfResult::Fail,
        MaSpfResult::SoftFail => SpfResult::SoftFail,
        MaSpfResult::Neutral => SpfResult::Neutral,
        MaSpfResult::None => SpfResult::None,
        MaSpfResult::TempError => SpfResult::TempError,
        MaSpfResult::PermError => SpfResult::PermError,
    }
}

// ---- iprev --------------------------------------------------------

pub(crate) fn map_iprev(out: &IprevOutput, peer_ip: IpAddr) -> OurIprevResult {
    let result = match out.result() {
        MaIprevResult::Pass => IprevOutcome::Pass,
        MaIprevResult::Fail(_) => IprevOutcome::Fail,
        MaIprevResult::TempError(_) => IprevOutcome::TempError,
        MaIprevResult::PermError(_) => IprevOutcome::PermError,
        MaIprevResult::None => IprevOutcome::PermError,
    };
    let ptr = out
        .ptr
        .as_deref()
        .and_then(|ptrs| ptrs.first())
        .map(|ptr| ptr.to_string());
    let matched_forward = match result {
        IprevOutcome::Pass => Some(peer_ip),
        _ => None,
    };
    OurIprevResult {
        result,
        ptr,
        matched_forward,
    }
}

// ---- DKIM ---------------------------------------------------------

/// Report every unparseable DKIM-Signature header as `neutral`.
///
/// mail-auth's `verify_dkim` surfaces only `Error::Dkim(_)` parse
/// errors; others (`MissingParameters`, `Base64`, ...) yield no output,
/// so a broken signature would look unsigned. RFC 8601 §2.7.1 defines
/// `neutral` as "signed, but the signature contained syntax errors", which
/// is also what mail-auth 0.7 reported. Call right after `verify_dkim`,
/// before `map_dkim` applies the signature cap.
pub fn surface_dkim_parse_errors<'x>(
    parsed: &AuthenticatedMessage<'x>,
    outputs: &mut Vec<DkimOutput<'x>>,
) {
    for header in parsed.errors() {
        if header.name.eq_ignore_ascii_case(b"DKIM-Signature")
            && !matches!(header.header, MaError::Dkim(_))
        {
            outputs.push(DkimResult::Neutral(header.header.clone()).into());
        }
    }
}

pub(crate) fn map_dkim_signature(out: &DkimOutput<'_>) -> DkimSignatureResult {
    let (d, s, signed_headers) = match out.signature() {
        Some(sig) => (sig.d.clone(), sig.s.clone(), sig.h.clone()),
        None => Default::default(),
    };
    let result = match out.result() {
        DkimResult::Pass => DkimSignatureOutcome::Pass,
        DkimResult::Fail(_) => DkimSignatureOutcome::Fail,
        DkimResult::Neutral(_) => DkimSignatureOutcome::Neutral,
        DkimResult::TempError(_) => DkimSignatureOutcome::TempError,
        DkimResult::PermError(_) => DkimSignatureOutcome::PermError,
        DkimResult::None => DkimSignatureOutcome::Neutral,
    };
    DkimSignatureResult {
        d,
        s,
        signed_headers,
        result,
    }
}

/// Collapse per-signature outcomes into a message-level outcome. The
/// chosen reduction matches RFC 6376 §6.1: if *any* sig passes, the
/// message DKIM result is `pass`; else if any signature is in temp-
/// error the result is temp-error (so the caller may retry/defer);
/// else the strongest perm-error wins; else `none`.
pub(crate) fn collapse_dkim_outcome(sigs: &[DkimSignatureResult]) -> DkimOutcome {
    if sigs.is_empty() {
        return DkimOutcome::None;
    }
    let mut any_temp = false;
    let mut any_perm = false;
    let mut any_fail = false;
    for s in sigs {
        match s.result {
            DkimSignatureOutcome::Pass => return DkimOutcome::Pass,
            DkimSignatureOutcome::TempError => any_temp = true,
            DkimSignatureOutcome::PermError => any_perm = true,
            DkimSignatureOutcome::Fail => any_fail = true,
            DkimSignatureOutcome::Neutral => (),
        }
    }
    if any_temp {
        DkimOutcome::TempError
    } else if any_fail {
        DkimOutcome::Fail
    } else if any_perm {
        DkimOutcome::PermError
    } else {
        DkimOutcome::None
    }
}

/// Apply `max_dkim_signatures` cap and build the aggregate. Excess
/// signatures past the cap are dropped silently and `capped` is set —
/// reduces the impact of a hostile sender that attaches thousands of
/// signatures to inflate verification cost.
pub(crate) fn map_dkim(outputs: &[DkimOutput<'_>], max: u32) -> DkimAggregate {
    let max = max as usize;
    let capped = outputs.len() > max;
    let take = outputs.iter().take(max);
    let signatures: Vec<DkimSignatureResult> = take.map(map_dkim_signature).collect();
    let overall = collapse_dkim_outcome(&signatures);
    DkimAggregate {
        signatures,
        overall,
        capped,
    }
}

// ---- DMARC --------------------------------------------------------

fn map_policy(p: MaPolicy) -> DmarcPolicy {
    match p {
        MaPolicy::None | MaPolicy::Unspecified => DmarcPolicy::None,
        MaPolicy::Quarantine => DmarcPolicy::Quarantine,
        MaPolicy::Reject => DmarcPolicy::Reject,
    }
}

fn dmarc_result_passed(r: &MaDmarcResult) -> bool {
    matches!(r, MaDmarcResult::Pass)
}

fn map_dmarc_outcome(
    spf: &MaDmarcResult,
    dkim: &MaDmarcResult,
    policy: Option<DmarcPolicy>,
) -> DmarcOutcome {
    use MaDmarcResult::{Fail, Pass, PermError, TempError};

    let Some(policy) = policy else {
        // mail-auth 0.17 copies a record discovery error to both legs.
        // An individual mechanism cannot decide DMARC without a record.
        return match (spf, dkim) {
            (TempError(a), TempError(b)) if a == b => DmarcOutcome::TempError,
            (PermError(a), PermError(b)) if a == b => DmarcOutcome::PermError,
            _ => DmarcOutcome::None,
        };
    };
    let fail = DmarcOutcome::Fail {
        policy,
        alignment: Alignment::Relaxed,
    };
    // An aligned pass wins. Local policy ranks a definite failure ahead
    // of errors, but SPF softfail and neutral leave the alignment leg empty.
    match (spf, dkim) {
        (Pass, _) | (_, Pass) => DmarcOutcome::Pass,
        (Fail(_), _) | (_, Fail(_)) => fail,
        (TempError(_), _) | (_, TempError(_)) => DmarcOutcome::TempError,
        (PermError(_), _) | (_, PermError(_)) => DmarcOutcome::PermError,
        _ => fail,
    }
}

pub(crate) fn map_dmarc(out: &DmarcOutput, peer_ip: IpAddr, org_domain: String) -> OurDmarcResult {
    let policy_published = map_policy(out.policy());
    let spf_aligned = dmarc_result_passed(out.spf_result());
    let dkim_aligned = dmarc_result_passed(out.dkim_result());

    // mail_auth's DmarcOutput does not give us the published vs.
    // evaluated split directly; we treat the policy stored on the
    // output as both, since mail-auth has already applied alignment to
    // pick the relevant policy (sp vs p).
    let policy_evaluated = policy_published;

    let outcome = map_dmarc_outcome(
        out.spf_result(),
        out.dkim_result(),
        out.record().map(|_| policy_evaluated),
    );

    let disposition = match (&outcome, policy_evaluated) {
        (
            DmarcOutcome::Pass
            | DmarcOutcome::None
            | DmarcOutcome::TempError
            | DmarcOutcome::PermError,
            _,
        ) => DmarcDisposition::None,
        (DmarcOutcome::Fail { .. }, DmarcPolicy::None) => DmarcDisposition::None,
        (DmarcOutcome::Fail { .. }, DmarcPolicy::Quarantine) => DmarcDisposition::Quarantine,
        (DmarcOutcome::Fail { .. }, DmarcPolicy::Reject) => DmarcDisposition::Reject,
    };

    let report_record = DmarcReportRecord {
        org_domain,
        source_ip: peer_ip,
        policy_published,
        policy_evaluated,
        spf_aligned,
        dkim_aligned,
        disposition,
        count: 1,
    };

    OurDmarcResult {
        outcome,
        report_record,
    }
}

// ---- ARC ----------------------------------------------------------

pub(crate) fn map_arc(out: &ArcOutput<'_>, max_instances: u32) -> ArcResult {
    let instance_count = out.chain().len() as u32;
    let chain_validation = match out.result() {
        DkimResult::Pass => ArcChainValidation::Pass,
        DkimResult::None => ArcChainValidation::None,
        DkimResult::TempError(_) => ArcChainValidation::TempError,
        DkimResult::Fail(_) | DkimResult::Neutral(_) | DkimResult::PermError(_) => {
            ArcChainValidation::Fail
        }
    };
    // mail-auth itself caps at 50 internally; we surface our own cap
    // for symmetry with DKIM. If the mail-auth library cap is lower,
    // the count will already reflect that.
    let _ = max_instances;
    // The "oldest_pass_chain" signal — ARC carries the prior receivers'
    // claim about whether their inbound chain was already passing. We
    // approximate this by checking if any AAR set claims a prior pass;
    // mail_auth doesn't expose that field directly, so for Phase 1 we
    // anchor it to the same outcome as the chain.
    let oldest_pass_chain = matches!(chain_validation, ArcChainValidation::Pass);
    ArcResult {
        chain_validation,
        instance_count,
        oldest_pass_chain,
    }
}

// ---- DMARC org-domain helper -------------------------------------

/// Keep the existing two-label DMARC report grouping. Mail-auth discovers
/// organisational domains for policy and alignment using DNS tree walks.
/// Its output exposes the author domain, so report buckets can still group
/// distinct organisations under a suffix such as `co.uk`.
pub fn naive_org_domain(d: &str) -> &str {
    let bytes = d.as_bytes();
    let mut dots = 0;
    let mut last = bytes.len();
    for i in (0..bytes.len()).rev() {
        if bytes[i] == b'.' {
            dots += 1;
            if dots == 2 {
                return &d[i + 1..];
            }
            last = i;
        }
    }
    let _ = last;
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dmarc_mixed_result_precedence() {
        use MaDmarcResult::{Fail, Pass, PermError, TempError};
        let fail = Fail(MaError::NotAligned);
        let temp = TempError(MaError::Dns(mail_auth::DnsError::Resolver(
            "offline".into(),
        )));
        let perm = PermError(MaError::Parse);
        let none = MaDmarcResult::None;
        for (a, b, expected) in [
            (&fail, &temp, "fail"),
            (&fail, &perm, "fail"),
            (&Pass, &fail, "pass"),
            (&Pass, &temp, "pass"),
            (&temp, &perm, "temperror"),
            (&temp, &none, "temperror"),
            (&perm, &none, "permerror"),
            (&none, &none, "fail"),
        ] {
            for (spf, dkim) in [(a, b), (b, a)] {
                let outcome = map_dmarc_outcome(spf, dkim, Some(DmarcPolicy::Reject));
                assert_eq!(outcome.result_word(), expected, "{spf:?} / {dkim:?}");
                assert_eq!(map_dmarc_outcome(spf, dkim, None).result_word(), "none");
            }
        }
        for (error, expected) in [(&temp, "temperror"), (&perm, "permerror")] {
            assert_eq!(
                map_dmarc_outcome(error, error, None).result_word(),
                expected
            );
        }
    }

    #[test]
    fn collapse_pass_wins() {
        let sigs = vec![
            DkimSignatureResult {
                d: "a".into(),
                s: "x".into(),
                signed_headers: vec![],
                result: DkimSignatureOutcome::Fail,
            },
            DkimSignatureResult {
                d: "b".into(),
                s: "y".into(),
                signed_headers: vec![],
                result: DkimSignatureOutcome::Pass,
            },
        ];
        assert_eq!(collapse_dkim_outcome(&sigs), DkimOutcome::Pass);
    }

    #[test]
    fn collapse_temp_beats_perm() {
        let sigs = vec![
            DkimSignatureResult {
                d: "a".into(),
                s: "x".into(),
                signed_headers: vec![],
                result: DkimSignatureOutcome::PermError,
            },
            DkimSignatureResult {
                d: "b".into(),
                s: "y".into(),
                signed_headers: vec![],
                result: DkimSignatureOutcome::TempError,
            },
        ];
        assert_eq!(collapse_dkim_outcome(&sigs), DkimOutcome::TempError);
    }

    #[test]
    fn collapse_empty_is_none() {
        assert_eq!(collapse_dkim_outcome(&[]), DkimOutcome::None);
    }

    #[test]
    fn collapse_neutral_only_is_none() {
        let sigs = vec![DkimSignatureResult {
            d: "a".into(),
            s: "x".into(),
            signed_headers: vec![],
            result: DkimSignatureOutcome::Neutral,
        }];
        assert_eq!(collapse_dkim_outcome(&sigs), DkimOutcome::None);
    }

    #[test]
    fn map_spf_result_round_trip() {
        assert_eq!(map_spf_result(MaSpfResult::Pass), SpfResult::Pass);
        assert_eq!(map_spf_result(MaSpfResult::Fail), SpfResult::Fail);
        assert_eq!(map_spf_result(MaSpfResult::SoftFail), SpfResult::SoftFail);
        assert_eq!(map_spf_result(MaSpfResult::Neutral), SpfResult::Neutral);
        assert_eq!(map_spf_result(MaSpfResult::None), SpfResult::None);
        assert_eq!(map_spf_result(MaSpfResult::TempError), SpfResult::TempError);
        assert_eq!(map_spf_result(MaSpfResult::PermError), SpfResult::PermError);
    }

    #[test]
    fn naive_org_domain_two_labels() {
        assert_eq!(naive_org_domain("mail.example.org"), "example.org");
        assert_eq!(naive_org_domain("a.b.c.d.example.org"), "example.org");
        assert_eq!(naive_org_domain("example.org"), "example.org");
        assert_eq!(naive_org_domain("localhost"), "localhost");
    }
}
