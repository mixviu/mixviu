# OSD scenes

`osd` is a Mix behaviour on a privileged viu scene host. viud launches the
host directly over a private AF_UNIX socketpair passed as `WAYLAND_SOCKET`,
without `WAYLAND_DISPLAY`. Only that inserted connection has the private
client-data token; PID and /proc are not authentication. The `viu-osd` namespace alone grants nothing: another
client claiming it is closed. The compositor attaches the OSD mark to the
surface resource; neither an app ID nor `comp.window.place` can supply it.

Broker-attributed citizens may show content. Each item records its `owner`
in `osd.list`; only that owner may update or hide it (`NOT_OWNER` otherwise).
Unattributed mutations refuse `UNAUTHENTICATED`. Local owners use `local:<citizen>`;
mesh owners use `mesh:<citizen>@<peer>` from broker-stamped headers, never body fields.
Local mutations use the broker's Unix ingress. Unadmitted legacy TCP calls
have no attested peer identity and are refused, even with a registered name.
Each caller has eight of the 32 slots (`CALLER_BUDGET_EXCEEDED`) and 30
successful mutations (show, update and hide) per one-second window (`RATE_LIMITED`). Failed validation
does not spend the budget. Hide shares the mutation budget; expiry still removes items without a caller mutation.
Caller authorisation belongs to the Bus authorisation work shared with
`comp.record` and `comp.capture.frame`; surface authentication does not
authorise the caller or endorse its content.
Ownership prevents accidental cross-talk; names are self-chosen and can be reused after
disconnect. Caps and rate limits provide fairness, not a security boundary until
Bus admission supplies a real caller principal. Adoption of broker_principal is tracked.
Future Bus allow/deny checks govern admission to these commands; the reducer's
owner, slot and mutation limit still apply after admission. A grant does not
allow one citizen to modify another citizen's items.

viud supervises the host with bounded restart backoff (250 ms to 30 s).
Each restart inserts a new token; the old token is revoked on exit.
Items are lost on restart and callers must show them again.

Marked surfaces compose in the OSD band above client and screen UI bands.
The compositor draws an amber provenance mark at the output's upper left
while OSD content is mapped. Session lock uses its separate lock-only scene.
The host takes no keyboard focus, including when pointer input is enabled.

| Command | Body |
| --- | --- |
| `osd.show` | `{id, scene, anchor, enter?, exit?, duration_ms?, pointer_input?, backing?}` |
| `osd.update` | `{id, scene?, anchor?, enter?, exit?, duration_ms?, pointer_input?, backing?}` |
| `osd.hide` | `{id, exit?}` |
| `osd.list` | `{}` |
| `osd.scene.layout` | `{output?}` |
| `osd.actions` | `{}` |
| `osd.execute` | `{id:"osd.show"|"osd.update"|"osd.hide", params:{...}}` |

`osd.scene.layout` samples the next submitted OSD frame. Supply an output
connector name or key to select a surface. With the selector omitted or null, the first
submitted OSD surface answers. The reply has `output` (connector name),
`scale` (physical pixels per logical pixel), `surface` (the output rect) and
`items` (keyed by item ID). Each rectangle has `x`, `y`, `width` and
`height` in output-local logical pixels. Multiply by the top-level scale
for physical coordinates.

Each item includes its `kind`, motion-adjusted `rect`, current motion
`opacity` and `scale`, and resolved `anchor`. Window anchors include the
window ID, generation, position used for the frame and item offset.
`drawn_bounds` includes the text, backing, strokes and any dim scrim.
`foreground_bounds` isolates the item from the scrim. `text_rect` and
`dim_bounds` are null when those parts draw nothing.

An empty OSD returns `items: []` and `surface: null` while its layer is
detached. With no output, `output` and `scale` are also null. Requests that cannot
obtain a matching frame within one second return `SCENE_NOT_RENDERED`.
The query is local-only. Mesh-origin calls return rc 10 `FORBIDDEN`.

The initial literal scene catalogue is
`{kind:"title"|"caption"|"card"|"highlight"|"arrow"|"step", text?, title?, width?, height?, size?, rect?, dim?, from?, to?}`.
These are reviewed viu scenes with text supplied as model data. Requests
cannot introduce executable Mix, expressions, bindings or arbitrary widgets.
Text is limited to 8192 characters per field; at most 32 items may exist.

