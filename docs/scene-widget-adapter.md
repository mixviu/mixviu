# Shared scene and widget adapter (lab)

SceneView owns scene parsing, binding/template preparation, layout traversal,
geometry and event adaptation. Widgets::widget is the native control drawing
and intent entry point used by both Rust callers and Mix-authored scenes.
The gallery's grid, tiles and numbered headings belong to apps/gallery/scene.mix,
not the widget library. Both gallery hosts load that file at launch; changing
the declarative layout needs no Rust rebuild. Rust and Mix still independently
author widget definitions and state reduction. The declarative layout is shared.

## Scene vocabulary

`grid` adds children, integer columns (1..16), identity, column_gap, row_gap and
min_column_width. These are general layout ports, without gallery conventions.
`control` carries an object definition decoded by Widget::decode, and optional
on_intent command. A definition may be a model binding, for example:

````
```mix
root: {widget:"control", definition:"= $model.control", on_intent:"app.action"}
```
````

The definition's ID must equal its scene node ID. Every existing widget kind
is available through this leaf, including virtual list/table/tree and icons.
Definitions, bound ports, current values and datasets validate before a revision
commits. Invalid candidates retain the last good model, tree and revision.
Equivalent integral JSON numbers remain valid after scene normalisation to f64.
Dataset row_count must equal the selected dataset length; cells are strings,
with at least two columns for a table and one for list/tree.
Optional `properties.key_column` selects a zero-based dataset column containing
a unique, nonempty string key per row. Invalid indices, missing cells and
duplicate keys are refused. This key preserves row motion identity when cells
are edited. Without it, identity is the complete row data plus its occurrence
number among identical rows. Head insertions/removals retain surviving keys;
sorting changes layout immediately and triggers no entrance or exit. Without
explicit keys, removing an indistinguishable duplicate retires its last
occurrence; applications needing individual identity must supply keys.

Legacy text/button/field/toggle scene families map to the same native widgets.
Rows/columns, legacy list templates and spacer retain layout/routing semantics.
Image content supports known `icon:NAME` assets through the shared SVG renderer,
with explicit dimensions. Arbitrary file/network image sources refuse at load.
Window declarations remain host metadata; window nodes are not renderable
content. Unsupported content families refuse during preparation. Other existing
partial flex/style-port limitations in runtime-lab.md remain explicit; this is
not a complete viud renderer or compositor extraction.

## Identity, geometry and focus

The native Viu app host forwards pressed, non-repeating logical keys as
`viu.key` when the full model sets `keyboard_events:true`. With
`keyboard_capture:true`, enabled owner key/text channels take input before
widgets consume it, for app-owned modals; otherwise widgets take input first.
Independently,
`text_events:true` forwards native text as `viu.text`. Both carry `ctrl`,
`alt`, `shift` and `typing`; the latter says a scene text input is active.
Text events carry `text`, key events carry `key`, and native event order is
preserved. Both flags default off and require full model publication to change.
An owner opting into both channels must avoid processing the key and text
halves of the same printable input twice. Characters without a native logical
key variant, such as numpad `*`, arrive only through text.

An app with `keyboard_events` that wants the repeats of a held key names the
keys in `keyboard_repeat`, for example `["Comma","Period"]`. Each repeat is a
`viu.key` with `repeat:true`; the first press has no such field. Repeats stop
while a text input is active and with `keyboard_capture`. The app sets the
pace: the rate is that of the person's keyboard.

Direct Rust layouts call Widgets::begin_frame once, widget once per control,
then finish_frame once. Geometry clears at begin_frame, and the completed map
remains available until the next frame. SceneView performs that lifecycle.
Widgets disappearing from a frame leave no stale automation target. IDs are
stable; child targets retain ID.suffix conventions. Consumers must choose IDs
that do not collide with another control's subwidget addresses.

SceneView exposes full node/control geometry. The gallery preserves its prior
published control, ID.tile and subwidget map; layout-only header nodes are not
additional gallery automation targets. Generic grid cell geometry accounts for
the full allocated cell width, not just the control's content width.

