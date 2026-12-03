# Shell panels

## Panel modes

`shell.panel.mode {edge:"right", mode:"docked"}` changes a panel immediately.
Managed bottom, left and right modes persist through settingsd using the owning
record's ID, which can differ from the physical edge.

| Host mode | Stored `mode` | Stored `autohide` |
| --- | --- | --- |
| `pinned` | `overlay` | `false` |
| `docked` | `dock` | `false` |
| `hidden` | Preserve the stored `dock` or `overlay` | `true` |

Corner, chord and Bus mode changes share one paired transaction, fenced by the
applied snapshot's binding, incarnation and revision. Transient reveal and
conceal never write settings.

The confirming snapshot sets an absolute mode; it never repeats a toggle.
A refused or failed write restores the stored mode and records a diagnostic.
Bus callers can supply `expected_revision` to reject an outdated intent.

Top commands apply live and reply `persisted:false`, reason `TOP_MODE_NOT_PERSISTED`.
They log `top mode is not persisted` and send no settings transaction.
Unmanaged bottom, left or right mode commands return `PANEL_NOT_MANAGED`.
A legacy top record on another edge reaches settingsd's retirement fence:
the caller receives `retired_key` in the diagnostics and the live mode reverts.
