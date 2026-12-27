// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect, Vec2};
use egui_kittest::{LazyRenderer, TestRenderer};
use std::{path::Path, thread::sleep};

struct Window {
    context: egui::Context,
    host: Host,
    capture: Option<LazyRenderer>,
    last_frame_ms: f64,
}

fn timestamp() -> f64 {
    let mut stamp = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    assert_eq!(unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut stamp) }, 0);
    stamp.tv_sec as f64 + stamp.tv_nsec as f64 / 1e9
}

impl Window {
    fn open(app: &Path, profile: &str, user: &str) -> Self {
        let args = ["--service".into(), format!("chat-{user}"), profile.into()];
        let bundle = crate::launch::load(app, &args).unwrap();
        let context = egui::Context::default();
        crate::appearance::install(&context);
        toolkit::drive::install(&context, bundle.manifest.app());
        let host = create(bundle, Arc::new(|| {}));
        let capture = (std::env::var("CHAT_GROUP").as_deref() == Ok("states"))
            .then(LazyRenderer::default);
        Self { context, host, capture, last_frame_ms: 0.0 }
    }

    fn probe(&self) -> &Value {
        &self.host.model["probe"]
    }

    fn frame(&mut self, events: Vec<Event>) -> String {
        self.draw(events, None)
    }

    fn screenshot(&mut self, path: &Path) {
        self.draw(vec![], Some(path));
        println!("CHAT_SCREENSHOT {}", path.display());
    }

    fn draw(&mut self, events: Vec<Event>, screenshot: Option<&Path>) -> String {
        let started = timestamp();
        self.host.pump(&self.context);
        let mut raw = egui::RawInput {
            events,
            focused: true,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(640., 580.))),
            ..Default::default()
        };
        eframe::App::raw_input_hook(&mut self.host, &self.context, &mut raw);
        let mut output = self.context.run_ui(raw, |ui| self.host.frame(ui));
        self.last_frame_ms = (timestamp() - started)*1000.0;
        fn text(shape: &egui::Shape, clip: Rect, painted: &mut String) {
            match shape {
                egui::Shape::Text(label) if clip.intersects(shape.visual_bounding_rect()) => {
                    painted.push_str(&label.galley.job.text);
                    painted.push('\n');
                }
                egui::Shape::Vec(shapes) => {
                    for shape in shapes {
                        text(shape, clip, painted);
                    }
                }
                _ => {}
            }
        }
        let mut painted = String::new();
        for shape in &output.shapes {
            text(&shape.shape, shape.clip_rect, &mut painted);
        }
        if let Some(renderer) = &mut self.capture {
            renderer.handle_delta(&mut output.textures_delta);
            if let Some(path) = screenshot {
                renderer.render(&self.context, &output).expect("offscreen screenshot")
                    .save(path).expect("save screenshot");
            }
        }
        output.drop_without_applying_deltas();
        painted
    }

    fn centre(&self, id: &str) -> Pos2 {
        self.host.view.geometry.get(id)
            .unwrap_or_else(|| panic!("missing {id}: {:?}", self.host.view.geometry)).center()
    }

    fn click(&mut self, id: &str) {
        let pos = self.centre(id);
        let event = |pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        self.frame(vec![Event::PointerMoved(pos), event(true)]);
        self.frame(vec![event(false)]);
    }

    fn wheel(&mut self, y: f32) {
        let pos = self.centre("lines");
        self.frame(vec![Event::PointerMoved(pos), Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point, delta: Vec2::new(0.0, y),
            modifiers: Modifiers::NONE, source: egui::MouseWheelSource::Wheel, phase: egui::TouchPhase::Move,
        }]);
    }
}

fn enter(modifiers: Modifiers, pressed: bool) -> Event {
    Event::Key {key:Key::Enter, physical_key:Some(Key::Enter), pressed, repeat:false, modifiers}
}

struct Pair {
    alex: Window,
    sam: Window,
}

