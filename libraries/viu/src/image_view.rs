// SPDX-License-Identifier: MIT OR Apache-2.0
//! Capped PNG preview display. The application chooses a cache entry; decoding
//! and GPU texture ownership belong to this shared renderer primitive.
use egui::{TextureHandle, Ui};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
type Key = (String, String);
type Decoder = crate::thumbnail::Decoder<Key, Result<Option<egui::ColorImage>, String>>;
pub fn validate(value: &Value) -> Result<(), String> {
    if !value["video"].is_null()
        && (value["handle"].is_null()
            || value["retained"] != true
            || value["video"].as_str().is_none_or(|path| {
                path.len() > 4096
                    || !path.starts_with('/')
                    || !path.to_ascii_lowercase().ends_with(".webm")
            }))
    {
        return Err("video requires an absolute WebM path and retained poster".into());
    }
    if !["none", "pending", "ready", "skipped", "failed"]
        .contains(&value["phase"].as_str().unwrap_or(""))
    {
        return Err("unknown image phase".into());
    }
    if value["phase"] == "ready"
        && value["handle"].is_null()
        && value["path"]
            .as_str()
            .is_none_or(|s| s.len() > 4096 || !std::path::Path::new(s).is_absolute())
    {
        return Err("ready image requires an absolute cache path".into());
    }
    if !value["handle"].is_null()
        && value["handle"]
            .as_str()
            .is_none_or(|h| !h.starts_with("raster:") || h.len() > 64)
    {
        return Err("invalid retained raster handle".into());
    }
    Ok(())
}
struct Slot {
    path: String,
    texture: Option<TextureHandle>,
    texture_options: egui::TextureOptions,
    answered: bool,
    error: Option<String>,
    pixels: Option<std::sync::Arc<crate::raster::Pixels>>,
    _lease: Option<crate::raster::TextureLease>,
    resize: Option<SvgResize>,
    frame: usize,
    elapsed: std::time::Duration,
    last: std::time::Instant,
    active: bool,
}

struct SvgResize {
    target: [u32; 2],
    phase: ResizePhase,
}

enum ResizePhase {
    Waiting(f64),
    Rendering,
    Failed,
    ImmediateError(String),
}

fn render_svg(svg: &crate::svg_image::Svg, size: [u32; 2]) -> Result<egui::ColorImage, String> {
    let rgba = svg.render(size)?;
    Ok(egui::ColorImage::from_rgba_unmultiplied(
        size.map(|n| n as usize),
        rgba.as_raw(),
    ))
}

impl Slot {
    fn resize_svg(
        &mut self,
        id: &str,
        target: [u32; 2],
        ctx: &egui::Context,
        decoder: &mut Decoder,
        rasters: &crate::raster::Rasters,
    ) -> Result<(), String> {
        let Some(svg) = self.pixels.as_ref().and_then(|p| p.svg.as_ref()) else {
            return Ok(());
        };
        let Some(texture) = self.texture.as_mut() else {
            return Ok(());
        };
        let old = texture.size();
        let key = || (id.to_owned(), self.path.clone());
        if let Some(resize) = self.resize.take_if(|r| r.target != target)
            && matches!(resize.phase, ResizePhase::Rendering)
        {
            // Remove queued work and invalidate any reply already in flight.
            decoder.withdraw(&key());
        }
        if target.map(|n| n as usize) == old {
            return Ok(());
        }
        let immediate = target[0] as f32 > old[0] as f32 * 1.25
            || target[1] as f32 > old[1] as f32 * 1.25
            || (target[0] as f32) < old[0] as f32 * 0.5;
        let bytes = u64::from(target[0]) * u64::from(target[1]) * 4;
        let prepare = |image| rasters.texture(bytes).map(|lease| (image, lease));
        let (image, lease) = if immediate && self.resize.is_none() {
            // Keep displaying the error without rendering or leasing again.
            render_svg(svg, target)
                .and_then(prepare)
                .inspect_err(|error| {
                    self.resize = Some(SvgResize {
                        target,
                        phase: ResizePhase::ImmediateError(error.clone()),
                    });
                })?
        } else {
            let now = ctx.input(|i| i.time);
            let resize = self.resize.get_or_insert(SvgResize {
                target,
                phase: ResizePhase::Waiting(now + 0.150),
            });
            match resize.phase {
                ResizePhase::Waiting(deadline) => {
                    if now < deadline {
                        // egui clears the delay each pass. An intervening frame
                        // needs only the remainder of the same one-shot timer.
                        let delay = std::time::Duration::from_secs_f64(deadline - now);
                        ctx.request_repaint_after(delay);
                        return Ok(());
                    }
                    let svg = svg.clone();
                    resize.phase = if decoder
                        .ask_with(&key(), ctx, move || render_svg(&svg, target).map(Some))
                    {
                        ResizePhase::Rendering
                    } else {
                        ResizePhase::Failed
                    };
                    return Ok(());
                }
                ResizePhase::Rendering => {
                    let Some(reply) = decoder.take(&key()) else {
                        return Ok(());
                    };
                    // A failed render or lease keeps the stretched image until
                    // the requested size changes.
                    resize.phase = ResizePhase::Failed;
                    let Ok(Some(image)) = reply else {
                        return Ok(());
                    };
                    let Ok(prepared) = prepare(image) else {
                        return Ok(());
                    };
                    prepared
                }
                ResizePhase::Failed => return Ok(()),
                ResizePhase::ImmediateError(ref error) => return Err(error.clone()),
            }
        };
        texture.set(image, egui::TextureOptions::LINEAR);
        self._lease = Some(lease);
        self.resize = None;
        Ok(())
    }
}

pub(crate) struct Images {
    fills: BTreeMap<String, crate::raster_fill::Fill>,
    rasters: Option<crate::raster::Rasters>,
    decoder: Decoder,
    slots: BTreeMap<String, Slot>,
    visible: BTreeSet<String>,
    capacity: usize,
}
impl Default for Images {
    fn default() -> Self {
        Self {
            fills: BTreeMap::new(),
            rasters: None,
            decoder: crate::thumbnail::Decoder::with_decoder("viu-preview-decode", |path| {
                Ok(crate::thumbnail::decode(path))
            }),
            slots: BTreeMap::new(),
            visible: BTreeSet::new(),
            capacity: 16,
        }
    }
}
impl Images {
    pub fn scene() -> Self {
        Self {
            capacity: 64,
            ..Self::surface()
        }
    }
    pub fn document() -> Self {
        Self {
            decoder: crate::thumbnail::Decoder::with_decoder("viu-document-decode", |path| {
                let document = crate::annotation::document::Document::open(path)?;
                let (w, h) = document.dimensions();
                Ok(Some(egui::ColorImage::from_rgba_unmultiplied(
                    [w as usize, h as usize],
                    document.original().as_raw(),
                )))
            }),
            ..Self::default()
        }
    }
    pub fn set_rasters(&mut self, rasters: Option<crate::raster::Rasters>) {
        self.rasters = rasters;
    }
    pub fn media() -> Self {
        Self {
            decoder: crate::thumbnail::Decoder::with_decoder("viu-media-decode", |path| {
                crate::media_preview::decode(path, "image/png").map(Some)
            }),
            capacity: 1024,
            ..Self::default()
        }
    }

