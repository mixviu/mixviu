// SPDX-License-Identifier: MIT OR Apache-2.0
//! One scene revision's text measurements and painted galleys.
use egui::{Align2, Color32, Context, FontFamily, FontId, Galley, Painter, Pos2};
use std::{cell::RefCell, collections::HashMap, sync::Arc};

#[cfg(feature = "test-support")]
thread_local! {
    pub static LAYOUTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Eq, Hash, PartialEq)]
struct Key {
    family: FontFamily,
    size: u32,
    width: u32,
    colour: Color32,
}

type Galleys = HashMap<String, (Arc<Galley>, u64)>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineMode {
    Wrap(usize),
    Elide,
}

impl LineMode {
    pub fn of(node: &scene::Node) -> Option<Self> {
        if super::flag(node, "wrap") {
            Some(Self::Wrap(
                super::number(node, "max_lines").unwrap_or(3.) as usize
            ))
        } else {
            super::flag(node, "elide").then_some(Self::Elide)
        }
    }
}

struct LineEntry {
    text: String,
    font: FontId,
    width: f32,
    mode: LineMode,
    lines: Arc<[String]>,
    used: u64,
}

#[derive(Default)]
struct Entries {
    context: Option<Context>,
    viewport: egui::ViewportId,
    scale: f32,
    atlas: Option<Arc<Galley>>,
    pass: u64,
    galleys: HashMap<Key, Galleys>,
    lines: HashMap<String, LineEntry>,
}

#[derive(Default)]
pub struct Text(RefCell<Entries>);

#[cfg(feature = "test-support")]
impl Text {
    pub fn line_count(&self) -> usize {
        self.0.borrow().lines.len()
    }
}

impl Text {
    pub(super) fn atlas(&self, ctx: &Context) -> Arc<Galley> {
        self.0
            .borrow()
            .atlas
            .clone()
            .unwrap_or_else(|| ctx.fonts_mut(|fonts| fonts.layout_job(Default::default())))
    }

    /// Return the held atlas marker so geometry measured with old fonts expires too.
    pub fn begin(&self, ctx: &Context, installing: bool) -> Arc<Galley> {
        let pass = ctx.cumulative_pass_nr();
        let scale = ctx.pixels_per_point();
        let viewport = ctx.viewport_id();
        // epaint 0.37 clears its galley cache when it rebuilds the atlas or
        // replaces the fonts. Refresh this empty job each pass to keep its
        // Arc in that cache, without allocating job data or rasterising glyphs.
        let atlas = ctx.fonts_mut(|fonts| fonts.layout_job(Default::default()));
        let mut entries = self.0.borrow_mut();
        // Fonts installed in this pass may bind only in the following one.
        if installing
            || entries.context.as_ref() != Some(ctx)
            || entries.viewport != viewport
            || entries.scale != scale
            || !entries
                .atlas
                .as_ref()
                .is_some_and(|old| Arc::ptr_eq(old, &atlas))
        {
            *entries = Entries::default();
            entries.context = (!installing).then(|| ctx.clone());
            entries.viewport = viewport;
            entries.scale = scale;
        }
        entries.atlas = Some(atlas.clone());
        if entries.pass != pass {
            // Keep just the entries used in the previous pass.
            entries.galleys.retain(|_, galleys| {
                galleys.retain(|_, (_, used)| *used + 1 >= pass);
                !galleys.is_empty()
            });
            entries.lines.retain(|_, entry| entry.used + 1 >= pass);
            entries.pass = pass;
        }
        atlas
    }

    pub fn layout(
        &self,
        ctx: &Context,
        text: &str,
        font: FontId,
        colour: Color32,
        width: f32,
    ) -> Arc<Galley> {
        let key = Key {
            family: font.family.clone(),
            size: font.size.to_bits(),
            width: width.to_bits(),
            colour,
        };
        let mut entries = self.0.borrow_mut();
        let pass = entries.pass;
        let galleys = entries.galleys.entry(key).or_default();
        if let Some((galley, used)) = galleys.get_mut(text) {
            *used = pass;
            return galley.clone();
        }
        let galley = shape(ctx, plain(text, font, colour, width));
        galleys.insert(text.into(), (galley.clone(), pass));
        galley
    }

    // Keep only the resulting lines, never all the candidate prefixes.
    pub fn lines(
        &self,
        key: &str,
        text: &str,
        font: &FontId,
        width: f32,
        mode: LineMode,
        split: impl FnOnce() -> Vec<String>,
    ) -> Arc<[String]> {
        let mut entries = self.0.borrow_mut();
        let pass = entries.pass;
        if let Some(entry) = entries.lines.get_mut(key)
            && entry.text == text
            && entry.font == *font
            && entry.width == width
            && entry.mode == mode
        {
            entry.used = pass;
            return entry.lines.clone();
        }
        let lines: Arc<[String]> = split().into();
        entries.lines.insert(
            key.into(),
            LineEntry {
                text: text.into(),
                font: font.clone(),
                width,
                mode,
                lines: lines.clone(),
                used: pass,
            },
        );
        lines
    }

    pub fn draw(
        &self,
        painter: &Painter,
        pos: Pos2,
        anchor: Align2,
        text: &str,
        font: FontId,
        colour: Color32,
    ) {
        let galley = self.layout(painter.ctx(), text, font, colour, f32::INFINITY);
        let rect = anchor.anchor_size(pos, galley.size());
        painter.galley(rect.min, galley, colour);
    }
}

pub(crate) fn shape(ctx: &Context, job: egui::text::LayoutJob) -> Arc<Galley> {
    #[cfg(feature = "test-support")]
    LAYOUTS.update(|n| n + 1);
    ctx.fonts_mut(|fonts| fonts.layout_job(job))
}

pub(crate) fn plain(
    text: &str,
    font: FontId,
    colour: Color32,
    width: f32,
) -> egui::text::LayoutJob {
    egui::text::LayoutJob::simple(text.into(), font, colour, width)
}
