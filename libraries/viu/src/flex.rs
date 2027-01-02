// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Mix Scenes laid out as flexbox with taffy, the engine Quoin lays its
//! scenes out with. Every drawn node gets one rectangle here; the painter
//! draws and hit-tests at exactly that rectangle and `shell.scene.layout`
//! reports it, so what is measured is what is drawn.
//!
//! The mapping from scene ports to flexbox, written down because CSS
//! defaults alone are not Quoin's:
//!
//! - `row` / `column` are flex containers along x / y. `gap` is the main-axis
//!   gap (`column_gap` in a row, `row_gap` in a column, overriding it);
//!   `padding` and `padding_*` pad; `justify` is justify-content
//!   (`between`/`around`/`evenly`, with their `space_*` spellings); `align` is
//!   align-items and defaults to `start`, not CSS's `stretch`.
//!   A row with `wrap: true` wraps at its available width, with `row_gap`
//!   (or `gap`) between lines. A grid uses equal fractional tracks, either
//!   a numeric `columns` count or auto-fill at `min_column_width`.
//! - `fill`, `grow: n` and an unsized `spacer` grow along the parent's main
//!   axis from a zero basis (`grow` is the share). A `width`/`height` of
//!   `"fill"` grows on the main axis and stretches on the cross axis.
//! - Numbers are fixed sizes; `min_*`/`max_*` bound them, and equal bounds
//!   fix the size. `square` (or a width of `"height"`/`"square"`) makes the
//!   width the height. A fixed-height row centring its content without a
//!   width is at least square, so a compact cell keeps a square hit target.
//! - A fixed-height container keeps its children's intrinsic height and
//!   gives up vertical padding to fit, as Quoin does.
//! - Leaves are measured: `text` with the installed fonts (one line; `elide`
//!   lets it shrink below its width, the painter elides the end),
//!   `button` as its label plus padding, `field` as a line plus padding and
//!   160 wide unless sized, `toggle` as a switch plus its label, `image` at
//!   its `w` x `h` (16 by default), a sized `spacer` at its size.
//! - A vertical `list` is a column of `row_height` cells, `max_rows` (8)
//!   tall unless sized, scrolling past that; a horizontal list is a row of
//!   cells that shrink when the row is crowded (an `elide` text in them
//!   gives up its width), each down to its instance's floor: an explicit
//!   `min_width` or a fixed width keeps its width. Each cell holds one
//!   instance of the row template.
//!   With `row_fit: true`, vertical `scroll: false` lists instead measure
//!   their cells at the available width, with `row_height` as a minimum.
//! - Hidden nodes and their subtrees are left out (reported hidden, zero
//!   size). The panel supplies its recovered glyphs.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Weak};

use egui::{FontFamily, FontId, Pos2, Rect, Vec2, pos2, vec2};
// taffy's prelude also names a Rect; ours is egui's.
use scene::{Node, ResolvedScene};
use serde_json::Value;
use taffy::prelude::{
    AlignContent, AlignItems, AlignSelf, Dimension, Display, FlexDirection, FlexWrap,
    JustifyContent, LengthPercentageAuto, NodeId, RepetitionCount, Size, Style, TaffyTree, fr,
    length, minmax, repeat, zero,
};
use taffy::{AvailableSpace, LayoutInput, LayoutOutput, Overflow};

use toolkit::button::{ButtonLayout, SceneButton};

use crate::templates::{PreparedLists, children, rows, text as port_text};

pub mod text;

pub fn number(node: &Node, port: &str) -> Option<f32> {
    node.ports.get(port).and_then(Value::as_f64).map(|v| {
        let n = v as f32;
        match port {
            "letter_spacing" => n.clamp(-100., 4096.),
            "padding" | "padding_x" | "padding_y" | "padding_top" | "padding_right"
            | "padding_bottom" | "padding_left" | "outline_width" | "size" => n.clamp(0., 1e6),
            _ => n,
        }
    })
}

pub fn flag(node: &Node, port: &str) -> bool {
    node.ports
        .get(port)
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

pub fn field_rows(node: &Node) -> Option<usize> {
    crate::field::Field::read(|key| node.ports.get(key)).layout_rows()
}

/// The vertical list's intrinsic viewport: gaps occur only between rows.
pub fn list_height(node: &Node, fixed_height: f32) -> f32 {
    let count = rows(node).len();
    let shown = if list_scrolls(node) {
        count.min(number(node, "max_rows").unwrap_or(8.0) as usize)
    } else {
        count
    };
    shown as f32 * fixed_height
        + shown.saturating_sub(1) as f32 * number(node, "gap").unwrap_or(0.0)
}

use crate::list_cells::{Cells, Flow, Viewport, scrolls as list_scrolls};

/// Where a node's ports are read from: the document, or one list row's
/// instantiated template.
#[derive(Clone, Copy)]
enum Nodes<'a> {
    Tree(&'a ResolvedScene),
    Row(&'a BTreeMap<String, Node>),
}

impl<'a> Nodes<'a> {
    fn get(self, id: &str) -> Option<&'a Node> {
        match self {
            Nodes::Tree(tree) => tree.nodes.get(id),
            Nodes::Row(nodes) => nodes.get(id),
        }
    }
}

/// The font a scene text draws in: the session's body or display face,
/// or the independent mono face.
pub fn font(size: f32, mono: bool, bold: bool) -> FontId {
    let family = if mono {
        FontFamily::Monospace
    } else if bold {
        FontFamily::Name(toolkit::fonts::HEADING.into())
    } else {
        FontFamily::Proportional
    };
    FontId::new(size, family)
}

/// How a resolved picture affects a document node.
pub enum Picture {
    Draw,
    Omit,
    Replace(&'static str),
}

/// Text metrics a layout is measured with: the scene's ui and mono styles.
#[derive(Clone, Copy, Debug)]
pub struct TextStyles {
    pub ui: TextStyle,
    pub mono: TextStyle,
}

#[derive(Clone, Copy, Debug)]
pub struct TextStyle {
    pub size: f32,
    pub line_height: Option<f32>,
    /// Scale authored scene sizes by the same choices as the default size.
    pub scale: f32,
}

impl TextStyle {
    pub fn node_size(&self, node: &Node) -> f32 {
        if flag(node, "__design_size") {
            number(node, "size").unwrap_or(self.size)
        } else {
            self.size(number(node, "size"))
        }
    }
    pub fn size(&self, authored: Option<f32>) -> f32 {
        authored.map_or(self.size, |size| size * self.scale)
    }

    pub fn line(&self, size: f32) -> f32 {
        self.line_height.unwrap_or(size * 1.2)
    }
}

impl TextStyles {
    pub fn line(&self, mono: bool, size: f32) -> f32 {
        if mono { self.mono } else { self.ui }.line(size)
    }
}

#[derive(Clone, Copy)]
pub struct Measurer<'a>(pub &'a egui::Context, pub &'a text::Text);

impl Measurer<'_> {
    fn text(self, text: &str, size: f32, mono: bool, bold: bool) -> Vec2 {
        let font = font(size, mono, bold);
        self.1
            .layout(self.0, text, font, egui::Color32::WHITE, f32::INFINITY)
            .size()
    }

    pub fn button(self, button: &SceneButton, width: f32) -> ButtonLayout {
        button.measure(self.0, width, self.1.atlas(self.0), |label, font, width| {
            self.1
                .layout(self.0, label, font, egui::Color32::PLACEHOLDER, width)
        })
    }
}

/// Where a node's ports live: the document, or one list row's instance.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    Tree,
    Row { list: String, item: String },
}

