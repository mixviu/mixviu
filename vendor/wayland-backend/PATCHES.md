# wayland-backend 0.3.17

Source: the published `wayland-backend` 0.3.17 crate, upstream
`Smithay/wayland-rs` commit `72f7fe0d9e99cb720ed57ade0c3077aec533b6ab`.
MIT licence retained in LICENSE.txt. No dependency, feature or licence change.
Published crate SHA256: `38a91b4eaddff87b1cd1074985e3713da4af2c49742d1b356b2c01670a67a078`.

The system server backend calls `wl_global_create` before adding the returned
pointer to `known_globals`. libwayland advertises the global synchronously,
so the filter treated a newly created, filtered global as foreign and announced
it to every existing registry. Binding then correctly refused it, disconnecting
clients that had acted on the announcement.

`CREATING_GLOBAL` scopes the new global's userdata pointer around creation.
The filter recognises that exact pointer during synchronous advertisement and
uses its normal visibility predicate. Foreign globals retain their existing
behaviour. The scoped value is restored on exit and unwind.

Guard: testkit's agent-seat registry test keeps multiple clients connected,
creates two layers from a denied executable, checks one late advertisement,
then checks disconnect cleanup. Native GPU panel tests exercise concurrent
shell connections and agent clicks without an executable opt-in.
