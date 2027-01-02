# Scene documents: P0 grammar and P1 reload

Design source admission and runtime context errors follow
[Design validation timing](design-validation.md).

Baseline: `881e405162dc42a20361cce53a68ffe1f7225c39` (2026-11-09).
This describes the parser, loader and generic `viu --host` separately: accepting
a port does not prove that every renderer implements it. The schema is in
`libraries/scene/src/schema.rs`, function `schema`; the current host dispatch is in
`engines/viu/src/runtime.rs`, function `dispatch_inner`. Later parity phases must update this baseline.

## Directory and lifecycle

The catalogue is `share/scenes/`; installations live at
`$SCENES_DIR/<name>/`, defaulting to `$XDG_CONFIG_HOME/mix/scenes` (or
`$HOME/.config/mix/scenes`). The loader is a `mix --serve` citizen named
`scenes`, targeting `shell` by default. It locks the root. Catalogue discovery
uses `SCENES_TEMPLATES`, then `MIX_SHARE/scenes`, then `MIX_ROOT/share/scenes`,
then a repository ancestor. (`engines/viud/scripts/scenes.mix:10`,
`engines/viud/scripts/lib/scenes_io.mix:38`.)

| File | Contract and evidence |
|---|---|
| `scene.mix` | Required regular file, at most 262144 bytes; envelope name must match directory. `engines/viud/scripts/lib/scenes.mix:544` |
| `template.conf.mix` | Required strict-data map, at most 65536 bytes. `title` supplies display title; metadata is not a capability sandbox. `engines/viud/scripts/lib/scenes.mix:566` |
| `behaviour.mix` | Optional regular executable Mix source, at most 262144 bytes. Its presence, rather than the metadata's behaviour label, determines execution. Requires citizen `scene-<name>`, with name at most 25 characters and no underscore. `engines/viud/scripts/lib/scenes.mix:573` |
| Local helpers | Behaviour may `require` files beside itself using `SCENE_DIR`; shared helpers come from `SCENES_LIB`, default catalogue `/lib`. `engines/viud/scripts/lib/scenes_io.mix:79`, `engines/viud/scripts/scenes.mix:14` |
| Settings | No generic scene settings schema or binding root is installed by the loader: the candidate reads the three files above. `content.settings` is a widget object port, not a scene settings service. `engines/viud/scripts/lib/scenes.mix:544`, `libraries/scene/src/schema.rs:131` |
| Loader state | `state.conf.mix` records enablement, origins, recovery and forks; unreadable state blocks destructive writes. At most 128 scenes. `engines/viud/scripts/lib/scenes.mix:360`, `engines/viud/scripts/lib/scenes.mix:384` |

Behaviours run in their scene directory as unrestricted `mix --serve`, with
`SCENE_NAME`, `SCENE_GENERATION`, `SCENE_DIR`, `SCENE_HOST`, `SCENES_SERVICE`.
They are children terminated with SIGKILL on invalidation. No declared
`requires` capability enforcement exists at this launch boundary.
(`engines/viud/scripts/lib/scenes_io.mix:81`,
`engines/viud/scripts/lib/scenes_io.mix:89`.)

Catalogue metadata additionally reads description (truncated to 200 characters),
hidden, recommended, numeric order and string-list requires; it reports
installed_as. Requires is display metadata. Other metadata keys are not a
generic settings contract. (`engines/viud/scripts/lib/scenes.mix:1565`.)

On install and reset, the optional `templates` map in `state.conf.mix`
records template identity and SHA-256 digests of the rewritten staged files,
including a separate digest for shipped settings defaults. Malformed optional
records are discarded without invalidating enablement or origins.
The reset transaction captures that template baseline before carrying user
settings; its separate placement fingerprint includes the carried bytes.
Repeated default changes therefore never enrol a user edit as a default.
Loader startup and `scenes.upgrade {}` reconcile recorded origins. Unedited
copies refresh through the reset transaction with a recovery backup.
Untouched settings follow changed template defaults; edited settings are
copied byte-for-byte (legacy records without a settings digest conservatively
carry settings). Edited settings over 256 KiB refuse the refresh without
changing the original. Settings are excluded from code edit detection. Helpers
and assets are included. Forks and scenes without a shipped origin remain
user-owned.

An unrecorded copy is enrolled only when it equals the freshly staged
template. Other unrecorded or edited copies remain in place and inventory
reports `stale: true` with an `upgrade` comparison/reason. Scene Editor marks
these as "template updated: Reset or Keep"; keeping the copy requires no
action. Close Ced buffers for a copy before refreshing it. The loader checks
for open buffers and rechecks disk digests after staging under its writer
lock. After swapping, it verifies both the backup and replacement: a save to
the old copy restores that copy and flags it; a save into the replacement is
retained and flagged. When restoring the original, the replacement is moved
to `.recovery/review-*` rather than deleted, even when both copies were saved.
These review copies are excluded from the automatic cap until reviewed and
removed by the user. Optional `reviews` state keeps the stale reason naming
both locations across restarts; the same recovery path handles crashes
before or after restoring the original. Directory moves atomically refuse
overwrite if another save creates a restore destination.
Inventory exposes the actual refusal reason and only
top-level comparison digests. Recovery retains at most 16 completed backups
across scenes, newest first, while protecting unfinished transaction backups.
Prune failures are warnings in `recovery_prune_error`, not reset failures.
Settings files use the same symlink refusal and before/after identity checks
as other fingerprinted files.

The backup is checked again after replacement verification. Successful
upgrades retain the backup's expected fingerprint in optional `backup_records`
state. Later writes through an inode held across rename are detected before
pruning and move that backup into protected review storage. Ordinary backups
are eligible for pruning only after a loader restart and ten minutes without
a tree change; the target of 16 may temporarily be exceeded during that quiet
period. The fingerprint and quiet time are rechecked at deletion.

Inventory reports `review_usage` (count and bytes), both globally and per
scene. A scene with eight retained copies or 64 MiB of retained data refuses
new upgrades with `SCENES_REVIEW_LIMIT`; existing copies are never deleted
automatically. To resume, compare the current scene and every saved location
named by its stale reason, merge or copy out edits to keep, then manually
remove only the reviewed `.recovery/review-*` directories. The next upgrade
recomputes usage; deleted review references are dropped when reading state.
Backup transaction identities cannot reuse an existing backup, recorded
fingerprint or retained review prefix.

Backup capture, Ced guarding, post-swap verification and durable fingerprint
registration live in the common swap path for upgrade, reset, editor reset
and promote. Removal and promotion's retired sandbox use the same backup
registry and quarantine checks. A sandbox changed after staging is retained
rather than silently discarded during promotion.

Per-scene review paths are rebuilt from directory names as well as state, so
a failed state write after quarantine cannot hide retained data. Recovery
always keeps copies even above the admission thresholds; inventory reports
`over_limit` and a warning in that case. Crash-loop and disabled status take
precedence over the stale marker in Scene Editor; stale details remain visible.

Pruning retains a residual check-to-unlink window: an unsynchronised external
writer can change an inode after the final fingerprint/quiet-time checks and
before recursive deletion. The restart and ten-minute quiet floor narrow this
risk; they cannot eliminate it without a save lock shared by all writers or
a stronger native deletion primitive. Ced buffer guards protect the mutation
routes, but do not authenticate or lock arbitrary external writers.

Template metadata may declare `settings_schema`, a field-spec map accepted
by Mix `validate`. Carried settings must parse as strict data and satisfy
that spec before refresh; a mismatch flags the installation and retains its
files. Metadata `requires` lists service dependencies, not settings fields.
The buffer guard always queries the canonical `ced` service.

## Document grammar

Minimal document (the outer four-backtick fence here is documentation only):

````text
---
scene: 1
name: hello
citizen: scene-hello
window: {"kind":"edge","edge":"bottom","panel":"hello"}
model: {"label":"Hello"}
---
```mix
root: {widget: text, text: '= $model.label'}
```
````

Source begins with literal `---\n`; headers are unindented `key: value`
lines ending at `\n---\n`. A header starting with `[` or `{` must be JSON,
not Mix map syntax. Required headers are `scene: 1`, `name`, `citizen`;
`window`, `subscribe`, `targets`, `model`, `key_focus` are JSON-valued optional headers.

`key_focus: "host"` is the default and keeps native focus traversal and
activation. When Enter or Space activates a focused control such as a button,
link or menu item, the host withholds all Enter and Space presses in that
input batch from `viu.key`. This includes modified presses such as Ctrl+Enter.
When Alt+Space opens the window menu, the menu consumes it before the focused
button or app can act. Otherwise Alt+Space follows the usual activation rule.

With `keyboard_events` enabled, the app still receives unconsumed presses
when nothing has focus or the target has no keyboard click action, as with
the picture canvas or a slider. A drag value enters edit mode on focus.
Enter ends editing and Space leaves the editor open.

egui's click report has no widget ID. If another control reports an action
click in the same batch as Enter or Space on a click target such as the
picture canvas, the host can mistake that report for keyboard activation
and withhold the key. A primary pointer click in the batch leaves key
delivery unchanged because the click source is ambiguous.

