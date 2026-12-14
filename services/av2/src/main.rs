use av2::render;
use std::process::ExitCode;
mod decode;

const USAGE: &str = "usage: av2 render TIMELINE.json --out FILE.webm|FILE.mp4 [--cpu N] [--mem BYTES] [--progress]\n       av2 audio TIMELINE.json --out FILE.webm [--wav FILE.wav] [--cpu N] [--mem BYTES] [--progress]\n       av2 decode FILE.webm [--y4m OUT.y4m] [--framemd5 OUT.txt] [--wav OUT.wav] [--max-output-bytes N]\n       av2 probe FILE.webm|FILE.mp4|FILE.wav";

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    match args.next().as_deref() {
        Some(command) if command == "render" => match render::run(args) {
            Ok(code) => ExitCode::from(code),
            Err(e) => {
                let _ = media_audio::cli::diagnostic(format_args!("{e}"));
                ExitCode::from(2)
            }
        },
        Some(command) if command == "audio" => match media_audio::cli::run(args) {
            Ok(code) => ExitCode::from(code),
            Err(e) => {
                let _ = media_audio::cli::diagnostic(format_args!("{e}"));
                ExitCode::from(2)
            }
        },
        Some(command) if command == "decode" || command == "probe" => {
            match decode::run(command == "probe", args) {
                Ok(code) => ExitCode::from(code),
                Err(e) => {
                    let _ = media_audio::cli::diagnostic(format_args!("{e}"));
                    ExitCode::from(2)
                }
            }
        }
        _ => {
            let _ = media_audio::cli::diagnostic(format_args!("{USAGE}"));
            ExitCode::from(2)
        }
    }
}
