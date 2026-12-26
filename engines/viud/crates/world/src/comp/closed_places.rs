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

#[derive(Default)]
pub struct ClosedPlaces {
    by_app: BTreeMap<Arc<str>, Vec<(SurfaceId, Value)>>,
    by_window: HashMap<SurfaceId, Arc<str>>,
    left_out: usize,
}

impl ClosedPlaces {
    pub fn is_empty(&self) -> bool {
        self.by_app.is_empty()
    }

    /// Closes that came after [`MAX_APPS`] other apps in the pass. Their apps
    /// keep the places saved before.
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
        self.discard(id);
        // A client chooses its app IDs, so both counts are bounded before the
        // row is built, whatever the number of windows that close in a pass.
        match self.by_app.get(app.as_str()) {
            Some(rows) if rows.len() >= MAX_WINDOWS => return,
            None if self.by_app.len() >= MAX_APPS => {
                self.left_out += 1;
                return;
            }
            _ => {}
        }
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
}
