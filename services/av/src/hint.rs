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
        format!("'{}'", arg.replace('\'', "'\\''"))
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
    let first = command([
        OsStr::new("ffmpeg"),
        OsStr::new("-i"),
        input.as_os_str(),
        OsStr::new("-c:v"),
        OsStr::new("libaom-av1"),
        OsStr::new("-c:a"),
        OsStr::new("libopus"),
        output.as_os_str(),
    ]);
    format!("{first} && {}", next(output))
}

#[cfg(feature = "image-png")]
pub fn image(input: &Path, next: impl FnOnce(&Path) -> String) -> String {
    let mut name = input.as_os_str().to_owned();
    name.push(".png");
    let output = Path::new(&name);
    let first = command([
        OsStr::new("ffmpeg"),
        OsStr::new("-i"),
        input.as_os_str(),
        OsStr::new("-frames:v"),
        OsStr::new("1"),
        output.as_os_str(),
    ]);
    format!("{first} && {}", next(output))
}
