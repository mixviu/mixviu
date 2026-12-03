# Shell panels

## Panel modes

`shell.panel.mode {edge:"right", mode:"docked"}` changes a panel immediately.
The host persists managed bottom, left and right edge modes through settingsd,
using the ID of the enabled settings record that owns the edge. Record IDs
need not match physical edges.

| Host mode | Stored `mode` | Stored `autohide` |
| --- | --- | --- |
| `pinned` | `overlay` | `false` |
| `docked` | `dock` | `false` |
| `hidden` | Preserve the stored `dock` or `overlay` | `true` |

Both keys change in one transaction fenced by the applied snapshot's binding,
incarnation and revision. Corner pin/dock toggles, chord mode changes and Bus
panel commands share this write path whenever they change the persistent mode.
Transient reveal and conceal do not write settings.

The confirming snapshot sets an absolute mode; it never repeats a toggle.
A refused or failed write restores the stored mode and records a diagnostic.
Bus callers can supply `expected_revision` to reject an outdated intent.

Top mode changes remain local and log `top mode is not persisted`; the retired
top settings record remains unchanged. Disabled records own no edge, so
unmanaged edge modes remain local and log a diagnostic as well.