With host focus and `keyboard_capture`, the scene takes the remaining keys
it subscribes to before widgets draw. An open window menu handles its keys
before capture. A menu bar drawn afterwards cannot use captured keys.

`key_focus: "app"` gives the Mix app its content focus:
Tab, Shift+Tab, Space and Enter (also with Shift) arrive as `viu.key`, without
host traversal, widget activation or a host focus ring in the content.
The declaration enables reserved key delivery without requiring `keyboard_events` in
the model. Real keyboard input and drive `ui.key` use the same input route.
Modified Enter and Space outside that reserved set follow the same native
activation rule as under host focus, including on a focused menu row.
Presses reserved for the app before widgets draw survive a native activation
in the same batch. A native menu or Alt+Space suspends that reservation for
the whole batch, even if the window menu cannot open.
Other keys, pointer input and opt-in `viu.text` retain their existing behaviour.
CSD controls and Alt+Space's native window menu retain their own behaviour
while a native menu is open. A parked header focus cannot steal app keys.
Ownership is fixed when each input batch enters the host; a scene change
accepted during that batch applies to the next batch.
A reserved press in a batch whose frame never reaches app dispatch (for example,
while an error surface is up) reaches neither the app nor a widget and is not replayed.
Values other than `"host"` and `"app"` are scene errors (`enum-value`).
App mode with host text fields and app focus exposure through drive or
accessibility are outside this contract.
Exactly one `mix` fence supplies a map of node IDs to node maps. Each node
needs a string `widget`; every other key is a port. `@` is reserved for
generated instance IDs. (`libraries/scene/src/envelope.rs:28`,
`libraries/scene/src/lib.rs:395`.)

Scene names follow `[a-z][a-z0-9-]{1,30}`. A scene that ships
`behaviour.mix` is limited to 25 characters, because its citizen
`scene-<name>` must fit noded's 31-character service names; a longer name with
a behaviour is refused at install with `SCENES_BUS_NAME`
(`engines/viud/scripts/lib/scenes.mix:17`, `engines/viud/scripts/lib/scenes.mix:577`). The core envelope replaces a
duplicate header with its last value, whereas the loader refuses duplicates;
author each header once. (`libraries/scene/src/lib.rs:955`,
`libraries/scene/src/envelope.rs:73`,
`engines/viud/scripts/lib/scenes.mix:105`.)

Fence contents use strict data: optional top-level braces, newline/comma
separators at top level, comma separators inside maps/lists, trailing commas,
bare or quoted keys, bare word string values, `nil`, booleans, f64 numbers,
quoted/raw strings and heredocs. Duplicate map keys fail. No variables,
calls, interpolation, command substitutions or semicolons execute here.
Use raw strings for binding source containing interpolation syntax.
(`libraries/strict/src/lib.rs:5`, `libraries/strict/src/lib.rs:28`.)

There must be a node `root`. Children reference IDs, never inline node maps.
Cycles, dangling children and multiple parents fail; unreachable nodes warn.
List row roots and descendants are templates. Legacy `{cells[N]}` substitution
is confined to template `text.text` and `image.src`; index validity is checked
against available cells. (`libraries/scene/src/lib.rs:608`,
`libraries/scene/src/lib.rs:743`, `libraries/scene/src/lib.rs:988`.)

Window metadata has `kind: edge|dialog|toast` (header defaults to edge),
`edge: right|left|top|bottom`, optional string title, numeric nonnegative
`w`/`h`, and chrome. Edge windows also take an optional static string
`panel`, the page id the scene mounts on (default `scene-<name>`); it is a
header key handled by the core and the loader, not a `window` node port.
Dialog requires w/h in 240..2048 and forbids edge/panel;
toast also forbids edge/panel. Window nodes and headers must agree on the authored kind/edge/title/w/h/chrome values (before defaults).
For toasts, `w` is the width and `h` is the maximum height, not a fixed size.
The shipped toast caps at 240 logical pixels (`share/scenes/toast/scene.mix`);
the host also caps it to the output height minus two 16-pixel margins.
Each `shell.toast.show` supplies the content height, and reloads preserve it
within the authored cap. Text gives up space before the header and action row.
Managed pages and edges must be static. The loader reserves dialog/toast for
the editor and shipped system scenes, and reserves page `scene-editor`.
(`libraries/scene/src/lib.rs:232`, `libraries/scene/src/lib.rs:249`,
`libraries/scene/src/lib.rs:750`, `libraries/scene/src/lib.rs:300`,
`engines/viud/scripts/lib/scenes.mix:551`, `engines/viud/scripts/lib/scenes.mix:556`.)

## Widget ports

`dialog-form` controls keep their text inside the widget. `initial.field`
seeds a string field when `initial.instance` changes; re-rendering the same
instance preserves edits. Opening focuses the field and selects its text for
replacement. Keyboard focus belongs to the application window.

Focus is taken once per instance: the first enabled field, otherwise an
enabled non-destructive default choice, otherwise the first safe control.
Clearing focus does not reopen that focus scope. Closing or removing the
dialog restores the control that had focus before it opened. Every field
has an accessible name (`field_label`, then the widget label or prompt).

The optional boolean property `required:true` disables the default choice
for empty or whitespace-only text, including Enter. The optional `max_len`
property limits Unicode characters. Both may also be supplied in `initial`
or on individual `fields` rows. An app's `initial.field_error` (or a row's
`field_error`) is shown under the field and blocks the default choice until
the app clears it. Disabled defaults explain the refusal in their tooltip
and accessible description; `ok_reason` explains an app-disabled default.
Choices may declare `destructive:true`: Enter never activates them, even
when focused; pointer activation remains available. `on_intent` receives
`action:"answer"` with `{choice, instance, value, field}` on a non-cancel
choice: `value` is the text and `field` is its compatibility alias. Multi-field
forms return a `fields` map keyed by field id. Cancel, Escape and close omit
all text. Change `instance` when opening a fresh dialog or changing the
record edited by a multi-field form.

Typing, cursor movement and selection emit no application events. The
optional boolean `live:true` property (or dynamic `initial.live:true`) opts
into in-process `edit` intents for search while typing. Dopus command search
and the shared macro catalogue use this opt-in; ordinary forms do not.
App-hosted intents dispatch directly to the embedded Mix runtime. Scene-hosted
intents use the Bus, so live editing belongs in app-hosted behaviours.

Notation: `!` required; `?` optional with no default; `=v` default. Types:
`s` string, `n` number, `b` bool, `l` list, `o` object. Numeric ports below
are nonnegative unless noted; `row_height` is strictly positive. These are
schema ports. The schema has twenty entries including window. Both
`input` and `text_input` are aliases for field.

| Families | SceneView (apps, chooser, OSD) | SceneUi (panel, popups, toasts) |
|---|---|---|
| window | Reads the header. Rejects a window node in content. | Uses the header with a node fallback for surface placement and chrome. |
| column, row | Measured layout, last-child stretch and toolbar fitting | Flex layout with optional omission and cross-axis alignment |
| grid | Content weights, equal heights and row rules | Equal tracks, skips missing children |
| text | Spans, number tracks, font and spacing overrides | Single-line fit, capped wrapping |
| button | Shared face, inline placement, click and context events, file drag | Shared face, flex placement, click and context events |
| field, toggle | Widget intents, toolkit switch | Local drafts, animated toggle |
| list | Viewport, stick-to-bottom and scroll target | Row cells, max_rows, row_fit and empty suppression |
| image, spacer | Scoped images, default icon size 24, default gap 8 | Prepared assets, default size 16, unsized spacer grows |
| drawing, section, content, panes, sides, control, dock, band, split | Supported | Drops the whole subtree after validation, including hit targets |

See `libraries/viu/src/view.rs` and `engines/viu/src/view/{flex,paint}.rs`.
The ten shared families can produce different boxes and pixels.

