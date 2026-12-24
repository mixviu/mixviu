use serde_json::{Value, json};
use std::{fs, process::Command};

fn render(values: &[u8], ext: &str, hold: bool, interval: f64) -> Vec<u8> {
    render_for(values, ext, hold, interval, values.len() as f64 / 30.0)
}

fn render_for(values: &[u8], ext: &str, hold: bool, interval: f64, seconds: f64) -> Vec<u8> {
    let (bytes, receipt) = render_with(values, ext, interval, seconds, &[], |t| {
        if hold {
            t["encode"]["hold_identical"] = json!(true);
        }
    });
    let changes = values.windows(2).filter(|w| w[0] != w[1]).count();
    assert_eq!(receipt["frames_encoded"], changes + 1);
    bytes
}

fn render_with(
    values: &[u8],
    ext: &str,
    interval: f64,
    seconds: f64,
    args: &[&str],
    configure: impl FnOnce(&mut Value),
) -> (Vec<u8>, Value) {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("frames");
    fs::create_dir(&dir).unwrap();
    for (i, value) in values.iter().enumerate() {
        let file = fs::File::create(dir.join(format!("{i:03}.png"))).unwrap();
        let mut png = png::Encoder::new(file, 64, 64);
        png.set_color(png::ColorType::Rgb);
        png.write_header()
            .unwrap()
            .write_image_data(&vec![*value; 64 * 64 * 3])
            .unwrap();
    }
    let mut t = json!({"version":1,"duration_s":seconds,
        "video":{"width":64,"height":64,"fps":30,
            "segments":[{"frames":"frames","at_s":0,"duration_s":seconds}]},
        "encode":{"speed":10,"qp":80,"tile_cols":1,"tile_rows":1,
            "threads":1,"chunks":1,"keyint_s":interval}});
    configure(&mut t);
    fs::write(root.path().join("t.json"), t.to_string()).unwrap();
    let out = format!("out.{ext}");
    let result = Command::new(env!("CARGO_BIN_EXE_av"))
        .current_dir(root.path())
        .args(["render", "t.json", "--out", &out])
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let receipt: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(receipt["frames_out"], values.len());
    (fs::read(root.path().join(out)).unwrap(), receipt)
}

fn check(values: &[u8], starts: &[u64], interval: f64) {
    let bytes = render(values, "webm", true, interval);
    let webm = media_webm::Demuxer::new(&bytes).unwrap();
    let n = values.len() as u64;
    let ms = |slot: u64| slot * 1000 / 30;
    assert_eq!(webm.duration, Some(ms(n) as f64));
    assert_eq!(webm.scale_ns, 1_000_000);
    assert_eq!(webm.packets().len(), starts.len());
    assert!(webm.packets()[0].key_frame);
    let mut decoder = media_av1::Decoder::new(1, 1000).unwrap();
    let mut pictures = Vec::new();
    let mut emit = |f: media_av1::DecodedFrame| {
        pictures.push((f.timestamp_ns, f.planes[0].clone()));
        Ok(())
    };
    for (i, packet) in webm.packets().iter().enumerate() {
        let end = starts.get(i + 1).copied().unwrap_or(n);
        assert_eq!(packet.timestamp, ms(starts[i]) as i64);
        assert_eq!(packet.duration, Some(ms(end) - ms(starts[i])));
        decoder
            .submit(packet.data, packet.timestamp * 1_000_000, &mut emit)
            .unwrap();
    }
    decoder.finish(&mut emit).unwrap();
    assert_eq!(pictures.len(), starts.len());
    for (slot, value) in values.iter().enumerate() {
        let now = ms(slot as u64) as i64 * 1_000_000;
        let i = pictures.partition_point(|(time, _)| *time <= now) - 1;
        assert_eq!(pictures[i].0, ms(starts[i]) as i64 * 1_000_000);
        let expected = 16 + u32::from(*value) * 219 / 255;
        assert!(
            pictures[i]
                .1
                .iter()
                .all(|&y| u32::from(y).abs_diff(expected) < 6)
        );
    }

    let bytes = render(values, "mp4", true, interval);
    let movie = craft_media::isobmff::open(bytes.as_slice()).unwrap();
    let track = &movie.tracks[0];
    assert_eq!(track.timescale, 30);
    assert_eq!(movie.duration, n * 1600);
    assert!(movie.moov_offset < track.samples[0].offset);
    assert!(track.samples[0].is_sync);
    let mut samples = track.samples.iter().collect::<Vec<_>>();
    samples.sort_by_key(|s| s.pts);
    assert_eq!(samples.len(), starts.len());
    for (i, s) in samples.iter().enumerate() {
        let end = starts.get(i + 1).copied().unwrap_or(n);
        assert_eq!(s.pts + track.edit_offset, starts[i] as i64);
        assert_eq!(u64::from(s.duration), end - starts[i]);
    }
}

#[test]
fn middle_run() {
    check(&[0, 90, 90, 90, 180, 255], &[0, 1, 4, 5], 2.0);
}

#[test]
fn all_identical_across_keyframes() {
    check(&[90; 63], &[0], 0.1);
}

#[test]
fn final_run() {
    check(&[0, 255, 0, 90, 90, 90], &[0, 1, 2, 3], 2.0);
}

