# Registry data migration and integrity rules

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
The report has schema, from/to registry versions, source byte digest, old/new
content digests, entries and sources. An entry is, for example:

```json
{"from":2,"to":3,"code":"adopted","key":"window.decorations","old":"auto","new":"csd"}
```

Other entry codes are `pinned`, `replaced` and `retired` (the latter two reuse
the format-4 migration codes). Retired entries retain the dropped stored value
as `old`, with `new: null`. Explicit untouched choices produce no entries.
`sources` records `embedded_rewritten: false`, `appearance_rewritten: false`
and `resolution_changed`. The accepted receipt's operation id names the
registry interval and revision; its request digest identifies the kept bytes.
`resolution_changed` compares the entire effective map, including framing
requests; it is not limited to source compilation or source-text changes.

New binaries refuse a newer registry before considering backup restoration,
naming both stored and supported registry versions. Already shipped format-5
binaries report “accepted format 6 is newer than 5”. There is no automatic
registry downgrade. For rollback without a system snapshot, stop settingsd,
keep the migrated primary separately, and copy
`desktop.format5.registry2.conf.mix` to `desktop.conf.mix` in the profile
directory. Start the old binary: it reads the original format-5 seal. Do not
start the new binary for rollback; it will migrate the restored copy again.

### Backup migration and repeated rollback copies

Registry migration verifies and migrates an intact older backup before replacing
the primary, just as format-4 import does. Recovery also migrates an older backup
before serving it; writes accept only the current format and registry. Legacy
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
A different interpretation revision refuses with both revision numbers.
Format 5 never stored an interpretation revision: a diagnostic showing stored
revision 0 for that legacy format means unknown metadata, not a compiler release.
Design transitions and historical design recomputation follow separately.
Compiled `DesignProvenance` is in-memory evidence without serde support; no
older compiled-provenance artifact is deserialised. Persisted design read
projections omit it. Format-5 mirror caches lack the new fields: they are kept
as refused cache evidence and rebuilt from the authority, not served or migrated.
