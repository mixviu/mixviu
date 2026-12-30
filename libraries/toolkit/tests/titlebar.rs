// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The client-side title bar's window behaviour: each caption button sends
//! its viewport command, the free bar maximizes on double-click, and its
//! menus come from the registry.
use egui::{ViewportCommand, ViewportId};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use toolkit::action::{Registry, always};
use toolkit::{Icon, Strings, Theme, titlebar};

const FTL: &str = "menu-file = File\ncmd-quit = Quit\n";

#[cfg(all(target_os = "linux", feature = "shadow"))]
#[path = "../../../vendor/eframe/src/native/keyboard.rs"]
mod native_keyboard;

#[test]
fn minimum_window_keeps_menu_tail_and_captions_disjoint() {
    let mut registry = registry();
    for (id, label) in [
        ("help.macros", "macros"),
        ("view.search", "search"),
        ("help.keys", "keys"),
        ("view.mode", "mode"),
    ] {
        registry.add(toolkit::Action {
            id,
            label,
            menu: None,
            submenu: None,
            group: 0,
            shortcut: None,
            icon: None,
            enabled: always,
            run: |_| {},
        });
    }
    let strings = Strings::new(&format!(
        "{FTL}macros = Macros\nsearch = Search\nkeys = Keys\nmode = Mode\n"
    ));
    let theme = Theme::for_context(design::DesignContext {
        scheme: design::Scheme::Forest,
        mode: design::Mode::Dark,
        ..Default::default()
    })
    .framed(
        design::RequestedDecorations::Client,
        design::CaptionSide::Right,
    )
    .with_menus(design::MenuStyle::Bar, design::MenuSide::Left);
    let mut h = test_harness::configure(Harness::builder())
        .with_size(egui::vec2(320.0, 200.0))
        .with_context_setup(move |ctx| {
            test_harness::reduced_motion(ctx);
            toolkit::install(ctx, &theme);
        })
        .build_ui(move |ui| {
            let viewport = ui.ctx().content_rect();
            let mut root = ui.new_child(egui::UiBuilder::new().max_rect(viewport));
            titlebar::show_bar(
                &mut root,
                "Terminal",
                Some(Icon::FileTerminal),
                &registry,
                &(),
                &strings,
                &[],
            );
        });
    h.run();
    let rects: Vec<_> = [
        "Menus", "Macros", "Search", "Keys", "Mode", "Minimize", "Maximize", "Close",
    ]
    .map(|label| (label, h.get_by_label(label).rect()))
    .into();
    for (i, (name, rect)) in rects.iter().enumerate() {
        for (other, next) in &rects[i + 1..] {
            assert!(
                rect.right() <= next.left() + 0.1 || next.right() <= rect.left() + 0.1,
                "{name} {rect:?} overlaps {other} {next:?}"
            );
        }
    }
}

fn registry() -> Registry<()> {
    let mut r = Registry::new();
    r.add(toolkit::Action {
        id: "file.quit",
        label: "cmd-quit",
        menu: Some("menu-file"),
        submenu: None,
        group: 0,
        shortcut: None,
        icon: None,
        enabled: always,
        run: |_| {},
    });
    r
}