/// One drawn node.
#[derive(Clone, Debug)]
pub struct Placed {
    pub parent: Option<String>,
    /// The instance key local state (edits, toggles) is kept under.
    pub key: String,
    pub id: String,
    pub source: Source,
    pub rect: Rect,
    /// The font size chosen for fitted text, shared with the painter.
    pub fitted_size: Option<f32>,
    pub button: Option<std::sync::Arc<SceneButton>>,
    /// Set for the cell wrapping one list row (the row's click target).
    pub cell: bool,
    /// Scroll containers enclosing this node, outermost first.
    pub scroll_ancestors: Vec<String>,
}

impl Placed {
    /// Document ids retain the list scroll keys; instances need a unique key.
    pub fn scroll_id(&self) -> &str {
        if self.source == Source::Tree {
            &self.id
        } else {
            &self.key
        }
    }

    /// Apply every enclosing offset and intersect their viewport clips.
    pub fn scrolled(
        &self,
        layout: &SceneLayout,
        offsets: &BTreeMap<String, f32>,
        mut clip: Rect,
    ) -> (Rect, Rect) {
        let mut shift = Vec2::ZERO;
        for id in &self.scroll_ancestors {
            if let Some(area) = layout.lists.get(id) {
                clip = clip.intersect(area.viewport.translate(shift));
                shift.y -= offsets.get(id).copied().unwrap_or(0.0);
            }
        }
        (self.rect.translate(shift), clip)
    }
}

/// A vertical scroll container: its box and the height of what it holds.
#[derive(Clone, Debug)]
pub struct ListBox {
    pub rect: Rect,
    pub viewport: Rect,
    pub content_height: f32,
}

impl ListBox {
    /// Sub-pixel measurement noise is fitting content, for input and paint.
    pub fn max_scroll(&self) -> f32 {
        let overflow = self.content_height - self.rect.height();
        if overflow >= 1.0 { overflow } else { 0.0 }
    }
}

/// A scene laid out on a surface.
#[derive(Clone, Debug, Default)]
pub struct SceneLayout {
    /// Drawn nodes in paint order (parents before children).
    pub placed: Vec<Placed>,
    /// Document nodes (not list instances) by id.
    pub nodes: BTreeMap<String, Rect>,
    /// List row cells: list id -> item id -> cell.
    pub instances: BTreeMap<String, BTreeMap<String, Rect>>,
    /// Vertical scroll areas (lists and explicitly scrolling columns).
    pub lists: BTreeMap<String, ListBox>,
    /// The dialog frame's close button, when framed.
    pub close: Option<Rect>,
    /// Layout-hidden subtrees, keyed by instance path.
    pub omitted: Vec<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Axis {
    Vertical,
    Horizontal,
}

#[derive(Clone, Copy)]
struct Parent {
    main: Axis,
}

/// What a leaf measures as.
#[derive(Clone, Debug)]
enum Leaf {
    Text {
        text: String,
        size: f32,
        mono: bool,
        bold: bool,
        mode: Option<text::LineMode>,
        line_height: Option<f32>,
    },
    Fit(FittedText),
    Button(std::sync::Arc<SceneButton>),
    Field {
        rows: Option<usize>,
    },
    Toggle {
        label: String,
    },
    Fixed,
}

#[derive(Clone, Debug)]
struct FittedText {
    text: String,
    min: f32,
    max: f32,
    mono: bool,
    bold: bool,
    style: TextStyle,
    line_height: Option<f32>,
    measured: Vec2,
    resolved: Option<(f32, Size<f32>)>,
}

impl FittedText {
    fn line(&self, size: f32) -> f32 {
        self.line_height.unwrap_or_else(|| self.style.line(size))
    }

    fn natural(&self, floor: bool) -> Size<f32> {
        let size = if floor { self.min } else { self.max };
        Size {
            width: (self.measured.x * (size / self.max)).ceil(),
            height: self.line(size),
        }
    }

    fn resolve(&mut self, bounds: Size<f32>, measure: Measurer<'_>) {
        // Allow subpixel arithmetic noise when a box is exactly one line.
        const EPSILON: f32 = 0.0001;
        let limit = |room: f32, extent: f32| {
            if extent <= room + EPSILON {
                self.max
            } else {
                self.max * (room / extent)
            }
        };
        let fixed_line = self.line_height.or(self.style.line_height);
        let height_limit = match fixed_line {
            Some(line) if line > bounds.height + EPSILON => 0.0,
            Some(_) => limit(bounds.height, self.measured.y),
            // Font row metrics include their own leading. The scene's
            // proportional line already supplies that space.
            None => limit(bounds.height, self.line(self.max)),
        };
        let width_limit = limit(bounds.width, self.measured.x).max(self.min);
        let mut size = (height_limit.min(width_limit) + EPSILON).floor();
        // The scaled floor may be fractional, so rounding down can pass it.
        // Only the height may take the text below it.
        if size < self.min && height_limit >= self.min {
            size = self.min;
        }
        if size < 1.0 {
            self.resolved = Some((0.0, Size::ZERO));
            return;
        }
        let mut actual = if size == self.max {
            self.measured
        } else {
            measure.text(&self.text, size, self.mono, self.bold)
        };
        // Glyph metrics can round at the new size. Correct the estimate from
        // the confirmation, retaining the width floor and the hard height cap.
        let mut corrected = size;
        if actual.x > bounds.width + EPSILON && size > self.min {
            corrected = corrected.min((size * bounds.width / actual.x).floor().max(self.min));
        }
        if fixed_line.is_some() && actual.y > bounds.height + EPSILON {
            corrected = corrected.min((size * bounds.height / actual.y).floor());
        }
        actual *= corrected / size;
        self.resolved = Some((
            corrected,
            Size {
                width: actual.x.ceil().min(bounds.width),
                height: if corrected > 0.0 {
                    self.line(corrected)
                } else {
                    0.0
                },
            },
        ));
    }
}

#[derive(Clone, Debug)]
struct Meta {
    key: String,
    id: String,
    source: Source,
    cell: bool,
    leaf: Option<Leaf>,
    /// Room between children along a flex container's own direction.
    gap: f32,
    /// The author's `max_width` and `max_height`.
    max: Size<Option<f32>>,
}

struct Origin<'a> {
    source: &'a Source,
    key: &'a str,
}

struct Builder<'a> {
    lists: &'a PreparedLists,
    styles: TextStyles,
    images: &'a dyn Fn(&str) -> Picture,
    scroll_gutter: f32,
    tree: TaffyTree<Meta>,
    measure: Measurer<'a>,
    fitted: Vec<NodeId>,
    optional: Vec<(NodeId, NodeId, Axis, f32)>,
    responsive: HashSet<NodeId>,
}

pub(crate) fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

fn fit_range(node: &Node, style: TextStyle) -> Option<(f32, f32)> {
    let (min, max) = scene::text_fit_range(node.ports.get("fit")?)?;
    let scaled = (min * style.scale, max * style.scale);
    (scaled.0 > 0.0 && scaled.1.is_finite()).then_some(scaled)
}

fn cap_to_parent(style: &mut Style) {
    for (size, min, max) in [
        (
            style.size.width,
            &mut style.min_size.width,
            &mut style.max_size.width,
        ),
        (
            style.size.height,
            &mut style.min_size.height,
            &mut style.max_size.height,
        ),
    ] {
        if size == Dimension::auto() {
            if *min == LengthPercentageAuto::auto() {
                *min = lpa(0.0);
            }
            if *max == LengthPercentageAuto::auto() {
                *max = LengthPercentageAuto::percent(1.0);
            }
        }
    }
}

