# comp caller audit

`comp.rules.list {}` is a read query for the effective
[`windows.rules` setting](../engines/viud/README.md#window-management).
It returns `{rules, skipped}`. Valid rules retain their settings order
and workspace expressions. Skipped entries report a zero-based `index`,
`app_id` when available, the invalid `field`, a `reason` and a corrective `hint`.
A second rule for one `app_id` is listed as skipped. Until the first settings
snapshot arrives the query refuses with `rules_not_loaded`. It takes no
arguments: an invalid request names the unsupported `field` and returns a
`hint` with the working call.

Window motion extends `comp.motion.run`; one call still targets one window
and waits for completion. Existing `to:{x?,y?,w?,h?}`, `duration_ms` and
`curve` calls remain valid. Geometry uses global logical coordinates and
configures client size; visual tracks change composition only.

```json
{"targets":[{"window":{"id":7,"generation":3,"preset":"pop","duration_ms":300}}]}
```

Instead of `preset`, send `tracks` (one to four unique properties):

```json
{"targets":[{"window":{"id":7,"generation":3,"duration_ms":300,"tracks":[{"property":"opacity","keyframes":[{"offset":0,"value":0,"easing":{"kind":"ease_out"}},{"offset":1,"value":1}]}]}}]}
```

Supported properties are `opacity`, uniform `scale`, `tx` and `ty` (logical
translation). Scale uses the anchor set by `comp.window.place`. Keyframes
use the shared motion library schema: strictly increasing offsets with
endpoints 0 and 1, finite values, and optional easing (CSS `ease` by default).
Easing objects include named CSS kinds, `bezier:{x1,y1,x2,y2}` represented
as `{"kind":"bezier","x1":0.2,"y1":0.8,"x2":0.2,"y2":1}`,
`{"kind":"steps","n":4,"start":false}` and
`{"kind":"spring","stiffness":100,"damping":10,"mass":1,"velocity":0}`.
Legacy curve names and four-number bezier arrays remain accepted; `curve`
can also use these easing objects. On visual tracks it overrides every
keyframe's easing. `min-jerk` remains geometry/pointer-only.

The existing shared long-command pool admits up to 64 outstanding calls,
allowing 32 simultaneous window runs with room for retargets and other waits.
Ordinary reads and controls retain their separate admission pool. Saturation
still returns `busy`.

Tracks and preset are mutually exclusive; `to` may accompany either. The
shared preset table is projected onto supported properties: `zoom` draws
scale and opacity without its blur. A preset with no supported properties
is refused. Rotation and nonuniform scale are outside this contract.
Explicit unsupported tracks are refused. Durations remain 0–10000 ms,
default 400 ms; keyframes are capped at 64 per property. End values persist.
Sampled opacity clamps to 0–1, scale to 0–64 and translation to signed
32-bit logical bounds, including spring or bezier overshoot.

A replacement run on the same id/generation settles the first reply with
`{"version":1,"status":"superseded"}`. It starts at sampled geometry and
visual state; visual retargeting uses the shared library's linear retarget
helper for position continuity. First-run entrance keyframes do not restart
on retarget. Successful terminal replies retain `status:"completed"`.

Properties omitted by a replacement continue linearly from their current sample
to their original endpoint over their original remaining time. Requested
properties use the replacement duration; completed properties hold while any
continuation finishes. The reply waits for the latest of those deadlines.
Cancellation holds the last presented sample and removes the tracks, without
applying their endpoints. Later placement updates take effect normally.
Placement accepts scale zero or 1e-6–64; animated factors below 1e-6 suppress
positional input, including retained grabs.

Optional lifecycle transitions are configured in `preferences.json`, for
example:

```json
{"window_motion":{"map":{"preset":"pop","duration_ms":300},"unmap":{"preset":"fade","duration_ms":300},"minimise":{"preset":"fade","duration_ms":200},"restore":{"preset":"pop","duration_ms":200},"workspace":{"preset":"fade","duration_ms":200}}}
```

Every event defaults to disabled; omit or set its entry to null. An exit
plays the preset in reverse. Unmapping removes the client and its input
target immediately; the compositor retains a separate image only until the
exit finishes. No client destruction or configure waits for that image.
Completed entrances release their tracks. Explicit `visible:false` suppresses
pixels immediately and never starts an exit. Workspace switches cancel older
close/minimise images; workspace animation is a destination entrance, without
carrying source-workspace pixels into the destination.

Frame preparation samples geometry and visual tracks at one target
presentation timestamp. KMS uses its next-vblank estimate; headless and
nested software presentation use the scene's monotonic timestamp. Actual KMS
completion feedback can arrive later and cannot retroactively change pixels.
The recorder captures those composed pixels, rather than resampling motion
on its own 30 Hz clock. A quiet output produces repeats without rendering or
reading pixels; motion wakeups exist only while a run is active.

`comp.callers` is a read-only Bus command with no required arguments, roles or
grants. Capture admission is enforced; other classes remain observed. Existing
argument validation and capacity limits still apply.

The recipient prefers the existing verified Unix native-session profile. One
profile ping is added per connect/reconnect, with no identity RPC per call.
TCP remains the default for other services. When the native endpoint is
missing, comp uses TCP and warns that its recipient is unprotected. Native
verification failures are not silently treated as verified connections.

The reply contains `mode: observe`, current `protected_recipient`, saturating
`total` and `legacy` counters, counts by class and known command, and `recent`:
the latest 128 calls. Each recent entry has a sequence number, command, class,
connection generation, recipient protection status and caller. The caller is
either `legacy/no principal` or a summary of broker-attested assurance, uid,
pid, optional session role and registered name. The name remains self-selected
and is not an application authorisation claim. No arguments, screen pixels,
keys, full headers, grants or session identifiers are retained.

The five classes are `read`, `window`, `input`, `capture` and `debug`.
`capture.frame`, `record.start`, `record.marker` and `record.stop` are `capture`;
`record.status` is `read`; `debug.set` is `debug`; single input operations
and input sequences are `input`. The catalogue explicitly classifies every
command. Discovery, truth and unknown commands share an additional `other`
audit bucket. Unknown command names share one bounded counter bucket. Topic
fan-out is excluded. The audit query counts itself. Counters survive broker
reconnects while the comp worker lives, and reset when it restarts.

Principals come from the verified delivery, never by trusting incoming header
text. TCP has no principal even if a client supplies a principal header. Every
reconnect negotiates and registers afresh; queued deliveries retain only their
own connection context. No term identity or session allocation is used.

Step 2 adds roles rooted in the desk launcher and time-limited, revocable agent
grants, after independent design review. Screen capture will need a grant.
Step 3 migrates legitimate callers before enforcing role/grant requirements on
privileged classes. Read-only commands stay open. Input must be refused while
locked; that policy is future work, not enforcement claimed by step 1. Remote
comp authority waits for mesh authentication.

Screen recording uses the following Bus methods. Takes have no overlay or
interactive keepalive prompt. Window targets use offscreen rendering and exclude
other windows and compositor overlays. Multiple windows are arranged left to
right on a fixed canvas.

For an output-sized allowlisted take use
`target:{output:"headless-0",windows:[{id:7,generation:3}]}` with optional
`output_generation`. The explicit output distinguishes it from the existing
`target:{windows:[...]}` stitched canvas. Start requires 1–16 live targets;
duplicates are collapsed. The default means backdrop plus the listed windows.
Only those windows, their popup/subsurface trees,
the wallpaper and the optional cursor enter a separate offscreen picture.
The wallpaper is the `backdrop` namespace's Background layer surface tree;
other layer surfaces (including other Background namespaces), layer popups,
unlisted bottom-band windows, drag icons, notifications and OSD are excluded.
Namespace identifies scene routing, not authenticated peer authority.
Client cursor artwork, named shapes and hidden state are honoured only while
pointer focus belongs to a listed window's surface tree (including its popups
and subsurfaces) in the recorded view, and the state was set during that same
pointer enter epoch. A focus change uses the default until the newly focused
listed surface sets its cursor; leaving and returning cannot revive old state.
A cursor surface must also belong to the focused surface's client.
Otherwise the compositor default image
is drawn, including over another window of the same client and over compositor
forced cursor affordances. During a drag the take always uses the default,
even over a listed drop target: source cursor state and drag icons are never
included. An unknown cursor output draws no cursor, as does a cursor belonging
to another output.
The live screen is unchanged, including windows covering listed content.

