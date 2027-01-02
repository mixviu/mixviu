// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Paint a shared tooltip card on the click-through layer surface.
use crate::view::tip::Tip;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub enum Message {
    Replace(Tip),
    Appearance(Arc<crate::appearance::Look>),
}

pub(crate) struct TooltipUi {
    pub(crate) tip: Tip,
    pub(crate) viewport_width: f32,
    pub(crate) look: Option<Arc<crate::appearance::Look>>,
    pub(crate) installed: Option<Option<Arc<crate::appearance::Look>>>,
    pub(crate) previews: crate::thumbnails::Shared,
}

impl TooltipUi {
    /// Install the look's fonts and style (an edge page's, so the card
    /// measures exactly as the panel measured it).
    fn install(&mut self, ctx: &egui::Context) {
        let scale = self.look.as_ref().map_or(1.0, |look| look.text_scale);
        crate::appearance::install(ctx, &self.theme(), scale, false);
        self.installed = Some(self.look.clone());
    }

    fn theme(&self) -> Arc<toolkit::theme::Theme> {
        match &self.look {
            Some(look) => look.theme.clone(),
            // The panel's own embedded look: an edge page in dark mode.
            None => Arc::new(toolkit::theme::Theme::for_context(design::DesignContext {
                mode: design::Mode::Dark,
                ..design::DesignContext::default()
            })),
        }
    }
}

#[cfg(test)]
impl ui::UiProgram for TooltipUi {
    ui::program_owner!(TooltipUi);
    type Message = Message;
    fn setup(&mut self, ctx: &egui::Context) {
        TooltipUi::setup(self, ctx);
    }
    fn show(&mut self, ui: &mut egui::Ui, emit: &mut Vec<Message>) {
        TooltipUi::show(self, ui, emit);
    }
    fn update(&mut self, message: Message) {
        TooltipUi::update(self, message);
    }
}

impl TooltipUi {
    pub(crate) fn setup(&mut self, ctx: &egui::Context) {
        // Before the first pass: egui binds new fonts from the NEXT pass on,
        // so a first pass that drew the bold (heading) family before this
        // install would panic ("not bound to any fonts").
        self.install(ctx);
    }

    pub(crate) fn show(&mut self, ui: &mut egui::Ui, _emit: &mut Vec<Message>) {
        let ctx = ui.ctx().clone();
        if !self
            .installed
            .as_ref()
            .is_some_and(|look| crate::appearance::same_look(look.as_ref(), self.look.as_ref()))
        {
            // A new look: its fonts bind from the next pass. Draw nothing
            // this pass rather than measure with fonts not yet bound.
            self.install(&ctx);
            ctx.request_repaint();
            return;
        }
        let (palette, style) = if let Some(look) = &self.look {
            let panel = look.panel();
            (panel.palette, panel.style)
        } else {
            let theme = self.theme();
            (crate::appearance::page(&theme, false), theme.style())
        };
        let surface = crate::view::colour(palette.base.surface);
        let ink = crate::view::colour(palette.base.foreground);
        let border = crate::view::colour(palette.border);
        let full = ui.max_rect();
        let card = full.shrink(style.tooltip_shadow_margin as f32);
        let painter = ui.painter();
        let laid = self.tip.layout(&ctx, self.viewport_width, self.scale());
        let radius = style.control_radius as f32;
        painter.add(ui.visuals().popup_shadow.as_shape(card, radius));
        laid.paint(painter, card, surface, ink, border);
        // The well stays visible until the bounded Bus capture supplies pixels.
        if let Some(well) = laid.preview {
            let well = well.translate(card.min.to_vec2());
            // The theme's secondary surface, rounded like the card's inside.
            painter.rect_filled(well, radius, crate::view::colour(palette.secondary.surface));
            if let Some(target) = &self.tip.thumbnail {
                crate::thumbnails::paint(ui, well, target, &self.previews);
            }
        }
    }

    pub(crate) fn scale(&self) -> f32 {
        self.look.as_ref().map_or(1.0, |look| look.text_scale)
    }

    pub(crate) fn update(&mut self, message: Message) {
        match message {
            Message::Replace(tip) => self.tip = tip,
            Message::Appearance(look) => self.look = Some(look),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_tooltip_look_lives_until_the_next_install() {
        let look = crate::appearance::fixture("dark", 1.0);
        let installed = Arc::downgrade(&look);
        let mut tooltip = TooltipUi {
            tip: Tip::default(),
            viewport_width: 600.0,
            look: Some(look),
            installed: None,
            previews: Default::default(),
        };
        let ctx = egui::Context::default();
        tooltip.setup(&ctx);
        tooltip.update(Message::Appearance(crate::appearance::fixture(
            "light", 1.0,
        )));
        tooltip.update(Message::Appearance(crate::appearance::fixture("dark", 1.5)));
        assert!(installed.upgrade().is_some());
        ctx.run_ui(Default::default(), |ui| tooltip.show(ui, &mut Vec::new()))
            .drop_without_applying_deltas();
        assert!(installed.upgrade().is_none());
    }

    /// The card's first passes draw a bold (heading-family) title. egui binds
    /// fonts from the pass AFTER an install, so the card must install before
    /// its first pass; drawing first panicked viud on VT4 (2026-10-12).
    #[test]
    fn the_card_draws_its_first_passes_and_a_new_look_without_panicking() {
        let tip = Tip {
            title: "Workspace 2".into(),
            subtitle: "Mail · 2 windows".into(),
            lines: vec!["Inbox".into(), "Drafts".into()],
            thumbnail: Some(crate::view::tip::Thumbnail {
                id: 3,
                generation: 1,
                w: 1600.0,
                h: 900.0,
            }),
        };
        for look in [None, Some(crate::appearance::fixture("dark", 1.25))] {
            let mut rt = ui::UiRuntime::headless(
                TooltipUi {
                    tip: tip.clone(),
                    viewport_width: 600.0,
                    look: look.clone(),
                    installed: None,
                    previews: Default::default(),
                },
                (240, 120),
                1.0,
            );
            rt.tick();
            rt.tick();
            // A look change mid-life: reinstall, skip one pass, then draw.
            rt.queue_message(Message::Appearance(crate::appearance::fixture(
                "light", 1.0,
            )));
            rt.tick();
            rt.tick();
            rt.queue_message(Message::Replace(Tip {
                title: "Thunderbird".into(),
                ..Tip::default()
            }));
            rt.tick();
        }
    }
}
