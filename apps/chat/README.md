# Chat

Run `viu run apps/chat`. The generic app host owns the normal window and
shared gold frame. Chat is a view of the `matrix` Bus citizen; it contains
no Matrix protocol implementation.

`chat.open {room, event_id?, thread?, service?}` accepts a notification target
before rooms arrive, keeping the newest pending target. Reopening the selected
room preserves its draft and avoids a timeline fetch. A loaded event is shown;
otherwise the newest message is shown. Thread targets open the room. Unknown
rooms leave the window open with a note. Unknown target keys are ignored.

`chat.actions` lists `open` and `state`; `chat.execute {id, params}` runs them.
`chat.state` includes the selected `room`, native keyboard `focused` state and
the painted timeline's `at_bottom`. The host query is local and makes no
Matrix or compositor request. Read receipts require focus and a painted newest
message at the bottom. `apps.activate` owns launch, restore and window focus.

The native list uses `viewport: true` to fill its pane, `stick_to_bottom: true`
to follow new messages until the user scrolls back, and a one-shot
`scroll_to: {id, serial}`. A new serial targets a row ID once. Its
`scroll_context` distinguishes rooms in the host's last-painted scroll state.
The app calls `viu-local native.window.state {scroll: "timeline"}` for focus
and `{context, serial, last_id, at_bottom}` from that painted list.

`mix apps/chat/tests/chat_test.mix` runs the moved integration checks against
a private Bus and the real citizen with scripted HTTP transport. Only the app
owner boundary is stubbed; no window or Matrix server is opened. CBC's
`mix apps/chat/check.mix` runs the standalone checks, the eight-wide test pool
(including `app_mix`), all affected library targets and CI-form clippy.
