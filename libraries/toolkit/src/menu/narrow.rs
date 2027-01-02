// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use super::*;

// Authored accent highlights can fall below AA (Pro's white on blue).
// Narrow forms use the design's hover/text pair, including in light mode.
fn colours(chrome: &Chrome) -> Chrome {
    let mut chrome = *chrome;
    chrome.palette.menu_highlight = chrome.palette.hover;
    chrome.palette.menu_highlight_text =
        crate::style::readable_on(chrome.palette.hover, chrome.palette.text);
    chrome
}

/// Measure actual parent/child pairs, including frame margins. No window breakpoint.
pub(super) fn needed(
    ui: &Ui,
    chrome: &Chrome,
    entries: &[Entry],
    index: usize,
    root: bool,
) -> bool {
    let margin = Frame::menu(ui.style()).total_margin().sum().x;
    let parent = Layout::new(
        ui,
        chrome,
        entries,
        if root {
            chrome.metrics.menu_min_width
        } else {
            0.0
        },
    )
    .size
    .x + margin;
    entries.get(index).and_then(Entry::row).is_some_and(|row| {
        if row.children.is_empty() {
            return false;
        }
        let child = Layout::new(ui, chrome, &row.children, 0.0).size.x + margin;
        parent + chrome.metrics.submenu_gap + child
            > ui.ctx().content_rect().width() - 2.0 * chrome.metrics.edge_gap
    })
}

pub(super) fn active(ui: &Ui, chrome: &Chrome, nav: &Nav, menus: &[Menu]) -> bool {
    (0..nav.levels()).any(|level| {
        nav.level(menus, level)
            .zip(nav.highlight[level])
            .is_some_and(|(entries, index)| needed(ui, chrome, entries, index, level == 0))
    })
}

/// Visible rows retain their model coordinates; drive paths never depend on presentation.
fn rows(nav: &Nav, menus: &[Menu], accordion: bool) -> Vec<(usize, usize, Entry)> {
    fn append(
        out: &mut Vec<(usize, usize, Entry)>,
        nav: &Nav,
        menus: &[Menu],
        level: usize,
        accordion: bool,
    ) {
        let Some(entries) = nav.level(menus, level) else {
            return;
        };
        for (index, entry) in entries.iter().enumerate() {
            let mut entry = entry.clone();
            if accordion && let Entry::Row(row) = &mut entry {
                let marker = if nav.submenu(row, level) {
                    if nav.highlight[level] == Some(index) && nav.submenu_open(level) {
                        "▾ "
                    } else {
                        "▸ "
                    }
                } else {
                    ""
                };
                row.label = format!("{}{marker}{}", "    ".repeat(level), row.label);
            }
            out.push((level, index, entry));
            if accordion && nav.highlight[level] == Some(index) && nav.submenu_open(level) {
                append(out, nav, menus, level + 1, true);
            }
        }
    }
    let mut out = Vec::new();
    append(
        &mut out,
        nav,
        menus,
        if accordion {
            0
        } else {
            nav.levels().saturating_sub(1)
        },
        accordion,
    );
    out
}

pub(super) fn key(nav: &mut Nav, key: NavKey, menus: &[Menu], accordion: bool) -> Outcome {
    if accordion && matches!(key, NavKey::Up | NavKey::Down) {
        let visible = rows(nav, menus, true);
        let enabled: Vec<_> = visible
            .iter()
            .filter(|(_, _, e)| e.row().is_some_and(|r| r.enabled))
            .collect();
        if enabled.is_empty() {
            return Outcome::Stay;
        }
        let at = enabled
            .iter()
            .position(|(l, i, _)| *l == nav.depth && nav.highlight[*l] == Some(*i));
        let next = match (at, key) {
            (Some(i), NavKey::Down) => (i + 1) % enabled.len(),
            (Some(i), _) => (i + enabled.len() - 1) % enabled.len(),
            (None, NavKey::Down) => 0,
            _ => enabled.len() - 1,
        };
        let (level, index, _) = enabled[next];
        nav.close_below(*level);
        nav.depth = *level;
        nav.highlight[*level] = Some(*index);
        nav.state[*level].preview = false;
        Outcome::Stay
    } else {
        nav.depth = nav.levels().saturating_sub(1);
        nav.key_vertical(key, menus)
    }
}

