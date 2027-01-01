// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Every icon name written in the desktop's Mix and JSON files is in the catalogue.
//!
//! A name that the catalogue lacks is drawn as a missing picture or left out, and
//! nothing reports it: the launcher's running mark was broken that way for weeks.
//! Not seen here: a name put together at run time, and one on the line after its key.

use icons::Icon;
use std::path::Path;

/// The icon name at the start of `source`, inside a string closed by `quote`: all of
/// the text, odd characters too, so that `check_extra` is not read as `check`.
/// None for an empty text, a path, a program's own icon (`hicolor:photo`), a value
/// bound with `= `, or a piece that is joined to another with `..`.
fn name(source: &str, quote: char) -> Option<&str> {
    // A backslash ends a string that is written inside another.
    let (text, rest) = source.split_at(source.find([quote, '\\'])?);
    let joined = rest
        .trim_start_matches(['\\', '"', '\''])
        .trim_start()
        .starts_with("..");
    let other = text.is_empty() || text.starts_with('=') || text.contains([':', '/']);
    (!other && !joined).then_some(text)
}

/// The names in both written forms: `"icon:bell"`, and `icon: "bell"`, which may
/// have its key in quotes or be an assignment.
fn names(line: &str) -> Vec<&str> {
    let is_quote = |c: &char| matches!(c, '"' | '\'');
    let mut found = Vec::new();
    for (at, word) in line.match_indices("icon") {
        let before = line[..at].chars().next_back();
        let after = &line[at + word.len()..];
        if before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        if let Some(quote) = before.filter(is_quote)
            && let Some(rest) = after.strip_prefix(':')
        {
            found.extend(name(rest, quote));
            continue;
        }
        let value = after
            .trim_start_matches(['\\', '"', '\''])
            .trim_start()
            .strip_prefix([':', '='])
            .map(|value| value.trim_start().trim_start_matches('\\'));
        if let Some(value) = value
            && let Some(quote) = value.chars().next().filter(is_quote)
        {
            found.extend(name(&value[1..], quote));
        }
    }
    found
}

fn unknown(directory: &Path, seen: &mut usize, missing: &mut Vec<String>) {
    let entries = std::fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", directory.display()));
    for entry in entries {
        let entry = entry.unwrap();
        let path = entry.path();
        let kind = entry.file_type().unwrap();
        let file = entry.file_name().to_string_lossy().into_owned();
        if kind.is_dir() {
            if file != "tests" {
                unknown(&path, seen, missing);
            }
        } else if kind.is_file()
            && path.extension().is_some_and(|e| e == "mix" || e == "json")
            // Tests name icons that are meant to be missing.
            && !file.ends_with("-test.mix")
            && !file.ends_with("_test.mix")
        {
            let source = std::fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
            for (number, line) in source.lines().enumerate() {
                for name in names(line) {
                    *seen += 1;
                    if Icon::from_name(name).is_none() {
                        missing.push(format!("{}:{}: {name}", path.display(), number + 1));
                    }
                }
            }
        }
    }
}

#[test]
fn every_written_icon_name_is_in_the_catalogue() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let (mut seen, mut missing) = (0, Vec::new());
    for directory in ["apps", "share", "libraries/viu/mix"] {
        unknown(&root.join(directory), &mut seen, &mut missing);
    }
    assert!(seen > 80, "only {seen} names found: the forms have changed");
    assert!(
        missing.is_empty(),
        "libraries/icons/src/lib.rs lacks these icons:\n{}",
        missing.join("\n")
    );
}

#[test]
fn both_written_forms_are_read_and_computed_names_are_not() {
    for (line, expected) in [
        (r#"i: {"src":"icon:bell","widget":"image"}"#, vec!["bell"]),
        (
            r#"src:"= if $a then 'icon:x' else 'icon:y' end""#,
            vec!["x", "y"],
        ),
        (
            r#"{icon: "trash"} {"icon":"copy"} $p.icon = 'eye'"#,
            vec!["trash", "copy", "eye"],
        ),
        (r#""icon:" .. $name"#, vec![]),
        (r#"$p.icon="panel-"..$side "icon:panel-" .. $side"#, vec![]),
        (
            r#"icon:"" icon:"/a/b.svg" icon:"hicolor:photo" big_icon:"z""#,
            vec![],
        ),
        (r#"$p.icon == "bell" icon: $name icons: "z""#, vec![]),
        // A wrong name is read whole.
        (
            r#""icon:eye_x" "icon:eye!" {icon: "Eye"} "icon:eye-""#,
            vec!["eye_x", "eye!", "Eye", "eye-"],
        ),
        (r#""icon:panel" .. $side "icon:hicolor:photo""#, vec![]),
        // Strings written inside another, and a bound value.
        (r#""= \"icon:check\" .. $x \"icon:eye\" end""#, vec!["eye"]),
        (
            r#""= {icon: \"gone\"} {\"icon\": \"lost\"} $p.icon = \"off\"""#,
            vec!["gone", "lost", "off"],
        ),
        (
            r#"icon: "= $which" icon: "= if $a then 'icon:x' end""#,
            vec!["x"],
        ),
    ] {
        assert_eq!(names(line), expected, "{line}");
    }
}
