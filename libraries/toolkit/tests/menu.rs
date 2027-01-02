// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Menu-bar behaviour (chrome specification §3.3 and §3.6), driven through
//! the real title bar: open on press, the shared pointer and keyboard
//! highlight, submenus, running commands, hover switching, and the open menu
//! holding back global shortcuts.

#[path = "support/fixture.rs"]
mod fixture;

use design::{Mode, Scheme};
use egui::accesskit::Role;
use egui::{Event, Key, Modifiers, PointerButton, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use fixture::Fixture;
use toolkit::menu::{self, Current, Entry, Menu, Row};

fn window() -> Harness<'static, Fixture> {
    let builder = test_harness::configure(Harness::builder()).with_size(egui::vec2(900.0, 500.0));
    fixture::harness(builder, &fixture::theme(Scheme::Ocean, Mode::Light))
}

fn current<S>(h: &Harness<'_, S>) -> Option<Current> {
    menu::current(&h.ctx)
}

/// The open menu's title and highlighted labels, level by level.
fn path(h: &Harness<'_, Fixture>) -> Option<(String, Vec<Option<String>>)> {
    current(h).map(|c| (c.menu, c.path))
}

fn labels(menu: &str, path: &[Option<&str>]) -> Option<(String, Vec<Option<String>>)> {
    Some((
        menu.to_owned(),
        path.iter().map(|p| p.map(str::to_owned)).collect(),
    ))
}

fn press(h: &mut Harness<'_, Fixture>, key: Key) {
    h.key_press(key);
    h.run();
}

fn open_file(h: &mut Harness<'_, Fixture>) {
    h.get_by_label("File").click();
    h.run();
}

fn pointer(h: &Harness<'_, Fixture>, pos: Pos2, pressed: Option<bool>) {
    h.event(Event::PointerMoved(pos));
    if let Some(pressed) = pressed {
        h.event(Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }
}

#[test]
fn right_click_uses_the_shared_rows_and_escape_dismisses_them() {
    let mut h = test_harness::configure(Harness::builder())
        .with_size(egui::vec2(440.0, 300.0))
        .build_ui_state(
            |ui, picked: &mut Option<String>| {
                let (_, target) =
                    ui.allocate_exact_size(egui::vec2(380.0, 260.0), egui::Sense::click());
                let entries = [Entry::Row(Row::command(
                    "copy",
                    "Copy result",
                    Some("Ctrl+C".into()),
                    true,
                ))];
                if let Some(command) = menu::context(ui, &target, &entries) {
                    *picked = Some(command.into_owned());
                }
            },
            None,
        );
    toolkit::install(&h.ctx, &toolkit::Theme::embedded());
    h.run_steps(3);
    for at in [Pos2::new(50.0, 50.0), Pos2::new(380.0, 251.0)] {
        h.event(Event::PointerMoved(at));
        for pressed in [true, false] {
            h.event(Event::PointerButton {
                pos: at,
                button: PointerButton::Secondary,
                pressed,
                modifiers: Modifiers::NONE,
            });
            h.run();
        }
        assert!(menu::is_open(&h.ctx));
        assert!(
            h.state().is_none(),
            "the opening release must never run a row"
        );
        let row = h.get_by_label("Copy result").rect();
        if at.x < 100.0 {
            assert!(row.left() >= at.x && row.top() >= at.y);
        } else {
            assert!(row.right() <= at.x);
        }
        h.key_press(Key::Escape);
        h.run();
        assert!(!menu::is_open(&h.ctx));
    }
}

#[test]
fn a_menu_covered_by_an_external_modal_stays_closed_after_dismissal() {
    let mut h = test_harness::configure(Harness::builder())
        .with_size(egui::vec2(800.0, 600.0))
        .build_ui_state(
            |ui, modal_open: &mut bool| {
                ui.horizontal(|ui| {
                    let _ = menu::bar(
                        ui,
                        &[Menu {
                            title: "File".into(),
                            entries: vec![Entry::Row(Row::command("test", "Test", None, true))],
                        }],
                    );
                });
                if *modal_open {
                    toolkit::dialog::Dialog::new(egui::Id::unique("external-modal"), "Compose")
                        .show(ui.ctx(), |ui| {
                            ui.label("Message body");
                        });
                }
            },
            false,
        );
    toolkit::install(&h.ctx, &toolkit::Theme::embedded());
    h.run_steps(5);
    h.get_by_label("File").click();
    h.run();
    assert!(menu::is_open(&h.ctx));
    *h.state_mut() = true;
    h.run_steps(5);
    assert!(!menu::is_open(&h.ctx));
    assert!(menu::current(&h.ctx).is_none());
    *h.state_mut() = false;
    h.run_steps(5);
    assert!(!menu::is_open(&h.ctx));
    assert!(menu::current(&h.ctx).is_none());
    h.get_by_label("File").click();
    h.run();
    assert!(menu::is_open(&h.ctx), "the bar can still open a fresh menu");
}

#[test]
fn a_press_opens_the_menu_before_the_release() {
    let mut h = window();
    let at = h.get_by_label("File").rect().center();
    pointer(&h, at, Some(true));
    h.run();
    assert_eq!(path(&h), labels("File", &[None]), "open on press");
    pointer(&h, at, Some(false));
    h.run();
    assert!(
        current(&h).is_some(),
        "the release that ends the opening press does not close it"
    );
    pointer(&h, at, Some(true));
    pointer(&h, at, Some(false));
    h.run();
    assert!(
        current(&h).is_none(),
        "a press on the open menu's title closes it"
    );
}

#[test]
fn down_skips_disabled_rows_and_wraps() {
    let mut h = window();
    open_file(&mut h);
    press(&mut h, Key::ArrowDown);
    assert_eq!(path(&h), labels("File", &[Some("New…")]));
    press(&mut h, Key::ArrowDown);
    assert_eq!(
        path(&h),
        labels("File", &[Some("Open…")]),
        "the disabled row is skipped"
    );
    press(&mut h, Key::ArrowUp);
    press(&mut h, Key::ArrowUp);
    assert_eq!(
        path(&h),
        labels("File", &[Some("Save As…")]),
        "Up wraps to the last enabled row"
    );
}

#[test]
fn right_and_left_move_between_menus_and_submenus() {
    let mut h = window();
    open_file(&mut h);
    for _ in 0..4 {
        press(&mut h, Key::ArrowDown);
    }
    assert_eq!(path(&h), labels("File", &[Some("Open Recent")]));
    press(&mut h, Key::ArrowRight);
    assert_eq!(
        path(&h),
        labels("File", &[Some("Open Recent"), Some("Clear Recent Files")]),
        "into the submenu"
    );
    assert_eq!(current(&h).map(|c| c.depth), Some(1));
    press(&mut h, Key::ArrowLeft);
    assert_eq!(
        path(&h),
        labels("File", &[Some("Open Recent")]),
        "back out, parent still highlighted"
    );
    press(&mut h, Key::ArrowUp);
    press(&mut h, Key::ArrowRight);
    assert_eq!(
        path(&h),
        labels("Edit", &[None]),
        "Right on a command row opens the next menu"
    );
    press(&mut h, Key::ArrowLeft);
    press(&mut h, Key::ArrowLeft);
    assert_eq!(
        path(&h),
        labels("Help", &[None]),
        "Left wraps from File to Help"
    );
    press(&mut h, Key::ArrowRight);
    assert_eq!(
        path(&h),
        labels("File", &[None]),
        "Right wraps from Help to File"
    );
}

fn other_seat(ctx: &egui::Context, other: bool) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("toolkit-other-seat-input"), other));
}

#[test]
fn seat_choice_only_reentry_overrides_the_arrow_at_the_same_position() {
    for (reenter, dx, expected) in [
        (false, 0.0, "file.new"),
        (false, 0.25, "file.new"),
        (true, 0.0, "file.open"),
    ] {
        let mut h = window();
        other_seat(&h.ctx, false);
        open_file(&mut h);
        if reenter {
            menu::popup(&h.ctx, None, None).unwrap();
            menu::open_path(&h.ctx, &["File".into()]).unwrap();
            h.run();
        }
        let open = h.get_by_label("Open…").rect().center();
        h.hover_at(open);
        h.run();
        assert_eq!(path(&h), labels("File", &[Some("Open…")]));
        press(&mut h, Key::ArrowUp);
        assert_eq!(path(&h), labels("File", &[Some("New…")]));
        if reenter {
            h.event(Event::PointerGone);
            h.run();
        }
        h.event(Event::PointerMoved(open + egui::vec2(dx, 0.0)));
        h.run();
        press(&mut h, Key::Enter);
        assert_eq!(h.state().ran, [expected]);
    }
}

#[test]
fn seat_choice_changes_after_four_quarter_pixel_moves() {
    let mut h = window();
    other_seat(&h.ctx, false);
    open_file(&mut h);
    let open = h.get_by_label("Open…").rect().center();
    h.hover_at(open);
    h.run();
    press(&mut h, Key::ArrowUp);
    for n in 1..=4 {
        let dx = n as f32 * 0.25 / h.ctx.pixels_per_point();
        h.event(Event::PointerMoved(open + egui::vec2(dx, 0.0)));
        h.run();
        let label = if n < 4 { "New…" } else { "Open…" };
        assert_eq!(path(&h), labels("File", &[Some(label)]));
    }
    press(&mut h, Key::Enter);
    assert_eq!(h.state().ran, ["file.open"]);
}

