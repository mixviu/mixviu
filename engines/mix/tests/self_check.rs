// SPDX-License-Identifier: MIT OR Apache-2.0
//! `mix self check` checks the files a shell starts with, needs no source
//! tree, and says in its exit code whether they are good.

use std::path::Path;
use std::process::{Command, Output};

/// Runs in the empty home, so nothing is found by way of the working folder.
fn mix(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mix"))
        .args(args)
        .current_dir(home)
        .env("HOME", home)
        .env("MIX_STATS", "off")
        .env_remove("MIX_ROOT")
        .env_remove("MIX_ETC")
        .env_remove("MIX_SRC")
        .env_remove("MIX_ENGINE_HANDOFF")
        .output()
        .expect("run mix")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn a_fresh_install_passes_and_a_broken_rc_file_does_not() {
    let home = tempfile::tempdir().unwrap();
    let rc = home.path().join(".mixrc");

    let out = mix(home.path(), &["self", "check"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        "~/.mixrc: skipped (no such file)\nbuilt-in prelude: OK\n"
    );

    std::fs::write(&rc, "$a = 1\n").unwrap();
    let out = mix(home.path(), &["self", "check"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout(&out), "~/.mixrc: OK\nbuilt-in prelude: OK\n");

    // A shell line that goes on in the next one, as the shell loads it.
    std::fs::write(&rc, "$a = 1\n/bin/echo ok \\\n  | /bin/cat\n").unwrap();
    let out = mix(home.path(), &["self", "check"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).starts_with("~/.mixrc: OK (mixed shell+Mix)\n"));

    // The prelude is still checked after a bad rc file.
    std::fs::write(&rc, "function f()\n").unwrap();
    let out = mix(home.path(), &["self", "check"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "built-in prelude: OK\n");
    assert!(
        stderr(&out).contains("~/.mixrc: Parse error"),
        "{}",
        stderr(&out)
    );
}

/// To Mix, `--all \` is a comment, so these files are valid Mix; the loader
/// runs them as shell lines.
#[test]
fn a_shell_line_that_goes_on_is_checked_as_the_loader_reads_it() {
    let home = tempfile::tempdir().unwrap();
    let rc = home.path().join(".mixrc");
    std::fs::write(&rc, "echo --all \\\nb\n").unwrap();
    let out = mix(home.path(), &["self", "check"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).contains("~/.mixrc: OK (mixed shell+Mix)\n"));

    std::fs::write(&rc, "echo --all \\\n").unwrap();
    let out = mix(home.path(), &["self", "check"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("line 1: the last line ends in a `\\`"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn an_rc_file_that_cannot_be_reached_is_not_a_missing_one() {
    let home = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(".mixrc", home.path().join(".mixrc")).unwrap();
    let out = mix(home.path(), &["self", "check"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "built-in prelude: OK\n");
    assert!(stderr(&out).starts_with("~/.mixrc: "), "{}", stderr(&out));
}

#[test]
fn an_override_is_the_prelude_that_is_checked_and_named() {
    let home = tempfile::tempdir().unwrap();
    let etc = home.path().join(".config/mix");
    std::fs::create_dir_all(&etc).unwrap();
    let prelude = etc.join("prelude.mix");

    let out = mix(home.path(), &["config"]);
    assert!(
        stdout(&out).contains("prelude:  built-in prelude\n"),
        "{}",
        stdout(&out)
    );

    // Checked, not run: the text is not printed.
    std::fs::write(&prelude, "print(\"prelude ran\")\n").unwrap();
    let out = mix(home.path(), &["self", "check"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        format!(
            "~/.mixrc: skipped (no such file)\n{}: OK\n",
            prelude.display()
        )
    );
    let out = mix(home.path(), &["config"]);
    assert!(
        stdout(&out).contains(&format!("prelude:  {}\n", prelude.display())),
        "{}",
        stdout(&out)
    );

    std::fs::write(&prelude, "function twice($x)\n").unwrap();
    let out = mix(home.path(), &["self", "check"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "~/.mixrc: skipped (no such file)\n");
    // It has no say in the check of another file.
    let good = home.path().join("good.mix");
    std::fs::write(&good, "print(1)\n").unwrap();
    let checked = mix(home.path(), &["check", good.to_str().unwrap()]);
    assert_eq!(checked.status.code(), Some(0), "{}", stderr(&checked));
    let error = format!("{}: Parse error", prelude.display());
    assert!(stderr(&out).starts_with(&error), "{}", stderr(&out));
}

#[test]
fn an_unknown_self_command_exits_1() {
    let home = tempfile::tempdir().unwrap();
    let out = mix(home.path(), &["self", "chekc"]);
    assert_eq!(out.status.code(), Some(1));
}
