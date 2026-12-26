// SPDX-License-Identifier: MIT OR Apache-2.0
//! Window places collected during one protocol pass.

use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};
use surfaces::SurfaceId;

pub const MAX_APPS: usize = 64;
pub const MAX_WINDOWS: usize = 8;
/// Rows built in one pass. Each one searches the open windows, so a window that
/// opens and closes again does not get its share back.
const MAX_BUILT: usize = MAX_APPS * MAX_WINDOWS;

#[derive(Default)]
pub struct ClosedPlaces {
    by_app: BTreeMap<Arc<str>, Vec<(SurfaceId, Value)>>,
    by_window: HashMap<SurfaceId, Arc<str>>,
    built: usize,
    left_out: usize,
}

impl ClosedPlaces {
    pub fn is_empty(&self) -> bool {
        self.by_app.is_empty()
    }

    /// Closes past the limits of the pass: after [`MAX_APPS`] other apps,
    /// [`MAX_WINDOWS`] windows of the same app, or [`MAX_BUILT`] rows.
    pub fn left_out(&self) -> usize {
        self.left_out
    }

    pub fn into_rows(self) -> impl Iterator<Item = Value> {
        self.by_app.into_values().flatten().map(|(_, row)| row)
    }

    pub(crate) fn discard(&mut self, id: SurfaceId) {
        if let Some(prior) = self.by_window.remove(&id) {
            let rows = self.by_app.get_mut(&prior).unwrap();
            rows.retain(|(window, _)| *window != id);
            if rows.is_empty() {
                self.by_app.remove(&prior);
            }
        }
    }

    /// A window can close again under a new app ID in the same pass.
    /// Discard the earlier row before checking room for its replacement.
    pub(crate) fn capture(
        &mut self,
        id: SurfaceId,
        app: String,
        row: impl FnOnce(&str) -> Option<Value>,
    ) {
        // First, so that the row of an earlier close never outlives this one.
        self.discard(id);
        // A client chooses its app IDs and how often a window closes, so every
        // count is bounded before the row is built.
        if self.built >= MAX_BUILT {
            self.left_out += 1;
            return;
        }
        let full = match self.by_app.get(app.as_str()) {
            Some(rows) => rows.len() >= MAX_WINDOWS,
            None => self.by_app.len() >= MAX_APPS,
        };
        if full {
            self.left_out += 1;
            return;
        }
        self.built += 1;
        let Some(row) = row(&app) else {
            return;
        };
        let app = self
            .by_app
            .get_key_value(app.as_str())
            .map_or_else(|| Arc::from(app), |(key, _)| key.clone());
        self.by_app.entry(app.clone()).or_default().push((id, row));
        self.by_window.insert(id, app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keeps_only_the_last_close_for_each_window_and_builds_at_most_eight_rows_per_app() {
        let mut places = ClosedPlaces::default();
        for index in 0..MAX_WINDOWS as u64 {
            places.capture(SurfaceId(index), "term".into(), |_| Some(json!(index)));
        }
        places.capture(SurfaceId(8), "term".into(), |_| panic!("built a ninth row"));
        assert_eq!(places.left_out(), 1);
        places.capture(SurfaceId(0), "term".into(), |_| Some(json!(10)));
        places.capture(SurfaceId(1), "other".into(), |_| Some(json!(11)));
        assert_eq!(
            places.into_rows().collect::<Vec<_>>(),
            vec![
                json!(11),
                json!(2),
                json!(3),
                json!(4),
                json!(5),
                json!(6),
                json!(7),
                json!(10)
            ]
        );
    }

    #[test]
    fn a_pass_builds_no_row_for_a_sixty_fifth_app() {
        let mut places = ClosedPlaces::default();
        for index in 0..MAX_APPS as u64 {
            places.capture(SurfaceId(index), format!("app{index}"), |_| {
                Some(json!(index))
            });
        }
        places.capture(SurfaceId(100), "new".into(), |_| panic!("built a row"));
        // An app that is in the pass still has its room, and a window that
        // changes its app ID gives its own room back first.
        places.capture(SurfaceId(101), "app0".into(), |_| Some(json!(101)));
        assert_eq!(places.left_out(), 1);
        places.capture(SurfaceId(1), "new".into(), |_| Some(json!("new")));
        assert_eq!(places.left_out(), 1);
        let rows: Vec<_> = places.into_rows().collect();
        assert_eq!(rows.len(), MAX_APPS + 1);
        assert!(rows.contains(&json!("new")) && !rows.contains(&json!(1)));
    }

    #[test]
    fn one_window_that_closes_again_and_again_does_not_get_its_share_back() {
        let mut places = ClosedPlaces::default();
        let mut built = 0;
        // Under a new app ID each time, and with a row that is not kept.
        for index in 0..2 * MAX_BUILT {
            places.capture(SurfaceId(1), format!("app{index}"), |_| {
                built += 1;
                (index % 2 == 0).then(|| json!(index))
            });
        }
        assert_eq!(built, MAX_BUILT);
        assert_eq!(places.left_out(), MAX_BUILT);
    }

    #[test]
    fn a_close_past_the_limit_takes_the_earlier_row_of_its_window_with_it() {
        let mut places = ClosedPlaces::default();
        places.capture(SurfaceId(1), "kept".into(), |_| Some(json!(1)));
        places.capture(SurfaceId(2), "app".into(), |_| Some(json!(2)));
        for _ in 2..MAX_BUILT {
            places.capture(SurfaceId(3), "other".into(), |_| None);
        }
        places.capture(SurfaceId(2), "app".into(), |_| panic!("built a row"));
        assert_eq!(places.left_out(), 1);
        assert_eq!(places.into_rows().collect::<Vec<_>>(), vec![json!(1)]);
    }

    #[test]
    fn a_pass_has_room_for_every_window_of_every_app() {
        let mut places = ClosedPlaces::default();
        for index in 0..MAX_BUILT {
            places.capture(
                SurfaceId(index as u64),
                format!("app{}", index % MAX_APPS),
                |_| Some(json!(index)),
            );
        }
        assert_eq!(places.left_out(), 0);
        assert_eq!(places.into_rows().count(), MAX_BUILT);
    }
}
