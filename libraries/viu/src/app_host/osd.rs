// SPDX-License-Identifier: MIT OR Apache-2.0
//! Native presentation of Mix-authored, literal OSD scene data.
//! Policy, lifetimes and Bus actions remain in the app's reviewed Mix behaviour.
use super::*;
use crate::layer::{LayerOptions, LayerPresentation, LayerProgram, SurfaceInfo};

#[derive(Clone, Copy, Debug)]
struct Colours {
    fill: egui::Color32,
    ink: egui::Color32,
    attention: egui::Color32,
    on_attention: egui::Color32,
    scrim: egui::Color32,
}
impl Colours {
    fn resolve(theme: &toolkit::Theme) -> Self {
        let fill = crate::appearance::scene_colour(theme, "panel.background").unwrap();
        let ink = crate::appearance::scene_colour(theme, "panel.foreground").unwrap();
        Self {
            fill,
            ink,
            // Main has no attention/on-accent roles yet. Use its shared ink
            // pair, rather than importing the unmerged S2 role solver.
            attention: ink,
            on_attention: fill,
            scrim: egui::Color32::from_black_alpha(if theme.mode() == design::Mode::Dark {
                144
            } else {
                80
            }),
        }
    }
}

struct Item {
    epoch: u64,
    origin: Instant,
    initial_elapsed: f64,
    scene: Value,
    view: SceneView,
    /// Last measured backing relative to the layout box, before placement
    /// and motion. Presentation applies the same transform as paint.
    plate: Option<egui::Rect>,
}

struct Program {
    bundle: Option<Bundle>,
    host: Option<Host>,
    logic: egui::Context,
    surfaces: Vec<egui::Context>,
    items: BTreeMap<(String, String), Item>,
    presets: BTreeMap<String, motion::Preset>,
    scene_source: String,
    painted_layout: Option<serde_json::Map<String, Value>>,
}

fn output_matches(name: &str, target: &str) -> bool {
    // Window observations use the public output slug; explicit anchors may
    // use the connector name reported by Wayland.
    let slug: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    name == target || format!("o_{slug}") == target
}

fn pointer_region(rect: egui::Rect) -> (i32, i32, i32, i32) {
    let x = rect.min.x.floor() as i32;
    let y = rect.min.y.floor() as i32;
    (
        x,
        y,
        rect.max.x.ceil() as i32 - x,
        rect.max.y.ceil() as i32 - y,
    )
}

fn wants_output(filter: &Option<String>, output: Option<&str>) -> bool {
    filter
        .as_deref()
        .is_none_or(|target| output.is_some_and(|name| output_matches(name, target)))
}

fn reply_layout(
    host: &mut Host,
    info: Option<&SurfaceInfo>,
    items: serde_json::Map<String, Value>,
) {
    // An unmapped layer can have a provisional configure. Its extent is not
    // the size of a submitted surface.
    let surface = info.filter(|_| !items.is_empty()).map(|s| {
        crate::scene_layout::rect_json(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(s.width as f32, s.height as f32),
        ))
    });
    let reply = json!({
        "output": info.and_then(|s| s.output.as_deref()),
        "scale": info.map(|s| s.scale),
        "surface": surface,
        "items": if items.is_empty() { json!([]) } else { Value::Object(items) },
    });
    for query in host.osd_layout_queries.extract_if(.., |query| {
        wants_output(&query.filter, info.and_then(|s| s.output.as_deref()))
    }) {
        query.answer(reply.clone());
    }
}

/// Measure the same transformed shapes sent to the GPU. Separate the scrim
/// and text so callers can locate the highlight border and the text ink.
fn paint_bounds(
    ctx: &egui::Context,
    layer: egui::LayerId,
    scrim_count: usize,
) -> (egui::Rect, egui::Rect, egui::Rect) {
    let (mut scrim, mut foreground, mut text) = (Vec::new(), Vec::new(), Vec::new());
    ctx.graphics(|graphics| {
        if let Some(list) = graphics.get(layer) {
            for (i, paint) in list.all_entries().enumerate() {
                if i < scrim_count {
                    scrim.push(paint.clone());
                } else if matches!(paint.shape, egui::Shape::Text(_)) {
                    text.push(paint.clone());
                } else {
                    foreground.push(paint.clone());
                }
            }
        }
    });
    let viewport = ctx.viewport_rect();
    let pixels_per_point = ctx.pixels_per_point();
    let bounds = |shapes| {
        ctx.tessellate(shapes, pixels_per_point)
            .into_iter()
            .filter_map(|paint| match paint.primitive {
                egui::epaint::Primitive::Mesh(mesh) => Some(mesh_pixel_bounds(
                    &mesh,
                    paint.clip_rect.intersect(viewport),
                    pixels_per_point,
                )),
                egui::epaint::Primitive::Callback(_) => None,
            })
            .filter(|rect| rect.is_positive())
            .fold(egui::Rect::NOTHING, egui::Rect::union)
    };
    let text = bounds(text);
    (bounds(foreground).union(text), text, bounds(scrim))
}

fn mesh_pixel_bounds(mesh: &egui::Mesh, clip: egui::Rect, pixels_per_point: f32) -> egui::Rect {
    let to_pixels = |point: egui::Pos2| egui::Pos2::ZERO + point.to_vec2() * pixels_per_point;
    let clip = egui::Rect::from_min_max(to_pixels(clip.min).round(), to_pixels(clip.max).round());
    let mut result = egui::Rect::NOTHING;
    for triangle in mesh.indices.as_chunks::<3>().0 {
        let vertex = |i: usize| to_pixels(mesh.vertices[triangle[i] as usize].pos);
        let [a, b, c] = [vertex(0), vertex(1), vertex(2)];
        let bounds = egui::Rect::from_points(&[a, b, c]).intersect(clip);
        if !bounds.is_positive() {
            continue;
        }
        // Sample the same pixel centres as the renderer. A subpixel tip or
        // a clipped diagonal can extend well past its last covered pixel.
        let start = (bounds.top() - 0.5).ceil() as i32;
        let end = (bounds.bottom() - 0.5).ceil() as i32;
        for row in start..end {
            let y = row as f32 + 0.5;
            let mut left = f32::INFINITY;
            let mut right = f32::NEG_INFINITY;
            for (p, q) in [(a, b), (b, c), (c, a)] {
                if (p.y <= y) != (q.y <= y) {
                    let x = p.x + (q.x - p.x) * ((y - p.y) / (q.y - p.y));
                    left = left.min(x);
                    right = right.max(x);
                }
            }
            let left = (left.max(clip.left()) - 0.5).ceil();
            let right = (right.min(clip.right()) - 0.5).ceil();
            if right > left {
                result = result.union(egui::Rect::from_min_max(
                    egui::pos2(left, row as f32),
                    egui::pos2(right, row as f32 + 1.),
                ));
            }
        }
    }
    egui::emath::TSTransform::from_scaling(pixels_per_point.recip()).mul_rect(result)
}

/// Resolve against the same projected window observations the Bus reports.
fn geometry(item: &Value, model: &Value, info: &SurfaceInfo) -> Option<egui::Rect> {
    let number = |value: &Value, default: f32| value.as_f64().map(|v| v as f32).unwrap_or(default);
    let scene = &item["scene"];
    let width = number(&scene["width"], 480.);
    let height = number(&scene["height"], 80.);
    let anchor = &item["anchor"];
    let output = info.output.as_deref().unwrap_or_default();
    let shape = matches!(scene["kind"].as_str(), Some("highlight" | "arrow"));
    let (x, y) = if let Some(id) = anchor["window"]["id"].as_u64() {
        let window = &model["windows"][id.to_string()];
        if window["generation"] != anchor["window"]["generation"]
            || window["visible"] != true
            || window["minimized"] == true
            || !output_matches(output, window["output"].as_str()?)
        {
            return None;
        }
        (
            number(&window["x"], 0.) + number(&anchor["offset"]["x"], 0.),
            number(&window["y"], 0.) + number(&anchor["offset"]["y"], 0.),
        )
    } else {
        if !output_matches(output, anchor["output"].as_str()?) {
            return None;
        }
        if shape {
            return shape_geometry(scene, egui::Pos2::ZERO);
        }
        let edge = anchor["edge"].as_str()?;
        let margin = &anchor["margin"];
        let x = if edge.contains("left") {
            number(&margin["left"], 16.)
        } else if edge.contains("right") {
            info.width as f32 - width - number(&margin["right"], 16.)
        } else {
            (info.width as f32 - width) / 2.
        };
        let y = if edge.contains("top") {
            number(&margin["top"], 16.)
        } else if edge.contains("bottom") {
            info.height as f32 - height - number(&margin["bottom"], 16.)
        } else {
            (info.height as f32 - height) / 2.
        };
        (x, y)
    };
    if shape {
        return shape_geometry(scene, egui::pos2(x, y));
    }
    Some(egui::Rect::from_min_size(
        egui::pos2(x, y),
        egui::vec2(width, height),
    ))
}

fn point(value: &Value) -> egui::Vec2 {
    egui::vec2(
        value["x"].as_f64().unwrap_or(0.) as f32,
        value["y"].as_f64().unwrap_or(0.) as f32,
    )
}

fn shape_geometry(scene: &Value, origin: egui::Pos2) -> Option<egui::Rect> {
    Some(if scene["kind"] == "highlight" {
        egui::Rect::from_min_size(
            origin + point(&scene["rect"]),
            egui::vec2(
                scene["rect"]["w"].as_f64()? as f32,
                scene["rect"]["h"].as_f64()? as f32,
            ),
        )
    } else {
        egui::Rect::from_two_pos(origin + point(&scene["from"]), origin + point(&scene["to"]))
    })
}

