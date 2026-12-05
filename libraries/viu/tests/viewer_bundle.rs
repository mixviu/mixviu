// SPDX-License-Identifier: MIT OR Apache-2.0
use std::sync::{Arc, mpsc};
use std::time::Duration;

#[test]
fn viewer_loads_and_routes_bus_actions() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/viewer");
    let bundle = viu::bundle::Bundle::load(&root, &[]).unwrap();
    let scene = bundle.scene.clone();
    let (tx, rx) = mpsc::channel();
    let mut runtime = viu::runtime::Runtime::with_services(
        4,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        None,
        viu::runtime::Services::default(),
    );
    runtime.load(bundle.program).unwrap();
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let done = runtime.try_completion().unwrap();
    assert!(done.error.is_none(), "{:?} {}", done.error, done.stderr);
    viu::gold_frame::mount(&scene, done.model.unwrap()).unwrap();
    for (command, body, expected) in [
        ("viewer.actions", "{}", 0),
        ("viewer.execute", r#"{"id":"actual"}"#, 0),
        (
            "viewer.execute",
            r#"{"id":"zoom","params":{"factor":0}}"#,
            10,
        ),
        ("viewer.open", r#"{"path":"relative.png"}"#, 10),
    ] {
        let seq = runtime
            .event_with_body(command.into(), body.into(), Default::default())
            .unwrap();
        loop {
            rx.recv_timeout(Duration::from_secs(5)).unwrap();
            if let Some(done) = runtime.try_completion() {
                assert!(
                    done.error.is_none(),
                    "{command}: {:?} {}",
                    done.error,
                    done.stderr
                );
                if done.sequence == seq {
                    assert_eq!(done.reply.unwrap().rc, expected);
                    break;
                }
            }
        }
    }
}
