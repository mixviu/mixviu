// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! A [`Document`] drawn into egui, every colour and size from the theme.
//!
//! Each run of inline text is laid out as one galley and added as one
//! selectable label. Links are ranges of that galley: the pointer's
//! character decides whether it is over one, so a link wraps with its
//! paragraph and the paragraph stays one selection.

use crate::tooltip::TooltipResponse;
use std::ops::Range;
use std::sync::Arc;

use egui::text::{CCursor, LayoutJob, TextFormat};
use egui::{
    Color32, CursorIcon, FontId, Frame, Galley, Label, Layout, Margin, Rect, ScrollArea, Sense,
    Shape, Stroke, TextStyle, Ui, Vec2, pos2, vec2,
};

use super::{Align, Block, Document, Inline, Item, Link};
use crate::chrome::{Chrome, Palette};
use crate::strings::{own, own_with};

/// Draw `document` into `ui`; returns the link activated this frame. An
/// [`openable`](super::openable) link has also been handed to
/// [`egui::Context::open_url`].
pub fn show(ui: &mut Ui, document: &Document) -> Option<String> {
    show_with_target(ui, document, None).0
}

pub(super) fn show_with_target(
    ui: &mut Ui,
    document: &Document,
    target: Option<&[usize]>,
) -> (Option<String>, Option<egui::Rangef>) {
    let mut view = View::new(ui);
    let width = ui
        .available_width()
        .min(view.body.size * crate::chrome::Chrome::of(ui.ctx()).style.md_measure as f32);
    ui.vertical(|ui| {
        ui.set_max_width(width);
        ui.spacing_mut().item_spacing.y = 0.0;
        view.blocks(ui, &document.blocks, 0, false, target);
    });
    (view.clicked, view.target_bounds)
}

/// Baseline of an opening heading, relative to its row's top. Adjacent
/// source panes can reserve its ascent without changing the heading size.
pub fn first_heading_baseline(ui: &Ui, document: &Document) -> Option<f32> {
    let Block::Heading { level, .. } = document.blocks.first()? else {
        return None;
    };
    let base = View::new(ui).heading_base(ui, *level);
    let mut job = LayoutJob::default();
    job.append(
        "M",
        0.0,
        TextFormat {
            font_id: base.font,
            line_height: Some(base.line),
            ..TextFormat::default()
        },
    );
    let galley = ui.painter().layout_job(job);
    let row = galley.rows.first()?;
    Some(row.pos.y + row.glyphs.first()?.pos.y)
}

/// The text a span draws with.
#[derive(Clone)]
struct Base {
    font: FontId,
    /// The face for strong text at the same size.
    strong: FontId,
    color: Color32,
    line: f32,
    wrap: bool,
}

struct View {
    body: FontId,
    mono: FontId,
    heading: f32,
    palette: Palette,
    link: Color32,
    code_bg: Color32,
    radius: egui::CornerRadius,
    /// The text colour of the block being drawn (dimmer inside a quote).
    color: Color32,
    clicked: Option<String>,
    target_bounds: Option<egui::Rangef>,
}

impl View {
    fn new(ui: &Ui) -> Self {
        let style = ui.style();
        let palette = Chrome::of(ui.ctx()).palette;
        Self {
            body: TextStyle::Body.resolve(style),
            mono: TextStyle::Monospace.resolve(style),
            heading: TextStyle::Heading.resolve(style).size,
            link: style.visuals.hyperlink_color,
            code_bg: style.visuals.code_bg_color,
            radius: style.visuals.widgets.noninteractive.corner_radius,
            color: palette.text,
            palette,
            clicked: None,
            target_bounds: None,
        }
    }

    fn em(&self, n: f32) -> f32 {
        self.body.size * n
    }

    fn strong(&self, ui: &Ui, size: f32) -> FontId {
        crate::fonts::bound(ui.ctx(), crate::fonts::heading(size))
    }

