// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The shell classifier's refusal layer (B1, B3, 09-29 #1): a bash
//! keyword written as a shell command fails ONCE and legibly instead of
//! piecemeal at exit 0, an unquoted newline is a `;`, and a misrouted
//! Mix one-liner names itself.

use std::path::Path;
use std::process::Command;

fn run(args: &[&str]) -> (i32, String, String) {
    run_command(Command::new(env!("CARGO_BIN_EXE_mix")).args(args))
}

/// [`run`], with only the programs in `path` to be found.
fn run_with_path(args: &[&str], path: &Path) -> (i32, String, String) {
    run_command(
        Command::new(env!("CARGO_BIN_EXE_mix"))
            .args(args)
            .env("PATH", path),
    )
}

fn run_command(command: &mut Command) -> (i32, String, String) {
    let out = command
        .env("MIX_STATS", "off")
        .env_remove("MIXRC")
        .output()
        .expect("run mix");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn unquoted_newline_is_a_separator() {
    // B1: `mix -c $'true\nfalse'` must run BOTH commands — the second
    // one's exit code wins (1), never a single command with a newline in
    // its filename at exit 0.
    let (code, _, _) = run(&["-c", "true\nfalse"]);
    assert_eq!(code, 1, "a bare newline must act like ';'");
}

#[test]
fn a_shell_pipeline_goes_on_after_a_line_end() {
    for (source, status, stdout) in [
        ("echo hi |\ncat", 0, "hi\n"),
        ("printf 'b\\na\\n' |\n  sort |\n  head -1", 0, "a\n"),
        ("echo hi | # note\n\ncat", 0, "hi\n"),
        ("echo hi |\ncat\necho bye", 0, "hi\nbye\n"),
        ("echo hi |\nfalse", 1, ""),
        ("echo '|'\necho bye", 0, "|\nbye\n"),
        ("echo \\|\necho bye", 0, "|\nbye\n"),
        ("echo \"it's\" |\ncat\necho bye", 0, "it's\nbye\n"),
        ("echo \"it's\" | tr a-z A-Z", 0, "IT'S\n"),
        ("echo a &&\necho b", 0, "a\nb\n"),
        ("echo a ||\necho b", 0, "a\n"),
    ] {
        let (code, out, err) = run(&["-c", source]);
        assert_eq!(
            (code, out.as_str(), err.as_str()),
            (status, stdout, ""),
            "{source:?}"
        );
    }

    let (code, out, err) = run(&["-c", "zqxbare |\ncat"]);
    assert_eq!((code, out.as_str()), (127, ""), "{err}");
    assert!(err.contains("zqxbare: No such file"), "{err}");

    // Nothing follows: refused as before.
    for source in ["echo hi |", "echo hi |\n\n", "echo hi | ;\necho bye"] {
        let (code, out, err) = run(&["-c", source]);
        assert_eq!((code, out.as_str()), (1, ""), "{source:?} {err}");
        assert!(err.contains("empty command segment"), "{source:?} {err}");
    }
}

#[test]
fn shell_line_comments_are_ignored() {
    for (source, status, stdout) in [
        ("echo hi # note", 0, "hi\n"),
        ("echo hi # a <b", 0, "hi\n"),
        ("echo hi # a | b; false", 0, "hi\n"),
        ("false # x", 1, ""),
        ("echo hi # cat <<EOF", 0, "hi\n"),
        ("echo hi # it's", 0, "hi\n"),
        ("echo hi # note\necho bye", 0, "hi\nbye\n"),
        ("# header\necho hi", 0, "hi\n"),
        ("echo hi\n# only a comment\necho bye", 0, "hi\nbye\n"),
        ("false; # note\n# another comment", 1, ""),
        ("echo -- path # note", 0, "-- path\n"),
        ("# header\nprint(42)", 0, "42\n"),
        // The first unquoted `)` ends a substitution, also in its comment.
        ("echo $(echo hi # note)", 0, "hi\n"),
        ("echo $(echo hi # note ; echo no\n)", 0, "hi\n"),
        ("print(<<EOF\n# keep this\nEOF\n)", 0, "# keep this\n"),
    ] {
        let (code, out, err) = run(&["-c", source]);
        assert_eq!(
            (code, out.as_str(), err.as_str()),
            (status, stdout, ""),
            "{source:?}"
        );
    }

    let (code, out, err) = run(&["-c", "zqxbare # note"]);
    assert_eq!((code, out.as_str()), (127, ""), "{err}");

    let (code, _, err) = run(&["-c", "time sleep 0 & # note"]);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("backgrounded (&)"), "{err}");

    let (code, out, err) = run(&["-c", "echo hi # note\n# another\ncat <<EOF"]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(err.contains("line 3: `<<` after a program"), "{err}");
}

#[test]
fn sourced_shell_line_ignores_comments() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shell-comment.mix");
    std::fs::write(&path, "echo hi # it's a comment | cat <<EOF\n").unwrap();
    let (code, out, err) = run(&["-c", &format!("source {:?}", path.to_str().unwrap())]);
    assert_eq!((code, out.as_str(), err.as_str()), (0, "hi\n", ""));
}

