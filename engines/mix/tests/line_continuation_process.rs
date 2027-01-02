// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
struct TempDir(tempfile::TempDir);

impl TempDir {
    fn new() -> Self {
        Self(
            tempfile::Builder::new()
                .prefix("mix-line-continuation-")
                .tempdir()
                .expect("create temporary test directory"),
        )
    }

    fn write(&self, name: &str, source: &str) -> PathBuf {
        let path = self.0.path().join(name);
        fs::write(&path, source).expect("write fixture");
        path
    }

    fn path(&self) -> &Path {
        self.0.path()
    }
}

fn mix(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mix"))
        .args(args)
        .env("MIX_STATS", "off")
        .output()
        .expect("run mix")
}

fn mix_in(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mix"))
        .args(args)
        .current_dir(cwd)
        .env("MIX_STATS", "off")
        .output()
        .expect("run mix in fixture directory")
}

fn repl(cwd: &Path, input: &str) -> Output {
    let home = cwd.join("home");
    fs::create_dir_all(&home).expect("create isolated HOME");
    let mut child = Command::new(env!("CARGO_BIN_EXE_mix"))
        .arg("-i")
        .current_dir(cwd)
        .env("HOME", home)
        .env("MIX_STATS", "off")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn Mix REPL");
    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(input.as_bytes())
        .expect("drive Mix REPL accumulator");
    child.wait_with_output().expect("wait for Mix REPL")
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "status={:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn dash_c_executes_an_embedded_newline_after_concat() {
    let output = mix(&["-c", "$s = \"a\" ..\n  \"b\"; print($s)"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "ab\n");
}

#[test]
fn dash_c_reports_eof_after_concat_as_incomplete() {
    let output = mix(&["-c", "$s = \"a\" .."]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("incomplete input"), "stderr: {stderr}");
    assert!(stderr.contains("expression"), "stderr: {stderr}");
}

/// In double quotes a shell command kept the backslash and the line end.
/// A Mix string keeps them still.
#[test]
fn a_backslash_joins_lines_in_double_quotes_of_a_shell_command() {
    let dir = TempDir::new();
    fs::create_dir(dir.path().join("sub")).expect("create a directory to enter");
    for (source, expected) in [
        ("echo \"a\\\nb\"", "ab\n"),
        ("echo \"a\\\r\nb\"", "ab\n"),
        ("echo \"a\\\nb\" | cat && echo \"c\\\nd\"", "ab\ncd\n"),
        ("X=\"a\\\nb\" printenv X", "ab\n"),
        ("echo hi > \"o\\\nut\" && cat out", "hi\n"),
        ("cd \"su\\\nb\" && basename \"$PW\\\nD\"", "sub\n"),
        ("echo 'a\\\nb'", "a\\\nb\n"),
        ("print(\"a\\\nb\")", "a\\\nb\n"),
    ] {
        let output = mix_in(dir.path(), &["-c", source]);
        assert_success(&output);
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            expected,
            "source: {source:?}"
        );
    }
    // The refusals read the joined lines too.
    let output = mix(&["-c", "echo \"$\\\n?\""]);
    assert!(!output.status.success() && output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("`$?`"));
}

