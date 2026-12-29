# eframe 0.37.0 local patch

The native wgpu integration publishes its existing CPU-side frame duration
(excluding measured present waits) to the passive `egui_wgpu::baseline` ring,
together with the selected adapter and the drawing viewport's own physical
window size/scale, selected by `viewport_id` (including non-root viewports).
It records only when the painter's presentation receipt advances, so skipped and
offscreen paints do not count as drawn surface frames. This schedules no work.
Toolkit exposes the ring through the read-only `ui.stats` command; see
`docs/viu-baseline.md` for its limits.

Drop the baseline additions when upstream supplies equivalent passive
per-viewport samples, selected-adapter identity and drawing-window geometry,
and toolkit's reader has migrated to that contract. The hidden-painting patch
below has its separate drop condition.

Base: crates.io `eframe` 0.37.0, archive SHA-256
`9c5642501a65ca657d05f00c643a5c14ff2346cb3818032bfe23d58e1f8e5f84`,
upstream revision `3c6eb8261c3293ad9c7ea1ed58487e038860ebef`.
Imported intact from the published archive. The archive omits the workspace
licences; LICENSE-MIT and LICENSE-APACHE are from that upstream revision.

- When native clipboard shortcuts are disabled, pass the middle press to
  the app without egui-winit's blocking PRIMARY read. On wgpu, deliver
  RequestPaste as a Paste key before the next batch of typing. The app
  reads text or images asynchronously and retains control of focus and
  ordering. Viu uses wgpu only. The unused Glow backend retains upstream
  clipboard actions. The headless wgpu paste tests exercise the winit
  middle-press handler and pending clipboard actions with a real input
  state. Drop these changes when upstream can defer both reads.
- `native/winit_integration.rs`, `native/run.rs`, `native/wgpu_integration.rs`:
  overdue redraws with pending screenshot or PaintWhileHidden actions run a
  full UI pass offscreen. Glow retains its logic-only fallback.
  Known hidden windows also bypass surface acquisition during direct Full
  passes. Immediate child viewports inherit offscreen painting. Offscreen
  rendering does not run the first-present hook that makes a window visible.
- Remember stalled redraws until the outstanding callback arrives, avoiding a
  fresh 250 ms grace period for every requested offscreen step. No idle timer
  is added. Destroyed windows release this bookkeeping.
- Direct stalled passes retain a 250 ms repaint floor across later wakes;
  deduplicated redraw requests remain armed for compositor-driven recovery.
  Explicit pixel requests and their next 250 ms of logic/readback wakes bypass
  the floor for their bounded capture handshake. Ordinary logic never extends
  this grace, and neither the grace nor the floor schedules idle work.
- Glow marks offscreen capture unsupported in context data so toolkit can
  immediately refuse a known hidden window with an actionable message.
- Uses the matching egui-wgpu patch, without changing public eframe APIs.
- On native wgpu passes the toolkit can set a per-viewport
  `eframe.compositor-hidden` hint. Feed it into the same logic-only and
  offscreen decisions as native occlusion, including descendants. Preserve
  winit's own state. Share the key in `native/compositor_hidden.rs`. Prepare
  input once before choosing the pass. Pending clipboard actions, native
  input and app-injected events reach widgets even without presentation.
  Covered by `hidden_viewports_run_logic_until_native_or_hook_input_arrives`.
  Drop when winit reports full coverage and workspace visibility on Wayland.
- Preserve the root's explicitly requested visibility across first paint and
  logic-only passes. Wgpu paints an explicitly hidden root offscreen even
  when the native backend cannot report visibility. This lets chooser-only
  services create secondary viewports without mapping a main window.
  Explicit `Visible` commands still show or hide that owner. Native coverage:
  `apps/dopus/tests/chooser_bus_test.mix`; refresh guard below.

Guard: `cargo test -p toolkit --test offscreen_patch`; state-machine coverage
in toolkit's `drive::tests`. Renderer guard and headless GPU test are recorded
in `../egui-wgpu/PATCHES.md`. All Rust commands run on the build worker.

Drop this patch when upstream supports hidden-window painting without a
compositor frame callback or a surface acquire. Refresh deliberately and run
the guards before changing the pinned version.

## Wayland window menu

`native/winit_integration.rs` drains an `egui::Pos2` from context temporary
data under `egui::Id::unique(("eframe.window-menu", viewport_id))`. The wgpu and
glow integrations call it after each UI pass, including immediate viewports.
It converts egui points to physical pixels (native scale × egui zoom), then
calls winit's `Window::show_window_menu` on Wayland only. Requests are one-shot
and viewport-scoped. Other backends drain and ignore them.

Guard: `cargo test -p toolkit --test window_menu_patch`; toolkit title-bar
tests cover the producer and viewport isolation. Drop this bridge when egui
supplies an equivalent viewport command. compd currently inherits smithay's
no-op window-menu handler; the request has no effect there.

## XKB group actions

The shared native event integration consumes logical XKB group actions before
egui-winit can fall back to their physical key (notably Alt+Space). It records
a viewport-scoped `eframe.xkb-group-action` flag so toolkit can cancel its
bare-Alt gesture. Paired releases are consumed even if Alt is released first;
focus loss clears held keys. XKB keymaps, actions and modifier delivery remain
unchanged. Both renderers use this path.

Guard: toolkit's `window_menu_patch` and titlebar tests. Drop this patch when
egui-winit preserves XKB action ownership without the physical-key fallback
and exposes that ownership to toolkit's modifier-gesture handling.
