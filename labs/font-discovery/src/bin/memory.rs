// SPDX-License-Identifier: MIT OR Apache-2.0
use font_discovery_lab::*;
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
    sync::Arc,
};
fn snapshot() -> String {
    ["/proc/self/status", "/proc/self/smaps_rollup"]
        .iter()
        .flat_map(|path| {
            std::fs::read_to_string(path)
                .unwrap()
                .lines()
                .filter(|l| {
                    ["VmRSS:", "VmHWM:", "Pss:"]
                        .iter()
                        .any(|p| l.starts_with(p))
                })
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>()
        .join(" ")
}
fn main() {
    if std::env::args().nth(1).as_deref() == Some("child") {
        let eager = std::env::args().nth(2).as_deref() == Some("eager");
        let cat = Arc::new(
            discover(
                1,
                directories(None),
                Policy {
                    role: Role::Ui,
                    language: "ja".into(),
                    primary: "Noto Sans".into(),
                    mono: "Noto Sans Mono".into(),
                    eager,
                },
                Caps::default(),
            )
            .recv()
            .unwrap(),
        );
        assert!(cat.han().is_some());
        let c = cat.clone();
        let _cosmic = std::thread::spawn(move || c.cosmic()).join().unwrap();
        let ctx = egui::Context::default();
        ctx.set_fonts(egui::FontDefinitions::empty());
        ctx.set_font_providers(vec![Arc::new(Provider(cat))]);
        let _out = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.label("Files 日本語 骨 한국어 हिन्दी ภาษาไทย العربية 👨");
        });
        println!("READY");
        std::io::stdout().flush().unwrap();
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
        println!("pid={} {}", std::process::id(), snapshot());
        std::io::stdout().flush().unwrap();
        line.clear();
        std::io::stdin().read_line(&mut line).unwrap();
        return;
    }
    println!(
        "build_sha={} argv={:?}",
        env!("FONT_LAB_SHA"),
        std::env::args().collect::<Vec<_>>()
    );
    for variant in ["eager", "lazy"] {
        for count in [1, 3] {
            let mut children = Vec::new();
            for _ in 0..count {
                let mut child = Command::new(std::env::current_exe().unwrap())
                    .args(["child", variant])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap();
                let mut reader = BufReader::new(child.stdout.take().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line.trim(), "READY");
                children.push((child, reader));
            }
            // Every child remains alive with the same font workload throughout
            // all measurements, so Pss reflects the simultaneous sharers.
            for (child, _) in &mut children {
                writeln!(child.stdin.as_mut().unwrap(), "measure").unwrap();
            }
            for (_, reader) in &mut children {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                println!("memory variant={variant} processes={count} {line}");
            }
            for (mut child, _) in children {
                writeln!(child.stdin.as_mut().unwrap(), "exit").unwrap();
                assert!(child.wait().unwrap().success());
            }
        }
    }
}
