# Registry data migration and integrity rules

Registry 12 → 13 adds `scouts.<id>.*`. Existing profiles have no Scouts.
The transition preserves authored values and keeps the registry 12 record
for rollback. A registry 12 settingsd refuses a registry 13 store before
backup recovery, even with no Scouts. Format 4 cannot represent Scouts,
so authored Scout keys block reverse conversion.

Registry 11 → 12 adds `shell.edges.<edge>.mode` for top, bottom, left and
right. Each edge accepts `hidden`, `pinned` or `docked`. Null restores the
scene default. The `shell.edges` topic lists all four defaults. The key
stays internal until viu starts applying it.

The transition leaves preferences and design unchanged. It keeps the
registry 11 record for rollback and writes the usual migration receipt.
No panel record is moved or retired. Format 4 has no place for an edge
override, so reverse conversion reports any authored edge mode as blocking.
An absent mode needs no conversion.

The `panel_modes` group reserves these paths for `scenes.modes`.
`ced_light` reserves `ced.editor.light` for `ced.session`. Seeding that
existing key requires explicit opt-in via `seed_ambiguous`. A choice,
default or reset (including a covering prefix) claims its destination
before import. As in registry 11, reverse conversion omits the markers.

Before writing, `settingsd downgrade --to 4` names the groups with pending
claims or completed imports in the profile. When both groups have records
it warns as follows.

> Downgrading discards import records for ced_light, panel_modes, so imports can run again and overwrite explicit defaults or resets after an upgrade.

Each pending or completed marker is limited to 32 KiB in the encoded
store, including its key and indentation. The store limit is 2 MiB.
The longest settings key is 274 bytes, including the 255-byte desktop
file ID in `apps_startup.place.<desktop_id>`. The same byte limit applies
to source names and reset selectors. Group IDs follow the registry's
64-byte limit. Stored refusal codes and hints use at most 32 and 128 bytes
respectively. An oversized name or marker rejects the batch without
recording a result. A corrected import can retry.

Registry 10 → 11 introduces `state.imported.<group>`. Existing profiles have
no migration markers to rewrite. The format-4 reverse omits this
authority bookkeeping. Imported preference values still follow the ordinary
reverse checks.
An older settingsd supporting registry 10 refuses a registry 11 profile
before attempting backup recovery. The migration keeps the original registry
10 record for rollback.

Registry 7 → 8 makes absent `window.gaps` and the bottom, left and right
`shell.panels.<panel>.gap` keys Auto. Stored values equal to the previous
defaults (0 and false) migrate to absence; other explicit values remain.
After migration, explicit 0 and false are stored and override density.
Compact and comfortable resolve Auto to 0 / false; spacious resolves to
8 / true. The table lives in `libraries/settings/src/view/appearance.rs`.
Panel gaps use the effective window gap when positive, otherwise 8 logical
pixels. Top-panel keys retain their scene-owned retirement policy.

`libraries/settings/src/registry/transitions.rs` is the append-only transition
table beside the registry. Every registry version bump declares one transition
from the preceding version. For example, registry 2 → 3 declares
`window.decorations`, old `auto`, new `csd`, policy `Adopt`.

List default changes with their old and new JSON values and `Adopt` (absent
keys take the new default) or `Pin` (write the old default explicitly).
List removed values as key/old/new remaps and retired keys by name. Preserve
historical resolver support for removed enum names: an old interpretation must
still be computable before remapping. Test skipped versions, explicit values
and missing transitions. Do not rewrite `appearance.source` or embedded source
text. A pinned source can resolve differently when registry inputs change;
the receipt reports that change.

A Pin holds until a later step's default equals the pinned value; from then
on later steps' policies decide. Pin preserves the look at its step, not an
indefinite explicit preference: sparse stores cannot represent an explicit
value equal to its default. Each step drops such values before the next step,
without changing the look, and records `sparsified` with the key, dropped value
as `old`, and `new: null`. This applies to any explicit value, including remap
outputs. `appearance.source` is always exempt from this drop. For example,
auto→csd Pin, csd→auto Adopt, auto→ssd Pin records pinned, sparsified, pinned
and keeps the look auto throughout. A subsequent Adopt could change that look.
Only an effective-map change advances the applied `design_revision` counter;
every migration still advances the store revision and writes its receipt.

