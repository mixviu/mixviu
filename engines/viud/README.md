# viud

## Window management and focus

Keyboard focus follows physical pointer motion onto a window's content or
decorations after `window.focus_delay_ms` (250 ms by default). Entering a
window activates it without raising it. Moving off before the delay cancels
the pending focus. Background, panel and layer-surface crossings retain the
current keyboard focus (sloppy focus); pointer motion never grants a panel
keyboard authority.

`window.focus_follows_cursor` defaults to true; an explicit stored false keeps
click-to-focus. `window.click_raises` defaults to false and applies in either
focus mode. Content clicks focus and deliver input; decorations and validated
CSD header moves raise. Alt+Tab, taskbar activation, new mappings,
`xdg_activation` and Bus activation retain their explicit raise behaviour.

Pointer-enter focus is suppressed during grabs, popups, menus, drag-and-drop
and session lock. Stationary retargets, cursor restores, warps, workspace
switches and agent input cannot arm pointer-enter focus.

The MixViu Wayland compositor: the gold MixOS compositor (compd) without the in-process
egui widget toolkit. Furniture and applications run out of process in `viu`.
`cargo tree --locked -p viud -e normal` must show no `egui`, `egui-wgpu`,
`egui-winit` or `toolkit`.

Its private crates live in `crates/`, its units in `units/` (`viud@`,
`viud-headless@`). Configuration lives in `~/.config/mix/viud`, environment
variables are `VIUD_*` (and `MIX_VIUD_CONFIG`). The Bus service is still
`comp` with its `comp.*` commands: that is the protocol name.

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
