// SPDX-License-Identifier: MIT OR Apache-2.0
//! `drag_paths`: the local files a control offers to other applications. Table
//! rows, push buttons and the image canvas follow the same rules here, and the
//! window host hands an offer to the compositor once the pointer leaves the
//! window.
use egui::{Id, Response, Sense, Ui};
use serde_json::Value;

/// A button's or a canvas's drag. Table rows carry theirs with their local drop keys.
#[derive(Clone)]
struct Files(Vec<String>);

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
pub(crate) fn button(response: Response, item: &Value) -> Response {
    if !item["drag_paths"].is_array() {
        return response;
    }
    declare(&response.ctx);
    if of(item).is_none() {
        return response;
    }
    let response = response.interact(Sense::drag());
    offer(&response, item);
    response
}

/// Offer `item`'s files with the drag that starts on `response` this frame.
pub(crate) fn offer(response: &Response, item: &Value) {
    if response.drag_started_by(egui::PointerButton::Primary)
        && let Some(paths) = of(item)
    {
        response.dnd_set_drag_payload(Files(paths.collect()));
    }
}

/// Call after drawing: hand the drag in progress, if it offers files, to the
/// window's data device.
pub(crate) fn hand_off(ui: &Ui, source: &toolkit::file_drag::Source, generation: u64) {
    let paths = egui::DragAndDrop::payload::<Files>(ui.ctx())
        .map(|files| files.0.clone())
        .or_else(|| crate::tree_table::dragged_paths(ui.ctx()));
    if let Some(paths) = paths {
        source.hand_off(ui.ctx(), generation, &paths, || {
            crate::drag_label::icon(ui, &paths)
        });
    }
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
                let response = button(ui.button("Offer"), item);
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
