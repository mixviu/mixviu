// SPDX-License-Identifier: MIT OR Apache-2.0
use crate::{
    native_bus::{Endpoint, Request},
    scene_layout::{Geometry, id_filter, rect_json},
};
use egui::{Pos2, Rect, emath::TSTransform, vec2};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

const FRAME_TIMEOUT: Duration = Duration::from_secs(1);

pub(super) fn command(app: &str) -> String {
    format!("{app}.scene.layout")
}

pub(super) fn descriptor(app: &str) -> Value {
    json!({"name":command(app),"args":{"nodes":"array?","lists":"array?"},
        "description":"Painted scene layout in output-local logical pixels","read_only":true})
}

pub(super) fn unavailable(message: &str) -> (u8, Value) {
    (
        10,
        json!({"error_code":"SCENE_NOT_RENDERED","message":message,
        "hint":"Show the app's root window on the current workspace."}),
    )
}

pub(super) struct NodeFilters {
    nodes: Option<BTreeSet<String>>,
    lists: Option<BTreeSet<String>>,
}

pub(super) struct Query<F = NodeFilters> {
    deadline: Instant,
    pub(super) filter: F,
    request: Request,
}

impl Query {
    pub(super) fn queue(queue: &mut Vec<Self>, request: Request, ctx: &egui::Context) {
        if Self::enqueue(queue, request, |args| {
            Ok(NodeFilters {
                nodes: id_filter(args, "nodes")?,
                lists: id_filter(args, "lists")?,
            })
        }) {
            ctx.request_repaint();
            ctx.request_repaint_after(FRAME_TIMEOUT);
        }
    }
}

impl<F> Query<F> {
    pub(super) fn enqueue(
        queue: &mut Vec<Self>,
        request: Request,
        parse: impl FnOnce(&Value) -> Result<F, &'static str>,
    ) -> bool {
        let filter = match parse(&request.args) {
            Ok(filters) if request.args.is_object() || request.args.is_null() => filters,
            result => {
                let message = result.err().unwrap_or("arguments must be an object");
                let _ = request
                    .reply
                    .send((10, json!({"error_code":"BAD_ARGUMENT","message":message})));
                return false;
            }
        };
        Self::expire(queue);
        if queue.len() >= 32 {
            let _ = request.reply.send((10, json!({"error_code":"BUSY"})));
            return false;
        }
        queue.push(Self {
            deadline: Instant::now() + FRAME_TIMEOUT,
            filter,
            request,
        });
        true
    }

    pub(super) fn deadline(&self) -> Instant {
        self.deadline
    }

    pub(super) fn answer(self, value: Value) {
        let _ = self.request.reply.send((0, value));
    }

    pub(super) fn expire(queue: &mut Vec<Self>) {
        let now = Instant::now();
        let mut i = 0;
        while i < queue.len() {
            if queue[i].request.reply.is_closed() {
                queue.swap_remove(i);
            } else if queue[i].deadline <= now {
                let query = queue.swap_remove(i);
                let _ = query
                    .request
                    .reply
                    .send(unavailable("No app frame was painted"));
            } else {
                i += 1;
            }
        }
    }
}

pub(super) struct Frame {
    pub(super) geometry: Geometry,
    pub(super) scene: String,
    pub(super) revision: u64,
    pub(super) viewport: Rect,
    pub(super) zoom: f32,
}

struct Placement {
    transform: TSTransform,
    surface: Rect,
    scale: f64,
    output: String,
    window: Value,
}

impl Frame {
    fn placement(&self, window: &Value, output: &Value) -> Option<Placement> {
        let number = |row: &Value, key: &str| row[key].as_f64().map(|n| n as f32);
        let origin = vec2(
            number(window, "x")? - number(output, "x")?,
            number(window, "y")? - number(output, "y")?,
        );
        let size = vec2(number(window, "width")?, number(window, "height")?);
        // Refuse a configure in flight where the composited buffer has a
        // different extent from the viewport sampled in this pass.
        let delta = size - self.viewport.size() * self.zoom;
        if delta.x.abs().max(delta.y.abs()) > 1.0 || window["fullscreen_pending"] == true {
            return None;
        }
        let scale = output["scale"].as_f64()?;
        let factor = number(&window["scale"], "factor")?;
        let anchor = &window["scale"]["anchor"];
        let anchor = vec2(
            number(window, "window_x")? - number(window, "x")? + number(anchor, "x")?,
            number(window, "window_y")? - number(window, "y")? + number(anchor, "y")?,
        );
        let translate = &window["translate"];
        let translate = vec2(number(translate, "x")?, number(translate, "y")?);
        let min = origin + translate + anchor * (1.0 - factor);
        Some(Placement {
            transform: TSTransform {
                scaling: self.zoom * factor,
                translation: min - self.viewport.min.to_vec2() * self.zoom * factor,
            },
            surface: Rect::from_min_size(Pos2::ZERO + min, size * factor),
            scale,
            output: output["name"].as_str()?.into(),
            window: json!({"app_id":window["app_id"],"id":window["id"].as_u64()?,"generation":window["generation"].as_u64()?}),
        })
    }

    pub(super) fn reply(self, bus: &Endpoint, app_id: &str, queries: Vec<Query>) {
        let (Some(client), Some(runtime)) = (bus.client(), bus.runtime_handle()) else {
            for q in queries {
                let _ = q
                    .request
                    .reply
                    .send(unavailable("Compositor Bus unavailable"));
            }
            return;
        };
        let app_id = app_id.to_owned();
        runtime.spawn(async move {
            let locate = async {
                let windows = client.call("comp", "comp.windows.list", json!({"app_id":app_id,"visible":true})).await.ok()?;
                let mut matches = windows["windows"].as_array()?.iter().filter(|window| {
                    window["pid"].as_u64() == Some(u64::from(std::process::id()))
                });
                let window = matches.next()?;
                if matches.next().is_some() {
                    return None;
                }
                let output = window["output"].as_str()?;
                let output = client.call("comp", "comp.props.get", json!({"path":format!("outputs.{output}")})).await.ok()?;
                self.placement(window, &output)
            };
            let placement = tokio::time::timeout(Duration::from_secs(1), locate).await.ok().flatten();
            for q in queries {
                if q.request.reply.is_closed() {
                    continue;
                }
                let result = if let Some(p) = &placement {
                    let (nodes, mut rows) = self.geometry.reply(p.transform, q.filter.nodes.as_ref());
                    if let Some(lists) = &q.filter.lists {
                        rows.retain(|id, _| lists.contains(id));
                    }
                    (0, json!({"scene":self.scene,"revision":self.revision,"output":p.output,
                        "surface":rect_json(p.surface),"scale":p.scale,"window":p.window,"nodes":nodes,"rows":rows}))
                } else {
                    unavailable("No unique visible compositor window matches the painted viewport")
                };
                let _ = q.request.reply.send(result);
            }
        });
    }
}
