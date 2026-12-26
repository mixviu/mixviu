# viud

The MixViu Wayland compositor: the gold Mix compositor (compd) without the in-process
egui widget toolkit. Furniture and applications run out of process in `viu`.
`cargo tree --locked -p viud -e normal` must show no `egui`, `egui-wgpu`,
`egui-winit` or `toolkit`.

Its private crates live in `crates/`, its units in `units/` (`viud@`,
`viud-headless@`). Configuration lives in `~/.config/mix/viud`, environment
variables are `VIUD_*` (and `MIX_VIUD_CONFIG`). The Bus service is still
`comp` with its `comp.*` commands: that is the protocol name.

## Window management

Set `windows.rules` in settingsd to place new windows by exact `app_id`.
The default is `[]`, and the list accepts up to 64 entries. For example:

```mix
[{app_id: "mixviu.term", workspace: 1, placement: "maximized"}, {app_id: "thunderbird", workspace: 2, placement: "maximized"}, {app_id: "firefox", workspace: "last", placement: "maximized"}]
```

An explicit PID hint takes priority over a returning window's restart
snapshot. With neither, the compositor tries the explicit launch place,
the first matching rule, the remembered place offered by the startup
launcher, and finally normal placement on the current workspace. Startup
tags its saved places with `remembered: true`. A floating rule without
geometry uses normal positioning.

Each rule can set a 1-based `workspace` or `"last"`, `placement` of
`floating` or `maximized`, `output` by name or key, floating `geometry`
as `{x, y, width, height}` in logical pixels, and boolean `keep_above`
and `all_workspaces` flags. The workspace count at map time resolves
`"last"` and clamps larger indices. The view stays on the current
workspace until the client presents a valid launch activation token or
the user switches workspaces. Local `apps.launch` calls can pass
`activation_token` to the client as `XDG_ACTIVATION_TOKEN`.

Rules shape a window's first configure, so it opens in place without a
resize (X11 windows are placed as they first map). They do not apply to
dialogs (an xdg parent, or an X11 transient or ephemeral window) or to a tab
torn off in a drag. This is decided at the first commit: a client that sets a
parent, starts the drag or sets its `app_id` later is treated as it stood then.

An `app_id` is whatever the client says it is. Any client that claims the
`app_id` of a rule gets its placement, `keep_above` and `all_workspaces`
included. A rule places windows; it does not prove which program they belong to.

Settings changes apply to windows opened afterwards. Existing windows keep
their placement, including when hidden and shown again. Invalid entries are
logged and skipped individually. Only the first rule for an `app_id` applies;
later ones are listed as skipped. An `output` needs `maximized` placement or a
`geometry`; a rule without either is skipped. An `output` that does not exist is
logged once and the default output is used.

Use `comp.rules.list` to inspect the live rules and validation errors. It
refuses with `rules_not_loaded` until settingsd has delivered the setting.

## Saved window places

`comp.windows.snapshot` saves the per-output workspace split specs and
replaces all places for each open app. It runs as the apps unit stops, with
a compositor shutdown fallback. Closing a window saves nothing. The
compositor restores the rows marked `open_at_shutdown` once per returning
window, matched by app ID and order. The startup launcher can also use the
last saved places of closed apps. A saved place never launches an app.

viud stores up to eight windows per app for up to 64 app IDs. Each place
records the workspace, placement, tile slot, logical floating geometry, output,
keep-above and all-workspaces flags, and save time (`saved_at` in Unix
seconds). Titles are omitted. Places never expire by time. Open apps take
priority. When space runs out, viud drops the oldest closed app first,
starting with apps saved before timestamps were recorded.

The reply reports `kept`, the number of closed apps retained. If no windows
are open and places exist, `persisted: false` means no window places were
replaced. The last window rows and their shutdown markers are retained,
and the current split specs are saved. At shutdown viud refreshes the split
specs even when it reuses the apps unit's window snapshot. Restored splits
can wait for outputs to appear during the session. Shutdown saves the splits
for the final mapped outputs, or retains the bounded set if no display is
mapped. Use
`comp.windows.remembered` to inspect places and
`comp.windows.forget` to clear one app (pass `app_id`) or all apps (omit it).
Prefs also offers **Forget saved window positions**. An open app gets a
fresh list at the next save.

## Window attributes

`comp.window.place` accepts persistent visual attributes alongside geometry:
`opacity` (number 0–1), `z` (signed 32-bit integer), `visible` (boolean), and
`clip` (`{x,y,width,height}` in window-local logical coordinates, non-negative
extents). Omission keeps the previous value; `null` resets it to 1, 0, true,
or no clip respectively. Attribute-only requests also work on constrained
windows and do not move, resize or unmap them. Opacity does not alter input.
Hidden windows retain their mapping and size, contribute no pixels, receive
no input, and use the existing invisible-window frame-callback policy.

Higher `z` stacks windows forward within their existing workspace band;
ties retain the normal raise order. Compositor-marked drawables are barriers,
and layer-shell, lock, OSD and screen UI bands are never promoted across.

The OSD band is owned by a compositor-launched viu host, authenticated by
Wayland credentials and the child's process incarnation. Its Mix behaviour
serves `osd.show/update/hide/list/actions/execute`; see the
[OSD contract](../../docs/docs/spec/bus/osd.md). Client namespaces and window
placement cannot grant OSD authority. Pointer input is opt-in; OSD surfaces
never take keyboard focus.
`comp.windows.list` and `windows.s<ID>` expose `opacity`, `z`, `clip`, and
`requested_visible`; `visible` remains the effective visibility including
workspace and minimisation. State lasts for the window role's lifetime and
can be re-queried after a shell restart. Scale and rotation need a later
transform contract and are outside this command's current scope.

Hidden windows can still be raised; the order applies when they are shown.
Unregistered same-layer drawables are stacking barriers too. `z` requires a
JSON integer token (`1.0` is refused).

Hiding a window cancels the whole touch sequence across all active slots when any slot targets that window (Smithay touch-grab semantics).

Caller identity step 1 is audit-only. The port prefers verified Unix Bus
registration and keeps supervised re-registration and subscription replay.
A missing native endpoint falls back to TCP with a warning; `comp.callers`
reports `protected_recipient: false`. No caller needs a role or grant in this
step. See [the caller audit contract](../../docs/comp-callers.md).

Step 2 introduces desk-rooted roles and revocable grants after design review.
Step 3 migrates legitimate callers before enforcement; reads stay open and
input is refused while the session is locked. Capture has its own class for
future grants because it exposes screen pixels.