    fn body_base(&self, ui: &Ui) -> Base {
        Base {
            font: self.body.clone(),
            strong: self.strong(ui, self.body.size),
            color: self.color,
            line: self.em(crate::chrome::Chrome::of(ui.ctx()).style.md_line as f32),
            wrap: true,
        }
    }

    fn heading_base(&self, ui: &Ui, level: u8) -> Base {
        let index = usize::from(level.clamp(1, 6) - 1);
        let size = self.heading
            * [
                crate::chrome::Chrome::of(ui.ctx()).style.md_heading_scale_1 as f32,
                crate::chrome::Chrome::of(ui.ctx()).style.md_heading_scale_2 as f32,
                crate::chrome::Chrome::of(ui.ctx()).style.md_heading_scale_3 as f32,
                crate::chrome::Chrome::of(ui.ctx()).style.md_heading_scale_4 as f32,
                crate::chrome::Chrome::of(ui.ctx()).style.md_heading_scale_5 as f32,
                crate::chrome::Chrome::of(ui.ctx()).style.md_heading_scale_6 as f32,
            ][index];
        let font = self.strong(ui, size);
        Base {
            font: font.clone(),
            strong: font,
            color: if level >= 6 {
                self.palette.text_dim
            } else {
                self.color
            },
            line: size * crate::chrome::Chrome::of(ui.ctx()).style.md_heading_line as f32,
            wrap: true,
        }
    }

    /// `blocks` with the theme's spacing between them; `depth` is the list
    /// nesting, for the bullet shape. Inside a list item the blocks sit as
    /// close as the items do.
    fn blocks(
        &mut self,
        ui: &mut Ui,
        blocks: &[Block],
        depth: usize,
        in_item: bool,
        target: Option<&[usize]>,
    ) {
        let (target_index, rest) = target.and_then(<[usize]>::split_first).unzip();
        for (index, block) in blocks.iter().enumerate() {
            if index > 0 {
                let gap = match (&blocks[index - 1], block) {
                    (Block::Heading { .. }, _) => {
                        crate::chrome::Chrome::of(ui.ctx())
                            .style
                            .md_gap_after_heading as f32
                    }
                    (_, Block::Heading { .. }) => {
                        crate::chrome::Chrome::of(ui.ctx())
                            .style
                            .md_gap_before_heading as f32
                    }
                    _ if in_item => crate::chrome::Chrome::of(ui.ctx()).style.md_item_gap as f32,
                    _ => crate::chrome::Chrome::of(ui.ctx()).style.md_gap as f32,
                };
                ui.add_space(self.em(gap));
            }
            let target = if target_index == Some(&index) {
                rest
            } else {
                None
            };
            let top = target
                .is_some_and(<[usize]>::is_empty)
                .then(|| ui.cursor().top());
            ui.push_id(index, |ui| self.block(ui, block, depth, target));
            if let Some(top) = top {
                self.target_bounds = Some(egui::Rangef::new(top, ui.cursor().top()));
            }
        }
    }

    fn block(&mut self, ui: &mut Ui, block: &Block, depth: usize, target: Option<&[usize]>) {
        match block {
            Block::Heading { level, text } => {
                let base = self.heading_base(ui, *level);
                self.inline(ui, text, &base);
            }
            Block::Paragraph(text) => {
                let base = self.body_base(ui);
                self.inline(ui, text, &base);
            }
            Block::Code { text, .. } => self.code(ui, text),
            Block::Html(text) => {
                let base = Base {
                    font: self.mono.clone(),
                    strong: self.mono.clone(),
                    color: self.palette.text_dim,
                    line: self.mono.size * crate::chrome::Chrome::of(ui.ctx()).style.md_line as f32,
                    wrap: true,
                };
                self.plain(ui, text, &base);
            }
            Block::Quote(blocks) => self.quote(ui, blocks, depth, target),
            Block::List { start, items } => self.list(ui, *start, items, depth, target),
            Block::Table { align, head, rows } => self.table(ui, align, head, rows),
            Block::Rule => {
                ui.add_space(self.em(0.25));
                crate::bars::hairline(ui);
                ui.add_space(self.em(0.25));
            }
        }
    }

