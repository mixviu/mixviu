// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! `mix lint` must distinguish executable Mix from strict-data files.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
struct TempDir(tempfile::TempDir);

impl TempDir {
    fn new() -> Self {
        Self(
            tempfile::Builder::new()
                .prefix("mix-lint-strict-data-")
                .tempdir()
                .expect("create temporary test directory"),
        )
    }

    fn write(&self, name: &str, source: &str) -> PathBuf {
        let path = self.0.path().join(name);
        fs::write(&path, source).expect("write lint fixture");
        path
    }
}

fn lint(path: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mix"))
        .args(["lint", path.to_str().expect("UTF-8 test path")])
        .env("MIX_STATS", "off")
        .output()
        .expect("run mix lint")
}

#[test]
fn valid_data_under_arbitrary_name_is_identified_plainly() {
    let dir = TempDir::new();
    let path = dir.write(
        "settings.data",
        "public_hygiene: {\n  enabled: true,\n  names: [\"alpha\", \"beta\"]\n}\n",
    );
    let out = lint(&path);
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert_eq!(out.status.code(), Some(0), "stdout:\n{stdout}");
    assert!(
        stdout.contains("validated as strict data (not as a script)"),
        "stdout:\n{stdout}"
    );
    assert!(stdout.contains("0 error(s), 0 warning(s)"));
    assert!(out.stderr.is_empty());
}

#[test]
fn malformed_data_gets_its_own_parse_code() {
    let dir = TempDir::new();
    let path = dir.write(
        "broken.conf.mix",
        "public_hygiene: {\n  enabled: true\n  names: [\"alpha\",\n}\n",
    );
    let out = lint(&path);
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert_eq!(out.status.code(), Some(1), "stdout:\n{stdout}");
    assert!(stdout.contains("MIX-E1003 error: strict-data parse error"));
    assert!(!stdout.contains("MIX-E1002"));
}

#[test]
fn broken_script_keeps_the_script_parse_diagnostic() {
    let dir = TempDir::new();
    let path = dir.write("broken.mix", "print(\"unfinished\"\n");
    let out = lint(&path);
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert_eq!(out.status.code(), Some(1), "stdout:\n{stdout}");
    assert!(stdout.contains("MIX-E1002 error:"), "stdout:\n{stdout}");
    assert!(!stdout.contains("MIX-E1003"));
    assert!(!stdout.contains("validated as strict data"));
}