/// Mix takes `'C:\'` for an open string and `--all \` for a comment, and that
/// reading decided the joins of every later line of the file.
#[test]
fn a_shell_line_of_a_sourced_file_is_joined_as_a_shell_joins_it() {
    let dir = TempDir::new();
    for (source, expected) in [
        ("echo 'C:\\' a \\\nb\n", "C:\\ a b\n"),
        ("echo 'C:\\'\necho a \\\nb\necho end\n", "C:\\\na b\nend\n"),
        ("echo it\\'s\necho a \\\nb\n", "it's\na b\n"),
        (
            "echo --all \\\r\n  b \\\r\n  c\r\necho end\r\n",
            "--all b c\nend\n",
        ),
        ("echo \"a\\\nb\" --x\n", "ab --x\n"),
        ("echo 'C:\\' # note \\\necho end\n", "C:\\\nend\n"),
        // Mix lines of such a file keep Mix's reading.
        (
            "echo 'C:\\'\n$x = 'it\\'s' .. \\\n  \"!\" -- note \\\nprint($x)\n",
            "C:\\\nit's!\n",
        ),
        (
            "echo 'C:\\'\n$x = 1; $y = 'a\\'b' \\\n.. 'c'\nprint($y)\n",
            "C:\\\na'bc\n",
        ),
        (
            "echo 'C:\\'\n$x = 1 \\\n  \nprint($x)\necho --a \\\n\necho end\n",
            "C:\\\n1\n--a\nend\n",
        ),
        ("false 'C:\\' || echo a \\\nb\n", "a b\n"),
        // To Mix, the first two are texts and comments, and valid.
        ("echo --all \\\nb\n", "--all b\n"),
        ("echo --a \\\n  --b \\\n  c\n", "--a --b c\n"),
        (
            "$s = <<END\necho --all \\\nb\nEND\nprint($s)\n",
            "echo --all \\\nb\n",
        ),
        ("-- a \\\n# b \\\nprint(1) -- c \\\nprint(2)\n", "1\n2\n"),
        ("alias sayit = \"echo --said\"\nsayit \\\nb\n", "--said b\n"),
        ("alias sayit = \"echo --said\"\nsay\\\nit b\n", "--said b\n"),
        (
            "alias sayit = 'echo \"'\nsayit \\\n#hi\" --x\n",
            " #hi --x\n",
        ),
        (
            "alias sayit = 'echo \"'\nsayit # hi \\\nyou\" --x\n",
            " # hi you --x\n",
        ),
        // Without its first line this file is valid Mix.
        (
            "echo 'C:\\'\nalias e = \"echo a\\\\\"\ne\nb --x\n",
            "C:\\\nab --x\n",
        ),
        (
            "echo 'C:\\'\nalias say = \"echo a\\\\\"\nsa\\\ny\nb --x\n",
            "C:\\\nab --x\n",
        ),
        // In a substitution the single quotes keep their `\`, as in sh.
        ("echo \"$(echo --a 'x\\\ny')\"\n", "--a x\\\ny\n"),
        // A last line end is enough of a next line.
        ("echo 'C:\\'\n$x = 1 \\\n", "C:\\\n"),
        ("echo 'C:\\' \\\n", "C:\\\n"),
        ("echo --all \\\r\n", "--all\n"),
    ] {
        let file = dir.write("lines.mix", source);
        let output = mix(&["-c", &format!("source {file:?}")]);
        assert_success(&output);
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            expected,
            "{source:?}"
        );
        assert!(output.stderr.is_empty(), "{source:?}: {output:?}");
    }

    // Nothing of a refused line runs, and an error names the line in the file.
    for (source, stdout, message) in [
        ("echo 'C:\\' 'x\\\ny'\n", "", "line 1: the quote `'`"),
        ("echo --a \\\nb\necho 'x\n", "--a b\n", "line 3: the quote"),
        ("echo 'C:\\' \\", "", "line 1: the last line ends in a `\\`"),
        ("echo --all \\", "", "line 1: the last line ends in a `\\`"),
        (
            "echo a --x\necho --all \\",
            "a --x\n",
            "line 2: the last line",
        ),
    ] {
        let file = dir.write("lines.mix", source);
        let output = mix(&["-c", &format!("source {file:?}")]);
        assert!(!output.status.success(), "{source:?}");
        assert_eq!(String::from_utf8_lossy(&output.stdout), stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(message), "{source:?}: {stderr}");
    }
}

