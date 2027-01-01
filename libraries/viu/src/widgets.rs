// SPDX-License-Identifier: MIT OR Apache-2.0
//! Shared native widgets. Applications supply their own definitions and model;
//! this module draws and reports intents, never executes application policy.
use egui::text::{CCursor, CCursorRange};
use egui::{Color32, Id, Rect, Sense, Vec2};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use toolkit::tooltip::TooltipResponse;

/// Names a control for assistive technology and the drive: `accessible_name`,
/// else the label. An empty label leaves the control as it is.
fn named(response: egui::Response, widget: &Widget) -> egui::Response {
    match widget.properties["accessible_name"].as_str() {
        Some(name) => response.accessible_name(name),
        None if widget.label.is_empty() => response,
        None => response.accessible_name(&widget.label),
    }
}

pub(crate) fn multiline_page_keys(
    ui: &mut egui::Ui,
    mut output: egui::text_edit::TextEditOutput,
    text: &str,
) -> egui::Response {
    let response = output.response.response;
    if response.enabled()
        && response.has_focus()
        && !egui::Popup::is_any_open(ui.ctx())
        && let Some(range) = output.state.cursor.range(&output.galley)
    {
        let mut jump = None;
        ui.input_mut(|input| {
            input.events.retain(|event| {
                if let egui::Event::Key {
                    key,
                    modifiers,
                    pressed: true,
                    ..
                } = event
                    && !modifiers.alt
                    && !modifiers.ctrl
                    && !modifiers.command
                    && !modifiers.mac_cmd
                    && let Some(next) =
                        page_key_range(jump.unwrap_or(range), text, *key, modifiers.shift)
                {
                    jump = Some(next);
                    false
                } else {
                    true
                }
            });
        });
        if let Some(range) = jump {
            output.state.cursor.set_char_range(Some(range));
            output.state.store(ui.ctx(), response.id);
            let caret = output.galley.pos_from_cursor(range.primary).translate(
                output.galley_pos.to_vec2() - egui::vec2(output.galley.rect.left(), 0.0),
            );
            ui.scroll_to_rect(caret, None);
            ui.ctx().request_repaint();
        }
    }
    response
}

fn page_key_range(
    range: CCursorRange,
    text: &str,
    key: egui::Key,
    shift: bool,
) -> Option<CCursorRange> {
    let primary = CCursor::new(match key {
        egui::Key::PageUp => 0,
        egui::Key::PageDown => text.chars().count(),
        _ => return None,
    });
    Some(if shift {
        CCursorRange::two(range.secondary, primary)
    } else {
        CCursorRange::one(primary)
    })
}

fn bounded_editor(
    ui: &mut egui::Ui,
    id: Id,
    edit: egui::TextEdit<'_>,
    plain: bool,
    rows: usize,
    max_rows: u64,
) -> egui::Response {
    let style: egui::widget_style::TextEditStyle =
        ui.widget_style(id, &egui::class::Classes::default());
    let font = if plain {
        style.atom_layout.text_style.font_id
    } else {
        egui::TextStyle::Monospace.resolve(ui.style())
    };
    let line_height = ui.fonts_mut(|f| f.row_height(&font)) + ui.spacing().extra_text_line_spacing;
    let margin = style.atom_layout.frame.total_margin().sum().y;
    let height = |rows: f32| (rows * line_height + margin).max(style.atom_layout.min_size.y);
    let limit = height(max_rows as f32);
    let follow_key = id.with("editor-follow-caret");
    let output = egui::ScrollArea::vertical()
        .id_salt((id, "editor-scroll"))
        .content_margin(egui::Margin::ZERO)
        .min_scrolled_height(height(rows as f32))
        .max_height(limit)
        .auto_shrink([false, true])
        .animated(false)
        .show_viewport(ui, |ui, viewport| {
            let (output, text) = edit.show_returning_text(ui);
            let response = &output.response.response;
            let measuring = ui.is_sizing_pass();
            let follow = !measuring
                && ui
                    .data_mut(|data| data.remove_temp::<bool>(follow_key))
                    .unwrap_or(false);
            if !measuring
                && (response.has_focus() || follow)
                && let Some(caret) = output.state.cursor.char_range().map(|range| range.primary)
            {
                // When typing replaces the hint, the text edit can return the
                // old empty layout with the new caret. Follow after relayout.
                if (response.changed() || follow) && caret.index > output.galley.end().index {
                    ui.data_mut(|data| data.insert_temp(follow_key, true));
                    ui.ctx().request_repaint();
                } else if follow {
                    let rect = output.galley.pos_from_cursor(caret).translate(
                        output.galley_pos.to_vec2() - egui::vec2(output.galley.rect.left(), 0.0),
                    );
                    ui.scroll_to_rect(rect, None);
                }
            }
            (
                multiline_page_keys(ui, output, text.as_str()),
                viewport.min.y,
            )
        });
    let (mut response, painted_offset) = output.inner;
    if !ui.is_sizing_pass() {
        let natural_height = output.content_size.y.min(limit);
        let previous = ui.data_mut(|data| {
            let key = id.with("editor-height");
            let previous = data.get_temp::<f32>(key);
            data.insert_temp(key, natural_height);
            previous
        });
        // The measured footer and caret use the editor's latest layout.
        if previous.is_some_and(|height| (natural_height - height).abs() > 0.5)
            || (output.state.unclamped_offset().y - painted_offset).abs() > 1.0
        {
            ui.ctx().request_discard("bounded editor layout");
            if !ui.ctx().will_discard() {
                ui.ctx().request_repaint();
            }
        }
    }
    response.rect = response.rect.intersect(output.inner_rect);
    response
}

pub(crate) fn focus_key() -> Id {
    // In the pinned toolkit Id::new is a deterministic hash (and delegates
    // to Id::unique). Keep one explicit key for the writer and readback.
    #[allow(deprecated)]
    Id::new("viu-focused-widget")
}

pub const KINDS: &[&str] = &[
    "mark",
    "macro-menu",
    "notice-bar",
    "diagnostic-list",
    "command-search",
    "document-tabs",
    "search-bar",
    "form-fields",
    "header-form",
    "file-tiles",
    "file-previews",
    "status-line",
    "block-list",
    "label-run",
    "form-grid",
    "cell-grid",
    "history-lines",
    "network-map",
    "navigation-list",
    "command-palette",
    "widget-row",
    "divider",
    "time-series",
    "dashboard",
    "label",
    "button",
    "field",
    "multiline",
    "editor",
    "terminal",
    "markdown",
    "checkbox",
    "toggle",
    "radio",
    "slider",
    "number",
    "progress",
    "combo",
    "list",
    "table",
    "tree",
    "collapse",
    "tabs",
    "menu",
    "dialog",
    "split",
    "colour",
    "canvas",
    "link",
    "tooltip",
    "separator",
    "icon",
    "toolbar",
    "tree-table",
    "menubar",
    "command-bar",
    "property-grid",
    "dialog-form",
    "image-view",
    "image-fill",
    "image-canvas",
    "video",
    "macro-window",
    "swatches",
    "composition",
    "window-controls",
    "settings-browser",
];

/// The geometry paths a control accepts. An array or object is traversed
/// only where its shape is declared, keeping other model data opaque.
pub(crate) enum LengthPath {
    Keys(&'static [&'static str]),
    Whole(&'static str),
    Field(&'static str, &'static [Self]),
    Items(&'static [Self]),
    When(&'static str, &'static [&'static str], &'static [Self]),
    WhenString(&'static str, &'static [Self]),
    Definition,
    Nested(fn() -> &'static [Self]),
}

const TABLE_COLUMNS: &[LengthPath] = &[LengthPath::Field(
    "columns",
    &[LengthPath::Items(&[LengthPath::Keys(&[
        "width",
        "min_width",
    ])])],
)];

fn dashboard_blocks() -> &'static [LengthPath] {
    use LengthPath::*;
    &[Items(&[
        Keys(&["height", "size"]),
        When("kind", &["chart"], &[Field("chart", &[Keys(&["height"])])]),
        When(
            "kind",
            &["table"],
            &[Keys(&["row_padding"]), Field("table", TABLE_COLUMNS)],
        ),
        When(
            "kind",
            &["columns"],
            &[Field("blocks", &[Nested(dashboard_blocks)])],
        ),
        When(
            "kind",
            &["figures", "sparklines", "meters", "chips"],
            &[Field("items", &[Items(&[Keys(&["width"])])])],
        ),
    ])]
}

fn composition_nodes() -> &'static [LengthPath] {
    use LengthPath::*;
    &[Items(&[
        When("kind", &["scroll"], &[Keys(&["max_height"])]),
        When("kind", &["space"], &[Keys(&["height", "bottom"])]),
        When(
            "kind",
            &["plot"],
            &[
                Keys(&["height", "height_available_minus"]),
                Field(
                    "series",
                    &[Items(&[When("kind", &["points"], &[Keys(&["radius"])])])],
                ),
            ],
        ),
        When(
            "kind",
            &["columns"],
            &[Field("columns", &[Items(&[Nested(composition_nodes)])])],
        ),
        Field("children", &[Nested(composition_nodes)]),
    ])]
}

const SETTINGS_ROW: &[LengthPath] = {
    use LengthPath::*;
    &[
        Keys(&["space_after"]),
        When("kind", &["scene-fragment"], &[Keys(&["height"])]),
        When(
            "kind",
            &["choice"],
            &[When(
                "presentation",
                &["colour-grid"],
                &[Field(
                    "grid",
                    &[
                        Field("chip", &[Keys(&["height", "width"])]),
                        Field("name", &[Keys(&["size"])]),
                        Field(
                            "item",
                            &[Keys(&["height", "padding", "radius", "outline_width"])],
                        ),
                        Field("layout", &[Keys(&["gap"])]),
                        Field("column", &[Keys(&["gap"])]),
                    ],
                )],
            )],
        ),
    ]
};

fn settings_row() -> &'static [LengthPath] {
    SETTINGS_ROW
}

const SETTINGS_SECTIONS: &[LengthPath] = {
    use LengthPath::*;
    &[Field(
        "sections",
        &[Items(&[Field(
            "rows",
            &[Items(&[
                Nested(settings_row),
                Field("detail_rows", &[Items(SETTINGS_ROW)]),
            ])],
        )])],
    )]
};

fn settings_sections() -> &'static [LengthPath] {
    SETTINGS_SECTIONS
}

pub(crate) fn length_paths(kind: &str) -> &'static [LengthPath] {
    use LengthPath::*;
    match kind {
        "label" | "mark" => &[Field("properties", &[Keys(&["size"])])],
        "button" => &[Field("properties", &[Keys(&["width", "icon_size"])])],
        "field" | "multiline" | "combo" => &[Field("properties", &[Keys(&["width"])])],
        "editor" => &[Field(
            "properties",
            &[Keys(&["width", "font_size", "padding", "padding_bottom"])],
        )],
        "markdown" => &[Field(
            "properties",
            &[Keys(&["font_size", "padding", "padding_bottom"])],
        )],
        "icon" => &[Field("initial", &[Whole("size")])],
        "widget-row" => &[
            Field("properties", &[Keys(&["scroll_below", "scroll_width"])]),
            Field(
                "initial",
                &[
                    Field("left", &[Items(&[Definition])]),
                    Field("right", &[Items(&[Definition])]),
                ],
            ),
        ],
        "tree-table" => &[
            Field("initial", TABLE_COLUMNS),
            Field(
                "properties",
                &[Keys(&[
                    "height",
                    "row_height",
                    "name_min",
                    "row_padding",
                    "compact_below_height",
                    "reserve_bottom_padding",
                ])],
            ),
        ],
        "block-list" => &[
            Field(
                "properties",
                &[Keys(&["space_before", "max_height", "reserve_height"])],
            ),
            Field(
                "initial",
                &[Items(&[
                    Keys(&["space"]),
                    When("kind", &["collapse"], &[Keys(&["body_max_width"])]),
                ])],
            ),
        ],
        "cell-grid" => &[Field(
            "initial",
            &[Items(&[Items(&[WhenString(
                "collapse",
                &[Keys(&["max_width"])],
            )])])],
        )],
        "canvas" => &[Field(
            "properties",
            &[Field(
                "shapes",
                &[Items(&[When("kind", &["circle"], &[Keys(&["radius"])])])],
            )],
        )],
        "dashboard" => &[Field(
            "initial",
            &[
                Keys(&["sidebar_width", "compact_width"]),
                Field("blocks", &[Nested(dashboard_blocks)]),
            ],
        )],
        "composition" => &[Field(
            "initial",
            &[Field("nodes", &[Nested(composition_nodes)])],
        )],
        "settings-browser" => &[Field(
            "initial",
            &[
                Nested(settings_sections),
                Field("drawer", SETTINGS_SECTIONS),
                Field("search_groups", &[Items(SETTINGS_SECTIONS)]),
            ],
        )],
        "time-series" => &[Field("initial", &[Keys(&["height"])])],
        "dialog-form" => &[Field("initial", &[Keys(&["width"])])],
        "terminal" => &[Field(
            "properties",
            &[Keys(&["font_size", "padding", "border_width"])],
        )],
        _ => &[],
    }
}

#[derive(Clone, Debug)]
pub struct Widget {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub initial: Value,
    pub properties: Value,
}
fn native_numbers(value: &Value) -> Value {
    match value {
        Value::Number(n) if n.is_f64() => {
            let n = n.as_f64().unwrap();
            if n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0 {
                if n >= 0.0 {
                    json!(n as u64)
                } else {
                    json!(n as i64)
                }
            } else {
                value.clone()
            }
        }
        Value::Array(a) => Value::Array(a.iter().map(native_numbers).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| (k.clone(), native_numbers(v)))
                .collect(),
        ),
        _ => value.clone(),
    }
}
impl Widget {
    pub fn new(id: &str, kind: &str, label: &str, initial: Value) -> Self {
        Self {
            id: id.into(),
            kind: kind.into(),
            label: label.into(),
            initial,
            properties: json!({}),
        }
    }
    pub fn decode(value: &Value) -> Result<Self, String> {
        // Scene numbers deliberately resolve as f64. Typed native payloads
        // (RGBA bytes, IDs and pixel extents) still require integral JSON.
        let mut value = native_numbers(value);
        let field = |name| {
            value[name]
                .as_str()
                .ok_or_else(|| format!("widget missing {name}"))
        };
        let id = field("id")?.to_owned();
        let kind = field("kind")?.to_owned();
        let label = field("label")?.to_owned();
        let object = value.as_object_mut().expect("widget fields are named");
        let widget = Self {
            id,
            kind,
            label,
            initial: object.remove("initial").unwrap_or(Value::Null),
            properties: object.remove("properties").unwrap_or_else(|| json!({})),
        };
        if widget.id.is_empty() || !widget.properties.is_object() {
            return Err("widget requires a non-empty ID and object properties".into());
        }
        if !KINDS.contains(&widget.kind.as_str()) {
            return Err(format!("unsupported kind {}", widget.kind));
        }
        widget.validate(&widget.initial)?;
        Ok(widget)
    }
    pub fn encode(&self) -> Value {
        json!({"id":self.id,"kind":self.kind,"label":self.label,"initial":self.initial,"properties":self.properties})
    }
    /// A child of a validated `widget-row`, with the row's context unless it
    /// has its own, so a text control starts fresh when the row's changes.
    fn row_child(&self, item: &Value) -> Widget {
        let mut child = Widget::decode(item).expect("validated row child");
        let context = &self.properties["context"];
        if context.is_string() && child.properties["context"].is_null() {
            child.properties["context"] = context.clone();
        }
        child
    }
    pub(crate) fn encode_intent(&self, intent: &Intent, model: &Value) -> Value {
        let mut body = intent.encode();
        let child_context = if self.kind == "widget-row" && intent.id != self.id {
            let row = self.value(model);
            ["left", "right"]
                .into_iter()
                .flat_map(|side| row[side].as_array().into_iter().flatten())
                .find(|child| child["id"] == intent.id)
                .and_then(|child| child["properties"]["context"].as_str())
        } else {
            None
        };
        if let Some(context) = child_context.or_else(|| self.properties["context"].as_str()) {
            body["context"] = json!(context);
        }
        body
    }
    pub fn with_properties(mut self, properties: Value) -> Self {
        self.properties = properties;
        self
    }
    /// The `min`..=`max` of a slider or number control, 0..=100 by default.
    fn number_range(&self) -> Result<std::ops::RangeInclusive<f64>, String> {
        let number = |key: &str, fallback| {
            self.properties.get(key).map_or(Ok(fallback), |v| {
                v.as_f64().filter(|n| n.is_finite()).ok_or_else(|| {
                    format!("{} {}: {key} must be a finite number", self.kind, self.id)
                })
            })
        };
        let min = number("min", 0.0)?;
        let max = number("max", 100.0)?;
        let step = number("step", 0.0)?;
        if min >= max || step < 0.0 || step > max - min {
            return Err(format!(
                "{} {}: min must be below max, and step from 0 to max - min",
                self.kind, self.id
            ));
        }
        Ok(min..=max)
    }
    fn combo_width(&self, ui: &egui::Ui) -> f32 {
        let minimum = self.properties["width"].as_f64().unwrap_or(96.0) as f32;
        if self.properties["measure_choices"] != true {
            return minimum;
        }
        let font = egui::TextStyle::Button.resolve(ui.style());
        let longest = self
            .choices()
            .iter()
            .map(|id| {
                let label = self.properties["choice_labels"][*id].as_str().unwrap_or(id);
                ui.painter()
                    .layout_no_wrap(label.into(), font.clone(), egui::Color32::PLACEHOLDER)
                    .size()
                    .x
            })
            .fold(0.0, f32::max);
        minimum.max(longest + ui.spacing().icon_spacing + ui.spacing().icon_width)
    }

