// SPDX-License-Identifier: MIT OR Apache-2.0
use super::Images;
use crate::raster::{RESIDENT_BYTES, Rasters};
use std::sync::mpsc;
use std::time::Duration;

struct Viewer {
    ctx: egui::Context,
    images: Images,
    store: Rasters,
    handle: String,
}

impl Viewer {
    fn new() -> Self {
        let store = Rasters::default();
        let mut images = Images::surface();
        images.set_rasters(Some(store.clone()));
        let handle = load(&store, 100);
        Self {
            ctx: egui::Context::default(),
            images,
            store,
            handle,
        }
    }

    // Drive the settle clock explicitly. The real worker runs independently.
    fn frame(&mut self, ms: u32, widths: &[u32]) -> Duration {
        let out = self.draw(ms, widths);
        let delay = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        out.drop_without_applying_deltas();
        delay
    }

    fn draw(&mut self, ms: u32, widths: &[u32]) -> egui::FullOutput {
        let input = egui::RawInput {
            time: Some(f64::from(ms) / 1000.0),
            ..Default::default()
        };
        self.ctx.run_ui(input, |ui| {
            self.images.begin();
            for (id, width) in ["a", "b"].into_iter().zip(widths) {
                let value = serde_json::json!({
                    "phase":"ready", "handle":self.handle, "actual":true,
                    "zoom":f64::from(*width) / 100.0, "fit":"fit", "colour":[0,0,0]
                });
                self.images.draw_fill(ui, id, &value);
            }
            self.images.finish();
        })
    }

    fn fit_frame(&mut self, ms: u32, window: egui::Vec2, ppp: f32, zoom: f64) -> Duration {
        let mut input = egui::RawInput {
            time: Some(f64::from(ms) / 1000.0),
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, window / ppp)),
            ..Default::default()
        };
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(ppp);
        let value = serde_json::json!({
            "phase":"ready", "handle":self.handle, "actual":false,
            "zoom":zoom, "fit":"fit", "colour":[0,0,0]
        });
        let out = self.ctx.run_ui(input, |ui| {
            self.images.begin();
            self.images.draw_fill(ui, "a", &value);
            self.images.finish();
        });
        assert_eq!(self.ctx.pixels_per_point(), ppp);
        let slot = &self.images.slots["a"];
        let texture = slot.texture.as_ref().unwrap().id();
        let painted = out
            .shapes
            .iter()
            .find(|s| matches!(&s.shape, egui::Shape::Mesh(m) if m.texture_id == texture))
            .unwrap()
            .shape
            .visual_bounding_rect();
        let svg = slot.pixels.as_ref().unwrap().svg.as_ref().unwrap();
        let source = egui::vec2(svg.size[0] as f32, svg.size[1] as f32);
        let fit = (window.x / source.x).min(window.y / source.y);
        let origin = (window - source * fit) * 0.5;
        assert!((painted.min.to_vec2() * ppp - origin).length() <= 1.0);
        assert!((painted.max.to_vec2() * ppp - (window - origin)).length() <= 1.0);
        let delay = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        out.drop_without_applying_deltas();
        delay
    }

    fn size(&self, id: &str) -> [usize; 2] {
        self.images.slots[id].texture.as_ref().unwrap().size()
    }

    fn record_renders(&self) -> mpsc::Receiver<[u32; 2]> {
        let pixels = self.store.get(&self.handle).unwrap();
        let svg = pixels.svg.as_ref().unwrap();
        let (tx, rx) = mpsc::channel();
        svg.before_render
            .get_or_init(|| Box::new(move |size| tx.send(size).unwrap()));
        rx
    }

    // Hold each render inside Svg::render until the test releases it.
    fn hold_render(&self) -> mpsc::Receiver<mpsc::Sender<()>> {
        let pixels = self.store.get(&self.handle).unwrap();
        let svg = pixels.svg.as_ref().unwrap();
        let (tx, rx) = mpsc::channel();
        let window = std::thread::current().id();
        svg.before_render.get_or_init(|| {
            Box::new(move |_| {
                assert_ne!(std::thread::current().id(), window);
                let (resume, wait) = mpsc::channel();
                tx.send(resume).unwrap();
                wait.recv_timeout(Duration::from_secs(60)).unwrap();
            })
        });
        rx
    }

    fn start(&mut self) {
        self.frame(0, &[100]);
        self.frame(10, &[120]);
        self.frame(170, &[120]);
        assert!(self.images.decoder.pending());
    }
}

fn load(store: &Rasters, height: u32) -> String {
    load_size(store, 100, height)
}

fn load_size(store: &Rasters, width: u32, height: u32) -> String {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("image.svg");
    let body = format!(
        "<svg xmlns='http://www.w3.org/2000/svg' width='{width}' height='{height}'>
         <rect width='{width}' height='{height}' fill='red'/></svg>"
    );
    std::fs::write(&path, body).unwrap();
    store.load(&path).unwrap()["handle"]
        .as_str()
        .unwrap()
        .into()
}