/// A command line that ended inside a quote ran as if the quote were closed.
#[test]
fn an_open_quote_is_refused_and_nothing_runs() {
    for (source, wanted) in [
        ("echo 'one two", "the quote `'` is never closed: `'one two`"),
        ("echo \"one two", "the quote `\"` is never closed"),
        ("echo it's fine", "write `\\'` for the character itself"),
        ("echo a; echo 'b", "never closed: `'b`"),
        ("echo a\necho 'b\necho c", "line 2: the quote `'`"),
        ("exec echo 'a", "never closed"),
        ("cd '/tmp", "never closed"),
        ("FOO=1 echo 'a", "never closed"),
        ("time echo 'a", "never closed"),
        ("zqxbare --x it's", "never closed"),
        ("echo $(echo 'a", "never closed: `'a`"),
    ] {
        let (code, out, err) = run(&["-c", source]);
        assert_eq!((code, out.as_str()), (1, ""), "{source:?} {err}");
        assert!(err.contains(wanted), "{source:?} {err}");
    }

    for (source, stdout) in [
        ("echo 'one\ntwo'", "one\ntwo\n"),
        ("echo it\\'s", "it's\n"),
        ("echo \"it's\"", "it's\n"),
        ("echo 'C:\\' ok", "C:\\ ok\n"),
        ("echo hi # it's a note", "hi\n"),
        ("echo \"$(echo 'a')\"", "a\n"),
    ] {
        let (code, out, err) = run(&["-c", source]);
        assert_eq!(
            (code, out.as_str(), err.as_str()),
            (0, stdout, ""),
            "{source:?}"
        );
    }

    let (code, out, err) = run(&["-c", "cat <<EOF\nit's\nEOF"]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(err.contains("is a bash heredoc"), "{err}");
}

#[test]
fn a_sourced_shell_line_with_an_open_quote_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("open-quote.mix");
    std::fs::write(&path, "echo first --x\necho 'one\ntwo'\necho last\n").unwrap();
    let file = path.to_str().unwrap();
    let (code, out, err) = run(&["-c", &format!("source {file:?}")]);
    assert_eq!(code, 1, "{err}");
    assert!(!out.contains("one") && !out.contains("last"), "{out}");
    assert!(
        err.contains("line 2: the quote `'`") && err.contains("run_argv"),
        "{err}"
    );

    std::fs::write(&path, "cat <<< it's\n").unwrap();
    let (code, _, err) = run(&["-c", &format!("source {file:?}")]);
    assert_eq!(code, 1, "{err}");
    assert!(
        err.contains("here-string") && !err.contains("never closed"),
        "{err}"
    );
}

#[test]
fn bash_keyword_refuses_the_whole_list() {
    let (code, out, err) = run(&["-c", "for x in 1; do echo hi; done; echo END"]);
    assert_eq!(code, 2, "a bash keyword head must refuse the whole list");
    assert!(!out.contains("END"), "the chain must not carry on: {out}");
    assert!(
        err.contains("`for` is bash"),
        "the refusal must name the Mix form: {err}"
    );
}

#[test]
fn dollar_question_marks_are_refused_with_the_rc_pointer() {
    let (code, _, err) = run(&["-c", "echo $?"]);
    assert_eq!(code, 2, "a bare $? must be refused");
    assert!(err.contains("$rc"), "the refusal must point at $rc: {err}");
}

#[test]
fn single_quoted_dollar_question_stays_literal() {
    // `'$?'` is literal text in sh semantics — it must keep working.
    let (code, out, _) = run(&["-c", "echo '$?'"]);
    assert_eq!(code, 0, "a single-quoted $? is literal, not a refusal");
    assert!(out.contains("$?"), "the literal must reach echo: {out}");
}

#[test]
fn keyword_word_as_an_argument_is_not_a_head() {
    // `echo for` — 'for' is an ARGUMENT, the head is echo.
    let (code, out, _) = run(&["-c", "echo for"]);
    assert_eq!(code, 0);
    assert!(out.contains("for"));
}

#[test]
fn misrouted_mix_line_names_itself() {
    let (code, _, err) = run(&["-c", "nosuchone\nnosuchtwo"]);
    assert_ne!(code, 0);
    assert!(
        err.contains("look like Mix keywords"),
        "all-ENOENT lines must say so: {err}"
    );
}