/// Measure the same plate even when the caller hides the backing.
fn show_text_item(
    ui: &mut egui::Ui,
    view: &mut SceneView,
    mut bounds: egui::Rect,
    max_height: f32,
    backing: Option<egui::Color32>,
    fill_box: bool,
) -> egui::Rect {
    let padding = toolkit::chrome::Chrome::of(ui.ctx()).style.space_roomy as f32;
    // Reserve the backing's place in the paint list before laying out the text.
    let index = ui.painter().add(egui::Shape::Noop);
    let mut content = bounds.shrink(padding).intersect(bounds);
    let mut content_ui = ui.new_child(egui::UiBuilder::new().max_rect(content));
    // Let the label emit all its rows so the backing can fit their ink.
    content_ui.set_clip_rect(egui::Rect::from_min_max(
        egui::pos2(content.left(), f32::NEG_INFINITY),
        egui::pos2(content.right(), f32::INFINITY),
    ));
    let _ = view.show(&mut content_ui);

    let text_rect = ui.ctx().graphics_mut(|graphics| {
        let list = graphics.entry(ui.layer_id());
        let start = index.0 + 1;
        let ink = list
            .all_entries()
            .skip(start)
            .filter(|paint| {
                matches!(&paint.shape, egui::Shape::Text(text) if text.galley.mesh_bounds.is_positive())
            })
            .fold(egui::Rect::NOTHING, |rect, paint| {
                rect.union(paint.shape.visual_bounding_rect())
            });
        if !ink.is_positive() {
            return egui::Rect::NOTHING;
        }
        let needed_height = ink.height() + 2. * padding;
        let original_height = bounds.height();
        let height = original_height.max(needed_height.min(max_height));
        if height > original_height {
            bounds.max.y = bounds.top() + height;
        }
        content = bounds.shrink(padding).intersect(bounds);
        let overflow = needed_height > height;
        let dy = if overflow {
            content.top() - ink.top()
        } else {
            (content.bottom() - ink.bottom())
                .min(0.)
                .max(content.top() - ink.top())
        };
        let shift = egui::vec2(0., dy);
        let clip = if overflow {
            content
        } else {
            egui::Rect::from_min_max(
                egui::pos2(content.left(), bounds.top()),
                egui::pos2(content.right(), bounds.bottom()),
            )
        };
        for i in start..list.next_idx().0 {
            list.mutate_shape(egui::layers::ShapeIdx(i), |paint| {
                paint.shape.translate(shift);
                paint.clip_rect = clip;
            });
        }
        ink.translate(shift).intersect(clip)
    });
    // Sized cards fill their box. The other backings hug the visible ink.
    let rect = if text_rect.is_positive() && !fill_box {
        text_rect.expand(padding).intersect(bounds)
    } else {
        bounds
    };
    if let Some(fill) = backing {
        let mut painter = ui.painter().clone();
        painter.set_clip_rect(bounds);
        painter.set(index, egui::Shape::rect_filled(rect, 8., fill));
    }
    rect
}

fn plate_alignment(item: &Value) -> egui::Align2 {
    use egui::Align2;
    match item["anchor"]["edge"].as_str() {
        Some("top") => Align2::CENTER_TOP,
        Some("top-right") => Align2::RIGHT_TOP,
        Some("left") => Align2::LEFT_CENTER,
        Some("center") => Align2::CENTER_CENTER,
        Some("right") => Align2::RIGHT_CENTER,
        Some("bottom-left") => Align2::LEFT_BOTTOM,
        Some("bottom") => Align2::CENTER_BOTTOM,
        Some("bottom-right") => Align2::RIGHT_BOTTOM,
        // Top-left and window offsets both place the plate's origin.
        _ => Align2::LEFT_TOP,
    }
}

fn text_height_limit(item: &Value, rect: egui::Rect, output_height: f32) -> f32 {
    let anchor = &item["anchor"];
    let margin = |side| anchor["margin"][side].as_f64().unwrap_or(0.) as f32;
    let (top, bottom) = if anchor["edge"] == "center" {
        (0., output_height)
    } else {
        (margin("top"), output_height - margin("bottom"))
    };
    let height = match plate_alignment(item).y() {
        egui::Align::Min => bottom - rect.top(),
        egui::Align::Center => 2. * (rect.center().y - top).min(bottom - rect.center().y),
        egui::Align::Max => rect.bottom() - top,
    };
    height.max(0.)
}

/// Align the plate to the same edge of the box that geometry anchored.
/// Scaling about its original centre then translating keeps that centre fixed.
fn moved(
    item: &Value,
    rect: egui::Rect,
    plate: egui::Rect,
    values: &motion::Values,
) -> egui::emath::TSTransform {
    let offset = if plate == rect
        || (item["anchor"]["window"].is_object() && item["scene"]["kind"] == "title")
    {
        egui::Vec2::ZERO
    } else {
        plate_alignment(item)
            .align_size_within_rect(plate.size(), rect)
            .min
            - plate.min
    };
    let scaling = values.get(motion::Property::Scale) as f32;
    egui::emath::TSTransform {
        scaling,
        translation: offset
            + plate.center().to_vec2() * (1. - scaling)
            + egui::vec2(
                values.get(motion::Property::Tx) as f32,
                values.get(motion::Property::Ty) as f32,
            ),
    }
}

impl Program {
    fn snapshots(&self) -> Vec<Value> {
        self.host
            .as_ref()
            .and_then(|host| host.model["items"].as_array())
            .cloned()
            .unwrap_or_default()
    }
    fn motion(&self, item: &Value, elapsed: f64) -> (motion::Values, bool) {
        let Some(preset) = item["motion"]
            .as_str()
            .and_then(|name| self.presets.get(name))
        else {
            return (motion::Values::default(), false);
        };
        let duration = preset.timing.duration;
        let t = if item["phase"] == "exit" {
            (duration - elapsed).max(0.)
        } else {
            elapsed.min(duration)
        };
        (preset.sample(t), elapsed < duration)
    }
}

impl LayerProgram for Program {
    fn set_waker(&mut self, wake: crate::runtime::Wake) {
        if let Some(bundle) = self.bundle.take() {
            // Bus work must wake the event loop even with no output or while
            // every surface is detached. egui coalesces repaint requests
            // until its next pass, which an empty OSD never draws.
            let mut host = create(bundle, wake);
            crate::appearance::install_theme(&self.logic, &host.file_theme)
                .expect("OSD file theme");
            // Per-item views present the model, not Host's root view.
            host.headless = true;
            self.host = Some(host);
        }
    }

