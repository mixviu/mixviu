# Application control

## App menu

Super+right-click opens viud's window menu. Its first row hides or shows
viud and viu title bars for the selected window, including viu's menus and
captions. Use **Always hide for this app** to remember the choice. A window
that manages its own bar without following viud shows a disabled toggle
with a hint.

Open **App Menu** at the bottom to read the app's menu bar, even when hidden.
The shell asks `<app>.ui.menu.list` with `{"bar":true}` once on first expansion,
including the viewport for a child window. A missing menu or a reply taking
longer than 150 ms disables that row with a hint. Reopen the window menu to retry.

Agents open `comp.window.placement_menu` with `{"id":7}` and use `shell.ui.menu`
with `{"op":"list"}` to inspect it. Include the returned `serial` with
`open`, `pick` or `close`. Open the path `["App Menu"]`, then list again
after **Loading…** clears. Picking `["App Menu","File","Open"]` runs the
app's own `<app>.execute` once viud verifies the menu and window target.

The same local command reads a scene menu opened on a panel row. Right-click
a workspace, app button or notification card, then call `shell.ui.menu` with
`{"op":"list"}`. Its `target` identifies the `scene`, `node`, `output` and,
for a list row with a string or numeric id, `target.item` gives just that id.
Only the citizen gets the full row when an action runs. Use the returned labels in `path`.
`open` expands a submenu, `pick` runs an enabled action and `close` dismisses
the menu. Each opening has its own serial, even for identical rows. A stale
serial returns `MENU_REFUSED` with reason `STALE`. List again before acting.

The citizen receives `driver: "local:NAME"` on a program's pick, where NAME
is the caller's Bus name. A driven pick grants no keyboard focus or autofocus.
A person's pick omits `driver`. When the opening bar or page holds the person's
keyboard, use Up, Down, Home or End to highlight a row, Right or Left to
enter or leave a submenu, Return or Space to choose, and Escape to back out
one level. Hold a key to repeat inside the menu. Repeats stop at dismissal
until you release the key. A page without keyboard focus keeps pointer and Bus control.

Closing a bar menu returns the keyboard to the previous window unless a
page is held or newer input took focus. A program's pick returns the bar's
keyboard immediately, even if the action opens a page. A person's pick waits
up to 500 ms for the citizen to open a page and reply. On timeout the bar
returns the keyboard. Only a person's pick can request launcher autofocus.

Another seat's keys cannot steer the menu or reach the page underneath.
The person's Escape still works while another seat holds a button. If both
seats send actions in the same frame, press Escape again.

## App host

App-host deadline replies retain `TIMEOUT` (deferred behaviour) or
`OWNER_TIMEOUT` (host admission/reply deadline) and add `dispatched`,
`outcome`, `effect` and `safe_to_retry`. `outcome: "dropped"` means the
deadline won before dispatch: the host will never run that request, so a
retry is safe. `outcome: "may_apply"` means dispatch won and the work may
still finish. `effect: "reads"` identifies a Query (the registered read-only
command class); it is safe to retry even after dispatch. Other classes,
including Intent and unknown commands, use `effect: "may_apply"` and must
not be blindly retried after dispatch. Check state before repeating an edit.
An outer caller/transport deadline without these fields proves neither case.

Each app-host process installs one panic hook. It omits the complete panic
payload, including user text. For a valid app ID, the hook saves the place of
the panic and a forced backtrace under `Var/apps/<app>/crashes` (directory
mode 0700, files mode 0600). The hook also sees panics the app catches. It
does no Bus work and replaces the default hook, which could print user text.
On the next launch, the host publishes each pending record on `<app>.history`
through its native Bus connection. The row envelope is `ts_utc`, `node`,
`source`, `seq`, `kind: "crash"`, `class: "operator"`, `ref`, `data`;
data contains the process id and, in `at`, the file, line and column of the
panic in our own source (`libraries/viu/src/run.rs:120:9`) or the standard
library. Any other path, such as a dependency's, names folders of the machine
that built the program: it stays in the local record, and the row has no
`at`. No payload, backtrace or document text crosses the Bus. Broker
acknowledgement marks the local record reported.
Failed publications and acknowledgement timeouts leave the record pending
with a delay before retry. An acknowledgement timeout or a restart before
marking can repeat a row. Consumers can deduplicate by source, node and seq.
This topic adds no remote history query or access grant. Backtraces remain
local private diagnostic evidence.

