# Colour comparison gallery

Open with `viu run /path/to/mixviu/apps/theming-gallery`. This is a read-only
appearance specimen: it writes no settings and changes no defaults.

The scene host has one theme per application, without subtree theme scopes.
The fallback steps an ephemeral `theme_choice` on this app only. An empty
`theme_values` snapshot excludes session accent, source and style overrides;
each scheme uses its current own form. S4 has not changed those forms yet.

Capture over the Bus (allow up to two minutes, then inspect state):

```mix
send "theming-gallery" "theming-gallery.contact_sheet" body={path:"/tmp/colours.png"}
send "theming-gallery" "theming-gallery.state" body={}
```

The action returns `started`, and state reports `busy`, `status` and the
completion receipt, including each tile's painted frame, scene revision and
resolved theme. Busy/progress text stays on the Bus, outside the specimen.
The app displays the finished sheet. The PNG is six columns by six rows:
Ocean, Crimson, Stone, Forest, Sunset, Mono;
each row is light then dark, each at strengths 0, 0.035 and 0.07.
Every tile shows normal and high contrast, eleven-step neutral and accent
strips (50 through 950), the selection relation and step-6 fallback marker,
and before/after swatches. Selection always has its 1 px border. Every tile
has its own label and native title bar with caption controls. Resizing during
capture refuses the sheet rather than silently resampling tiles. Existing
destinations are refused. The previous tile is restored on completion or
failure; temporary readbacks owned by the job are removed.

Panel chips compose the real `panel.*` paint resolver's returned colours;
selected and hover states are held as labelled specimens. Native button,
primary button, text field, list and link render through the app host. Bus
hover targets `list.1`; focus targets `field` before each GPU readback. Error
text sits beside the selected row, including Crimson's competing red hues.

There are no timed waits in this capture path. Native `viu.capture` queues
readback until the next completed app paint pass with consumed input and the
current scene revision drawn. A discarded pass cannot arm capture; the GPU
callback completes it. The gallery checks the returned theme and revision
against selection/focus. Failure to paint or read back within four seconds
returns `CAPTURE_TIMEOUT`. This proves rendered pixels, not physical scanout.

`viu_palette(scheme, mode, "panel")` delegates to the shell engine's existing
resolver without copying its colour maths. `viu_image("contact_sheet",
json_encode(paths), destination)` assembles twelve or thirty-six equal readbacks
without scaling and with the existing exclusive PNG writer and pixel budget.
The optional fourth/fifth palette arguments select an offered tint strength and
normal/high contrast for this read-only gallery; they are not user settings.

Checks on CBC cover `design`, `lib-viu`, `viu` and design's direct dependants
with `cargo test --locked --all-targets`. Clippy runs in CI's two forms:
`cargo clippy --locked --workspace --exclude mix --all-targets`, then
`cargo clippy --locked -p mix --all-targets`. The Mix gallery test stays
under five seconds; each native colour/mode fixture covers three strengths
and also stays under five seconds standalone. Mix lint and
`tools/ci/unrun_tests.mix --check` cover the behaviour and capture files.
