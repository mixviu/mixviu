// SPDX-License-Identifier: MIT OR Apache-2.0
use font_discovery_lab::*;
use std::{sync::Arc, time::Instant};
fn main() {
    println!(
        "build_sha={} argv={:?}",
        env!("FONT_LAB_SHA"),
        std::env::args().collect::<Vec<_>>()
    );
    let cat = Arc::new(
        discover(
            1,
            directories(None),
            Policy {
                role: Role::Ui,
                language: "ja".into(),
                primary: "Noto Sans".into(),
                mono: "Noto Sans Mono".into(),
                eager: true,
            },
            Caps::default(),
        )
        .recv()
        .unwrap(),
    );
    assert!(cat.han().is_some(), "missing CJK fixture");
    for side in [2048, 4096, 8192] {
        for scale in [1.0, 2.5] {
            let ctx = egui::Context::default();
            ctx.set_fonts(egui::FontDefinitions::empty());
            ctx.set_font_providers(vec![Arc::new(Provider(cat.clone()))]);
            ctx.set_pixels_per_point(scale);
            let mut peak = 0;
            let mut clears = 0;
            let mut worst = 0;
            let mut first = 0;
            let _initial = ctx.run_ui(
                egui::RawInput {
                    max_texture_side: Some(side),
                    ..Default::default()
                },
                |ui| {
                    ui.fonts_mut(|f| {
                        let start = Instant::now();
                        f.layout_no_wrap(
                            "骨".into(),
                            egui::FontId::proportional(14.667),
                            egui::Color32::WHITE,
                        );
                        first = start.elapsed().as_micros();
                    });
                },
            );
            let mut previous = ctx.fonts(|f| f.font_image_size());
            for frame in 0..200 {
                let start = Instant::now();
                let output = ctx.run_ui(
                    egui::RawInput {
                        max_texture_side: Some(side),
                        ..Default::default()
                    },
                    |ui| {
                        ui.fonts_mut(|f| {
                            for row in 0..40 {
                                // 30 characters/row. 200 sequential rows cover all
                                // 6,000 distinct Han; the viewport advances 40 rows.
                                let text: String = (0..30)
                                    .map(|col| {
                                        char::from_u32(
                                            0x4e00
                                                + (((frame * 40 + row) * 30 + col) % 6000) as u32,
                                        )
                                        .unwrap()
                                    })
                                    .collect();
                                f.layout_no_wrap(
                                    text,
                                    egui::FontId::proportional(14.667),
                                    egui::Color32::WHITE,
                                );
                            }
                        });
                    },
                );
                worst = worst.max(start.elapsed().as_micros());
                let size = ctx.fonts(|f| f.font_image_size());
                peak = peak.max(size[0] * size[1] * 4);
                // A full replacement of the atlas after the initial frame is
                // the observable whole-atlas clear (partial patches have pos).
                if size[1] <= previous[1]
                    && output
                        .textures_delta
                        .set
                        .values()
                        .flatten()
                        .any(|d| d.pos.is_none())
                {
                    clears += 1;
                }
                previous = size;
            }
            println!(
                "atlas side={side} scale={scale} peak_bytes={peak} clears={clears} worst_frame_us={worst} first_cjk_glyph_us={first}"
            );
        }
    }
}
