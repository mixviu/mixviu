// SPDX-License-Identifier: MIT OR Apache-2.0
//! CSD keyboard entry point. XKB group actions are consumed by the native bridge before
//! egui-winit can fall back to the physical Space key.
use egui::{Context, Event, Id, Key, Plugin, Sense, Ui, ViewportCommand};

#[derive(Clone, Default)]
struct State {
    open: bool,
    selected: usize,
    previous: Option<Id>,
    activate: bool,
    count: usize,
}

fn id(ctx: &Context) -> Id {
    crate::window_id(ctx.viewport_id(), "toolkit.window-menu")
}

pub(super) fn install(ctx: &Context) {
    ctx.add_plugin(WindowMenu);
}

struct WindowMenu;
impl Plugin for WindowMenu {
    fn debug_name(&self) -> &'static str {
        "CSD window menu"
    }
    fn on_begin_pass(&mut self, ui: &mut Ui) {
        keyboard(ui.ctx());
    }
}

fn restore(ctx: &Context, state: &mut State) {
    state.open = false;
    state.activate = false;
    let key = id(ctx);
    ctx.memory_mut(|m| {
        m.surrender_focus(key.with("focus"));
        if let Some(previous) = state.previous.take() {
            m.request_focus(previous);
        }
    });
}

fn keyboard(ctx: &Context) {
    let group = Id::unique(("eframe.xkb-group-action", ctx.viewport_id()));
    if ctx
        .data_mut(|d| d.remove_temp::<bool>(group))
        .unwrap_or(false)
    {
        crate::menu::cancel_alt_gesture(ctx);
    }
    if crate::chrome::Chrome::of(ctx).decorations != design::Decorations::Client
        || ctx.input(|i| i.viewport().fullscreen.unwrap_or(false))
    {
        return;
    }
    let key = id(ctx);
    let mut state = ctx.data(|d| d.get_temp::<State>(key)).unwrap_or_default();
    let mut events = ctx.input_mut(|input| std::mem::take(&mut input.events));
    events.retain(|event| {
        if let Event::Key {
            key: Key::Space,
            pressed: true,
            repeat: false,
            modifiers,
            ..
        } = event
            && *modifiers == egui::Modifiers::ALT
        {
            if !state.open {
                state.previous = ctx.memory(|m| m.focused());
                state.selected = 0;
                state.activate = false;
                state.open = true;
                crate::menu::window_menu_keyboard(ctx);
            }
            return false;
        }
        if !state.open {
            return true;
        }
        match event {
            Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } if modifiers.is_none() => {
                match key {
                    Key::ArrowDown | Key::ArrowRight => {
                        state.selected = (state.selected + 1) % state.count.max(4)
                    }
                    Key::ArrowUp | Key::ArrowLeft => {
                        state.selected =
                            (state.selected + state.count.max(4) - 1) % state.count.max(4)
                    }
                    Key::Enter | Key::Space => state.activate = true,
                    Key::Escape => restore(ctx, &mut state),
                    _ => {}
                }
                false
            }
            Event::Key { .. } | Event::Text(_) => false,
            _ => true,
        }
    });
    ctx.input_mut(|input| input.events = events);
    if state.open {
        ctx.memory_mut(|m| m.request_focus(key.with("focus")));
    }
    ctx.data_mut(|d| d.insert_temp(key, state));
}

