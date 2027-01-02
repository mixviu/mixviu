// SPDX-License-Identifier: MIT OR Apache-2.0
use std::collections::HashMap;

#[derive(Clone, Default)]
pub(super) struct Viewport {
    pub key: String,
    pub keys: Vec<String>,
    pub tops: Vec<f32>,
    pub offset: f32,
    pub height: f32,
    /// The height the body was given. Unlike `height` it is not measured, so
    /// it compares exactly between two passes.
    pub body: f32,
    /// The person moved the list, in this pass or since it began to shrink.
    pub scrolled: bool,
    pub end_sent: bool,
}

impl Viewport {
    /// Where to open so that `row`, in view before, stays in view in a shorter
    /// body. `offset` is what [`Self::restore`] chose. A row that was out of
    /// view stays out, and so does one that the person scrolls away from
    /// while the body is still getting shorter.
    pub fn keep_in_view(
        &self,
        key: &str,
        row: Option<&str>,
        body: f32,
        offset: Option<f32>,
        keys: &[String],
        tops: &[f32],
    ) -> Option<f32> {
        if self.key != key || self.scrolled || body >= self.body {
            return offset;
        }
        let span = |keys: &[String], tops: &[f32]| {
            let at = keys.iter().position(|key| Some(key.as_str()) == row)?;
            Some((tops[at], tops[at + 1]))
        };
        let seen = span(&self.keys, &self.tops)
            .is_some_and(|(top, end)| top < self.offset + self.height && end > self.offset);
        match span(keys, tops) {
            Some((top, end)) if seen && end > offset.unwrap_or(self.offset) + body => {
                Some((end - body).min(top))
            }
            _ => offset,
        }
    }

    pub fn restore(
        &self,
        key: &str,
        start: Option<&str>,
        anchor: Option<&str>,
        keys: &[String],
        tops: &[f32],
    ) -> Option<f32> {
        if self.key != key {
            return Some(
                start
                    .and_then(|start| keys.iter().position(|key| key == start))
                    .map_or(0.0, |row| tops[row]),
            );
        }
        if self.keys == keys && self.tops == tops {
            return None;
        }
        if self.offset == 0.0 && anchor.is_none() {
            return Some(0.0);
        }
        let first = self
            .tops
            .partition_point(|top| *top <= self.offset)
            .saturating_sub(1);
        let positions: HashMap<_, _> = keys.iter().zip(tops).collect();
        let visible_anchor = anchor
            .and_then(|anchor| self.keys.iter().position(|key| key == anchor))
            .filter(|row| *row >= first && self.tops[*row] < self.offset + self.height);
        let restore = |row: usize| {
            let top = positions.get(&self.keys[row])?;
            Some((**top + self.offset - self.tops[row]).max(0.0))
        };
        Some(
            visible_anchor
                .and_then(restore)
                .or_else(|| {
                    (first..self.keys.len())
                        .chain((0..first.min(self.keys.len())).rev())
                        .find_map(restore)
                })
                .unwrap_or(0.0),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inserted_and_removed_rows_preserve_the_visible_key_and_its_offset() {
        let view = Viewport {
            key: "inbox".into(),
            keys: ["a", "b", "c"].map(str::to_owned).to_vec(),
            tops: vec![0.0, 24.0, 48.0, 72.0],
            offset: 30.0,
            height: 42.0,
            ..Default::default()
        };
        let keys = ["div", "a", "b", "c"].map(str::to_owned);
        let tops = [0.0, 18.0, 42.0, 66.0, 90.0];
        assert_eq!(view.restore("inbox", None, None, &keys, &tops), Some(48.0));
        assert_eq!(
            view.restore("other", Some("c"), None, &keys, &tops),
            Some(66.0)
        );
        assert_eq!(view.restore("other", None, None, &keys, &tops), Some(0.0));
        let keys = ["a", "b", "div", "c"].map(str::to_owned);
        let tops = [0.0, 24.0, 48.0, 66.0, 90.0];
        assert_eq!(
            view.restore("inbox", None, Some("c"), &keys, &tops),
            Some(48.0)
        );
        assert_eq!(
            view.restore(
                "inbox",
                None,
                None,
                &["a".to_owned(), "c".to_owned()],
                &[0.0, 24.0, 48.0]
            ),
            Some(6.0)
        );
    }

    #[test]
    fn a_shorter_body_keeps_only_a_row_that_was_in_view() {
        let keys: Vec<String> = (0..20).map(|n| format!("r{n}")).collect();
        let tops: Vec<f32> = (0..=20).map(|n| n as f32 * 30.0).collect();
        let view = Viewport {
            key: "inbox".into(),
            keys: keys.clone(),
            tops: tops.clone(),
            offset: 42.0,
            height: 300.0,
            body: 300.0,
            ..Default::default()
        };
        let keep = |row, body| view.keep_in_view("inbox", row, body, None, &keys, &tops);
        // Row ten runs from 300 to 330, in view to 342.
        assert_eq!(keep(Some("r10"), 258.0), Some(72.0));
        // A body lower than a row shows the row's top.
        assert_eq!(keep(Some("r10"), 20.0), Some(300.0));
        // Still in view, above it, below it, none, not shorter, other rows.
        for (row, body) in [
            (Some("r5"), 258.0),
            (Some("r0"), 258.0),
            (Some("r12"), 258.0),
            (None, 258.0),
            (Some("gone"), 258.0),
            (Some("r10"), 300.0),
            (Some("r10"), 400.0),
        ] {
            assert_eq!(keep(row, body), None, "{row:?} {body}");
        }
        let scrolled = Viewport {
            scrolled: true,
            ..view.clone()
        };
        assert_eq!(
            scrolled.keep_in_view("inbox", Some("r10"), 258.0, None, &keys, &tops),
            None
        );
        assert_eq!(
            view.keep_in_view("sent", Some("r10"), 258.0, Some(0.0), &keys, &tops),
            Some(0.0)
        );
        // A row came in above it in the same pass: `restore` moved by 30.
        let mut more = keys.clone();
        more.insert(0, "new".into());
        let lower: Vec<f32> = (0..=21).map(|n| n as f32 * 30.0).collect();
        assert_eq!(
            view.keep_in_view("inbox", Some("r10"), 258.0, Some(72.0), &more, &lower),
            Some(102.0)
        );
    }

    #[test]
    fn a_new_first_row_is_visible_at_the_top() {
        let view = Viewport {
            key: "inbox".into(),
            keys: vec!["old".into()],
            tops: vec![0.0, 24.0],
            ..Default::default()
        };
        assert_eq!(
            view.restore(
                "inbox",
                None,
                None,
                &["new".into(), "old".into()],
                &[0.0, 24.0, 48.0]
            ),
            Some(0.0)
        );
    }
}
