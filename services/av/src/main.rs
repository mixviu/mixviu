use av::{
    hint,
    render::{self, Mp4Options},
};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    path::Path,
    process::ExitCode,
};
mod audio_file;
mod decode;
#[cfg(feature = "image-png")]
mod pictures;
#[cfg(feature = "image-png")]
mod still;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

// Dependencies call these two; this crate does not. glibc 2.43 gave them new
// symbol versions, so an av built there would not start on an older server.
// Defined here, they are linked from libm instead of taken from glibc.
// Remove both once server binaries are built in a pinned Debian 13 image.
#[unsafe(no_mangle)]
extern "C" fn acosf(x: f32) -> f32 {
    libm::acosf(x)
}
#[unsafe(no_mangle)]
extern "C" fn atan2f(y: f32, x: f32) -> f32 {
    libm::atan2f(y, x)
}

const USAGE: &str = concat!(
    "av is a standalone command-line tool for everyday audio, video and image conversion.\n",
    "Licence: ",
    env!("CARGO_PKG_LICENSE"),
    "\n\n",
    "usage: av render TIMELINE.json --out FILE.webm|FILE.mp4 [--font FILE] [--cpu N] [--mem BYTES] [--progress] [MP4 OPTIONS]
       av audio TIMELINE.json --out FILE.webm|FILE.opus|FILE.m4a|FILE.mp4|FILE.mp3|FILE.flac|FILE.ogg [--wav FILE.wav] [--cpu N] [--mem BYTES] [--progress] [FORMAT OPTIONS]
       av decode FILE.webm|FILE.opus|FILE.mp4|FILE.m4a|FILE.mp3|FILE.flac|FILE.ogg [--y4m OUT.y4m] [--framemd5 OUT.txt] [--wav OUT.wav] [--max-output-bytes N]
       av probe FILE.webm|FILE.opus|FILE.mp4|FILE.m4a|FILE.wav|FILE.mp3|FILE.flac|FILE.ogg
       av convert IN OUT [--quality N | --lossless] [--max-size N | --size WxH] [--font FILE] [--strip] [--srgb]
       av convert FILES... --to png|jpg|avif|webp|gif --out DIR [CONVERT OPTIONS]
       av frame VIDEO OUT.png|OUT.jpg|OUT.avif|OUT.webp --at TIME
       av thumbs VIDEO DIR --every 10s [--max-size N]
       av frames VIDEO DIR [--fps N]
       av gif VIDEO OUT.gif [--from TIME --to TIME] [--fps 12] [--width 480] [--loop N]
       av slideshow DIR|FILES... OUT.webm|OUT.mp4 [--each 3s] [--size WxH]
       av redact IN OUT.png|OUT.jpg|OUT.avif|OUT.webp --regions FILE.json [--factor N]
       av probe IMAGE|TAKE.vfl [--json]
       av help | av --help
       av --version

Image commands accept --dry-run. Image quality is 0–100 (default 80).
Convert accepts PNG, JPEG, AVIF, WebP, GIF and SVG inputs. Render timeline stills accept PNG and SVG.
SVG needs the image-svg feature. Convert uses the SVG size or viewBox unless --size or --max-size is given.
Repeat --font FILE to supply local font files for SVG text.
SVG text is limited to 7 text elements, 4,096 input characters and 4,096 shaped glyphs per document.
Image commands, probe, decode, render and audio accept --json for refusal receipts.
WebP supports lossy and lossless writes. GIF and video conversions use the image track.
--strip drops EXIF and XMP, and --srgb converts colours to sRGB and drops the ICC profile.
Redact paints an ordered list of cover and keep rectangles from
{\"regions\":[{\"op\":\"cover\",\"x\":0,\"y\":0,\"w\":100,\"h\":50}]} in physical pixels; later entries win.
A cover keeps only a grid averaged over --factor pixels (24; at least 16), then frosts it.
Redact strips metadata, writes sRGB with no profile and flattens alpha over black.

MP4 options (defaults in parentheses):
  --h264-crf N               0–51 (18)
  --h264-profile PROFILE     baseline|main|high (high)
  --keyint-s S               GOP seconds, 1/30–10800 (2), rounded to frames
  --bframes N                0–3 (2, or 0 for baseline)
  --aac-kbps N               64–512 (384)

MP3 options (choose one):
  --mp3-kbps N               MPEG-1 CBR bitrate in 32–320 (320)
  --mp3-vbr Q                VBR quality 0–9 (0 highest)
FLAC options:
  --flac-level N             0–8 (5)
  --bits N                   16 or 24 (24)
Ogg Vorbis options:
  --vorbis-quality Q         -1–10 (6)
Tags for MP3, FLAC and Ogg:
  --title TEXT --artist TEXT --album TEXT --date TEXT --comment TEXT

H.264 options on audio-only MP4 are validated and have no effect on AAC.
Video WebM decode requires a video output. MP4 and audio WebM accept WAV-only output.
MP3, FLAC, Ogg Vorbis and Ogg Opus decode optionally write WAV."
);

fn usage_error(message: &str) -> ExitCode {
    let _ = media_audio::cli::diagnostic(format_args!("{message}\n{USAGE}"));
    ExitCode::from(64)
}

fn encode_alternative(
    command: &str,
    args: &[OsString],
    ext: &str,
    flags: impl IntoIterator<Item = (String, OsString)>,
    json: bool,
) -> String {
    let mut argv = vec![OsString::from("av"), OsString::from(command)];
    let mut args = args.iter();
    argv.extend(args.next().cloned());
    while let Some(flag) = args.next() {
        argv.push(flag.clone());
        if flag != "--progress"
            && let Some(value) = args.next()
        {
            let value = if flag == "--out" {
                Path::new(value).with_extension(ext).into_os_string()
            } else {
                value.clone()
            };
            argv.push(value);
        }
    }
    for (flag, value) in flags {
        argv.extend([OsString::from(flag), value]);
    }
    argv.extend(json.then(|| OsString::from("--json")));
    hint::command(argv)
}

fn main() -> ExitCode {
    buildinfo::exit_on_version!();
    let mut args = std::env::args_os().skip(1);
    let mut command = args.next();
    if command.as_deref() == Some(OsStr::new("--private")) {
        // This is the standalone CLI, before any codec or progress threads.
        // The caller and other processes retain their own creation masks.
        unsafe { libc::umask(0o077) };
        command = args.next();
    }
    let Some(command) = command.as_deref().and_then(|s| s.to_str()) else {
        return usage_error("expected a subcommand");
    };
    let args = args.collect::<Vec<_>>();
    if args.len() == 1 && args[0] == "--help" {
        let _ = writeln!(io::stdout().lock(), "{USAGE}");
        return ExitCode::SUCCESS;
    }
    let json = args.iter().skip(1).any(|arg| arg == "--json");
    if matches!(
        command,
        "convert" | "frame" | "frames" | "thumbs" | "gif" | "slideshow" | "redact"
    ) {
        #[cfg(feature = "image-png")]
        return finish(pictures::run(command, &args), json);
        #[cfg(not(feature = "image-png"))]
        return finish(
            hint::refuse(
                "image commands require an av build with image-png enabled",
                "cargo build --release -p av".into(),
            ),
            json,
        );
    }
    let flags: &[&str] = match command {
        "--help" | "help" if args.is_empty() => {
            let _ = writeln!(io::stdout().lock(), "{USAGE}");
            return ExitCode::SUCCESS;
        }
        "render" => &["--out", "--cpu", "--mem", "--font"],
        "audio" => &["--out", "--cpu", "--mem", "--wav"],
        "decode" => &["--y4m", "--framemd5", "--wav", "--max-output-bytes"],
        "probe" => &[],
        _ => return usage_error(&format!("unknown subcommand or arguments: {command}")),
    };
    let encoding = matches!(command, "render" | "audio");
    let mut plain = Vec::new();
    let mut options = Vec::<(String, OsString)>::new();
    let mut audio_options = Vec::<(String, OsString)>::new();
    let mut output = None;
    // The first argument is a path, including literal names like --progress.
    let original = args.clone();
    let mut args = args.into_iter();
    plain.extend(args.next());
    while let Some(arg) = args.next() {
        if arg == "--json" {
            if !encoding {
                plain.push(arg);
            }
            continue;
        }
        if encoding && arg == "--progress" {
            plain.push(arg);
            continue;
        }
        let name = arg.to_str().unwrap_or_default();
        let option_set = if encoding && Mp4Options::FLAGS.contains(&name) {
            Some(&mut options)
        } else if encoding
            && (audio_file::FLAGS.contains(&name) || audio_file::TAG_FLAGS.contains(&name))
        {
            Some(&mut audio_options)
        } else {
            None
        };
        if let Some(options) = option_set {
            let Some(value) = args.next() else {
                return usage_error(&format!("missing value for {name}"));
            };
            if options.iter().any(|(flag, _)| flag == name) {
                return usage_error(&format!("duplicate option: {name}"));
            }
            options.push((name.to_owned(), value));
        } else if flags.contains(&name) {
            plain.push(arg);
            if let Some(value) = args.next() {
                if plain.last().is_some_and(|arg| arg == "--out") {
                    output = Some(value.clone());
                }
                plain.push(value);
            }
        } else {
            let corrected: Vec<_> = original
                .into_iter()
                .enumerate()
                .filter_map(|(i, value)| (i == 0 || value != arg).then_some(value))
                .collect();
            return finish_with_code(
                hint::refuse(
                    format!("unknown option: {}", arg.to_string_lossy()),
                    legacy_command(command, corrected),
                ),
                json,
                64,
            );
        }
    }
    let result = (|| {
        if encoding && output.is_none() {
            return Err(format!("{command}: missing --out").into());
        }
        let extension = output
            .as_deref()
            .and_then(|out| Path::new(out).extension())
            .and_then(OsStr::to_str)
            .map(str::to_ascii_lowercase);
        let ext = extension.as_deref();
        let mp4 = ext == Some("mp4") || (command == "audio" && ext == Some("m4a"));
        let retry = || {
            legacy_command(
                command,
                plain.iter().cloned().chain(json.then(|| "--json".into())),
            )
        };
        let settings = Mp4Options::parse(&options).map_err(|error| {
            if mp4 {
                Box::new(hint::Refusal {
                    reason: error.to_string(),
                    command: retry(),
                })
            } else {
                error
            }
        })?;
        if !audio_options.is_empty() {
            for family in ["mp3", "flac", "ogg"] {
                audio_file::Options::parse(Some(family), &audio_options)?;
            }
        }
        if !mp4 && let Some((name, _)) = options.first() {
            return hint::refuse(
                format!("{name} requires MP4 output"),
                encode_alternative(command, &plain, "mp4", options, json),
            );
        }
        let tagged = matches!(ext, Some("mp3" | "flac" | "ogg" | "opus"));
        for (flag, _) in &audio_options {
            let option_ext = audio_file::option_extension(flag);
            let (needed, reason) = match option_ext {
                _ if command == "render" => {
                    let action = if option_ext.is_some() {
                        "does not apply standalone audio codec settings"
                    } else {
                        "does not write audio tags"
                    };
                    let reason = format!("{flag} is an audio option. av render {action}.");
                    let audio_timeline = plain
                        .first()
                        .is_some_and(|path| render::check_audio_timeline(Path::new(path)).is_ok());
                    if !audio_timeline {
                        let video_ext = ext
                            .filter(|ext| matches!(*ext, "mp4" | "webm"))
                            .unwrap_or("mp4");
                        return hint::refuse(
                            reason,
                            encode_alternative("render", &plain, video_ext, options, json),
                        );
                    }
                    (option_ext.unwrap_or("mp3"), reason)
                }
                Some(needed) if ext != Some(needed) => {
                    (needed, format!("{flag} requires .{needed} output"))
                }
                None if !tagged => (
                    "mp3",
                    format!(
                        "{flag} requires .mp3, .flac, .ogg or .opus output (MP4 tag writing is unavailable)"
                    ),
                ),
                _ => continue,
            };
            let compatible = audio_options
                .iter()
                .filter(|(option, _)| {
                    audio_file::option_extension(option).is_none_or(|e| e == needed)
                })
                .cloned();
            return hint::refuse(
                reason,
                encode_alternative("audio", &plain, needed, compatible, json),
            );
        }
        let standalone = if command == "audio" {
            audio_file::Options::parse(ext, &audio_options).map_err(|error| hint::Refusal {
                reason: error.to_string(),
                command: retry(),
            })?
        } else {
            None
        };
        let args = plain.into_iter();
        match command {
            "render" => render::run_with_mp4(args, settings),
            "audio" if mp4 => render::audio_mp4(args, settings),
            "audio" => match standalone {
                Some((options, tags)) => audio_file::render(args, options, tags),
                None => media_audio::cli::run(args),
            },
            _ => decode::run(command == "probe", args),
        }
    })();
    finish(result, json)
}

fn legacy_command(command: &str, args: impl IntoIterator<Item = OsString>) -> String {
    hint::command(
        [OsString::from("av"), OsString::from(command)]
            .into_iter()
            .chain(args),
    )
}

fn finish(result: Result<u8>, json: bool) -> ExitCode {
    finish_with_code(result, json, 2)
}

fn finish_with_code(result: Result<u8>, json: bool, error_code: u8) -> ExitCode {
    match result {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            if json && let Some(hint) = e.downcast_ref::<hint::Refusal>() {
                let _ = writeln!(
                    io::stdout().lock(),
                    "{}",
                    serde_json::json!({"published": false, "hint": {
                        "command": hint.command, "reason": hint.reason
                    }})
                );
            }
            if error_code == 64 {
                usage_error(&e.to_string())
            } else {
                let _ = media_audio::cli::diagnostic(format_args!("{e}"));
                ExitCode::from(error_code)
            }
        }
    }
}
