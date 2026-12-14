use av2::render::{self, Mp4Options};
use std::{
    ffi::OsString,
    io::{self, Write},
    path::Path,
    process::ExitCode,
};
mod decode;

const USAGE: &str = "+usage: av2 render TIMELINE.json --out FILE.webm|FILE.mp4 [--cpu N] [--mem BYTES] [--progress] [MP4 OPTIONS]
       av2 audio TIMELINE.json --out FILE.webm|FILE.m4a|FILE.mp4 [--wav FILE.wav] [--cpu N] [--mem BYTES] [--progress] [MP4 OPTIONS]
       av2 decode FILE.webm|FILE.mp4|FILE.m4a [--y4m OUT.y4m] [--framemd5 OUT.txt] [--wav OUT.wav] [--max-output-bytes N]
       av2 probe FILE.webm|FILE.mp4|FILE.m4a|FILE.wav
       av2 help | av2 --help

MP4 options (defaults in parentheses):
  --h264-crf N               0–51 (18)
  --h264-profile PROFILE     baseline|main|high (high)
  --keyint-s S               GOP seconds, 1/30–10800 (2), rounded to frames
  --bframes N                0–3 (2, or 0 for baseline)
  --aac-kbps N               64–512 (384)

H.264 options on audio-only MP4 are validated and have no effect on AAC.
WebM decode requires a video output. MP4 decode accepts WAV-only output.";

fn usage_error(message: &str) -> ExitCode {
    let _ = media_audio::cli::diagnostic(format_args!("{message}\n{USAGE}"));
    ExitCode::from(64)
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
    let mut mp4 = false;
    if let Some(input) = args.next() {
        if input.as_encoded_bytes().starts_with(b"--") {
            return usage_error(&format!(
                "expected input path, got {}",
                input.to_string_lossy()
            ));
        }
        plain.push(input);
    }
    while let Some(arg) = args.next() {
        if encoding && arg == "--progress" {
            plain.push(arg);
            continue;
        }
        let name = arg.to_str().unwrap_or_default();
        if encoding && Mp4Options::FLAGS.contains(&name) {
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
                    let ext = Path::new(&value).extension().and_then(|ext| ext.to_str());
                    mp4 = ext == Some("mp4") || (command == "audio" && ext == Some("m4a"));
                }
                plain.push(value);
            }
        } else {
            return usage_error(&format!("unknown option: {}", arg.to_string_lossy()));
        }
    }
    let result = (|| {
        if !mp4 && let Some((name, _)) = options.first() {
            return Err(format!("{name} requires MP4 output").into());
        }
        let settings = Mp4Options::parse(&options)?;
        let args = plain.into_iter();
        match command {
            "render" => render::run_with_mp4(args, settings),
            "audio" if mp4 => render::audio_mp4(args, settings),
            "audio" => media_audio::cli::run(args),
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
