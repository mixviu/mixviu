// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>

//! Authentication-Results header composer (RFC 8601).
//!
//! Phase 0: empty surface; the actual builder lands in Phase 2 once
//! the verifier produces the structured fields it needs to render.

#![allow(dead_code)]

use crate::types::AuthResultsHeader;

pub(crate) fn correct_dmarc_result(
    mut rendered: String,
    result: &crate::types::DmarcResult,
) -> String {
    {
        use crate::types::DmarcOutcome;
        let token = match result.outcome {
            DmarcOutcome::Pass => "pass",
            DmarcOutcome::Fail { .. } => "fail",
            DmarcOutcome::None => "none",
            DmarcOutcome::TempError => "temperror",
            DmarcOutcome::PermError => "permerror",
        };
        // Match the method section delimiter, not a token inside ARC's
        // chain commentary. mail-auth's delimiter is pinned by the wire test.
        let mut depth = 0_u32;
        let mut quoted = false;
        let mut escaped = false;
        for (i, c) in rendered.bytes().enumerate() {
            if escaped {
                escaped = false;
                continue;
            }
            if c == b'\\' && (quoted || depth > 0) {
                escaped = true;
                continue;
            }
            if depth > 0 {
                if c == b'(' {
                    depth += 1;
                }
                if c == b')' {
                    depth -= 1;
                }
                continue;
            }
            if c == b'"' {
                quoted = !quoted;
            }
            if quoted {
                continue;
            }
            if c == b'(' {
                depth = 1;
                continue;
            }
            if c == b';' && rendered[i..].starts_with(";\r\n\tdmarc=") {
                let start = i + ";\r\n\tdmarc=".len();
                let end = rendered[start..]
                    .find(|c: char| c.is_ascii_whitespace() || c == ';')
                    .map_or(rendered.len(), |n| start + n);
                if &rendered[start..end] != token {
                    rendered.replace_range(start..end, token);
                }
                break;
            }
        }
    }
    rendered
}

/// Render an `AuthResultsHeader` to its wire-format string. Callers
/// should normally read `header.rendered` directly; this helper
/// exists for places that build the header struct from outside the
/// verifier (tests, ARC sealing fixture rebuilds).
pub fn render(_header: &AuthResultsHeader) -> String {
    // Phase 2.
    String::new()
}

#[cfg(test)]
mod tests {
    #[test]
    fn correction_preserves_arc_chain_results() {
        use crate::types::*;
        let result = crate::mapping::map_dmarc(
            &mail_auth::DmarcOutput::new("example.org".into()).with_record(std::sync::Arc::new({
                use mail_auth::common::parse::TxtRecordParser;
                mail_auth::dmarc::Dmarc::parse(b"v=DMARC1; p=reject").unwrap()
            })),
            "192.0.2.1".parse().unwrap(),
            "example.org".into(),
        );
        assert!(matches!(result.outcome, DmarcOutcome::Fail { .. }));
        // ARC commentary is content, even when it contains a folded-looking
        // DMARC token. The outer DMARC method alone is corrected.
        let arc = ";\r\n\tarc=pass (i=1;\r\n\tdmarc=none header.from=forward.example)";
        let raw = format!(
            "Authentication-Results: mail.example.org{arc};\r\n\tdmarc=none header.from=example.org policy.dmarc=none{arc}\r\n"
        );
        assert_eq!(
            super::correct_dmarc_result(raw, &result),
            format!(
                "Authentication-Results: mail.example.org{arc};\r\n\tdmarc=fail header.from=example.org policy.dmarc=none{arc}\r\n"
            )
        );
    }
}
