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
        height: f32,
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
        let positions: HashMap<_, _> = keys.iter().zip(0..).collect();
        // A list at the top stays there, so new rows show, as long as the
        // anchor's whole row still fits.
        if self.offset == 0.0
            && visible_anchor
                .and_then(|row| positions.get(&self.keys[row]))
                .is_none_or(|&row: &usize| tops[row + 1] <= height)
        {
            return Some(0.0);
        }
        let restore = |row: usize| {
            let &now = positions.get(&self.keys[row])?;
            let cut = self.offset - self.tops[row];
            let height = self.tops[row + 1] - self.tops[row];
            // A row cut by the top edge keeps the same fraction cut. An
            // absolute offset can skip it when the row shrinks.
            let cut = if cut > 0.0 && cut < height {
                cut / height * (tops[now + 1] - tops[now])
            } else {
                cut
            };
            Some((tops[now] + cut).max(0.0))
        };
        Some(
            visible_anchor
                .and_then(|row| {
                    let offset = restore(row)?;
                    let &now = positions.get(&self.keys[row])?;
                    // In a lower body its old place can be out of view. Then
                    // the whole row goes to the bottom edge.
                    Some(if tops[now] >= offset + height {
                        (tops[now + 1] - height).clamp(0.0, tops[now])
                    } else {
                        offset
                    })
                })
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
        assert_eq!(
            view.restore("inbox", None, None, &keys, &tops, view.height),
            Some(48.0)
        );
        assert_eq!(
            view.restore("other", Some("c"), None, &keys, &tops, view.height),
            Some(66.0)
        );
        assert_eq!(
            view.restore("other", None, None, &keys, &tops, view.height),
            Some(0.0)
        );
        let keys = ["a", "b", "div", "c"].map(str::to_owned);
        let tops = [0.0, 24.0, 48.0, 66.0, 90.0];
        assert_eq!(
            view.restore("inbox", None, Some("c"), &keys, &tops, view.height),
            Some(48.0)
        );
        assert_eq!(
            view.restore(
                "inbox",
                None,
                None,
                &["a".to_owned(), "c".to_owned()],
                &[0.0, 24.0, 48.0],
                view.height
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
                view.restore("inbox", None, anchor, &view.keys, &tops, view.height),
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
            view.restore("inbox", None, anchor, &view.keys, &tops, view.height)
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
    fn a_cut_row_keeps_its_fraction_when_rows_arrive_and_shrink() {
        let view = Viewport {
            key: "inbox".into(),
            keys: ["a", "b", "c"].map(str::to_owned).to_vec(),
            tops: vec![0., 48., 96., 144.],
            offset: 36.,
            height: 80.,
            end_sent: false,
        };
        let keys = ["new", "a", "b", "c"].map(str::to_owned);
        let tops = [0., 30., 60., 90., 120.];
        for anchor in [None, Some("a")] {
            assert_eq!(
                view.restore("inbox", None, anchor, &keys, &tops, view.height),
                Some(52.5)
            );
        }
    }

    #[test]
    fn a_list_at_the_top_shows_new_rows_while_its_anchor_fits() {
        let view = Viewport {
            key: "inbox".into(),
            keys: ["a", "b"].map(str::to_owned).to_vec(),
            tops: vec![0., 30., 60.],
            offset: 0.,
            height: 70.,
            end_sent: false,
        };
        let keys = ["new", "a", "b"].map(str::to_owned);
        let tops = [0., 30., 60., 90.];
        let at = |anchor| view.restore("inbox", None, Some(anchor), &keys, &tops, view.height);
        assert_eq!(at("a"), Some(0.));
        // "b" would be cut by the lower edge, so it keeps its place.
        assert_eq!(at("b"), Some(30.));
        // Two lines a row push "b" out; it keeps its place as well.
        let tops = [0., 48., 96.];
        assert_eq!(
            view.restore("inbox", None, Some("b"), &view.keys, &tops, view.height),
            Some(18.)
        );
    }

    #[test]
    fn a_list_at_the_top_counts_the_room_its_header_leaves() {
        // Two lines a row and no header: 30 more points for the rows.
        let view = Viewport {
            key: "inbox".into(),
            keys: ["a", "b", "c", "d"].map(str::to_owned).to_vec(),
            tops: vec![0., 30., 60., 90., 120.],
            offset: 0.,
            height: 180.,
            end_sent: false,
        };
        let tops = [0., 48., 96., 144., 192.];
        let at = |height| view.restore("inbox", None, Some("d"), &view.keys, &tops, height);
        assert_eq!(at(210.), Some(0.));
        assert_eq!(at(180.), Some(54.));
    }

    #[test]
    fn a_lower_body_keeps_the_anchor_in_view() {
        let keys: Vec<_> = (1..=12).map(|i| format!("r{i}")).collect();
        let tops = |row: f32| (0..=12).map(|i| i as f32 * row).collect::<Vec<_>>();
        let view = Viewport {
            key: "inbox".into(),
            keys: keys.clone(),
            tops: tops(30.),
            offset: 0.,
            height: 300.,
            end_sent: false,
        };
        // Row ten sits at 648 to 720 now, in a body of 258.
        assert_eq!(
            view.restore("inbox", None, Some("r10"), &keys, &tops(72.), 258.),
            Some(462.)
        );
        // A row higher than the body shows its top.
        assert_eq!(
            view.restore("inbox", None, Some("r10"), &keys, &tops(72.), 60.),
            Some(648.)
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
                &[0.0, 24.0, 48.0],
                view.height
            ),
            Some(0.0)
        );
    }
}
