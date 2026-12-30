// SPDX-License-Identifier: MIT OR Apache-2.0

use super::properties::{outside_quotes, unquote_parameter, uri_scheme};
use super::{ContentLine, Version};
use base64::Engine as _;
use std::borrow::Cow;
use std::fmt::Write as _;

fn media_property(line: &ContentLine<'_>) -> bool {
    matches!(line.name.as_str(), "PHOTO" | "LOGO" | "SOUND" | "KEY")
}

fn base64_encoding(line: &ContentLine<'_>) -> bool {
    line.parameters().any(|(key, value)| {
        key.eq_ignore_ascii_case("ENCODING")
            && ["b", "base64"]
                .iter()
                .any(|encoding| unquote_parameter(value).eq_ignore_ascii_case(encoding))
    })
}

pub(super) fn inline_media(line: &ContentLine<'_>) -> bool {
    media_property(line)
        && (base64_encoding(line)
            || match uri_scheme(line.value) {
                Some(scheme) => scheme.eq_ignore_ascii_case("data"),
                None => line.name != "KEY",
            })
}

pub(super) fn linked_media(line: &ContentLine<'_>) -> bool {
    media_property(line) && !inline_media(line) && uri_scheme(line.value).is_some()
}

fn sniff_media(payload: &str) -> &'static str {
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
    let prefix = &payload.as_bytes()[..payload.len().min(24)];
    let bytes = STANDARD
        .decode(prefix)
        .or_else(|_| STANDARD_NO_PAD.decode(prefix))
        .unwrap_or_default();
    match bytes.as_slice() {
        [0xff, 0xd8, 0xff, ..] => "image/jpeg",
        b if b.starts_with(b"\x89PNG\r\n\x1a\n") => "image/png",
        b if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") => "image/gif",
        b if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") => "image/webp",
        b if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WAVE") => "audio/wav",
        b if b.starts_with(b"OggS") => "audio/ogg",
        _ => "application/octet-stream",
    }
}

fn legacy_mime(line: &ContentLine<'_>) -> Option<String> {
    line.parameters()
        .filter(|(key, _)| key.eq_ignore_ascii_case("TYPE"))
        .flat_map(|(_, value)| outside_quotes(value, ','))
        .find_map(|value| {
            let kind = unquote_parameter(value).to_ascii_lowercase();
            if kind.is_empty()
                || !kind
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-+._".contains(&b))
                || matches!(kind.as_str(), "home" | "work" | "pref")
            {
                return None;
            }
            Some(match kind.as_str() {
                "pgp" => "application/pgp-keys".to_owned(),
                "x509" => "application/pkix-cert".to_owned(),
                "octet-stream" => "application/octet-stream".to_owned(),
                _ => match line.name.as_str() {
                    "PHOTO" | "LOGO" => {
                        format!("image/{}", if kind == "jpg" { "jpeg" } else { &kind })
                    }
                    "SOUND" => format!("audio/{}", if kind == "wave" { "wav" } else { &kind }),
                    _ => format!("application/{kind}"),
                },
            })
        })
}

pub(super) fn project_media(line: &ContentLine<'_>, version: Version) -> Option<String> {
    if !media_property(line) {
        return None;
    }
    let (mime, payload) = if let Some((_, rest)) = line
        .value
        .split_once(':')
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("data"))
    {
        let (metadata, payload) = rest.split_once(',')?;
        let mut parts = metadata.split(';');
        let mime = parts.next().unwrap_or_default();
        if !parts.any(|part| part.eq_ignore_ascii_case("base64")) {
            return None;
        }
        (
            (!mime.is_empty()).then(|| mime.to_ascii_lowercase()),
            payload,
        )
    } else if base64_encoding(line) {
        (legacy_mime(line), line.value)
    } else {
        return None;
    };

    let mut out = line.header.split(';').next()?.to_owned();
    for (key, value) in line.parameters() {
        if ["VALUE", "ENCODING", "TYPE", "MEDIATYPE"]
            .iter()
            .any(|skip| key.eq_ignore_ascii_case(skip))
        {
            continue;
        }
        let _ = write!(out, ";{key}={value}");
    }
    let payload = if payload.bytes().any(|b| b.is_ascii_whitespace()) {
        Cow::Owned(
            payload
                .chars()
                .filter(|ch| !ch.is_ascii_whitespace())
                .collect::<String>(),
        )
    } else {
        Cow::Borrowed(payload)
    };
    let mime = mime.as_deref().unwrap_or_else(|| sniff_media(&payload));
    match version {
        Version::V3 => {
            let kind = match mime {
                "application/pgp-keys" => "PGP".to_owned(),
                "application/pkix-cert" => "X509".to_owned(),
                _ => mime.split_once('/')?.1.to_ascii_uppercase(),
            };
            let _ = write!(out, ";ENCODING=b;TYPE={kind}:{payload}");
        }
        Version::V4 => {
            let _ = write!(out, ":data:{mime};base64,{payload}");
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_binary_media_and_links() {
        for (legacy, modern, normalised) in [
            (
                "PHOTO;ENCODING=BASE64:/9j/AA==",
                "PHOTO:data:image/jpeg;base64,/9j/AA==",
                "PHOTO;ENCODING=b;TYPE=JPEG:/9j/AA==",
            ),
            (
                "LOGO;ENCODING=b;TYPE=PNG:AAAA",
                "LOGO:data:image/png;base64,AAAA",
                "LOGO;ENCODING=b;TYPE=PNG:AAAA",
            ),
            (
                "SOUND;ENCODING=b:AAAA",
                "SOUND:data:application/octet-stream;base64,AAAA",
                "SOUND;ENCODING=b;TYPE=OCTET-STREAM:AAAA",
            ),
            (
                "KEY;ENCODING=b;TYPE=PGP:AAAA",
                "KEY:data:application/pgp-keys;base64,AAAA",
                "KEY;ENCODING=b;TYPE=PGP:AAAA",
            ),
        ] {
            assert_eq!(
                project_media(&ContentLine::parse(legacy).unwrap(), Version::V4).as_deref(),
                Some(modern)
            );
            assert_eq!(
                project_media(&ContentLine::parse(modern).unwrap(), Version::V3).as_deref(),
                Some(normalised)
            );
        }
        for name in ["PHOTO", "LOGO", "SOUND", "KEY"] {
            let link = format!("{name}:https://example.com/media");
            let legacy = format!("{name};VALUE=uri:https://example.com/media");
            assert_eq!(
                super::super::version::project_property(
                    &ContentLine::parse(&link).unwrap(),
                    Version::V3
                ),
                legacy
            );
            assert_eq!(
                super::super::version::project_property(
                    &ContentLine::parse(&legacy).unwrap(),
                    Version::V4
                ),
                link
            );
        }
    }
}
