# Matrix

A Mix `--serve` client on the Bus. It uses the Matrix v3 client-server API;
it runs no homeserver and accepts no inbound HTTP. API reference:
[Matrix client-server specification](https://spec.matrix.org/latest/client-server-api/).

Copy `matrix.example.conf.mix` to `$XDG_CONFIG_HOME/mix/matrix.conf.mix`
(default `~/.config/mix/matrix.conf.mix`). The strict data config names an
HTTPS homeserver origin, user ID, absolute token-file path and friendly room
map. The access-token file must be an owned regular file with mode `0600`.
The token is sent only as an Authorization header, never in a URL or log.
No login/password handling is needed. No new environment variables are used.

Run `mix --serve /opt/mix/lib/matrix/matrix.mix --name matrix`. The release
bundle installs `matrix@.service` as a session unit template. It is disabled
by default and absent from session targets; without config the script exits.
The unit's stop action checkpoints state before graceful shutdown.

`matrix.actions` publishes JSON Schemas. `matrix.execute {id, params?}` and
the direct verbs use the same validation and implementation:

| Verb / action ID | Parameters |
| --- | --- |
| `matrix.send` / `send` | `room, text, thread?, reply_to?` |
| `matrix.dm` / `dm` | `user, text?` |
| `matrix.rooms` / `rooms` | none |
| `matrix.join` / `join` | `room` |
| `matrix.leave` / `leave` | `room` |
| `matrix.history` / `history` | `room, limit?` (1–100, default 20) |
| `matrix.timeline` / `timeline` | `room, limit?, before?` (1–100, default 30) |
| `matrix.read` / `read` | `room, event` |
| `matrix.react` / `react` | `room, event, key` |
| `matrix.status` / `status` | none |
| `matrix.invite` / `invite` | `room, user` (local only) |
| `matrix.info` / `info` | `room` (local only) |
| `matrix.notifications` / `notifications` | `room, mode?` (`all`, `mentions`, `mute`; local only) |
| `matrix.display_name` / `display_name` | `name` (local only) |
| `matrix.logout` / `logout` | none (local only) |

Info returns name, topic, canonical alias, joined member count/list and the
encryption flag. Notifications reads the room's rule; a mode writes and
explicitly enables a room rule or a room-matched mute override. Mentions uses
a non-notifying room rule below the global mention overrides. Logout attempts
remote revocation once, removes this desk's token, stops the citizen and returns
`{logged_in:false, remote_revoked, desk_token_removed:true}`. Remote failure
does not prevent local sign-out. It never calls logout-all.

History returns `{rows, end}` from `/rooms/{id}/messages`, newest first.
Each row has `ts_utc, node, source, seq, kind, class, ref, data`; it contains
event references and encryption metadata, never message bodies. History is
restricted to broker-stamped local callers, like `apps.history`.
`end` is the Matrix pagination cursor; paging beyond one batch is not exposed
in M2a. `app.describe` also states these limits. Errors return rc 10 with
`{error_code, message}`; remote error bodies and transport diagnostics are
never forwarded.

Timeline is a local-operator-only display query for joined rooms. It returns
`{rows, before}` with message rows oldest first within the page, each containing
`event_id, sender, text, ts, own` and optional `thread, reply_to`. The `before`
cursor goes back as `before` on the next call. Encrypted rooms return
`{encrypted: true, rows: []}` without decryption or a message request. The read
action is also local-only: it posts an `m.read` receipt and returns `{}`.
`matrix.rooms` includes `unread`, `last_ts` and `topic` when supplied by sync;
these fields cause no extra requests.

Events use matching topic and command names:

- `matrix.message {room, room_name, sender, text, event_id, ts, thread?, reply_to?}`
- `matrix.invite {room, sender}`
- `matrix.room_event {room, sender, text, event_id, ts, kind:"event"}` for membership/name changes; these never use the message notification topic.

Own messages are suppressed. Encrypted messages carry `encrypted: true`
and omit `text` and relations; `matrix.rooms` marks encrypted rooms. Sending
to an encrypted room is refused. Invitations require explicit `matrix.join`.
DM creation uses `is_direct`, invites the user and writes `m.direct` account
data. The room map is checkpointed before account-data PUT, so a failed PUT
can be retried without creating another room.

The `/sync` poll waits up to 30 seconds (40-second HTTP deadline). State is
saved atomically under `$XDG_STATE_HOME/mix/matrix/state.json`, default
`~/.local/state/mix/matrix/state.json`, after publishing a successful batch,
on room/DM changes and at the unit's stop action. No timer writes state.
Publication is at least once across a crash between publish and checkpoint;
consumers can deduplicate by event ID. A bounded recent-ID window suppresses
repeated timeline events. The service keeps one poll in flight and retries
with 1–30 second exponential backoff; 429 honours `retry_after_ms` (or numeric
`Retry-After`). Action requests make at most three attempts, retaining the
same transaction ID. Ambiguous POST failures are not replayed.

A failed Bus publication leaves the delivery cursor unchanged for retry.
Limited incremental timelines are recovered backwards through `/messages`
to the previous sync cursor before publication, then delivered oldest first.
Recovery fetches at most four pages of 100 events per continuation. The exact
batch and recovery cursors are checkpointed between continuations and on HTTP
errors; a restart resumes recovery before fetching another sync. Buffered
events, including their bodies, stay in the protected state file until delivery
completes. Initial sync still imports only its recent snapshot.
Returned `m.direct` entries are reconciled before later actions can write the
map, preserving room additions made locally during the poll or pending a PUT.

`mix services/matrix/tests/service_test.mix` uses checkout-built `mix` and
`noded` (or existing `MIX_TEST_MIX_EXE` / `MIX_TEST_NODED_EXE` overrides).
It starts an isolated private Bus and runs the real service entrypoint with
only its HTTP module replaced by a scripted transcript. Mix `http_serve`
has no dynamic handlers or POST/PUT support. No real homeserver is contacted.
`apps/matrix/client-test.mix` includes the same test in the eight-worker
`app_mix` runtime. `services/matrix/check.mix` runs the scoped checks on buildd.
