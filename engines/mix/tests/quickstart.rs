// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::process::Command;

#[cfg(not(feature = "quickstart"))]
#[test]
fn try_points_to_the_bootstrap_and_script() {
    let output = Command::new(env!("CARGO_BIN_EXE_mix"))
        .args(["try", "--help"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(stderr.lines().count(), 1);
    assert!(stderr.contains("mixit"));
    assert!(stderr.contains("share/quickstart/try-mixviu.mix"));
}

#[cfg(feature = "quickstart")]
#[test]
fn try_runs_the_embedded_help_and_dry_run() {
    let fixture = tempfile::tempdir_in("/tmp").unwrap();
    let root = fixture.path();
    std::fs::create_dir_all(root.join("etc")).unwrap();
    std::fs::create_dir_all(root.join("sys/class/tty/tty0")).unwrap();
    std::fs::write(root.join("etc/os-release"), "ID=debian\nVERSION_ID=13\n").unwrap();
    std::fs::write(root.join("sys/class/tty/tty0/active"), "tty1\n").unwrap();
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let script = repo.join("share/quickstart/try-mixviu.mix");

    for (args, expected) in [
        (vec!["--help"], "--scale N"),
        (
            vec!["--dry-run", "--test-root", root.to_str().unwrap()],
            "Dry run: no changes made",
        ),
    ] {
        let run = |entry: &std::path::Path| {
            Command::new(env!("CARGO_BIN_EXE_mix"))
                .arg(entry)
                .args(&args)
                .current_dir(root)
                .output()
                .unwrap()
        };
        let embedded = run(std::path::Path::new("try"));
        let file = run(&script);
        assert!(embedded.status.success(), "{embedded:?}");
        assert!(String::from_utf8_lossy(&embedded.stdout).contains(expected));
        assert_eq!(embedded.status, file.status);
        if args[0] == "--help" {
            // Run as a file, `--help` draws a warning that mix flags go before
            // the script. Nothing after `mixit try` can be a mix flag.
            assert!(embedded.stderr.is_empty(), "{embedded:?}");
            let warning = String::from_utf8_lossy(&file.stderr);
            assert!(warning.contains("'--help' after the source"), "{warning}");
        } else {
            assert_eq!(embedded.stderr, file.stderr);
        }
        let embedded_stdout = String::from_utf8(embedded.stdout).unwrap();
        let file_stdout = String::from_utf8(file.stdout).unwrap();
        if args[0] == "--help" {
            let options = embedded_stdout.strip_prefix("sudo ./mixit try ").unwrap();
            assert_eq!(
                file_stdout.strip_prefix("sudo ./mixit try-mixviu.mix "),
                Some(options)
            );
        } else {
            let file_hint = "To set a scale, run sudo ./mixit try-mixviu.mix --version ";
            let embedded_hint = "To set a scale, run sudo ./mixit try --version ";
            assert!(file_stdout.contains(file_hint));
            assert_eq!(
                embedded_stdout,
                file_stdout.replacen(file_hint, embedded_hint, 1)
            );
        }
        assert!(!root.join("var").exists());
    }
}

#[cfg(feature = "quickstart")]
#[test]
fn try_help_skips_the_configured_prelude_when_requested() {
    let etc = tempfile::tempdir().unwrap();
    std::fs::write(
        etc.path().join("prelude.mix"),
        "print(\"prelude loaded\")\n",
    )
    .unwrap();
    let run = |flags: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_mix"))
            .args(flags)
            .args(["try", "--help"])
            .env("MIX_ETC", etc.path())
            .output()
            .unwrap()
    };

    let with_prelude = run(&[]);
    assert!(with_prelude.status.success(), "{with_prelude:?}");
    let with_prelude = String::from_utf8(with_prelude.stdout).unwrap();
    let help = with_prelude.strip_prefix("prelude loaded\n").unwrap();
    assert!(help.starts_with("sudo ./mixit try "));

    let without_prelude = run(&["--no-prelude"]);
    assert!(without_prelude.status.success(), "{without_prelude:?}");
    assert_eq!(without_prelude.stdout, help.as_bytes());
}
