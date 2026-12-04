// SPDX-License-Identifier: MIT OR Apache-2.0
//! CPU probe only: not a toolkit, scene, title or GPU golden.
use font_discovery_lab::*;
use std::{sync::Arc, time::Instant};
use cosmic_text::{Attrs, Buffer, Metrics, Shaping};

fn rss() -> String {
    std::fs::read_to_string("/proc/self/status").unwrap_or_default().lines()
        .find(|l| l.starts_with("VmRSS:")).unwrap_or("VmRSS: unavailable").to_owned()
}
fn main() {
    let language = std::env::args().nth(1).unwrap_or("ja".into());
    let primary = std::env::args().nth(2).unwrap_or("Noto Sans".into());
    let policy = Policy { role: Role::Ui, language, primary };
    for generation in 1..=2 {
        let catalogue = Arc::new(discover(generation, directories(None), policy.clone(), Caps::default()).recv().unwrap());
        println!("generation={} scan_us={} prepare_us={} names={} faces={} file_bytes={} refused={:?} {}", generation, catalogue.scan.as_micros(), catalogue.prepare.as_micros(), catalogue.names.len(), catalogue.faces.len(), catalogue.file_bytes, catalogue.refused, rss());
        if generation == 1 { continue }
        let ctx = egui::Context::default();
        ctx.set_fonts(egui::FontDefinitions::empty());
        ctx.add_font_provider(Arc::new(Provider(catalogue.clone())));
        let mut cosmic = catalogue.cosmic();
        for line in include_str!("../samples.tsv").lines().filter(|l| !l.starts_with('#')) {
            let (name, text) = line.split_once('\t').unwrap();
            let start = Instant::now();
            let output = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.label(egui::RichText::new(text).size(24.0));
            });
            let egui_us = start.elapsed().as_micros();
            let uploaded: usize = output.textures_delta.set.values().flatten().map(|d| d.image.width() * d.image.height() * 4).sum();
            let start = Instant::now();
            let mut buffer = Buffer::new(&mut cosmic, Metrics::new(24.0, 32.0));
            buffer.set_text(text, &Attrs::new(), Shaping::Advanced, None);
            buffer.shape_until_scroll(&mut cosmic, false);
            let missing = buffer.layout_runs().flat_map(|r| r.glyphs).filter(|g| g.glyph_id == 0).count();
            println!("sample={name} egui_layout_raster_us={egui_us} texture_upload_bytes={uploaded} cosmic_shape_us={} cosmic_missing={} {}", start.elapsed().as_micros(), missing, rss());
        }
    }
}
