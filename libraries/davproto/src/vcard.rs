// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! JSContact (RFC 9553) ↔ vCard 4.0 (RFC 6350) conversion.
//! Mapped fields include the structured name; unmapped properties survive
//! DAV PUTs in the verbatim vCard stash.

use serde_json::{Map, Value, json};
use std::collections::HashSet;

mod edits;
mod properties;
mod version;
pub use edits::{
    merge_dav_edit, patch_card, patch_dav_card, preserve_unmapped, recover_legacy_properties,
};
use properties::{
    ContentLine, MAPS, map_property, member_uri, parse_item, property_lines, timestamp,
    wire_timestamp,
};
pub use properties::{decode_uri_component, local_member_uid};
pub use version::{Version, convert_version};

/// Key under which a DAV PUT stashes the client's **verbatim** vCard in
/// the stored JSContact `data`, for a lossless GET round-trip. JMAP-
/// created contacts have no such key and emit from their fields.
pub const RAW_VCARD_KEY: &str = "mix:rawVCard";
/// Previous storage spelling, accepted by readers during the rename.
pub const LEGACY_VCARD_KEY: &str = "mixos:rawVCard";
/// Fields materialised from columns that used to appear before the other
/// properties of a generated vCard. Keep their position through the upgrade.
pub const COLUMN_ORDER_KEY: &str = "mix:davColumnOrder";

/// Retired wire key, used only to reject data that needs migration.
// Legacy key name, kept verbatim: stored objects written under it are refused
// rather than read. Renaming it would make old data look current.
pub const RETIRED_VCARD_KEY: &str = "cosmix:rawVCard";

/// Read the verbatim representation, rejecting retired keys before any fallback.
pub fn raw_vcard(data: &serde_json::Value) -> anyhow::Result<Option<&str>> {
    crate::validate_raw_keys(data)?;
    Ok(data
        .get(RAW_VCARD_KEY)
        .or_else(|| data.get(LEGACY_VCARD_KEY))
        .and_then(|v| v.as_str()))
}

/// Escape a vCard text value (RFC 6350 §3.4): backslash, comma, semicolon,
/// and newline are escaped; bare CR is dropped.
fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            ',' => o.push_str("\\,"),
            ';' => o.push_str("\\;"),
            '\n' => o.push_str("\\n"),
            '\r' => {}
            _ => o.push(c),
        }
    }
    o
}

/// Build a vCard 4.0 string from a contact's indexed fields + JSContact
/// `data` (for an FN fallback). FN is required by RFC 6350 §6.2.1, so it
/// falls back to `name.full` then the UID. Lines are CRLF-terminated.
pub fn contact_to_vcf(
    uid: &str,
    full_name: Option<&str>,
    email: Option<&str>,
    company: Option<&str>,
    data: &serde_json::Value,
) -> anyhow::Result<String> {
    render_contact(uid, full_name, email, company, data, false)
}

/// The representation from before complete CardDAV projection, for upgrades.
pub fn legacy_contact_to_vcf(
    uid: &str,
    full_name: Option<&str>,
    email: Option<&str>,
    company: Option<&str>,
    data: &Value,
) -> anyhow::Result<String> {
    render_contact(uid, full_name, email, company, data, true)
}

