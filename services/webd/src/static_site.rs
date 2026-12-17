// SPDX-License-Identifier: MIT OR Apache-2.0
//! Static-site policy shared by startup and the runtime vhost namespace.
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use std::collections::BTreeMap;

pub(crate) fn headers(values: &BTreeMap<String, String>) -> anyhow::Result<HeaderMap> {
    let mut result = HeaderMap::new();
    for (name, value) in values {
        let name = HeaderName::from_bytes(name.as_bytes())?;
        anyhow::ensure!(
            !matches!(
                name.as_str(),
                "content-length"
                    | "transfer-encoding"
                    | "connection"
                    | "keep-alive"
                    | "proxy-connection"
                    | "proxy-authenticate"
                    | "proxy-authorization"
                    | "te"
                    | "trailer"
                    | "upgrade"
                    | "content-encoding"
                    | "content-range"
            ),
            "forbidden vhost header: {name}"
        );
        anyhow::ensure!(
            !result.contains_key(&name),
            "duplicate vhost header: {name}"
        );
        result.insert(name, HeaderValue::from_str(value)?);
    }
    Ok(result)
}

pub(crate) fn validate(
    host: &str,
    aliases: &[String],
    target: Option<&str>,
    values: &BTreeMap<String, String>,
) -> anyhow::Result<()> {
    headers(values)?;
    if let Some(target) = target {
        let uri: Uri = target.parse()?;
        let authority = uri
            .authority()
            .ok_or_else(|| anyhow::anyhow!("redirect requires an HTTPS origin"))?;
        anyhow::ensure!(
            uri.scheme_str() == Some("https")
                && !authority.as_str().contains('@')
                && !target.contains(['?', '#'])
                && !target["https://".len()..].contains('/'),
            "redirect requires an absolute HTTPS origin without path, query or fragment"
        );
        let dest = daemon::http_host::parse_request_host(authority.as_str())
            .ok_or_else(|| anyhow::anyhow!("invalid redirect hostname"))?;
        anyhow::ensure!(
            !std::iter::once(host)
                .chain(aliases.iter().map(String::as_str))
                .filter_map(daemon::http_host::parse_request_host)
                .any(|h| h == dest),
            "redirect points to its own vhost"
        );
    }
    Ok(())
}

pub(crate) fn apply(response: &mut HeaderMap, defaults: &HeaderMap) {
    for (name, value) in defaults {
        if name == axum::http::header::VARY {
            for token in value
                .to_str()
                .unwrap_or("")
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                ensure_vary(response, token);
            }
        } else if !response.contains_key(name) {
            response.insert(name, value.clone());
        }
    }
}

/// MixViu's own text formats, unknown to the generic MIME guess, which
/// labels them `application/octet-stream` so browsers download them.
/// Serve them as UTF-8 plain text instead, so a published script reads in
/// the browser. Only an octet-stream answer is changed (a precompressed
/// sibling keeps its `content-encoding`; the type is the original file's).
pub(crate) fn text_types(path: &str, response: &mut HeaderMap) {
    let generic = response
        .get(axum::http::header::CONTENT_TYPE)
        .is_some_and(|v| {
            v.as_bytes()
                .eq_ignore_ascii_case(b"application/octet-stream")
        });
    if !generic {
        return;
    }
    // ServeDir resolves the decoded UTF-8 path. Skip malformed escapes.
    let decoded;
    let path = if path.contains('%') {
        let Ok(bytes) = files::chooser::percent_decode(path) else {
            return;
        };
        decoded = bytes;
        let Ok(path) = std::str::from_utf8(&decoded) else {
            return;
        };
        path
    } else {
        path
    };
    let file = path.rsplit('/').next().unwrap_or("");
    let ext = file.rsplit_once('.').map(|(_, e)| e);
    if ext.is_some_and(|e| e.eq_ignore_ascii_case("mix") || e.eq_ignore_ascii_case("mx")) {
        response.insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        );
    }
}

pub(crate) fn ensure_vary(headers: &mut HeaderMap, token: &str) {
    let present = headers
        .get_all(axum::http::header::VARY)
        .iter()
        .any(|value| {
            value.to_str().is_ok_and(|value| {
                value
                    .split(',')
                    .any(|item| item.trim().eq_ignore_ascii_case(token))
            })
        });
    if !present && let Ok(value) = HeaderValue::from_str(token) {
        headers.append(axum::http::header::VARY, value);
    }
}

pub(crate) fn redirect(target: &str, uri: &Uri, defaults: &HeaderMap) -> Response {
    let location = format!(
        "{target}{}",
        uri.path_and_query()
            .map(|p| p.as_str())
            .filter(|p| p.starts_with('/'))
            .unwrap_or("/")
    );
    let mut response = (
        StatusCode::PERMANENT_REDIRECT,
        [(axum::http::header::LOCATION, location)],
    )
        .into_response();
    apply(response.headers_mut(), defaults);
    response
}

#[cfg(test)]
mod header_tests {
    use super::*;

    #[test]
    fn case_folded_duplicates_are_refused() {
        let values = BTreeMap::from([
            ("X-Example".into(), "first".into()),
            ("x-example".into(), "second".into()),
        ]);
        assert!(
            headers(&values)
                .unwrap_err()
                .to_string()
                .contains("duplicate")
        );
        let values = BTreeMap::from([("X-Example".into(), "first".into())]);
        assert_eq!(headers(&values).unwrap()["x-example"], "first");
    }
}
