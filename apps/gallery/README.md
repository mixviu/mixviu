# Mix gallery bundle

The shared `dialog-form` text contract is exercised by
`libraries/viu/tests/dialog_text.rs`: text stays in the widget until a choice,
the field opens focused with its prefill selected, and `required:true`
disables the default choice for blank text. A new `initial.instance` seeds a
new edit. Cancellation returns no text; acceptance returns `value` with a
`field` compatibility alias. See the dialog ports in `docs/scene-documents.md`.

`dialog_contract.rs` drives the same layouts by accessible field names and
checks focus restoration, `max_len`, app-supplied `field_error`, disabled
choice reasons and `destructive:true` Enter protection.

Run `viu run apps/gallery`. The generic engine loads scene.mix and gallery.mix;
there is no per-app Rust host in this bundle. Contract metadata supplies only
launch data and Bus command names. The historical paired comparator and its
unchanged tests live in apps/gallery-reference. The older commands below
describe that comparator, not the generic host. Generic native controls use
`viu.ui.*`, `viu.state`, `viu.capture` and `viu.quit`; semantic behaviour uses
`gallery.execute`.

# Paired Viu widget galleries

Two lab applications with independent Rust/Mix composition and state reduction,
shared Rust admission checks, and one `viu::widgets` implementation. Each
requests a 740 x 820 logical-pixel
client area, suitable for comparison on a desktop of at least 1536 x 864.
Window captions distinguish the languages; the client content is identical.
Both hosts load the application-owned `scene.mix` at launch. Its grid, tiles
and headings flow through `SceneView` into `Widgets::widget`; changing that
layout needs no Rust rebuild. The declarative layout is shared, while widget
definitions and reducers remain independently authored in Rust and Mix.

Run the CBC-built `viu-gallery` in a MixViu graphical session:

```
viu-gallery rust
viu-gallery mix /path/to/apps/gallery/gallery.mix
```

The applications register as `gallery-rust` and `gallery` on the existing
native Bus (`MIX_NODED_URL`). There is no application socket or extra broker
implementation. Both paths have bounded ingress. The Mix interpreter runs on
its own worker; Rust applies its own controller, without invoking Mix.

## Coverage

Label, button, single-line field, multiline editor, checkbox, toggle, radio
group, tabs, slider, numeric input, progress, combo, virtual list/table,
tree disclosure/selection, disclosure, menu, confirmation dialog, draggable
split, colour picker, canvas, local link, tooltip, separator, vector icon button and icon toolbar: 26 samples.
The list/table use 1,000 rows with native visible-row rendering.

These are foundation samples, not complete replacements for every existing
toolkit component. The tree has one example parent; the table demonstrates
selection, ordering and two displayed fields. Rich file metadata, nested
trees, arbitrary column resizing and file drag/drop remain later consumers.
The local link records activation and does not open a browser.

`viu::widgets::Widget` and `Widgets::widget` are public Rust APIs usable in
other layouts. Mix supplies equivalent definitions and typed values through
the embedded runtime. Application controllers own values and actions; the
shared library renders widgets and emits intents.
Direct layouts call `begin_frame`, `widget` and `finish_frame`; no gallery grid
is embedded in the shared library. See [scene/widget contract](../../docs/scene-widget-adapter.md).
Choices, captions, tab content, tree parent, context action and canvas shapes
come from application-supplied `properties`. Lists read an application-selected
`model.datasets` entry; the shared renderer generates no gallery rows. Both
controllers load the same explicit `rows.json` fixture as their data control.

## Complete action catalogue

`gallery.describe` lists every widget, supported actions and corresponding
Bus command. `HELP` includes each `gallery.widget.ID.ACTION`. Each widget has
a typed `set` action, including read-only display examples so stress tests
can update them. The 40 named widget commands include three state-only setters:
`button.set`, `canvas.set` and `link.set` update the model/status, while their
visible content comes from properties. Interactive widgets additionally expose
activate, submit,
accept/cancel, expand or sort as applicable.
Activation retains its widget ID and payload in model.last_activation. Toolbar
activation also selects that application item; disabled actions refuse.

