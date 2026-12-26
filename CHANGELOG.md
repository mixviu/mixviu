# Changelog

This file records notable changes in the [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) format.
Day-to-day changes appear in the [nightly Changelog videos](https://www.youtube.com/channel/UCQnAzIaRydbPasYv38OI0KA),
in `git log` and in [merged pull requests](https://github.com/mixviu/mixviu/pulls?q=is%3Apr+is%3Amerged).

## [Unreleased]

The Solstice Alpha, MixViu's first public release, is planned for 21 December 2026.
See the [known limits](docs/known-limits.md) before installing.

### Changed

- An app on the startup list now opens where you closed its last ordinary Wayland window.

- A restart keeps the [last saved window places](engines/viud/README.md#saved-window-places)
  of closed apps. Up to 64 app IDs and their places persist without a time limit
  until replaced, forgotten or evicted oldest closed app first.

### Added

- [`mix`](engines/mix) provides a login shell, REPL and scripting language with structured values and a built-in manual.
- [`mixd`](engines/mixd) hosts headless services in one multi-call binary and runs Mix services with `mixd serve`.
- [`viud`](engines/viud) provides Wayland rendering, input, capture, and window and output control through the `comp` Bus service.
- [`viu`](engines/viu) hosts desktop and app scenes using shared widgets, declarative layouts and Mix behaviours.
- The [Bus](docs/bus-contract.md) routes authorised calls through `noded`. Apps expose typed actions through `<app>.actions` and run them through `<app>.execute`.
- `noded` keeps a rotating history of Bus traffic. [bustap](apps/bustap) shows live activity, and [`mix-mcp`](services/mix-mcp) exposes Bus calls to MCP clients.
- [Server services](docs/services.md) include mail hosting with `maild`, web hosting and reverse proxying with `webd`, and authoritative DNS with `dnsd`.
- [System services](docs/services.md) include profile settings with `settingsd`, host administration with `hostd`, and local semantic indexing with `indexd`.
- Desktop Mix apps include [dopus](apps/dopus) for twin-pane file management, the [terminal](apps/term), the [email client](apps/email) and the [text editor](apps/ced).
- Desktop tools include the [system monitor](apps/monitor), [screenshot tool](apps/screenshot) and [preferences](apps/prefs).
- [deck](apps/deck) displays slides, [workshop](apps/workshop) provides an agent workspace and the [widget gallery](apps/gallery) shows the available widgets.
- [`av`](services/av) renders audio and video timelines to AV1 and Opus WebM by default, or H.264 and AAC MP4; reads and writes MP3, FLAC, Ogg Vorbis, M4A and WAV; and converts PNG, JPEG, AVIF, WebP and GIF images. It is pure Rust, with no ffmpeg.

### Fixed

- A picture that makes its decoder panic now fails on its own. Later pictures and thumbnails still open.

[Unreleased]: https://github.com/mixviu/mixviu/commits/main/
