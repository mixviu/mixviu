// SPDX-License-Identifier: MIT OR Apache-2.0
//! `drag_paths`: the local files a control offers to other applications. Table
//! rows, push buttons and the image canvas follow the same rules here, and the
//! window host hands an offer to the compositor once the pointer leaves the
//! window.
use egui::{Id, Response, Sense, Ui};
use serde_json::Value;

/// A button's or a canvas's drag. Table rows carry theirs with their local drop keys.
#[derive(Clone)]
struct Files {
    source: Id,
    paths: Vec<String>,
}

/// Refuse a `drag_paths` that is not absolute local paths. Absent and null
/// offer nothing.
pub(crate) fn validate(paths: Option<&Value>) -> Result<(), String> {
    match paths {
        Some(paths)
            if !paths.is_null()
                && paths.as_array().is_none_or(|list| {
                    list.iter()
                        .any(|path| files::chooser::location(path).is_err())
                }) =>
        {
            Err("drag_paths must contain absolute local paths".into())
        }
        _ => Ok(()),
    }
}

/// The paths `item` offers; `None` when it declines to leave the window.
pub(crate) fn of(item: &Value) -> Option<impl Iterator<Item = String> + '_> {
    let list = item["drag_paths"]
        .as_array()
        .filter(|list| !list.is_empty())?;
    Some(list.iter().filter_map(Value::as_str).map(str::to_owned))
}

fn offers_id(ctx: &egui::Context) -> Id {
    Id::unique(("viu.drag_paths", ctx.viewport_id()))
}

/// Something in this viewport has `drag_paths`, so the host connects its data
/// device before the first press.
pub(crate) fn declare(ctx: &egui::Context) {
    let id = offers_id(ctx);
    ctx.data_mut(|data| data.insert_temp(id, true));
}

pub(crate) fn offers_files(ctx: &egui::Context) -> bool {
    let id = offers_id(ctx);
    ctx.data(|data| data.get_temp(id)).unwrap_or(false)
}

/// Let a button offer `item`'s files. A press that does not move stays a
/// click, and a disabled button offers nothing.
pub(crate) fn button(response: Response, id: &str, item: &Value) -> Response {
    if !item["drag_paths"].is_array() {
        return response;
    }
    declare(&response.ctx);
    if of(item).is_none() {
        return response;
    }
    let response = response.interact(Sense::drag());
    offer(&response, id, item, true);
    response
}

/// Only the starting control can renew the offer, with the original paths.
pub(crate) fn offer(response: &Response, id: &str, item: &Value, start: bool) {
    if !response.enabled() || item["enabled"] == false {
        return;
    }
    let ctx = &response.ctx;
    let source = response.id.with((id, item["id"].as_str()));
    if start && response.drag_started_by(egui::PointerButton::Primary) {
        let Some(paths) = of(item) else { return };
        response.dnd_set_drag_payload(Files {
            source,
            paths: paths.collect(),
        });
    } else if !egui::DragAndDrop::payload::<Files>(ctx).is_some_and(|held| {
        held.source == source && of(item).is_some_and(|paths| paths.eq(held.paths.iter().cloned()))
    }) {
        return;
    }
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|data| data.insert_temp(source, pass));
}

/// Check every pass, even inside the window. A withdrawn offer stays withdrawn.
pub(crate) fn hand_off(
    ui: &Ui,
    source: Option<&toolkit::file_drag::Source>,
    generation: u64,
    ready: bool,
) -> Option<Vec<String>> {
    let ctx = ui.ctx();
    if let Some(files) = egui::DragAndDrop::payload::<Files>(ctx) {
        let seen = ctx.data(|data| data.get_temp::<u64>(files.source));
        if seen != Some(ctx.cumulative_pass_nr()) {
            egui::DragAndDrop::clear_payload(ctx);
        } else if ready
            && source?.hand_off(ctx, generation, &files.paths, || {
                crate::drag_label::icon(ui, &files.paths)
            })
        {
            return Some(files.paths.clone());
        }
    } else if let Some(source) = source
        && let Some(paths) = crate::tree_table::dragged_paths(ctx)
    {
        source.hand_off(ctx, generation, &paths, || {
            crate::drag_label::icon(ui, &paths)
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_absolute_local_paths_are_offered() {
        for good in [
            json!({}),
            json!({"drag_paths":null}),
            json!({"drag_paths":[]}),
            json!({"drag_paths":["/home/user/a b.png", "file:///home/user/a%20b.png"]}),
        ] {
            assert_eq!(validate(good.get("drag_paths")), Ok(()), "{good}");
        }
        for bad in [
            json!({"drag_paths":"/home/user/a.png"}),
            json!({"drag_paths":["a.png"]}),
            json!({"drag_paths":["/home/user/a.png", "./b.png"]}),
            json!({"drag_paths":["sftp://example.org/a.png"]}),
            json!({"drag_paths":[1]}),
        ] {
            assert!(validate(bad.get("drag_paths")).is_err(), "{bad}");
        }
    }

    #[test]
    fn push_buttons_and_command_items_refuse_a_relative_path() {
        use crate::widgets::Widget;
        let relative = json!(["picture.png"]);
        let button = Widget::new("offer", "button", "Offer", json!(""))
            .with_properties(json!({"text":"Offer","drag_paths":relative}));
        let bar = Widget::new(
            "bar",
            "command-bar",
            "File",
            json!([{"id":"offer","label":"Offer","enabled":true,"drag_paths":relative}]),
        );
        for widget in [button, bar] {
            let refused = widget.validate_model(&json!({})).unwrap_err();
            assert_eq!(refused, "drag_paths must contain absolute local paths");
        }
    }

    /// The press, move and release of one gesture on a button drawn by `item`.
    fn gesture(item: &Value, travel: f32) -> (bool, bool) {
        let ctx = egui::Context::default();
        let mut rect = egui::Rect::NOTHING;
        let mut frame = |events: Vec<egui::Event>| {
            let (mut clicked, mut dragging) = (false, false);
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                let response = button(ui.button("Offer"), "offer", item);
                rect = response.rect;
                clicked = response.clicked();
                dragging = egui::DragAndDrop::payload::<Files>(ui.ctx()).is_some();
            })
            .drop_without_applying_deltas();
            (rect, clicked, dragging)
        };
        let start = frame(vec![]).0.center();
        let press = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        frame(vec![egui::Event::PointerMoved(start)]);
        frame(vec![press(start, true)]);
        let end = start + egui::vec2(travel, 0.0);
        let dragged = frame(vec![egui::Event::PointerMoved(end)]).2;
        let clicked = frame(vec![press(end, false)]).1;
        (clicked, dragged)
    }

    #[test]
    fn a_click_stays_a_click_and_a_move_offers_the_files() {
        let item = json!({"drag_paths":["/home/user/a.png"]});
        assert_eq!(gesture(&item, 0.0), (true, false));
        assert_eq!(gesture(&item, 40.0), (false, true));
        for declined in [json!({}), json!({"drag_paths":[]})] {
            assert!(!gesture(&declined, 40.0).1, "{declined}");
        }
    }
}
