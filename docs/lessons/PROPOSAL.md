# One lesson, three modes — proposal, 2026-12-03

Status: discovery specimen, awaiting Fable's ruling before any production
brief. Lab code never lands. No desk was accessed.

## Charter

Novel mode. Question: can one bounded data document teach a novice, produce
an Adventure and test a desk without becoming another scripting language?
Budget: this lab session, at most about 1200 changed lines. Principles: Mix
orchestration, native Bus authority, media primitives, explicit state waits.
Evidence: validator refusals and canned Bus transcripts, not a desk oracle.
A later independent whole-specimen survey must precede production derivation.

## One document

Recommend `lesson.v1`, JSON strict data with embedded manifest and ordered
`steps`. Retain tutorial `id`, `say`, `do:[[app,action,params]]`, `expect`
and `hold` (seconds). Add typed `kind`, media references, bounded waits,
forward failure branches, permissions and restore declarations. Migrate old
tutorial data explicitly; never execute a tutorial file to read its data.

The same document runs live, record or test. Live teaches on the learner's
desk. Record captures an approved demonstration on an isolated demo desk;
viud records native VFL and av assembles AV1 + Opus WebM, using compositor
markers. Test runs identical actions and predicates without narration or
capture. Interactive steps carry explicit `demo` action triples for record
and test; they are never silently skipped. Live never executes those triples.
An agent hand-off becomes a deterministic demonstration in record/test, not
a claim to test arbitrary agent reasoning. Each take is a receipt beside the
immutable lesson: bundle digest, build, mode, outcomes, markers and media.

## Steps and control

Seven kinds: `narration` uses `say` plus optional cached Opus `asset`;
`still` uses a PNG/WebP `asset`; `clip` uses WebM `asset`, `in`, `out`;
`deck` uses a deck document `asset`, `slide`, `build`; `action` runs `do`
then `expect`; `your_turn` offers `say`, `hint`, watches `expect` and carries
`demo`; `agent` additionally supplies a novice-readable `prompt` and checks
the resulting desk state. Agent text grants no executable authority.

Steps run serially. Media finishes before advancement; hold is a minimum
dwell, with narration paced to audio duration + 0.4 s as in the tutorial
runner. Expectations are a conjunction of read-only `query` triples,
`path` key arrays and literal `equals`, bounded by `timeout_ms`. Production
subscribes to invalidation events, rereads authoritative state and uses a
bounded fallback poll. Missing fields never equal null by accident.
On success go to the next step. On failure stop, or follow `on_fail` to a
later step ID; no backwards jumps, expressions, variables, loops or eval.
Interactive timeout shows the hint and offers explicit retry or exit in live
mode. Retry starts a new attempt; no automatic mutation retry.

## Media boundary

Default output is 3840×2160 at 30 fps; fit to the real screen if smaller,
preserving aspect. Lesson assets accept only AV1 + Opus WebM, Opus audio
and PNG/WebP stills; deck JSON is scene data, not another codec. Native VFL
is capture intermediate only. Real-world and animated footage is converted
before packaging. No decoder belongs in lessons.

Proposed player actions: `player.open {path}`, `player.play_range {in,out}`,
`player.pause {}`, `player.seek {time}`, `player.fullscreen {enabled}` via
`player.execute`; completion uses `player.reached {play_id,time}`. Names
need agreement with P1, separate from av's existing executor namespace.
Scope events to the admitted play ID; replacement/cancellation fails the step.
Deck uses existing `deck.open`, `deck.goto`, `deck.play`, `deck.state`.
Its `play_id` and final drawn completion remain authoritative. The lessons
surface displays stills; scene documents remain passive strict data.

## Bundle and library

Bundle layout: `lesson.json`, `media/`, `decks/`; no executable helpers.
Manifest: id, title, inclusive min/max MixViu versions, exact app/action
allowlist with read/write effects, assets with relative path, SHA-256, byte
size, licence and generator provenance (tool/version, source digest, recipe).
Human assets name their source and author. Deck dependencies are listed too.
Reject absolute paths, traversal, symlinks and unlisted assets; pin verified
bytes at admission. Probe codecs and dimensions independently of extensions.
Recommend 256 KiB document, 128 steps, 256 assets, 512 MiB bundle, 256 MiB
per asset and 15 minutes total playback. Longer courses are multiple lessons.

Curated seeds ship under `/opt/mix/share/lessons`; verified immutable versions
sync to `$XDG_DATA_HOME/mix/lessons/<id>/<digest>`. The lessons app lists a
signed catalogue and local status through the Bus. Explicit sync uses native
host download facilities, checks digests and signatures, then atomically
activates a version. Lessons themselves cannot download or update code.

## Authority invariants

* Every action, query, demo, media operation and restore must be declared and
  resolved against the service catalogue before admission; catalogue effects
  override lesson claims. Unknown actions refuse.
* No path can call `vol_*`, `mute`, `pick`, `display.blank` or `net.write`,
  including qualified aliases and `execute` wrappers. Resolve canonical IDs
  first; wrapper actions in lesson data are refused.
* Settings/file changes require an explicit preview and learner confirmation
  bound to bundle digest, scope and concrete values. Demo/test confirmation
  is possible only in a disposable test identity, never the learner session.
* Snapshot affected state before mutation. Restore on success, failure and
  cancellation unless the learner explicitly elects to keep it. Restore uses
  revision checks; concurrent learner edits stop restoration and show a
  recovery receipt. No blind overwrite. Irreversible actions refuse in v1.
* Delegated Bus identity is the intersection of learner authority, lesson
  allowlist and consent. Neither curation nor agent hand-off elevates it.
* Curated lessons require signed provenance and passing build tests.
  Third-party bundles remain visibly untrusted, preview-only until explicit
  admission, with identical authority restrictions. Signatures prove origin,
  never safety. No lesson-provided Mix behaviour runs.

## Drift and authoring

Run every curated lesson nightly against each candidate desk build under a
disposable identity, with deterministic demo actions and restore checks.
Missing apps/actions or version mismatch is failure, never skip-as-pass.
Record build and bundle digests, step/path, expected/actual state, Bus rc,
elapsed/deadline, demo substitutions, restore outcome and redacted logs;
retain an opt-in demo screenshot/marker trace. Block curated catalogue
promotion on failure; no flaky retries. This lab supplies canned unit tests
only, not those native desk acceptance tests.

The `lessons` app is Mix behaviour with a viu scene: a searchable offline
library, permission preview, captions/media, progress, pause/exit, hint and
your-turn/agent prompt, plus a visible restore/keep choice. Its
`lessons.actions`/`lessons.execute` expose list, inspect, validate, author
(save a data draft), run, pause, resume, cancel, status and sync. Run requires
mode and admitted bundle digest; agent callers use the same consent path.

An authoring agent needs the versioned schema, current action catalogues,
asset rules and validator diagnostics with field paths. Generate a draft,
validate, run test mode on a disposable desk, inspect failures, repair and
repeat; only then request learner admission. Never infer success from prose.

## Open for Mark

None blocking this lab. Proposed budgets, storage policy and player action
names are recommendations for Fable's ruling; new asset licences still need
Mark's approval before inclusion. Production starts with admission and
restore contracts, then the smallest real action/expect lesson.
