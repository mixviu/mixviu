// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Header parsing and authentication-result provenance for mail delivery.

use maild_auth::Domain;

pub(crate) struct RawDkimHeaders<'a> {
    fields: Vec<(usize, &'a [u8])>,
    end: usize,
}

impl RawDkimHeaders<'_> {
    pub(crate) fn matches_parser(&self, parsed: &[mail_parser::Header<'_>]) -> bool {
        // offset_field precedes the name, and offset_end follows the last
        // physical line (including CRLF), even for a folded field.
        parsed.len() == self.fields.len()
            && parsed.last().map(|header| header.offset_end as usize) == Some(self.end)
            && parsed
                .iter()
                .zip(&self.fields)
                .all(|(header, (start, name))| {
                    header.offset_field as usize == *start
                        && header.name.as_str().as_bytes().eq_ignore_ascii_case(name)
                })
    }

    pub(crate) fn count(&self, name: &str) -> usize {
        self.fields
            .iter()
            .filter(|(_, field)| field.eq_ignore_ascii_case(name.as_bytes()))
            .count()
    }
}

/// Walk the original SMTP header block using the field boundaries and names
/// that mail-auth signs. Restrict this to unambiguous CRLF-delimited fields.
pub(crate) fn unambiguous_dkim_headers(raw: &[u8]) -> Option<RawDkimHeaders<'_>> {
    let mut fields = Vec::new();
    let mut start = 0;
    for physical_line in raw.split_inclusive(|&byte| byte == b'\n') {
        let line = physical_line.strip_suffix(b"\r\n")?;
        if line.is_empty() {
            return (!fields.is_empty()).then_some(RawDkimHeaders { fields, end: start });
        }
        if !line.iter().all(|&byte| matches!(byte, b'\t' | b' '..=b'~')) {
            return None;
        }
        if matches!(line[0], b' ' | b'\t') {
            if fields.is_empty() {
                return None;
            }
        } else {
            let colon = line.iter().position(|&byte| byte == b':')?;
            let name = &line[..colon];
            if name.is_empty() || !name.iter().all(u8::is_ascii_graphic) {
                return None;
            }
            fields.push((start, name));
        }
        start += physical_line.len();
    }
    None
}

/// Extract the domain from the *first* `From:` address using the
/// existing `mail_parser` dependency. Returns `None` if the message
/// has no `From:` header, the header has no addr-spec, or the
/// addr-spec has no `@`. Domain is ASCII-lowercased; non-ASCII
/// bytes pass through unchanged (DNS comparison is ASCII-case-
/// insensitive, and IDN normalisation to A-labels is the caller's
/// job — `[[dkim.domain]]` rejects non-ASCII rows up front, so a
/// U-label here will simply fail to match any configured signer).
///
/// For `Address::Group` (RFC 5322 §3.4), the first addr-spec across all
/// groups wins.
pub fn from_header_domain(raw: &[u8]) -> Option<Domain> {
    let parsed = mail_parser::MessageParser::default().parse_headers(raw)?;
    // `Message::from()` resolves via `Vec<Header>::header_value`,
    // which scans headers in reverse and returns the LAST `From:` —
    // an attacker who can stuff a second `From:` header into the
    // outbound message body could otherwise steer `d=` away from the
    // header a downstream verifier inspects. RFC 5322 forbids
    // multiple From slots, but the parser tolerates them; we
    // deliberately pick the FIRST wire-order one.
    let part = parsed.parts.first()?;
    let from_value = part
        .headers
        .iter()
        .find(|h| h.name == mail_parser::HeaderName::From)?
        .value
        .as_address()?;
    match from_value {
        mail_parser::Address::List(list) => list.iter().find_map(addr_domain),
        mail_parser::Address::Group(groups) => groups
            .iter()
            .flat_map(|g| g.addresses.iter())
            .find_map(addr_domain),
    }
}

fn addr_domain(a: &mail_parser::Addr<'_>) -> Option<Domain> {
    let addr = a.address.as_deref()?;
    let (_, dom) = addr.rsplit_once('@')?;
    let dom = dom.trim();
    if dom.is_empty() {
        return None;
    }
    Some(Domain::new(dom.to_ascii_lowercase()))
}

