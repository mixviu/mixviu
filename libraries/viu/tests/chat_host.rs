// SPDX-License-Identifier: MIT OR Apache-2.0
//! The moved Chat checks against the actual native owner, Jobs and private Bus.
#![cfg(feature = "test-support")]
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use viu::{app_host::test_support::Harness, bundle::Bundle};

#[test]
fn chat_on_real_native_host() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    if std::env::var("CHAT_NATIVE_CHILD").as_deref() != Ok("1") {
        let output = std::process::Command::new(
            std::env::var("MIX_TEST_MIX_EXE")
                .unwrap_or_else(|_| root.join("target/debug/mix").to_string_lossy().into_owned()),
        )
        .arg(root.join("apps/chat/tests/chat_test.mix"))
        .env("CHAT_NATIVE_CHILD", "1")
        // This path includes the real owner's painted frames and runs in
        // the Rust pool. The standalone Mix path still enforces five seconds.
        .env("CHAT_TEST_POOL", "1")
        .env("MIX_TEST_CHAT_HOST_EXE", std::env::current_exe().unwrap())
        .output()
        .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        print!("{}", String::from_utf8_lossy(&output.stdout));
        return;
    }
    let dir = PathBuf::from(std::env::var_os("CHAT_FIXTURE_DIR").unwrap());
    let mut bundle = Bundle::load(&root.join("apps/chat"), &[]).unwrap();
    bundle.manifest.bus_url = Some(std::env::var("MIX_NODED_URL").unwrap());
    bundle.manifest.saved_version = None;
    let mut host = Harness::new(bundle);
    let start = Instant::now();
    let mut previous = serde_json::Value::Null;
    loop {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "Chat fixture did not stop"
        );
        let focus = std::fs::read_to_string(dir.join("focus.json"))
            .unwrap_or_else(|_| "{\"focused\":false}".into());
        let focused = serde_json::from_str::<serde_json::Value>(&focus).unwrap()["focused"] == true;
        host.ctx.input_mut(|input| {
            let viewport = input
                .raw
                .viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap();
            viewport.focused = Some(focused);
            viewport.minimized = Some(!focused);
        });
        host.pump();
        assert!(host.error().is_empty(), "{}", host.error());
        if host.ready() {
            host.draw();
            let model = host.state()["model"].clone();
            if model != previous {
                std::fs::write(dir.join("owner.next"), serde_json::to_vec(&model).unwrap())
                    .unwrap();
                std::fs::rename(dir.join("owner.next"), dir.join("owner.json")).unwrap();
                previous = model;
            }
        }
        std::fs::write(dir.join("focus-applied"), focus).unwrap();
        if dir.join("stop").exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}