Focus requests refer to current geometry. A target disappearing before draw
refuses once and clears the latch. The gallery correlates that refusal only to
focus requests, leaving unrelated input replies pending for their own fence.
Malformed values passed directly to the public widget API draw a diagnostic,
emit no intent and register no target rather than panicking the UI thread.

## Events and admission

Widgets emit Intent{id,action,value}. Event::from_intent adds scene/node identity
and an explicit callback command. The gallery routes these to gallery.execute;
application reducers retain policy. Legacy scene callbacks keep their existing
{scene,node,kind,value?} or template-item body shapes, preserving Quoin callers.

A control can set `properties.context: "item-42"` to identify the model it
represents. The value must be a string of 1 to 128 bytes. Every intent from
that control includes `context` alongside `id`, `action` and `value`, using
the definition that handled the input. Apps can compare it with their current
context before applying an intent that arrived after a switch.

Changing a text control's context starts with the owner's current text and
puts the caret at its end, keeping keyboard focus. Selection, local undo and
pending edits start fresh even when returning to a former context. A
`block-list` continues to track its scroll position by `document`.

Widget::actions, validate_action and admit define the shared native contract.
Row activate uses the same range/type rule as set. Enabled admission uses kind
and current state, not an application-specific widget ID. The host validates
before invoking either language reducer. Superseded completions retire their
inflight sequence and answer the pending request with SUPERSEDED; success does
not inherit an unrelated earlier error code.

The gallery deliberately keeps its fixed 40-command catalogue. Its scene fixes
IDs/order; inconsistent published definitions refuse instead of diverging from
that catalogue. A dynamic application registry is a later scope. Existing native
Bus ingress bounds, NOT_READY/BUSY and model-ready reply boundaries remain.

Bus events wait for a busy app, up to 1,024 of them or 4 MiB; a larger one is
taken when no other event waits. What does not fit is lost, and one
`on bus.overflow` says so where the loss was, with the count in
`$event.args.dropped`. An app that follows changes reads its state again there.
After a loss the queue takes no event until it is half empty. The host's own notices
`bus.connected`, `bus.disconnected` and `bus.overflow` are not events in this
sense: they are always kept and count toward neither limit.

A loss in the Bus client, which has two small queues of its own, can be told
ahead of older events that still wait there. With `bus_metadata_v2` that client
also loses every event over 64 KiB, and it can report several lost events as
one, so the count is then only a lower bound.

This adapter is isolated lab code. Existing viud, production/reference apps
and the preserved VT4 binaries remain available. No viud split, replacement
broker, main merge, production acceptance or performance-parity claim follows.

## File application and window primitives

The Dopus comparison extends the same dispatch with virtual `tree-table`,
`menubar`, `command-bar`, `property-grid`, `dialog-form`, `image-view` and
`window-controls`. Navigation, selection, file operations and modal reservations
remain in the application controller. Native controls emit typed intents and
expose current subwidget geometry for Bus input automation.

For a grid column with a closed vocabulary, put the possible strings in
`samples` and set `fixed_samples: true`. The grid measures the header and
those words at the current text size, independent of which rows are visible.
A column with `remainder: true` takes the space left over.

### Dragging files out of a window

A `tree-table` row can offer local files through `drag_paths`. For example,
this row offers one file whose name includes a space.

```mix
{key:"draft", cells:["First draft.txt"], depth:0, branch:false,
 expanded:false, selected:false, focused:false,
 drag_paths:["/home/user/First draft.txt"]}
```

Use absolute paths or local `file://` URIs; viu refuses a model that gives
anything else. For a selected row, viu combines the selected rows in table
order. An unselected row offers just its own paths. Omit the field or use an
empty list on any participating row to decline the entire external drag.
Keys still identify local drops.
Files can be dragged out of an app's main window only.

A push button takes the same `drag_paths`, with the same rules. It can be a
scene `button` node, a `button` control's property or a `command-bar` item:

```mix
{widget:"button", label:"Report", drag_paths:["/home/user/report.pdf"]}
{id:"report", label:"Report", enabled:true, drag_paths:["/home/user/report.pdf"]}
```

