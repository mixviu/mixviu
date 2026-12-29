// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::{
    collections::HashMap,
    process::{Command, Output},
};

fn mix(home: &tempfile::TempDir, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mix"))
        .args(args)
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("LC_ALL", "C")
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
        (
            "awk 'x'",
            "expected end of statement",
            "run_argv([\"ls\", \"-l\"])",
        ),
        (
            "cat \"data\"",
            "expected end of statement",
            "len(\"hello\")",
        ),
        ("f 1", "got Number", "len(\"hello\")"),
        ("f, 1", "got Comma", "len(\"hello\")"),
        ("print \"x\" 1", "got Number", "print(1)"),
        ("print(1, 2)", "expected RParen, got Comma", "print 1, 2"),
        ("do", "unexpected `do`", "close with `end`"),
        ("let $n = 0", "Mix has no `let`", "$n ="),
        ("print(range(4))", "1 argument(s)", "range(0, 3)"),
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
            "ls(\".\")",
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
        ("print(true ? 1 else 2)", "expected Colon", "true ? 1 : 2"),
        ("fn f()\n| cat\nend", "unexpected token Pipe", "same line"),
        ("print(1 | cat)", "expected RParen, got Pipe", "same line"),
        (
            r#"print("x" | grep y)"#,
            "expected RParen, got Pipe",
            "a shell pipe follows a statement",
        ),
        (
            "print(\"text\"[\"rc\"])",
            "cannot index string with string",
            "numeric index",
        ),
        (
            "$s = \"hello\"\n$x = $s.print()",
            "undefined function 'print'",
            "print(\"hello\")",
        ),
        (
            "$s = \"hello\"\n$s.print()",
            "cannot access field 'print' on string",
            "print(\"hello\")",
        ),
        (
            "$s = \"a,b\"\n$s.split(\",\")",
            "cannot access field 'split' on string",
            "split(\"a,b\", \",\")",
        ),
        (
            "$x = \"hello\"\nprint($x.length)",
            "cannot access field 'length' on string",
            "len(\"hello\")",
        ),
        (
            "$s = {}\n$s.print()",
            "cannot call value of type 'nil' as a function",
            "print(\"hello\")",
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
        if source.starts_with('$') {
            assert!(
                err.contains("Mix has no type-specific methods")
                    && err.contains("mix man from-bash"),
                "{source}: {err}"
            );
        }
        if source == "os.listdir(\".\")" {
            assert_eq!(err.matches("(see: mix man from-bash)").count(), 1, "{err}");
        }
    }
}

