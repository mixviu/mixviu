// SPDX-License-Identifier: MIT OR Apache-2.0
//! A key on a slider with stops goes to the next stop in its direction, also
//! from a value between two stops.

use egui::{Key, Modifiers, vec2};
use egui_kittest::{Harness, kittest::Queryable};
use toolkit::slider::Slider;

/// The value after `key` on a slider of 0 to 102 with a stop at every 5.
fn after(start: f64, modifiers: Modifiers, key: Key) -> f64 {
    let mut h = Harness::builder()
        .with_size(vec2(240.0, 60.0))
        .with_context_setup(|ctx| toolkit::install(ctx, &toolkit::Theme::embedded()))
        .build_ui_state(
            |ui, value: &mut f64| {
                ui.add(Slider::new(value, 0.0..=102.0).snap(5.0).label("Level"));
            },
            start,
        );
    h.run_steps(2);
    h.get_by_label("Level").focus();
    h.run_steps(2);
    assert_eq!(
        h.state().clamp(0.0, 102.0),
        start.clamp(0.0, 102.0),
        "focus alone moves nothing"
    );
    h.key_press_modifiers(modifiers, key);
    h.run_steps(3);
    *h.state()
}

#[test]
fn a_key_goes_to_the_next_stop_in_its_direction() {
    for (start, key, stop) in [
        // On a stop.
        (50.0, Key::ArrowRight, 55.0),
        (50.0, Key::ArrowLeft, 45.0),
        // Between two stops, nearer to either.
        (53.0, Key::ArrowRight, 55.0),
        (53.0, Key::ArrowLeft, 50.0),
        (52.0, Key::ArrowRight, 55.0),
        (52.0, Key::ArrowLeft, 50.0),
        // The upper end is not a stop, and stays within reach.
        (100.0, Key::ArrowRight, 102.0),
        (102.0, Key::ArrowLeft, 100.0),
        (102.0, Key::ArrowRight, 102.0),
        (0.0, Key::ArrowLeft, 0.0),
        // A value from outside the range starts at the end where it is drawn.
        (-1.0, Key::ArrowRight, 5.0),
        (106.0, Key::ArrowLeft, 100.0),
    ] {
        let end = after(start, Modifiers::NONE, key);
        assert_eq!(end, stop, "{key:?} from {start}");
    }
}

#[test]
fn shift_moves_by_many_stops() {
    assert_eq!(after(20.0, Modifiers::SHIFT, Key::ArrowRight), 70.0);
    assert_eq!(after(22.0, Modifiers::SHIFT, Key::ArrowRight), 70.0);
}