#[test]
fn foreign_hover_cannot_choose_an_app_command() {
    for key in [Key::Enter, Key::Space] {
        let mut h = window();
        open_file(&mut h);
        press(&mut h, Key::Home);
        let open = h.get_by_label("Open…").rect().center();
        other_seat(&h.ctx, true);
        h.hover_at(open);
        h.run();
        other_seat(&h.ctx, false);
        press(&mut h, key);
        assert_eq!(h.state().ran, ["file.new"]);
    }
}

#[test]
fn foreign_hover_and_click_can_expand_but_cannot_choose_the_first_child() {
    let mut h = window();
    open_file(&mut h);
    other_seat(&h.ctx, true);
    h.get_by_label("Open Recent").click();
    h.run();
    assert_eq!(current(&h).unwrap().depth, 1);
    other_seat(&h.ctx, false);
    press(&mut h, Key::Enter);
    assert!(h.state().ran.is_empty());
    h.hover_at(h.get_by_label("Clear Recent Files").rect().center());
    h.run();
    press(&mut h, Key::Space);
    assert_eq!(h.state().ran, ["file.clear-recent"]);
}

#[test]
fn seat_choice_stays_with_its_level_after_left() {
    for chose_parent in [true, false] {
        let mut h = window();
        open_file(&mut h);
        if chose_parent {
            for _ in 0..4 {
                press(&mut h, Key::ArrowDown);
            }
            assert_eq!(path(&h), labels("File", &[Some("Open Recent")]));
        }
        other_seat(&h.ctx, true);
        h.get_by_label("Open Recent").click();
        h.run();
        other_seat(&h.ctx, false);
        assert_eq!(current(&h).unwrap().depth, 1);
        if !chose_parent {
            press(&mut h, Key::Home);
        }
        press(&mut h, Key::ArrowLeft);
        press(&mut h, Key::Enter);
        assert_eq!(current(&h).unwrap().depth, usize::from(chose_parent));
    }
}

#[test]
#[cfg(target_os = "linux")]
fn seat_choice_x11_hover_then_return() {
    use raw_window_handle::{
        RawDisplayHandle as Display, RawWindowHandle as Window, XlibDisplayHandle, XlibWindowHandle,
    };
    type Owner = Option<Box<dyn Send + Sync>>;
    type Hook = std::sync::Arc<
        dyn Fn(&egui::Context, egui::ViewportId, Window, Display) -> Owner + Send + Sync,
    >;
    let mut h = window();
    toolkit::decorations::initialise_frame(&h.ctx);
    let hook = h.ctx.data(|d| {
        d.get_temp::<Hook>(egui::Id::unique("toolkit.native-corner-owner"))
            .unwrap()
    });
    let _owner = hook(
        &h.ctx,
        egui::ViewportId::ROOT,
        XlibWindowHandle::new(1).into(),
        XlibDisplayHandle::new(None, 0).into(),
    );
    open_file(&mut h);
    h.hover_at(h.get_by_label("Open…").rect().center());
    h.run();
    press(&mut h, Key::Enter);
    assert_eq!(h.state().ran, ["file.open"]);
}

#[test]
fn foreign_hover_without_seat_information_cannot_authorise_return() {
    let mut h = window();
    open_file(&mut h);
    h.hover_at(h.get_by_label("Open…").rect().center());
    h.run();
    assert_eq!(path(&h), labels("File", &[Some("Open…")]));
    h.event(Event::Text("z".into()));
    h.run();
    press(&mut h, Key::Enter);
    assert!(h.state().ran.is_empty());
    h.event(Event::Text("n".into()));
    h.run();
    press(&mut h, Key::Enter);
    assert_eq!(h.state().ran, ["file.new"]);
}

#[test]
fn enter_runs_the_highlighted_command_and_escape_closes() {
    let mut h = window();
    open_file(&mut h);
    press(&mut h, Key::ArrowDown);
    press(&mut h, Key::ArrowDown);
    press(&mut h, Key::Enter);
    assert_eq!(h.state().ran, ["file.open"]);
    assert!(current(&h).is_none(), "running closes the menus");
    open_file(&mut h);
    press(&mut h, Key::Escape);
    assert!(current(&h).is_none());
    assert_eq!(h.state().ran, ["file.open"]);
}

#[test]
fn space_opens_a_submenu_and_runs_inside_it() {
    let mut h = window();
    open_file(&mut h);
    for _ in 0..4 {
        press(&mut h, Key::ArrowDown);
    }
    press(&mut h, Key::Space);
    press(&mut h, Key::Space);
    assert_eq!(h.state().ran, ["file.clear-recent"]);
}

#[test]
fn clicking_a_row_runs_it_and_a_disabled_row_does_nothing() {
    let mut h = window();
    open_file(&mut h);
    h.get_by_label("New from Clipboard").click();
    h.run();
    assert!(h.state().ran.is_empty());
    open_file(&mut h);
    h.get_by_label("Close All").click();
    h.run();
    assert_eq!(h.state().ran, ["file.close-all"]);
    assert!(current(&h).is_none());
}

#[test]
fn press_drag_release_runs_in_one_gesture() {
    let mut h = window();
    let title = h.get_by_label("File").rect().center();
    pointer(&h, title, Some(true));
    h.run();
    let row = h.get_by_label("Save").rect().center();
    pointer(&h, row, None);
    h.run();
    assert_eq!(
        path(&h),
        labels("File", &[Some("Save")]),
        "the pointer highlights as it drags"
    );
    pointer(&h, row, Some(false));
    h.run();
    assert_eq!(h.state().ran, ["file.save"]);
}

#[test]
fn hovering_another_title_switches_only_while_a_menu_is_open() {
    let mut h = window();
    let edit = h.get_by_label("Edit").rect().center();
    h.hover_at(edit);
    h.run();
    assert!(current(&h).is_none(), "hover alone never opens a menu");
    open_file(&mut h);
    h.hover_at(edit);
    h.run();
    assert_eq!(
        path(&h),
        labels("Edit", &[None]),
        "moving onto another title switches"
    );
    // A resting pointer does not undo keyboard switching.
    press(&mut h, Key::ArrowRight);
    assert_eq!(path(&h), labels("Image", &[None]));
}

#[test]
fn a_press_outside_closes_the_menus() {
    let mut h = window();
    open_file(&mut h);
    let outside = egui::pos2(700.0, 400.0);
    pointer(&h, outside, Some(true));
    pointer(&h, outside, Some(false));
    h.run();
    assert!(current(&h).is_none());
}

#[test]
fn an_outside_press_closes_the_bar_and_reaches_the_underlying_control() {
    let mut h = test_harness::configure(Harness::builder())
        .with_size(egui::vec2(800.0, 600.0))
        .build_ui_state(
            |ui, clicks: &mut usize| {
                ui.horizontal(|ui| {
                    let _ = menu::bar(
                        ui,
                        &[Menu {
                            title: "File".into(),
                            entries: vec![Entry::Row(Row::command("test", "Test", None, true))],
                        }],
                    );
                });
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.add_space(250.0);
                    if ui.button("Underlying control").clicked() {
                        *clicks += 1;
                    }
                });
            },
            0usize,
        );
    toolkit::install(&h.ctx, &toolkit::Theme::embedded());
    h.run_steps(5);
    h.get_by_label("File").click();
    h.run_steps(5);
    let pos = h.get_by_label("Underlying control").rect().center();
    h.event(Event::PointerMoved(pos));
    h.event(Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    h.run_steps(1);
    assert!(!menu::is_open(&h.ctx));
    h.event(Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    h.run_steps(5);
    assert_eq!(*h.state(), 1);
}

/// A click at `pos`, with frames between the press and the release.
fn click<S>(h: &mut Harness<'_, S>, pos: Pos2) {
    for pressed in [true, false] {
        h.event(Event::PointerMoved(pos));
        h.event(Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
        h.run_steps(2);
    }
    h.run_steps(3);
}

/// A window with File, Help (which has the search field) and two text fields.
fn fields() -> Harness<'static, [String; 2]> {
    let h = test_harness::configure(Harness::builder())
        .with_size(egui::vec2(800.0, 600.0))
        .build_ui_state(
            |ui, text: &mut [String; 2]| {
                let row = |id| vec![Entry::Row(Row::command(id, "Test", None, true))];
                let menus = ["File", "Help"].map(|title| Menu {
                    title: title.into(),
                    entries: row(title),
                });
                ui.horizontal(|ui| {
                    let _ = menu::bar_with(ui, &menus, Some(&menu::Search::new(1)));
                });
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.add_space(250.0);
                    for (text, name) in text.iter_mut().zip(["first", "second"]) {
                        ui.add(egui::TextEdit::singleline(text).hint_text(name));
                    }
                });
            },
            Default::default(),
        );
    toolkit::install(&h.ctx, &toolkit::Theme::embedded());
    h
}