fn render_contact(
    uid: &str,
    full_name: Option<&str>,
    email: Option<&str>,
    company: Option<&str>,
    data: &Value,
    legacy: bool,
) -> anyhow::Result<String> {
    if let Some(raw) = raw_vcard(data)? {
        return Ok(raw.to_string());
    }
    let mut lines = vec!["BEGIN:VCARD".to_string(), "VERSION:4.0".to_string()];
    lines.push(format!("UID:{}", esc(uid)));

    let fn_val = full_name
        .or_else(|| jscontact_full_name(data))
        .unwrap_or(uid);
    lines.push(format!("FN:{}", esc(fn_val)));
    if let Some(name) = structured_name(data) {
        lines.push(format!("N:{name}"));
    }

    for (field, prop, column) in [
        ("emails", "EMAIL", email),
        ("organizations", "ORG", company),
    ] {
        if legacy || !data[field].is_object() {
            if let Some(value) = column {
                lines.push(format!("{prop}:{}", esc(value)));
            }
        } else if data[COLUMN_ORDER_KEY][field] == true
            && let Some(items) = data[field].as_object()
        {
            lines.extend(items.values().filter_map(|item| property_lines(prop, item)));
        }
    }
    if legacy {
        if let Some(phone) = data["phones"]
            .as_object()
            .and_then(|map| map.values().next())
            .and_then(|phone| phone["number"].as_str())
            .filter(|number| !number.is_empty())
        {
            lines.push(format!("TEL:{}", esc(phone)));
        }
        lines.push("END:VCARD".into());
        return Ok(lines.join("\r\n") + "\r\n");
    }
    if let Some(kind) = data["kind"].as_str() {
        lines.push(format!("KIND:{}", esc(kind)));
        if kind == "group"
            && let Some(members) = data["members"].as_object()
        {
            lines.extend(
                members
                    .iter()
                    .filter(|(_, value)| **value == true)
                    .map(|(key, _)| format!("MEMBER:{}", member_uri(key))),
            );
        }
    }
    for (key, prop) in [("prodId", "PRODID"), ("language", "LANGUAGE")] {
        if let Some(value) = data[key].as_str() {
            lines.push(format!("{prop}:{}", esc(value)));
        }
    }
    for (key, prop) in [("created", "CREATED"), ("updated", "REV")] {
        if let Some(value) = data[key].as_str().and_then(wire_timestamp) {
            lines.push(format!("{prop}:{value}"));
        }
    }
    if let Some(keywords) = data["keywords"].as_object() {
        let values = keywords
            .iter()
            .filter(|(_, value)| **value == true)
            .map(|(key, _)| esc(key))
            .collect::<Vec<_>>();
        if !values.is_empty() {
            lines.push(format!("CATEGORIES:{}", values.join(",")));
        }
    }
    for (field, prop, _) in MAPS {
        if data[COLUMN_ORDER_KEY][field] != true
            && let Some(items) = data[field].as_object()
        {
            lines.extend(items.values().filter_map(|item| property_lines(prop, item)));
        }
    }
    lines.push("END:VCARD".to_string());
    let mut out = lines.join("\r\n");
    out.push_str("\r\n");
    Ok(out)
}

/// The fields a DAV PUT extracts from an incoming vCard: the indexed
/// columns plus a JSContact `data` that stashes the verbatim vCard under
/// [`RAW_VCARD_KEY`] for a lossless round-trip.
pub struct ParsedContact {
    pub uid: Option<String>,
    pub full_name: Option<String>,
    pub email: Option<String>,
    pub company: Option<String>,
    pub data: serde_json::Value,
}

/// Unfold vCard logical lines (RFC 6350 §3.2): a CRLF (or LF) followed by
/// a single space or tab is a line continuation.
fn unfold(vcf: &str) -> String {
    vcf.replace("\r\n ", "")
        .replace("\r\n\t", "")
        .replace("\n ", "")
        .replace("\n\t", "")
}

/// Unfold before decoding when a sender splits a UTF-8 code point at a fold.
/// Well-formed UTF-8 is passed through verbatim for the raw vCard stash.
pub fn parse_vcf_bytes(bytes: &[u8]) -> anyhow::Result<ParsedContact> {
    if let Ok(vcf) = std::str::from_utf8(bytes) {
        return parse_vcf(vcf);
    }
    let mut unfolded = Vec::with_capacity(bytes.len());
    for (i, &byte) in bytes.iter().enumerate() {
        if matches!(byte, b' ' | b'\t') && i > 0 && bytes[i - 1] == b'\n' {
            unfolded.pop();
            if unfolded.last() == Some(&b'\r') {
                unfolded.pop();
            }
        } else {
            unfolded.push(byte);
        }
    }
    parse_vcf(std::str::from_utf8(&unfolded)?)
}

/// Unescape a vCard text value (inverse of [`esc`]).
fn unesc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') | Some('N') => o.push('\n'),
                Some(other) => o.push(other),
                None => o.push('\\'),
            }
        } else {
            o.push(c);
        }
    }
    o
}

