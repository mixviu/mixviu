# Chat

Run `viu run apps/chat`. The generic app host owns the normal window and
shared gold frame. Chat is a view of the `matrix` Bus citizen; it contains
no Matrix protocol implementation.

Room rows use app selection roles and keep unread counts at the right edge,
as Email's navigation does. Duplicate display names show the synced canonical
alias, then the topic, then a short room ID. The shared Lucide `message-square`
glyph is used by the frame and the `mixviu.chat-symbolic` desktop icon.

`chat.open {room, event_id?, thread?, service?}` accepts a notification target
before rooms arrive, keeping the newest pending target. Reopening the selected
room preserves its draft and avoids a timeline fetch. A loaded event is shown;
otherwise the newest message is shown. Thread targets open the room. Unknown
rooms leave the window open with a note. Unknown target keys are ignored.

`chat.actions` declares the room, message, notification, view and account
actions as well as `open` and `state`; `chat.execute {id, params}` runs them.
`chat.state` includes the selected room and timeline model, pending job count
and latest completed action. Focus/bottom state and notification activation
are after Solstice. The app has no launch, restore or window-focus code.

Room offers join by ID/alias, confirmed leave, invite, direct message,
mark all as read and room info. Its Notifications submenu shows the current
room push rule: All, Mentions only, Mute or the server default. Mark all uses
metadata history for encrypted rooms and preserves newer unread events.
Message actions appear inside the hovered or selected message row and in the
Message menu: quote/reply, thumbs-up reaction, copy text and copy matrix.to link.
Replies use `m.relates_to.m.in_reply_to`. Encryption settings and decryption
remain outside this round.

View stores membership/name event visibility, compact layout and timestamps
in `$XDG_CONFIG_HOME/mix/chat.conf.mix`, using the existing atomic app config
pattern. Membership/name events use `matrix.room_event`; they do not badge
rooms or enter the message notification route. Account sets a display name or
confirms desk-only sign-out. Sign-out removes the local token even when remote
revocation fails, and reports that limit. Escape and stale dialog answers never
confirm destructive actions. No account token or remote error body is shown.

Dialog edits publish their scalar field immediately: the gold renderer reads
that published field on every draw and includes it in OK's answer. Failed
operations show `operation: error_code message` from the Matrix citizen.
Recognised Matrix protocol error codes are preserved; explanatory messages
are controlled locally so a homeserver cannot reflect credentials into UI or
logs. The citizen journals only failed action IDs and codes at warning level.

`mix apps/chat/menus-check.mix` is the scoped CBC check for these controls,
including transcript tests, standalone Chat integration and the eight-worker
app test runtime. It does not ship a desk or run the merge gate.

All Matrix RPCs run through Viu's existing Jobs facility, as in Email. The
interpreter applies their completions to the reviewed reducer: refreshes carry
the room-version snapshot, pages carry the selection generation, and live
events can update the model while those jobs wait. Plain Bus callers get an
immediate ack; outcomes arrive through native reply receipts or `chat.state.last_result`.
A read job asks the existing native
`chat.window.state` command and sends a receipt only for a focused,
non-minimised window. This adds no native focus primitive.

The native list uses `viewport: true` to fill its pane, `stick_to_bottom: true`
to follow new messages until the user scrolls back, and a one-shot
`scroll_to: {id, serial}`. A new serial targets a loaded row ID once. The
viewport port removes the old 280-point list cap inside the app's pane.
This list support is the only production Rust change in the port.

`mix apps/chat/tests/chat_test.mix` runs the moved integration checks against
a private Bus and the real citizen with scripted HTTP transport. Only the app
owner/Jobs boundary is stubbed; no window or Matrix server is opened. The
`chat_host` Rust test reruns the checks against the real native owner and Jobs,
including a held rooms snapshot, selection/send during that hold, and a live
unread increment that the eventual snapshot must preserve. No native window
is opened. CBC's
`mix apps/chat/check.mix` runs the standalone checks, the eight-wide test pool
(including `app_mix`), all affected library targets and CI-form clippy.
The scoped helper explicitly skips two unrelated `design_validation` failures
reproduced before this port: `generic_save_gets_late_report_and_bad_context_switch_is_refused`
and `startup_fallback_surfaces_in_app_info_and_painted_notice`. All other tests run.