#[test]
fn closed_menus_give_the_keyboard_back() {
    for title in ["File", "Help"] {
        for way in [
            "escape",
            "title",
            "outside",
            "row",
            "row by key",
            "drive",
            "second field",
        ] {
            let mut h = fields();
            h.run_steps(5);
            let field = |h: &Harness<'_, [String; 2]>, index: usize| {
                h.get_all_by_role(Role::TextInput)
                    .nth(index)
                    .unwrap()
                    .rect()
                    .center()
            };
            let (first, second) = (field(&h, 0), field(&h, 1));
            click(&mut h, first);
            h.event(Event::Text("a".into()));
            h.run_steps(2);
            assert_eq!(
                h.state()[0],
                "a",
                "{title} {way}: the field has the keyboard"
            );
            let at = h.get_by_label(title).rect().center();
            click(&mut h, at);
            assert!(menu::is_open(&h.ctx), "{title} {way}");
            match way {
                "escape" => h.key_press(Key::Escape),
                "title" => click(&mut h, at),
                "outside" => click(&mut h, egui::pos2(700.0, 550.0)),
                "row" => {
                    let row = h.get_by_label("Test").rect().center();
                    click(&mut h, row);
                }
                "row by key" => {
                    for key in [Key::ArrowDown, Key::Enter] {
                        h.key_press(key);
                        h.run_steps(2);
                    }
                }
                "drive" => assert!(menu::close(&h.ctx)),
                _ => click(&mut h, second),
            }
            h.run_steps(5);
            assert!(!menu::is_open(&h.ctx), "{title} {way}");
            h.event(Event::Text("b".into()));
            h.run_steps(2);
            let want = if way == "second field" {
                ["a", "b"]
            } else {
                ["ab", ""]
            };
            assert_eq!(*h.state(), want, "{title} {way}");
        }
    }
}

#[test]
fn a_dialog_opened_by_a_row_leaves_the_keyboard_to_return() {
    #[derive(Default)]
    struct Window {
        text: String,
        dialog: bool,
        opened: bool,
    }
    for by_key in [false, true] {
        let mut h = test_harness::configure(Harness::builder())
            .with_size(egui::vec2(800.0, 600.0))
            .build_ui_state(
                |ui, state: &mut Window| {
                    let menus = [Menu {
                        title: "Help".into(),
                        entries: vec![Entry::Row(Row::command("about", "About", None, true))],
                    }];
                    let fired = ui
                        .horizontal(|ui| menu::bar_with(ui, &menus, Some(&menu::Search::new(1))))
                        .inner;
                    state.dialog |= fired.is_some();
                    egui::CentralPanel::default().show(ui, |ui| {
                        ui.add_space(250.0);
                        ui.add(egui::TextEdit::singleline(&mut state.text).hint_text("field"));
                    });
                    if state.dialog {
                        egui::Modal::new(egui::Id::unique("dialog")).show(ui.ctx(), |ui| {
                            let close = ui.button("Close");
                            if !state.opened {
                                state.opened = true;
                                close.request_focus();
                            }
                        });
                    }
                },
                Window::default(),
            );
        toolkit::install(&h.ctx, &toolkit::Theme::embedded());
        h.run_steps(5);
        let field = h.get_by_role(Role::TextInput).rect().center();
        click(&mut h, field);
        let title = h.get_by_label("Help").rect().center();
        click(&mut h, title);
        if by_key {
            for key in [Key::ArrowDown, Key::Enter] {
                h.key_press(key);
                h.run_steps(2);
            }
        } else {
            let row = h.get_by_label("About").rect().center();
            click(&mut h, row);
        }
        h.run_steps(3);
        assert!(h.state().dialog, "by key {by_key}");
        assert!(
            h.get_by_label("Close").is_focused(),
            "by key {by_key}: the dialog has the keyboard"
        );
        h.state_mut().dialog = false;
        h.run_steps(5);
        h.event(Event::Text("a".into()));
        h.run_steps(2);
        assert_eq!(h.state().text, "a", "by key {by_key}");
    }
}

#[test]
fn a_field_that_went_away_or_is_disabled_does_not_get_the_keyboard() {
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    enum Field {
        #[default]
        Usable,
        Gone,
        Disabled,
    }
    #[derive(Default)]
    struct Window {
        text: String,
        field: Field,
    }
    for after in [Field::Gone, Field::Disabled] {
        for by_row in [false, true] {
            let mut h = test_harness::configure(Harness::builder())
                .with_size(egui::vec2(800.0, 600.0))
                .build_ui_state(
                    move |ui, state: &mut Window| {
                        let menus = [Menu {
                            title: "Help".into(),
                            entries: vec![Entry::Row(Row::command("hide", "Hide", None, true))],
                        }];
                        let fired = ui
                            .horizontal(|ui| {
                                menu::bar_with(ui, &menus, Some(&menu::Search::new(1)))
                            })
                            .inner;
                        egui::CentralPanel::default().show(ui, |ui| {
                            ui.add_space(250.0);
                            if state.field != Field::Gone {
                                ui.add_enabled(
                                    state.field == Field::Usable,
                                    egui::TextEdit::singleline(&mut state.text).hint_text("field"),
                                );
                            }
                        });
                        // After the field was drawn: the frame in which the
                        // keyboard goes back still finds it in the last one.
                        if fired.is_some() {
                            state.field = after;
                        }
                    },
                    Window::default(),
                );
            toolkit::install(&h.ctx, &toolkit::Theme::embedded());
            h.run_steps(5);
            let field = h.get_by_role(Role::TextInput).rect().center();
            click(&mut h, field);
            h.event(Event::Text("a".into()));
            h.run_steps(2);
            assert_eq!(h.state().text, "a", "{after:?}, by row {by_row}");
            let title = h.get_by_label("Help").rect().center();
            click(&mut h, title);
            assert!(menu::is_open(&h.ctx), "{after:?}, by row {by_row}");
            if by_row {
                for key in [Key::ArrowDown, Key::Enter] {
                    h.key_press(key);
                    h.run_steps(2);
                }
            } else {
                h.state_mut().field = after;
                h.run_steps(2);
                h.key_press(Key::Escape);
            }
            h.run_steps(5);
            assert_eq!(h.state().field, after, "by row {by_row}");
            assert!(!menu::is_open(&h.ctx), "{after:?}, by row {by_row}");
            assert_eq!(
                h.ctx.memory(|m| m.focused()),
                None,
                "{after:?}, by row {by_row}"
            );
            // Nor does it have the keyboard when it is usable again.
            h.state_mut().field = Field::Usable;
            h.run_steps(3);
            h.event(Event::Text("b".into()));
            h.run_steps(2);
            assert_eq!(h.state().text, "a", "{after:?}, by row {by_row}");
        }
    }
}

/// `keys` pressed within one frame.
fn burst(h: &mut Harness<'_, Fixture>, keys: &[Key]) {
    for &key in keys {
        h.event(Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        });
    }
    h.run();
}

#[test]
fn keys_in_one_frame_apply_in_order_each_repeat_counting() {
    let mut h = window();
    open_file(&mut h);
    burst(&mut h, &[Key::ArrowDown, Key::ArrowDown]);
    assert_eq!(
        path(&h),
        labels("File", &[Some("Open…")]),
        "two Downs are two steps"
    );
    burst(&mut h, &[Key::Escape, Key::Enter]);
    assert!(current(&h).is_none(), "Escape closes first");
    assert!(
        h.state().ran.is_empty(),
        "so the Enter after it runs nothing"
    );
}

#[test]
fn shortcuts_match_their_modifiers_exactly() {
    let mut h = window();
    h.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, Key::S);
    h.run();
    h.key_press_modifiers(Modifiers::COMMAND | Modifiers::ALT, Key::W);
    h.run();
    h.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z);
    h.run();
    assert_eq!(
        h.state().ran,
        ["file.save-as", "file.close-all"],
        "never the simpler Ctrl+S, Ctrl+W or Ctrl+Z"
    );
}

#[test]
fn a_menu_taller_than_the_window_scrolls_its_highlight_into_view() {
    let builder = test_harness::configure(Harness::builder()).with_size(egui::vec2(900.0, 200.0));
    let mut h = fixture::harness(builder, &fixture::theme(Scheme::Ocean, Mode::Light));
    open_file(&mut h);
    assert!(
        h.get_by_label("Save As…").rect().bottom() > 200.0,
        "the fixture's File menu overflows"
    );
    press(&mut h, Key::ArrowUp);
    assert_eq!(path(&h), labels("File", &[Some("Save As…")]));
    assert!(
        h.get_by_label("Save As…").rect().bottom() <= 200.0,
        "the last row scrolled into view"
    );
    h.get_by_label("Save As…").click();
    h.run();
    assert_eq!(
        h.state().ran,
        ["file.save-as"],
        "and the pointer reaches it"
    );
}