#[test]
fn a_single_typo_stays_a_plain_enoent() {
    // One ENOENT piece is a typo, not a misrouted program — no heuristic.
    let (code, _, err) = run(&["-c", "typo-command-xyz"]);
    assert_ne!(code, 0);
    assert!(
        !err.contains("look like Mix keywords"),
        "a single typo must not trigger the heuristic: {err}"
    );
}

#[test]
fn a_bash_builtin_that_does_not_start_names_its_mix_form() {
    // The exit code and the rest of the list are as before: these words stay
    // commands, and a program of that name on PATH still runs. The empty
    // folder stands for PATH: some systems install `command` and others.
    let empty = tempfile::tempdir().expect("temporary directory");
    for (line, hint) in [
        (
            "cd /; export FOO=bar",
            "`export` is a bash builtin, not a program: for one program write `NAME=value program`",
        ),
        ("cd /; set -e", "join the commands with `&&`"),
        ("cd /; unset FOO", "`env -u NAME program`"),
        (
            "cd /; . ./x.sh",
            "to only run a script write `mix FILE`; `source FILE` is a Mix statement, not for a list with programs",
        ),
        (
            "cd /; source ./x.sh",
            "in Mix it is a statement, not for a list with programs; to only run a script write `mix FILE`",
        ),
        ("local x=1", "write `$name = value`"),
        ("declare -a x", "write `$name = value`"),
        ("readonly x=1", "Mix has no read-only variables"),
        ("command -v ls", "`print(which(\"NAME\"))`"),
        ("type ls", "`print(which(\"NAME\"))`"),
        (r#"eval "print(1)""#, "write `mix -c TEXT`"),
        ("trap cleanup EXIT", "`try … finally … end`"),
        (
            "shopt -s nullglob",
            "gives an empty list when nothing matches",
        ),
        ("cd /; alias ll=ls", "put it in `~/.mixrc`"),
    ] {
        let (code, out, err) = run_with_path(&["-c", line], empty.path());
        assert_eq!((code, out.as_str()), (127, ""), "{line}: {err}");
        assert!(err.contains(hint), "{line}: {err}");
    }
    // The forms the hints name do run.
    for (line, wanted) in [
        (r#"mix -c "print(1)""#, "1\n"),
        ("try print(1) finally print(2) end", "1\n2\n"),
        (r#"print(len(glob("/nonexistent/*.txt")))"#, "0\n"),
    ] {
        let (code, out, err) = run(&["-c", line]);
        assert_eq!((code, out.as_str()), (0, wanted), "{line}: {err}");
    }
    let (code, out, err) = run(&["-c", "set -e; echo next"]);
    assert_eq!((code, out.as_str()), (0, "next\n"), "{err}");
    assert!(!err.contains("every command in this line failed"), "{err}");
    assert!(err.contains("`set` is a bash builtin"), "{err}");
    let (code, _, err) = run(&["-c", "typo-command-xyz"]);
    assert_eq!(code, 127);
    assert!(!err.contains("bash builtin"), "{err}");
}

#[test]
fn a_program_named_like_a_bash_builtin_still_runs() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("temporary directory");
    let program = dir.path().join("declare");
    std::fs::write(&program, "#!/bin/sh\necho ran\n").expect("write the program");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
        .expect("make it executable");
    let (code, out, err) = run_with_path(&["-c", "declare -a x"], dir.path());
    assert_eq!((code, out.as_str(), err.as_str()), (0, "ran\n", ""));
    // A program that is there and cannot start is not a missing one.
    std::fs::write(&program, "#!/nonexistent/interpreter\n").expect("write the program");
    let (code, _, err) = run_with_path(&["-c", "declare -a x"], dir.path());
    assert_ne!(code, 0);
    assert!(
        err.contains("declare: ") && !err.contains("bash builtin"),
        "{err}"
    );
}

#[test]
fn a_let_line_is_named_instead_of_the_mix_shaped_while() {
    // 2026-10-17: the refusal named the `while` (already Mix) while the
    // lines that sent the program to the shell were `let i = 0` and the
    // bareword `i = $i + 1`. It took three tries to find.
    let program = "let i = 0\nwhile $i < 2\n  print($i)\n  i = $i + 1\nend";
    let (code, out, err) = run(&["-c", program]);
    assert_eq!(code, 2, "stderr={err}");
    assert!(out.is_empty(), "nothing may run: {out}");
    assert!(
        err.contains("line 1: `let i = 0` is not Mix — write `$i = 0`"),
        "{err}"
    );
    assert!(!err.contains("`while` is bash"), "{err}");
}

#[test]
fn a_bareword_assignment_suggests_the_sigil() {
    let (code, _, err) = run(&["-c", "zqx_total = 1"]);
    assert_ne!(code, 0, "stderr={err}");
    assert!(err.contains("write `$zqx_total = "), "{err}");
    // One line: no line number to give.
    assert!(!err.contains("line 1:"), "{err}");
}

#[test]
fn a_bash_assignment_before_a_command_suggests_the_sigil() {
    let (code, out, err) = run(&["-c", "echo first; zqx=5; echo $zqx"]);
    assert_eq!(code, 1, "stderr={err}");
    assert!(out.is_empty(), "nothing may run: {out}");
    assert!(
        err.contains("`zqx=5` is bash, not Mix — write `$zqx = 5`"),
        "{err}"
    );
    let (code, out, err) = run(&["-c", "zqx=5; echo $zqx"]);
    assert_eq!((code, out.as_str()), (1, ""), "stderr={err}");
    assert!(err.contains("write `$zqx = 5`"), "{err}");
    let (code, _, err) = run(&["-c", "echo first\nzqx=world\necho $zqx"]);
    assert_eq!(code, 1, "stderr={err}");
    assert!(err.contains("line 2: `zqx=world`"), "{err}");
    // The form it names runs, and gives the value bash would.
    for (value, expected) in [
        ("5", "5"),
        ("a-b", "a-b"),
        ("'a b'", "a b"),
        ("\"a b\"", "a b"),
        ("\"~/a\"", "~/a"),
        ("\"~\"", "~"),
        ("'~/a'", "~/a"),
        ("$(echo a b)", "a b"),
        ("$(echo hi | tr i o)", "ho"),
        ("", ""),
    ] {
        // A command first: a line that opens with a quoted assignment is
        // read as Mix, and the parser gives its own hint.
        let (_, _, err) = run(&["-c", &format!("echo first; zqx={value}")]);
        let form = err
            .split("write `")
            .nth(1)
            .and_then(|s| s.split('`').next());
        let program = format!("{}\nprint($zqx)", form.expect(&err));
        let (code, out, err) = run(&["-c", &program]);
        assert_eq!(
            (code, out),
            (0, format!("{expected}\n")),
            "{program}: {err}"
        );
    }
    // An environment prefix with a program stays a command.
    let (code, out, err) = run(&["-c", "ZQX=5 printenv ZQX; echo done"]);
    assert_eq!((code, out.as_str()), (0, "5\ndone\n"), "stderr={err}");
}

#[test]
fn bash_case_and_tests_name_the_mix_form_in_a_file_too() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("probe.mix");
    for (source, hint) in [
        (
            "case $x in\n a) echo one ;;\nesac",
            "bash `case`? Write `select $x when",
        ),
        (
            "case foo in a) echo a;; esac",
            "bash `case`? Write `select $x when",
        ),
        ("[[ -z \"a\" ]] && print(1)", "a bash test?"),
        ("if [ -n \"a\" ] then print(1) end", "a bash test?"),
        ("if [  -n \"a\" ] then print(1) end", "a bash test?"),
        ("if [ $x = 1 ] then print(1) end", "a bash test?"),
        ("if [ \"$x\" = \"a\" ] then print(1) end", "a bash test?"),
        ("if [ $x -eq 1 ] then print(1) end", "a bash test?"),
        ("if [ $x -ne 1 ] then print(1) end", "a bash test?"),
        ("if [ $x -lt 5 ] then print(1) end", "a bash test?"),
        ("if [ a -nt b ] then print(1) end", "a bash test?"),
        ("if [\t-n \"a\" ] then print(1) end", "a bash test?"),
    ] {
        std::fs::write(&path, source).unwrap();
        for args in [vec!["-c", source], vec![path.to_str().unwrap()]] {
            let (code, out, err) = run(&args);
            assert_ne!(code, 0, "{source}: {err}");
            assert!(out.is_empty(), "{source}: {out}");
            assert!(err.contains(hint), "{source}: {err}");
            assert!(err.contains("mix man from-bash"), "{source}: {err}");
        }
    }
    // Other words and lists keep their own message.
    std::fs::write(&path, "zqxcase $x").unwrap();
    let (_, _, err) = run(&[path.to_str().unwrap()]);
    assert!(err.contains("shell-style arguments?"), "{err}");
    assert!(!err.contains("bash `case`"), "{err}");
    for source in [
        "$x = [1 2]",
        "$x = [ -1 2 ]",
        "$x = [ 1 - 2 3 ]",
        "$x = [ \"a = b\" 1 ]",
        "$x = [[ 1 2 ], [ 3, 4 ]]",
    ] {
        let (_, _, err) = run(&["-c", source]);
        assert!(err.contains("expected RBracket"), "{source}: {err}");
        assert!(!err.contains("bash test"), "{source}: {err}");
    }
}

#[test]
fn a_keyword_refusal_names_its_line() {
    let (code, out, err) = run(&["-c", "echo a\nfor x in 1; do echo hi; done"]);
    assert_eq!(code, 2, "stderr={err}");
    assert!(!out.contains('a'), "the list must not start: {out}");
    assert!(err.contains("line 2: `for` is bash"), "{err}");
}

#[test]
fn the_text_of_a_bash_heredoc_never_runs() {
    // Quotes, a bash assignment, a keyword or a blank line in the text must
    // not change the refusal: the text belongs to the program, not to Mix.
    for text in [
        "echo THIS RAN",
        "don't\necho THIS RAN",
        "X=1\necho THIS RAN",
        "for x in y\n\necho THIS RAN",
    ] {
        for head in [
            "cat <<'EOF'",
            "true && cat <<EOF | wc -l",
            "cd / && cat <<EOF",
        ] {
            let source = format!("{head}\n{text}\nEOF");
            let (code, out, err) = run(&["-c", &source]);
            assert_eq!(code, 1, "{source}: {err}");
            assert_eq!(out, "", "{source}");
            assert!(err.contains("line 1: `<<` after a program"), "{err}");
            assert!(err.contains("{stdin: TEXT}"), "{err}");
        }
    }
    let (code, _, err) = run(&["-c", "cat <<< hello"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("here-string"), "{err}");
    // A Mix heredoc is a value, and one inside `$(...)` is for the shell.
    for (source, wanted) in [
        ("print(<<EOF\nhi there\nEOF\n)", "hi there\n"),
        ("echo $(cat <<'EOF'\nhi there\nEOF\n)", "hi there\n"),
        ("echo 'a <<EOF b'", "a <<EOF b\n"),
    ] {
        let (code, out, err) = run(&["-c", source]);
        assert_eq!((code, out.as_str()), (0, wanted), "{source}: {err}");
    }
}

#[test]
fn an_unclosed_mix_loop_with_a_semicolon_is_unfinished_input() {
    let source = r#"for $f in glob("/etc/host*") if is_file($f) then print($f); print(len(read_lines($f))) end"#;
    let (code, out, err) = run(&["-c", source]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(err.contains("incomplete input"), "{err}");
    assert!(
        err.contains("missing `end` for `for` opened on line 1"),
        "{err}"
    );
    assert!(err.contains("the last `end` closed the `if`"), "{err}");
    let (code, out, err) = run(&["-c", &format!("{source} end")]);
    assert_eq!(code, 0, "{err}");
    assert!(out.lines().any(|line| line == "/etc/hosts"), "{out}");
    for (source, keyword) in [
        ("for f in a b; do echo $f; done", "for"),
        ("if [ -f x ]; then echo y; fi", "if"),
    ] {
        let (code, out, err) = run(&["-c", source]);
        assert_eq!((code, out.as_str()), (2, ""), "{err}");
        assert!(err.contains(&format!("`{keyword}` is bash")), "{err}");
    }
}

#[test]
fn an_unclosed_loop_names_its_opening_line_and_a_final_if_end() {
    let source = r#"for $f in glob("/etc/host*") if is_file($f) then print($f) end"#;
    let (code, out, err) = run(&["-c", source]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(
        err.contains("missing `end` for `for` opened on line 1"),
        "{err}"
    );
    assert!(err.contains("the last `end` closed the `if`"), "{err}");
    let (code, out, err) = run(&["-c", &format!("{source} end")]);
    assert_eq!(code, 0, "{err}");
    assert!(out.lines().any(|line| line == "/etc/hosts"), "{out}");

    for body in [
        "if true then print($i) end\nprint($i)",
        "for $j in [2] print($j) end",
        "print(if true then 1 else 0 end)",
    ] {
        let source = format!("print(0)\nfor $i in [1]\n{body}");
        let (code, out, err) = run(&["-c", &source]);
        assert_eq!((code, out.as_str()), (1, ""), "{err}");
        assert!(
            err.contains("missing `end` for `for` opened on line 2"),
            "{err}"
        );
        assert!(!err.contains("closed the"), "{err}");
    }
}

#[test]
fn every_unclosed_loop_names_itself_and_its_opening_line() {
    for (head, name) in [
        ("for $i = 1 to 2", "for"),
        ("for each $i in [1]", "for"),
        ("while false", "while"),
        ("loop", "loop"),
        ("on demo.ping", "on"),
    ] {
        let source = format!("print(0)\n{head}\nprint(1)");
        let (code, out, err) = run(&["-c", &source]);
        assert_eq!((code, out.as_str()), (1, ""), "{source}: {err}");
        assert!(
            err.contains(&format!("missing `end` for `{name}` opened on line 2")),
            "{source}: {err}"
        );
    }
    let (code, out, err) = run(&["-c", "print(0)\ntry\nprint(1)"]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(
        err.contains("`try` opened on line 2 needs `catch` or `finally`, then `end`"),
        "{err}"
    );
}

/// `on` at the head of a `-c` source ran as a program, and so did each line
/// of its body.
#[test]
fn a_handler_may_open_a_command_line_source() {
    for source in [
        "on timer.tick\nprint(\"fired\")\nexit()\nend\n$t = timer_once(0.01, \"go\")\nprint(\"armed\")",
        "on timer.tick; print(\"fired\"); exit(); end; $t = timer_once(0.01, \"go\"); print(\"armed\")",
    ] {
        let (code, out, err) = run(&["-c", source]);
        assert_eq!(
            (code, out.as_str()),
            (0, "armed\nfired\n"),
            "{source}: {err}"
        );
    }
}

#[test]
fn an_assignment_followed_by_for_needs_a_separator() {
    let (code, out, err) = run(&["-c", "$x = [1,2] for $i in $x print($i) end"]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(err.contains("put `;` or a newline before `for`"), "{err}");
    for separator in [";", "\n"] {
        let source = format!("$x = [1,2]{separator}for $i in $x print($i) end");
        let (code, out, err) = run(&["-c", &source]);
        assert_eq!((code, out.as_str()), (0, "1\n2\n"), "{err}");
    }
}

#[test]
fn two_print_statements_need_a_separator() {
    let (code, out, err) = run(&["-c", r#"for $i in [1,2] print($i) print("b") end"#]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(err.contains("put `;` or a newline before `print`"), "{err}");
    for separator in [";", "\n"] {
        let source = format!("for $i in [1,2] print($i){separator}print(\"b\") end");
        let (code, out, err) = run(&["-c", &source]);
        assert_eq!((code, out.as_str()), (0, "1\nb\n2\nb\n"), "{err}");
    }
    let (code, out, err) = run(&["-c", r#"print "a" "b""#]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(err.contains("or `print 1, 2` for several"), "{err}");
    for (source, expected) in [("print(1)", "1\n"), ("print 1, 2", "1 2\n")] {
        let (code, out, err) = run(&["-c", source]);
        assert_eq!((code, out.as_str()), (0, expected), "{err}");
    }
}

#[test]
fn bash_last_status_points_to_the_process_status_and_run_argv() {
    let (code, out, err) = run(&["-c", r#"git --version; echo "rc=$?""#]);
    assert_eq!((code, out.as_str()), (2, ""), "{err}");
    assert!(err.contains("`$rc` is empty in this shell list"), "{err}");
    assert!(
        err.contains("`mix -c` exits with the status of its last command"),
        "{err}"
    );
    assert!(
        err.contains(r#"`$r = run_argv(["git", "--version"])`"#),
        "{err}"
    );
    assert!(err.contains("`$r.exit_code`"), "{err}");
    let (code, _, err) = run(&["-c", "git --version; false"]);
    assert_eq!(code, 1, "{err}");
    let (code, out, err) = run(&[
        "-c",
        r#"$r = run_argv(["git", "--version"]); print($r.exit_code)"#,
    ]);
    assert_eq!((code, out.as_str()), (0, "0\n"), "{err}");
}

#[test]
fn stderr_is_also_a_run_argv_field() {
    let (code, _, err) = run(&["-c", r#"print(run_argv_must(["echo","a"]).stderr)"#]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("returns stdout directly"), "{err}");
    assert!(err.contains("`stdout`, `stderr` and `exit_code`"), "{err}");
    let (code, out, err) = run(&["-c", r#"print(len(run_argv(["echo","a"]).stderr))"#]);
    assert_eq!((code, out.as_str()), (0, "0\n"), "{err}");
}

#[test]
fn bash_status_uses_the_previous_simple_command() {
    // Some systems have a directory named /nonexistent.
    let ls_status = format!("{}\n", run(&["-c", "ls /nonexistent"]).0);
    for (source, argv, expected) in [
        (r#"true; echo "rc=$?""#, r#"["true"]"#, "0\n"),
        (
            "ls /nonexistent; echo $?",
            r#"["ls", "/nonexistent"]"#,
            ls_status.as_str(),
        ),
        ("echo 'a b'; echo $?", r#"["echo", "a b"]"#, "0\n"),
        ("echo a | sort; echo $?", "$argv", "0\n"),
        ("cd /; echo $?", "$argv", "0\n"),
        ("zqxfoo; echo $?", "$argv", "0\n"),
        ("false && true; echo $?", "$argv", "0\n"),
    ] {
        let (code, _, err) = run(&["-c", source]);
        assert_eq!(code, 2, "{err}");
        let form = format!("$r = run_argv({argv})");
        assert!(err.contains(&form) && !err.contains("git"), "{err}");
        let fix = format!(r#"$argv = ["true"]; {form}; print($r.exit_code)"#);
        let (code, out, err) = run(&["-c", &fix]);
        assert_eq!((code, out.as_str()), (0, expected), "{err}");
    }
}

#[test]
fn a_bash_word_list_with_a_sigil_shows_a_mix_list() {
    let (code, _, err) = run(&["-c", "for $f in a b; do echo $f; done"]);
    assert_eq!(code, 2, "{err}");
    let header = r#"for $f in ["a", "b"]"#;
    assert!(
        err.contains("`for` is bash") && err.contains(&format!("`{header} … end`")),
        "{err}"
    );
    let (code, out, err) = run(&["-c", &format!("{header}; print($f); end")]);
    assert_eq!((code, out.as_str()), (0, "a\nb\n"), "{err}");
}

#[test]
fn two_process_substitutions_need_files() {
    let (code, _, err) = run(&["-c", "comm <(sort a) <(sort b)"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("process substitution. Use a file"), "{err}");
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("sorted");
    let source = format!("echo a | sort > '{0}'; comm '{0}' '{0}'", file.display());
    let (code, _, err) = run(&["-c", &source]);
    assert_eq!(code, 0, "{err}");
}

#[test]
fn process_substitution_with_an_unknown_program_is_still_bash() {
    for (source, hint) in [
        (
            "nosuchprog <(sort /etc/hosts) <(sort /etc/hostname)",
            "Use a file",
        ),
        ("nosuchprog <(sort -u /etc/hosts)", "Use a pipe"),
        ("nosuchprog <(sort -k 1 /etc/hosts)", "Use a pipe"),
        ("no-such-prog <(sort /etc/hosts)", "Use a pipe"),
        ("no.such <(sort /etc/hosts)", "Use a pipe"),
        ("bin/nosuch <(sort /etc/hosts)", "Use a pipe"),
        ("_nosuch <(_sort /etc/hosts)", "Use a pipe"),
    ] {
        let (code, _, err) = run(&["-c", source]);
        assert_eq!(code, 2, "{source}: {err}");
        assert!(
            err.contains(&format!("process substitution. {hint}")),
            "{err}"
        );
    }
    for source in [
        "$x = 1; $x < (2)",
        "zqxfoo < (b)",
        "zqxfoo <(b)",
        r#"zqxfoo <(b .. "x /y")"#,
        r#"zqxfoo <(data_encode(len("ab") /2))"#,
        "$x = 1; if $x <(2) then end",
    ] {
        let (code, _, err) = run(&["-c", source]);
        assert_eq!(code, 0, "{source}: {err}");
    }
}

fn check_missing_end(block: &str, name: &str) {
    let source = format!("print(0)\n{block}");
    let tokens = mix::lexer::Lexer::new(&source).tokenize().unwrap();
    let error = mix::parser::Parser::new(tokens, &source)
        .parse_program()
        .unwrap_err();
    assert!(error.is_incomplete_input(), "{error}");
    let (code, _, err) = run(&["-c", &source]);
    assert_eq!(code, 1, "{err}");
    assert!(
        err.contains(&format!("missing `end` for `{name}` opened on line 2")),
        "{err}"
    );
    let (code, _, err) = run(&["-c", &format!("{source}\nend")]);
    assert_eq!(code, 0, "{source}: {err}");
}

#[test]
fn try_with_a_handler_still_needs_end() {
    for handler in ["catch $e", "finally"] {
        check_missing_end(&format!("try\nprint(1)\n{handler}\nprint(2)"), "try");
    }
}

#[test]
fn unclosed_blocks_name_the_original_opener() {
    for (block, name) in [
        ("if true then", "if"),
        ("if true then\nelif false then\nelse", "if"),
        ("fn f()", "fn"),
        ("function f()", "function"),
        ("select 1\nwhen 1 then", "select"),
        (r#"address "a""#, "address"),
        ("provide {}", "provide"),
    ] {
        check_missing_end(block, name);
    }
}

#[test]
fn continued_input_reports_physical_lines() {
    // Splicing can join two halves of a single token.
    let (code, out, err) = run(&["-c", "$a = 1\\\n2\nprint($a)"]);
    assert_eq!((code, out.as_str()), (0, "12\n"), "{err}");
    for (last, kind) in [
        ("print($nope)", "Runtime"),
        ("print(1 2)", "Parse"),
        ("print(1 ` 2)", "Lexer"),
    ] {
        for (first, line) in [
            ("$a = 1 + \\\n2\n", 3),
            ("\n\n", 3),
            ("\n$a = 1 + \\\n2\n", 4),
        ] {
            let (code, _, err) = run(&["-c", &format!("{first}{last}")]);
            assert_eq!(code, 1, "{err}");
            assert!(
                err.contains(&format!("{kind} error at line {line}")),
                "{err}"
            );
            if kind == "Runtime" {
                assert!(err.contains(&format!("{line} | {last}")), "{err}");
            }
        }
    }
}

#[test]
fn sourced_mixed_file_names_the_block_and_file_line() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mixed.mix");
    let source = format!("source '{}'", path.display());
    let block = "for $i in [1]\n  print($i)";
    std::fs::write(&path, format!("echo hello\n{block}\n")).unwrap();
    let (code, _, err) = run(&["-c", &source]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("source: line 2:"), "{err}");
    assert!(err.contains("missing `end` for `for`"), "{err}");
    assert!(!err.contains("opened on line 1"), "{err}");
    assert!(err.contains("must live in a pure-Mix file"), "{err}");
    std::fs::write(&path, format!("{block}\nend\n")).unwrap();
    let (code, out, err) = run(&["-c", &source]);
    assert_eq!((code, out.as_str()), (0, "1\n"), "{err}");
}

#[test]
fn index_suggests_index_of_in_subject_first_order() {
    let (code, out, err) = run(&["-c", r#"print(index("abc", "b"))"#]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(
        err.contains("did you mean 'index_of'? (haystack, needle)"),
        "{err}"
    );
    let (code, out, err) = run(&["-c", r#"print(index_of("abc", "b"))"#]);
    assert_eq!((code, out.as_str()), (0, "1\n"), "{err}");
}

#[test]
fn run_argv_must_field_access_explains_the_return_value() {
    let (code, out, err) = run(&["-c", r#"print(run_argv_must(["echo","a"]).stdout)"#]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(
        err.contains(
            "`run_argv_must` returns stdout directly. For a map with `stdout`, `stderr` and `exit_code`, \
             use `run_argv`."
        ),
        "{err}"
    );
    let (code, out, err) = run(&["-c", r#"print(trim(run_argv_must(["echo","a"])))"#]);
    assert_eq!((code, out.as_str()), (0, "a\n"), "{err}");
    let (code, out, err) = run(&[
        "-c",
        r#"$r = run_argv(["echo","a"]); print trim($r.stdout), $r.exit_code"#,
    ]);
    assert_eq!((code, out.as_str()), (0, "a 0\n"), "{err}");
}

#[test]
fn bash_tests_and_process_substitution_point_to_runnable_forms() {
    let (code, out, err) = run(&["-c", "[[ -f /etc/hosts ]] && echo yes"]);
    let (sub_code, sub_out, sub_err) = run(&["-c", "sort -u <(echo a)"]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(
        err.contains("`[[ … ]]` is bash")
            && err.contains(r#"`if is_file("/etc/hosts") then print("yes") end`"#)
            && err.contains("`test -f /etc/hosts && echo yes`")
            && sub_code == 2
            && sub_out.is_empty()
            && sub_err.contains("`<(…)` is bash process substitution")
            && sub_err.contains("`echo a | sort -u`")
            && sub_err.contains("or use a file"),
        "[[ … ]]: {err}\n<(…): ({sub_code}, {sub_out:?}) {sub_err}"
    );
    for (source, expected) in [
        (r#"if is_file("/etc/hosts") then print("yes") end"#, "yes\n"),
        ("test -f /etc/hosts && echo yes", "yes\n"),
        ("echo a | sort -u", "a\n"),
    ] {
        let (code, out, err) = run(&["-c", source]);
        assert_eq!((code, out.as_str()), (0, expected), "{source}: {err}");
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input");
    std::fs::write(&path, "a\na\n").unwrap();
    let (code, out, err) = run(&["-c", &format!("sort -u '{}'", path.display())]);
    assert_eq!((code, out.as_str()), (0, "a\n"), "{err}");
    let (code, out, err) = run(&["-c", "echo START; sort -u <(echo a)"]);
    assert_eq!((code, out.as_str()), (2, ""), "{err}");
    for (source, expected) in [
        (r#"echo '<(echo a)'"#, "<(echo a)\n"),
        (r#"echo "a <(b)""#, "a <(b)\n"),
        (r#"echo "a\" <(b)""#, "a\" <(b)\n"),
        (r"echo \<\(b\)", "<(b)\n"),
    ] {
        let (code, out, err) = run(&["-c", source]);
        assert_eq!((code, out.as_str()), (0, expected), "{source}: {err}");
    }
}
