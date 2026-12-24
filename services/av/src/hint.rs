use std::{ffi::OsStr, fmt, path::Path};

pub const HEVC: &str =
    "HEVC (H.265) is patent-encumbered and av does not decode it. Use ffmpeg first.";

#[derive(Debug)]
pub struct Refusal {
    pub reason: String,
    pub command: String,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}\nTry: {}", self.reason, self.command)
    }
}

impl std::error::Error for Refusal {}

pub fn refuse<T>(reason: impl Into<String>, command: String) -> crate::Result<T> {
    Err(Box::new(Refusal {
        reason: reason.into(),
        command,
    }))
}

fn quote(arg: &OsStr) -> String {
    let arg = arg.to_string_lossy();
    if !arg.is_empty()
        && arg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/-._:@+=,".contains(&b))
    {
        arg.into_owned()
    } else {
        shell_quote(&arg)
    }
}

fn shell_quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', "'\\''"))
}

pub fn ffmpeg_path(path: &Path) -> String {
    let arg = path.to_string_lossy();
    if arg.starts_with('-') {
        // Shell quoting alone still passes a leading dash to ffmpeg.
        shell_quote(&format!("./{arg}"))
    } else if arg
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.'))
    {
        quote(path.as_os_str())
    } else {
        shell_quote(&arg)
    }
}

pub fn command(args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> String {
    args.into_iter()
        .map(|arg| quote(arg.as_ref()))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn video(input: &Path, next: impl FnOnce(&Path) -> String) -> String {
    let mut name = input.as_os_str().to_owned();
    name.push(".av1.webm");
    let output = Path::new(&name);
    format!(
        "ffmpeg -i {} -c:v libaom-av1 -c:a libopus {} && {}",
        ffmpeg_path(input),
        ffmpeg_path(output),
        next(output)
    )
}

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