#[test]
fn a_highlight_on_a_row_that_disappears_is_dropped() {
    let rows = |n: usize| {
        (0..n)
            .map(|i| {
                Entry::Row(Row::command(
                    ["a", "b", "c"][i],
                    ["A", "B", "C"][i],
                    None,
                    true,
                ))
            })
            .collect()
    };
    let model = vec![Menu {
        title: "File".into(),
        entries: rows(3),
    }];
    let mut h = test_harness::configure(Harness::builder())
        .with_size(egui::vec2(400.0, 300.0))
        .build_ui_state(
            |ui, (menus, ran): &mut (Vec<Menu>, Vec<&'static str>)| {
                ui.horizontal(|ui| ran.extend(menu::bar(ui, menus)));
            },
            (model, Vec::new()),
        );
    toolkit::install(&h.ctx, &fixture::theme(Scheme::Ocean, Mode::Light));
    h.run();
    h.get_by_label("File").click();
    h.run();
    h.key_press(Key::ArrowUp);
    h.run();
    assert_eq!(current(&h).map(|c| c.path), Some(vec![Some("C".into())]));
    h.state_mut().0[0].entries = rows(2);
    h.key_press(Key::Enter);
    h.run();
    assert_eq!(
        current(&h).map(|c| c.path),
        Some(vec![None]),
        "the stale highlight is gone, nothing ran"
    );
    assert!(h.state().1.is_empty());
}

fn short_window(scheme: Scheme) -> Harness<'static, Fixture> {
    let builder = test_harness::configure(Harness::builder()).with_size(egui::vec2(900.0, 170.0));
    fixture::harness(builder, &fixture::theme(scheme, Mode::Light))
}

#[test]
fn hovering_the_end_strip_scrolls_an_open_bar_menu() {
    let mut h = short_window(Scheme::Ocean);
    open_file(&mut h);
    let title = h.get_by_label("File").rect();
    let first = h.get_by_label("New…").rect();
    let chrome = toolkit::chrome::Chrome::of(&h.ctx);
    let margin = egui::Frame::menu(&h.ctx.global_style()).total_margin();
    let height = design::geometry::MENU_SCROLL_STRIP;
    let bottom = h.ctx.content_rect().bottom() - chrome.metrics.edge_gap - margin.bottom;
    assert!((first.left() - (title.left() + margin.left)).abs() < 1.0);
    assert!((first.top() - (title.bottom() + margin.top + height)).abs() < 1.0);
    h.hover_at(egui::pos2(first.center().x, bottom - height / 2.0));
    h.run_steps(12);
    assert!(h.get_by_label("New…").rect().top() < first.top());
    assert!(current(&h).is_some());
    assert!(h.state().ran.is_empty());
}

#[test]
fn dragging_a_scroll_bar_keeps_the_menu_open() {
    // Classic has solid bars beside the rows; Pro thin floating ones whose
    // strip lies partly beyond the rows' edge.
    for scheme in [Scheme::Mono, Scheme::Ocean] {
        let mut h = short_window(scheme);
        open_file(&mut h);
        let row = h.get_by_label("New…").rect();
        let s = h.ctx.global_style().spacing.scroll;
        let allocated = if s.floating {
            s.floating_allocated_width
        } else {
            s.bar_inner_margin + s.bar_width + s.bar_outer_margin
        };
        assert!(
            allocated > 0.0,
            "{scheme:?}: the bar has a strip beyond the rows"
        );
        let at = egui::pos2(
            row.right() + allocated - s.bar_outer_margin - 1.0,
            row.center().y,
        );
        pointer(&h, at, Some(true));
        h.run();
        pointer(&h, at + egui::vec2(0.0, 30.0), None);
        h.run_steps(5);
        pointer(&h, at + egui::vec2(0.0, 30.0), Some(false));
        h.run_steps(5);
        assert!(
            current(&h).is_some(),
            "{scheme:?}: a scroll bar release neither closes the menu"
        );
        assert!(h.state().ran.is_empty(), "{scheme:?}: nor runs a row");
    }
}

#[test]
fn the_keyboard_enters_a_submenu_scrolled_out_of_view() {
    let ids = ["r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7", "r8", "r9"];
    let mut entries: Vec<Entry> = ids
        .iter()
        .map(|&id| Entry::Row(Row::command(id, id, None, true)))
        .collect();
    entries.push(Entry::Row(Row::submenu(
        "More",
        vec![
            Entry::Row(Row::command("x", "X", None, true)),
            Entry::Row(Row::command("y", "Y", None, true)),
        ],
    )));
    let model = vec![Menu {
        title: "File".into(),
        entries,
    }];
    let mut h = test_harness::configure(Harness::builder())
        .with_size(egui::vec2(400.0, 170.0))
        .build_ui_state(
            |ui, (menus, ran): &mut (Vec<Menu>, Vec<&'static str>)| {
                ui.horizontal(|ui| ran.extend(menu::bar(ui, menus)));
            },
            (model, Vec::new()),
        );
    toolkit::install(&h.ctx, &fixture::theme(Scheme::Ocean, Mode::Light));
    h.run();
    h.get_by_label("File").click();
    h.run();
    for key in [Key::ArrowUp, Key::ArrowRight] {
        h.event(Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        });
    }
    h.run_steps(5);
    let c = current(&h).expect("open");
    assert_eq!(
        (c.path, c.depth),
        (vec![Some("More".into()), Some("X".into())], 1),
        "the submenu stays open with the keyboard in it"
    );
    h.key_press(Key::ArrowDown);
    h.run_steps(3);
    h.key_press(Key::Enter);
    h.run_steps(3);
    assert_eq!(h.state().1, ["y"], "and takes the next keys");
}

/// A submenu wider than the room on either side of its parent opens below
/// its opener row, leaving that row visible and every command clickable
/// (craft-libs da83c80a3 and 9a68a7676). Before, the left flip was clamped
/// to the window edge and slid over the parent menu, opener row included.
#[test]
fn a_submenu_with_no_room_beside_its_parent_opens_clear_of_its_opener() {
    let opener = "Recent documents opened in the last week";
    let model = vec![Menu {
        title: "File".into(),
        entries: vec![
            Entry::Row(Row::command("new", "New document", None, true)),
            Entry::Row(Row::submenu(
                opener,
                vec![
                    Entry::Row(Row::command("a", "Quarterly report draft one", None, true)),
                    Entry::Row(Row::command("b", "Quarterly report draft two", None, true)),
                ],
            )),
        ],
    }];
    let mut h = test_harness::configure(Harness::builder())
        .with_size(egui::vec2(360.0, 400.0))
        .build_ui_state(
            |ui, (menus, ran): &mut (Vec<Menu>, Vec<&'static str>)| {
                ui.horizontal(|ui| ran.extend(menu::bar(ui, menus)));
            },
            (model, Vec::new()),
        );
    toolkit::install(&h.ctx, &fixture::theme(Scheme::Ocean, Mode::Light));
    h.run();
    h.get_by_label("File").click();
    h.run();
    for key in [Key::ArrowUp, Key::ArrowRight] {
        h.key_press(key);
        h.run_steps(3);
    }
    assert_eq!(
        current(&h).map(|c| c.path.len()),
        Some(2),
        "the submenu is open"
    );
    let row = h.get_by_label(opener).rect();
    let first = h.get_by_label("Quarterly report draft one").rect();
    let second = h.get_by_label("Quarterly report draft two").rect();
    let window = h.ctx.content_rect();
    assert!(
        row.width() + first.width() > window.width() - 40.0,
        "the case needs no room beside the parent: {row:?} {first:?} in {window:?}"
    );
    for item in [first, second] {
        assert!(
            item.top() >= row.bottom() - 0.5,
            "the submenu leaves its opener clear: {item:?} under {row:?}"
        );
        assert!(
            window.contains_rect(item),
            "and stays in the window: {item:?}"
        );
    }
    let pos = second.center();
    h.event(Event::PointerMoved(pos));
    h.run();
    for pressed in [true, false] {
        h.event(Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
        h.run();
    }
    assert_eq!(h.state().1, ["b"], "its commands stay clickable");
}

/// The same no-room submenu, opened from a row near the window's bottom,
/// goes above its opener instead: that side has more room, and the opener
/// row still stays clear.
#[test]
fn a_submenu_with_no_room_beside_or_below_opens_above_its_opener() {
    let opener = "Recent documents opened in the last week";
    let mut entries: Vec<Entry> = ["one", "two", "three", "four", "five", "six"]
        .into_iter()
        .map(|id| Entry::Row(Row::command(id, id, None, true)))
        .collect();
    entries.push(Entry::Row(Row::submenu(
        opener,
        vec![
            Entry::Row(Row::command("a", "Quarterly report draft one", None, true)),
            Entry::Row(Row::command("b", "Quarterly report draft two", None, true)),
        ],
    )));
    let model = vec![Menu {
        title: "File".into(),
        entries,
    }];
    let mut h = test_harness::configure(Harness::builder())
        .with_size(egui::vec2(360.0, 230.0))
        .build_ui_state(
            |ui, (menus, ran): &mut (Vec<Menu>, Vec<&'static str>)| {
                ui.horizontal(|ui| ran.extend(menu::bar(ui, menus)));
            },
            (model, Vec::new()),
        );
    toolkit::install(&h.ctx, &fixture::theme(Scheme::Ocean, Mode::Light));
    h.run();
    h.get_by_label("File").click();
    h.run();
    for key in [Key::ArrowUp, Key::ArrowRight] {
        h.key_press(key);
        h.run_steps(3);
    }
    assert_eq!(
        current(&h).map(|c| c.path.len()),
        Some(2),
        "the submenu is open"
    );
    let row = h.get_by_label(opener).rect();
    let first = h.get_by_label("Quarterly report draft one").rect();
    let second = h.get_by_label("Quarterly report draft two").rect();
    let window = h.ctx.content_rect();
    assert!(
        window.bottom() - row.bottom() < second.bottom() - first.top(),
        "the case needs no room below the opener: {row:?} in {window:?}"
    );
    for item in [first, second] {
        assert!(
            item.bottom() <= row.top() + 0.5,
            "the submenu opens above its opener: {item:?} over {row:?}"
        );
        assert!(
            window.contains_rect(item),
            "and stays in the window: {item:?}"
        );
    }
    let pos = first.center();
    h.event(Event::PointerMoved(pos));
    h.run();
    for pressed in [true, false] {
        h.event(Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
        h.run();
    }
    assert_eq!(h.state().1, ["a"], "its commands stay clickable");
}

#[test]
fn a_submenu_closes_when_its_row_scrolls_out_of_view() {
    let mut h = short_window(Scheme::Ocean);
    open_file(&mut h);
    // Reveal the whole parent row before opening its submenu. Larger text
    // puts it partly below this deliberately short viewport on first open.
    h.hover_at(h.get_by_label("New…").rect().center());
    h.event(Event::MouseWheel {
        source: egui::MouseWheelSource::Unknown,
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, -40.0),
        phase: egui::TouchPhase::Move,
        modifiers: Modifiers::NONE,
    });
    h.run_steps(30);
    assert!(
        h.ctx
            .content_rect()
            .contains_rect(h.get_by_label("Open Recent").rect())
    );
    h.hover_at(h.get_by_label("Open Recent").rect().center());
    h.run();
    assert_eq!(
        current(&h).map(|c| c.path.len()),
        Some(2),
        "hovering shows the submenu"
    );
    h.event(Event::MouseWheel {
        source: egui::MouseWheelSource::Unknown,
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, -2000.0),
        phase: egui::TouchPhase::Move,
        modifiers: Modifiers::NONE,
    });
    // Wheel scrolling animates over several frames.
    h.run_steps(30);
    let bar_bottom = h.get_by_label("File").rect().bottom();
    assert!(
        h.get_by_label("Open Recent").rect().center().y < bar_bottom,
        "the row scrolled up out of view"
    );
    assert_eq!(
        current(&h).map(|c| c.path.len()),
        Some(1),
        "and took its submenu with it"
    );
}

