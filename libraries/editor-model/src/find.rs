// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Find and replace over a text: where the next match is, and which edits a
//! replacement makes. Pure planning: the caller selects, applies and reports,
//! so ced (through the edit service) and the terminal editor (in process) find
//! the same matches.

use std::ops::Range;

use edit::limits::{MAX_OPS_PER_TXN, MAX_REQUEST_TEXT_BYTES, REGEX_SIZE_LIMIT};

/// Most match ranges reported for drawing; the count is exact beyond it.
pub const MAX_SHOWN: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Next,
    Prev,
    /// Replace the selection when it is a match; otherwise find the next one.
    Replace,
    ReplaceAll,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query<'a> {
    pub pattern: &'a str,
    pub regex: bool,
    /// `true` = case-sensitive.
    pub case: bool,
    pub kind: Kind,
    /// `None` refuses a replacement that has something to replace.
    pub replacement: Option<&'a str>,
    /// Expand `$1` and `${name}` in the replacement.
    pub expand: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// Every match in the text.
    pub count: usize,
    /// The first [`MAX_SHOWN`] of them.
    pub shown: Vec<Range<usize>>,
    /// The match to go to, wrapping around the end of the text.
    pub next: Option<Range<usize>>,
    /// Edits in the text's own coordinates, one undo step.
    pub items: Vec<(Range<usize>, String)>,
}

pub fn compile(pattern: &str, regex: bool, case: bool) -> Result<regex::Regex, String> {
    if pattern.is_empty() {
        return Err("pattern must not be empty".into());
    }
    let pattern = if regex {
        pattern.to_owned()
    } else {
        regex::escape(pattern)
    };
    regex::RegexBuilder::new(&pattern)
        .multi_line(true)
        .case_insensitive(!case)
        .size_limit(REGEX_SIZE_LIMIT)
        .build()
        .map_err(|e| format!("bad_regex: {e}"))
}

/// Plan `q` over `text` with `sel` selected (empty: a caret).
pub fn plan(text: &str, sel: &Range<usize>, q: &Query) -> Result<Plan, String> {
    let regex = compile(q.pattern, q.regex, q.case)?;
    let replacing = matches!(q.kind, Kind::Replace | Kind::ReplaceAll);
    let mut out = Plan::default();
    let (mut first, mut last, mut next) = (None, None, None);
    let mut replaced = Vec::new();
    for m in regex.find_iter(text) {
        let r = m.range();
        out.count += 1;
        first.get_or_insert_with(|| r.clone());
        last = Some(r.clone());
        if out.shown.len() < MAX_SHOWN {
            out.shown.push(r.clone());
        }
        if replacing && (q.kind == Kind::ReplaceAll || (r == *sel && !sel.is_empty())) {
            replaced.push(r.clone());
            if replaced.len() > MAX_OPS_PER_TXN {
                return Err("Too large for one undoable transaction (over 10000 matches)".into());
            }
        }
        if q.kind == Kind::Prev {
            if r.end <= sel.start && r != *sel {
                next = Some(r);
            }
        } else if next.is_none() && r.start >= sel.end && r != *sel {
            next = Some(r);
        }
    }
    out.next = next.or(if q.kind == Kind::Prev { last } else { first });
    let mut bytes = 0;
    for r in replaced {
        let replacement = q.replacement.ok_or("replacement is required")?;
        let new = if q.expand {
            let captures = regex
                .captures_at(text, r.start)
                .ok_or("capture disappeared")?;
            let mut s = String::new();
            captures.expand(replacement, &mut s);
            s
        } else {
            replacement.to_owned()
        };
        bytes += new.len();
        if bytes > MAX_REQUEST_TEXT_BYTES {
            return Err(
                "Too large for one undoable transaction (over 1 MiB replacement text)".into(),
            );
        }
        out.items.push((r, new));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(pattern: &str, kind: Kind) -> Query<'_> {
        Query {
            pattern,
            regex: false,
            case: false,
            kind,
            replacement: Some("x"),
            expand: false,
        }
    }

    #[test]
    fn next_and_previous_wrap_and_skip_the_selection() {
        let text = "ab AB ab";
        let at = |sel: Range<usize>, kind| plan(text, &sel, &q("ab", kind)).unwrap().next;
        assert_eq!(at(0..0, Kind::Next), Some(0..2));
        assert_eq!(at(0..2, Kind::Next), Some(3..5));
        assert_eq!(at(6..8, Kind::Next), Some(0..2));
        assert_eq!(at(6..8, Kind::Prev), Some(3..5));
        assert_eq!(at(0..2, Kind::Prev), Some(6..8));
        let none = plan(text, &(0..0), &q("zz", Kind::Next)).unwrap();
        assert_eq!((none.count, none.next), (0, None));
    }

    #[test]
    fn replace_takes_only_a_selected_match_and_all_takes_every_one() {
        let text = "a.c abc a.c";
        let one = plan(text, &(8..11), &q("a.c", Kind::Replace)).unwrap();
        assert_eq!(one.items, [(8..11, "x".to_string())]);
        assert!(
            plan(text, &(4..7), &q("a.c", Kind::Replace))
                .unwrap()
                .items
                .is_empty()
        );
        assert_eq!(
            plan(text, &(0..0), &q("a.c", Kind::ReplaceAll))
                .unwrap()
                .items
                .len(),
            2
        );
        let missing = Query {
            replacement: None,
            ..q("a.c", Kind::ReplaceAll)
        };
        assert!(plan(text, &(0..0), &missing).is_err());
    }

    #[test]
    fn groups_expand_and_limits_refuse() {
        let swap = Query {
            pattern: r"(\w+)=(\w+)",
            regex: true,
            case: true,
            kind: Kind::ReplaceAll,
            replacement: Some("$2=$1"),
            expand: true,
        };
        assert_eq!(
            plan("k=v", &(0..0), &swap).unwrap().items,
            [(0..3, "v=k".to_string())]
        );
        let many = "a".repeat(MAX_OPS_PER_TXN + 1);
        assert!(plan(&many, &(0..0), &q("a", Kind::ReplaceAll)).is_err());
        assert!(plan("a", &(0..0), &q("", Kind::Next)).is_err());
        let bad = Query {
            regex: true,
            ..q("(", Kind::Next)
        };
        assert!(
            plan("a", &(0..0), &bad)
                .unwrap_err()
                .starts_with("bad_regex")
        );
    }
}