Remaps use exact `serde_json::Value` equality, including number representation
(`1` differs from `1.0`). Before adding a numeric remap, account for canonical
registry number forms explicitly; no numeric remaps are declared today.

Format 6 seals the registry version along with the original content fields.
Format 5 retains its original digest calculation and means registry 2.
Opening an older store verifies its content seal, reconstructs its old defaults
and verifies its effective seal, then applies each declared step in order.
Missing steps or unexplained interpretation changes refuse the migration.
The migration advances revisions, adds a sealed operation receipt, and writes
the byte-for-byte old store, migration report and new primary in that order
using synced atomic replacement. Reopening an interrupted migration is safe.
Format-4 import still verifies its own seal and migrates directly to the
current format and registry, retaining its existing evidence files.

For format 5 / registry 2, evidence files are
`desktop.format5.registry2.conf.mix` and
`desktop.format5.registry2.migration.mx`, beside `desktop.conf.mix`.
The report has schema, from/to registry and interpretation versions, source byte
digest, old content digest, entries and sources. An entry is, for example:

```json
{"from":2,"to":3,"code":"adopted","key":"window.decorations","old":"auto","new":"csd"}
```

Other entry codes are `pinned`, `replaced` and `retired` (the latter two reuse
the format-4 migration codes). Retired entries retain the dropped stored value
as `old`, with `new: null`. Explicit untouched choices produce no entries.
`sources` records `embedded_rewritten: false`, `appearance_rewritten: false`
and `resolution_changed`. This flag compares the final effective map after all
steps with the sealed stored map for format 6, or the recompiled historical
registry-default map for legacy inputs. The accepted receipt's operation id names the
registry interval and revision; its request digest hashes the exact encoded
sidecar bytes (the same `source_digest` algorithm used for kept bytes). The
report omits the final content digest to avoid a cycle through that receipt.

New binaries refuse a newer registry before considering backup restoration,
naming both stored and supported registry versions. Already shipped format-5
binaries report “accepted format 6 is newer than 5”. There is no automatic
registry downgrade. For rollback without a system snapshot, stop settingsd,
keep the migrated primary separately, and copy
`desktop.format5.registry2.conf.mix` to `desktop.conf.mix` in the profile
directory. Start the old binary: it reads the original format-5 seal. Do not
start the new binary for rollback; it will migrate the restored copy again.

Both `mixit install upgrade` and its dry run check the guest's highest stored
registry version against the release manifest before stopping the session.
A release that cannot read the store is refused, with `--force` too. If a guest has
a store and the manifest omits the registry version, the installer warns that
settingsd may refuse the store and gives the snapshot rollback command.
Restoring the older release with its matching settings takes the whole guest
back to the snapshot.

### Backup migration and repeated rollback copies

Registry migration verifies and migrates an intact older backup before replacing
the primary, just as format-4 import does. Recovery also migrates an older backup
before serving it; writes accept only the current format, registry and interpretation. Legacy
format-5 serialization always omits format-6 evidence fields, including on rebind.

The first primary input keeps `desktop.format5.registry2.conf.mix` permanently.
If a later migration has different input bytes, its copy is named
`desktop.format5.registry2.to3.<source_digest>.conf.mix`, with the same stem for
its `.migration.mx` report. This is deterministic from the registry interval and
input byte digest. The first backup input uses the separate name
`desktop.previous.format5.registry2.conf.mix`; different later backup inputs use
`desktop.previous.format5.registry2.to3.<source_digest>.conf.mix`. Backup migration
and recovery cannot replace the primary's rollback copy.
An older typed backup is likewise kept as `desktop.previous.format4.conf.mix`
(or its actual older format number), with different later inputs named
`desktop.previous.format4.to6.<source_digest>.conf.mix` before conversion.

For the original rollback, use the fixed primary name above. To undo a later
migration, select its report by source_digest and restore the matching digest-named
copy (or the fixed name when that migration reused the identical first input).
For recovery from a legacy backup, use the matching `desktop.previous` copy.
Always stop settingsd, preserve the current primary separately, copy the selected
kept file to `desktop.conf.mix`, and start the old binary. Kept store bytes are
never overwritten; an interrupted migration reuses its identical input copy.

## Format 6 interpretation evidence

