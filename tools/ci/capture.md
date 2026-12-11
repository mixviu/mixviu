# Headless capture lane

`mix tools/ci.mix capture` builds the shell separately, the fixture clients
and service engines, the release test-support compositor, and the Cargo
capture integration target. It then runs the same fixture selection as the
serial capture block in `test` / `all`. Those stages keep their existing
commands and ordering.

Use `--shard I/N` to select a disjoint part of that inventory. Run all N
shards against the same source revision and duration snapshot for full
coverage. `--list` prints sorted `CAPTURE_LIST` records without running tests;
`--prepare-only` also stops after building and listing. Preparation can run
before starting several shard processes on one worker, avoiding competing
engine builds. Cargo's build lock still protects concurrent invocations.

`--engines DIR` skips engine builds and uses executable `mix`, `mixd`, `noded`,
`settingsd`, `viu` and `viud` from DIR. Supply a compositor built with
`backend-native,test-support` and engines matching the tested tree. Fixture
client binaries still come from Cargo's debug profile, and the capture test
target is always built from the current tree. This option neither downloads
nor installs tools.

The inventory comes from libtest, including support modules: every unignored
test, plus ignored tests matching `review_`, `placement_` or
`moved_window_clip`. Private re-exec helpers and opt-in benchmarks stay out.
Fixtures run by exact name, one at a time within a shard. Every result names
the fixture, shard, exit status and elapsed milliseconds; a failure does not
hide the remaining fixture results. Missing render hardware fails the lane.

Assignment uses longest measured fixture first, with lexical name ties and
lowest shard index ties. The committed `capture_durations.mix` snapshot is
shared by every worker; unknown fixtures receive a 1000 ms weight. Update
that snapshot deliberately from a serial run's `CAPTURE_FIXTURE` records.
Changing N, the inventory or the snapshot can change membership; worker-local
timings never change it.

The original serialisation is a process-wide mutex in `capture.rs`: recorder
queue and render-node measurements require bounded contention. Each shard
has a private 0700 temporary root, runtime directory and display environment.
Each fixture compositor uses a PID/label root beneath that shard's TMPDIR,
so its fixed socket basename is private. Bus owners use fresh temporary
roots, private Unix sockets and TCP port 0. Shards share engine files and the
render device, never a compositor or Bus. `all` stays serial until concurrent
measurement evidence justifies a separate change.