    fn push_button(&self) -> toolkit::button::PushButton {
        use toolkit::button::PushButton;

        let button = if self.properties["style"] == "primary" {
            PushButton::primary(self.text("text"))
        } else {
            PushButton::secondary(self.text("text"))
        }
        .control_size(self.button_size());
        match crate::icons::Icon::from_name(self.text("icon")) {
            Some(icon) => button.icon(icon),
            None => button,
        }
    }

    fn button_size(&self) -> design::ButtonSize {
        design::ButtonSize::ALL
            .into_iter()
            .find(|size| size.name() == self.text("button_size"))
            .unwrap_or_default()
    }

    fn scene_button(&self) -> Option<toolkit::button::SceneButton<'_>> {
        let style = self.properties["button_style"].as_str()?;
        Some(toolkit::button::SceneButton {
            name: &self.label,
            label: if self.text("style") == "icon" {
                ""
            } else {
                self.text("text")
            },
            icon: crate::icons::Icon::from_name(self.text("icon")),
            icon_size: self.properties["icon_size"]
                .as_f64()
                .map(|size| size as f32),
            width: self.properties["width"].as_f64().map(|width| width as f32),
            size: self.button_size(),
            variant: match self.text("tone") {
                "primary" => design::ButtonVariant::Primary,
                "danger" => design::ButtonVariant::Destructive,
                _ => design::ButtonVariant::Default,
            },
            panel: style == "panel",
            motion: self.properties["motion"] != false,
        })
    }

    pub(crate) fn button_width(&self, ui: &egui::Ui) -> f32 {
        if let Some(button) = self.scene_button() {
            button.width(ui)
        } else if self.text("style") == "icon" {
            if self.properties["button_size"] == "toolbar" {
                toolkit::button::IconButton::toolbar_side(ui)
            } else {
                toolkit::button::IconButton::side_of(ui.ctx(), self.button_size())
            }
        } else {
            self.push_button().width(ui)
        }
    }

    /// Untruncated native label width, using exactly the same typography as
    /// drawing. Containers choose whether and how this preferred size shrinks.
    pub fn intrinsic_width(&self, ui: &egui::Ui, model: &Value) -> Result<f32, String> {
        if self.kind == "swatches" {
            return Ok(self.properties["items"]
                .as_array()
                .ok_or("swatches required")?
                .len() as f32
                * (18.0 + ui.spacing().item_spacing.x)
                + 6.0
                - ui.spacing().item_spacing.x);
        }
        if self.kind == "combo" && self.properties["native"] == true {
            return Ok(self.combo_width(ui) + 2.0 * ui.spacing().button_padding.x);
        }
        if self.kind == "menubar" && self.properties["style"] == "gold" {
            let form = toolkit::menu::effective(ui.ctx());
            return Ok(self.gold_menu_width(ui, model, form));
        }
        if self.kind == "command-bar" && self.properties["style"] == "gold" {
            if self.properties["hostable"] == false {
                let items = self.value(model);
                let items = items.as_array().ok_or("command bar list required")?;
                let chrome = toolkit::chrome::Chrome::of(ui.ctx());
                let count = items
                    .iter()
                    .filter(|item| item["separator"] != true)
                    .count();
                return Ok(items
                    .iter()
                    .map(|item| {
                        if item["separator"] == true {
                            toolkit::panel::group_gap(ui)
                        } else if self.properties["button_size"] == "toolbar"
                            && item["icon"].is_string()
                            && item["primary"] != true
                        {
                            toolkit::button::IconButton::toolbar_side(ui)
                        } else {
                            command_width(ui, &chrome, item)
                        }
                    })
                    .sum::<f32>()
                    + toolkit::panel::item_gap(ui) * count.saturating_sub(1) as f32);
            }
            if toolkit::titlebar::hosting::hosted(ui.ctx()) {
                return Ok(0.0);
            }
            let items = model["values"]
                .get(&self.id)
                .unwrap_or(&self.initial)
                .as_array()
                .ok_or("command bar list required")?;
            let c = toolkit::chrome::Chrome::of(ui.ctx());
            return Ok(items
                .iter()
                .map(|item| command_width(ui, &c, item) + c.style.space_snug as f32)
                .sum::<f32>()
                + if c.band.actions.alignment() == design::title_band::Alignment::Center {
                    0.0
                } else if crate::window_frame::client_of(ui.ctx())
                    && c.band.actions.alignment()
                        == c.captions.alignment(design::title_band::Alignment::Right)
                {
                    c.metrics.caption_gap
                } else {
                    c.metrics.title_bar_margin
                });
        }
        self.validate_model(model)?;
        if self.kind == "navigation-list" {
            let font = egui::TextStyle::Body.resolve(ui.style());
            return Ok(self.value(model)["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| {
                    ui.painter()
                        .layout_no_wrap(
                            row["cells"][0].as_str().unwrap().into(),
                            font.clone(),
                            ui.visuals().text_color(),
                        )
                        .size()
                        .x
                })
                .fold(0.0_f32, f32::max)
                + 2.0 * ui.ctx().global_style().spacing.interact_size.x
                + 2.0 * ui.ctx().global_style().spacing.item_spacing.x);
        }
        if self.kind == "menubar" && self.properties["style"] == "gold" {
            let chrome = toolkit::chrome::Chrome::of(ui.ctx());
            if toolkit::menu::effective(ui.ctx()) != design::MenuStyle::Bar {
                return Ok(chrome.style.control as f32);
            }
            return Ok(self
                .value(model)
                .as_array()
                .unwrap()
                .iter()
                .map(|menu| {
                    ui.painter()
                        .layout_no_wrap(
                            menu["label"].as_str().unwrap().into(),
                            toolkit::chrome::Chrome::menu_font(ui.style()),
                            chrome.palette.text,
                        )
                        .size()
                        .x
                        + 2.0 * chrome.metrics.menu_title_padding.x
                })
                .sum());
        }
        if self.kind == "command-bar" && self.properties["style"] == "gold" {
            let n = self.value(model).as_array().unwrap().len();
            let chrome = toolkit::chrome::Chrome::of(ui.ctx());
            return Ok(n as f32 * chrome.style.control as f32
                + n.saturating_sub(1) as f32 * chrome.style.space_snug as f32);
        }
        if self.kind == "button" {
            return Ok(self.button_width(ui));
        }
        if self.kind != "label" {
            return Err("intrinsic text width requires a label".into());
        }
        let extra = if self.properties["role"] == "title" {
            let c = toolkit::chrome::Chrome::of(ui.ctx());
            2.0 * c.metrics.title_gap
                + if c.band.title == design::TitleAlign::Auto {
                    c.metrics.title_bar_margin
                } else {
                    0.0
                }
        } else {
            0.0
        };
        Ok(extra
            + egui::WidgetText::from(label_text(ui, self, self.value(model)))
                .into_galley(
                    ui,
                    Some(egui::TextWrapMode::Extend),
                    f32::INFINITY,
                    egui::TextStyle::Body,
                )
                .size()
                .x
            + if self.properties["role"] == "status"
                && self.value(model).as_str().is_some_and(|s| !s.is_empty())
            {
                2.0 * toolkit::chrome::Chrome::of(ui.ctx()).style.space_md as f32
            } else {
                0.0
            })
    }

    fn gold_menu_width(&self, ui: &egui::Ui, model: &Value, form: design::MenuStyle) -> f32 {
        let c = toolkit::chrome::Chrome::of(ui.ctx());
        let width = match form {
            design::MenuStyle::Titlebar => return 0.0,
            // The menu button is a plain icon button, not a title bar control.
            design::MenuStyle::Button => {
                toolkit::button::IconButton::side_of(ui.ctx(), Default::default())
            }
            design::MenuStyle::Bar => crate::native_menu::row_width(
                ui,
                self.value(model)
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|menu| menu["label"].as_str().unwrap_or("")),
            ),
        };
        let mark = if crate::window_frame::client_of(ui.ctx())
            && self.properties["header_icon"].is_string()
        {
            c.metrics.mark + c.metrics.mark_gap
        } else {
            0.0
        };
        let pad = if c.menu_side != design::MenuSide::Center {
            c.metrics.title_bar_margin
        } else {
            0.0
        };
        width + mark + pad
    }

    /// The native header keeps its standard tail while optional actions give
    /// up room. Measure that tail with the current theme, just like its icons.
    pub fn minimum_width(&self, ui: &egui::Ui, model: &Value) -> Result<f32, String> {
        if self.kind == "menubar" && self.properties["style"] == "gold" {
            let compact = self.gold_menu_width(ui, model, design::MenuStyle::Button);
            return Ok(self.intrinsic_width(ui, model)?.min(compact));
        }
        if self.kind == "command-bar"
            && self.properties["style"] == "gold"
            && self.properties["hostable"] != false
        {
            // Intrinsic width reads just this command bar's value. The
            // application model can be much larger than the title bar.
            let mut tail = json!({"values":{}});
            let items = self
                .value(model)
                .as_array()
                .ok_or("command bar list required")?
                .iter()
                .filter(|item| {
                    let id = item["id"].as_str().unwrap_or("");
                    icons::standard(if matches!(id, "view.mode.light" | "view.mode.dark") {
                        "view.mode"
                    } else {
                        id
                    })
                })
                .cloned()
                .collect::<Vec<_>>();
            tail["values"][&self.id] = serde_json::json!(items);
            return self.intrinsic_width(ui, &tail);
        }
        self.intrinsic_width(ui, model)
    }
    fn choices(&self) -> Vec<&str> {
        self.properties["choices"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect()
    }
    fn text(&self, key: &str) -> &str {
        self.properties[key].as_str().unwrap_or("")
    }
    pub fn validate(&self, value: &Value) -> Result<(), String> {
        if self.properties.get("context").is_some_and(|context| {
            context
                .as_str()
                .is_none_or(|text| text.is_empty() || text.len() > 128)
        }) {
            return Err("control context must be a string of 1 to 128 bytes".into());
        }
        if self.kind == "button" {
            crate::drag_paths::validate(self.properties.get("drag_paths"))?;
        }
        if self.kind == "network-map" {
            return crate::network_map::validate(value);
        }
        if self.kind == "block-list" {
            return crate::data_panels::validate_block_list(&self.properties, value);
        }
        if crate::data_panels::KINDS.contains(&self.kind.as_str()) {
            return crate::data_panels::validate(&self.kind, value);
        }
        if crate::rich::KINDS.contains(&self.kind.as_str()) {
            if self.kind == "property-grid" && !self.properties["preview"].is_null() {
                crate::image_view::validate(&self.properties["preview"])?;
            }
            if self.kind == "menubar" && self.properties["style"] == "gold" {
                crate::native_menu::validate(value)?;
            }
            return crate::rich::validate(&self.kind, value);
        }
        if [
            "command-search",
            "document-tabs",
            "search-bar",
            "form-fields",
            "header-form",
            "macro-menu",
            "notice-bar",
            "diagnostic-list",
        ]
        .contains(&self.kind.as_str())
        {
            return crate::editor_controls::validate(&self.kind, value);
        }
        let valid = match self.kind.as_str() {
            "swatches" => {
                value.as_array().is_some_and(|v| {
                    v.len() == 4 && v.iter().all(|v| v.as_u64().is_some_and(|n| n <= 255))
                }) && self.properties["items"].as_array().is_some_and(|items| {
                    items.len() <= 32
                        && items.iter().all(|item| {
                            item["id"].is_string()
                                && item["label"].is_string()
                                && item["colour"].as_array().is_some_and(|v| {
                                    v.len() == 4
                                        && v.iter().all(|v| v.as_u64().is_some_and(|n| n <= 255))
                                })
                        })
                })
            }
            "macro-window" => {
                value.is_boolean()
                    && self.properties["app"].as_str().is_some_and(|app| {
                        !app.is_empty()
                            && app.len() <= 64
                            && app
                                .bytes()
                                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                    })
            }
            "widget-row" => {
                for side in ["left", "right"] {
                    for item in value[side]
                        .as_array()
                        .filter(|a| a.len() <= 64)
                        .ok_or("row requires bounded left/right widgets")?
                    {
                        let child = Widget::decode(item)?;
                        if child.kind == "widget-row" {
                            return Err("nested widget rows are not supported".into());
                        }
                        child.validate(&child.initial)?;
                    }
                }
                true
            }
            "divider" => value.is_null(),
            "dashboard" => return crate::dashboard::validate(value),
            "time-series" => return crate::time_series::validate(value),
            "navigation-list" => return crate::navigation_list::validate(value),
            "command-palette" => return crate::command_palette::validate(value),
            "status-line" => {
                value["left"].is_string()
                    && value["right"]
                        .as_array()
                        .is_some_and(|a| a.len() <= 16 && a.iter().all(Value::is_string))
                    && (value["icon"].is_null()
                        || value["icon"]
                            .as_str()
                            .and_then(crate::icons::Icon::from_name)
                            .is_some())
            }
            "mark" => value
                .as_str()
                .and_then(crate::icons::Icon::from_name)
                .is_some(),

            "window-controls" => {
                value["side"]
                    .as_str()
                    .is_some_and(|v| ["left", "center", "right"].contains(&v))
                    && value["enabled"].is_boolean()
            }
            "image-view" => return crate::image_view::validate(value),
            "file-tiles" => return crate::file_tiles::validate(value),
            "file-previews" => return crate::file_previews::validate(value),
            "image-fill" => return crate::image_view::validate_fill(value),
            "image-canvas" => return crate::image_view::validate_canvas(value),
            "video" => return crate::video::play::validate(value),
            "composition" => return crate::composition::validate(value),
            "tree-table" => return crate::tree_table::validate_style(value, &self.properties),
            "terminal" => return crate::terminal::view::validate(value),
            "icon" => {
                value["name"]
                    .as_str()
                    .and_then(crate::icons::Icon::from_name)
                    .is_some()
                    && whole(&value["size"]).is_some_and(|s| (8..=64).contains(&s))
                    && value["colour"].as_array().is_some_and(|c| {
                        c.len() == 3 && c.iter().all(|v| whole(v).is_some_and(|n| n <= 255))
                    })
                    && value["enabled"].is_boolean()
                    && value["selected"].is_boolean()
            }
            "toolbar" => value.as_str().is_some_and(|v| {
                self.properties["items"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|i| i["id"] == v && i["enabled"] == true))
            }),
            "checkbox" | "toggle" | "collapse" | "dialog" => value.is_boolean(),
            "slider" | "number" => {
                let range = self.number_range()?;
                value.as_f64().is_some_and(|v| range.contains(&v))
            }
            "progress" | "split" => value
                .as_f64()
                .is_some_and(|v| v.is_finite() && (0.0..=100.0).contains(&v)),
            "radio" | "combo" | "tabs" | "menu" => {
                value.as_str().is_some_and(|v| self.choices().contains(&v))
            }
            "list" | "table" | "tree" => {
                whole(value).is_some_and(|v| v < whole(&self.properties["row_count"]).unwrap_or(0))
            }
            "colour" => value.as_array().is_some_and(|v| {
                v.len() == 3 && v.iter().all(|c| whole(c).is_some_and(|c| c <= 255))
            }),
            "editor" | "markdown" => {
                if self.kind == "editor" {
                    let chord = &self.properties["submit_chord"];
                    if !chord.is_null()
                        && !matches!(chord.as_str(), Some("Shift+Enter" | "Ctrl+Enter"))
                    {
                        return Err("editor submit_chord must be Shift+Enter or Ctrl+Enter".into());
                    }
                    if (chord == "Shift+Enter" || self.properties.get("max_rows").is_some())
                        && (self.properties["native_document"] == true
                            || self.properties["read_only"] == true)
                    {
                        return Err(
                            "editor Shift+Enter and max_rows require an editable text buffer"
                                .into(),
                        );
                    }
                    if let Some(max) = self.properties.get("max_rows")
                        && whole(max).is_none_or(|n| {
                            !(whole(&self.properties["rows"]).unwrap_or(24)..=100).contains(&n)
                        })
                    {
                        return Err(
                            "editor max_rows requires a whole number from rows (default 24) to 100"
                                .into(),
                        );
                    }
                }
                let handle = self.properties["native_document"] == true
                    && value["document"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty() && s.len() <= 128);
                if self.properties.get("font_size").is_some_and(|v| {
                    v.as_f64()
                        .is_none_or(|n| !n.is_finite() || !(3.0..=144.0).contains(&n))
                }) {
                    return Err("editor font size must be 3..144".into());
                }
                for key in ["padding", "padding_bottom"] {
                    if self.properties.get(key).is_some_and(|v| {
                        v.as_f64()
                            .is_none_or(|n| !n.is_finite() || !(0.0..=127.0).contains(&n))
                    }) {
                        return Err(format!("editor {key} must be 0..127"));
                    }
                }
                if !self.properties["content_mode"].is_null()
                    && !matches!(
                        self.properties["content_mode"].as_str(),
                        Some("light" | "dark")
                    )
                {
                    return Err("editor content_mode must be light or dark".into());
                }
                if self
                    .properties
                    .get("light")
                    .is_some_and(|v| !v.is_boolean())
                {
                    return Err("editor light must be bool".into());
                }
                for key in [
                    "native_document",
                    "soft_wrap",
                    "line_numbers",
                    "find_bar",
                    "prose",
                ] {
                    if self.properties.get(key).is_some_and(|v| !v.is_boolean()) {
                        return Err(format!("editor {key} requires bool"));
                    }
                }
                if let Some(command) = self.properties.get("command")
                    && (!command.is_object()
                        || whole(&command["serial"]).is_none()
                        || !command["name"].as_str().is_some_and(|v| {
                            [
                                "",
                                "undo",
                                "redo",
                                "cut",
                                "copy",
                                "paste",
                                "select-all",
                                "duplicate-line",
                                "delete-line",
                                "move-line-up",
                                "move-line-down",
                                "toggle-comment",
                                "indent",
                                "outdent",
                            ]
                            .contains(&v)
                        }))
                {
                    return Err("invalid editor command".into());
                }
                (handle
                    || value.as_str().is_some_and(|v| {
                        v.len()
                            <= if self.properties["native_document"] == true {
                                64 * 1024 * 1024
                            } else if self.properties["read_only"] == true {
                                whole(&self.properties["max_bytes"])
                                    .unwrap_or(65536)
                                    .min(8_388_608) as usize
                            } else {
                                65536
                            }
                    }))
                    && (self.properties["rows"].is_null()
                        || whole(&self.properties["rows"]).is_some_and(|v| (1..=100).contains(&v)))
                    && (self.properties["read_only"].is_null()
                        || self.properties["read_only"].is_boolean())
                    && (self.properties["max_bytes"].is_null()
                        || whole(&self.properties["max_bytes"])
                            .is_some_and(|n| (1..=8_388_608).contains(&n)))
            }
            "label" => {
                value.as_str().is_some_and(|v| {
                    v.len()
                        <= whole(&self.properties["max_bytes"])
                            .unwrap_or(4096)
                            .min(8_388_608) as usize
                }) && (self.properties["max_bytes"].is_null()
                    || whole(&self.properties["max_bytes"])
                        .is_some_and(|n| (1..=8_388_608).contains(&n)))
            }
            _ => value.as_str().is_some_and(|v| v.len() <= 4096),
        };
        if valid {
            Ok(())
        } else {
            Err(format!("invalid value for {} ({})", self.id, self.kind))
        }
    }
    pub fn actions(&self) -> Vec<&'static str> {
        if self.kind == "file-tiles" || self.kind == "file-previews" {
            return vec!["toggle", "open", "save", "open-all", "save-all"];
        }
        if self.kind == "macro-menu" {
            return vec!["close"];
        }
        if self.kind == "notice-bar" {
            return vec!["command"];
        }
        if self.kind == "diagnostic-list" {
            return vec!["goto"];
        }
        if self.kind == "command-search" {
            return vec!["command", "close"];
        }
        if self.kind == "document-tabs" {
            let mut actions = vec!["select", "close", "command"];
            if self.initial["add"] == true {
                actions.push("add");
            }
            return actions;
        }
        if self.kind == "header-form" {
            return vec![
                "edit", "commit", "command", "remove", "picked", "save", "cancel",
            ];
        }
        if self.kind == "form-fields" {
            return vec!["edit"];
        }
        if self.kind == "search-bar" {
            let mut actions = vec!["edit", "next", "prev", "replace", "replace-all", "close"];
            if self.initial["submit_modifiers"] == true {
                actions.push("submit");
            }
            return actions;
        }
        if self.kind == "mark" || self.kind == "status-line" {
            return vec![];
        }
        if self.kind == "swatches" {
            return vec!["select"];
        }
        if self.kind == "macro-window" {
            return vec!["close"];
        }
        if self.kind == "image-canvas" {
            return vec!["pan", "zoom", "pick", "gesture", "viewport"];
        }
        if self.kind == "video" {
            return crate::video::play::ACTIONS.to_vec();
        }
        if self.kind == "network-map" {
            return vec!["set", "node", "edge", "inspect"];
        }
        if self.kind == "block-list" {
            let mut actions = vec!["set", "choose"];
            if self.properties["report_scroll"] == true && self.properties["scroll"] != false {
                actions.push("scroll");
            }
            return actions;
        }
        if self.kind == "form-grid" {
            return vec!["set", "edit"];
        }
        if self.properties["read_only"] == true && self.kind == "tree-table" {
            return vec![];
        }
        if self.kind == "dashboard" {
            return vec!["choose"];
        }
        if self.kind == "navigation-list" {
            return vec!["select"];
        }
        if self.kind == "mark" || self.kind == "status-line" || self.kind == "time-series" {
            return vec![];
        }
        if self.kind == "editor" && self.properties["read_only"] == true {
            return vec![];
        }
        if self.kind == "window-controls" {
            return vec!["close", "minimize", "toggle-maximize"];
        }
        if crate::rich::KINDS.contains(&self.kind.as_str()) {
            return crate::rich::actions(&self.kind);
        }
        if self.kind == "tree-table" {
            return vec![
                "set",
                "select",
                "activate",
                "expand",
                "sort",
                "context",
                "drop",
                "command",
                "navigate",
                "activate-pane",
            ];
        }
        let mut actions = vec!["set"];
        if [
            "button", "list", "table", "tree", "canvas", "link", "icon", "toolbar",
        ]
        .contains(&self.kind.as_str())
        {
            actions.push("activate");
        }
        if ["field", "multiline", "editor"].contains(&self.kind.as_str()) {
            actions.push("submit");
            if self.properties["cancel_on_escape"] == true {
                actions.push("cancel");
            }
            if self.properties["notify_blur"] == true {
                actions.push("blur");
            }
        }
        if self.kind == "dialog" {
            actions.extend(["accept", "cancel"]);
        }
        if self.kind == "tree" {
            actions.push("expand");
        }
        if self.kind == "table" {
            actions.push("sort");
        }
        actions
    }
    pub fn validate_action(&self, action: &str, value: &Value) -> Result<(), String> {
        if self.kind == "swatches" {
            if action != "select"
                || !self.properties["items"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|item| item["id"] == *value))
            {
                return Err("invalid swatch choice".into());
            }
            return Ok(());
        }
        if !self.actions().contains(&action) {
            return Err("unsupported widget action".into());
        }
        if self.kind == "search-bar" && action == "submit" {
            return crate::editor_controls::admit(&self.kind, &self.initial, action, value);
        }
        if self.kind == "document-tabs" && action == "add" {
            return crate::editor_controls::admit(&self.kind, &self.initial, action, value);
        }
        if matches!(self.kind.as_str(), "field" | "multiline" | "editor")
            && action == "cancel"
            && !value.is_null()
        {
            return Err("text-field cancel takes no value".into());
        }
        if ["set", "submit", "blur"].contains(&action)
            || (action == "activate"
                && ["list", "table", "tree", "toolbar"].contains(&self.kind.as_str()))
        {
            self.validate(value)?;
        }
        if self.kind != "tree-table" && ["expand", "sort"].contains(&action) && !value.is_boolean()
        {
            return Err("expand/sort requires bool".into());
        }
        if action == "activate"
            && self.kind == "icon"
            && value
                .as_str()
                .and_then(crate::icons::Icon::from_name)
                .is_none()
        {
            return Err("activation requires an icon name".into());
        }
        if self.kind == "block-list"
            && action == "scroll"
            && !value.as_object().is_some_and(|edges| {
                edges.len() == 2 && value["at_bottom"].is_boolean() && value["at_top"].is_boolean()
            })
        {
            return Err("block-list scroll requires at_bottom and at_top booleans".into());
        }
        Ok(())
    }
    pub fn admit(&self, model: &Value, action: &str, value: &Value) -> Result<(), String> {
        if self.kind == "file-tiles" || self.kind == "file-previews" {
            return if crate::file_tiles::intent(self.value(model), action, value) {
                Ok(())
            } else {
                Err("invalid file tile action".into())
            };
        }
        if self.properties["enabled"] == false
            || (self.kind == "swatches" && self.properties["read_only"] == true)
        {
            return Err("DISABLED".into());
        }
        if [
            "command-search",
            "document-tabs",
            "search-bar",
            "form-fields",
            "header-form",
            "macro-menu",
            "notice-bar",
            "diagnostic-list",
        ]
        .contains(&self.kind.as_str())
        {
            return crate::editor_controls::admit(&self.kind, self.value(model), action, value);
        }
        if self.properties["enabled"] == false {
            return Err("DISABLED".into());
        }
        if self.kind == "image-canvas" {
            return crate::image_view::admit_canvas(self.value(model), action, value);
        }
        if self.kind == "video" {
            return crate::video::play::admit(self.value(model), action, value);
        }
        if self.kind == "dashboard" {
            return crate::dashboard::admit(self.value(model), action, value);
        }
        self.validate_action(action, value)?;
        if self.kind == "block-list" && action == "set" {
            return crate::data_panels::validate_block_list(&self.properties, value);
        }
        if self.kind == "navigation-list" {
            return crate::navigation_list::admit(self.value(model), value);
        }
        if self.kind == "network-map" {
            return crate::network_map::admit(self.value(model), action, value);
        }
        if crate::data_panels::KINDS.contains(&self.kind.as_str()) {
            if self.kind == "block-list" && action == "scroll" {
                return Ok(());
            }
            return crate::data_panels::admit(&self.kind, self.value(model), action, value);
        }
        if self.kind == "window-controls" && self.value(model)["enabled"] != true {
            return Err("DISABLED".into());
        }
        if crate::rich::KINDS.contains(&self.kind.as_str()) && action != "set" {
            return crate::rich::admit(&self.kind, self.value(model), action, value);
        }
        if self.kind == "tree-table" && action != "set" {
            return crate::tree_table::admit(self.value(model), &self.properties, action, value);
        }
        if action == "activate" && self.kind == "icon" && self.value(model)["enabled"] != true {
            return Err("DISABLED".into());
        }
        Ok(())
    }
    pub fn value<'a>(&'a self, model: &'a Value) -> &'a Value {
        model["values"].get(&self.id).unwrap_or(&self.initial)
    }
    pub fn validate_model(&self, model: &Value) -> Result<(), String> {
        if self.kind == "dialog-form" {
            crate::dialog_form::validate_options(&self.properties)?;
        }
        if self.kind == "button"
            && self.text("style") == "icon"
            && crate::icons::Icon::from_name(self.text("icon")).is_none()
        {
            return Err("icon button requires a catalogue icon".into());
        }
        if self
            .properties
            .get("enabled")
            .is_some_and(|v| !v.is_boolean())
        {
            return Err("widget enabled must be bool".into());
        }
        if !KINDS.contains(&self.kind.as_str()) || !self.properties.is_object() {
            return Err("invalid widget definition".into());
        }
        self.validate(self.value(model))?;
        if ["field", "multiline", "editor"].contains(&self.kind.as_str())
            && ["cancel_on_escape", "notify_blur"]
                .iter()
                .any(|key| self.properties.get(*key).is_some_and(|v| !v.is_boolean()))
        {
            return Err("text-field event options must be bool".into());
        }
        if self.kind == "tree-table" {
            crate::tree_table::validate_properties(&self.properties)?;
        }
        if ["list", "table", "tree"].contains(&self.kind.as_str()) {
            let rows = model["datasets"][self.text("dataset")]
                .as_array()
                .ok_or("missing dataset")?;
            if Some(rows.len() as u64) != whole(&self.properties["row_count"]) {
                return Err("dataset length differs from row_count".into());
            }
            let columns = if self.kind == "table" { 2 } else { 1 };
            if rows.iter().any(|r| {
                r.as_array().is_none_or(|cells| {
                    cells.len() < columns || cells.iter().any(|c| !c.is_string())
                })
            }) {
                return Err("dataset requires string cells".into());
            }
            if let Some(column) = self.properties.get("key_column") {
                let column = whole(column)
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or("key_column must be a nonnegative integer")?;
                let mut keys = BTreeSet::new();
                for row in rows {
                    let key = row[column]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .ok_or("key_column requires a nonempty string in every row")?;
                    if !keys.insert(key) {
                        return Err("key_column values must be unique".into());
                    }
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn whole(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| {
        v.as_f64()
            .filter(|n| {
                n.is_finite() && *n >= 0.0 && *n <= 9_007_199_254_740_991.0 && n.fract() == 0.0
            })
            .map(|n| n as u64)
    })
}

/// Identity survives head edits and sorting. Equal unkeyed rows are
/// distinguished by occurrence among identical data, never absolute position.
fn row_motion_keys(rows: &[Value], key_column: Option<usize>) -> Vec<String> {
    let mut occurrences = BTreeMap::<String, usize>::new();
    rows.iter()
        .map(|row| {
            if let Some(column) = key_column {
                return format!("key:{}", row[column]);
            }
            let data = serde_json::to_string(row).unwrap_or_default();
            let occurrence = occurrences.entry(data.clone()).or_default();
            let key = format!("data:{data}#{occurrence}");
            *occurrence += 1;
            key
        })
        .collect()
}

#[derive(Clone, Debug)]
pub struct Intent {
    pub id: String,
    pub action: String,
    pub value: Value,
}
impl Intent {
    pub fn set(id: &str, value: Value) -> Self {
        Self {
            id: id.into(),
            action: "set".into(),
            value,
        }
    }
    pub fn encode(&self) -> Value {
        json!({"id":self.id,"action":self.action,"value":self.value})
    }
}

#[derive(Clone)]
struct EditorSubmit {
    id: String,
    text: String,
    undoer: Option<egui::util::undoer::Undoer<(CCursorRange, String)>>,
}

#[derive(Clone)]
struct TextEdits {
    owner: String,
    pending: VecDeque<String>,
    // The next draft starts at submit. Keep it even if the owner echoes its
    // edits before publishing the clear for the submitted text.
    next_draft: Option<String>,
    // Submits without a reply yet, oldest first. An owner value can be a clear
    // or an echo of an edit, so only a reply or a change of context ends one.
    submits: VecDeque<Arc<EditorSubmit>>,
    restored: Option<Restored>,
}

/// The refused lines at the front of the draft, the last one's ID and the text
/// after them. The next refusal goes after them if it was submitted later.
#[derive(Clone)]
struct Restored {
    id: String,
    front: String,
    rest: String,
}

impl Restored {
    /// Splits the draft after these lines and what the person added to them.
    fn split<'a>(&self, draft: &'a str) -> Option<(&'a str, &'a str)> {
        let after = draft.strip_prefix(self.front.as_str())?;
        let added = after.strip_suffix(self.rest.as_str()).map_or(0, str::len);
        Some(draft.split_at(self.front.len() + added))
    }
}

fn accepted(replies: &[Value], submit: &EditorSubmit) -> Option<bool> {
    replies
        .iter()
        .find(|reply| reply["submit_id"] == submit.id.as_str())?["accepted"]
        .as_bool()
}

fn join_lines(first: &str, second: &str) -> String {
    let separator = if first.is_empty() || second.is_empty() {
        ""
    } else {
        "\n"
    };
    format!("{first}{separator}{second}")
}

impl TextEdits {
    fn new(owner: &str) -> Self {
        Self {
            owner: owner.into(),
            pending: VecDeque::new(),
            next_draft: None,
            submits: VecDeque::new(),
            restored: None,
        }
    }

    fn text(&self) -> &str {
        self.next_draft
            .as_ref()
            .or_else(|| self.pending.back())
            .unwrap_or(&self.owner)
    }

    /// Takes the owner's value while submits wait for a reply. Until the last
    /// one has it, that value can be an echo from before a submit, so the box
    /// shows the local draft. Returns the refused submit and whether the owner
    /// needs the restored text.
    fn answer(&mut self, owner: &str, replies: &[Value]) -> (Option<EditorSubmit>, bool) {
        self.owner = owner.into();
        let refused_last = self
            .submits
            .back()
            .filter(|submit| accepted(replies, submit) == Some(false))
            .cloned();
        self.submits
            .retain(|submit| accepted(replies, submit) != Some(true));
        // `pending` holds the edits since the last submit. An empty value is
        // that submit's result, or an echo that the next value settles.
        let answered = self
            .submits
            .iter()
            .all(|submit| accepted(replies, submit).is_some());
        // The text of a refused submit is that submit's result too, even if the
        // person has typed it again. Any other value that isn't one of those
        // edits is the owner's own: it can put an accepted line back, also in
        // front of a refused one.
        let mut returned = String::new();
        if answered
            && !owner.is_empty()
            && refused_last
                .as_ref()
                .is_none_or(|submit| submit.text != owner)
        {
            if let Some(at) = self.pending.iter().position(|text| text == owner) {
                self.pending.drain(..=at);
            } else if self.submits.is_empty() {
                self.pending.clear();
                self.next_draft = None;
            } else {
                // Behind that line is the refused text or a later edit.
                let line = self
                    .pending
                    .iter()
                    .chain(refused_last.as_ref().map(|submit| &submit.text))
                    .filter(|text| !text.is_empty())
                    .filter_map(|text| owner.strip_suffix(text.as_str())?.strip_suffix('\n'))
                    .min_by_key(|line| line.len());
                if refused_last.is_none() {
                    // The accepted line is newer than every refused one.
                    let draft = join_lines(line.unwrap_or(owner), self.text());
                    self.restored = None;
                    self.push(&format!("\n{draft}"));
                } else if let Some(line) = line {
                    returned = format!("{line}\n");
                } else if self.pending.iter().any(String::is_empty) {
                    returned = format!("{owner}\n");
                }
            }
        }
        let restored = self.restore(replies, &returned);
        if answered {
            self.next_draft = None;
        }
        restored.map_or((None, false), |(submit, publish)| (Some(submit), publish))
    }

    fn accept(&mut self, owner: &str) -> bool {
        if self.owner == owner {
            return false;
        }
        self.owner = owner.into();
        if owner.is_empty()
            && let Some(draft) = self.next_draft.take()
        {
            if draft.is_empty() {
                self.pending.clear();
            } else {
                if self.pending.back() != Some(&draft) {
                    self.push(&draft);
                }
                return true;
            }
        } else if let Some(at) = self.pending.iter().position(|text| text == owner) {
            self.pending.drain(..=at);
        } else {
            self.pending.clear();
            self.next_draft = None;
        }
        false
    }

    fn restore(&mut self, replies: &[Value], returned: &str) -> Option<(EditorSubmit, bool)> {
        let refused = |submit: &Arc<EditorSubmit>| accepted(replies, submit) == Some(false);
        let first = self.submits.iter().position(refused)?;
        let mut oldest = Arc::unwrap_or_clone(self.submits.remove(first)?);
        let mut lines = oldest.text.clone();
        let mut last = oldest.id.clone();
        self.submits.retain(|submit| {
            if refused(submit) {
                lines = join_lines(&lines, &submit.text);
                last.clone_from(&submit.id);
                false
            } else {
                true
            }
        });
        let draft = self.text();
        let (earlier, front, rest) = match &self.restored {
            Some(earlier) => match earlier.split(draft) {
                Some((front, rest)) => (earlier.id.as_str(), front, rest.to_owned()),
                // The earlier lines were edited: they are the person's text now.
                None if draft.is_empty() => ("", "", String::new()),
                None => ("", "", format!("\n{draft}")),
            },
            None => ("", "", draft.to_owned()),
        };
        // Submit IDs are UUIDv7, so they sort in the order of the submits.
        let (id, front) = if earlier < oldest.id.as_str() {
            (last, join_lines(front, &lines))
        } else {
            (earlier.to_owned(), join_lines(&lines, front))
        };
        let front = format!("{returned}{front}");
        let restored = format!("{front}{rest}");
        oldest.text.clone_from(&front);
        self.restored = Some(Restored { id, front, rest });
        // The owner's value still changes if a submit or an edit is on its way.
        let publish = restored != self.owner
            || !self.submits.is_empty()
            || self.pending.back().is_some_and(|text| *text != restored);
        if publish {
            self.push(&restored);
        } else {
            self.pending.clear();
        }
        Some((oldest, publish))
    }

    fn submit(
        &mut self,
        text: &str,
        state: Option<&egui::text_edit::TextEditState>,
        tracked: bool,
    ) -> Value {
        // An empty submit leaves the draft as it is, so its reply changes
        // nothing. The owner still gets it: there can be more to send than text.
        if tracked && text.is_empty() {
            return json!({"text":text,"submit_id":uuid::Uuid::now_v7().to_string()});
        }
        self.next_draft = Some(String::new());
        self.restored = None;
        if !tracked {
            return json!(text);
        }
        let id = uuid::Uuid::now_v7().to_string();
        let value = json!({"text":text,"submit_id":id});
        self.pending.clear();
        self.submits.push_back(Arc::new(EditorSubmit {
            id,
            text: text.into(),
            undoer: state.map(|state| state.undoer()),
        }));
        // Only an owner that never replies gets here.
        if self.submits.len() > 256 {
            self.submits.pop_front();
        }
        value
    }

    fn push(&mut self, text: &str) {
        if let Some(draft) = &mut self.next_draft {
            *draft = text.into();
        }
        self.pending.push_back(text.into());
        if self.pending.len() > 256 {
            self.pending.pop_front();
        }
    }
}

#[derive(Clone, Default)]
struct EditorEnter {
    composing: bool,
    deferred: Vec<egui::Event>,
}

impl EditorEnter {
    fn pressed(ui: &egui::Ui, id: Id) -> bool {
        use egui::{Event, ImeEvent, Key, Modifiers};

        let state_key = id.with("editor-enter");
        if !ui.is_enabled() || !ui.memory(|memory| memory.has_focus(id)) {
            ui.data_mut(|data| data.remove_temp::<Self>(state_key));
            return false;
        }
        let mut state = ui
            .data_mut(|data| data.remove_temp::<Self>(state_key))
            .unwrap_or_default();
        let submit = ui.input_mut(|input| {
            input.events.splice(0..0, state.deferred.drain(..));
            // A backend can report the commit on either side of the Enter
            // that accepted it, or in the next input batch.
            let ime = state.composing || input.events.iter().any(|event| {
                matches!(event, Event::Ime(ImeEvent::Preedit { text, .. } | ImeEvent::Commit(text)) if !text.is_empty())
            });
            let mut submit = false;
            input.events.retain(|event| {
                if submit && matches!(event, Event::Key { .. } | Event::Text(_) | Event::Ime(_)
                    | Event::Copy | Event::Cut | Event::Paste(_))
                {
                    state.deferred.push(event.clone());
                    return false;
                }
                #[allow(deprecated)]
                match event {
                    Event::Ime(ImeEvent::Preedit { text, .. }) => state.composing = !text.is_empty(),
                    Event::Ime(ImeEvent::Commit(_) | ImeEvent::Disabled) => state.composing = false,
                    Event::Key { key: Key::Enter, pressed: true, modifiers, repeat, .. }
                        if *modifiers == Modifiers::SHIFT || (ime && *modifiers == Modifiers::NONE) => {
                        submit = !ime && !repeat && *modifiers == Modifiers::SHIFT;
                        return false;
                    }
                    _ => {}
                }
                true
            });
            submit
        });
        if state.composing || !state.deferred.is_empty() {
            ui.data_mut(|data| data.insert_temp(state_key, state));
        }
        submit
    }
}

#[derive(Default)]
pub struct Widgets {
    pub(crate) table_rows: Option<crate::widget_rects::TableRows>,
    dialogs: crate::dialog_form::Dialogs,
    edits: BTreeMap<String, TextEdits>,
    text_contexts: BTreeMap<String, String>,
    focused_text: Option<(String, Id)>,
    remount_text_focus: Option<(String, Id)>,
    remounted_text_focus: bool,
    native_menu: crate::native_menu::NativeMenu,
    gold_menus: bool,
    pub geometry: BTreeMap<String, Rect>,
    pub focus: Option<String>,
    pub text_input_active: bool,
    focus_selection: Option<[usize; 2]>,
    focus_error: Option<String>,
    images: crate::image_view::Images,
    surfaces: Option<crate::image_view::Images>,
    media: Option<crate::image_view::Images>,
    editors: crate::editor::Editors,
    documents: crate::documents::Documents,
    document_focus: crate::documents::Focus,
    canvases: Option<crate::image_view::Images>,
    rasters: Option<crate::raster::Rasters>,
    compositions: BTreeMap<String, crate::composition::Composition>,
    visible_compositions: BTreeSet<String>,
    terminals: crate::terminal::sessions::Sessions,
    terminal_views: crate::terminal::view::Views,
    videos: crate::video::play::Videos,
}
impl Widgets {
    pub(crate) fn remount_text_from(
        &mut self,
        previous: &mut Self,
        matches: impl Fn(&str) -> bool,
        preserve_focus: bool,
    ) {
        self.edits = std::mem::take(&mut previous.edits);
        self.edits.retain(|id, _| matches(id));
        self.text_contexts = std::mem::take(&mut previous.text_contexts);
        self.text_contexts.retain(|id, _| matches(id));
        if preserve_focus {
            self.remount_text_focus = previous
                .remount_text_focus
                .take()
                .or_else(|| previous.focused_text.take())
                .filter(|(id, _)| matches(id));
        }
    }

    pub(crate) fn take_remounted_text_focus(&mut self) -> bool {
        std::mem::take(&mut self.remounted_text_focus)
    }

    pub fn set_terminals(&mut self, terminals: crate::terminal::sessions::Sessions) {
        self.terminals = terminals;
    }
    pub fn set_videos(&mut self, videos: crate::video::play::Videos) {
        self.videos = videos;
    }
    pub(crate) fn videos(&self) -> &crate::video::play::Videos {
        &self.videos
    }
    pub fn set_rasters(&mut self, rasters: crate::raster::Rasters) {
        self.rasters = Some(rasters);
    }
    pub fn set_native_menus(&mut self, enabled: bool) {
        self.gold_menus = enabled;
    }
    pub fn set_documents(&mut self, documents: crate::documents::Documents) {
        self.documents = documents;
    }
    pub fn request_focus(&mut self, id: &str, selection: Option<[usize; 2]>) -> Result<(), String> {
        if selection.is_some_and(|[start, end]| start > end || end > 1_048_576) {
            return Err("invalid selection range".into());
        }
        self.focus = Some(id.into());
        self.focus_selection = selection;
        Ok(())
    }
    /// Take the pending focus, so that a pass that only measures leaves it for
    /// the pass that shows the widget.
    pub fn hold_focus(&mut self) -> (Option<String>, Option<[usize; 2]>) {
        (self.focus.take(), self.focus_selection.take())
    }
    /// Give back what [`hold_focus`](Self::hold_focus) took.
    pub fn restore_focus(&mut self, held: (Option<String>, Option<[usize; 2]>)) {
        (self.focus, self.focus_selection) = held;
    }
    pub fn image_states(&self) -> Value {
        self.images.states()
    }
    pub fn raster_states(&self) -> Value {
        self.surfaces
            .as_ref()
            .map_or(Value::Null, |images| images.states())
    }
    /// Begin exactly once before drawing an application frame. Geometry is
    /// retained after finish_frame for automation until the next begin_frame.
    pub fn begin_frame(&mut self) {
        self.dialogs.begin_frame();
        self.visible_compositions.clear();
        self.terminal_views.begin_frame();
        self.videos.begin_frame();
        self.geometry.clear();
        self.text_input_active = false;
        self.focused_text = None;
        self.remounted_text_focus = false;
        self.focus_error = None;
        self.images.begin();
        if let Some(images) = &mut self.canvases {
            images.begin();
        }
        if let Some(images) = &mut self.surfaces {
            images.begin();
        }
        if let Some(images) = &mut self.media {
            images.begin();
        }
    }
    /// Draw one shared widget within an application-owned layout. Both Rust
    /// and Mix adapters can use this entry point without the catalogue grid.
    pub fn widget(&mut self, ui: &mut egui::Ui, definition: &Widget, model: &Value) -> Vec<Intent> {
        let mut intents = Vec::new();
        if let Err(error) = definition.validate_model(model) {
            ui.colored_label(Color32::RED, error);
            return intents;
        }
        let value = model["values"]
            .get(&definition.id)
            .unwrap_or(&definition.initial);
        ui.push_id(&definition.id, |ui| {
            ui.add_enabled_ui(definition.properties["enabled"] != false, |ui| {
                if definition.properties["frame"] == "dock" {
                    let mut frame = toolkit::bars::dock_frame(ui.ctx());
                    if definition.kind == "tree-table" && definition.properties["style"] == "grid" {
                        // The table reserves its own scrollbar gutter.
                        frame.inner_margin.right = 0;
                    }
                    frame.show(ui, |ui| {
                        self.draw(ui, definition, value, model, &mut intents);
                    });
                } else {
                    self.draw(ui, definition, value, model, &mut intents);
                }
            });
        });
        intents
    }
    /// Draw directly in the parent's native wrapping flow. A child Ui scope
    /// wraps its contents independently and can split a button or field at
    /// the remaining line width instead of moving it to the next line.
    pub(crate) fn widget_inline(
        &mut self,
        ui: &mut egui::Ui,
        definition: &Widget,
        model: &Value,
    ) -> Vec<Intent> {
        if definition.properties["frame"] == "dock" {
            return self.widget(ui, definition, model);
        }
        let mut intents = Vec::new();
        if let Err(error) = definition.validate_model(model) {
            ui.colored_label(Color32::RED, error);
            return intents;
        }
        let value = model["values"]
            .get(&definition.id)
            .unwrap_or(&definition.initial);
        ui.add_enabled(
            definition.properties["enabled"] != false,
            |ui: &mut egui::Ui| {
                self.draw(ui, definition, value, model, &mut intents);
                let rect = self
                    .geometry
                    .get(&definition.id)
                    .copied()
                    .unwrap_or(egui::Rect::NOTHING);
                ui.interact(
                    rect,
                    egui::Id::unique(("inline-control", &definition.id)),
                    egui::Sense::hover(),
                )
            },
        );
        intents
    }
    /// Call once after drawing an application frame (including individual
    /// `widget` calls). A disappeared target must not latch future replies.
    pub fn finish_frame(&mut self) -> Result<(), String> {
        self.remount_text_focus = None;
        let dialog_open = self.dialogs.finish_frame(&self.document_focus);
        self.text_input_active |= self.document_focus.finish_frame(dialog_open);
        self.compositions
            .retain(|id, _| self.visible_compositions.contains(id));
        self.terminal_views.finish_frame();
        self.videos.finish_frame();
        self.images.finish();
        if let Some(images) = &mut self.canvases {
            images.finish();
        }
        if let Some(images) = &mut self.surfaces {
            images.finish();
        }
        if let Some(images) = &mut self.media {
            images.finish();
        }
        if let Some(id) = self.focus.take() {
            self.focus_selection = None;
            Err(format!("focus target not drawn: {id}"))
        } else {
            self.focus_error.take().map_or(Ok(()), Err)
        }
    }
    fn remember(&mut self, ui: &egui::Ui, id: &str, response: &egui::Response) {
        self.geometry.insert(
            id.into(),
            ui.ctx()
                .layer_transform_to_global(ui.layer_id())
                .unwrap_or_default()
                .mul_rect(response.rect),
        );
        if self.focus.as_deref() == Some(id) {
            response.request_focus();
            if let Some([start, end]) = self.focus_selection.take() {
                if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), response.id) {
                    state
                        .cursor
                        .set_char_range(Some(egui::text::CCursorRange::two(
                            egui::text::CCursor::new(start),
                            egui::text::CCursor::new(end),
                        )));
                    state.store(ui.ctx(), response.id);
                } else {
                    self.focus_error = Some("focus selection requires a text edit".into());
                }
            }
            self.focus = None;
        }
        if response.has_focus() {
            ui.ctx()
                .data_mut(|d| d.insert_temp(focus_key(), id.to_owned()));
        }
    }
    fn draw(
        &mut self,
        ui: &mut egui::Ui,
        widget: &Widget,
        value: &Value,
        model: &Value,
        events: &mut Vec<Intent>,
    ) {
        let id = &widget.id;
        let context_changed = if matches!(widget.kind.as_str(), "field" | "multiline" | "editor") {
            let context = widget.properties["context"].as_str();
            let changed = self.text_contexts.get(id).map(String::as_str) != context;
            if changed && !ui.is_sizing_pass() {
                if let Some(context) = context {
                    self.text_contexts.insert(id.clone(), context.into());
                } else {
                    self.text_contexts.remove(id);
                }
                self.edits.remove(id);
                self.editors.forget(id);
            }
            changed
        } else {
            false
        };
        if widget.kind == "dialog-form" && value["open"] != true {
            return;
        }
        if widget.kind == "dialog-form" && widget.properties["style"] != "command-search" {
            self.dialogs.track(ui.ctx(), id);
        }
        let mut changed = None;
        let response = match widget.kind.as_str() {
            "command-search" | "document-tabs" | "search-bar" | "form-fields" | "header-form"
            | "macro-menu" | "diagnostic-list" | "notice-bar" => {
                let before = events.len();
                let response = crate::editor_controls::draw(ui, id, &widget.kind, value, events);
                if widget.kind == "search-bar" {
                    let closed = events[before..].iter().any(|e| e.action == "close");
                    self.document_focus.note_search(&response, closed);
                }
                response
            }
            "widget-row" => {
                let mut row = |ui: &mut egui::Ui| {
                    for item in value["left"].as_array().unwrap() {
                        let child = widget.row_child(item);
                        if child.kind == "tabs" {
                            let selected = model["values"].get(&child.id).unwrap_or(&child.initial);
                            for option in child.choices() {
                                let response = toolkit::selectable(ui, selected == option, option);
                                self.remember(ui, &format!("{}.{}", child.id, option), &response);
                                if response.clicked() {
                                    events.push(Intent::set(&child.id, json!(option)));
                                }
                            }
                            continue;
                        }
                        events.extend(self.widget(ui, &child, model));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        for item in value["right"].as_array().unwrap() {
                            let child = widget.row_child(item);
                            events.extend(self.widget(ui, &child, model));
                        }
                    });
                };
                if widget.properties["chrome"] == "options" {
                    toolkit::bars::options(ui, |ui| {
                        ui.spacing_mut().interact_size.y =
                            toolkit::chrome::Chrome::of(ui.ctx()).style.control as f32;
                        if let Some(threshold) = widget.properties["scroll_below"]
                            .as_f64()
                            .filter(|n| ui.available_width() < *n as f32)
                        {
                            let width = widget.properties["scroll_width"]
                                .as_f64()
                                .unwrap_or(threshold)
                                .clamp(64.0, 8192.0) as f32;
                            egui::ScrollArea::horizontal()
                                .min_scrolled_width(0.0)
                                .auto_shrink(false)
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.set_width(width);
                                        row(ui);
                                    });
                                });
                        } else {
                            row(ui);
                        }
                    })
                    .response
                } else {
                    ui.horizontal(row).response
                }
            }
            "divider" => {
                if widget.properties["style"] == "native" {
                    let r = ui.separator();
                    return self.remember(ui, id, &r);
                }
                if widget.properties["axis"] == "horizontal" {
                    let rect = toolkit::bars::hairline(ui);
                    let r = ui.interact(rect, ui.make_persistent_id(id), Sense::hover());
                    return self.remember(ui, id, &r);
                }
                toolkit::bars::divider(ui, ui.available_height().min(18.0));
                ui.response()
            }
            "dashboard" => crate::dashboard::draw(ui, id, value, events),
            "navigation-list" => crate::navigation_list::draw(ui, id, &widget.label, value, events),
            "command-palette" => crate::command_palette::draw(ui, id, value, events),
            "time-series" => crate::time_series::draw(ui, id, value),
            "status-line" => {
                ui.spacing_mut().item_spacing.x = ui.ctx().global_style().spacing.item_spacing.x;
                toolkit::bars::status(ui, |ui| {
                    let colour = if value["error"] == true {
                        ui.visuals().error_fg_color
                    } else {
                        ui.visuals().weak_text_color()
                    };
                    if let Some(icon) = value["icon"]
                        .as_str()
                        .and_then(crate::icons::Icon::from_name)
                    {
                        ui.add(crate::icons::image_of(ui.ctx(), icon, 14.0, colour));
                    }
                    // Reserve the right fields before laying out the notice.
                    let mut rect = ui.available_rect_before_wrap();
                    let fields = value["right"].as_array().unwrap();
                    let spacing = ui.spacing().item_spacing.x;
                    if !fields.is_empty() {
                        let right = ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                let mut remaining = rect.width();
                                let mut visible = Vec::with_capacity(fields.len());
                                // Fit the most important fields first. Paint the
                                // retained suffix in its original order.
                                for field in fields.iter().rev() {
                                    let text = egui::RichText::new(field.as_str().unwrap()).small();
                                    let mut job = std::sync::Arc::unwrap_or_clone(
                                        egui::WidgetText::from(text).into_layout_job(
                                            ui.style(),
                                            egui::FontSelection::Default,
                                            ui.text_valign(),
                                        ),
                                    );
                                    job.halign = egui::Align::RIGHT;
                                    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
                                    if galley.size().x > remaining {
                                        if visible.is_empty() && remaining > 0.0 {
                                            let mut job = (*galley.job).clone();
                                            job.wrap = egui::text::TextWrapping::truncate_at_width(
                                                remaining,
                                            );
                                            let elided =
                                                ui.fonts_mut(|fonts| fonts.layout_job(job));
                                            if elided.size().x <= remaining {
                                                visible.push(elided);
                                            }
                                        }
                                        break;
                                    }
                                    remaining -= galley.size().x + spacing;
                                    visible.push(galley);
                                }
                                ui.set_clip_rect(ui.clip_rect().intersect(rect));
                                // Omitted fields still have their full accessible labels.
                                let omitted = &fields[..fields.len() - visible.len()];
                                let sense = if ui.memory(|m| m.options.screen_reader) {
                                    Sense::focusable_noninteractive()
                                } else {
                                    Sense::hover()
                                };
                                for (index, field) in omitted.iter().enumerate() {
                                    let response = ui.interact(
                                        egui::Rect::from_min_size(
                                            rect.right_top(),
                                            egui::Vec2::ZERO,
                                        ),
                                        ui.make_persistent_id(("omitted-status-field", index)),
                                        sense,
                                    );
                                    response.widget_info(|| {
                                        egui::WidgetInfo::labeled(
                                            egui::Role::Label,
                                            ui.is_enabled(),
                                            field.as_str().unwrap(),
                                        )
                                    });
                                }
                                for galley in visible.into_iter().rev() {
                                    ui.add(egui::Label::new(galley));
                                }
                            },
                        );
                        // With no field drawn the row has no left edge: keep the
                        // whole bar for the notice.
                        rect.max.x = (right.response.rect.left() - spacing)
                            .min(rect.max.x)
                            .max(rect.min.x);
                    }
                    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                        ui.set_clip_rect(ui.clip_rect().intersect(rect));
                        // The error takes priority over the ordinary left text.
                        let mut left = rect;
                        if let Some(error) = value["message"].as_str().filter(|s| !s.is_empty()) {
                            let message = ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(error)
                                                .small()
                                                .color(ui.visuals().error_fg_color),
                                        )
                                        .wrap_mode(egui::TextWrapMode::Extend),
                                    );
                                },
                            );
                            left.max.x = (message.response.rect.left()
                                - ui.spacing().item_spacing.x)
                                .max(left.min.x);
                        }
                        ui.scope_builder(egui::UiBuilder::new().max_rect(left), |ui| {
                            ui.set_clip_rect(ui.clip_rect().intersect(left));
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(value["left"].as_str().unwrap())
                                        .small()
                                        .color(colour),
                                )
                                .truncate(),
                            );
                        });
                    });
                })
                .response
            }
            "mark" => {
                let size = widget.properties["size"]
                    .as_f64()
                    .unwrap_or(toolkit::chrome::Chrome::of(ui.ctx()).metrics.mark as f64)
                    as f32;
                let image = crate::icons::image_of(
                    ui.ctx(),
                    crate::icons::Icon::from_name(value.as_str().expect("validated mark"))
                        .expect("validated mark"),
                    size,
                    if widget.properties["header_mark"] == true {
                        toolkit::chrome::Chrome::of(ui.ctx()).palette.icon
                    } else if widget.properties["weak"] == true {
                        ui.visuals().weak_text_color()
                    } else {
                        ui.visuals().text_color()
                    },
                );
                if widget.properties["fill_height"] == true {
                    let inset = if widget.properties["header_mark"] == true {
                        toolkit::chrome::Chrome::of(ui.ctx())
                            .metrics
                            .title_bar_margin
                    } else {
                        0.0
                    };
                    let (rect, response) = ui.allocate_exact_size(
                        egui::vec2(size + inset, ui.available_height()),
                        Sense::hover(),
                    );
                    image.paint_at(
                        ui,
                        egui::Rect::from_center_size(
                            rect.center() + egui::vec2(inset / 2.0, 0.0),
                            egui::vec2(size, size),
                        ),
                    );
                    response
                } else {
                    ui.add(image)
                }
            }

            "window-controls" => {
                let metrics = crate::window_frame::Metrics::of(ui.ctx());
                let (area, response) = ui.allocate_exact_size(
                    egui::vec2(
                        metrics.caption_width * 3.0,
                        ui.available_height().min(metrics.height),
                    ),
                    Sense::hover(),
                );
                let shown = ui.add_enabled_ui(value["enabled"] == true, |ui| {
                    crate::window_frame::caption_controls(
                        ui,
                        area,
                        value["side"] == "left",
                        &widget.id,
                    )
                });
                self.geometry.extend(shown.inner.1);
                if shown.inner.0 {
                    events.push(Intent {
                        id: widget.id.clone(),
                        action: "close".into(),
                        value: Value::Null,
                    });
                }
                response
            }
            "macro-window" => {
                if value == true
                    && toolkit::macros::show_app(
                        ui.ctx(),
                        widget.properties["app"].as_str().unwrap(),
                        true,
                    )
                {
                    events.push(Intent {
                        id: id.into(),
                        action: "close".into(),
                        value: Value::Null,
                    });
                }
                ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
            }
            "image-view" => self.images.draw(ui, id, value),
            "image-canvas" => {
                let images = self
                    .canvases
                    .get_or_insert_with(crate::image_view::Images::document);
                images.set_rasters(self.rasters.clone());
                images.draw_canvas(ui, id, value, events)
            }
            "video" => self.videos.draw(ui, id, value, &mut self.geometry, events),
            "composition" => {
                self.visible_compositions.insert(id.into());
                let rasters = self.rasters.clone().unwrap_or_default();
                self.compositions
                    .entry(id.into())
                    .or_default()
                    .draw(ui, value, &rasters)
            }
            "image-fill" => {
                let images = self
                    .surfaces
                    .get_or_insert_with(crate::image_view::Images::surface);
                images.set_rasters(self.rasters.clone());
                images.draw_fill(ui, id, value)
            }
            "network-map" => {
                crate::network_map::draw(ui, widget, value, &mut self.geometry, events)
            }
            "block-list" | "form-grid" | "cell-grid" | "history-lines" | "label-run" => {
                crate::data_panels::draw(ui, widget, value, &mut self.geometry, events)
            }
            "file-tiles" => crate::file_tiles::draw(ui, id, value, events),
            "file-previews" => crate::file_previews::draw(
                ui,
                id,
                value,
                self.media
                    .get_or_insert_with(crate::image_view::Images::media),
                events,
            ),

            "tree-table" if self.table_rows.is_some() && widget.properties["style"] == "gold" => {
                crate::tree_table::gold_rows(ui, widget, value, events, self.table_rows.as_ref())
            }
            "tree-table" => crate::tree_table::draw(ui, widget, value, &mut self.geometry, events),
            "menubar" if self.gold_menus => self.native_menu.draw(ui, widget, value, events),
            "menubar" | "command-bar" | "property-grid" | "dialog-form" | "settings-browser" => {
                crate::rich::draw(
                    ui,
                    widget,
                    value,
                    &mut self.geometry,
                    events,
                    &mut self.images,
                )
            }
            "label" => {
                if widget.properties["role"] == "section" {
                    let r = toolkit::panel::section_label(ui, value.as_str().unwrap_or(""));
                    return self.remember(ui, id, &r);
                }
                if let Some(lines) = widget.properties["scroll_lines"].as_f64() {
                    let height =
                        ui.text_style_height(&egui::TextStyle::Body) * lines.clamp(1., 100.) as f32;
                    let r = egui::ScrollArea::vertical()
                        .id_salt((id, "text-scroll"))
                        .max_height(height)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.add(egui::Label::new(label_text(ui, widget, value)).wrap())
                        })
                        .inner;
                    return self.remember(ui, id, &r);
                }
                if matches!(
                    widget.properties["role"].as_str(),
                    Some("warning" | "error")
                ) {
                    let colour = if widget.properties["role"] == "warning" {
                        ui.visuals().warn_fg_color
                    } else {
                        ui.visuals().error_fg_color
                    };
                    let response = ui.add(
                        egui::Label::new(
                            egui::RichText::new(value.as_str().unwrap_or_default()).color(colour),
                        )
                        .wrap(),
                    );
                    return self.remember(ui, id, &response);
                }
                if widget.properties["role"] == "panel-header" {
                    let chrome = toolkit::chrome::Chrome::of(ui.ctx());
                    let (rect, response) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width(), chrome.style.pane_header as f32),
                        Sense::hover(),
                    );
                    let font = toolkit::fonts::bound(
                        ui.ctx(),
                        toolkit::fonts::medium(chrome.metrics.title_size),
                    );
                    let galley = ui.painter().layout_no_wrap(
                        value.as_str().unwrap_or_default().into(),
                        font,
                        chrome.palette.text,
                    );
                    ui.painter().galley(
                        egui::pos2(rect.left(), rect.center().y - galley.size().y / 2.0),
                        galley,
                        chrome.palette.text,
                    );
                    response.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::Role::Label,
                            ui.is_enabled(),
                            value.as_str().unwrap_or_default(),
                        )
                    });

                    return self.remember(ui, id, &response);
                }
                let text = label_text(ui, widget, value);
                if widget.properties["role"] == "title" {
                    let (rect, response) =
                        ui.allocate_exact_size(ui.available_size_before_wrap(), Sense::hover());
                    let chrome = toolkit::chrome::Chrome::of(ui.ctx());
                    let left = rect.left() + chrome.metrics.title_gap;
                    let right = rect.right() - chrome.metrics.title_gap;
                    let cue = &widget.properties["title_cue"];
                    let cue = cue["caller"]
                        .as_str()
                        .map(|caller| toolkit::titlebar::TitleCue {
                            claim: cue["claim"].as_str().unwrap_or_default(),
                            caller,
                        });
                    let title = if cue.is_some() {
                        widget.text("title_prefix")
                    } else {
                        value.as_str().unwrap_or_default()
                    };
                    toolkit::titlebar::window_title_with_cue(
                        ui, &chrome, title, cue, rect, left, right,
                    );
                    response.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::Role::Label,
                            ui.is_enabled(),
                            value.as_str().unwrap_or(""),
                        )
                    });
                    let tooltip = widget.text("tooltip");
                    let response = if tooltip.is_empty() {
                        response
                    } else {
                        response.with_tooltip(tooltip)
                    };
                    return self.remember(ui, id, &response);
                }
                let mut label = egui::Label::new(text);
                if widget.properties["truncate"] == true {
                    label = label.truncate();
                } else if widget.properties["wrap"] == true {
                    label = label.wrap();
                } else if widget.properties["wrap"] == false {
                    label = label.extend();
                }
                if widget.properties["align"] == "center" {
                    label = label.halign(egui::Align::Center);
                } else if widget.properties["align"] == "right" {
                    label = label.halign(egui::Align::Max);
                }
                if widget.properties["centered_justified"] == true {
                    ui.centered_and_justified(|ui| ui.add(label)).response
                } else if matches!(
                    widget.properties["role"].as_str(),
                    Some("title" | "status" | "status-band")
                ) {
                    ui.allocate_ui_with_layout(
                        ui.available_size_before_wrap(),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            if widget.properties["role"] == "status" {
                                ui.add_space(
                                    toolkit::chrome::Chrome::of(ui.ctx()).style.space_md as f32,
                                );
                            }
                            ui.add(label);
                        },
                    )
                    .response
                } else {
                    if widget.properties["fill"] == true {
                        ui.add_sized(egui::vec2(ui.available_width(), 0.), label)
                    } else {
                        ui.add(label)
                    }
                }
            }
            "button" => {
                use toolkit::button::IconButton;
                let r = if let Some(button) = widget.scene_button() {
                    let response = ui.add(button);
                    if widget.properties["style"] == "icon"
                        && widget.properties["tooltip"]
                            .as_str()
                            .is_none_or(str::is_empty)
                    {
                        response.with_tooltip(&widget.label)
                    } else {
                        response
                    }
                } else if widget.properties["style"] == "icon" {
                    let icon =
                        crate::icons::Icon::from_name(widget.text("icon")).expect("validated icon");
                    let button = if widget.properties["button_size"] == "toolbar" {
                        IconButton::toolbar(ui, icon)
                    } else {
                        IconButton::new(icon).control_size(widget.button_size())
                    };
                    ui.add(
                        button
                            .selected(widget.properties["selected"] == true)
                            .tooltip(&widget.label),
                    )
                } else {
                    ui.add(widget.push_button())
                };
                let r = crate::drag_paths::button(r, &widget.id, &widget.properties);
                let r = if let Some(tip) = widget.properties["tooltip"].as_str() {
                    let shortcut = widget.properties["shortcut"]
                        .as_str()
                        .and_then(toolkit::keymap::parse_chord)
                        .map(|key| ui.ctx().format_shortcut(&key));
                    let tip = toolkit::tooltip::text(tip, shortcut.as_deref());
                    r.with_tooltip(tip)
                } else {
                    r
                };
                if r.clicked() {
                    events.push(Intent {
                        id: id.clone(),
                        action: "activate".into(),
                        value: Value::Null,
                    });
                }
                r
            }
            "terminal" => {
                let response = self
                    .terminal_views
                    .draw(ui, widget, value, &self.terminals, events);
                self.text_input_active |= response.has_focus();
                response
            }
            "markdown" => self.documents.show_preview(ui, widget, value),
            "editor" if widget.properties["native_document"] == true => {
                let selection = if self.focus.as_deref() == Some(id) {
                    self.focus_selection.take()
                } else {
                    None
                };
                if value.is_object() {
                    self.documents.draw(
                        ui,
                        widget,
                        value,
                        selection,
                        events,
                        &mut self.document_focus,
                        context_changed,
                    )
                } else {
                    let response =
                        self.editors
                            .draw(ui, widget, value, selection, events, context_changed);
                    self.text_input_active |= response.has_focus();
                    response
                }
            }
            "editor" if widget.properties["read_only"] == true => {
                // An immutable native text buffer permits selection/copy but
                // cannot generate edits, even through keyboard/paste input.
                let mut text = value.as_str().unwrap_or_default();
                let rows = whole(&widget.properties["rows"]).unwrap_or(24) as f32;
                let height = if widget.properties["fill_height"] == true {
                    ui.available_height()
                } else {
                    rows * ui.text_style_height(&egui::TextStyle::Monospace)
                        + toolkit::chrome::Chrome::of(ui.ctx()).style.space_md as f32
                };
                let output = egui::ScrollArea::vertical()
                    .id_salt((id, "read-only"))
                    .max_height(height)
                    .show(ui, |ui| {
                        let reset = context_changed && !ui.is_sizing_pass();
                        if reset {
                            reset_text_edit(ui, ui.make_persistent_id(egui::IdSalt::new(id)), text);
                        }
                        let output = egui::TextEdit::multiline(&mut text)
                            .code_editor()
                            .desired_rows(rows as usize)
                            .desired_width(ui.available_width())
                            .id_salt(id)
                            .show(ui);
                        if reset {
                            ui.scroll_to_rect(output.text_clip_rect, Some(egui::Align::BOTTOM));
                        }
                        multiline_page_keys(ui, output, text)
                    });
                let mut response = named(output.inner, widget);
                response.rect = response.rect.intersect(output.inner_rect);
                self.text_input_active |= response.has_focus();
                response
            }
            "field" | "multiline" | "editor" => {
                let owner = value.as_str().unwrap_or_default();
                let track_submits = widget.kind == "editor"
                    && matches!(
                        widget.properties["submit_chord"].as_str(),
                        Some("Shift+Enter" | "Ctrl+Enter")
                    );
                let submit_replies = widget.properties["submit_replies"]
                    .as_array()
                    .filter(|_| track_submits);
                let mut measurement = None;
                let sizing = ui.is_sizing_pass();
                let edits = if context_changed {
                    None
                } else if sizing {
                    measurement = self.edits.get(id).cloned();
                    measurement.as_mut()
                } else {
                    self.edits.get_mut(id)
                };
                let mut restore_draft = false;
                let mut refused = None;
                if let Some(edits) = edits {
                    if edits.submits.is_empty() {
                        restore_draft = edits.accept(owner);
                    } else {
                        let replies = submit_replies.map_or(&[][..], Vec::as_slice);
                        (refused, restore_draft) = edits.answer(owner, replies);
                    }
                    if !sizing
                        && edits.pending.is_empty()
                        && edits.next_draft.is_none()
                        && edits.submits.is_empty()
                    {
                        self.edits.remove(id);
                    }
                }
                let mut text = if context_changed {
                    None
                } else if sizing {
                    measurement.as_ref()
                } else {
                    self.edits.get(id)
                }
                .map_or(owner, TextEdits::text)
                .to_owned();
                if self.focus.as_deref() == Some(id)
                    && let Some(range) = &mut self.focus_selection
                {
                    let len = text.chars().count();
                    range[0] = range[0].min(len);
                    range[1] = range[1].min(len);
                }
                let rows = whole(&widget.properties["rows"]).unwrap_or(24) as usize;
                let width = widget.properties["width"]
                    .as_f64()
                    .map_or(ui.available_width(), |w| w as f32);
                let hint = widget.text("placeholder");
                let interactive = widget.properties["interactive"] != false
                    && (widget.kind == "editor" || ui.is_enabled());
                let palette = toolkit::chrome::Chrome::of(ui.ctx()).palette;
                let egui_fill = ui.visuals_mut().text_edit_bg_color.replace(palette.well());
                let password = widget.properties["password"] == true;
                // The toolkit field takes its hint as its name.
                let named_by_hint = widget.kind != "editor"
                    && widget.properties["field_style"] != "legacy"
                    && !hint.is_empty()
                    && widget.properties["accessible_name"].as_str().is_none();
                let weak = widget.properties["weak"] == true;
                let submit_chord =
                    widget.kind == "editor" && widget.properties["submit_chord"] == "Shift+Enter";
                let edit_id = ui.make_persistent_id(egui::IdSalt::new(id));
                if !sizing
                    && interactive
                    && self
                        .remount_text_focus
                        .as_ref()
                        .is_some_and(|(target, _)| target == id)
                    && let Some((_, old_id)) = self.remount_text_focus.take()
                {
                    if let Some(state) = egui::TextEdit::load_state(ui.ctx(), old_id) {
                        state.store(ui.ctx(), edit_id);
                    }
                    ui.memory_mut(|memory| memory.request_focus(edit_id));
                    self.remounted_text_focus = true;
                }
                if !sizing
                    && let Some(submit) = refused
                    && let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), edit_id)
                {
                    state
                        .cursor
                        .set_char_range(Some(CCursorRange::one(CCursor::new(
                            text.chars().count(),
                        ))));
                    if widget.properties.get("max_rows").is_some() {
                        ui.data_mut(|data| {
                            data.insert_temp(edit_id.with("editor-follow-caret"), true);
                        });
                    }
                    if let Some(mut undoer) = submit.undoer {
                        if submit.text != text {
                            let end = CCursorRange::one(CCursor::new(submit.text.chars().count()));
                            undoer.add_undo(&(end, submit.text));
                        }
                        state.set_undoer(undoer);
                    }
                    state.store(ui.ctx(), edit_id);
                }
                if context_changed && !sizing {
                    reset_text_edit(ui, edit_id, owner);
                    if widget.properties.get("max_rows").is_some() {
                        let scroll_id =
                            ui.make_persistent_id(egui::IdSalt::new((edit_id, "editor-scroll")));
                        ui.data_mut(|data| {
                            data.remove::<egui::scroll_area::State>(scroll_id);
                            data.insert_temp(edit_id.with("editor-follow-caret"), true);
                        });
                    }
                }
                let submit_on_enter =
                    submit_chord && interactive && !sizing && EditorEnter::pressed(ui, edit_id);
                let r = if widget.kind == "editor" {
                    let edit = egui::TextEdit::multiline(&mut text)
                        .desired_rows(rows)
                        .char_limit(65536)
                        .desired_width(width)
                        .hint_text(hint)
                        .interactive(interactive)
                        .password(password)
                        .id(edit_id);
                    let plain = widget.properties["plain"] == true;
                    let edit = if plain { edit } else { edit.code_editor() };
                    if let Some(max_rows) = whole(&widget.properties["max_rows"]) {
                        bounded_editor(ui, edit_id, edit, plain, rows, max_rows)
                    } else {
                        let output = edit.show(ui);
                        multiline_page_keys(ui, output, &text)
                    }
                } else if widget.properties["field_style"] == "legacy" {
                    // An approved legacy field keeps its plain face even if search is set.
                    let edit = egui::TextEdit::singleline(&mut text)
                        .desired_width(width)
                        .hint_text(hint)
                        .interactive(interactive)
                        .password(password)
                        .id_salt(id);
                    ui.add(if weak {
                        edit.text_color(ui.visuals().weak_text_color())
                    } else {
                        edit
                    })
                } else {
                    let field = toolkit::field::text_edit(&mut text, hint, width)
                        .id_salt(id)
                        .password(password)
                        .interactive(interactive)
                        .weak(weak)
                        .search(widget.properties["search"] == true)
                        .invalid(widget.properties["invalid"] == true);
                    let requested_rows = whole(&widget.properties["rows"]);
                    if widget.kind == "multiline" || requested_rows.is_some() {
                        let output = field
                            .multiline(requested_rows.unwrap_or(1).clamp(1, 32) as usize)
                            .show(ui);
                        multiline_page_keys(ui, output, &text)
                    } else if widget.properties["elide"] == "middle" && !password {
                        let output = field.show(ui);
                        let response = output.response.response;
                        if !response.has_focus()
                            && let Some(section) = output.galley.job.sections.first()
                        {
                            let style = toolkit::chrome::Chrome::of(ui.ctx()).style;
                            let border = style.hairline_width as f32;
                            let padding = egui::vec2(style.space_md.round() as i8 as f32, border);
                            let rect = response.rect.shrink2(padding);
                            if output.galley.size().x > rect.width() {
                                let font = &section.format.font_id;
                                let text = crate::elide::fit(ui, &text, font, rect.width());
                                let painter = ui.painter_at(rect);
                                // Clear the native run across the entire field interior.
                                // Its editor clip can extend beyond the display padding.
                                ui.painter().rect_filled(
                                    response.rect.shrink(border),
                                    style.control_radius,
                                    palette.chrome.blend(palette.well()),
                                );
                                painter.text(
                                    egui::pos2(rect.left(), rect.center().y),
                                    egui::Align2::LEFT_CENTER,
                                    text,
                                    font.clone(),
                                    if weak {
                                        ui.visuals().weak_text_color()
                                    } else {
                                        ui.visuals().text_color()
                                    },
                                );
                            }
                        }
                        response
                    } else {
                        ui.add(field)
                    }
                };
                ui.visuals_mut().text_edit_bg_color = egui_fill;
                // The key which ends editing belongs to the field this frame.
                let r = if named_by_hint { r } else { named(r, widget) };
                self.text_input_active |= r.has_focus()
                    || (r.lost_focus()
                        && ui.input(|i| {
                            i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Escape)
                        }));
                if r.changed() && !sizing {
                    self.edits
                        .entry(id.clone())
                        .or_insert_with(|| TextEdits::new(owner))
                        .push(&text);
                }
                if !sizing && (r.changed() || restore_draft) {
                    // Preserve native edit-before-submit/cancel ordering when
                    // a single input pass contains both text and a key.
                    events.push(Intent::set(id, json!(text)));
                }
                if widget.properties["cancel_on_escape"] == true
                    && (r.has_focus() || r.lost_focus())
                    && ui.input(|i| i.key_pressed(egui::Key::Escape))
                {
                    r.surrender_focus();
                    events.push(Intent {
                        id: id.clone(),
                        action: "cancel".into(),
                        value: Value::Null,
                    });
                } else if (submit_on_enter && r.has_focus())
                    || (!submit_chord
                        && r.lost_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                    || (r.has_focus()
                        && widget.properties["submit_chord"] == "Ctrl+Enter"
                        && ui.input(|i| i.key_pressed(egui::Key::Enter) && i.modifiers.command))
                {
                    let value = if !sizing
                        && (submit_on_enter
                            || (widget.kind == "editor"
                                && widget.properties["submit_chord"] == "Ctrl+Enter"
                                && submit_replies.is_some()))
                    {
                        let state = egui::TextEdit::load_state(ui.ctx(), r.id);
                        let value = self
                            .edits
                            .entry(id.clone())
                            .or_insert_with(|| TextEdits::new(owner))
                            .submit(&text, state.as_ref(), submit_replies.is_some());
                        if let Some(mut state) = state {
                            state
                                .cursor
                                .set_char_range(Some(CCursorRange::one(CCursor::new(0))));
                            state.clear_undoer();
                            state.store(ui.ctx(), r.id);
                        }
                        ui.ctx().request_repaint();
                        value
                    } else {
                        json!(text)
                    };
                    events.push(Intent {
                        id: id.clone(),
                        action: "submit".into(),
                        value,
                    });
                } else if r.lost_focus() && widget.properties["notify_blur"] == true {
                    events.push(Intent {
                        id: id.clone(),
                        action: "blur".into(),
                        value: json!(text),
                    });
                }
                r
            }
            "checkbox" | "toggle" => {
                let mut checked = value.as_bool().unwrap_or(false);
                let r = if widget.kind == "checkbox" {
                    ui.add(toolkit::toggle::Checkbox::new(
                        &mut checked,
                        widget.text("text"),
                    ))
                } else {
                    if widget.properties["style"] == "gold" {
                        ui.add_enabled(
                            widget.properties["enabled"] != false,
                            toolkit::toggle::Toggle::new(&mut checked, widget.text("text")),
                        )
                    } else if widget.properties["style"] == "selectable" {
                        let response = toolkit::selectable(ui, checked, widget.text("text"));
                        if toolkit::toggle::flipped(&response) {
                            checked = !checked;
                        }
                        response
                    } else {
                        ui.add(toolkit::toggle::Switch::new(
                            &mut checked,
                            widget.text("text"),
                        ))
                    }
                };
                if checked != value.as_bool().unwrap_or(false) {
                    changed = Some(json!(checked));
                }
                r
            }
            "radio" | "tabs" => {
                let response = ui
                    .horizontal(|ui| {
                        for option in widget.choices() {
                            let r = if widget.kind == "radio" {
                                toolkit::toggle::radio(ui, value == option, option)
                            } else {
                                toolkit::tabs::page_tab(
                                    ui,
                                    value == option,
                                    widget.properties["labels"][option]
                                        .as_str()
                                        .unwrap_or(option),
                                )
                            };
                            self.remember(ui, &format!("{id}.{option}"), &r);
                            if r.clicked() {
                                changed = Some(json!(option));
                            }
                        }
                    })
                    .response;
                if widget.kind == "tabs"
                    && widget.properties["pages"].is_object()
                    && let Some(page) = widget.properties["pages"][value.as_str().unwrap_or("")]
                        .as_str()
                        .filter(|s| !s.is_empty())
                {
                    toolkit::scene_motion::content(
                        ui,
                        egui::Id::unique((id, "tab-motion")),
                        value.as_str().unwrap_or(""),
                        |ui| ui.small(page),
                    );
                }
                response
            }
            "slider" | "number" | "split" => {
                let mut number = value.as_f64().unwrap_or(50.0);
                let r = if widget.kind == "number" {
                    let range = widget.number_range().expect("validated number bounds");
                    let step = widget.properties["step"].as_f64().unwrap_or(0.0);
                    ui.add(toolkit::field::ValueField::new(&mut number, range).step(step))
                        .accessible_name(&widget.label)
                } else if widget.kind == "split" {
                    let (rect, r) = ui.allocate_exact_size(
                        Vec2::new(
                            ui.available_width(),
                            toolkit::chrome::Chrome::of(ui.ctx()).style.control_small as f32,
                        ),
                        Sense::drag(),
                    );
                    if r.dragged()
                        && let Some(pos) = r.interact_pointer_pos()
                    {
                        number =
                            ((pos.x - rect.left()) / rect.width() * 100.0).clamp(0.0, 100.0) as f64;
                    }
                    let x = rect.left() + rect.width() * number as f32 / 100.0;
                    ui.painter().rect_filled(
                        rect,
                        toolkit::chrome::Chrome::of(ui.ctx()).style.control_radius,
                        Color32::from_rgb(35, 56, 78),
                    );
                    ui.painter().rect_filled(
                        Rect::from_min_max(egui::pos2(x, rect.top()), rect.max),
                        toolkit::chrome::Chrome::of(ui.ctx()).style.control_radius,
                        Color32::from_rgb(66, 46, 70),
                    );
                    ui.painter()
                        .vline(x, rect.y_range(), (3.0, Color32::LIGHT_BLUE));
                    r
                } else {
                    let range = widget.number_range().expect("validated slider bounds");
                    let percentage = range == (0.0..=100.0);
                    ui.horizontal(|ui| {
                        let mut slider = toolkit::slider::Slider::new(&mut number, range.clone())
                            .width(ui.spacing().slider_width)
                            .label(&widget.label);
                        let step = widget.properties["step"].as_f64().unwrap_or(0.0);
                        if step > 0.0 {
                            slider = slider.snap(step);
                        }
                        let mut response = ui.add(slider);
                        let field = toolkit::field::ValueField::new(&mut number, range.clone());
                        let field = ui.add(if percentage { field.unit("%") } else { field });
                        if field.changed() {
                            if step > 0.0 && number > *range.start() && number < *range.end() {
                                number = (*range.start()
                                    + ((number - range.start()) / step).round() * step)
                                    .clamp(*range.start(), *range.end());
                            }
                            response.mark_changed();
                        }
                        response
                    })
                    .inner
                };
                if r.changed() || r.dragged() {
                    changed = Some(json!(number));
                }
                r
            }
            "progress" => toolkit::progress::show(
                ui,
                value.as_f64().unwrap_or(50.0) as f32 / 100.0,
                None,
                true,
            ),
            "combo" if widget.properties["native"] == true => {
                let ids = widget.choices();
                let labels = ids
                    .iter()
                    .map(|id| {
                        widget.properties["choice_labels"][*id]
                            .as_str()
                            .unwrap_or(id)
                            .to_string()
                    })
                    .collect::<Vec<_>>();
                let mut at = ids
                    .iter()
                    .position(|id| *id == value.as_str().unwrap_or(""))
                    .unwrap_or(0);
                let response =
                    toolkit::combo::show(ui, id, &mut at, &labels, Some(widget.combo_width(ui)))
                        .accessible_name(&widget.label);
                if response.changed() {
                    changed = Some(json!(ids[at]));
                }
                response
            }
            "swatches" => {
                ui.horizontal(|ui| {
                    use egui::emath::GuiRounding;
                    // Native allocations round each item. Round this nested
                    // row's spacing too, including its trailing inset.
                    ui.spacing_mut().item_spacing = ui.spacing().item_spacing.round_ui();
                    for item in widget.properties["items"].as_array().unwrap() {
                        let selected = item["colour"] == *value;
                        let (rect, response) =
                            ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::click());
                        let name = item["label"].as_str().unwrap();
                        response.widget_info(|| {
                            egui::WidgetInfo::selected(
                                egui::Role::Button,
                                ui.is_enabled() && widget.properties["read_only"] != true,
                                selected,
                                name,
                            )
                        });
                        let c = item["colour"].as_array().unwrap();
                        ui.painter().rect_filled(
                            rect.shrink(2.0),
                            2.0,
                            egui::Color32::from_rgba_unmultiplied(
                                c[0].as_u64().unwrap() as u8,
                                c[1].as_u64().unwrap() as u8,
                                c[2].as_u64().unwrap() as u8,
                                c[3].as_u64().unwrap() as u8,
                            ),
                        );
                        let outline = if selected {
                            egui::Stroke::new(2.0, ui.visuals().selection.stroke.color)
                        } else {
                            ui.visuals().widgets.inactive.bg_stroke
                        };
                        ui.painter()
                            .rect_stroke(rect, 3.0, outline, egui::StrokeKind::Inside);
                        self.geometry
                            .insert(format!("{id}.{}", item["id"].as_str().unwrap()), rect);
                        if response.with_tooltip(name).clicked()
                            && widget.properties["read_only"] != true
                        {
                            events.push(Intent {
                                id: id.into(),
                                action: "select".into(),
                                value: item["id"].clone(),
                            });
                        }
                    }
                    // The enclosing native control contributes the final
                    // item gap; retain the six-point trailing ink inset once.
                    ui.add_space(
                        toolkit::chrome::Chrome::of(ui.ctx()).style.space_snug as f32
                            - ui.spacing().item_spacing.x,
                    );
                })
                .response
            }
            "combo" => {
                let choices = widget.choices();
                let mut selected = choices
                    .iter()
                    .position(|option| value == *option)
                    .unwrap_or(0);
                let width = widget.properties["width"].as_f64().map(|v| v as f32);
                let r = toolkit::combo::show_control(ui, id, &mut selected, &choices, width);
                let r = named(r, widget);
                if r.changed() {
                    changed = choices.get(selected).map(|v| json!(v));
                }
                r
            }
            "list" | "table" | "tree" => {
                use toolkit::collection;
                let metrics = collection::metrics(ui);
                let row_height = collection::height(ui, metrics);
                let source = widget.text("dataset");
                let row_motion =
                    toolkit::scene_motion::state(ui.ctx(), egui::Id::unique((id, "row-motion")));
                let mut row_motion = row_motion.lock().unwrap();
                row_motion.begin(ui);
                let data = model["datasets"][source]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let row_keys = row_motion_keys(
                    data,
                    whole(&widget.properties["key_column"]).and_then(|n| usize::try_from(n).ok()),
                );
                let present_keys = row_keys
                    .iter()
                    .map(String::as_str)
                    .collect::<std::collections::HashSet<_>>();
                if widget.kind == "table" {
                    let reversed = model["sorted"][id].as_bool().unwrap_or(false);
                    let (header_id, rect) =
                        ui.allocate_space(Vec2::new(ui.available_width(), row_height));
                    let split = rect.right() - rect.width() / 3.0;
                    let mut left = rect;
                    left.max.x = split;
                    let mut right = rect;
                    right.min.x = split;
                    let headers = [
                        ui.interact(left, header_id.with(0), Sense::click()),
                        ui.interact(right, header_id.with(1), Sense::click()),
                    ];
                    // Resolve focus transfers before either cell paints.
                    for (header, key) in headers.iter().zip(["sort", "sort.size"]) {
                        self.remember(ui, &format!("{id}.{key}"), header);
                    }
                    for (column, header) in headers.into_iter().enumerate() {
                        let label = widget.properties["columns"][column].as_str().unwrap_or("");
                        header.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label)
                        });
                        collection::header(
                            ui,
                            &header,
                            label,
                            column == 1,
                            (column == 0).then_some(reversed),
                            metrics,
                        );
                        if toolkit::toggle::flipped(&header) {
                            events.push(Intent {
                                id: id.clone(),
                                action: "sort".into(),
                                value: json!(!reversed),
                            });
                        }
                    }
                }
                let expanded = model["expanded"][id].as_bool().unwrap_or(true);
                if widget.kind == "tree" {
                    let (rect, header) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width(), row_height),
                        Sense::click(),
                    );
                    let label = widget.text("parent");
                    header.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label)
                    });
                    collection::row_surface(ui, rect, false, header.hovered());
                    let ink = collection::row_ink(ui, false, false);
                    let mut content = rect.shrink2(Vec2::new(metrics.pad, 0.0));
                    let disclosure = egui::Rect::from_center_size(
                        content.left_center() + Vec2::new(metrics.icon / 2.0, 0.0),
                        Vec2::splat(metrics.icon),
                    );
                    collection::disclosure(ui, disclosure, expanded, ink);
                    content.min.x = disclosure.right().min(content.right());
                    let content = collection::leading_icon(
                        ui,
                        content,
                        widget.text("parent_icon"),
                        metrics,
                        ink,
                    );
                    collection::label(
                        ui,
                        content,
                        label,
                        collection::font(ui, metrics.body),
                        ink,
                        false,
                    );
                    if header.has_focus() {
                        collection::row_focus(ui, rect);
                    }
                    self.remember(ui, &format!("{id}.expand"), &header);
                    if toolkit::toggle::flipped(&header) {
                        events.push(Intent {
                            id: id.clone(),
                            action: "expand".into(),
                            value: json!(!expanded),
                        });
                    }
                }
                let spacing = ui.spacing().item_spacing.y;
                ui.spacing_mut().item_spacing.y = 0.0;
                let area = egui::ScrollArea::vertical()
                    .id_salt(id)
                    .max_height(2.0 * row_height)
                    .auto_shrink([false, false])
                    .show_rows(
                        ui,
                        row_height,
                        if widget.kind == "tree" && !expanded {
                            0
                        } else {
                            data.len()
                        },
                        |ui, range| {
                            for row in range {
                                let row = if widget.kind == "table" && model["sorted"][id] == true {
                                    data.len() - 1 - row
                                } else {
                                    row
                                };
                                let cells = &data[row];
                                let name = cells[0].as_str().unwrap_or("");
                                let capture = row_motion.capture(
                                    ui,
                                    &row_keys[row],
                                    None,
                                    Some(&json!("fade")),
                                    Some(&json!("fade")),
                                    widget.kind == "list" && ui.style().animation_time != 0.0,
                                );
                                let (rect, r) = ui.allocate_exact_size(
                                    Vec2::new(ui.available_width(), row_height),
                                    Sense::click(),
                                );
                                let selected = whole(value) == Some(row as u64);
                                r.widget_info(|| {
                                    egui::WidgetInfo::selected(
                                        egui::Role::Button,
                                        ui.is_enabled(),
                                        selected,
                                        name,
                                    )
                                });
                                collection::row_surface(ui, rect, selected, r.hovered());
                                let ink = collection::row_ink(ui, selected, false);
                                let mut content = rect.shrink2(Vec2::new(metrics.pad, 0.0));
                                if widget.kind == "tree" {
                                    content.min.x =
                                        (content.left() + metrics.icon).min(content.right());
                                }
                                let name_end = if widget.kind == "table" {
                                    (rect.right() - rect.width() / 3.0).max(content.left())
                                } else {
                                    content.right()
                                };
                                let mut label = content;
                                label.max.x = name_end;
                                let label = collection::leading_icon(
                                    ui,
                                    label,
                                    widget.text("row_icon"),
                                    metrics,
                                    ink,
                                );
                                collection::label(
                                    ui,
                                    label,
                                    name,
                                    collection::font(ui, metrics.body),
                                    ink,
                                    false,
                                );
                                if widget.kind == "table" {
                                    content.min.x = (name_end + metrics.gap).min(content.right());
                                    collection::label(
                                        ui,
                                        content,
                                        cells[1].as_str().unwrap_or(""),
                                        collection::font(ui, metrics.caption),
                                        collection::row_ink(ui, selected, true),
                                        true,
                                    );
                                }
                                if r.has_focus() {
                                    collection::row_focus(ui, rect);
                                }
                                row_motion.painted(ui, capture, r.rect);
                                self.remember(ui, &format!("{id}.{row}"), &r);
                                if r.clicked() {
                                    changed = Some(json!(row));
                                }
                                if r.double_clicked() {
                                    events.push(Intent {
                                        id: id.clone(),
                                        action: "activate".into(),
                                        value: json!(row),
                                    });
                                }
                                let label = widget.text("context_action");
                                if !label.is_empty() {
                                    use toolkit::menu::{self, Entry, Row};
                                    let entries =
                                        [Entry::Row(Row::command("choose", label, None, true))];
                                    if menu::context(ui, &r, &entries).is_some() {
                                        changed = Some(json!(row));
                                    }
                                    for (_, rect) in menu::context_rows(ui.ctx(), r.id) {
                                        self.geometry.insert(format!("{id}.{row}.choose"), rect);
                                    }
                                }
                            }
                        },
                    );
                if data.is_empty() {
                    collection::empty(ui, area.inner_rect, "No items", metrics);
                }
                ui.spacing_mut().item_spacing.y = spacing;
                row_motion.keep_unseen(|key| present_keys.contains(key));
                row_motion.end(ui);
                ui.interact(area.inner_rect, ui.scope_id().with(id), Sense::hover())
            }
            "collapse" => {
                let mut open = value.as_bool().unwrap_or(false);
                let r = ui.selectable_label(
                    open,
                    format!("{} {}", if open { "v" } else { ">" }, widget.text("text")),
                );
                if open {
                    ui.small(widget.text("body"));
                }
                if toolkit::toggle::flipped(&r) {
                    open = !open;
                    changed = Some(json!(open));
                }
                r
            }
            "menu" => {
                let label = format!("{} · {}", widget.text("text"), value.as_str().unwrap_or(""));
                let button = ui.add(toolkit::button::PushButton::secondary(&label));
                toolkit::menu::button_popup(ui, &button).show(|ui| {
                    for option in widget.choices() {
                        let r = icon_button(
                            ui,
                            widget.properties["choice_icons"][option]
                                .as_str()
                                .unwrap_or(""),
                            option,
                            false,
                        );
                        self.remember(ui, &format!("{id}.{option}"), &r);
                        if r.clicked() {
                            changed = Some(json!(option));
                            ui.close();
                        }
                    }
                });
                button
            }
            "dialog" => {
                let r = ui.add(toolkit::button::PushButton::secondary(widget.text("text")));
                if r.clicked() {
                    changed = Some(json!(true));
                }
                if value.as_bool() == Some(true) {
                    use toolkit::dialog::{Choice, Dialog, Role};
                    let choices = [("Accept", Role::Default), ("Cancel", Role::Cancel)];
                    let shown = Dialog::new(Id::unique(id), widget.text("title"))
                        .enabled(ui.is_enabled())
                        .buttons(choices.map(|(name, role)| Choice::new(name, role)).into())
                        .show(ui.ctx(), |ui| ui.label(widget.text("body")));
                    for (at, rect) in shown.buttons {
                        self.geometry
                            .insert(format!("{id}.{}", choices[at].0), rect);
                    }
                    for (at, button) in shown.button_ids {
                        if self.focus.as_ref() == Some(&format!("{id}.{}", choices[at].0)) {
                            ui.memory_mut(|m| m.request_focus(button));
                            self.focus = None;
                        }
                    }
                    if let Some(at) = shown.chosen {
                        events.push(Intent {
                            id: id.clone(),
                            action: choices[at].0.to_lowercase(),
                            value: Value::Null,
                        });
                    }
                }
                r
            }
            "colour" => {
                let mut rgb = [0u8; 3];
                for (i, c) in rgb.iter_mut().enumerate() {
                    *c = whole(&value[i]).unwrap_or(0) as u8;
                }
                let r = ui.color_edit_button_srgb(&mut rgb);
                if r.changed() {
                    changed = Some(json!(rgb));
                }
                r
            }
            "canvas" => {
                let (rect, r) = ui.allocate_exact_size(
                    Vec2::new(
                        ui.available_width(),
                        toolkit::chrome::Chrome::of(ui.ctx()).style.control_small as f32,
                    ),
                    Sense::click_and_drag(),
                );
                ui.painter().rect_filled(
                    rect,
                    toolkit::chrome::Chrome::of(ui.ctx()).style.control_radius,
                    Color32::from_rgb(32, 48, 64),
                );
                for shape in widget.properties["shapes"].as_array().into_iter().flatten() {
                    let point = |v: &Value| {
                        rect.min
                            + Vec2::new(
                                v[0].as_f64().unwrap_or(0.0) as f32 * rect.width(),
                                v[1].as_f64().unwrap_or(0.0) as f32 * rect.height(),
                            )
                    };
                    if shape["kind"] == "line" {
                        ui.painter().line_segment(
                            [point(&shape["from"]), point(&shape["to"])],
                            (2.0, Color32::LIGHT_BLUE),
                        );
                    }
                    if shape["kind"] == "circle" {
                        ui.painter().circle_filled(
                            point(&shape["at"]),
                            shape["radius"].as_f64().unwrap_or(1.0) as f32,
                            Color32::GOLD,
                        );
                    }
                }
                if r.clicked() {
                    events.push(Intent {
                        id: id.clone(),
                        action: "activate".into(),
                        value: Value::Null,
                    });
                }
                r
            }
            "link" => {
                let r = ui.link(widget.text("text"));
                if r.clicked() {
                    events.push(Intent {
                        id: id.clone(),
                        action: "activate".into(),
                        value: Value::Null,
                    });
                }
                r
            }
            "tooltip" => ui
                .label(value.as_str().unwrap_or("Hover for help"))
                .with_tooltip(widget.text("body")),
            "separator" => {
                let r = if widget.properties["style"] == "hairline" {
                    let rect = toolkit::bars::hairline(ui);
                    ui.interact(rect, ui.scope_id().with(id), Sense::hover())
                } else {
                    ui.separator()
                };
                if let Some(text) = value.as_str().filter(|s| !s.is_empty()) {
                    ui.small(text);
                }
                r
            }
            "icon" => {
                let icon = crate::icons::Icon::from_name(value["name"].as_str().unwrap_or(""));
                if let Some(icon) = icon {
                    let rgb = &value["colour"];
                    let tint = Color32::from_rgb(
                        whole(&rgb[0]).unwrap_or(0) as u8,
                        whole(&rgb[1]).unwrap_or(0) as u8,
                        whole(&rgb[2]).unwrap_or(0) as u8,
                    );
                    let r = crate::icons::button(
                        ui,
                        icon,
                        widget.text("text"),
                        whole(&value["size"]).unwrap_or(24) as f32,
                        Some(tint),
                        value["enabled"] == true,
                        value["selected"] == true,
                    );
                    if r.clicked() {
                        events.push(Intent {
                            id: id.clone(),
                            action: "activate".into(),
                            value: value["name"].clone(),
                        });
                    }
                    r.with_tooltip(value["name"].as_str().unwrap_or(""))
                } else {
                    ui.colored_label(Color32::RED, "Unknown icon")
                }
            }
            "toolbar" => {
                ui.horizontal_wrapped(|ui| {
                    for item in widget.properties["items"].as_array().into_iter().flatten() {
                        if let Some(icon) = item["icon"]
                            .as_str()
                            .and_then(crate::icons::Icon::from_name)
                        {
                            let r = crate::icons::button_in_wrapped_row(
                                ui,
                                icon,
                                item["text"].as_str().unwrap_or(""),
                                16.0,
                                item["enabled"] == true,
                                value == &item["id"],
                            );
                            self.remember(
                                ui,
                                &format!("{id}.{}", item["id"].as_str().unwrap_or("")),
                                &r,
                            );
                            if r.clicked() {
                                events.push(Intent {
                                    id: id.clone(),
                                    action: "activate".into(),
                                    value: item["id"].clone(),
                                });
                            }
                        }
                    }
                })
                .response
            }
            _ => ui.colored_label(Color32::RED, "Unsupported widget"),
        };
        self.remember(ui, id, &response);
        if !ui.is_sizing_pass()
            && matches!(widget.kind.as_str(), "field" | "multiline" | "editor")
            && ui.memory(|memory| memory.has_focus(response.id))
        {
            self.focused_text = Some((id.clone(), response.id));
        }
        if let Some(value) = changed {
            events.push(Intent::set(id, value));
        }
    }
}

