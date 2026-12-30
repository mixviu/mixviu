// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Schema 3 function metadata must survive CLI aggregation and data rendering.

use std::process::Command;

#[test]
fn schema_three_functions_are_attributed_without_execution() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("context.mix");
    let data = dir.path().join("settings.conf.mix");
    let broken = dir.path().join("broken.mix");
    let sentinel = dir.path().join("must-not-exist");
    std::fs::write(
        &source,
        format!(
            "fn esc($x) = $x\nwrite_file({:?}, \"ran\")\n$quoted = 'fn forged() end'\n",
            sentinel.to_str().unwrap()
        ),
    )
    .unwrap();
    std::fs::write(&data, "name: \"demo\"\n").unwrap();
    std::fs::write(&broken, "fn broken(\n").unwrap();
    for format in ["--json", "--data"] {
        let out = Command::new(env!("CARGO_BIN_EXE_mix"))
            .args(["lint", format])
            .args([&source, &data, &broken])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        let text = String::from_utf8(out.stdout).unwrap();
        let report: serde_json::Value = if format == "--json" {
            serde_json::from_str(&text).unwrap()
        } else {
            mix::from_value(&mix::parse_data(&text).unwrap()).unwrap()
        };
        // Strict data has one numeric type (f64), unlike JSON's integer type.
        assert_eq!(report["schema_version"].as_f64(), Some(3.0));
        let functions = report["functions"].as_array().unwrap();
        assert_eq!(functions.len(), 1);
        assert_eq!(functions[0]["name"], "esc");
        assert_eq!(functions[0]["file"], source.to_str().unwrap());
        assert_eq!(functions[0]["line"].as_f64(), Some(1.0));
        assert!(report.get("needs").is_none(), "only with --needs");
        for key in [
            "tool",
            "mix_version",
            "files",
            "strict_data_files",
            "diagnostics",
            "capabilities",
            "handlers",
            "summary",
        ] {
            assert!(report.get(key).is_some(), "missing existing key {key}");
        }
        assert!(!sentinel.exists());
    }
}

#[test]
fn needs_lists_each_function_above_the_report() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("core.mix"),
        "fn go($a)\n  return run_argv($a)\nend\n",
    )
    .unwrap();
    let source = "-- lint: needs bus\n$core = require(\"core.mix\")\nfn title($t) = upper($t)\non notes.save\n  $core.go([\"ls\"])\n  reply(0, \"ok\")\nend\nfn tell($visit) = $visit()\n";
    std::fs::write(dir.path().join("notes.mix"), source).unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_mix"))
            .arg("lint")
            .args(args)
            .arg("notes.mix")
            .current_dir(dir.path())
            .output()
            .unwrap();
        (out.status.code(), String::from_utf8(out.stdout).unwrap())
    };
    let (code, text) = run(&["--needs"]);
    assert_eq!(code, Some(0), "{text}");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[..4],
        [
            "notes.mix:2: top level: none",
            "notes.mix:3: fn title: none",
            "notes.mix:4: on notes.save: process via $core.go (5) > run_argv (core.mix:2); bus via reply (6)",
            "notes.mix:8: fn tell: none | unknown via $visit (8)",
        ]
    );
    assert!(
        text.contains("notes.mix:4: MIX-W2320 warning: on notes.save reaches process"),
        "{text}"
    );
    let (code, text) = run(&["--deny-warnings"]);
    assert_eq!(code, Some(1), "{text}");
    assert!(!text.contains("fn title"), "only --needs lists: {text}");
    for format in ["--json", "--data"] {
        let (_, text) = run(&[format]);
        assert!(!text.contains("top-level"), "{text}");
        let (_, text) = run(&[format, "--needs"]);
        assert!(text.contains("top-level"), "{text}");
    }
    let (_, text) = run(&["--json", "--needs"]);
    let report: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(report["schema_version"], 3);
    assert_eq!(report["needs"][0]["kind"], "top-level");
    let handler = &report["needs"][2];
    assert_eq!(handler["kind"], "handler");
    assert_eq!(handler["classes"][0]["class"], "process");
    assert_eq!(
        handler["classes"][0]["path"],
        serde_json::json!(["$core.go (5)", "run_argv (core.mix:2)"])
    );
    assert!(report["needs"][3]["unknown"]["why"].is_string());
}
