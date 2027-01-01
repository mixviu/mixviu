use super::*;

fn drawn_heights(tune: Option<&str>) -> [f32; 3] {
    use settings::view::{Look, View};
    // Registry 13 stores the old names and resolves them to the shared sizes.
    let changes = tune
        .into_iter()
        .map(|name| (format!("tune.style.{name}"), json!(42)))
        .collect();
    let values = settings::registry::apply(&Default::default(), &changes, &[]).unwrap();
    let theme = toolkit::session_look::look(&Look::of(&values), None).unwrap();
    let ctx = egui::Context::default();
    toolkit::install(&ctx, &theme);
    let mut heights = [0.; 3];
    ctx.run_ui(Default::default(), |ui| {
        let mut widgets = Widgets::default();
        let mut list = Widget::new("items", "list", "Items", json!(0));
        list.properties = json!({"dataset":"rows","row_count":1});
        let model = json!({"datasets":{"rows":[["One"]]}});
        ui.set_max_width(400.);
        widgets.draw(ui, &list, &json!(0), &model, &mut Vec::new());
        heights = [
            widgets.geometry["items.0"].height(),
            ui.add(toolkit::button::PushButton::primary("Save"))
                .rect
                .height(),
            toolkit::field::text(ui, &mut String::new(), "Name", 120.)
                .rect
                .height(),
        ];
    })
    .drop_without_applying_deltas();
    heights
}

#[test]
fn tuned_list_row_height_is_drawn() {
    assert_eq!(drawn_heights(None)[0], 30.);
    assert_eq!(drawn_heights(Some("menu_row_height"))[0], 42.);
}

#[test]
fn tuned_button_height_is_drawn() {
    assert_eq!(drawn_heights(None)[1], 32.);
    assert_eq!(drawn_heights(Some("push_height"))[1], 42.);
}

#[test]
fn tuned_text_field_height_is_drawn() {
    assert_eq!(drawn_heights(None)[2], 32.);
    assert_eq!(drawn_heights(Some("field_height"))[2], 42.);
}

#[test]
fn row_identity_survives_head_edits_sort_and_duplicate_occurrences() {
    let rows = vec![json!(["a"]), json!(["b"]), json!(["a"])];
    let before = row_motion_keys(&rows, None);
    let removed = row_motion_keys(&rows[1..], None);
    assert_eq!(removed[0], before[1]);
    assert_eq!(removed[1], before[0]); // Indistinguishable duplicate #0 remains.
    assert_ne!(before[0], before[2]);
    let sorted = row_motion_keys(&[rows[1].clone(), rows[0].clone(), rows[2].clone()], None);
    assert_eq!(
        sorted,
        vec![before[1].clone(), before[0].clone(), before[2].clone()]
    );
    let keyed = row_motion_keys(&[json!(["old", "id"])], Some(1));
    assert_eq!(keyed, row_motion_keys(&[json!(["new", "id"])], Some(1)));
}

#[test]
fn explicit_key_column_is_validated() {
    let widget = |column| {
        Widget::decode(&json!({"id":"list","kind":"list","label":"Rows","initial":0,"properties":{"dataset":"rows","row_count":2,"key_column":column}})).unwrap()
    };
    let model = json!({"datasets":{"rows":[["same","a"],["same","b"]]}});
    assert!(widget(json!(1)).validate_model(&model).is_ok());
    for column in [json!(-1), json!(0.5), json!("key"), json!(2), json!(0)] {
        assert!(widget(column).validate_model(&model).is_err());
    }
    assert!(
        widget(json!(1))
            .validate_model(&json!({"datasets":{"rows":[["a",""],["b","id"]]}}))
            .is_err()
    );
}

#[test]
fn collection_review_sort_headers_hover_and_focus_independently() {
    let ctx = egui::Context::default();
    crate::appearance::install(&ctx);
    let mut widget = Widget::new("table", "table", "", json!(0));
    widget.properties = json!({"dataset":"rows","columns":["Name","Size"]});
    let model = json!({"datasets":{"rows":[["Example", "1 KiB"]]}});
    let mut widgets = Widgets::default();
    let frame = |widgets: &mut Widgets, events| {
        ctx.run_ui(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |ui| {
                ui.set_max_width(400.0);
                widgets.draw(ui, &widget, &json!(0), &model, &mut Vec::new());
            },
        )
    };
    frame(&mut widgets, Vec::new()).drop_without_applying_deltas();
    let name = widgets.geometry["table.sort"];
    let size = widgets.geometry["table.sort.size"];
    assert_eq!(name.right(), size.left());
    let hover = ctx.global_style().visuals.widgets.hovered.weak_bg_fill;
    let chrome = toolkit::chrome::Chrome::of(&ctx);
    let stroke = egui::Stroke::new(chrome.style.focus_ring as f32, chrome.palette.accent);
    for (key, cell) in [("table.sort", name), ("table.sort.size", size)] {
        widgets.request_focus(key, None).unwrap();
        // The fill and the ring are drawn inset, as a row's are.
        let drawn = |rect: Rect| rect.shrink2(egui::vec2(chrome.style.space_sm as f32, 0.0));
        let out = frame(&mut widgets, vec![egui::Event::PointerMoved(cell.center())]);
        let painted = |fill: bool| -> Vec<Rect> {
            out.shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Rect(shape)
                        if (if fill {
                            shape.fill == hover
                        } else {
                            shape.stroke == stroke
                        }) && (shape.rect == drawn(name) || shape.rect == drawn(size)) =>
                    {
                        Some(shape.rect)
                    }
                    _ => None,
                })
                .collect()
        };
        assert_eq!(painted(true), [drawn(cell)], "{key} hover");
        assert_eq!(painted(false), [drawn(cell)], "{key} focus");
        out.drop_without_applying_deltas();
    }
}