Start refuses a window outside the target view as `window_not_on_output`,
with `id`, `generation` and `output`. viud maps windows onto every protocol
output, so this fence uses the output camera/view intersection, plus explicit
fullscreen/constrained output selection, rather than `wl_surface.enter`.
The renderer rechecks the same fence.

A listed window closing or changing generation removes it from the active
set and queues one `window_gone` marker with `data:{id,generation}`. Membership
is by identity, independent of the current view, camera, world or window position.
Leaving the view queues `window_left`; returning queues `window_returned`, both
with `data:{id,generation}`. Neither removes membership: returning windows draw again.
The take
continues, including when the set becomes empty; the canvas stays output-sized
through listed-window moves and resizes. Status reconciles membership before answering. A successful stop includes all
these markers, admitted after an image evaluated with the removed window
excluded; no later frame shows a gone window. Visibility and lock markers are
also admitted after the first image evaluated with the new state; that image
precedes its marker. Marker admission is retried under queue pressure; inability to admit
one within the bounded stop drain fails publication instead of silently losing
it. Existing single-window and stitched targets still fail when a target goes
away or changes dimensions. Status includes `windows:[{id,generation}]` for
the active listed set (an empty array for other targets or idle).
New windows are excluded. There is no `comp.record.windows` mutation command
in this version; restart the take to change its allowlist.