Format 6 seals `registry_version`, `interpretation_revision` and the full
`effective_map` alongside the authored values. The interpretation revision is
owned by `design::INTERPRETATION_REVISION` and recorded in compiled provenance;
it is independent of the profile's applied `design_revision` counter. Bump it
when compiler semantics change. Fresh records and migrations write the current
compiler's map after verifying the old seal. Authority and mirror readers check
the stored map's digest as well as the content seal and re-derived interpretation.
A newer interpretation revision refuses with both revision numbers. An older
revision follows the declared design transitions before anything is published.
Compiled `DesignProvenance` is in-memory evidence without serde support; no
older compiled-provenance artifact is deserialised. Persisted design read
projections omit it. Format-5 mirror caches lack the new fields: they are kept
as refused cache evidence and rebuilt from the authority, not served or migrated.

## Design transitions

`libraries/design/src/transitions.rs` owns the shared declaration table. Every
step from 1 through `INTERPRETATION_REVISION` is required exactly once. No step
may name a future revision; each PR bumps at most one revision. This PR remains
at revision 1. Client revision gates are a separate prerequisite before any
revision-2 compiler ships.

Only `Add { map: "non_text", role: "window_border" }` and equivalent additions
to the `pairs` map are supported. For every context the path must be absent in
the old map. A present new value is recorded with before/after evidence; absence
on both sides is explicitly recorded as `inert`. Add over an existing role is
refused even if its value is unchanged. Context additions/removals and every
other serialised field difference are refused, with source identity, context
and field/role path. Remove and re-derivation require their own future contracts.
Distinct additions compose across skipped revisions; repeated paths are refused.

One planner upgrades the `(format, registry, interpretation)` tuple:

1. Verify the original content seal, lineage and stored-map digest without
   requiring today's interpretation.
2. Reconstruct the old registry defaults, compile those inputs with the current
   design compiler and compare its entire output with the sealed map.
3. Admit only the declared design additions; then apply registry transitions and
   resolve final inputs. Neither embedded nor custom source text is rewritten.
4. Check the final record, store/report encodings, snapshot, actual compact wire
   and expanded snapshot sizes before writing evidence.
5. Keep original bytes, keep the report, atomically replace primary, all synced.
   An intact older backup follows the same planner and persists its own receipt
   before the primary is replaced. Recovery persists backup migration first.
   A failed/ambiguous write stops startup; reopening establishes the outcome.

Design evidence filenames include the interpretation interval, for example
`desktop.format6.registry3.design1-2.conf.mix` and the matching `.migration.mx`.
Backup evidence uses `desktop.previous` instead of `desktop`. A mixed registry
and design upgrade keeps both the original registry stem and the separate design
stem. Different later inputs append `.to<target>.<source_digest>` to each stem;
both the kept bytes and report are write-once. Format copies use their own stems.
Rebind keeps evidence identified by input digest and interval before resealing
both outputs under the new binding. Backup recovery and dry-run use the same
planner. A supported old backup can recover corrupt primary data; an unsupported
primary never authorises automatic rollback. Mirrors are discarded/refetched
from the migrated authority, never migrated independently.

Receipts use reserved `design-`, `registry-` and `format-` namespaces. User apply
and validation reject these prefixes. Historical colliding ids are not removed
merely to allocate a new id: new internal ids gain a suffix on collision.
There is no provenance marker to distinguish historical user receipts with these
prefixes; they count as migration history and can be evicted by its limit.
Migration receipts are exempt from
the user receipt cap, including during later user writes. Format-4 migration
preserves any historical user receipt named `migrate-v2`.
The two ambiguous legacy ids `migrate-v2` and `downgrade-4` are conservatively
exempt from eviction too; this does not reserve those old ids for new requests.
New migration receipts have a separate limit of 32, retaining the newest across
design, registry and format operations. The migration allowance trims only these
reserved IDs, never ordinary user receipts or the two ambiguous legacy IDs.
Older migration evidence remains in immutable kept stores and sidecars. This
bounds snapshot overhead while keeping recent operation replay evidence.

