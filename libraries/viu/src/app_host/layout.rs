// SPDX-License-Identifier: MIT OR Apache-2.0
use crate::{
    native_bus::{Endpoint, Request},
    scene_layout::{Geometry, bad_layout_argument, id_filter, layout_busy, rect_json},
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
        if request.headers.get("broker_origin").map(String::as_str) == Some("mesh") {
            let _ = request.reply.send((
                10,
                json!({"error_code":"FORBIDDEN","message":"Furniture authority requires a local broker caller"}),
            ));
            return false;
        }
        let filter = match parse(&request.args) {
            Ok(filters) if request.args.is_object() || request.args.is_null() => filters,
            result => {
                let message = result.err().unwrap_or("arguments must be an object");
                let _ = request.reply.send(bad_layout_argument(message));
                return false;
            }
        };
        Self::expire(queue);
        if queue.len() >= 32 {
            let _ = request.reply.send(layout_busy());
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

fn window_size(window: &Value) -> Option<egui::Vec2> {
    Some(vec2(
        window["width"].as_f64()? as f32,
        window["height"].as_f64()? as f32,
    ))
}

impl Frame {
    fn matches_viewport(&self, size: egui::Vec2) -> bool {
        let delta = size - self.viewport.size() * self.zoom;
        delta.x.abs().max(delta.y.abs()) <= 1.0
    }

    fn root_window<'a>(&self, windows: &'a [Value], pid: u32) -> Option<&'a Value> {
        let mut matches = windows.iter().filter(|window| {
            window["pid"].as_u64() == Some(u64::from(pid))
                && window_size(window).is_some_and(|size| self.matches_viewport(size))
        });
        let window = matches.next()?;
        matches.next().is_none().then_some(window)
    }

    fn placement(&self, window: &Value, output: &Value) -> Option<Placement> {
        let number = |row: &Value, key: &str| row[key].as_f64().map(|n| n as f32);
        let origin = vec2(
            number(window, "x")? - number(output, "x")?,
            number(window, "y")? - number(output, "y")?,
        );
        let size = window_size(window)?;
        // Refuse a configure in flight where the composited buffer has a
        // different extent from the viewport sampled in this pass.
        if !self.matches_viewport(size) || window["fullscreen_pending"] == true {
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
                let window = self.root_window(windows["windows"].as_array()?, std::process::id())?;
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
                    let (rc, mut reply) = unavailable(
                        "No unique visible compositor window matches the painted viewport",
                    );
                    reply["hint"] = json!(
                        "Show the app's root window on the current workspace, close any same-sized secondary windows and retry after resizing finishes."
                    );
                    (rc, reply)
                };
                let _ = q.request.reply.send(result);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(command: &str) -> (Request, tokio::sync::oneshot::Receiver<(u8, Value)>) {
        let (reply, rx) = tokio::sync::oneshot::channel();
        (
            Request {
                dispatch: Default::default(),
                from: "peer".into(),
                command: command.into(),
                args: json!({}),
                body: "{}".into(),
                headers: [("broker_origin".into(), "mesh".into())].into(),
                caller: None,
                generation: 1,
                reply,
                close_after_reply: Default::default(),
                delivery: Default::default(),
                deferred: Default::default(),
            },
            rx,
        )
    }

    #[test]
    fn app_and_osd_layout_queries_refuse_mesh_origin() {
        let (app, mut app_reply) = request("gallery.scene.layout");
        let mut app_queue = Vec::new();
        Query::queue(&mut app_queue, app, &egui::Context::default());
        assert!(app_queue.is_empty());
        let (osd, mut osd_reply) = request("osd.scene.layout");
        let mut osd_queue = Vec::new();
        assert!(!Query::enqueue(&mut osd_queue, osd, |_| Ok(None::<String>)));
        assert!(osd_queue.is_empty());
        for reply in [&mut app_reply, &mut osd_reply] {
            assert_eq!(
                reply.try_recv().unwrap(),
                (
                    10,
                    json!({"error_code":"FORBIDDEN","message":"Furniture authority requires a local broker caller"}),
                )
            );
        }
    }

    fn frame() -> Frame {
        Frame {
            geometry: Geometry::default(),
            scene: "example".into(),
            revision: 1,
            viewport: Rect::from_min_size(Pos2::ZERO, vec2(200.0, 100.0)),
            zoom: 1.0,
        }
    }

    fn window() -> Value {
        json!({
            "pid":100, "app_id":"example", "id":1, "generation":2,
            "x":40, "y":60, "window_x":44, "window_y":68,
            "width":200, "height":100, "translate":{"x":0,"y":0},
            "scale":{"factor":1.0,"anchor":{"x":20,"y":10}}
        })
    }

    #[test]
    fn frame_placement_uses_viewport_zoom_and_output_local_window_transform() {
        let mut frame = frame();
        let mut window = window();
        let mut output = json!({"name":"example","scale":2.0,"x":0,"y":0});
        let placement = frame.placement(&window, &output).unwrap();
        assert_eq!(placement.transform.scaling, 1.0);
        assert_eq!(placement.transform.translation, vec2(40.0, 60.0));
        assert_eq!(
            placement.surface,
            frame.viewport.translate(vec2(40.0, 60.0))
        );
        assert_eq!(placement.scale, 2.0);

        window["scale"]["factor"] = json!(0.5);
        window["translate"] = json!({"x":6,"y":-4});
        let placement = frame.placement(&window, &output).unwrap();
        assert_eq!(placement.transform.scaling, 0.5);
        assert_eq!(
            placement.surface,
            Rect::from_min_size(egui::pos2(58.0, 65.0), vec2(100.0, 50.0))
        );
        assert_eq!(
            placement.transform.mul_rect(frame.viewport),
            placement.surface
        );

        frame.viewport = frame.viewport.translate(vec2(10.0, 20.0));
        frame.zoom = 2.0;
        window["width"] = json!(400);
        window["height"] = json!(200);
        output["x"] = json!(-640);
        output["y"] = json!(30);
        let placement = frame.placement(&window, &output).unwrap();
        assert_eq!(
            placement.surface,
            Rect::from_min_size(egui::pos2(698.0, 35.0), vec2(200.0, 100.0))
        );
        assert_eq!(
            placement.transform.mul_rect(frame.viewport),
            placement.surface
        );

        window["fullscreen_pending"] = json!(true);
        assert!(frame.placement(&window, &output).is_none());
        window["fullscreen_pending"] = json!(false);
        window["width"] = json!(398);
        assert!(frame.placement(&window, &output).is_none());
    }

    #[test]
    fn root_window_is_the_unique_pid_and_viewport_size_match() {
        let frame = frame();
        let root = window();
        let mut secondary = window();
        secondary["id"] = json!(2);
        secondary["width"] = json!(250);
        let mut foreign = window();
        foreign["pid"] = json!(200);
        let mut windows = vec![secondary, foreign, root];
        assert_eq!(frame.root_window(&windows, 100), Some(&windows[2]));
        windows[0]["width"] = json!(200);
        assert!(frame.root_window(&windows, 100).is_none());
        assert!(frame.root_window(&windows, 300).is_none());
    }
}