fn len(v: f32) -> Dimension {
    Dimension::length(v)
}

fn lpa(v: f32) -> LengthPercentageAuto {
    LengthPercentageAuto::length(v)
}

/// Only explicit growth on a horizontal template participates. The outer
/// cell owns its basis and bounds, so flex redistributes space at each cap.
fn horizontal_cell(root: &Node, nodes: Nodes<'_>, wrap: bool) -> Style {
    let floor = width_floor(root);
    let mut style = Style {
        display: Display::Flex,
        flex_direction: FlexDirection::Row,
        align_items: AlignItems::STRETCH,
        flex_shrink: 0.,
        ..Default::default()
    };
    style.min_size.width = lpa(floor);
    if !wrap && let Some(grow) = number(root, "grow").filter(|g| *g > 0.) {
        style.flex_grow = grow;
        style.flex_basis = len(number(root, "basis").unwrap_or(floor));
        if let Some(max) = number(root, "max_width") {
            style.max_size.width = lpa(max);
        }
    }
    // Fixed content keeps its width. A task with an eliding or wrapping
    // label can give up space down to its minimum even without grow.
    if !wrap && (style.flex_grow > 0. || bounded_text(nodes, root, 0)) {
        style.flex_shrink = 1.;
    }
    style
}

#[derive(Clone)]
struct InlineWidths {
    revision: Weak<PreparedLists>,
    constraints: egui::Id,
    widths: Option<Arc<[f32]>>,
}

/// Inline children keep their native heights. Solve only the horizontal
/// cells, using the same styles and rounding as a full flex scene.
pub(crate) fn inline_widths(
    ui: &egui::Ui,
    plan: &Cells<'_>,
    lists: &Arc<PreparedLists>,
    mut natural: impl FnMut(&Node, &BTreeMap<String, Node>) -> f32,
) -> Option<Arc<[f32]>> {
    if plan.flow != Flow::Horizontal {
        return None;
    }
    // Drawing publishes a new immutable list set on model or style changes.
    // A weak reference distinguishes revisions even if an address is recycled.
    let width = ui.available_width();
    let gap = ui.spacing().item_spacing.x;
    let constraints = egui::Id::unique((
        width.to_bits(),
        gap.to_bits(),
        ui.ctx().pixels_per_point().to_bits(),
        crate::view::font_state_key(ui),
    ));
    let slot = ui.make_persistent_id("cell-widths");
    let revision = Arc::downgrade(lists);
    if let Some(saved) = ui.ctx().data(|d| d.get_temp::<InlineWidths>(slot))
        && saved.constraints == constraints
        && saved.revision.ptr_eq(&revision)
    {
        return saved.widths;
    }
    let save = |widths: Option<Arc<[f32]>>| {
        ui.ctx().data_mut(|d| {
            d.insert_temp(
                slot,
                InlineWidths {
                    revision,
                    constraints,
                    widths: widths.clone(),
                },
            )
        });
        widths
    };
    if !plan
        .iter()
        .any(|(_, _, nodes)| number(&nodes[plan.template], "grow").is_some_and(|g| g > 0.))
    {
        return save(None);
    }
    let mut styles = Vec::new();
    for (_, _, nodes) in plan.iter() {
        let root = &nodes[plan.template];
        let mut style = horizontal_cell(root, Nodes::Row(nodes), false);
        if style.flex_grow == 0. {
            style.size.width = len(natural(root, nodes));
        }
        styles.push(style);
    }
    let mut tree = TaffyTree::<()>::new();
    let cells = styles
        .into_iter()
        .map(|style| tree.new_leaf(style))
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    let mut row = Style::default();
    row.size.width = len(width);
    row.gap.width = length(gap);
    let parent = tree.new_with_children(row, &cells).ok()?;
    tree.compute_layout(
        parent,
        Size {
            width: AvailableSpace::Definite(width),
            height: AvailableSpace::MaxContent,
        },
    )
    .ok()?;
    let widths = cells
        .into_iter()
        .map(|id| tree.layout(id).map(|r| r.size.width))
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    save(Some(widths.into()))
}

fn bounded_text(nodes: Nodes<'_>, node: &Node, depth: usize) -> bool {
    if depth > 64 || flag(node, "hidden") {
        return false;
    }
    (node.family == "text" && (flag(node, "elide") || flag(node, "wrap")))
        || children(node).any(|id| {
            nodes
                .get(id)
                .is_some_and(|child| bounded_text(nodes, child, depth + 1))
        })
}

/// How narrow a row instance in a crowded horizontal list may get: its
/// explicit minimum, else its fixed width (equal `min_`/`max_` bounds, a
/// number, or square on a fixed height, as `sizing` fixes them),
/// else the square minimum of a fixed-height centred row, else nothing.
fn width_floor(node: &Node) -> f32 {
    let height = number(node, "height");
    let square = matches!(port_text(node, "width"), "height" | "square") || flag(node, "square");
    let elides = node.family == "text" && (flag(node, "elide") || flag(node, "wrap"));
    if let Some(min) = number(node, "min_width") {
        // An explicit minimum wins over a maximum, as in flexbox.
        return min;
    }
    let fixed = if elides {
        // An eliding text may always shrink below its width.
        0.0
    } else if let Some(width) = number(node, "width") {
        width
    } else if let (true, Some(h)) = (square, height) {
        h
    } else if let (true, Some(h)) = (
        node.family == "row" && port_text(node, "justify") == "center",
        height,
    ) {
        h
    } else {
        0.0
    };
    // Never above what the node's maximum lets it be.
    number(node, "max_width").map_or(fixed, |max| fixed.min(max))
}

impl<'a> Builder<'a> {
    fn text_style(&self, mono: bool) -> TextStyle {
        if mono {
            self.styles.mono
        } else {
            self.styles.ui
        }
    }

    /// The intrinsic height of a subtree, for the fixed-height padding rule.
    fn intrinsic_height(&self, nodes: Nodes<'_>, id: &str, depth: usize) -> Option<f32> {
        if depth > 64 {
            return None;
        }
        let node = nodes.get(id)?;
        if flag(node, "hidden") {
            return None;
        }
        if let Some(height) = number(node, "height") {
            return Some(height);
        }
        Some(match node.family.as_str() {
            "text" => {
                let style = self.text_style(flag(node, "mono"));
                let size =
                    fit_range(node, style).map_or_else(|| style.node_size(node), |(_, max)| max);
                crate::view::label::line_height(node).unwrap_or_else(|| style.line(size))
            }
            "image" => {
                crate::picture::extent(
                    node,
                    Some(toolkit::chrome::Chrome::of(self.measure.0).style.icon_small as f32),
                )
                .y
            }
            "row" => {
                children(node)
                    .filter_map(|id| self.intrinsic_height(nodes, id, depth + 1))
                    .fold(0.0_f32, f32::max)
                    + crate::view::scene_padding(node, "padding_top")
                    + crate::view::scene_padding(node, "padding_bottom")
            }
            "column" => {
                let heights: Vec<_> = children(node)
                    .filter_map(|id| self.intrinsic_height(nodes, id, depth + 1))
                    .collect();
                heights.iter().sum::<f32>()
                    + heights.len().saturating_sub(1) as f32
                        * number(node, "row_gap")
                            .or(number(node, "gap"))
                            .unwrap_or(0.0)
                    + crate::view::scene_padding(node, "padding_top")
                    + crate::view::scene_padding(node, "padding_bottom")
            }
            _ => 0.0,
        })
    }