| Family | Ports | Evidence |
|---|---|---|
| window | kind:s! (edge/dialog/toast), edge:s=right, title:s?, w:n?, h:n?, chrome:b=true; header-only `panel:s?` on edge windows (see above) | `libraries/scene/src/schema.rs:94`, `libraries/scene/src/lib.rs:300` |
| column | children:l!, gap:n=0, padding:n=0, fill:b=false, align:s=stretch, height:n?, radius:n?, background:s?, scroll:b=false, stretch_last:b? | `libraries/scene/src/schema.rs` |
| row | children:l!, wrap:b=false, gap:n=0, padding:n=0, fill:b=false, align:s=start, height:n?, radius:n?, background:s?, hover:s?, on_click:s?, activate_on_press:b=false, on_hover:s?, on_leave:s?, on_context:s? | `libraries/scene/src/schema.rs:158` |
| section | children:l!, titles:l!, frame:s=plain (plain/dock), on_change:s?, actions:l?, on_action:s?, focused:b? | `libraries/scene/src/schema.rs:122` |
| content | children:l!, settings:o={}, scroll:b=true, surface:s=panel (panel/editor), keyboard_scroll:o? | `libraries/scene/src/schema.rs:131` |
| panes | children:l!, left_fraction:n=0.18 (share of the width), right_fraction:n=0.42 (share of what the left pane leaves; both hold when the window changes, and only a moved divider sends `on_change` with `left` and `right`), right_visible:b=true, clip:b=true, focus:s=center (left/center/right), on_change:s?, compact_below:n?, narrow_below:n?, narrow_left_range:l?, narrow_right_range:l?, keyboard:b=false, focus_targets:o?, pane_labels:o? | `libraries/scene/src/schema.rs:138` |
| sides | children:l!, wrap:b=false | `libraries/scene/src/schema.rs:154` |
| text | line_height:n? (0.1..4096), letter_spacing:n? (-100..4096), spans:l?, number:o?, text:s!, size:n=13 when fit is absent, fit:o? ({min, max}), bold:b=false, mono:b=false, font:s?, mono_font:s?, weight:n?, color:s?, elide:b=false, wrap:b=false, max_lines:n=3 (integer 1..1024), width:n?, fill:b=false, hidden:b=false, align:s=left (left/center/right) | `libraries/scene/src/schema.rs` |
| field | value:s!, placeholder:s?, width:n?, fill:b=false, password:b=false, search:b?, invalid:b?, rows:n?, field_style:s? (shared/legacy), on_change:s?, on_submit:s? | `libraries/scene/src/schema.rs:198` |
| button | label:s!, tone:s=normal (normal/danger/primary), button_size:s=md (sm/md/lg), button_style:s=standard (standard/panel/pill), selected:b?, exclusive:b?, activate_on_press:b=false, outline:s?, outline_width:n?, outline_offset:n?, enabled:b?, icon:s?, icon_with_label:b?, icon_size:n?, width:n?, height:n?, on_click:s?, on_context:s?, context_menu:l?, drag_paths:l? (app windows only; see scene-widget-adapter.md, "Dragging files out of a window") | `libraries/scene/src/schema.rs:207` |
| toggle | value:b!, label:s!, on_change:s? | `libraries/scene/src/schema.rs:225` |
| list | rows:l!, row:s!, row_height:n?, row_fit:b=false, scroll:b=true, gap:n=0, max_rows:n? (>=1), fill:b=false, hidden_if_empty:b=false, on_click:s?, on_context:s?, context_menu:l?, flow:s? (vertical/horizontal/wrap), align:s?, viewport:b?, stick_to_bottom:b?, scroll_to:o? | `libraries/scene/src/schema.rs:230` |
| image | src:s!, w:n?, h:n?, color:s? | `libraries/scene/src/schema.rs:251` |
| spacer | size:n? | `libraries/scene/src/schema.rs:257` |
| drawing | primitives:l!, w:n?, h:n?, color:s?, sample_time:n?, shadow:o?, motion_profile:s? | `libraries/scene/src/schema.rs` |
| control | definition:o!, on_intent:s? | `libraries/scene/src/schema.rs:258` |
| grid | children:l!, columns:n/s! (integer 1..16 or auto), identity:s?, column_gap:n=12, row_gap:n=3, min_column_width:n=0, content_columns:b? (size columns by content), row_rule:s? (colour of a rule after every row) | `libraries/scene/src/schema.rs:262` |
| dock | children:l!, focused:b?, placements:o!, clip:b?, on_change:s?, outline:s?, outline_width:n?, outline_offset:n?, passthrough_single:b=false, focus_target:s? | `libraries/scene/src/schema.rs:277` |
| band | children:l!, groups:o! | `libraries/scene/src/schema.rs:287` |
| split | children:l!, ratio:n=0.5, axis:s=horizontal (horizontal/vertical), divider:n=6 (>=1), minimum:n=0.1, maximum:n=0.9, on_change:s?; ratio/minimum/maximum <=1 | `libraries/scene/src/schema.rs:291` |

A button's required `label` names it for screen readers even when only an
icon is visible. Set `icon_with_label: true` to draw both. A label wraps
inside its allocated width after reserving the icon and gap. At large text
sizes a button can grow above its authored height to fit the label.

Use `selected: true` or `false` for a model-owned choice. The button
reports selection to accessibility and never flips the value itself.
In a set with exactly one choice, set `exclusive: true` on each button.
Only the selected button has a resting fill. The others fill on hover.
`button_style: pill` rounds the ends to half the shorter side. Pressing
uses the full accent and its paired ink. Keyboard focus has its own ring.
With `activate_on_press: true` the primary press emits one click with
`activation: "pointer"`. Release emits nothing more. Enter and Space
activate once and a right click uses the context menu or `on_context`.
A disabled button cannot activate.

Rows, columns, buttons and app docks accept `outline_offset` alongside
`outline` and `outline_width`. Use a signed logical length from −1024 to
1024 or a design size in that range. Zero retains the original stroke
box. For example, `outline_offset: 2` expands it by two per side and
`-2` insets it. The ancestor clip still applies. Layout and hit bounds
stay fixed.

In shell furniture, for a vertical list with `scroll: false`, `row_fit: true` measures each row
at its available width and uses an authored `row_height` as a minimum.
Fixed-height rows default to `design.control_small`. Wrapped text's
`max_lines` caps its measured height and elides the last line with `…`.
Hidden templates take no space; gaps separate the remaining rows. The list
expands to its content (ignoring `max_rows`) and an enclosing scrolling column
owns scrolling. Scrolling and horizontal lists retain their existing row
sizing even when `row_fit` is true. Omit the key to retain fixed-height rows.

A scrolling column that stays on screen keeps its place when the model
changes, unless its `scroll_key` changes too. Set one when some changes put
other contents in the column. In a panel any new key starts at the top; the
launcher's is its tab and search text. In an application window the key also
names the place that is saved and restored.

The application SceneView accepts known `icon:` names, the bundled
`brand:cyclops` SVG, and retained `raster:` handles supplied by its native
raster store. Display dimensions are 1..16384 logical pixels. File paths are
admitted by the owning app before painting: Deck confines PNG/JPEG/AVIF files to
the deck directory, decodes them under the existing raster budgets at open,
and replaces paths with scoped handles. SceneView never opens authored paths
on the render thread. `scene.validate {source, model?}` now performs the same
SceneView validation as presentation/navigation, including painter support.

`image.color` is optional and binding-capable, like `text.color`. Both use
the shell renderer's colour resolver: hex colours or `panel.background`,
`panel.hover`, `panel.foreground`, `panel.muted`, `panel.selected` and
`panel.selected-foreground`, or a design role as `design.NAME`. Missing or
unrecognised colours use the current foreground ink. Image colour tints symbolic
SVG icons only; full-colour SVGs (including `brand:cyclops`) and raster artwork
retain their original colours.
The schema checks the string type, as it does for `text.color`; colour tokens
resolve at paint time (`node_colour` in `libraries/viu/src/view.rs`).

Additional schema ports (no defaults unless shown). SceneView handles slots,
reserved height, clipping below a threshold, radial fills and outline width.
SceneUi honours optional children and align_self, clips scrolling regions
and paints a fixed-width border. Both support inset backgrounds and tooltips.

| Applies to | Ports | Evidence |
|---|---|---|
| Every non-window | window_slot:s, slot_only:s, hidden:b (text already defaults false), optional:b? (one child per row or column), clip:b, enabled:b, clip_below:n, align_self:s (auto/start/center/end/stretch), grow:n, shrink:n, basis:n, min_width:n, max_width:n, min_height:n, max_height:n, reserve_height:n | `libraries/scene/src/schema.rs` |
| row/grid | equal_height:b? | `libraries/scene/src/schema.rs` |
| row | cross_align:s (start/center/end; cross-axis only, optional in both painters), packing:s (normal/toolbar), end:s, fit:l, flex:s | `libraries/scene/src/schema.rs:352`, `libraries/scene/src/schema.rs:367` |
| row/column/button | tooltip:o, tip:o | `libraries/scene/src/schema.rs` |
| row/column | background_radials:l, outline:s, outline_width:n, outline_offset:n, context_menu:l | `libraries/scene/src/schema.rs` |
| row/column | background_inset:l? (four finite lengths in top/right/bottom/left order; background only), scroll:b, justify:s (start/center/end/between/around/evenly), bar:s, padding_x:length, padding_y:length, native_spacing:b, native_frame:b, group_frame:b, group_title:s, group_key:s, scroll_key:s, scroll_ready:b, reserve_panel_after:b, row_gap:n, column_gap:n, padding_top:n, padding_right:n, padding_bottom:n, padding_left:n | `libraries/scene/src/schema.rs:436` |

In shell furniture, `text.fit` takes the place of `size` for a single line.
Give the text at least one definite axis, such as a fixed width or space
allocated by its parent. The free axis follows the fitted line. The host
scales both bounds with the text style and chooses the largest whole pixel
size that fits. Width stops shrinking the font at the scaled minimum, where
`elide` can shorten the line. Height can reduce the size below that minimum.
The design's line height applies.

