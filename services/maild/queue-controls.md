# Queue controls

`remote_delivery: false` holds remote queue entries without consuming retry
attempts. Local submission, local retries and mailbox access continue. It applies
to every outbound SMTP destination, including address literals. The default is
`true`; both standalone service configuration and node maild settings accept it.
Re-enable it to resume outbound delivery.
Held rows and their blobs accumulate until delivery is re-enabled or an
operator cancels them; monitor queue size and available storage.

An authoritative domain never goes through outbound MX delivery. A queued
recipient without a local route gets a permanent local failure and the normal
local bounce notification. Domain-store errors defer delivery.
Ownership uses the exact canonical domain, including IDNA conversion. Register
each authoritative child domain explicitly. Sender `policy_subdomains` does not
extend recipient ownership: a child may have a delegated MX served elsewhere.

`maild queue cancel ID` calls `maild.queue.cancel` with `{"id":ID}`. The verb
uses the existing administrative Bus trust boundary, as account administration
does. It returns `{"cancelled":true}` once the row has been retired and an
`smtp_queue_audit` row committed. The Bus audit actor is always `anonymous-bus-peer`: registered service peers
with a non-empty broker-supplied identity are refused. It does
not accept a caller-supplied audit actor.

Cancellation waits for an active delivery attempt to finish. It cannot recall
mail already handed to a recipient. A slow or hanging SMTP attempt can delay
the cancel response until that attempt finishes or times out. Pending recipient
receipts become terminal
`bounced` receipts with a cancellation explanation; completed receipts remain.
A missing or already retired id returns `{"cancelled":false}` and creates no
second audit row. Audit failure rolls back cancellation. No later delivery
attempt can send a successfully cancelled row, even if it was fetched earlier.
Cancellation removes unshared payloads, retaining bytes referenced by another
queue row, stored message or upload. Cleanup intent commits with the audit;
the worker retries interrupted cleanup after restart. A cleanup error is
reported while that durable cancellation remains in force.

Cleanup is best effort after durable cancellation. A failed payload logs its audit_id and error as `Cancelled payload cleanup pending`; its done flag stays zero and the worker retries it on later passes. Other payloads and delivery continue. Inspect these errors and the pending smtp_cancel_payload rows; repair storage permissions, corrupt metadata or the MDS reference-index problem, then allow the next pass to retry. Do not remove pending intents to silence errors.

Audit and payload-intent rows are retained indefinitely. Completed intents also protect queue admission against stale puts, so do not prune them independently of that protection. Monitor table size and archive the database through the normal backup process; automatic age-based retention is not implemented. Registered service peers cannot cancel: cancellation is restricted to administrative CLI peers admitted by the broker socket boundary.

Held remote receipts are excluded by the per-receipt SQL predicate, without advancing retries or consuming attempts. A row-level local account does not make its remaining remote receipts local. Invalid or trailing-dot recipient domains are refused locally even with remote delivery disabled; valid IP literals remain held. Domain registration requires lowercase ASCII A-label keys (Unicode or uppercase keys are rejected); lookup canonicalises recipient domains to the same representation. Domain listing is unpaginated.

Local failure notifications are generated before receipts become terminal. If notification delivery fails, the receipt remains pending for retry. A crash after sending the NDR but before committing the result may produce a duplicate NDR on retry.

Each cleanup pass attempts at most 50 payloads and releases the queue DB mutex between them. A committed attempt-order counter rotates failures behind other pending intents, so a poison backlog cannot starve later cleanup. Content deletion and completion still use their own transaction.
