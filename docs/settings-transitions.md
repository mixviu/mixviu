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

New binaries refuse a newer registry before considering backup restoration,
naming both stored and supported registry versions. Already shipped format-5
binaries report “accepted format 6 is newer than 5”. There is no automatic
registry downgrade. For rollback without a system snapshot, stop settingsd,
keep the migrated primary separately, and copy
`desktop.format5.registry2.conf.mix` to `desktop.conf.mix` in the profile
directory. Start the old binary: it reads the original format-5 seal. Do not
start the new binary for rollback; it will migrate the restored copy again.

## Format 6 interpretation evidence

Format 6 seals `registry_version`, `interpretation_revision` and the full
`effective_map` alongside the authored values. The interpretation revision is
owned by `design::INTERPRETATION_REVISION` and recorded in compiled provenance;
it is independent of the profile's applied `design_revision` counter. Bump it
when compiler semantics change. Fresh records and migrations write the current
compiler's map after verifying the old seal. Authority and mirror readers check
the stored map's digest as well as the content seal and re-derived interpretation.
A different interpretation revision refuses with both revision numbers.
Design transitions and historical design recomputation follow separately.
