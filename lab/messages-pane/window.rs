// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect, Vec2};
use std::{path::Path, thread::sleep};

struct Window {
    context: egui::Context,
    host: Host,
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
        Self { context, host }
    }

    fn probe(&self) -> &Value {
        &self.host.model["probe"]
    }

    fn frame(&mut self, events: Vec<Event>) -> String {
        self.host.pump(&self.context);
        let modifiers = events.iter().find_map(|event| match event {
            Event::Key { modifiers, .. } => Some(*modifiers),
            _ => None,
        }).unwrap_or_default();
        let mut raw = egui::RawInput {
            events,
            modifiers,
            focused: true,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(640., 580.))),
            ..Default::default()
        };
        eframe::App::raw_input_hook(&mut self.host, &self.context, &mut raw);
        let output = self.context.run_ui(raw, |ui| self.host.frame(ui));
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
                && pair.alex.host.model["send"]["properties"]["enabled"] == true
                && pair.sam.host.model["send"]["properties"]["enabled"] == true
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
        let mut waiting = None;
        let mut delivered = None;
        self.wait(|pair, a, b| {
            if a.contains(text) && a.contains(&format!("Waiting\n{text}")) {
                waiting.get_or_insert_with(timestamp);
            }
            if a.contains(text) && a.contains(&format!("Delivered\n{text}")) {
                delivered.get_or_insert_with(timestamp);
            }
            if b.contains(text) {
                seen.get_or_insert_with(timestamp);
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
            "rows":self.sam.probe()["count"]})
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
        println!("CHAT_IDLE {}", json!({"seconds":timestamp()-t,"before":before,"after":after}));
        return;
    }
    if group == "states" {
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

        pair.sam.wheel(300.0);
        pair.wait(|p, _, _| p.sam.probe()["at_bottom"] == false);
        let pinned = pair.sam.frame(vec![]);
        pair.start("Incoming while reading back");
        pair.wait(|p, _, b| p.sam.probe()["new"] == 1 && !b.contains("Incoming while reading back"));
        assert!(pinned.lines().filter(|s| s.contains("Fixture history"))
            .any(|s| pair.sam.frame(vec![]).contains(s)));
        pair.sam.click("newer");
        pair.wait(|p, _, b| p.sam.probe()["at_bottom"] == true && b.contains("Incoming while reading back"));

        std::fs::write(Path::new(&root).join("fail-peer"), "").unwrap();
        pair.start("A failed fixture line");
        pair.wait(|p, a, _| p.alex.probe()["pending"]["state"] == "Failed" && a.contains("A failed fixture line"));
        pair.alex.click("retry");
        pair.wait(|p, _, b| p.alex.probe()["pending"].is_null() && b.contains("A failed fixture line"));
        println!("CHAT_STATES {}", json!({"multiline":true,"draft_round_trip":true,
            "focus_after_enter":true,"scroll_and_jump":true,"failed_and_retry":true}));
        return;
    }
    let count = match group.as_str() {
        "warm" | "direct" => 220,
        "full" | "append" => 12,
        "smoke" => 3,
        other => panic!("unknown group {other}"),
    };
    for n in 0..count {
        println!("CHAT_SAMPLE {}", pair.sample(&format!("{group} line {n:04}")));
    }
}
