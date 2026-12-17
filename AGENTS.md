# mixviu source guide

This repository holds the four engines (`mix`, `mixd`, `viu` and `viud`),
shared libraries and Mix applications. [What MixViu is](docs/architecture.md#what-mixviu-is)
is the canonical definition. Maintainers' directions in review take precedence.

Application/compound-widget composition and behaviour start in Mix. Do not
assign future UI to Rust because it looks dense or complicated. A particular
Rust rewrite needs repeatable representative benchmark failures, diagnosis,
bounded repair and a scoped recorded decision. Existing native primitives are
available; runtime wiring must not hide untested application policy in Rust.

## Layout

- engines/: the four engines, mix, mixd, viu and viud (engines/README.md).
  Build and test each with its own -p; tools/cutover_gate.mix is the gate.
- libraries/: shared scene, expression, Mix, widget, icon, Bus and native facilities.
- apps/: Mix-first bundles, paired galleries and the active Dopus comparison lab.
- tools/: small Mix checks; no copied deployment/orchestration framework.
- docs/: public architecture, development and contracts.
- provenance/: immutable source revisions, file hashes and adaptation notes.
- Tests stay with their owning library/app. Add shared tests only when needed.

Private plans, journals, machine configuration and captures live in the
maintainer's private hub. They never belong in this public tree. Use /home/user,
example.* and RFC 5737 for public examples, and preserve all licences.

## Work and checks

See [the agent workflow](docs/agent-workflow.md) for briefs, verification and hand-offs.

Use Mix for scripts/automation and run_argv for external tools. Never Python,
Bash or sh as a fallback. Probe unfamiliar Mix syntax against its live binary.
Outside contributors and their agents build and test locally, one engine per
`-p`; see [CONTRIBUTING.md](CONTRIBUTING.md#mix-and-rust). The maintainers' own
agents run Rust builds, tests, checks, fmt and clippy on the maintainers' build
service and create no local target trees.

Preserve unrelated changes; use isolated worktrees for branch work. Inspect
diffs, run relevant checks, commit and push scoped work. No force pushes or
history resets. Prototype novel features, capture behaviour, obtain an
independent whole-specimen survey and derive production code afterwards.

**The Bus is the beating heart (core feature).** Monitored Bus activity is
the very beating heart of a live system: watcher, caretaker and doctor agents
heal a broken system and improve it with more efficient Bus paths. Keep
everything observable on the Bus: no side channels that hide work from it, and
treat needless or chatty Bus traffic as a defect to fix.

Use native Bus and host facilities; do not add parallel brokers/transports.
Future runtime imports require dependency/licence inspection and provenance.
The existing source versions/schema names are retained intentionally; rename
only when the owning compatibility contract and migration have been assessed.

Foreign code has three exclusive policy lists in tools/foreign.conf.mix:
allow (strict crates may reach it), debt (existing code to remove; only shrinks),
and admitted (deliberately accepted for named non-strict workspace members).
The foreign gate rejects other members reaching admitted code and stale entries.

See [flaky-test quarantine](docs/development/flaky-test-quarantine.md) for the maintainer process.

Pool Running headers are cosmetic; no consumer may parse them. Quarantine
warnings use the reserved `::warning::` prefix.

## Commands

Outside contributors: run these from the repository root (maintainer agents
use the build service instead). Bootstrap Mix locally, then run the relevant
checks as described in
[CONTRIBUTING.md](CONTRIBUTING.md#mix-and-rust). See the
[source install guide](README.md#install-from-source) for dependencies. Always
build one engine per `-p`: a workspace-wide `cargo build` unifies features
into the shell and is refused.

```text
cargo build -p mix
target/debug/mix tools/ci.mix fmt
target/debug/mix tools/ci.mix clippy
```

Test each crate you changed. Replace `<crate>` with its package name:

```text
cargo test -p <crate>
```

The [full recipe](tools/ci.mix) runs once per PR in the merge gate. A PR that
changes `tools/ci.mix` also runs it before review:

```text
target/debug/mix tools/ci.mix all
```

With `mix` on PATH, lint a script (replace `FILE` with its path) and check the
[foreign-code gate](tools/foreign_gate.mix) against its
[policy](tools/foreign.conf.mix):

```text
mix lint FILE
mix tools/foreign_gate.mix
```
