// SPDX-License-Identifier: MIT OR Apache-2.0
//! One scene revision's text measurements and painted galleys.
use egui::{Align2, Color32, Context, FontFamily, FontId, Galley, Painter, Pos2};
use std::{cell::RefCell, collections::HashMap, sync::Arc};

#[derive(Eq, Hash, PartialEq)]
struct Key {
    text: String,
    family: FontFamily,
    size: u32,
    width: u32,
    colour: Color32,
}

#[derive(Default)]
struct Entries {
    context: Option<Context>,
    scale: f32,
    atlas_fill: f32,
    pass: u64,
    galleys: HashMap<Key, (Arc<Galley>, u64)>,
    lines: HashMap<String, (FontId, f32, Arc<[String]>)>,
}

#[derive(Default)]
pub(super) struct Text(RefCell<Entries>);

impl Text {
    pub(super) fn begin(&self, ctx: &Context, installing: bool) {
        let pass = ctx.cumulative_pass_nr();
        let scale = ctx.pixels_per_point();
        let fill = ctx.fonts(|fonts| fonts.font_atlas_fill_ratio());
        let mut entries = self.0.borrow_mut();
        // A cleared atlas invalidates the glyph coordinates in every galley.
        // Fonts installed in this pass may bind only in the following one.
        if installing
            || entries.context.as_ref() != Some(ctx)
            || entries.scale != scale
            || fill < entries.atlas_fill
        {
            *entries = Entries::default();
            entries.context = (!installing).then(|| ctx.clone());
            entries.scale = scale;
        }
        entries.atlas_fill = fill;
        if entries.pass != pass {
            // Drop old widths and animation colours even on a long-lived scene.
            entries.galleys.retain(|_, (_, used)| *used + 1 >= pass);
            entries.pass = pass;
        }
    }

    pub(super) fn layout(
        &self,
        ctx: &Context,
        text: &str,
        font: FontId,
        colour: Color32,
        width: f32,
    ) -> Arc<Galley> {
        let key = Key {
            text: text.into(),
            family: font.family.clone(),
            size: font.size.to_bits(),
            width: width.to_bits(),
            colour,
        };
        let mut entries = self.0.borrow_mut();
        let pass = entries.pass;
        let (galley, used) = entries.galleys.entry(key).or_insert_with(|| {
            #[cfg(test)]
            super::work::LAYOUTS.update(|n| n + 1);
            let galley = ctx.fonts_mut(|fonts| fonts.layout(text.into(), font, colour, width));
            (galley, pass)
        });
        *used = pass;
        galley.clone()
    }

    // An instance's authored text and wrap policy are fixed for the revision.
    // Keep only the resulting lines, never all the candidate prefixes.
    pub(super) fn lines(
        &self,
        key: &str,
        font: &FontId,
        width: f32,
        split: impl FnOnce() -> Vec<String>,
    ) -> Arc<[String]> {
        let mut entries = self.0.borrow_mut();
        if let Some((face, room, lines)) = entries.lines.get(key)
            && face == font
            && *room == width
        {
            return lines.clone();
        }
        let lines: Arc<[String]> = split().into();
        entries
            .lines
            .insert(key.into(), (font.clone(), width, lines.clone()));
        lines
    }

    pub(super) fn draw(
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
