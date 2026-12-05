# Dialog spine discovery

Start one citizen per seat with `viu run /path/to/apps/dialog`. This is the
D1 discovery specimen, stacked on `w1-window-flags` and `window-restore`.
It is not ready to install: lifecycle and idle evidence remain outstanding.

`dialog.actions {}` lists `message` and `question`. Call
`dialog.execute {id: "question", params: {text: "Restart now?", yes: "Restart",
no: "Later", cancel: "Cancel", default: "no", timeout: 120}}` and retain the
request until it settles. Message parameters are `level` (info, warning,
error), `title`, `text`, `ok` and `timeout`. Question parameters are `title`,
`text`, `yes`, `no`, `cancel` (labels), `default` (yes, no, cancel) and
`timeout`. Timeouts are seconds, default 120, maximum 3600.

Results contain `status`, `button`, `value`. Yes and OK give `ok` and true;
No gives `ok` and false; Cancel, Esc and native close give `cancel` and nil.
Timeout and refusal have nil button and value. The script helper maps a
transport failure to `closed`. Raw execute still needs service-loss handling.

Scripts require `share/lib/dialog.mix` and call its `dialog(kind, opts)`.
The bundled `dialog` command prints one JSON line. Exit codes: 0 for Yes/OK,
1 for No/Cancel/closed, 2 for timeout/refusal.

Only broker-attested local callers are accepted. The displayed identity is
`headers.from` under `broker_origin: local`, or the attested `broker_connection`
for anonymous scripts, never a request parameter.
Only the exact interactive service identities `term`, `launcher` and `panel`
are classified human. Everything else, including scripts and unknown service
names, is classified agent. Classification affects initial focus only.
One open request per identity, four per citizen/seat.

Each hint has a unique per-window `token`, carried as that window's native
app_id. A token hint cannot fall back to PID or the ordinary app_id matcher.
Hints are acknowledged before publishing windows. They request `band: above`,
`skip_tasks: false`, `restore: false`, and agent-only `no_focus_on_map`.

The citizen has no recurring timer. Each open request has one expiry timer,
cancelled when answered. This is a design property, not an idle measurement.

Run `mix tools/dialog_spine_check.mix` on a CBC worker with individually built
Mix, mixd, viu and viud binaries. It owns a private broker and headless seat;
its evidence directory is retained even on failure.

Outstanding native gap: noded drains pending requests on caller disconnect
without notifying the responder (`PendingResponseTable::drain_for_channel`).
viu's `viu.call.cancelled` hook observes its local response channel, which
remains open in this case. Closing abandoned dialogs therefore needs native
request cancellation propagation, including anonymous callers. Watching
registered service names is insufficient. Service restart must also fail
pending calls promptly. Do not substitute polling or claim lifecycle parity.
