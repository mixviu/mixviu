use av::render::{self, Mp4Options};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    path::Path,
    process::ExitCode,
};
mod audio_file;
mod decode;

const USAGE: &str = "usage: av render TIMELINE.json --out FILE.webm|FILE.mp4 [--cpu N] [--mem BYTES] [--progress] [MP4 OPTIONS]
       av audio TIMELINE.json --out FILE.webm|FILE.opus|FILE.m4a|FILE.mp4|FILE.mp3|FILE.flac|FILE.ogg [--wav FILE.wav] [--cpu N] [--mem BYTES] [--progress] [FORMAT OPTIONS]
       av decode FILE.webm|FILE.opus|FILE.mp4|FILE.m4a|FILE.mp3|FILE.flac|FILE.ogg [--y4m OUT.y4m] [--framemd5 OUT.txt] [--wav OUT.wav] [--max-output-bytes N]
       av probe FILE.webm|FILE.opus|FILE.mp4|FILE.m4a|FILE.wav|FILE.mp3|FILE.flac|FILE.ogg
       av help | av --help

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
MP3, FLAC and Ogg Vorbis decode optionally write WAV.";

fn usage_error(message: &str) -> ExitCode {
    let _ = media_audio::cli::diagnostic(format_args!("{message}\n{USAGE}"));
    ExitCode::from(64)
}

fn quote_arg(value: &OsStr) -> String {
    let value = value.to_string_lossy();
    if !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
    {
        value.into_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

fn refusal(reason: String, command: String) -> Box<dyn std::error::Error> {
    let receipt = serde_json::json!({
        "published": false, "hint": {"command": command, "reason": reason},
    });
    let _ = decode::receipt_line(&receipt.to_string());
    format!("{reason}\n{command}").into()
}

fn encode_alternative(
    command: &str,
    args: &[OsString],
    ext: &str,
    flags: impl IntoIterator<Item = (String, OsString)>,
) -> String {
    let mut command = format!("av {command}");
    let mut args = args.iter();
    if let Some(input) = args.next() {
        command.push_str(&format!(" {}", quote_arg(input)));
    }
    while let Some(flag) = args.next() {
        command.push_str(&format!(" {}", quote_arg(flag)));
        if flag != "--progress"
            && let Some(value) = args.next()
        {
            let value = if flag == "--out" {
                quote_arg(Path::new(value).with_extension(ext).as_os_str())
            } else {
                quote_arg(value)
            };
            command.push_str(&format!(" {value}"));
        }
    }
    for (flag, value) in flags {
        command.push_str(&format!(" {flag} {}", quote_arg(&value)));
    }
    command
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let command = args.next();
    let Some(command) = command.as_deref().and_then(|s| s.to_str()) else {
        return usage_error("expected a subcommand");
    };
    let flags: &[&str] = match command {
        "--help" | "help" if args.len() == 0 => {
            let _ = writeln!(io::stdout().lock(), "{USAGE}");
            return ExitCode::SUCCESS;
        }
        "render" => &["--out", "--cpu", "--mem"],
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
    plain.extend(args.next());
    while let Some(arg) = args.next() {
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
            return usage_error(&format!("unknown option: {}", arg.to_string_lossy()));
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
        let settings = Mp4Options::parse(&options)?;
        if !audio_options.is_empty() {
            for family in ["mp3", "flac", "ogg"] {
                audio_file::Options::parse(Some(family), &audio_options)?;
            }
        }
        if !mp4 && let Some((name, _)) = options.first() {
            return Err(refusal(
                format!("{name} requires MP4 output"),
                encode_alternative(command, &plain, "mp4", options),
            ));
        }
        let tagged = matches!(ext, Some("mp3" | "flac" | "ogg"));
        for (flag, _) in &audio_options {
            let option_ext = audio_file::option_extension(flag);
            let (needed, reason) = match option_ext {
                _ if command == "render" => {
                    let action = if option_ext.is_some() {
                        "does not apply standalone audio codec settings"
                    } else {
                        "does not write audio tags"
                    };
                    (
                        option_ext.unwrap_or("mp3"),
                        format!(
                            "{flag} is an audio option. av render {action}. The alternative requires an audio timeline."
                        ),
                    )
                }
                Some(needed) if ext != Some(needed) => {
                    (needed, format!("{flag} requires .{needed} output"))
                }
                None if !tagged => (
                    "mp3",
                    format!(
                        "{flag} requires .mp3, .flac or .ogg output (MP4 tag writing is unavailable)"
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
            return Err(refusal(
                reason,
                encode_alternative("audio", &plain, needed, compatible),
            ));
        }
        let standalone = if command == "audio" {
            audio_file::Options::parse(ext, &audio_options)?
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
    match result {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            let _ = media_audio::cli::diagnostic(format_args!("{e}"));
            ExitCode::from(2)
        }
    }
}
