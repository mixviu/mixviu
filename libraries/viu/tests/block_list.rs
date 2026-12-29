// SPDX-License-Identifier: MIT OR Apache-2.0
use egui::{Context, Event, RawInput, Rect, pos2, vec2};
use serde_json::{Value, json};
use viu::widgets::{Intent, Widget, Widgets};

struct List {
    ctx: Context,
    widgets: Widgets,
    widget: Widget,
    rows: Vec<Value>,
    time: f64,
    measuring: bool,
    /// Every text painted in the last frame.
    painted: Vec<String>,
}

fn row(id: &str, lines: usize) -> Value {
    json!({"id":id,"kind":"text","text":format!("{id}{}", "\nline".repeat(lines - 1))})
}

#[test]
fn an_aside_sits_at_the_right_of_its_row() {
    let mut list = List::new(0, json!({}));
    list.rows = vec![
        json!({"id":"short","kind":"text","text":"Ann","aside":"21:45"}),
        json!({"id":"long","kind":"text","text":"word ".repeat(60),"aside":"Sat 21:45"}),
        json!({"id":"plain","kind":"text","text":"Hello"}),
    ];
    for _ in 0..3 {
        list.frame(vec![]);
    }
    let at = |id: &str| list.widgets.geometry[&format!("blocks.{id}")];
    assert!(!list.widgets.geometry.contains_key("blocks.plain.aside"));
    assert!((at("short.aside").right() - at("long.aside").right()).abs() <= 1.0);
    assert!(at("short.aside").left() > at("short").right() + 100.0);
    assert!(at("long.aside").left() >= at("long").right());
    assert!(at("long").height() > at("short").height() * 2.0);
    assert!(at("long").top() >= at("short").bottom());
    assert!(at("plain").top() >= at("long").bottom());
}

#[test]
fn icon_choices_stand_left_of_the_aside() {
    let mut list = List::new(0, json!({}));
    let choice = |id: &str, icon: &str| json!({"id":id,"label":id,"icon":icon,"value":{"file":3}});
    list.rows = vec![
        json!({"id":"file","kind":"text","text":"word ".repeat(60),"aside":"21:45",
            "aside_tip":"Monday","choices":[choice("open", "external-link"),choice("save", "download")]}),
        json!({"id":"bare","kind":"text","text":"Ann","choices":[choice("stop", "x")]}),
        json!({"id":"none","kind":"text","text":"Ann","aside":"21:45"}),
        json!({"id":"both","kind":"text","text":"Ann","aside":"21:45","choices":[choice("stop", "x")]}),
        json!({"id":"last","kind":"text","text":"Ann"}),
    ];
    for _ in 0..3 {
        list.frame(vec![]);
    }
    let at = |id: &str| list.widgets.geometry[&format!("blocks.{id}")];
    let (open, save, time) = (at("file.open"), at("file.save"), at("file.aside"));
    assert!(at("file").right() <= open.left());
    assert!(open.right() <= save.left() + 0.1 && save.right() <= time.left());
    // Level with the time, and the row is no taller than one without buttons.
    close_to(save.center().y, time.center().y);
    let step = |from: &str, to: &str| at(to).top() - at(from).top();
    close_to(step("both", "last"), step("none", "both"));
    assert!((at("bare.stop").right() - time.right()).abs() <= 1.0);
    let press = |pressed| Event::PointerButton {
        pos: save.center(),
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let mut sent = list.frame(vec![Event::PointerMoved(save.center())]);
    sent.extend(list.frame(vec![press(true)]));
    sent.extend(list.frame(vec![press(false)]));
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].action, "choose");
    assert_eq!(sent[0].value, json!({"item":"file","choice":"save","value":{"file":3}}));
}

#[test]
fn the_aside_and_the_icons_have_tooltips() {
    let mut list = List::new(0, json!({}));
    let full = "Monday 28 December 2026, 21:18:07";
    list.rows = vec![
        json!({"id":"file","kind":"text","text":"Ann","aside":"21:18","aside_tip":full,
            "choices":[{"id":"save","label":"Save plan.pdf","icon":"download","value":{}}]}),
    ];
    for _ in 0..3 {
        list.frame(vec![]);
    }
    let shows = |list: &List, tip: &str| list.painted.iter().any(|text| text == tip);
    for (part, tip) in [("aside", full), ("save", "Save plan.pdf")] {
        assert!(!shows(&list, tip), "{tip} shows before the pointer is there");
        let at = list.widgets.geometry[&format!("blocks.file.{part}")].center();
        // A tooltip waits 0.6 s, which is 36 frames here.
        for _ in 0..45 {
            list.frame(vec![Event::PointerMoved(at)]);
        }
        assert!(shows(&list, tip), "{part}: {:?}", list.painted);
    }
}

