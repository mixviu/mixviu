# Contributing to mixviu

mixviu is four engines (`mix`, `mixd`, `viu`, `viud`) and applications
written in Mix. Most new work is Mix; Rust is for engine primitives.

Follow the [code of conduct](CODE_OF_CONDUCT.md) and report vulnerabilities
privately as described in the [security policy](SECURITY.md).

## How a change lands

1. Open an issue first for anything bigger than a fix, so direction is
   settled before code is written. This applies to AI agents too.
2. Fork the repository and create a branch from `main` in your fork:
   `fix/…`, `feat/…`, `docs/…`, `infra/…`. One checkpoint per PR (one app,
   widget or engine change). Small PRs.
3. Run the relevant local checks: formatting, clippy and the tests of the
   crates you touched (`mix tools/ci.mix` stages, or `cargo test -p` for those
   crates), plus a smoke run. The full `mix tools/ci.mix all` runs once per
   PR, in the merge gate; a PR that changes `tools/ci.mix` runs it once
   before review as well.
4. Open a PR from your fork to this repository's `main`, with the template
   filled in: risk tier, how tested (run / observed / not tested), how to
   undo and author. The maintainers arrange reviewers.
5. CI (`ci-ok`, `security-ok`) and the merge gate (`gate-ok`) must pass.
   On a PR, `ci-ok` covers the fast jobs; the full clippy + test leg runs
   on `main` after a merge that changes code, nightly and on demand. A maintainer who is not the
   author approves; Tier 2 paths also need the code owner (`REVIEW.md`).
6. Squash-merge, with a PR title that reads as a commit message.

`main` is protected: no direct pushes, no force pushes, no bypass for anyone.

Fork PRs trigger the hosted workflows that report `ci-ok` and `security-ok`:
PR CI runs formatting and lint for code changes (docs-only changes skip those
jobs), while security checks cover dependencies, secrets and workflows.
The full hosted clippy and test leg runs on code changes merged to `main`,
nightly and on demand; the maintainers run the full gate (`gate-ok`) before
merging your PR. See the [README](README.md#contributing) and the
[CI](.github/workflows/ci.yml) and [security](.github/workflows/security.yml)
workflows.

## Agents

See [the agent workflow](docs/agent-workflow.md) for the brief template and lint.

Agent work is contribution work. The maintainers' own agents push and open
PRs under the `mixviu-agent` GitHub App, never as a maintainer. Outside
contributors and their agents use the fork-and-PR flow above; access to
that App is not required. Commit messages carry a
`Co-Authored-By:` trailer naming the model. Agents read review findings and
decide which are valid before a human sees the PR.

## Mix and Rust

Outside contributors build locally with plain Cargo. Maintainers use a shared
build service. See [Install from source](README.md#install-from-source) for
dependencies, engine build order and a no-sudo headless install.

From the repository root, bootstrap the formatting check without an installed
Mix:

```text
cargo build -p mix
target/debug/mix tools/ci.mix fmt
```

The `fmt` stage checks formatting with `cargo fmt --all -- --check`; it does
not rewrite files. The pinned toolchain includes rustfmt and clippy. Use
`target/debug/mix tools/ci.mix clippy` or `cargo test -p <crate>` for the
relevant code checks, and `target/debug/mix tools/ci.mix all` for the full
recipe. Each is a local command; no maintainer infrastructure is required.

> **Learn Mix.** Start with `mix man`, `mix man overview` and `mix man syntax`.
> Use `mix builtins` for the builtin reference and `mix lint FILE` to check a
> script. Read the existing [Mix gotchas](docs/mix/gotchas.md) before writing
> your first script.

- Scripts, tools and automation are Mix (`.mix`). No Python or shell
  scripts in the repository.
- `mix lint` diagnostics may only go down: `tools/ci/mix-lint-baseline.json`
  is a ratchet. A PR that fixes lint regenerates it with
  `mix tools/ci.mix mix-lint-baseline`.
- Build each engine with its own `-p` (`cargo build -p mix`): a
  workspace-wide build unifies features into the shell and is refused.
- New dependencies must pass `cargo deny` (permissive licences only, no
  unknown sources). Known advisories in `deny.toml` are debt that only
  shrinks.

See the [foreign-code policy](docs/development/foreign-code.md) and [vendor index](vendor/README.md) before adding dependencies.

## Licence

Contributions are dual-licensed MIT OR Apache-2.0, like the rest of the
repository.
