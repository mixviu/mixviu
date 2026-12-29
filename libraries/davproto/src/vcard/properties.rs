// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{esc, split_escaped, unesc};
use serde_json::{Value, json};
use std::fmt::Write;

pub(super) const MAPS: &[(&str, &str, &str)] = &[
    ("emails", "EMAIL", "address"),
    ("phones", "TEL", "number"),
    ("organizations", "ORG", "name"),
    ("addresses", "ADR", "full"),
    ("nicknames", "NICKNAME", "name"),
    ("titles", "TITLE", "name"),
    ("notes", "NOTE", "note"),
    ("links", "URL", "uri"),
    ("onlineServices", "IMPP", "uri"),
    ("preferredLanguages", "LANG", "language"),
    ("media", "PHOTO", "uri"),
    ("schedulingAddresses", "CALADRURI", "uri"),
    ("calendars", "CALURI", "uri"),
    ("directories", "SOURCE", "uri"),
    ("cryptoKeys", "KEY", "uri"),
];

const ADDRESS_KINDS: [&str; 18] = [
    "postOfficeBox", "apartment", "name", "locality", "region", "postcode", "country",
    "room", "floor", "apartment", "name", "number", "building", "block", "subdistrict",
    "district", "landmark", "direction",
];

fn uri_scheme(value: &str) -> Option<&str> {
    let (scheme, _) = value.split_once(':')?;
    (scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme.bytes().all(|c| c.is_ascii_alphanumeric() || b"+-.".contains(&c)))
        .then_some(scheme)
}

fn encode_uri(value: &str, opaque: bool) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte)
            || (!opaque && b":/?#[]@!$&'()*+,;=%".contains(&byte))
        {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

pub(super) fn member_uri(key: &str) -> String {
    if uri_scheme(key).is_some() {
        encode_uri(key, false)
    } else {
        format!("urn:uuid:{}", encode_uri(key, true))
    }
}

/// A possible account-local UID for a MEMBER. Match the result against the
/// account before using it. The original URI remains the fallback.
pub fn local_member_uid(uri: &str) -> Option<String> {
    let prefix = uri.get(..9)?;
    if !prefix.eq_ignore_ascii_case("urn:uuid:") {
        return None;
    }
    let suffix = &uri[9..];
    let mut bytes = suffix.bytes();
    let mut out = Vec::with_capacity(suffix.len());
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            out.push((high * 16 + low) as u8);
        } else {
            out.push(byte);
        }
    }
    let decoded = String::from_utf8(out).ok()?;
    // Avoid decoding arbitrary URI suffixes. Legacy clients also send raw UIDs.
    (uri_scheme(&decoded).is_none()).then_some(decoded)
}

pub(super) struct ContentLine<'a> {
    pub header: &'a str,
    pub name: String,
    pub value: &'a str,
}

impl<'a> ContentLine<'a> {
    pub fn parse(line: &'a str) -> Option<Self> {
        let colon = outside_quotes(line, ':').next()?.len();
        let header = line.get(..colon)?;
        let value = line.get(colon + 1..)?;
        let name = header.split(';').next()?.rsplit('.').next()?.to_ascii_uppercase();
        Some(Self { header, name, value })
    }

    pub fn parameters(&self) -> impl Iterator<Item = (&'a str, &'a str)> {
        outside_quotes(self.header, ';').skip(1).map(|parameter| {
            parameter.split_once('=').unwrap_or(("TYPE", parameter))
        })
    }
}

fn outside_quotes(value: &str, delimiter: char) -> impl Iterator<Item = &str> {
    let mut quoted = false;
    value.split(move |c| {
        if c == '"' { quoted = !quoted; }
        c == delimiter && !quoted
    })
}

pub(super) fn parameter(value: &str) -> String {
    format!("\"{}\"", value.replace('^', "^^").replace('"', "^'")
        .replace("\r\n", "^n").replace(['\r', '\n'], "^n"))
}

