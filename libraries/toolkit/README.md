# toolkit

The shared shell for MixViu egui applications: theme, fonts, Lucide icons, title bar, menus, chrome components, command registry, Fluent strings and Bus drive commands.

Documentation: <https://mixviu.ai/toolkit/> — source the component manual (not included in this source tree).

`markdown::Preview<K>` keeps one parsed `Arc<Document>` by a caller's key
and `u64` revision. `document(key, revision, source)` calls the source
closure only on a cache miss; `show(ui, key, revision, source)` draws it
and returns the activated link. `cached()` borrows the last document for
views that prepare it before drawing; `clear()` forgets it. The cache is
plain data, with no egui state, and clones share the document.
`cached_for(&key, revision)` borrows a matching document so callers can skip
preparing their source text on a hit.
`first_heading_baseline(ui, document)` measures the opening heading with
the renderer's font and line height, for adjacent source panes to align
their first row without copying the heading style constants.

The app host calls `markdown::open_links` on the frame's output commands.
It takes the web and mail links for the desktop handler, reports dropped
links by scheme and leaves other output commands in place.

## Gold table rows

Gold `tree-table` accepts ordinary item rows and two other row forms.
Every row has a unique string key.

- `{key, divider: "Now"}` draws a labelled separator. The keyboard skips it.
- `{key, action: "show-ahead", label: "5 more ahead"}` draws an action.
  Click or press Enter on the focused row to emit
  `{event: "action", id: "show-ahead"}`.

Selection and item counts exclude both forms. A table keeps the first
visible key in place as rows change. Changing the table key returns to
the top, or opens at the optional `start_key`. An optional `anchor_key`
keeps that row in place when it is already visible. A table at the top
stays there while the anchor fits, so new rows show. With `near_end: true`
the table emits `{event: "near-end"}` once per set of rows as the end
approaches. `after_divider` supplies optional empty-state text at the
bottom of the table. In Rust, use `Rows::form` and `DataTable::viewport`.

## Choosing files

`toolkit::choose(request)` returns a non-blocking handle. Build a validated
`choose::Request` with `choose::request(json)` using the
`files.choose` request shape (manual not included in this source tree).
The types and validation live in `files::chooser`, also used by DOpus;
the toolkit supplies translated defaults.

```rust,ignore
let request = toolkit::choose::request(r#"{
  "mode": "open", "multiple": true, "correlation": "compose-3"
}"#).unwrap();
let mut pending = toolkit::choose(request);
// In compose-3's frame, each frame until it answers:
if let Some(outcome) = pending.poll(ctx) {
    // Outcome::Chosen { paths: Vec<PathBuf>, replace, choices, current_filter },
    // where `replace` says the person agreed to save over an existing file;
    // Outcome::Cancelled, or Outcome::Failed(reason).
}
```

The first `poll` binds the opening viewport and starts its worker. Results
are consumed once, only in that viewport; completions request a repaint of
that viewport. `viewport()` and `tier()` expose the handle's state. Keep the
handle alive until it answers; dropping it cancels the native request or
calls portal `Request.Close`. Paths retain exact OS bytes in `PathBuf`.
Set `correlation` to the app's own window key; native outcomes are routed
by the provider's request id, with `files.choose.result` recovering missed
publications. If omitted, correlation gets a unique per-handle value used
to cancel requests whose acknowledgements were lost. `on_behalf_of` comes
from the app id recorded for its viewport. Nothing is cached between calls.

The tiers run sequentially: registered Bus `files`, the system chooser,
then `file_chooser::FileChooser` inside the calling viewport. Discovery,
calls and filesystem work run off the frame thread. Connection and discovery
operations have a two-second bound. A visible chooser has no user deadline;
a slow acknowledgement or lost connection is resolved or cancelled before
another tier starts. Refusals and provider failures advance. Every Cancel
is final, including cancellation by another Bus caller. A malformed accepted
answer is a final `Outcome::Failed`, preserving the person's decision.
`Handle::cancel()` ends polling once and asks the worker to cancel. A stalled
Bus intent waits at most two seconds before recovery by correlation.

On Linux, the default `portal` feature calls FileChooser directly with
zbus, preserving all request fields and distinguishing Responses 0, 1 and
2. The Response subscription precedes the method call; any Response 2
advances to the local chooser. There is no GTK or zenity fallback. Disable
default features to omit this tier. Windows and macOS alone compile rfd
0.17.2 (MIT). Its dialog cannot return choices or the chosen filter, set an
accept label, express general glob/MIME filters, or distinguish failure
from Cancel: choices retain their defaults, `current_filter` is `None`,
simple extension filters are mapped, and both failure and Cancel end the
request. rfd exposes no session probe or Close operation: cancelling or
dropping the handle ignores the answer but leaves its dialog open until
the person ends it. Save results apply `Request::save_name`; SaveFiles skips
rfd and uses the local chooser.

The local chooser supports open (single/multiple files or folders), save,
SaveFiles, filter menus, choices, suggested names, exact byte names and
replacement confirmation. Folders remain visible through filters. Save
adds a lone `*.ext` filter's extension to a name without one. Legacy
`FileChooser::{new,single,save}` constructors and outcomes remain available
for callers being migrated.

Run `cargo test -p toolkit -p files` on CBC for the private noded/D-Bus,
viewport, stall and fallback UI tests. The optional real DOpus acceptance
test needs CBC's headless weston host, fresh `mix`, `noded`, `viud` and
`dopus` binaries and toolkit's `choose_probe` example:
`MIX_TEST_BIN=<bin> mix libraries/toolkit/tests/choose_bus_test.mix`.
It requires its own acceptance environment; no shared Mix-test driver is included here.