    /// The node's own box: size, growth and bounds, against its parent.
    fn sizing(&self, node: &Node, parent: Parent) -> Style {
        let mut style = Style::default();
        let fill =
            flag(node, "fill") || (node.family == "spacer" && number(node, "size").is_none());
        let grow = number(node, "grow").filter(|g| *g > 0.0);
        if fill || grow.is_some() {
            style.flex_grow = grow.unwrap_or(1.0);
            style.flex_basis = len(0.0);
        }
        // The schema's remaining flex-item ports, as CSS has them.
        if let Some(shrink) = number(node, "shrink").filter(|s| *s >= 0.0) {
            style.flex_shrink = shrink;
        }
        if let Some(basis) = number(node, "basis") {
            style.flex_basis = len(basis);
        }
        style.align_self = match port_text(node, "align_self") {
            "start" => Some(AlignSelf::FLEX_START),
            "center" => Some(AlignSelf::CENTER),
            "end" => Some(AlignSelf::FLEX_END),
            "stretch" => Some(AlignSelf::STRETCH),
            _ => style.align_self,
        };
        if let Some(w) = number(node, "width") {
            style.size.width = len(w);
        }
        if let Some(h) = number(node, "height") {
            style.size.height = len(h);
            // Compact centred cells (pager, chips) have at least a square hit
            // target; a shrink row would otherwise fit only its narrow digit.
            if node.family == "row"
                && port_text(node, "justify") == "center"
                && !node.ports.contains_key("width")
            {
                style.min_size.width = lpa(h);
            }
        }
        for (port, horizontal) in [("width", true), ("height", false)] {
            let on_main = (parent.main == Axis::Horizontal) == horizontal;
            if port_text(node, port) == "fill" {
                if on_main {
                    style.flex_grow = style.flex_grow.max(1.0);
                    style.flex_basis = len(0.0);
                } else {
                    style.align_self = Some(AlignSelf::STRETCH);
                }
            }
            let min = number(node, &format!("min_{port}"));
            let max = number(node, &format!("max_{port}"));
            let (size, min_size, max_size) = if horizontal {
                (
                    &mut style.size.width,
                    &mut style.min_size.width,
                    &mut style.max_size.width,
                )
            } else {
                (
                    &mut style.size.height,
                    &mut style.min_size.height,
                    &mut style.max_size.height,
                )
            };
            match (min, max) {
                (Some(min), Some(max)) if min == max => *size = len(min),
                _ => {
                    if let Some(min) = min {
                        *min_size = lpa(min);
                    }
                    if let Some(max) = max {
                        *max_size = lpa(max);
                    }
                }
            }
        }
        if (matches!(port_text(node, "width"), "height" | "square") || flag(node, "square"))
            && let Some(h) = number(node, "height")
        {
            style.size.width = len(h);
        }
        match node.family.as_str() {
            "spacer" => {
                if let Some(size) = number(node, "size") {
                    style.size = Size {
                        width: len(size),
                        height: len(size),
                    };
                }
            }
            "image" => {
                let icon = toolkit::chrome::Chrome::of(self.measure.0).style.icon_small as f32;
                let size = crate::picture::extent(node, Some(icon));
                style.size = Size {
                    width: len(size.x),
                    height: len(size.y),
                };
            }
            "text" if flag(node, "elide") || flag(node, "wrap") => {
                // May shrink below its text; painting uses the assigned width.
                if !node.ports.contains_key("min_width") && !node.ports.contains_key("width") {
                    style.min_size.width = lpa(0.0);
                }
                if !node.ports.contains_key("max_width") {
                    style.max_size.width = LengthPercentageAuto::percent(1.0);
                }
                if flag(node, "wrap") {
                    // Fill in a column means horizontal space, never a zero
                    // vertical basis: the measured lines own their height.
                    if parent.main == Axis::Vertical && flag(node, "fill") {
                        style.flex_grow = 0.0;
                        style.flex_basis = Dimension::auto();
                        style.align_self = Some(AlignSelf::STRETCH);
                    }
                    if parent.main == Axis::Vertical {
                        style.flex_shrink = 0.0;
                    }
                }
            }
            _ => {}
        }
        style
    }

    fn container_style(
        &self,
        nodes: Nodes<'_>,
        node: &Node,
        mut style: Style,
        main: Axis,
        responsive: bool,
    ) -> Style {
        // Only bounded text needs its ancestors to release min-content width.
        // Ordinary button/icon groups must keep their content minimums.
        if bounded_text(nodes, node, 0) && !node.ports.contains_key("width") {
            if !node.ports.contains_key("min_width") {
                style.min_size.width = lpa(0.0);
            }
            if !node.ports.contains_key("max_width") {
                style.max_size.width = LengthPercentageAuto::percent(1.0);
            }
        }
        style.display = Display::Flex;
        style.flex_direction = match main {
            Axis::Horizontal => FlexDirection::Row,
            Axis::Vertical => FlexDirection::Column,
        };
        if main == Axis::Horizontal && flag(node, "wrap") {
            style.flex_wrap = FlexWrap::Wrap;
            style.align_content = AlignContent::FLEX_START;
        }
        if main == Axis::Vertical && flag(node, "scroll") {
            style.overflow.y = Overflow::Scroll;
            // Keep the content width stable even when the bar is hidden.
            style.scrollbar_width = self.scroll_gutter;
        }
        let gap = number(node, "gap").unwrap_or(0.0);
        style.gap = match main {
            Axis::Vertical => Size {
                width: zero(),
                height: length(number(node, "row_gap").unwrap_or(gap)),
            },
            Axis::Horizontal => Size {
                width: length(number(node, "column_gap").unwrap_or(gap)),
                height: length(number(node, "row_gap").unwrap_or(gap)),
            },
        };
        let mut top = crate::view::scene_padding(node, "padding_top");
        let mut bottom = crate::view::scene_padding(node, "padding_bottom");
        // A fixed height keeps its children's intrinsic height; the
        // vertical padding gives way.
        if let Some(height) = number(node, "height") {
            let heights = children(node).filter_map(|id| self.intrinsic_height(nodes, id, 0));
            let content = if responsive && main == Axis::Vertical {
                let (height, count) = heights.fold((0.0, 0_usize), |(sum, n), h| (sum + h, n + 1));
                height + count.saturating_sub(1) as f32 * number(node, "row_gap").unwrap_or(gap)
            } else {
                heights.fold(0.0_f32, f32::max)
            };
            let available = (height - content).max(0.0);
            let vertical = top + bottom;
            if vertical > 0.0 {
                let ratio = (available / vertical).min(1.0);
                top *= ratio;
                bottom *= ratio;
            }
        }
        style.padding = taffy::Rect {
            left: length(crate::view::scene_padding(node, "padding_left")),
            right: length(crate::view::scene_padding(node, "padding_right")),
            top: length(top),
            bottom: length(bottom),
        };
        style.align_items = match if node.family == "row" && node.ports.contains_key("cross_align")
        {
            port_text(node, "cross_align")
        } else {
            port_text(node, "align")
        } {
            "baseline" => AlignItems::BASELINE,
            "center" => AlignItems::CENTER,
            "end" => AlignItems::FLEX_END,
            "stretch" => AlignItems::STRETCH,
            _ => AlignItems::FLEX_START,
        };
        style.justify_content = match port_text(node, "justify") {
            "center" => JustifyContent::CENTER,
            "end" => JustifyContent::FLEX_END,
            "between" | "space_between" => JustifyContent::SPACE_BETWEEN,
            "around" | "space_around" => JustifyContent::SPACE_AROUND,
            "evenly" | "space_evenly" => JustifyContent::SPACE_EVENLY,
            _ => JustifyContent::FLEX_START,
        };
        style
    }

