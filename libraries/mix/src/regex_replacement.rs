// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Checks the replacement text of `re_replace` and `re_replace_must`.
//!
//! The regex crate turns a reference to a group the pattern does not have
//! into empty text. `$1x` names a group `1x`, and `$name` in text that was
//! never meant as a reference names a group `name`, so both deleted what
//! they matched and reported success. Here such a replacement is refused,
//! whether or not the pattern matches: it is wrong for every subject.
//!
//! The crate does not expose its reading of a replacement, so `references`
//! repeats it. A test compares the two on every short string of the
//! characters that matter.

use crate::error::{MixError, MixResult};

/// A group reference: the text as written, the group it names, and everything
/// from its dollar sign on.
#[derive(Debug, PartialEq)]
struct Reference<'a> {
    written: &'a str,
    group: &'a str,
    rest: &'a str,
}

/// The references in `replacement`, as the regex crate reads them: `$$` is a
/// dollar sign, `${...}` runs to the first closing brace, `$` takes every
/// ASCII letter, digit and underscore after it, and any other `$` is itself.
fn references(replacement: &str) -> Vec<Reference<'_>> {
    let mut found = Vec::new();
    let mut rest = replacement;
    while let Some(at) = rest.find('$') {
        rest = &rest[at..];
        let after = &rest[1..];
        let end = if after.starts_with('$') {
            2
        } else if let Some(braced) = after.strip_prefix('{') {
            match braced.find('}') {
                Some(close) => {
                    let end = 2 + close + 1;
                    found.push(Reference {
                        written: &rest[..end],
                        group: &braced[..close],
                        rest,
                    });
                    end
                }
                None => 1,
            }
        } else {
            let len = after
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                .count();
            if len > 0 {
                found.push(Reference {
                    written: &rest[..1 + len],
                    group: &after[..len],
                    rest,
                });
            }
            1 + len
        };
        rest = &rest[end..];
    }
    found
}

fn has_group(re: &regex::Regex, group: &str) -> bool {
    match group.parse::<usize>() {
        Ok(number) => number < re.captures_len(),
        Err(_) => re.capture_names().flatten().any(|name| name == group),
    }
}

/// Without braces a name ends at the first character that is not an ASCII
/// letter, digit or underscore, so `$café` and `$a.b` never reach groups of
/// those names: the longest group name that is written in full after the `$`.
fn whole_name<'r>(re: &'r regex::Regex, reference: &Reference<'_>) -> Option<&'r str> {
    let text = reference.rest.strip_prefix('$')?;
    re.capture_names()
        .flatten()
        .filter(|name| text.starts_with(*name))
        .max_by_key(|name| name.len())
        .filter(|name| name.len() > reference.group.len())
}

/// `$1x` was probably `${1}x`: the longest start of `group` that is a group.
fn braced_fix(re: &regex::Regex, reference: &Reference<'_>) -> Option<String> {
    if reference.written.starts_with("${") {
        return None;
    }
    (1..reference.group.len())
        .rev()
        .map(|at| reference.group.split_at(at))
        .find(|(name, _)| has_group(re, name))
        .map(|(name, text)| format!("${{{name}}}{text}"))
}

