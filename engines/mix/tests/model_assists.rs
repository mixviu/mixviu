// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::process::{Command, Output};

fn mix(home: &tempfile::TempDir, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mix"))
        .args(args)
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("MIX_STATS", "off")
        .env_remove("MIXRC")
        .output()
        .expect("run mix")
}

#[test]
fn foreign_forms_get_short_diagnostics_in_script_mode() {
    let home = tempfile::tempdir().unwrap();
    let script = home.path().join("probe.mix");
    for (source, original, hint) in [
        ("awk 'x'", "expected end of statement", "run_argv([...])"),
        ("cat \"data\"", "expected end of statement", "name(args)"),
        ("f 1", "got Number", "name(args)"),
        ("f, 1", "got Comma", "name(args)"),
        ("print \"x\" 1", "got Number", "print(expr)"),
        ("print(1, 2)", "expected RParen, got Comma", "print a, b"),
        ("do", "unexpected `do`", "close with `end`"),
        ("let $n = 0", "Mix has no `let`", "$n ="),
        ("1..15", "invalid number '1..15'", "range(start, end)"),
        ("print(range(4))", "1 argument(s)", "range(0, n - 1)"),
        ("print($argv)", "undefined variable '$argv'", "args()"),
        ("print(sys.argv)", "Python's `sys.argv`", "args()"),
        ("argv()", "undefined function 'argv'", "args()"),
        ("awk()", "undefined function 'awk'", "split"),
        ("sed()", "undefined function 'sed'", "re_replace"),
        ("open(\"x\")", "undefined function 'open'", "read_file"),
        (
            "readFile(\"x\")",
            "undefined function 'readFile'",
            "read_file",
        ),
        ("int(\"5\")", "undefined function 'int'", "trunc"),
        ("str(5)", "undefined function 'str'", "to_string"),
        (
            "os.listdir(\".\")",
            "undefined function 'os.listdir'",
            "ls(path)",
        ),
        ("run([\"false\"])", "must be string, got list", "run_argv"),
        (
            "run_rc(\"false\", [])",
            "must be map | nil, got list",
            "run_argv",
        ),
        (
            "try { read_file(\"x\") } catch $err end",
            "expected Colon, got LParen",
            "close with `end`",
        ),
        (
            "try { let x = 1 } catch $err end",
            "expected Colon, got String",
            "close with `end`",
        ),
        (
            "try { obj.field } catch $err end",
            "expected Colon, got Dot",
            "close with `end`",
        ),
        (
            "print(true ? 1 else 2)",
            "expected Colon",
            "condition ? yes : no",
        ),
        ("fn f()\n| cat\nend", "unexpected token Pipe", "same line"),
        ("print(1 | cat)", "expected RParen, got Pipe", "same line"),
        (
            "print(\"text\"[\"rc\"])",
            "cannot index string with string",
            "numeric index",
        ),
    ] {
        std::fs::write(&script, source).unwrap();
        let out = mix(&home, &["--no-lint", "probe.mix"]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{source}: {out:?}");
        assert!(
            err.contains(original) && err.contains(hint),
            "{source}: {err}"
        );
        assert!(
            err.contains("see") && err.contains("mix man "),
            "{source}: {err}"
        );
    }
}

#[test]
fn brief_categories_keep_every_signature_and_shorten_the_descriptions() {
    let home = tempfile::tempdir().unwrap();
    for category in ["string", "list", "io", "system"] {
        let full = mix(&home, &["builtins", category]);
        let brief = mix(&home, &["builtins", category, "--brief"]);
        assert!(full.status.success() && brief.status.success(), "{brief:?}");
        let full = String::from_utf8(full.stdout).unwrap();
        let brief = String::from_utf8(brief.stdout).unwrap();
        assert!(brief.len() < full.len() / 2, "{category}");
        assert_eq!(
            brief.lines().count(),
            full.lines().count() - 1,
            "{category}"
        );
        for (short, long) in brief.lines().zip(full.lines().skip(1)) {
            let (sig, summary) = short.split_once(" — ").unwrap();
            assert!(long.trim_start().starts_with(sig), "{short}\n{long}");
            assert!(
                (1..=8).contains(&summary.split_whitespace().count()),
                "{short}"
            );
        }
    }
}