A press that does not move is still a click. A disabled button, or one whose
list is empty or absent, starts no drag. A button's drag offers files only:
tables in the same window do not take it as a drop. Items that the title bar
draws for a hostable command bar cannot be dragged.

An `image-canvas` can offer the picture itself. With `navigation:true`,
drags pan the picture and viu refuses a `drag_paths` list, even an empty
one. Put the list on a button or set `navigation:false`.

`objects` lists the annotations as shapes. The `hit_tolerance` distance
in screen points extends the area where a press picks up an annotation.

```mix
{canvas:true, drag_paths:["/home/user/picture.png"], hit_tolerance:6,
 objects:$shapes}
```

A drag that starts on the picture, outside every object's box, offers the
files. One that starts on an object offers nothing. A local `gesture`
reports the scale used to test the first point, even after zooming. A drag
handed off outside reports no gesture. Omit `drag_paths` while drawing so
the stroke can cross the edge.

Before hand-off, removing or disabling the starting button or canvas,
withdrawing its files or changing the list cancels the offer for that drag.
At hand-off these controls send `viu.files.drag_started` with
`$event.args.paths`. Keep those files available through edits and close.
Release a cancelled transfer unless another transfer or drop needs the file.
Table rows keep their existing selection and completion behaviour.

Screenshot creates private previews with mode `0600`. It keeps the newest
20 distinct dropped previews for up to a week from their last drop, checking
on startup, preview replacement, drag completion and close. Active transfers
and the current picture stay available. On close unresolved transfers count
as drops and unshared previews are removed. Saved files keep their usual
permissions and stay outside this policy.

When the primary button crosses the main window boundary while held,
viu offers a copy on the pressing Wayland seat. The target can request
`text/uri-list` (percent-encoded file URIs separated by CRLF) or `text/plain`
(one decoded path per line). Plain text is omitted if any path contains
a line break or is not UTF-8. Touch drags stay local. The source receives
`viu.files.drag_ended` once with
`$event.args.paths` and `$event.args.result` set to `dropped` or `cancelled`.
A refused start counts as cancellation. A drop confirms the target finished
the offer and gives no permission to remove files. Incoming drops still
use `viu.files.dropped`.

### Dropping files into a window

Register `on viu.files.dropped` to accept a copy on a main or child Wayland
window. Only the window under the pointer receives the drop. For a scene's
`native_windows` child, `$event.args.window` is its key. A child running its
own app, such as Viewer, receives the event directly in that app.
`$event.args.paths` lists absolute local paths in order, including repeats.
Treat them as untrusted input. The host reads only the `text/uri-list`
offer, with limits of two seconds, 4 MiB, 1,024 entries and 4,096 bytes per
decoded path. It rejects the whole list if any URI is invalid or remote,
or a decoded path contains ASCII controls or invalid UTF-8.
Plain text and drags returning to their source
window are refused.

A `property-grid` takes fields with string `label` and `value` keys. Values
wrap by default using the ordinary label font. Set `properties.values` to
`"body"` to use the collection body font, which also sizes Places rows. A
field with `elide: "middle"` uses that font and shows the full value in a
tooltip when shortened. An optional ready `properties.preview` is shown above
the fields.

A `dialog-form` with a text `field` can supply `field_selection: [start, end]`
to select that range on the field's first focus for the form instance. Offsets
are zero-based character positions, with an exclusive end.

`dock` allocates application-declared edges and a final fill child. Resizable
edges use `min_fraction` and `max_fraction` for both native dragging and intent
admission. When `max_fraction` is set, an edge keeps to it whether `size` or
`fraction` gives its size. A left or right `panel` edge can also have a `min_size` in points,
up to its `max_fraction`; a smaller saved `fraction` is shown at that size and
isn't reported as a resize. A bottom edge with `size: "content"` and
`measure: true` is as high as its content, up to `max_fraction` of the dock;
`separator: false` leaves out its line.
`split` owns a divider, bounded ratio and double-click reset. Numeric
admission uses the same native point precision as pointer-generated values.