`apps.handler {"scheme":"https"}` is a local-origin, read-only lookup. It
returns `{id}` for an allowlisted scheme with an installed handler, or rc 14
`not_found`. Scheme names are case insensitive. Both it and `apps.open`
reject mesh origin with rc 10 `forbidden` (`error_code: FORBIDDEN`).

`apps.open {"uri":"https://example.invalid/","activation_token":"..."}`
validates before resolution: at most 8192 bytes, no bytes 0x00–0x20 or 0x7f,
and an ASCII scheme beginning with a letter, followed by letters, digits,
`+`, `.` or `-` and a colon. HTTP(S) requires `//` and a non-empty host.
`file:` returns rc 10 with a hint to use `path`.
Invalid URIs or tokens return rc 10 `invalid_request`. Tokens must be at
most 256 printable ASCII bytes; they reach the child as
`XDG_ACTIVATION_TOKEN`. There is no caller-directed compositor focus.
`ask`, `writable` and `parent_window` are ignored and grant no authority.

`apps.open {"path":"/home/user/notes.md","source":"user","activation_token":"..."}`
opens a local file or directory. Supply exactly one of `path` and `uri`.
Paths must be absolute UTF-8 strings of at most 4096 bytes without NUL.
The service follows symlinks and uses the resolved path as one literal
argument. It accepts regular files and directories.

Omit `source` for strict mode, as Email does when opening attachments.
Strict mode refuses files with any execute bit, desktop launchers,
script and executable MIME types and their descendants, and files
starting with ELF or `#!` bytes, even when the name identifies another
type. Use `source: "user"` when a person selects a file. In this mode
text scripts, executable text and desktop launchers use the
`text/plain` default, and an execute bit alone doesn't stop a picture or
a PDF. A file counts as a launcher by its name, its type or its content; by
content only if nothing but comments, blank lines and a byte order mark
stands before `[Desktop Entry]`. Binary programs are refused in both modes, including a Windows
program under another name (`MZ` at the start and a NUL). An executable
text file with a NUL in its first 64 KiB is refused as well, unless it is
marked as UTF-16. JSON is
treated as data, although the MIME database derives it from JavaScript.

Files and directories require an explicit `[Default Applications]` handler
in `mimeapps.list`. A kind of text without its own default, such as a log,
CSV or SVG file, uses the default for `text/plain`. The handler's Exec must contain exactly one standalone
`%f`, `%F`, `%u` or `%U` and pass the expanded argv checks below.
`Terminal=true` entries are excluded. Success returns the START reply plus
`mime`. A refusal includes `error_code`, `message` and `hint`. The
`no_default` refusal names in `message` an installed application that can
open the file, if there is one. It also returns `mime`, `candidates` (installed desktop
ids declaring it) and `mimeapps_line` for the default setting. The open
history records the MIME type, handler id and handle. The pathname stays
out of history and the service journal.

`apps.open_schemes` defaults to `["http","https","mailto"]`. Read it through
`apps.props.watch`; change it through the existing local-only
`apps.props.set {"path":"apps.open_schemes","value":["https","mailto"]}`.
Values must be lists of lowercase scheme names, excluding `file`. An empty
list disables OpenURI. Unlisted schemes return rc 10 `forbidden` from open
and rc 14 from handler. Only the local operator may widen this policy;
hostile mail content must not reach arbitrary registered scheme handlers.

Resolution rereads desktop-prefixed then plain `mimeapps.list` at each of
XDG_CONFIG_HOME (default `~/.config`), XDG_CONFIG_DIRS (default `/etc/xdg`),
then each XDG data directory's `applications/`; non-absolute XDG config
entries are ignored. Desktop-prefixed files supply defaults only: `[Added
Associations]` and `[Removed Associations]` are read from plain
`mimeapps.list`, and within one file Added is processed before Removed.
For schemes, defaults take precedence, then added associations, then
entries declaring the MIME type. A default counts only when its desktop file is associated
with the type, and a removal in a config directory voids it; the user's
remedy is their own `[Added Associations]`. An entry whose program is missing
or not executable is passed over, as GLib does, so the next default is
used or, for a link, an app that declares the type. Schemes use
`x-scheme-handler/<lowercase-scheme>`. Desktop filenames map to registry
ids without the `.desktop` suffix.