fn open_help(h: &mut Harness<'_, Fixture>) {
    h.get_by_label("Help").click();
    h.run();
}

fn typed(h: &mut Harness<'_, Fixture>, text: &str) {
    h.event(Event::Text(text.to_owned()));
    h.run();
}

#[test]
fn help_opens_with_a_focused_empty_search_that_lists_ranked_matches() {
    let mut h = window();
    open_help(&mut h);
    let field = h.get_by_role(Role::TextInput);
    assert!(
        field.is_focused(),
        "the field has the keyboard as Help opens"
    );
    typed(&mut h, "clo");
    // "Close", "Close All" and "Close Others" start with it.
    let _ = h.get_by_label("File › Close");
    let _ = h.get_by_label("File › Close Others");
    let _ = h.get_by_label("Help").rect();
    press(&mut h, Key::Enter);
    assert_eq!(
        h.state().ran,
        ["file.close"],
        "Enter runs the first enabled result"
    );
    assert!(current(&h).is_none(), "and closes the menus");
    open_help(&mut h);
    assert_eq!(
        h.get_by_role(Role::TextInput).value().as_deref(),
        Some(""),
        "cleared each time it opens"
    );
}

/// A window whose one menu, Help, has a search field above these rows.
fn help_only(
    compact: bool,
    height: f32,
    entries: fn() -> Vec<Entry>,
) -> Harness<'static, Vec<String>> {
    let mut h = test_harness::configure(Harness::builder())
        .with_size(egui::vec2(800.0, height))
        .build_ui_state(
            move |ui, ran: &mut Vec<String>| {
                let menus = [Menu {
                    title: "Help".into(),
                    entries: entries(),
                }];
                ui.horizontal(|ui| {
                    let search = menu::Search::new(0);
                    let fired = if compact {
                        let button = egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(60.0, 24.0));
                        menu::compact_picked(ui, &menus, Some(&search), button)
                    } else {
                        menu::bar_picked(ui, &menus, Some(&search))
                    };
                    ran.extend(fired.map(|(id, _)| id.to_owned()));
                });
            },
            Vec::new(),
        );
    toolkit::install(&h.ctx, &fixture::theme(Scheme::Ocean, Mode::Light));
    h.run();
    h
}

/// Open it: a click on the title, or by path in the compact form.
fn open_help_only(h: &mut Harness<'_, Vec<String>>, compact: bool) {
    if compact {
        menu::open_path(&h.ctx, &["Help".into()]).unwrap();
    } else {
        h.get_by_label("Help").click();
    }
    h.run();
    assert!(h.get_by_role(Role::TextInput).is_focused());
}

fn help_row(id: &'static str) -> Entry {
    Entry::Row(Row::command(id, id, None, true))
}

#[test]
fn menu_search_centres_and_pads_the_hint_and_query() {
    for compact in [false, true] {
        let mut h = help_only(compact, 600.0, || vec![help_row("About")]);
        open_help_only(&mut h, compact);
        let check = |h: &Harness<'_, Vec<String>>, text: &str| {
            let field = h.get_by_role(Role::TextInput).rect();
            let line = h
                .output()
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(t) if t.galley.text() == text => {
                        Some(t.galley.rect.translate(t.pos.to_vec2()))
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing {text:?}, compact={compact}"));
            assert!(
                (line.center().y - field.center().y).abs() <= 1.0
                    && line.left() - field.left() >= f32::from(design::text_field::PADDING_X),
                "{text:?} at {line:?} in {field:?}, compact={compact}"
            );
        };
        check(&h, "Search menus");
        h.event(Event::Text("Abo".into()));
        h.run();
        check(&h, "Abo");
    }
}

/// Where the menu holding the search field ends.
fn help_bottom(h: &Harness<'_, Vec<String>>) -> f32 {
    let mut at = h.get_by_role(Role::TextInput).rect().center();
    let menu = h.ctx.layer_id_at(at).expect("the field is in a menu");
    while h.ctx.layer_id_at(at) == Some(menu) {
        at.y += 1.0;
    }
    at.y
}

#[test]
fn every_row_of_help_shows_below_its_search_field() {
    let entries = || {
        vec![
            help_row("Macros"),
            Entry::Separator,
            help_row("Shortcuts"),
            Entry::Separator,
            help_row("About"),
        ]
    };
    for compact in [false, true] {
        let mut h = help_only(compact, 600.0, entries);
        for id in ["Macros", "Shortcuts", "About"] {
            open_help_only(&mut h, compact);
            let row = h.get_by_label(id).rect();
            assert!(row.bottom() <= help_bottom(&h), "{id}");
            // A row scrolled out of view would leave this press to the window.
            let at = row.center();
            for pressed in [true, false] {
                h.event(Event::PointerMoved(at));
                h.event(Event::PointerButton {
                    pos: at,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                });
                h.run();
            }
            assert!(!menu::is_open(&h.ctx), "{id}");
            assert_eq!(h.state().last().map(String::as_str), Some(id));
        }
        // The menu follows its rows: fewer matches make it shorter.
        open_help_only(&mut h, compact);
        let all = help_bottom(&h);
        h.event(Event::Text("Abo".into()));
        h.run();
        assert!(help_bottom(&h) < all - 20.0);
    }
}

#[test]
fn a_long_help_menu_stays_inside_a_short_window() {
    let entries = || {
        [
            "One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine", "Ten",
        ]
        .map(help_row)
        .into()
    };
    for compact in [false, true] {
        let mut h = help_only(compact, 200.0, entries);
        open_help_only(&mut h, compact);
        let bottom = help_bottom(&h);
        assert!(bottom > 150.0 && bottom < 200.0, "{compact}: {bottom}");
        // Its last row can be brought into view and clicked.
        for _ in 0..10 {
            h.key_press(Key::ArrowDown);
            h.run();
        }
        let row = h.get_by_label("Ten").rect();
        assert!(row.bottom() <= bottom, "{compact}: {row:?}");
        for pressed in [true, false] {
            h.event(Event::PointerMoved(row.center()));
            h.event(Event::PointerButton {
                pos: row.center(),
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            });
            h.run();
        }
        assert_eq!(h.state().last().map(String::as_str), Some("Ten"));
    }
}