While session-locked, a listed take captures an opaque black blank only: no
backdrop, windows, lock surfaces or cursor, and no listed window frame callbacks.
Recording continues, with quiet locked ticks repeating the blank. `locked` and
`unlocked` markers (null data) record sampled lock transitions. Unlock restores
the current backdrop and visible listed windows without changing membership.

Filtered takes carry an explicit internal take ID, independent of file paths,
and force a real first image and a fresh image after observed scene transitions.
An unchanged-scene answer without a raw consumer fails explicitly.
Filtered takes track damage on their own composed elements. Changes solely in
unlisted content cause no readback; unchanged pictures use scheduled repeats.

| Action | Parameters | Reply |
|---|---|---|
| `comp.record.start` | `request_id`, `target:{output?,output_generation?,window?:{id,generation},region?:{x,y,width,height}}` or `target:{windows:[{id,generation}]}` or `target:{output,output_generation?,windows:[{id,generation}]}`, absolute `.vfl` directory `path`, `fps?` (30; 1–60), `cursor?` (true), `encoder?` (`vfl`), `max_seconds` (1–86400) | `session,path,recovery_path,width,height,fps,clock:"monotonic",t0_us,frames_path,markers_path` |
| `comp.record.marker` | `session,label,data?` | `session,seq,frame,t_us` |
| `comp.record.status` | `session?` | `session,state,windows,frames,repeated,dropped,dropped_capture,dropped_queue,readback_deferred,pending_ticks,duration_us,bytes,queue,encoders:["vfl"],warmup_done,warmup_us,warmup_errors,readbacks,readback_us,readback_mean_us,readback_max_us,writer,encoder,error` |
| `comp.record.stop` | `session,discard?` | `path,recovery_path,bytes,frames,repeated,dropped,dropped_capture,dropped_queue,readback_deferred,pending_ticks,duration_us,frames_path,markers_path,encoder,readbacks,readback_us,readback_mean_us,readback_max_us,writer,error` |

