# settingsd contract changes

## Unreleased

Store format 5 (key space v2, S6): the record holds the registry's sparse
`values`; writes go through `registry::apply` and resolve through
`resolve::values`, so `settings.apply`, `validate` and `reset` take v2 key
names (`window.style`, `appearance.density`, `accessibility.text_scale`,
`shell.panels.<panel>.autohide`, `reset: ["terminal.*"]`). A format-4
profile migrates on open after its seal verifies: the old record is kept as
`desktop.format4.conf.mix`, `migration.mx` records the digests and the
table's report, a `migrate-v2` receipt advances the revision. New commands:
`migrate [--dry-run] [--import-backdrop PATH]`, `downgrade --to 4 --target
BIN [--from-kept]`, `retire`, and `serve --authority | --mirror-of NODE`
(the mirror's sealed cache; its wire is S7). `settings.describe` is the
registry's catalogue, and `settings.status` reports `role`, `authority` and
`stale`. The published snapshot is unchanged in shape: its `desktop` is the
format-4 projection of the values until S7's schema 3. `design_revision`
advances for any key whose registry domains include paint, text or layout,
so changes to `terminal.*`, `email.*`, `ced.*`, density and
`accessibility.text_scale` now advance it too (format 4 counted only
`appearance` and `apps`); it may over-report, never under-report.

Contract 1.0.0 (key space v2 §5). Retained topics per prefix,
`settingsd.desktop.keys.<profile>.<prefix>` (22), plus
`settingsd.desktop.look.<profile>` and `settingsd.desktop.snapshot.<profile>`
(schema 3: values, compact designs). A commit publishes only the topics whose
content moved, each body stamped with `changed_at`; a broker (re)connect
republishes all. `settings.get` takes `view: values|look|snapshot`, with
`prefix` or `keys` for values; a live key is refused as `live_key`.
`settings.validate` adds the would-be values of the touched prefixes.

Mirror role (F1) on Bus principal v2. A mirror opts in to revision notices
with `notices: true` in `settings.mirror.attach`. The attach reply provides
the sealed cache. A `settings.mirror.revision` notice carries the revision
without the cache, and the mirror pulls through attach when it is behind.
It has at most one pull in flight and republishes the same topics on its
own node. The authority keeps each mirror's mode in `mirrors.json` and still
sends full pushes to v1 mirrors. It loads old node lists and uses a notice
first for each entry, switching to full pushes only on the v1 `no record`
refusal. The authority accepts attaches from the named node, up to 16
mirrors. Revision notices must come from the configured authority's settingsd.

A v2 mirror attached to a v1 authority reports `authority_requires_upgrade`
in `settings.status` and catches up on contact from the upgraded authority,
a forwarded write or its own reconnect. The mirror relays the authority's
receipts and refusals unchanged, the `BUSY` of its receive lane and noded's
`remote_not_allowed` included; any other broker error is answered as
`authority_unreachable`. `authority_unreachable` and `remote_not_allowed`
mark the cache stale; `BUSY` does not, since the authority is up. At most 16
forwarded writes wait for the authority at once; the next is refused as
`BUSY` with a hint. Forwarded writes reach the authority as the mirror's
settingsd, so an authority's allow for a mirror extends to every caller that
mirror admits. Known gap: a crashed authority is noticed only at the next
forwarded write (noded has no peer-down event). Requests exceeding 65,536
bytes including headers
receive the Bus supervisor's `BUSY` refusal. Protected commands require a
verified local caller or a resolved remote account. Settings values are
declared private for remote access.

`settings.source` serves the pinned source by digest (R14a).
`settings.palette {binding, mode?}` answers the desktop look's palette per
mode from `design::palette` (the 31 roles, `flat`, the resolved accent, the
nine swatches, the COSMIC-model values with the theme palette's 32 colours by
name, `neutral_0` to `neutral_10` included, and the `fonts` MixOS draws:
`ui` and `mono` `{family, size_px, weight}`, the session's font keys over the
design's), tagged with incarnation and revision; a mirror computes it from
its cache.

The 0.8.0 transition is gone: the format-4 topics
(`settingsd.desktop.changed|compact|summary.<profile>`), the `full` and
`summary` views, the snapshot `schema` request field and
`settings.appearance.get`. `settings.get` defaults to `view: values`, and
every view answers `publication_pending`, `recovering` and
`restored_from_backup`. Followers (the toolkit apps, prefs) read `values` on
the look and app-domain topics, the native shells (viud) the schema 3
snapshot, and portald `values` plus `settings.palette`.

`settings.get` 0.7.0 includes `ui` in summary reads: text scale, density and
reduced motion on the same revision as appearance. Store format unchanged.

## 0.1.0

Before initial release: sealed profile format 4 re-derives the Workshop app
context and drops retired `apps.busviewer` overrides with a diagnostic after
seal verification, preserving unrelated overrides and history.

Serve describe/get/validate/apply/reset/status through native ABP; durable
changed/no-op receipts, target/revision fencing, exclusive writer, recoverable
replacement and complete scoped retained publication. Package the service unit.
Before initial release: add explicit idempotent first-run session seed, preserving
established missing-primary failure, and session wants/upholds wiring without
making GUI startup wait for authority readiness. Authority commands/schema unchanged.
First creation requires installer-only --allow-create; the automatic unit uses
plain seed and cannot recreate a wholly lost profile directory or mount.

Before initial release: pin package source and verify stored content digest;
bind storage to the held directory/lock; fence validation; add bounded pending
publication retries and preserve missing-store failure visibility.
Fence effective compiler interpretation; distinguish intact unsupported/I/O
failures from corruption; keep pending publication backoff capped at 30 seconds
until success. Inline capacity refusal has a distinct snapshot_too_large status.