#[test]
fn compact_help_keeps_search_and_empty_results_in_the_menu() {
    for style in [design::MenuStyle::Button, design::MenuStyle::Titlebar] {
        let theme =
            fixture::theme(Scheme::Ocean, Mode::Light).with_menus(style, design::MenuSide::Left);
        let mut h = fixture::harness(
            test_harness::configure(Harness::builder()).with_size(egui::vec2(900.0, 500.0)),
            &theme,
        );
        menu::open_path(&h.ctx, &["Help".into()]).unwrap();
        h.run();
        assert!(h.get_by_role(Role::TextInput).is_focused());
        typed(&mut h, "no-such-command-xyz");
        assert!(menu::is_open(&h.ctx));
        assert!(h.get_by_role(Role::TextInput).is_focused());
        menu::close(&h.ctx);
        h.run();
        menu::open_path(&h.ctx, &["Help".into()]).unwrap();
        h.run();
        typed(&mut h, "clo");
        h.get_by_label("File › Close");
        press(&mut h, Key::Enter);
        assert_eq!(h.state().ran, ["file.close"]);
        assert!(!menu::is_open(&h.ctx));
    }
}

#[test]
fn popup_anchors_and_bare_alt_work_with_collapsed_menus() {
    for side in design::MenuSide::ALL {
        let theme =
            fixture::theme(Scheme::Ocean, Mode::Light).with_menus(design::MenuStyle::Button, side);
        let mut h = fixture::harness(
            test_harness::configure(Harness::builder()).with_size(egui::vec2(900.0, 500.0)),
            &theme,
        );
        h.event(Event::ModifiersChanged(Modifiers::ALT));
        h.run_steps(1);
        h.event(Event::ModifiersChanged(Modifiers::NONE));
        h.run();
        assert!(menu::is_open(&h.ctx));
        menu::close(&h.ctx);
        h.run();
        for (requested, x) in [
            (design::MenuSide::Left, None),
            (design::MenuSide::Right, None),
            (side, Some(450.0)),
        ] {
            menu::popup(&h.ctx, Some(requested), x).unwrap();
            h.run();
            let rect = h.get_by_label("File").rect();
            if let Some(x) = x {
                if requested == design::MenuSide::Right {
                    assert!(rect.right() <= x && rect.right() > x - 50.0);
                } else {
                    assert!(rect.left() >= x && rect.left() < x + 50.0);
                }
            } else if requested == design::MenuSide::Left {
                assert!(rect.left() < 50.0);
            } else {
                assert!(rect.left() > 450.0 && rect.right() <= 900.0);
            }
            menu::close(&h.ctx);
            h.run();
        }
    }
}

#[test]
fn alt_gestures_and_focus_loss_do_not_open_menus() {
    for style in [design::MenuStyle::Bar, design::MenuStyle::Button] {
        for gesture in ["click", "secondary", "drag", "wheel", "tab", "focus"] {
            let theme = fixture::theme(Scheme::Ocean, Mode::Light)
                .with_menus(style, design::MenuSide::Left);
            let mut h = fixture::harness(
                test_harness::configure(Harness::builder()).with_size(egui::vec2(900.0, 500.0)),
                &theme,
            );
            let pos = egui::pos2(850.0, 450.0);
            let button = if gesture == "secondary" {
                PointerButton::Secondary
            } else {
                PointerButton::Primary
            };
            if gesture == "drag" {
                h.event(Event::PointerButton {
                    pos,
                    button,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                });
                h.run_steps(1);
            }
            h.event(Event::ModifiersChanged(Modifiers::ALT));
            h.run_steps(1);
            match gesture {
                "click" | "secondary" => {
                    for pressed in [true, false] {
                        h.event(Event::PointerButton {
                            pos,
                            button,
                            pressed,
                            modifiers: Modifiers::ALT,
                        });
                    }
                }
                "drag" => h.event(Event::PointerMoved(pos + egui::vec2(20.0, 20.0))),
                "wheel" => h.event(Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: egui::vec2(0.0, 1.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: Modifiers::ALT,
                }),
                "tab" => {
                    for pressed in [true, false] {
                        h.event(key_event(Key::Tab, pressed, Modifiers::ALT));
                    }
                }
                "focus" => h.event(Event::WindowFocused(false)),
                _ => unreachable!(),
            }
            h.run_steps(1);
            if gesture == "focus" {
                h.event(Event::WindowFocused(true));
                h.run_steps(1);
            }
            if gesture == "drag" {
                h.event(Event::PointerButton {
                    pos,
                    button,
                    pressed: false,
                    modifiers: Modifiers::ALT,
                });
                h.run_steps(1);
            }
            h.event(Event::ModifiersChanged(Modifiers::NONE));
            h.run();
            assert!(!menu::is_open(&h.ctx), "{style:?}: {gesture}");
            h.event(Event::ModifiersChanged(Modifiers::ALT));
            h.run_steps(1);
            h.event(Event::ModifiersChanged(Modifiers::NONE));
            h.run();
            assert!(
                menu::is_open(&h.ctx),
                "a fresh bare Alt still works after {gesture}"
            );
        }
    }
}

#[test]
fn alt_held_when_focus_returns_does_not_open_menus() {
    for focus_first in [true, false] {
        for split_frames in [false, true] {
            let mut h = window();
            h.input_mut().focused = false;
            h.event(Event::WindowFocused(false));
            h.run_steps(2);

            let focus = Event::WindowFocused(true);
            let alt = Event::ModifiersChanged(Modifiers::ALT);
            let [first, second] = if focus_first {
                [focus, alt]
            } else {
                [alt, focus]
            };
            h.input_mut().focused = focus_first || !split_frames;
            h.input_mut().events.push(first);
            if split_frames {
                h.run_steps(2);
            }
            h.input_mut().focused = true;
            h.input_mut().events.push(second);
            h.run_steps(1);
            h.event(Event::ModifiersChanged(Modifiers::NONE));
            h.run();
            assert!(
                !menu::is_open(&h.ctx),
                "focus_first={focus_first}, split_frames={split_frames}"
            );

            h.event(Event::ModifiersChanged(Modifiers::ALT));
            h.run_steps(1);
            h.event(Event::ModifiersChanged(Modifiers::NONE));
            h.run();
            assert!(
                menu::is_open(&h.ctx),
                "focus_first={focus_first}, split_frames={split_frames}"
            );
        }
    }
}

#[test]
fn alt_pressed_after_focus_opens_menus() {
    let focus = || Event::WindowFocused(true);
    let alt = || Event::ModifiersChanged(Modifiers::ALT);
    let none = || Event::ModifiersChanged(Modifiers::NONE);
    // Each inner list is one frame. Alt is down at the end of the last one.
    let cases = [
        (
            "modifiers frames later",
            vec![vec![focus()], vec![], vec![none()], vec![alt()]],
        ),
        ("all in one frame", vec![vec![focus(), none(), alt()]]),
        (
            "held, let go and pressed again",
            vec![vec![focus(), alt(), none(), alt()]],
        ),
        (
            "changed before the focus",
            vec![vec![none(), focus(), none(), alt()]],
        ),
    ];
    for (case, frames) in cases {
        // A second bar on another layer, disabled, shares the window's Alt.
        for second_bar in [false, true] {
            let menus = [Menu {
                title: "File".into(),
                entries: vec![Entry::Row(Row::command("test", "Test", None, true))],
            }];
            let mut h = test_harness::configure(Harness::builder())
                .with_size(egui::vec2(800.0, 600.0))
                .build_ui(move |ui| {
                    ui.horizontal(|ui| menu::bar(ui, &menus));
                    if second_bar {
                        egui::Area::new(egui::Id::unique("second"))
                            .fixed_pos(egui::pos2(200.0, 300.0))
                            .show(ui.ctx(), |ui| {
                                ui.disable();
                                menu::bar(ui, &menus)
                            });
                    }
                });
            toolkit::install(&h.ctx, &toolkit::Theme::embedded());
            h.run_steps(3);
            h.input_mut().focused = false;
            h.event(Event::WindowFocused(false));
            h.run_steps(2);
            h.input_mut().focused = true;
            for events in &frames {
                h.input_mut().events.extend(events.iter().cloned());
                h.run_steps(1);
            }
            assert!(!menu::is_open(&h.ctx), "{case}, second_bar={second_bar}");
            h.event(none());
            h.run_steps(2);
            assert!(menu::is_open(&h.ctx), "{case}, second_bar={second_bar}");
        }
    }
}