Only VFL is available. Matroska paths, x264 and VAAPI requests are refused.
The [VFL specification](../libraries/media/vfl/VFL.md)
defines the directory, LZ4 key/delta/repeat records, CRCs and crash recovery.

The destination must not exist, including a dangling symlink. An asynchronous
preflight checks no-replace publication support. The writer creates a 0700
private sibling `<path>.<64 hex characters>.part`, with exclusive no-follow 0600
files inside. Successful stop drains and syncs the writer, publishes the whole
directory in one no-replace rename and syncs its parent directory. Failed and
interrupted takes remain at `recovery_path` for recovery; explicit discard
removes the private take. Failed stop replies have null sidecar paths.
If publication renamed the take but parent sync failed, the error names the
published path whose durability could not be confirmed.

For window-only targets, a resize ends the take because its canvas dimensions
are fixed. Output-sized listed targets keep their canvas through window resizes.
Start refuses a stale `output_generation`. A whole-output take follows live
scale and layout changes on the same output. A region or output-sized listed
take ends if the output's logical geometry changes. All output takes end if
the pixel dimensions change (including through rotation), the output disappears
or another output replaces it under the same name.

Reusing a `request_id` with different parameters is refused. Completed retries
are retained for the 128 most recently used takes; evicted session IDs are
refused. A concurrent different request is refused with `record_busy`.
Stop cancels a pending first frame, and `max_seconds` bounds that phase too.
Stop retries return the terminal reply. During finalisation, a stop with a
different `discard` value is refused as `already finishing`. State edges
arrive on `<service>.record.state`.

The renderer maps its shared export interface synchronously. Recording budgets
readback to one quarter of the frame period: after an over-budget read,
following changed ticks can defer readback until the debt is repaid. Deferral
alone does not count as dropped; a sampled source state superseded before
capture counts once as `dropped_capture`. Idle ticks repay debt without counting a dropped
capture. Each read itself can still exceed that budget. Single-target pixels
share one immutable allocation through capture, session and encoder. RGB to
BGRA conversion, comparison, compression and file I/O run on the writer thread.

Frame/marker admission never waits for disk. Four frame allocations can be
queued, with four reserved control slots for markers. Full frame admission
increments `writer.queue_overruns`; a new changed image refused by the queue
also increments `dropped_queue`. The writer fills slot gaps and the tail with
repeats. Unchanged ticks and repeated queue pressure are not lost changes. A full marker queue explicitly refuses the marker. `frames` includes
all scheduled slots; `duration_us = floor(frames * 1000000 / fps)`.
`bytes` reports binary record bytes while recording and all take file bytes
after successful finalisation. Markers are acknowledged when queued, and
successful stop guarantees they have been synced.

The origin is CLOCK_MONOTONIC microseconds when the first capture completes
(the last callback for a multi-window capture), before writer setup. It is
not start/admission time. Marker timestamps
are relative to that origin; marker frame numbers identify the last scheduled
slot. Frame sidecar timestamps describe the constant-rate timeline, starting
at zero. Sidecars are `<path>/frames.jsonl` and `<path>/markers.jsonl`;
their paths become usable at successful stop. Content can lead the first
capture timestamp by the measured readback time.

`comp.record.start` also accepts optional `max_bytes` (positive integer;
omitted means no byte ceiling). It caps total file-content bytes, including
sidecars, manifests and receipts; it excludes filesystem allocation overhead.
Preflight requires at least 1 GiB free for the calling user. Every writer
write checks that its bytes would leave at least 1 GiB free. This headroom
protects other session work and exceeds the maximum 256 MiB raw frame.
These checks are not a reservation against concurrent writers. A floor or
byte-limit failure fails the take and prevents publication.

Failed takes remain at the `recovery_path` returned by start/failed stop:
`<path>.<token>.part`, beside the requested destination. After a compositor
crash, find that sibling by its destination prefix and `.part` suffix. Once
the take is terminal (or viud has exited), inspect or recover it, then remove
that exact directory recursively, for example with Mix
`run_argv(["rm","-r","--",$recovery_path])` using the returned path as a value.
Do not delete an active take. `discard:true` removes the active take on stop.