An output anchor is `{output, edge, margin?}`. `edge` is `top`, `bottom`,
`left`, `right`, `center`, or a corner such as `bottom-right`. The painted
backing of a caption, title or card meets the margin on each named side
and is centred on any remaining axis. `center` centres both axes and ignores
the validated margin. Margin defaults to 16 logical pixels and may be a
number or `{top,right,bottom,left}`.

A window anchor is `{window:{id,generation},offset?:{x,y}}`. It follows the
window's projected output-local position and draws nothing while that role
is hidden, minimised or gone. A stale generation is refused before mutation.
The window position plus offset places the top left of a caption or card
backing. For a title it places the top left of the requested box, so callers
can centre text over a chosen part of the window.

`size` is `"normal"` (default) or `"large"`; arbitrary pixel font sizes refuse.
Normal title text is 30 logical pixels, caption/card body 22 and card heading 24.
Large title text is 90, caption/card body 44 and card heading 48. Normal
default bounds are 480×80 (card 480×160); large defaults are 960×160
(card 960×320). Explicit width is 32–2048 and height 24–1024. All sizes are
logical pixels and follow output scale. Large text is intended for 4K outputs.

Headings and body text in cards, captions and titles wrap to the box
width, with a 12 px inset on each side. A given height is the least the box
gets. A card
given `width` or `height` fills the box, using the default for any omitted
side. `osd.list` reports this as `scene.fill`. Callers cannot set it. Other
cards, captions and titles hug the visible text plus 12 pixels on each
side. If no text is visible, the item uses the whole box.

If the text needs more height, the box grows away from the anchored edge.
Growth is limited to the output and keeps the margin on the far side; a
centred item ignores margins here too.
The limit never makes a box lower than the height the caller gave. Any
text that still does not fit is clipped inside the box. A window title centres its
text when it fits. Titles omit the heading line, as do captions with an
empty heading.

`backing:"none"` keeps the same text position as a visible backing.
`osd.update` anchors the new backing in the first frame with the new text.
Enter and exit scale about the backing's centre. The layout `rect` moves
with the item. For captions, titles and cards it contains `drawn_bounds`. For a
highlight or an arrow it is the rectangle or the two points that the caller
gave, and the ring, the stroke, the label and the scrim reach outside it. The
circle of a step reaches 2 pixels outside its box.
The canonical `fade` enter and exit duration is 1,000 ms; callers and tests
must wait for the preset duration before expecting an exiting item to clear.

`highlight` requires `rect:{x,y,w,h}` and accepts `dim` (boolean, default false).
It draws a 4-pixel attention ring with 8-pixel rounded corners inside
the rectangle. `dim:true` covers the rest of the output in black at alpha 144/255 in dark mode and 80/255 in light mode,
leaving the rectangular interior clear. `arrow` requires distinct `from:{x,y}`
and `to:{x,y}` points. It draws a straight 4-pixel attention shaft and head, with
optional panel-foreground 22-pixel `text` at the tail (at most 128 characters).
For both kinds coordinates are output-logical for output anchors (edge and
margin do not move them), or window-local plus the anchor offset for window
anchors. x/y must be finite numbers in -32768..32768; w/h in 1..32768.
Drawing is clipped to the output. These kinds always pass pointer input through,
including dimmed areas and exits; `pointer_input:true` or `backing:"card"`
explicitly supplied with them refuses. They default to `pointer_input:false`
and `backing:"none"`. Geometry fields on other kinds refuse `INVALID_SCENE`.

`step` requires `text` of 1–3 decimal digits. It draws a 64-pixel attention circle
with centred on-attention 28-pixel digits. Any anchor places its 64×64 bounds;
width, height and size are validated but do not change the badge. It uses the
usual backing/input policy. All new kinds share the existing enter/exit presets,
owner, quotas, rates and expiry. Shapes and the dim veil animate together.