`panes` takes three children in left, centre, right order. The boolean
`left_visible`, `center_visible` and `right_visible` ports default to true.
If all three are false the centre is shown. The remaining panes fill the
width, with dividers only between visible neighbours. Visibility changes retain
the saved `left_fraction` and `right_fraction`. With `keyboard: true`, Tab
and Shift+Tab cycle through the visible panes.
Below `compact_below`, the visible panes are offered as tabs. An app can set
`report_compact: true` to receive `{compact: true/false}` via `on_change` at
initial layout and when crossing that breakpoint.

A plain or dock `section` can name a control child in its `leading` port.
The control appears before the header titles or actions. A hidden control
takes up no header space.

Dock `outline`/`outline_width` ports draw app-selected focus or status borders
without changing the allocated child geometry. A dock whose `focused` is true has
an outline in high contrast only; use it for the active one of several panes.

`band` arranges app-authored `children` using one `groups` entry per child:
`preferred`, `minimum`, `align` (`left`, `center`, `right`), optional `shrink`
priority and integer `order`. It reuses the retained renderer-independent design
solver. Omit `shrink` for a fixed group; authored Mix uses `nil`, while a JSON
model uses `null`. Lengths are finite nonnegative numbers; `window.captions`
selects the current theme's three-caption width. `content` uses a label's
untruncated native text width, with its current typography; the solver then
shrinks it into the available space. Hidden or detached slot-only
children consume no band space. Malformed model updates refuse transactionally,
including a required definition, placement or group port removed by a binding.

A scene-declared `window_slot` attaches a dock child to a host-provided rectangle;
`slot_only` suppresses content while that slot is absent. A native host can use
`WindowFrame::show_with_chrome` to lend the whole client title band to a scene
containing `window-controls`. The older `show_with_header` keeps its caption
group and lends only the remaining title area. Rust callers can use the same
caption widget through `Widgets::widget` in their own layout.

Caption controls emit an owner `close` intent; minimise/maximise use ordinary
native viewport commands. The semantic actions are `close`, `minimize` and
`toggle-maximize`. Owners acknowledge automation and persist/cancel their work
before closing. Dopus maps these standard window intents without moving file
policy into Rust. Automatic framing uses the retained native backend detector;
hosts initialise it with their actual display handle, rather than inferring a
backend from environment variables alone.

Menu automation opens the window's live popups against fresh geometry. Bar, compact
button and explicit top-content popup forms share the same application command
data. The native `hosting` adapter projects an application-owned command bar
into the existing viud wire contract. Disabled/toggled state stays application
data. Nested items use a bounded identity codec to open the same native popup;
leaf command IDs retain their application meaning. Hosts acknowledge the offer
by querying its registered form before client controls detach. `SceneView`
overlays preserve popup identity and event routing when a client band is hidden.
A missing host retains the client controls; probing is bounded and uses the
same native Bus connection. No icon catalogue dependency or alternate transport
is introduced.

## Block lists

A `block-list` displays rows with string `id` and `kind` fields.
A `text` row may carry an `aside`, a short text such as a time, shown small and
dim at the right end of its first line. It is left out of selected text.
`aside_tip` is the aside's tooltip, such as the full date. A `text` row may
also carry `choices`, each with `id`, `label`, `icon` and `value`: icon buttons
to the left of the aside, with the label as their tooltip and accessible name.
They send the same `choose` intent as a `choices` row.
Set `properties.scroll_room: true` to keep the scroll bar off the ends of the
rows and leave a gap after the last one.
Set `properties.report_scroll: true` to receive a `scroll` intent with
`{at_bottom: false, at_top: true}` on the first draw and whenever either edge
changes. Both may be true when all rows fit.

Set `properties.jump_bottom: 1` to show the end immediately. Change the
number to jump again. Each list and `document` remembers its own number.
Use `properties.anchor: true` with unique, stable row IDs to keep the first
visible row in place when rows above it change. If that row disappears, the
next surviving row keeps its position where the scroll bounds allow it.
`properties.stick_to_bottom: true` follows the end when content or the
viewport changes while the list is at the end.

## Editors and bounded HTTP