#[test]
fn assignment_chain_is_a_parse_error_not_a_lint_warning() {
    let dir = TempDir::new();
    let path = dir.write("assignment-chain.mix", "$ok = true || false\n");
    let out = lint(&path);
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert_eq!(out.status.code(), Some(1), "stdout:\n{stdout}");
    assert!(stdout.contains("MIX-E1002 error:"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("assignment cannot be chained with `||`"),
        "stdout:\n{stdout}"
    );
    assert!(!stdout.contains("MIX-W2303"), "stdout:\n{stdout}");
}

/// The text assertion above also passes through the generic `ParseError`
/// catch-all, so it cannot tell whether the dedicated lint arm is still wired.
/// JSON can: the catch-all yields null line/column and re-embeds the whole
/// `Parse error at line N, column M:` prefix in the message.
#[test]
fn assignment_chain_json_carries_a_position_and_bare_prose() {
    let dir = TempDir::new();
    let path = dir.write("assignment-chain-json.mix", "$ok = true || false\n");
    let out = Command::new(env!("CARGO_BIN_EXE_mix"))
        .args(["lint", "--json", path.to_str().expect("UTF-8 test path")])
        .env("MIX_STATS", "off")
        .output()
        .expect("run mix lint --json");
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert!(
        stdout.contains("\"code\": \"MIX-E1002\""),
        "stdout:\n{stdout}"
    );
    assert!(stdout.contains("\"line\": 1"), "stdout:\n{stdout}");
    assert!(!stdout.contains("\"line\": null"), "stdout:\n{stdout}");
    assert!(!stdout.contains("\"column\": null"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("assignment cannot be chained with `||`"),
        "stdout:\n{stdout}"
    );
    assert!(
        !stdout.contains("Parse error at line"),
        "message must be the bare diagnostic, not the Display prefix:\n{stdout}"
    );
}

#[test]
fn amp_scene_envelope_lints_as_strict_data() {
    // 2026-09-26 entry: an AMP scene file (--- front matter, then a
    // ```mix-fenced map) used to E1003 on the fence. It must validate as
    // strict data instead.
    let dir = TempDir::new();
    let path = dir.write(
        "panel-empty.scene.mix",
        "---\nscene: 1\nname: panel\ncitizen: scene-fixture\nwindow: {\"chrome\": false}\n---\n```mix\nroot: {\"align\": \"center\"}\nclock: {\"text\": \"12:00 am\"}\n```\n",
    );
    let out = lint(&path);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "stdout:\n{stdout}");
    assert!(
        stdout.contains("validated as strict data (not as a script)"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("0 error(s), 0 warning(s)"),
        "stdout:\n{stdout}"
    );
    assert!(!stdout.contains("MIX-E1003"), "stdout:\n{stdout}");
    assert!(out.stderr.is_empty());
    // `align` is no port of a widget here, and `root` names no widget at all:
    // lint says that it did not look. Plain data has nothing left out.
    let left_out = "widgets and ports were not checked";
    assert!(stdout.contains(left_out), "stdout:\n{stdout}");
    let data = dir.write("plain.conf.mix", "name: \"panel\"\n");
    let out = lint(&data);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("validated as strict data"),
        "stdout:\n{stdout}"
    );
    assert!(!stdout.contains(left_out), "stdout:\n{stdout}");
}

/// A script that writes a scene or a manual page holds the fence in a string.
/// Lint used to check the text inside the fence and nothing else.
#[test]
fn a_script_that_holds_a_mix_fence_is_linted_as_a_script() {
    let dir = TempDir::new();
    let script = "$page = \"```mix\nroot: {}\n```\n\"\nprint(len())\n";
    for (name, header) in [
        ("plain.mix", ""),
        // A comment line of dashes is not front matter.
        ("divider.mix", "---\n-- about this script\n"),
    ] {
        let path = dir.write(name, &format!("{header}{script}"));
        let out = lint(&path);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.code(), Some(1), "{name}:\n{stdout}");
        assert!(stdout.contains("MIX-E1201"), "{name}:\n{stdout}");
    }
    // A whole scene in a string, under a dashed comment line. Its first
    // "front matter" is Mix code, not headers.
    let path = dir.write(
        "writer.mix",
        "---\n-- writes the panel scene\n$page = \"\n---\nname: panel\n---\n```mix\nroot: {}\n```\"\nprint(len())\n",
    );
    let out = lint(&path);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "stdout:\n{stdout}");
    assert!(stdout.contains("MIX-E1201"), "stdout:\n{stdout}");
}

/// The same writer with its closing quote forgotten: the script does not lex,
/// and that is what lint has to say about it.
#[test]
fn a_broken_script_that_holds_a_scene_is_not_passed_as_one() {
    let dir = TempDir::new();
    let scene = "---\nname: panel\n---\n```mix\nroot: {}\n```\n";
    for (name, source) in [
        (
            "unclosed.mix",
            format!("---\n-- writes the panel scene\n$page = \"\n{scene}print(len())\n"),
        ),
        // A `key: value` pair in a comment is not a header.
        (
            "comment.mix",
            format!("---\n--note: writes a scene\n---\n$page = \"\n{scene}print(len())\n"),
        ),
        // Nor is one in the text a statement prints.
        (
            "statement.mix",
            format!("---\nprint(\"note: writing\")\n---\n$page = \"\n{scene}print(len())\n"),
        ),
        // Two dashed lines with nothing between them are not front matter.
        (
            "bare.mix",
            format!("---\n---\n$page = \"\n{scene}print(len())\n"),
        ),
    ] {
        let path = dir.write(name, &source);
        let out = lint(&path);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.code(), Some(1), "{name}:\n{stdout}");
        assert!(stdout.contains("MIX-E1001"), "{name}:\n{stdout}");
        assert!(stdout.contains("unterminated string"), "{name}:\n{stdout}");
    }
}

/// Guards against reading too few files as scenes. Any key the scene parser
/// takes will do, and header values and the prose before the fence are not
/// Mix, so an odd quote, an empty value or another fence there is fine.
#[test]
fn a_scene_may_hold_quotes_and_backticks_outside_its_fence() {
    let dir = TempDir::new();
    let path = dir.write(
        "notes.scene.mix",
        "---\nscene: 1\n\nname: today's\ntitle: say \"hi\nnote: \n_id: 7\n404: x\nspaced : x\n---\nPorts (`on_click`) name the handlers.\n\n```mixed\nnot the scene\n```\n\n```mix\nroot: {}\n```\n\"\n",
    );
    let out = lint(&path);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "stdout:\n{stdout}");
    assert!(
        stdout.contains("validated as strict data (not as a script)"),
        "stdout:\n{stdout}"
    );
}