    /// Literal text (raw HTML): never interpreted.
    fn plain(&mut self, ui: &mut Ui, text: &str, base: &Base) {
        let inline = Inline {
            spans: vec![super::Span {
                text: text.to_owned(),
                marks: super::Marks::default(),
                link: None,
            }],
        };
        self.inline(ui, &inline, base);
    }

    /// One run of inline text as one selectable label, its links live; the
    /// label's rect, unless the run is empty.
    fn inline(&mut self, ui: &mut Ui, inline: &Inline, base: &Base) -> Option<Rect> {
        self.inline_after(ui, inline, base, &[])
    }

    /// `inline`, with empty space of `leads` points before each line.
    fn inline_after(
        &mut self,
        ui: &mut Ui,
        inline: &Inline,
        base: &Base,
        leads: &[f32],
    ) -> Option<Rect> {
        let (galley, links) = self.layout(ui, inline, base, leads)?;
        let response = ui.add(Label::new(galley.clone()).selectable(true));
        let rect = response.rect;
        self.follow(ui, response, &galley, &links);
        Some(rect)
    }

    /// The text of `inline_after` laid out, and the characters of its links.
    fn layout<'a>(
        &self,
        ui: &Ui,
        inline: &'a Inline,
        base: &Base,
        leads: &[f32],
    ) -> Option<(Arc<Galley>, Vec<(Range<usize>, &'a Link)>)> {
        if inline.is_empty() {
            return None;
        }
        let mut job = LayoutJob::default();
        job.wrap.max_width = if base.wrap {
            ui.available_width()
        } else {
            f32::INFINITY
        };
        let mut links: Vec<(Range<usize>, &Link)> = Vec::new();
        let mut line_leads = leads.iter().copied();
        let mut line_starts = true;
        let mut chars = 0;
        for span in &inline.spans {
            let marks = span.marks;
            let mut format = TextFormat {
                font_id: if marks.strong {
                    base.strong.clone()
                } else {
                    base.font.clone()
                },
                color: base.color,
                line_height: Some(base.line),
                italics: marks.emphasis,
                ..TextFormat::default()
            };
            if marks.code {
                format.font_id = FontId::new(
                    base.font.size
                        * crate::chrome::Chrome::of(ui.ctx())
                            .style
                            .md_inline_code_scale as f32,
                    self.mono.family.clone(),
                );
                format.background = self.code_bg;
            }
            if marks.strike {
                format.strikethrough =
                    Stroke::new(Chrome::of(ui.ctx()).style.hairline_width as f32, base.color);
            }
            let text = match &span.link {
                Some(link) => {
                    format.color = self.link;
                    format.underline =
                        Stroke::new(Chrome::of(ui.ctx()).style.hairline_width as f32, self.link);
                    if link.image {
                        image_label(&span.text)
                    } else {
                        span.text.clone()
                    }
                }
                None => span.text.clone(),
            };
            let count = text.chars().count();
            if let Some(link) = &span.link {
                links.push((chars..chars + count, link));
            }
            chars += count;
            if leads.is_empty() {
                job.append(&text, 0.0, format);
                continue;
            }
            for piece in text.split_inclusive('\n') {
                let lead = if line_starts { line_leads.next() } else { None };
                job.append(piece, lead.unwrap_or(0.0), format.clone());
                line_starts = piece.ends_with('\n');
            }
        }
        Some((ui.painter().layout_job(job), links))
    }

    /// The link under the pointer of the label `response` shows `galley`
    /// in: its address on hover, opened on a click.
    fn follow(
        &mut self,
        ui: &Ui,
        response: egui::Response,
        galley: &Arc<Galley>,
        links: &[(Range<usize>, &Link)],
    ) {
        if links.is_empty() {
            return;
        }
        let Some(pointer) = response
            .interact_pointer_pos()
            .or_else(|| response.hover_pos())
        else {
            return;
        };
        let Some(link) = hit(galley, pointer - response.rect.min, links) else {
            return;
        };
        let hover = if link.image {
            own_with("markdown-image-hover", &[("url", &*link.url)])
        } else {
            link.url.to_string()
        };
        if super::openable(&link.url) {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        let response = response.with_pointer_tooltip(hover);
        if response.clicked() {
            if super::openable(&link.url) {
                ui.ctx().open_url(egui::OpenUrl::new_tab(&link.url));
            }
            self.clicked = Some(link.url.to_string());
        }
    }

    /// A code block: the monospace text on the field surface, scrolled
    /// sideways rather than wrapped.
    fn code(&mut self, ui: &mut Ui, text: &str) {
        let padding = Margin::symmetric(
            self.em(vec2(
                crate::chrome::Chrome::of(ui.ctx()).style.md_code_padding_x as f32,
                crate::chrome::Chrome::of(ui.ctx()).style.md_code_padding_y as f32,
            )
            .x)
                .round() as i8,
            self.em(vec2(
                crate::chrome::Chrome::of(ui.ctx()).style.md_code_padding_x as f32,
                crate::chrome::Chrome::of(ui.ctx()).style.md_code_padding_y as f32,
            )
            .y)
                .round() as i8,
        );
        Frame::new()
            .fill(self.palette.field)
            .stroke(Stroke::new(
                Chrome::of(ui.ctx()).style.hairline_width as f32,
                self.palette.separator,
            ))
            .corner_radius(self.radius)
            .inner_margin(padding)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ScrollArea::horizontal()
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        let base = Base {
                            font: self.mono.clone(),
                            strong: self.mono.clone(),
                            color: self.palette.text,
                            line: self.mono.size
                                * crate::chrome::Chrome::of(ui.ctx()).style.md_line as f32,
                            wrap: false,
                        };
                        self.plain(ui, text, &base);
                    });
            });
    }

    /// A quote: its blocks indented after a rule, in the dim text colour.
    fn quote(&mut self, ui: &mut Ui, blocks: &[Block], depth: usize, target: Option<&[usize]>) {
        let saved = self.color;
        self.color = self.palette.text_dim;
        let indent = self.em(crate::chrome::Chrome::of(ui.ctx()).style.md_quote_indent as f32);
        let row = ui.with_layout(Layout::left_to_right(egui::Align::Min), |ui| {
            ui.add_space(indent);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                self.blocks(ui, blocks, depth, false, target);
            });
        });
        self.color = saved;
        let rect = row.response.rect;
        let rule = Rect::from_min_size(
            rect.min,
            vec2(
                crate::chrome::Chrome::of(ui.ctx()).style.md_quote_rule as f32,
                rect.height(),
            ),
        );
        ui.painter().rect_filled(
            rule,
            crate::chrome::Chrome::of(ui.ctx()).style.md_quote_rule as f32 / 2.0,
            self.palette.text_faint,
        );
    }

    fn list(
        &mut self,
        ui: &mut Ui,
        start: Option<u64>,
        items: &[Item],
        depth: usize,
        target: Option<&[usize]>,
    ) {
        let gutter = self.em(crate::chrome::Chrome::of(ui.ctx()).style.md_gutter as f32);
        let line = self.em(crate::chrome::Chrome::of(ui.ctx()).style.md_line as f32);
        let (target_index, rest) = target.and_then(<[usize]>::split_first).unzip();
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                ui.add_space(self.em(crate::chrome::Chrome::of(ui.ctx()).style.md_item_gap as f32));
            }
            let target = if target_index == Some(&index) {
                rest
            } else {
                None
            };
            let row = ui.push_id(index, |ui| {
                ui.with_layout(Layout::left_to_right(egui::Align::Min), |ui| {
                    let (marker, _) = ui.allocate_exact_size(vec2(gutter, line), Sense::hover());
                    self.marker(ui, marker, start, index, item.task, depth);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        self.blocks(ui, &item.blocks, depth + 1, true, target);
                    });
                });
            });
            if target.is_some_and(<[usize]>::is_empty) {
                self.target_bounds = Some(row.response.rect.y_range());
            }
        }
    }

    /// An item's marker in the gutter `at`, centred on its first line: the
    /// task box, the number, or the bullet for the nesting depth.
    fn marker(
        &self,
        ui: &Ui,
        at: Rect,
        start: Option<u64>,
        index: usize,
        task: Option<bool>,
        depth: usize,
    ) {
        let painter = ui.painter();
        let ink = self.color;
        if let Some(done) = task {
            let side = crate::toggle::box_of(ui.ctx());
            let b = Rect::from_center_size(
                pos2(at.left() + side / 2.0, at.center().y),
                Vec2::splat(side),
            );
            // Filled in the link colour: a hue scheme's light accent is a
            // tint too pale to read as "done" under the white tick.
            let palette = Palette {
                accent: self.link,
                ..self.palette
            };
            crate::toggle::paint_box(painter, &palette, b, done, self.palette.text_faint);
            return;
        }
        match start {
            Some(first) => {
                let number = format!("{}.", first.saturating_add(index as u64));
                let galley = painter.layout_no_wrap(number, self.body.clone(), ink);
                let y = at.center().y - galley.size().y / 2.0;
                let x = at.right() - galley.size().x - self.em(0.45);
                painter.galley(pos2(x, y), galley, ink);
            }
            None => {
                let r = self.em(crate::chrome::Chrome::of(ui.ctx()).style.md_bullet as f32);
                let centre = pos2(at.left() + self.em(0.55), at.center().y);
                match depth % 3 {
                    0 => painter.circle_filled(centre, r, ink),
                    1 => painter.circle_stroke(
                        centre,
                        r,
                        Stroke::new(Chrome::of(ui.ctx()).style.hairline_width as f32, ink),
                    ),
                    _ => {
                        let square = Rect::from_center_size(centre, Vec2::splat(r * 1.8));
                        painter.rect_filled(square, Chrome::of(ui.ctx()).style.square_radius, ink)
                    }
                };
            }
        }
    }

    /// A table: a grid with a strong header row, in a frame that
    /// scrolls sideways when it is wider than the column. Cells are
    /// unwrapped. egui's grid sizes a column from its cells, so a
    /// right-aligned cell would claim the whole row: a centred or
    /// right-aligned one is measured first and starts with empty space.
    fn table(&mut self, ui: &mut Ui, align: &[Align], head: &[Inline], rows: &[Vec<Inline>]) {
        let spacing = vec2(self.em(1.0), self.em(0.35));
        let mut header = self.body_base(ui);
        header.font = header.strong.clone();
        header.wrap = false;
        let mut base = self.body_base(ui);
        base.wrap = false;
        let columns: Vec<(f32, f32)> = align
            .iter()
            .enumerate()
            .map(|(column, align)| {
                let share = match align {
                    Align::None | Align::Left => return (0.0, 0.0),
                    Align::Center => 0.5,
                    Align::Right => 1.0,
                };
                let head = head.get(column).map(|cell| self.lines(ui, cell, &header));
                let rows = rows.iter().filter_map(|row| row.get(column));
                let widest = rows
                    .map(|cell| self.lines(ui, cell, &base))
                    .chain(head)
                    .flatten()
                    .fold(0.0, f32::max);
                (share, widest)
            })
            .collect();
        Frame::new()
            .stroke(Stroke::new(
                Chrome::of(ui.ctx()).style.hairline_width as f32,
                self.palette.separator,
            ))
            .corner_radius(self.radius)
            .inner_margin(Margin::symmetric(
                self.em(0.6).round() as i8,
                self.em(0.4).round() as i8,
            ))
            .show(ui, |ui| {
                ScrollArea::horizontal()
                    .auto_shrink([true, true])
                    .show(ui, |ui| {
                        let mut header_bottom = f32::NEG_INFINITY;
                        let pointer = ui.input(|input| input.pointer.hover_pos());
                        let mut hovered_row = None;
                        // Reserve the fill behind the text before we know the grid width.
                        let background = pointer.map(|_| ui.painter().add(Shape::Noop));
                        let grid = egui::Grid::new("table")
                            .striped(false)
                            .spacing(spacing)
                            .show(ui, |ui| {
                                for (index, cell) in head.iter().enumerate() {
                                    let rect = self.cell(ui, cell, &header, columns.get(index));
                                    header_bottom = header_bottom.max(rect.bottom());
                                }
                                ui.end_row();
                                for row in rows {
                                    let top = ui.cursor().top();
                                    for (index, cell) in row.iter().enumerate() {
                                        self.cell(ui, cell, &base, columns.get(index));
                                    }
                                    ui.end_row();
                                    let bottom = ui.cursor().top() - spacing.y;
                                    if pointer.is_some_and(|pos| pos.y >= top && pos.y < bottom) {
                                        hovered_row = Some(egui::Rangef::new(top, bottom));
                                    }
                                }
                            });
                        if let (Some(background), Some(row)) = (background, hovered_row) {
                            let rect = Rect::from_x_y_ranges(grid.response.rect.x_range(), row);
                            if ui.rect_contains_pointer(rect) {
                                ui.painter().set(
                                    background,
                                    Shape::rect_filled(rect, self.radius, self.palette.hover),
                                );
                            }
                        }
                        // The header's rule, midway to the first row.
                        if header_bottom.is_finite() && !rows.is_empty() {
                            let y = ui
                                .painter()
                                .round_to_pixel_center(header_bottom + spacing.y / 2.0);
                            ui.painter().hline(
                                grid.response.rect.x_range(),
                                y,
                                Stroke::new(
                                    Chrome::of(ui.ctx()).style.hairline_width as f32,
                                    self.palette.separator,
                                ),
                            );
                        }
                    });
            });
    }

    /// The width of each line of a table cell.
    fn lines(&self, ui: &Ui, cell: &Inline, base: &Base) -> Vec<f32> {
        self.layout(ui, cell, base, &[])
            .map(|(galley, _)| galley.rows.iter().map(|row| row.size.x).collect())
            .unwrap_or_default()
    }

    /// One table cell; an empty one still takes its column. `column` is the
    /// share of the spare room that goes before each line, and the width.
    fn cell(
        &mut self,
        ui: &mut Ui,
        cell: &Inline,
        base: &Base,
        column: Option<&(f32, f32)>,
    ) -> Rect {
        let leads: Vec<f32> = match column {
            Some(&(share, widest)) if share > 0.0 => self
                .lines(ui, cell, base)
                .into_iter()
                .map(|width| (share * (widest - width)).max(0.0))
                .collect(),
            _ => Vec::new(),
        };
        match self.inline_after(ui, cell, base, &leads) {
            Some(rect) => rect,
            None => ui.label("").rect,
        }
    }
}

