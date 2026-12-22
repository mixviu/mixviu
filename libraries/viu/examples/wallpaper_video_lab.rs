// SPDX-License-Identifier: MIT OR Apache-2.0
//! CBC-only measurements of decode, exact comparison and egui texture deltas.
use egui::{ColorImage, TextureHandle, TextureOptions};
use media_av1::{DecodedFrame, Error};
use std::{hint::black_box, path::Path, time::{Duration, Instant}};
use viu::wallpaper_video::{Clip, rgb, same};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [mode, dir] if mode == "fixture" => fixture(Path::new(dir)),
        [mode, path] => measure(mode, path),
        _ => Err("usage: wallpaper_video_lab fixture DIR | still|decode|all|changed|small WEBM".into()),
    }
}

fn fixture(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(dir)?;
    for t in 0..60 {
        let image = image::RgbImage::from_fn(320, 180, |x, y| {
            let band = (x + t * 7 + y / 3) / 9;
            let tile = (x + t * 4) / 26 + (y + t * 3) / 18;
            let wave = ((x as f64 * 0.079 + y as f64 * 0.043 + t as f64 * 0.63)
                .sin() * 95.0 + 127.0) as u8;
            image::Rgb([wave, (band * 31) as u8, (tile * 43) as u8])
        });
        image.save(dir.join(format!("{t:04}.png")))?;
    }
    Ok(())
}

fn measure(mode: &str, path: &str) -> Result<(), Box<dyn std::error::Error>> {
    assert!(["still", "decode", "all", "changed", "small"].contains(&mode));
    let start = Instant::now();
    let mut clip = Clip::open(path).map_err(|e| e.0)?;
    let ctx = egui::Context::default();
    let mut texture: Option<TextureHandle> = None;
    let mut bytes = 0;
    let mut texture_bytes = 0;
    let mut frames = 0;
    let mut uploads = 0;
    let mut previous: Option<DecodedFrame> = None;
    let mut render = Vec::new();
    let mut compare = Duration::ZERO;
    let mut convert = Duration::ZERO;
    let mut first_convert = Duration::ZERO;
    let mut first_decoded = Duration::ZERO;
    let mut last_pts = 0;
    let stats = clip.walk(|frame| {
        frames += 1;
        last_pts = frame.timestamp_ns;
        if frames == 1 {
            first_decoded = start.elapsed();
        }
        if mode == "decode" {
            return Ok(());
        }
        let at = Instant::now();
        let changed = previous.as_ref().is_none_or(|old| !same(old, &frame));
        compare += at.elapsed();
        if changed || mode == "all" {
            let at = Instant::now();
            let image: ColorImage = rgb(&frame, if mode == "small" { 2 } else { 1 })?;
            let duration = at.elapsed();
            convert += duration;
            if frames == 1 {
                first_convert = duration;
            }
            let at = Instant::now();
            texture_bytes = image.pixels.len() * 4;
            if let Some(texture) = &mut texture {
                texture.set(image, TextureOptions::LINEAR);
            } else {
                texture = Some(ctx.load_texture("lab", image, TextureOptions::LINEAR));
            }
            let delta = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.image((texture.as_ref().unwrap().id(), egui::vec2(3840.0, 2160.0)));
            });
            for (_, entries) in &delta.textures_delta.set {
                for entry in entries {
                    let [width, height] = entry.image.size();
                    bytes += width * height * 4;
                }
            }
            black_box(delta.shapes.len());
            uploads += 1;
            render.push(at.elapsed().as_secs_f64() * 1000.0);
        }
        if mode == "still" {
            return Err(Error("still sample complete".into()));
        }
        previous = Some(frame);
        Ok(())
    });
    if mode == "still" {
        let error = stats.unwrap_err();
        if error.0 != "still sample complete" {
            return Err(error.0.into());
        }
        std::thread::sleep(Duration::from_secs(2));
    } else {
        println!("input {:?}", stats.map_err(|e| e.0)?);
    }
    render.sort_by(f64::total_cmp);
    let p95 = render.get((render.len() * 95).div_ceil(100).saturating_sub(1));
    println!(
        "mode={mode} frames={frames} uploads={uploads} texture_bytes={texture_bytes} delta_bytes_including_font={bytes} first_decode_ms={:.3} first_convert_ms={:.3} compare_ms={:.3} convert_ms={:.3} egui_delta_p95_ms={p95:?} wall_ms={:.3} last_pts_ns={last_pts} default_interval_ns={}",
        first_decoded.as_secs_f64() * 1000.0,
        first_convert.as_secs_f64() * 1000.0,
        compare.as_secs_f64() * 1000.0,
        convert.as_secs_f64() * 1000.0,
        start.elapsed().as_secs_f64() * 1000.0,
        clip.interval.as_nanos(),
    );
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: getrusage writes a complete rusage to writable storage on success.
    let usage = unsafe {
        if libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        usage.assume_init()
    };
    let seconds = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1_000_000.0;
    println!(
        "user_s={:.6} sys_s={:.6} peak_rss_kib={}",
        seconds(usage.ru_utime), seconds(usage.ru_stime), usage.ru_maxrss
    );
    Ok(())
}