/// The prompt ran `echo --all \` at once: to Mix, `--all \` is a comment.
#[test]
fn a_shell_command_that_ends_in_a_backslash_waits_for_its_next_line() {
    let dir = TempDir::new();
    let output = repl(
        dir.path(),
        "echo --all \\\nb\necho 'C:\\' &\\\n& echo ok\nprint(1) -- note \\\nexit\n",
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    for wanted in ["--all b\n", "C:\\\nok\n", "1\n"] {
        assert!(stdout.contains(wanted), "missing {wanted:?}: {output:?}");
    }

    let output = mix(&["-c", "false;#c\\\necho b"]);
    assert_success(&output);
    assert_eq!(String::from_utf8_lossy(&output.stdout), "b\n");

    for source in ["echo --all \\", "echo 'C:\\' \\"] {
        let output = mix(&["-c", source]);
        assert!(!output.status.success() && output.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("the last line ends in a `\\`"), "{stderr}");
    }
}

/// Mix output piped into nothing was lost, with exit 0: the parser kept an
/// empty command, and `sh -c ''` read nothing.
#[test]
fn a_pipe_from_mix_goes_on_after_a_line_end() {
    let dir = TempDir::new();
    for (source, expected) in [
        ("print(\"x\") |\ncat", "x\n"),
        ("print(\"x\") | -- note\n\n  cat\nprint(\"y\")", "x\ny\n"),
        ("print(\"x\") |\n  tr x z |\n  cat", "z\n"),
        (
            "print(\"x\") | tr x z | # note\n\ncat; print(\"y\")",
            "z\ny\n",
        ),
        ("print(\"x\") | tr x z |\n  # note\ncat", "z\n"),
        ("\"text\" |\ncat", "text"),
        ("print(\"x\") | cat\nprint(\"y\")", "x\ny\n"),
        ("print(\"x\") | sed 's/x/|/'\nprint(\"y\")", "|\ny\n"),
    ] {
        let script = dir.write("pipe.mix", &format!("{source}\n"));
        for args in [["-c", source].as_slice(), &[script.to_str().unwrap()]] {
            let output = mix(args);
            assert_success(&output);
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                expected,
                "{args:?}"
            );
            assert!(output.stderr.is_empty(), "{args:?}");
        }
    }

    for source in [
        "print(\"x\") |",
        "print(\"x\") |\n\n",
        "print(\"x\") | -- note",
        "print(\"x\") | ; print(\"y\")",
        "print(\"x\") |\n| cat",
        "if true then\n  print(1) |\nelse\n  print(2)\nend",
        "if true then\n  print(1) |\nend",
        "try\n  print(1) |\ncatch $e\n  print(2)\nend",
    ] {
        let script = dir.write("nothing.mix", &format!("{source}\n"));
        for args in [["-c", source].as_slice(), &[script.to_str().unwrap()]] {
            let output = mix(args);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{args:?} {stderr}");
            assert!(output.stdout.is_empty(), "{args:?}");
            assert!(!stderr.is_empty(), "{args:?}");
        }
        let output = mix(&[script.to_str().unwrap()]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("nothing to pipe into after `|`"),
            "{stderr}"
        );
    }

    // The external command takes neither the end of the block with it, nor a
    // `--` line: it gets the raw text, and its shell knows no such comment.
    for source in [
        "if true then\n  print(1) | cat |\nend\nprint(2)",
        "print(1) | cat |\n-- note\nprint(2)",
    ] {
        let output = mix(&["-c", source]);
        assert_success(&output);
        assert_eq!(String::from_utf8_lossy(&output.stdout), "2\n", "{source:?}");
    }

    let output = repl(dir.path(), "print(\"x\") |\ncat\n");
    assert_success(&output);
    assert!(String::from_utf8_lossy(&output.stdout).contains("x\n"));
}

