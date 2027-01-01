# Generic Mix bundle host (lab)

The [gold frame discovery checkpoint](gold-frame.md) records the opt-in shared
Mix frame prototype and its current root-identity restriction. It is not a
visual acceptance claim for these application specimens.

`viu run APP_DIR [ARGS]` loads `scene.mix` and `app.mix`. Optional
`contract.json.host` selects `behaviour`, `service`, `title`, `size`,
`commands`, `tick_ms` (100 ms minimum) and `surface` (`window` or `background`).
Each tick redraws the window, so a `viu.tick` handler with nothing left to do or
wait for answers `reply(0, json_encode({rest: true}))`: the ticks stop until
another event (a topic, a job, a timer or input) has been handled.
`$event.args.hidden` is true while the compositor says that nobody can see the
window (minimised, fully covered or on no screen). Leave out what is only for
the eye, such as reading a service again. When the window is shown again a tick
comes at once, also after `{rest: true}`, to catch up. It is false when the compositor has not said.
Arguments arrive as `$app_args`. Behaviour paths stay within the bundle.
`--service`, `--comp`, `--noded-url`, `--app-id` and `--title` are host
options removed before application argument parsing. `--` ends host option
parsing. `--app-id` selects compositor identity; `--title` selects the initial
window title and is exposed as `viu_context().options.title`. A bundle can
use that value for its authored frame. See [term-runtime.md](term-runtime.md).
Mix publishes through the existing `viu-local scenes.model` protocol.
Callbacks, model publication and Bus replies use the existing bounded worker.

**Session settings.** A bundle using the shared frame or `host.follow_settings`
can add an optional declaration such as
`"settings":{"keys":["terminal.padding"],"prefixes":["terminal.cursor"]}` to
`contract.json.host`. Prefixes use whole segments without a trailing dot and
cover every stored setting in that namespace. Declare a prefix when Mix
constructs setting paths at runtime, as Email does with `email`. Omitting the
field requests only the shared settings. A supplied declaration must select
at least one entry with valid syntax. The bundle loader checks both lists
against the settings registry, including for launch variants. If a path is
unknown to this viu, it drops that entry, logs a warning and reports it in
`state.error` while the app launches with the remaining settings.

The session requests the declaration alongside the shared appearance, framing
and per-app shortcuts in one S2 read. The app receives a whole snapshot under
`viu.session.state.values`. If settingsd refuses a declared path, the session
reads the shared settings and names the refused entry in `state.error`. The
session falls back to a legacy whole read if an older settingsd refuses the
selector shape. It keeps the shared slice and reports the version mismatch.
Transient failures get two one-shot retries after 0.25 s and 3 s, respectively.
The declaration is a traffic selector. Read authorisation remains with the
Bus and service.

Install mixd with S2 settingsd (#857) first, then viu, then the manifests.
Older hosts reject the `settings` field.

The coverage check scans production Mix files for quoted settings keys and
concatenations with a literal registered namespace, against the default and
each launch variant. It cannot follow variables, interpolation or imported
data and can mistake a matching command string for a settings dependency.
Prefs owns its editor snapshot and Backdrop's wallpaper reducer in
`apps/backdrop/core.mix` gets its settings from a separate job.

**Opening files from the command line.** A bundle that opens files names its
open command as `host.open` (it must take `{paths:[...]}`) and usually its
raise command as `host.activation`, e.g. ced:
`"open":"ced.open","activation":"ced.show"`. viu then owns the standard
`APP [--] [FILE...]` command line, so the app writes no launch code: each
FILE is made absolute against the caller's directory (`~` and `~/` expand;
`FILE:LINE[:COL]` suffixes pass through for the app to read), `--` ends
option parsing, and any other `--option` is refused. If the app is already
running, viu sends `open` then `activation` to it and exits; otherwise the new
instance receives the same `open` call from itself as soon as it is
registered on the Bus, as an ordinary request. The absolute paths are also in
`$app_launch.paths`. A bundle with its own `host.launch` program keeps full
control and `host.open` is not used. With `host.launch_model`, that program gets
`$app_args` and `$app_launch.comp`, the compositor it is started for; an
`activation` that acts on a compositor should name it.

Optional `host.startup` names a bundle-relative Mix script evaluated before
native Bus, PTY, window and persistent runtime owners start. It receives the
same `$app_args` and truthful `viu_context()` build metadata. Return
`{mode:"exit",code:0,stdout:"...",stderr:"..."}` for an early CLI result, or
`{mode:"window",context:{...}}` to continue. The context becomes
`$app_startup` in the main behaviour (an empty map without a bootstrap).
Paths cannot escape the bundle. Evaluation has a five-second cooperative
budget and bounded values. Startup permits pure operations, filesystem reads
and environment reads; process, network, Bus, database and write work belongs
in the persistent runtime. Embedded process-global mutation remains refused. The
terminal configuration binding permits only `config`, `font.parse` and the
diagnostic-only `session.quarantine` during
bootstrap, without opening a PTY or native session owner.