    fn element(
        &mut self,
        nodes: Nodes<'_>,
        id: &str,
        parent: Parent,
        origin: Origin<'_>,
        depth: usize,
    ) -> Option<NodeId> {
        let Origin { source, key } = origin;
        if depth > 64 {
            return None;
        }
        let node = nodes.get(id)?;
        if flag(node, "hidden") {
            return None;
        }
        if *source == Source::Tree {
            match (self.images)(id) {
                Picture::Replace(target) => {
                    return self.element(nodes, target, parent, origin, depth + 1);
                }
                Picture::Omit => return None,
                Picture::Draw => {}
            }
        }
        let key = format!("{key}/{id}");
        let style = self.sizing(node, parent);
        let meta = |leaf: Option<Leaf>| Meta {
            key: key.clone(),
            id: id.to_owned(),
            source: source.clone(),
            cell: false,
            leaf,
            gap: 0.0,
            max: Size {
                width: number(node, "max_width"),
                height: number(node, "max_height"),
            },
        };
        let created = match node.family.as_str() {
            "column" | "row" | "grid" => {
                let main = if node.family == "row" {
                    Axis::Horizontal
                } else {
                    Axis::Vertical
                };
                let inner = Parent { main };
                let kids: Vec<NodeId> = children(node)
                    .filter_map(|child| {
                        self.element(nodes, child, inner, Origin { source, key: &key }, depth + 1)
                    })
                    .collect();
                let optional = kids.iter().copied().find(|&child| {
                    self.tree
                        .get_node_context(child)
                        .is_some_and(|m| nodes.get(&m.id).is_some_and(|n| flag(n, "optional")))
                });
                let responsive =
                    optional.is_some() || kids.iter().any(|child| self.responsive.contains(child));
                let mut style = self.container_style(nodes, node, style, main, responsive);
                if node.family == "grid" {
                    style.display = Display::Grid;
                    let auto = port_text(node, "columns") == "auto";
                    let columns = if auto {
                        RepetitionCount::AutoFill
                    } else {
                        RepetitionCount::Count(
                            number(node, "columns").unwrap_or(2.0).clamp(1.0, 16.0) as u16,
                        )
                    };
                    // A zero auto-repeat minimum still needs a finite track
                    // count, matching the scene-app renderer's pixel floor.
                    let minimum = number(node, "min_column_width").unwrap_or(0.0);
                    style.grid_template_columns = vec![repeat(
                        columns,
                        vec![minmax(
                            length(if auto { minimum.max(1.0) } else { minimum }),
                            fr(1.0),
                        )],
                    )];
                    style.gap = Size {
                        width: length(number(node, "column_gap").unwrap_or_default()),
                        height: length(number(node, "row_gap").unwrap_or_default()),
                    };
                    style.align_content = AlignContent::START;
                    style.align_items = AlignItems::START;
                    // Track minima, rather than child min-content widths,
                    // decide the responsive grid's width.
                    style.min_size.width = lpa(number(node, "min_width").unwrap_or(0.0));
                }
                if responsive {
                    cap_to_parent(&mut style);
                }
                let created = self.tree.new_with_children(style, &kids).ok()?;
                if responsive {
                    self.responsive.insert(created);
                }
                let gap = if main == Axis::Horizontal {
                    "column_gap"
                } else {
                    "row_gap"
                };
                let gap = number(node, gap)
                    .or_else(|| number(node, "gap"))
                    .unwrap_or_default();
                if let Some(child) = optional.filter(|_| node.family != "grid") {
                    self.optional.push((created, child, main, gap));
                }
                let context = Meta { gap, ..meta(None) };
                self.tree.set_node_context(created, Some(context)).ok()?;
                created
            }
            "list" => return self.list(id, node, style, Origin { source, key: &key }, depth),
            "text" => {
                let mono = flag(node, "mono");
                let bold = flag(node, "bold");
                let text_style = self.text_style(mono);
                let line_height = crate::view::label::line_height(node);
                let text = port_text(node, "text");
                if let Some((min, max)) = fit_range(node, text_style) {
                    let mut style = style;
                    cap_to_parent(&mut style);
                    let line = first_line(text);
                    let fit = FittedText {
                        text: line.to_owned(),
                        min,
                        max,
                        mono,
                        bold,
                        style: text_style,
                        line_height,
                        measured: self.measure.text(line, max, mono, bold),
                        resolved: None,
                    };
                    let id = self
                        .tree
                        .new_leaf_with_context(style, meta(Some(Leaf::Fit(fit))))
                        .ok()?;
                    self.fitted.push(id);
                    self.responsive.insert(id);
                    return Some(id);
                }
                let leaf = Leaf::Text {
                    text: text.to_owned(),
                    size: text_style.node_size(node),
                    mono,
                    bold,
                    mode: text::LineMode::of(node),
                    line_height,
                };
                self.tree
                    .new_leaf_with_context(style, meta(Some(leaf)))
                    .ok()?
            }
            "button" => {
                let button = SceneButton::parse(|key| node.ports.get(key));
                let mut style = style;
                if node.ports.contains_key("height") {
                    // A definite height bypasses the content measurement.
                    style.size.height = Dimension::auto();
                }
                if let Some(width) = number(node, "width") {
                    let fitted = self.measure.button(&button, width).size.x;
                    if fitted > width {
                        style.size.width = Dimension::length(fitted);
                        style.min_size.width = lpa(fitted);
                    }
                }
                if !button.label().is_empty() && self.styles.ui.scale > 1.0 {
                    if style.size.width == Dimension::auto() {
                        if !node.ports.contains_key("min_width") {
                            // Large labels may wrap between words, not inside one.
                            let longest = button
                                .label()
                                .split_whitespace()
                                .map(|word| {
                                    let word = Value::from(word);
                                    let part = SceneButton::parse(|key| match key {
                                        "label" => Some(&word),
                                        _ => node.ports.get(key),
                                    });
                                    self.measure.button(&part, f32::INFINITY).size.x
                                })
                                .fold(0.0, f32::max);
                            style.min_size.width = lpa(longest);
                        }
                        if !node.ports.contains_key("max_width") {
                            style.max_size.width = LengthPercentageAuto::percent(1.0);
                        }
                    }
                }
                let leaf = Leaf::Button(std::sync::Arc::new(button));
                self.tree
                    .new_leaf_with_context(style, meta(Some(leaf)))
                    .ok()?
            }
            "field" => self
                .tree
                .new_leaf_with_context(
                    style,
                    meta(Some(Leaf::Field {
                        rows: field_rows(node),
                    })),
                )
                .ok()?,
            "toggle" => {
                let leaf = Leaf::Toggle {
                    label: port_text(node, "label").to_owned(),
                };
                self.tree
                    .new_leaf_with_context(style, meta(Some(leaf)))
                    .ok()?
            }
            "image" | "spacer" => self
                .tree
                .new_leaf_with_context(style, meta(Some(Leaf::Fixed)))
                .ok()?,
            // The window envelope draws nothing (Quoin: height 0).
            _ => return None,
        };
        Some(created)
    }

