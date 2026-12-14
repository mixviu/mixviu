use craft_media::isobmff::{self, CodecConfig, TrackKind};
use serde_json::{Value, json};
use std::fs::File;

pub(super) fn probe(file: &File) -> super::Result<Value> {
    let movie = isobmff::open(file)?;
    if movie.timescale == 0 {
        return Err("MP4: zero movie timescale".into());
    }
    let mut tracks = Vec::new();
    let mut frames = 0;
    let mut packets = 0;
    let mut keyframes = 0;
    for track in &movie.tracks {
        let is_video = track.kind == TrackKind::Video;
        let samples = track.samples.len();
        packets += samples;
        if is_video {
            frames += samples;
            keyframes += track.samples.iter().filter(|sample| sample.is_sync).count();
        }
        let entry = track.entries.first();
        let codec = entry.map(|entry| match entry.codec {
            CodecConfig::Avc(_) => "V_MPEG4/ISO/AVC".into(),
            CodecConfig::Aac(_) => "A_AAC".into(),
            _ => String::from_utf8_lossy(&entry.format.0).into_owned(),
        });
        let audio = entry.and_then(|entry| entry.audio.as_ref());
        let sample_ticks: u64 = track.samples.iter().map(|s| u64::from(s.duration)).sum();
        let fps = (is_video && sample_ticks != 0 && track.timescale != 0)
            .then(|| samples as f64 * f64::from(track.timescale) / sample_ticks as f64);
        tracks.push(json!({
            "number": track.id, "codec": codec, "width": track.width, "height": track.height,
            "fps": fps, "sample_rate": audio.map(|a| a.sample_rate),
            "channels": audio.map(|a| a.channels), "packets": samples
        }));
    }
    let timescale = f64::from(movie.timescale);
    let chapters: Vec<_> = movie
        .read_chapters(file)?
        .iter()
        .map(|chapter| json!({"t": chapter.start as f64 / timescale, "title": chapter.title}))
        .collect();
    Ok(json!({
        "container": "mp4", "duration": movie.duration as f64 / timescale,
        "tracks": tracks, "chapters": chapters, "frames": frames,
        "packets": packets, "keyframes": keyframes, "cues": 0
    }))
}
