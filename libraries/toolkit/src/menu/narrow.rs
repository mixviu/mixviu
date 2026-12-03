// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
use super::*;

/// Measure actual parent/child pairs, including frame margins. No window breakpoint.
pub(super) fn needed(ui: &Ui, chrome: &Chrome, entries: &[Entry], root: bool) -> bool {
    let margin = Frame::menu(ui.style()).total_margin().sum().x;
    let parent = Layout::new(ui, chrome, entries, if root { chrome.metrics.menu_min_width } else { 0.0 }).size.x + margin;
    entries.iter().filter_map(Entry::row).any(|row| {
        if row.children.is_empty() { return false; }
        let child = Layout::new(ui, chrome, &row.children, 0.0).size.x + margin;
        parent + chrome.metrics.submenu_gap + child > ui.ctx().content_rect().width() - 2.0 * chrome.metrics.edge_gap
            || needed(ui, chrome, &row.children, false)
    })
}

/// Visible rows retain their model coordinates; drive paths never depend on presentation.
fn rows(nav: &Nav, menus: &[Menu], accordion: bool) -> Vec<(usize, usize, Entry)> {
    fn append(out: &mut Vec<(usize, usize, Entry)>, nav: &Nav, menus: &[Menu], level: usize, accordion: bool) {
        let Some(entries) = nav.level(menus, level) else { return };
        for (index, entry) in entries.iter().enumerate() {
            let mut entry = entry.clone();
            if accordion && let Entry::Row(row) = &mut entry {
                let marker = if nav.submenu(row, level) {
                    if nav.highlight[level] == Some(index) && nav.submenu_open(level) { "▾ " } else { "▸ " }
                } else { "" };
                row.label = format!("{}{marker}{}", "    ".repeat(level), row.label);
            }
            out.push((level, index, entry));
            if accordion && nav.highlight[level] == Some(index) && nav.submenu_open(level) {
                append(out, nav, menus, level + 1, true);
            }
        }
    }
    let mut out = Vec::new();
    append(&mut out, nav, menus, if accordion { 0 } else { nav.levels().saturating_sub(1) }, accordion);
    out
}

pub(super) fn show(ui: &Ui, chrome: &Chrome, anchor: Rect, nav: &mut Nav, menus: &[Menu], keyed: bool) -> (Rect, Option<Cow<'static, str>>) {
    let ctx = ui.ctx();
    let accordion = chrome.narrow_form == NarrowForm::Accordion;
    let visible = rows(nav, menus, accordion);
    let mut entries: Vec<_> = visible.iter().map(|(_, _, e)| e.clone()).collect();
    let back = !accordion && nav.levels() > 1;
    if back {
        let parent = nav.levels() - 2;
        let label = nav.level(menus, parent).and_then(|e| e[nav.highlight[parent]?].row()).map(|r| r.label.as_str()).unwrap_or("");
        entries.insert(0, Entry::Row(Row::command("", format!("‹ {label}"), None, true)));
    }
    let layout = Layout::new(ui, chrome, &entries, chrome.metrics.menu_min_width);
    let bounds = ctx.content_rect().shrink(chrome.metrics.edge_gap);
    let margin = Frame::menu(ui.style()).total_margin().sum();
    let width = layout.size.x.min((bounds.width() - margin.x).max(0.0));
    let x = anchor.left().min(bounds.right() - width - margin.x).max(bounds.left());
    let mut action = None;
    let area = Area::new(state_id(ctx).with("narrow"))
        .kind(UiKind::Menu).order(Order::Foreground).fixed_pos(pos2(x, anchor.bottom()))
        .constrain(false).fade_in(false).default_size(vec2(width + margin.x, bounds.height()))
        .show(ctx, |ui| {
            Frame::menu(ui.style()).show(ui, |ui| {
                ui.set_min_width(width);
                configure_scroll(ui, chrome);
                let scroll = if layout.size.x > width { ScrollArea::both() } else { ScrollArea::vertical() };
                scroll.id_salt("narrow-rows").max_width(width).max_height((bounds.bottom() - anchor.bottom() - margin.y).max(0.0)).show(ui, |ui| {
                    let (content, _) = ui.allocate_exact_size(layout.size, Sense::hover());
                    let mut y = content.top();
                    let rects: Vec<_> = layout.heights.iter().map(|h| {
                        let rect = Rect::from_min_size(pos2(content.left(), y), vec2(layout.size.x, *h));
                        y += h;
                        rect
                    }).collect();
                    for (i, entry) in entries.iter().enumerate() {
                        let Some(row) = entry.row() else { continue };
                        let response = ui.interact(rects[i], state_id(ctx).with(("narrow-row", i)), Sense::click());
                        response.widget_info(|| WidgetInfo::labeled(Role::Button, row.enabled, &row.label));
                        let model = i.checked_sub(usize::from(back)).and_then(|n| visible.get(n));
                        if let Some((level, index, _)) = model {
                            let original = nav.level(menus, *level).and_then(|e| e[*index].row());
                            if original.is_some_and(|r| nav.submenu(r, *level)) {
                                ctx.accesskit_node_builder(response.id, |node| {
                                    node.set_role(egui::accesskit::Role::MenuItem);
                                    node.set_expanded(nav.highlight[*level] == Some(*index) && nav.submenu_open(*level));
                                });
                            }
                            if keyed && nav.depth == *level && nav.highlight[*level] == Some(*index) {
                                ui.scroll_to_rect_animation(rects[i], None, egui::style::ScrollAnimation::none());
                            }
                        }
                        if row.enabled && response.clicked() { action = Some(i); }
                    }
                    // Paint each mapped highlight without changing the model.
                    for (i, entry) in entries.iter().enumerate() {
                        let mut painted = Nav::default();
                        painted.open(0);
                        if let Some((level, index, _)) = i.checked_sub(usize::from(back)).and_then(|n| visible.get(n))
                            && nav.highlight[*level] == Some(*index) {
                            painted.highlight[0] = Some(0);
                        }
                        let mut line = Layout::new(ui, chrome, std::slice::from_ref(entry), 0.0);
                        line.size.x = layout.size.x;
                        paint(ui, chrome, 0, std::slice::from_ref(entry), &line, &rects[i..=i], &painted);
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
            nav.close_below(*level);
            nav.highlight[*level] = Some(*index);
            nav.depth = *level;
            if !(accordion && expanded) && let Outcome::Run(id) = nav.key_vertical(NavKey::Enter, menus) { fired = Some(id); }
        }
        ctx.request_repaint();
    }
    (area.response.rect, fired)
}