Recording continues offscreen while the VT is switched away or the display
is parked, if session clients keep updating. It records only viud's scene.
Intermediate destination path symlinks resolve normally. The caller is a
trusted session client of the same user and must trust the parent directories.
An idle status retains every status key; counters are zero and `writer` and
`encoder` are null until a writer exists.

Whole-output capture includes every client window and optionally the pointer:
`{target:{output:"headless-0"},cursor:true,fps:30}` records 3840×2160 on a 4K
output. Odd extents are padded with zero pixels to even dimensions.
Unchanged ticks share the previous source allocation and avoid GPU readback.
`readback_us` is the latest tick's readback cost (zero for a repeat), with mean
and maximum over `readbacks` actual reads. Window measurements include the
offscreen render. These are microseconds, not encoder latency.

Before frame zero, start runs one throwaway capture for every target, warming
the GPU readback and source pixel allocations outside the recording budget.
The source pool is bounded and shared: region crops and stitched multi-target
images have separate allocations, so warm-up does not promise to preallocate
every later crop, stitch or resized frame.
The first recorded capture follows immediately after warm-up. Status reports
`warmup_done`, `warmup_us` (wall time including presentation/readback waits),
and `warmup_errors` (target-indexed diagnostics). A warm-up error does not
refuse start: the normal first capture is still attempted. Warm-up pixels and
cost never enter the take's frame, drop or readback counters. These status
fields remain available after stop.

Warm-up has an independent three-second deadline, shared with ordinary frame
capture. Ordinary warm-up errors allow the real first capture to proceed.
Exhausting this deadline fails start immediately and preserves the warm-up
diagnostic; it does not retry the same dark renderer for another three seconds.
The finite warm-up interval is excluded from `max_seconds` before frame zero;
the real first capture then retains the normal pre-frame start watchdog.

Recording accepts either the canonical output id returned by comp.windows.list
(e.g. `o_hdmi_a_1`) or its backend name (`HDMI-A-1`). Targets are normalised
to the backend name internally for generation fencing. Recording samples
the selected output's submitted scene changes; capture-only redraws and
presentation completions do not make an idle output look changed. Paused or
parked presentation (including DPMS off) uses a conservative scene-request
clock instead. Changes on another output can cause an extra offscreen sample;
the writer still compares accepted pixels before deciding whether to repeat.

`dropped = dropped_capture + dropped_queue`. `readback_deferred` counts
budget waits, and `pending_ticks` counts waits for an in-flight capture. The
`writer` object reports conversion, XOR/LZ4, file write/seal and queue wait
timings plus record/payload byte counts. These fields remain in stop replies.
Uncaptured state pixels cannot be inferred; source loss accounting counts
distinct observed states, not every client commit between 30 Hz samples.

Window motion replacement rules: a visual replacement continues omitted visual
tracks to their original endpoints over the remaining time. A geometry-only
replacement cancels all visual tracks and holds the last drawn sample. Both
settle the prior caller with status `superseded`, with `by:run`. Placement
settles a run whose last track it removes with `by:place`; lifecycle takeover
uses `by:lifecycle`. Window rows report the sampled opacity during a run.

Human pointer movement cancels pointer and window geometry runs, including
combined geometry/visual runs. Visual-only runs continue when the human pointer
moves. Explicit hide holds the last presented visual sample for a later show;
placement after expiry first persists the run's endpoints.

## Finding a window's requester

Read `transient_for` on `comp.windows.list` rows to find dialogs belonging to
a window id. For a file requester, check its app id and title as well. A
requester without a parent window row has `transient_for: null`. The
compositor also exposes the field through `windows.s<ID>` and
`surfaces.s<ID>`, with ordinary `props.changed` deltas.

## Capture admission

