# Public Screen and Private Screen

Status: **draft**, 2026-12-07. This is a proposed Bus contract, before runner
or engine implementation. Registration does not make a command available.

## Terms and ownership

A **Public Screen** is *shared by agreement among the participants present,
never published*: a live desktop space in which humans and agents are visible
participants. Public does not mean broadcast, recorded or accessible remotely.
A **Private Screen** belongs to one participant, subject to the human-owner
exception for agents below. **Private is the default; public is by agreement.**
An owner opens a window onto the Public Screen and may withdraw it at any time.

A **participant** is a human or agent identified by an admitted Bus principal.
A **session** is one bounded, consented collaboration, with a persistent chip,
declared observations and grants. Its definition id identifies the lesson or
task; its runtime id identifies one attempt. A **grant** is revocable authority
for one principal to observe or act on named windows during that attempt.
A session file requests authority; it cannot confer it.

| Mode | Behaviour |
| --- | --- |
| **Guide** | One leads, the other does; either human or agent may lead. |
| **Pair** | Participants work on one shared task; concurrent input is allowed. |
| **Contest** | Rival attempts, including agent drafts judged by a human; results come from Bus state, never a participant's claim. |

The planned owner is `apps/pubscreen`, a new Mix citizen served with
`mix --serve`. OSD remains the drawing host. A shared Mix library supplies
step resolution (`pick`) and execution to the runner and tutorial tooling.
See [architecture](../../../architecture.md#what-mixviu-is),
[OSD](osd.md) and [widget rectangles](../../../widget-rectangles.md).

## Session data

Session files are strict Mix data, never code: no functions, expressions,
imports, shell commands or evaluated strings. Only the closed forms specified
here are interpreted. Unknown fields or forms are refused. Paths such as
`/home/user/sessions/examples.conf.mix` are local inputs, not subscriptions.

Required fields are `id` (unique nonempty definition name), `title` (display
text), `mode` (`"Guide"`, `"Pair"`, `"Contest"`), `participants` (unique local
roles with `id` and `kind`: `"human"` or `"agent"`), `requires` and nonempty
`steps`. Roles are bound to admitted principals at start, not trusted from the
file. `requires.apps` lists Bus services; `requires.widgets` lists `{app,id}`
anchors. Every required widget must resolve before starting, or start fails.

Each step has a unique `id`, `lead` (the role that acts), `point` (OSD items),
`say` (visible text), `expect`, `wrong` (predicate/message pairs), `hint`, and
`show_me`. Empty lists and `nil` disable optional assistance. `lead` identifies
who acts, not who authored the instruction. This example uses gallery state
and anchors; the session wrappers are proposed, not existing runner syntax:

```mix
{
  id: "show-examples",
  title: "Show the gallery examples",
  mode: "Guide",
  participants: [{id: "learner", kind: "human"}, {id: "guide", kind: "agent"}],
  requires: {apps: ["gallery"], widgets: [{app: "gallery", id: "motion-replay"}]},
  steps: [
    {
      id: "show", lead: "learner",
      point: [{scene: {kind: "caption", text: "Show the examples"},
               anchor: {widget: {app: "gallery", id: "motion-replay"}}, duration_ms: 3000}],
      say: {text: "Press {label}.", widget: {app: "gallery", id: "motion-replay"}},
      expect: {query: ["gallery", "gallery.state", {}],
               where: {path: ["motion_visible"], eq: true}, timeout: 60},
      wrong: [],
      hint: {idle_seconds: 10, say: "The button shows or hides the examples.",
             pointer: {inside_widget: {app: "gallery", id: "motion-replay"}}},
      show_me: {say: "I will show the gallery examples.", actor: "guide",
                actions: [{click: {app: "gallery", widget: "motion-replay"}}]}
    }
  ]
}
```

`say` is either literal text or `{text,widget}`: the sole placeholder `{label}`
is replaced with the fresh `<app>.widgets` label. Prompts naming a control
must use that label, never its id. A missing label refuses that prompt rather
than showing an internal id. The example therefore says “Show / hide
examples”, not “Replay”. Text is always shown; voice is off by default.

`point` contains OSD `scene`, `anchor` and a finite `duration_ms`; caption and
card use the [OSD contract](osd.md). The widget anchor is a runner form,
resolved to the returned window `{id,generation}` and window-local logical
rectangle, not passed verbatim to OSD. Cards must not cover the target or
pointer. Arrow, highlight and step kinds are reserved until their OSD contract
lands; refuse unavailable kinds rather than pretend to draw them. Highlights
must be click-through. Annotations carry their participant's assigned colour.

Every agent action re-reads relevant state and widget geometry immediately
before acting. If `expect` already holds, advance without acting. A hidden,
disabled, missing or stale target is never clicked using cached coordinates.
The human may have changed what a toggle means: a successful input reply alone
never proves the outcome. Resolution and execution are limited to granted
targets; creation-sensitive operations may act only on resources created
during the session, generalising the tutorial pre-existing-tab guard.

`show_me.actions` is a finite list of widget clicks or semantic calls in
`[service, command, args]` form. Calls must resolve through the target app's
declared actions/execute contract and remain within its grant. A data-only
`pick` value has `{pick:{app,cmd,args,path}}`, querying an authorised read-only
command and selecting a literal path; it never evaluates code. No arbitrary
command execution or implicit keyboard authority follows from a file.

## Checking outcomes

`expect` accepts exactly one source plus `where` and `timeout`. `timeout` is
an integer number of active seconds, 1..600, required for every check. Expiry
pauses the step with result `timeout`; it never invokes `show_me`. Pausing
stops the active clock, observations and agent actions until explicit human
continuation through the chip. Stop remains available while paused.

The three source forms are:

```mix
{query: ["gallery", "gallery.state", {}],
 where: {path: ["motion_visible"], eq: true}, timeout: 60}

{topic: "example.document.saved",
 where: {path: ["document_id"], eq: "session-document"}, timeout: 60}

{history: ["example", "example.history", {limit: 20}],
 where: {any: {path: ["rows"], where: {path: ["action"], eq: "save"}}}, timeout: 60}
```

The latter two illustrate app-defined semantic contracts, not new commands
promised by this spec. History queries must be scoped to the session's granted
resources and a session-start cursor; pre-session or another attempt's events
cannot pass a step. Replies are tested in memory and matched payloads discarded.

The closed `where` grammar is `{path:[...], eq:literal}`, numeric comparisons
with exactly one of `lt`, `lte`, `gt`, `gte`, `{all:[predicate,...]}`,
`{any_of:[predicate,...]}`, `{not:predicate}`, or
`{any:{path:[...], where:predicate}}` for rows of an array. Paths contain literal
map keys or nonnegative array indices; `[]` selects the whole value. Missing
paths and type mismatches do not match, including under `not`. Predicates
contain no executable Mix, regex code, pixel tests or participant claims.

Checks are **level-triggered**: evaluate when the step starts and after every
declared event. Subscribe before the initial query to avoid losing a change;
coalesce bursts and query fresh state. A semantic topic match is latched for
the attempt and rechecked at step entry, so an already-completed or advanced
step passes. Topic-only steps require replayable semantic events or app
history to seed that latch; refuse a source with no initial-state/replay path.
Do not treat absence of an event as failure. If the app cannot expose the
needed state, fix the app rather than widen the predicate language.

`wrong` is a list of `{when:check, say:text}` with the same bounded grammar.
Check success first; say “wrong” only when a listed wrong predicate matches.
Otherwise stay silent. A hint is shown at most once per step, after its
declared idle interval. Pointer information may only test “inside widget rect
X” to time a hint or keep a card clear; it is never a pass or wrong condition
and is never logged. No raw keys are observed or accepted in predicates.
Outside Contest there are no scores, red feedback, streaks or badges.

Subscribe only to topics named in the session file and only while running.
On lost focus, pause quietly; never resume automatically. Explicit continuation
revalidates grants, state and targets before any further input.

## Participants, consent and grants

The compositor assigns each participant a colour and label, never self-chosen
and never amber. Each has a visible labelled cursor; no invisible actors are
allowed. Real Bus admission/principals are a hard dependency: self-declared
citizen names or participant fields are not sufficient identity.

Only a local principal may request a start. An agent gets input only in a
session the human started or explicitly accepted. No session starts itself.
The desktop may offer once on first run; an agent may offer only in response
to a question the user just asked. There is no struggle detection.

The acceptance UI binds roles, lists named windows with generations, permitted
observations and actions, and separately requests keyboard authority. Grants
are scoped to those windows, never a whole output or newly matching window.
Agent input uses only `seat: "agent"`, never the human seat. Windows without
agent-seat opt-in refuse `seat_unavailable`; there is no fallback. No grant
covers credential fields or the lock screen. Withdrawal or replacement of a
window revokes its authority before further input.

Guide and Contest default to turn-taking; Pair permits concurrent input.
Human input in a window where an agent is working pauses that agent
immediately and releases its held input: the human never waits for it.
Continuation is explicit, with a fresh state check. The prototype's automatic
idle resumption is not the contract.

`show_me` requires an explicit human click for that step, says what it will
do first, and runs only its declared actions against the same `expect`.
Never invoke it on timeout or for destructive, sending or credential steps.
Such steps have `show_me:nil` and remain human-only.

## Chip, Stop and lifetime

A persistent chip shows every participant with assigned label and colour,
the mode, current step, whose turn it is (or concurrent Pair), paused state
and Stop. OSD takes no keyboard focus, so Stop must also be available through
a compositor key independent of clients. The exact key binding is compositor
configuration, not a session-file choice.

One Stop ends the whole session: cancel pending actions, revoke every grant,
release agent holds (`clear_agent` is an existing engine primitive), unsubscribe,
discard transient observations and remove session OSD. Remove the chip only
after that teardown. The invariant is: **when the chip is gone, nothing is
watching and nothing but you is acting**. This refers to session observation
and action; the chip cannot be hidden while either continues. Completion and
runner failure must perform the same teardown. Engine-side grant expiry must
make the invariant hold even if the runner crashes.

OSD items outlive their owner: this was verified with an item still listed
after its owner exited. Every session item, including the chip, therefore
carries a finite, renewed `duration_ms` lease, even while its content is
unchanged. Use `osd.update` to renew an existing item; `osd.show` refuses an
existing id. After expiry or exit, wait for removal and show afresh. Coordinate
grant expiry with the chip lease so authority cannot outlive visible presence.

## Logging

Human records contain exactly: session id, step id, seconds, hints, show-me
used, result. `seconds` is elapsed active time, `hints` the number shown,
`show_me_used` a boolean, and `result` one of `passed`, `skipped`, `timeout`,
`stopped`, `failed`. Never record human keys, typed text, pointer traces,
window titles, paths, frames or matched payloads.

Every agent action is recorded in full: command (including complete args),
target, time and admitted principal. This includes semantic actions and
agent-seat input, attempted or refused. The record is the agent's
accountability trail, not a human-input transcript; protected human data must
never enter an agent action in the first place. Outcomes and agent records
stay local to the desk and never cross the mesh. The local human owner can
read and delete them with `pubscreen.history` and `pubscreen.forget`.

## Private Screen

A Private Screen has exactly one owner. A human's Private Screen admits no
agent seat, is excluded from capture and recording, exposes no widget rects
or history to others, and admits no other citizen's OSD over it. Banking,
credentials and other secure work belong here. The compositor draws its
private mark; no client can supply or imitate that authority. The private
mark and amber are mutually exclusive on any window.

An agent's Private Screen holds drafts unseen by other agents. It presents
chosen results onto the Public Screen by agreement. The desk's human owner
may always look in: agents have privacy from each other, never from the human.
Demo and changelog recordings take only Public Screens.

**These protections do not exist yet.** Capture exclusion, per-window private
seat refusal and the compositor private mark all need new viud engine work.
Today's executable-level agent-seat opt-in is not per-window privacy. Widget
and history disclosure filters and suppression of other citizens' OSD also
need enforcement. Visible participant cursors, the Stop key, admitted
principals and crash-safe grant/chip coupling are prerequisites for a real
session, not guarantees supplied by this document. No privacy claim may be
made on the strength of this draft or a runner-only implementation.

## Bus commands

All commands below belong to `pubscreen`, version `0.1.0`, status `draft`.
`?` means optional. Calls and replies are Mix data. Unknown arguments fail
before mutation. Successful replies use rc 0; refusals use rc 10 with
`{error_code,message}`. Queries do not grant observation rights. Access is
local-only; history/forget require the desk's human owner. Other commands
require the session's authorised local principal; acceptance, skip and
show-me require a direct human gesture, not a claimed body flag.

| Command | Args | Reply at rc 0 |
| --- | --- | --- |
| `pubscreen.start` | `{file, bindings}` or `{offer, accept:true}` | `{session, state:"awaiting_acceptance"}` for an offer, or `{session,state:"running"}` after human start/acceptance |
| `pubscreen.stop` | `{session}` | `{session,state:"stopped"}` after teardown; idempotent for a known ended session |
| `pubscreen.status` | `{session}` | `{session,definition,mode,state,step,turn,participants,grants}`; ended sessions have empty grants |
| `pubscreen.list` | `{}` | `{sessions:[{session,definition,mode,state}]}` for active/paused/offered attempts |
| `pubscreen.history` | `{session?,limit?,cursor?}` | `{rows:[...],next_cursor}`; default limit 50, integer 1..200, opaque cursor or `nil` at end |
| `pubscreen.forget` | `{session}` or `{all:true}` | `{forgotten}` (number of deleted records); refuse active attempts |
| `pubscreen.skip` | `{session,step}` | `{session,step,result:"skipped",next_step}`; `next_step:nil` on completion |
| `pubscreen.show_me` | `{session,step}` | `{session,step,state:"demonstrating"}`; final outcome is checked through `expect` and reported by status/history |

`file` is an absolute local path parsed as strict data. `bindings` maps every
role to an admitted principal, for example
`{learner:"local:human",guide:"local:assistant"}` (illustrative principals).
An agent start creates an inert offer: no watches, actions or grants before
human acceptance. Human start may open the same consent UI before entering
`running`. `offer` is the returned attempt id. A second active attempt is
refused with `SESSION_BUSY`. Pause/continue is a human chip control; no Bus
caller may synthesise that consent. Ended attempts remain queryable until
forgotten. A stale `step` argument cannot act on the next step.

For example, a proposed request/reply pair:

```mix
{session: "attempt-1", step: "show"}
{session: "attempt-1", step: "show", state: "demonstrating"}
```

History rows distinguish the two record types without adding human telemetry:

```mix
{rows: [
  {kind: "human", value: {session: "attempt-1", step: "show", seconds: 14,
                          hints: 1, show_me_used: false, result: "passed"}},
  {kind: "agent", value: {command: {name: "comp.input.button", args: {seat: "agent", button: 272}},
                          target: {id: 7, generation: 2}, time: "2026-12-07T06:00:00Z",
                          principal: "local:assistant"}}
], next_cursor: nil}
```

The agent row illustrates the envelope, not a complete executable click.
Actions are logged with their actual complete command body.

Common refusals are `INVALID_ARGS`, `INVALID_SESSION` (malformed strict data,
predicate or unbounded timeout), `NOT_FOUND`, `UNAUTHENTICATED`, `NOT_LOCAL`,
`NOT_AUTHORISED`, `CONSENT_REQUIRED`, `SESSION_BUSY`, `MISSING_APP`,
`MISSING_WIDGET`, `MISSING_LABEL`, `UNSUPPORTED_KIND`, `UNSUPPORTED_EXPECT`,
`WINDOW_NOT_FOUND`, `STALE_GENERATION`, `PRIVATE_SCREEN`, `GRANT_REQUIRED`,
`KEYBOARD_GRANT_REQUIRED`, `INVALID_STATE`, `STALE_STEP`, `SHOW_ME_UNAVAILABLE`,
`UNSAFE_ACTION`, `SESSION_ACTIVE` (forget) and `COMP_UNAVAILABLE`.
Agent-seat refusal retains the engine's `seat_unavailable` code. A start
failure leaves no grants, watches or OSD; a mid-session loss pauses safely or
stops, never silently widens scope.

The command registry uses `schema:"none"` for these dynamic Mix contracts,
as for OSD: no Rust request deserialiser, not an absence of arguments.

## Self-testing

Every Guide session must run headless in the gate, driving its own `show_me`
against its own `expect`s through the native Bus and agent seat. Fixtures
create session-owned resources and use explicit test consent, never the live
desktop. A pass requires observed semantic outcomes, not successful input
delivery. Steps that intentionally forbid `show_me` need safe fixture-provided
human outcomes; they must not weaken that prohibition in a live session.
Check initial/already-satisfied state, missing anchors, wrong predicates,
yield, Stop and expiry as well as the normal path. The runner and gate do not
exist yet; this is a requirement for their implementation.

## Prior art

[Apple Guide (1994)](https://savagetaylor.com/TIL/TIL15936.pdf), introduced with System 7.5, is the ancestor: instructions and coach marks on the real interface.
The proposed combination adds semantic verification on the shared Bus, app-reported widget anchors, testable session data, visible accountable agents and compositor-enforced Private Screens.