#[test]
fn tab_and_shift_tab_cycle_only_through_content() {
    for style in [design::MenuStyle::Bar, design::MenuStyle::Button] {
        let registry = registry();
        let strings = Strings::new(FTL);
        let mut selected = 0;
        let options = vec!["One".into(), "Two".into()];
        let mut h = test_harness::configure(Harness::builder())
            .with_size(egui::vec2(640.0, 240.0))
            .with_context_setup(move |ctx| {
                toolkit::install(
                    ctx,
                    &Theme::embedded()
                        .framed(design::Decorations::Client, design::CaptionSide::Right)
                        .with_menus(style, design::MenuSide::Left),
                );
            })
            .build_ui(move |ui| {
                titlebar::show_with(
                    ui,
                    "Demo",
                    Some(Icon::Server),
                    &registry,
                    &(),
                    &strings,
                    &mut [
                        titlebar::Control::Icon {
                            command: "file.quit",
                            icon: Icon::X,
                            selected: false,
                        },
                        titlebar::Control::Combo {
                            id: "workspace",
                            label: "Workspace",
                            selected: &mut selected,
                            options: &options,
                        },
                    ],
                );
                egui::CentralPanel::default().show(ui, |ui| {
                    for index in 0..3 {
                        ui.add(egui::Button::new(format!("Content {index}")));
                    }
                });
            });
        h.run();
        let combo = h.get_by_role(egui::accesskit::Role::ComboBox);
        assert_eq!(
            combo.accesskit_node().label().as_deref(),
            Some("Workspace"),
            "the combo keeps its name"
        );
        assert_eq!(
            combo.accesskit_node().value().as_deref(),
            Some("One"),
            "the choice is the value"
        );
        h.get_by_label("Content 0").click();
        h.run();
        for modifiers in [egui::Modifiers::NONE, egui::Modifiers::SHIFT] {
            let mut seen = std::collections::HashSet::new();
            for _ in 0..24 {
                h.key_press_modifiers(modifiers, egui::Key::Tab);
                h.run();
                if h.ctx.memory(|m| m.focused()).is_some() {
                    assert!(
                        (0..3)
                            .any(|index| h.get_by_label(&format!("Content {index}")).is_focused()),
                        "Tab focused a header control"
                    );
                }
                if let Some(focus) = h.ctx.memory(|m| m.focused()) {
                    seen.insert(focus);
                }
            }
            assert_eq!(
                seen.len(),
                3,
                "header entered traversal: {style:?}, {modifiers:?}: {seen:?}"
            );
        }
        h.get_by_label("Content 0").click();
        h.run();
        h.event(egui::Event::ModifiersChanged(egui::Modifiers::ALT));
        h.run_steps(1);
        h.event(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        h.run();
        let row = if style == design::MenuStyle::Bar {
            "Quit"
        } else {
            "File"
        };
        for modifiers in [egui::Modifiers::NONE, egui::Modifiers::SHIFT] {
            for _ in 0..8 {
                h.key_press_modifiers(modifiers, egui::Key::Tab);
                h.run();
                assert!(toolkit::menu::is_open(&h.ctx));
                assert!(
                    h.query_all_by_label(row).all(|node| !node.is_focused()),
                    "{style:?}, {modifiers:?}"
                );
            }
        }
    }
}

#[test]
fn showing_the_titlebar_restores_the_enclosing_pointer_scope() {
    let registry = registry();
    let strings = Strings::new(FTL);
    let mut h = Harness::builder()
        .with_size(egui::vec2(640.0, 240.0))
        .build_ui(move |ui| {
            let ctx = ui.ctx().clone();
            titlebar::pointer_only(&ctx, true, || {
                titlebar::show(ui, "Demo", None, &registry, &(), &strings);
                let response = ui.add(toolkit::button::IconButton::new(Icon::X));
                assert!(!response.sense.is_focusable());
            });
            let response = ui.add(toolkit::button::IconButton::new(Icon::X));
            assert!(response.sense.is_focusable());
        });
    h.run();
}

fn harness() -> Harness<'static> {
    let registry = registry();
    let strings = Strings::new(FTL);
    let mut harness = test_harness::configure(Harness::builder())
        .with_size(egui::vec2(640.0, 200.0))
        .build_ui(move |ui| {
            // build_ui adds an outer frame; window chrome uses the viewport root.
            let viewport = ui.ctx().content_rect();
            let mut root = ui.new_child(egui::UiBuilder::new().max_rect(viewport));
            root.set_clip_rect(viewport);
            let _ = titlebar::show(
                &mut root,
                "Demo",
                Some(Icon::Server),
                &registry,
                &(),
                &strings,
            );
            egui::CentralPanel::default().show(&mut root, |_| {});
            titlebar::edges(&mut root);
        });
    toolkit::install(&harness.ctx, &Theme::embedded());
    harness.run();
    harness
}

fn commands(harness: &Harness<'_>) -> Vec<ViewportCommand> {
    harness
        .output()
        .viewport_output
        .get(&ViewportId::ROOT)
        .map(|v| v.commands.clone())
        .unwrap_or_default()
}

