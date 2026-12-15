# Matrix

A Mix `--serve` client on the Bus. It uses the Matrix v3 client-server API;
it runs no homeserver and accepts no inbound HTTP. API reference:
[Matrix client-server specification](https://spec.matrix.org/latest/client-server-api/).

Copy `matrix.example.conf.mix` to `$XDG_CONFIG_HOME/mix/matrix.conf.mix`
(default `~/.config/mix/matrix.conf.mix`). The strict data config names an
HTTPS homeserver origin, user ID, absolute token-file path and friendly room
map. The access-token file must be an owned regular file with mode `0600`.
The token is sent only as an Authorization header, never in a URL or log.
The running citizen needs only the token; initial cross-signing provisioning
reads a password file separately. No new environment variables are used.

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
cursor goes back as `before` on the next call. With olm, encrypted history is
decrypted in a batch and rows include `encrypted` and `trust`, or an error code
without text. Without olm, encrypted rooms return `{encrypted: true, rows: []}`.
The read action is also local-only: it posts an `m.read` receipt and returns `{}`.
`matrix.rooms` includes `unread`, `last_ts` and `topic` when supplied by sync;
these fields cause no extra requests.

Events use matching topic and command names:

- `matrix.message {room, room_name, sender, text, event_id, ts, thread?, reply_to?}`
- `matrix.invite {room, sender}`

Own messages are suppressed. Encrypted messages carry `encrypted: true` and
their trust or error code; only successful decryption supplies text and
relations. `matrix.rooms` marks encrypted rooms. Encrypted send and react are
refused when olm is unavailable. Invitations require explicit `matrix.join`.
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

## Experimental end-to-end encryption

When the local olm citizen is available, sync feeds its crypto batch before
publishing events. Encrypted matrix.message events carry encrypted: true and
trust (verified, cross_signed or unverified) with decrypted text, or NO_KEY /
MISMATCH without text. Late keys are visible through matrix.timeline; the first
slice does not republish. Consumers must deduplicate by event_id across replay.
The Chat consumer already keeps a bounded event-ID set.

Encrypted send and react require olm; absence keeps the ENCRYPTED refusal.
The citizen opens its machine on start and Bus reconnect before crypto sync.
A NOT_OWNER reply triggers one reopen and one retry. Continued contention
backs off from 1 to 60 seconds, reports sync_state `olm-contended` and refuses
encrypted sends meanwhile. Other rc 10 replies are fatal configuration errors:
status reports `olm-fatal` / `OLM_CONFIGURATION`, and crypto calls stop until
the citizen restarts with corrected configuration.
Joined membership is fetched once and updated from sync. New DMs explicitly
set m.room.encryption when olm is ready; encrypt_new_rooms defaults to true.
Public room encryption remains an operator decision, never automatic here.

Install the Matrix encryption overlay with `--with-olmd` on Matrix nodes.
The standalone olmd binary runs as the citizen user. It protects against a
leaked server database and other servers; does not protect against code running
as the same user on the agent host. Cross-signing provisioning is explicit:
stop olmd and run `mix /opt/mix/lib/matrix/provision.mix` with the Matrix config path,
owned 0600 password-file path and a new passphrase-file path beside the token.
The password file contains exact password bytes without an added newline.
Private keys stay in the encrypted store. The script was not run against a
real account during implementation. Back up the passphrase through the secrets
store and use a new device plus olm.reset after any store/CT restore.
