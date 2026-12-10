// SPDX-License-Identifier: MIT OR Apache-2.0
//! One bounded native application readback, with fresh-file output and a
//! deadline. This endpoint proves GPU readback and PNG completion, never scanout.
use egui::{ColorImage, Context, ScreenshotCallback, ViewportCommand};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
#[derive(Default)]
struct Shared {
    live: Option<u64>,
    image: Option<Arc<ColorImage>>,
}
struct Pending {
    token: u64,
    path: PathBuf,
    deadline: Instant,
    painted: Option<Value>,
}
pub struct Capture {
    root: PathBuf,
    shared: Arc<Mutex<Shared>>,
    pending: Option<Pending>,
    next: u64,
    wake: crate::runtime::Wake,
}
impl Capture {
    pub fn new(root: PathBuf, wake: crate::runtime::Wake) -> Self {
        Self {
            root,
            shared: Arc::new(Mutex::new(Shared::default())),
            pending: None,
            next: 0,
            wake,
        }
    }
    pub fn request(&mut self, ctx: &Context, name: Option<&str>) -> Result<u64, String> {
        if self.pending.is_some() {
            return Err("BUSY: screenshot already pending".into());
        }
        self.next = self.next.checked_add(1).ok_or("capture token exhausted")?;
        let generated = format!("window-{}-{}.png", std::process::id(), self.next);
        let name = name.unwrap_or(&generated);
        if name.len() > 128
            || name.len() <= 4
            || !name.ends_with(".png")
            || name
                .chars()
                .any(|c| c.is_control() || c == '/' || c == '\\')
        {
            return Err("Capture name must be a plain .png file name".into());
        }
        if !self.root.is_absolute() {
            return Err("Capture runtime directory is unavailable".into());
        }
        let scale = ctx.pixels_per_point();
        let pixels = ctx.input(|i| i.viewport().inner_rect.map(|r| r.area() * scale.powi(2)));
        if pixels.is_some_and(|n| !n.is_finite() || n > 16_777_216.0) {
            return Err("Capture exceeds sixteen megapixels".into());
        }
        std::fs::create_dir_all(&self.root).map_err(|e| e.to_string())?;
        let path = self.root.join(name);
        if std::fs::symlink_metadata(&path).is_ok() {
            return Err("Capture destination already exists".into());
        }
        let token = self.next;
        let shared = self.shared.clone();
        {
            let mut state = shared.lock().unwrap_or_else(|e| e.into_inner());
            state.live = None;
            state.image = None;
        }
        self.pending = Some(Pending {
            token,
            path,
            deadline: Instant::now() + Duration::from_secs(4),
            painted: None,
        });
        ctx.request_repaint();
        Ok(token)
    }
    /// Arm readback at the end of a painted app pass. eframe attaches this
    /// Screenshot command to that pass's shapes, never the previous surface.
    pub(crate) fn painted(&mut self, ctx: &Context, frame: Value) {
        let Some(pending) = self.pending.as_mut() else {
            return;
        };
        if pending.painted.is_some() || ctx.will_discard() || Instant::now() >= pending.deadline {
            return;
        }
        let token = pending.token;
        pending.painted = Some(frame);
        let shared = self.shared.clone();
        let wake = self.wake.clone();
        {
            let mut state = shared.lock().unwrap_or_else(|e| e.into_inner());
            state.live = Some(token);
            state.image = None;
        }
        ctx.send_viewport_cmd(ViewportCommand::Screenshot(ScreenshotCallback::new(
            move |image| {
                let mut state = shared.lock().unwrap_or_else(|e| e.into_inner());
                if state.live == Some(token) {
                    state.image = Some(image);
                    drop(state);
                    wake();
                }
            },
        )));
    }
    pub(crate) fn waiting_for_paint(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|pending| pending.painted.is_none())
    }
    pub fn poll(&mut self, ctx: &Context) -> Option<(u64, Result<Value, String>)> {
        let pending = self.pending.as_ref()?;
        if Instant::now() >= pending.deadline {
            let token = pending.token;
            self.pending = None;
            let mut state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            state.live = None;
            state.image = None;
            return Some((
                token,
                Err("CAPTURE_TIMEOUT: no native readback before deadline".into()),
            ));
        }
        ctx.request_repaint_after(pending.deadline.saturating_duration_since(Instant::now()));
        pending.painted.as_ref()?;
        let image = self
            .shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .image
            .take()?;
        let pending = self.pending.take().unwrap();
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).live = None;
        let result=write_png(&pending.path,&image).map(|_|json!({"path":pending.path,"width":image.size[0],"height":image.size[1],"painted":pending.painted,"source":"application-gpu-readback","endpoint":"PNG written; not physical presentation"}));
        Some((pending.token, result))
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        let mut state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        state.live = None;
        state.image = None;
    }
}