Downgrade to format 4 instead enforces the target binary's total receipt cap
(`MAX_RECEIPTS`). It drops reserved-prefix migration receipts first, oldest first,
then the oldest remaining receipts if necessary. The two ambiguous legacy IDs
follow that latter rule because they may belong to historical users. Kept evidence
retains the full source history. The new `format-6-4` downgrade receipt is in
the same drop order: at the user boundary it can be dropped after older migration
receipts. The kept files remain the evidence even without an in-record downgrade
receipt. Both reverse and byte-preserving `--from-kept`
candidates are checked against that total cap, seal and effective interpretation
before staging; an incompatible kept candidate is refused unchanged.

If identical input bytes encounter a different report during a retry, the new
report uses `<stem>.report-<report_digest>.migration.mx`. The original report and
input remain write-once; the receipt still hashes the exact new report bytes.
Format-4 import applies the same rule to `migration.mx`: a different recomputed
report uses `migration.report-<report_digest>.mx`. This permits resume after an
older binary wrote a report containing `new_content_digest`. Old reports remain
opaque history; they are not deserialised as the current strict report type.
Rebind uses the same `desktop[.previous].format.registry.design...` stems and
keeps both registry and design copies for a combined upgrade.

## Client interpretation gates

Snapshots carry `interpretation_revision` in the full, compact and values wire
forms. Missing or zero revisions mean legacy evidence. Clients apply only an
exact match with their own compiler revision, independently of the profile's
applied `design_revision` counter. Older and newer snapshots are both refused
before resolution or activation. They never acquire a local map under the
authority's identity. A refusal retains the last validated presentation, or
the embedded local fallback when no validated presentation exists. It is a
terminal compatibility diagnostic, with no automatic fresh-read loop.

The presentation cache fingerprint includes the compiler revision alongside
the cache schema, package version and embedded source digest. Other revisions
are discarded and refetched; refused snapshots cannot be saved. A fallback
loaded from a validated cache remains local presentation, and the embedded
fallback is labelled `Embedded` with an `embedded-presentation` incarnation.
Neither establishes authority identity or is written back as authority state.
Mirrors continue to fetch the authority's migrated record and verify it with
the authority checks before serving it.

Before B2, shipped clients' strict snapshot DTOs reject the new wire field as
an unknown field. The native decoder returns that error; it does not panic.
A fresh read reports `invalid_snapshot`, stops automatic retries and retains
the last applied presentation or allows the embedded fallback. A topic decode
refusal follows the existing bounded recovery path; its fresh read terminates
with the same compatibility fault. These clients cannot consume the new wire,
so the revision-1 bridge gold must carry B2 clients on every desk before any
revision-2 gold. B2 clients decode future revisions and refuse them explicitly.

## Serialisation and historical evidence

Resolved roles are map entries. A new struct field anywhere in the sealed tree,
including `DesignReadProjection`, `ReadPair` or `ReadButton`, needs omission at
its default (`skip_serializing_if`) or a format bump. These strict DTOs reject
unknown fields. Adding fields unconditionally changes an old record's
re-serialised content digest before migration can run. #358's `content` inserts
into the existing pair map and obeys this rule.

`libraries/design/tests/fixtures/format6-revision1.conf.mix` was produced by the
unchanged PR A binary at `5143a626dd8da0eaca88e4260c13927adcb5199c`, by opening
the existing sealed-profile fixture with the native settingsd seed command.
Its SHA-256 is `112cb1d4aa25572912f2fd92e86364bbe2bd55894455f966b0ddaf8807cda799`.
This is fixture provenance, not a shipped gold SHA. The fixture verifies under
current types and supplies historical, non-default output for the test design.
Format-4/5 fixtures remain byte-immutable.

A declared transition cannot prove that the old map was correct under the old
compiler. It proves that the sealed bytes/map are intact and their differences
from current output have the declared shape. Correct derivation values still
require compiler tests and review.

## Legacy bridge and deployment

Per-class allowances can put more than `MAX_RECEIPTS` receipts in a store in
total. A pre-#365 binary then refuses it, or restores an older acceptable backup
and resets the incarnation. Rollback therefore means restoring the gold snapshot
together with its matching binary, never the binary alone.

Bridge release: **PR #361 revision-1 gold SHA pending**. Before any revision-2
gold, replace this marker and `store::BRIDGE_RELEASE` with PR A's actual shipped
gold SHA. A source commit is not proof of that deployment.

Once interpretation revision exceeds 1, legacy formats through 5 are fenced at
header parsing, before creating a lock, writing evidence or restoring backup.
The error names the format and bridge release. Open such a profile once with
that revision-1 bridge to produce format 6, then upgrade. Downgrade to format 4
has the same fence; a supplied older target binary's seed proof cannot enforce
the calling binary's fence.