    fn list(
        &mut self,
        id: &str,
        node: &Node,
        mut style: Style,
        origin: Origin<'_>,
        depth: usize,
    ) -> Option<NodeId> {
        let items = rows(node);
        if items.is_empty() && flag(node, "hidden_if_empty") {
            return None;
        }
        let Origin { source, key } = origin;
        let nested = match source {
            Source::Tree => None,
            Source::Row { list, item } => Some(crate::templates::nested_key(list, item, id)),
        };
        let list_id = nested.as_deref().unwrap_or(id);
        let data = self.lists.get(list_id)?;
        let plan = Cells::new(node, data, Viewport::Panel);
        let wrap = plan.flow == Flow::Wrap;
        let horizontal = plan.flow != Flow::Vertical;
        let scrolling = matches!(plan.viewport, Viewport::Panel);
        let row_fit = flag(node, "row_fit") && !horizontal && !scrolling;
        let template = plan.template;
        let row_height = number(node, "row_height");
        let fixed_height = row_height.unwrap_or_else(|| {
            toolkit::chrome::Chrome::of(self.measure.0)
                .style
                .control_small as f32
        });
        let gap = plan.gap;
        let mut cells = Vec::with_capacity(items.len());
        // The sum of the cells' floors (see below): the list's own minimum.
        let mut floors = 0.0;
        for (item_id, _, instance) in plan.iter() {
            let source = Source::Row {
                list: list_id.to_owned(),
                item: item_id.to_owned(),
            };
            let inner = Parent {
                main: if horizontal {
                    Axis::Horizontal
                } else {
                    Axis::Vertical
                },
            };
            let row_key = format!(
                "{key}#{}",
                item_id
                    .replace('%', "%25")
                    .replace('/', "%2F")
                    .replace('#', "%23")
            );
            let Some(content) = self.element(
                Nodes::Row(instance),
                template,
                inner,
                Origin {
                    source: &source,
                    key: &row_key,
                },
                depth + 1,
            ) else {
                continue;
            };
            // The cell: the row's click target, the full width of a vertical
            // list at `row_height`, its content's size in a horizontal one.
            let mut cell_style = Style {
                display: Display::Flex,
                flex_direction: if horizontal {
                    FlexDirection::Row
                } else {
                    FlexDirection::Column
                },
                align_items: AlignItems::STRETCH,
                flex_shrink: 0.0,
                ..Style::default()
            };
            if horizontal {
                // A crowded horizontal list (the panel's tasks) shrinks its
                // cells rather than running off its row, each down to its
                // instance's floor (an explicit minimum or a fixed width):
                // an `elide` text inside gives up its width, a fixed cell
                // keeps it.
                let root = &instance[template];
                let floor = width_floor(root);
                floors += floor;
                cell_style = horizontal_cell(root, Nodes::Row(instance), wrap);
                let mut inner_style = self.tree.style(content).ok()?.clone();
                inner_style.min_size.width = lpa(floor);
                if cell_style.flex_grow > 0. {
                    inner_style.flex_grow = 1.;
                    inner_style.flex_basis = len(0.);
                }
                self.tree.set_style(content, inner_style).ok()?;
            } else if row_fit {
                if let Some(row_height) = row_height {
                    cell_style.min_size.height = lpa(row_height);
                }
                // The template owns its height even when authored with fill.
                let mut inner_style = self.tree.style(content).ok()?.clone();
                inner_style.flex_grow = 0.0;
                inner_style.flex_shrink = 0.0;
                inner_style.flex_basis = Dimension::auto();
                self.tree.set_style(content, inner_style).ok()?;
            } else {
                cell_style.size.height = len(fixed_height);
            }
            let cell = self.tree.new_with_children(cell_style, &[content]).ok()?;
            self.tree
                .set_node_context(
                    cell,
                    Some(Meta {
                        key: row_key,
                        id: id.to_owned(),
                        source,
                        cell: true,
                        leaf: None,
                        gap: 0.0,
                        max: Size {
                            width: None,
                            height: None,
                        },
                    }),
                )
                .ok()?;
            cells.push(cell);
        }
        style.display = Display::Flex;
        if horizontal {
            style.flex_direction = FlexDirection::Row;
            if wrap {
                style.flex_wrap = FlexWrap::Wrap;
                style.align_content = AlignContent::FLEX_START;
            }
            style.gap = Size {
                width: length(gap),
                height: if wrap { length(gap) } else { zero() },
            };
            style.align_items =
                match if node.family == "row" && node.ports.contains_key("cross_align") {
                    port_text(node, "cross_align")
                } else {
                    port_text(node, "align")
                } {
                    "baseline" => AlignItems::BASELINE,
                    "center" => AlignItems::CENTER,
                    "end" => AlignItems::FLEX_END,
                    _ => AlignItems::FLEX_START,
                };
            if !wrap && !node.ports.contains_key("min_width") {
                let gaps = gap * cells.len().saturating_sub(1) as f32;
                style.min_size.width = lpa(floors + gaps);
            }
        } else {
            style.flex_direction = FlexDirection::Column;
            style.gap = Size {
                width: zero(),
                height: length(gap),
            };
            style.align_items = AlignItems::STRETCH;
            if scrolling {
                style.overflow.y = Overflow::Scroll;
                style.scrollbar_width = self.scroll_gutter;
            } else {
                // An expanded list belongs to its ancestor's scroll area.
                // Neither max_rows nor flex shrinking may cut off its rows.
                style.flex_grow = 0.0;
                style.flex_shrink = 0.0;
                style.flex_basis = Dimension::auto();
                style.min_size.height = if row_fit {
                    lpa(0.0)
                } else {
                    lpa(list_height(node, fixed_height))
                };
                style.max_size.height = LengthPercentageAuto::auto();
                style.size.height = Dimension::auto();
            }
            if !row_fit && style.size.height == Dimension::auto() && style.flex_grow == 0.0 {
                style.size.height = len(list_height(node, fixed_height));
            }
        }
        let list = self.tree.new_with_children(style, &cells).ok()?;
        self.tree
            .set_node_context(
                list,
                Some(Meta {
                    key: format!("{key}/{id}"),
                    id: id.to_owned(),
                    source: source.clone(),
                    cell: false,
                    leaf: None,
                    gap,
                    max: Size {
                        width: number(node, "max_width"),
                        height: number(node, "max_height"),
                    },
                }),
            )
            .ok()?;
        Some(list)
    }
}