#[test]
fn script_check_and_lint_accept_trailing_concat_continuation() {
    let dir = TempDir::new();
    let path = dir.write(
        "continued.mix",
        "$s = \"a\" .. -- comment\n\n  \"b\"\nprint($s)\n",
    );
    let path = path.to_str().expect("UTF-8 path");

    let run = mix(&[path]);
    assert!(
        run.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout), "ab\n");

    let check = mix(&["--check", path]);
    assert!(
        check.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&check.stderr)
    );
    assert!(String::from_utf8_lossy(&check.stdout).contains(": OK"));

    let lint = mix(&["lint", path]);
    assert!(
        lint.status.success(),
        "stdout: {}",
        String::from_utf8_lossy(&lint.stdout)
    );
    assert!(String::from_utf8_lossy(&lint.stdout).contains("0 error(s)"));
}

#[test]
fn command_continuation_matches_across_file_dash_c_and_real_repl() {
    let dir = TempDir::new();
    let command = "/usr/bin/echo one \\\ntwo";
    let path = dir.write("command.mix", &format!("{command}\n"));
    let path = path.to_str().expect("UTF-8 path");

    let file = mix(&[path]);
    assert_success(&file);
    assert_eq!(String::from_utf8_lossy(&file.stdout), "one two\n");

    let dash_c = mix(&["-c", command]);
    assert_success(&dash_c);
    assert_eq!(String::from_utf8_lossy(&dash_c.stdout), "one two\n");

    let interactive = repl(dir.path(), &format!("{command}\nexit\n"));
    assert_success(&interactive);
    let stdout = String::from_utf8_lossy(&interactive.stdout);
    assert!(stdout.contains("one two\n"), "stdout:\n{stdout}");
    assert!(
        !stdout.contains("one \n"),
        "first half ran early:\n{stdout}"
    );
}

#[test]
fn joined_tight_hyphen_command_is_classified_before_mix_arithmetic() {
    let dir = TempDir::new();
    let path = dir.write("ls.mix", "ls -d \\\n/tmp\n");
    let output = mix(&[path.to_str().unwrap()]);
    assert_success(&output);
    assert_eq!(String::from_utf8_lossy(&output.stdout), "/tmp\n");
}

#[test]
fn even_backslashes_and_quoted_backslashes_are_literal() {
    let dir = TempDir::new();
    let even = concat!("/usr/bin/printf '<%s>\\n' ", "\\\\");
    let output = mix(&["-c", even]);
    assert_success(&output);
    assert_eq!(String::from_utf8_lossy(&output.stdout), "<\\>\n");
    let interactive = repl(dir.path(), &format!("{even}\nexit\n"));
    assert_success(&interactive);
    assert!(
        String::from_utf8_lossy(&interactive.stdout).contains("<\\>\n"),
        "stdout: {}",
        String::from_utf8_lossy(&interactive.stdout)
    );

    let output = mix(&["-c", "$p = \"C:\\\\path\"; print($p)"]);
    assert_success(&output);
    assert_eq!(String::from_utf8_lossy(&output.stdout), "C:\\path\n");
    let output = mix(&["-c", "/usr/bin/printf '<%s>\\n' 'C:\\path'"]);
    assert_success(&output);
    assert_eq!(String::from_utf8_lossy(&output.stdout), "<C:\\path>\n");
}

#[test]
fn eof_marker_is_incomplete_and_never_executes() {
    let dir = TempDir::new();
    let path = dir.write("eof.mix", "echo SHOULD_NOT_RUN \\");
    let file = mix(&[path.to_str().unwrap()]);
    assert_eq!(file.status.code(), Some(1));
    assert!(file.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&file.stderr).contains("another physical line"),
        "stderr: {}",
        String::from_utf8_lossy(&file.stderr)
    );

    let dash_c = mix(&["-c", "echo SHOULD_NOT_RUN \\"]);
    assert_eq!(dash_c.status.code(), Some(1));
    assert!(dash_c.stdout.is_empty());
    assert!(String::from_utf8_lossy(&dash_c.stderr).contains("incomplete input"));

    let interactive = repl(dir.path(), "echo SHOULD_NOT_RUN \\\n");
    assert_success(&interactive);
    assert!(!String::from_utf8_lossy(&interactive.stdout).contains("SHOULD_NOT_RUN"));
    assert!(
        String::from_utf8_lossy(&interactive.stderr).contains("another physical line"),
        "stderr: {}",
        String::from_utf8_lossy(&interactive.stderr)
    );
}

