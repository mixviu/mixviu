// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Individual Email header properties (RFC 8621 §§4.1.2–4.1.3).

use std::collections::HashMap;

use mail_parser::{
    Address, Header, HeaderForm, HeaderValue, Message, decoders::charsets::map::charset_decoder,
    parsers::MessageStream,
};
use serde_json::{Value, json};
use unicode_normalization::UnicodeNormalization;

use super::{email_address_objects, email_addresses, is_atext};

pub(super) struct HeaderProperty {
    pub(super) key: String,
    name: String,
    form: HeaderForm,
    all: bool,
}

impl HeaderProperty {
    pub(super) fn parse(key: &str) -> Option<Self> {
        let mut fields = key.strip_prefix("header:")?.split(':');
        let name = fields.next()?;
        if name.is_empty() || !name.bytes().all(|byte| (33..=126).contains(&byte)) {
            return None;
        }
        let suffix = fields.next();
        let form = match suffix {
            None | Some("all" | "asRaw") => HeaderForm::Raw,
            Some("asText") => HeaderForm::Text,
            Some("asAddresses") => HeaderForm::Addresses,
            Some("asGroupedAddresses") => HeaderForm::GroupedAddresses,
            Some("asMessageIds") => HeaderForm::MessageIds,
            Some("asDate") => HeaderForm::Date,
            Some("asURLs") => HeaderForm::URLs,
            _ => return None,
        };
        let all = if suffix == Some("all") {
            true
        } else {
            match fields.next() {
                None => false,
                Some("all") => true,
                _ => return None,
            }
        };
        if fields.next().is_some() || !form_allowed(name, form) {
            return None;
        }
        Some(Self {
            key: key.to_owned(),
            name: name.to_ascii_lowercase(),
            form,
            all,
        })
    }

    pub(super) fn missing(&self) -> Value {
        if self.all {
            Value::Array(Vec::new())
        } else {
            Value::Null
        }
    }
}

pub(super) fn project_headers(
    message: &Message<'_>,
    properties: &[HeaderProperty],
    remaining_bytes: usize,
    base_projection: impl FnOnce() -> Value,
) -> Option<(Value, usize)> {
    if properties.is_empty() {
        return Some((base_projection(), 0));
    }
    let mut by_name: HashMap<String, Vec<&Header<'_>>> = HashMap::new();
    for header in message.headers() {
        by_name
            .entry(header.name.as_str().to_ascii_lowercase())
            .or_default()
            .push(header);
    }
    let matching_headers = |property: &HeaderProperty| {
        let headers = by_name.get(&property.name).map_or(&[][..], Vec::as_slice);
        if property.all {
            headers
        } else {
            &headers[headers.len().saturating_sub(1)..]
        }
    };
    let mut bytes = 0;
    for property in properties {
        for header in matching_headers(property) {
            bytes += (header.offset_end - header.offset_start) as usize;
            if bytes > remaining_bytes {
                return None;
            }
        }
    }

    let mut projection = base_projection();
    for property in properties {
        let parse = |header: &&Header<'_>| {
            message
                .raw_message
                .get(header.offset_start as usize..header.offset_end as usize)
                .map_or(Value::Null, |bytes| parse_value(property.form, bytes))
        };
        let headers = matching_headers(property);
        projection[&property.key] = if property.all {
            Value::Array(headers.iter().map(parse).collect())
        } else {
            headers.last().map_or(Value::Null, parse)
        };
    }
    Some((projection, bytes))
}

fn form_allowed(name: &str, form: HeaderForm) -> bool {
    use HeaderForm::*;
    if form == Raw {
        return true;
    }
    // RFC 8621 permits all forms for names outside RFC 5322 and RFC 2369.
    match name.to_ascii_lowercase().as_str() {
        "subject" | "comments" | "keywords" => form == Text,
        "from" | "sender" | "reply-to" | "to" | "cc" | "bcc" | "resent-from" | "resent-sender"
        | "resent-reply-to" | "resent-to" | "resent-cc" | "resent-bcc" => {
            matches!(form, Addresses | GroupedAddresses)
        }
        "message-id" | "in-reply-to" | "references" | "resent-message-id" => form == MessageIds,
        "date" | "resent-date" => form == Date,
        "list-help" | "list-unsubscribe" | "list-subscribe" | "list-post" | "list-owner"
        | "list-archive" => form == URLs,
        "received" | "return-path" => false,
        _ => true,
    }
}

