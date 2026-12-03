# Lesson-format discovery specimen

Read [the proposal](../../docs/lessons/PROPOSAL.md) first. This is an isolated
Mix lab, not a runnable desktop application or production admission boundary.
There are no native Bus calls, viu builtins, network calls, codec operations,
capture, TTS requests or filesystem mutations driven by lesson content.

Run from the repository root:

```text
mix apps/lessons-lab/test.mix
mix apps/lessons-lab/run.mix corners
mix apps/lessons-lab/run.mix sound
```

`schema.mix` supplies field descriptors for `lesson.v1`. `validate.mix` checks
types, unknown fields, kind-specific requirements, paths, declared action and
query permissions, forbidden verbs, asset metadata, forward branches and
bounds. `load(path)` reads JSON data, never executes a lesson. Diagnostics
are `LESSON_INVALID` with paths such as `steps[1].expect[0].query`.

`runner.mix` executes action triples and query predicates against a strictly
ordered canned transcript. Each request must match exactly, including params;
an exhausted or mismatched transcript fails separately from a lesson failure.
It advances a simulated clock in 100 ms increments to the step deadline,
never sleeps. Only `rc:0` succeeds. All predicates must match in the same
round; absent keys fail even when the expected literal is null. Failed steps
remain failures even if a forward recovery branch succeeds. Narration, still,
clip and deck steps log no-ops and the precise intended operations in
`stands_for`. Media holds and narration pacing are not simulated.

Player names are proposed, not existing av executor actions: `player.open`,
`player.play_range`, `player.pause`, `player.seek`, `player.fullscreen`,
`player.reached`. Production will use `player.actions`/`player.execute`.
Still presentation belongs to the lessons scene, not a decoder in the runner.
Deck already exists here: its real contract is `deck.open {path}`,
`deck.goto {slide,step}`, `deck.play {slides,beats}`, `deck.state {}` and
`deck.actions`/`deck.execute`. It is stubbed deliberately; nothing opens it.

The corner sample uses existing `shell.panel.pin`, `shell.panel.dock` and
`shell.panel.state` with `edge:left`. The top-left corner maps to the left
panel; left click is Pin, right click is Dock. The test substitutes the
equivalent panel command for the learner gesture. It tests orchestration,
not physical pointer input, window placement or gesture delivery.

Sound's `state`, `devices`, `set_default_output {id}` and `test {id}` are
planned action IDs under service `sound`; parameters and replies here are
explicitly synthetic, pending its owning contract. `test` acceptance does
not prove audible playback. No devices were discovered and no audio played.

The version range `0.1.0..0.1.0` in samples is a placeholder lab compatibility
range, not a claim about an installed build. No assets are shipped. Tests
use invented media metadata solely to exercise validation and media stubs.

## Deliberate boundary

The lab enforces declared effects, not authenticated service catalogue effects.
Simulated write consent is an explicit boolean supplied by the canned caller;
it never authorises a real action. Delegation, consent previews, snapshots,
revision-fenced restoration, signatures, library sync, codec probing, verified
asset bytes, total playback duration and build-version compatibility are
production admission work, not proved by these tests. Manifest sizes and
checksums are checked structurally only. Filesystem identity/symlink checks
must happen when production pins assets, before any media or action runs.

The proposed document must grow snapshot/restore scope declarations and
catalogue-bound effects during derivation. The schema intentionally refuses
those unimplemented fields today rather than accepting unenforced promises.
The retained tutorial `say` and `hold` fields are metadata in test mode.
Tests are synthetic unit tests, not the discovery decision's captured desk
oracle. The whole-specimen survey and Fable's proposal ruling remain manager
work. No production brief, review, PR or deployment follows from this lab.
