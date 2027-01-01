# Queue controls

Set `from_line` in standalone maild settings or the node's `maild` section.
The default `log` warns once and continues if an immediate JMAP, authenticated
SMTP or Bus submission claims a local From address the account cannot use.
Choose `refuse` to reject it before delivery or queueing. Other values fail
at startup. Use the account address or an enabled sender alias.

The check covers every mailbox in every From field. Account and enabled alias
domains count exactly. Active DKIM keys also cover child domains. Foreign
addresses pass. If the domain list is unavailable, `log` warns and continues
and `refuse` returns a temporary failure. An unreadable or missing From warns
in either mode and leaves submission unchanged. Filter warnings by
`rule=from_line`. The envelope sender must still be authorised in both modes.

`remote_delivery: false` holds remote queue entries without consuming retry
attempts. Local submission, local retries and mailbox access continue. It applies
to every outbound SMTP destination, including address literals. The default is
`true`; both standalone service configuration and node maild settings accept it.
Re-enable it to resume outbound delivery. Held rows and their blobs accumulate
until delivery is re-enabled or an operator cancels them; monitor queue size and
available storage.

An authoritative domain never goes through outbound MX delivery. A queued
recipient without a local route gets a permanent local failure and the normal
local bounce notification. Domain-store errors defer affected rows for a minute
without aborting the batch. A corrupt snapshot record is included for a live
policy check, which also defers its affected rows. Ownership uses the exact
canonical domain, including IDNA conversion. Register each authoritative child
domain explicitly. Sender `policy_subdomains` does not extend recipient
ownership: a child may have a delegated MX served elsewhere.

Held remote receipts are excluded by the per-receipt SQL predicate, without
advancing retries or consuming attempts. A row-level local account does not make
its remaining remote receipts local. Invalid or trailing-dot recipient domains
are refused locally even with remote delivery disabled; valid IP literals remain
held. Domain registration requires lowercase ASCII A-label keys (Unicode,
uppercase and IP-literal keys are rejected); lookup canonicalises recipient
domains to the same representation. Domain listing is unpaginated.

A queue row carries a single local account. All its local targets are delivered
once into that account and their receipts updated together. Producers must split
envelopes spanning different local accounts into separate queue rows; setting
several receipt targets does not select several destination accounts.

Before selecting work, each pass retires up to 50 all-terminal queue rows left
by an interrupted final retirement. This is separate from pending-receipt
eligibility, so held mixed rows cannot starve local work. Retirement commits a
`delivery-worker` / `retire` audit row and payload cleanup intent with the
queue deletion. Unshared content is released through the same retried cleanup
as cancellation.

`maild queue cancel ID` calls `maild.queue.cancel` with `{"id":ID}`. Like every
maild intent it needs a caller the broker has verified, and it also refuses
registered service peers (a non-empty broker-supplied `from`). It returns
`{"cancelled":true}` once the row has been retired and an `smtp_queue_audit`
row committed. The audit actor comes from the broker: `connection:ID` for the
command line on this node, `account@node` for an admitted remote caller. It does
not accept a caller-supplied audit actor.

Cancellation waits for an active delivery attempt of the worker to finish. A
row whose first local delivery is under way is refused at once: try again. So
is a row whose mail is already in the recipient's mailbox or was redirected
while its receipt was lost; the worker finishes that row. A copy that Sieve
redirected to another local mailbox is not looked up there. Cancellation
cannot recall mail already handed to a recipient. A slow or hanging SMTP attempt can delay
the cancel response until that attempt finishes or times out. Bus dispatch is
serial: while cancel waits, other maild Bus requests, including submit and Sieve
operations, also wait. Pending recipient receipts become terminal `bounced`
receipts with a cancellation explanation; completed receipts remain. A missing
or already retired id returns `{"cancelled":false}` and creates no second
audit row. Audit failure rolls back cancellation. No later delivery attempt can
send a successfully cancelled row, even if it was fetched earlier.

Cancellation removes unshared payloads, retaining bytes referenced by another
queue row, stored message or upload. Cleanup intent commits with the audit; the
worker retries interrupted cleanup after restart. A cleanup error is reported
while that durable cancellation remains in force.

Cleanup is best effort after durable retirement. A failed payload logs its
audit_id and error as `Cancelled payload cleanup pending`; its done flag stays
zero and the worker retries it on later passes. Other payloads and delivery
continue. Inspect these errors and the pending `smtp_cancel_payload` rows;
repair storage permissions, corrupt metadata or the MDS reference-index problem,
then allow the next pass to retry. Do not remove pending intents to silence
errors. Each cleanup pass attempts at most 50 payloads and releases the queue
DB mutex between them. A committed attempt-order counter rotates failures behind
other pending intents, so a poison backlog cannot starve later cleanup. Content
deletion and completion still use their own transaction.

Audit and payload-intent rows are retained indefinitely. Completed intents also
protect queue admission against stale puts, so do not prune them independently
of that protection. Monitor table size and archive the database through the
normal backup process; automatic age-based retention is not implemented.
Registered service peers and callers the broker has not verified cannot cancel.
The command line is verified on the local Unix Bus socket; one configured with a
`ws://` URL is not, and is refused with a hint.

The recipient-domain migration collects pages of 256 rowids and recipients,
then updates each page after closing its SELECT. All pages and the completion
marker share one transaction. Subsequent startups skip the backfill. The
supporting eligibility index is created after the initial backfill.

Permanent recipient failures commit terminal results and separate
`smtp_ndr_intent` rows in one transaction before generating notifications.
Notification retries survive queue retirement and never re-attempt the original
delivery. Intents are retained indefinitely, including attempts and the last
error; after three failed attempts `done=1` records exhaustion for operators.
A crash after sending but before committing the intent result may duplicate an
NDR. Domain snapshot list errors select only local-account targets and invalid
recipients; snapshot-dependent recipients stay held without consuming attempts.

The cancellation intent's `cas_path` guards CAS-hash queue admission; it is not
the legacy unlink target. Legacy cleanup derives that path from the configured
legacy blob directory. New CAS-hash producers store bytes in CAS before enqueue,
including bytes previously held only by a legacy row. Republishing identical
bytes to CAS permits re-enqueue. If the directories resolve to the same root,
MDS reference checks protect the shared file rather than treating it as an
independent legacy copy.
An operator-created same-inode hard link can remain in the legacy directory
after CAS collection; this conservatively retains bytes rather than losing content.

Local mailbox append and queue receipt settlement use separate stores. A crash
between them can repeat local delivery; the update settling all covered local
receipts is atomic within the queue database.
