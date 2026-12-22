# Dopus on generic Viu

Run the Mix file manager with `viu run apps/dopus [LEFT [RIGHT]]`. It uses the native application config directory and forwards paths to a running instance. `--headless` serves the core without a window; `--print-config` resolves config before connecting. Tests can isolate persistence with `--profile PROFILE_DIR`. Use disposable files for mutation tests. The full inventory and acceptance state are in [the port record](../../docs/ports/dopus.md).

The generic executable also hosts the reusable file chooser: `viu run apps/dopus --choose-service PROFILE_DIR --service files`. Application behaviour and composition remain in `chooser.mix`, `chooser-engine.mix` and `chooser.scene.mix`; Viu owns native viewports, bounded runtime delivery, captures and reply fences.

That same running `files` provider opens image windows on demand. Send
`files.view {path:"/absolute/image.png", fullscreen:false}` or
`files.view {paths:["/absolute/a.png","/absolute/b.gif"], index:1}`;
the reply contains a `viewport` to address subsequent calls. A single path
discovers adjacent images in its folder; a supplied list keeps its order.
There are at most eight viewer windows, each composed and controlled by the
Mix bundle in `viewer/` using Viu's shared retained raster/image primitive.

Use `files.view.actions {viewport}` and
`files.view.execute {viewport, id:"fit", params:{}}` for `open`, `next`,
`prev`, `first`, `last`, `fit`, `actual`, `zoom` (`params.factor`),
`fullscreen` and `state`. `files.view.state {viewport}` reports readiness,
image metadata, navigation and errors; `files.view.close {viewport}` closes
only that window. `files.view.capture {viewport, name:"image.png"}` uses the
native GPU readback. The viewport may be omitted when exactly one is open.

Fit is the default; double-click toggles 1:1, Ctrl+wheel or +/- zooms, and
dragging pans. Left/Right and Home/End navigate; Enter or the toolbar button
toggles fullscreen and Escape leaves it. No function key is bound.
The viewer opens PNG, JPEG, WebP, GIF, SVG and AVIF. GIF playback follows file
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

Opening a supported image from a lister or its preview button calls this
provider. `mix apps/viewer/viewer.mix [--fullscreen] FILE|FOLDER` is a thin
Bus client; `mix.viewer.desktop` keeps the PNG/JPEG/WebP/GIF/SVG/AVIF open-with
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