/// A window reports the key as well as the modifier state.
#[test]
fn a_tap_of_alt_as_a_window_reports_it_opens_menus() {
    for key in [Key::AltLeft, Key::AltRight] {
        // With `other`, a second key goes down while Alt is held.
        for other in [None, Some(Key::A)] {
            let mut h = window();
            let send = |h: &mut Harness<'_, Fixture>, key, pressed, modifiers| {
                h.event(Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed,
                    repeat: false,
                    modifiers,
                });
            };
            send(&mut h, key, true, Modifiers::NONE);
            h.event(Event::ModifiersChanged(Modifiers::ALT));
            h.run_steps(1);
            // egui marks a second press of a held key as a repeat.
            send(&mut h, key, true, Modifiers::ALT);
            h.run_steps(1);
            if let Some(other) = other {
                send(&mut h, other, true, Modifiers::ALT);
                send(&mut h, other, false, Modifiers::ALT);
                h.run_steps(1);
            }
            send(&mut h, key, false, Modifiers::ALT);
            h.event(Event::ModifiersChanged(Modifiers::NONE));
            h.run();
            assert_eq!(menu::is_open(&h.ctx), other.is_none(), "{key:?}, {other:?}");
        }
    }
}

fn key_event(key: Key, pressed: bool, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: Some(key),
        pressed,
        repeat: false,
        modifiers,
    }
}

/// Linux reports Super as a key and in no modifier.
#[test]
fn alt_with_super_held_does_not_open_menus() {
    for other in [Key::SuperLeft, Key::SuperRight] {
        for super_first in [true, false] {
            let mut h = window();
            if super_first {
                h.event(key_event(other, true, Modifiers::NONE));
                h.run_steps(1);
            }
            h.event(key_event(Key::AltLeft, true, Modifiers::NONE));
            h.event(Event::ModifiersChanged(Modifiers::ALT));
            h.run_steps(1);
            if !super_first {
                h.event(key_event(other, true, Modifiers::ALT));
                h.run_steps(1);
            }
            h.event(key_event(Key::AltLeft, false, Modifiers::ALT));
            h.event(Event::ModifiersChanged(Modifiers::NONE));
            h.run_steps(1);
            h.event(key_event(other, false, Modifiers::NONE));
            h.run();
            assert!(
                !menu::is_open(&h.ctx),
                "{other:?}, super_first={super_first}"
            );
        }
    }
}

/// The modifier stays until the last of the two is up.
#[test]
fn a_tap_of_both_alt_keys_opens_menus() {
    let mut h = window();
    h.event(key_event(Key::AltLeft, true, Modifiers::NONE));
    h.event(Event::ModifiersChanged(Modifiers::ALT));
    h.run_steps(1);
    h.event(key_event(Key::AltRight, true, Modifiers::ALT));
    h.run_steps(1);
    h.event(key_event(Key::AltLeft, false, Modifiers::ALT));
    h.run_steps(1);
    assert!(!menu::is_open(&h.ctx));
    h.event(key_event(Key::AltRight, false, Modifiers::ALT));
    h.event(Event::ModifiersChanged(Modifiers::NONE));
    h.run();
    assert!(menu::is_open(&h.ctx));
}

/// The compositor sends leave and enter when it takes a chord while Alt is down.
#[test]
fn a_chord_the_compositor_takes_does_not_open_menus() {
    for split_frames in [false, true] {
        let mut h = window();
        h.event(key_event(Key::AltLeft, true, Modifiers::NONE));
        h.event(Event::ModifiersChanged(Modifiers::ALT));
        h.run_steps(1);
        for (event, focused) in [
            (Event::ModifiersChanged(Modifiers::NONE), true),
            (Event::WindowFocused(false), false),
            (Event::WindowFocused(true), true),
            (Event::ModifiersChanged(Modifiers::ALT), true),
        ] {
            h.input_mut().focused = focused;
            h.input_mut().events.push(event);
            if split_frames {
                h.run_steps(1);
                assert!(!menu::is_open(&h.ctx), "opened between leave and enter");
            }
        }
        h.run_steps(1);
        h.event(key_event(Key::AltLeft, false, Modifiers::ALT));
        h.event(Event::ModifiersChanged(Modifiers::NONE));
        h.run();
        assert!(!menu::is_open(&h.ctx), "split_frames={split_frames}");

        h.event(key_event(Key::AltLeft, true, Modifiers::NONE));
        h.event(Event::ModifiersChanged(Modifiers::ALT));
        h.run_steps(1);
        h.event(key_event(Key::AltLeft, false, Modifiers::ALT));
        h.event(Event::ModifiersChanged(Modifiers::NONE));
        h.run();
        assert!(
            menu::is_open(&h.ctx),
            "a fresh tap, split_frames={split_frames}"
        );
    }
}

/// As AltGr the key sets no Alt modifier.
#[test]
fn a_tap_of_altgr_does_not_open_menus() {
    let mut h = window();
    h.event(key_event(Key::AltRight, true, Modifiers::NONE));
    h.run_steps(1);
    h.event(key_event(Key::AltRight, false, Modifiers::NONE));
    h.run();
    assert!(!menu::is_open(&h.ctx));
}

#[test]
fn f10_stays_available_to_the_user() {
    for style in [design::MenuStyle::Bar, design::MenuStyle::Button] {
        let mut h = window();
        toolkit::install(
            &h.ctx,
            &fixture::theme(Scheme::Ocean, Mode::Light).with_menus(style, design::MenuSide::Left),
        );
        h.run();
        h.event(Event::Key {
            key: Key::F10,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        });
        h.run_steps(1);
        assert!(!menu::is_open(&h.ctx));
        assert!(h.ctx.input(|i| i.events.iter().any(|event| matches!(
            event,
            Event::Key {
                key: Key::F10,
                pressed: true,
                ..
            }
        ))));
    }
}

#[test]
fn disabled_menus_open_and_empty_submenus_keep_their_bar_shape() {
    for compact in [false, true] {
        let menus = vec![Menu {
            title: "Edit".into(),
            entries: vec![
                Entry::Row(Row::command("cut", "Cut", None, false)),
                Entry::Row(Row::submenu("Open Recent", vec![])),
            ],
        }];
        assert!(!menus[0].entries[1].row().unwrap().is_submenu());
        let mut h = test_harness::configure(Harness::builder())
            .with_size(egui::vec2(800.0, 500.0))
            .build_ui(move |ui| {
                ui.horizontal(|ui| {
                    if compact {
                        let _ = menu::compact_picked(
                            ui,
                            &menus,
                            None,
                            egui::Rect::from_min_size(egui::pos2(10.0, 30.0), egui::Vec2::ZERO),
                        );
                    } else {
                        let _ = menu::bar(ui, &menus);
                    }
                });
            });
        toolkit::install(&h.ctx, &toolkit::Theme::embedded());
        toolkit::drive::install(&h.ctx, "demo");
        h.run();
        let list =
            toolkit::drive::request(&h.ctx, 1, "ui.menu.list", &serde_json::json!({})).unwrap();
        assert!(list.body["menus"][0]["rows"][1].get("submenu").is_none());
        let opened = toolkit::drive::request(
            &h.ctx,
            2,
            "ui.menu.open",
            &serde_json::json!({"path": ["Edit"]}),
        )
        .unwrap();
        assert_eq!(opened.rc, 0);
        h.run();
        assert!(h.get_by_label("Cut").accesskit_node().is_disabled());
        assert_eq!(menu::current(&h.ctx).unwrap().menu, "Edit");
        menu::close(&h.ctx);
        h.run();
        if compact {
            menu::popup(&h.ctx, None, None).unwrap();
            h.run();
        }
        h.get_by_label("Edit").click();
        h.run();
        assert!(h.get_by_label("Cut").accesskit_node().is_disabled());
        assert!(menu::is_open(&h.ctx));
    }
}

#[test]
fn a_forced_popup_can_close_and_reopen_a_bar_path_before_the_next_frame() {
    let mut h = window();
    menu::popup(&h.ctx, None, None).unwrap();
    h.run();
    assert!(menu::close(&h.ctx));
    menu::open_path(
        &h.ctx,
        &[
            "File".into(),
            "Open Recent".into(),
            "Clear Recent Files".into(),
        ],
    )
    .unwrap();
    h.run();
    press(&mut h, Key::Enter);
    assert_eq!(h.state().ran, ["file.clear-recent"]);
}

#[test]
fn space_and_left_right_edit_the_query_while_up_down_move_the_highlight() {
    let mut h = window();
    open_help(&mut h);
    typed(&mut h, "close");
    // A Space key press arrives with its text: the key must not activate.
    h.key_press(Key::Space);
    typed(&mut h, " a");
    assert!(
        h.state().ran.is_empty(),
        "Space never runs a result while typing"
    );
    assert_eq!(
        h.get_by_role(Role::TextInput).value().as_deref(),
        Some("close a"),
        "Space types a space"
    );
    press(&mut h, Key::ArrowLeft);
    assert_eq!(
        path(&h).map(|p| p.0),
        Some("Help".to_owned()),
        "Left stays in the field, Help stays open"
    );
    press(&mut h, Key::ArrowDown);
    assert_eq!(
        path(&h),
        labels("Help", &[Some("File › Close All")]),
        "Down highlights the first result"
    );
    press(&mut h, Key::Enter);
    assert_eq!(h.state().ran, ["file.close-all"]);
}