/// The size a leaf measures as, given what the parent already fixed.
fn leaf_size(
    leaf: &Leaf,
    known: Size<Option<f32>>,
    available: Size<AvailableSpace>,
    styles: TextStyles,
    measure: Measurer<'_>,
    floor: bool,
) -> Size<f32> {
    let line = |mono: bool, size: f32| styles.line(mono, size);
    let measured = match leaf {
        Leaf::Fit(fit) => fit
            .resolved
            .map_or_else(|| fit.natural(floor), |(_, size)| size),
        Leaf::Text {
            text,
            size,
            mono,
            bold,
            mode,
            line_height,
        } => {
            let w = measure.text(text, *size, *mono, *bold).x;
            let bound = known.width.or(match available.width {
                AvailableSpace::Definite(width) => Some(width.max(0.0)),
                AvailableSpace::MinContent => Some(0.0),
                AvailableSpace::MaxContent => None,
            });
            if let Some(text::LineMode::Wrap(max_lines)) = mode {
                let width = bound.unwrap_or(w.ceil());
                let lines = wrap_text(text, width, *max_lines, &|s| {
                    measure.text(s, *size, *mono, *bold).x
                });
                return Size {
                    width: known.width.unwrap_or(w.ceil().min(width)),
                    height: known.height.unwrap_or(
                        line_height.unwrap_or_else(|| line(*mono, *size)) * lines.len() as f32,
                    ),
                };
            }
            Size {
                width: if *mode == Some(text::LineMode::Elide) {
                    match available.width {
                        AvailableSpace::Definite(width) => w.ceil().min(width.max(0.0)),
                        AvailableSpace::MinContent => 0.0,
                        AvailableSpace::MaxContent => w.ceil(),
                    }
                } else {
                    w.ceil()
                },
                height: line_height.unwrap_or_else(|| line(*mono, *size)),
            }
        }
        Leaf::Button(button) => {
            let size = measure
                .button(button, known.width.unwrap_or(f32::INFINITY))
                .size;
            Size {
                width: size.x,
                height: size.y,
            }
        }
        Leaf::Field { rows } => Size {
            width: 160.0,
            height: rows.map_or_else(
                || {
                    let chrome = toolkit::chrome::Chrome::of(measure.0);
                    line(false, styles.ui.size) + 2.0 * chrome.style.space_sm.round() as f32
                },
                |rows| toolkit::field::text_height(measure.0, styles.ui.size, rows),
            ),
        },
        Leaf::Toggle { label } => {
            let h = line(false, styles.ui.size);
            let w = measure.text(label, styles.ui.size, false, false).x;
            let switch = h * 1.8;
            Size {
                width: (switch + if label.is_empty() { 0.0 } else { 8.0 + w }).ceil(),
                height: h,
            }
        }
        Leaf::Fixed => Size {
            width: 0.0,
            height: 0.0,
        },
    };
    Size {
        width: known.width.unwrap_or(measured.width),
        height: known.height.unwrap_or(measured.height),
    }
}

fn compute(
    tree: &mut TaffyTree<Meta>,
    page: NodeId,
    available: Size<AvailableSpace>,
    styles: TextStyles,
    measure: Measurer<'_>,
    floor: bool,
) {
    let _ = tree.compute_layout_with_measure(
        page,
        available,
        |inputs: LayoutInput, _id, context: Option<&mut Meta>, style: &Style| -> LayoutOutput {
            let leaf = context.and_then(|meta| meta.leaf.as_ref());
            taffy::compute_leaf_layout(
                inputs,
                style,
                |_, _| 0.0,
                |known, available| match leaf {
                    Some(leaf) => leaf_size(leaf, known, available, styles, measure, floor),
                    None => Size::ZERO,
                },
            )
        },
    );
}

/// The room the layout gives `id` along `main`, raised to what it needs with
/// fitted text at its floor. Taffy may have shrunk a box below its children, so
/// their needs are added up, to at most the box's own maximum. A box with a
/// size of its own keeps it, and its text elides inside.
fn floor_extent(tree: &TaffyTree<Meta>, id: NodeId, main: Axis) -> f32 {
    let horizontal = main == Axis::Horizontal;
    let along = |size: Size<f32>| if horizontal { size.width } else { size.height };
    let layout = tree.unrounded_layout(id);
    let allocated = along(layout.size);
    let Ok(style) = tree.style(id) else {
        return allocated;
    };
    let size = if horizontal {
        style.size.width
    } else {
        style.size.height
    };
    if size != Dimension::auto() {
        return allocated;
    }
    let context = tree.get_node_context(id);
    let max = context.and_then(|meta| {
        if horizontal {
            meta.max.width
        } else {
            meta.max.height
        }
    });
    let raised = |need: f32| allocated.max(need.min(max.unwrap_or(f32::INFINITY)));
    if let Some(Leaf::Fit(fit)) = context.and_then(|meta| meta.leaf.as_ref()) {
        return raised(along(fit.natural(true)));
    }
    let children = tree.children(id).unwrap_or_default();
    // A box that scrolls along `main` is meant to hold more than it shows.
    let scrolls = !horizontal && style.overflow.y == Overflow::Scroll;
    if children.is_empty()
        || scrolls
        || style.display != Display::Flex
        || style.flex_wrap == FlexWrap::Wrap
    {
        return allocated;
    }
    let (padding, border) = (layout.padding, layout.border);
    let edges = if horizontal {
        padding.left + padding.right + border.left + border.right
    } else {
        padding.top + padding.bottom + border.top + border.bottom
    };
    let floors = children
        .iter()
        .map(|&child| floor_extent(tree, child, main));
    let content = if (style.flex_direction == FlexDirection::Row) == horizontal {
        // Not the span of the children: `justify` can spread them out.
        let gap = context.map_or(0.0, |meta| meta.gap);
        floors.sum::<f32>() + children.len().saturating_sub(1) as f32 * gap
    } else {
        floors.fold(0.0, f32::max)
    };
    raised(content + edges)
}

fn optional_overflows(tree: &TaffyTree<Meta>, parent: NodeId, main: Axis, gap: f32) -> bool {
    const EPSILON: f32 = 0.0001;
    let layout = tree.unrounded_layout(parent);
    let horizontal = main == Axis::Horizontal;
    let along = |size: Size<f32>| if horizontal { size.width } else { size.height };
    let (padding, border) = (layout.padding, layout.border);
    let (start, end) = if horizontal {
        (padding.left + border.left, padding.right + border.right)
    } else {
        (padding.top + border.top, padding.bottom + border.bottom)
    };
    let room = (along(layout.size) - start - end).max(0.0);
    let Ok(children) = tree.children(parent) else {
        return false;
    };
    let Ok(style) = tree.style(parent) else {
        return false;
    };
    let extent = |child| floor_extent(tree, child, main);
    if style.flex_wrap == FlexWrap::Wrap {
        return children.iter().any(|&child| {
            let x = tree.unrounded_layout(child).location.x;
            x < start - EPSILON || x + extent(child) > start + room + EPSILON
        });
    }
    let used = children.iter().map(|&child| extent(child)).sum::<f32>()
        + children.len().saturating_sub(1) as f32 * gap;
    used > room + EPSILON
}

/// Pixel-measured wrapping shared by layout and paint. Break words when a
/// single word is wider than the box; only the last allowed line elides.
pub fn wrap_text(
    text: &str,
    width: f32,
    max_lines: usize,
    measure: &dyn Fn(&str) -> f32,
) -> Vec<String> {
    let max_lines = max_lines.max(1);
    let mut lines = Vec::new();
    'paragraphs: for paragraph in text.split('\n') {
        let mut current = String::new();
        for word in paragraph.split_whitespace() {
            // Probe only until this word exceeds a line. Never measure or
            // allocate a whole multi-megabyte word to produce a few lines.
            let mut probe = String::new();
            let mut long = false;
            for ch in word.chars() {
                probe.push(ch);
                if measure(&probe) > width {
                    long = true;
                    break;
                }
            }
            if !current.is_empty() {
                let candidate = format!("{current} {probe}");
                if !long && measure(&candidate) <= width {
                    current = candidate;
                    continue;
                }
                if long && measure(&format!("{current} {}", word.chars().next().unwrap())) <= width
                {
                    current.push(' ');
                } else {
                    lines.push(std::mem::take(&mut current));
                    if lines.len() > max_lines {
                        break 'paragraphs;
                    }
                }
            }
            for ch in word.chars() {
                let candidate = format!("{current}{ch}");
                if !current.is_empty() && measure(&candidate) > width {
                    lines.push(std::mem::take(&mut current));
                    if lines.len() > max_lines {
                        break 'paragraphs;
                    }
                }
                current.push(ch);
            }
        }
        lines.push(current);
        if lines.len() > max_lines {
            break;
        }
    }
    if lines.len() > max_lines {
        lines.truncate(max_lines);
        let last = lines.last_mut().unwrap();
        while !last.is_empty() && measure(&format!("{}…", last.trim_end())) > width {
            last.pop();
        }
        *last = if measure("…") <= width {
            format!("{}…", last.trim_end())
        } else {
            String::new()
        };
    }
    // A box narrower than a glyph cannot paint even that glyph safely.
    for line in &mut lines {
        if measure(line) > width {
            line.clear();
        }
    }
    lines
}

