# Shipped scene templates

Canonical, read-only template directories live here:

```
<template>/scene.mix
<template>/template.conf.mix
<template>/behaviour.mix       (optional executable citizen)
```

`scene.mix` is an AMP scene document, not an executable script.
`template.conf.mix` is a strict-data map. Only `behaviour.mix` executes.
Reusable behaviour helpers are shipped in `lib/` (`data.mix`, `models.mix`,
`runtime.mix`, `taskbar.mix`, `network.mix`, the network popup's snapshot, and
`audio.mix`, the volume popup's pactl reads and writes).

Templates: `topbar` (top bar, page `scene-topbar`), `panel` (bottom panel, page `scene-panel`), `launcher`, `calendar`,
`notes`, `network`, `volume` and `settings`. The loader copies a template into the user's scenes directory
only on `scenes.install`; it never enables discovered directories
automatically. Installed under their own names these reuse the legacy panel
citizen's page IDs, so the loader keeps them unmounted while `quoin-panel` is
registered and mounts them when it stops. Install under a distinct name (for
example `{template:"launcher",name:"preview-launcher"}`) to try one beside the
running panel. See [the loader manual](../../docs/scene-documents.md) and
[quoin-panel](panel/).

Applications is the single left-edge `launcher`: MixViu (default), Craft,
and Other tabs, with search confined to the active tab and Craft view.
The grid button opens Craft; either launcher logo retains the last tab.
Craft keeps Installed/Available views, per-row Details and release actions.
Each tab uses last-used order when the panel opens, with names breaking ties
and sorting apps with no launch history. Refreshes preserve the open order.
The former right-edge `quoin-apps` template is retired. The shared pinned
helper and freedesktop category labels remain for other consumers.

The panel's buttons are icon-only; names and details are in their tooltips
(`lib/models.mix`). The furniture host preserves window thumbnail metadata
only when viud advertises `capture_window_max` in `comp.info` (reported as
`window_previews` in shell queries). `comp.capture.frame` supplies bounded
images of current mapped windows, including minimised and other-workspace
windows (from their last frame); windows hidden by visual policy are refused. While a task tooltip is shown, viu requests serial captures
at the advertised interval and draws the resulting texture in the card.

`settings/` is Settings/Appearance. It authors the scene `quoin-settings` on
Quoin's declared page `settings.appearance`, so `{template:"settings"}`
installs under that name and keeps the page. Its behaviour reads
`settings.get`, follows settingsd's look, panel and display notices, and
writes through fenced `settings.apply`. Display scale uses the connector's
stored percentage or viud's live scale when unset. Send
`shell.settings.scale.up`, `shell.settings.scale.down` or
`shell.settings.scale.set` to `scene-quoin-settings`. Pass `connector`
to select an output (defaults to the primary) and an integer `value`
in percent for `set`, from 100 to 300 in increments of 25.
Tiles preview their own family accent with measured neutral label ink.
DCS slide/fade controls are deferred until the carousel. The template mounts on the right edge; edit
`window.edge` if your configuration declares the page elsewhere.

## Gallery metadata

`template.conf.mix` may carry these optional keys, which the
[Scene Editor](editor/) gallery reads through
`scenes.templates`:

| Key | Type | Meaning |
| --- | --- | --- |
| `title` | string | gallery title (defaults to the scene name) |
| `description` | string, at most 200 characters | the one-line gallery text |
| `recommended` | bool | part of the Recommended set |
| `order` | int | gallery order (then template name) |
| `requires` | list of Bus service names | shown as "needs …" while not registered |
| `hidden` | bool | not listed by `scenes.templates` |

The eight shipped templates are the Recommended set: `topbar` (order 5,
requires `comp` and `apps`), `panel` (order 10, requires `comp` and `apps`),
`launcher` (20, `apps`), `calendar` (30), `notes` (40, `notify`), `network`
(45), `volume` (47) and `settings` (50). `volume` requires no Bus service: it
talks to PipeWire through `pactl`, and says so in the popup when that does
not answer.

The top bar's Restart and Shutdown buttons send `desk.restart` and
`desk.stop` to hostd for the identified desk. Every local caller can use them. A refusal is shown in the
button's tooltip, and nothing runs. These stop or restart the desk, not the physical host.

`network` shows links and addresses from rtnetlink, plus systemd-networkd,
systemd-resolved and the default routes when their tools answer
(`networkctl`, `resolvectl`, `ip -j`). A missing daemon degrades to the
kernel's view. Where hostd runs,
a link can be configured (DHCP or static) through hostd's `net.link.apply`,
which keeps a change only if the link comes up, and the last change undone
(`lib/hostd.mix`, the component manual (not included in this source tree)). Those handlers accept every Bus caller as well as panel clicks.

`volume` is the bottom panel's audio popup. It shows the default output and
input with a level bar (one segment per 5 %, to 150 % only while PipeWire
reports the level above 100 %), -/+ steps and mute; the output and input
device lists, where a click makes a device the default; and the application
streams, where a click gives a stream the same controls. Reads and writes
are `pactl` calls (`lib/audio.mix`), every write is read back, and a
`pactl subscribe` stream (`audio_watch`) keeps it current. The writes act
for every Bus caller as well as panel clicks.

## The editor helpers and legacy template

The standalone Scene Editor app is absent from this tree. The loader retains its application activation adapter; the legacy scene frontend is in `share/scenes/editor`. Its menus
use the loader's `scenes.editor.snapshot/action` commands, which reuse the pure
model and action planner in `editor/lib.mix`.

`editor/` also preserves the legacy compositor frontend, selected explicitly
with `SCENES_EDITOR_APP=0`. It has `hidden:true`, so the gallery never lists
it. Its `scene.mix` header is a dialog:
`{"kind":"dialog","w":880,"h":620,"title":"Scene Editor","chrome":true}`.
If a host cannot show dialogs, change it to
`{"kind":"edge","edge":"right","w":480,"title":"Scene Editor"}`; the loader
opens that as an edge popup. Its helpers (the model builder, click planning
and the ced diagnostics diff) live in `editor/lib.mix`, beside the
behaviour, which loads them with `require($SCENE_DIR .. "/lib.mix")`. A user
copy therefore edits its own logic. From the shared `lib/` it uses only
`runtime.mix`.

The loader runs this directory in place as safe mode and never writes to it.
`scenes.install {template:"editor"}` makes the editable user copy; see the
Scene Editor manual for how the two are chosen. No other template may use
`window.kind:"dialog"` or the page `scene-editor`.

## Reloading a scene

Three separate things can change, and each reaches the running panel by a
different route.

| What changed | Where it lives at runtime | How it reaches the panel |
| --- | --- | --- |
| Shared helpers (`lib/data.mix`, `lib/models.mix`, …) | `$SCENES_LIB`, which defaults to `$SCENES_TEMPLATES/lib` | Copy into the catalogue, then reload the scene that uses it |
| A scene's own `scene.mix`, `behaviour.mix` or `template.conf.mix` | The user copy under `$SCENES_DIR/<name>/` | Reload re-reads the user copy. A template edit needs `reset` or a fresh install first |
| Loader code (`engines/viud/scripts/`) | The viud scenes service | Restart that service; reload does not run new loader code |

The environment fixes the paths. On the VT4 session (`<config>/session/4.env`):

- `SCENES_DIR=<state>/vt4/scenes` holds the user copies. The panel is
  `panel/`.
- `SCENES_TEMPLATES=<prefix>/share/scenes` is the catalogue. Its `lib/` is
  the one the panel's `behaviour.mix` loads (`$LIB`) when it starts.

Steps for a change to shared helpers, such as `lib/data.mix`:

The one-step route is `sync.mix`. It reads `SCENES_TEMPLATES` from the
session environment file, copies any shared file that differs from this
checkout, and reloads every enabled scene:

    mix share/scenes/sync.mix                      # dry run: the plan only
    mix share/scenes/sync.mix --apply              # write, then reload
    mix share/scenes/sync.mix --env FILE --apply   # another session's env

It needs write access to the catalogue. A host where a file there is
root-owned needs root for that file, and the script stops on the error
rather than skipping it.

`install.mix` and `sync.mix` ship the same set, which `catalogue.mix`
derives from this directory: every `*.mix` directly in `lib/` and in each
scene directory, minus tests (`*-test.mix`, `*_test.mix`, `tests/`). A new
helper ships without a list edit. A catalogue written by an older
`install.mix` can lack helpers that scenes now require (`lib/pipewire.mix`,
`lib/popup-menu.mix`, `lib/volume-view.mix`, `lib/volume-nodes.mix`,
`settings/state.mix`); `sync.mix` counts a missing file as changed, so one
`sync.mix --apply` (or a fresh `install.mix`) repairs it.
`catalogue-test.mix` installs into a temp directory and checks that every
`require` in the install resolves.

The steps it runs, for reference:

1. Copy each changed file from `share/scenes/lib/` into the catalogue.
   `install.mix` copies everything but is not the right tool here: its
   default destination is `$XDG_DATA_HOME/mix/scenes`, not the VT4
   catalogue, and it does not report what changed.
2. Reload each enabled scene:
   `mix engines/viud/scripts/scenes_cli.mix reload panel`.
   The CLI sends `scenes.reload`, which re-checks `behaviour.mix`, re-renders
   `scene.mix` and remounts the scene. Use `--target scenes.<node>.bus` for
   another node. The CLI needs that session's D-Bus address, which the
   script takes from the env file.
3. Check the result: `scenes_cli.mix list --json` should show no diagnostic
   for `panel`, and the panel should show the new output.

A change to a scene's own files (`scene.mix`, `behaviour.mix`) is not picked
up by `sync.mix`. The user copy under `$SCENES_DIR` is what reloads, so use
`scenes reset NAME` for that.

Automatic reload on save (a loader that watches `$SCENES_LIB` and reloads
dependent scenes) is planned, not built.

A forced reload re-runs the behaviour, so it should pick up the new `lib/`
files. That is the expected behaviour from reading `reconcile_one`
(`engines/viud/scripts/lib/scenes.mix`). It has not been confirmed on a
live panel. If the old output persists after step 2, restart the viud
scenes service and check again. The unit's name is not recorded in this
repo, so look it up on the host. `scenes.restart` is different: it is the
loader's internal crash restart for a single scene, not a manual restart.

Reset is for template changes to a scene's own files. `scenes.reset {name}`
restores the template defaults and keeps a recovery copy, so it discards the
user's edits to that scene. Use it on purpose.

## Vertical list scrolling

A vertical `widget: list` has its own scrollbar and a 280 px maximum height
by default. Set `scroll: false` to lay out all row templates at their natural
content height without an inner scrollbar. Use this inside a `column` with
`scroll: true` so the page has one scrollbar using the available panel height.
Row IDs, templates and event routing are unchanged. `row_height` does not size
these templates; set the height on the row template when fixed rows are needed.
Horizontal lists are unaffected.
