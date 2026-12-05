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

#[test]
fn viewer_job_keeps_original_pixels_and_reports_bad_images() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/viewer");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wide.png");
    image::RgbaImage::new(4000, 1).save(&path).unwrap();
    let (tx, rx) = mpsc::channel();
    let rasters = viu::raster::Rasters::default();
    let mut runtime = viu::runtime::Runtime::with_services(
        4,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        None,
        viu::runtime::Services {
            rasters: Some(rasters.clone()),
            ..Default::default()
        },
    );
    runtime
        .load(viu::runtime::Program {
            path: root.join("job.mix"),
            source: std::fs::read_to_string(root.join("job.mix")).unwrap(),
            scene: "viewer".into(),
            citizen: "viewer".into(),
        })
        .unwrap();
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(runtime.try_completion().unwrap().error.is_none());
    for valid in [true, false] {
        if !valid {
            std::fs::write(&path, b"broken PNG").unwrap();
        }
        let seq = runtime
            .event_with_body(
                "job.run".into(),
                serde_json::json!({"path":path}).to_string(),
                Default::default(),
            )
            .unwrap();
        loop {
            rx.recv_timeout(Duration::from_secs(5)).unwrap();
            if let Some(done) = runtime.try_completion() {
                assert!(done.error.is_none(), "{:?}", done.error);
                if done.sequence != seq {
                    continue;
                }
                let reply = done.reply.unwrap();
                assert_eq!(reply.rc, 0);
                if valid {
                    assert_eq!(reply.body["image"]["size"], serde_json::json!([4000, 1]));
                    assert_eq!(reply.body["image"]["format"], "Png");
                    rasters.release(reply.body["image"]["handle"].as_str().unwrap());
                } else {
                    assert!(reply.body["image"].is_null());
                    assert!(!reply.body["message"].as_str().unwrap().is_empty());
                }
                break;
            }
        }
    }
}