`editor` accepts 64 KiB UTF-8 with `rows` from 1..100 (default 24).
`properties.read_only: true` uses an immutable native buffer with selection
and a vertically scrollable viewport bounded by that row count. It advertises
no edit actions and emits no edits from typing/paste. Application code owns document
selection, formatting, persistence and any larger-text paging policy.

Editable text buffers can set `properties.submit_chord: "Shift+Enter"` to
emit `submit` with the text as its value. Shift with keypad Enter also
submits. Enter inserts a new line. Focus stays in the editor and typing
starts the next draft while the owner processes the submit and clears its
text value.

Set `properties.submit_replies: []` to be able to refuse a submit. The editor
then sends `submit` with a value of `{text, submit_id}`, where `submit_id` is
an opaque string. Reply to every submit: append `{submit_id, accepted}` to
`submit_replies` in the same update as the value it leads to, which is empty
after an accepted submit. Several replies can reach the editor in one update,
so keep the last ones; 16 are plenty. An ID that the editor isn't waiting for
has no effect. Until every submit has its reply the editor shows its own draft
and not the owner's value. After `accepted: false` the editor puts the text back in front
of the current draft, with refused lines in the order they were submitted, and
moves the caret to the end. Changing `context` drops the submits without a
reply. For `"Ctrl+Enter"`, the property also makes the editor empty itself
while the owner processes the submit.

Set `properties: {rows: 2, max_rows: 8}` to grow the editor with its text.
Longer text scrolls inside the editor, keeping the caret in view as you edit.
`max_rows` is a whole number from `rows` to 100. The default for `rows` is 24.
A content-sized bottom dock can reserve the editor's height while a
`block-list` fills the remaining space above it.

Embedded Mix can call `viu_http({url, method, body, headers, timeout, basic,
ca_pem})`. Only `url` is required. Optional fields are typed: GET/POST method,
UTF-8 body, string-valued headers, integer timeout 1..300 seconds (default 10),
`basic:{username,password}` and PEM trust text. HTTPS is required except for
loopback HTTP. URL credentials/fragments, redirects and ambient proxies are
refused/disabled. Request body/CA budgets are 1 MiB each; headers are at most
32/16 KiB, Basic credentials 8 KiB, response text 4 MiB. It returns
`{status,body}` without interpreting protocol success. Transport/deadline
failures may leave delivery unknown; the primitive performs no app retries.
Protocol, endpoint, authentication, secret ownership and retry policy stay in
Mix. This facility needs the shared worker's Tokio I/O driver; it does not
change the embedded interpreter or enable its feature-gated HTTP builtins.

`viu_http_stream(request)` returns a string id immediately and connects in the
background. It shares `viu_http` request validation, TLS trust (`ca_pem`),
headers and Basic authentication. Only GET is accepted; Accept is forced to
`text/event-stream`. Redirects and proxies are disabled. The connect/header
deadline is 15 seconds; there is no overall deadline. Request `timeout` is
validated as for `viu_http` but does not limit stream lifetime.
`viu_http_stream_close(id)` returns true once, false for unknown/closed ids.

The native owner delivers `viu.http.stream` bodies in order:

- `{id,kind:"open",status,content_type}` for every response status. Anything
  other than 200 with `text/event-stream` then closes without reading its body.
- `{id,kind:"event",event,data,last_id,retry?}` for dispatched SSE events.
  `event` defaults to `message`; data lines join with LF; `last_id` persists
  until replaced/reset. `retry` is unsigned milliseconds, present only when
  a valid retry field was set in that event.
- `{id,kind:"alive"}` for comment lines, coalesced to at most one per second.
- `{id,kind:"closed",reason}` once: `eof`, `closed`, `error: <short text>`,
  or `limit: line`, `limit: event`, `limit: delivery`. Error text excludes
  server data, URLs and credentials.