fn reset_text_edit(ui: &egui::Ui, id: Id, text: &str) {
    let mut state = egui::text_edit::TextEditState::default();
    state
        .cursor
        .set_char_range(Some(CCursorRange::one(CCursor::new(text.chars().count()))));
    state.store(ui.ctx(), id);
    ui.data_mut(|data| data.remove::<EditorEnter>(id.with("editor-enter")));
    if ui.memory(|memory| memory.has_focus(id)) {
        ui.memory_mut(|memory| memory.interrupt_ime());
        ui.input_mut(|input| {
            input
                .events
                .retain(|event| !matches!(event, egui::Event::Ime(_)))
        });
    }
}

fn icon_button(ui: &mut egui::Ui, name: &str, text: &str, selected: bool) -> egui::Response {
    if let Some(icon) = crate::icons::Icon::from_name(name) {
        crate::icons::button(ui, icon, text, 16.0, None, true, selected)
    } else {
        ui.add(egui::Button::new(text).selected(selected))
    }
}

fn label_text(ui: &egui::Ui, widget: &Widget, value: &Value) -> egui::RichText {
    let mut text = egui::RichText::new(value.as_str().unwrap_or_default());
    if widget.properties["role"] == "heading" {
        text = text.heading();
    }
    if widget.properties["role"] == "status" || widget.properties["small"] == true {
        text = text.small();
    }
    if widget.properties["small"] == true {
        text = text.small();
    }
    if widget.properties["role"] == "heading" {
        text = text.text_style(egui::TextStyle::Heading);
    }
    if widget.properties["role"] == "title" {
        text = text.font(crate::fonts::emphasis(
            ui.ctx(),
            egui::FontId::proportional(crate::window_frame::Metrics::of(ui.ctx()).title_size),
        ));
    }
    // An authored size is in points at text scale 1. The installed text
    // scale (the app's override, else the desktop's) applies to it exactly as
    // it does to the role sizes, or fixed-size text ignores accessibility.
    let authored_size = widget.properties["size"]
        .as_f64()
        .map(|s| s as f32 * toolkit::ui_scale::of(ui.ctx()).text_scale as f32);
    if let Some(size) = authored_size {
        text = text.size(size);
    }
    if widget.properties["bold"] == true && widget.properties["mono"] == true {
        // Monospace keeps its family; the heading face is proportional.
        text = text.strong();
    } else if widget.properties["bold"] == true {
        let size = authored_size.unwrap_or_else(|| egui::TextStyle::Body.resolve(ui.style()).size);
        text = text
            .font(toolkit::fonts::bound(
                ui.ctx(),
                toolkit::fonts::heading(size),
            ))
            .strong();
    }
    if widget.properties["emphasis"] == true {
        let font = egui::TextStyle::Body.resolve(ui.style());
        text = text.font(crate::fonts::emphasis(ui.ctx(), font));
    }
    if widget.properties["weak"] == true {
        text = text.weak();
    }
    if widget.properties["tone"] == "warning" {
        text = text.color(ui.visuals().warn_fg_color);
    }
    let palette = toolkit::chrome::Chrome::of(ui.ctx()).palette;
    match widget.properties["tone"].as_str() {
        Some("accent") => text = text.color(palette.accent),
        Some("danger") => text = text.color(palette.danger),
        Some("dim") => text = text.color(palette.text_dim),
        _ => {}
    }
    if widget.properties["error"] == true {
        text = text.color(ui.visuals().error_fg_color);
    }
    if widget.properties["mono"] == true {
        text = text.monospace();
    }
    if let Some(colour) = widget.properties["colour"]
        .as_array()
        .filter(|c| c.len() == 4)
    {
        text = text.color(Color32::from_rgba_unmultiplied(
            whole(&colour[0]).unwrap_or(255) as u8,
            whole(&colour[1]).unwrap_or(255) as u8,
            whole(&colour[2]).unwrap_or(255) as u8,
            whole(&colour[3]).unwrap_or(255) as u8,
        ));
    }
    text
}

