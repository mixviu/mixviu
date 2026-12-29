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
    ("anniversaries", "BDAY", "date"),
    ("personalInfo", "EXPERTISE", "value"),
];

const ADDRESS_KINDS: [&str; 18] = [
    "postOfficeBox",
    "apartment",
    "name",
    "locality",
    "region",
    "postcode",
    "country",
    "room",
    "floor",
    "apartment",
    "name",
    "number",
    "building",
    "block",
    "subdistrict",
    "district",
    "landmark",
    "direction",
];

fn uri_scheme(value: &str) -> Option<&str> {
    let (scheme, _) = value.split_once(':')?;
    (scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"+-.".contains(&c)))
    .then_some(scheme)
}

pub(super) fn photo_has_link(value: &str) -> bool {
    uri_scheme(value).is_some_and(|scheme| !scheme.eq_ignore_ascii_case("data"))
}

fn encode_uri(value: &str, opaque: bool) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric()
            || b"-._~".contains(&byte)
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
    // DAVx5 can wrap a URI when it writes out a group. Its escaping
    // belongs to that URI and must survive the wrapper removal.
    if uri_scheme(suffix).is_some() {
        return Some(suffix.to_owned());
    }
    let decoded = decode_uri_component(suffix)?;
    // Avoid decoding arbitrary URI suffixes. Legacy clients also send raw UIDs.
    (uri_scheme(&decoded).is_none()).then_some(decoded)
}

pub fn decode_uri_component(value: &str) -> Option<String> {
    let mut bytes = value.bytes();
    let mut out = Vec::with_capacity(value.len());
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            out.push((high * 16 + low) as u8);
        } else {
            out.push(byte);
        }
    }
    String::from_utf8(out).ok()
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
        let name = header
            .split(';')
            .next()?
            .rsplit('.')
            .next()?
            .to_ascii_uppercase();
        Some(Self {
            header,
            name,
            value,
        })
    }

    pub fn parameters(&self) -> impl Iterator<Item = (&'a str, &'a str)> {
        outside_quotes(self.header, ';')
            .skip(1)
            .map(|parameter| parameter.split_once('=').unwrap_or(("TYPE", parameter)))
    }
}

pub(super) fn outside_quotes(value: &str, delimiter: char) -> impl Iterator<Item = &str> {
    let mut quoted = false;
    value.split(move |c| {
        if c == '"' {
            quoted = !quoted;
        }
        c == delimiter && !quoted
    })
}

pub(super) fn unquote_parameter(value: &str) -> &str {
    value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .filter(|inner| !inner.contains('"'))
        .unwrap_or(value)
}

// The input is already in vCard parameter syntax, so keep existing caret escapes.
pub(super) fn wire_parameter(value: &str) -> std::borrow::Cow<'_, str> {
    if value.contains([':', ';', ',', '"']) || value.contains("^'") {
        format!("\"{}\"", value.replace('"', "^'")).into()
    } else {
        value.into()
    }
}

