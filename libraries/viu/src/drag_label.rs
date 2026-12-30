// SPDX-License-Identifier: MIT OR Apache-2.0
//! Small independent shm label for the compositor's drag-icon role.
use swash::{
    FontRef,
    scale::{Render, ScaleContext, Source},
    zeno::Format,
};
use toolkit::{collection, file_drag::Icon};

#[test]
fn file_drag_uri_label_matches_local_name() {
    let ctx = egui::Context::default();
    ctx.run_ui(Default::default(), |ui| {
        let uri = icon(ui, &["file:///tmp/First%20draft.txt".into()]).unwrap();
        let plain = icon(ui, &["/tmp/First draft.txt".into()]).unwrap();
        assert!(uri.pixels == plain.pixels);
    })
    .drop_without_applying_deltas();
}

pub(crate) fn icon(ui: &egui::Ui, paths: &[String]) -> Option<Icon> {
    let metrics = collection::metrics(ui);
    let size = collection::font(ui, metrics.body).size;
    let pad = metrics.pad.ceil() as i32;
    let height = collection::height(ui, metrics).ceil() as i32;
    let palette = toolkit::chrome::Chrome::of(ui.ctx()).palette;
    let bg = palette.menu_highlight;
    let fg = palette.menu_highlight_text;
    let font = FontRef::from_index(fonts::inter_face(500).1, 0)?;
    let map = font.charmap();
    let label = if let [path] = paths {
        let decoded = files::chooser::location(&serde_json::json!(path)).ok()?;
        let name = String::from_utf8_lossy(decoded.rsplit(|b| *b == b'/').next()?);
        if name.is_empty() || name.chars().any(|c| map.map(c) == 0) {
            "1 file".to_owned()
        } else {
            name.chars().take(32).collect()
        }
    } else {
        format!("{} files", paths.len())
    };
    let advances = font.glyph_metrics(&[]).scale(size);
    let mut context = ScaleContext::new();
    let mut scaler = context.builder(font).size(size).hint(true).build();
    let baseline =
        (height as f32 * 0.5 + font.metrics(&[]).scale(size).ascent * 0.4).round() as i32;
    let glyphs = label.chars().map(|c| map.map(c)).collect::<Vec<_>>();
    let width = 2 * pad
        + glyphs
            .iter()
            .map(|&g| advances.advance_width(g))
            .sum::<f32>()
            .ceil() as i32;
    let mut pixels = [bg.b(), bg.g(), bg.r(), 255].repeat((width * height) as usize);
    let mut pen = pad as f32;
    for glyph in glyphs {
        if let Some(image) = Render::new(&[Source::Outline])
            .format(Format::Alpha)
            .render(&mut scaler, glyph)
        {
            let p = image.placement;
            for (i, alpha) in image.data.iter().enumerate() {
                let x = pen.round() as i32 + p.left + (i as u32 % p.width) as i32;
                let y = baseline - p.top + (i as u32 / p.width) as i32;
                if (0..width).contains(&x) && (0..height).contains(&y) {
                    let c = bg.lerp_to_gamma(fg, f32::from(*alpha) / 255.0);
                    let j = ((y * width + x) * 4) as usize;
                    pixels[j..j + 3].copy_from_slice(&[c.b(), c.g(), c.r()]);
                }
            }
        }
        pen += advances.advance_width(glyph);
    }
    Some(Icon {
        width,
        height,
        pixels,
    })
}
