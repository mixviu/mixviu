// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

/// Column ids for the compact representation of a three-column table.
#[derive(Clone, Copy)]
pub struct TwoLine {
    pub left: &'static str,
    pub right: &'static str,
    pub below: &'static str,
}

impl TwoLine {
    /// Allow roughly 18 em for the main field, 9 for the second and 7
    /// for short metadata, including padding. Use the resolved body face.
    pub fn narrow(ui: &Ui) -> bool {
        ui.available_width() < 34.0 * collection::body_font(ui).size
    }

    pub(super) fn active(self, ui: &Ui, columns: &[Column]) -> bool {
        Self::narrow(ui)
            && columns.len() == 3
            && columns
                .iter()
                .all(|c| [self.left, self.right, self.below].contains(&c.id))
    }

    pub(super) fn paint(
        self,
        ui: &mut Ui,
        rows: &dyn Rows,
        index: usize,
        selected: bool,
        texts: &mut Vec<String>,
    ) -> bool {
        let metrics = collection::metrics(ui);
        let style = rows.style(index);
        let rect = ui.max_rect();
        // The two lines belong together: they keep the distance of two lines
        // of text, and the rest of the row is the space to its neighbours.
        let body = collection::body_font(ui);
        let pitch = ui
            .fonts_mut(|fonts| fonts.row_height(&body))
            .max(metrics.icon);
        let band = (rect.height() - pitch).max(rect.height() / 2.0);
        let mut upper = rect;
        upper.max.y = rect.top() + band;
        let mut lower = rect;
        lower.min.y = rect.bottom() - band;
        let right = rows.cell(index, self.right);
        let weak = style.weak || right.weak;
        // One size for each place in every row; weight and ink tell them apart.
        let font = cell_font(ui, metrics, true, style.strong);
        let ink = collection::row_ink(ui, selected, weak);
        let insets = cell_insets(metrics, right.icons.len());
        let natural = line(ui, &right.text, font, ink, upper.width() - insets, true);
        let width = natural.size().x.ceil() + insets;
        let mut trailing = upper;
        trailing.min.x = (upper.right() - width).max(upper.left());
        upper.max.x = trailing.left();
        let main = rows.cell(index, self.left);
        let below = rows.cell(index, self.below);
        let body_line = |cell: &Cell, width: f32| {
            line(
                ui,
                &cell.text,
                cell_font(ui, metrics, false, style.strong),
                collection::row_ink(ui, selected, style.weak || cell.weak),
                width - cell_insets(metrics, cell.icons.len()),
                true,
            )
        };
        let name = body_line(&main, upper.width());
        let subject = body_line(&below, lower.width());
        let mut elided = false;
        for (id, rect, cell, galley) in [
            (self.left, upper, main, name),
            (self.right, trailing, right, natural),
            (self.below, lower, below, subject),
        ] {
            if rect.is_positive() {
                let mut child = ui.new_child(UiBuilder::new().max_rect(rect));
                child.set_clip_rect(rect.intersect(ui.clip_rect()));
                if !rows.custom(&mut child, index, id) {
                    let align = if id == self.right {
                        Align::End
                    } else {
                        Align::Start
                    };
                    let column = Column::new(id, id).align(align);
                    elided |= paint_cell(
                        &mut child,
                        &cell,
                        &column,
                        style,
                        selected,
                        metrics,
                        Some(galley),
                    );
                }
            } else {
                elided = true;
            }
            if !cell.text.is_empty() {
                texts.push(cell.text);
            }
        }
        elided
    }
}

pub(super) fn height(ui: &Ui) -> f32 {
    let metrics = collection::metrics(ui);
    let font = collection::body_font(ui);
    let line = ui.fonts_mut(|fonts| fonts.row_height(&font));
    let double = Chrome::of(ui.ctx()).style.row_double as f32;
    design::geometry::even_min(double.max(2.0 * (line + metrics.inset)))
}