    fn wake_deadline(&self) -> Option<Instant> {
        let host = self.host.as_ref()?;
        [
            host.timers.deadline(),
            host.session
                .as_ref()
                .and_then(crate::session::Session::deadline),
            host.osd_layout_queries
                .iter()
                .map(layout::Query::deadline)
                .min(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn service(&mut self) {
        if let Some(host) = &mut self.host {
            let before = host.model.clone();
            let theme_before = crate::appearance::session_theme(&self.logic);
            host.pump(&self.logic);
            layout::Query::expire(&mut host.osd_layout_queries);
            if !host.osd_layout_queries.is_empty()
                && self.surfaces.is_empty()
                && host.model["items"].as_array().is_some_and(Vec::is_empty)
            {
                reply_layout(host, None, Default::default());
            }
            let theme = crate::appearance::session_theme(&self.logic);
            if host.model != before || theme != theme_before {
                for ctx in &self.surfaces {
                    crate::appearance::install_theme(ctx, &theme).expect("accepted OSD theme");
                    ctx.request_repaint();
                }
            }
        }
    }

    fn setup(&mut self, ctx: &egui::Context) {
        self.surfaces.push(ctx.clone());
        crate::icons::install(ctx);
        crate::appearance::install_theme(ctx, &crate::appearance::session_theme(&self.logic))
            .expect("OSD output theme");
    }

    fn presentation(&mut self, ctx: &egui::Context, info: &SurfaceInfo) -> LayerPresentation {
        let Some(host) = &self.host else {
            return LayerPresentation {
                visible: false,
                ..Default::default()
            };
        };
        let mut visible = false;
        let mut regions = Vec::new();
        let snapshots = self.snapshots();
        for item in &snapshots {
            if let Some(rect) = geometry(item, &host.model, info) {
                visible = true;
                if item["backing"] != "none" {
                    let key = (
                        info.output.clone().unwrap_or_default(),
                        item["id"].as_str().unwrap_or_default().to_owned(),
                    );
                    let entry = self.items.get(&key);
                    // A new phase starts its own clock, which `show` has not read yet.
                    let elapsed = entry
                        .filter(|entry| entry.epoch == item["epoch"].as_u64().unwrap_or(0))
                        .map(|entry| entry.initial_elapsed + entry.origin.elapsed().as_secs_f64())
                        .unwrap_or_else(|| item["elapsed_ms"].as_f64().unwrap_or(0.) / 1000.);
                    let (values, _) = self.motion(item, elapsed);
                    // Not painted yet: the whole box, for one frame.
                    let plate = entry
                        .and_then(|entry| entry.plate)
                        .map_or(rect, |plate| plate.translate(rect.min.to_vec2()));
                    // Points to logical pixels, as `osd.list` reports what is painted.
                    let drawn =
                        moved(item, rect, plate, &values).mul_rect(plate) * ctx.zoom_factor();
                    regions.push(pointer_region(drawn));
                }
            }
        }
        if let Some(host) = &mut self.host
            && host
                .osd_layout_queries
                .iter()
                .any(|query| wants_output(&query.filter, info.output.as_deref()))
        {
            if visible {
                ctx.request_repaint();
            } else if snapshots.is_empty() {
                // An empty overlay is detached and has no frame to submit.
                reply_layout(host, Some(info), Default::default());
            }
        }
        LayerPresentation {
            visible,
            input_regions: Some(regions),
            exclusive_zone: Some(-1),
            ..Default::default()
        }
    }

    fn strict_frame_callbacks(&self) -> bool {
        true
    }

    fn show(&mut self, ui: &mut egui::Ui, info: &SurfaceInfo) {
        self.painted_layout = self.host.as_ref().and_then(|host| {
            host.osd_layout_queries
                .iter()
                .any(|query| wants_output(&query.filter, info.output.as_deref()))
                .then(serde_json::Map::new)
        });
        let colours = Colours::resolve(&crate::appearance::session_theme(ui.ctx()));
        let presses = ui.input(|i| {
            i.events
                .iter()
                .filter(|e| matches!(e, egui::Event::PointerButton { pressed: true, .. }))
                .count()
        });
        if presses > 0
            && let Some(host) = &mut self.host
        {
            host.native_pointer_presses =
                host.native_pointer_presses.saturating_add(presses as u64);
        }
        let model = self
            .host
            .as_ref()
            .map(|h| h.model.clone())
            .unwrap_or(Value::Null);
        let output = info.output.clone().unwrap_or_default();
        let snapshots = self.snapshots();
        let keep: BTreeSet<String> = snapshots
            .iter()
            .filter_map(|i| i["id"].as_str().map(str::to_owned))
            .collect();
        self.items
            .retain(|(out, id), _| out != &output || keep.contains(id));
        for snapshot in snapshots {
            let Some(rect) = geometry(&snapshot, &model, info) else {
                continue;
            };
            let id = snapshot["id"].as_str().unwrap_or_default().to_owned();
            let key = (output.clone(), id.clone());
            let epoch = snapshot["epoch"].as_u64().unwrap_or(0);
            if !self.items.contains_key(&key) {
                let view = SceneView::with_model(
                    &self.scene_source,
                    json!({"text":"","title":"","kind":"caption","text_size":22}),
                )
                .expect("reviewed OSD scene");
                self.items.insert(
                    key.clone(),
                    Item {
                        epoch,
                        origin: Instant::now(),
                        initial_elapsed: snapshot["elapsed_ms"].as_f64().unwrap_or(0.) / 1000.,
                        scene: Value::Null,
                        view,
                        plate: None,
                    },
                );
            }
            let entry = self.items.get_mut(&key).unwrap();
            if entry.epoch != epoch {
                entry.epoch = epoch;
                entry.origin = Instant::now();
                entry.initial_elapsed = snapshot["elapsed_ms"].as_f64().unwrap_or(0.) / 1000.;
            }
            let elapsed = entry.initial_elapsed + entry.origin.elapsed().as_secs_f64();
            if entry.scene != snapshot["scene"] {
                entry.scene = snapshot["scene"].clone();
                entry
                    .view
                    .apply_model(entry.scene.clone())
                    .expect("validated literal scene model");
            }
            let (values, moving) = self.motion(&snapshot, elapsed);
            let scale = values.get(motion::Property::Scale) as f32;
            let opacity = values.get(motion::Property::Opacity) as f32;
            let draw_rect = rect;
            let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique(("osd", &id)));
            let mut child =
                ui.new_child(egui::UiBuilder::new().max_rect(draw_rect).layer_id(layer));
            let kind = snapshot["scene"]["kind"].as_str().unwrap_or_default();
            let shape = matches!(kind, "highlight" | "arrow");
            child.set_clip_rect(if shape {
                ui.clip_rect()
            } else if kind == "step" {
                draw_rect.expand(2.)
            } else {
                draw_rect
            });
            child.set_opacity(opacity);
            child.visuals_mut().override_text_color = Some(colours.ink);
            let dim = kind == "highlight" && snapshot["scene"]["dim"] == true;
            let mut plate = None;
            if kind == "highlight" {
                let painter = child.painter();
                if dim {
                    let screen = ui.clip_rect();
                    let hole = rect.intersect(screen);
                    for r in [
                        egui::Rect::from_min_max(screen.min, egui::pos2(screen.max.x, hole.min.y)),
                        egui::Rect::from_min_max(egui::pos2(screen.min.x, hole.max.y), screen.max),
                        egui::Rect::from_min_max(
                            egui::pos2(screen.min.x, hole.min.y),
                            egui::pos2(hole.min.x, hole.max.y),
                        ),
                        egui::Rect::from_min_max(
                            egui::pos2(hole.max.x, hole.min.y),
                            egui::pos2(screen.max.x, hole.max.y),
                        ),
                    ] {
                        painter.rect_filled(r, 0., colours.scrim);
                    }
                }
                painter.rect_stroke(
                    rect.expand(2.),
                    10.,
                    egui::Stroke::new(8., colours.fill),
                    egui::StrokeKind::Inside,
                );
                painter.rect_stroke(
                    rect,
                    8.,
                    egui::Stroke::new(4., colours.attention),
                    egui::StrokeKind::Inside,
                );
            } else if kind == "arrow" {
                let scene = &snapshot["scene"];
                let from = point(&scene["from"]);
                let to = point(&scene["to"]);
                let origin = rect.min - from.min(to);
                child.painter().arrow(
                    origin + from,
                    to - from,
                    egui::Stroke::new(8., colours.fill),
                );
                child.painter().arrow(
                    origin + from,
                    to - from,
                    egui::Stroke::new(4., colours.attention),
                );
                child.painter().text(
                    origin + from + egui::vec2(0., -12.),
                    egui::Align2::LEFT_BOTTOM,
                    scene["text"].as_str().unwrap_or_default(),
                    egui::FontId::proportional(22.),
                    colours.ink,
                );
            } else if kind == "step" {
                child
                    .painter()
                    .circle_filled(rect.center(), 34., colours.fill);
                child
                    .painter()
                    .circle_filled(rect.center(), 32., colours.attention);
                child.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    snapshot["scene"]["text"].as_str().unwrap_or_default(),
                    egui::FontId::proportional(28.),
                    colours.on_attention,
                );
            } else {
                let entry = self.items.get_mut(&key).unwrap();
                let backing = (snapshot["backing"] != "none").then_some(colours.fill);
                let fill_box = snapshot["scene"]["fill"] == true;
                plate = Some(show_text_item(
                    &mut child,
                    &mut entry.view,
                    draw_rect,
                    text_height_limit(&snapshot, rect, info.height as f32),
                    backing,
                    fill_box,
                ));
            }
            let entry = self.items.get_mut(&key).unwrap();
            let relative = plate.map(|p| p.translate(-rect.min.to_vec2()));
            if entry.plate != relative {
                entry.plate = relative;
                // The click region was set before this frame was laid out.
                ui.ctx().request_repaint();
            }
            let transform = moved(&snapshot, rect, plate.unwrap_or(rect), &values);
            #[allow(deprecated)]
            ui.ctx().transform_layer_shapes(layer, transform);
            if let Some(items) = &mut self.painted_layout {
                let (foreground, text, scrim) =
                    paint_bounds(ui.ctx(), layer, if dim { 4 } else { 0 });
                // Only a plate smaller than the box is pushed to its edge: the
                // box itself takes the motion alone.
                let layout_box = moved(&snapshot, rect, rect, &values)
                    .mul_rect(rect)
                    .union(transform.mul_rect(plate.unwrap_or(rect)));
                let zoom = egui::emath::TSTransform::from_scaling(ui.ctx().zoom_factor());
                let rect_json =
                    |rect: egui::Rect| crate::scene_layout::rect_json(zoom.mul_rect(rect));
                let bounds = |rect: egui::Rect| rect.is_positive().then(|| rect_json(rect));
                let anchor = &snapshot["anchor"];
                let anchor = if let Some(id) = anchor["window"]["id"].as_u64() {
                    let window = &model["windows"][id.to_string()];
                    json!({"window":{"id":id,"generation":window["generation"],
                        "x":point(window).x,"y":point(window).y}, "offset":anchor["offset"]})
                } else {
                    json!({"output":info.output,"edge":anchor["edge"],"margin":anchor["margin"]})
                };
                items.insert(
                    id,
                    json!({
                        "kind":kind, "rect":rect_json(layout_box),
                        "drawn_bounds":bounds(foreground.union(scrim)),
                        "foreground_bounds":bounds(foreground),
                        "text_rect":bounds(text), "dim_bounds":bounds(scrim),
                        "opacity":opacity, "scale":scale, "anchor":anchor,
                    }),
                );
            }
            if moving {
                ui.ctx().request_repaint_after(Duration::from_millis(16));
            }
        }
    }

    fn presented(&mut self, info: &SurfaceInfo) {
        if let (Some(host), Some(items)) = (&mut self.host, self.painted_layout.take()) {
            reply_layout(host, Some(info), items);
        }
    }

    fn paint_skipped(&mut self, _info: &SurfaceInfo) {
        self.painted_layout = None;
    }

    fn should_close(&self) -> bool {
        if self.host.as_ref().is_some_and(|h| {
            h.require_bus
                && h.bus
                    .registration_failed
                    .load(std::sync::atomic::Ordering::Acquire)
        }) {
            std::process::exit(1);
        }
        self.host.as_ref().is_some_and(|h| {
            h.bus
                .close_requested
                .load(std::sync::atomic::Ordering::Acquire)
        })
    }

    fn removed(&mut self, ctx: &egui::Context, info: &SurfaceInfo) {
        self.surfaces.retain(|surface| surface != ctx);
        let output = info.output.clone().unwrap_or_default();
        self.items.retain(|(out, _), _| out != &output);
    }
}

pub(super) fn run(bundle: Bundle) {
    let mut options = LayerOptions::background("viu-osd");
    options.layer = crate::layer::Layer::Overlay;
    let scene_source = bundle.scene.clone();
    let program = Program {
        bundle: Some(bundle),
        host: None,
        logic: egui::Context::default(),
        surfaces: Vec::new(),
        items: BTreeMap::new(),
        presets: motion::presets()
            .into_iter()
            .map(|p| (p.name.clone(), p))
            .collect(),
        scene_source,
        painted_layout: None,
    };
    if let Err(error) = crate::layer::run(options, program) {
        eprintln!("viu OSD: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mesh_bounds_trim_a_clipped_subpixel_tip() {
        let mut mesh = egui::Mesh::default();
        for pos in [egui::pos2(0., 0.), egui::pos2(0., 1.), egui::pos2(8., 0.1)] {
            mesh.colored_vertex(pos, egui::Color32::WHITE);
        }
        mesh.add_triangle(0, 1, 2);
        let clip = egui::Rect::from_min_max(egui::pos2(1., 0.), egui::pos2(10., 2.));
        assert_eq!(
            mesh_pixel_bounds(&mesh, clip, 1.),
            egui::Rect::from_min_max(egui::pos2(1., 0.), egui::pos2(4., 1.))
        );
    }

    fn contrast(a: egui::Color32, b: egui::Color32) -> f64 {
        let luminance = |c: egui::Color32| {
            let c = c.to_srgba_unmultiplied();
            let linear = |v: u8| {
                let v = f64::from(v) / 255.;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(c[0]) + 0.7152 * linear(c[1]) + 0.0722 * linear(c[2])
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn osd_colours_follow_mode_and_meet_quantised_contrast() {
        let ctx = egui::Context::default();
        for scheme in design::Scheme::ALL {
            let mut fills = Vec::new();
            for mode in [design::Mode::Dark, design::Mode::Light] {
                let theme = toolkit::Theme::for_context(design::DesignContext {
                    scheme,
                    mode,
                    ..Default::default()
                });
                let c = Colours::resolve(&theme);
                crate::appearance::install_theme(&ctx, &theme).unwrap();
                assert_eq!(
                    crate::appearance::colour(&ctx, "panel.foreground"),
                    Some(c.ink)
                );
                assert_eq!(
                    crate::appearance::colour(&ctx, "panel.background"),
                    Some(c.fill)
                );
                assert_eq!(
                    Some(c.fill),
                    crate::appearance::scene_colour(&theme, "panel.background")
                );
                assert_eq!(
                    Some(c.ink),
                    crate::appearance::scene_colour(&theme, "panel.foreground")
                );
                assert!(contrast(c.fill, c.ink) >= 4.5);
                assert!(contrast(c.attention, c.fill) >= 3.);
                assert!(contrast(c.attention, c.on_attention) >= 4.5);
                let extreme = if mode == design::Mode::Dark {
                    egui::Color32::BLACK
                } else {
                    egui::Color32::WHITE
                };
                assert!(contrast(c.attention, extreme) >= 3.);
                let rgba = c.fill.to_srgba_unmultiplied();
                let alpha = c.scrim.a();
                let dim = |v: u8| ((u32::from(v) * u32::from(255 - alpha) + 127) / 255) as u8;
                let dimmed = egui::Color32::from_rgb(dim(rgba[0]), dim(rgba[1]), dim(rgba[2]));
                assert!(
                    contrast(c.attention, dimmed) >= 3.,
                    "{} {}",
                    scheme.name(),
                    mode.name()
                );
                assert_eq!(
                    c.scrim.to_srgba_unmultiplied(),
                    [0, 0, 0, if mode == design::Mode::Dark { 144 } else { 80 }]
                );
                println!(
                    "OSD_COLOURS {} {} fill={:?} ink={:?} attention={:?} digits={:?} scrim={:?} text={:.3} attention_surface={:.3} digits_badge={:.3} attention_dim={:.3}",
                    scheme.name(),
                    mode.name(),
                    c.fill.to_srgba_unmultiplied(),
                    c.ink.to_srgba_unmultiplied(),
                    c.attention.to_srgba_unmultiplied(),
                    c.on_attention.to_srgba_unmultiplied(),
                    c.scrim.to_srgba_unmultiplied(),
                    contrast(c.fill, c.ink),
                    contrast(c.attention, c.fill),
                    contrast(c.attention, c.on_attention),
                    contrast(c.attention, dimmed)
                );
                fills.push(c.fill);
            }
            assert_ne!(fills[0], fills[1]);
        }
    }

    /// The shipped application with no Bus, started.
    fn started() -> Program {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/osd");
        let mut bundle = Bundle::load(&root, &[]).unwrap();
        bundle.manifest.bus = false;
        bundle.manifest.require_bus = false;
        bundle.manifest.follow_settings = false;
        let mut program = Program {
            scene_source: bundle.scene.clone(),
            bundle: Some(bundle),
            host: None,
            logic: egui::Context::default(),
            surfaces: Vec::new(),
            items: BTreeMap::new(),
            presets: BTreeMap::new(),
            painted_layout: None,
        };
        program.set_waker(Arc::new(|| {}));
        let until = Instant::now() + Duration::from_secs(10);
        while !program.host.as_ref().unwrap().ready {
            program.service();
            assert!(Instant::now() < until, "OSD logic startup timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
        program
    }

    fn accepted(program: &mut Program, command: &str, args: Value) {
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        program.host.as_mut().unwrap().dispatch(
            command.into(),
            args,
            BTreeMap::from([
                ("broker_origin".into(), "local".into()),
                ("from".into(), "test".into()),
            ]),
            Some(tx),
        );
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            program.service();
            if let Ok((rc, body)) = rx.try_recv() {
                assert_eq!(rc, 0, "{body}");
                break;
            }
            assert!(Instant::now() < until, "{command} timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn only_the_painted_backing_takes_the_pointer() {
        let mut program = started();
        program.presets = motion::presets()
            .into_iter()
            .map(|preset| (preset.name.clone(), preset))
            .collect();
        let info = SurfaceInfo {
            output: Some("HEADLESS-1".into()),
            width: 1536,
            height: 864,
            scale: 1.,
        };
        let ctx = egui::Context::default();
        program.setup(&ctx);
        let fill = Colours::resolve(&crate::appearance::session_theme(&ctx)).fill;
        let regions =
            |program: &mut Program| program.presentation(&ctx, &info).input_regions.unwrap();
        // The painted backing, and whether another frame was asked for at once.
        let draw = |program: &mut Program| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(info.width as f32, info.height as f32),
                )),
                ..Default::default()
            };
            let output = ctx.run_ui(input, |ui| program.show(ui, &info));
            let zoom = ctx.zoom_factor();
            let backing = output.shapes.iter().find_map(|paint| match &paint.shape {
                egui::Shape::Rect(rect) if rect.fill == fill => {
                    Some(pointer_region(rect.rect * zoom))
                }
                _ => None,
            });
            let again = output.viewport_output[&egui::ViewportId::ROOT]
                .repaint_delay
                .is_zero();
            output.drop_without_applying_deltas();
            (backing, again)
        };
        let scene = |text| json!({"kind":"caption","text":text,"width":600,"height":80});
        accepted(
            &mut program,
            "osd.show",
            json!({"id":"plate","scene":scene("Short"),"exit":"up",
                "anchor":{"output":"HEADLESS-1","edge":"bottom","margin":72}}),
        );
        // Nothing is painted yet, so the whole box takes the pointer.
        assert_eq!(regions(&mut program), [(468, 712, 600, 80)]);
        let (short, _) = draw(&mut program);
        let short = short.expect("a painted backing");
        assert!(short.2 < 200, "a short line has a short backing: {short:?}");
        assert_eq!(regions(&mut program), [short]);
        // At rest it asks for no more frames.
        assert!((0..8).any(|_| !draw(&mut program).1), "it never settles");
        assert_eq!(regions(&mut program), [short]);
        // A backing that changed since the last frame asks for one more by itself.
        for item in program.items.values_mut() {
            item.plate = None;
        }
        assert!(draw(&mut program).1, "the new region needs another frame");
        assert_eq!(regions(&mut program), [short]);
        // The region follows a new text, one frame later.
        accepted(
            &mut program,
            "osd.update",
            json!({"id":"plate","scene":scene("A line that is a good deal longer")}),
        );
        let long = draw(&mut program).0.expect("a painted backing");
        assert!(long.2 > short.2 + 100, "{short:?} {long:?}");
        assert_eq!(regions(&mut program), [long]);
        // Regions are logical pixels, whatever the zoom.
        ctx.set_zoom_factor(0.5);
        draw(&mut program);
        let zoomed = draw(&mut program).0.expect("a painted backing");
        assert!(zoomed.2 < long.2 * 3 / 4, "{long:?} {zoomed:?}");
        assert_eq!(regions(&mut program), [zoomed]);
        ctx.set_zoom_factor(1.);
        draw(&mut program);
        // A step has no text backing: its box takes the pointer again.
        accepted(
            &mut program,
            "osd.update",
            json!({"id":"plate","scene":{"kind":"step","text":"2"}}),
        );
        draw(&mut program);
        assert_eq!(regions(&mut program), [(736, 728, 64, 64)]);
        // Hidden after a long time at rest, it leaves from where it is painted.
        for item in program.items.values_mut() {
            item.initial_elapsed += 60.;
        }
        accepted(&mut program, "osd.hide", json!({"id":"plate"}));
        let item = &mut program.host.as_mut().unwrap().model["items"][0];
        assert_eq!(item["phase"], "exit");
        item["elapsed_ms"] = json!(0);
        assert_eq!(regions(&mut program), [(736, 728, 64, 64)]);
    }

    #[test]
    fn behaviour_and_expiry_work_without_any_output_or_egui_pass() {
        let mut program = started();
        let until = Instant::now() + Duration::from_secs(10);
        accepted(
            &mut program,
            "osd.show",
            json!({"id":"no-output","scene":{"kind":"caption","text":"Expires without a surface"},
                "anchor":{"output":"absent-output","edge":"bottom"},"duration_ms":1000}),
        );
        assert!(
            program.wake_deadline().is_some(),
            "model={}, error={}",
            program.host.as_ref().unwrap().model,
            program.host.as_ref().unwrap().error
        );
        loop {
            program.service();
            let host = program.host.as_ref().unwrap();
            assert!(host.error.is_empty(), "{}", host.error);
            if host.model["items"].as_array().unwrap().is_empty() {
                break;
            }
            assert!(Instant::now() < until, "OSD expiry timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(program.wake_deadline().is_none(), "empty OSD must disarm");
        // The real Mix owner retries failed watch setup even without outputs.
        program.host.as_mut().unwrap().dispatch(
            "osd.notice".into(),
            json!({"command":"bus.connected"}),
            BTreeMap::new(),
            None,
        );
        while program.wake_deadline().is_none() {
            program.service();
            assert!(
                Instant::now() < until,
                "failed subscription setup must arm retry"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        let first = program.wake_deadline().unwrap();
        assert!(first > Instant::now());
        while program.wake_deadline().is_none_or(|at| at <= first) {
            program.service();
            assert!(
                Instant::now() < until,
                "failed setup must retry with backoff"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            program
                .wake_deadline()
                .unwrap()
                .duration_since(Instant::now())
                > Duration::from_millis(300)
        );
        program.host.as_mut().unwrap().dispatch(
            "osd.notice".into(),
            json!({"command":"bus.disconnected"}),
            BTreeMap::new(),
            None,
        );
        while program.wake_deadline().is_some() {
            program.service();
            assert!(Instant::now() < until, "disconnect must cancel setup retry");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn shipped_bundle_loads_and_renders_each_literal_scene_kind() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/osd");
        let bundle = Bundle::load(&root, &[]).expect("shipped OSD bundle and Bus surface validate");
        assert_eq!(bundle.manifest.surface, "osd");
        for (kind, title, size) in [
            ("title", "", 30),
            ("caption", "", 22),
            ("card", "Card title", 22),
        ] {
            let mut view = SceneView::with_model(
                &bundle.scene,
                json!({"kind":kind,"title":title,"text":"Literal OSD text","text_size":size,"title_size":24}),
            )
            .expect("shipped scene accepts item model");
            let context = egui::Context::default();
            crate::appearance::install_theme(&context, &toolkit::Theme::embedded()).unwrap();
            let output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(480., 160.),
                    )),
                    ..Default::default()
                },
                |ui| {
                    let _ = view.show(ui);
                },
            );
            assert!(!output.shapes.is_empty(), "{kind} scene draws content");
            output.drop_without_applying_deltas();
        }
    }

    mod placement {
        use super::*;
        use egui::{Pos2, Rect, pos2, vec2};

        struct Frame {
            program: Program,
            ctx: egui::Context,
        }

        impl Frame {
            fn new(scene: Value, edge: &str, margin: u32) -> Self {
                Self::at_text_scale(scene, edge, margin, 1.)
            }

            fn at_text_scale(scene: Value, edge: &str, margin: u32, scale: f64) -> Self {
                let mut program = started();
                let ctx = egui::Context::default();
                if scale != 1. {
                    Self::install_text_scale(&mut program, scale);
                }
                program.setup(&ctx);
                accepted(
                    &mut program,
                    "osd.show",
                    json!({"id":"test","scene":scene,
                        "anchor":{"output":"HEADLESS-1","edge":edge,"margin":margin}}),
                );
                Self { program, ctx }
            }

            fn caption(edge: &str, margin: u32) -> Self {
                Self::new(json!({"kind":"caption","text":"Short"}), edge, margin)
            }

            fn anchor_to_window(&mut self) {
                let model = &mut self.program.host.as_mut().unwrap().model;
                model["windows"] = json!({"1":{"generation":7,"visible":true,
                    "output":"HEADLESS-1","x":100,"y":200}});
                model["items"][0]["anchor"] =
                    json!({"window":{"id":1,"generation":7},"offset":{"x":520,"y":24}});
            }

            fn draw(&mut self) -> Value {
                let (item, _) = self.draw_with_shapes();
                let rect = bounds(&item["rect"]);
                let drawn = bounds(&item["drawn_bounds"]);
                assert!(rect.expand(0.5).contains_rect(drawn), "{item}");
                item
            }

            fn install_text_scale(program: &mut Program, scale: f64) {
                let host = program.host.as_mut().unwrap();
                let snapshot = json!({"state":{"values":{"accessibility.text_scale":scale}}});
                host.last_ui = crate::appearance::install_session(
                    &program.logic,
                    &snapshot,
                    &host.app,
                    &host.file_theme,
                    &host.last_ui,
                )
                .unwrap();
                let theme = crate::appearance::session_theme(&program.logic);
                for ctx in &program.surfaces {
                    crate::appearance::install_theme(ctx, &theme).unwrap();
                }
            }

            fn surface() -> SurfaceInfo {
                SurfaceInfo {
                    output: Some("HEADLESS-1".into()),
                    width: 1536,
                    height: 864,
                    scale: 2.5,
                }
            }

            fn draw_with_shapes(&mut self) -> (Value, Vec<egui::epaint::ClippedShape>) {
                let info = Self::surface();
                let mut input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        Pos2::ZERO,
                        vec2(info.width as f32, info.height as f32),
                    )),
                    ..Default::default()
                };
                input
                    .viewports
                    .get_mut(&egui::ViewportId::ROOT)
                    .unwrap()
                    .native_pixels_per_point = Some(info.scale);
                let (reply, mut rx) = tokio::sync::oneshot::channel();
                let request = crate::native_bus::Request {
                    dispatch: Default::default(),
                    from: "test".into(),
                    command: "osd.scene.layout".into(),
                    args: json!({}),
                    body: "{}".into(),
                    headers: Default::default(),
                    caller: None,
                    generation: 1,
                    reply,
                    close_after_reply: Default::default(),
                    delivery: Default::default(),
                    deferred: Default::default(),
                };
                self.program
                    .host
                    .as_mut()
                    .unwrap()
                    .request(request, &self.ctx);
                let mut output = self.ctx.run_ui(input, |ui| self.program.show(ui, &info));
                let shapes = std::mem::take(&mut output.shapes);
                output.drop_without_applying_deltas();
                self.program.presented(&info);
                let (rc, result) = rx.try_recv().unwrap();
                assert_eq!(rc, 0, "{result}");
                (result["items"]["test"].clone(), shapes)
            }

            fn drawn(&mut self) -> Rect {
                bounds(&self.draw()["drawn_bounds"])
            }
        }

        fn bounds(value: &Value) -> Rect {
            let n = |key: &str| value[key].as_f64().unwrap() as f32;
            Rect::from_min_size(pos2(n("x"), n("y")), vec2(n("width"), n("height")))
        }

        fn near(actual: Pos2, expected: Pos2) {
            let delta = actual - expected;
            assert!(
                delta.x.abs() <= 0.5 && delta.y.abs() <= 0.5,
                "{actual:?} expected {expected:?}"
            );
        }

        #[test]
        fn captions_keep_main_pixel_positions_at_text_scale_one() {
            // Pixel bounds observed on main with a 72 px bottom margin at device scale 2.5.
            let single_line = "Notifications grow with the text size";
            let single_backing = [571.2, 746., 393.6, 46.];
            let single_ink = [583.6, 758.4, 369.2, 21.6];
            let mut failures = Vec::new();
            for (scene, backing, ink) in [
                (
                    json!({"kind":"caption","text":single_line}),
                    single_backing,
                    single_ink,
                ),
                (
                    json!({"kind":"caption","text":single_line,"height":80}),
                    single_backing,
                    single_ink,
                ),
                (
                    json!({"kind":"caption","text":"Notifications grow, too\nand every line stays","width":960,"height":160}),
                    [639.6, 719.2, 256.4, 72.8],
                    [652., 731.6, 232., 48.4],
                ),
            ] {
                for transparent in [false, true] {
                    let mut frame = Frame::new(scene.clone(), "bottom", 72);
                    if transparent {
                        accepted(
                            &mut frame.program,
                            "osd.update",
                            json!({"id":"test","backing":"none","pointer_input":false}),
                        );
                    }
                    let item = frame.draw();
                    let expected_backing = if transparent { ink } else { backing };
                    for (field, expected) in
                        [("drawn_bounds", expected_backing), ("text_rect", ink)]
                    {
                        let actual = bounds(&item[field]);
                        let actual = [actual.min.x, actual.min.y, actual.width(), actual.height()];
                        // Allow only the floating-point error in the logical pixel conversion.
                        if actual
                            .into_iter()
                            .zip(expected)
                            .any(|(actual, expected)| (actual - expected).abs() > 0.001)
                        {
                            failures.push(format!(
                                "{scene}, transparent={transparent}, {field}: {actual:?} expected {expected:?}"
                            ));
                        }
                    }
                }
            }
            assert!(failures.is_empty(), "{}", failures.join("\n"));
        }

        #[test]
        fn fitting_large_captions_keep_main_pixel_positions() {
            // Measured on main with the same 72 px margin and 2.5 device scale.
            let scene = json!({"kind":"caption","text":"Notifications grow, too\nand every line stays","width":960,"height":160});
            for (scale, edge, backing, ink) in [
                (
                    1.5,
                    "top",
                    [581.6, 71.6, 372.4, 96.4],
                    [594., 84., 348., 72.],
                ),
                (
                    1.5,
                    "bottom",
                    [581.6, 695.6, 372.4, 96.4],
                    [594., 708., 348., 72.],
                ),
                (
                    2.,
                    "top",
                    [523.6, 71.6, 488.4, 120.4],
                    [536., 84., 464., 96.],
                ),
                (
                    2.,
                    "bottom",
                    [523.6, 671.6, 488.4, 120.4],
                    [536., 684., 464., 96.],
                ),
            ] {
                let item = Frame::at_text_scale(scene.clone(), edge, 72, scale).draw();
                for (field, [x, y, width, height]) in
                    [("drawn_bounds", backing), ("text_rect", ink)]
                {
                    let actual = bounds(&item[field]);
                    let expected = Rect::from_min_size(pos2(x, y), vec2(width, height));
                    assert!(
                        (actual.min - expected.min).length() < 0.001
                            && (actual.max - expected.max).length() < 0.001,
                        "scale {scale}, {edge}, {field}: {actual:?} expected {expected:?}"
                    );
                }
            }
        }

        #[test]
        fn caption_growth_respects_anchors_and_margins() {
            let info = Frame::surface();
            let top_margin = 36.;
            let bottom_margin = 70.;
            let words = ["Keep every word"; 20].join("\n");
            let mut failures = Vec::new();
            // Center ignores margins. Left's vertical placement is symmetric about the
            // output centre, so the larger bottom margin limits both sides.
            let output_bottom = info.height as f32;
            for (edge, top, bottom) in [
                ("top", top_margin, output_bottom - bottom_margin),
                ("bottom", top_margin, output_bottom - bottom_margin),
                ("center", 0., output_bottom),
                ("left", bottom_margin, output_bottom - bottom_margin),
            ] {
                let scene = json!({"kind":"caption","text":words,"height":80});
                let mut frame = Frame::at_text_scale(scene, edge, 0, 2.);
                accepted(
                    &mut frame.program,
                    "osd.update",
                    json!({"id":"test","anchor":{"output":info.output,"edge":edge,
                        "margin":{"top":top_margin,"bottom":bottom_margin}}}),
                );
                let (item, shapes) = frame.draw_with_shapes();
                let plate = bounds(&item["drawn_bounds"]);
                let ink = bounds(&item["text_rect"]);
                let text_is_clipped = shapes.iter().any(|paint| {
                    matches!(&paint.shape, egui::Shape::Text(shape) if shape.galley.rows.len() == 20)
                        && !paint.clip_rect.contains_rect(paint.shape.visual_bounding_rect())
                });
                if (plate.top() - top).abs() > 0.001
                    || (plate.bottom() - bottom).abs() > 0.001
                    || !plate.contains_rect(ink)
                    || ink.height() < plate.height() - 48.
                    || !text_is_clipped
                {
                    failures.push(format!(
                        "{edge}: backing {plate:?}, text {ink:?}, clipped {text_is_clipped}"
                    ));
                }
            }
            assert!(failures.is_empty(), "{}", failures.join("\n"));
        }

        #[test]
        fn transparent_caption_growth_stays_inside_reported_rect() {
            let scene =
                json!({"kind":"caption","text":"Notifications grow\nKeep every line","height":80});
            let margin = 72;
            let mut frame = Frame::at_text_scale(scene, "bottom", margin, 2.);
            let backed = frame.draw();
            accepted(
                &mut frame.program,
                "osd.update",
                json!({"id":"test","backing":"none","pointer_input":false}),
            );
            let (plain, _) = frame.draw_with_shapes();
            let rect = bounds(&plain["rect"]);
            let ink = bounds(&plain["drawn_bounds"]);
            assert!(rect.height() > 80. && ink.is_positive(), "{plain}");
            assert!(rect.contains_rect(ink), "{plain}");
            assert_eq!(plain["drawn_bounds"], backed["text_rect"]);
            assert!(
                (bounds(&backed["drawn_bounds"]).bottom()
                    - (Frame::surface().height - margin) as f32)
                    .abs()
                    < 0.001
            );
        }

        #[test]
        fn captions_fit_when_shown_or_resized_at_each_text_scale() {
            let mut failures = Vec::new();
            for words in [
                "Notifications grow",
                "Notifications grow, too",
                "Notifications grow\nKeep every line",
            ] {
                for height in [None, Some(24), Some(80), Some(160)] {
                    let mut scene = json!({"kind":"caption","text":words});
                    if let Some(height) = height {
                        scene["height"] = json!(height);
                    }
                    for scale in [1., 1.5, 2.] {
                        let margin = 62;
                        let bottom = (Frame::surface().height - margin) as f32;
                        let mut fresh =
                            Frame::at_text_scale(scene.clone(), "bottom", margin, scale);
                        let mut live = Frame::at_text_scale(
                            scene.clone(),
                            "bottom",
                            margin,
                            if scale == 1. { 2. } else { 1. },
                        );
                        live.draw_with_shapes();
                        Frame::install_text_scale(&mut live.program, scale);
                        let rows = if words == "Notifications grow, too" && scale == 2. {
                            2
                        } else {
                            words.lines().count()
                        };
                        let mut measurements = Vec::new();
                        for (mode, frame) in [("fresh", &mut fresh), ("live", &mut live)] {
                            assert_eq!(toolkit::ui_scale::of(&frame.ctx).text_scale, scale);
                            let (item, shapes) = frame.draw_with_shapes();
                            let plate = bounds(&item["drawn_bounds"]);
                            let text = shapes.iter().find_map(|paint| match &paint.shape {
                                egui::Shape::Text(text) if text.galley.job.text == words => {
                                    Some((text, paint))
                                }
                                _ => None,
                            });
                            let ink = text.map(|(_, paint)| paint.shape.visual_bounding_rect());
                            let case =
                                format!("{words:?}, height {height:?}, scale {scale}, {mode}");
                            let fits = text.is_some_and(|(text, paint)| {
                                let ink = paint.shape.visual_bounding_rect();
                                text.galley.rows.len() == rows
                                    && f64::from(text.galley.job.sections[0].format.font_id.size)
                                        == 22. * scale
                                    && ink.is_positive()
                                    && paint.clip_rect.contains_rect(ink)
                                    && plate.expand(0.5).contains_rect(ink)
                                    && (ink.center().y - plate.center().y).abs() <= 0.5
                            });
                            if item["text_rect"].is_null()
                                || !fits
                                || (plate.bottom() - bottom).abs() > 0.5
                            {
                                let clip = text.map(|(_, paint)| paint.clip_rect);
                                let actual_rows = text.map(|(shape, _)| shape.galley.rows.len());
                                failures.push(format!(
                                    "{case}: ink {ink:?}, clip {clip:?}, rows {actual_rows:?}, layout {item}"
                                ));
                            }
                            if ink.is_some_and(|ink| {
                                (plate.height() - (ink.height() + 24.)).abs() > 0.5
                            }) {
                                failures.push(format!("{case}: backing {plate:?}"));
                            }
                            measurements.push((ink, item["text_rect"].clone()));
                        }
                        if measurements[0] != measurements[1] {
                            failures.push(format!(
                                "{words:?}, height {height:?}, scale {scale}: {measurements:?}"
                            ));
                        }
                    }
                }
            }
            assert!(failures.is_empty(), "{}", failures.join("\n"));
        }

        #[test]
        fn bottom_caption_at_both_widths() {
            let wide = json!({"kind":"caption","text":"Short","width":960});
            for mut frame in [Frame::caption("bottom", 72), Frame::new(wide, "bottom", 72)] {
                let r = frame.drawn();
                near(r.min, pos2(728.4, 750.4));
                near(r.max, pos2(807.6, 792.));
            }
        }

        #[test]
        fn bottom_title() {
            let r = Frame::new(json!({"kind":"title","text":"Short"}), "bottom", 72).drawn();
            near(r.min, pos2(718.6, 744.8));
            near(r.max, pos2(817.4, 792.));
        }

        #[test]
        fn bottom_right_caption() {
            let r = Frame::caption("bottom-right", 72).drawn();
            near(r.min, pos2(1384.8, 750.4));
            near(r.max, pos2(1464., 792.));
        }

        #[test]
        fn top_left_left_and_centre() {
            near(Frame::caption("top-left", 16).drawn().min, pos2(16., 16.));
            let r = Frame::caption("left", 16).drawn();
            near(r.min, pos2(16., 411.2));
            near(r.max, pos2(95.2, 452.8));
            near(
                Frame::caption("center", 99).drawn().center(),
                pos2(768., 432.),
            );
        }

        #[test]
        fn window_anchors_keep_only_the_title_box() {
            for kind in ["card", "caption", "title"] {
                let mut frame = Frame::new(json!({"kind":kind,"text":"Short"}), "bottom", 72);
                frame.anchor_to_window();
                let r = frame.drawn();
                if kind == "title" {
                    // The ink rounds one device pixel right of the middle.
                    near(r.center(), pos2(860.4, 264.));
                } else {
                    near(r.min, pos2(620., 224.));
                }
            }
        }

        #[test]
        fn sized_card() {
            let card = json!({"kind":"card","text":"Short","width":352,"height":212});
            let r = Frame::new(card, "bottom-right", 16).drawn();
            near(r.min, pos2(1168., 636.));
            near(r.max, pos2(1520., 848.));
        }

        #[test]
        fn fitting_cards_and_titles_keep_main_pixel_positions() {
            // Measured on main at text scale 1 and device scale 2.5.
            let mut failures = Vec::new();
            for (scene, edge, window, backing, ink) in [
                (
                    json!({"kind":"card","text":"Hi","width":480}),
                    "top",
                    false,
                    [528., 72., 480., 160.],
                    [541.6, 121.6, 18.8, 17.2],
                ),
                (
                    json!({"kind":"card","text":"Hi","width":480,"height":1024}),
                    "top",
                    false,
                    [528., 72., 480., 792.],
                    [541.6, 121.6, 18.8, 17.2],
                ),
                (
                    json!({"kind":"card","title":"Status","text":"Hi","width":480}),
                    "top",
                    false,
                    [528., 72., 480., 160.],
                    [540.8, 90., 72.8, 48.8],
                ),
                (
                    json!({"kind":"card","text":"Hi"}),
                    "top",
                    false,
                    [746.4, 71.6, 42.8, 41.6],
                    [758.8, 84., 18.8, 17.2],
                ),
                (
                    json!({"kind":"title","text":"Short"}),
                    "bottom",
                    false,
                    [718.4, 744.8, 98.8, 47.2],
                    [730.8, 757.2, 74.4, 22.8],
                ),
                (
                    json!({"kind":"title","text":"Short"}),
                    "top",
                    true,
                    // One device pixel right of main since each line of a
                    // title is centred, not only their block.
                    [811.2, 240.4, 98.8, 47.6],
                    [823.6, 252.8, 74.4, 22.8],
                ),
            ] {
                let mut frame = Frame::new(scene.clone(), edge, 72);
                if window {
                    frame.anchor_to_window();
                }
                let item = frame.draw();
                for (field, expected) in [("drawn_bounds", backing), ("text_rect", ink)] {
                    let actual = bounds(&item[field]);
                    let actual = [actual.min.x, actual.min.y, actual.width(), actual.height()];
                    if actual
                        .into_iter()
                        .zip(expected)
                        .any(|(actual, expected)| (actual - expected).abs() > 0.001)
                    {
                        failures.push(format!(
                            "{scene}, window={window}, {field}: {actual:?} expected {expected:?}"
                        ));
                    }
                }
            }
            assert!(failures.is_empty(), "{}", failures.join("\n"));
        }

        #[test]
        fn oversized_caller_card_keeps_its_height() {
            let height = 1024.;
            let margin = 72;
            let scene = json!({"kind":"card","text":"Hi","width":480,"height":height});
            let mut frame = Frame::new(scene, "top", margin);
            let (item, shapes) = frame.draw_with_shapes();
            let layout = bounds(&item["rect"]);
            let backing = shapes
                .iter()
                .find_map(|paint| match &paint.shape {
                    egui::Shape::Rect(shape) if shape.fill != egui::Color32::TRANSPARENT => {
                        Some(shape.rect)
                    }
                    _ => None,
                })
                .expect("card backing");
            assert_eq!(backing, layout);
            assert_eq!(backing.height(), height);
            let drawn = bounds(&item["drawn_bounds"]);
            assert!((drawn.top() - margin as f32).abs() < 0.001, "{item}");
            assert!(
                (drawn.bottom() - Frame::surface().height as f32).abs() < 0.001,
                "{item}"
            );
        }

        #[test]
        fn a_line_that_fits_moves_up_into_its_box() {
            // The card keeps its empty heading line, which at this text size
            // starts the body below the box. The words fit, so the box stays.
            let scene = json!({"kind":"card","text":"Hi","width":480,"height":80});
            let mut frame = Frame::at_text_scale(scene, "top", 72, 2.);
            let (item, shapes) = frame.draw_with_shapes();
            let plate = bounds(&item["drawn_bounds"]);
            assert!((plate.height() - 80.).abs() < 0.001, "{item}");
            let (ink, clip) = shapes
                .iter()
                .find_map(|paint| match &paint.shape {
                    egui::Shape::Text(text) if text.galley.job.text == "Hi" => {
                        Some((paint.shape.visual_bounding_rect(), paint.clip_rect))
                    }
                    _ => None,
                })
                .expect("card text");
            assert!(clip.contains_rect(ink), "ink {ink:?}, clip {clip:?}");
            assert!(
                plate.shrink(11.5).contains_rect(ink),
                "ink {ink:?}, backing {plate:?}"
            );
        }

        #[test]
        fn titles_and_cards_wrap_and_grow_to_fit() {
            let title = "Screen recording started";
            let card_body = "Screen recording is about to start and every word should stay visible";
            let card_heading = "Screen recording is about to start";
            let mut failures = Vec::new();
            for (scene, wrapped, window) in [
                (json!({"kind":"title","text":title}), title, false),
                (json!({"kind":"title","text":title}), title, true),
                (
                    json!({"kind":"card","text":card_body,"height":80}),
                    card_body,
                    false,
                ),
                (
                    json!({"kind":"card","title":card_heading,"text":"Hi","height":80}),
                    card_heading,
                    false,
                ),
            ] {
                let margin = 72;
                let mut frame = Frame::at_text_scale(scene.clone(), "bottom", margin, 2.);
                if window {
                    frame.anchor_to_window();
                }
                let (item, shapes) = frame.draw_with_shapes();
                let plate = bounds(&item["drawn_bounds"]);
                let mut found_wrapped = false;
                let mut found_body = false;
                for paint in shapes {
                    if let egui::Shape::Text(text) = &paint.shape
                        && text.galley.mesh_bounds.is_positive()
                    {
                        if text.galley.job.text == wrapped {
                            found_wrapped = text.galley.rows.len() > 1;
                        }
                        found_body |= scene["text"] == text.galley.job.text.as_str();
                        let ink = paint.shape.visual_bounding_rect();
                        if !paint.clip_rect.contains_rect(ink)
                            || !plate.expand(0.5).contains_rect(ink)
                        {
                            failures.push(format!(
                                "{scene}, window={window}: ink {ink:?}, clip {:?}, backing {plate:?}",
                                paint.clip_rect
                            ));
                        }
                    }
                }
                let edge_is_anchored = if window {
                    // The window's y plus the requested offset.
                    (plate.top() - (200. + 24.)).abs() <= 0.5
                } else {
                    (plate.bottom() - (Frame::surface().height - margin) as f32).abs() <= 0.5
                };
                if !found_wrapped || !found_body || plate.height() <= 80. || !edge_is_anchored {
                    failures.push(format!("{scene}, window={window}: {item}"));
                }
            }
            assert!(failures.is_empty(), "{}", failures.join("\n"));
        }

        #[test]
        fn a_wrapped_title_has_each_line_centred() {
            let lines = |kind: &str| {
                let text = "Screen recording started";
                let mut frame =
                    Frame::at_text_scale(json!({"kind":kind,"text":text}), "center", 0, 2.);
                let (_, shapes) = frame.draw_with_shapes();
                shapes
                    .iter()
                    .find_map(|paint| match &paint.shape {
                        egui::Shape::Text(shape) if shape.galley.job.text == text => Some(
                            shape
                                .galley
                                .rows
                                .iter()
                                .map(|row| {
                                    row.visuals
                                        .mesh_bounds
                                        .translate(shape.pos.to_vec2() + row.pos.to_vec2())
                                })
                                .collect::<Vec<_>>(),
                        ),
                        _ => None,
                    })
                    .expect("the text")
            };
            let title = lines("title");
            assert!(title.len() > 1, "{title:?}");
            for line in &title {
                let off = line.center().x - title[0].center().x;
                assert!(off.abs() <= 3., "{title:?}");
            }
            assert!(
                title
                    .iter()
                    .any(|line| (line.width() - title[0].width()).abs() > 20.),
                "lines of one width prove nothing: {title:?}"
            );
        }

        #[test]
        fn the_reported_box_is_where_the_item_was_put() {
            for edge in ["top", "bottom", "center", "left", "bottom-right"] {
                let mut frame = Frame::caption(edge, 72);
                let item = frame.draw();
                let model = &frame.program.host.as_ref().unwrap().model;
                let expected =
                    geometry(&model["items"][0], model, &Frame::surface()).expect("geometry");
                let rect = bounds(&item["rect"]);
                near(rect.min, expected.min);
                near(rect.max, expected.max);
                let plate = bounds(&item["drawn_bounds"]);
                assert!(plate.height() < rect.height() - 20., "{edge}: {item}");
            }
        }

        #[test]
        fn first_frame_after_update() {
            let mut frame = Frame::caption("bottom", 72);
            let short = frame.drawn();
            accepted(
                &mut frame.program,
                "osd.update",
                json!({"id":"test","scene":{"kind":"caption","text":"A much longer line"}}),
            );
            let long = frame.drawn();
            assert!(long.width() > short.width() + 100.);
            near(long.center_bottom(), pos2(768., 792.));
        }

        #[test]
        fn transparent_caption_keeps_its_text_position() {
            let mut frame = Frame::caption("bottom", 72);
            let backed = frame.draw();
            accepted(
                &mut frame.program,
                "osd.update",
                json!({"id":"test","backing":"none","pointer_input":false}),
            );
            let plain = frame.draw();
            assert_eq!(plain["text_rect"], backed["text_rect"]);
            assert_eq!(plain["drawn_bounds"], plain["text_rect"]);
        }

        #[test]
        fn pop_keeps_the_resting_centre() {
            let mut frame = Frame::caption("bottom", 72);
            let rest = frame.drawn();
            // Freeze pop at half scale and full opacity, independent of the clock.
            let mut pop = motion::presets()
                .into_iter()
                .find(|p| p.name == "pop")
                .unwrap();
            for track in &mut pop.tracks {
                for key in &mut track.keyframes {
                    key.value = if track.property == motion::Property::Scale {
                        0.5
                    } else {
                        1.
                    };
                }
            }
            frame.program.presets.insert("pop".into(), pop);
            accepted(
                &mut frame.program,
                "osd.update",
                json!({"id":"test","enter":"pop"}),
            );
            let half = frame.draw();
            assert_eq!(half["scale"], 0.5);
            near(bounds(&half["drawn_bounds"]).center(), rest.center());
        }
    }

    fn paint_text_item(
        scene: &Value,
        info: &SurfaceInfo,
        bounds: egui::Rect,
        fill: egui::Color32,
    ) -> Vec<egui::epaint::ClippedShape> {
        let mut view = SceneView::with_model(
            include_str!("../../../../apps/osd/scene.mix"),
            scene.clone(),
        )
        .unwrap();
        let ctx = egui::Context::default();
        crate::appearance::install_theme(&ctx, &toolkit::Theme::embedded()).unwrap();
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(info.width as f32, info.height as f32),
            )),
            ..Default::default()
        };
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(info.scale);
        let mut output = ctx.run_ui(input, |ui| {
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(bounds));
            child.set_clip_rect(bounds);
            let fill_box = scene["fill"] == true;
            show_text_item(
                &mut child,
                &mut view,
                bounds,
                f32::INFINITY,
                Some(fill),
                fill_box,
            );
        });
        let shapes = std::mem::take(&mut output.shapes);
        output.drop_without_applying_deltas();
        shapes
    }

    // Check exact padding before translation, where glyph and backing coordinates
    // have the same rounding. Check the painted backing's position after it.
    fn placed_backing(item: &Value, bounds: egui::Rect, plate: egui::Rect) -> egui::Rect {
        moved(item, bounds, plate, &motion::Values::default()).mul_rect(plate)
    }

    #[test]
    fn backing_wraps_text_at_bottom_and_window_anchors() {
        let info = SurfaceInfo {
            output: Some("HEADLESS-1".into()),
            width: 1536,
            height: 864,
            scale: 2.5,
        };
        let model = json!({"windows":{"1":{"generation":7,"visible":true,"output":"HEADLESS-1","x":100,"y":200}}});
        for (item, lines) in [
            (
                json!({
                    "scene":{"kind":"caption","title":"","text":"Bottom caption","text_size":22,"width":600,"height":80},
                    "anchor":{"output":"HEADLESS-1","edge":"bottom","margin":{"bottom":72}}
                }),
                1,
            ),
            (
                json!({
                    "scene":{"kind":"card","title":"Card title","title_size":24,"text":"Beside the window","text_size":22,"width":400,"height":160},
                    "anchor":{"window":{"id":1,"generation":7},"offset":{"x":520,"y":24}}
                }),
                2,
            ),
        ] {
            let bounds = geometry(&item, &model, &info).unwrap();
            let fill = Colours::resolve(&toolkit::Theme::embedded()).fill;
            let shapes = paint_text_item(&item["scene"], &info, bounds, fill);
            let mut backing = None;
            let mut text_rect = egui::Rect::NOTHING;
            let mut text_count = 0;
            for paint in shapes {
                match &paint.shape {
                    egui::Shape::Rect(rect) if rect.fill == fill => backing = Some(rect.rect),
                    egui::Shape::Text(text) if text.galley.mesh_bounds.is_positive() => {
                        let rect = paint
                            .shape
                            .visual_bounding_rect()
                            .intersect(paint.clip_rect);
                        if !rect.is_positive() {
                            continue;
                        }
                        assert!(
                            backing.unwrap().contains_rect(rect),
                            "{rect:?} in {backing:?}"
                        );
                        text_rect = text_rect.union(rect);
                        text_count += 1;
                    }
                    _ => {}
                }
            }
            assert_eq!(text_count, lines, "{}", item["scene"]["kind"]);
            assert_eq!(backing.unwrap(), text_rect.expand(12.));
            let backing = placed_backing(&item, bounds, backing.unwrap());
            if item["anchor"]["window"].is_object() {
                assert_eq!(backing.min, egui::pos2(620., 224.));
            } else {
                assert_eq!(backing.center_bottom(), egui::pos2(768., 792.));
            }
        }
    }

    #[test]
    fn a_sized_card_covers_its_whole_box() {
        let info = SurfaceInfo {
            output: Some("HEADLESS-1".into()),
            width: 1536,
            height: 864,
            scale: 2.5,
        };
        let fill = Colours::resolve(&toolkit::Theme::embedded()).fill;
        // The app always sends the mark; without one the backing hugs too.
        for mark in [Some(true), Some(false), None] {
            let mut item = json!({
                "scene":{"kind":"card","title":"","title_size":24,"text":"One line","text_size":22,"width":352,"height":212},
                "anchor":{"output":"HEADLESS-1","edge":"bottom-right","margin":{"right":16,"bottom":16}}
            });
            if let Some(mark) = mark {
                item["scene"]["fill"] = json!(mark);
            }
            let bounds = geometry(&item, &Value::Null, &info).unwrap();
            assert_eq!(bounds.size(), egui::vec2(352., 212.));
            let mut backing = None;
            let mut text = egui::Rect::NOTHING;
            for paint in paint_text_item(&item["scene"], &info, bounds, fill) {
                match &paint.shape {
                    egui::Shape::Rect(rect) if rect.fill == fill => backing = Some(rect.rect),
                    egui::Shape::Text(shape) if shape.galley.mesh_bounds.is_positive() => {
                        text = text.union(paint.shape.visual_bounding_rect());
                    }
                    _ => {}
                }
            }
            assert!(text.is_positive());
            assert!(bounds.shrink(12.).contains_rect(text), "{text:?}");
            let expected = if mark == Some(true) {
                bounds
            } else {
                text.expand(12.)
            };
            assert_eq!(backing.unwrap(), expected, "fill {mark:?}");
        }
    }

    #[test]
    fn bottom_caption_keeps_descenders_inside_clip_and_backing() {
        let caption = "Bottom caption · 72 px margin";
        let item = json!({
            "scene":{"kind":"caption","title":"","title_size":24,"text":caption,"text_size":22,"width":600,"height":80},
            "anchor":{"output":"HEADLESS-1","edge":"bottom","margin":{"bottom":72}}
        });
        let info = SurfaceInfo {
            output: Some("HEADLESS-1".into()),
            width: 1536,
            height: 864,
            scale: 2.5,
        };
        let bounds = geometry(&item, &Value::Null, &info).unwrap();
        let fill = Colours::resolve(&toolkit::Theme::embedded()).fill;
        let shapes = paint_text_item(&item["scene"], &info, bounds, fill);
        let (backing, backing_clip) = shapes
            .iter()
            .find_map(|paint| match &paint.shape {
                egui::Shape::Rect(rect) if rect.fill == fill => Some((rect.rect, paint.clip_rect)),
                _ => None,
            })
            .expect("caption backing");
        let paint = shapes
            .iter()
            .find(|paint| matches!(&paint.shape, egui::Shape::Text(text) if text.galley.job.text == caption))
            .expect("caption text");
        let glyphs = paint.shape.visual_bounding_rect();
        assert!(glyphs.is_positive());
        assert!(
            paint.clip_rect.contains_rect(glyphs),
            "full glyph bounds {glyphs:?} must fit inside {:?}",
            paint.clip_rect
        );
        assert!(backing.contains_rect(glyphs));
        assert_eq!(backing, glyphs.expand(12.));
        assert!(backing_clip.contains_rect(backing));
        let backing = placed_backing(&item, bounds, backing);
        assert_eq!(backing.center_bottom(), egui::pos2(768., 792.));
        let surface = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1536., 864.));
        assert!(surface.contains_rect(backing));
    }

    #[test]
    fn pointer_region_covers_fractional_far_edges() {
        let rect = egui::Rect::from_min_max(egui::pos2(10.8, -3.2), egui::pos2(20.2, 7.1));
        assert_eq!(pointer_region(rect), (10, -4, 11, 12));
    }

    #[test]
    fn window_anchor_hides_on_minimise_or_generation_change() {
        let item = json!({"scene":{"width":300,"height":80},"anchor":{"window":{"id":1,"generation":7},"offset":{"x":12,"y":24}}});
        let info = SurfaceInfo {
            output: Some("HEADLESS-1".into()),
            width: 1920,
            height: 1080,
            scale: 1.,
        };
        let mut model = json!({"windows":{"1":{"generation":7,"visible":true,"minimized":false,"output":"HEADLESS-1","x":100,"y":200}}});
        assert_eq!(
            geometry(&item, &model, &info).unwrap().min,
            egui::pos2(112., 224.)
        );
        model["windows"]["1"]["minimized"] = json!(true);
        assert!(geometry(&item, &model, &info).is_none());
        model["windows"]["1"]["minimized"] = json!(false);
        model["windows"]["1"]["generation"] = json!(8);
        assert!(geometry(&item, &model, &info).is_none());
    }
}