An OpenURI handler's Exec needs exactly one standalone `%u` or `%U`; there
is no implicit append on the open path, and entries with only `%f`/`%F`, or
with no field code at all, are not scheme handlers (rc 14 when no eligible
handler remains). The check runs on the expanded argv with a per-call
random sentinel standing in for the URI: the sentinel must survive as
exactly one whole argv element after the executable -- never inside a
larger element, never argv[0] (a leading `%d` or an empty `%i` expands away
and would shift the URI into the executable slot) and never immediately
after a `-c`/`-e`-style code flag or `--command`, `--eval`, `--exec` or
`--execute`. `%%` is a literal percent escape. URI-bearing START/LAUNCH
apply the same expanded-argv gate, keeping the spec's implicit append (at
least one whole-element URI), and refuse with rc 10 `invalid_request`
before spawning, recording a `refused` row.

Desktop entries are trusted code: an operator or a package installs them,
and a handler that evaluates its argument is not detected. The flag check
is a malformed-entry tripwire, not a security boundary; the guarantee is
the URI's placement in argv, nothing about what the handler does with it.

Known misses: `bash -cx`, `bash -c --`, `perl -E`, `php -r`, `node -p`.
Known false refusals: single-dash long options ending in c or e, such as
`thunderbird -compose` and `firefox -private`. Remedy: use the `--` form,
or reorder the Exec.

`Terminal=true` entries are excluded from OpenURI resolution. The current
term launcher forwards argv (`apps/term/term.mix`), but its startup policy
(`apps/term/startup-policy.mix`, `decide`) rejects `--` and command arguments;
it does not implement `term -- argv`. Until a verified terminal argv launch
path exists, `apps.handler` cannot advertise those entries as supported.

Open uses the existing managed START path and returns its reply plus
`scheme`: rc 14 for no handler, rc 11 `spawn_failed`, or rc 10 `limit`
(`RESOURCE_LIMIT`) at 120 handles. Each refusal records a `refused` row.
Success records an `open` row with scheme, handler id and handle, never the
URI; `apps`' own log lines omit it too (a handler's stderr is the
handler's). Argv goes directly to spawn, with no shell; that covers `apps`
only, not what the handler then does with the argument.
`apps.start` and `apps.launch` require each `uris` element to be a valid
URI of the shape above or an absolute path (at most 8192 bytes, no bytes
below 0x20 or 0x7f; spaces stay legal). START/LAUNCH with non-empty
`uris` is local-only: mesh origin returns rc 10 `forbidden`. Mesh
start-by-id without `uris` stays open until Bus 2c.

A Firefox child may hand off to an existing Firefox and exit 0; `apps.exited`
then reports `reason: "exit"`. Success means the handler spawned, not that a
tab opened. Cold Firefox remains managed under its id and can be stopped.
Exited transient handles free their slots. Only an activation token may
request focus; there is no special Firefox focus call.

## Registry lifetime

During a desktop session, apps keep running across a registry RELOAD, restart
or crash. `apps.running` lists adopted apps with their original handles.
`apps.stop` accepts those handles and still signals the app's process group.
Stopping just the registry leaves its apps running until the registry returns
or the session ends.

The registry keeps a private live table in the compositor's session runtime
directory. Each row records the PID and its kernel start time so the registry
can identify survivors even if a PID has been reused. Adoption publishes no
start event. A stale row publishes `apps.exited` with `reason: "lost"` and nil
`exit_code`, `signal` and `ran_ms`. An adopted process that exits after a
registry restart has nil `exit_code` and `signal` because the registry is no
longer its parent. After a RELOAD in the same process, the exit status is
still available.

If an adopted app's leader exits on its own, helpers can remain running
until session shutdown sweeps the app service's cgroup. At normal session
stop, the registry saves window places before the compositor sweeps; the
compositor also sweeps after a crash and clears the live table.

## Window activation

`<app>.show` asks an application's Mix worker to activate its own native
window through the compositor. Callers must check both the return code and
the reply's `shown` field.

- `rc == 0` and `shown == true`: the window was activated.
- `rc == 0`, `shown == false` and
  `reason == "compositor_unavailable"`: the compositor has not registered.
  The application is running, but activation has not happened. Wait for native
  service registration before asking again. This result schedules no later
  focus and must not be reported as a shown window.
- A nonzero return code reports an activation failure. Retain its diagnostic
  body and show the message to the user.

Ced holds its activation reply for 65 seconds. Its worker can make four
sequential compositor requests, each bounded to 15 seconds; the hold includes
five seconds for completion delivery. A caller wishing to await the complete
result should allow at least 70 seconds. A shorter caller deadline can expire
before ced finishes and does not establish whether activation succeeded.

Ced retains the latest failed job's kind, return code and complete body in
`ced.specimen` under `last_job_error`. Success of the same job kind clears the
visible failure notice, while an unrelated successful background job leaves
it visible. Clearing the notice does not remove the diagnostic record.
