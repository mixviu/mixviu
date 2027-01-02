// SPDX-License-Identifier: MIT OR Apache-2.0
//! Test-only adapters for tools/scene-pixels.mix.
use super::*;
use egui::{Context, Event, Pos2, RawInput, Rect, accesskit::Action};
use egui_kittest::{TestRenderer, wgpu::WgpuTestRenderer};
use std::{fs, path::Path};
use viu::{scene_layout::rect_json, view::SceneView};

fn input(size: egui::Vec2, scale: f32, time: f64, events: Vec<Event>) -> RawInput {
    let mut raw = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
        time: Some(time),
        events,
        ..Default::default()
    };
    raw.viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .native_pixels_per_point = Some(scale);
    raw
}

enum Host {
    App(Box<SceneView>),
    Shell(Box<SceneUi>),
}

impl Host {
    fn show(&mut self, ui: &mut egui::Ui) {
        match self {
            Self::App(view) => {
                view.request_widget_rectangles();
                view.show(ui);
            }
            Self::Shell(scene) => scene.show(ui, &mut Vec::new()),
        }
    }

    fn boxes(&self) -> &BTreeMap<String, Rect> {
        match self {
            Self::App(view) => &view.geometry,
            Self::Shell(scene) => &scene.layout.nodes,
        }
    }

    fn widgets(&self, screen: Rect) -> Value {
        match self {
            Self::App(view) => view.widget_rectangles(&json!({})).unwrap(),
            Self::Shell(scene) => Value::Array(
                scene
                    .layout
                    .placed
                    .iter()
                    .map(|p| {
                        let (rect, clip) = p.scrolled(&scene.layout, &scene.scroll, screen);
                        json!({"id":p.key,"rect":rect_json(rect),"clip":rect_json(clip)})
                    })
                    .collect(),
            ),
        }
    }
}

// Existing layout assertions also run without a graphics adapter.
pub(super) fn layout_in_both_renderers(source: &str, width: u32) -> Vec<BTreeMap<String, Rect>> {
    layout_with_app_theme(source, width, None)
}

pub(super) fn layout_with_app_theme(
    source: &str,
    width: u32,
    theme: Option<&Theme>,
) -> Vec<BTreeMap<String, Rect>> {
    let mut hosts = [
        Host::Shell(Box::new(SceneUi::new(content(source, None, false)))),
        Host::App(Box::new(SceneView::new(source).unwrap())),
    ];
    hosts
        .iter_mut()
        .map(|host| {
            let ctx = Context::default();
            if let Host::Shell(scene) = host {
                scene.setup(&ctx);
            } else if let Some(theme) = theme {
                toolkit::install(&ctx, theme);
            }
            for frame in 0..3 {
                ctx.run_ui(
                    input(egui::vec2(width as f32, 800.), 1., frame as f64, vec![]),
                    |ui| host.show(ui),
                )
                .drop_without_applying_deltas();
            }
            host.boxes().clone()
        })
        .collect()
}

#[derive(serde::Deserialize)]
struct Case {
    name: String,
    source: String,
    model: Value,
    host: String,
    gold: bool,
    width: f32,
    height: f32,
    scale: f32,
    mode: String,
    large: bool,
    reduced: bool,
    state: String,
}

impl Case {
    fn mount(&self, ctx: &Context) -> Host {
        let mut desktop = settings::Desktop::default();
        desktop.appearance.mode.clone_from(&self.mode);
        desktop.ui.text_scale = if self.large { 1.5 } else { 1. };
        desktop.ui.reduced_motion = self.reduced;
        let mut look = crate::appearance::build(&crate::appearance::snapshot_of(desktop)).unwrap();
        let mut ui = look.theme.ui().clone();
        ui.reduced_motion = self.reduced;
        look.theme = Arc::new((*look.theme).clone().with_ui(ui.clone()));
        if self.host == "app" {
            ui.text_scale *= f64::from(look.text_scale);
            viu::appearance::install_theme(ctx, &(*look.theme).clone().with_ui(ui)).unwrap();
            let view = if self.gold {
                viu::gold_frame::mount(&self.source, self.model.clone())
            } else {
                SceneView::with_model(&self.source, self.model.clone())
            };
            return Host::App(Box::new(view.unwrap()));
        }
        let mut doc = scene::parse(&self.source).unwrap();
        doc.model = Some(self.model.clone());
        let tree = scene::resolve(&doc).unwrap();
        let dialog = crate::mount::is_dialog(&tree);
        let window = crate::mount::mount_config(&tree).unwrap_or_default();
        let frame = ((dialog || crate::mount::is_toast(&tree))
            && window["chrome"].as_bool().unwrap_or(dialog))
        .then(|| Frame {
            title: window["title"].as_str().unwrap_or_default().into(),
        });
        let content = Arc::new(Content {
            lists: crate::templates::validate_templates(&tree).unwrap(),
            tree,
            revision: 1,
            frame,
            dialog,
        });
        let mut scene = SceneUi::with_look(content, Arc::new(look));
        scene.setup(ctx);
        Host::Shell(Box::new(scene))
    }
}