#[test]
fn immediate_lease_refusal_shows_error_without_retrying() {
    let mut v = Viewer::new();
    v.frame(0, &[100]);
    let renders = v.record_renders();
    let full = v.store.texture(RESIDENT_BYTES - 40000).unwrap();
    for ms in [10, 20, 200] {
        let out = v.draw(ms, &[200]);
        assert!(out.shapes.iter().any(|s| {
            matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == "raster texture budget exceeded")
        }));
        out.drop_without_applying_deltas();
        assert_eq!(v.size("a"), [100; 2]);
    }
    assert_eq!(renders.try_iter().collect::<Vec<_>>(), [[200; 2]]);
    drop(full);
    v.frame(300, &[200]);
    assert_eq!(v.store.texture_bytes(), 40000);
    assert!(renders.try_recv().is_err());
    v.frame(400, &[201]);
    assert_eq!(v.size("a"), [201; 2]);
    assert_eq!(v.store.texture_bytes(), 201 * 201 * 4);
}

#[test]
fn immediate_render_error_is_cached_until_target_changes() {
    let mut v = Viewer::new();
    v.frame(0, &[100]);
    let renders = v.record_renders();
    // Bypass fit_budget to make the real renderer return an error.
    let target = [crate::svg_image::MAX_SIDE + 1, 1];
    let slot = v.images.slots.get_mut("a").unwrap();
    let mut draw = || slot.resize_svg("a", target, &v.ctx, &mut v.images.decoder, &v.store);
    let error = draw().unwrap_err();
    assert_eq!(draw().unwrap_err(), error);
    assert_eq!(renders.try_iter().collect::<Vec<_>>(), [target]);
    assert_eq!(v.size("a"), [100; 2]);
    assert_eq!(v.store.texture_bytes(), 40000);
    v.frame(10, &[40]);
    assert_eq!(v.size("a"), [40; 2]);
}

#[test]
fn completed_reply_is_withdrawn_before_the_same_slot_returns() {
    let mut v = Viewer::new();
    v.start();
    v.images.decoder.wait_for_reply();
    assert!(v.images.decoder.pending());
    // Reuse both ID and handle before finish() can prune the old answer.
    v.images.remove_slot("a");
    assert!(!v.images.decoder.pending());
    v.frame(180, &[110]);
    v.frame(340, &[110]);
    assert_eq!(v.size("a"), [100; 2]);
    assert_eq!(v.store.texture_bytes(), 40000);
    assert!(v.images.decoder.pending());
    v.images.decoder.wait_for_reply();
    v.frame(350, &[110]);
    assert_eq!(v.size("a"), [110; 2]);
    assert_eq!(v.store.texture_bytes(), 110 * 110 * 4);
}

#[test]
fn zero_scale_still_draws_one_pixel() {
    let mut v = Viewer::new();
    v.frame(0, &[0]);
    assert_eq!(v.size("a"), [1; 2]);
    assert_eq!(v.store.texture_bytes(), 4);
}

#[test]
fn fit_settles_after_each_single_pixel_step() {
    for (w, h) in [(400, 300), (1000, 333)] {
        for ppp in [1.0, 1.25, 1.5, 2.5] {
            let mut v = Viewer::new();
            v.handle = load_size(&v.store, w, h);
            let renders = v.record_renders();
            for step in 1..=6 {
                let ms = step * 1000;
                let window = egui::vec2((w + step) as f32, (h + 30) as f32);
                v.fit_frame(ms, window, ppp, 1.125);
                v.fit_frame(ms + 160, window, ppp, 1.125);
                assert!(v.images.decoder.pending(), "{window:?} at {ppp}");
                v.images.decoder.wait_for_reply();
                v.fit_frame(ms + 170, window, ppp, 1.125);
                let target = v.size("a");
                assert_eq!(renders.try_recv().unwrap().map(|n| n as usize), target);
                v.fit_frame(ms + 180, window, ppp, 1.125);
                assert_eq!(v.fit_frame(ms + 500, window, ppp, 1.125), Duration::MAX);
                assert_eq!(v.size("a"), target);
                assert!(!v.images.decoder.pending());
                assert!(renders.try_recv().is_err());
            }
        }
    }
}

#[test]
fn fit_stays_at_the_pixel_limit_after_rounding() {
    let mut v = Viewer::new();
    v.handle = load(&v.store, 1);
    v.fit_frame(0, egui::vec2(8000.0, 100.0), 1.0, 1.0);
    let renders = v.record_renders();
    let window = egui::vec2(8200.0, 100.0);
    v.fit_frame(10, window, 1.0, 1.0);
    v.fit_frame(170, window, 1.0, 1.0);
    assert!(v.images.decoder.pending());
    v.images.decoder.wait_for_reply();
    for ms in [180, 190, 350, 550, 750] {
        let delay = v.fit_frame(ms, window, 1.0, 1.0);
        assert_eq!(v.size("a"), [8192, 81]);
        if ms >= 350 {
            assert_eq!(delay, Duration::MAX);
            assert!(!v.images.decoder.pending());
        }
    }
    assert_eq!(renders.try_iter().collect::<Vec<_>>(), [[8192, 81]]);
}

