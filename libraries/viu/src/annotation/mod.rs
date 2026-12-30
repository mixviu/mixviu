// SPDX-License-Identifier: MIT OR Apache-2.0
//! Reusable raster documents. Mix owns tools, operations, dialogs and storage policy.
pub mod document;
pub mod paint;
pub mod viewport;

use document::{Crop, Document, Point, Shape};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(Clone, Default)]
pub struct Documents(Arc<Mutex<BTreeMap<String, Document>>>);
static NEXT_DOCUMENT: AtomicU64 = AtomicU64::new(1);

#[test]
fn private_preview_and_normal_save_modes_at_publication() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.png");
    image::RgbaImage::new(2, 2).save(&input).unwrap();
    let docs = Documents::default();
    let opened = docs.call("open", &json!({"path":input})).unwrap();
    let mode = |path: &std::path::Path| path.metadata().unwrap().permissions().mode() & 0o777;
    for private in [false, true] {
        let path = dir.path().join(format!("{private}.png"));
        docs.call(
            "export",
            &json!({"handle":opened["handle"],"path":path,"private":private}),
        )
        .unwrap();
        assert_eq!(mode(&path), if private { 0o600 } else { mode(&input) });
    }
}

impl Documents {
    pub(crate) fn binding(self) -> mix::evaluator::ExtFn {
        mix::sync_ext(move |args| {
            let fail = |msg: String| mix::MixError::RuntimeError { msg, span: None };
            let [mix::value::Value::String(op), body] = args.as_slice() else {
                return Err(fail("viu_document expects operation and object".into()));
            };
            let body = crate::runtime::to_json(body)?;
            self.call(op, &body)
                .map_err(fail)
                .and_then(crate::runtime::from_json)
        })
    }
    fn call(&self, op: &str, args: &Value) -> Result<Value, String> {
        let mut docs = self.0.lock().map_err(|_| "document owner failed")?;
        if op == "open" {
            if docs.len() >= 4 {
                return Err("document capacity reached".into());
            }
            let path = args["path"].as_str().ok_or("expected path")?;
            let doc = Document::open(std::path::Path::new(path))?;
            let handle = format!("document-{}", NEXT_DOCUMENT.fetch_add(1, Ordering::Relaxed));
            let info = doc.info();
            docs.insert(handle.clone(), doc);
            return Ok(json!({"handle":handle,"document":info}));
        }
        let handle = args["handle"].as_str().ok_or("expected document handle")?;
        if op == "close" {
            return Ok(json!({"closed":docs.remove(handle).is_some()}));
        }
        let doc = docs.get_mut(handle).ok_or("stale document handle")?;
        let mut result = json!({});
        match op {
            "info" => {}
            "annotate" => {
                let shape: Shape =
                    serde_json::from_value(args["shape"].clone()).map_err(|e| e.to_string())?;
                let id = doc.add(shape)?;
                result["id"] = json!(id);
                result["fitted_box"] =
                    json!(doc.object(id).ok_or("missing annotation")?.shape.points);
            }
            "move" => doc.move_object(
                number(args, "id")?,
                scalar(args, "dx")?,
                scalar(args, "dy")?,
            )?,
            "delete" => doc.delete(number(args, "id")?)?,
            "restyle" => {
                let colour: [u8; 4] =
                    serde_json::from_value(args["colour"].clone()).map_err(|e| e.to_string())?;
                doc.restyle(number(args, "id")?, colour, scalar(args, "width")?)?;
            }
            "crop" => {
                let crop: Option<Crop> =
                    serde_json::from_value(args["crop"].clone()).map_err(|e| e.to_string())?;
                doc.set_crop(crop)?;
            }
            "undo" => {
                doc.undo();
            }
            "redo" => {
                doc.redo();
            }
            "saved" => doc.mark_saved(),
            "hit" => {
                let p: Point =
                    serde_json::from_value(args["point"].clone()).map_err(|e| e.to_string())?;
                if !p.valid() {
                    return Err("invalid hit point".into());
                }
                return Ok(
                    json!({"id":doc.hit(p,scalar(args,"tolerance")?),"next_number":doc.next_number()}),
                );
            }
            "export" => {
                let snapshot = doc.clone();
                drop(docs);
                let paths: Vec<&str> = if let Some(paths) = args["paths"].as_array() {
                    if paths.is_empty() || paths.len() > 1000 {
                        return Err("expected 1..1000 destination candidates".into());
                    }
                    paths
                        .iter()
                        .map(|p| p.as_str().ok_or("expected path"))
                        .collect::<Result<_, _>>()?
                } else {
                    vec![args["path"].as_str().ok_or("expected path")?]
                };
                let face = paint::Face::new(::fonts::inter_face(400).1)?;
                for path in paths {
                    // The document publishes with no-replace semantics. A raced
                    // candidate may be retried; every other error is final.
                    if std::path::Path::new(path).symlink_metadata().is_ok() {
                        continue;
                    }
                    let path = std::path::Path::new(path);
                    let result = if args["private"] == true {
                        snapshot.export_mode(path, &face, paint::PRIVATE)
                    } else {
                        snapshot.export(path, &face)
                    };
                    match result {
                        Ok(()) => return Ok(json!({"path":path,"document":snapshot.info()})),
                        Err(_) if path.symlink_metadata().is_ok() => continue,
                        Err(e) => return Err(e),
                    }
                }
                return Err("destination already exists".into());
            }
            _ => return Err("unknown document operation".into()),
        }
        result["document"] = doc.info();
        Ok(result)
    }
}
fn number(args: &Value, key: &str) -> Result<u64, String> {
    args[key].as_u64().ok_or_else(|| format!("expected {key}"))
}
fn scalar(args: &Value, key: &str) -> Result<f32, String> {
    args[key]
        .as_f64()
        .filter(|n| n.is_finite() && n.abs() <= f32::MAX as f64)
        .map(|n| n as f32)
        .ok_or_else(|| format!("expected finite {key}"))
}
