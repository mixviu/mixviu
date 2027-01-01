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
        let input = egui::RawInput {
            time: Some(f64::from(ms) / 1000.0),
            ..Default::default()
        };
        let out = self.ctx.run_ui(input, |ui| {
            self.images.begin();
            for (id, width) in ["a", "b"].into_iter().zip(widths) {
                let value = serde_json::json!({
                    "phase":"ready", "handle":self.handle, "actual":true,
                    "zoom":f64::from(*width) / 100.0, "fit":"fit", "colour":[0,0,0]
                });
                self.images.draw_fill(ui, id, &value);
            }
            self.images.finish();
        });
        let delay = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        out.drop_without_applying_deltas();
        delay
    }

    fn size(&self, id: &str) -> [usize; 2] {
        self.images.slots[id].texture.as_ref().unwrap().size()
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
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("image.svg");
    let body = format!(
        "<svg xmlns='http://www.w3.org/2000/svg' width='100' height='{height}'>
         <rect width='100' height='{height}' fill='red'/></svg>"
    );
    std::fs::write(&path, body).unwrap();
    store.load(&path).unwrap()["handle"]
        .as_str()
        .unwrap()
        .into()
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
