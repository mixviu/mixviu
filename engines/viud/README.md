# viud

The MixViu Wayland compositor: the gold Mix compositor (compd) without the in-process
egui widget toolkit. Furniture and applications run out of process in `viu`.
`cargo tree --locked -p viud -e normal` must show no `egui`, `egui-wgpu`,
`egui-winit` or `toolkit`.

Its private crates live in `crates/`, its units in `units/` (`viud@`,
`viud-headless@`). Configuration lives in `~/.config/mix/viud`, environment
variables are `VIUD_*` (and `MIX_VIUD_CONFIG`). The Bus service is still
`comp` with its `comp.*` commands: that is the protocol name.

## Saved window places

`comp.windows.snapshot` replaces all places for each open app and keeps the
last saved places of closed apps. When an app's last ordinary Wayland window
closes, viud saves the places of its windows that closed in the same pass.
Dialog closes and X11 closes skip this save, as do app IDs longer than
256 bytes, unchanged places and closes within 30 seconds of a snapshot.
When windows of more than 64 apps close in one pass, or windows close more
than 512 times in it, the rest keep their earlier places.
Apps on the startup list use these places when the next session starts.
A saved place never launches an app.

viud stores up to eight windows per app for up to 64 app IDs. Each place
records the workspace, placement, tile slot, floating geometry, output,
keep-above and all-workspaces flags, and save time (`saved_at` in Unix
seconds). Titles are omitted. Places never expire by time. At capacity a
close updates an app already saved, and a new app waits for a free slot.
A snapshot gives open apps priority and evicts the oldest closed apps first,
starting with apps saved before timestamps were recorded.

The reply reports `kept`, the number of closed apps retained. If no windows
are open and places exist, the reply has `persisted: false` and viud leaves
the store alone. Use `comp.windows.remembered` to inspect places and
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
