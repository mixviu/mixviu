// SPDX-License-Identifier: MIT OR Apache-2.0
//! A key held on a control with two states flips it once, not at every
//! auto-repeat. A plain button still answers each repeat.

use egui::accesskit::Role;
use egui::{Event, Key, Modifiers, vec2};
use egui_kittest::{Harness, kittest::Queryable};
use toolkit::button::PushButton;
use toolkit::toggle::{Checkbox, Switch};

#[derive(Default)]
struct State {
    checked: bool,
    on: bool,
    flips: usize,
    presses: usize,
}

fn harness() -> Harness<'static, State> {
    let mut h = Harness::builder()
        .with_size(vec2(320.0, 160.0))
        .with_context_setup(|ctx| toolkit::install(ctx, &toolkit::Theme::embedded()))
        .build_ui_state(
            |ui, s: &mut State| {
                s.flips += usize::from(ui.add(Checkbox::new(&mut s.checked, "Grid")).changed());
                s.flips += usize::from(ui.add(Switch::new(&mut s.on, "Snap")).changed());
                s.presses += usize::from(ui.add(PushButton::secondary("Step")).clicked());
            },
            State::default(),
        );
    h.run_steps(2);
    h
}

/// Egui marks a press without a release in between as a repeat itself, as it
/// does for a real keyboard.
fn key(h: &mut Harness<'_, State>, key: Key, pressed: bool) {
    h.event(Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
    });
    h.run_steps(1);
}

fn hold(h: &mut Harness<'_, State>, held: Key) {
    for _ in 0..6 {
        key(h, held, true);
    }
    key(h, held, false);
}

#[test]
fn a_held_key_flips_a_checkbox_and_a_switch_once() {
    for held in [Key::Space, Key::Enter] {
        for role in [Role::CheckBox, Role::Switch] {
            let mut h = harness();
            h.get_by_role(role).focus();
            h.run_steps(2);
            hold(&mut h, held);
            assert_eq!(h.state().flips, 1, "{held:?} on {role:?}");
            assert!(h.state().checked ^ h.state().on);
            hold(&mut h, held);
            assert_eq!(h.state().flips, 2, "a second press flips it back");
            assert!(!h.state().checked && !h.state().on);
        }
    }
}

#[test]
fn a_pointer_and_an_accessibility_click_each_flip() {
    let mut h = harness();
    h.get_by_role(Role::CheckBox).click();
    h.run_steps(4);
    assert_eq!(h.state().flips, 1, "pointer");
    h.get_by_role(Role::Switch).click_accesskit();
    h.run_steps(2);
    assert_eq!(h.state().flips, 2, "accessibility");
}

#[test]
fn an_accessibility_click_counts_while_a_key_is_held() {
    let ctx = egui::Context::default();
    toolkit::install(&ctx, &toolkit::Theme::embedded());
    let mut checked = false;
    let mut id = None;
    let mut frame = |events: Vec<Event>| {
        let mut flips = 0;
        let input = egui::RawInput {
            events,
            ..Default::default()
        };
        ctx.run_ui(input, |ui| {
            let response = ui.add(Checkbox::new(&mut checked, "Grid"));
            response.request_focus();
            id = Some(response.id);
            flips += usize::from(response.changed());
        })
        .drop_without_applying_deltas();
        (flips, id.unwrap())
    };
    let press = Event::Key {
        key: Key::Space,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    };
    let (_, id) = frame(vec![]);
    assert_eq!(frame(vec![press.clone()]).0, 1);
    assert_eq!(frame(vec![press.clone()]).0, 0, "a repeat alone");
    let click = Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
        action: egui::accesskit::Action::Click,
        target_tree: egui::accesskit::TreeId::ROOT,
        target_node: id.accesskit_id(),
        data: None,
    });
    assert_eq!(frame(vec![press, click]).0, 1, "a repeat and a click");
}

#[test]
fn a_held_key_still_repeats_on_a_plain_button() {
    let mut h = harness();
    h.get_by_label("Step").focus();
    h.run_steps(2);
    hold(&mut h, Key::Space);
    assert_eq!(h.state().presses, 6);
}