OSD follows the session's light/dark mode live, including items already shown.
The card is opaque `panel.background`; card, caption, title and arrow label ink
use `panel.foreground`. The reviewed Mix scene names these semantic roles,
never literal colours. Main at the implementation baseline (`5d10f140`) does
not yet include S2's `design::roles` or the scene literal ratchet. These aliases
therefore resolve through main's existing `design::surface::shared`, the same
shared surface/ink pair used by the scene engine's panel aliases.

Until S2 supplies dedicated attention and scrim roles, attention aliases panel
foreground and on-attention aliases panel background. Their quantised contrast
is at least 4.5:1 (exceeding the 3:1 annotation floor and meeting the badge
digit floor). Rings and arrows have a contrasting surface keyline, and badges
a 2-pixel surface rim, so arbitrary app pixels cannot erase the attention edge.
No single flat colour can contrast with every arbitrary desktop image: the
two-tone edge retains the tested contrast between its own two theme roles.
The black scrim alphas above are per-mode constants; the attention-to-dimmed
theme-surface contrast is tested at 3:1 or better in both modes. Accepted
appearance is retained while settingsd is unavailable. Theme changes repaint
all OSD outputs without replacing the items or restarting their motion.

Example tutorial (replace the illustrative window reference with the gallery's
current id/generation, and the rect with a button from `gallery.widgets`):

```mix
send osd osd.show body={id:"intro",scene:{kind:"title",text:"Explore the gallery",size:"large"},anchor:{output:"HEADLESS-1",edge:"center"},enter:"pop",exit:"fade",duration_ms:2500}
send osd osd.show body={id:"button",scene:{kind:"highlight",rect:{x:240,y:180,w:160,h:48},dim:true},anchor:{window:{id:7,generation:1}},enter:"fade",exit:"fade"}
send osd osd.show body={id:"card",scene:{kind:"card",text:"Choose this button"},anchor:{window:{id:7,generation:1},offset:{x:20,y:280}},enter:"up",exit:"fade"}
send osd osd.show body={id:"arrow",scene:{kind:"arrow",from:{x:260,y:280},to:{x:320,y:228},text:"Click here"},anchor:{window:{id:7,generation:1}},enter:"fade",exit:"fade"}
send osd osd.show body={id:"step-1",scene:{kind:"step",text:"1"},anchor:{window:{id:7,generation:1},offset:{x:170,y:172}},enter:"pop",exit:"fade"}
send osd osd.show body={id:"step-2",scene:{kind:"step",text:"2"},anchor:{window:{id:7,generation:1},offset:{x:20,y:360}},enter:"pop",exit:"fade"}
```

`enter` and `exit` use the shared motion library's `fade`, `up`, `down`,
`left`, `right` and `pop` presets. Exits sample the entrance in reverse.
`duration_ms` is an optional lifetime in milliseconds, including zero;
`null` removes the deadline. For `osd.hide`, an absent `exit` uses the item's
configured exit; explicit `exit:null` removes it immediately.
`pointer_input` defaults to true: the animated drawn bounds consume pointer
input without changing keyboard focus. A see-through part of the item's box,
beside or below a short text's backing, lets it through. The bounds are those
of the last frame: a new item takes input over its whole box until it is drawn,
and a changed text moves the bounds one frame later. `backing` defaults to `"card"`.
Click-through (`pointer_input:false`) requires explicit `backing:"none"`,
which draws text without a card background. Updates validate the combined
item, so switching back to a card also requires pointer input. Opaque items retain input through the entire exit until removal, with no opacity threshold.
Transparent backing requires pointer_input:false and never consumes input, including during exit. Both choices appear in `osd.list`.

Validation precedes mutation. Refusals carry an `error_code`, including
`INVALID_ARGS`, `INVALID_SCENE`, `INVALID_ANCHOR`, `INVALID_MOTION`,
`ALREADY_EXISTS`, `NOT_FOUND`, `BUDGET_EXCEEDED`, `WINDOW_NOT_FOUND`,
`STALE_GENERATION`, `COMP_UNAVAILABLE`, `INVALID_STATE` and `UNKNOWN_ACTION`.
Updating an item that is already exiting is refused; callers can show a new
item after its removal.

Ordinary output captures include the OSD because it is part of the output
scene. Listed-window captures exclude it with all other non-listed surfaces.
There is no recorder band selector here. With no visible items the host
detaches its buffer; no OSD frame timer or surface work remains.