In SceneUi, a row or column with a definite main axis can mark one child `optional: true`.
The child goes when the children cannot fit that axis with fitted text at its
scaled minimum. A column whose `scroll` is on or bound cannot have an
`optional` child, because children outside the viewport can scroll into view.
A bound `scroll` counts as on whatever its value, because the check runs before
the scene has a model. A row can have one, since `scroll` does not move its
children.
A box with its own width (or height, in a column) counts at
that size, and a box with a maximum counts at no more than that, even if its
children spill out of it. A column or list that scrolls counts at the height the
layout gives it. An optional child cannot use `fill` or `grow`. The omitted
child reads as hidden in `shell.scene.layout`.

Marking a child `optional` does not change how the room is shared: the layout
runs as usual, and the child goes if that leaves it less room than its children
need. An optional box that may shrink below its children can therefore go while
a neighbour with a `basis` still has room to spare. `min_width: 0` allows that,
and so does `fit` text inside the box. Without either, a neighbour that can
shrink gives way first.

This clock uses the pill's 40 px height to fit the time, with any remaining
height available to the date. The tooltip still shows the date if the line
is omitted.

```mix
root: {widget: "row", height: 52, align: "center", children: ["clock"]}
clock: {widget: "row", height: 40, padding: 8, align: "center", children: ["clock_lines"], tooltip: {title: "Sunday 27 December"}}
clock_lines: {widget: "column", align: "center", children: ["time", "date"]}
time: {widget: "text", text: "9:59", bold: true, fit: {min: 15, max: 19}}
date: {widget: "text", text: "Sun 27 Dec", size: 11, optional: true}
```

SceneView rows with visible descendants outside the measurable families (text,
image, drawing, spacer, field, button, control, row, column and grid) use native
layout fallback: the row's `cross_align` and its children's `shrink` and `basis`
are ignored.

`equal_height: true` on a SceneView row or grid opts into natural row-height
stretch. Each grid row is independent; row children are top aligned. Put
`stretch_last: true` on a column cell to grow its last visible child into the
remaining height, preserving the authored gaps and earlier cards. Without it,
the cell itself stretches. These boolean ports have no defaults. Assigned
lengths are clamped to 0..1e6 and natural measurements use the bounded
node-keyed cache. Remove fixed column heights when using natural equal rows.
See `apps/deck/examples/equal-rows.scene.mix`.

Children with an authored `height` keep that height, including padding, and
contribute to the natural row maximum. `height` on a column is its inner
content height; it takes priority over a parent assignment. Parent stretch
assignments are outer heights, so both `justify` and `stretch_last` subtract
the column's padding before calculating spare content space. When combined,
`stretch_last` wins over column `justify`. Row `equal_height` wins over
`justify: "between"` and `wrap: true` packing on measurable rows: an
`equal_height` row is a single, unwrapped row. Height caches include the
node/instance route, descendant content and visibility revision, width,
display scale, font state and palette. Revision hashes are prepared when the
scene/model changes; no descendant walk is added to settled frames. The
revision uses iterative descendant hashing with a visiting set: each node
is finalised once and each edge is visited once, and unrelated card keys
stay warm. There is no hash depth cutoff or call-stack recursion, even for
malformed cyclic graphs. Scene validation
rejects child cycles; the SceneView painter stops below depth 128 (nodes
called with depth greater than 128 emit no content). The revision still
includes nodes beyond that paint limit.

The `legacy-*` paint preset namespace and drawing `motion_profile:
"legacy-sting"` are internal host protocols for frozen sting playback. Scene
hosts may resolve them; deck documents cannot author them. The deck loader
selects them only for `kind: "sting"`, including every entrance and its
drawing effects. Ordinary drawings default to current presets. Drawing
`motion_profile: "current"` is the other supported internal selector.

Row align also accepts baseline (direct text children in SceneView). Column and list align accept start/center/end/stretch. cross_align never changes main-axis alignment or child order; when absent, each painter retains its existing path's cross placement. Column justify distributes only with an authored height or a stretch assignment; between/around/evenly retain main packing when any visible child is not direct text. Padding and outline lengths have a finite 1e6 ceiling in validation and paint. `length` accepts
nonnegative finite numbers or `design.bar_inset`, `design.bar_padding_y`,
`design.tool_margin`. The schema appends duplicate scroll/clip declarations;
do not interpret duplicates as separate ports. `describe` returns path, type,
mutable, sensitive, description, enum/default/min/max; field.value is sensitive.
(`libraries/scene/src/schema.rs:90`, `libraries/scene/src/schema.rs:322`,
`libraries/scene/src/schema.rs:402`, `libraries/scene/src/schema.rs:510`.)

Two current inconsistencies: bound length ports fail binding-type because
the binding coercer does not handle length; a family-less host describe lists
only ten families, although an explicit family query reaches the full schema.
(`libraries/scene/src/bindings.rs:509`, `engines/viu/src/store.rs:33`,
`engines/viu/src/store.rs:530`.)

Explicit grow/shrink/basis conflicts with authored fill (even false), spacer
size, or fixed row height. A field with `fill: true` grows along the parent's
main axis (width in a row, height in a column); a stretching parent also
stretches its cross axis. This is the same flex sizing used by non-wrapping
text and lists. Wrapping text in a column instead keeps its measured line
height and stretches horizontally. Without fill or width a field keeps its
160 px width and natural line height (a stretching row may stretch its height).
Authored field fill (even false) cannot coexist with an explicit width,
including a bound width. Text retains width plus fill for v0 document
compatibility (see `libraries/scene/tests/fixtures/conformance.scene.mix:11`);
its width is the same flex width, not a separate wrapping width. Field fill
is newly admitted and requires one sizing intent, without changing that text
contract. Min width/height cannot exceed max; list max_rows
cannot coexist with max_height. Rows are objects containing unique nonempty
string id and string-list cells (additional fields can be read through item).
(`libraries/scene/src/lib.rs:329`, `libraries/scene/src/schema.rs:530`.)

## Comparing scene renders

Run from a clean checkout on a build worker with Mix on PATH and Mesa
llvmpipe available. The two commits must exist in the worker's Git history.

```text
mix tools/scene-pixels.mix list
mix tools/scene-pixels.mix prove
mix tools/scene-pixels.mix --keep captures --filter volume HEAD~1 HEAD
```

`prove` captures twice with the same build. It checks a one-unit change to
the red channel at (3, 5) on a copy. The two-revision command uses A as
the reference. Both builds receive the invoking checkout's scene sources,
models and test adapter. This isolates renderer changes and lets A predate
the harness. Use the same worker for both sides.

Scratch files and archive builds are removed even on failure. Pass
`--keep DIR` to retain captures and reports in a new directory.
It contains PNG and JSON files named by
scene, model, width, host and sample. `revisions/report.json` lists every
difference with paths to both pictures, changed pixel count, inclusive
physical pixel bounds and maximum absolute channel change (0–255, including
alpha). A geometry-only change also fails. Compare the matching JSON files
for logical rectangles, paint clips, interactive regions, accessible names,
roles and focusable nodes in accessibility tree order. Before egui establishes
layer order, the first frame records anonymous clips and hit rectangles in
sorted order, retaining duplicates. Pixel comparison always uses the original
paint order. `hosts/report.json`
compares SceneView with SceneUi on the shared specimen and Volume at B.
Those differences are informational.

The matrix samples three widths per scene. Narrow uses 2× and large type,
normal uses 1.5× and long labels, wide uses 1× and reduced motion with an
error where available. Otherwise wide repeats the populated model. Light
and dark alternate. The first frame and settled frame are followed by one
pointer hover, press, Tab or wheel input. A scene without a corresponding
target can ignore that input. The filter matches part of a scene name.

These samples omit the full cross product, live services, external files,
terminal processes, compositor surfaces and timing between sampled frames.
The editor and terminal use fixture content and handles. All captures use
the repository fonts, a fixed egui clock and the same software GL renderer.

## Pure bindings and model patches

A string port beginning with `=` followed by whitespace is compiled as one
expression; `=` alone is an empty expression error. `=foo` and a leading
space before `=` are literals. A bare `=` is also a literal (for an equals
key label); `= ` still refuses as an empty expression.
`== text` escapes the literal `= text`.
(`libraries/scene/src/bindings.rs`.)
`children`, `row`, `widget` cannot bind. Only `$model` and template-only
`$item` roots are allowed. There is no `$src`, `$instance`, sources declaration
or structural `repeat`. The nineteen-family schema has no repeater.
(`libraries/scene/src/bindings.rs:155`, `libraries/scene/src/bindings.rs:199`,
`libraries/scene/src/bindings.rs:222`, `libraries/scene/src/schema.rs:284`.)

Allowed: numbers, strings, booleans, nil, list/map literals, variables,
field/index access, interpolation, unary minus/not/!, arithmetic, comparison,
concatenation, coalescing, ternary and `if … then … elif … else … end`.
No calls (even pure builtins), assignments, loops, handlers, shell or Bus forms.
Precedence low to high: ternary; or; and; comparisons; ??; ..; + -; * / %;
**; unary. Binary operators including ** associate left; ternary associates
right. (`libraries/expr/src/parser.rs:3`, `libraries/expr/src/parser.rs:35`,
`libraries/expr/src/ast.rs:1`, `libraries/scene/src/evaluator.rs:95`.)