#[test]
fn nothing_matching_says_so_and_a_click_inside_help_keeps_it_open() {
    let mut h = window();
    open_help(&mut h);
    typed(&mut h, "zzz");
    let empty = h.get_by_role(Role::TextInput).rect();
    let _ = h.get_by_label("No matching commands");
    pointer(&h, empty.center(), Some(true));
    h.run();
    pointer(&h, empty.center(), Some(false));
    h.run();
    assert_eq!(
        path(&h).map(|p| p.0),
        Some("Help".to_owned()),
        "a click in the field keeps Help open"
    );
    press(&mut h, Key::Enter);
    assert!(
        h.state().ran.is_empty(),
        "Enter with no results runs nothing"
    );
}

/// View › Theme, opened by keyboard: Down to the Theme row, Right into it.
fn open_theme(h: &mut Harness<'_, Fixture>) {
    h.get_by_label("View").click();
    h.run();
    press(h, Key::ArrowDown);
    press(h, Key::ArrowDown);
    press(h, Key::ArrowRight);
}

#[test]
fn theme_choices_are_ticked_radio_items_and_a_click_chooses() {
    let mut h = window();
    open_theme(&mut h);
    assert_eq!(path(&h), labels("View", &[Some("Theme"), Some("Ocean")]));
    let toggled = |h: &Harness<'_, Fixture>, label: &str| {
        h.get_by_role_and_label(Role::MenuItemRadio, label)
            .accesskit_node()
            .toggled()
    };
    use egui::accesskit::Toggled;
    assert_eq!(
        toggled(&h, "Session theme"),
        Some(Toggled::True),
        "the session is the default choice"
    );
    assert_eq!(toggled(&h, "Session mode"), Some(Toggled::True));
    assert_eq!(toggled(&h, "Forest"), Some(Toggled::False));
    h.get_by_label("Forest").click();
    h.run();
    assert_eq!(
        h.state().theme,
        toolkit::theme_menu::Choice {
            scheme: Some(design::Scheme::Forest),
            ..Default::default()
        },
        "the click chose Forest"
    );
    assert!(current(&h).is_none(), "and closed the menus");
    open_theme(&mut h);
    assert_eq!(
        toggled(&h, "Forest"),
        Some(Toggled::True),
        "Forest is ticked now"
    );
    assert_eq!(toggled(&h, "Session theme"), Some(Toggled::False));
}

/// Text and then Enter in one frame (one RawInput).
fn type_then_enter(h: &mut Harness<'_, Fixture>, text: &str) {
    let enter = |pressed| Event::Key {
        key: Key::Enter,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
    };
    h.input_mut()
        .events
        .extend([Event::Text(text.to_owned()), enter(true), enter(false)]);
    h.run();
}

#[test]
fn enter_in_the_same_frame_as_typing_acts_on_the_new_query() {
    let mut h = window();
    open_help(&mut h);
    typed(&mut h, "clo");
    type_then_enter(&mut h, "zzz");
    assert!(
        h.state().ran.is_empty(),
        "\"clozzz\" matches nothing, so Enter runs nothing"
    );
    assert_eq!(
        h.get_by_role(Role::TextInput).value().as_deref(),
        Some("clozzz")
    );
    let _ = h.get_by_label("No matching commands");

    let mut h = window();
    open_help(&mut h);
    typed(&mut h, "clo");
    type_then_enter(&mut h, "se a");
    assert_eq!(
        h.state().ran,
        ["file.close-all"],
        "\"close a\" is Close All, not the stale first result Close"
    );
}

/// sol final review, 4: typing, Enter and a press outside Help in one
/// RawInput. The press closes Help this frame; the held-back Enter belongs
/// to Help's field and is dropped, never replayed into the application.
#[test]
fn enter_held_back_for_help_is_dropped_when_a_press_closes_it() {
    let mut h = window();
    open_help(&mut h);
    typed(&mut h, "clo");
    let outside = Pos2::new(450.0, 400.0);
    let enter = |pressed| Event::Key {
        key: Key::Enter,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
    };
    let button = |pressed| Event::PointerButton {
        pos: outside,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    h.input_mut().events.extend([
        Event::Text("se".into()),
        enter(true),
        enter(false),
        Event::PointerMoved(outside),
        button(true),
        button(false),
    ]);
    h.run();
    assert!(current(&h).is_none(), "the press outside closed Help");
    assert!(h.state().ran.is_empty(), "nothing ran: {:?}", h.state().ran);
    // Nothing is left to replay later either.
    h.run_steps(3);
    assert!(
        h.state().ran.is_empty(),
        "nothing ran later: {:?}",
        h.state().ran
    );
}

#[test]
fn search_ranks_label_prefix_word_prefix_contains_then_path() {
    let row = |id: &'static str, label: &str| Entry::Row(Row::command(id, label, None, true));
    let menus = vec![
        Menu {
            title: "Image".into(),
            entries: vec![
                row("a", "Rotate Canvas"),
                row("b", "Canvas Size…"),
                row("c", "Precanvas"),
            ],
        },
        Menu {
            title: "Canvas".into(),
            entries: vec![row("d", "Flip")],
        },
    ];
    let ids: Vec<_> = menu::matching(&menus, "canvas")
        .into_iter()
        .map(|r| r.id.unwrap())
        .collect();
    assert_eq!(ids, ["b", "a", "c", "d"]);
    assert_eq!(menu::matching(&menus, "flip")[0].label, "Canvas › Flip");
    assert!(menu::matching(&menus, "  ").is_empty());
}

#[test]
fn an_open_menu_holds_back_global_shortcuts() {
    let mut h = window();
    h.key_press_modifiers(Modifiers::COMMAND, Key::N);
    h.run();
    assert_eq!(
        h.state().ran,
        ["file.new"],
        "the shortcut works with no menu open"
    );
    open_file(&mut h);
    h.key_press_modifiers(Modifiers::COMMAND, Key::N);
    h.run();
    assert_eq!(
        h.state().ran,
        ["file.new"],
        "but not while a menu has the keyboard"
    );
}

#[path = "support/harness.rs"]
mod test_harness;

/// Three buttons under a menu bar, and a menu that opens at a point. The
/// state says whether that one is open.
fn over_buttons<'a>() -> Harness<'a, bool> {
    let mut h = test_harness::configure(Harness::builder())
        .with_size(egui::vec2(360.0, 400.0))
        .build_ui_state(
            |ui, open: &mut bool| {
                let menu = || Menu {
                    title: "File".into(),
                    entries: ["new", "load", "save"]
                        .map(|id| Entry::Row(Row::command(id, id, None, true)))
                        .to_vec(),
                };
                ui.horizontal(|ui| menu::bar(ui, &[menu()]));
                for label in ["First", "Second", "Third"] {
                    let _ = ui.button(label);
                }
                if *open {
                    let at = egui::Rect::from_min_size(egui::pos2(200.0, 40.0), egui::Vec2::ZERO);
                    menu::anchored(ui, egui::Id::unique("at a point"), at, open, menu(), &[]);
                }
            },
            false,
        );
    toolkit::install(&h.ctx, &fixture::theme(Scheme::Ocean, Mode::Light));
    h.run();
    // Without a menu an arrow does move the focus.
    h.get_by_label("First").focus();
    h.run();
    h.key_press(Key::ArrowDown);
    h.run();
    assert!(h.get_by_label("Second").is_focused());
    h.get_by_label("First").focus();
    h.run();
    h
}

#[test]
fn arrows_in_an_open_title_menu_leave_the_focus_behind_it_alone() {
    let mut h = over_buttons();
    menu::open_path(&h.ctx, &["File".into()]).unwrap();
    h.run();
    for _ in 0..2 {
        h.key_press(Key::ArrowDown);
        h.run_steps(3);
        assert!(h.get_by_label("First").is_focused(), "the focus moved");
    }
    assert_eq!(
        current(&h).map(|c| c.path),
        Some(vec![Some("load".to_owned())]),
        "the highlight moved instead"
    );
    // The menu has no use for these, but they are still not the content's.
    h.key_press_modifiers(Modifiers::SHIFT, Key::ArrowDown);
    h.run_steps(3);
    assert!(h.get_by_label("First").is_focused(), "the focus moved");
}

#[test]
fn tab_after_the_menu_has_closed_in_the_same_frame_still_moves_the_focus() {
    let mut h = over_buttons();
    menu::open_path(&h.ctx, &["File".into()]).unwrap();
    h.run();
    for key in [Key::ArrowDown, Key::Enter, Key::Tab] {
        h.input_mut().events.push(Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        });
    }
    h.run_steps(3);
    assert!(current(&h).is_none(), "Enter closed the menu");
    assert!(h.get_by_label("Second").is_focused());
}

#[test]
fn arrows_in_a_menu_at_a_point_leave_the_focus_behind_it_alone() {
    let mut h = over_buttons();
    *h.state_mut() = true;
    h.run();
    for _ in 0..2 {
        h.key_press(Key::ArrowDown);
        h.run_steps(3);
        assert!(h.get_by_label("First").is_focused(), "the focus moved");
    }
    assert!(*h.state(), "the menu is still open");
    h.key_press(Key::Enter);
    h.run_steps(3);
    assert!(!*h.state(), "Enter ran the highlighted row");
    assert!(h.get_by_label("First").is_focused(), "the focus moved");
}
