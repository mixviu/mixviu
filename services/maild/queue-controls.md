# Queue controls

`remote_delivery: false` holds remote queue entries without consuming retry
attempts. Local submission, local retries and mailbox access continue. It applies
to every outbound SMTP destination, including address literals. The default is
`true`; both standalone service configuration and node maild settings accept it.
Re-enable it to resume outbound delivery.

An authoritative domain never goes through outbound MX delivery. A queued
recipient without a local route gets a permanent local failure and the normal
local bounce notification. Domain-store errors defer delivery.

`maild queue cancel ID` calls `maild.queue.cancel` with `{"id":ID}`. The verb
uses the existing administrative Bus trust boundary, as account administration
does. It returns `{"cancelled":true}` once the row has been retired and an
`smtp_queue_audit` row committed. The audit records the broker-supplied caller
identity, or `anonymous-bus-peer` when the broker strips that identity. It does
not accept a caller-supplied audit actor.

Cancellation waits for an active delivery attempt to finish. It cannot recall
mail already handed to a recipient. Pending recipient receipts become terminal
`bounced` receipts with a cancellation explanation; completed receipts remain.
A missing or already retired id returns `{"cancelled":false}` and creates no
second audit row. Audit failure rolls back cancellation. No later delivery
attempt can send a successfully cancelled row, even if it was fetched earlier.
