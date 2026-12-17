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
    assert!(stderr.contains("mix-static"));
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
        assert_eq!(embedded, file);
        assert!(!root.join("var").exists());
    }
}