const NAME_KINDS: [&str; 7] = [
    "surname",
    "given",
    "given2",
    "title",
    "credential",
    "surname2",
    "generation",
];

// Keep escape pairs intact until both levels of N's grammar have been split.
fn split_escaped(value: &str, delimiter: char) -> Vec<&str> {
    let mut start = 0;
    let mut escaped = false;
    let mut parts = Vec::new();
    for (i, c) in value.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == delimiter {
            parts.push(&value[start..i]);
            start = i + c.len_utf8();
        }
    }
    parts.push(&value[start..]);
    parts
}

fn parse_name(value: &str) -> Vec<serde_json::Value> {
    let fields: Vec<Vec<String>> = split_escaped(value, ';')
        .into_iter()
        .take(NAME_KINDS.len())
        .map(|field| {
            split_escaped(field, ',')
                .into_iter()
                .filter(|s| !s.is_empty())
                .map(unesc)
                .collect()
        })
        .collect();
    fields
        .iter()
        .zip(NAME_KINDS)
        .flat_map(|(values, kind)| {
            // RFC 9555 §2.5.5. Prefer the explicit extended field to its
            // backwards-compatible copy in the legacy field.
            let preferred = match kind {
                "surname" => fields.get(5),
                "credential" => fields.get(6),
                _ => None,
            }
            .map(|field| field.iter().map(String::as_str).collect::<HashSet<_>>());
            values
                .iter()
                .filter(move |value| {
                    !preferred
                        .as_ref()
                        .is_some_and(|field| field.contains(value.as_str()))
                })
                .map(move |value| serde_json::json!({"kind":kind,"value":value}))
        })
        .collect()
}

fn structured_name(data: &serde_json::Value) -> Option<String> {
    let components = data["name"]["components"].as_array()?;
    let mut fields = NAME_KINDS.map(|kind| {
        components
            .iter()
            .filter(|c| c["kind"] == kind)
            .filter_map(|c| c["value"].as_str())
            .map(esc)
            .collect::<Vec<_>>()
    });
    let extended = !fields[5].is_empty() || !fields[6].is_empty();
    for (legacy, extra) in [(0, 5), (4, 6)] {
        let compatibility = fields[extra].clone();
        fields[legacy].extend(compatibility);
    }
    let count = if extended { NAME_KINDS.len() } else { 5 };
    Some(
        fields[..count]
            .iter()
            .map(|values| values.join(","))
            .collect::<Vec<_>>()
            .join(";"),
    )
}

/// Synchronise N after a structured name edit, preserving unrelated properties.
/// An absent components array removes N; an empty array emits five empty fields.
pub fn patch_name(raw: &str, data: &serde_json::Value) -> String {
    let name = structured_name(data);
    let mut out = Vec::new();
    let mut written = false;
    for line in unfold(raw).lines() {
        let line = line.trim_end_matches('\r');
        let prop = line.split([';', ':']).next().unwrap_or("");
        let prop = prop.rsplit('.').next().unwrap_or(prop);
        if prop.eq_ignore_ascii_case("N") {
            if !written && let Some(value) = &name {
                let header = line.split_once(':').map(|(h, _)| h).unwrap_or("N");
                out.push(format!("{header}:{value}"));
                written = true;
            }
        } else {
            if prop.eq_ignore_ascii_case("END")
                && !written
                && let Some(value) = &name
            {
                out.push(format!("N:{value}"));
                written = true;
            }
            out.push(line.to_string());
        }
    }
    out.join("\r\n") + "\r\n"
}

/// Parse the shared contact properties and retain the original card.
pub fn parse_vcf(vcf: &str) -> anyhow::Result<ParsedContact> {
    let mut parsed = inspect_vcf(vcf);
    anyhow::ensure!(parsed.full_name.is_some(), "vCard missing required FN");
    parsed.data[RAW_VCARD_KEY] = vcf.into();
    Ok(parsed)
}