`and`, `or`, `??` short circuit and return operands. Missing object fields and
out-of-range indices yield nil; accessing a field on a non-object fails.
Negative indices count from the end. Prefer `..` for text: `+` numerically
adds coercible scalars, otherwise joins scalars, but refuses nil/collections.
Division/modulo by zero fails. (`libraries/expr/src/eval.rs:216`,
`libraries/expr/src/eval.rs:251`, `libraries/expr/src/eval.rs:285`.)

Dependencies use dotted model paths; indexing stops path precision at the
collection, e.g. `$model.rows[$model.index].label` depends on model.rows and
model.index. Patch paths are `model` or `model.a.b`, map keys only, no array
indices or escaping dots. Nil at root resets to {}; nil at a key deletes it;
intermediate maps may be created but traversal through a scalar fails.
Re-evaluate only dependencies equal to, ancestors of, or descendants of the
patch path. (`libraries/expr/src/analysis.rs:71`,
`libraries/scene/src/bindings.rs:273`, `libraries/scene/src/bindings.rs:551`.)

Nil binding results restore a port default or remove an optional port. Wrong
types/ranges produce binding-type. A model patch keeps last-good ports on
individual evaluation failures and reports warnings; layout conflicts refuse
the complete patch. (`libraries/scene/src/bindings.rs:244`,
`libraries/scene/src/bindings.rs:318`, `libraries/scene/src/bindings.rs:494`.)

The host accepts `shell.scene.patch {scene,path,value,generation?}`. A managed
model requires the current nonzero generation. Literal node.port patches
change the authored document and undergo acceptance again. Accepted changes
advance revision and digest. Model patches cannot move a mount.

### Shell scene model publication

Behaviours call `publish_model` with a complete map. The first request for a
scene and generation is `scenes.model {name,generation,value}`. That verb
rejects `base` and `path`. Both publication verbs return
`{name,accepted:true,revision,patch_base}` on success, even for an unchanged
model. Only a numeric `patch_base` enables partial requests. Older loaders
returning just a render revision continue to receive complete maps.

For a change, `scenes.model.patch {name,generation,base,path,value}` carries
the last accepted `patch_base` and one nonempty list of existing map keys.
The runtime chooses the deepest common path covering all changes. Lists
travel whole. Added or removed keys, nulls, empty keys and keys containing
dots require replacing their parent. Changes across top-level keys and
partials no smaller than a complete request use `scenes.model`. The runtime
suppresses equal models when it has an acknowledged base.

The loader checks the generation and base, reconstructs the map and checks
the 262,144-byte limit on the full JSON result. A change sends one
`shell.scene.patch` with path `model` or, for example, `model.clock.time`.
Only the host receipt commits the new map and advances the base. Reloads
and remounts also advance it, even if a restarted host reuses a revision.
If a publish ends without a receipt, the host may still have applied it, so
the loader takes no partial, and skips no equal model, until the host
confirms a whole one. A path has at most 32 keys.
A missing model or stale base returns `SCENES_MODEL_BASE`. On a refused
partial the runtime retries once with the complete map. Errors clear the
cached base. A newer overlapping publish sends a complete map and supersedes
the earlier call so its late reply cannot restore stale state.

Lists instantiate row templates with `$item`; legacy cells substitution runs
after binding evaluation and never reinterprets bound results as substitution
source. A row can contain a list. Bind its `rows` to `"= $item.entries"` on
the outer item. Its row template sees each entry as its own `$item`. IDs must
be unique within each list, so two groups can both contain an entry called
`open`. Nested events and layout rows include an `ancestors` array such as
`[{"list":"groups","item":"today"}]`. Flat replies keep their existing shape.

Both hosts check the whole revision before accepting it. Use at most 500
items per list and 16,384 instantiated nodes across the revision. All rows
share the evaluation deadline. Page long lists, flatten deeper hierarchies
into the inner rows and use separate templates to avoid recursive references.

In a horizontal list an explicit positive `grow` on the template root shares
space between cells after gaps, fixed widths and minimum widths. Use `basis`
for a starting width and `max_width` to cap growth. To keep a growing row at
18 points high, set both `min_height` and `max_height` to 18.

Event ports name a handler on the document's citizen. Interaction bodies are
`{scene,node,kind,value?,item?}`; kinds include click, context, change and
submit. No bound handler means no event. (`engines/viu/src/view.rs:63`,
`engines/viu/src/view.rs:520`.)

## Bounds and diagnostics

| Bound | Current value and evidence |
|---|---|
| Document / core model patch | 256 KiB; 2000 authored nodes; 500 rows/list. `libraries/scene/src/lib.rs:36`, `libraries/scene/src/bindings.rs:253` |
| Strict data nesting | 200. `libraries/strict/src/lib.rs:70` |
| Expression nesting / tree depth | Parser 200; analysed AST depth 256. `libraries/expr/src/parser.rs:15`, `libraries/expr/src/analysis.rs:10` |
| Evaluation | 250 ms across pass, at most 50 ms/expression; constructed string 1 MiB, list 500, map 1024. No step cap in scene adapter. `libraries/scene/src/bindings.rs:18`, `libraries/scene/src/bindings.rs:476`, `libraries/scene/src/evaluator.rs:125` |
| Templates | Shared revision budget: 16384 instantiated nodes and 250 ms across all lists/rows. `libraries/scene/src/bindings.rs:369` |
| Loader | 128 installations; metadata 64 KiB; behaviour/document/model 256 KiB. `engines/viud/scripts/lib/scenes.mix:395`, `engines/viud/scripts/lib/scenes.mix:544`, `engines/viud/scripts/lib/scenes.mix:2189` |

Diagnostics are `{severity: Error|Warning, code:string, line:number,
message:string}`. Core catalogue below comes from
`libraries/scene/src/lib.rs:43`; **port-max** is also emitted by
`libraries/scene/src/schema.rs:436` but is missing from that catalogue.

| Area | Codes |
|---|---|
| Envelope/source | document-too-large, envelope, missing-header, scene-version, invalid-name, fence-count, mix-parse, strict-data, duplicate-id, root-type, node-type, missing-widget, invalid-id, header-json |
| Schema/tree | node-limit, unknown-family, unknown-port, port-type, enum-value, port-min, port-max, layout-conflict, missing-port, dangling-child, child-type, window-kind, row-limit, row-type, invalid-template, cell-substitution, missing-root, multiple-parents, window-disagreement, window-dialog-edge, orphan-node, cycle |
| Bindings/patch | invalid-binding, binding-policy, binding-not-allowed, binding-eval, binding-type, model-path |

Loader failures use uppercase `SCENES_*` and reply rc 10 with
`{error_code,message,context}`; they are separate from scene lint codes.
Behaviour parsing and `mix lint --deny-warnings` gate normal behaviour;
the shipped editor may report lint findings instead. Host validation returns
diagnostics, and watch exposes revision/digest/applied_revision/diagnostics.
(`engines/viud/scripts/lib/scenes.mix:2231`,
`engines/viud/scripts/lib/scenes_io.mix:50`, `engines/viu/src/store.rs:492`,
`engines/viu/src/store.rs:547`.)

## Behaviour refresh replies

Launcher, Network, Volume, Notes and Toast share the `refresh` command.
If a refresh is running, an overlapping request returns rc 0 with
`{"coalesced":true}`. This means the scene will read again. It does not
confirm that the read has finished or the model has been published.
Several requests can share that next read. `launcher.refresh` follows
the same rule.

## Reload and current limits

Filesystem batches reconcile changes to installed scene.mix, behaviour.mix,
template.conf.mix and scene directories; overflow/root/state changes rescan.
Shared catalogue `lib/`, installed user `lib/` and an explicit `SCENES_LIB`
are watched recursively. A helper edit preflights all enabled scenes with
behaviours: computed `require()` paths prevent a complete static import graph,
so this dependency set is deliberately conservative. Helpers are syntax checked
without executing them; unchanged helper checks are cached by content digest.
Scene documents cannot import helpers: the strict-data fence forbids calls,
including `require` (`libraries/strict/src/lib.rs`,
`libraries/scene/src/envelope.rs`). Only behaviours execute Mix imports.
Library batches are filtered by path before hashing; native filesystem batching
and unchanged-signature suppression coalesce duplicate saves. Oversized helpers
and symlinks are refused by both fingerprinting and validation. A signature is
acknowledged only for the preflight it names; writes during commit trigger
another complete pass, with a deferred retry if writes continue.
Watches live on existing parents so catalogue replacement and late creation of
an explicit `SCENES_LIB` remain observable. A refused group does not discard
the rest of a coalesced batch or an overflow rescan: its dependants retain
last-good while unrelated scenes reconcile. Single-scene reload cannot bypass
a standing shared-library refusal.
Editor copy handling is special. (`engines/viud/scripts/lib/scenes.mix`.)