#[test]
fn scroll_room_keeps_the_bar_off_the_rows() {
    let edge = |room: bool| {
        let mut list = List::new(0, json!({"scroll_room":room,"stick_to_bottom":true}));
        list.rows = (0..30)
            .map(|i| json!({"id":i.to_string(),"kind":"text","text":"Ann","aside":"21:45"}))
            .collect();
        for _ in 0..4 {
            list.frame(vec![]);
        }
        let view = list.widgets.geometry["blocks"];
        (
            view.right() - list.widgets.geometry["blocks.29.aside"].right(),
            view.bottom() - list.widgets.geometry["blocks.29"].bottom(),
        )
    };
    let (plain, room) = (edge(false), edge(true));
    assert!(room.0 >= plain.0 + 4.0, "{plain:?} {room:?}");
    assert!(room.1 >= plain.1 + 2.0, "{plain:?} {room:?}");
}

impl List {
    fn new(count: usize, mut properties: Value) -> Self {
        properties["max_height"] = json!(160);
        Self {
            ctx: Context::default(),
            widgets: Widgets::default(),
            widget: Widget::new("blocks", "block-list", "", json!([])).with_properties(properties),
            rows: (0..count).map(|i| row(&i.to_string(), i % 7 + 1)).collect(),
            time: 0.0,
            measuring: false,
            painted: Vec::new(),
        }
    }

    fn frame(&mut self, events: Vec<Event>) -> Vec<Intent> {
        self.time += 1.0 / 60.0;
        let model = json!({"values":{"blocks":self.rows}});
        let mut intents = Vec::new();
        let mut output = self.ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 300.0))),
                    time: Some(self.time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let mut scope = egui::UiBuilder::new();
                    if self.measuring {
                        scope = scope.sizing_pass();
                    }
                    self.widgets.begin_frame();
                    ui.scope_builder(scope, |ui| {
                        intents.extend(self.widgets.widget(ui, &self.widget, &model));
                    });
                    self.widgets.finish_frame().unwrap();
                },
            );
        self.painted = std::mem::take(&mut output.shapes)
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        output.drop_without_applying_deltas();
        intents
    }

    fn wheel(&mut self, points: f32) -> Vec<Intent> {
        let mut intents = self.frame(vec![
            Event::PointerMoved(self.widgets.geometry["blocks"].center()),
            Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: vec2(0.0, points),
                modifiers: egui::Modifiers::NONE,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
            },
        ]);
        for _ in 0..40 {
            intents.extend(self.frame(vec![]));
        }
        intents
    }

    fn rect(&self, id: &Value) -> Rect {
        self.widgets.geometry[&format!("blocks.{}", id.as_str().unwrap())]
    }

    fn first_visible(&self) -> usize {
        let view = self.widgets.geometry["blocks"];
        self.rows
            .iter()
            .position(|row| self.rect(&row["id"]).intersects(view))
            .unwrap()
    }

    fn last_is_visible(&self) {
        let last = self.rect(&self.rows.last().unwrap()["id"]);
        close_to(last.bottom(), self.widgets.geometry["blocks"].bottom());
    }
}

fn close_to(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() <= 1.0,
        "expected {expected}, got {actual}"
    );
}

fn scroll(intents: Vec<Intent>) -> Vec<Value> {
    intents
        .into_iter()
        .map(|intent| {
            assert_eq!(intent.id, "blocks");
            assert_eq!(intent.action, "scroll");
            intent.value
        })
        .collect()
}

#[test]
fn block_list_reports_edge_changes_only() {
    let mut list = List::new(30, json!({"report_scroll":true}));
    assert_eq!(
        scroll(list.frame(vec![])),
        [json!({"at_top":true,"at_bottom":false})]
    );
    for _ in 0..200 {
        assert!(list.frame(vec![]).is_empty());
    }
    assert_eq!(
        scroll(list.wheel(-600.0)),
        [json!({"at_top":false,"at_bottom":false})]
    );
    assert_eq!(
        scroll(list.wheel(-5000.0)),
        [json!({"at_top":false,"at_bottom":true})]
    );
    for _ in 0..200 {
        assert!(list.frame(vec![]).is_empty());
    }
    assert_eq!(
        scroll(list.wheel(600.0)),
        [json!({"at_top":false,"at_bottom":false})]
    );
    assert_eq!(
        scroll(list.wheel(5000.0)),
        [json!({"at_top":true,"at_bottom":false})]
    );
}

