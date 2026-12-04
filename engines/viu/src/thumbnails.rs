// SPDX-License-Identifier: MIT OR Apache-2.0
//! Bounded, serial Bus captures for currently painted task cards.
use std::{collections::BTreeMap, sync::{Arc, Mutex}, time::{Duration, Instant}};
use serde_json::{Value, json};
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
    let dimension = |key: &str| info["capture_window_max"][key].as_u64()
        .and_then(|n| u32::try_from(n).ok()).filter(|n| *n > 0).unwrap_or(512);
    (dimension("width"), dimension("height"))
}

pub(crate) fn paint(ui: &egui::Ui, rect: egui::Rect, target: &crate::view::tip::Thumbnail, shared: &Shared) {
    let key = (target.id, target.generation);
    let mut state = shared.lock().unwrap();
    state.wanted.insert(key, Instant::now());
    if let Some((revision, image)) = state.images.get(&key) {
        let id = egui::Id::new(("window-thumbnail", key));
        let texture = ui.ctx().data_mut(|data| {
            let cached = data.get_temp::<(u64, egui::TextureHandle)>(id);
            if let Some((old, texture)) = cached.filter(|(old, _)| old == revision) {
                return (old, texture);
            }
            let texture = ui.ctx().load_texture("window-thumbnail", image.clone(), egui::TextureOptions::LINEAR);
            data.insert_temp(id, (*revision, texture.clone()));
            (*revision, texture)
        }).1;
        ui.painter().image(texture.id(), rect, egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
    }
    ui.ctx().request_repaint_after(Duration::from_millis(100));
}

pub(crate) struct Worker(tokio::task::JoinHandle<()>);
impl Drop for Worker {
    fn drop(&mut self) { self.0.abort(); }
}
pub(crate) fn start(client: Arc<bus::SupervisedClient>, comp: String, shared: Shared) -> Worker {
    Worker(tokio::spawn(async move {
        let root = std::env::temp_dir().join(format!("viu-previews-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        if std::fs::create_dir(&root).is_err() { return; }
        let path = root.join("frame.png");
        let mut revision = 0;
        loop {
            let (targets, bound, interval) = {
                let mut state = shared.lock().unwrap();
                state.wanted.retain(|_, at| at.elapsed() < Duration::from_millis(500));
                let keys: Vec<_> = state.wanted.keys().copied().collect();
                state.images.retain(|key, _| keys.contains(key));
                (keys, state.bounds.unwrap_or((512, 512)), state.interval_ms.max(250))
            };
            for key in targets {
                let args = json!({"window":{"id":key.0,"generation":key.1}, "max":{"width":bound.0,"height":bound.1},"path":path,"format":"png","cursor":false});
                let result = tokio::time::timeout(Duration::from_secs(4), client.call(&comp, "comp.capture.frame", args)).await;
                if matches!(result, Ok(Ok(_))) {
                    if let Ok(image) = image::open(&path) {
                        let image = image.to_rgba8();
                        if image.width() <= bound.0 && image.height() <= bound.1 {
                            revision += 1;
                            let pixels = egui::ColorImage::from_rgba_unmultiplied([image.width() as usize, image.height() as usize], image.as_raw());
                            shared.lock().unwrap().images.insert(key, (revision, pixels));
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
    #[test]
    fn advertised_bounds_and_legacy_fallback() {
        assert_eq!(super::bounds(&serde_json::json!({})), (512, 512));
        assert_eq!(super::bounds(&serde_json::json!({"capture_window_max":{"width":320,"height":240}})), (320, 240));
    }
}