/// Refuse a replacement that names a group `re` does not have.
pub(crate) fn check(name: &str, re: &regex::Regex, replacement: &str) -> MixResult<()> {
    let Some(unknown) = references(replacement)
        .into_iter()
        .find(|reference| !has_group(re, reference.group))
    else {
        return Ok(());
    };
    let groups: Vec<String> = re
        .capture_names()
        .enumerate()
        .skip(1)
        .map(|(number, group)| match group {
            Some(group) => format!("{number} ({group})"),
            None => number.to_string(),
        })
        .collect();
    let groups = if groups.is_empty() {
        "it has no groups".to_string()
    } else {
        format!("it has {}", groups.join(", "))
    };
    let braced = match whole_name(re, &unknown) {
        Some(group) => {
            format!("; for group '{group}', write '${{{group}}}' in place of '${group}'")
        }
        None => braced_fix(re, &unknown)
            .map(|fix| format!("; for a group with text after it, write '{fix}'"))
            .unwrap_or_default(),
    };
    Err(MixError::structured(
        "GROUP_UNKNOWN",
        format!(
            "{name}(): '{}' in the replacement names group '{}', which the pattern does not have \
             ({groups}){braced}; for a plain dollar sign, write '{}'; for text that may hold \
             any dollar sign, pass replace($text, '$', '$$') (see: mix man regex)",
            unknown.written,
            unknown.group,
            unknown.written.replace('$', "$$"),
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(pattern: &str, replacement: &str) -> String {
        let re = regex::Regex::new(pattern).unwrap();
        match check("re_replace", &re, replacement).unwrap_err() {
            MixError::Structured(info) => format!("{}: {}", info.code, info.message),
            other => panic!("{other}"),
        }
    }

    /// Our reading, filled in with the values of `caps`.
    fn expand(replacement: &str, caps: &regex::Captures<'_>) -> String {
        let mut out = String::new();
        let mut rest = replacement;
        for reference in references(replacement) {
            // The next place the reference is written may be inside a `$$x`,
            // so step over each escape on the way.
            let mut at = 0;
            loop {
                let dollar = at + rest[at..].find('$').unwrap();
                if rest[dollar..].starts_with("$$") {
                    at = dollar + 2;
                } else if rest[dollar..].starts_with(reference.written) {
                    at = dollar;
                    break;
                } else {
                    at = dollar + 1;
                }
            }
            out.push_str(&rest[..at].replace("$$", "$"));
            let value = match reference.group.parse::<usize>() {
                Ok(number) => caps.get(number),
                Err(_) => caps.name(reference.group),
            };
            out.push_str(value.map_or("", |m| m.as_str()));
            rest = &rest[at + reference.written.len()..];
        }
        out.push_str(&rest.replace("$$", "$"));
        out
    }

    #[test]
    fn references_are_read_as_the_regex_crate_reads_them() {
        let re = regex::Regex::new("(a)(?<n>b)(z)?").unwrap();
        let caps = re.captures("ab").unwrap();
        let letters = ['$', '{', '}', '1', 'n', '-', '_', 'é'];
        let mut texts = vec![String::new()];
        let mut from = 0;
        for _ in 0..6 {
            let until = texts.len();
            for i in from..until {
                for letter in letters {
                    texts.push(format!("{}{letter}", texts[i]));
                }
            }
            from = until;
        }
        assert_eq!(texts.len(), 299_593);
        for text in &texts {
            let mut crate_reads = String::new();
            caps.expand(text, &mut crate_reads);
            assert_eq!(expand(text, &caps), crate_reads, "{text:?}");
        }
    }

    #[test]
    fn a_replacement_that_names_only_groups_the_pattern_has_is_fine() {
        let re = regex::Regex::new("(?<year>[0-9]+)(z)?").unwrap();
        for text in [
            "", "plain", "$0", "$1", "${1}x", "$year", "${year}s", "$2", "$$x", "$", "a $ b", "$-",
            "${1", "é$1é",
        ] {
            check("re_replace", &re, text).unwrap_or_else(|e| panic!("{text:?}: {e}"));
        }
    }

    #[test]
    fn a_refusal_names_the_reference_the_groups_and_the_fixes() {
        assert_eq!(
            message("(a)(?<tail>b)", "$1x"),
            "GROUP_UNKNOWN: re_replace(): '$1x' in the replacement names group '1x', which the \
             pattern does not have (it has 1, 2 (tail)); for a group with text after it, write \
             '${1}x'; for a plain dollar sign, write '$$1x'; for text that may hold any dollar \
             sign, pass replace($text, '$', '$$') (see: mix man regex)"
        );
        let plain = message("a", "$x = 1");
        assert!(plain.contains("'$x' in the replacement"), "{plain}");
        assert!(plain.contains("(it has no groups)"), "{plain}");
        assert!(!plain.contains("text after it"), "{plain}");
        assert!(plain.contains("write '$$x'"), "{plain}");
        // Braces already say where the name ends.
        let braced = message("(a)", "${1x}");
        assert!(!braced.contains("text after it"), "{braced}");
        // Every dollar sign in the reference is doubled.
        let nested = message("a", "${$x}");
        assert!(nested.contains("write '$${$$x}'"), "{nested}");
        assert!(message("(a)", "$tail").contains("(it has 1)"));
        assert!(message("(a)", "$2").contains("names group '2'"));
        assert!(message("(?<tail>a)", "$tail_x").contains("write '${tail}_x'"));
        // A name that only braces can reach.
        let accent = message("(?<café>a)", "$café");
        assert!(
            accent.contains("for group 'café', write '${café}' in place of '$café'"),
            "{accent}"
        );
        let dotted = message("(?<a.b>a)", "$a.b");
        assert!(
            dotted.contains("for group 'a.b', write '${a.b}' in place of '$a.b'"),
            "{dotted}"
        );
    }
}
