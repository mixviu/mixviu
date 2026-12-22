# CI stages

Run `mix tools/ci.mix preflight` before submitting work. It needs an installed
Mix and Git, with `origin/main` fetched. It compares HEAD with the merge-base
of `origin/main`, checks the registry and require closure, rejects changed Mix
symlinks, lints every changed Mix file through the host-aware lint ratchet,
and loads the installed scene libraries from a temporary catalogue. Use
`--base REF` for an explicit comparison commit. A 55-second deadline fails
closed. No Cargo command runs.

`mix tools/ci.mix mix` runs the Mix tier without the Rust unit-test pool,
clippy, formatting or native hygiene/profile tests. The standalone scripts,
service tests, app Mix pool, registry, scene literals, lint and stage smoke
use the same step functions as `all`. The media oracle also runs.

Use `--engines DIR` to reuse binaries without compiling. The directory needs
`mix`, `mixd`, `viu`, `viud`, `noded` and `settingsd`. The app pool uses the
existing Rust host harness so its host bindings, process isolation and
per-script arguments remain identical to `all`. Stage smoke likewise uses
the paths test harness. Provide these as `ci-app-mix-tests` and
`ci-paths-tests`, or leave exactly one matching executable under
`DIR/deps/` or `DIR/build/*/*/out/`.
An installed engine directory needs those helpers copied alongside it first.
Missing or ambiguous helpers fail; this mode never builds replacements.

The serial capture suite runs only when changed paths select `headless`
through `outside-consumers.conf.mix` and the workspace consumer graph.
Unmapped paths select capture. Supply `deps/ci-capture-tests` (or one matching
`capture-*` under either Cargo layout), the testkit lock/layer/screenshot clients, a compositor built
with `backend-native,test-support` (`ci-capture-viud` or `viud`), and a host built
with `viu/test-support` as `viu` (the OSD fixture checks that executable name).
The host's echo-hold fixture
is checked before the suite. Its ordinary tests and the ignored
`review_`, `placement_` and `moved_window_clip` filters run serially, as in
`all`. `--base REF` also controls this selection; `--base HEAD` selects no
capture. The final line reports total, without-capture and capture times.
The named capture helper uses `deps/` for compatibility with older engine
sets. Build those helpers from the checkout being tested.

Without `--engines`, the stage builds the four engines separately, plus the
service binaries and host test helpers it needs. Maintainer agents run this
on the build service. Outside contributors can use their local toolchain.
`mix tools/ci/mix_stage_proof.mix --capture` provisions the helpers and runs
the supplied-engine stage under a Cargo guard that rejects compilation.
Add `--replay-601` to check the historical symlink and stale-test specimens.
Use `--replay-only` to run those negative proofs independently of the full tier.

`all` retains its existing stage selection and order. The new entry points
do not enable new merge, deployment or hub requirements.