fn parse_value(form: HeaderForm, bytes: &[u8]) -> Value {
    let raw = || {
        let bytes = bytes
            .strip_suffix(b"\r\n")
            .or_else(|| bytes.strip_suffix(b"\n"))
            .unwrap_or(bytes);
        String::from_utf8_lossy(bytes)
    };
    match form {
        HeaderForm::Raw => json!(raw().replace('\0', "")),
        HeaderForm::Text => json!(parse_text(&raw())),
        HeaderForm::Addresses => {
            let value = MessageStream::new(bytes).parse_address();
            email_addresses(value.as_address())
        }
        HeaderForm::GroupedAddresses => match MessageStream::new(bytes).parse_address() {
            HeaderValue::Address(Address::Group(groups)) => Value::Array(
                groups
                    .iter()
                    .map(|group| {
                        json!({
                            "name": group.name.as_deref().map(clean_name),
                            "addresses": email_address_objects(group.addresses.iter()),
                        })
                    })
                    .collect(),
            ),
            HeaderValue::Address(Address::List(addresses)) => json!([{
                "name": null,
                "addresses": email_address_objects(addresses.iter()),
            }]),
            _ => json!([]),
        },
        HeaderForm::MessageIds => json!(parse_message_ids(&raw())),
        HeaderForm::Date => match MessageStream::new(bytes).parse_date() {
            HeaderValue::DateTime(date) => {
                let wire_date = date.to_rfc3339();
                if datetime::DateTime::parse_from_rfc3339(&wire_date).is_ok() {
                    json!(wire_date)
                } else {
                    Value::Null
                }
            }
            _ => Value::Null,
        },
        HeaderForm::URLs => json!(parse_urls(&raw())),
    }
}

pub(super) fn clean_name(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).nfc().collect()
}

fn parse_text(raw: &str) -> String {
    let unfolded = raw.replace("\r\n", "").replace('\n', "");
    let mut value = unfolded.trim_start_matches(' ');
    let mut text = String::new();
    let mut previous_encoded = false;
    while !value.is_empty() {
        let word_start = value.len() - value.trim_start_matches([' ', '\t']).len();
        let (space, rest) = value.split_at(word_start);
        let word_end = rest.find([' ', '\t']).unwrap_or(rest.len());
        let (word, next) = rest.split_at(word_end);
        let decoded = decode_word(word);
        if !(previous_encoded && decoded.is_some()) {
            text.push_str(space);
        }
        previous_encoded = decoded.is_some();
        text.push_str(decoded.as_deref().unwrap_or(word));
        value = next;
    }
    text.chars().filter(|c| *c != '\0').nfc().collect()
}

fn decode_word(word: &str) -> Option<String> {
    if word.len() > 75 || !word.is_ascii() || !word.ends_with("?=") {
        return None;
    }
    let encoded = word.strip_prefix('=')?;
    let (charset, _) = encoded.strip_prefix('?')?.split_once('?')?;
    let charset = charset.split('*').next()?;
    // mail-parser decodes UTF-8 directly, without a charset table entry.
    if !charset.eq_ignore_ascii_case("utf-8") && !charset.eq_ignore_ascii_case("utf8") {
        charset_decoder(charset.as_bytes())?;
    }
    // The vendored decoder expects the stream immediately after the opening '='.
    let mut stream = MessageStream::new(encoded.as_bytes());
    let decoded = stream.decode_rfc2047()?;
    (stream.remaining() == 0).then(|| clean_name(&decoded))
}

// Consume folding white space and possibly nested, backslash-escaped comments.
fn after_cfws(mut value: &str) -> Option<&str> {
    loop {
        value = value.trim_start_matches([' ', '\t', '\r', '\n']);
        let Some(comment) = value.strip_prefix('(') else {
            return Some(value);
        };
        let mut depth = 1;
        let mut escaped = false;
        let end = comment.bytes().position(|byte| {
            match byte {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'(' => depth += 1,
                b')' => depth -= 1,
                _ => {}
            }
            depth == 0
        })?;
        value = &comment[end + 1..];
    }
}

fn parse_message_ids(mut raw: &str) -> Option<Vec<String>> {
    use crate::attachments::{MAX_MESSAGE_ID_BYTES, MAX_MESSAGE_ID_LIST_BYTES, MAX_MESSAGE_IDS};

    // RFC 5322 §2.2.3 removes the CRLF from each fold and preserves the WSP.
    // Reject every other newline before CFWS or quoted-pair parsing.
    let mut unfolded = String::new();
    let mut raw = if raw.contains(['\r', '\n']) {
        while let Some(index) = raw.find(['\r', '\n']) {
            unfolded.push_str(&raw[..index]);
            raw = raw[index..].strip_prefix("\r\n")?;
            if !raw.starts_with([' ', '\t']) {
                return None;
            }
        }
        unfolded.push_str(raw);
        unfolded.as_str()
    } else {
        raw
    };

    let mut ids = Vec::new();
    let mut bytes = 0;
    loop {
        raw = after_cfws(raw)?;
        if raw.is_empty() {
            return (!ids.is_empty()).then_some(ids);
        }
        if ids.len() >= MAX_MESSAGE_IDS {
            return None;
        }
        let (id, rest) = message_id(raw)?;
        let len = id.len() + 2;
        bytes += len;
        if len > MAX_MESSAGE_ID_BYTES || bytes > MAX_MESSAGE_ID_LIST_BYTES {
            return None;
        }
        ids.push(id);
        raw = rest;
    }
}

