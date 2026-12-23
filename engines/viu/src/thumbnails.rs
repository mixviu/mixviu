// SPDX-License-Identifier: MIT OR Apache-2.0
//! Bounded, serial Bus captures for currently painted task cards.
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
type Key = (u64, u64);
#[derive(Default)]
pub(crate) struct State {
    wanted: BTreeMap<Key, Instant>,
    images: BTreeMap<Key, (u64, egui::ColorImage)>,
    pub bounds: Option<(u32, u32)>,
    pub interval_ms: u64,
}
pub(crate) type Shared = Arc<Mutex<State>>;

pub(crate) fn bounds(info: &Value) -> (u32, u32) {
    // Older compositors advertise no bounds: retain the original 512 fallback.
    let dimension = |key: &str| {
        info["capture_window_max"][key]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0)
            .unwrap_or(512)
    };
    (dimension("width"), dimension("height"))
}

pub(crate) fn paint(
    ui: &egui::Ui,
    rect: egui::Rect,
    target: &crate::view::tip::Thumbnail,
    shared: &Shared,
) {
    let key = (target.id, target.generation);
    let mut state = shared.lock().unwrap();
    state.wanted.insert(key, Instant::now());
    if let Some((revision, image)) = state.images.get(&key) {
        // One texture per output context; switching windows releases the old one.
        let id = egui::Id::unique("window-thumbnail");
        let cached = ui
            .ctx()
            .data_mut(|data| data.get_temp::<(Key, u64, egui::TextureHandle)>(id));
        let texture = match cached.filter(|(old_key, old, _)| *old_key == key && old == revision) {
            Some((_, _, texture)) => texture,
            None => {
                let texture = ui.ctx().load_texture(
                    "window-thumbnail",
                    image.clone(),
                    egui::TextureOptions::LINEAR,
                );
                ui.ctx()
                    .data_mut(|data| data.insert_temp(id, (key, *revision, texture.clone())));
                texture
            }
        };
        ui.painter().image(
            texture.id(),
            rect,
            egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    }
    ui.ctx().request_repaint_after(Duration::from_millis(100));
}

pub(crate) struct Worker(tokio::task::JoinHandle<()>);
struct CaptureDir(std::path::PathBuf);
impl Drop for CaptureDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0.join("frame.png"));
        let _ = std::fs::remove_dir(&self.0);
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.0.abort();
    }
}
pub(crate) fn start(client: Arc<bus::SupervisedClient>, comp: String, shared: Shared) -> Worker {
    Worker(tokio::spawn(async move {
        let root = std::env::temp_dir().join(format!(
            "viu-previews-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        use std::os::unix::fs::DirBuilderExt;
        if std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .is_err()
        {
            return;
        }
        let _cleanup = CaptureDir(root.clone());
        let path = root.join("frame.png");
        let mut revision = 0;
        loop {
            let (targets, bound, interval) = {
                let mut state = shared.lock().unwrap();
                state
                    .wanted
                    .retain(|_, at| at.elapsed() < Duration::from_millis(500));
                let keys: Vec<_> = state.wanted.keys().copied().collect();
                state.images.retain(|key, _| keys.contains(key));
                (
                    keys,
                    state.bounds.unwrap_or((512, 512)),
                    state.interval_ms.max(250),
                )
            };
            for key in targets {
                let args = json!({"window":{"id":key.0,"generation":key.1}, "max":{"width":bound.0,"height":bound.1},"path":path,"format":"png","cursor":false});
                let result = tokio::time::timeout(
                    Duration::from_secs(4),
                    client.call(&comp, "comp.capture.frame", args),
                )
                .await;
                if let Ok(Ok(reply)) = result {
                    // The request bound is logical; encoded pixels use the
                    // compositor's output scale (the same floor as viud).
                    let scale = reply["scale"]
                        .as_f64()
                        .filter(|scale| scale.is_finite() && *scale > 0.0)
                        .unwrap_or(1.0);
                    let physical = (
                        (f64::from(bound.0) * scale).floor() as u32,
                        (f64::from(bound.1) * scale).floor() as u32,
                    );
                    if let Ok(image) = viu::raster_decode::open_raster(
                        &path,
                        u64::from(physical.0) * u64::from(physical.1),
                    ) {
                        if image.width() <= physical.0 && image.height() <= physical.1 {
                            revision += 1;
                            let pixels = egui::ColorImage::from_rgba_unmultiplied(
                                [image.width() as usize, image.height() as usize],
                                image.as_raw(),
                            );
                            shared
                                .lock()
                                .unwrap()
                                .images
                                .insert(key, (revision, pixels));
                        }
                    }
                } else {
                    shared.lock().unwrap().images.remove(&key);
                }
                let _ = std::fs::remove_file(&path);
                tokio::time::sleep(Duration::from_millis(interval)).await;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn visible_card_requests_bounded_pixels_and_uploads_a_texture() {
        let broker = test_broker::Broker::start();
        let comp = bus::SupervisedClient::connect_options("comp", &broker.url)
            .verified_unix(broker.options())
            .connect()
            .await
            .unwrap();
        let mut deliveries = comp.deliveries().unwrap();
        let client = bus::SupervisedClient::connect_options("thumbnail-test", &broker.url)
            .verified_unix(broker.options())
            .connect()
            .await
            .unwrap();
        let shared = Shared::default();
        shared.lock().unwrap().bounds = Some((96, 64));
        let _worker = start(Arc::new(client), "comp".into(), shared.clone());
        assert!(
            tokio::time::timeout(Duration::from_millis(150), deliveries.recv())
                .await
                .is_err(),
            "idle cards must cause no capture traffic"
        );
        let ctx = egui::Context::default();
        let target = crate::view::tip::Thumbnail {
            id: 7,
            generation: 3,
            w: 96.0,
            h: 64.0,
        };
        let draw = || {
            ctx.run_ui(egui::RawInput::default(), |ui| {
                paint(ui, ui.max_rect(), &target, &shared)
            })
        };
        draw().drop_without_applying_deltas();
        let request = tokio::time::timeout(Duration::from_secs(2), deliveries.recv())
            .await
            .unwrap()
            .unwrap()
            .into_command();
        assert_eq!(request.command, "comp.capture.frame");
        let args: Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(args["window"], json!({"id":7,"generation":3}));
        assert_eq!(args["max"], json!({"width":96,"height":64}));
        // A scale-2.5 capture exceeds the logical request box in pixels.
        image::RgbaImage::from_pixel(240, 160, image::Rgba([12, 34, 56, 255]))
            .save(args["path"].as_str().unwrap())
            .unwrap();
        comp.respond_parts(
            request.generation,
            &request.from,
            &request.command,
            request.id.as_deref(),
            0,
            r#"{"scale":2.5}"#,
        )
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while shared.lock().unwrap().images.is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let output = draw();
        assert!(
            !output.textures_delta.set.is_empty(),
            "captured pixels must reach egui's texture upload"
        );
        assert_eq!(
            shared.lock().unwrap().images[&(7, 3)].1.pixels[0],
            egui::Color32::from_rgb(12, 34, 56)
        );
        assert_eq!(shared.lock().unwrap().images[&(7, 3)].1.size, [240, 160]);
        output.drop_without_applying_deltas();
    }

    #[test]
    fn advertised_bounds_and_legacy_fallback() {
        assert_eq!(super::bounds(&serde_json::json!({})), (512, 512));
        assert_eq!(
            super::bounds(&serde_json::json!({"capture_window_max":{"width":320,"height":240}})),
            (320, 240)
        );
    }
}
