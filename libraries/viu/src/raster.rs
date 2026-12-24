// SPDX-License-Identifier: MIT OR Apache-2.0
//! In-process retained raster ownership. Mix chooses sources, transactions,
//! schedules and handle lifetimes. Loading runs on the caller's Jobs lane.
use crate::raster_decode::{self, Decoded};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

pub const RESIDENT_BYTES: u64 = 512 * 1024 * 1024;
pub struct TextureLease {
    bytes: u64,
    used: Arc<AtomicU64>,
    observers: Arc<Mutex<Observers>>,
}
impl Drop for TextureLease {
    fn drop(&mut self) {
        self.used.fetch_sub(self.bytes, Ordering::AcqRel);
        let contexts: Vec<_> = self
            .observers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contexts
            .values()
            .cloned()
            .collect();
        for ctx in contexts {
            ctx.request_repaint();
        }
    }
}
#[derive(Default)]
struct Observers {
    next: u64,
    contexts: BTreeMap<u64, egui::Context>,
}
pub struct RepaintLease {
    observers: Arc<Mutex<Observers>>,
    id: u64,
}
impl Drop for RepaintLease {
    fn drop(&mut self) {
        self.observers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contexts
            .remove(&self.id);
    }
}

/// A live renderer reference still consumes the budget after handle release.
pub struct Pixels {
    pub decoded: Decoded,
    pub animation: Option<Animation>,
    pub svg: Option<Arc<crate::svg_image::Svg>>,
    bytes: u64,
    used: Arc<AtomicU64>,
}
#[derive(Debug)]
pub struct Animation {
    pub frames: Vec<image::RgbaImage>,
    pub delays: Vec<std::time::Duration>,
}
fn animation(bytes: &[u8], size: [u32; 2]) -> Result<Option<Animation>, String> {
    use image::{AnimationDecoder, ImageDecoder};
    if image::guess_format(bytes).ok() != Some(image::ImageFormat::Gif) {
        return Ok(None);
    }
    let frame_bytes = u64::from(size[0]) * u64::from(size[1]) * 4;
    let mut decoder = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(bytes))
        .map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(64 * 1024 * 1024);
    decoder.set_limits(limits).map_err(|e| e.to_string())?;
    let mut frames = Vec::new();
    let mut delays = Vec::new();
    for frame in decoder.into_frames() {
        if delays.len() >= 256 || frame_bytes * (delays.len() as u64 + 1) > 64 * 1024 * 1024 {
            return Err("GIF animation exceeds 256 frames or 64 MiB decoded pixels".into());
        }
        let frame = frame.map_err(|e| e.to_string())?;
        let (n, d) = frame.delay().numer_denom_ms();
        delays.push(std::time::Duration::from_secs_f64(if n == 0 {
            0.1
        } else {
            f64::from(n) / f64::from(d) / 1000.0
        }));
        if delays.len() > 1 {
            frames.push(frame.into_buffer());
        }
    }
    Ok(Some(Animation { frames, delays }))
}
impl Drop for Pixels {
    fn drop(&mut self) {
        self.used.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}
#[derive(Default)]
struct State {
    serial: u64,
    entries: BTreeMap<String, Arc<Pixels>>,
    scopes: BTreeSet<String>,
    owners: BTreeMap<String, String>,
}
#[derive(Clone, Default)]
pub struct Rasters {
    observers: Arc<Mutex<Observers>>,
    state: Arc<Mutex<State>>,
    used: Arc<AtomicU64>,
    textures: Arc<AtomicU64>,
    // Serialise decode transients across root and child evaluators.
    lane: Arc<Mutex<()>>,
}
impl Rasters {
    pub fn observe(&self, ctx: &egui::Context) -> RepaintLease {
        let mut observers = self.observers.lock().unwrap_or_else(|e| e.into_inner());
        observers.next += 1;
        let id = observers.next;
        observers.contexts.insert(id, ctx.clone());
        RepaintLease {
            observers: self.observers.clone(),
            id,
        }
    }
    pub fn texture_bytes(&self) -> u64 {
        self.textures.load(Ordering::Acquire)
    }
    pub fn begin(&self) -> String {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.serial += 1;
        let scope = format!("raster-scope:{}", state.serial);
        state.scopes.insert(scope.clone());
        scope
    }
    pub fn close(&self, scope: &str) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.scopes.remove(scope);
        let handles: Vec<_> = state
            .owners
            .iter()
            .filter(|(_, owner)| *owner == scope)
            .map(|(h, _)| h.clone())
            .collect();
        for handle in handles {
            state.owners.remove(&handle);
            state.entries.remove(&handle);
        }
    }
    pub fn detach(&self, handle: &str) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .owners
            .remove(handle);
    }
    pub fn texture(&self, bytes: u64) -> Result<TextureLease, String> {
        self.textures
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(bytes)
                    .filter(|next| *next <= RESIDENT_BYTES)
            })
            .map_err(|_| "raster texture budget exceeded")?;
        Ok(TextureLease {
            bytes,
            used: self.textures.clone(),
            observers: self.observers.clone(),
        })
    }
    pub fn get(&self, handle: &str) -> Option<Arc<Pixels>> {
        self.state.lock().ok()?.entries.get(handle).cloned()
    }
    pub fn bytes(&self) -> u64 {
        self.used.load(Ordering::Acquire)
    }
    pub fn release(&self, handle: &str) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.entries.remove(handle);
        state.owners.remove(handle);
    }
    fn insert(&self, decoded: Decoded, scope: Option<&str>) -> Result<Value, String> {
        self.insert_animated(decoded, scope, None)
    }
    fn insert_animated(
        &self,
        decoded: Decoded,
        scope: Option<&str>,
        animation: Option<Animation>,
    ) -> Result<Value, String> {
        self.insert_svg(decoded, scope, animation, None)
    }
    fn insert_svg(
        &self,
        decoded: Decoded,
        scope: Option<&str>,
        animation: Option<Animation>,
        svg: Option<Arc<crate::svg_image::Svg>>,
    ) -> Result<Value, String> {
        let mut state = self.state.lock().map_err(|_| "raster owner poisoned")?;
        if scope.is_some_and(|scope| !state.scopes.contains(scope)) {
            return Err("raster scope closed".into());
        }
        if state.entries.len() >= 64 {
            return Err("raster handle capacity exceeded".into());
        }
        let bytes = decoded.bytes()
            + animation.as_ref().map_or(0, |a| {
                a.frames
                    .iter()
                    .map(|f| u64::from(f.width()) * u64::from(f.height()) * 4)
                    .sum::<u64>()
            });
        self.used
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(bytes)
                    .filter(|next| *next <= RESIDENT_BYTES)
            })
            .map_err(|_| "resident raster budget exceeded")?;
        state.serial += 1;
        let handle = format!("raster:{}", state.serial);
        let result = json!({"handle":handle,"size":decoded.size,"original_size":decoded.original_size,"bytes":bytes,"frames":animation.as_ref().map_or(1,|a|a.delays.len())});
        if let Some(scope) = scope {
            state.owners.insert(handle.clone(), scope.into());
        }
        state.entries.insert(
            handle,
            Arc::new(Pixels {
                decoded,
                animation,
                svg,
                bytes,
                used: self.used.clone(),
            }),
        );
        Ok(result)
    }
    pub fn load(&self, path: &Path) -> Result<Value, String> {
        self.load_scoped(path, None)
    }
    pub fn load_scoped(&self, path: &Path, scope: Option<&str>) -> Result<Value, String> {
        if !path.is_absolute() {
            return Err("raster path must be absolute".into());
        }
        let _lane = self
            .lane
            .lock()
            .map_err(|_| "raster decode lane poisoned")?;
        if scope.is_some_and(|scope| {
            !self
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .scopes
                .contains(scope)
        }) {
            return Err("raster scope closed".into());
        }
        let bytes = raster_decode::read_bounded(path)?;
        if crate::svg_image::looks_like(&bytes) {
            let svg = Arc::new(crate::svg_image::Svg::parse(&bytes)?);
            let decoded = Decoded {
                size: svg.size,
                original_size: svg.size,
                rgba: svg.render(svg.size)?,
            };
            self.insert_svg(decoded, scope, None, Some(svg))
        } else {
            self.insert(
                raster_decode::decode_bytes(&bytes, &path.display().to_string())?,
                scope,
            )
        }
    }
    pub fn binding(&self) -> mix::evaluator::ExtFn {
        let rasters = self.clone();
        mix::sync_ext(move |args| {
            let fail = |msg: String| mix::MixError::RuntimeError { msg, span: None };
            let [
                mix::value::Value::String(op),
                mix::value::Value::String(value),
                rest @ ..,
            ] = args.as_slice()
            else {
                return Err(fail(
                    "viu_raster expects load/folder/release and path/handle".into(),
                ));
            };
            let result = match op.as_str() {
                "load-original" => {
                    if !Path::new(value).is_absolute() || !rest.is_empty() {
                        return Err(fail("load-original expects one absolute path".into()));
                    }
                    let _lane = rasters
                        .lane
                        .lock()
                        .map_err(|_| fail("decode lane poisoned".into()))?;
                    let bytes = raster_decode::read_bounded(Path::new(value)).map_err(fail)?;
                    let decoded = raster_decode::decode_original(&bytes, value).map_err(fail)?;
                    let svg = if crate::svg_image::looks_like(&bytes) {
                        Some(Arc::new(
                            crate::svg_image::Svg::parse(&bytes).map_err(fail)?,
                        ))
                    } else {
                        None
                    };
                    let text = svg.as_ref().is_some_and(|s| s.text);
                    let format = if svg.is_some() {
                        "SVG".to_owned()
                    } else if raster_decode::is_avif(&bytes, Path::new(value)) {
                        "AVIF".to_owned()
                    } else {
                        format!(
                            "{:?}",
                            image::guess_format(&bytes).map_err(|e| fail(e.to_string()))?
                        )
                    };
                    let animation = animation(&bytes, decoded.original_size).map_err(fail)?;
                    let mut result = rasters
                        .insert_svg(decoded, None, animation, svg)
                        .map_err(fail)?;
                    result["text_not_rendered"] = json!(text);
                    result["file_bytes"] = json!(bytes.len());
                    result["format"] = json!(format);
                    result
                }
                "deck" => {
                    let [
                        mix::value::Value::String(deck),
                        mix::value::Value::String(scope),
                    ] = rest
                    else {
                        return Err(fail("deck image expects deck path and scope".into()));
                    };
                    let _lane = rasters
                        .lane
                        .lock()
                        .map_err(|_| fail("decode lane poisoned".into()))?;
                    let decoded = raster_decode::load_deck(Path::new(value), Path::new(deck))
                        .map_err(fail)?;
                    rasters.insert(decoded, Some(scope)).map_err(fail)?
                }
                "load" => {
                    let scope = match rest {
                        [] => None,
                        [mix::value::Value::String(scope)] => Some(scope.as_str()),
                        _ => return Err(fail("expected optional raster scope".into())),
                    };
                    rasters.load_scoped(Path::new(value), scope).map_err(fail)?
                }
                "begin" => json!(rasters.begin()),
                "close" => {
                    rasters.close(value);
                    Value::Null
                }
                "detach" => {
                    rasters.detach(value);
                    Value::Null
                }
                "folder" => {
                    if !Path::new(value).is_absolute() {
                        return Err(fail("folder path must be absolute".into()));
                    }
                    json!(raster_decode::list_folder(Path::new(value)).map_err(fail)?)
                }
                "release" => {
                    rasters.release(value);
                    Value::Null
                }
                _ => return Err(fail("unknown raster operation".into())),
            };
            crate::runtime::from_json(result)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gif_timing_and_frame_budget_are_retained_without_new_decoders() {
        let encode = |count: usize| {
            let mut bytes = Vec::new();
            {
                let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
                for n in 0..count {
                    encoder
                        .encode_frame(image::Frame::from_parts(
                            image::RgbaImage::from_pixel(2, 2, image::Rgba([n as u8, 0, 0, 255])),
                            0,
                            0,
                            image::Delay::from_numer_denom_ms(20 + n as u32 * 10, 1),
                        ))
                        .unwrap();
                }
            }
            bytes
        };
        let bytes = encode(2);
        let first = raster_decode::decode_original(&bytes, "GIF fixture").unwrap();
        assert_eq!(first.size, [2, 2]);
        let a = animation(&bytes, [2, 2]).unwrap().unwrap();
        assert_eq!(a.frames.len(), 1);
        assert_eq!(
            a.delays,
            vec![
                std::time::Duration::from_millis(20),
                std::time::Duration::from_millis(30)
            ]
        );
        assert!(
            animation(&encode(257), [2, 2])
                .unwrap_err()
                .contains("256 frames")
        );
    }
    #[test]
    fn closed_scope_fences_late_decodes_and_detached_active_handles_survive() {
        let store = Rasters::default();
        let scope = store.begin();
        let image = || Decoded {
            size: [1, 1],
            original_size: [1, 1],
            rgba: image::RgbaImage::new(1, 1),
        };
        let a = store.insert(image(), Some(&scope)).unwrap();
        let b = store.insert(image(), Some(&scope)).unwrap();
        store.detach(a["handle"].as_str().unwrap());
        store.close(&scope);
        assert!(store.get(a["handle"].as_str().unwrap()).is_some());
        assert!(store.get(b["handle"].as_str().unwrap()).is_none());
        assert!(
            store
                .insert(image(), Some(&scope))
                .unwrap_err()
                .contains("closed")
        );
        assert_eq!(store.bytes(), 4);
    }
    #[test]
    fn texture_overlap_is_accounted_and_release_restores_capacity() {
        let store = Rasters::default();
        let first = store.texture(RESIDENT_BYTES / 2).unwrap();
        let second = store.texture(RESIDENT_BYTES / 2).unwrap();
        assert!(store.texture(1).is_err());
        drop(first);
        assert!(store.texture(RESIDENT_BYTES / 2 + 1).is_err());
        let replacement = store.texture(RESIDENT_BYTES / 2).unwrap();
        drop(second);
        drop(replacement);
        assert!(store.texture(RESIDENT_BYTES).is_ok());
    }
    #[test]
    fn replacement_at_same_path_has_new_pixels_and_renderer_leases_hold_budget() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image.png");
        image::RgbaImage::from_pixel(2, 3, image::Rgba([12, 34, 56, 255]))
            .save(&path)
            .unwrap();
        let store = Rasters::default();
        let first = store.load(&path).unwrap();
        let handle = first["handle"].as_str().unwrap();
        let held = store.get(handle).unwrap();
        image::RgbaImage::from_pixel(2, 3, image::Rgba([90, 80, 70, 255]))
            .save(&path)
            .unwrap();
        let second = store.load(&path).unwrap();
        let newer = second["handle"].as_str().unwrap();
        assert_ne!(handle, newer);
        assert_eq!(held.decoded.rgba.get_pixel(0, 0).0, [12, 34, 56, 255]);
        assert_eq!(
            store.get(newer).unwrap().decoded.rgba.get_pixel(0, 0).0,
            [90, 80, 70, 255]
        );
        assert_eq!(store.bytes(), 48);
        store.release(handle);
        assert!(store.get(handle).is_none());
        assert_eq!(store.bytes(), 48, "renderer still holds outgoing pixels");
        drop(held);
        assert_eq!(store.bytes(), 24);
        store.release(newer);
        assert_eq!(store.bytes(), 0);
    }
    #[test]
    fn decoder_panic_does_not_block_the_next_load() {
        let store = Rasters::default();
        let lane = store.lane.clone();
        let worker = std::thread::spawn(move || {
            let _guard = lane.lock().unwrap();
            panic!("decode");
        });
        assert!(worker.join().is_err());
        assert!(store.lane.is_poisoned());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("good.png");
        std::fs::write(&path, thumbs::png::blank()).unwrap();
        store.load(&path).unwrap();
        assert_eq!(store.bytes(), 4);
    }

    #[test]
    fn refused_decodes_and_budget_overflow_leave_existing_handles_intact() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("good.png");
        image::RgbaImage::new(1, 1).save(&path).unwrap();
        let store = Rasters::default();
        let first = store.load(&path).unwrap();
        assert!(store.load(&dir.path().join("missing.png")).is_err());
        // Reserve accounting without allocating 512 MiB in the test.
        store.used.store(RESIDENT_BYTES, Ordering::Release);
        assert!(store.load(&path).unwrap_err().contains("budget"));
        assert!(store.get(first["handle"].as_str().unwrap()).is_some());
        store.used.store(4, Ordering::Release);
        store.release(first["handle"].as_str().unwrap());
        assert_eq!(store.bytes(), 0);
    }
}
