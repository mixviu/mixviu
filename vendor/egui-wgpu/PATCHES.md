# egui-wgpu 0.37.0 local patch

`src/baseline.rs` provides a passive 256-frame ring shared with toolkit's
`ui.stats` reader through viewport-scoped egui temporary data. The winit
painter advances a presentation receipt only after presenting a surface.
Eframe uses that receipt to gate only the new `baseline::record` call;
its existing frame timing and post-render bookkeeping are unchanged.
Layer hosts record after successful presentation. Neither path arms
a timer or requests a repaint. The storage contract is documented in
`libraries/toolkit/src/drive_stats.rs`; retain both ends when re-vendoring.
Toolkit's layer-feature test writes through `baseline::record` and decodes
every field through its independent reader definition, guarding layout drift
without forcing the optional renderer into toolkit builds that omit GPU support.
Drop these baseline/receipt additions when upstream supplies the equivalent
passive contract and both eframe's producer and toolkit's reader have migrated.
The existing capture and window-frame additions retain their own drop conditions.

Base: crates.io `egui-wgpu` 0.37.0, archive SHA-256
`0309cbe1febed48af5b974e4bcc424b35e9664863a4d402697147b57a488c864`,
upstream revision `7c0b40402271e8d40cda69f87cf3c2617c2e4382`.
Imported intact from the published archive. The archive omits the workspace
licences; LICENSE-MIT and LICENSE-APACHE are retained from egui's matching
0.37.0 eframe publication revision (identical workspace licence texts).

- `src/winit.rs`: add `Painter::paint_offscreen_and_update_textures`, sharing
  the normal painting implementation. It uses the viewport's configured
  size, renderer target format, scale, clear colour, depth/MSAA attachments,
  texture uploads/frees and existing CaptureState. Paint-only hidden passes
  skip readback allocation and copying. It never acquires,
  reconfigures, recreates or presents a surface. A bounded native background
  device poll (one process-wide worker, eight queued requests, ten-second
  wait limit) completes screenshot callbacks without requiring another paint;
  browser callbacks retain wgpu's event-loop-driven progress.
- `src/capture.rs`: copy mapped readback bytes into host memory using SSE4.1
  streaming loads on aligned x86-64 mappings (runtime-detected, portable bulk
  copy fallback) before
  RGBA/BGRA conversion and unmap immediately. Scalar channel reads from
  uncached integrated-GPU mappings can outlive the capture deadline and
  leave readback workers consuming CPU after the request has been refused.
- `src/winit.rs` logs missing surface/render state and zero-size captures.
  ScreenshotCallback has no error completion and dropping it does not panic;
  callers retain their capture timeout as the failure backstop.
- `src/winit.rs` records a screenshot submission receipt in egui context data
  only after submitting a GPU copy with screenshot callbacks. The key is
  `Id::unique(("egui-wgpu.capture_submitted", viewport_id))`, value `u64`:
  the viewport's completed pass count. Toolkit records the emitting pass,
  clears the previous receipt and uses a matching or later receipt to protect
  actual GPU readback from its no-frame quiet refusal. Early returns and
  paint-only passes never publish this receipt. The headless GPU guard checks
  both paths; toolkit's time-injection tests check quiet and absolute deadlines.
- The headless GPU guard lives in `tests/desktop/offscreen_gpu.rs`, included
  as a unit-test module for private painter access. It needs no extra dependency
  or vendored manifest/lockfile changes. It renders without a
  window or surface, checks padded row widths, resizing, scaled primitives,
  clear colour, RGBA/BGRA ordering, multiple callbacks and consumption of texture deltas,
  including a 3840 by 2160 capture.

Guards: `cargo test --manifest-path vendor/egui-wgpu/Cargo.toml --lib --features winit,wayland
offscreen_tests::` (requires a headless wgpu adapter; also checks aligned,
unaligned and partial-vector copies),
and `cargo test -p toolkit --test offscreen_patch` (re-vendor wiring).
All Rust commands run on the build worker. Drop alongside the eframe patch
once upstream provides the same surface-independent paint path.

## Native window frame

The winit painter sets the viewport-scoped temporary boolean
`("egui-wgpu.resized", viewport_id)` on every resize notification. Toolkit's
Wayland frame owner consumes it to restore the opaque region after a
same-size configure. Retire it when the native owner receives resize
events directly or winit preserves the region.

`src/window_frame.rs` and `.wgsl` implement an opt-in final pass on the
resolved target, after all egui painting and before capture/presentation.
Toolkit sets `(radius_px, border_width_px, straight_srgba, chrome_fill_srgba)` under the
viewport-scoped temporary ID `("egui-wgpu.window-frame", viewport_id)` each
pass. The painter consumes it once. Every registered window clears with the
toolkit's title-bar chrome fill and forces alpha 1, including square windows
and opaque-only surfaces.
Unpainted panel gaps therefore stay opaque; only the corner mask removes alpha.
The previous clear behaviour is retained for callers without a frame request.
This is central in the painter, with no
changes to the apps' `App::clear_color` methods.
The hairline uses the shared compd frame colours. The mask touches only the
four corner squares and multiplies destination colour and alpha with
`src=Zero, dst=SrcAlpha`; neither panel frames nor MSAA attachments need changes.

Transparent roots prefer premultiplied surface alpha. Actual capability is
reported under `("egui-wgpu.transparent", viewport_id)`; opaque targets skip
the final pass and log once per viewport at debug. Radius zero removes the
mask when maximised/fullscreen. Offscreen capture applies the same pass when
the viewport supports alpha, before its GPU readback copy.

Guards: toolkit's `window_frame_patch` and `window_frame` unit tests, plus
the real Vulkan client/compositor ownership comparison in viud headless tests.
The historical private-test include at `tests/desktop/offscreen_gpu.rs` was
missing from this source tree. Its compatibility shim now includes the
renderer-owned `src/window_frame_tests.rs`: actual RGBA GPU readback checks
that releasing the mask preserves all source pixels, enabling it cuts the
corners, and partial coverage multiplies premultiplied half-alpha colour.
The test helper uses the standard library; no dependencies were added.

Corner ownership under viud: toolkit also supplies the viewport-scoped
`("egui-wgpu.window-mask", viewport_id)` boolean. False skips only the
final destination-alpha corner pass; the frame radius and rounded border
geometry remain unchanged. Missing values default to true, preserving other
compositors and integrations. Toolkit verifies viud via the actual Wayland
socket peer PID and follows its applied content-clip report over the native
Bus. General compositor clipping multiplies source colour/alpha by coverage.
Drop this flag when upstream supports an equivalent single-owner contract;
retain the real Vulkan headless ownership/AA test and toolkit patch guard.

The existing winit paint path binds toolkit's native-owner hook for every
surface, including deferred child viewports. Its callback receives the actual
native handles and explicit viewport ID. A surface-owned guard cancels the
follower when the surface is removed; the egui Context cannot keep it alive.
Other integrations have no hook and retain the default self-mask behaviour.
