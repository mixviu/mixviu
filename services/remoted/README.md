# remoted

The desktop bundle installs `remoted@.service` disabled. It runs under
the session account and registers as `remote` on the verified local Unix
Bus. The engine registers providers only in its test binary.

`remote.actions` describes the request schemas. Use `remote.execute`
to save a site, connect, list, stat, mkdir, rename, delete or disconnect.
Worker requests return a ticket. Read its status with `op.get`, using the
ticket and the echoed pane generation to associate results with a pane.
Tickets and cursors belong to one service run. Use the queue actions to
copy or move between a saved site and a local path. Queue records and
publication evidence survive service restarts.

On servers without no-clobber rename, another writer can put a target in
place between the final check and a replacing rename.

Sites live in a private SQLite database under
`$XDG_STATE_HOME/mix/remoted`, with the normal home-state fallback.
`remote.history` reads a separate operator journal using an exclusive
`after_seq` cursor. Admission writes precede acknowledgements. A failed
history write blocks mutations and accepting trust until writes recover.
Reads and disconnect still work. History contains operation and site IDs,
action names and fixed codes.

Prune gaps are durable before unlink. A crash between the gap and unlink
can count the same rows again on restart. If the process crashes while
the disk refuses writes, the startup gap marks the boundary and the lost
rows have no separate gap.

Same-UID local clients can operate the service. Agents can discover actions
and providers. Only the broker-stamped `dopus` name can fetch and answer a
trust question, with the answer bound to the fetching connection and the
waiting operation. PR 6 owns the human-seat input proof. Certificate review
returns a decision and site revision. Opening a browse session after
acceptance requires a separate connect.

Any process of the same user can register `dopus`. The caller check alone
cannot prove a person answered. PR 6 adds that proof in the dialog.

Disconnect and retirement remove native handles without reserving a worker.
On reload or stop remoted drops sessions, listings and pending connections.
The service counts handles awaiting destruction against its session and
question limits across reloads. A retiring generation waits up to five
seconds for its cleanup thread. The thread continues any remaining work
while the process is alive.
Each provider must prove that dropping closes its socket and kills and reaps
its child within a bound, without waiting for the network.

Successful queries add no journal row. Refusals are recorded at most once
per action and code in a rolling 60-second window. The row schema has no
field for a suppressed count.

Each run keeps up to 20,000 receipts for at least ten minutes after their operations end, refuses new requests while the limit is full of protected receipts, and treats a repeat after eviction as new.

Queue admission receipts have a separate limit of 20,000 and expire only after 30 days and after their last item or tombstone is pruned. The queue keeps up to 5,000 tombstones and prunes the oldest eligible ones first. Tombstones that still record a partial or leftover stay addressable.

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