UTF-8 decoding replaces malformed sequences; a leading BOM is skipped. CR,
LF and CRLF delimit lines. Empty-data events are suppressed. Partial events at EOF are discarded. Bounds are
8 KiB per line (excluding terminators), 64 KiB of field bytes per event,
four active streams per app, and 128 queued delivery messages (plus terminal
messages for active streams). A stalled delivery closes the stream rather
than growing memory. A full delivery queue refuses new streams. Evaluator
retirement discards its queued events and cancels its streams; app exit
also cancels them. No idle polling, reconnect or silence timer is added;
those policies belong to the app.

Scene roles `design.accent_button` and `design.accent_button_text` expose the design derivation’s strong accent button and its own ink, seeded with the installed theme’s resolved accent. They follow `appearance.accent` without changing `auto`. The existing row/column `outline` accepts these roles too.

## Runtime catalogue tiles

Embedded Mix `viu_icons()` accepts no arguments and returns every shared
`Icon::ALL` catalogue name. It is read only; callers choose sorting and
composition. The host rejects arguments rather than silently ignoring them.

Scene lists accept `flow: "wrap"` to lay template instances across the
available width, with `gap` between both columns and rows. Instances retain
their natural width and wrap onto subsequent lines. Item-bound `control`
definitions are validated after instantiation, including their node ID,
widget properties and model. Every instance uses its own UI scope.

## Video control and `viu_video`

Control kind `video` plays a local video file through the sibling `av-play`
helper process (looked up strictly beside the `viu` executable, never on
`PATH`). Pictures cross through a parent-owned shared memory file into the
shared I420 GPU upload path, and each slot is released straight after the
copy. At most one active player exists per window. Starting, reading from and
ending the helper never block the paint thread.

Value fields (all required; unknown fields are refused):

- `source`: absolute file path (at most 4096 bytes), `""`, or `null`.
- `token`: nonnegative whole number. Changing `source` or `token` ends the
  old helper and opens the new file; no other field restarts it.
- `autoplay`: boolean.
- `fit`: `"fill"`, `"fit"`, `"centre"`, `"tile"`, or `"stretch"`.
- `colour`: `"design.canvas"`, `"design.dock"`, `"design.base"`, or an RGB
  triple `[0..255, 0..255, 0..255]`.
- `controls`: boolean. When `true`, draws a transport bar (play/pause,
  elapsed/total time, scrubber, mute) using design tokens and shared widgets.
- `enabled`: boolean.
- `empty_text`: string (at most 4096 bytes).

Events arrive through `on_intent` only on a change, each with `position_ms`:
`ready`, `playing`, `paused` (`reason`: `user`, `hidden`, `other`, `stall`),
`seeking`, `seeked` (`exact`), `ended`, `sound` (`status`: `ok`, `none`,
`unavailable`, `lost`), and `error` (`message`, `hint`). User gestures
(`toggle`, `seek`, `fullscreen`, `mute`) are sent through `on_intent` and Mix
decides; the control does not act on them itself. When a window is hidden,
minimised or covered, playback pauses with reason `hidden` and resumes only
if that pause was automatic. Starting playback in one window pauses any other
playing window in the same process with reason `other`. When the helper fails,
the last picture stays on screen, `error` arrives once with a usable message
and hint, and `viu_video("play", id)` retries.

Embedded Mix drives a `video` control through `viu_video(action, id[, options])`:

- `viu_video("play", id)` and `viu_video("pause", id)` (no options). In a
  hidden window `play` waits: the reply has `starts_when_shown: true`.
- `viu_video("seek", id, {ms, mode?})`: `mode` is `"auto"` (default),
  `"exact"`, or `"keyframe"`.
- `viu_video("step", id, {frames})`: non-zero whole number, paused only.
- `viu_video("volume", id, {level})`: finite number in `0..=1`.
- `viu_video("mute", id, {on})`: boolean.
- `viu_video("state", id)`: read in-process (position from shared memory, no
  Bus traffic), returning `phase`, `position_ms`, `duration_ms`, `width`,
  `height`, `fps`, `has_sound`, `sound`, `volume`, `muted`, `chapters`,
  `dropped_frames`, and `error` (`{message, hint}` or `null`).

Unknown actions or invalid options are refused with the allowed names. `viu_video`
is unavailable during configuration-only startup (`startup.mix`).