Before shipping revision 2, demonstrate that every supported desk profile in the
private deployment inventory (all five profiles, including the fallback) has
been opened headlessly at format 6/revision 1 with PR A's gold, or enforce this
through a gold_ship precheck. Installing a binary alone does not open a profile.
Use `settingsd status --root /home/user/profile --instance example --profile
default --json` with the bridge binary to prove readiness without opening the
profile. It reports `binary` versions, `primary` and `backup` records (presence,
versions, identity, `content_check`, `can_open`, and any error), and a top-level
`verdict` based on the primary unless either record has an I/O error:

| Exit | Status result |
| --- | --- |
| 0 | ready |
| 1 | error: invocation, directory/record I/O, output or unknown verdict |
| 2 | needs_open (migration on open) |
| 3 | fenced (unsupported or invalid record, including a refused symlink) |
| 4 | missing primary in an existing accessible root |

Any record open/read I/O failure other than ELOOP reports `verdict: "error"`
in that record's section and makes the overall verdict `error` (exit 1).
This includes backup I/O failure beside a ready primary: both records must
be inspectable before the profile gets a definite verdict. ELOOP remains
`fenced`, because open refuses symlinked records too. A corrupt but readable
backup remains `fenced` in its section and does not override a ready primary.
Exit 2 is reserved for status's `needs_open`; usage errors now exit 1 for
every settingsd subcommand.
The root must exist: a nonexistent root is an access error (1), while an
existing root without a primary is `missing` (4). Help and version requests
exit 0 without inspecting a profile, unless writing help fails (exit 1);
a precheck must never pass `--help`,
`-h`, `--version` or `-V`. Legacy unsealed version fields are null.
A missing primary stays missing even with a valid backup. Each record's
`can_open` describes its contents independently, without writer availability or
recovery; an invalid primary is fenced rather than promising backup recovery.
Status's parse_record checks the supported interpretation revision before the
content check. For a supported interpretation it checks content before the
legacy bridge fence, so a content error can precede that fence. Stored::parse
parses the body before its legacy fence: a body parse error wins there. Open
gives header fences priority. These refusals remain `fenced` in status.
Status takes no lock and writes no files, evidence, receipts or migrations.
These are sequential observations, so stop writers for a stable bridge precheck.
Do not ship revision 2 until the separate client equality gates have landed.

Bridge release note: an explicit `window.decorations: "auto"` keeps its stored
value but now frames as CSD, following #361's default change. The registry
migration report cannot express this rendering change for an unchanged value.

When a verified primary has an older backup whose interpretation cannot be
migrated, open keeps the backup in place and copies its bytes and a refused
report into `desktop.previous.refused-<source-digest>.{conf.mix,migration.mx}`.
The report names the backup and the planning error; the verified primary serves.
Future-format backups remain in place silently. Evidence write failures still
refuse open, so an unsuccessful preservation is never reported as success.

The bridge gold must contain an authority binary which recognises revision-2
headers and refuses them before lock creation or backup recovery, while still
running interpretation 1. It must also contain clients which can decode the
revision field but refuse to apply or cache revision-2 snapshots, retaining
their last validated revision-1 snapshot or local fallback. This means shipping
PR A plus B1 and B2 at revision 1 before #356/#358 introduce revision 2.
An old-gold desk then refuses a revision-2 store directionally without restoring
an older backup; its clients retain safe local state. Shipping PR A alone does
not establish client wire-field compatibility. These are deployment prerequisites,
not implementation work in this PR.

Kept bytes equal the pre-migration primary byte-for-byte. Real rollback uses the
gold snapshot and old binary, losing settings changes made after that snapshot.
An upgraded binary re-migrating kept bytes is a forward-recovery test, not proof
of rollback under the old binary.
# Registry 4: shell page order

Registry 3 → 4 adds `shell.panels.top.pages` and
`shell.panels.bottom.pages`. Each absent key adopts `[]`; no stored choice is
rewritten. Migration records an `adopted` entry from null (previously absent)
to the empty declaration. The host appends unlisted live pages in its existing
admission order, so adoption does not move pages. The new top page-order key
is writable independently of the retired top control keys.
