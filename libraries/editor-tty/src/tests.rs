// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::fs;
use std::path::{Path, PathBuf};

use editor_model::document::Document;
use tty::{Decoder, Frame};

use crate::{Editor, Target};

/// Type raw terminal bytes, as the session would.
fn keys(e: &mut Editor, bytes: &str) {
    let mut d = Decoder::default();
    for b in bytes.bytes() {
        if let Some(key) = d.feed(b) {
            e.key(&key);
        }
    }
}

fn on(text: &str) -> Editor {
    Editor::new(Document::new(text, "text").unwrap())
}

fn text(e: &Editor) -> String {
    String::from_utf8(e.bytes()).unwrap()
}

/// What `bytes` make of `before`.
fn after(before: &str, bytes: &str) -> String {
    let mut e = on(before);
    keys(&mut e, bytes);
    text(&e)
}

fn scratch(name: &str, body: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    fs::write(&path, body).unwrap();
    (dir, path)
}

fn open(path: &Path) -> Editor {
    Editor::new(Document::open_or_new(path).unwrap())
}

/// A frame as a person sees it, styles removed.
fn seen(e: &mut Editor, columns: usize, rows: usize) -> Vec<String> {
    let Frame { rows: out, cursor } = e.frame(columns, rows);
    assert_eq!(out.len(), rows);
    if let Some((x, y)) = cursor {
        assert!(
            x < columns && y < rows,
            "cursor {x},{y} in {columns}x{rows}"
        );
    }
    out.iter()
        .map(|r| r.replace("\x1b[7m", "").replace("\x1b[27m", ""))
        .inspect(|r| assert!(!r.chars().any(char::is_control), "{r:?}"))
        .collect()
}

#[test]
fn typing_newlines_and_deleting() {
    assert_eq!(after("", "ab\rc\x7fd"), "ab\nd");
    assert_eq!(
        after("  x\n", "\x1b[F\ry"),
        "  x\ny\n",
        "no automatic indent"
    );
    assert_eq!(after("ab\n", "\t"), "\tab\n");
    assert_eq!(after("ab\n", "\x04"), "b\n");
    assert_eq!(after("one two\n", "\x05\x1b\x7f"), "one \n");
    assert_eq!(
        after("a\r\nb\r\n", "\x05\rx"),
        "a\r\nx\r\nb\r\n",
        "CRLF kept"
    );
}

#[test]
fn cuts_in_a_row_gather_and_paste_as_one() {
    assert_eq!(after("1\n2\n3\n", "\x0b\x0b\x15\x15"), "1\n2\n1\n2\n3\n");
    assert_eq!(
        after("1\n2\n3\n", "\x0b\x0e\x0b\x15"),
        "2\n3\n",
        "a move between"
    );
    assert_eq!(after("1\n2", "\x0e\x0b\x15\x15"), "1\n2\n2\n", "last line");
    assert_eq!(
        after("1\n2\n", "\x1b6\x1b6\x15"),
        "1\n2\n1\n2\n",
        "copies too"
    );
}

#[test]
fn a_mark_follows_the_text_and_typing_never_replaces_it() {
    // Mark at b, go back to the start, type, then cut to the mark.
    assert_eq!(after("abcd\n", "\x06\x1ba\x01X\x0b"), "Xbcd\n");
    assert_eq!(
        after("abcd\n", "\x1b[1;2C\x1b[1;2C\x0b"),
        "cd\n",
        "Shift+arrows"
    );
    assert_eq!(after("abcd\n", "\x1b[1;2C\x1b[1;2CX"), "abXcd\n");
    assert_eq!(after("abcd\n", "\x1ba\x0b"), "abcd\n", "nothing marked yet");
}

#[test]
fn undo_and_redo() {
    assert_eq!(after("a\n", "\x0b\x1bu"), "a\n");
    assert_eq!(after("a\n", "\x0b\x1bu\x1be"), "");
    let mut e = on("a\n");
    keys(&mut e, "\x1bu");
    assert_eq!(e.message(), "Nothing to undo");
}

