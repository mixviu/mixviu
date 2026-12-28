# remoted

The desktop bundle installs `remoted@.service` disabled. It runs under
the session account and registers as `remote` on the verified local Unix
Bus. The engine registers providers only in its test binary.

`remote.actions` describes the request schemas. Use `remote.execute`
to save a site, connect, list, stat, mkdir, rename, delete or disconnect.
Worker requests return a ticket. Read its status with `op.get`, using the
ticket and the echoed pane generation to associate results with a pane.
Tickets and cursors belong to one service run. The queue and overwrite
verbs return `UNSUPPORTED` until PR 5.

Sites live in a private SQLite database under
`$XDG_STATE_HOME/mix/remoted`, with the normal home-state fallback.
`remote.history` reads a separate operator journal using an exclusive
`after_seq` cursor. Admission writes precede acknowledgements. A failed
history write blocks mutations and accepting trust until writes recover.
Reads and disconnect still work. History contains operation and site IDs,
action names and fixed codes.

Same-UID local clients can operate the service. Agents can discover actions
and providers. Only the broker-stamped `dopus` name can fetch and answer a
trust question, with the answer bound to the fetching connection and the
waiting operation. PR 6 owns the human-seat input proof. Certificate review
returns a decision and site revision. Opening a browse session after
acceptance requires a separate connect.

`remote.op` is held off in product builds. The test route uses the store's
topic publisher. An unverified loopback TCP subscriber can receive those
metadata frames, and generic broker subscriptions do not enforce verified
local delivery. Clients can recover known tickets through `op.get`.
`remote.action.executed` carries empty `params` and `result` objects.

The service-profile extension exposes provider discovery, byte-path
validation, worker submission, native handle cleanup and the history
adapter to the `remote` evaluator. It uses native workers for provider
I/O. Fixture-only credential and peer controls are absent from product
builds.