#[test]
fn final_hold_ends_at_a_fractional_slot() {
    let values = [0, 255, 0, 90, 90, 90];
    let webm = render_for(&values, "webm", true, 2.0, 0.21);
    let demux = media_webm::Demuxer::new(&webm).unwrap();
    assert_eq!(demux.duration, Some(210.0));
    assert_eq!(demux.packets().last().unwrap().duration, Some(110));
    let mp4 = render_for(&values, "mp4", true, 2.0, 0.21);
    let movie = craft_media::isobmff::open(mp4.as_slice()).unwrap();
    assert_eq!(movie.duration, 10_080);
    let track = &movie.tracks[0];
    let last = track.samples.iter().max_by_key(|s| s.pts).unwrap();
    assert_eq!(track.timescale, 48_000);
    assert_eq!(last.pts + track.edit_offset, 4800);
    assert_eq!(last.duration, 5280);
}

#[test]
fn distinct_is_byte_identical_with_matching_encoder_settings() {
    let values = [0, 90, 180, 255, 90, 0];
    check(&values, &[0, 1, 2, 3, 4, 5], 2.0);
    let (mp4, _) = render_with(&values, "mp4", 2.0, 0.2, &["--bframes", "0"], |_| {});
    assert_eq!(render(&values, "mp4", true, 2.0), mp4);
    assert_eq!(
        render(&values, "webm", true, 2.0),
        render(&values, "webm", false, 2.0)
    );
}

#[test]
fn webm_rounds_final_hold_to_nearest_millisecond() {
    let bytes = render_for(&[0, 90, 90, 90, 90, 90, 90], "webm", true, 2.0, 0.2199);
    let webm = media_webm::Demuxer::new(&bytes).unwrap();
    let last = webm.packets().last().unwrap();
    let end = last.timestamp as f64 + last.duration.unwrap() as f64;
    assert_eq!(webm.duration, Some(10_555.0 / 48.0));
    assert!((end - webm.duration.unwrap()).abs() <= 0.5);
}

#[test]
fn distinct_pictures_keep_fractional_tail() {
    let values = [0, 90, 180, 255, 90, 0];
    let bytes = render_for(&values, "webm", true, 2.0, 0.21);
    let webm = media_webm::Demuxer::new(&bytes).unwrap();
    assert_eq!(webm.duration, Some(210.0));
    assert_eq!(webm.packets().last().unwrap().duration, Some(44));
    let bytes = render_for(&values, "mp4", true, 2.0, 0.21);
    let movie = craft_media::isobmff::open(bytes.as_slice()).unwrap();
    let video = &movie.tracks[0];
    assert_eq!(movie.duration, 10_080);
    assert_eq!(video.timescale, 48_000);
    assert_eq!(video.samples.last().unwrap().duration, 2080);
}

#[test]
fn programme_fade_precedes_hold_comparison() {
    let (bytes, receipt) = render_with(&[255; 6], "webm", 2.0, 0.2, &[], |t| {
        t["video"]["fade_in_s"] = json!(0.1);
        t["encode"]["hold_identical"] = json!(true);
    });
    assert_eq!(receipt["frames_encoded"], 3);
    let webm = media_webm::Demuxer::new(&bytes).unwrap();
    let times: Vec<_> = webm.packets().iter().map(|p| p.timestamp).collect();
    assert_eq!(times, [0, 33, 66]);
    assert_eq!(webm.packets()[2].duration, Some(134));
}

#[test]
fn parallel_hold_counts_scaled_slots_and_nonempty_chunks() {
    let values = [0, 90, 90, 90, 90, 90, 90, 180, 180];
    let (bytes, receipt) = render_with(&values, "webm", 0.1, 0.3, &[], |t| {
        t["video"]["width"] = json!(32);
        t["encode"]["hold_identical"] = json!(true);
        t["encode"]["chunks"] = json!(2);
    });
    assert_eq!(receipt["parallel_chunks"], 2);
    assert_eq!(receipt["scaling"]["frames"], 9);
    assert_eq!(receipt["chunks"], 2);
    assert_eq!(receipt["stages"]["video"]["codec_attempts"], 2);
    let webm = media_webm::Demuxer::new(&bytes).unwrap();
    assert_eq!(webm.packets().len(), 3);
    assert_eq!(webm.packets()[1].duration, Some(200));
    assert_eq!(webm.packets()[2].timestamp, 233);
    assert!(webm.packets()[2].key_frame);
}

#[test]
fn baseline_without_b_frames_keeps_holds() {
    let (bytes, receipt) = render_with(
        &[0, 90, 90, 90, 180, 180],
        "mp4",
        2.0,
        0.2,
        &["--bframes", "0", "--h264-profile", "baseline"],
        |t| t["encode"]["hold_identical"] = json!(true),
    );
    assert_eq!(receipt["encode"]["h264_profile"], "baseline");
    assert_eq!(receipt["encode"]["bframes"], 0);
    let movie = craft_media::isobmff::open(bytes.as_slice()).unwrap();
    let samples = &movie.tracks[0].samples;
    assert_eq!(samples.len(), 3);
    assert_eq!(samples[1].duration, 3);
    assert!(samples.iter().all(|s| s.pts == s.dts));
}
