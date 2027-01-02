# Widget rectangles

The shared Mix application host provides `<app>.widgets` without application
callbacks. Arguments are an object with optional `ids` and `kinds` arrays of
strings, plus `visible_only` and `parts` (booleans, both default false). Filters intersect; an
empty array matches nothing. Unknown ids produce no entries. Unknown argument
keys, invalid filter types and non-object arguments refuse with rc 10 and
`error_code: "ARGUMENT"`.

The reply is an array:

```json
[{"id":"save","kind":"button","label":"Save",
  "rect":{"x":12,"y":48,"w":80,"h":28},
  "window":{"id":7,"generation":2},"enabled":true,"focused":false}]
```

Ids are the authored scene node keys. A `control` definition must use the
same id as its scene node (scene validation enforces this). Kinds are scene families, or the control's
declared kind. Internal control children and repeated template nodes have
no unique scene identity and never appear as top-level entries. Hidden
nodes and nodes not laid out in the latest pass are absent.
`visible_only` requires a positive intersection with the layout clip; it does
not account for other windows covering this surface. Bounds remain the full
allocation, rather than the clipped fragment. Labels are optional authored
labels/text; they are not a substitute for stable ids.
Mounting a frame with any non-root id also present in the application scene
is refused at load. The frame root is omitted, leaving one flat namespace
of unique authored ids. Scene validation also refuses multiple parents.

Coordinates are surface-local logical units, including client decorations.
Join `window.id` and `window.generation` with `comp.windows.list`, then add
the window's output-local `x,y` to the rectangle origin. Add the output origin
for desktop-global coordinates. Apply any compositor presentation transform
and clip separately; physical pixels require the output scale. Discard a
result when its window generation no longer matches.

The host resolves the compositor identity on demand using the app host's own
process identity. It refuses `WINDOW_UNAVAILABLE` if the window catalogue is unavailable,
the surface is not yet mapped, or several windows belong to the process; it
never guesses an anchor. Empty tables return immediately without consulting
the compositor. A headless instance that has not laid out a frame returns `[]`.

The host validates and queues queries, requests a frame, and builds the table
only during that frame. Requests pending together share the capture. The latch
clears after capture; ordinary frames do not construct, update or scale a
rectangle table. Each capture rebuilds labels and kinds from the resolved
scene, so metadata never relies on a revision-static reuse path. Replies use
the existing Bus runtime/client for compositor lookup; no thread or runtime is
created per query. No compositor polling runs between queries.

The standalone renderer API pairs `request_widget_rectangles()` with the next
`show()` and then `widget_rectangles(args)`. Without a request it retains the
previous requested capture, which the Bus host never serves as a fresh reply.

## Painted parts

Send `{"parts":true}` to include the parts of each matching control. For the
standalone renderer call `request_widget_parts()` before `show()`, then pass
the same option to `widget_rectangles`. A batch containing both kinds of query
captures once. Only replies that ask for parts include them.

```json
{"id":"tools","kind":"command-bar","enabled":true,"focused":false,
 "window":{"id":7,"generation":2},"rect":{"x":0,"y":48,"w":200,"h":30},
 "parts":[{"part":"reply","rect":{"x":8,"y":48,"w":80,"h":30},
           "icon_rect":{"x":16,"y":55,"w":16,"h":16},
           "text_rect":{"x":38,"y":56,"w":36,"h":14},"text_size":12.5}]}
```

All boxes use the entry's surface coordinates. Parts replies include the
viewport `zoom` and `clip_rect` when the layout clip is finite. A partly visible part keeps its
full box for centre comparisons. Vertical command bars also keep the
allocation of wholly clipped tools. Other wholly clipped parts are omitted.
A part uses the item's id or a role. Role names can repeat. The optional text box is the painted
galley at its draw position, including alignment offsets. The `text_clip`
describes where the galley can draw. The size comes from its first text
section. The icon box comes from the painted image.
No field values or row text are added. A missing box means no matching
paint was observed.

* Command bars and menu bars report items. Separators split command groups.
  A compact menu reports the visible icon. A title band reports its slots,
  including the title when drawn. Its menu and toolbar have their own entries.
  The host appends client captions from left to right. The order is
  `minimize`, `maximize`, `close` on the right and `close`, `minimize`,
  `maximize` on the left. The icon box is the toolkit's glyph square.
  Server decorations belong to the compositor.