/// An image's alt text as its link reads ("Image: a cat").
fn image_label(alt: &str) -> String {
    let alt = alt.trim();
    if alt.is_empty() {
        own("markdown-image-untitled")
    } else {
        own_with("markdown-image", &[("alt", alt)])
    }
}

/// The link under `at` (relative to the galley), if the pointer is on one
/// of its characters rather than merely nearest one.
fn hit<'a>(galley: &Arc<Galley>, at: Vec2, links: &[(Range<usize>, &'a Link)]) -> Option<&'a Link> {
    let index = galley.cursor_from_pos(at).index.0;
    for i in [index, index.saturating_sub(1)] {
        let Some((_, link)) = links.iter().find(|(range, _)| range.contains(&i)) else {
            continue;
        };
        let a = galley.pos_from_cursor(CCursor::new(i));
        let b = galley.pos_from_cursor(CCursor::new(i + 1));
        if (a.top() - b.top()).abs() > 0.5 {
            continue;
        }
        let glyph = Rect::from_min_max(
            pos2(a.left().min(b.left()), a.top()),
            pos2(a.left().max(b.left()), a.bottom()),
        );
        if glyph.contains(at.to_pos2()) {
            return Some(link);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::Document;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    const SAMPLE: &str = "\
# Title

Some **strong** and _slanted_ text with `code` and a [link](https://mixviu.ai/).

- one
- [x] done
  1. nested

> quoted

```
let x = 1;
```

| a | b |
|---|--:|
| 1 | 2 |

---

![a cat](https://track.invalid/p.gif) <script>alert(1)</script>
";

    /// The document, the link `show` reported and the URLs it asked egui
    /// to open.
    struct Seen {
        document: Document,
        clicked: Option<String>,
        opened: Vec<String>,
    }

    fn harness(document: Document) -> Harness<'static, Seen> {
        let mut h = crate::test_harness::configure(Harness::builder())
            .with_size(egui::vec2(520.0, 640.0))
            .build_ui_state(
                |ui, seen: &mut Seen| {
                    if let Some(url) = show(ui, &seen.document) {
                        seen.clicked = Some(url);
                    }
                    ui.ctx().output(|o| {
                        for command in &o.commands {
                            if let egui::OutputCommand::OpenUrl(open) = command {
                                seen.opened.push(open.url.clone());
                            }
                        }
                    });
                },
                Seen {
                    document,
                    clicked: None,
                    opened: Vec::new(),
                },
            );
        h.run();
        h
    }

    /// A press and release at `at`, in one pass, after a hover there.
    fn click_at(h: &mut Harness<'static, Seen>, at: egui::Pos2) {
        h.hover_at(at);
        h.run();
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
        }
        h.run();
    }

    #[test]
    fn every_element_draws_its_text() {
        let h = harness(Document::parse(SAMPLE));
        // The table cells are one-letter labels; the rest are unique.
        for text in [
            "Title",
            "one",
            "done",
            "nested",
            "quoted",
            "let x = 1;",
            "a",
            "2",
        ] {
            assert!(h.query_by_label(text).is_some(), "{text}");
        }
        // The paragraph is one label, its link inside it.
        assert!(
            h.query_by_label("Some strong and slanted text with code and a link.")
                .is_some()
        );
        // Raw HTML is text, never markup; the image is its alt text.
        let tail = format!("{} <script>alert(1)</script>", image_label("a cat"));
        assert!(h.query_by_label(&tail).is_some(), "{tail}");
    }

    #[test]
    fn table_row_fill_follows_the_pointer() {
        let mut h = harness(Document::parse(
            "| Mode | Layout |\n| --- | --- |\n| Preview | Full width |\n| Split | Half width |",
        ));
        let first = h.get_by_label("Preview").rect().center();
        let second = h.get_by_label("Split").rect().center();
        let hover = Chrome::of(&h.ctx).palette.hover;
        let fills = |h: &Harness<'_, Seen>| {
            h.output()
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    Shape::Rect(rect) if rect.fill == hover => Some(rect.rect),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        assert!(fills(&h).is_empty());
        for (over, away) in [(first, second), (second, first)] {
            h.hover_at(over);
            h.step();
            let painted = fills(&h);
            assert_eq!(painted.len(), 1);
            assert!(painted[0].contains(over));
            assert!(!painted[0].contains(away));
        }
        h.hover_at(pos2(480.0, second.y));
        h.step();
        assert!(fills(&h).is_empty());

        h.hover_at(first);
        h.step();
        assert_eq!(fills(&h).len(), 1);
        h.event(egui::Event::PointerGone);
        h.step();
        assert!(fills(&h).is_empty());
    }

    /// Where the glyphs of the text `text` start and end.
    fn drawn(h: &Harness<'_, Seen>, text: &str) -> (f32, f32) {
        drawn_line(h, text, 0)
    }

    fn drawn_line(h: &Harness<'_, Seen>, text: &str, line: usize) -> (f32, f32) {
        h.output()
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                Shape::Text(shape) if shape.galley.text() == text => {
                    let row = shape.galley.rows.get(line)?;
                    let left = shape.pos.x + row.pos.x;
                    let last = row.glyphs.iter().rfind(|glyph| glyph.chr != '\n')?;
                    Some((
                        left + row.glyphs.first()?.pos.x,
                        left + last.pos.x + last.advance_width,
                    ))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("{text} is not drawn"))
    }

    #[test]
    fn table_cells_follow_their_column() {
        let h = harness(Document::parse(
            "| Name | Centred | Amount |\n|:--|:-:|--:|\n| Tea | x | 7 |\n| Longer name | wide centred cell | 1234567 |",
        ));
        let near = |a: f32, b: f32| (a - b).abs() <= 1.5;
        let middle = |(left, right): (f32, f32)| (left + right) / 2.0;

        let left = drawn(&h, "Longer name").0;
        assert!(near(drawn(&h, "Name").0, left));
        assert!(near(drawn(&h, "Tea").0, left));
        let centre = middle(drawn(&h, "wide centred cell"));
        assert!(near(middle(drawn(&h, "Centred")), centre));
        assert!(near(middle(drawn(&h, "x")), centre));
        let right = drawn(&h, "1234567").1;
        assert!(near(drawn(&h, "Amount").1, right));
        assert!(near(drawn(&h, "7").1, right));
        assert!(drawn(&h, "7").0 > drawn(&h, "1234567").0 + 10.0);
    }

    #[test]
    fn each_line_of_a_table_cell_follows_its_column() {
        let h = harness(Document::parse_with_options(
            "| Amount |\n|--:|\n| 7<br>1234567 |\n| 7654321<br>[8](https://mixviu.ai/) |",
            crate::markdown::ParseOptions { readme_html: true },
        ));
        let right = drawn_line(&h, "7\n1234567", 1).1;
        for (text, line) in [("7\n1234567", 0), ("7654321\n8", 0), ("7654321\n8", 1)] {
            let end = drawn_line(&h, text, line).1;
            assert!(
                (end - right).abs() <= 1.5,
                "{text:?} line {line}: {end} {right}"
            );
        }
    }

    #[test]
    fn a_link_in_a_right_aligned_cell_is_where_it_is_drawn() {
        let mut h = harness(Document::parse(
            "| A much wider heading |\n|--:|\n| [docs](https://mixviu.ai/) |",
        ));
        let (left, right) = drawn(&h, "docs");
        assert!((right - drawn(&h, "A much wider heading").1).abs() <= 1.5);
        let rect = h.get_by_label("docs").rect();
        click_at(&mut h, egui::pos2(left - 10.0, rect.center().y));
        assert_eq!(h.state().clicked, None);
        click_at(&mut h, egui::pos2((left + right) / 2.0, rect.center().y));
        assert_eq!(h.state().clicked.as_deref(), Some("https://mixviu.ai/"));
    }

    #[test]
    fn a_click_on_the_link_reports_and_opens_it() {
        let mut h = harness(Document::parse("see [docs](https://mixviu.ai/) here"));
        let rect = h.get_by_label("see docs here").rect();
        // "docs" is characters 4 to 8 of 13: the middle of the label.
        let at = egui::pos2(rect.left() + rect.width() * 0.45, rect.center().y);
        click_at(&mut h, at);
        assert_eq!(h.state().clicked.as_deref(), Some("https://mixviu.ai/"));
        assert_eq!(h.state().opened, ["https://mixviu.ai/"]);
    }

    #[test]
    fn a_click_off_the_link_reports_nothing() {
        let mut h = harness(Document::parse("see [docs](https://mixviu.ai/) here"));
        let rect = h.get_by_label("see docs here").rect();
        click_at(&mut h, egui::pos2(rect.left() + 2.0, rect.center().y));
        assert_eq!(h.state().clicked, None);
        assert!(h.state().opened.is_empty());
    }

    #[test]
    fn a_link_that_cannot_open_is_reported_but_not_opened() {
        let mut h = harness(Document::parse("[run](file:///bin/sh)"));
        let rect = h.get_by_label("run").rect();
        click_at(&mut h, rect.center());
        assert_eq!(h.state().clicked.as_deref(), Some("file:///bin/sh"));
        assert!(h.state().opened.is_empty());
    }
}