pub(super) fn show(ui: &mut Ui, extra: &[String]) -> Option<usize> {
    let ctx = ui.ctx().clone();
    let key = id(&ctx);
    let mut state = ctx.data(|d| d.get_temp::<State>(key)).unwrap_or_default();
    state.count = 4 + extra.len();
    state.selected = state.selected.min(state.count - 1);
    if !state.open {
        ctx.data_mut(|d| d.insert_temp(key, state));
        return None;
    }
    let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    let labels: Vec<String> = [
        "window-menu",
        "window-minimize",
        if max {
            "window-restore"
        } else {
            "window-maximize"
        },
        "window-close",
    ]
    .into_iter()
    .map(super::label)
    .chain(extra.iter().cloned())
    .collect();
    let mut picked = state.activate.then_some(state.selected);
    state.activate = false;
    let area = egui::Area::new(id(&ctx))
        .order(egui::Order::Foreground)
        .fixed_pos(
            ctx.content_rect().left_top()
                + egui::vec2(
                    8.0,
                    crate::chrome::Chrome::of(&ctx).metrics.title_bar_height,
                ),
        )
        .show(&ctx, |ui| {
            egui::Frame::menu(ui.style()).show(ui, |ui| {
                ui.interact(
                    egui::Rect::from_min_size(ui.cursor().min, egui::vec2(1.0, 1.0)),
                    key.with("focus"),
                    Sense::focusable_noninteractive(),
                )
                .request_focus();
                for (index, key) in labels.iter().enumerate() {
                    let response = ui.add(
                        egui::Button::new(key)
                            .selected(index == state.selected)
                            .sense(Sense::CLICK),
                    );
                    if response.hovered() && ctx.input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
                        state.selected = index;
                    }
                    if response.clicked() {
                        picked = Some(index);
                    }
                }
            });
        });
    let outside = ctx.input(|i| {
        i.pointer.any_pressed()
            && i.pointer
                .interact_pos()
                .is_some_and(|p| !area.response.rect.contains(p))
    });
    if picked.is_some() || outside {
        restore(&ctx, &mut state);
    }
    if let Some(index) = picked {
        match index {
            0 => crate::menu::toggle(&ctx),
            1 => ctx.send_viewport_cmd(ViewportCommand::Minimized(true)),
            2 => ctx.send_viewport_cmd(ViewportCommand::Maximized(!max)),
            3 => ctx.send_viewport_cmd(ViewportCommand::Close),
            _ => {}
        }
    }
    ctx.data_mut(|d| d.insert_temp(key, state));
    picked.filter(|index| *index >= 4).map(|index| index - 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draw_frame(
        ctx: &Context,
        mut input: egui::RawInput,
        draw: impl FnMut(&mut Ui),
    ) -> egui::FullOutput {
        input.events = input
            .events
            .into_iter()
            .flat_map(|event| {
                let release = if let Event::Key {
                    key,
                    physical_key,
                    pressed: true,
                    modifiers,
                    ..
                } = &event
                {
                    Some(Event::Key {
                        key: *key,
                        physical_key: *physical_key,
                        pressed: false,
                        repeat: false,
                        modifiers: *modifiers,
                    })
                } else {
                    None
                };
                std::iter::once(event).chain(release)
            })
            .collect();
        let mut output = ctx.run_ui(input, draw);
        output.textures_delta.clear();
        output
    }

    fn event_key(key: Key, modifiers: egui::Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn exact_chord_is_consumed_before_content_and_escape_restores_focus() {
        let ctx = Context::default();
        crate::install(
            &ctx,
            &crate::Theme::embedded()
                .framed(design::Decorations::Client, design::CaptionSide::Auto),
        );
        let content = Id::unique("content");
        let key = id(&ctx);
        let pass = |events| {
            draw_frame(
                &ctx,
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    show(ui, &[]);
                    ui.interact(
                        egui::Rect::from_min_size(egui::pos2(10.0, 100.0), egui::vec2(100.0, 30.0)),
                        content,
                        Sense::click(),
                    );
                },
            )
        };
        let _ = pass(vec![]);
        ctx.memory_mut(|m| m.request_focus(content));
        let _ = pass(vec![]);
        for extra in [
            egui::Modifiers::CTRL,
            egui::Modifiers::SHIFT,
            egui::Modifiers::MAC_CMD,
            egui::Modifiers::COMMAND,
        ] {
            let _ = pass(vec![event_key(Key::Space, egui::Modifiers::ALT | extra)]);
            assert!(!ctx.data(|d| d.get_temp::<State>(key)).unwrap().open);
        }
        let _ = pass(vec![
            event_key(Key::Space, egui::Modifiers::ALT),
            Event::Text(" ".into()),
        ]);
        assert!(
            ctx.input(|i| i.events.is_empty()),
            "content saw {:?}",
            ctx.input(|i| i.events.clone())
        );
        assert!(ctx.data(|d| d.get_temp::<State>(key)).unwrap().open);
        assert_eq!(ctx.memory(|m| m.focused()), Some(id(&ctx).with("focus")));
        let _ = pass(vec![event_key(Key::Escape, egui::Modifiers::NONE)]);
        assert!(!ctx.data(|d| d.get_temp::<State>(key)).unwrap().open);
        assert_eq!(ctx.memory(|m| m.focused()), Some(content));
    }

    #[test]
    fn arrows_and_both_activation_keys_operate_window_commands() {
        for activation in [Key::Enter, Key::Space] {
            for (steps, expected) in [
                (1, ViewportCommand::Minimized(true)),
                (2, ViewportCommand::Maximized(true)),
                (3, ViewportCommand::Close),
            ] {
                let ctx = Context::default();
                crate::install(
                    &ctx,
                    &crate::Theme::embedded()
                        .framed(design::Decorations::Client, design::CaptionSide::Auto),
                );
                let _ = draw_frame(
                    &ctx,
                    egui::RawInput {
                        events: vec![event_key(Key::Space, egui::Modifiers::ALT)],
                        ..Default::default()
                    },
                    |ui| {
                        show(ui, &[]);
                    },
                );
                let mut events = vec![event_key(Key::ArrowDown, egui::Modifiers::NONE); steps];
                events.push(event_key(activation, egui::Modifiers::NONE));
                let out = draw_frame(
                    &ctx,
                    egui::RawInput {
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        show(ui, &[]);
                    },
                );
                assert!(
                    out.viewport_output[&egui::ViewportId::ROOT]
                        .commands
                        .contains(&expected)
                );
            }
        }
    }
}