#[test]
fn search_wraps_and_repeats() {
    let mut e = on("x foo\nFoo\n");
    keys(&mut e, "\x17foo\r1");
    assert_eq!(text(&e), "x 1foo\nFoo\n");
    keys(&mut e, "\x1bw2");
    assert_eq!(text(&e), "x 1foo\n2Foo\n");
    keys(&mut e, "\x1bw\x1bw\x17\r");
    assert_eq!(e.message(), "Search wrapped");
    keys(&mut e, "\x11zzz\r");
    assert_eq!(e.message(), "\"zzz\" not found");
}

#[test]
fn replacing_asks_for_each_and_returns() {
    let change = |tail: &str| after("a a a\n", &format!("\x1cA\rbb\r{tail}!"));
    assert_eq!(change("yny"), "!bb a bb\n");
    assert_eq!(change("ya"), "!bb bb bb\n");
    assert_eq!(change("n\x03"), "!a a a\n");
    // Only inside the mark, and matches counted from its start.
    assert_eq!(after("aaa\n", "\x06\x1ba\x05\x1caa\rb\ra"), "ab\n");
    // Refused before anything that size is built.
    let mut e = on(&"a\n".repeat(3));
    let big = "b".repeat(600 * 1024);
    keys(&mut e, &format!("\x1ca\r\x1b[200~{big}\x1b[201~\ra"));
    assert!(e.message().starts_with("Too much"), "{}", e.message());
    // From the caret, around the end, and back to the same text.
    assert_eq!(
        after("a b a\n", "\x06\x06\x1cA\rlong\ra!"),
        "long !b long\n"
    );
}

#[test]
fn going_to_a_line_and_column() {
    assert_eq!(after("1\n2\n3\n", "\x1f2\rX"), "1\nX2\n3\n");
    assert_eq!(after("abc\ndef\n", "\x1bg2,3\rX"), "abc\ndeXf\n");
    let mut e = on("1\n2\n3");
    e.go_to(Some(-1), None);
    keys(&mut e, "X");
    assert_eq!(text(&e), "1\n2\nX3");
}

#[test]
fn a_paste_is_one_step_and_an_oversized_one_changes_nothing() {
    assert_eq!(after("", "\x1b[200~a\rb\x1b[201~\x1bu"), "");
    assert_eq!(after("", "\x1b[200~a\rb\x1b[201~"), "a\nb");
    let huge = format!("\x1b[200~{}\x1b[201~", "x".repeat(1024 * 1024 + 1));
    let mut e = on("a\n");
    keys(&mut e, &huge);
    assert_eq!(text(&e), "a\n");
    assert!(e.message().contains("nothing was pasted"));
}

#[test]
fn leaving_saves_and_an_unchanged_file_is_not_written() {
    let (_dir, path) = scratch("f", "a\nb");
    let mut e = open(&path);
    keys(&mut e, "\x18");
    assert!(e.finished());
    assert_eq!(fs::read_to_string(&path).unwrap(), "a\nb");
    let mut e = open(&path);
    keys(&mut e, "X\x18");
    assert!(e.finished());
    assert_eq!(fs::read_to_string(&path).unwrap(), "Xa\nb\n");
}

#[test]
fn a_new_file_appears_only_when_saved() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("new");
    let mut e = open(&path);
    assert_eq!(e.message(), "New file");
    keys(&mut e, "hi\x13");
    assert_eq!(e.message(), "Wrote 1 line");
    assert!(!e.finished() && !e.is_dirty());
    assert_eq!(fs::read_to_string(&path).unwrap(), "hi\n");
}

#[test]
fn a_file_changed_on_disk_is_asked_about() {
    let (_dir, path) = scratch("f", "a\n");
    let mut e = open(&path);
    fs::write(&path, "theirs\n").unwrap();
    keys(&mut e, "X\x18n");
    assert!(!e.finished());
    assert_eq!(fs::read_to_string(&path).unwrap(), "theirs\n");
    // The question after that is whether to leave without saving.
    keys(&mut e, "n\x18y");
    assert!(e.finished());
    assert_eq!(fs::read_to_string(&path).unwrap(), "Xa\n");
}

