// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! `mix apropos TERM` — one substring search across builtins, keywords, and
//! manual section headings. The "lpad lesson made structural": finding a
//! capability no longer needs the exact name up front. Also pins the
//! `mix what TERM` fall-through (a non-exact name searches instead of the old
//! bare "unknown").

use std::process::Command;

fn mix() -> Command {
    Command::new(env!("CARGO_BIN_EXE_mix"))
}

fn stdout(args: &[&str]) -> String {
    let out = mix().args(args).output().expect("spawn mix");
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[test]
fn apropos_pad_finds_the_pad_family_by_description() {
    // None of these has "pad" as an exact queryable-without-knowing name; the
    // point is that a description/name substring surfaces all of them.
    let out = stdout(&["apropos", "pad"]);
    assert!(out.contains("BUILTINS"), "{out}");
    for name in ["lpad", "rpad", "lpad_w", "rpad_w"] {
        assert!(out.contains(name), "apropos pad missing {name}:\n{out}");
    }
    assert!(out.contains("match(es)"), "{out}");
}

#[test]
fn apropos_reports_no_match_cleanly() {
    let out = stdout(&["apropos", "zzz_definitely_no_such_thing"]);
    assert!(
        out.contains("no builtins, keywords, or manual sections match"),
        "{out}"
    );
}

#[test]
fn what_falls_through_to_apropos_for_a_non_exact_name() {
    // Exact name → the old one-liner behaviour is unchanged.
    let exact = stdout(&["what", "round"]);
    assert!(exact.starts_with("round:"), "{exact}");
    // Non-exact → searches instead of printing "unknown".
    let fuzzy = stdout(&["what", "pad"]);
    assert!(fuzzy.contains("searching"), "{fuzzy}");
    assert!(fuzzy.contains("lpad"), "{fuzzy}");
}

#[test]
fn what_delete_and_delete_a_file_surface_remove() {
    let phrase = stdout(&["what", "delete a file"]);
    assert!(
        phrase.contains("BUILTINS") && phrase.contains("  remove  (io)"),
        "mix what \"delete a file\" must list remove:\n{phrase}"
    );
    // Must require ALL non-stopword terms (AND, not OR): entries with only
    // "delete" (remove_dir, grep_lines) or only "file" (read_file) must not match.
    for excluded in [
        "  remove_dir  (io)",
        "  read_file  (io)",
        "  grep_lines  (string)",
    ] {
        assert!(
            !phrase.contains(excluded),
            "mix what \"delete a file\" must not match {excluded}:\n{phrase}"
        );
    }

    // Plain requests whose words must stand in one description.
    for (request, name) in [
        ("home directory", "  env  (system)"),
        ("expand a path", "  realpath  (io)"),
    ] {
        let found = stdout(&["what", request]);
        assert!(
            found.contains(name),
            "mix what \"{request}\" must list{name}:\n{found}"
        );
    }

    let exact = stdout(&["what", "delete"]);
    assert!(
        exact.starts_with("delete:"),
        "mix what delete must still find delete:\n{exact}"
    );
    assert!(
        exact.contains("remove(path)")
            && exact.contains("remove_dir(path)")
            && exact.contains("recursively")
            && exact.contains("contents"),
        "mix what delete must point to remove(path) and warn remove_dir is recursive:\n{exact}"
    );
    assert!(
        exact.contains("See also:")
            && exact.contains("  remove  (io)")
            && exact.contains("  remove_dir  (io)"),
        "mix what delete must list remove and remove_dir under See also:\n{exact}"
    );

    let apropos = stdout(&["apropos", "delete"]);
    assert!(
        apropos.contains("  delete  (map)") && apropos.contains("  remove  (io)"),
        "mix apropos delete must list delete and remove:\n{apropos}"
    );
}

#[test]
fn apropos_prefers_whole_phrase_and_refuses_whitespace_only() {
    // Whole phrase matches first, so "in place" keeps its exact 3 hits and does
    // not broaden to "place" (which would pull in `replace`, etc.).
    let in_place = stdout(&["apropos", "in place"]);
    assert!(
        in_place.contains("  buffer_push  (buffer)")
            && in_place.contains("  buffer_set  (buffer)")
            && in_place.contains("mix man collections  § Mutating builtins (in place)")
            && in_place.contains("3 match(es)"),
        "mix apropos \"in place\" must keep its exact 3 phrase hits:\n{in_place}"
    );
    assert!(
        !in_place.contains("  replace  (string)"),
        "mix apropos \"in place\" must not broaden to \"place\":\n{in_place}"
    );

    // A whitespace-only search is refused as empty and matches nothing.
    let blank = mix().args(["apropos", "   "]).output().expect("spawn mix");
    let blank_out = String::from_utf8_lossy(&blank.stdout);
    let blank_err = String::from_utf8_lossy(&blank.stderr);
    assert!(
        blank_out.is_empty() && blank_err.contains("empty search term"),
        "whitespace-only apropos must be refused: stdout={blank_out:?} stderr={blank_err:?}"
    );
}

#[test]
fn what_with_extra_args_keeps_exact_name_unless_phrase_matches() {
    // Exact first token + non-matching trailing args keeps the exact entry.
    let ls_l = stdout(&["what", "ls", "-l"]);
    assert_eq!(ls_l.trim(), "ls: List directory entries");

    // Exact first token whose whole joined phrase matches searches the phrase.
    let in_place = stdout(&["what", "in", "place"]);
    assert!(
        in_place.contains("  buffer_push  (buffer)")
            && in_place.contains("  buffer_set  (buffer)")
            && in_place.contains("3 match(es)"),
        "mix what in place should run the matching whole phrase:\n{in_place}"
    );

    // Non-exact first token searches the joined phrase.
    let multi = stdout(&["what", "file", "delete"]);
    assert!(
        multi.contains("BUILTINS") && multi.contains("  remove  (io)"),
        "mix what file delete should search the joined phrase:\n{multi}"
    );
}

#[test]
fn what_knows_the_names_of_other_languages() {
    for (other, line) in [
        ("list_dir", "  ls  (io)"),
        ("readdir", "  ls  (io)"),
        ("readdir()", "  ls  (io)"),
        ("os.listdir", "  ls  (io)"),
        ("os.rename", "  rename  (io)"),
        ("os.path.join", "  path_join  (io)"),
        ("trim_end", "  rtrim  (string)"),
        ("JSON.parse", "  json_parse  (json)"),
        ("startsWith", "  starts_with  (string)"),
    ] {
        let out = stdout(&["what", other]);
        assert!(
            out.starts_with(&format!("'{other}' is not a name in Mix: did you mean"))
                && out.contains(line)
                && !out.contains("no builtins"),
            "mix what {other}:\n{out}"
        );
    }
    // An answer doesn't hide what the search finds.
    let find = stdout(&["what", "find"]);
    assert!(
        find.starts_with("'find' is not a name in Mix: ") && find.contains("match(es)"),
        "{find}"
    );
    // `apropos` gives the answer when its own search has none.
    let apropos = stdout(&["apropos", "trim_end"]);
    assert!(apropos.contains("  rtrim  (string)"), "{apropos}");
}

#[test]
fn what_leaves_out_a_word_that_only_ends_like_the_request() {
    let what = stdout(&["what", "pty"]);
    assert!(
        !what.contains("  before  (string)") && what.contains("more have it inside a longer word"),
        "mix what pty must not list every \"empty\":\n{what}"
    );
    // The full search still has them, after the closer ones.
    let all = stdout(&["apropos", "pty"]);
    let at = |line: &str| {
        all.find(line)
            .unwrap_or_else(|| panic!("no {line}:\n{all}"))
    };
    assert!(at("  is_empty  (") < at("  before  ("), "{all}");
}