```
send gallery-rust gallery.describe
send gallery gallery.execute body=json_encode({id:"slider.set",value:72})
send gallery-rust gallery.widget.field.submit body=json_encode({value:"Hello"})
send gallery gallery.execute body=json_encode({id:"dialog.set",value:true})
send gallery gallery.execute body=json_encode({id:"dialog.accept"})
send gallery-rust gallery.execute body=json_encode({action:"reset"})
send gallery-rust gallery.state
```

`gallery.execute {id,action,value}` is the equivalent generic form. Unknown
IDs/actions and invalid value types/ranges refuse before mutation. Rust and
Mix use the same admission checks and independent state reducers. Successful
action replies mean the resulting model was applied, not physical presentation.
Screenshot equality confirms equal models and shared-renderer determinism.
Mix supplies composition/behaviour; native Viu performs rendering for both.

The Mix app registers as `gallery`, with window app ID `dev.mix.gallery`.
`app.describe` and `gallery.describe` return `ctk-app-control.v0` discovery,
including each widget's admitted actions from the toolkit admission table.
`gallery.actions` lists labelled, enabled action IDs (for example `slider.set`
and `reset`); pass an ID and optional value to `gallery.execute`. Refusals
return a non-zero status and `{error_code, message}` before changing state.
The named `gallery.widget.ID.ACTION` commands above belong to the Rust reference.

Native window input can also be driven through the Bus:

- `gallery.ui.tree` returns model and widget/subwidget rectangles.
- `gallery.ui.focus {id}` and `gallery.ui.hover {id}`.
- `gallery.ui.click {id,button?:"left"|"right",double?:bool}`.
- `gallery.ui.key {key,ctrl?:bool,shift?:bool,alt?:bool}`.
- `gallery.ui.text {text}` sends text to the focused field.
- `gallery.ui.scroll {id,delta}` sends wheel input over a widget.
- `gallery.ui.drag {id,fraction}` drags horizontally to 0..1 of its rectangle.
- `gallery.quit` closes only this gallery.

Row activation validates the same index range/type as selection. Disabled
admission is shared by widget kind/current state, regardless of widget ID.
Superseded worker results retire their pending sequence and reply SUPERSEDED.

Open menus/dialogs expose their child IDs through `gallery.ui.tree` (for
example `menu.Gamma`, `combo.Beta`, `dialog.Accept`, `tree.expand`,
`table.sort`, or `list.1.choose` after right-clicking row `list.1`).
The same input and intent paths serve people and automation. UI replies wait
for the input frames and resulting worker callbacks; they are not photon
latency receipts. Refusal/timeouts must be counted in stress results.

`MIX_TEST_VIU_GALLERY_WITNESS` enables diagnostic JSON writes per rendered frame.
Leave it unset for timing/resource measurements. Tests compare independently
constructed definitions, every semantic action and reset between controllers,
check refusal, and exercise all native widget renders. Rust verification uses
the native build service, never local Cargo.

With both galleries running on the current session Bus:

```
/opt/mix/bin/mix /path/to/apps/gallery/check.mix parity
/opt/mix/bin/mix /path/to/apps/gallery/check.mix stress 20 /tmp/gallery-stress.json
```

The driver exercises every declared widget action, alternates language order
between stress rounds and checks equal models after each pair. It records raw
per-action round-trip samples. A refusal or mismatch stops the run with an
error; an incomplete run cannot be counted as a passing timing sample.
Mix additionally converts/publishes its complete dataset/model on each action;
Rust mutates its model in place before the common Bus response encoding. Raw
times include that asymmetry and UI scheduling, not just interpreter execution.

The serial driver does not saturate ingress. State exposes ready; commands
except state/quit refuse NOT_READY before initial publication. Models validate
transactionally, keeping the last good state on malformed definitions/values.
Stale-generation completions are rejected. A disappearing focus target refuses
FOCUS_TARGET_UNAVAILABLE without latching subsequent UI replies. Requests
racing shutdown remain hardening work; quit should be the final request.

