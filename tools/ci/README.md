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
`ci-paths-tests`, or leave a matching Cargo executable under `DIR/deps/`
or `DIR/build/<package>/<unit>/out/`. The locator checks the test list.
With one match per layout it selects the newer executable and reports both
paths and modification times. An ambiguity reports every matching path and
modification time. A match that cannot list its tests (`--list` fails, times
out, or is cut short before the expected ones) is reported and skipped; a
`ci-app-mix-tests` or `ci-paths-tests` that cannot is refused. Missing helpers
fail without invoking Cargo.

The serial capture suite runs only when changed paths select `headless`
through `outside-consumers.conf.mix` and the workspace consumer graph.
Unmapped paths select capture. Supply `deps/ci-capture-tests` (or one matching
`capture-*` under either Cargo layout), the testkit lock/layer/screenshot clients, a compositor built
with `backend-native,test-support` (`ci-capture-viud` or `viud`), and a host built
with `viu/test-support` as `viu` (the OSD fixture checks that executable name).
The host's echo-hold fixture
is checked before the suite. Its ordinary tests and the ignored
`review_`, `placement_`, `moved_window_clip` and `window_menu` filters run
serially, as in `all`. `--base REF` also controls this selection; `--base HEAD` selects no
capture. The final line reports total, without-capture and capture times.
Build those helpers from the checkout being tested. A capture harness from
the build-unit layout runs from a temporary copy in `deps/` so it can find
the clients in the profile directory.

`mix tools/ci.mix capture` uses Cargo's executable reports to find the
harness and checkout-built clients, including with supplied engines. It
runs the harness from the clients' profile's `deps/` directory.

Without `--engines`, the stage builds the four engines separately, plus the
service binaries and host test helpers it needs. Maintainer agents run this
on the build service. Outside contributors can use their local toolchain.
`mix tools/ci/mix_stage_proof.mix --capture` provisions the helpers in the
profile reported by Cargo, including when `CARGO_TARGET_DIR` is set. It runs
the supplied-engine stage under a Cargo guard that rejects compilation.
Add `--replay-601` to check the historical symlink and stale-test specimens.
Use `--replay-only` to run those negative proofs independently of the full tier.

`test-noded-root` looks for one ignored test in `noded/mesh_processes`. The gate
runs the `ci.mix` from `main` against the tree under test, so a branch cut
before that test landed fails here with "is absent". Merge `main` to fix it.

`test-headless-input` runs the ignored tests in `headless/input`, which need a
render node. It is red unless every test in the listing passed: one entry there
can end the harness early with exit 0. To sit a test out, add its full name to
`$skip` in `headless_input.mix` with a reason and `until`, the day it runs again.
The gate uses the list from `main`, so a skip counts only once it has landed.

The CI Mix lint stage runs the harness locator fixtures for both Cargo
layouts, a tree containing both, and ambiguous matches.
