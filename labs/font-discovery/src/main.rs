// SPDX-License-Identifier: MIT OR Apache-2.0
//! CPU probe only: not a toolkit, scene, title or GPU golden.
use cosmic_text::{Attrs, Buffer, Metrics, Shaping};
use font_discovery_lab::*;
use std::{sync::Arc, time::Instant};

fn rss() -> String {
    std::fs::read_to_string("/proc/self/status")
        .unwrap_or_default()
        .lines()
        .filter(|l| l.starts_with("VmRSS:") || l.starts_with("VmHWM:"))
        .chain(
            std::fs::read_to_string("/proc/self/smaps_rollup")
                .unwrap_or_default()
                .lines()
                .filter(|l| l.starts_with("Pss:")),
        )
        .collect::<Vec<_>>()
        .join(" ")
}
fn main() {
    println!(
        "build_sha={} argv={:?}",
        env!("FONT_LAB_SHA"),
        std::env::args().collect::<Vec<_>>()
    );
    let language = std::env::args().nth(1).unwrap_or("ja".into());
    let primary = std::env::args().nth(2).unwrap_or("Noto Sans".into());
    let policy = Policy {
        role: Role::Ui,
        language,
        primary,
        mono: "Noto Sans Mono".into(),
        eager: std::env::args().nth(3).as_deref() == Some("eager"),
    };
    for generation in 1..=2 {
        let catalogue = Arc::new(
            discover(
                generation,
                std::env::var_os("FONT_LAB_DIR")
                    .map(|p| vec![p.into()])
                    .unwrap_or_else(|| directories(None)),
                policy.clone(),
                Caps::default(),
            )
            .recv()
            .unwrap(),
        );
        println!(
            "generation={} scan_us={} prepare_us={} names={} faces={} file_bytes={} refused={:?} {}",
            generation,
            catalogue.scan.as_micros(),
            catalogue.prepare.as_micros(),
            catalogue.names.len(),
            catalogue.faces.len(),
            catalogue.file_bytes,
            catalogue.refused,
            rss()
        );
        if generation == 1 {
            continue;
        }
        let ctx = egui::Context::default();
        ctx.set_fonts(egui::FontDefinitions::empty());
        ctx.add_font_provider(Arc::new(Provider(catalogue.clone())));
        let start = Instant::now();
        let _first = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.fonts_mut(|fonts| {
                fonts.layout_no_wrap(
                    "骨".into(),
                    egui::FontId::proportional(14.667),
                    egui::Color32::WHITE,
                );
            });
        });
        println!("first_cjk_glyph_frame_us={}", start.elapsed().as_micros());
        let worker = catalogue.clone();
        let (mut cosmic, cosmic_us) = std::thread::spawn(move || {
            let start = Instant::now();
            let fonts = worker.cosmic();
            (fonts, start.elapsed().as_micros())
        })
        .join()
        .unwrap();
        println!("cosmic_worker_us={cosmic_us}");
        for face in &catalogue.faces {
            println!("face={} collection_index={}", face.family, face.data.index);
        }
        for line in include_str!("../samples.tsv")
            .lines()
            .filter(|l| !l.starts_with('#'))
        {
            let (name, text) = line.split_once('\t').unwrap();
            let start = Instant::now();
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.label(egui::RichText::new(text).size(24.0));
            });
            let egui_us = start.elapsed().as_micros();
            let (atlas, discovered) =
                ctx.fonts(|f| (f.font_image_size(), f.discovered_fonts().len()));
            println!(
                "sample={name} cpu_atlas_bytes={} discovered_faces={discovered}",
                atlas[0] * atlas[1] * 4
            );
            let uploaded: usize = output
                .textures_delta
                .set
                .values()
                .flatten()
                .map(|d| d.image.width() * d.image.height() * 4)
                .sum();
            output.textures_delta.clear();
            let start = Instant::now();
            let mut buffer = Buffer::new(&mut cosmic, Metrics::new(24.0, 32.0));
            buffer.set_text(text, &Attrs::new(), Shaping::Advanced, None);
            buffer.shape_until_scroll(&mut cosmic, false);
            let missing = buffer
                .layout_runs()
                .flat_map(|r| r.glyphs)
                .filter(|g| g.glyph_id == 0)
                .count();
            for glyph in buffer.layout_runs().flat_map(|r| r.glyphs) {
                println!(
                    "cosmic sample={name} start={} end={} glyph={} face={:?}",
                    glyph.start,
                    glyph.end,
                    glyph.glyph_id,
                    cosmic
                        .db()
                        .face(glyph.font_id)
                        .map(|f| (&f.families, f.index))
                );
            }
            println!(
                "sample={name} egui_layout_raster_us={egui_us} texture_upload_bytes={uploaded} cosmic_shape_us={} cosmic_missing={} {}",
                start.elapsed().as_micros(),
                missing,
                rss()
            );
        }
        let load: String = (0x4e00..0x5e00).filter_map(char::from_u32).collect();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.fonts_mut(|f| {
                f.layout_no_wrap(
                    load.clone(),
                    egui::FontId::proportional(24.0),
                    egui::Color32::WHITE,
                );
            });
        });
        let uploaded: usize = output
            .textures_delta
            .set
            .values()
            .flatten()
            .map(|d| d.image.width() * d.image.height() * 4)
            .sum();
        println!("cjk_upload_bytes={uploaded}");
        output.textures_delta.clear();
        let atlas = ctx.fonts(|f| f.font_image_size());
        println!(
            "cjk_4096 cpu_atlas_bytes={} {}",
            atlas[0] * atlas[1] * 4,
            rss()
        );
        // Demonstrate that primary Han coverage bypasses language fallback.
        let names = ctx.fonts_mut(|f| {
            f.characters(&egui::FontFamily::Proportional)
                .get(&'骨')
                .cloned()
        });
        println!("han_primary_coverage={names:?} locale={}", policy.language);
    }
}
