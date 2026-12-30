# Shell panel modes

`shell.panel.mode {edge:"right", mode:"docked"}` changes a panel immediately.
Panels, launcher, topbar and other layer-shell scenes receive the independent
agent seat without an executable opt-in. App windows retain their sharing setting.
`shell.panel.state` reports `mode_owner` for each edge. An enabled settings
record with a writable mode owns the mode of its configured edge. Other modes
belong to the scene loader. Ownership is unknown until the first settings
snapshot. Historical top-panel records still provide layout inputs.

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

The confirming snapshot sets an absolute mode. A conflict refreshes authoritative
settings and restores the stored mode with a diagnostic.
After two seconds without an echo, the host refreshes settings to recover the queue.
Unfenced early requests wait for their owner. `expected_revision` rejects an
outdated intent and requires a settings snapshot.

The scene loader can adopt a starting table with `shell.panel.modes.adopt`.
For a seated edge it owns, viu sends explicit choices to the loader with
`scenes.edge.mode`, including the output, page, seat, host generation and
sequence. Each saved edge mode is shared across outputs. Without the adopt
exchange the choice remains live and pending.
The loader's registered Bus name must match viu's `SCENES_SERVICE` (normally
`scenes`). An empty edge applies live and
reports `EDGE_EMPTY`. `shell.panel.hide` conceals a transient reveal.
`shell.panel.mode {edge, mode:"hidden"}` keeps the edge in auto-hide mode.

### Transient panel holds

`shell.panel.hold {edge, output?, owner, held, page?}` reveals an edge while held and blocks conceal. The optional page overrides the effective page without changing selection or mode. The reply includes the panel snapshot and its row, with `held` and `hold_owner`; readiness is `visible && held`.

One owner holds an edge at a time. A different owner receives `PANEL_HELD` with `hold_owner`. Repeating the same hold is idempotent. Explicit mode commands on a held edge return `PANEL_HELD` with a hint such as `scenes.close {name: "quoin-settings"}` for a mounted popup.

A held popup closes with Escape while it has keyboard focus, or the command in the hint. The scene loader releases the hold with `held:false`. A pinned base page returns and a docked edge stays docked. An edge borrowed without a pinned base page hides on release. Popup restoration uses `intent:"restore"` to apply the mode live without writing it. Owner deregistration, output loss and host restart also drop holds. Holds require no settings revision fence.