/// Extract readable properties from previously imported cards, including
/// those with no FN. PUT still requires FN and retains the original body.
pub fn inspect_vcf(vcf: &str) -> ParsedContact {
    let unfolded = unfold(vcf);
    let mut uid = None;
    let mut full_name = None;
    let mut name = None;
    let mut kind = None;
    let mut members = Map::new();
    let mut data = json!({"@type":"Card"});

    for line in unfolded.lines() {
        let Some(line) = ContentLine::parse(line) else {
            continue;
        };
        let value = line.value;
        match line.name.as_str() {
            "UID" if uid.is_none() => uid = Some(unesc(value)),
            "FN" if full_name.is_none() => full_name = Some(unesc(value)),
            "N" if name.is_none() => name = Some(parse_name(value)),
            "KIND" => kind = Some(value.to_ascii_lowercase()),
            "X-ADDRESSBOOKSERVER-KIND" if kind.is_none() => kind = Some(value.to_ascii_lowercase()),
            "MEMBER" | "X-ADDRESSBOOKSERVER-MEMBER" if !value.is_empty() => {
                members.insert(value.into(), json!(true));
            }
            "PRODID" => data["prodId"] = json!(unesc(value)),
            "LANGUAGE" => data["language"] = json!(unesc(value)),
            "CREATED" | "REV" => {
                if let Some(value) = timestamp(value) {
                    data[if line.name == "CREATED" {
                        "created"
                    } else {
                        "updated"
                    }] = json!(value);
                }
            }
            "CATEGORIES" => {
                for category in split_escaped(value, ',') {
                    data["keywords"][unesc(category)] = json!(true);
                }
            }
            _ => {
                if let Some((map, field)) = map_property(&line.name) {
                    if line.name == "PHOTO" && !properties::photo_has_link(value) {
                        continue;
                    }
                    let item = parse_item(&line, field);
                    if item.is_null() {
                        continue;
                    }
                    if data[map].is_null() {
                        data[map] = json!({});
                    }
                    let Some(items) = data[map].as_object_mut() else {
                        continue;
                    };
                    let key = if items.is_empty() {
                        "default".into()
                    } else {
                        format!("p{:07}", items.len())
                    };
                    items.insert(key, item);
                }
            }
        }
    }

    if let Some(u) = &uid {
        data["uid"] = serde_json::Value::String(u.clone());
    }
    if let Some(n) = &full_name {
        data["name"] = serde_json::json!({ "full": n });
    }
    if let Some(components) = name.filter(|components| !components.is_empty()) {
        data["name"]["components"] = serde_json::json!(components);
    }
    if let Some(kind) = kind {
        if kind == "group" {
            data["members"] = Value::Object(members);
        }
        data["kind"] = json!(kind);
    }
    let email = preferred(&data, "emails", "address").map(str::to_owned);
    let company = preferred(&data, "organizations", "name").map(str::to_owned);

    ParsedContact {
        uid,
        full_name,
        email,
        company,
        data,
    }
}

/// Lowest explicit preference wins, with property order resolving ties.
pub fn preferred<'a>(data: &'a Value, map: &str, field: &str) -> Option<&'a str> {
    data[map]
        .as_object()?
        .values()
        .filter_map(|item| {
            Some((
                item["pref"].as_u64().unwrap_or(u64::MAX),
                item[field].as_str()?,
            ))
        })
        .min_by_key(|(pref, _)| *pref)
        .map(|(_, value)| value)
}