Reconcile checks changed behaviour before mounting. Scene edits load against
the last accepted runtime model (or authored model initially); behaviour-only
edits restart the behaviour. Forced `scenes.reload` rechecks and restarts even
without digest changes. File refusal retains the mounted last-good scene and
a load diagnostic with attempted digest and last-good revision; a later ready
or model publication does not clear that file refusal. Successful load clears
it. (`engines/viud/scripts/lib/scenes.mix:729`,
`engines/viud/scripts/lib/scenes.mix:748`,
`engines/viud/scripts/lib/scenes.mix:2153`.)

This is kill/spawn, without behaviour state hand-off (P1 item 3 is deferred).
Reloading user copies does not copy updated catalogue templates; reset does,
with a recovery copy. Library fan-out validates every candidate first, then
commits a single `shell.scene.load {sources:[{source,model_generation}]}` batch.
The host stages its store and seats and commits only when every load succeeds.
Any preflight or batch refusal leaves every dependent on last-good; restarting
behaviours happens after that commit. Runtime behaviour faults are separate
from revision acceptance and still use the existing crash/restart path.
The loader publishes non-retained `scenes.changed` deltas. Each event has
`instance`, `revision` and `delta: true`. Entries in `scenes` carry a name
and the changed inventory fields. `removed` contains scene names that left
the inventory. A render revision alone does not change the inventory.
`scenes.list {names?, fields?}` returns a scoped snapshot for initialisation
and recovery. The furniture host consumes the diagnostic changes and draws a marked error strip
over last-good content. Clicking opens `scenes.editor.open {scene}`. Successful
reload clears it. The strip does not change the accepted scene layout. It sits at the
foot of a page, and at the top of a toast.
(`engines/viud/scripts/lib/scenes_io.mix:81`,
`engines/viud/scripts/lib/scenes.mix:2053`,
`engines/viud/scripts/lib/scenes.mix:991`.)

`quoin.reload {scope:"scene"|"lib"|"all",name?}` is handled by the `scenes`
citizen. `name` is required for scene scope; lib scope uses the conservative
dependency set above, and all scope covers all enabled scenes. Replies are
`{accepted,revisions:{NAME:REVISION},diagnostics:[]}` or rc 10 with
`{accepted:false,diagnostics:[...]}`. Invalid arguments use `SCENES_ARGUMENT`.
After document commit, a behaviour spawn failure instead returns rc 10 with
`{accepted:false,revisions:{NAME:REVISION},diagnostics:[...]}`: the new
documents are committed, and the diagnostics describe the runtime failure.
`name` must be a string for scene scope and is forbidden for lib/all scopes.
Caller authority is deferred to the later comp-identity work; this change
adds no new caller-authorisation policy.
The existing `scenes.reload {name}` remains available.

`scenes.upgrade {name:"topbar"}` applies the boot upgrade rules to that
installation and reloads only that scene. It carries user settings forward,
retains a recovery copy when it replaces files, and preserves edited scene
code for Reset or Keep. A refused template leaves the last-good scene in
use. Success returns `{name,accepted:true,revision}` and includes `recovery`
when it replaces files. Named upgrades apply the same recovery retention
policy as the boot pass. Refusals return rc 10 with
`{error_code,message,context,recovery?}` and appear in `scenes.list` when
they concern the template. An unknown or missing installation returns
`SCENES_NOT_FOUND`, a non-string name returns `SCENES_ARGUMENT`, a fork
returns `SCENES_NO_ORIGIN`, and a scene blocked by a failed shared library
reload returns `SCENES_LIBRARY`. Use `scenes upgrade NAME` from the terminal
or `quoin.reload {scope:"lib"}` for shared library changes.

`viu --preview DIR [--model FILE]` opens a passive plain window with one
scene. It checks files, metadata and behaviour using the same Mix loader
candidate and native SceneStore acceptance. It uses the authored model as a
stub or a bounded JSON object recording. It checks scene, metadata, behaviour
and model bytes every 200 ms; invalid edits keep the previous content and
show an error strip. It never starts behaviours or dispatches scene actions.
The running binary's own prefix supplies `bin/mix` and
`share/viud/scripts/scene_preview.mix` (release layout in
`tools/apps_bundle.mix`). Only explicit `VIU_PREVIEW_VALIDATOR` overrides the
validator; cwd ancestors and build-machine paths are never executable discovery
sources. Development binaries must be staged with Mix in a common `bin/`
prefix and use that explicit override unless the validator is packaged there.
Preview also
checks libraries through the loader; checker/lint stdout is captured and only
the scene document reaches its stdout transport. The passive error strip has
no editor-action hint; host strips target the configured `SCENES_SERVICE`.
On-screen diagnostic paths are shortened to the basename.

Each page has one output seat; loader loads do not specify an output and
host dispatch selects one. There is no per-output instancing. The host polls
compositor outputs at one-second ticks. (`engines/viu/src/runtime.rs`,
functions `worker_connected` and `topic`.)

Current host limits matter to consumers: scene.layout returns
SCENE_NOT_RENDERED; dialog and menu paths fall through to
NOT_IMPLEMENTED.
Registration does not imply those operations work.
(`engines/viu/src/runtime.rs`, `dispatch_inner`;
`engines/viud/scripts/lib/scenes.mix`, `request`.)

The common scene dispatch (`dispatch_inner`) rejects a present non-string
`edge` or `output` with `BAD_ARGUMENT`, including commands that otherwise do
not use those selectors. `shell.ui.stats` has separate validation: a non-string
`output` returns `ARGUMENT`, and `edge` is ignored.

## Shell panel snapshots

An edge scene can request `shell.launch.token {}` for its latest physical
event, once and within three seconds. The host checks the broker-stamped
local citizen and clears its eligibility when it sends that citizen a Bus
input event. It calls `comp.launch.token {output, edge, surface, generation}`
over the panel reporter connection. The compositor checks the mapped
holder, its reporter identity and a recent Human press to that layer's
Wayland client. Each press can mint one token while the session is unlocked.
The behaviour forwards the token to `apps.launch` and still launches if the
request is refused. Scene-menu selections use a separate layer and launch
without token-based focus. A click gives a bar the keyboard, so the host adds
`release_serial`, the Wayland serial of that press: if it is still the newest
press, the mint gives the keyboard back, as `comp.panel.focus` does. The host
leaves it out while a page is open on the edge: a page gives the keyboard back
when it closes.

The compositor's `comp.panel.focus {output, edge, surface, generation?, acquire, release_serial?}`
is a one-shot keyboard request (`acquire: true`) or release (`false`). It does
not change the panel mode, reserved area or OnDemand interactivity. Only the
edge's registered reporter may request it, with the matching report generation
and reported namespace on that output. The namespace must resolve to the edge's
live mapped layer, owned by the same Wayland client. Unknown identities, dead
or foreign layers, stale reporters and unavailable keyboards are refused without
moving focus. Session lock and grabs retain authority.

On release, `release_serial` names the Wayland press that closed a page.
The scene passes it to the loader, which includes it in the closing
`shell.panel.hold`. Escape supplies its own key serial. A newer button press
on the returning layer supersedes the release, including one deferred by a
grab. Typing after Escape leaves the return intact.

If a button brought the keyboard to a bar and its release triggers no action
or page, the bar returns the keyboard with that button's press serial. A
keyboard grant stays with the bar.

The compositor keeps ownership and recency rules. The current layer incarnation
can receive authority from pointer enter, button, key, touch down/up or operator
`comp.input.*`. Physical pointer motion, touch motion and scroll over a panel
never create authority. Its
input serial must be strictly newer than input elsewhere and the
latest primary keyboard focus change, whatever the activation origin. A grant
consumes that authority even when focus was already in the layer; a restore
also requires fresh input before another grant. This gates pinned-transition
grants too; interactivity stays OnDemand. Geometry repair and stationary mapping
do not create input authority. All native focus-moving paths use the shared
dispatcher focus hook and the actual focus serial.

An explicit grant can also spend a button press, key press or touch down from
a sibling layer. Both layers must have live owners matching their respective
Wayland clients, equal known Wayland peer PIDs, and the same unstalled reporter
on the same broker connection. A keyboard move to the sibling on that press
preserves the press's authority. Motion may confirm delivery to the current
layer, but enter, motion and scroll cannot record a sibling press. A grant
spends the sibling's press.

The scene host requests focus once a press- or key-opened panel finishes
revealing if the scene specifies a field in `window.autofocus`. On acceptance
it focuses that field. Hover reveals leave keyboard focus where it is. Closing
the opened panel restores the prior window, including when a second press on
the opening panel initiates the close or the panel changes pages first. A
local scene behaviour can pass `autofocus:true` to `scenes.open` or
`scenes.toggle`. The loader forwards the broker-stamped citizen on the opening
`shell.panel.hold`. The host checks that citizen's last physical edge activation,
expires it after three seconds and spends it on one opening. A Bus-driven
scene event clears the citizen's activation. The page can still open when
focus is refused. The compositor still requires current input authority.