#[test]
fn a_question_is_raised_once_and_an_unrelated_key_does_not_answer_it() {
    let (_dir, path) = scratch("f", "a\n");
    let mut e = open(&path);
    fs::write(&path, "theirs\n").unwrap();
    keys(&mut e, "X");
    assert!(!e.asks());
    keys(&mut e, "\x18");
    assert!(e.asks(), "typed ahead keys go");
    keys(&mut e, "q");
    assert!(!e.asks() && !e.finished());
    keys(&mut e, "n");
    assert!(e.asks(), "the next question");
}

#[test]
fn a_failed_save_keeps_the_editor_open_but_not_trapped() {
    let (dir, path) = scratch("f", "a\n");
    let mut e = open(&path);
    fs::remove_dir_all(dir.path()).unwrap();
    keys(&mut e, "X\x18");
    assert!(!e.finished() && e.is_dirty());
    keys(&mut e, "\r");
    assert!(!e.finished(), "the default is to stay");
    keys(&mut e, "\x18y");
    assert!(e.finished());
}

#[test]
fn a_read_only_file_says_so_on_opening_and_is_not_replaced() {
    use std::os::unix::fs::PermissionsExt;
    let (_dir, path) = scratch("f", "a\n");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
    if edit_disk::can_write(&path) {
        return; // Root may.
    }
    let mut e = open(&path);
    assert!(e.message().contains("sudo mix edit"));
    keys(&mut e, "X\x13");
    assert!(e.message().starts_with("Not saved"), "{}", e.message());
    assert_eq!(fs::read_to_string(&path).unwrap(), "a\n");
}

#[test]
fn a_hard_linked_file_is_written_over_only_when_agreed() {
    let (dir, path) = scratch("f", "a\n");
    let other = dir.path().join("other");
    fs::hard_link(&path, &other).unwrap();
    let mut e = open(&path);
    keys(&mut e, "X\x13\r");
    assert_eq!(fs::read_to_string(&other).unwrap(), "a\n");
    keys(&mut e, "\x13y");
    assert_eq!(fs::read_to_string(&other).unwrap(), "Xa\n");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2, "no copy left");
}

#[test]
fn saving_under_another_name_asks_before_overwriting() {
    let (dir, path) = scratch("f", "a\n");
    let other = dir.path().join("g");
    fs::write(&other, "precious\n").unwrap();
    let mut e = open(&path);
    let name = format!("X\x0f\x0b{}\r", other.display());
    keys(&mut e, &format!("{name}\r"));
    assert_eq!(fs::read_to_string(&other).unwrap(), "precious\n");
    keys(&mut e, &format!("{}y", &name[1..]));
    assert_eq!(fs::read_to_string(&other).unwrap(), "Xa\n");
    assert_eq!(e.path(), Some(other.as_path()));
    assert_eq!(fs::read_to_string(&path).unwrap(), "a\n");
}

/// With `sudo mix edit` in a folder of somebody else's.
#[test]
fn a_folder_swapped_while_editing_does_not_choose_where_it_is_saved() {
    for (name, before) in [("new", None), ("old", Some("theirs\n"))] {
        let (dir, mine) = scratch("mine", "a\n");
        let (sub, victim) = (dir.path().join("sub"), dir.path().join("victim"));
        for folder in [&sub, &victim] {
            fs::create_dir(folder).unwrap();
            if let Some(text) = before {
                fs::write(folder.join(name), text).unwrap();
            }
        }
        let path = sub.join(name);
        let mut own = open(&path);
        keys(&mut own, "X");
        // Another file, saved over this one: the swap comes with the question.
        let mut other = open(&mine);
        keys(&mut other, &format!("Y\x0f\x0b{}", path.display()));
        if before.is_some() {
            keys(&mut other, "\r");
            assert!(other.asks());
        }
        fs::rename(&sub, dir.path().join("aside")).unwrap();
        std::os::unix::fs::symlink(&victim, &sub).unwrap();
        keys(&mut own, "\x13");
        assert!(own.message().contains("another place"), "{}", own.message());
        assert!(own.is_dirty());
        if before.is_some() {
            keys(&mut other, "y");
            assert!(other.message().contains("another place"));
        }
        let now = fs::read_to_string(victim.join(name)).ok();
        assert_eq!(now.as_deref(), before);
    }
}

