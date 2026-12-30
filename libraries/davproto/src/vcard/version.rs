// SPDX-License-Identifier: MIT OR Apache-2.0

use super::properties::{outside_quotes, unquote_parameter, wire_parameter};
use super::{ContentLine, split_escaped, unfold};
use std::borrow::Cow;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Version {
    V3,
    #[default]
    V4,
}

impl Version {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::V3 => "3.0",
            Self::V4 => "4.0",
        }
    }

    pub fn of(raw: &str) -> Option<Self> {
        match version_property(&unfold_if_needed(raw)) {
            Some("3.0") => Some(Self::V3),
            Some("4.0") => Some(Self::V4),
            _ => None,
        }
    }
}

fn unfold_if_needed(raw: &str) -> Cow<'_, str> {
    if raw.contains("\n ") || raw.contains("\n\t") {
        Cow::Owned(unfold(raw))
    } else {
        Cow::Borrowed(raw)
    }
}

fn version_property(unfolded: &str) -> Option<&str> {
    unfolded.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("VERSION").then_some(value)
    })
}

/// Convert the properties whose wire forms differ between the supported
/// versions. Same-version cards retain the original bytes and folding.
pub fn convert_version(raw: &str, version: Version) -> Cow<'_, str> {
    let unfolded = unfold_if_needed(raw);
    let source = version_property(&unfolded);
    if source == Some(version.as_str()) {
        return Cow::Borrowed(raw);
    }
    let mut out = String::with_capacity(raw.len());
    let mut name = false;
    let mut n = false;
    for raw_line in unfolded.lines() {
        let Some(line) = ContentLine::parse(raw_line) else {
            out.push_str(raw_line);
            out.push_str("\r\n");
            continue;
        };
        match line.name.as_str() {
            "BEGIN" if source.is_none() => {
                out.push_str(&format!("BEGIN:VCARD\r\nVERSION:{}\r\n", version.as_str()));
                continue;
            }
            "N" => n = true,
            "FN" => name = true,
            "END" if version == Version::V3 => {
                if !name {
                    out.push_str("FN:\r\n");
                }
                if !n {
                    out.push_str("N:;;;;\r\n");
                }
            }
            _ => {}
        }
        out.push_str(&project_property(&line, version));
        out.push_str("\r\n");
    }
    Cow::Owned(out)
}

pub(super) fn project_property(line: &ContentLine<'_>, version: Version) -> String {
    if let Some(projected) = super::binary::project_media(line, version) {
        return projected;
    }
    let original = line.header.split(';').next().unwrap_or_default();
    let mut header = match (line.name.as_str(), version) {
        ("KIND" | "MEMBER", Version::V3) => format!("X-ADDRESSBOOKSERVER-{}", line.name),
        ("X-ADDRESSBOOKSERVER-KIND" | "X-ADDRESSBOOKSERVER-MEMBER", Version::V4) => line
            .name
            .strip_prefix("X-ADDRESSBOOKSERVER-")
            .unwrap_or(original)
            .into(),
        _ => original.to_owned(),
    };
    let value = if line.name == "VERSION" {
        version.as_str()
    } else {
        line.value
    };
    let mut preference = false;
    let linked = super::binary::linked_media(line);
    for (key, param) in line.parameters() {
        if linked && key.eq_ignore_ascii_case("VALUE") {
            continue;
        }
        if key.eq_ignore_ascii_case("TYPE") {
            let mut types = Vec::new();
            for part in outside_quotes(param, ',') {
                let value = unquote_parameter(part);
                if version == Version::V4 && value.eq_ignore_ascii_case("pref") {
                    preference = true;
                } else {
                    types.push(wire_parameter(value));
                }
            }
            if !types.is_empty() {
                header.push_str(&format!(";TYPE={}", types.join(",")));
            }
        } else if version == Version::V3 && key.eq_ignore_ascii_case("PREF") {
            preference = unquote_parameter(param) == "1";
        } else {
            header.push_str(&format!(";{key}={param}"));
        }
    }
    if preference {
        match version {
            Version::V3 => header.push_str(";TYPE=PREF"),
            Version::V4 => header.push_str(";PREF=1"),
        }
    }
    if linked && version == Version::V3 {
        header.push_str(";VALUE=uri");
    }
    let projected = match (line.name.as_str(), version) {
        ("ADR", Version::V3) => {
            let parts = split_escaped(value, ';');
            let mut fields: Vec<_> = parts
                .iter()
                .take(7)
                .map(|part| (*part).to_owned())
                .collect();
            fields.resize(7, String::new());
            if let Some(streets) = parts.get(10).filter(|street| !street.is_empty()) {
                fields[2] = parts
                    .get(11)
                    .filter(|number| !number.is_empty())
                    .map_or_else(
                        || (*streets).to_owned(),
                        |number| format!("{number} {streets}"),
                    );
            }
            format!("{header}:{}", fields.join(";"))
        }
        ("N", Version::V3) => format!(
            "{header}:{}",
            split_escaped(value, ';')
                .into_iter()
                .take(5)
                .collect::<Vec<_>>()
                .join(";")
        ),
        _ => format!("{header}:{value}"),
    };
    if ContentLine::parse(&projected).is_some_and(|candidate| candidate.header == header) {
        projected
    } else {
        format!("{}:{}", line.header, line.value)
    }
}