/// The width a gold command bar draws `item` at: a divider, an icon button, or
/// a push button around its label.
fn command_width(ui: &egui::Ui, chrome: &toolkit::chrome::Chrome, item: &Value) -> f32 {
    if item["separator"] == true {
        return chrome.style.divider_slot as f32;
    }
    if item["icon"].is_string() && item["primary"] != true {
        return chrome.style.control as f32;
    }
    toolkit::button::PushButton::secondary(item["label"].as_str().unwrap_or("")).width(ui)
}

#[test]
fn gold_bar_minimum_matches_a_full_model_with_only_standard_actions() {
    let mut bar = Widget::new("bar", "command-bar", "", json!([]));
    bar.properties = json!({"style":"gold"});
    let model = json!({"values":{
        "bar":[{"id":"custom"},{"id":"help.keys","label":"Keys"},{"id":"view.mode.dark","enabled":false}],
        "other":"unrelated text"
    }});
    egui::Context::default()
        .run_ui(Default::default(), |ui| {
            let minimum = bar.minimum_width(ui, &model).unwrap();
            assert!(minimum > 0.0 && minimum < bar.intrinsic_width(ui, &model).unwrap());
            let mut previous = model.clone();
            previous["values"]["bar"].as_array_mut().unwrap().remove(0);
            assert_eq!(minimum, bar.intrinsic_width(ui, &previous).unwrap());
        })
        .drop_without_applying_deltas();
}