/// Patch the `FN` / `EMAIL` / `ORG` values of an existing vCard in place,
/// **preserving every other line** (phones, N, X-props, params). Used when
/// a structured (JMAP) edit touches a contact that carries a verbatim
/// vCard ([`RAW_VCARD_KEY`]) — so the DAV representation stays consistent
/// with the edit without losing the rich fields the structured model
/// doesn't carry. Only non-empty values are applied; the property+params
/// prefix before the first `:` is kept (so `EMAIL;TYPE=work` survives).
pub fn patch_vcf(
    raw: &str,
    full_name: Option<&str>,
    email: Option<&str>,
    company: Option<&str>,
    phone: Option<&str>,
) -> String {
    let fnv = full_name.filter(|s| !s.is_empty());
    let emv = email.filter(|s| !s.is_empty());
    let orv = company.filter(|s| !s.is_empty());
    let phv = phone.filter(|s| !s.is_empty());
    let mut out: Vec<String> = Vec::new();
    let (mut set_fn, mut set_em, mut set_or, mut set_ph) = (false, false, false, false);

    for line in unfold(raw).lines() {
        let l = line.trim_end_matches('\r');
        let prop = l
            .split([';', ':'])
            .next()
            .unwrap_or("")
            .to_ascii_uppercase();
        let colon = l.find(':');
        match (prop.as_str(), colon) {
            ("FN", Some(i)) if fnv.is_some() && !set_fn => {
                out.push(format!("{}:{}", &l[..i], esc(fnv.unwrap())));
                set_fn = true;
            }
            ("EMAIL", Some(i)) if emv.is_some() && !set_em => {
                out.push(format!("{}:{}", &l[..i], esc(emv.unwrap())));
                set_em = true;
            }
            ("ORG", Some(i)) if orv.is_some() && !set_or => {
                out.push(format!("{}:{}", &l[..i], esc(orv.unwrap())));
                set_or = true;
            }
            ("TEL", Some(i)) if phv.is_some() && !set_ph => {
                out.push(format!("{}:{}", &l[..i], esc(phv.unwrap())));
                set_ph = true;
            }
            ("END", _) => {
                if let Some(v) = fnv
                    && !set_fn
                {
                    out.push(format!("FN:{}", esc(v)));
                }
                if let Some(v) = emv
                    && !set_em
                {
                    out.push(format!("EMAIL:{}", esc(v)));
                }
                if let Some(v) = orv
                    && !set_or
                {
                    out.push(format!("ORG:{}", esc(v)));
                }
                if let Some(v) = phv
                    && !set_ph
                {
                    out.push(format!("TEL:{}", esc(v)));
                }
                out.push(l.to_string());
            }
            _ => out.push(l.to_string()),
        }
    }
    let mut s = out.join("\r\n");
    s.push_str("\r\n");
    s
}

/// The primary phone number for a stored contact: the first JSContact
/// `phones` entry's `number`, falling back to the first `TEL` line of a
/// stashed vCard ([`RAW_VCARD_KEY`]) — so TB-imported contacts (whose
/// phone lives only in the raw vCard) surface a number too.
pub fn primary_phone(data: &serde_json::Value) -> anyhow::Result<Option<String>> {
    let raw = raw_vcard(data)?;
    if let Some(num) = preferred(data, "phones", "number").filter(|num| !num.is_empty()) {
        return Ok(Some(num.to_string()));
    }
    if let Some(raw) = raw {
        for line in unfold(raw).lines().filter_map(ContentLine::parse) {
            if line.name == "TEL" {
                let v = unesc(line.value.trim());
                if !v.is_empty() {
                    return Ok(Some(v));
                }
            }
        }
    }
    Ok(None)
}

/// Set the primary phone `number` in a JSContact `data`, **preserving**
/// any existing `phones` map (siblings + per-phone metadata): updates the
/// first entry's `number`, or creates a `default` entry if none exist.
pub fn set_primary_phone(data: &mut serde_json::Value, number: &str) -> anyhow::Result<()> {
    crate::validate_raw_keys(data)?;
    anyhow::ensure!(data.is_object(), "contact is not an object");
    if let Some(map) = data.get_mut("phones").and_then(|v| v.as_object_mut()) {
        if let Some(obj) = map.values_mut().next() {
            if !obj.is_object() {
                *obj = serde_json::json!({});
            }
            obj["number"] = serde_json::Value::String(number.to_string());
        } else {
            map.insert("default".into(), serde_json::json!({ "number": number }));
        }
    } else {
        data["phones"] = serde_json::json!({ "default": { "number": number } });
    }
    Ok(())
}

