// SPDX-License-Identifier: MIT OR Apache-2.0
use world::comp::{TileSlot, TileSplit};
use smithay::utils::Rectangle;

    #[test]
    fn placement_uses_the_density_resolved_window_gap() {
        use settings::view::View;
        let area = Rectangle::new((0, 0).into(), (1000, 800).into());
        for (density, expected) in [("compact", 0), ("comfortable", 0), ("spacious", 8)] {
            let mut values = settings::registry::Values::from([(
                "appearance.density".into(),
                serde_json::json!(density),
            )]);
            for override_gap in [None, Some(0), Some(4)] {
                if let Some(gap) = override_gap {
                    values.insert("window.gaps".into(), serde_json::json!(gap));
                }
                let gap = settings::view::Window::of(&values).gaps as i32;
                let left = TileSlot::Left.rectangle(area, TileSplit::default(), gap);
                let right = TileSlot::Right.rectangle(area, TileSplit::default(), gap);
                assert_eq!(right.loc.x - left.size.w, override_gap.unwrap_or(expected));
            }
        }
    }

