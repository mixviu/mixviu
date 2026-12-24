# Active-frame globals promotion regressions

These reproduce the three sightings fixed by #359, without interpreter changes.
All three behaviours should be supported; none requires a module-init task.

`apps/av/promotion-test.mix` is discovered by the existing `lib-viu/app_mix`
test. It delivers process output and exit while a helper loops on `sleep(0.01)`,
and checks both handler state and a caller-local sentinel. Its wait is bounded
at two seconds. It exits explicitly so the standalone Mix test finishes rather
than remaining resident after registering its handlers. Run the embedded Runtime
path too:

```
MIX_TEST_VIU_APP_SCRIPT=/absolute/repo/apps/av/promotion-test.mix cargo test -p lib-viu --test app_mix -- --nocapture
```

The other two are retained as opt-in native integration reproductions:

```
mix tests/promotion/native_repro.mix
```

Build `mixd` and `noded` first, then `mix` separately, on the build service.
The harness defaults to the checkout's `target/debug/{mix,noded}`; overrides
are `MIX_TEST_MIX_EXE` and `MIX_TEST_NODED_EXE`. It uses the existing private
broker and fake scene host, with the production scene loader and unchanged
top-bar template. No desktop broker or compositor is involved.

The nested case runs in a fresh interpreter: broker setup cannot pre-promote
its globals. A helper subscribes, reconnects, subscribes again and publishes
through the broker before waiting for the first dispatch inside another
function. It checks delivery and a caller-local sentinel (two-second wait,
four-second child deadline).

The top-bar case installs/enables the real template through the real loader,
checks its ready row and checks that its service survives startup. It then
disables the scene before retiring the owned loader, host and broker.
This establishes behaviour readiness, not rendered frames or timing numbers.

These native cases are not added to the five-second regression path: the
shared private-broker fixture permits 20 seconds for listener startup and
up to six seconds for identity-checked TERM/KILL cleanup, before loader RPCs.
A five-second outer kill would skip cleanup and leave detached children.
Keep those ownership checks; a reliably bounded native fixture is separate
work. The observed successful combined native reproduction fits five seconds,
but that is not a guaranteed failure bound.
