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
    if let Some(start) = header
        .rfind("\r\n\tdmarc=")
        .map(|pos| pos + "\r\n\tdmarc=".len())
        && let Some(len) = header[start..].find(' ')
    {
        header.replace_range(start..start + len, word);
    }
    (dmarc, header)
}