`{mode:"headless",context:{...},commands:[...]}` selects the same native
application owner without a window, scene mounting, renderer or settings
window session. Commands must be a subset of the declared application
surface. Window/UI facilities and generic UI endpoints are excluded; macros
and debug remain available when enabled. Existing Bus ingress, evaluator,
jobs, terminal changes and one-shot timers drive the owner. Idle waits block
on native completions or the next timer; final close waits for admitted reply
delivery. The Term startup/headless derivation is awaiting CI and matched
native acceptance; these contracts are not an acceptance claim.

The shared host owns native Bus ingress, SceneView, typed native input,
application GPU readback and timer delivery (`viu.tick`). It contains no
gallery command catalogue, layout, reset or state reducer. Those stay in Mix.
Generic endpoints are `viu.state`, `viu.ui.tree`, `viu.ui.*`, `viu.capture`,
and `viu.quit`. App commands are declared as data and dispatched to Mix.

The root owner preserves FIFO for mutations and drive commands. Once drive
input is planned, `toolkit::drive::pending` and undelivered drive answers fence
**every** later request until the bounded drive operation finishes. This keeps
a click's planned position valid across its press/release passes.

Outside that active-input fence, only commands whose registered descriptor
declares `read_only: true` may bypass an undrawn revision or a held click.
They can observe application state before that held input runs. Mutations,
unknown commands and requests without a read-only declaration retain FIFO;
they cannot overtake earlier held UI requests. Drive commands are classified
by `toolkit::drive::COMMANDS`, including `window` and `window.state`.
Generic `viu.ui.*`, captures and `viu.state` also remain fenced: root and
child-window geometry queries report a revision whose geometry has been drawn.
Geometry queries also wait for earlier evaluator callbacks to complete before
checking the draw, since those callbacks may publish a newer revision.
Background surfaces use the retained native layer-shell backend, one per output.
An optional `model.surfaces[output-name]` supplies a complete scene model for
that output; otherwise the common model is drawn. Mix owns those projections.

The reusable `image-fill` widget accepts `{phase,path?,colour:[r,g,b],fit}`.
It supports fill, fit, centre, tile and stretch. File decoding runs off the UI
thread with regular-file, byte, dimension and allocation limits. PNG, JPEG and
WebP use pure Rust decoders. Tiny-image tiling is bounded to 4096 quads.

Round-1 native additions were shared: bundle loader 138 lines, host 431 lines, retained
layer backend 2,211 lines across six files, plus the bounded image-fill and
decoder-selector/widget-admission extensions. Those three bundles add zero Rust.
No gallery header, catalogue or reducer moved into native code. The original
layer backend's logging calls use Viu tracing; its new close hook waits for
native reply delivery. Import hashes and those adaptations are recorded in
`provenance/app-ports-layer.json`; the thumbnail import retains its earlier hash
and records the explicit decoder-selector extension in `dopus-native.json`.

New locked packages are futures/futures-executor (native synchronous GPU setup),
image-webp (pure Rust image decoder), xkbcommon (system keyboard binding) and
its memmap2 version. These follow the retained layer backend; no C source is
vendored or compiled by these additions. System Wayland/XKB remain edge
libraries of Viu; the Mix library gains no desktop dependency.

Layer captures use the compositor's existing capture command; `viu.capture`
explicitly refuses on layers because the eframe readback applies to windows.
The native headless reference exposes one output. Real multi-output/hotplug
acceptance remains open, despite retaining the original per-output backend and
testing independent Mix output projections.

The old gallery comparator remains under `apps/gallery-reference` to retain
its tests and independent Rust oracle; it is not used by the bundle host.

Round 2 adds Screenshot and prefs through this same host, bringing the total
to five Mix bundles with zero per-app Rust. Shared job delivery, command
deadlines and bounded image export are counted in
[round2-native.md](round2-native.md); application inventories and deferrals are
in [screenshot.md](screenshot.md) and [prefs.md](prefs.md).

## Dopus migration

`viu_window_handle()` returns the app window's xdg-foreign v2 capability in
`wayland:HANDLE` form. Pass it as `parent_window` in a `files.choose` request
and omit the field when the primitive returns `nil`. Headless hosts and
windows without a usable export return `nil`. Keep the capability out of
models, history and logs. Viu owns the export until the app window closes.

Dopus now uses `viu run apps/dopus`. Its per-app Rust host and comparator
are retired. Mix owns CLI policy, file actions, forms, configuration, chooser
policy and application models. Reusable Viu facilities own native viewports,
reply fences, timers, jobs, macros, live settings, native menus and capture.
The chooser presenter lives in `libraries/viu/src/chooser_host.rs`; it accepts
a Mix bundle and contains no Dopus reducer. See [dopus.md](dopus.md) for the
full inventory, evidence and current acceptance verdict.
