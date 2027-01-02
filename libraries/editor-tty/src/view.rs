// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Text to terminal rows. Nothing from a file reaches the terminal as a
//! control character: those are drawn as a reversed letter.

use std::ops::Range;

use edit::text::Text;
use edit::view::{MeasureCfg, Round, clusters, offset_at, visual_of};
use editor_model::model::content_end;

const REVERSE: &str = "\x1b[7m";
const PLAIN: &str = "\x1b[27m";
/// A longer cluster (stacked combining marks) is drawn as one replacement.
const MAX_CLUSTER: usize = 256;

/// The first cell to draw of a line whose caret is at `caret` cells: 0 until
/// the caret nears the right edge, then half a screen at a time.
pub fn first_cell(caret: usize, columns: usize) -> usize {
    if caret + 1 < columns {
        return 0;
    }
    let half = (columns.saturating_sub(1) / 2).max(1);
    (caret / half).saturating_sub(1) * half
}

/// One line of `text` from cell `first`, at most `columns` wide. `<` and `>`
/// say that there is more; `reversed` ranges stand out. `whole_row`: it is
/// drawn from the screen's first column.
pub fn line(
    text: &Text,
    cfg: &MeasureCfg,
    line: usize,
    first: usize,
    columns: usize,
    reversed: &[Range<usize>],
    whole_row: bool,
) -> String {
    let Some(start) = text.line_start(line) else {
        return String::new();
    };
    let end = content_end(text, line);
    let mut row = Row::default();
    let (from, mut cell) = if first == 0 {
        (start, 0)
    } else {
        row.push("<", 1, false);
        let from = offset_at(text, cfg, line, first + 1, Round::Right);
        let cell = visual_of(text, cfg, from).cells;
        // A wide character or tab cut by the edge leaves blanks.
        for _ in first + 1..cell.min(first + columns) {
            row.push(" ", 1, false);
        }
        (from, cell.max(first + 1))
    };
    let mut raw = String::new();
    for c in clusters(text, cfg, from..end, cell) {
        let cells = usize::from(c.cells);
        let marked = reversed.iter().any(|r| r.contains(&c.range.start));
        cell += cells;
        if cell > first + columns {
            row.cut_to(columns.saturating_sub(1));
            row.push(">", 1, false);
            break;
        }
        if cells == 0 {
            continue;
        }
        if c.is_tab {
            for _ in 0..cells {
                row.push(" ", 1, marked);
            }
            continue;
        }
        raw.clear();
        if c.range.len() <= MAX_CLUSTER {
            text.read(c.range, &mut raw);
        }
        match raw.chars().find(|c| c.is_control()) {
            Some(control) => {
                let letter = match control {
                    '\0'..='\x1f' => char::from(control as u8 + b'@'),
                    _ => '?',
                };
                row.push(&format!("{letter:<cells$}"), cells, !marked);
            }
            None if raw.is_empty() => row.push(&format!("{:<cells$}", '?'), cells, !marked),
            None => row.push(&raw, cells, marked),
        }
    }
    row.finish(whole_row)
}

/// Pieces of a row, so that its end can still give way to a `>`.
#[derive(Default)]
struct Row {
    text: String,
    /// End in `text`, cells, reversed.
    pieces: Vec<(usize, usize, bool)>,
}

impl Row {
    fn push(&mut self, s: &str, cells: usize, reversed: bool) {
        self.text.push_str(s);
        self.pieces.push((self.text.len(), cells, reversed));
    }

    fn cut_to(&mut self, cells: usize) {
        let mut used: usize = self.pieces.iter().map(|p| p.1).sum();
        while used > cells {
            let Some(last) = self.pieces.pop() else {
                break;
            };
            used -= last.1;
        }
        self.text.truncate(self.pieces.last().map_or(0, |p| p.0));
        for _ in used..cells {
            self.push(" ", 1, false);
        }
    }

    fn finish(self, whole_row: bool) -> String {
        let mut out = String::with_capacity(self.text.len() + 16);
        let (mut at, mut column, mut on) = (0, 0, false);
        for (end, cells, reversed) in self.pieces {
            if reversed != on {
                out.push_str(if reversed { REVERSE } else { PLAIN });
                on = reversed;
            }
            let piece = &self.text[at..end];
            out.push_str(piece);
            at = end;
            column += cells;
            // Terminals disagree on the width of joined characters (some
            // emoji): say where the next one goes.
            if whole_row && !piece.is_ascii() && piece.chars().nth(1).is_some() {
                out.push_str(&format!("\x1b[{}G", column + 1));
            }
        }
        if on {
            out.push_str(PLAIN);
        }
        out
    }
}

/// A short text as the editor's own text type, one line, for measuring.
pub fn one_line(s: &str) -> Text {
    let clean: String = s.chars().map(|c| if c == '\n' { ' ' } else { c }).collect();
    Text::from_text(&clean).unwrap_or_else(|_| Text::from_text("").expect("empty text"))
}

pub fn width(s: &str) -> usize {
    let text = one_line(s);
    visual_of(&text, &MeasureCfg::default(), text.len()).cells
}

/// `s` in at most `columns` cells, with its control characters drawn.
pub fn fit(s: &str, columns: usize) -> String {
    line(
        &one_line(s),
        &MeasureCfg::default(),
        1,
        0,
        columns,
        &[],
        false,
    )
}

/// The end of `s` in at most `columns` cells: what matters in a path.
pub fn fit_end(s: &str, columns: usize) -> String {
    let text = one_line(s);
    let cfg = MeasureCfg::default();
    let first = visual_of(&text, &cfg, text.len())
        .cells
        .saturating_sub(columns);
    line(&text, &cfg, 1, first, columns, &[], false)
}

/// A reversed bar: `left`, `middle` centred, `right`. The middle gives way.
pub fn bar(left: &str, middle: &str, right: &str, columns: usize) -> String {
    let sides = width(left) + width(right);
    let room = columns.saturating_sub(sides + 2);
    let middle = fit_end(middle, room);
    // The marker and reversed letters do not change a width.
    let used = width(&plain(&middle));
    let before = (columns.saturating_sub(used) / 2)
        .max(width(left) + 1)
        .min(columns.saturating_sub(used + width(right) + 1));
    let mut out = String::from(REVERSE);
    if sides + 2 > columns {
        out.push_str(&format!("{:columns$}", ""));
        return out + PLAIN;
    }
    out.push_str(left);
    out.push_str(&" ".repeat(before - width(left)));
    out.push_str(&plain(&middle));
    out.push_str(&" ".repeat(columns - before - used - width(right)));
    out.push_str(right);
    out + PLAIN
}

/// Without the styles this module adds.
fn plain(s: &str) -> String {
    s.replace(REVERSE, "").replace(PLAIN, "")
}

/// Break at spaces into rows of at most `columns` cells.
pub fn wrap(s: &str, columns: usize) -> Vec<String> {
    let mut rows = vec![String::new()];
    for word in s.split(' ') {
        let row = rows.last_mut().expect("at least one row");
        if row.is_empty() {
            row.push_str(word);
        } else if width(row) + 1 + width(word) <= columns {
            row.push(' ');
            row.push_str(word);
        } else {
            rows.push(word.to_string());
        }
    }
    rows.iter().map(|r| fit(r, columns)).collect()
}