fn geometry(host: &Host, ctx: &Context, output: &egui::FullOutput, first: bool) -> Value {
    let tree = output.platform_output.accesskit_update.as_ref().unwrap();
    // The update's node map has no iteration order. Walk the child links.
    let nodes: BTreeMap<_, _> = tree.nodes.iter().map(|(id, n)| (*id, n)).collect();
    let mut stack = vec![tree.tree.as_ref().unwrap().root];
    let mut access = Vec::new();
    let mut focus = Vec::new();
    while let Some(id) = stack.pop() {
        let n = nodes[&id];
        if n.supports_action(Action::Focus) {
            focus.push(id.0);
        }
        access.push(
            json!({"id":id.0,"role":format!("{:?}",n.role()),"name":n.label(),
            "value":n.value(),"click":n.supports_action(Action::Click)}),
        );
        stack.extend(n.children().iter().rev().copied());
    }
    let boxes: BTreeMap<_, _> = host
        .boxes()
        .iter()
        .map(|(k, r)| (k, rect_json(*r)))
        .collect();
    let mut clips: Vec<_> = output
        .shapes
        .iter()
        .map(|s| rect_json(s.clip_rect))
        .collect();
    let mut hits: Vec<_> = ctx
        .interactive_rects_last_pass()
        .into_iter()
        .map(rect_json)
        .collect();
    // Before egui establishes area order, layers tied in the first pass
    // come from hash maps. Preserve every rectangle, including duplicates.
    // Never reorder the actual paint, widget identities or focus traversal.
    if first {
        clips.sort_by_cached_key(Value::to_string);
        hits.sort_by_cached_key(Value::to_string);
    }
    json!({"boxes":boxes,"widgets":host.widgets(ctx.content_rect()),"hits":hits,"clips":clips,
        "access":access,"focus_order":focus,"focused":tree.focus.0})
}

fn events(state: &str, pos: Pos2) -> Vec<Event> {
    match state {
        "rest" => vec![],
        "hover" => vec![Event::PointerMoved(pos)],
        "press" => vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Default::default(),
            },
        ],
        "focus" => vec![Event::Key {
            key: egui::Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }],
        "scroll" => wheel_at(pos, 120.),
        _ => panic!("unknown state {state}"),
    }
}

// Time the host separately from readback, PNG encoding and GPU work. Run
// after capture so the extra mounts cannot warm caches for the comparison.
fn time_frames(case: &Case) {
    use std::time::Instant;
    let mut first = Vec::new();
    let mut rest = Vec::new();
    for _ in 0..9 {
        let ctx = Context::default();
        ctx.enable_accesskit();
        let fonts = std::env::var_os("SCENE_FONTS").unwrap();
        toolkit::fonts::set_optional_directory(&ctx, fonts.into());
        let size = egui::vec2(case.width, case.height);
        let start = Instant::now();
        let mut host = case.mount(&ctx);
        for (frame, time) in [0., 0.5, 1.].into_iter().enumerate() {
            let draw = Instant::now();
            let output = ctx.run_ui(input(size, case.scale, time, vec![]), |ui| host.show(ui));
            match frame {
                0 => first.push(start.elapsed().as_micros()),
                2 => rest.push(draw.elapsed().as_micros()),
                _ => {}
            }
            output.drop_without_applying_deltas();
        }
    }
    first.sort_unstable();
    rest.sort_unstable();
    println!("FRAME_US {} first={} rest={}", case.name, first[4], rest[4]);
}