/// Nothing to overwrite, and the link could lead anywhere by the answer.
#[test]
fn a_link_to_nothing_is_refused_without_a_question() {
    let (dir, path) = scratch("f", "a\n");
    let (link, later) = (dir.path().join("link"), dir.path().join("later"));
    std::os::unix::fs::symlink(&later, &link).unwrap();
    let mut e = open(&path);
    keys(&mut e, &format!("X\x0f\x0b{}\r", link.display()));
    assert!(!e.asks() && e.is_dirty());
    assert!(e.message().starts_with("Not saved"), "{}", e.message());
    assert!(!later.exists());
}

#[test]
fn inserting_a_file() {
    let (_dir, path) = scratch("f", "1\r\n2\r\n");
    assert_eq!(
        after("a\n", &format!("\x12{}\r", path.display())),
        "1\n2\na\n"
    );
}

#[test]
fn the_screen_shows_position_markers_and_no_raw_controls() {
    let long = "x".repeat(100);
    let mut e = on(&format!("a\x1b[31mb\u{9b}\tc\n{long}\n"));
    let rows = seen(&mut e, 40, 6);
    assert!(rows[0].contains("mix edit") && rows[0].contains("New file"));
    assert!(rows[1].starts_with("a[[31mb?"), "{:?}", rows[1]);
    assert_eq!(rows[2], format!("{}>", "x".repeat(39)));
    assert!(rows[5].starts_with("line 1/3"), "{:?}", rows[5]);
    keys(&mut e, "\x0e\x05");
    let rows = seen(&mut e, 40, 6);
    assert!(rows[2].starts_with('<') && !rows[2].contains('>'));
    for columns in 1..30 {
        for height in 1..8 {
            seen(&mut e, columns, height);
            keys(&mut e, "\x17some words");
            let rows = seen(&mut e, columns, height);
            assert!(columns < 20 || rows[height - 1].starts_with("Search: some"));
            keys(&mut e, "\x03");
        }
    }
}

#[test]
fn the_caret_stays_in_sight() {
    let body: String = (1..=200).map(|n| format!("{n}\n")).collect();
    let mut e = on(&body);
    seen(&mut e, 40, 12);
    for bytes in ["\x16", "\x16", "\x19", "\x1b[1;5F", "\x1b[A", "\x1f100\r"] {
        keys(&mut e, bytes);
        seen(&mut e, 40, 12);
    }
    assert!(seen(&mut e, 40, 12).contains(&"100".to_string()));
    keys(&mut e, "\x07");
    assert!(seen(&mut e, 80, 12)[1].contains("nano's keys"));
    keys(&mut e, "q");
    assert_eq!(text(&e), body, "the key that leaves help does nothing else");
}

#[test]
fn arguments() {
    let t =
        |args: &[&str]| Target::parse(&args.iter().map(ToString::to_string).collect::<Vec<_>>());
    assert_eq!(
        t(&["+12,5", "f"]),
        Some(Target {
            path: Some("f".into()),
            line: Some(12),
            column: Some(5),
        })
    );
    assert_eq!(t(&["+,5", "f"]).unwrap().column, Some(5));
    assert_eq!(t(&["--", "-f"]).unwrap().path, Some("-f".into()));
    for bad in [
        &["+0", "f"][..],
        &["+", "f"],
        &["+2", "--", "f"],
        &["-f"],
        &["f", "g"],
    ] {
        assert_eq!(t(bad), None, "{bad:?}");
    }
}

/// A replacement too long to paste must not turn into none at all.
#[test]
fn an_overlong_paste_cancels_the_prompt() {
    let mut e = on("aa");
    keys(&mut e, "\x1bra\r");
    let long = "b".repeat(1024 * 1024 + 1);
    keys(&mut e, &format!("\x1b[200~{long}\x1b[201~"));
    assert!(e.message().contains("cancelled"), "{}", e.message());
    assert!(e.asks(), "keys typed ahead were for the prompt");
    assert_eq!(text(&e), "aa");
}