#[test]
fn block_list_jumps_once_per_number_and_document() {
    let mut list = List::new(
        24,
        json!({"jump_bottom":3,"document":"first","report_scroll":true}),
    );
    assert_eq!(
        scroll(list.frame(vec![])),
        [json!({"at_top":false,"at_bottom":true})]
    );
    list.last_is_visible();
    list.wheel(260.0);
    let first = list.first_visible();
    assert!(first < 18);
    list.frame(vec![]);
    assert_eq!(list.first_visible(), first);
    list.widget.properties["jump_bottom"] = json!(4);
    list.rows.push(row("new", 4));
    list.frame(vec![]);
    list.last_is_visible();
    list.wheel(330.0);
    list.widget.properties["jump_bottom"] = json!(2);
    list.frame(vec![]);
    list.last_is_visible();
    list.widget.properties["document"] = json!("second");
    list.frame(vec![]);
    list.last_is_visible();
}

#[test]
fn block_list_anchors_variable_height_rows() {
    let mut list = List::new(100, json!({"anchor":true}));
    for (i, block) in list.rows.iter_mut().enumerate() {
        *block = row(&i.to_string(), 1);
        block["space"] = json!(i);
    }
    list.frame(vec![]);
    list.wheel(-1900.0);
    let first = list.first_visible();
    assert!((5..90).contains(&first));
    let id = list.rows[first]["id"].clone();
    let top = list.rect(&id).top();
    list.rows
        .splice(0..0, [row("a", 11), row("b", 3), row("c", 6)]);
    list.frame(vec![]);
    close_to(list.rect(&id).top(), top);
    list.rows.drain(1..3);
    list.frame(vec![]);
    close_to(list.rect(&id).top(), top);
    list.rows[0] = row("a", 17);
    list.frame(vec![]);
    close_to(list.rect(&id).top(), top);

    let index = list.rows.iter().position(|row| row["id"] == id).unwrap();
    let next = list.rows[index + 1]["id"].clone();
    let next_top = list.rect(&next).top();
    list.rows.remove(index);
    list.frame(vec![]);
    close_to(list.rect(&next).top(), next_top);
}

#[test]
fn block_list_keeps_its_place_through_a_measuring_pass() {
    let mut list = List::new(100, json!({"anchor":true}));
    list.frame(vec![]);
    list.wheel(-900.0);
    let id = list.rows[list.first_visible()]["id"].clone();
    let top = list.rect(&id).top();
    list.measuring = true;
    list.frame(vec![]);
    list.measuring = false;
    list.rows.splice(0..0, [row("a", 11), row("b", 3)]);
    list.frame(vec![]);
    close_to(list.rect(&id).top(), top);
}

#[test]
fn block_list_keeps_its_place_at_an_end_it_does_not_follow() {
    let mut list = List::new(30, json!({"anchor":true}));
    list.frame(vec![]);
    list.wheel(-100_000.0);
    list.last_is_visible();
    let id = list.rows[list.first_visible()]["id"].clone();
    let top = list.rect(&id).top();
    list.rows.splice(0..0, [row("a", 11), row("b", 3)]);
    list.frame(vec![]);
    close_to(list.rect(&id).top(), top);
}

#[test]
fn block_list_refuses_repeated_ids_in_a_set() {
    let list = List::new(2, json!({"anchor":true}));
    let model = json!({"values":{"blocks":list.rows}});
    let repeated = json!([row("same", 1), row("same", 2)]);
    let error = list.widget.admit(&model, "set", &repeated).unwrap_err();
    assert!(error.contains("unique row ids"), "{error}");
}

#[test]
fn block_list_follows_appends_only_at_the_end() {
    let mut list = List::new(30, json!({"anchor":true,"stick_to_bottom":true}));
    list.frame(vec![]);
    list.rows.push(row("following", 7));
    list.frame(vec![]);
    list.last_is_visible();

    list.wheel(580.0);
    let id = list.rows[list.first_visible()]["id"].clone();
    let top = list.rect(&id).top();
    list.rows.push(row("reading", 9));
    list.frame(vec![]);
    close_to(list.rect(&id).top(), top);
}

#[test]
fn block_list_refuses_invalid_scroll_properties_and_payloads() {
    for (property, value) in [
        ("report_scroll", json!("true")),
        ("anchor", json!(0)),
        ("jump_bottom", json!(-1)),
        ("jump_bottom", json!(1.5)),
    ] {
        let mut properties = json!({});
        properties[property] = value;
        let list = List::new(1, properties);
        assert!(
            list.widget
                .validate(&json!(list.rows))
                .unwrap_err()
                .contains(property)
        );
    }
    let list = List::new(
        1,
        json!({"report_scroll":true, "anchor":true, "jump_bottom":3.0}),
    );
    assert!(list.widget.validate(&json!(list.rows)).is_ok());
    assert!(
        list.widget
            .validate(&json!([list.rows[0], list.rows[0]]))
            .is_err()
    );
    assert!(
        list.widget
            .validate_action("scroll", &json!({"at_top":true,"at_bottom":false}))
            .is_ok()
    );
    assert!(
        list.widget
            .validate_action(
                "scroll",
                &json!({"at_top":true,"at_bottom":false,"offset":0})
            )
            .is_err()
    );
}