/// Assemble twelve equal native readbacks without rescaling their pixels.
/// Mix owns ordering (scheme, then mode), capture and destination policy.
pub(crate) fn contact_sheet(paths: &[String], destination: &Path) -> Result<Value, String> {
    if ![12, 36].contains(&paths.len()) || !destination.is_absolute() {
        return Err(
            "contact sheet requires twelve or thirty-six paths and an absolute destination".into(),
        );
    }
    let columns = if paths.len() == 12 { 4 } else { 6 };
    let rows = paths.len() / columns;
    let mut sheet: Option<ColorImage> = None;
    let mut tile_size = [0, 0];
    for (index, path) in paths.iter().enumerate() {
        if !Path::new(path).is_absolute() {
            return Err("capture paths must be absolute".into());
        }
        let image = crate::image_view::decode_surface(Path::new(path))
            .ok_or("contact sheet source refused by image budgets")?;
        if index == 0 {
            tile_size = image.size;
            let width = tile_size[0]
                .checked_mul(columns)
                .ok_or("sheet width overflow")?;
            let height = tile_size[1]
                .checked_mul(rows)
                .ok_or("sheet height overflow")?;
            if width.checked_mul(height).is_none_or(|n| n > 16_777_216) {
                return Err("contact sheet exceeds sixteen megapixels".into());
            }
            sheet = Some(ColorImage::filled(
                [width, height],
                egui::Color32::TRANSPARENT,
            ));
        }
        if image.size != tile_size {
            return Err("capture size changed during contact sheet".into());
        }
        let sheet = sheet.as_mut().ok_or("missing contact sheet")?;
        for y in 0..tile_size[1] {
            let start = (index / columns * tile_size[1] + y) * sheet.size[0]
                + index % columns * tile_size[0];
            sheet.pixels[start..start + tile_size[0]]
                .copy_from_slice(&image.pixels[y * tile_size[0]..(y + 1) * tile_size[0]]);
        }
    }
    let sheet = sheet.ok_or("missing contact sheet")?;
    write_png(destination, &sheet)?;
    Ok(json!({"path":destination,"width":sheet.size[0],"height":sheet.size[1],"tiles":paths.len()}))
}
// The encoder and exclusive-file contract follow the retained toolkit drive
// primitive; its origin and the bounded adaptation are in provenance.
pub(crate) fn write_png(path: &Path, image: &ColorImage) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    if image.size[0]
        .checked_mul(image.size[1])
        .is_none_or(|n| n > 16_777_216)
    {
        return Err("Capture exceeds sixteen megapixels".into());
    }
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| e.to_string())?;
    let encode = || -> Result<(), String> {
        let mut encoder = png::Encoder::new(
            std::io::BufWriter::new(file),
            image.size[0] as u32,
            image.size[1] as u32,
        );
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
        let data: Vec<u8> = image
            .pixels
            .iter()
            .flat_map(|p| p.to_srgba_unmultiplied())
            .collect();
        writer.write_image_data(&data).map_err(|e| e.to_string())?;
        writer.finish().map_err(|e| e.to_string())
    };
    let result = encode();
    if result.is_err() {
        let _ = std::fs::remove_file(path);
    }
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    use egui::Color32;
    #[test]
    fn capture_waits_for_paint_and_discarded_passes_cannot_arm_it() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::default();
        let mut capture = Capture::new(dir.path().into(), Arc::new(|| {}));
        capture.request(&ctx, Some("next.png")).unwrap();
        // Even an old buffered image cannot complete a capture awaiting paint.
        capture.shared.lock().unwrap().image =
            Some(Arc::new(ColorImage::filled([1, 1], Color32::BLUE)));
        assert!(capture.poll(&ctx).is_none());
        assert!(!dir.path().join("next.png").exists());
        let mut attempted = false;
        ctx.run_ui(Default::default(), |ui| {
            if !attempted {
                attempted = true;
                ui.ctx().request_discard("test discarded layout");
                capture.painted(ui.ctx(), json!({"scene_revision":1}));
            }
        })
        .drop_without_applying_deltas();
        assert!(capture.waiting_for_paint());
        assert_eq!(capture.shared.lock().unwrap().live, None);
        capture.painted(&ctx, json!({"scene_revision":2}));
        assert!(
            capture.poll(&ctx).is_none(),
            "stale image must be cleared at arm"
        );
        capture.shared.lock().unwrap().image =
            Some(Arc::new(ColorImage::filled([1, 1], Color32::RED)));
        let result = capture.poll(&ctx).unwrap().1.unwrap();
        assert_eq!(result["painted"]["scene_revision"], 2);
        assert_eq!(
            crate::image_view::decode_surface(&dir.path().join("next.png"))
                .unwrap()
                .pixels[0],
            Color32::RED
        );
    }
    #[test]
    fn sheet_keeps_tile_order_and_pixels_and_refuses_resize_or_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let mut paths = Vec::new();
        for i in 0..12 {
            let path = dir.path().join(format!("{i}.png"));
            write_png(
                &path,
                &ColorImage::filled([2, 3], Color32::from_rgb(i, 50, 100)),
            )
            .unwrap();
            paths.push(path.to_str().unwrap().to_owned());
        }
        let out = dir.path().join("sheet.png");
        let receipt = contact_sheet(&paths, &out).unwrap();
        assert_eq!(receipt["width"], 8);
        assert_eq!(receipt["height"], 9);
        let image = crate::image_view::decode_surface(&out).unwrap();
        for i in 0..12 {
            assert_eq!(image.pixels[(i / 4 * 3) * 8 + i % 4 * 2].r(), i as u8);
        }
        assert!(contact_sheet(&paths, &out).is_err());
        assert!(contact_sheet(&paths[..11], &dir.path().join("short.png")).is_err());
        for i in 12..36 {
            let path = dir.path().join(format!("{i}.png"));
            write_png(
                &path,
                &ColorImage::filled([2, 3], Color32::from_rgb(i, 50, 100)),
            )
            .unwrap();
            paths.push(path.to_str().unwrap().to_owned());
        }
        let extended = dir.path().join("strengths.png");
        let receipt = contact_sheet(&paths, &extended).unwrap();
        assert_eq!(receipt["tiles"], 36);
        let image = crate::image_view::decode_surface(&extended).unwrap();
        assert_eq!(image.size, [12, 18]);
        for i in 0..36 {
            assert_eq!(image.pixels[(i / 6 * 3) * 12 + i % 6 * 2].r(), i as u8);
        }
        let changed = dir.path().join("changed.png");
        write_png(&changed, &ColorImage::filled([3, 3], Color32::RED)).unwrap();
        paths[11] = changed.to_str().unwrap().to_owned();
        assert!(contact_sheet(&paths, &dir.path().join("resize.png")).is_err());
        assert!(!dir.path().join("resize.png").exists());
    }
    #[test]
    fn capture_owns_one_readback_refuses_overwrite_and_writes_a_complete_png() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::default();
        let mut capture = Capture::new(dir.path().into(), Arc::new(|| {}));
        assert!(capture.request(&ctx, Some("../escape.png")).is_err());
        let token = capture.request(&ctx, Some("native.png")).unwrap();
        assert!(capture.request(&ctx, None).is_err());
        capture.painted(&ctx, json!({"scene_revision":1}));
        capture.shared.lock().unwrap().image =
            Some(Arc::new(ColorImage::filled([2, 3], egui::Color32::GREEN)));
        let (finished, result) = capture.poll(&ctx).unwrap();
        assert_eq!(finished, token);
        assert_eq!(result.unwrap()["height"], 3);
        assert_eq!(
            thumbs::png::size(&std::fs::read(dir.path().join("native.png")).unwrap()),
            Some((2, 3))
        );
        assert!(capture.request(&ctx, Some("native.png")).is_err());
    }
    #[test]
    fn expired_or_dropped_capture_never_writes_a_late_callback() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::default();
        let mut capture = Capture::new(dir.path().into(), Arc::new(|| {}));
        capture.request(&ctx, Some("late.png")).unwrap();
        capture.pending.as_mut().unwrap().deadline = Instant::now();
        capture.shared.lock().unwrap().image =
            Some(Arc::new(ColorImage::filled([1, 1], egui::Color32::RED)));
        assert!(capture.poll(&ctx).unwrap().1.is_err());
        assert!(!dir.path().join("late.png").exists());
        capture.request(&ctx, Some("dropped.png")).unwrap();
        let shared = capture.shared.clone();
        drop(capture);
        assert!(shared.lock().unwrap().live.is_none());
        assert!(!dir.path().join("dropped.png").exists());
    }
}