/// JSContact `name.full` — the formatted full name, if present.
fn jscontact_full_name(data: &serde_json::Value) -> Option<&str> {
    data.get("name")
        .and_then(|n| n.get("full"))
        .and_then(|f| f.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_legacy_groups_quoted_parameters_and_a_utf8_fold() {
        let mut card = b"BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Name\r\nN:".to_vec();
        card.extend("山田;Zo".as_bytes());
        card.extend(b"\xc3\r\n \xab;;;\r\nEMAIL;X-TEST=\"test:a;b\";TYPE=\"work,PREF\":a@example.com\r\nEMAIL:b@example.com\r\nX-ADDRESSBOOKSERVER-KIND:group\r\nX-ADDRESSBOOKSERVER-MEMBER:urn:uuid:a%20b\r\nEND:VCARD\r\n");
        let parsed = parse_vcf_bytes(&card).unwrap();
        assert_eq!(parsed.data["name"]["components"][1]["value"], "Zoë");
        assert_eq!(
            parsed.data["emails"]["default"],
            json!({"address":"a@example.com","contexts":{"work":true},"pref":1})
        );
        assert_eq!(parsed.data["emails"].as_object().unwrap().len(), 2);
        assert_eq!(parsed.data["kind"], "group");
        assert_eq!(parsed.data["members"], json!({"urn:uuid:a%20b": true}));
        assert_eq!(
            local_member_uid("urn:uuid:a%2520b").as_deref(),
            Some("a%20b")
        );
        assert_eq!(local_member_uid("https://example.com/a%20b"), None);
    }

    #[test]
    fn renders_all_card_properties_and_member_uris() {
        let data = serde_json::json!({
            "kind":"group", "members":{"a":true,"a b":true,"a%20b":true,"é":true,
                "ABCDEF12-3456-7890-ABCD-EF1234567890":true,
                "urn:uuid:fedcba98-7654-3210-fedc-ba9876543210":true,
                "https://example.com/a%20b":true},
            "emails":{"a":{"address":"a@example.com"},
                "b":{"address":"b@example.com","contexts":{"private":true},"pref":1},
                "c":{"address":"c@example.com","contexts":{"work":true}}},
            "phones":{"a":{"number":"111"},"b":{"number":"tel:+123;ext=4",
                "contexts":{"work":true},"features":{"mobile":true},"pref":1}},
            "organizations":{"a":{"name":"First, Inc.","units":[{"name":"Lab"}]},
                "b":{"name":"Second"}},
            "notes":{"a":{"note":"line\nEND:VCARD"}}
        });
        let card = contact_to_vcf("a", Some("Group"), None, None, &data).unwrap();
        for line in [
            "UID:a",
            "KIND:group",
            "MEMBER:urn:uuid:a",
            "MEMBER:urn:uuid:a%20b",
            "MEMBER:urn:uuid:a%2520b",
            "MEMBER:urn:uuid:%C3%A9",
            "MEMBER:urn:uuid:ABCDEF12-3456-7890-ABCD-EF1234567890",
            "MEMBER:urn:uuid:fedcba98-7654-3210-fedc-ba9876543210",
            "MEMBER:https://example.com/a%20b",
            "EMAIL:a@example.com",
            "EMAIL;TYPE=home;PREF=1:b@example.com",
            "EMAIL;TYPE=work:c@example.com",
            "TEL:111",
            "TEL;TYPE=work,cell;PREF=1;VALUE=uri:tel:+123;ext=4",
            "ORG:First\\, Inc.;Lab",
            "ORG:Second",
            "NOTE:line\\nEND:VCARD",
        ] {
            assert!(
                card.lines().any(|actual| actual == line),
                "missing {line}: {card}"
            );
        }
        assert_eq!(card.lines().filter(|line| *line == "END:VCARD").count(), 1);
    }

    #[test]
    fn large_name_preserves_component_order_and_extended_values() {
        let surnames: Vec<_> = (0..6_000).map(|n| format!("Surname{n}")).collect();
        let extended: Vec<_> = surnames.iter().skip(1).step_by(2).rev().cloned().collect();
        let name = format!(
            "{};Ava;;;PhD,Jr.;{};Jr.",
            surnames.join(","),
            extended.join(",")
        );
        let component = |kind: &str, value: &str| serde_json::json!({"kind":kind,"value":value});
        let expected: Vec<_> = surnames
            .iter()
            .step_by(2)
            .map(|value| component("surname", value))
            .chain([component("given", "Ava"), component("credential", "PhD")])
            .chain(extended.iter().map(|value| component("surname2", value)))
            .chain([component("generation", "Jr.")])
            .collect();
        assert_eq!(parse_name(&name), expected);
    }

    #[test]
    fn retired_vcard_key_errors_before_raw_or_field_fallback() {
        let expected = format!(
            "retired wire key {RETIRED_VCARD_KEY:?} present: migrate the stored object to {RAW_VCARD_KEY:?}"
        );
        for retired_value in [serde_json::json!("old body"), serde_json::Value::Null] {
            let mut data = serde_json::json!({
                "name": { "full": "Field fallback" },
                "phones": { "default": { "number": "123" } }
            });
            data[RETIRED_VCARD_KEY] = retired_value;
            for current_value in [None, Some("current body")] {
                if let Some(raw) = current_value {
                    data[RAW_VCARD_KEY] = serde_json::json!(raw);
                }
                assert_eq!(raw_vcard(&data).unwrap_err().to_string(), expected);
                assert_eq!(
                    contact_to_vcf("u", Some("Field fallback"), None, None, &data)
                        .unwrap_err()
                        .to_string(),
                    expected
                );
                assert_eq!(primary_phone(&data).unwrap_err().to_string(), expected);
                let original = data.clone();
                assert_eq!(
                    set_primary_phone(&mut data, "456").unwrap_err().to_string(),
                    expected
                );
                assert_eq!(data, original);
            }
        }
    }

    #[test]
    fn emits_valid_vcard() {
        let data = serde_json::json!({});
        let vcf = contact_to_vcf(
            "c-1",
            Some("Ada Lovelace"),
            Some("ada@example.com"),
            Some("Analytical Engines"),
            &data,
        )
        .unwrap();
        assert!(vcf.starts_with("BEGIN:VCARD\r\nVERSION:4.0\r\n"));
        assert!(vcf.contains("UID:c-1\r\n"));
        assert!(vcf.contains("FN:Ada Lovelace\r\n"));
        assert!(vcf.contains("EMAIL:ada@example.com\r\n"));
        assert!(vcf.contains("ORG:Analytical Engines\r\n"));
        assert!(vcf.ends_with("END:VCARD\r\n"));
    }

    #[test]
    fn set_primary_phone_preserves_siblings_and_metadata() {
        let mut d =
            serde_json::json!({"phones":{"home":{"number":"111","features":{"voice":true}}}});
        set_primary_phone(&mut d, "999").unwrap();
        assert_eq!(d["phones"]["home"]["number"], "999"); // first entry updated
        assert_eq!(d["phones"]["home"]["features"]["voice"], true); // metadata kept
        let mut e = serde_json::json!({"@type":"Card"});
        set_primary_phone(&mut e, "555").unwrap();
        assert_eq!(e["phones"]["default"]["number"], "555"); // created when absent
    }

    #[test]
    fn primary_phone_raw_fallback_exact_tel() {
        // A custom `TELX:` must not be mistaken for `TEL:`.
        let d = serde_json::json!({"mix:rawVCard":
            "BEGIN:VCARD\r\nFN:N\r\nTELX:nope\r\nTEL;TYPE=cell:real\r\nEND:VCARD\r\n"});
        assert_eq!(primary_phone(&d).unwrap().as_deref(), Some("real"));
    }

    #[test]
    fn fn_falls_back_to_jscontact_then_uid() {
        let data = serde_json::json!({ "name": { "full": "Grace Hopper" } });
        let vcf = contact_to_vcf("c-2", None, None, None, &data).unwrap();
        assert!(vcf.contains("FN:Grace Hopper\r\n"));

        let empty = serde_json::json!({});
        let vcf2 = contact_to_vcf("c-3", None, None, None, &empty).unwrap();
        assert!(vcf2.contains("FN:c-3\r\n"));
    }

    #[test]
    fn escapes_special_chars() {
        let data = serde_json::json!({});
        let vcf = contact_to_vcf("c-4", Some("Doe; John, Jr."), None, None, &data).unwrap();
        assert!(vcf.contains("FN:Doe\\; John\\, Jr.\r\n"));
    }

    #[test]
    fn parse_extracts_fields_and_stashes_raw() {
        let vcf = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:u-9\r\nFN:Alan Turing\r\n\
                   EMAIL;TYPE=work:alan@example.com\r\nORG:Bletchley;Hut 8\r\nEND:VCARD\r\n";
        let p = parse_vcf(vcf).unwrap();
        assert_eq!(p.uid.as_deref(), Some("u-9"));
        assert_eq!(p.full_name.as_deref(), Some("Alan Turing"));
        assert_eq!(p.email.as_deref(), Some("alan@example.com"));
        assert_eq!(p.company.as_deref(), Some("Bletchley")); // first ORG field
        assert_eq!(p.data[RAW_VCARD_KEY], vcf);
    }

    #[test]
    fn raw_stash_round_trips_through_emit() {
        let vcf = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:u\r\nFN:N\r\n\
                   X-CUSTOM:keep-me\r\nEND:VCARD\r\n";
        let p = parse_vcf(vcf).unwrap();
        let out = contact_to_vcf("u", Some("N"), None, None, &p.data).unwrap();
        assert_eq!(out, vcf);
        assert!(out.contains("X-CUSTOM:keep-me"));
    }

    #[test]
    fn parse_rejects_missing_fn() {
        let vcf = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:u\r\nEND:VCARD\r\n";
        assert!(parse_vcf(vcf).is_err());
    }

    #[test]
    fn patch_preserves_other_lines() {
        let vcf = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:u\r\nFN:Old Name\r\n\
                   TEL;VALUE=UNKNOWN:53 684 245\r\nEMAIL;TYPE=work:old@x.com\r\nEND:VCARD\r\n";
        let out = patch_vcf(vcf, Some("New Name"), Some("new@x.com"), Some("Acme"), None);
        assert!(out.contains("FN:New Name\r\n")); // updated
        assert!(out.contains("EMAIL;TYPE=work:new@x.com\r\n")); // value changed, params kept
        assert!(out.contains("TEL;VALUE=UNKNOWN:53 684 245\r\n")); // phone PRESERVED (None = no change)
        assert!(out.contains("UID:u\r\n")); // uid preserved
        assert!(out.contains("ORG:Acme\r\n")); // added (wasn't present)
        assert!(!out.contains("Old Name"));
    }

    #[test]
    fn phone_round_trips_and_patches() {
        // primary_phone derives from a stashed vCard's TEL line.
        let p = parse_vcf(
            "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:T\r\nTEL;TYPE=cell:+61400000000\r\nEND:VCARD\r\n",
        )
        .unwrap();
        assert_eq!(
            primary_phone(&p.data).unwrap().as_deref(),
            Some("+61400000000")
        );
        assert_eq!(p.data["phones"]["default"]["number"], "+61400000000"); // also structured
        // emit builds a TEL from data.phones for a non-raw contact.
        let data = serde_json::json!({"phones":{"x":{"number":"123"}}});
        assert!(
            contact_to_vcf("u", Some("N"), None, None, &data)
                .unwrap()
                .contains("TEL:123\r\n")
        );
        // patch updates the TEL value, keeping its params + other lines.
        let raw =
            "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:N\r\nTEL;TYPE=cell:111\r\nNOTE:keep\r\nEND:VCARD\r\n";
        let out = patch_vcf(raw, None, None, None, Some("999"));
        assert!(out.contains("TEL;TYPE=cell:999\r\n"));
        assert!(out.contains("NOTE:keep\r\n"));
        assert!(!out.contains(":111"));
    }

    #[test]
    fn unfolds_continuation_lines() {
        let vcf = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Very Long\r\n  Name\r\nEND:VCARD\r\n";
        let p = parse_vcf(vcf).unwrap();
        assert_eq!(p.full_name.as_deref(), Some("Very Long Name"));
    }
}