/// Use the same header-name interpretation as stored-message readers. The
/// byte-level authserv parser still owns CFWS/quoted-id matching.
pub(crate) fn strip_own_results(data: &[u8], host: &str) -> (Vec<u8>, u32) {
    let Some(message) = mail_parser::MessageParser::default().parse_headers(data) else {
        return maild_auth::ar_trim::trim_forged_authentication_results(data, host);
    };
    let mut out = Vec::with_capacity(data.len());
    let mut cursor = 0;
    let mut removed = 0;
    for h in message.headers() {
        if !h
            .name
            .as_str()
            .eq_ignore_ascii_case("Authentication-Results")
        {
            continue;
        }
        let start = h.offset_field as usize;
        let end = h.offset_end as usize;
        if let Some(colon) = data[start..end].iter().position(|c| *c == b':') {
            let mut canonical = b"Authentication-Results:".to_vec();
            canonical.extend_from_slice(&data[start + colon + 1..end]);
            if maild_auth::ar_trim::trim_forged_authentication_results(&canonical, host).1 > 0 {
                out.extend_from_slice(&data[cursor..start]);
                cursor = end;
                removed += 1;
            }
        }
    }
    out.extend_from_slice(&data[cursor..]);
    (out, removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dkim_header_comparison_checks_field_starts_and_block_end() {
        let first = b"From: alice@example.org\r\n";
        let folded = b"sUbJeCt: first line\r\n\tsecond line\r\n";
        let raw = [&first[..], &folded[..], b"\r\nbody\r\n"].concat();
        let walked = unambiguous_dkim_headers(&raw).unwrap();
        assert_eq!(
            walked.fields,
            [(0, &b"From"[..]), (first.len(), &b"sUbJeCt"[..])]
        );
        assert_eq!(walked.end, first.len() + folded.len());

        let parsed = mail_parser::MessageParser::default()
            .parse_headers(&raw)
            .unwrap();
        let mut headers = parsed.headers().to_vec();
        assert!(walked.matches_parser(&headers));
        assert!(!walked.matches_parser(&headers[1..]));
        headers[0].offset_field += 1;
        assert!(!walked.matches_parser(&headers));
        headers[0].offset_field -= 1;
        headers[1].offset_end -= 2;
        assert!(!walked.matches_parser(&headers));
    }

    fn dom(s: &str) -> Domain {
        Domain::new(s)
    }

    #[test]
    fn returns_lowercased_domain_for_simple_from() {
        let msg = b"From: alice@Example.ORG\r\nSubject: hi\r\n\r\nbody\r\n";
        assert_eq!(from_header_domain(msg), Some(dom("example.org")));
    }

    #[test]
    fn returns_first_when_multiple_from_slots() {
        // RFC 5322 allows multiple addresses in a single From: header;
        // we pick the first one.
        let msg = b"From: alice@first.example, bob@second.example\r\n\r\nbody\r\n";
        assert_eq!(from_header_domain(msg), Some(dom("first.example")));
    }

    #[test]
    fn handles_display_name_with_brackets() {
        let msg = b"From: \"Alice\" <alice@example.org>\r\n\r\nbody\r\n";
        assert_eq!(from_header_domain(msg), Some(dom("example.org")));
    }

    #[test]
    fn handles_group_address_first_member() {
        let msg = b"From: Friends:alice@example.org,bob@elsewhere.example;\r\n\r\nbody\r\n";
        assert_eq!(from_header_domain(msg), Some(dom("example.org")));
    }

    #[test]
    fn returns_none_when_no_from_header() {
        let msg = b"To: bob@example.org\r\nSubject: hi\r\n\r\nbody\r\n";
        assert_eq!(from_header_domain(msg), None);
    }

    #[test]
    fn returns_none_when_from_has_no_at_sign() {
        let msg = b"From: bogus\r\n\r\nbody\r\n";
        assert_eq!(from_header_domain(msg), None);
    }

    #[test]
    fn returns_none_when_message_unparseable() {
        // Completely empty input — mail_parser returns None.
        assert_eq!(from_header_domain(b""), None);
    }

    #[test]
    fn picks_first_from_header_when_duplicated() {
        // RFC 5322 forbids multiple From: but `mail_parser` tolerates
        // them; using the LAST one (mail_parser's default
        // `header_value` semantics) would let an attacker steer `d=`
        // away from the receiver-visible From by appending a second
        // header. Wire-order first must win.
        let msg = b"From: alice@first.example\r\n\
                    From: attacker@evil.example\r\n\
                    To: bob@x.example\r\n\r\nbody\r\n";
        assert_eq!(from_header_domain(msg), Some(dom("first.example")));
    }

    #[test]
    fn idn_passthrough_ascii_only_lowercase() {
        // Non-ASCII bytes pass through unchanged; ASCII letters
        // lowercased. This is `to_ascii_lowercase` semantics, by
        // design: DNS comparison is ASCII-case-insensitive and the
        // signer adapter rejects non-ASCII rows, so a U-label here
        // is best left untouched so the lookup miss is obvious.
        let msg = "From: alice@ÉXample.org\r\n\r\nbody\r\n".as_bytes();
        let got = from_header_domain(msg).expect("some");
        assert_eq!(got.as_str(), "Éxample.org");
    }
}