fn back_label<'a>(nav: &Nav, menus: &'a [Menu]) -> &'a str {
    let parent = nav.levels() - 2;
    nav.level(menus, parent)
        .and_then(|e| e.get(nav.highlight[parent]?))
        .and_then(Entry::row)
        .map(|r| r.label.as_str())
        .unwrap_or("")
}

pub(super) fn show(
    ui: &Ui,
    chrome: &Chrome,
    anchor: Rect,
    nav: &mut Nav,
    menus: &[Menu],
    keyed: bool,
    header: Option<(&Search, &mut String)>,
) -> (Rect, Option<Cow<'static, str>>) {
    let chrome = colours(chrome);
    let chrome = &chrome;
    let ctx = ui.ctx();
    let accordion = chrome.narrow_form == NarrowForm::Accordion;
    let visible = rows(nav, menus, accordion);
    let mut entries: Vec<_> = visible.iter().map(|(_, _, e)| e.clone()).collect();
    let back = !accordion && nav.levels() > 1;
    if back {
        let label = back_label(nav, menus);
        entries.insert(
            0,
            Entry::Row(Row::command("", format!("‹ {label}"), None, true)),
        );
    }
    let layout = Layout::new(ui, chrome, &entries, chrome.metrics.menu_min_width);
    let bounds = ctx.content_rect().shrink(chrome.metrics.edge_gap);
    let margin = Frame::menu(ui.style()).total_margin().sum();
    let gutter = if layout.size.y + margin.y > bounds.bottom() - anchor.bottom() {
        ui.spacing().scroll.allocated_width()
    } else {
        0.0
    };
    let width = (layout.size.x + gutter).min((bounds.width() - margin.x).max(0.0));
    let x = anchor
        .left()
        .min(bounds.right() - width - margin.x)
        .max(bounds.left());
    let mut action = None;
    let area = Area::new(state_id(ctx).with("narrow"))
        .kind(UiKind::Menu)
        .order(Order::Foreground)
        .fixed_pos(pos2(x, anchor.bottom()))
        .constrain(false)
        .fade_in(false)
        .default_size(vec2(width + margin.x, bounds.height()))
        .show(ctx, |ui| {
            let frame = frame(ui).fill(chrome.palette.card);
            frame.show(ui, |ui| {
                ui.set_min_width(width);
                if let Some((search, query)) = header {
                    search_header(ui, chrome, search, query, width, entries.is_empty());
                }
                configure_scroll(ui, chrome);
                let scroll = if layout.size.x > width {
                    ScrollArea::both()
                } else {
                    ScrollArea::vertical()
                };
                scroll
                    .id_salt("narrow-rows")
                    .max_width(width)
                    .max_height((bounds.bottom() - anchor.bottom() - margin.y).max(0.0))
                    .show(ui, |ui| {
                        let (content, _) = ui.allocate_exact_size(layout.size, Sense::hover());
                        let mut y = content.top();
                        let rects: Vec<_> = layout
                            .heights
                            .iter()
                            .map(|h| {
                                let rect = Rect::from_min_size(
                                    pos2(content.left(), y),
                                    vec2(layout.size.x, *h),
                                );
                                y += h;
                                rect
                            })
                            .collect();
                        for (i, entry) in entries.iter().enumerate() {
                            let Some(row) = entry.row() else { continue };
                            let response = ui.interact(
                                rects[i],
                                state_id(ctx).with(("narrow-row", i)),
                                crate::titlebar::sense(ui, Sense::click()),
                            );
                            let model = i
                                .checked_sub(usize::from(back))
                                .and_then(|n| visible.get(n));
                            let label = model
                                .and_then(|(l, i, _)| nav.level(menus, *l)?.get(*i)?.row())
                                .map_or(row.label.as_str(), |r| r.label.as_str());
                            response.widget_info(|| {
                                WidgetInfo::labeled(Role::Button, row.enabled, label)
                            });
                            ctx.accesskit_node_builder(response.id, |node| {
                                node.set_role(if row.checked.is_some() {
                                    egui::accesskit::Role::MenuItemRadio
                                } else {
                                    egui::accesskit::Role::MenuItem
                                });
                                if let Some(checked) = row.checked {
                                    node.set_toggled(if checked {
                                        egui::accesskit::Toggled::True
                                    } else {
                                        egui::accesskit::Toggled::False
                                    });
                                }
                            });
                            if let Some((level, index, _)) = model {
                                let original = nav
                                    .level(menus, *level)
                                    .and_then(|e| e.get(*index))
                                    .and_then(Entry::row);
                                if original.is_some_and(|r| nav.submenu(r, *level)) {
                                    ctx.accesskit_node_builder(response.id, |node| {
                                        node.set_role(egui::accesskit::Role::MenuItem);
                                        node.set_expanded(
                                            nav.highlight[*level] == Some(*index)
                                                && nav.submenu_open(*level),
                                        );
                                    });
                                }
                                if keyed
                                    && nav.depth == *level
                                    && nav.highlight[*level] == Some(*index)
                                {
                                    ui.scroll_to_rect_animation(
                                        rects[i],
                                        None,
                                        egui::style::ScrollAnimation::none(),
                                    );
                                }
                            }
                            if row.enabled && response.clicked() {
                                action = Some(i);
                            }
                        }
                        // Paint each mapped highlight without changing the model.
                        for (i, entry) in entries.iter().enumerate() {
                            let mut painted = Nav::default();
                            painted.open(0);
                            if let Some((level, index, _)) = i
                                .checked_sub(usize::from(back))
                                .and_then(|n| visible.get(n))
                                && nav.highlight[*level] == Some(*index)
                            {
                                painted.highlight[0] = Some(0);
                            }
                            let mut line =
                                Layout::new(ui, chrome, std::slice::from_ref(entry), 0.0);
                            line.size.x = layout.size.x;
                            paint(
                                ui,
                                chrome,
                                0,
                                std::slice::from_ref(entry),
                                &line,
                                &rects[i..=i],
                                &painted,
                            );
                        }
                    });
            });
        });
    let mut fired = None;
    if let Some(i) = action {
        if back && i == 0 {
            nav.depth = nav.levels() - 1;
            nav.key_vertical(NavKey::Left, menus);
        } else {
            let (level, index, _) = &visible[i - usize::from(back)];
            let expanded = nav.highlight[*level] == Some(*index) && nav.submenu_open(*level);
            let origin = pointer_origin(ctx);
            let preview = nav.preview(*level, *index, origin);
            nav.close_below(*level);
            nav.highlight[*level] = Some(*index);
            nav.depth = *level;
            nav.state[*level].preview = false;
            if !(accordion && expanded)
                && let Outcome::Run(id) = nav.key_vertical(NavKey::Enter, menus)
            {
                fired = Some(id);
            } else {
                nav.state[*level].preview = preview;
                if nav.depth > *level {
                    nav.state[nav.depth].preview = origin != PointerOrigin::Personal;
                }
            }
        }
        ctx.request_repaint();
    }
    (area.response.rect, fired)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::{Harness, kittest::Queryable};
    use settings::view::View as _;

    fn contrast_in_both_modes(form: NarrowForm) {
        let linear = |c: Color32| {
            let [r, g, b, a] = egui::Rgba::from(c).to_array();
            design::LinearRgba {
                red: r.into(),
                green: g.into(),
                blue: b.into(),
                alpha: a.into(),
            }
        };
        let distance = |a: Color32, b: Color32| (0..3).map(|i| a[i].abs_diff(b[i])).max().unwrap();
        for scheme in design::Scheme::ALL {
            for mode in design::Mode::ALL {
                let ctx = Context::default();
                let mut theme = crate::Theme::for_context(design::DesignContext {
                    scheme,
                    mode,
                    ..Default::default()
                });
                theme.1 = form;
                crate::install(&ctx, &theme);
                let p = colours(&Chrome::of(&ctx)).palette;
                let surface = Frame::menu(&ctx.global_style()).fill;
                // Back chevron, accordion markers and indented labels all use
                // paint's text role. Highlighted rows use its paired text role.
                for (ink, background) in
                    [(p.text, surface), (p.menu_highlight_text, p.menu_highlight)]
                {
                    assert!(
                        design::contrast_ratio(linear(ink), linear(background)) >= 4.5,
                        "{scheme:?}/{mode:?}: {ink:?} on {background:?}, {form:?}"
                    );
                }
                assert_ne!(p.menu_highlight, surface, "{scheme:?}/{mode:?}: highlight");
                for ink in [p.text, p.separator] {
                    assert!(
                        distance(ink, surface) >= 12,
                        "{scheme:?}/{mode:?}: {ink:?} on {surface:?}, {form:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn drill_in_colours_are_legible_in_light_and_dark() {
        contrast_in_both_modes(NarrowForm::DrillIn);
    }

    #[test]
    fn accordion_colours_are_legible_in_light_and_dark() {
        contrast_in_both_modes(NarrowForm::Accordion);
    }

    fn calc() -> Vec<Menu> {
        vec![
            Menu {
                title: "Edit".into(),
                entries: [
                    ("copy", "Copy result", "Ctrl+C"),
                    ("paste", "Paste", "Ctrl+V"),
                    ("clear", "Clear entry", "Backspace"),
                    ("all", "Clear all", "Escape"),
                    ("history", "Copy history", "Ctrl+Shift+C"),
                ]
                .into_iter()
                .map(|(id, label, shortcut)| {
                    Entry::Row(Row::command(id, label, Some(shortcut.into()), true))
                })
                .collect(),
            },
            Menu {
                title: "View".into(),
                entries: vec![Entry::Row(Row::command("view", "History", None, true))],
            },
            Menu {
                title: "Help".into(),
                entries: vec![Entry::Row(Row::command("help", "About", None, true))],
            },
        ]
    }

    fn harness(width: f32, form: &str) -> Harness<'static, String> {
        let mut h = Harness::builder()
            .with_size(vec2(width, 560.0))
            .build_ui_state(
                |ui, form: &mut String| {
                    let values = settings::registry::Values::from([(
                        "menu.narrow_form".into(),
                        serde_json::json!(form),
                    )]);
                    let look = settings::view::Look::of(&values);
                    let theme = crate::session_look::follow_look(
                        &look,
                        None,
                        false,
                        &crate::Theme::embedded(),
                    )
                    .with_choice(&crate::theme::Choice::default())
                    .unwrap();
                    crate::install(ui.ctx(), &theme);
                    crate::drive::install(ui.ctx(), "calc");
                    let _ = compact_picked(
                        ui,
                        &calc(),
                        None,
                        Rect::from_min_size(pos2(8.0, 32.0), Vec2::ZERO),
                    );
                },
                form.to_owned(),
            );
        h.run_steps(5);
        h
    }

    fn open(h: &mut Harness<'_, String>, path: &[&str]) {
        let reply = crate::drive::request(
            &h.ctx,
            1,
            "ui.menu.open",
            &serde_json::json!({"path": path}),
        )
        .unwrap();
        assert_eq!(reply.rc, 0);
        h.run_steps(5);
    }

    fn key(h: &mut Harness<'_, String>, key: Key) {
        h.key_press(key);
        h.run_steps(5);
    }

    #[test]
    fn narrow_menu_drills_back_keys_drive_and_live_setting() {
        let mut h = harness(380.0, "drill_in");
        popup(&h.ctx, None, None).unwrap();
        h.run_steps(5);
        let root = h.get_by_label("Edit").rect();
        h.get_by_label("Edit").click();
        h.run_steps(5);
        let back = h.get_by_label("‹ Edit").rect();
        assert_eq!(back.top(), root.top());
        assert!(
            h.query_by_label("View").is_none(),
            "only one level is drawn"
        );
        let row = h.get_by_label("Copy history").rect();
        assert!(row.right() <= 380.0 && row.left() >= 0.0);
        let st = h
            .ctx
            .data(|d| d.get_temp::<State>(state_id(&h.ctx)))
            .unwrap();
        assert_eq!(st.frames.len(), 1);
        // The full measured shortcut row fits: no horizontal overflow.
        h.get_by_label("‹ Edit").click();
        h.run_steps(5);
        assert_eq!(current(&h.ctx).unwrap().menu, "Edit");
        for back in [Key::ArrowLeft, Key::Backspace] {
            open(&mut h, &["Edit"]);
            key(&mut h, back);
            assert!(h.query_by_label("Copy history").is_none());
            assert!(h.query_by_label("View").is_some());
        }
        open(&mut h, &["Edit", "Copy history"]);
        let reply = crate::drive::request(&h.ctx, 2, "ui.menu", &serde_json::json!({})).unwrap();
        assert_eq!(reply.rc, 0);
        assert_eq!(current(&h.ctx).unwrap().path, [Some("Copy history".into())]);
        key(&mut h, Key::Escape);
        assert!(!is_open(&h.ctx));
        *h.state_mut() = "accordion".into();
        h.run_steps(5);
        open(&mut h, &["Edit"]);
        assert!(h.query_by_label("‹ Edit").is_none());
        assert!(
            h.get_by_label("View").rect().top() >= h.get_by_label("Copy history").rect().bottom()
        );
        assert!(h.get_by_label("Help").rect().bottom() < 560.0);
        key(&mut h, Key::ArrowLeft);
        assert!(h.query_by_label("Copy history").is_none());
        h.get_by_label("View").click();
        h.run_steps(5);
        assert!(h.query_by_label("History").is_some());
    }

    #[test]
    fn narrow_menu_no_overlap() {
        let forced = std::env::var("NARROW_MENU_NEGATIVE").is_ok();
        let mut h = harness(380.0, if forced { "cascade" } else { "drill_in" });
        open(&mut h, &["Edit"]);
        let st = h
            .ctx
            .data(|d| d.get_temp::<State>(state_id(&h.ctx)))
            .unwrap();
        assert!(
            st.frames.iter().enumerate().all(|(i, a)| st
                .frames
                .iter()
                .skip(i + 1)
                .all(|b| !a.intersects(*b)))
        );
    }

    #[test]
    fn back_label_survives_a_shrinking_menu() {
        let mut menus = calc();
        menus[0].entries.push(Entry::Row(Row::submenu(
            "More",
            vec![Entry::Row(Row::command("more", "More command", None, true))],
        )));
        let mut nav = Nav::default();
        nav.open(0);
        nav.hover(0, 5, &menus);
        assert_eq!(nav.levels(), 2);
        assert_eq!(back_label(&nav, &menus), "More");
        menus = calc();
        assert_eq!(back_label(&nav, &menus), "");
    }

    #[test]
    fn narrow_cascade_child_does_not_cover_parent_row() {
        let mut h = harness(380.0, "cascade");
        open(&mut h, &["Edit"]);
        let parent = h.get_by_label("Edit").rect();
        let st = h
            .ctx
            .data(|d| d.get_temp::<State>(state_id(&h.ctx)))
            .unwrap();
        assert_eq!(st.frames.len(), 2);
        assert!(!st.frames[1].intersects(parent));
    }

    #[test]
    fn wide_vertical_menu_still_cascades_at_natural_width() {
        let mut h = harness(900.0, "drill_in");
        open(&mut h, &["Edit"]);
        let parent = h.get_by_label("Edit").rect();
        let child = h.get_by_label("Copy history").rect();
        assert!(!parent.intersects(child));
        assert!(child.left() > parent.right());
        assert!(child.right() < 900.0);
        assert!(h.query_by_label("‹ Edit").is_none());
    }
}
