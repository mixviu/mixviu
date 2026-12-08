# Foreign code

MixViu keeps foreign code small, explicit and removable. The authoritative
policy is [tools/foreign.conf.mix](../../tools/foreign.conf.mix), enforced by
[tools/foreign_gate.mix](../../tools/foreign_gate.mix) and its
[admission checks](../../tools/foreign_admission.mix). The
[vendor index](../../vendor/README.md) records why local upstream copies exist,
their changes and their recorded exit paths.

## 1. C, C++ and assembly in binaries

New C, C++ or assembly compiled into MixViu binaries needs explicit permission,
a reason and an exit path. The primary permissions are:

| Code | Policy list | Recorded reason/use | Exit path |
|---|---|---|---|
| SQLite via `libsqlite3-sys` | `allow` | No pure-Rust equivalent yet. | Planned Rust SQLite rewrite. |
| `ring` | `allow` | Audited C and assembly for rustls TLS crypto primitives. | A mature pure-Rust rustls crypto provider. |
| nasm-built x86 assembly in `rav1e` and `rav1d` | `admitted`, only `media-av1` and `av` | Assembly built via nasm. | Disable the asm feature and use the pure-Rust fallbacks. |

The current policy also has a scoped PipeWire admission for `portald` and
`media-out`. `pipewire-sys` binds the system library. `libspa-sys` compiles
generated SPA inline shims and C helpers; `libspa` compiles upstream
`tests/pod.c`. These support ScreenCast and media playback. Their exit path
is a pure-Rust PipeWire native-protocol client. This admission is not
permission for other members to reach them.

Existing foreign code outside those permissions is recorded as `debt`,
including bundled C/C++ and host-library bindings. Debt only shrinks.
The policy records each entry's route and exit path; some OS and GPU
interfaces explicitly have no replacement planned.

## 2. Third-party pure-Rust crates

Pure-Rust crates are allowed, but they are still code we do not own. Prefer
small, maintained, auditable dependencies. The highest bar applies to the
strict members below, including the `mix` login shell: no C build step and
no desktop-only dependency, including Wayland or GUI crates, even when
written entirely in Rust.

The configured strict members are `lib-mix`, `mix-shell`, `mix` and `mixd`.
Their dependency closures may normally reach only `allow` entries, subject
to the independent `strict_forbid` check. Existing exceptions are explicit:
`mix` may reach `libmimalloc-sys`; `mixd` may reach
`libmimalloc-sys`, `onig_sys` and `sqlite-vec`. These record existing static
C debt, not permission to add more or introduce desktop code.

The built `mix` and `mixd` must load no library listed in `strict_forbid_so`.
This covers display, GPU, input and audio libraries, plus device management
(`libudev`), font libraries (`libfontconfig`, `libfreetype`) and `libdbus`.
The gate's `--elf` checks use `ldd` to inspect direct and transitive shared
libraries against `strict_forbid_so`. Dependency checks alone cannot catch
workspace feature unification introducing a forbidden library.

## 3. External programs at the edge

Programs at the edge stay external. For example, the
[clipboard service](../../services/clipd/scripts/clipd.mix) calls `wl-copy`
and `wl-paste` through `run_argv` and `run_argv_must`; the
[bundle tool](../../tools/apps_bundle.mix) calls `git` through `run_argv_must`.
Use these argv-based Mix calls where the node role already provides the
programs, and list the required programs for that role. Do not absorb their
code into MixViu binaries.

## Policy lists and enforcement

Each foreign crate must appear in exactly one list:

- `allow`: accepted code that strict members may reach unless also matched
  by `strict_forbid`. Entries have a `reason` and `exit`. The list also
  records deliberately accepted pure-Rust
  dependencies; an entry does not imply that the crate compiles C.
- `debt`: existing foreign code to remove. Remove obsolete entries as the
  dependency graph shrinks; do not use debt to admit a new dependency.
- `admitted`: accepted only for named non-strict workspace members. `only`
  lists those members; `kind` is `vendored`, `system` or `asm`; `via` records
  the route/use; `exit` records removal; `by` records the authorising
  maintainer (currently required to be `Mark`); `on` is the decision date
  in `YYYY-MM-DD` form.

The gate identifies foreign packages through resolved build dependencies on
native helpers: `cc`, `cmake`, `bindgen`, `pkg-config`, `system-deps`, `vcpkg`
and `nasm-rs`. A `links` key alone is not enough. `pure_when` records features
that suppress native compilation, currently blake3's `pure` feature.

Strict normal/build closures are checked with default and all features for
one target: `FOREIGN_GATE_TARGET`, default `x86_64-unknown-linux-gnu`.
`strict_forbid` also rejects desktop-only packages regardless of language.
Admission checks cover every workspace member's normal/build/dev closure,
with all features and all targets. They reject reach outside `only`, strict
members reaching admitted code, invalid or duplicate entries and stale
admissions. Stale debt entries produce a removal note.

From the repository root, run:

```text
mix tools/foreign_gate.mix
```

This invokes Cargo metadata and dependency-tree queries. It does not build
the binaries. Options include `--locked`, `--offline`, and `--list` (an
inventory that exits successfully, not a policy verdict). To check built
strict binaries too, pass `--elf BIN` for each one; `--min-elf N` requires
at least N scans. Without `--elf`, no shared-library scan runs. Exit codes
are 0 for a clean check, 1 for a violation and 2 for setup failure. For example,
with both release binaries already built:

```text
mix tools/foreign_gate.mix --elf target/release/mix --elf target/release/mixd --min-elf 2
```

## Proposing a dependency

Open a PR explaining the dependency's use, licence, native build steps,
affected workspace members and alternatives. For new foreign code, include
a change to `tools/foreign.conf.mix` with the reason and exit path. A scoped
admission must supply every field above. Maintainers rule on acceptance;
adding a policy entry is not approval by itself. Keep any vendor provenance
and the [vendor index](../../vendor/README.md) current.