impl Pair {
    fn frame(&mut self) -> (String, String) {
        (self.alex.frame(vec![]), self.sam.frame(vec![]))
    }

    fn wait(&mut self, mut ready: impl FnMut(&Self, &str, &str) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let (a, b) = self.frame();
            if ready(self, &a, &b) {
                return;
            }
            assert!(Instant::now() < deadline, "timeout alex={} sam={} alex host={} sam host={}",
                self.alex.probe(), self.sam.probe(), self.alex.host.error, self.sam.host.error);
            sleep(Duration::from_millis(1));
        }
    }

    fn open(app: &Path, alex: &str, sam: &str) -> Self {
        let mut pair = Self { alex: Window::open(app, alex, "alex"), sam: Window::open(app, sam, "sam") };
        pair.wait(|pair, _, _| {
            pair.alex.probe()["reads"].as_u64().unwrap_or(0) > 0
                && pair.sam.probe()["reads"].as_u64().unwrap_or(0) > 0
                && pair.alex.host.view.geometry.contains_key("composer")
                && pair.sam.host.view.geometry.contains_key("composer")
                && pair.alex.host.jobs.pending() == 0 && pair.sam.host.jobs.pending() == 0
                && pair.alex.host.job_results.is_empty() && pair.sam.host.job_results.is_empty()
                && pair.alex.probe()["chat"].is_string()
                && pair.sam.probe()["chat"].is_string()
        });
        pair.alex.click("composer");
        pair
    }

    fn start(&mut self, text: &str) -> f64 {
        self.alex.frame(vec![Event::Text(text.into())]);
        self.wait(|pair, _, _| pair.alex.probe()["draft"] == text);
        let time = timestamp();
        self.alex.frame(vec![enter(Modifiers::NONE, true)]);
        self.alex.frame(vec![enter(Modifiers::NONE, false)]);
        time
    }

    fn sample(&mut self, text: &str) -> Value {
        let key = self.start(text);
        let mut seen = None;
        let mut draw_ms = 0.0;
        let mut publication = Value::Null;
        let mut waiting = None;
        let mut delivered = None;
        self.wait(|pair, a, b| {
            if a.contains(text) && a.contains(&format!("Waiting\n{text}")) {
                waiting.get_or_insert_with(timestamp);
            }
            if a.contains(text) && a.contains(&format!("Delivered\n{text}")) {
                delivered.get_or_insert_with(timestamp);
            }
            if b.contains(text) && seen.is_none() {
                seen = Some(timestamp());
                draw_ms = pair.sam.last_frame_ms;
                publication = pair.sam.probe()["publication"].clone();
            }
            seen.is_some() && delivered.is_some() && pair.alex.probe()["pending"].is_null()
        });
        let to_ms = |stamp: &Value| (stamp.as_f64().unwrap() - key) * 1000.0;
        let send = &self.alex.probe()["last_send"];
        let live = &self.sam.probe()["latest"];
        assert_eq!(live["text"], text);
        json!({"intent":to_ms(&send["intent"]),"request":to_ms(&send["started"]),
            "filed":to_ms(&live["filed"]),"sent":to_ms(&live["sent"]),"event":to_ms(&live["event"]),
            "fetch_request":to_ms(&live["request"]),"fetched":to_ms(&live["fetched"]),
            "drawn":(seen.unwrap()-key)*1000.0,"ack":to_ms(&send["ack"]),
            "waiting":waiting.map(|t|(t-key)*1000.0),"delivered":(delivered.unwrap()-key)*1000.0,
            "rows":self.sam.probe()["count"],"draw_ms":draw_ms,"publication":publication})
    }
}