#[cfg(test)]
#[path = "row_motion_tests.rs"]
mod row_motion_tests;

#[cfg(test)]
mod page_key_tests {
    use super::*;

    #[test]
    fn multiline_page_keys_move_or_extend_in_character_indices() {
        let range = CCursorRange::two(CCursor::new(2), CCursor::new(1));
        for (text, key, shift, expected) in [
            ("first\nlast", egui::Key::PageUp, false, (0, 0)),
            ("first\nlast", egui::Key::PageDown, false, (10, 10)),
            ("first\nlast", egui::Key::PageDown, true, (10, 2)),
            ("", egui::Key::PageDown, false, (0, 0)),
            ("é\nλ", egui::Key::PageDown, false, (3, 3)),
        ] {
            let next = page_key_range(range, text, key, shift).unwrap();
            assert_eq!((next.primary.index.0, next.secondary.index.0), expected);
        }
    }
}

#[cfg(test)]
mod unit_slider_tests {
    use super::*;
    #[test]
    fn unit_slider_admission_matches_its_native_range() {
        let definition = json!({"id":"tint","kind":"slider","label":"Tint","initial":0,"properties":{"min":0,"max":1,"step":0.01}});
        let widget = Widget::decode(&definition).unwrap();
        assert_eq!(widget.number_range().unwrap(), 0.0..=1.0);
        for value in [0.0, 0.55, 1.0] {
            assert!(widget.admit(&json!({}), "set", &json!(value)).is_ok());
        }
        for value in [-0.01, 1.01] {
            assert!(widget.admit(&json!({}), "set", &json!(value)).is_err());
        }
        for properties in [
            json!({"max":"1"}),
            json!({"min":1,"max":0}),
            json!({"step":-1}),
        ] {
            let mut bad = definition.clone();
            bad["properties"] = properties;
            assert!(Widget::decode(&bad).is_err());
        }
    }
    #[test]
    fn number_admission_follows_its_own_bounds() {
        let definition = |properties| json!({"id":"port","kind":"number","label":"Port","initial":50,"properties":properties});
        let plain = Widget::decode(&definition(json!({}))).unwrap();
        assert!(plain.admit(&json!({}), "set", &json!(100)).is_ok());
        assert!(plain.admit(&json!({}), "set", &json!(101)).is_err());
        let port = Widget::decode(&definition(json!({"min":1,"max":65535,"step":1}))).unwrap();
        for value in [1, 8080, 65535] {
            assert!(port.admit(&json!({}), "set", &json!(value)).is_ok());
        }
        for value in [0, 65536] {
            assert!(port.admit(&json!({}), "set", &json!(value)).is_err());
        }
        for (properties, reason) in [
            (
                json!({"max":"9"}),
                "number port: max must be a finite number",
            ),
            (
                json!({"min":60,"max":50}),
                "number port: min must be below max",
            ),
        ] {
            let error = Widget::decode(&definition(properties)).unwrap_err();
            assert!(error.contains(reason), "{error}");
        }
    }
}
