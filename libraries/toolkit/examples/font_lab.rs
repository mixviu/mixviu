// SPDX-License-Identifier: MIT OR Apache-2.0
//! Disposable native toolkit specimen, staging desk only.
struct Lab;
impl eframe::App for Lab {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ctx, |ui| {
            for line in include_str!("../../../labs/font-discovery/samples.tsv").lines().filter(|l| !l.starts_with('#')) {
                let (name, text) = line.split_once('\t').unwrap();
                ui.label(egui::RichText::new(format!("{name}: {text}")).size(14.667));
            }
            ui.label(egui::RichText::new("한국어 한글 / 繁體中文 骨直令 / ©︎ ©️").size(14.667));
            ui.label(egui::RichText::new("Mono Latin 骨 한").monospace().size(14.667));
        });
    }
}
fn main() -> eframe::Result {
    let title = std::env::var("FONT_LAB_TITLE").unwrap_or("Font lab 日本語 骨 हिन्दी ภาษาไทย العربية".into());
    eframe::run_native(&title, eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([540.0, 300.0]).with_app_id("mixviu.font-lab-toolkit"),
        ..Default::default()
    }, Box::new(|cc| {
        toolkit::install(&cc.egui_ctx, &toolkit::Theme::embedded());
        Ok(Box::new(Lab))
    }))
}
