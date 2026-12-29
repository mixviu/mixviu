// SPDX-License-Identifier: MIT OR Apache-2.0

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
}

/// Convert the properties whose wire forms differ between the supported
/// versions. Same-version cards retain the original bytes and folding.
pub fn convert_version(raw: &str, version: Version) -> Cow<'_, str> {
    if raw
        .lines()
        .any(|line| line.strip_prefix("VERSION:") == Some(version.as_str()))
    {
        return Cow::Borrowed(raw);
    }
    let mut out = String::with_capacity(raw.len());
    let mut name = false;
    let mut n = false;
    for raw_line in unfold(raw).lines() {
        let Some(line) = ContentLine::parse(raw_line) else {
            continue;
        };
        let mut header = line.header.split(';').next().unwrap_or_default().to_owned();
        let mut value = line.value;
        match line.name.as_str() {
            "VERSION" => value = version.as_str(),
            "BEGIN"
                if !raw.lines().any(|line| {
                    line.get(..8)
                        .is_some_and(|p| p.eq_ignore_ascii_case("VERSION:"))
                }) =>
            {
                out.push_str(&format!("BEGIN:VCARD\r\nVERSION:{}\r\n", version.as_str()));
                continue;
            }
            "KIND" | "MEMBER" if version == Version::V3 => {
                header = format!("X-ADDRESSBOOKSERVER-{}", line.name)
            }
            "X-ADDRESSBOOKSERVER-KIND" | "X-ADDRESSBOOKSERVER-MEMBER" if version == Version::V4 => {
                header = line.name["X-ADDRESSBOOKSERVER-".len()..].into();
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
        let mut preference = false;
        for (key, param) in line.parameters() {
            if key.eq_ignore_ascii_case("TYPE") {
                let mut types = Vec::new();
                for part in param.split(',') {
                    let part = part.trim_matches('"');
                    if version == Version::V4 && part.eq_ignore_ascii_case("pref") {
                        preference = true;
                    } else {
                        types.push(part);
                    }
                }
                if !types.is_empty() {
                    header.push_str(&format!(";TYPE={}", types.join(",")));
                }
            } else if version == Version::V3 && key.eq_ignore_ascii_case("PREF") {
                preference = param.trim_matches('"') == "1";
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
        let fields;
        if version == Version::V3 && matches!(line.name.as_str(), "N" | "ADR") {
            let count = if line.name == "N" { 5 } else { 7 };
            fields = split_escaped(value, ';')
                .into_iter()
                .take(count)
                .collect::<Vec<_>>()
                .join(";");
            value = &fields;
        }
        out.push_str(&header);
        out.push(':');
        out.push_str(value);
        out.push_str("\r\n");
    }
    Cow::Owned(out)
}