#[test]
fn ten_resize_frames_then_one_redraw_and_no_idle_repaint() {
    let mut v = Viewer::new();
    v.frame(0, &[100]);
    let renders = v.hold_render();
    for i in 1..=10 {
        let delay = v.frame(i * 20, &[100 + i * 2]);
        assert_eq!(v.size("a"), [100; 2]);
        assert!(!v.images.decoder.pending());
        if i == 10 {
            assert!(delay > Duration::ZERO && delay <= Duration::from_millis(151));
        }
    }
    v.frame(330, &[120]);
    assert!(!v.images.decoder.pending());
    v.frame(360, &[120]);
    assert!(v.images.decoder.pending());
    let resume = renders.recv_timeout(Duration::from_secs(60)).unwrap();
    assert_eq!(v.size("a"), [100; 2]);
    resume.send(()).unwrap();
    v.images.decoder.wait_for_reply();
    v.frame(370, &[120]);
    assert_eq!(v.size("a"), [120; 2]);
    assert_eq!(v.store.texture_bytes(), 120 * 120 * 4);
    v.frame(380, &[120]);
    assert_eq!(v.frame(600, &[120]), Duration::MAX);
    assert!(!v.images.decoder.pending());
    assert!(renders.try_recv().is_err());
}

#[test]
fn refused_replacement_keeps_texture_and_lease_without_retry() {
    for panic in [false, true] {
        let mut v = Viewer::new();
        if panic {
            let pixels = v.store.get(&v.handle).unwrap();
            let svg = pixels.svg.as_ref().unwrap();
            let hook = &svg.before_render;
            hook.get_or_init(|| Box::new(|_| panic!("render failed")));
        }
        v.start();
        v.images.decoder.wait_for_reply();
        let full = (!panic).then(|| v.store.texture(RESIDENT_BYTES - 40000).unwrap());
        v.frame(180, &[120]);
        drop(full);
        v.frame(190, &[120]);
        assert_eq!(v.frame(500, &[120]), Duration::MAX);
        assert_eq!(v.size("a"), [100; 2]);
        assert_eq!(v.store.texture_bytes(), 40000);
        assert!(!v.images.decoder.pending());
    }
}

#[test]
fn only_latest_size_survives_a_slow_render() {
    let mut v = Viewer::new();
    let renders = v.hold_render();
    v.start();
    let first = renders.recv_timeout(Duration::from_secs(60)).unwrap();
    v.frame(180, &[110]);
    v.frame(340, &[110]);
    v.frame(350, &[115]);
    v.frame(510, &[115]);
    first.send(()).unwrap();
    v.images.decoder.wait_for_reply();
    v.frame(520, &[115]);
    assert_eq!(v.size("a"), [100; 2]);
    let second = renders.recv_timeout(Duration::from_secs(60)).unwrap();
    second.send(()).unwrap();
    v.images.decoder.wait_for_reply();
    v.frame(530, &[115]);
    assert_eq!(v.size("a"), [115; 2]);
    assert!(!v.images.decoder.pending());
}

#[test]
fn replaced_or_removed_picture_rejects_late_render() {
    for remove in [false, true] {
        let mut v = Viewer::new();
        let renders = v.hold_render();
        v.start();
        let resume = renders.recv_timeout(Duration::from_secs(60)).unwrap();
        if remove {
            v.frame(180, &[]);
        } else {
            v.handle = load(&v.store, 50);
            v.frame(180, &[100]);
        }
        assert!(!v.images.decoder.pending());
        resume.send(()).unwrap();
        v.images.decoder.wait_for_reply();
        v.frame(190, &[100]);
        assert_eq!(v.size("a"), [100, if remove { 100 } else { 50 }]);
        assert!(!v.images.decoder.pending());
    }
}

#[test]
fn oversized_view_settles_at_the_budget_once() {
    let mut v = Viewer::new();
    v.handle = load(&v.store, 1);
    v.frame(0, &[8000]);
    assert_eq!(v.size("a"), [8000, 80]);
    v.frame(10, &[9000]);
    v.frame(170, &[9000]);
    assert!(v.images.decoder.pending());
    v.images.decoder.wait_for_reply();
    v.frame(180, &[9000]);
    assert_eq!(v.size("a"), [8192, 81]);
    v.frame(190, &[9000]);
    assert_eq!(v.frame(500, &[9000]), Duration::MAX);
    assert!(!v.images.decoder.pending());
}

#[test]
fn two_views_of_one_svg_settle_independently() {
    let mut v = Viewer::new();
    v.frame(0, &[100, 100]);
    v.frame(10, &[120, 100]);
    v.frame(170, &[120, 100]);
    assert!(v.images.decoder.pending());
    v.images.decoder.wait_for_reply();
    v.frame(180, &[120, 110]);
    v.frame(340, &[120, 110]);
    assert!(v.images.decoder.pending());
    v.images.decoder.wait_for_reply();
    v.frame(350, &[120, 110]);
    assert_eq!(v.size("a"), [120; 2]);
    assert_eq!(v.size("b"), [110; 2]);
    v.frame(360, &[120, 110]);
    assert_eq!(v.frame(600, &[120, 110]), Duration::MAX);
    assert!(!v.images.decoder.pending());
}