For an open panel with an empty field after typing, correlate the opening
activation, focus request and first input with monotonic timestamps:

* In the scene host, record the activation source and age, the page and
  content revision, the panel ticket, and when the reveal reaches full
  visibility. Record an absent or expired activation, an undispatched
  request, and the reply code and refusal reason from `comp.panel.focus`.
* In the compositor, record the input serial, claimed panel surface and
  generation, whether it was mapped and acknowledged, the grant source,
  and the resulting keyboard focus target. These distinguish first
  registration and map timing from a later input superseding the press.
* In the host, record Wayland keyboard enter/leave, whether the search node
  was present when a grant was applied, the text-edit focus ID, and whether
  the next key reached it. Record when a filter or submit event was emitted
  and when the subsequent model was applied. Event names and query lengths
  suffice. Search strings and key contents are unnecessary.

Authority and saved returns are revoked on layer unmap or role teardown. A new
role on the same `wl_surface` cannot inherit them. During concurrent destruction,
only the incarnation that held keyboard focus leaves a pending displaced-window
return; other saved returns are dropped. Lock, latch and keyboard grabs defer
restoration without discarding that pending return.

Every real user input not delivered to the panel revokes its old authority,
including input consumed by the compositor: pointer motion, button, continuous
and discrete axis/scroll, keys, touch down/motion/up, touchpad swipe/pinch/hold
begin/update/end, tablet tool proximity/tip/button/axis and tablet-pad
button/ring/strip/dial. Routing records the serial before blanking, gestures,
grabs or bindings can consume the event. Delivery confirmation reuses that
serial; nested pointer/key emulation retains its physical origin and cannot
promote scroll, touch motion, gestures or tablet motion into authority.
Native `wl_touch` down can grant after confirmed delivery, including the first
down that starts normal touch tracking. Touch up can grant only to its own
layer, and touch motion only confirms delivery. Geometry repair, warps, cursor restores
and grab end record nothing. Input and authority serials advance with Smithay's
wrap-aware ordering and never rewind. A non-granting delivery cannot resurrect
authority invalidated by earlier input elsewhere.
Operator `comp.input.*` commands deliberately create input authority, so those
commands must remain operator-only.

Panel returns retain the provenance of a lock, latch or grab departure even
when that guard ends before the service pass. Once the mechanism itself restores
a live window, an ended panel's deferred return is discarded to preserve that
settled focus; a return to the panel retains its original displaced window for
release.
A deliberate departure clears its saved return even if a lock or grab starts
before service handles the queued focus change. Only restoration consults live
guards. Popup guarding reads the live popup stack, including Escape and client
dismissal, without waiting for another button.

Input entry points below are relative to `engines/viud/crates/`. Every routed
input revokes authority elsewhere; “both” additionally grants only after the
listed deliberate delivery to the panel. The common native and nested funnels
run before any consumer. A short-lived routing scope shares one serial and
physical origin through synchronous emulation; it is gone when routing returns.

| Input entry | Rule |
| --- | --- |
| `native/src/wire/input.rs:211` — libinput callback, before paused/dark gates and tablet-pad dispatch | Revoke all real events; grant class retained for later delivery |
| `scenegraph/src/state/lifecycle.rs:40`, `seat/src/delegate/main/delegate_main.rs:8` — nested input and shared delegate, before blanking, selection and gesture policy | Same rule; nested routing reuses the entry serial |
| `seat/src/pointer/input/motion.rs:12`, `:275` — absolute/relative; `seat/src/pointer/input/native_motion/dispatch.rs:15` — delivery | Revoke motion elsewhere; grant only a real pointer enter |
| `seat/src/pointer/input/button.rs:42` | Both; before corners, popup grabs, chrome and world consumers |
| `seat/src/pointer/input/axis.rs:7` — continuous amounts and discrete/v120; `seat/src/pointer/input/native_axis/axis.rs:12` — delivery | Revoke only, including consumed scroll |
| `seat/src/keyboard/input/keyboard.rs:211`, `:385` — native and injected keys | Native deliberate delivery grants; inject_key is revoke-only unless an outer operator scope authorises it. Both revoke before capture, bindings and grabs. |
| `seat/src/pointer/input/touch/session.rs:52`, `:177`, `:219`, `:282` — down, motion, up, cancel | Revoke all; only delivered down/up grant |
| `world/src/comp/panels/input.rs:52` and the native/delegate funnels — swipe begin/update/end, pinch begin/update/end, hold begin/end | Revoke only, recorded in the common funnel before gesture consumption |
| `seat/src/pointer/input/tablet/proximity.rs:16`, `tip.rs:94`, `button.rs:35`, `axis.rs:23` | Revoke before tool policy, bindings and emulation; no tablet-origin grant |
| `native/src/wire/input.rs:48`, `seat/src/pointer/input/tablet/pad.rs:14` — pad button/ring/strip/dial and mode changes | Revoke before blanking, capture, bindings and native forwarding |
| `seat/src/pointer/input/tablet/inject.rs:42`, `:72` — bound combo/wheel emulation | Revoke only; cannot promote its physical origin |
| `seat/src/inject.rs:204`, `:219`, `:227`, `:247`, `:255` — operator move/by/button/scroll/key | Both by design; operator-only |
| `seat/src/delegate/main/delegate_main.rs:67` — lid switch | Revoke; device lifecycle and touch frame delimiters create no input authority |
| `seat/src/pointer/input/tablet/revoke.rs:3`, touch gesture takeover/cancellation in `seat/src/pointer/input/touch/session.rs:52`, `:282` | Synthetic release cleanup: neither revoke nor grant; the real consuming event was already recorded |

| Protocol / input path | Implementation and authority rule (paths relative to engines/viud/crates) |
| --- | --- |
| `zwp_virtual_keyboard_v1` | Implemented and advertised by `dispatcher/src/wayland/text/input/factory.rs:64`. `dispatcher/src/protocol_input.rs:38` intercepts Key and Modifiers before Smithay's direct delivery (`vendor/smithay/src/wayland/virtual_keyboard/virtual_keyboard_handle.rs:92`, repository-relative). Revoke-only; never grants. |
| `zwlr_virtual_pointer_v1` | Not implemented or advertised by viud. WLCS expectation names are not an implementation. Operator pointer commands use the separate, explicitly authoritative `seat/src/inject.rs` entries. |
| Input method v2 / text input v3 | Advertised by `dispatcher/src/wayland/text/input/factory.rs:57`, `:61`. IME commit-string, preedit, delete and commit requests are intercepted before forwarding by `dispatcher/src/protocol_input.rs:38`: revoke-only. Text-input client metadata/enable/commit requests do not create panel authority. Physical keys swallowed by IME enter `seat/src/keyboard/input/keyboard.rs` before grabs; forwarding checks both keyboard and IME grabs. |
| Pointer constraints / relative pointer | Implemented (`dispatcher/src/state.rs:1901`, `dispatcher/src/state/bounds.rs`). Real relative/absolute motion enters `seat/src/pointer/input/motion.rs` before constraints and reaches native dispatch; revokes elsewhere, grants only actual real pointer enter. Constraint destruction, warps and cursor restore use stationary retarget with no user serial (`seat/src/pointer/input.rs:50`): neither revoke nor grant. Relative-pointer subscription creates no input authority. |
| Keyboard shortcuts inhibit | No shortcuts-inhibit manager is implemented/advertised by viud. Compositor shortcut handling still starts at the instrumented keyboard entry, including consumed keys. |
| Data-device DnD | Implemented by `dispatcher/src/state.rs:2757`, `:2805`. Drag setup/end requests do not themselves create input authority. Actual drag motion and drop buttons enter the ordinary motion/button routes before the grab. Genuine pointer enter and delivered button may grant under the deliberate-input rule (`seat/src/pointer/input/native_motion/dispatch.rs`, `seat/src/pointer/input/native_press/press.rs:106`); other motion only confirms delivery or revokes elsewhere. Synthetic grab-end repair creates nothing. |
| XWayland input | Native Wayland seat delivery to XWayland uses the same instrumented motion/button/key entries; X11 focus changes use the shared dispatcher hook (`dispatcher/src/state.rs:3113`). XTEST injection internal to the X server is not a Wayland request and viud implements no input entry for it; it cannot mint compositor panel authority. |

Every valid reporter release consumes authority and its owed request immediately, including under lock/latch/grabs/IME. Only restoration waits. A pending release belongs to the same live layer incarnation and is removed on teardown. After guards end, restoration preserves an already settled window or hands off to a focused successor under the existing visibility rules. Every unguarded departure clears that panel's saved return in queue order even when focus returns to it before the service pass.

World-system input scopes have returned before their delivery events are flushed, but the physical entry's outer scope can still be live. Queued `InputDelivered` therefore confirms delivery only and never grants. Protocol injection is recorded as revoke-only independently of any scope, and panel RPC arbitration flushes preceding protocol events first.


The current `xdg_activation_v1.activate` handler records launch-correlation tokens
without moving keyboard focus. Accepted foreign/window activation follows the
native activation lifecycle instead. Adding xdg-activation focus grants needs an
explicit activation policy; token recording alone is not a focus grant.
Any future focus-moving activation path must use the shared recency hook.