#[test]
fn heredoc_body_and_shell_argument_strings_keep_backslash_newlines() {
    let dir = TempDir::new();
    let heredoc = dir.write(
        "heredoc.mix",
        "$body = <<END\nalpha\\\nbeta\nEND\nprint($body)\n",
    );
    let output = mix(&[heredoc.to_str().unwrap()]);
    assert_success(&output);
    assert_eq!(String::from_utf8_lossy(&output.stdout), "alpha\\\nbeta\n");

    let sh_string = dir.write("sh-string.mix", "sh \"printf '%s' 'a\\\nb'\"\n");
    let output = mix(&[sh_string.to_str().unwrap()]);
    assert_success(&output);
    assert_eq!(String::from_utf8_lossy(&output.stdout), "a\\\nb");
}

#[test]
fn dotdot_paths_and_strict_data_keep_their_existing_meanings() {
    let dir = TempDir::new();
    let base = dir.path().join("base");
    let sub = base.join("sub");
    fs::create_dir_all(&sub).unwrap();
    let relscript = base.join("relscript.sh");
    fs::write(&relscript, "#!/bin/sh\nprintf 'RELSCRIPT_OK\\n'\n").unwrap();
    let mut permissions = fs::metadata(&relscript).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&relscript, permissions).unwrap();
    fs::write(base.join("f.mix"), "print(\"SOURCE_FILE_OK\")\n").unwrap();
    fs::write(
        base.join("continued.mix"),
        "/usr/bin/echo SOURCE_CONTINUED \\\nOK\n",
    )
    .unwrap();

    let ls = mix_in(&sub, &["-c", "ls .."]);
    assert_success(&ls);
    assert!(String::from_utf8_lossy(&ls.stdout).contains("relscript.sh"));

    let cd = mix_in(&sub, &["-c", "cd .. && pwd"]);
    assert_success(&cd);
    assert_eq!(
        String::from_utf8_lossy(&cd.stdout).trim(),
        base.display().to_string()
    );

    let rel = mix_in(&sub, &["-c", "../relscript.sh"]);
    assert_success(&rel);
    assert_eq!(String::from_utf8_lossy(&rel.stdout), "RELSCRIPT_OK\n");

    let source_dir = mix_in(&sub, &["-c", "source .."]);
    assert_eq!(source_dir.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&source_dir.stderr).contains("Is a directory"));

    let source_file = mix_in(&sub, &["-c", "source ../f.mix"]);
    assert_success(&source_file);
    assert_eq!(
        String::from_utf8_lossy(&source_file.stdout),
        "SOURCE_FILE_OK\n"
    );

    let source_continued = mix_in(&sub, &["-c", "source ../continued.mix"]);
    assert_success(&source_continued);
    assert_eq!(
        String::from_utf8_lossy(&source_continued.stdout),
        "SOURCE_CONTINUED OK\n"
    );

    let interactive = repl(&sub, "ls ..\ncd ..\npwd\nexit\n");
    assert_success(&interactive);
    let stdout = String::from_utf8_lossy(&interactive.stdout);
    assert!(stdout.contains("relscript.sh"), "stdout:\n{stdout}");
    assert!(
        stdout.contains(&base.display().to_string()),
        "stdout:\n{stdout}"
    );

    let data = dir.write("sample.conf.mix", "{ answer: 42, path: \"C:\\\\path\" }\n");
    let loader = dir.write(
        "load.mix",
        &format!(
            "$cfg = load_data(\"{}\")\nprint($cfg.answer)\nprint($cfg.path)\n",
            data.display()
        ),
    );
    let loaded = mix(&[loader.to_str().unwrap()]);
    assert_success(&loaded);
    assert_eq!(String::from_utf8_lossy(&loaded.stdout), "42\nC:\\path\n");
}