## Shared vector icons

libraries/icons contains all 109 SVG assets from the pinned toolkit catalogue,
with name lookup and original ISC/MIT licence text. It has no renderer or
application dependency. viu::icons installs the SVG loader and exposes image/
button functions taking logical size, optional colour, enabled and selected
states. SVG textures cache by identity and requested resolution; tint is
applied at draw time. No file/network image loaders are enabled.

Mix uses the same API through icon widget values:
{name:"copy",size:24,colour:[80,180,230],enabled:true,selected:false}.
Names must exist, size is 8..64 points, and colour is three 0..255 channels.
Set this complete value through gallery.widget.icon.set. Activate takes an
icon name; disabled icon activation refuses. Toolbar actions use
gallery.widget.toolbar.activate {value:"save"}; disabled Trash refuses.
Native subwidget IDs include toolbar.copy, toolbar.save and toolbar.trash.
gallery.describe includes the complete icon name catalogue. The gallery uses
icons on buttons, menu choices, context actions and virtual list/table/tree rows.

## Colours

The visible Colours tab reads `settings.palette` with `detail:true`. Open it
through `gallery.execute {id:"colours.page.show"}` or the page tabs. Each
canonical role has a swatch, hex, OKLCH L/C/H, alpha, origin and pair badges.
Exact RGBA duplicates appear together with an Identical label. FAIL badges
retain the declared floor; the page never repairs a value.
The role list expands at its measured row heights inside the gallery's page
scroll. It must use `scroll:false`: a second scroll area caps the list at
280 logical pixels in the app renderer and leaves the rest of the page empty.

The design pair matrix ratchets the known default misses in
`libraries/design/tests/fixtures/colour-pair-misses.json`. Each entry records
the context, roles, measured value, floor and S7 reason. New misses, changed
values or floors, and entries whose pair now passes fail the test. Remove
fixed entries from the baseline; the page always shows the real pair result.

The existing `viu.theme.changed` event stores the effective theme and requests
one fresh detail read while Colours is visible. Changes during a read are
coalesced; stale replies are discarded. Local Light/Dark/Follow session choices
use the same path. Reads run in a native job, keeping the controller responsive.
Two unit sliders write `appearance.ink_tint` and `appearance.border_tint`
through settingsd. Zero retains today's look; one requests the recipe's
maximum chroma at the base hue. Reset removes both explicit keys. A fixed
100 ms window coalesces continuous drags, with one write in flight and the
latest queued value retained per control. Each native job reads the current
identity then calls `settings.apply`; uncertain writes are shown and never
automatically retried. There is no palette polling. Errors stay visible.

`HELD` badges identify roles whose requested tint needed a lightness move or
less chroma to satisfy contrast/gamut limits. Pair badges keep their real
floors. Mono stays achromatic.

`mix apps/gallery/colours-test.mix` checks grouping, values, failed badges,
event state, Follow mode, stale replies and empty/error replies without a live
settings service. The same test runs with host bindings under lib-viu app_mix.
`mix apps/gallery/tint-test.mix` checks drag coalescing, edits during writes,
reset ordering, refusal, uncertain outcomes and held badges without sleeps.
The app renderer test uses a 33-row crimson specimen and every current role
through the real Mix row projection. It checks mixed row heights, increasing
row tops, contained text and fully painted headings, names, LCH values and
badges while scrolling.
The furniture renderer separately checks the final role after page scrolling.

### Icons

The fourth page reads `viu_icons()` from the host: the names in the shared
`icons::Icon::ALL` catalogue. Mix sorts the names and computes the heading
count; every wrapping tile uses its exact catalogue name as its tooltip.
The native IconButton uses `design.icon_button` and normal ink; tile gaps use
`design.space_md`. Widgets, Motion, Colours and Icons share the root inset
`design.space_lg` on both axes. Open it with `icons.page.show` through
`gallery.execute`, or select the Icons tab.