#[test]
fn alt_space_release_does_not_open_the_application_menu() {
    let mut h = harness();
    toolkit::install(
        &h.ctx,
        &Theme::embedded()
            .framed(design::Decorations::Client, design::CaptionSide::Right)
            .with_menus(design::MenuStyle::Bar, design::MenuSide::Left),
    );
    h.run();
    h.event(egui::Event::ModifiersChanged(egui::Modifiers::ALT));
    h.run();
    h.key_press_modifiers(egui::Modifiers::ALT, egui::Key::Space);
    h.run();
    h.event(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
    h.run();
    assert!(!toolkit::menu::is_open(&h.ctx));
    assert_eq!(h.query_all_by_label("Menus").count(), 1);
    // A fresh bare Alt gesture must not stack the app menu over this menu.
    h.event(egui::Event::ModifiersChanged(egui::Modifiers::ALT));
    h.run();
    h.event(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
    h.run();
    assert!(!toolkit::menu::is_open(&h.ctx));
    assert_eq!(h.query_all_by_label("Menus").count(), 1);
    h.key_press(egui::Key::Escape);
    h.run();
    assert!(!toolkit::menu::is_open(&h.ctx));
    assert_eq!(h.query_all_by_label("Menus").count(), 0);
    // The next deliberate bare Alt gesture still opens the app menu.
    h.event(egui::Event::ModifiersChanged(egui::Modifiers::ALT));
    h.run();
    h.event(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
    h.run();
    assert!(toolkit::menu::is_open(&h.ctx));
}

#[cfg(all(target_os = "linux", feature = "shadow"))]
#[test]
fn xkb_group_action_opens_neither_menu_and_never_falls_back_to_space() {
    use winit::keyboard::{Key, KeyCode, NamedKey, NativeKey, PhysicalKey};
    let mut h = harness();
    toolkit::install(
        &h.ctx,
        &Theme::embedded()
            .framed(design::Decorations::Client, design::CaptionSide::Right)
            .with_menus(design::MenuStyle::Bar, design::MenuSide::Left),
    );
    h.run();
    let space = PhysicalKey::Code(KeyCode::Space);
    h.event(egui::Event::ModifiersChanged(egui::Modifiers::ALT));
    h.run();
    // viud's configured grp:alt_space_toggle produces ISO_Next_Group;
    // winit names it GroupNext (or retains its native XKB keysym).
    assert!(native_keyboard::group_action(
        &h.ctx,
        ViewportId::ROOT,
        &Key::Named(NamedKey::GroupNext),
        space,
        true
    ));
    h.run();
    h.event(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
    h.run();
    assert!(native_keyboard::group_action(
        &h.ctx,
        ViewportId::ROOT,
        &Key::Character(" ".into()),
        space,
        false
    ));
    h.run();
    assert!(!toolkit::menu::is_open(&h.ctx));
    assert_eq!(h.query_all_by_label("Menus").count(), 0);
    assert!(!native_keyboard::group_action(
        &h.ctx,
        ViewportId::ROOT,
        &Key::Character(" ".into()),
        space,
        true
    ));
    // A stale press cannot swallow Space after focus leaves the window.
    native_keyboard::group_action(
        &h.ctx,
        ViewportId::ROOT,
        &Key::Named(NamedKey::GroupNext),
        space,
        true,
    );
    native_keyboard::focus_lost(&h.ctx, ViewportId::ROOT);
    assert!(!native_keyboard::group_action(
        &h.ctx,
        ViewportId::ROOT,
        &Key::Character(" ".into()),
        space,
        false
    ));
    h.run();
    h.get_by_label("File").click();
    h.run();
    assert!(toolkit::menu::is_open(&h.ctx));
    native_keyboard::group_action(
        &h.ctx,
        ViewportId::ROOT,
        &Key::Unidentified(NativeKey::Xkb(0xfe08)),
        space,
        true,
    );
    h.run();
    assert!(
        toolkit::menu::is_open(&h.ctx),
        "changing layout preserves an already open app menu"
    );
}

#[test]
fn caption_buttons_send_their_window_commands() {
    for (label, expected) in [
        ("Minimize", ViewportCommand::Minimized(true)),
        ("Maximize", ViewportCommand::Maximized(true)),
        ("Close", ViewportCommand::Close),
    ] {
        let mut h = harness();
        h.get_by_label(label).click();
        h.step();
        assert!(
            commands(&h).contains(&expected),
            "{label}: {:?}",
            commands(&h)
        );
    }
}

#[test]
fn the_menus_come_from_the_registry() {
    let h = harness();
    let _ = h.get_by_label("File");
}

#[test]
fn default_menu_and_caption_positions_keep_the_inner_margin() {
    let h = harness();
    let metrics = toolkit::chrome::Chrome::of(&h.ctx).metrics;
    assert_eq!(
        h.get_by_label("File").rect().left(),
        metrics.title_bar_margin + metrics.mark + metrics.mark_gap,
    );
    assert_eq!(h.get_by_label("Close").rect().right(), 640.0);
}

fn small_drag(h: &mut Harness<'_>, from: egui::Pos2) -> bool {
    h.input_mut().events.push(egui::Event::PointerMoved(from));
    h.step();
    h.input_mut().events.push(egui::Event::PointerButton {
        pos: from,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
    let mut moved = commands(h).contains(&ViewportCommand::StartDrag);
    let to = from + egui::vec2(7.0, 0.0);
    h.input_mut().events.push(egui::Event::PointerMoved(to));
    h.step();
    moved |= commands(h).contains(&ViewportCommand::StartDrag);
    h.input_mut().events.push(egui::Event::PointerButton {
        pos: to,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
    moved || commands(h).contains(&ViewportCommand::StartDrag)
}

#[test]
fn dragging_click_only_chrome_never_moves_the_window() {
    for label in ["File", "Minimize"] {
        let mut h = harness();
        let from = h.get_by_label(label).rect().center();
        assert!(
            !small_drag(&mut h, from),
            "drag from {label} moved the window"
        );
    }
    let mut h = harness();
    assert!(small_drag(&mut h, egui::pos2(200.0, 10.0)));
}

#[test]
fn double_clicking_the_free_bar_maximizes() {
    let mut h = harness();
    // The middle of the bar, clear of the menus and the caption buttons.
    let at = egui::pos2(200.0, 10.0);
    for _ in 0..2 {
        h.input_mut().events.push(egui::Event::PointerMoved(at));
        h.input_mut().events.push(egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
        h.input_mut().events.push(egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
    }
    assert!(
        commands(&h).contains(&ViewportCommand::Maximized(true)),
        "{:?}",
        commands(&h)
    );
}

#[test]
fn titlebar_menu_uses_the_wayland_pointer_position() {
    for wayland in [false, true] {
        design::decorations::with_resolver(
            std::sync::Arc::new(design::decorations::Resolver::new(
                move || design::decorations::SessionFacts {
                    wayland,
                    desktops: "KDE".into(),
                    decoration_global: Some(true),
                },
                || None,
                |_| {},
            )),
            || {
                for (button, mark, opens) in [
                    (egui::PointerButton::Primary, true, true),
                    (egui::PointerButton::Secondary, false, true),
                    (egui::PointerButton::Secondary, true, false),
                    (egui::PointerButton::Primary, false, false),
                ] {
                    let mut h = harness();
                    toolkit::install(
                        &h.ctx,
                        &Theme::embedded()
                            .framed(design::Decorations::Client, design::CaptionSide::Auto),
                    );
                    h.run();
                    let m = toolkit::chrome::Chrome::of(&h.ctx).metrics;
                    let at = egui::pos2(
                        if mark {
                            m.title_bar_margin + m.mark / 2.0
                        } else {
                            200.0
                        },
                        m.title_bar_height / 2.0,
                    );
                    h.input_mut().events.push(egui::Event::PointerMoved(at));
                    h.step();
                    for pressed in [true, false] {
                        h.input_mut().events.push(egui::Event::PointerButton {
                            pos: at,
                            button,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        });
                        h.step();
                    }
                    let key = egui::Id::unique(("eframe.window-menu", ViewportId::ROOT));
                    assert_eq!(
                        h.ctx.data(|d| d.get_temp::<egui::Pos2>(key)),
                        (wayland && opens).then_some(at)
                    );
                    assert_eq!(
                        h.ctx.data(|d| d.get_temp::<egui::Pos2>(egui::Id::unique((
                            "eframe.window-menu",
                            ViewportId::from_hash_of("child")
                        )))),
                        None
                    );
                    assert!(!commands(&h).contains(&ViewportCommand::StartDrag));
                }
            },
        );
    }
}

fn plain(id: &'static str) -> toolkit::Action<bool> {
    toolkit::Action {
        id,
        label: "cmd-quit",
        menu: None,
        submenu: None,
        group: 0,
        shortcut: None,
        icon: None,
        enabled: always,
        run: |_| {},
    }
}

fn bar_registry() -> Registry<bool> {
    let mut r = Registry::new();
    r.add(plain("view.mode"));
    r.add(plain("help.macros"));
    r.add(plain("help.keys"));
    r.add(plain("view.search"));
    r.add(toolkit::Action {
        enabled: |s| *s,
        ..plain("doc.new")
    });
    r.add_toggle(plain("view.sidebar"), |s| *s);
    r
}

fn bar(state: bool, actions: &[titlebar::Action]) -> Vec<titlebar::IconBarItem> {
    let ctx = egui::Context::default();
    let strings = Strings::new(FTL);
    titlebar::icon_bar(&ctx, &bar_registry(), &state, &strings, actions, true)
}

#[test]
fn the_icon_bar_puts_app_actions_before_the_standard_tail() {
    let items = bar(
        true,
        &[
            titlebar::Action::new("doc.new", Icon::SquarePen),
            titlebar::Action::new("view.sidebar", Icon::PanelLeft),
        ],
    );
    let ids: Vec<_> = items.iter().map(|i| i.command).collect();
    assert_eq!(
        ids,
        [
            "doc.new",
            "view.sidebar",
            "help.macros",
            "view.search",
            "help.keys",
            "view.mode"
        ]
    );
    let icons: Vec<_> = items.iter().map(|i| i.icon).collect();
    assert_eq!(
        icons,
        [
            Icon::SquarePen,
            Icon::PanelLeft,
            Icon::ScrollText,
            Icon::Search,
            Icon::Keyboard,
            Icon::Sun
        ]
    );
}

#[test]
fn the_icon_bar_reads_enablement_and_toggles_from_the_registry() {
    let actions = [
        titlebar::Action::new("doc.new", Icon::SquarePen),
        titlebar::Action::new("view.sidebar", Icon::PanelLeft),
    ];
    let off = bar(false, &actions);
    assert!(!off[0].enabled && !off[1].toggled);
    let on = bar(true, &actions);
    assert!(on[0].enabled && on[1].toggled);
}

#[test]
fn the_icon_bar_skips_unknown_and_duplicate_standard_actions() {
    let items = bar(
        true,
        &[
            titlebar::Action::new("doc.missing", Icon::Square),
            titlebar::Action::new("help.macros", Icon::Keyboard),
            titlebar::Action::new("view.mode", Icon::Moon),
        ],
    );
    let ids: Vec<_> = items.iter().map(|i| i.command).collect();
    assert_eq!(
        ids,
        ["help.macros", "view.search", "help.keys", "view.mode"]
    );
}

#[test]
fn compact_menu_titlebars() {
    on_mix(compact_menu_titlebars_on_host);
}

fn compact_menu_titlebars_on_host() {
    use design::{CaptionSide, MenuSide, MenuStyle, RequestedDecorations};
    let mut results = egui_kittest::SnapshotResults::new();
    for decorations in [RequestedDecorations::Client, RequestedDecorations::Server] {
        for style in MenuStyle::ALL {
            for side in MenuSide::ALL {
                let registry = registry();
                let strings = Strings::new(FTL);
                let mut h = test_harness::configure(Harness::builder())
                    .with_size(egui::vec2(640.0, 240.0))
                    .wgpu()
                    .build_ui(move |ui| {
                        let _ = titlebar::show_bar(
                            ui,
                            "Demo",
                            Some(Icon::Server),
                            &registry,
                            &(),
                            &strings,
                            &[],
                        );
                        egui::CentralPanel::default().show(ui, |_| {});
                    });
                toolkit::install(
                    &h.ctx,
                    &Theme::for_context(design::DesignContext {
                        scheme: design::Scheme::Forest,
                        ..Default::default()
                    })
                    .framed(decorations, CaptionSide::Right)
                    .with_menus(style, side),
                );
                toolkit::drive::install(&h.ctx, "demo");
                toolkit::drive::set_service(&h.ctx, Some("demo"));
                h.run();
                h.snapshot(format!(
                    "menu_{}_{}_{}",
                    decorations.name(),
                    style.name(),
                    side.name()
                ));
                if style.effective(toolkit::chrome::Chrome::of(&h.ctx).decorations)
                    == MenuStyle::Button
                {
                    h.get_by_label("Menus").click();
                    h.run();
                    h.get_by_label("File").click();
                    h.run();
                    h.get_by_label("Quit");
                    h.snapshot(format!(
                        "menu_open_{}_{}_{}",
                        decorations.name(),
                        style.name(),
                        side.name()
                    ));
                }
                results.extend(h.take_snapshot_results());
            }
        }
    }
}

#[test]
fn titlebar_without_a_drive_keeps_an_app_menu_button() {
    let mut h = harness();
    toolkit::install(
        &h.ctx,
        &Theme::embedded()
            .framed(
                design::RequestedDecorations::Server,
                design::CaptionSide::Right,
            )
            .with_menus(design::MenuStyle::Titlebar, design::MenuSide::Left),
    );
    h.run();
    assert_eq!(toolkit::menu::form(&h.ctx)["effective"], "button");
    h.get_by_label("Menus").click();
    h.run();
    h.get_by_label("File").click();
    h.run();
    h.get_by_label("Quit");
}

#[test]
fn title_band_layouts_and_hosted_actions() {
    on_mix(title_band_layouts_and_hosted_actions_on_host);
}

fn title_band_layouts_and_hosted_actions_on_host() {
    let mut results = egui_kittest::SnapshotResults::new();
    for (name, decorations, service, title, menu, actions, captions) in [
        (
            "csd_center",
            design::Decorations::Client,
            true,
            "center",
            "left",
            "right",
            "auto",
        ),
        (
            "csd_right",
            design::Decorations::Client,
            true,
            "right",
            "center",
            "left",
            "center",
        ),
        (
            "ssd_hosted",
            design::Decorations::Server,
            true,
            "center",
            "center",
            "left",
            "left",
        ),
        (
            "ssd_fallback",
            design::Decorations::Server,
            false,
            "left",
            "right",
            "center",
            "right",
        ),
    ] {
        let registry = registry();
        let strings = Strings::new(FTL);
        let mut h = test_harness::configure(Harness::builder())
            .with_size(egui::vec2(640.0, 200.0))
            .wgpu()
            .build_ui(move |ui| {
                titlebar::show_bar(
                    ui,
                    "Demo",
                    Some(Icon::Server),
                    &registry,
                    &(),
                    &strings,
                    &[titlebar::Action::new("file.quit", Icon::X)],
                );
                egui::CentralPanel::default().show(ui, |_| {});
            });
        toolkit::drive::install(&h.ctx, "demo");
        toolkit::drive::set_service(&h.ctx, service.then_some("demo"));
        toolkit::install(
            &h.ctx,
            &Theme::for_context(design::DesignContext {
                scheme: design::Scheme::Forest,
                ..Default::default()
            })
            .framed(decorations, design::CaptionSide::resolve(captions))
            .with_menus(design::MenuStyle::Titlebar, design::MenuSide::resolve(menu))
            .with_band(design::title_band::Settings::from_names(
                title, actions, "titlebar", "mix",
            )),
        );
        h.run();
        let hosted = decorations == design::Decorations::Server && service;
        let form = titlebar::hosting::form(&h.ctx);
        assert_eq!(form["hosted"], hosted);
        if hosted {
            assert_eq!(form["bar"]["items"][0]["command"], "file.quit");
            assert!(form["bar"]["revision"].as_u64().unwrap() > 0);
            assert!(h.query_all_by_label("Quit").next().is_none());
        } else {
            assert_eq!(form["effective"], "row");
        }
        h.snapshot(format!("title_band_{name}"));
        results.extend(h.take_snapshot_results());
    }
}

fn on_mix(operation: impl FnOnce()) {
    design::decorations::with_resolver(
        std::sync::Arc::new(design::decorations::Resolver::new(
            || design::decorations::SessionFacts {
                wayland: true,
                desktops: "Mix".into(),
                decoration_global: Some(true),
            },
            || None,
            |_| {},
        )),
        operation,
    );
}

#[path = "support/harness.rs"]
mod test_harness;
