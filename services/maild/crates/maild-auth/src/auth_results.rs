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
    let word = dmarc.outcome.result_word();
    // Keep mail-auth's escaped properties and reason comment. Use the same
    // policy verdict as the other surfaces when a record was applied.
    rewrite_dmarc_word(&mut header, word);
    (dmarc, header)
}

pub(crate) fn with_dmarc_timeout(
    ar: AuthenticationResults<'_>,
    peer_ip: IpAddr,
) -> (DmarcResult, String) {
    // mail-auth has no public constructor for a temporary DmarcOutput.
    let mut dmarc = map_dmarc(&DmarcOutput::default(), peer_ip, String::new());
    dmarc.outcome = DmarcOutcome::TempError;
    let header = format!("Authentication-Results: {ar};\r\n\tdmarc=temperror (dns timeout)\r\n");
    (dmarc, header)
}

fn rewrite_dmarc_word(header: &mut String, word: &str) {
    // Only rewrite an outer method, never a result quoted in ARC commentary.
    let marker = ";\r\n\tdmarc=";
    let mut depth = 0_u32;
    let mut quoted = false;
    let mut escaped = false;
    let Some(start) = header.bytes().enumerate().find_map(|(i, c)| {
        if escaped {
            escaped = false;
        } else if c == b'\\' && (quoted || depth > 0) {
            escaped = true;
        } else if c == b'"' && depth == 0 {
            quoted = !quoted;
        } else if !quoted {
            match c {
                b'(' => depth += 1,
                b')' => depth = depth.saturating_sub(1),
                b';' if depth == 0 && header[i..].starts_with(marker) => return Some(i),
                _ => {}
            }
        }
        None
    }) else {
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
    fn correction_preserves_arc_chain_results() {
        let arc = ";\r\n\tarc=pass (i=1;\r\n\tdmarc=none header.from=forward.example)";
        let prefix = format!("Authentication-Results: mail.example.org{arc};\r\n\tdmarc=");
        let mut header = format!("{prefix}none header.from=example.org{arc}\r\n");
        rewrite_dmarc_word(&mut header, "fail");
        assert_eq!(
            header,
            format!("{prefix}fail header.from=example.org{arc}\r\n")
        );
    }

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
