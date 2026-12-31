pub use media_play::hint::{HEVC, Refusal, command, ffmpeg_path, mp4_rewrite, refuse, video};

#[cfg(feature = "image-png")]
use std::path::Path;

#[cfg(feature = "image-png")]
pub fn image(input: &Path, next: impl FnOnce(&Path) -> String) -> String {
    let mut name = input.as_os_str().to_owned();
    name.push(".png");
    let output = Path::new(&name);
    format!(
        "ffmpeg -i {} -frames:v 1 {} && {}",
        ffmpeg_path(input),
        ffmpeg_path(output),
        next(output)
    )
}