    pub fn surface() -> Self {
        Self {
            decoder: crate::thumbnail::Decoder::with_decoder("viu-surface-decode", |path| {
                decode_surface(path).map(Some)
            }),
            ..Self::default()
        }
    }
    pub fn states(&self) -> Value {
        if !self.fills.is_empty() {
            return serde_json::json!(
                self.fills
                    .iter()
                    .map(|(id, fill)| (id.clone(), fill.status.clone()))
                    .collect::<BTreeMap<_, _>>()
            );
        }
        serde_json::json!(self.slots.iter().map(|(id,s)|(id.clone(),serde_json::json!({"path":s.path,"phase":if s.texture.is_some(){"ready"}else if s.answered{"failed"}else{"pending"}}))).collect::<BTreeMap<_,_>>())
    }
    pub fn begin(&mut self) {
        self.visible.clear();
        // Drain late replies even if the last SVG was removed or is now exact.
        self.decoder.collect();
    }
    fn remove_slot(&mut self, id: &str) {
        if let Some(old) = self.slots.remove(id) {
            self.decoder.withdraw(&(id.to_owned(), old.path));
        }
    }
    pub fn finish(&mut self) {
        self.fills.retain(|id, _| self.visible.contains(id));
        self.slots.retain(|id, _| self.visible.contains(id));
        self.decoder.retain(
            &self
                .slots
                .iter()
                .map(|(id, s)| (id.clone(), s.path.clone()))
                .collect::<Vec<_>>(),
        );
    }
    pub fn draw(&mut self, ui: &mut Ui, id: &str, value: &Value) -> egui::Response {
        self.draw_internal(ui, id, value, false)
    }
    pub fn draw_fill(&mut self, ui: &mut Ui, id: &str, value: &Value) -> egui::Response {
        if value["retained"] == true {
            self.remove_slot(id);
            self.visible.insert(id.into());
            if let Some(rasters) = &self.rasters {
                return self
                    .fills
                    .entry(id.into())
                    .or_default()
                    .draw(ui, value, rasters);
            }
            return ui.colored_label(egui::Color32::RED, "retained raster facility unavailable");
        }
        self.draw_internal(ui, id, value, true)
    }
    pub fn draw_canvas(
        &mut self,
        ui: &mut Ui,
        id: &str,
        value: &Value,
        events: &mut Vec<crate::widgets::Intent>,
    ) -> egui::Response {
        let response = self.draw_internal(ui, id, value, true);
        if value["phase"] != "ready" {
            return response;
        }
        if value["navigation"] == true {
            let mut emit = |action: &str, value: Value| {
                events.push(crate::widgets::Intent {
                    id: id.into(),
                    action: action.into(),
                    value,
                })
            };
            if value["enabled"] == true {
                if response.double_clicked() {
                    emit("toggle", Value::Null);
                }
                if response.hovered() {
                    let zoom = ui.input(|i| i.zoom_delta());
                    if (zoom - 1.0).abs() > 0.001 {
                        emit("zoom", serde_json::json!({"factor":zoom}));
                    } else {
                        let delta = ui.input(|i| i.smooth_scroll_delta);
                        if delta != egui::Vec2::ZERO {
                            emit("pan", serde_json::json!({"x":delta.x,"y":delta.y}));
                        }
                    }
                }
                if response.dragged() {
                    let delta = ui.input(|i| i.pointer.delta());
                    emit("pan", serde_json::json!({"x":delta.x,"y":delta.y}));
                }
            }
            return response;
        }
        use crate::annotation::{document::Point, viewport::Viewport};
        let view = Viewport::fit(
            (
                value["width"].as_u64().unwrap() as u32,
                value["height"].as_u64().unwrap() as u32,
            ),
            (response.rect.width(), response.rect.height()),
            value["zoom"].as_f64().unwrap() as f32,
            Point {
                x: value["pan"]["x"].as_f64().unwrap() as f32,
                y: value["pan"]["y"].as_f64().unwrap() as f32,
            },
        );
        let point = |p: egui::Pos2| {
            let mut p = view.image(Point {
                x: p.x - response.rect.min.x,
                y: p.y - response.rect.min.y,
            });
            p.x += value["crop"]["x"].as_f64().unwrap_or(0.0) as f32;
            p.y += value["crop"]["y"].as_f64().unwrap_or(0.0) as f32;
            p
        };
        let image_rect = egui::Rect::from_min_size(
            response.rect.min + egui::vec2(view.origin.x, view.origin.y),
            egui::vec2(view.width, view.height),
        );
        let to_view = |p: Point| {
            response.rect.min
                + egui::vec2(
                    view.origin.x
                        + (p.x - value["crop"]["x"].as_f64().unwrap_or(0.0) as f32) * view.scale,
                    view.origin.y
                        + (p.y - value["crop"]["y"].as_f64().unwrap_or(0.0) as f32) * view.scale,
                )
        };
        let selection = serde_json::from_value::<crate::annotation::document::Shape>(
            value["selection"].clone(),
        )
        .ok();
        let painter = ui.painter_at(response.rect);
        if let Some(shape) = &selection {
            let (l, t, r, b) = shape.bounds();
            outline(
                ui,
                &painter,
                egui::Rect::from_two_pos(
                    to_view(Point { x: l, y: t }),
                    to_view(Point { x: r, y: b }),
                )
                .expand((shape.width * view.scale / 2.0).max(2.0)),
            );
        }
        let gesture_id = egui::Id::unique(("canvas-points", id));
        let (mut points, mut press_scale) = ui.data(|d| {
            d.get_temp::<(Vec<Point>, f32)>(gesture_id)
                .unwrap_or_default()
        });
        let panning = ui.input(|i| {
            i.pointer.button_down(egui::PointerButton::Middle) || i.key_down(egui::Key::Space)
        });
        let mut emit = |action: &str, value: Value| {
            events.push(crate::widgets::Intent {
                id: id.into(),
                action: action.into(),
                value,
            })
        };
        let scale_id = egui::Id::unique(("canvas-scale", id));
        if ui.data_mut(|d| d.get_temp::<f32>(scale_id)) != Some(view.scale) {
            ui.data_mut(|d| d.insert_temp(scale_id, view.scale));
            emit("viewport", serde_json::json!({"scale":view.scale}));
        }
        // Before the first press, so the host has connected its data device.
        if value["drag_paths"].is_array() {
            crate::drag_paths::declare(ui.ctx());
        }
        if value["enabled"] != true {
            ui.data_mut(|d| d.remove::<(Vec<Point>, f32)>(gesture_id));
            return response;
        }
        if response.hovered() {
            ui.ctx()
                .set_cursor_icon(if value["guide_mode"] == "select" {
                    egui::CursorIcon::Default
                } else {
                    egui::CursorIcon::Crosshair
                });
        }
        if response.hovered() {
            let zoom = ui.input(|i| i.zoom_delta());
            if (zoom - 1.0).abs() > 0.001 {
                emit("zoom", serde_json::json!({"factor":zoom}));
            }
            let wheel = ui.input(|i| i.smooth_scroll_delta);
            if (zoom - 1.0).abs() <= 0.001 && wheel != egui::Vec2::ZERO {
                emit("pan", serde_json::json!({"x":wheel.x,"y":wheel.y}));
            }
        }
        if panning && response.dragged() {
            let delta = ui.input(|i| i.pointer.delta());
            if delta != egui::Vec2::ZERO {
                emit("pan", serde_json::json!({"x":delta.x,"y":delta.y}));
            }
            points.clear();
        } else {
            if response.is_pointer_button_down_on()
                && ui.input(|i| i.pointer.button_pressed(egui::PointerButton::Primary))
            {
                points.clear();
                if let Some(p) = ui
                    .input(|i| i.pointer.press_origin())
                    .filter(|p| image_rect.contains(*p))
                {
                    press_scale = view.scale;
                    points.push(point(p));
                }
            }
            // The view may have moved before egui recognised the drag.
            let offer = response.drag_started_by(egui::PointerButton::Primary)
                && points
                    .first()
                    .is_some_and(|&p| !on_object(value, p, press_scale));
            crate::drag_paths::offer(&response, id, value, offer);
            // A drag handed to another application ends without a release.
            if !response.drag_stopped_by(egui::PointerButton::Primary)
                && !ui.input(|i| i.pointer.primary_down())
            {
                points.clear();
            }
            if response.dragged_by(egui::PointerButton::Primary)
                && !points.is_empty()
                && points.len() < document_point_limit()
                && let Some(p) = response.interact_pointer_pos()
            {
                points.push(point(p));
            }
            if response.drag_stopped_by(egui::PointerButton::Primary) && !points.is_empty() {
                if let Some(p) = response.interact_pointer_pos() {
                    points.push(point(p));
                }
                emit(
                    "gesture",
                    serde_json::json!({"points":points,"scale":press_scale}),
                );
                points.clear();
            }
            if response.clicked_by(egui::PointerButton::Primary)
                && let Some(p) = response
                    .interact_pointer_pos()
                    .filter(|p| image_rect.contains(*p))
            {
                emit(
                    "pick",
                    serde_json::json!({"point":point(p),"scale":view.scale}),
                );
            }
        }
        if points.len() > 1 {
            let a = to_view(points[0]);
            let b = to_view(*points.last().unwrap());
            let boxed = egui::Rect::from_two_pos(a, b);
            match value["guide_mode"].as_str() {
                Some("select") => {
                    if let Some(shape) = &selection {
                        let (l, t, r, bottom) = shape.bounds();
                        outline(
                            ui,
                            &painter,
                            egui::Rect::from_two_pos(
                                to_view(Point { x: l, y: t }),
                                to_view(Point { x: r, y: bottom }),
                            )
                            .translate(b - a),
                        );
                    }
                }
                Some("crop") => outline(ui, &painter, boxed),
                _ => {
                    if let Ok(mut shape) = serde_json::from_value::<
                        crate::annotation::document::Shape,
                    >(value["guide"].clone())
                    {
                        shape.points = points.clone();
                        draw_guide(&painter, &shape, a, b, view.scale, &to_view);
                    }
                }
            }
        }
        ui.data_mut(|d| d.insert_temp(gesture_id, (points, press_scale)));
        response
    }
    fn draw_internal(
        &mut self,
        ui: &mut Ui,
        id: &str,
        value: &Value,
        fill: bool,
    ) -> egui::Response {
        self.visible.insert(id.into());
        let rect = ui.available_rect_before_wrap();
        if fill {
            if value["canvas"] == true && value["navigation"] != true {
                toolkit::canvas::surround(ui, rect);
            } else {
                let colour = if let Some(c) = value["colour"].as_array() {
                    egui::Color32::from_rgb(
                        c[0].as_u64().unwrap() as u8,
                        c[1].as_u64().unwrap() as u8,
                        c[2].as_u64().unwrap() as u8,
                    )
                } else {
                    crate::appearance::colour(
                        ui.ctx(),
                        value["colour"]
                            .as_str()
                            .unwrap()
                            .strip_prefix("design.")
                            .unwrap(),
                    )
                    .unwrap_or(ui.visuals().panel_fill)
                };
                ui.painter().rect_filled(rect, 0.0, colour);
            }
        }
        if value["phase"] != "ready" {
            self.remove_slot(id);
            if value["canvas"] == true {
                // Wrap to the canvas: a refusal names full paths and a
                // command, far wider than a window (TODO-viewer, 2026-12-16).
                let colour = ui.visuals().weak_text_color();
                let mut job = egui::text::LayoutJob::simple(
                    value["empty_text"].as_str().unwrap_or("").to_owned(),
                    egui::TextStyle::Body.resolve(ui.style()),
                    colour,
                    (rect.width() - 32.0).max(64.0),
                );
                job.halign = egui::Align::Center;
                let galley = ui.painter().layout_job(job);
                let pos = rect.center() - galley.rect.center().to_vec2();
                ui.painter()
                    .with_clip_rect(rect)
                    .galley(pos, galley, colour);
                return ui.allocate_rect(rect, egui::Sense::hover());
            }
            return ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover());
        }
        let handle = value["handle"].as_str();
        let path = handle.or_else(|| value["path"].as_str()).unwrap_or("");
        if self.slots.get(id).is_some_and(|s| s.path != path) {
            self.remove_slot(id);
        }
        if !self.slots.contains_key(id) {
            if self.slots.len() >= self.capacity {
                return ui.label("Preview capacity reached");
            }
            if let Some(handle) = handle {
                if let Some(pixels) = self.rasters.as_ref().and_then(|r| r.get(handle)) {
                    let decoded = &pixels.decoded;
                    let limit = ui.input(|i| i.max_texture_side);
                    let lease = self.rasters.as_ref().unwrap().texture(decoded.bytes());
                    if decoded.size.iter().all(|s| *s as usize <= limit)
                        && let Ok(lease) = lease
                    {
                        self.slots.insert(
                            id.into(),
                            Slot {
                                path: path.into(),
                                texture: None,
                                texture_options: egui::TextureOptions::LINEAR,
                                answered: true,
                                error: None,
                                pixels: Some(pixels),
                                _lease: Some(lease),
                                resize: None,
                                frame: 0,
                                elapsed: std::time::Duration::ZERO,
                                last: std::time::Instant::now(),
                                active: false,
                            },
                        );
                    }
                }
                // A released or unknown handle never falls back to opening a path.
                if !self.slots.contains_key(id) {
                    return ui.colored_label(egui::Color32::RED, "Image unavailable: raster released, texture too large or GPU budget exceeded");
                }
            } else {
                let key = (id.to_owned(), path.to_owned());
                let accepted = self.decoder.ask(&key, std::path::Path::new(path), ui.ctx());
                self.slots.insert(
                    id.into(),
                    Slot {
                        path: path.into(),
                        texture: None,
                        texture_options: egui::TextureOptions::LINEAR,
                        answered: !accepted && value["natural"] != true,
                        error: None,
                        pixels: None,
                        _lease: None,
                        resize: None,
                        frame: 0,
                        elapsed: std::time::Duration::ZERO,
                        last: std::time::Instant::now(),
                        active: false,
                    },
                );
            }
        }
        if value["natural"] == true && self.slots.get(id).is_some_and(|s| !s.answered) {
            self.decoder.ask(
                &(id.to_owned(), path.to_owned()),
                std::path::Path::new(path),
                ui.ctx(),
            );
        }
        // SVG replies must wait until this view's current target is known.
        if handle.is_none()
            && self.decoder.pending()
            && let Some(image) = self.decoder.take(&(id.to_owned(), path.to_owned()))
            && let Some(slot) = self.slots.get_mut(id)
        {
            slot.answered = true;
            match image {
                Ok(image) => {
                    slot.error = None;
                    slot.texture = image.map(|image| {
                        ui.ctx().load_texture(
                            format!("preview:{id}:{path}"),
                            image,
                            egui::TextureOptions::LINEAR,
                        )
                    });
                }
                Err(error) => slot.error = Some(error),
            }
        }
        let ppp = ui.ctx().pixels_per_point();
        let viewport = (fill
            && value["canvas"] == true
            && value["natural"] != true
            && value["scene_size"].as_array().is_none())
        .then(|| canvas_viewport(rect, value, ppp));
        if let Some(slot) = self.slots.get_mut(id)
            && let Some(pixels) = &slot.pixels
        {
            let nearest = pixels.svg.is_none()
                && value["navigation"] == true
                && viewport.is_some_and(|vp| {
                    let scale = if value["actual"] == true {
                        value["zoom"].as_f64().unwrap() as f32
                    } else {
                        vp.scale * ppp
                    };
                    scale > 1.0
                });
            let options = if nearest {
                egui::TextureOptions {
                    magnification: egui::TextureFilter::Nearest,
                    ..egui::TextureOptions::LINEAR
                }
            } else {
                egui::TextureOptions::LINEAR
            };
            let mut frame = slot.frame;
            if let Some(animation) = &pixels.animation
                && animation.delays.len() > 1
            {
                let now = std::time::Instant::now();
                let active = ui.input(|i| {
                    i.viewport().focused.unwrap_or(true) && !i.viewport().minimized.unwrap_or(false)
                });
                if active {
                    if slot.active {
                        slot.elapsed += now.saturating_duration_since(slot.last);
                    }
                    let total: std::time::Duration = animation.delays.iter().sum();
                    let mut time = std::time::Duration::from_secs_f64(
                        slot.elapsed.as_secs_f64() % total.as_secs_f64(),
                    );
                    frame = 0;
                    while frame + 1 < animation.delays.len() && time >= animation.delays[frame] {
                        time -= animation.delays[frame];
                        frame += 1;
                    }
                    ui.ctx()
                        .request_repaint_after(animation.delays[frame].saturating_sub(time));
                }
                slot.last = now;
                slot.active = active;
            }
            let reload = slot.texture.is_none() || slot.texture_options != options;
            if reload || frame != slot.frame {
                let rgba = if frame == 0 {
                    &pixels.decoded.rgba
                } else {
                    &pixels.animation.as_ref().unwrap().frames[frame - 1]
                };
                let image = egui::ColorImage::from_rgba_unmultiplied(
                    [rgba.width() as usize, rgba.height() as usize],
                    rgba.as_raw(),
                );
                if reload {
                    let filter = if nearest { "n" } else { "l" };
                    let key = format!("{}:{filter}", slot.path);
                    slot.texture = Some(ui.ctx().load_texture(key, image, options));
                    slot.texture_options = options;
                } else if let Some(texture) = &mut slot.texture {
                    texture.set(image, options);
                }
                slot.frame = frame;
            }
        }
        if let Some(slot) = self.slots.get_mut(id)
            && let Some(svg) = slot.pixels.as_ref().and_then(|p| p.svg.as_ref())
            && let Some(rasters) = &self.rasters
        {
            let zoom = value["zoom"].as_f64().unwrap_or(1.0);
            let scale = if value["actual"] == true {
                zoom
            } else {
                (f64::from(rect.width() * ppp) / f64::from(svg.size[0]))
                    .min(f64::from(rect.height() * ppp) / f64::from(svg.size[1]))
                    * zoom
            };
            // Past the SVG budget, keep the largest raster it allows and let
            // the texture scale up, instead of refusing the whole picture.
            // A product like 100 * 1.1 can land one float above an integer.
            // Avoid asking for an extra pixel when rounding up.
            let size = svg
                .size
                .map(|n| (f64::from(n) * scale).next_down().ceil().max(1.0) as u32);
            let target = crate::svg_image::fit_budget(size);
            if let Err(error) = slot.resize_svg(id, target, ui.ctx(), &mut self.decoder, rasters) {
                ui.label(error);
                return ui.allocate_rect(rect, egui::Sense::hover());
            }
        }
        if let Some(texture) = self.slots.get(id).and_then(|s| s.texture.as_ref()) {
            if let Some(size) = value["scene_size"].as_array() {
                let size = egui::vec2(
                    size[0].as_f64().unwrap() as f32,
                    size[1].as_f64().unwrap() as f32,
                );
                return ui.add(crate::picture::image(egui::Image::new(texture), size, None));
            }
            let natural = self
                .slots
                .get(id)
                .and_then(|s| s.pixels.as_ref())
                .map_or_else(
                    || texture.size_vec2(),
                    |p| {
                        egui::vec2(
                            p.decoded.original_size[0] as f32,
                            p.decoded.original_size[1] as f32,
                        )
                    },
                )
                / ui.ctx().pixels_per_point();
            if value["natural"] == true {
                let size = natural * (ui.available_width() / natural.x).min(1.0);
                return ui.add(
                    egui::Image::new(texture)
                        .fit_to_exact_size(size)
                        .sense(egui::Sense::click())
                        .alt_text(value["alt"].as_str().unwrap_or("")),
                );
            }

            if fill {
                if let Some(vp) = viewport {
                    let image = egui::Rect::from_min_size(
                        rect.min + egui::vec2(vp.origin.x, vp.origin.y),
                        egui::vec2(vp.width, vp.height),
                    );
                    egui::Image::from_texture(egui::load::SizedTexture::new(
                        texture.id(),
                        image.size(),
                    ))
                    .paint_at(ui, image);
                    return ui.allocate_rect(rect, egui::Sense::click_and_drag());
                }
                let fit = value["fit"].as_str().unwrap();
                let scale = match fit {
                    "fill" => (rect.width() / natural.x).max(rect.height() / natural.y),
                    "fit" => (rect.width() / natural.x).min(rect.height() / natural.y),
                    _ => 1.0,
                };
                let size = if fit == "stretch" {
                    rect.size()
                } else {
                    natural * scale
                };
                let painter = ui.painter().with_clip_rect(rect);
                if fit == "tile" {
                    let cols = (rect.width() / size.x).ceil() as usize;
                    let rows = (rect.height() / size.y).ceil() as usize;
                    if cols.saturating_mul(rows) <= 4096 {
                        for y in 0..rows {
                            for x in 0..cols {
                                painter.image(
                                    texture.id(),
                                    egui::Rect::from_min_size(
                                        rect.min + egui::vec2(x as f32 * size.x, y as f32 * size.y),
                                        size,
                                    ),
                                    egui::Rect::from_min_max(
                                        egui::Pos2::ZERO,
                                        egui::pos2(1.0, 1.0),
                                    ),
                                    egui::Color32::WHITE,
                                );
                            }
                        }
                    }
                } else {
                    painter.image(
                        texture.id(),
                        egui::Rect::from_center_size(rect.center(), size),
                        egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                        egui::Color32::WHITE,
                    );
                }
                return ui.allocate_rect(rect, egui::Sense::hover());
            }
            let scale = (ui.available_width() / natural.x)
                .min(240.0 / natural.y)
                .min(1.0);
            ui.vertical_centered(|ui| {
                ui.add(egui::Image::new(texture).fit_to_exact_size(natural * scale));
            })
            .response
        } else {
            if let Some(error) = self.slots.get(id).and_then(|s| s.error.as_deref()) {
                return ui.put(rect, egui::Label::new(error).wrap());
            }
            if value["canvas"] == true {
                return ui.allocate_rect(rect, egui::Sense::hover());
            }
            ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
        }
    }
}
fn canvas_viewport(
    rect: egui::Rect,
    value: &Value,
    ppp: f32,
) -> crate::annotation::viewport::Viewport {
    use crate::annotation::{document::Point, viewport::Viewport};
    let width = value["width"].as_u64().unwrap() as u32;
    let height = value["height"].as_u64().unwrap() as u32;
    let zoom = value["zoom"].as_f64().unwrap() as f32;
    let pan = Point {
        x: value["pan"]["x"].as_f64().unwrap() as f32,
        y: value["pan"]["y"].as_f64().unwrap() as f32,
    };
    let mut vp = Viewport::fit((width, height), (rect.width(), rect.height()), zoom, pan);
    if value["navigation"] == true {
        if value["actual"] == true {
            vp.scale = zoom / ppp;
            vp.width = width as f32 * vp.scale;
            vp.height = height as f32 * vp.scale;
        }
        let limit_x = ((vp.width - rect.width()) / 2.0).max(0.0);
        let limit_y = ((vp.height - rect.height()) / 2.0).max(0.0);
        vp.origin.x = (rect.width() - vp.width) / 2.0 + pan.x.clamp(-limit_x, limit_x);
        vp.origin.y = (rect.height() - vp.height) / 2.0 + pan.y.clamp(-limit_y, limit_y);
    }
    vp
}
fn document_point_limit() -> usize {
    crate::annotation::document::MAX_POINTS - 1
}
fn outline(ui: &Ui, painter: &egui::Painter, rect: egui::Rect) {
    painter.rect_stroke(
        rect,
        0.0,
        egui::Stroke::new(3.0, ui.visuals().panel_fill),
        egui::StrokeKind::Outside,
    );
    painter.rect_stroke(
        rect,
        0.0,
        egui::Stroke::new(1.0, ui.visuals().text_color()),
        egui::StrokeKind::Outside,
    );
}
fn draw_guide(
    painter: &egui::Painter,
    shape: &crate::annotation::document::Shape,
    a: egui::Pos2,
    b: egui::Pos2,
    scale: f32,
    view: &impl Fn(crate::annotation::document::Point) -> egui::Pos2,
) {
    use crate::annotation::document::Kind;
    let [r, g, bl, al] = shape.colour;
    let ink = egui::Color32::from_rgba_unmultiplied(r, g, bl, al);
    let stroke = egui::Stroke::new((shape.width * scale).max(1.0), ink);
    let boxed = egui::Rect::from_two_pos(a, b);
    match shape.kind {
        Kind::Redact => {
            painter.rect_filled(boxed, 0.0, ink.to_opaque());
        }
        Kind::Rectangle | Kind::Text => {
            painter.rect_stroke(boxed, 0.0, stroke, egui::StrokeKind::Middle);
        }
        Kind::Ellipse | Kind::Number => {
            painter.add(egui::Shape::ellipse_stroke(
                boxed.center(),
                boxed.size() / 2.0,
                stroke,
            ));
        }
        Kind::Pen | Kind::Highlighter => {
            let stroke = if shape.kind == Kind::Highlighter {
                egui::Stroke::new(stroke.width, ink.gamma_multiply(80.0 / 255.0))
            } else {
                stroke
            };
            painter.add(egui::Shape::line(
                shape.points.iter().copied().map(view).collect(),
                stroke,
            ));
        }
        Kind::Line | Kind::Arrow => {
            painter.line_segment([a, b], stroke);
            if shape.kind == Kind::Arrow {
                let angle = (b.y - a.y).atan2(b.x - a.x);
                let length = (shape.width * 4.0).max(12.0) * scale;
                for offset in [-0.5_f32, 0.5] {
                    let tip = egui::pos2(
                        b.x - length * (angle + offset).cos(),
                        b.y - length * (angle + offset).sin(),
                    );
                    painter.line_segment([tip, b], stroke);
                }
            }
        }
    }
}
/// Whether a press at `p`, in picture pixels, picks up one of the canvas's
/// `objects`. `hit_tolerance` is in screen points.
fn on_object(value: &Value, p: crate::annotation::document::Point, scale: f32) -> bool {
    let tolerance = value["hit_tolerance"].as_f64().unwrap_or(0.0) as f32 / scale;
    value["objects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| crate::annotation::document::Shape::deserialize(o).ok())
        .any(|shape| shape.hit(p, tolerance))
}
pub fn validate_canvas(value: &Value) -> Result<(), String> {
    validate_fill(value)?;
    if value["navigation"] == true && !value["drag_paths"].is_null() {
        return Err("navigation uses canvas drags for panning. Put drag_paths on a button or set navigation to false".into());
    }
    crate::drag_paths::validate(value.get("drag_paths"))?;
    if !value["objects"].is_null() {
        for object in value["objects"]
            .as_array()
            .ok_or("objects must be a list")?
        {
            crate::annotation::document::Shape::deserialize(object)
                .map_err(|e| e.to_string())?
                .validate()?;
        }
    }
    if !value["hit_tolerance"].is_null()
        && value["hit_tolerance"]
            .as_f64()
            .is_none_or(|n| !(0.0..=1000.0).contains(&n))
    {
        return Err("invalid canvas hit tolerance".into());
    }
    for key in ["selection", "guide"] {
        if !value[key].is_null() {
            let shape: crate::annotation::document::Shape =
                serde_json::from_value(value[key].clone()).map_err(|e| e.to_string())?;
            shape.validate()?;
        }
    }
    if value["canvas"] != true
        || !value["enabled"].is_boolean()
        || !value["zoom"]
            .as_f64()
            .is_some_and(|n| n.is_finite() && (0.1..=8.0).contains(&n))
        || ["x", "y"].iter().any(|k| {
            !value["pan"][k]
                .as_f64()
                .is_some_and(|n| n.is_finite() && n.abs() < 1e9)
        })
        || (value["phase"] == "ready"
            && ["width", "height"]
                .iter()
                .any(|k| !value[k].as_u64().is_some_and(|n| (1..=16384).contains(&n))))
    {
        return Err("invalid image canvas geometry".into());
    }
    Ok(())
}
pub fn admit_canvas(current: &Value, action: &str, payload: &Value) -> Result<(), String> {
    if (current["enabled"] != true && action != "viewport") || current["phase"] != "ready" {
        return Err("DISABLED".into());
    }
    let point = |p: &Value| {
        ["x", "y"].iter().all(|k| {
            p[k].as_f64()
                .is_some_and(|n| n.is_finite() && n.abs() < 1e9)
        })
    };
    let valid = match action {
        "toggle" => current["navigation"] == true && payload.is_null(),
        "viewport" => payload["scale"]
            .as_f64()
            .is_some_and(|n| n.is_finite() && n > 0.0),
        "pan" => point(payload),
        "zoom" => payload["factor"]
            .as_f64()
            .is_some_and(|n| n.is_finite() && (0.01..=100.0).contains(&n)),
        "pick" => {
            point(&payload["point"])
                && payload["scale"]
                    .as_f64()
                    .is_some_and(|n| n.is_finite() && n > 0.0)
        }
        "gesture" => {
            payload["points"].as_array().is_some_and(|p| {
                (2..=crate::annotation::document::MAX_POINTS).contains(&p.len())
                    && p.iter().all(point)
            }) && payload["scale"]
                .as_f64()
                .is_some_and(|n| n.is_finite() && n > 0.0)
        }
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err("invalid canvas intent".into())
    }
}

pub fn validate_fill(value: &Value) -> Result<(), String> {
    let design = matches!(
        value["colour"].as_str(),
        Some("design.canvas" | "design.dock" | "design.base")
    );
    if !(design
        || value["colour"].as_array().is_some_and(|c| {
            c.len() == 3
                && c.iter().all(|v| {
                    v.as_f64().is_some_and(|n| {
                        n.is_finite() && (0.0..=255.0).contains(&n) && n.fract() == 0.0
                    })
                })
        }))
        || !["fill", "fit", "centre", "tile", "stretch"]
            .contains(&value["fit"].as_str().unwrap_or(""))
    {
        return Err("image-fill requires RGB colour and fill/fit/centre/tile/stretch".into());
    }
    validate(value)
}
pub(crate) fn decode_surface(path: &std::path::Path) -> Result<egui::ColorImage, String> {
    use crate::raster_decode::{check_jpeg, decode_avif, decode_bounded_upright, raster_format};
    use image::ImageFormat;

    const MAX_PIXELS: u64 = 16_777_216;
    let bytes = thumbs::cache::read_regular(path, 32 * 1024 * 1024).map_err(|e| e.to_string())?;
    let rgba = if crate::svg_image::looks_like(&bytes) {
        // SVG has its own 8 Mi-pixel cap, checked before rendering.
        let svg = crate::svg_image::Svg::parse(&bytes)?;
        svg.render(svg.size)?
    } else {
        match raster_format(&bytes, Some(path)) {
            Some(ImageFormat::Avif) => decode_avif(&bytes, MAX_PIXELS, Some(path))?,
            Some(
                format @ (ImageFormat::Png
                | ImageFormat::Jpeg
                | ImageFormat::WebP
                | ImageFormat::Gif),
            ) => {
                check_jpeg(&mut std::io::Cursor::new(&bytes))?;
                let reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
                let mut limits = image::Limits::default();
                limits.max_image_width = Some(8192);
                limits.max_image_height = Some(8192);
                limits.max_alloc = Some(128 * 1024 * 1024);
                decode_bounded_upright(reader, limits, MAX_PIXELS)?.into_rgba8()
            }
            _ => return Err("unsupported image format".into()),
        }
    };
    Ok(egui::ColorImage::from_rgba_unmultiplied(
        [rgba.width() as usize, rgba.height() as usize],
        rgba.as_raw(),
    ))
}

// image 0.25 accepts SHORT only. Some cameras encode tag 274 as LONG;
// normalise just that inline field, then let image parse/apply orientation.
pub(crate) fn normalise_orientation_long(exif: &mut [u8]) {
    let little = match exif.get(..4) {
        Some(b"II\x2a\0") => true,
        Some(b"MM\0\x2a") => false,
        _ => return,
    };
    let short = |b: &[u8]| {
        if little {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        }
    };
    let long = |b: &[u8]| {
        if little {
            u32::from_le_bytes(b.try_into().unwrap())
        } else {
            u32::from_be_bytes(b.try_into().unwrap())
        }
    };
    let Some(offset) = exif
        .get(4..8)
        .map(long)
        .and_then(|n| usize::try_from(n).ok())
    else {
        return;
    };
    let Some(ifd) = exif.get_mut(offset..) else {
        return;
    };
    let Some(count) = ifd.get(..2).map(short) else {
        return;
    };
    for entry in ifd[2..]
        .as_chunks_mut::<12>()
        .0
        .iter_mut()
        .take(count as usize)
    {
        if short(&entry[..2]) != 274 {
            continue;
        }
        if short(&entry[2..4]) != 3 || long(&entry[4..8]) != 1 {
            let value = if short(&entry[2..4]) == 4 && long(&entry[4..8]) == 1 {
                long(&entry[8..12])
            } else {
                0
            };
            let value = u16::try_from(value).unwrap_or(0);
            entry[2..4].copy_from_slice(&if little {
                3u16.to_le_bytes()
            } else {
                3u16.to_be_bytes()
            });
            entry[4..8].copy_from_slice(&if little {
                1u32.to_le_bytes()
            } else {
                1u32.to_be_bytes()
            });
            entry[8..10].copy_from_slice(&if little {
                value.to_le_bytes()
            } else {
                value.to_be_bytes()
            });
            entry[10..12].fill(0);
        }
        return; // The first orientation entry wins, even when malformed.
    }
}

pub(crate) fn decode_document(path: &std::path::Path) -> Option<egui::ColorImage> {
    let doc = crate::annotation::document::Document::open(path).ok()?;
    let (w, h) = doc.dimensions();
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [w as usize, h as usize],
        doc.original().as_raw(),
    ))
}
#[cfg(test)]
mod svg_tests;
#[cfg(test)]
mod retained_tests {
    use super::*;