viud remembers the focus displaced by a grant (including the existing pinned
transition). Transfers between reporters' edges preserve the original
window, so opening a popup from a panel button returns to the application.
Delayed enters preserve an already saved return, and an out-of-order release
hands its saved target to the focused panel. Release or unmapping restores that
window if mapped and visible on its current workspace and output; otherwise the
normal highest-visible-window fallback applies. A deliberate focus
move to another window cancels the saved return; later panel closure cannot steal
focus from that window. LayerPresentation can carry one-shot requests to
the host's authenticated Bus bridge without changing keyboard interactivity.

Panel focus arbitration applies queued surface events and then queued focus changes in order before any RPC grant/release or owed pinned grant. Ending a layer incarnation rewrites only its endpoint in queued focus observations to None, preserving the other endpoint and queue order. This prevents old-role credit without losing a surviving panel's departure or enter. The viu host sends reveal grants and popup releases over its existing panel reporter connection.

Page order is stored in `shell.panels.<panel>.pages` in settingsd. Each list
contains at most 32 scene page identifiers (ASCII letters, digits, `.`, `_`,
`-`, 1-256 bytes). A page can be declared on only one panel. Unknown
identifiers remain stored but do not render; newly installed pages become
available without rewriting the declaration. The default `[]` preserves the
host's current admission order: declared live pages first, then unlisted live
pages in admission order. Arrange saves the fenced order for managed endpoints
before moving the scene. With one managed edge it writes only that owner's
page key; with neither managed it moves without an order write. If the move
fails after saving order, the destination skips the absent page and the source
shows it as unlisted; retry Arrange to finish. Repeating `scenes.move` to the
same edge is harmless: it writes only a changed document, then reconciles it
(`engines/viud/scripts/lib/scenes.mix:2714`).

`shell.panel.order {edges:{bottom:["scene-panel"]}}` resolves each named
edge's `settings_owner` and writes exactly those records' page keys in one
`settings.apply`. An unmanaged edge returns `PANEL_NOT_MANAGED`. The fence is
on the destination record, not caller identity. Existing broker locality
checks remain in force. Top's new `pages` key is active; its retired control
keys stay retired. Order is global; per-output routing remains separate.

The reply contains the applied settings `revision`. Each panel snapshot also
offers `settings_revision` (a decimal string, null before settings bootstrap).
Arrange submits this as optional `expected_revision`; other callers default
to the host's current settings snapshot. A stale write returns rc 10 with
`status` and `error_code` both `conflict`; refresh and retry explicitly.
The legacy editor and standalone editor adapter share this Arrange path; the
standalone editor UI is absent from this tree. Changes publish
`shell.panel.changed`, and settingsd restores the order after a host restart.

The field and semantic reference is
[`share/scenes/panel-snapshot.mix`](../share/scenes/panel-snapshot.mix).
The host embeds that data file; the loader reads its installed copy from the
scene share. Both validate required field types, selected-page membership,
output identity and integer revisions.

`shell.props.get` and `shell.panel.state` describe one resolved output, with
panels keyed by edge. An explicit `output` accepts a compositor stable id or
Wayland name. Without it, the compositor's default output wins; if none is
marked default, the smallest stable id wins. Ties among marked defaults also
use the smallest stable id. A stale explicit id refuses.
The response carries the stable id and the loader pins it through open and
restore. `props.get` accepts a dot-separated `path` into this scoped snapshot;
an absent path returns the whole snapshot, a missing field returns null.

`generation` is a random token for one host incarnation. `revision` is one
global counter across outputs and edges in that incarnation, assigned at
discrete state changes. Never compare unrelated generations numerically.
The revisioned `shell.panel.changed` event is an
invalidation hint: reread authoritative state, never apply its payload. The
loader adopts the version actually read, including command-following
`shell.panel.state` reads. Same-generation notices at or below that watermark
are ignored; a different generation always causes a read.

Animation fractions are passive readback and do not publish each frame.
Mapping changes, including final unmapping when an animation finishes, do
publish. Coalescing retains the final revision. Read failures have a bounded
retry; pending popup work also has a cancellable bounded retry timer so a lost
final hint cannot strand it. `scenes.list.panel_retry_reads` counts actual
timer-driven reads; the normal native acceptance path requires zero.

# Inline text runs (deck port specimen)

A `text` node may supply `spans`, an array of inline runs. `text` remains
required as the plain-text fallback. When spans are present, the application
scene painter lays them out together, preserving spaces and newlines.
Omitting spans preserves the existing text behaviour; `[]` draws no text.

Each run requires `text` and may specify `role`, `color` (`#RRGGBB`), `mono`,
`strike` and `highlight` (booleans). Roles are `text`, `keyword`, `function`,
`string`, `comment`, `value`, `ok`, `bad`, `warn`, `acc` and `mut`.
An explicit colour overrides the role colour; otherwise the host resolves
the semantic role through its active design. Size comes from the text node.
There are at most 1024 runs and 65536 UTF-8 bytes across their text. Unknown
fields, roles, invalid colours and wrong flag types refuse literal resolution.
Invalid bound values produce a `binding-type` diagnostic and retain the
shared binding fallback behaviour; initial resolution omits the bad spans.
Clearing a bound spans value restores plain-text rendering.

This is an incomplete deck port. The Quoin surface painter and full deck
typography/motion parity still need validation; the application painter's
support does not establish parity for every scene host.
# Number tracks (deck port specimen)

Rows and columns accept optional `background_radials`, up to four static
elliptical colour fields over `background`. Each entry requires `x`, `y`
(fractions of the box, -2..3), `rx`, `ry` (logical radii, >0..10000), `stop`
(>0..1) and `color` (#RRGGBB). The first field is on top. Colour fades
linearly to transparent at `stop` times the radius; omitted means no fields.
This rectangular backdrop primitive is static and requests no repaint.
The application host caches a bounded, bilinearly sampled texture per node,
logical size and resolved colour inputs. Translation reuses the texture;
resize or changed base/field colours rebuild it. Hidden/removed entries are
released. Static fields do not regenerate their pixels during frame loops.
Growing rows with `cross_align: "center"` measure cell heights and centre boxes
and text on the tallest cell, including arrow text. Layout changes may need
a settling pass; unchanged rows request no further repaint.
Fixed/minimum, fill and allocated grow widths also constrain the painted
frame, so its fill and outline cover the same box. Text `align` and `fill`
apply to both plain labels and inline spans. Bold proportional labels use
the theme's heading face, preserving the authored size.

`text.number` is an optional object with required `to` and optional `from`
(default 0), `ms` (1400), `delay_ms` (200), and `group` (true). It displays
a rounded integer, with optional comma grouping. `number` and `spans` are
mutually exclusive. Endpoints must be finite and within ±10^15; duration
and delay must be within 0..60000 ms. Unknown fields refuse.

The application scene painter samples a scalar track from the shared motion
library with the deck's cubic count-up easing. The track begins when the
node is first shown, restarts when its specification changes, and is removed
when the node leaves. Disabled/reduced motion snaps to the target. Finished
tracks request no further repaint. The compound stat and caption stay in Mix.

Rows accept `activate_on_press: true` to activate `on_click` on pointer press;
keyboard activation still uses the click route. Optional `on_leave` emits on pointer exit; `on_hover` emits a
command on pointer entry, suppressed during a drag; release after drag-over
requires leaving and re-entering. Columns do not accept these three ports.
A root `enter: "menu"` or `enter: {preset:"menu"}` opts list-row entrances
and exits into the shared menu token. Set root `exit: "menu"` for the root
exit too. The token uses 80 ms EaseOut entrance and 80 ms EaseIn exit; reduced
motion is instant. See [scene motion](scene-motion.md).

Rows may also declare `on_leave`, emitted when the pointer leaves. Pointer
activation of a press-enabled row carries `activation: "pointer"`; keyboard
clicks omit it. Topbar Mix behaviour records each button visit before hover
RPCs and clears it on leave. Hover-origin presses explicitly open; click-origin
repeated presses and keyboard activation toggle. Ordinary handlers serialize
visit updates across RPCs; guarded hover-open cannot close a pressed popup.

# Output context

The furniture host stamps each panel, popup and toast event with the surface's
stable output key. Furniture commands accept an optional `output`; unavailable
outputs are refused with `OUTPUT_NOT_READY` and a `hint` that names the outputs
there are, or says to try again before any is ready. Content remains on the
default output: second-output panels and popups arrive with theatre-owned stages
(P3), as decided on 2026-11-09. This context plumbing does not change scene
mounting, the compositor's workspace policy or popup recovery keys.

The topbar reads desk identity from `$MIX_ETC/desk.env`, written by
the CT desk installer (`DESK=<name>` and `VT=<number>`).
`DESK_IDENTITY` can override the path. Without a configured identity,
the power buttons are disabled and send no hostd request. A hostd
`in_container` refusal displays that power actions are not available on
this desk yet for 30 seconds.