fn decode_parameter(value: &str) -> String {
    let mut chars = value.trim_matches('"').chars();
    let mut out = String::new();
    while let Some(ch) = chars.next() {
        if ch == '^' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('\'') => out.push('"'),
                Some('^') => out.push('^'),
                Some(other) => { out.push('^'); out.push(other); }
                None => out.push('^'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn phone_type(value: &str) -> Option<&str> {
    match value {
        "cell" => Some("mobile"),
        "fax" | "main-number" | "pager" | "text" | "textphone" | "video" | "voice" => Some(value),
        _ => None,
    }
}

pub(super) fn property_lines(prop: &str, item: &Value) -> Option<String> {
    let mut params = String::new();
    let mut types = Vec::new();
    if let Some(contexts) = item["contexts"].as_object() {
        types.extend(contexts.iter().filter(|(_, enabled)| **enabled == true)
            .map(|(kind, _)| if kind == "private" { "home" } else { kind.as_str() }));
    }
    if prop == "TEL" && let Some(features) = item["features"].as_object() {
        types.extend(features.iter().filter(|(_, enabled)| **enabled == true)
            .map(|(kind, _)| if kind == "mobile" { "cell" } else { kind.as_str() }));
    }
    if !types.is_empty() {
        let _ = write!(params, ";TYPE={}", types.into_iter().map(|kind| encode_uri(kind, true)).collect::<Vec<_>>().join(","));
    }
    if let Some(pref) = item["pref"].as_u64().filter(|pref| (1..=100).contains(pref)) {
        let _ = write!(params, ";PREF={pref}");
    }
    let mut name = prop;
    let value = match prop {
        "ORG" => {
            let mut values = vec![esc(item["name"].as_str().unwrap_or_default())];
            if let Some(units) = item["units"].as_array() {
                values.extend(units.iter().map(|unit| esc(unit["name"].as_str().unwrap_or_default())));
            }
            values.join(";")
        }
        "ADR" => {
            for (key, param) in [("full", "LABEL"), ("countryCode", "CC"), ("coordinates", "GEO"), ("timeZone", "TZ")] {
                if let Some(value) = item[key].as_str() {
                    let _ = write!(params, ";{param}={}", parameter(value));
                }
            }
            let mut fields: [Vec<String>; 18] = Default::default();
            if let Some(parts) = item["components"].as_array() {
                for part in parts {
                    let Some(kind) = part["kind"].as_str() else { continue };
                    if let Some(position) = ADDRESS_KINDS.iter().rposition(|value| *value == kind)
                        && let Some(value) = part["value"].as_str()
                    {
                        fields[position].push(esc(value));
                    }
                }
            }
            fields[1] = [7, 8, 9, 12].iter().flat_map(|i| fields[*i].iter().cloned()).collect();
            let street = [11, 10].iter().flat_map(|i| fields[*i].iter().cloned()).collect::<Vec<_>>().join(" ");
            fields[2] = vec![street];
            fields.map(|field| field.join(",")).join(";")
        }
        "TEL" if item["number"].as_str().is_some_and(|s| uri_scheme(s).is_some()) => {
            params.push_str(";VALUE=uri");
            encode_uri(item["number"].as_str()?, false)
        }
        "TITLE" | "PHOTO" | "URL" => {
            let field = if prop == "TITLE" {
                if item["kind"] == "role" { name = "ROLE"; }
                "name"
            } else {
                name = match item["kind"].as_str() {
                    Some("logo") if prop == "PHOTO" => "LOGO",
                    Some("sound") if prop == "PHOTO" => "SOUND",
                    Some("contact") if prop == "URL" => "CONTACT-URI",
                    _ => prop,
                };
                "uri"
            };
            let value = item[field].as_str()?;
            if field == "uri" { encode_uri(value, false) } else { esc(value) }
        }
        _ => {
            let (_, _, field) = MAPS.iter().find(|(_, name, _)| *name == prop)?;
            let value = item[*field].as_str()?;
            if *field == "uri" { encode_uri(value, false) } else { esc(value) }
        }
    };
    Some(format!("{name}{params}:{value}"))
}

pub(super) fn map_property(name: &str) -> Option<(&'static str, &'static str)> {
    let prop = match name {
        "ROLE" => "TITLE", "LOGO" | "SOUND" => "PHOTO", "CONTACT-URI" => "URL", _ => name,
    };
    MAPS.iter().find(|(_, name, _)| *name == prop).map(|(map, _, field)| (*map, *field))
}

pub(super) fn parse_item(line: &ContentLine<'_>, field: &str) -> Value {
    let value = line.value;
    let mut item = match line.name.as_str() {
        "ORG" => {
            let fields = split_escaped(value, ';');
            let mut item = json!({"name":unesc(fields[0])});
            if fields.len() > 1 {
                item["units"] = Value::Array(fields[1..].iter().map(|part| json!({"name":unesc(part)})).collect());
            }
            item
        }
        "ADR" => {
            let fields = split_escaped(value, ';');
            let components: Vec<_> = fields.iter().zip(ADDRESS_KINDS).enumerate()
                .filter(|(i, _)| fields.len() <= 7 || !matches!(i, 1 | 2))
                .flat_map(|(_, (value, kind))| split_escaped(value, ',').into_iter()
                    .filter(|part| !part.is_empty()).map(move |part| json!({"kind":kind,"value":unesc(part)})))
                .collect();
            if components.is_empty() { json!({}) } else { json!({"components":components}) }
        }
        _ => json!({field: if field == "uri" { value.to_owned() } else { unesc(value) }}),
    };
    if let Some(kind) = match line.name.as_str() {
        "TITLE" => Some("title"), "ROLE" => Some("role"), "PHOTO" => Some("photo"),
        "LOGO" => Some("logo"), "SOUND" => Some("sound"), "CONTACT-URI" => Some("contact"),
        "CALURI" => Some("calendar"), "SOURCE" => Some("entry"), _ => None,
    } {
        item["kind"] = json!(kind);
    }
    for (key, value) in line.parameters() {
        match key.to_ascii_uppercase().as_str() {
            "TYPE" => for kind in value.split(',') {
                let kind = kind.trim_matches('"').to_ascii_lowercase();
                match kind.as_str() {
                    "pref" => item["pref"] = json!(1),
                    "home" => item["contexts"]["private"] = json!(true),
                    "work" => item["contexts"]["work"] = json!(true),
                    other if line.name == "TEL" => {
                        if let Some(feature) = phone_type(other) { item["features"][feature] = json!(true); }
                    }
                    _ => {}
                }
            },
            "PREF" => if let Ok(pref @ 1..=100) = value.trim_matches('"').parse::<u8>() {
                item["pref"] = json!(pref);
            },
            "LABEL" if line.name == "ADR" => item["full"] = json!(decode_parameter(value)),
            "CC" if line.name == "ADR" => item["countryCode"] = json!(decode_parameter(value)),
            "GEO" if line.name == "ADR" => item["coordinates"] = json!(decode_parameter(value)),
            "TZ" if line.name == "ADR" => item["timeZone"] = json!(decode_parameter(value)),
            "MEDIATYPE" => item["mediaType"] = json!(decode_parameter(value)),
            _ => {}
        }
    }
    item
}
