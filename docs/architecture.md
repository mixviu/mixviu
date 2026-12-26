# Direction and boundaries

## Agent input

viud keeps `seat0` unchanged and offers the independent `agent` Wayland seat
to shell layer surfaces and opted-in app executables. settingsd owns `agent_seat.default` (false),
`agent_seat.allow` (["viu"]) and `agent_seat.deny` ([]). Deny wins over allow,
then the global default applies. Names are executable basenames resolved from
the client's credentials and `/proc/<pid>/exe`, never app IDs or directories.
If the executable is unknown, `allows(None)` follows the global default.
Xwayland never receives the seat; in-process testkit clients always do.
The embedded defaults apply before the first settingsd snapshot.

App eligibility is fixed on the client's first registry fetch: **applies the next
time the app starts**. This avoids GTK3's conflicting first/last seat lookups
breaking Firefox tab and bookmark drags. `comp.windows.list` and the snapshot
report `agent_seat: true|false` per window. `comp.input.*` targeting a window
without it refuses `seat_unavailable` with the seat, window and setting to
change, including output hit tests. There is no fallback to `seat0`.
Window rows also expose the current grab and xdg resize flag in the
[interactive window state contract](docs/spec/bus/window-place.md#interactive-window-state).
Shell surfaces need no executable opt-in: once a client creates a layer role,
viud advertises the same agent Seat to it. App windows on that connection still
follow executable policy. Layer-rooted popups and subsurfaces inherit shell access.
The layer host binds each seat's devices, retaining separate focus, holds,
modifiers and repeat timers for them.

Both seats use the compositor's binding and hot-corner policy. Each has its own
pressed keys, repeats, corner dwell detector and corner button ownership over
the same configuration. Corner events include `seat: "human"|"agent"`.
Binding actions retain the invoking seat; pinning from a corner focuses the
panel on that seat. Agent input never substitutes the human seat handle.

Both seats resolve output edges through the same extent policy and teleport
geometry. Monitor-zone ownership is per seat, so an agent crossing cannot
change the human pointer's output or next crossing. Camera edge-panning is
currently disabled for both seats because the engine pins its camera to
identity; the active edge behaviour is monitor crossing or clamping.

prefs → Applications → Agent seat offers the global switch and per-executable
Allowed, Denied or Follow the default choices. Add a basename in the text field;
remove clears both list overrides. Refused drafts stay available for retry or
revert, and uncertain writes check their operation receipt before another apply.
Window records currently expose PID and app ID, but no executable basename, so
prefs lists configured entries and names added in this session only.

For direct Bus access, use settingsd's `settings.get`
with `{binding:{instance:"desktop",profile:"default"},view:"values"}`, then
`settings.apply` with that binding, the returned incarnation and revision as
`expected_incarnation` and `expected_revision`, a fresh `operation_id`, `reset:[]`, and e.g.
`changes:{"agent_seat.allow":["viu","example-app"]}`. Existing optimistic
revision checks apply. Remove an executable from deny before allowing it.

Headless tests have one policy injection:
`MIX_TEST_VIUD_AGENT_SEAT_ALLOW`, a comma-separated allow list (empty means
none). Only the headless backend reads it; the next settingsd snapshot replaces
it. Test support includes the probe/app basenames and its own executable. Real
sessions use settingsd only. In-process testkit tests need no override.

## What MixViu is

MixViu is an agent-first operating environment: a shell and scripting
language, a headless service host, a Wayland compositor and a widget toolkit,
all in one repository. People and AI agents use the same surfaces. One human
maintainer builds it with several AI agents. Application behaviour is written
in Mix. Rust holds the native foundations, and an application moves to Rust
only after a measured, diagnosed performance failure.

- **mix, the shell.** The login shell, REPL, script runner and manual, and
  the language for automation and application behaviour. Values are
  structured, not text streams, and external programs run by argv. mix does
  not interpret natural language. Agents do that, and they act by running Mix
  and calling Bus commands.
- **mixd, the headless host.** One multi-call binary: the Mix engine's
  service profile plus every headless personality. `mixd serve` runs Mix
  services as Bus citizens. It is built for servers and contains no display
  code.
- **viud, the compositor.** Only the compositor: scanout, rendering, input,
  capture, window and output authority (including global corner and edge
  triggers) and the `comp` Bus service. It contains no widget toolkit.
- **viu, the toolkit.** Widgets, scene rendering and the host for Mix
  behaviours. Scene documents describe composition and bindings; Mix
  behaviours make the decisions. The same widgets serve shell surfaces and
  ordinary application windows, as Wayland clients of viud.
- **The Bus, the beating heart.** Every boundary is the Bus, so monitored Bus
  activity is the very beating heart of a live system: watcher, caretaker and
  doctor agents read it, heal a broken system and improve it with more
  efficient Bus paths. Self-disclosure (the Bus history) is its first piece.

**How agents reach it.** There is one transport, the Bus (`owner.verb`
commands, routed by the node daemon). Each application exposes its actions as
data behind two commands, `<app>.actions` (list) and
`<app>.execute {id, params}`, with typed parameters. Menus, keybindings, the
CLI and agents all end in the same `execute`. MCP is an edge adapter for AI
clients, written in Mix. It exposes a few generic tools, never one tool per
action, and never bypasses the Bus. The wire rules are the
[Bus application contract](bus-contract.md).

**Boundaries.** The engines share only the Mix library and the Bus crate. No
engine links another, and every other boundary is the Bus.

**Direction, not yet built.** Agent-generated UI: an agent composes a scene
document from the existing widget catalogue, binds it only to declared
actions, and viu shows it as a clearly marked agent surface. Today agents
drive the UI through actions and by editing scene files.

## Quoin

Quoin is the shell made from the generic `viu --host` host (`engines/viu`),
viud's loader (`engines/viud/scripts/scenes.mix` and its `lib/` helpers), and
the furniture in `share/scenes/`. It is one set of scenes on a generic host;
a different shell can use the same host. The volume specimen at
`apps/volume-lab` is a lab app, not the shell. See
[the scene-document reference](scene-documents.md) for the current grammar,
loader contracts and limits.

Clicks on an engaged hot corner control its panel:

| Click | Action |
|---|---|
| Left, with any modifiers (including Shift) | Toggle Pin |
| Right, with any modifiers (including Shift) | Toggle Dock |
| Any other button | Nothing |

Shift+left toggles Pin; it no longer docks. There is no corner menu.
Corners map to panel edges: top-left → left, bottom-left → bottom,
bottom-right → right, top-right → top. `corner.clicked.v2` is the single
click authority; `corner.input` and legacy `corner.clicked` do not change
panel modes.

## Principles

Build useful application behaviour in Mix first, then measure representative
workloads. A particular application or compound widget may be rewritten in
Rust after diagnosed, repeatable performance failures and bounded remediation.
Density/complexity alone is not evidence for choosing Rust.

Existing native rendering/input facilities remain useful. Extending a runtime
does not justify moving arbitrary application policy behind a native command.

The intended engine split is:

- mix: shell, CLI and scripts.
- mixd: native host for server-side Mix work; split from mix later.
- viu: reusable widgets, scene rendering and Mix application behaviour hosting.
- viud: compositor authority, including global corner/edge triggers and the
  input, window and output responsibilities that require compositor ownership.

Scene documents describe composition/bindings; executable Mix behaviours own
application decisions. Viu serves shell surfaces and ordinary application
windows using the same widget implementations. Behaviours must keep UI input
and rendering responsive. The native Bus remains available to agents/services.

Start with the required runtime/widget slice and one useful Quoin surface.
Then exercise Dopus and Email with captured operations. A full registry, server
rewrite and complete engine extraction are not prerequisites.

Measure about 95% or better native Rust median performance on named equivalent
workloads. For reciprocal costs this means at most Rust/0.95; throughput means
at least 0.95*Rust. Keep memory, tails and startup separate. The development
target is at least halved representative edit-to-tested-usable time against
the existing gold path, with scoped Rust timings reported separately.

These are targets, not results from this source seed. Missing evidence stays
unknown. Benchmarks must include required workers and shared host costs.
Correctness and content-bearing visible-response receipts matter alongside
median timings. Do not infer app parity from a synthetic stage-cost proxy.

Reuse the published native facilities and wire contracts. Introduce no
parallel broker/transport. Preserve session/output independence and a working
reference/rollback while new desktop components are developed.
# Desktop and server kind

`desk-server` uses one node-owned `noded.service`; its single desktop session
is a local client with separate runtime and state. Plain `desk` nodes keep
their session broker. See [the kind and operations contract](desk-server.md).