/// Lay the scene out in the UI's content rectangle, including its origin.
pub fn layout(
    tree: &ResolvedScene,
    lists: &PreparedLists,
    body: Rect,
    styles: TextStyles,
    images: &dyn Fn(&str) -> Picture,
    scroll_gutter: f32,
    measure: Measurer<'_>,
) -> SceneLayout {
    let mut builder = Builder {
        lists,
        styles,
        images,
        scroll_gutter,
        tree: TaffyTree::new(),
        measure,
        fitted: Vec::new(),
        optional: Vec::new(),
        responsive: HashSet::new(),
    };
    let root_id = tree
        .nodes
        .get("root")
        .map(|_| "root".to_owned())
        .or_else(|| {
            tree.nodes
                .keys()
                .find(|id| !tree.templates.contains(*id))
                .cloned()
        });
    let top_parent = Parent {
        main: Axis::Vertical,
    };
    let root = root_id.and_then(|id| {
        builder.element(
            Nodes::Tree(tree),
            &id,
            top_parent,
            Origin {
                source: &Source::Tree,
                key: "",
            },
            0,
        )
    });
    // The page: a column filling the body, stretching the root across it.
    // An unbounded height lets an overlay fit to its contents at a known width.
    let height = body.height().is_finite().then(|| body.height());
    let page_style = Style {
        display: Display::Flex,
        flex_direction: FlexDirection::Column,
        align_items: AlignItems::STRETCH,
        size: Size {
            width: len(body.width()),
            height: height.map_or(Dimension::auto(), len),
        },
        ..Style::default()
    };
    let kids: Vec<NodeId> = root.into_iter().collect();
    let Ok(page) = builder.tree.new_with_children(page_style, &kids) else {
        return SceneLayout::default();
    };
    let Builder {
        mut tree,
        fitted,
        optional,
        ..
    } = builder;
    let available = Size {
        width: AvailableSpace::Definite(body.width()),
        height: height.map_or(AvailableSpace::MaxContent, AvailableSpace::Definite),
    };
    let mut omitted = Vec::new();
    if !optional.is_empty() {
        compute(&mut tree, page, available, styles, measure, true);
        // The builder records descendants first. Their final sizes can
        // determine whether an ancestor still needs to omit its own child.
        for (parent, child, main, gap) in optional {
            if optional_overflows(&tree, parent, main, gap)
                && let Ok(mut kids) = tree.children(parent)
            {
                kids.retain(|&id| id != child);
                let _ = tree.set_children(parent, &kids);
                if let Some(meta) = tree.get_node_context(child) {
                    omitted.push(meta.key.clone());
                }
                compute(&mut tree, page, available, styles, measure, true);
            }
        }
        for &id in &fitted {
            let _ = tree.mark_dirty(id);
        }
    }
    compute(&mut tree, page, available, styles, measure, false);
    for &id in &fitted {
        let bounds = tree.unrounded_layout(id).size;
        if let Some(Leaf::Fit(fit)) = tree.get_node_context_mut(id).and_then(|m| m.leaf.as_mut()) {
            fit.resolve(bounds, measure);
            let _ = tree.mark_dirty(id);
        }
    }
    if !fitted.is_empty() {
        // The free axis follows the newly measured line.
        compute(&mut tree, page, available, styles, measure, false);
    }
    let mut out = SceneLayout {
        omitted,
        ..SceneLayout::default()
    };
    collect(&tree, page, body.min, None, &[], &mut out);
    out
}

/// Walk the laid-out tree, absolute rects in paint order.
fn collect(
    tree: &TaffyTree<Meta>,
    node: NodeId,
    origin: Pos2,
    parent: Option<&str>,
    ancestors: &[String],
    out: &mut SceneLayout,
) {
    let Ok(layout) = tree.layout(node) else {
        return;
    };
    let rect = Rect::from_min_size(
        origin + vec2(layout.location.x, layout.location.y),
        vec2(layout.size.width, layout.size.height),
    );
    let mut descendants = ancestors.to_vec();
    if let Some(meta) = tree.get_node_context(node) {
        if meta.cell {
            if let Source::Row { list, item } = &meta.source {
                out.instances
                    .entry(list.clone())
                    .or_default()
                    .insert(item.clone(), rect);
            }
        } else if meta.source == Source::Tree {
            out.nodes.insert(meta.id.clone(), rect);
        }
        out.placed.push(Placed {
            parent: parent.map(str::to_owned),
            key: meta.key.clone(),
            id: meta.id.clone(),
            source: meta.source.clone(),
            rect,
            button: match &meta.leaf {
                Some(Leaf::Button(button)) => Some(button.clone()),
                _ => None,
            },
            fitted_size: match &meta.leaf {
                Some(Leaf::Fit(fit)) => fit.resolved.map(|(size, _)| size),
                _ => None,
            },
            cell: meta.cell,
            scroll_ancestors: ancestors.to_vec(),
        });
        // Scroll areas contain their own overflow, including nested lists.
        if meta.leaf.is_none()
            && !meta.cell
            && let Ok(style) = tree.style(node)
            && style.overflow.y == Overflow::Scroll
        {
            let viewport = Rect::from_min_max(
                rect.min,
                pos2(
                    (rect.right() - style.scrollbar_width).max(rect.left()),
                    rect.bottom(),
                ),
            );
            let content_height = layout
                .scrollable_overflow_rect
                .bottom
                .max(layout.size.height);
            let id = out
                .placed
                .last()
                .expect("just placed")
                .scroll_id()
                .to_owned();
            descendants.push(id.clone());
            out.lists.insert(
                id,
                ListBox {
                    rect,
                    viewport,
                    content_height,
                },
            );
        }
    }
    if let Ok(children) = tree.children(node) {
        for child in children {
            let parent = tree
                .get_node_context(node)
                .map(|m| m.key.as_str())
                .or(parent);
            collect(tree, child, rect.min, parent, &descendants, out);
        }
    }
}

#[cfg(test)]
#[test]
fn wrapping_packs_long_words_and_bounds_measurement_work() {
    use std::cell::Cell;
    let calls = Cell::new(0);
    let measure = |s: &str| {
        calls.set(calls.get() + 1);
        assert!(s.len() <= 32, "unbounded measurement: {} bytes", s.len());
        s.chars().count() as f32
    };
    assert_eq!(
        wrap_text("hi abcdefghijk", 6.0, 4, &measure),
        ["hi abc", "defghi", "jk"]
    );
    let huge = "x".repeat(1024 * 1024);
    calls.set(0);
    let start = std::time::Instant::now();
    let lines = wrap_text(&huge, 20.0, 3, &measure);
    assert_eq!(lines.len(), 3);
    assert!(lines[2].ends_with('…'));
    assert!(calls.get() < 150, "{} measurements", calls.get());
    assert!(start.elapsed() < std::time::Duration::from_secs(1));
}