#[test]
#[ignore = "disposable one-node fixture and profiles from lab/messages-pane/measure.mix"]
fn messages_pane() {
    let app = std::env::var("CHAT_APP").unwrap();
    let app = Path::new(&app);
    let alex = std::env::var("CHAT_ALEX").unwrap();
    let sam = std::env::var("CHAT_SAM").unwrap();
    let root = std::env::var("MESSAGES_PANE_FIXTURE").unwrap();
    let group = std::env::var("CHAT_GROUP").unwrap();
    if group == "cold" {
        for n in 0..20 {
            let mut pair = Pair::open(app, &alex, &sam);
            println!("CHAT_SAMPLE {}", pair.sample(&format!("cold line {n:04}")));
        }
        return;
    }
    let mut pair = Pair::open(app, &alex, &sam);
    if group == "reopen-crash" {
        let id = pair.alex.probe()["pending"]["lineId"].clone();
        assert!(id.is_string(), "sender must reopen the waiting copy");
        pair.wait(|p, a, b| p.alex.probe()["pending"]["state"] == "Waiting"
            && a.contains("Crash between commits")
            && !b.contains("Crash between commits"));
        assert_eq!(pair.sam.probe()["last"], 0);
        pair.alex.click("retry");
        pair.wait(|p, a, b| p.alex.probe()["pending"].is_null()
            && a.contains("Delivered\nCrash between commits")
            && b.contains("Exact text survives"));
        assert_eq!(pair.alex.probe()["last_send"]["line"], id);
        assert_eq!(pair.sam.probe()["last"], 1);
        println!("CHAT_CRASH_UI restored waiting, retried the same lineId, drew the only copy");
        return;
    }
    if group == "idle" {
        let before = [pair.alex.probe().clone(), pair.sam.probe().clone()];
        let t = timestamp();
        while timestamp()-t < 60.0 {
            pair.frame();
            sleep(Duration::from_millis(25));
        }
        let after = [pair.alex.probe(), pair.sam.probe()];
        for (a, b) in before.iter().zip(after) {
            assert_eq!(a["reads"], b["reads"]);
            assert_eq!(a["events"], b["events"]);
        }
        let end = timestamp();
        println!("CHAT_IDLE {}", json!({"seconds":end-t,"start":t,"end":end,"before":before,"after":after}));
        return;
    }
    if group == "states" {
        let root = Path::new(&root);
        pair.alex.frame(vec![Event::Text("First verse".into())]);
        pair.alex.frame(vec![enter(Modifiers::SHIFT, true)]);
        pair.alex.frame(vec![enter(Modifiers::SHIFT, false), Event::Text("Second verse".into())]);
        pair.wait(|p, _, _| p.alex.probe()["draft"] == "First verse\nSecond verse");
        pair.alex.click("switch");
        pair.wait(|p, a, _| p.alex.probe()["email"] == true && a.contains("booking is confirmed"));
        pair.alex.click("switch");
        pair.wait(|p, a, _| p.alex.probe()["email"] == false && a.contains("First verse"));
        pair.alex.click("composer");
        pair.alex.frame(vec![enter(Modifiers::NONE, true)]);
        pair.alex.frame(vec![enter(Modifiers::NONE, false)]);
        pair.wait(|_, _, b| b.contains("First verse\nSecond verse"));
        pair.sam.screenshot(&root.join("normal.png"));

        pair.sam.wheel(300.0);
        pair.wait(|p, _, _| p.sam.probe()["at_bottom"] == false);
        for _ in 0..30 {
            pair.frame();
            sleep(Duration::from_millis(15));
        }
        let viewport = pair.sam.host.view.geometry["lines"];
        let (anchor, anchor_y) = pair.sam.host.view.geometry.iter()
            .filter(|(id, rect)| id.starts_with("lines.") && viewport.contains_rect(**rect))
            .min_by(|(_, a), (_, b)| a.top().total_cmp(&b.top()))
            .map(|(id, rect)| (id.clone(), rect.top()))
            .expect("visible history block");
        pair.start("Incoming while reading back");
        pair.wait(|p, _, b| p.sam.probe()["new"] == 1 && !b.contains("Incoming while reading back"));
        let after_y = pair.sam.host.view.geometry[&anchor].top();
        let after_viewport = pair.sam.host.view.geometry["lines"];
        assert!((after_y - anchor_y).abs() < 1.0,
            "history row moved {anchor_y} → {after_y}; viewport {viewport:?} → {after_viewport:?}");
        pair.sam.screenshot(&root.join("new-lines.png"));
        pair.sam.click("newer");
        pair.wait(|p, _, b| p.sam.probe()["at_bottom"] == true && b.contains("Incoming while reading back"));

        std::fs::write(root.join("fail-peer"), "").unwrap();
        pair.start("A failed fixture line");
        pair.wait(|p, a, _| p.alex.probe()["pending"]["state"] == "Failed" && a.contains("A failed fixture line"));
        pair.alex.screenshot(&root.join("failed.png"));
        pair.alex.click("retry");
        pair.wait(|p, _, b| p.alex.probe()["pending"].is_null() && b.contains("A failed fixture line"));
        let count = pair.sam.probe()["count"].as_u64().unwrap();
        let last = pair.sam.probe()["last"].clone();
        pair.sam.click("older");
        pair.wait(|p, _, _| p.sam.probe()["count"].as_u64().unwrap() > count);
        assert_eq!(pair.sam.probe()["last"], last);
        println!("CHAT_STATES {}", json!({"multiline":true,"draft_round_trip":true,
            "focus_after_enter":true,"scroll_and_jump":true,"viewport_anchor_y":anchor_y,
            "failed_and_retry":true,"older_page_added":pair.sam.probe()["count"].as_u64().unwrap()-count}));
        return;
    }
    if group == "faults" {
        let root = Path::new(&root);
        let before = pair.sam.probe()["last"].as_i64().unwrap();

        std::fs::write(root.join("drop-answer"), "").unwrap();
        pair.start("Committed but the answer was lost");
        pair.wait(|p, a, b| p.alex.probe()["pending"]["state"] == "Outcome unknown"
            && a.contains("Committed but the answer was lost")
            && b.contains("Committed but the answer was lost"));
        assert_eq!(pair.sam.probe()["last"], before + 1);
        let waiting_id = pair.alex.probe()["pending"]["lineId"].clone();
        pair.alex.click("retry");
        pair.wait(|p, a, _| p.alex.probe()["pending"].is_null()
            && a.contains("Delivered\nCommitted but the answer was lost"));
        assert_eq!(pair.alex.probe()["last_send"]["line"], waiting_id);
        assert_eq!(pair.sam.probe()["last"], before + 1);

        std::fs::write(root.join("drop-event"), "").unwrap();
        pair.alex.click("composer");
        pair.start("Committed but the event was lost");
        pair.wait(|p, a, b| p.alex.probe()["pending"].is_null()
            && a.contains("Delivered\nCommitted but the event was lost")
            && !b.contains("Committed but the event was lost"));
        assert_eq!(pair.sam.probe()["last"], before + 1);
        pair.sam.click("switch");
        pair.wait(|p, _, b| p.sam.probe()["email"] == true && b.contains("booking is confirmed"));
        pair.sam.click("switch");
        pair.wait(|p, _, b| p.sam.probe()["last"] == before + 2 && b.contains("Committed but the event was lost"));
        println!("CHAT_FAULTS {}", json!({"lost_answer":"same lineId, one peer copy after Retry",
            "lost_event":"one peer copy on reopening","peer_before":before,"peer_after":before+2}));
        return;
    }
    let count = match group.as_str() {
        "warm" | "direct" => 220,
        "full" | "append" | "bounded" => 12,
        "smoke" | "direct-smoke" => 3,
        other => panic!("unknown group {other}"),
    };
    if matches!(group.as_str(), "warm" | "direct") {
        for n in 0..5 {
            pair.sample(&format!("warm-up line {n:04}"));
        }
    }
    for n in 0..count {
        println!("CHAT_SAMPLE {}", pair.sample(&format!("{group} line {n:04}")));
    }
}