`comp.capture.frame` and `comp.record.start|marker|stop` require a protected
recipient and a broker-verified LocalUnix or SessionBound principal with the
same uid as viud. Missing principals and TCP recipients return
`caller_unverified`; other uids (including root) return `caller_uid`. A TCP
connection disables all capture and logs an error; non-Unix URLs never use
discovered Unix endpoints. Unix URLs must be absolute and their failures
never fall back to TCP: a down Unix broker means retries, not a degraded
connection. Foreign-owned sockets require
an explicitly configured broker account; no account means
`broker_account_unconfigured` in viud's retry log before connect. A broker
owned by viud's effective uid is verified against that
uid and effective gid, using the same native path and kernel peer checks as
the configured system broker. This supports private and session brokers
without requiring a system `noded` account. Socket ownership alone never
authenticates a delivery. `comp.record.status` and `comp.callers` remain Read.

A process running as viud's user can run a broker and assert any `unix_uid`,
including viud's uid. The protection is the same-user trust boundary: a
different local user cannot impersonate that broker. Capture still requires
a protected recipient and a qualifying principal claiming viud's uid.

Socket ownership and the broker's kernel identity must agree. For example,
a root-owned socket supplied by socket activation to a broker running as
`noded` selects root when viud runs as root, then fails SO_PEERCRED verification.
The retry diagnostic reports the selected and presented uid/gid and names
`noded.account` and `MIX_BROKER_ACCOUNT`. These settings must name the broker's
account for foreign-owned sockets; they do not override the euid-owned socket
rule. Align socket ownership with the broker account as well. The mismatch
remains refused.

Only `LocalUnix` and `SessionBound` assurances qualify. The bus enum currently
contains just those two; foreign wire assurances are rejected by decoding,
and the admission predicate explicitly refuses any future assurance variant.
Viud uses its effective uid: when it runs as root, only uid 0 can capture;
the session user's taskbar is refused. Broker Unix credentials come from the
kernel peer credentials; normal viud sessions use identical real/effective uids.

`mode: observe` describes the general caller inventory; it does not override
the Capture class's separate `capture_admission: enforce` policy.

There is no `comp.execute` dispatcher or unqualified capture alias. The
classifier accepts the literal Capture command names only; execute envelopes
and unqualified action ids return `UNKNOWN_COMMAND` without capture work.

`comp.callers` reports `capture_admission: enforce` and `capture_refusals`
counts for both refusal reasons. Each Capture call logs uid, pid, command
and verdict, without payloads or paths. Screenshot requests while locked
return `locked`; recording retains its existing black frames.

This blocks unverified and cross-uid capture. It does not separate the taskbar
from other same-uid processes until step 2 defines roles and grants. Window,
output, thumbnail and recording paths use the same rule.

## Human-seat input admission

Human-seat `comp.input.*` uses the same admission rule as Capture: a protected
recipient and a supervised LocalUnix or SessionBound principal whose `unix_uid`
equals viud's effective uid. Viud uses its effective uid: when it runs as root,
only uid 0 can drive the Human seat. Missing principals and unprotected
recipients return `caller_unverified`; a different uid returns `caller_uid`.
Caller headers supply no authority.

Input without a seat defaults to Agent and needs no operator. Bare
`comp.input.release_all` is open and releases injected holds on both seats.
An explicit cleanup seat limits the release to that seat. Human cleanup
requires the operator.

Admission checks the parsed input operation before compositor ingress. Any
unadmitted Human step, including an inherited sequence seat, refuses the whole
sequence before its first step runs. Step seats override the sequence default,
so a Human wrapper with all-Agent steps is open. The wrapper seat labels the
reply, and the steps drive only their own seats.

An input refusal includes a `hint` to use the local session socket as the
compositor user or select `seat: "agent"`. The compositor logs the refused
command and verdict.

### Agent pointer resting state

Human-seat events pause agent input to their receiving surface for 500 ms.
The recipient is recorded after grab and popup routing; an unrelated keyboard
or pointer focus does not pause. Refused agent calls report `human_input` with
`yield_ms: 500`. Cleanup releases, pointer-off and Stop remain available.