    #[test]
    fn navigation_canvas_refuses_drag_paths() {
        let mut value = serde_json::json!({
            "phase":"ready", "path":"/home/user/picture.png", "canvas":true,
            "navigation":true, "enabled":true, "zoom":1, "pan":{"x":0,"y":0},
            "width":16, "height":16, "colour":"design.canvas", "fit":"fit"
        });
        validate_canvas(&value).unwrap();
        value["drag_paths"] = serde_json::json!(["/home/user/picture.png"]);
        let error = validate_canvas(&value).unwrap_err();
        assert!(error.contains("drag_paths") && error.contains("button"));
    }

    #[test]
    fn successful_surface_retry_clears_previous_decode_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("retry.png");
        std::fs::write(&path, b"broken").unwrap();
        let mut images = Images::surface();
        let ctx = egui::Context::default();
        let value = serde_json::json!({"phase": "ready", "path": path});
        let draw_until = |images: &mut Images, ready: fn(&Slot) -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                ctx.run_ui(Default::default(), |ui| {
                    images.draw(ui, "retry", &value);
                })
                .drop_without_applying_deltas();
                if ready(&images.slots["retry"]) {
                    break;
                }
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        draw_until(&mut images, |slot| slot.error.is_some());
        std::fs::write(&path, thumbs::png::blank()).unwrap();
        let key = ("retry".into(), path.to_str().unwrap().to_owned());
        assert!(images.decoder.ask(&key, &path, &ctx));
        draw_until(&mut images, |slot| slot.texture.is_some());
        assert!(images.slots["retry"].error.is_none());
    }

    #[test]
    fn checkerboard_texture_changes_sampling_at_one_physical_pixel() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("checkerboard.png");
        image::RgbaImage::from_fn(2, 2, |x, y| {
            let shade = if x == y { 0 } else { 255 };
            image::Rgba([shade, shade, shade, 255])
        })
        .save(&path)
        .unwrap();
        let store = crate::raster::Rasters::default();
        let loaded = store.load(&path).unwrap();
        let handle = loaded["handle"].as_str().unwrap();
        let mut images = Images::surface();
        images.set_rasters(Some(store.clone()));
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(2.0);
        let mut value = serde_json::json!({
            "phase": "ready", "handle": handle, "canvas": true, "navigation": true,
            "actual": true, "width": 2, "height": 2, "pan": {"x": 0, "y": 0},
            "colour": "design.base", "fit": "fit"
        });
        let mut previous = None;
        for (zoom, expected_filter, reload) in [
            (4.0, egui::TextureFilter::Nearest, true),
            (3.0, egui::TextureFilter::Nearest, false),
            (1.0, egui::TextureFilter::Linear, true),
            (0.5, egui::TextureFilter::Linear, false),
            (4.0, egui::TextureFilter::Nearest, true),
        ] {
            value["zoom"] = serde_json::json!(zoom);
            let output = ctx.run_ui(Default::default(), |ui| {
                images.begin();
                images.draw_fill(ui, "checkerboard", &value);
                images.finish();
            });
            let id = images.slots["checkerboard"].texture.as_ref().unwrap().id();
            let manager = ctx.tex_manager();
            let manager = manager.read();
            let metadata = manager.meta(id).unwrap();
            assert_eq!(metadata.options.magnification, expected_filter);
            assert_eq!(metadata.options.minification, egui::TextureFilter::Linear);
            if let Some((old_id, old_key)) = previous {
                assert_eq!(id != old_id, reload);
                assert_eq!(metadata.name != old_key, reload);
            } else {
                // Filter changes can still upload from the slot's retained pixels.
                store.release(handle);
            }
            assert_eq!(output.textures_delta.set.contains_key(&id), reload);
            previous = Some((id, metadata.name.clone()));
            drop(manager);
            output.drop_without_applying_deltas();
            assert_eq!(store.texture_bytes(), 16);
        }
    }

    #[test]
    fn viewer_exif_orientations_and_edge_rules() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("orientation.jpg");
        let pixels = image::RgbImage::from_fn(3, 2, |x, y| {
            image::Rgb([(x * 70) as u8, (y * 120) as u8, 40])
        });
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 100)
            .encode_image(&pixels)
            .unwrap();
        std::fs::write(&path, &jpeg).unwrap();
        let baseline = decode_surface(&path).unwrap();
        // Source pixel indices for EXIF 1..8, including mirrored diagonals.
        let orders = [
            vec![0, 1, 2, 3, 4, 5],
            vec![2, 1, 0, 5, 4, 3],
            vec![5, 4, 3, 2, 1, 0],
            vec![3, 4, 5, 0, 1, 2],
            vec![0, 3, 1, 4, 2, 5],
            vec![3, 0, 4, 1, 5, 2],
            vec![5, 2, 4, 1, 3, 0],
            vec![2, 5, 1, 4, 0, 3],
        ];
        for little in [false, true] {
            for kind in [2u16, 3, 4] {
                for value in [0u32, 1, 2, 3, 4, 5, 6, 7, 8, 9, 65536] {
                    let s = |n: u16| {
                        if little {
                            n.to_le_bytes()
                        } else {
                            n.to_be_bytes()
                        }
                    };
                    let l = |n: u32| {
                        if little {
                            n.to_le_bytes()
                        } else {
                            n.to_be_bytes()
                        }
                    };
                    let mut exif = if little {
                        b"II\x2a\0".to_vec()
                    } else {
                        b"MM\0\x2a".to_vec()
                    };
                    exif.extend(l(8));
                    exif.extend(s(2));
                    exif.extend(s(274));
                    exif.extend(s(kind));
                    exif.extend(l(1));
                    if kind == 3 {
                        exif.extend(s(u16::try_from(value).unwrap_or(0)));
                        exif.extend([0, 0]);
                    } else {
                        exif.extend(l(value));
                    }
                    // A second orientation must never override the first.
                    exif.extend(s(274));
                    exif.extend(s(3));
                    exif.extend(l(1));
                    exif.extend(s(3));
                    exif.extend([0, 0]);
                    exif.extend(l(0));
                    let check = |chunk: &[u8], expected: usize| {
                        let mut bytes = jpeg[..2].to_vec();
                        bytes.extend([0xff, 0xe1]);
                        bytes.extend(((chunk.len() + 8) as u16).to_be_bytes());
                        bytes.extend(b"Exif\0\0");
                        bytes.extend(chunk);
                        bytes.extend(&jpeg[2..]);
                        std::fs::write(&path, bytes).unwrap();
                        let actual = decode_surface(&path).unwrap();
                        assert_eq!(actual.size, if expected >= 4 { [2, 3] } else { [3, 2] });
                        assert_eq!(
                            actual.pixels,
                            orders[expected]
                                .iter()
                                .map(|i| baseline.pixels[*i])
                                .collect::<Vec<_>>(),
                            "kind={kind} value={value} little={little}"
                        );
                    };
                    let expected = if kind != 2 && (1..=8).contains(&value) {
                        value as usize - 1
                    } else {
                        0
                    };
                    check(&exif, expected);
                    // Incomplete metadata is identity, not a failed image load.
                    for end in 0..22 {
                        check(&exif[..end], 0);
                    }
                }
            }
        }
    }
    #[test]
    fn svg_texture_tracks_zoom_and_preview_uses_the_same_decoder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.svg");
        std::fs::write(&path,"<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16'><rect width='16' height='16' fill='red'/></svg>").unwrap();
        assert_eq!(crate::thumbnail::decode(&path).unwrap().size, [512, 512]);
        let store = crate::raster::Rasters::default();
        let loaded = store.load(&path).unwrap();
        let mut images = Images::surface();
        images.set_rasters(Some(store));
        let ctx = egui::Context::default();
        for zoom in [1, 8] {
            let value = serde_json::json!({"phase":"ready","handle":loaded["handle"],"canvas":true,"navigation":true,"actual":true,"width":16,"height":16,"pan":{"x":0,"y":0},"zoom":zoom,"colour":"design.base","fit":"fit"});
            ctx.run_ui(Default::default(), |ui| {
                images.begin();
                images.draw_fill(ui, "svg", &value);
                images.finish();
            })
            .drop_without_applying_deltas();
            assert_eq!(
                images.slots["svg"].texture.as_ref().unwrap().size(),
                [16 * zoom, 16 * zoom]
            );
        }
    }
    #[test]
    fn missing_scene_handle_reports_failure_without_loading_a_path() {
        let mut images = Images::scene();
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("raster:missing");
        image::RgbaImage::new(2, 3)
            .save_with_format(&path, image::ImageFormat::Png)
            .unwrap();
        let value = serde_json::json!({"phase":"ready","handle":"raster:missing","path":path,"scene_size":[32,24]});
        let output = ctx.run_ui(Default::default(), |ui| {
            images.draw(ui, "missing", &value);
        });
        assert_eq!(images.decoder.requests(), 0);
        assert!(images.slots.is_empty());
        assert!(output.shapes.iter().any(|s| matches!(&s.shape,
            egui::Shape::Text(t) if t.galley.job.text.starts_with("Image unavailable"))));
        output.drop_without_applying_deltas();
    }

    #[test]
    fn retained_raster_draws_after_source_removal_and_releases_on_surface_removal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.png");
        image::RgbaImage::new(2, 3).save(&path).unwrap();
        let store = crate::raster::Rasters::default();
        let decoded = store.load(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        let handle = decoded["handle"].as_str().unwrap();
        let value =
            serde_json::json!({"phase":"ready","handle":handle,"colour":[0,0,0],"fit":"centre"});
        validate_fill(&value).unwrap();
        let mut images = Images::surface();
        images.set_rasters(Some(store.clone()));
        let ctx = egui::Context::default();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            images.begin();
            images.draw_fill(ui, "surface", &value);
            images.finish();
        })
        .drop_without_applying_deltas();
        assert!(images.slots["surface"].texture.is_some());
        store.release(handle);
        assert_eq!(
            store.bytes(),
            24,
            "the visible surface retains its decoded pixels"
        );
        images.begin();
        images.finish();
        assert_eq!(
            store.bytes(),
            0,
            "removing a surface drops its raster lease"
        );
    }
}
