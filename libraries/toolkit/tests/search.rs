// SPDX-License-Identifier: MIT OR Apache-2.0
use egui::{Key, KeyboardShortcut, Modifiers, Shape};
use egui_kittest::{
    Harness,
    kittest::{NodeT, Queryable},
};
use toolkit::{
    Action, Registry, Strings,
    action::{Origin, always},
};

#[derive(Default)]
struct App {
    open: bool,
    ran: bool,
}

const NAME: &str = "Save all open files";

fn shortcut(key: Key) -> KeyboardShortcut {
    KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::ALT | Modifiers::SHIFT, key)
}

struct Results {
    registry: Registry<()>,
    chosen: Option<(&'static str, Origin)>,
}

fn results(width: f32, shortcuts: &[KeyboardShortcut]) -> Harness<'static, Results> {
    let mut registry = Registry::new();
    registry.add(Action {
        id: "file.save",
        label: "save",
        menu: None,
        submenu: None,
        group: 0,
        shortcut: shortcuts.first().copied(),
        icon: None,
        enabled: always,
        run: |_| {},
    });
    registry.add_shortcuts("file.save", shortcuts.iter().skip(1).copied());
    let strings = Strings::new("save = Save all open files\n");
    test_harness::configure(Harness::builder())
        .with_size(egui::vec2(width, 600.0))
        .build_ui_state(
            move |ui, state: &mut Results| {
                if let Some(chosen) =
                    toolkit::search::show(ui.ctx(), &state.registry, &(), &strings, true)
                {
                    state.chosen = chosen;
                }
            },
            Results {
                registry,
                chosen: None,
            },
        )
}

fn painted_row<'a, S>(h: &'a Harness<'_, S>, name: &str) -> Vec<&'a str> {
    let row = h.get_by_label(name).rect();
    h.output()
        .shapes
        .iter()
        .filter_map(|clipped| match &clipped.shape {
            Shape::Text(text) if row.contains(text.pos) && !text.galley.elided => {
                Some(text.galley.text())
            }
            _ => None,
        })
        .collect()
}

#[test]
fn two_chords_are_visible_and_the_exact_name_is_clickable() {
    let mut h = results(800.0, &[shortcut(Key::S), shortcut(Key::D)]);
    h.run();
    let keys = format!(
        "{}, {}",
        h.ctx.format_shortcut(&shortcut(Key::S)),
        h.ctx.format_shortcut(&shortcut(Key::D)),
    );
    assert_eq!(painted_row(&h, NAME), [NAME, keys.as_str()]);
    let row = h.get_by_label(NAME);
    assert_eq!(
        row.accesskit_node().description().as_deref(),
        Some(keys.as_str())
    );
    row.click();
    h.run();
    assert_eq!(h.state().chosen, Some(("file.save", Origin::Palette)));
}

#[test]
fn a_command_without_a_chord_shows_only_its_name() {
    let mut h = results(800.0, &[]);
    h.run();
    assert_eq!(painted_row(&h, NAME), [NAME]);
}

#[test]
fn a_narrow_dialog_keeps_the_whole_name_and_hides_the_chords() {
    let mut h = results(176.0, &[shortcut(Key::S), shortcut(Key::D)]);
    h.run();
    assert_eq!(painted_row(&h, NAME), [NAME]);
}

#[test]
fn a_rebound_chord_replaces_the_default_in_search() {
    let mut h = results(800.0, &[shortcut(Key::S)]);
    h.run();
    let default = h.ctx.format_shortcut(&shortcut(Key::S));
    assert_eq!(painted_row(&h, NAME), [NAME, default.as_str()]);
    assert!(
        h.state_mut()
            .registry
            .rebind(&[("file.save".into(), vec!["F2".into()])].into())
            .is_empty()
    );
    h.run();
    assert_eq!(painted_row(&h, NAME), [NAME, "F2"]);
}

#[test]
fn command_search_filters_runs_through_registry_and_dismisses() {
    let mut registry = Registry::new();
    registry.search_action(toolkit::search::command(always, |a: &mut App| {
        a.open = true
    }));
    registry.add(Action {
        id: "file.save",
        label: "save",
        menu: None,
        submenu: None,
        group: 0,
        shortcut: None,
        icon: None,
        enabled: always,
        run: |a| a.ran = true,
    });
    let strings = Strings::new("save = Save document\n");
    let mut app = App::default();
    registry
        .execute("view.search", &mut app, Origin::Bus)
        .unwrap();
    let mut h = test_harness::configure(Harness::builder()).build_ui_state(
        move |ui, app: &mut App| {
            if let Some(chosen) =
                toolkit::search::show(ui.ctx(), &registry, app, &strings, app.open)
            {
                app.open = false;
                if let Some((id, origin)) = chosen {
                    registry.execute(id, app, origin).unwrap();
                    assert_eq!(origin, Origin::Palette);
                }
            }
        },
        app,
    );
    h.run();
    h.get_by_role(egui::accesskit::Role::TextInput)
        .type_text("save");
    h.run();
    h.get_by_label("Save document").click();
    h.run();
    assert!(h.state().ran);
    assert!(!h.state().open);
    h.state_mut().open = true;
    h.run();
    h.key_press(egui::Key::Escape);
    h.run();
    assert!(!h.state().open);
}

#[path = "support/harness.rs"]
mod test_harness;