Shell layers, including their popups and subsurfaces, accept agent-seat input
without an executable opt-in. App windows still require `agent_seat.*` sharing.

Agent keys, motion and buttons select their seat explicitly in the engine's
binding, corner, focus and grab handlers. Each seat owns its pressed state and
corner dwell; configuration is shared. Bindings can fire without an app focus,
while text still needs an eligible keyboard target. Targeted calls honour
`raise` on the admitted window and retain the invoking seat's focus.

`corner.input`, `corner.entered`, `corner.left`, `corner.clicked` and
`corner.clicked.v2` include `seat: "human"|"agent"`. Viud records a corner
click for the clicking seat and that panel. A pinned mode report can use the
record once to focus that seat when the panel maps, provided the click is newer
than that seat's last focus change. The reported seat only breaks a tie between
live records. With no record, the ordinary human-seat input gate applies. Mode
changes away from pinned, stale claims and keyboard guards discard the record.
Explicit keyboard acquisition still requires input delivered to the panel.

Relative pointer motion uses the device extent policy and configured monitor
teleport layout. Each seat retains its own zone, including repeated placements
of one monitor. No neighbour means clamp; the agent stays on its last logical
pixel so its labelled cursor remains visible. Extent previews precede sharing
and 500 ms yield checks; refused moves update neither seat's zone. Crossing or
clamping is an ordering barrier for relative-motion coalescing. Camera edge-pan
is disabled for both seats while the engine's camera is fixed at identity;
the saved edge-pan preference does not enable camera movement.

The agent pointer starts off, without an arrow or surface hover.
`comp.input.pointer.off {}` releases its buttons, drops its pointer grab,
sends a surface leave and redraws without the arrow. Repeating it succeeds.
It preserves keyboard focus, pressed keys and the running input sequence.
An explicit off dismisses agent popup grabs with `xdg_popup.popup_done`,
removes both grab halves and returns keyboard focus to the parent window.
Wayland drag-and-drop uses the invoking seat's source, targets and grab. App
windows at both ends must offer the agent seat. Pointer-off, `clear_agent` and
the human Stop key cancel an agent drag before releasing its buttons; they
never turn cancellation into a drop or cancel the human seat's drag. Drag
icons follow their own seat's pointer and receive that output's frame callbacks.
The optional `seat` argument accepts only `agent`; other fields are refused.
`comp.actions` derives discovery rows from the command catalogue and includes
the closed argument schema for this command.

A successful pointer move turns it on again. After ten seconds without agent
pointer input, an unpressed pointer without a grab turns off automatically.
Keyboard traffic does not extend that deadline. Ten seconds allows time to
inspect the result while avoiding a persistent hover.

While the agent pointer is off, an untargeted `pointer.button` or
`pointer.scroll` refuses with `no_pointer_target` and delivers nothing; the
reply's `hint` names the fix. Send `comp.input.pointer.move` with `window`,
`x` and `y` first. A `pointer.button` that names its `window` still works
while the pointer is off and presses at the window's centre; `pointer.scroll`
takes no `window`, so it always needs the move. A held button prevents
idle-off, so its release still works; explicit off releases
held buttons itself. Sequences that position the pointer retain their target
through delays.

An active agent input sequence suspends pointer idle expiry, including its
delays and keyboard steps. Normal expiry resumes when the run ends. Every
pointer-off call, including a sequence step or repeated off, returns a fresh
`input_seq` and the standard input reply fields. `release_all` starts a fresh
idle window after releasing a long-held button.
For off, `completed_events` is always zero: cleanup releases and leave events
are not counted as requested input events.

For keys, `completed_events` counts the presses and releases that viud
processed, not those that a window received. A refusal with
`no_keyboard_target` has counted the press that found no window, and that
press can still have changed the keyboard's state, as a lock key does. Do not
resend from this count. `target` names the window that received the keys, and
is null when none did.
