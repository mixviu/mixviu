// SPDX-License-Identifier: MIT OR Apache-2.0
//! App identity and compatibility keys at lookup boundaries.

const APPS: &[&str] = &[
    "backdrop",
    "bustap",
    "calc",
    "cap",
    "ced",
    "chat",
    "deck",
    "dopus",
    "email",
    "gallery",
    "media",
    "monitor",
    "prefs",
    "scene-editor",
    "screenshot",
    "term",
    "viewer",
    "workshop",
];
const BRAND_TAILS: &[&str] = &["", "-symbolic", ".svg", ".png", "-symbolic.svg"];

fn app_tail<'a>(rest: &'a str, app: &str) -> Option<&'a str> {
    rest.strip_prefix(app)
        .filter(|tail| tail.is_empty() || tail.starts_with('.') || tail.starts_with("-symbolic"))
}

pub fn canonical(id: &str) -> String {
    if let Some(tail) = id.strip_prefix("dev.mixos")
        && BRAND_TAILS.contains(&tail)
    {
        return format!("dev.mix{tail}");
    }
    // Gallery Reference owns mixviu.gallery.<mode>.
    if let Some(tail) = id.strip_prefix("mixviu.gallery.")
        && !matches!(tail, "desktop" | "svg" | "png")
    {
        return id.into();
    }
    for prefix in ["dev.mix.", "dev.mixos."] {
        if let Some(rest) = id.strip_prefix(prefix) {
            return format!("mix.{rest}");
        }
    }
    if let Some(rest) = id.strip_prefix("mixviu.") {
        for app in APPS {
            if let Some(tail) = rest
                .strip_prefix(app)
                .and_then(|tail| tail.strip_prefix("-mix"))
                .filter(|tail| {
                    tail.is_empty() || tail.starts_with('.') || tail.starts_with("-symbolic")
                })
                .or_else(|| app_tail(rest, app))
            {
                return format!("mix.{app}{tail}");
            }
        }
    }
    id.into()
}

/// Canonical wins if multiple generations exist.
pub fn candidates(id: &str) -> Vec<String> {
    let key = canonical(id);
    let mut out = vec![key.clone()];
    if let Some(tail) = key.strip_prefix("dev.mix")
        && BRAND_TAILS.contains(&tail)
    {
        out.push(format!("dev.mixos{tail}"));
    }
    if let Some(rest) = key.strip_prefix("mix.") {
        out.push(format!("dev.mix.{rest}"));
        out.push(format!("dev.mixos.{rest}"));
        let mixed = format!("mixviu.{rest}");
        if canonical(&mixed) == key {
            out.push(mixed);
        }
        for app in APPS {
            if let Some(tail) = app_tail(rest, app) {
                out.push(format!("mixviu.{app}-mix{tail}"));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_generations_resolve_in_canonical_order() {
        for app in APPS {
            for tail in [
                "",
                "-symbolic",
                ".svg",
                ".png",
                ".desktop",
                "-symbolic.svg",
                "-symbolic.png",
            ] {
                let expected = [
                    format!("mix.{app}{tail}"),
                    format!("dev.mix.{app}{tail}"),
                    format!("dev.mixos.{app}{tail}"),
                    format!("mixviu.{app}{tail}"),
                    format!("mixviu.{app}-mix{tail}"),
                ];
                for id in &expected {
                    assert_eq!(canonical(id), expected[0]);
                    assert_eq!(candidates(id), expected);
                }
            }
        }
        let cases: Vec<serde_json::Value> = strict::from_str(include_str!(
            "../../../engines/viud/tests/fixtures/apps/legacy-ids.conf.mix"
        ))
        .unwrap();
        for case in cases {
            let old = case["old"].as_str().unwrap();
            let current = case["current"].as_str().unwrap();
            assert_eq!(canonical(old), current);
            assert!(candidates(current).contains(&old.to_owned()));
        }
    }

    #[test]
    fn brand_and_reference_gallery_keep_their_namespaces() {
        for tail in BRAND_TAILS {
            let old = format!("dev.mixos{tail}");
            let current = format!("dev.mix{tail}");
            assert_eq!(canonical(&old), current);
            assert_eq!(candidates(&old), [current, old]);
        }
        for id in [
            "org.example.app",
            "mixviu.terminal",
            "mixviu.term-mixer",
            "mixviu.gallery.native",
            "mixviu.gallery.light",
            "/icons/dev.mixos.ced.svg",
        ] {
            assert_eq!(canonical(id), id);
            assert_eq!(candidates(id), [id]);
        }
    }
}
