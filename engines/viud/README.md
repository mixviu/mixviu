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

`comp.windows.snapshot` saves per-output workspace split specs and replaces
the places of open apps as the apps unit stops, with a fallback at compositor
shutdown. When an app's last ordinary Wayland window closes, viud saves the
places of its windows that closed in the same pass. A close leaves split
specs alone and clears any `open_at_shutdown` markers for that app.
The compositor restores marked rows once per returning window,
matched by app ID and order. The startup launcher can also use the last saved
places of closed apps. A saved place never launches an app.

Close saves skip dialogs, X11 windows, app IDs longer than 256 bytes,
unchanged rows and closes within 30 seconds of a snapshot. Each pass can
capture up to 64 apps and build up to 512 rows.

viud stores up to eight windows per app for up to 64 app IDs. Each place
records the workspace, placement, tile slot, output, keep-above and
all-workspaces flags, and save time (`saved_at` in Unix seconds). It includes
logical floating geometry when available and a title bar choice made on that
window. Full-screen windows save the place they return to. Titles are
omitted. Places never expire by time. At capacity a close updates an app
already saved, and a new app waits for a free slot.
A snapshot gives open apps priority and evicts the oldest closed apps first,
starting with apps saved before timestamps were recorded.

The reply reports `kept`, the number of closed apps retained. If no windows
are open and places exist, `persisted: false` means no window places were
replaced. The last window rows and their shutdown markers are retained,
and the current split specs are saved. At shutdown viud refreshes the split
specs even when it reuses the apps unit's window snapshot. Restored splits
can wait across sessions for their outputs to appear. A known output removal
retires its splits. Up to 256 splits are saved, with usable outputs first. Use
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

Window rows also report the active move or resize and the xdg resize state.
See the [window observation contract](../../docs/docs/spec/bus/window-place.md#interactive-window-state).

With `window.focus_follows_cursor` on, a window that maps or remaps on top
normally leaves the Human keyboard where it is. A visible window on the
current workspace can take it from the focused toplevel if both are xdg
toplevels of the same Wayland client or the new window names the focused
window as its parent. X11 requires both windows to belong to the same
X connection and `WM_TRANSIENT_FOR` to name the focused window.
The latest Human key or button press must have reached that client (that
window for X11) since keyboard enter and within the last three seconds.
A session lock, exclusive layer or latch, popup, pointer or keyboard grab
blocks the grant. An input-method grab is exempt. Agent input never earns
the grant and the Agent keyboard stays put.

A shell launch can also take the Human keyboard at its first visible map on
the current workspace. The app must present the compositor's one-use token
before committing its first buffer. The grant lasts up to 30 seconds. A
newest Human press on a different Wayland client or a session lock since
minting cancels the grant. An exclusive layer, popup or pointer grab, or a
layer holding the keyboard defers focus until it releases. The first
eligible window spends the grant. Client-created activation tokens retain
their existing record-only behaviour before map.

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

## Durable handover diagnostics

Each native instance appends `handover-<socket>.jsonl` under
`slots::persist::path::base::state_dir()`: currently `$XDG_STATE_HOME/mix/viud`,
or `/home/user/.local/state/mix/viud` with the default environment. The socket
separates instances sharing a home. No configuration is required. Rows use
`write_all` and `sync_data` because a host reset can lose the page cache.
The directory is synced on open and rotation to preserve the file names.
Rotation at 1 MiB keeps one `.jsonl.1` file of at most 1 MiB. A live file
already over the cap is truncated before appending. Oversized rows are
skipped with one warning per instance. A returned I/O error warns once and
disables the trail. A hung disk stalls viud during a synchronous trail write.

Rows contain `ts` (UTC RFC 3339 milliseconds), `boot_ns` (CLOCK_BOOTTIME),
`pid`, `socket`, `seq`, `event`, `phase`, nullable `connector`, `crtc`, `mode`
(`WxH@Hz`), and `ok`, `error`, `elapsed_ms` on `deferred`, `queued`,
`submitted` and `end` rows. History envelope
fields are included (`ts_utc`, `source`, `kind`, `class`, `ref`, `data`);
`node` is null until a history reader supplies node provenance. Sequence
numbers restart per process. Recorded rows are private operator data.

`VtWatch` marks session startup. The first watcher readiness reports
`VtWaiting` or `VtActive`. A background session can wait here indefinitely
before `SeatAcquired` and the first native output initialisation.

`PauseSession` marks receipt; `CrtcClear` records each disabling attempt,
including revoked-master errors. `DisplayPaused` and `InputSuspended` mark
completion. All pause rows stay in memory until the display/input pause
transaction returns, so trail I/O cannot delay CRTC release. A reset during
that transaction can therefore leave no pause rows.

`ActivateSession` covers initial attachment and resume. `ReclaimModeset`
starts for every connector are durable before the device-wide activation;
their ends share that manager call's result. `SurfaceReset` records each
surface reset. `FirstVblank` marks watchdog retirement and includes
`since_activate_ms`. `InitializeOutput` records startup and runtime mode
fallback attempts; `SubmitModeset` covers real modeset submissions outside
steady page flips. `ModeChange` covers provisional changes and reverts.
`OutputDrop` records output removal. `DpmsOn`, `DpmsOff` and
`DpmsReclaimModeset` cover panel power recovery. `Blank`/`Unblank` record
logical requests; `BlankTest`/`BlankCommit` record individual atomic work,
including cleanup and restoration.
`ConnectorPropsTest`/`ConnectorPropsCommit` cover connector colour-property
transactions using `ALLOW_MODESET`.

For `SubmitModeset`, group attempts on a pipe by `submission_ns` (the first
start's boot time). An attempt writes one `start` before queueing. A rejection
awaiting recovery records `deferred` with the error and `commit_pending`.
Watchdog re-kicks write a row only when the error, `commit_pending` or outcome
changes. A `queued` row means the queue accepted the frame. An older flip that
triggers a delayed submit records `submitted`. Only a vblank returning the
matching frame ID ends the attempt successfully. Queue failure, missing
feedback frame, completion error, lost flip rescued by the idle watchdog or
cancellation ends it with `ok: false` and a reason. The `end` row includes
`retry_count` and the UTC timestamps of the first and last queue calls
(`first_ts` and `last_ts`). Ordinary flips and timer ticks in themselves
produce no rows.

After a crash, preserve both files before restarting repeatedly. Read `.1`
then `.jsonl`; group by socket and PID, and compare `boot_ns` within the same
host boot (retain the host boot identity alongside the files). A final start
without an end bounds the unfinished operation; it does not prove its cause.
Pause rows are retrospective, with their original timestamps. Existing
journal messages remain useful for error detail. This adds no history verb.