// RFC 5322 §§3.6.4 and 4.5.4. For obsolete IDs, keep the quoted
// local-part or literal and discard CFWS between syntactic tokens.
fn message_id(raw: &str) -> Option<(String, &str)> {
    let mut raw = after_cfws(raw.strip_prefix('<')?)?;
    let mut id = String::new();
    raw = id_atoms(raw, &mut id, true)?.strip_prefix('@')?;
    id.push('@');
    raw = after_cfws(raw)?;
    let rest = if raw.starts_with('[') {
        let (literal, rest) = delimited_id(
            raw,
            b']',
            |byte| matches!(byte, 33..=90 | 94..=126 | b' ' | b'\t'),
        )?;
        id.push_str(literal);
        after_cfws(rest)?
    } else {
        id_atoms(raw, &mut id, false)?
    };
    Some((id, rest.strip_prefix('>')?))
}

fn id_atoms<'a>(mut raw: &'a str, id: &mut String, quoted: bool) -> Option<&'a str> {
    loop {
        raw = after_cfws(raw)?;
        let (word, rest) = if quoted && raw.starts_with('"') {
            delimited_id(raw, b'"', |byte| matches!(byte, 32..=126 | b'\t'))?
        } else {
            let end = raw.bytes().take_while(|&byte| is_atext(byte)).count();
            if end == 0 {
                return None;
            }
            raw.split_at(end)
        };
        id.push_str(word);
        let rest = after_cfws(rest)?;
        let Some(next) = rest.strip_prefix('.') else {
            return Some(rest);
        };
        id.push('.');
        raw = next;
    }
}

fn delimited_id(raw: &str, closing: u8, allowed: impl Fn(u8) -> bool) -> Option<(&str, &str)> {
    let mut escaped = false;
    for (index, byte) in raw.bytes().enumerate().skip(1) {
        if escaped {
            if !(byte == b'\t' || (32..=126).contains(&byte)) {
                return None;
            }
            escaped = false;
        } else if byte == closing {
            return Some(raw.split_at(index + 1));
        } else if byte == b'\\' {
            escaped = true;
        } else if !allowed(byte) {
            return None;
        }
    }
    None
}

fn parse_urls(mut raw: &str) -> Option<Vec<String>> {
    let mut urls = Vec::new();
    while let Some((url, rest)) = after_cfws(raw)
        .and_then(|value| value.strip_prefix('<'))
        .and_then(|value| value.split_once('>'))
    {
        let url: String = url.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        if reqwest::Url::parse(&url).is_err() {
            break;
        }
        urls.push(url);
        // RFC 2369 §2 keeps the preceding URLs if a later item is malformed.
        let Some(next) = after_cfws(rest).and_then(|value| value.strip_prefix(',')) else {
            break;
        };
        raw = next;
    }
    (!urls.is_empty()).then_some(urls)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_ids_unfold_obsolete_local_parts_and_domain_literals() {
        assert_eq!(
            parse_value(
                HeaderForm::MessageIds,
                b" <\"old\r\n local\"@example.com>\r\n\t<old@[example\r\n\tliteral]>\r\n",
            ),
            json!(["\"old local\"@example.com", "old@[example\tliteral]"]),
        );
    }

    #[test]
    fn message_ids_reject_bare_newlines_and_preserve_modern_ids() {
        for raw in [
            "<\"old\r local\"@example.com>",
            "<old@[example\n literal]>",
            "<\"old\\\n local\"@example.com>",
            "<old\r@example.com>",
            "<old@[example\r\nliteral]>",
        ] {
            assert_eq!(
                parse_value(HeaderForm::MessageIds, raw.as_bytes()),
                Value::Null
            );
        }
        assert_eq!(
            parse_value(
                HeaderForm::MessageIds,
                b"<one.two+tag@example.com>\r\n\t<two@[IPv6:2001:db8::1]>\r\n",
            ),
            json!(["one.two+tag@example.com", "two@[IPv6:2001:db8::1]"]),
        );
    }
}
