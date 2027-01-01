// SPDX-License-Identifier: MIT OR Apache-2.0
use std::collections::HashMap;

#[derive(Clone, Default)]
pub(super) struct Viewport {
    pub key: String,
    pub keys: Vec<String>,
    pub tops: Vec<f32>,
    pub offset: f32,
    pub height: f32,
    pub end_sent: bool,
}

impl Viewport {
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
        let first = self
            .tops
            .partition_point(|top| *top <= self.offset)
            .saturating_sub(1);
        // The anchor keeps its place on screen if its top is in view.
        let visible_anchor = anchor
            .and_then(|anchor| self.keys.iter().position(|key| key == anchor))
            .filter(|row| *row >= first && self.tops[*row] < self.offset + self.height);
        // On reflow keep the same fraction of the first row above the
        // viewport. An absolute offset can skip it when the row shrinks.
        if self.keys == keys
            && !keys.is_empty()
            && visible_anchor.is_none_or(|row| self.tops[row] < self.offset)
        {
            let first = first.min(keys.len() - 1);
            let fraction =
                (self.offset - self.tops[first]) / (self.tops[first + 1] - self.tops[first]);
            return Some(tops[first] + fraction * (tops[first + 1] - tops[first]));
        }
        if self.offset == 0.0 && anchor.is_none() {
            return Some(0.0);
        }
        let positions: HashMap<_, _> = keys.iter().zip(tops).collect();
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
            end_sent: false,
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
    fn reflow_keeps_the_first_row_even_when_its_top_is_far_above_the_clip() {
        let view = Viewport {
            key: "inbox".into(),
            keys: ["a", "b", "now", "c"].map(str::to_owned).to_vec(),
            tops: vec![0., 48., 96., 126., 174.],
            offset: 84.,
            height: 80.,
            end_sent: false,
        };
        let tops = [0., 30., 60., 90., 120.];
        for anchor in [None, Some("a"), Some("b")] {
            assert_eq!(
                view.restore("inbox", None, anchor, &view.keys, &tops),
                Some(52.5)
            );
        }
    }

    #[test]
    fn a_visible_anchor_stays_in_view_when_the_rows_grow() {
        let view = Viewport {
            key: "inbox".into(),
            keys: ["a", "b", "c", "d"].map(str::to_owned).to_vec(),
            tops: vec![0., 30., 60., 90., 120.],
            offset: 30.,
            height: 70.,
            end_sent: false,
        };
        let tops = [0., 48., 96., 144., 192.];
        let at = |anchor| {
            view.restore("inbox", None, anchor, &view.keys, &tops)
                .unwrap()
        };
        // "d" starts 60 below the top of the viewport and keeps that place.
        assert_eq!(at(Some("d")), 84.);
        assert!(144. < at(Some("d")) + view.height);
        // Without an anchor the first row stays, and "d" is pushed out.
        assert_eq!(at(None), 48.);
        assert!(144. >= at(None) + view.height);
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