pub(super) fn parameter(value: &str) -> String {
    format!(
        "\"{}\"",
        value
            .replace('^', "^^")
            .replace('"', "^'")
            .replace("\r\n", "^n")
            .replace(['\r', '\n'], "^n")
    )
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
                Some(other) => {
                    out.push('^');
                    out.push(other);
                }
                None => out.push('^'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

pub(super) fn phone_type(value: &str) -> Option<&str> {
    match value {
        "cell" | "mobile" => Some("mobile"),
        "fax" | "main-number" | "pager" | "text" | "textphone" | "video" | "voice" => Some(value),
        _ => None,
    }
}

pub(super) fn timestamp(value: &str) -> Option<String> {
    let utc = if let Ok(parsed) = datetime::DateTime::parse_from_rfc3339(value) {
        parsed.with_timezone(&datetime::Utc)
    } else {
        datetime::NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%SZ")
            .ok()?
            .and_utc()
    };
    Some(utc.to_rfc3339_opts(datetime::SecondsFormat::AutoSi, true))
}

pub(super) fn wire_timestamp(value: &str) -> Option<String> {
    let parsed = datetime::DateTime::parse_from_rfc3339(value).ok()?;
    Some(
        parsed
            .with_timezone(&datetime::Utc)
            .format("%Y%m%dT%H%M%SZ")
            .to_string(),
    )
}

fn partial_date(value: &str) -> Option<Value> {
    let only_digits = |value: &str| value.bytes().all(|b| b.is_ascii_digit());
    let (year, month, day) = if let Some(value) = value.strip_prefix("--") {
        let value = value.replace('-', "");
        if value.len() != 4 || !only_digits(&value) {
            return None;
        }
        (
            None,
            Some(value[..2].parse::<u8>().ok()?),
            Some(value[2..].parse::<u8>().ok()?),
        )
    } else {
        let value = value.replace('-', "");
        if !matches!(value.len(), 4 | 6 | 8) || !only_digits(&value) {
            return None;
        }
        (
            Some(value[..4].parse::<u16>().ok()?),
            value.get(4..6).and_then(|v| v.parse().ok()),
            value.get(6..8).and_then(|v| v.parse().ok()),
        )
    };
    let mut date = json!({});
    if let Some(year) = year {
        date["year"] = json!(year);
    }
    if let Some(month) = month.filter(|v| (1..=12).contains(v)) {
        date["month"] = json!(month);
    }
    if let Some(day) = day.filter(|v| (1..=31).contains(v)) {
        date["day"] = json!(day);
    }
    Some(date)
}

pub(super) fn property_lines(prop: &str, item: &Value) -> Option<String> {
    let mut params = String::new();
    let mut types = Vec::new();
    if let Some(contexts) = item["contexts"].as_object() {
        types.extend(
            contexts
                .iter()
                .filter(|(_, enabled)| **enabled == true)
                .map(|(kind, _)| {
                    if kind == "private" {
                        "home"
                    } else {
                        kind.as_str()
                    }
                }),
        );
    }
    if prop == "TEL"
        && let Some(features) = item["features"].as_object()
    {
        types.extend(
            features
                .iter()
                .filter(|(_, enabled)| **enabled == true)
                .map(|(kind, _)| {
                    if kind == "mobile" {
                        "cell"
                    } else {
                        kind.as_str()
                    }
                }),
        );
    }
    if !types.is_empty() {
        let _ = write!(
            params,
            ";TYPE={}",
            types
                .into_iter()
                .map(|kind| encode_uri(kind, true))
                .collect::<Vec<_>>()
                .join(",")
        );
    }
    if let Some(pref) = item["pref"]
        .as_u64()
        .filter(|pref| (1..=100).contains(pref))
    {
        let _ = write!(params, ";PREF={pref}");
    }
    if let Some(media_type) = item["mediaType"].as_str() {
        let _ = write!(params, ";MEDIATYPE={}", parameter(media_type));
    }
    let mut name = prop;
    let value = match prop {
        "ORG" => {
            let mut values = vec![esc(item["name"].as_str().unwrap_or_default())];
            let mut sort = vec![esc(item["sortAs"].as_str().unwrap_or_default())];
            if let Some(units) = item["units"].as_array() {
                values.extend(
                    units
                        .iter()
                        .map(|unit| esc(unit["name"].as_str().unwrap_or_default())),
                );
                sort.extend(
                    units
                        .iter()
                        .map(|unit| esc(unit["sortAs"].as_str().unwrap_or_default())),
                );
            }
            if sort.iter().any(|value| !value.is_empty()) {
                let _ = write!(params, ";SORT-AS={}", parameter(&sort.join(",")));
            }
            values.join(";")
        }
        "ADR" => {
            for (key, param) in [
                ("full", "LABEL"),
                ("countryCode", "CC"),
                ("coordinates", "GEO"),
                ("timeZone", "TZ"),
            ] {
                if let Some(value) = item[key].as_str() {
                    let _ = write!(params, ";{param}={}", parameter(value));
                }
            }
            let mut fields: [Vec<String>; 18] = Default::default();
            if let Some(parts) = item["components"].as_array() {
                for part in parts {
                    let Some(kind) = part["kind"].as_str() else {
                        continue;
                    };
                    if let Some(position) = ADDRESS_KINDS.iter().rposition(|value| *value == kind)
                        && let Some(value) = part["value"].as_str()
                    {
                        fields[position].push(esc(value));
                    }
                }
            }
            fields[1] = [7, 8, 9, 12]
                .iter()
                .flat_map(|i| fields[*i].iter().cloned())
                .collect();
            let street = [11, 10]
                .iter()
                .flat_map(|i| fields[*i].iter().cloned())
                .collect::<Vec<_>>()
                .join(" ");
            fields[2] = vec![street];
            fields.map(|field| field.join(",")).join(";")
        }
        "TEL"
            if item["number"]
                .as_str()
                .is_some_and(|s| uri_scheme(s).is_some()) =>
        {
            params.push_str(";VALUE=uri");
            encode_uri(item["number"].as_str()?, false)
        }
        "BDAY" => {
            name = match item["kind"].as_str()? {
                "birth" => "BDAY",
                "death" => "DEATHDATE",
                "wedding" => "ANNIVERSARY",
                _ => return None,
            };
            let date = &item["date"];
            if let Some(scale) = date["calendarScale"].as_str() {
                let _ = write!(params, ";CALSCALE={}", parameter(scale));
            }
            if let Some(utc) = date["utc"].as_str() {
                wire_timestamp(utc)?
            } else {
                match (
                    date["year"].as_u64(),
                    date["month"].as_u64(),
                    date["day"].as_u64(),
                ) {
                    (Some(year), Some(month), Some(day)) => format!("{year:04}{month:02}{day:02}"),
                    (None, Some(month), Some(day)) => format!("--{month:02}{day:02}"),
                    (Some(year), Some(month), None) => format!("{year:04}-{month:02}"),
                    (Some(year), None, None) => format!("{year:04}"),
                    _ => return None,
                }
            }
        }
        "IMPP"
            if item["user"].is_string()
                || item["service"].is_string()
                || item["vCardName"] == "socialprofile" =>
        {
            name = "SOCIALPROFILE";
            if let Some(service) = item["service"].as_str() {
                let _ = write!(params, ";SERVICE-TYPE={}", parameter(service));
            }
            if let Some(uri) = item["uri"].as_str() {
                if let Some(user) = item["user"].as_str() {
                    let _ = write!(params, ";USERNAME={}", parameter(user));
                }
                encode_uri(uri, false)
            } else {
                params.push_str(";VALUE=text");
                esc(item["user"].as_str()?)
            }
        }
        "NOTE" => {
            if let Some(uri) = item["author"]["uri"].as_str() {
                let _ = write!(params, ";AUTHOR={}", parameter(uri));
            }
            if let Some(name) = item["author"]["name"].as_str() {
                let _ = write!(params, ";AUTHOR-NAME={}", parameter(name));
            }
            if let Some(created) = item["created"].as_str().and_then(wire_timestamp) {
                let _ = write!(params, ";CREATED={created}");
            }
            esc(item["note"].as_str()?)
        }
        "EXPERTISE" => {
            name = match item["kind"].as_str()? {
                "expertise" => "EXPERTISE",
                "hobby" => "HOBBY",
                "interest" => "INTEREST",
                _ => return None,
            };
            if let Some(level) = item["level"].as_str() {
                let level = match level {
                    "low" => "beginner",
                    "medium" => "average",
                    "high" => "expert",
                    _ => level,
                };
                let _ = write!(params, ";LEVEL={}", parameter(level));
            }
            if let Some(list) = item["listAs"].as_u64() {
                let _ = write!(params, ";INDEX={list}");
            }
            esc(item["value"].as_str()?)
        }
        "TITLE" | "PHOTO" | "URL" => {
            let field = if prop == "TITLE" {
                if item["kind"] == "role" {
                    name = "ROLE";
                }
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
            if field == "uri" {
                encode_uri(value, false)
            } else {
                esc(value)
            }
        }
        _ => {
            let (_, _, field) = MAPS.iter().find(|(_, name, _)| *name == prop)?;
            let value = item[*field].as_str()?;
            if *field == "uri" {
                encode_uri(value, false)
            } else {
                esc(value)
            }
        }
    };
    Some(format!("{name}{params}:{value}"))
}

pub(super) fn map_property(name: &str) -> Option<(&'static str, &'static str)> {
    let prop = match name {
        "ROLE" => "TITLE",
        "LOGO" | "SOUND" => "PHOTO",
        "CONTACT-URI" => "URL",
        _ => name,
    };
    let prop = match prop {
        "DEATHDATE" | "ANNIVERSARY" => "BDAY",
        "HOBBY" | "INTEREST" => "EXPERTISE",
        "SOCIALPROFILE" => "IMPP",
        _ => prop,
    };
    MAPS.iter()
        .find(|(_, name, _)| *name == prop)
        .map(|(map, _, field)| (*map, *field))
}

pub(super) fn parse_item(line: &ContentLine<'_>, field: &str) -> Value {
    let value = line.value;
    let mut item = match line.name.as_str() {
        "ORG" => {
            let fields = split_escaped(value, ';');
            let mut item = json!({"name":unesc(fields.first().copied().unwrap_or_default())});
            if let Some(units) = fields.get(1..).filter(|units| !units.is_empty()) {
                item["units"] = Value::Array(
                    units
                        .iter()
                        .map(|part| json!({"name":unesc(part)}))
                        .collect(),
                );
            }
            item
        }
        "ADR" => {
            let fields = split_escaped(value, ';');
            let components: Vec<_> = fields
                .iter()
                .zip(ADDRESS_KINDS)
                .enumerate()
                .filter(|(i, _)| fields.len() <= 7 || !matches!(i, 1 | 2))
                .flat_map(|(_, (value, kind))| {
                    split_escaped(value, ',')
                        .into_iter()
                        .filter(|part| !part.is_empty())
                        .map(move |part| json!({"kind":kind,"value":unesc(part)}))
                })
                .collect();
            if components.is_empty() {
                json!({})
            } else {
                json!({"components":components})
            }
        }
        "BDAY" | "DEATHDATE" | "ANNIVERSARY" => {
            let date = if let Some(date) = partial_date(value) {
                date
            } else if let Some(utc) = timestamp(value) {
                json!({"utc":utc})
            } else {
                return Value::Null;
            };
            json!({"date":date})
        }
        "SOCIALPROFILE"
            if line.parameters().any(|(key, value)| {
                key.eq_ignore_ascii_case("VALUE") && value.eq_ignore_ascii_case("text")
            }) =>
        {
            json!({"user":unesc(value),"vCardName":"socialprofile"})
        }
        "SOCIALPROFILE" => json!({"uri":value,"vCardName":"socialprofile"}),
        _ => json!({field: if field == "uri" { value.to_owned() } else { unesc(value) }}),
    };
    if let Some(kind) = match line.name.as_str() {
        "TITLE" => Some("title"),
        "ROLE" => Some("role"),
        "PHOTO" => Some("photo"),
        "LOGO" => Some("logo"),
        "SOUND" => Some("sound"),
        "CONTACT-URI" => Some("contact"),
        "CALURI" => Some("calendar"),
        "SOURCE" => Some("entry"),
        _ => None,
    } {
        item["kind"] = json!(kind);
    }
    if let Some(kind) = match line.name.as_str() {
        "BDAY" => Some("birth"),
        "DEATHDATE" => Some("death"),
        "ANNIVERSARY" => Some("wedding"),
        "EXPERTISE" => Some("expertise"),
        "HOBBY" => Some("hobby"),
        "INTEREST" => Some("interest"),
        _ => None,
    } {
        item["kind"] = json!(kind);
    }
    for (key, value) in line.parameters() {
        match key.to_ascii_uppercase().as_str() {
            "TYPE" => {
                for kind in value.split(',') {
                    let kind = kind.trim_matches('"').to_ascii_lowercase();
                    match kind.as_str() {
                        "pref" => item["pref"] = json!(1),
                        "home" => item["contexts"]["private"] = json!(true),
                        "work" => item["contexts"]["work"] = json!(true),
                        other if line.name == "TEL" => {
                            if let Some(feature) = phone_type(other) {
                                item["features"][feature] = json!(true);
                            }
                        }
                        _ => {}
                    }
                }
            }
            "PREF" => {
                if let Ok(pref @ 1..=100) = value.trim_matches('"').parse::<u8>() {
                    item["pref"] = json!(pref);
                }
            }
            "LABEL" if line.name == "ADR" => item["full"] = json!(decode_parameter(value)),
            "CC" if line.name == "ADR" => item["countryCode"] = json!(decode_parameter(value)),
            "GEO" if line.name == "ADR" => item["coordinates"] = json!(decode_parameter(value)),
            "TZ" if line.name == "ADR" => item["timeZone"] = json!(decode_parameter(value)),
            "MEDIATYPE" => item["mediaType"] = json!(decode_parameter(value)),
            "AUTHOR" if line.name == "NOTE" => {
                item["author"]["uri"] = json!(decode_parameter(value))
            }
            "AUTHOR-NAME" if line.name == "NOTE" => {
                item["author"]["name"] = json!(decode_parameter(value))
            }
            "CREATED" if line.name == "NOTE" => {
                if let Some(time) = timestamp(value) {
                    item["created"] = json!(time);
                }
            }
            "CALSCALE" if item["date"].is_object() => {
                item["date"]["calendarScale"] = json!(decode_parameter(value))
            }
            "SERVICE-TYPE" if line.name == "SOCIALPROFILE" => {
                item["service"] = json!(decode_parameter(value))
            }
            "USERNAME" if line.name == "SOCIALPROFILE" => {
                item["user"] = json!(decode_parameter(value))
            }
            "LEVEL" if line.name == "EXPERTISE" => {
                let value = decode_parameter(value).to_ascii_lowercase();
                item["level"] = json!(match value.as_str() {
                    "beginner" => "low",
                    "average" => "medium",
                    "expert" => "high",
                    _ => &value,
                });
            }
            "INDEX" if matches!(line.name.as_str(), "EXPERTISE" | "HOBBY" | "INTEREST") => {
                if let Ok(index) = value.parse::<u64>() {
                    item["listAs"] = json!(index);
                }
            }
            "SORT-AS" if line.name == "ORG" => {
                let sort = decode_parameter(value);
                let fields = split_escaped(&sort, ',');
                if let Some(first) = fields.first().filter(|field| !field.is_empty()) {
                    item["sortAs"] = json!(unesc(first));
                }
                if let Some(units) = item["units"].as_array_mut() {
                    for (unit, value) in units.iter_mut().zip(fields.iter().skip(1)) {
                        if !value.is_empty() {
                            unit["sortAs"] = json!(unesc(value));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    item
}
