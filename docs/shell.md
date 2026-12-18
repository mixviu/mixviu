# Shell panel modes

`shell.panel.mode {edge:"right", mode:"docked"}` changes a panel immediately.
Panels, launcher, topbar and other layer-shell scenes receive the independent
agent seat without an executable opt-in. App windows retain their sharing setting.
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

The shipped topbar behaviour restores its visible default once per output and
host generation, after its page is seated. Host restart therefore brings the
bar back without provisioning or a settings write. A manual hide within that
host lifetime is retained; other top-edge scenes do not inherit this policy.
An edge whose record is disabled belongs to Quoin's own model: its mode commands
also apply live and reply `persisted:false`, reason `PANEL_NOT_MANAGED`, with no
settings transaction. The scenes loader relies on this to pin an edge for a popup.
A legacy top record on another edge reaches settingsd's retirement fence:
the caller receives `retired_key` in the diagnostics and the live mode reverts.

### Transient panel holds

`shell.panel.hold {edge, output?, owner, held, page?}` reveals an edge while held and blocks conceal. The optional page overrides the effective page without changing selection or mode. The reply includes the panel snapshot and its row, with `held` and `hold_owner`; readiness is `visible && held`.

One owner holds an edge at a time. A different owner receives `PANEL_HELD` with `hold_owner`. Repeating the same hold is idempotent. A `shell.panel.mode` request on a held edge returns `PANEL_HELD` with a `hint` such as `scenes.close {name: "quoin-settings"}` for a mounted popup.

A held popup closes with its × button, Escape while it has keyboard focus, or the command in the hint. The scene loader releases the hold with `held:false`. A held page borrows visibility and leaves a docked edge docked. Other edges hide on release without writing settings. Owner deregistration, output loss and host restart also drop holds. Holds require no settings revision fence.
