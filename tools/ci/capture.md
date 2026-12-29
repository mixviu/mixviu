# Headless capture lane

`mix tools/ci.mix capture` builds the shell separately, the fixture clients
and service engines, the release test-support compositor, and the Cargo
capture integration target. It then runs the same fixture selection as the
serial capture block in `test` / `all`. Those stages keep their existing
commands and ordering.

Use `--shard I/N` to select a disjoint part of that inventory. Run all N
shards against the same source revision and duration snapshot for full
coverage. `--list` prints sorted `CAPTURE_LIST` records without running fixtures;
`--prepare-only` also stops after building and listing. Preparation can run
before starting several shard processes on one worker, avoiding competing
engine builds. Cargo's build lock still protects concurrent invocations.

`--engines DIR` skips engine builds and uses executable `mix`, `mixd`, `noded`,
`settingsd`, `viu` and `viud` from DIR. Supply `viu` with `test-support`, a
compositor with `backend-native,test-support`, and engines matching the tested tree. Fixture
client binaries still come from Cargo's debug profile, and the capture test
target is always built from the current tree. This option neither downloads
nor installs tools.

The inventory comes from libtest, including support modules: every unignored
test, plus ignored tests matching `review_`, `placement_`,
`moved_window_clip` or `window_menu`. Private re-exec helpers and opt-in benchmarks stay out.
Fixtures run by exact name, one at a time within a shard. Every result names
the fixture, shard, exit status and elapsed milliseconds; a failure does not
hide the remaining fixture results. Missing render hardware fails the lane.

Assignment uses longest measured fixture first, with lexical name ties and
lowest shard index ties. The entire committed `capture_durations.mix` snapshot
is shared by every worker; unknown fixtures use a stable name hash. Update
that snapshot deliberately from a serial run's `CAPTURE_FIXTURE` records.
Changing N or deliberately updating the snapshot can change membership.
Adding or removing live fixtures leaves other names in their existing shards;
worker-local timings never change membership.

The original serialisation is a process-wide mutex in `capture.rs`: recorder
queue and render-node measurements require bounded contention. Each shard
has its own temporary root, runtime directory and display environment.
Each fixture compositor uses a PID/label root beneath that shard's TMPDIR,
so its fixed socket basename is private. Bus owners use fresh temporary
roots, private Unix sockets and TCP port 0. Shards share engine files and the
render device, never a compositor or Bus. Socket ancestors are 0711, as the
native broker requires traversal; the lane's HOME, XDG state and compositor
roots remain 0700. Existing fixture helpers keep their original permissions
and native ingress contract. `all` stays serial until concurrent
measurement evidence justifies a separate change.

The named serial group `panel-settings-deadlines` contains
`panel_snapshot::panel_modes_persist_through_settings_and_host_restart`.
Its strict three-second settings RPC deadline failed under three-shard
contention after the fixture command files were made atomic. It keeps its
normal shard assignment and runs exactly once. Every fixture takes Mix's
native advisory lock for the checkout: ordinary fixtures share it; this
group takes it exclusively. Peers pause between fixtures until it finishes.
The lock file stays in `/tmp` so unlinking it cannot split the lock namespace.
It contains no fixture state and adds no worker program requirement.