* Sections report a header, visible tabs or actions, and content when open.
  Buttons, fields, labels, tabs and status lines report their painted parts.
* Containers publish their authored `children`. Rows also publish them as
  `row_children` and can report explicit `row_align` and `clickable`.
  A scrolling scene column
  can publish its `scroll.viewport`, `scroll.offset_y` and
  `scroll.children` together with the scrollbar's full-width hit target.
* Lists and tree tables report at most 128 rows intersecting the viewport.
  Row keys identify rows, followed in order by their disclosure, icons, label,
  cells and count where drawn. Cells and row labels with a secondary text
  role report `secondary: true`. Gold tables draw explicit cell markers only.
  On a branch, a painted `chevron-right` or `chevron-down` marker is the
  disclosure. The branch flag alone draws nothing. Table headings use
  `header`. A visible vertical
  scroll track or handle is reported as `scrollbar`.

The reply includes up to 1,024 parts per widget and 4,096 across the
filtered entries. An entry has `truncated: true` if a part limit or the
visible row limit omitted anything. Lists otherwise report `false`.
The limits leave the top-level widget array intact.

## Checking a page

Run `mix tools/layout_check.mix APP [--json]` against a mapped application.
It reads visible widget parts once and asks settingsd once for the named
lengths it compares. The `settings.get` view `sizes` requires a binding and
non-empty `keys` of exact token names, for example `["panel_header","space_md"]`.
It returns a `sizes` map resolved from the desktop form, density and style
overrides. `body_size` and `text_caption` include the text scale and the
interface font size, `mono_size` the text scale; the other text steps are
given before both, as a scene writes them. Collection heights are nominal and can grow with large text.

The checker groups by window id and generation. It compares neighbouring
headings and buttons in overlapping horizontal bands, centres within rows,
gaps within tool groups, named heights and insets, pane edges and text sizes
by role. Open sections have separate header and content inset comparisons.
The checker compares primary control and list text with `body_size` and
secondary list text with `text_caption` at the reported zoom. It checks both
dimensions of a label against its paint clip. A dock's
`sidebar-slot/<id>` part gives the reference top for its sidebar below any
earlier docked strips.
For each horizontal tool group the first gap is checked against the entry's
`gap_size` token. Ordinary tool rows and section actions use `space_md`.
Gold command bars with hosting enabled use `space_snug`.
Separators start a new group. Vertical bars and single items have no
horizontal gap to check. The vertical tool gap is `space_xs`.

For a published row, the checker compares the centres of direct controls
unless the row has an explicit non-centred alignment. In a scrolling
column it follows nested containers and checks controls and command-bar
parts for scrollbar overlap and horizontal clipping. A nested scroller
has its own viewport. Controls farther down the page can scroll into view.
These checks need a reply that includes scroll geometry.
Pane tint, field fill and corner radius are paint properties absent from this
query. Calendar and Launcher also run in the separate furniture scene host.

The tolerance is half a logical pixel. Results give both names and
values, sorted by absolute difference. The signed difference is first minus
second. Both output formats report the worst 256 findings. The checker warns
on stderr when parts or findings were truncated. Exit status is 0 for a
complete clean page, 1 for findings and 2 for a failed read, an invalid
invocation or an incomplete page with no findings.

Keep exceptions in `tools/layout_exceptions.json`. Each entry must match
`rule`, `a` and `b` exactly and give a non-empty `reason`. Run
`mix tools/ci/layout_check_test.mix` for the offline fixtures.

Coverage currently includes the root scenes of Mix application bundles. Child
viewports and the separate furniture scene host are not included. Multiple
mapped windows in one process cause `WINDOW_UNAVAILABLE`; a stable per-surface
compositor identity is required to extend this safely. This does not yet close
the complete all-hosts contract.

The headless `rectangle_frame_cost` test uses 100 buttons, 20 warm-up frames
and 500 frames per case, with no GPU. Run it with `cargo test --release -p
lib-viu --features test-support --test widget_rectangles rectangle_frame_cost
-- --nocapture --test-threads=1`. It compares ordinary frames with a pending
query on every frame. The query case includes capture, metadata construction,
filtering and reply value allocation. It excludes wire encoding, transport,
compositor lookup and painting; it is not a desktop frame budget.
