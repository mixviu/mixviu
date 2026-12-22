// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Authentication-Results header composer (RFC 8601).
//!
//! Phase 0: empty surface; the actual builder lands in Phase 2 once
//! the verifier produces the structured fields it needs to render.

#![allow(dead_code)]

use crate::mapping::{map_dmarc, naive_org_domain};
use crate::types::{AuthResultsHeader, DmarcOutcome, DmarcResult};
use mail_auth::{AuthenticationResults, DmarcOutput};
use std::net::IpAddr;

/// Render an `AuthResultsHeader` to its wire-format string. Callers
/// should normally read `header.rendered` directly; this helper
/// exists for places that build the header struct from outside the
/// verifier (tests, ARC sealing fixture rebuilds).
pub fn render(_header: &AuthResultsHeader) -> String {
    // Phase 2.
    String::new()
}

/// Add the DMARC result to the header and return the corresponding verdict.
pub fn with_dmarc_result(
    ar: AuthenticationResults<'_>,
    output: &DmarcOutput,
    peer_ip: IpAddr,
) -> (DmarcResult, String) {
    let org_domain = naive_org_domain(output.domain()).to_string();
    let dmarc = map_dmarc(output, peer_ip, org_domain);
    let mut header = format!(
        "Authentication-Results: {}\r\n",
        ar.with_dmarc_result(output)
    );
    let word = match dmarc.outcome {
        DmarcOutcome::TempError => "temperror",
        DmarcOutcome::PermError => "permerror",
        _ => dmarc.outcome.verdict(),
    };
    // Keep mail-auth's escaped properties and reason comment. Use the same
    // policy verdict as the other surfaces when a record was applied.
    rewrite_dmarc_word(&mut header, word);
    (dmarc, header)
}

fn rewrite_dmarc_word(header: &mut String, word: &str) {
    let marker = "\r\n\tdmarc=";
    let Some(start) = header.rfind(marker) else {
        tracing::warn!("mail-auth header is missing the expected DMARC clause");
        return;
    };
    let start = start + marker.len();
    let result = &header[start..];
    let len = result
        .find([' ', '\t', '\r', '\n', ';', '('])
        .unwrap_or(result.len());
    header.replace_range(start..start + len, word);
}

#[cfg(test)]
mod tests {
    use super::rewrite_dmarc_word;

    #[test]
    fn header_without_dmarc_clause_is_left_unchanged() {
        let original = "Authentication-Results: mail.example.org;\r\n\tdkim=pass\r\n";
        let mut header = original.to_owned();
        rewrite_dmarc_word(&mut header, "fail");
        assert_eq!(header, original);
    }

    #[test]
    fn dmarc_word_is_rewritten_with_or_without_trailing_properties() {
        let prefix = "Authentication-Results: mail.example.org;\r\n\tdmarc=";
        for suffix in [
            "",
            "\r\n",
            " header.from=example.org policy.dmarc=reject\r\n",
        ] {
            let mut header = format!("{prefix}none{suffix}");
            rewrite_dmarc_word(&mut header, "fail");
            assert_eq!(header, format!("{prefix}fail{suffix}"));
        }
    }
}
