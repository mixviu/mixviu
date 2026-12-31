# Dopus on generic Viu

Run the Mix file manager with `viu run apps/dopus [LEFT [RIGHT]]`. It uses the native application config directory and forwards paths to a running instance. `--headless` serves the core without a window; `--print-config` resolves config before connecting. Tests can isolate persistence with `--profile PROFILE_DIR`. Use disposable files for mutation tests. The full inventory and acceptance state are in [the port record](../../docs/ports/dopus.md).

The generic executable also hosts the reusable file chooser: `viu run apps/dopus --choose-service PROFILE_DIR --service files`. Application behaviour and composition remain in `chooser.mix`, `chooser-engine.mix` and `chooser.scene.mix`; Viu owns native viewports, bounded runtime delivery, captures and reply fences.

That same running `files` provider opens picture and video windows on demand.
Send `files.view {path:"/absolute/image.png", fullscreen:false}`,
`files.view {path:"/absolute/clip.webm", autoplay:true, at_ms:0}` or
`files.view {paths:["/absolute/a.png","/absolute/b.webm"], index:1}`;
the reply contains a `viewport` to address subsequent calls. A single path
discovers adjacent pictures and WebM/MP4 videos in its folder; a supplied list
keeps its order. There are at most eight viewer windows, each composed and
controlled by the Mix bundle in `viewer/` using Viu's shared retained
raster/image and `video` primitives.

Use `files.view.actions {viewport}` (which lists only the actions that apply to
the open file) and `files.view.execute {viewport, id, params}`:
- Common: `open` (`path`, optional `autoplay`, `at_ms`), `next`, `prev`,
  `first`, `last`, `fullscreen`, `state`.
- Pictures: `fit`, `actual`, `zoom` (`params.factor`), `pan`.
- Videos: `play`, `pause`, `toggle`, `seek` (exactly one of `ms`, `by_ms`,
  `chapter`; optional `mode`: `auto`, `exact`, `keyframe`), `step` (`frames`),
  `volume` (`level` 0..1), `mute` (`on`).

`files.view.state {viewport}` reports readiness, image metadata or live `media`
playback state (or `null` for a picture), navigation and errors;
`files.view.close {viewport}` closes only that window and ends any player
helper. `files.view.capture {viewport, name:"image.png"}` uses the native GPU
readback. The viewport may be omitted when exactly one is open. Playback state
changes (`playing`, `paused`, `ended`, `error`) are published once each on the
Bus under `files.view.<event>` (no polling).

Left/Right and Home/End navigate for both kinds; Enter toggles fullscreen and
Escape leaves it. No function key and no modified arrow is bound.
For pictures, Fit is the default; double-click toggles 1:1, `F`/`1` switch fit
and 1:1, Ctrl+wheel or `+/-` zooms, and dragging pans.
For videos, opening directly (double-click, `viewer FILE`, drop, `files.view`)
plays at once, while stepping in via previous or next opens paused on the first
picture. At the end, the last picture stays paused and play starts again from
0 (no auto-advance). The title bar replaces Fit and 1:1 with Play/Pause, and
the video control keeps its transport bar. Video keys: Space/`K` play or pause,
`J`/`L` seek -/+10 s, `,`/`.` step one picture while paused, PageUp/PageDown
chapters, `0` start, `M` mute, Up/Down volume by 5%. Unsupported video files
(`.mkv`, `.mov`, HEVC, 10-bit, interlaced, sound-only, or unsupported edit
lists) are refused with a working command from `hint.rs` (`ffmpeg` to convert
to AV1 WebM or rewrite tables, or `av decode` + `pw-play` for sound-only).
Playback errors appear in the status line and `state`;
missing or lost sound is noted once quietly while the picture plays on.

The viewer opens PNG, JPEG, WebP, GIF, SVG, AVIF, WebM (AV1/Opus) and MP4
(`.mp4`, `.m4v`: progressive 8-bit 4:2:0 H.264 with optional AAC-LC). GIF playback follows file
delays (zero delay uses 100 ms), pauses when unfocused or minimised, and
refuses more than 256 frames or 64 MiB of decoded pixels.
SVG uses the existing resvg raster-images build, without text/fonts. Its
retained vector tree is rasterised at device scale again when zoom grows
more than 25% (or shrinks below half the texture size). The footer notes
`text not rendered` when the document contains text. Limits: 1 MiB UTF-8
input, 4,096 elements, depth 128, 8,192 pixels per side and 8,388,608 output
pixels. DTDs, external href/URLs, CSS escapes/imports, use/filter/marker,
script and foreignObject are refused. Only embedded raster data images and
local fragment references are allowed; nested SVG data images are omitted.
The same bounded renderer supplies Dopus previews.

Opening a supported picture, WebM or MP4 video from a lister or its preview button calls this
provider. `mix apps/viewer/viewer.mix [--fullscreen] FILE|FOLDER` is a thin
Bus client; `mix.viewer.desktop` keeps the PNG/JPEG/WebP/GIF/SVG/AVIF/WebM/MP4 open-with
registration. If the provider is absent, the launcher reports an error.
It does not start another image implementation.

`core.mix`, `operations.mix`, `reducer.mix`, `presentation.mix` and `app.mix` own file-manager policy. The app uses the shared gold frame, navigation rail, virtual tree tables, dialogs, metadata and preview facilities. Intra-app traffic stays in process; live settings use the native authority.

The former `viu-dopus` executable and Rust comparator are retired. Their source remains in git history; clean pinned MixOS gold is the oracle. Mix chooser and raw-name contract tests now live with Viu.

Agents can choose the active pane with `dopus.execute {id:"nav.pane-left"}` or
`dopus.execute {id:"nav.pane-right"}`. These idempotent actions are listed by
`dopus.actions` and work headlessly. They preserve locations and selections;
subsequent selection and file actions use that pane. `nav.switch-pane` still
toggles. `dopus.open` with a pane target changes its location and preserves
the active pane.
Pane actions set the active pane but do not move keyboard focus out of a focused widget.

To copy `harbour.jpg` from the left pane into the right pane, send these
Bus requests to Dopus:

```text
dopus.select {"pane":"left","names":["harbour.jpg"]}
dopus.execute {"id":"file.copy-other-pane","params":{"pane":"left"}}
```

The selection reply is `{"pane":0,"count":1,"selected":["/home/user/Pictures/harbour.jpg"]}`
if the left pane lists `/home/user/Pictures`. The reply uses the same
zero-based pane index as `dopus.state`. With no `pane`, selection targets
the active pane. Set `extend:true` to add to the existing selection.
You can use `glob:"*.jpg"` in place of `names` to select matching names
in the pane's folder. A `NOT_FOUND` reply leaves the selection intact.

The selection line uses listing metadata; directories and symlinks contribute
no known bytes to multi-select totals. Completed notices clear on selection,
active-pane change or navigation, together with `dialog_status`. Busy notices
persist across those changes. The idle text is defined once in `core.mix`.
`selection-bench.mix` measures the selection line for 2,000 selected rows
in memory (one warm-up, ten timed samples; no scan or window).

Rust checks and builds run through CBC. `apps/dopus/gate.mix` checks the bundle, scan refusals, byte-preserving operations, chooser contracts and release 2,000-row paths, then saves the generic release executable and its source/hash receipt. A scoped gate alone does not grant parity or authorise installation.
