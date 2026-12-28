# remoted

The `remoted@.service` session unit is included in the desktop bundle and
starts disabled. It runs `mixd serve` under the session account and registers
as `remote` on the verified local Unix Bus.

The skeleton exposes `remote.actions`, `remote.execute` and `remote.history`.
Provider discovery reports the native registry. Queue and overwrite verbs
return `UNSUPPORTED` pending PR 5. Site operations, browsing and trust
actions remain disabled while durable history is unavailable. Their native
operations are exercised in the host tests.

The host installs three extensions in the `remote` evaluator only.
`remote_providers()` reads the registry. `remote_path(path)` checks and
canonicalises a byte-path object. `remote_submit(operation)` starts a native
worker and returns its generation-local handle. The worker delivers typed
metadata and error codes. The fixture registry and fixture login source
are linked only in host tests.

The caller policy requires a named local caller with the same UID. Agents
can discover actions and providers. The trust policy requires the
broker-stamped name `dopus`. Binding the answer to a live operation remains
part of the service implementation. PR 6 will prove that the dialog gets
its answer from the human seat.