#[test]
fn range_hints_use_the_input_bounds_and_require_both() {
    let home = tempfile::tempdir().unwrap();
    let script = home.path().join("probe.mix");
    for (source, bounds) in [
        ("0..9", Some(("0", "9"))),
        ("1..100", Some(("1", "100"))),
        ("1..009", Some(("1", "9"))),
        ("01..2", Some(("1", "2"))),
        ("00..9", Some(("0", "9"))),
        ("1..", None),
    ] {
        std::fs::write(&script, source).unwrap();
        let out = mix(&home, &["--no-lint", "probe.mix"]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{source}: {out:?}");
        assert!(err.contains(&format!("invalid number '{source}'")), "{err}");
        if let Some((start, end)) = bounds {
            assert!(err.contains(&format!("range({start}, {end})")), "{err}");
            assert!(
                err.contains(&format!("for $i = {start} to {end}; print($i); end")),
                "{err}"
            );
            assert!(err.contains("mix man from-bash"), "{err}");
        } else {
            assert!(!err.contains("inclusive range"), "{err}");
            assert!(!err.contains("mix man from-bash"), "{err}");
        }
    }
}

#[test]
fn print_arguments_can_be_followed_by_a_shell_pipe() {
    let home = tempfile::tempdir().unwrap();
    let script = home.path().join("probe.mix");
    for (source, expected) in [
        (r#"print "x" | grep y"#, ""),
        (r#"print "x" | grep x"#, "x\n"),
    ] {
        std::fs::write(&script, source).unwrap();
        let out = mix(&home, &["--no-lint", "probe.mix"]);
        assert!(
            out.status.success() && out.stderr.is_empty(),
            "{source}: {out:?}"
        );
        assert_eq!(out.stdout, expected.as_bytes(), "{source}");
    }
}

#[test]
fn lookalike_punctuation_names_the_ascii_replacement() {
    let home = tempfile::tempdir().unwrap();
    let script = home.path().join("probe.mix");
    for (lookalike, ascii) in [
        ('｜', '|'),
        ('（', '('),
        ('）', ')'),
        ('，', ','),
        ('：', ':'),
        ('；', ';'),
        ('｛', '{'),
        ('｝', '}'),
        ('［', '['),
        ('］', ']'),
        ('？', '?'),
        ('！', '!'),
        ('“', '"'),
        ('”', '"'),
        ('‘', '\''),
        ('’', '\''),
        ('＂', '"'),
        ('＇', '\''),
    ] {
        std::fs::write(&script, format!("print(1 {lookalike} 2)")).unwrap();
        let out = mix(&home, &["--no-lint", "probe.mix"]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{lookalike}: {out:?}");
        assert!(
            err.contains(&format!("unexpected character '{lookalike}'"))
                && err.contains(&format!("use ASCII `{ascii}`")),
            "{lookalike}: {err}"
        );
    }
}

#[test]
fn valid_dot_forms_and_quoted_punctuation_still_work() {
    let home = tempfile::tempdir().unwrap();
    let script = home.path().join("probe.mix");
    std::fs::write(
        &script,
        r#"
$s = "a,b"
print($s.split(",")[1])
$m = {print: fn() = "member"}
print($m.print())
print($m.length)
print("｜（），：；｛｝［］？！“”‘’")
"#,
    )
    .unwrap();
    let out = mix(&home, &["--no-lint", "probe.mix"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "b\nmember\nnil\n｜（），：；｛｝［］？！“”‘’"
    );
}

#[test]
fn from_bash_examples_run_as_written() {
    let home = tempfile::tempdir().unwrap();
    let script = home.path().join("probe.mix");
    std::fs::write(home.path().join("data.txt"), "hello").unwrap();
    std::fs::write(home.path().join("extra.txt"), "").unwrap();

    let run_example = |source: &str| {
        std::fs::write(&script, source).unwrap();
        let out = mix(&home, &["--no-lint", "probe.mix"]);
        assert!(
            out.status.success(),
            "{source}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };

    let page = include_str!("../../../docs/mix/from-bash.md");
    let range_output = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n14\n15\n";
    let mut expected_stdout = HashMap::from([
        ("for $i = 1 to 15; print($i); end", range_output),
        ("for each $i in range(1, 15); print($i); end", range_output),
        (r#"print "hello", "Ada""#, "hello Ada\n"),
        (r#"$m = {name: "Ada"}; print($m.name)"#, "Ada\n"),
        (r#"print(run_argv(["cat"], {stdin: "hi"}).stdout)"#, "hi\n"),
        (r#"print(run_argv(["cat", "data.txt"]).exit_code)"#, "0\n"),
        (r#"print(run("cat data.txt"))"#, "hello\n"),
    ]);
    for row in page
        .lines()
        .filter_map(|line| line.strip_prefix("| ")?.strip_suffix(" |"))
    {
        let (_, mix_cell) = row.split_once(" | ").unwrap();
        for source in mix_cell.split('`').skip(1).step_by(2) {
            let stdout = run_example(source);
            if let Some(expected) = expected_stdout.remove(source) {
                assert_eq!(stdout, expected, "{source}");
            }
        }
    }
    assert!(
        expected_stdout.is_empty(),
        "missing examples: {expected_stdout:?}"
    );

    let (_, code) = page
        .split_once("\n```mix\n")
        .expect("fenced pipeline example");
    let (source, _) = code.split_once("\n```").expect("end of pipeline example");
    assert_eq!(run_example(source), "data.txt\nextra.txt\n");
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

#[test]
fn file_delete_guesses_suggest_remove_and_keep_shell_rm_and_user_fns() {
    let home = tempfile::tempdir().unwrap();
    let script = home.path().join("probe.mix");

    for name in ["remove_file", "delete_file", "unlink", "rm"] {
        let src = format!("{name}(\"/tmp/x\")\n");
        std::fs::write(&script, &src).unwrap();

        let run = mix(&home, &["-c", src.trim()]);
        let run_err = String::from_utf8_lossy(&run.stderr);
        assert!(!run.status.success(), "{name} runtime: {run:?}");
        assert!(
            run_err.contains("did you mean 'remove'?"),
            "{name} runtime: {run_err}"
        );

        let lint = mix(&home, &["lint", "probe.mix"]);
        let lint_out = format!(
            "{}{}",
            String::from_utf8_lossy(&lint.stdout),
            String::from_utf8_lossy(&lint.stderr)
        );
        assert!(!lint.status.success(), "{name} lint: {lint_out}");
        assert!(
            lint_out.contains("did you mean 'remove'?"),
            "{name} lint: {lint_out}"
        );
    }

    for name in ["rmdir", "rmtree", "remove_tree"] {
        let src = format!("{name}(\"/tmp/x\")\n");
        std::fs::write(&script, &src).unwrap();

        let run = mix(&home, &["-c", src.trim()]);
        let run_err = String::from_utf8_lossy(&run.stderr);
        assert!(!run.status.success(), "{name} runtime: {run:?}");
        assert!(
            run_err.contains("did you mean 'remove_dir'?") && run_err.contains("recursive"),
            "{name} runtime: {run_err}"
        );

        let lint = mix(&home, &["lint", "probe.mix"]);
        let lint_out = format!(
            "{}{}",
            String::from_utf8_lossy(&lint.stdout),
            String::from_utf8_lossy(&lint.stderr)
        );
        assert!(!lint.status.success(), "{name} lint: {lint_out}");
        assert!(
            lint_out.contains("did you mean 'remove_dir'?") && lint_out.contains("recursive"),
            "{name} lint: {lint_out}"
        );
    }

    // A user's own function with any of these names is still called.
    let user_src = r#"
fn remove_file($p)
  return "user-remove_file:" .. $p
end
fn rm($p)
  return "user-rm:" .. $p
end
fn rmdir($p)
  return "user-rmdir:" .. $p
end
print(remove_file("a"))
print(rm("b"))
print(rmdir("c"))
"#;
    std::fs::write(&script, user_src).unwrap();
    let user_out = mix(&home, &["probe.mix"]);
    assert!(user_out.status.success(), "{user_out:?}");
    assert_eq!(
        String::from_utf8_lossy(&user_out.stdout).trim(),
        "user-remove_file:a\nuser-rm:b\nuser-rmdir:c"
    );

    // `rm FILE` typed as a shell command still runs the program `rm`.
    let victim = home.path().join("shell-victim.txt");
    std::fs::write(&victim, "bye").unwrap();
    assert!(victim.exists());
    let shell_rm = mix(&home, &["-c", "rm shell-victim.txt"]);
    assert!(shell_rm.status.success(), "{shell_rm:?}");
    assert!(!victim.exists(), "shell rm should have deleted the file");
}

#[test]
fn delete_one_arg_points_to_remove_and_two_arg_is_unchanged() {
    let home = tempfile::tempdir().unwrap();

    for args in [
        &["-c", "delete(\"/tmp/x\")"][..],
        &["-c", "$p = \"/tmp/x\"; delete($p)"][..],
        &["--no-lint", "-c", "delete(\"/tmp/x\")"][..],
        &["--no-lint", "--compat-arity", "-c", "delete(\"/tmp/x\")"][..],
    ] {
        let out = mix(&home, args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{args:?}: {out:?}");
        assert!(err.contains("remove(path)"), "{args:?}: {err}");
    }

    let ok = mix(&home, &["-c", "print(delete({a: 1, b: 2}, \"a\"))"]);
    assert!(ok.status.success(), "{ok:?}");
    assert_eq!(String::from_utf8_lossy(&ok.stdout).trim(), "{b: 2}");

    let wrong_type = mix(&home, &["--no-lint", "-c", "delete(\"not-a-map\", \"a\")"]);
    let wrong_err = String::from_utf8_lossy(&wrong_type.stderr);
    assert!(!wrong_type.status.success(), "{wrong_type:?}");
    assert!(
        wrong_err.contains("argument 1 (map) must be map, got string"),
        "{wrong_err}"
    );
    assert!(
        !wrong_err.contains("remove(path)"),
        "2-arg delete error should be unchanged: {wrong_err}"
    );
}

#[test]
fn from_bash_covers_rm_rows_and_runtime_matches_them() {
    let home = tempfile::tempdir().unwrap();
    let man = mix(&home, &["man", "from-bash"]);
    assert!(man.status.success(), "{man:?}");
    let page = String::from_utf8(man.stdout).unwrap();
    for needle in ["`rm FILE`", "`rm -f FILE`", "`rm -r DIR`"] {
        assert!(page.contains(needle), "from-bash missing {needle}:\n{page}");
    }
    assert!(
        page.contains("remove(") && page.contains("remove_dir("),
        "from-bash should show remove() and remove_dir():\n{page}"
    );

    // Prove the documented behaviour by running remove() and remove_dir().
    let probe = r#"
write_file("f.txt", "hello")
mkdir("empty_dir")
mkdir("tree/sub", {parents: true})
write_file("tree/sub/a.txt", "a")
symlink("empty_dir", "dir_link")

-- remove on missing: no-op
print("remove_missing=" .. to_string(remove("no_such_file")))
-- remove on file: removes it
remove("f.txt")
print("file_gone=" .. to_string(not exists("f.txt")))
-- remove on symlink to dir: removes link, keeps dir
remove("dir_link")
print("link_gone=" .. to_string(not exists("dir_link")) .. ",dir_kept=" .. to_string(is_dir("empty_dir")))
-- remove on directory: raises
try
  remove("empty_dir")
  print("remove_dir_unexpected_ok")
catch $m, $e
  print("remove_on_dir=" .. $e.code)
end

-- remove_dir on missing: no-op
print("remove_dir_missing=" .. to_string(remove_dir("no_such_dir")))
-- remove_dir on regular file: raises
write_file("f2.txt", "hi")
try
  remove_dir("f2.txt")
  print("remove_dir_on_file_unexpected_ok")
catch $m, $e
  print("remove_dir_on_file=" .. $e.code)
end
-- remove_dir on non-empty dir: removes recursively
remove_dir("tree")
print("tree_gone=" .. to_string(not exists("tree")))
"#;
    let script = home.path().join("rm_probe.mix");
    std::fs::write(&script, probe).unwrap();
    let out = mix(&home, &["rm_probe.mix"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "remove_missing=nil\nfile_gone=true\nlink_gone=true,dir_kept=true\nremove_on_dir=RUNTIME_ERROR\nremove_dir_missing=nil\nremove_dir_on_file=RUNTIME_ERROR\ntree_gone=true"
    );
}
