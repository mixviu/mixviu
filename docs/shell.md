# Shell panel modes

`shell.panel.mode {edge:"right", mode:"docked"}` changes a panel immediately.
Managed bottom, left and right modes persist through settingsd under their owning record's ID.

| Host mode | Stored `mode` | Stored `autohide` |
| --- | --- | --- |
| `pinned` | `overlay` | `false` |
| `docked` | `dock` | `false` |
| `hidden` | Preserve the stored `dock` or `overlay` | `true` |

Corner, chord and Bus mode changes share one paired transaction, fenced by the
applied snapshot's binding, incarnation and revision. Transient reveal and
conceal never write settings.

Each settings binding has one write in flight until its acknowledged revision
is adopted from settingsd. Later intents coalesce to the latest mode per record;
their panels keep showing that intent while older echoes arrive. Multiple records
submit together from the newly adopted revision.

The confirming snapshot sets an absolute mode; it never repeats a toggle.
A conflict refreshes authoritative settings, drops refused intents and restores
the stored mode with a diagnostic. An unmanaged input keeps its live mode.
After two seconds without an echo, the host refreshes settings to recover the queue.
Bus callers can supply `expected_revision` to reject an outdated intent.

Top commands apply live and reply `persisted:false`, reason `TOP_MODE_NOT_PERSISTED`.
They log `top mode is not persisted` and send no settings transaction.
An edge whose record is disabled belongs to Quoin's own model: its mode commands
also apply live and reply `persisted:false`, reason `PANEL_NOT_MANAGED`, with no
settings transaction. The scenes loader relies on this to pin an edge for a popup.
A legacy top record on another edge reaches settingsd's retirement fence:
the caller receives `retired_key` in the diagnostics and the live mode reverts.
