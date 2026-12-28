// SPDX-License-Identifier: MIT OR Apache-2.0
use serde_json::json;
use std::{
    path::Path,
    sync::{Arc, mpsc},
    time::Duration,
};
use viu::runtime::{Completion, Runtime};

fn next(runtime: &Runtime, wakes: &mpsc::Receiver<()>) -> Completion {
    wakes.recv_timeout(Duration::from_secs(10)).unwrap();
    runtime.try_completion().unwrap()
}

#[test]
fn screenshot_mix_controller_mounts_and_keeps_read_surfaces_available() {
    let dir = tempfile::tempdir().unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/screenshot");
    let bundle = viu::bundle::Bundle::load(
        &root,
        &[
            "comp-test".into(),
            dir.path().join("saved").to_string_lossy().into(),
            dir.path().join("raw").to_string_lossy().into(),
        ],
    )
    .unwrap();
    assert!(bundle.manifest.native_debug);
    let (tx, rx) = mpsc::channel();
    let mut runtime = Runtime::new(
        8,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        None,
    );
    runtime.load(bundle.program).unwrap();
    let loaded = next(&runtime, &rx);
    assert!(loaded.error.is_none(), "{:?}", loaded.error);
    let model = loaded.model.expect("initial model");
    viu::gold_frame::mount(&bundle.scene, model).unwrap();
    for (command, args) in [
        ("screenshot.ping", json!({})),
        ("screenshot.info", json!({})),
        ("screenshot.actions", json!({})),
        ("screenshot.execute", json!({"id":"annotate.colour.green"})),
        ("screenshot.select", json!({"mode":"screen"})),
        ("screenshot.theme", json!({"mode":"light"})),
        ("screenshot.dialog", json!({"open":"about"})),
        ("screenshot.dialog", json!({"answer":"done"})),
    ] {
        runtime.event(command.into(), args).unwrap();
        let done = next(&runtime, &rx);
        assert!(done.error.is_none(), "{command}: {:?}", done.error);
        let reply = done.reply.expect(command);
        assert_eq!(reply.rc, 0, "{command}: {}", reply.body);
    }
    runtime
        .event(
            "screenshot.theme".into(),
            json!({"scheme":"invalid","mode":"dark"}),
        )
        .unwrap();
    let refused = next(&runtime, &rx).reply.unwrap();
    assert_eq!(refused.rc, 10);
    runtime.event("screenshot.theme".into(), json!({})).unwrap();
    assert_eq!(next(&runtime, &rx).reply.unwrap().body["mode"], "light");
}

/// The command line viud uses for Print Screen starts a capture on viud's own
/// compositor, and an open window never captures for another one.
#[test]
fn screenshot_command_line_starts_a_capture() {
    // The app keeps and prunes captures under its state folder: use a temporary one.
    if std::env::var_os("SCREENSHOT_LAUNCH_CHILD").is_none() {
        let home = tempfile::tempdir().unwrap();
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "screenshot_command_line_starts_a_capture",
                    "--nocapture"
                ])
                .env("SCREENSHOT_LAUNCH_CHILD", "1")
                .env("MIX_APP_HOME", home.path())
                .env("MIX_SCREENSHOTS_DIR", home.path().join("saved"))
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/screenshot");
    let load = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        viu::launch::load(&root, &args).unwrap()
    };
    let print = load(&["--comp", "comp-test", "--capture", "screen"]);
    assert_eq!(print.launch["comp"], "comp-test");
    assert_eq!(print.manifest.service, "screenshot-comp-test");
    assert_eq!(
        print.launch["activation"],
        json!([{"command":"screenshot.take","body":{"mode":"screen","comp":"comp-test"}}])
    );
    assert_eq!(
        load(&["--comp", "comp", "--capture", "screen"])
            .manifest
            .service,
        "screenshot"
    );
    let own = load(&["--", "comp-test", "/tmp/saved", "/tmp/raw"]);
    assert_eq!(own.manifest.service, "screenshot-comp-test");
    assert_eq!(
        own.launch["args"].as_array().unwrap()[2..],
        ["comp-test", "/tmp/saved", "/tmp/raw"]
    );

    // The capture's job has no Bus here, and the app is never given its result.
    let mut jobs = viu::jobs::Jobs::new(1, Arc::new(|| {}));
    let (tx, rx) = mpsc::channel();
    let mut runtime = Runtime::new(
        9,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        Some(jobs.backend(None)),
    );
    runtime.load(print.program).unwrap();
    // Starting a job waits for its host, for at most five seconds.
    let loaded = loop {
        jobs.poll();
        if rx.recv_timeout(Duration::from_millis(10)).is_ok() {
            break runtime.try_completion().unwrap();
        }
    };
    assert!(loaded.error.is_none(), "{:?}", loaded.error);
    runtime.event("screenshot.info".into(), json!({})).unwrap();
    let info = next(&runtime, &rx).reply.unwrap();
    assert_eq!(info.body["comp"], "comp-test");
    assert_eq!(info.body["job"], "capture");
    runtime
        .event(
            "screenshot.take".into(),
            json!({"mode":"screen","comp":"comp-other"}),
        )
        .unwrap();
    let refused = next(&runtime, &rx).reply.unwrap();
    assert_ne!(refused.rc, 0);
    assert!(refused.body.to_string().contains("comp-other"));
}