fn draw(case: &Case, dir: &Path, renderer: &mut WgpuTestRenderer) {
    println!("drawing {}", case.name);
    let ctx = Context::default();
    ctx.enable_accesskit();
    toolkit::fonts::set_optional_directory(&ctx, std::env::var_os("SCENE_FONTS").unwrap().into());
    let mut host = case.mount(&ctx);
    let size = egui::vec2(case.width, case.height);
    let screen = Rect::from_min_size(Pos2::ZERO, size);
    for (frame, time) in [0., 0.5, 1., 1.016, 1.096].into_iter().enumerate() {
        let mut actions = vec![];
        if frame == 3 {
            let target = ctx
                .interactive_rects_last_pass()
                .into_iter()
                .map(|r| r.intersect(screen))
                .find(|r| r.is_positive() && r.area() < screen.area() * 0.5)
                .unwrap_or(screen);
            let pos = if case.state == "scroll" {
                screen.center()
            } else {
                target.center()
            };
            actions = events(&case.state, pos);
        }
        let mut output = ctx.run_ui(input(size, case.scale, time, actions), |ui| host.show(ui));
        renderer.handle_delta(&mut output.textures_delta);
        let suffix = match frame {
            0 => "first",
            2 => "rest",
            4 if case.state != "rest" => &case.state,
            _ => continue,
        };
        let base = dir.join(format!("{}-{suffix}", case.name));
        let image = renderer.render(&ctx, &output).unwrap();
        image.save(base.with_extension("png")).unwrap();
        fs::write(
            base.with_extension("json"),
            serde_json::to_vec_pretty(&geometry(&host, &ctx, &output, frame == 0)).unwrap(),
        )
        .unwrap();
    }
}

#[test]
#[ignore = "run with tools/scene-pixels.mix on software GL"]
fn scene_pixels() {
    let dir = std::path::PathBuf::from(std::env::var_os("SCENE_PIXELS").unwrap());
    let cases: Vec<Case> =
        serde_json::from_slice(&fs::read(dir.join("cases.json")).unwrap()).unwrap();
    use eframe::egui_wgpu::{RendererOptions, WgpuSetup, wgpu};
    let WgpuSetup::CreateNew(mut setup) = egui_kittest::wgpu::default_wgpu_setup() else {
        unreachable!()
    };
    setup.instance_descriptor.backends = wgpu::Backends::GL;
    let state = egui_kittest::wgpu::create_render_state(
        WgpuSetup::CreateNew(setup),
        RendererOptions::PREDICTABLE,
    );
    let info = state.adapter.get_info();
    assert!(info.name.to_lowercase().contains("llvmpipe"), "{info:?}");
    println!("scene pixels: {info:?}");
    let mut renderer = WgpuTestRenderer::from_render_state(state);
    let mut failed = Vec::new();
    for case in &cases {
        let name = case.name.clone();
        let render = || draw(case, &dir, &mut renderer);
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(render)).is_err() {
            failed.push(name);
        }
    }
    assert!(failed.is_empty(), "failed to draw {failed:?}");
    for case in &cases {
        if case.name.contains("-long-")
            && matches!(
                case.name.split('-').next(),
                Some("volume" | "launcher" | "calendar" | "email")
            )
        {
            time_frames(case);
        }
    }
}

// Draw absolute differences from decoded RGBA, including transparent pixels.
// Mix chooses the pairs and decides whether a difference fails the run.
#[test]
#[ignore = "offscreen difference images for tools/scene-pixels.mix"]
fn scene_difference_images() {
    let dir = std::path::PathBuf::from(std::env::var_os("SCENE_PIXELS").unwrap());
    let pairs: Vec<[String; 3]> =
        serde_json::from_slice(&fs::read(dir.join("pairs.json")).unwrap()).unwrap();
    for [a, b, stem] in pairs {
        let first = image::open(a).unwrap().into_rgba8();
        let mut second = if b.is_empty() {
            let mut probe = first.clone();
            probe.get_pixel_mut(3, 5)[0] ^= 1;
            probe.save(dir.join("probe.png")).unwrap();
            probe
        } else {
            image::open(b).unwrap().into_rgba8()
        };
        assert_eq!(first.dimensions(), second.dimensions());
        let (mut left, mut top) = first.dimensions();
        let (mut right, mut bottom, mut max, mut count) = (0, 0, 0, 0);
        for (x, y, pixel) in second.enumerate_pixels_mut() {
            let before = first.get_pixel(x, y);
            let delta = (0..4).map(|c| pixel[c].abs_diff(before[c])).max().unwrap();
            *pixel = image::Rgba([delta, delta, delta, 255]);
            if delta > 0 {
                left = left.min(x);
                top = top.min(y);
                right = right.max(x);
                bottom = bottom.max(y);
                max = max.max(delta);
                count += 1;
            }
        }
        if count > 0 {
            second.save(dir.join(format!("{stem}.png"))).unwrap();
        }
        let stats = json!({"bounds":[left,top,right,bottom],"max":max,"count":count});
        fs::write(dir.join(format!("{stem}.json")), stats.to_string()).unwrap();
    }
}
