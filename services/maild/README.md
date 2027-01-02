# maild

JMAP, SMTP, IMAP, CalDAV and CardDAV mail service, with private authentication,
rule-engine and Bayesian crates, using the shared metadata store. Maild ships
as its own binary; `src/main.rs` calls the library entry point.

The server package carries the `maild` binary, service/socket units and sysusers
declaration under `services/maild/units`, and the patched parser's licences under
the installed prefix's mail-parser licence directory. `maild@INSTANCE` requires the matching
`noded@INSTANCE` and `<etc>/session/INSTANCE.env` broker configuration.
Its service config is `<etc>/maild/config.conf.mix`. State is owned by
`maild` under `<var>/maild` and `<var>/jmap`. Units retain the interim bind
capability for config listeners; socket templates require explicit host
addresses, service selection and enablement before removing it with a drop-in.
Configured TLS certificates and DKIM keys must be readable by that account.

See the manual (manual not included in this source tree) and
storage API (manual not included in this source tree). The [test accounting](tests/README.md)
records every ported test and the inherited gates. Run Rust tests on a build
worker; parser nesting tests require the workspace's patched mail-parser.

## JMAP front doors

The `https://mixviu.ai/jmap/pim` capability advertises `Item/query`.
It gives one keyset-paged list of mail, chats and events on each requested
side of the server's `now`. Ahead contains events until they end and held
sends until they leave. Past contains mail and chats, with events for a
person or for `show: ["event"]`. An event has one row per side, with the
occurrence's original local start when the event repeats. Its `answer` is
`yes`, `maybe`, `no` or null, from the account's guest line for that date.
An all-day event
has `start: {date}`. A text search covers mail and chats.

The first page of each side includes a total, capped at 200 for text searches.
The opaque cursor carries the side, filters and clock for that page. A page
can have a cursor even if it has fewer rows than requested or no rows. The
reply includes event index bounds and readiness, push tokens for `Email`,
`Chat`, `Calendar`, `CalendarEvent` and `EmailSubmission`. The first ahead
page includes `nextChange` in Unix milliseconds so the client can refresh
when the earliest ahead event ends.
Set the account's default calendar zone through `Account/set` with an IANA
name or `null` to inherit the server zone.

Cancelled dates and dates the account declined on someone else's event are
omitted from both sides of `Item/query` and from windowed calendar queries.
The person's list also omits these events unless another date is visible.
Their documents remain in CalDAV and `CalendarEvent/get`.
A series the account did not decline as a whole stays in the person's list
and keeps its alarm at a fixed moment, even if each date was declined by
itself.
A changed date that lists guests without answers asks again and can appear
even when the series was declined. A changed date without guest lines follows
the series. A saved invitation can also contain just one or more dates of a
series. Each date keeps its own time, answer and alarms.
An event row is unread while its invitation awaits the account's answer,
someone else organises it, it is still live and it has not been quietly added.
An alias added or removed later may leave the index as it was until the
event is written again.

### Calendar alarms

Subscribe to `Alarm` and call `Alarm/get` with `accountId` and `ids: null`
on connection and after a push. The reply lists up to 200 ringing alarms,
latest due first. `more` means there are others. Pass an array of IDs to
check particular alarms. While the index rebuilds, `pending` is true and
maild pushes again when it is ready. `pending` beside a list means that
maild ran out of time: keep the alarms you know and ask again after a
minute. Nothing in the answer says when an alarm stops: take it down when a
read no longer lists it. After a clock was set back maild works every alarm
out again, unless it was restarted in between; a mark made under the wrong
clock stays. An alarm written with a date or a local time is refused by
`CalendarEvent/set`, since it could never ring. The state only tracks pushes. An alarm can expire quietly between
reads.

Visible calendars ring for display and sound alarms. Cancelled dates and
dates the account declined on someone else's event stay silent.
Maild keeps email alarms without sending them. An event alarm
stops an hour after the event ends or an hour after the alarm falls due,
whichever is later. A to-do keeps ringing until seen or done. Repeats of
the same reminder are ignored. Compare both `id` and `due` across pushes.
The due time is UTC, and so is `at`, the start of the event, for a reader
that shows its own local time. `at` is null for whole days. An item whose
alarms take too long three times in a row is left out and tried every
quarter of an hour until it works or is written again. A reminder set for a fixed moment in a series can
have no occurrence dates, as can an undated to-do.

Use `Alarm/set` with `accountId` and `update: {ID: {acknowledged: true}}`
to mark a reminder seen. Maild writes `ACKNOWLEDGED` into the calendar
document so other devices see it too. Add or remove reminders by editing
the item with `CalendarEvent/set`.

### Held sends and mail

Held sends use the source Email id for the row and the submission id for
`held.id`. A Sent copy filed from the snapshot of a destroyed draft has a
new Email id.
Mail rows whose previews read only the first 1 MiB carry
`attachmentsPartial: true` if the attachment list may be incomplete.

Email/set composition from bodyValues supports plain ASCII dot-atom
`local@domain` addresses, including plus-addressing. Quoted local parts,
domain literals such as `user@[192.0.2.1]`, and SMTPUTF8/EAI addresses are
unsupported for composition. They return `invalidProperties`, the address
property path, and the reason `unsupported address form`. SMTPUTF8 delivery
is independent of this composition restriction.

Composition limits are 64 octets for a local part, 255 for a domain and 200
UTF-8 octets each for display names and subject. These bounds keep encoded
physical header lines below 998 octets. Blob creation/import accepts only
`blobId`, `mailboxIds`, `keywords` and `receivedAt`; extra properties are
refused by name. Oversized reply-id headers project as null with a warning;
bodies and attachments remain available.

When stored mail exceeds a MIME structure limit, `Email/get` returns the
email and its headers. The default property set includes an empty `preview`,
`hasAttachment: false`, an empty `bodyValues` object and empty `textBody`,
`htmlBody` and `attachments` arrays. These values are also returned when
requested explicitly. If the client requests `bodyStructure` explicitly,
maild represents the original as one opaque `message/rfc822` part with the
raw message's `blobId` and size in octets.

The session advertises `https://mixviu.ai/jmap/mime-limits`. Include this
capability in the request's `using` array to receive `maildMimeLimits` on
affected `Email/get` responses. It maps each affected Email id to an object
with `type` (`mimeLimit`), `description` and the raw message `blobId`. Use
that blob id with the session's `downloadUrl` to retrieve the original.

In the node's Mix config, `maild.jmap_origins` optionally lists HTTPS origins
that may appear in session URLs:

```mix
maild: {
    jmap_origins: ["https://mail.example.com", "https://mail.example.org:8443"]
}
```

Standalone maild config uses the same `jmap_origins` key at its top level.
Entries must be `https://host[:port]`, without a path (including a trailing
slash), query, fragment or userinfo. Hosts are lowercased and port 443 is
omitted. Invalid entries fail config loading.

webd replaces client forwarding headers with the request's own host and HTTPS
scheme on every proxied JMAP route. maild uses only `X-Forwarded-Host`, and only
when its HTTPS origin matches this list, for all four session URLs. Other
headers never select the origin. A missing or unapproved host falls back to
`base_url`; an empty list (the default) preserves existing session behaviour.

## Local chat addresses

Chat is on by default for each mailbox, and an operator can set `accounts.chat`
to `false` with `maild.props.set` and `merge=patch`.
The change takes effect immediately, leaves mail and chat history intact, and
asks local chat senders in the same chat group to use email.
Set `accounts.chat` back to `true` to resume chat with new lines.

Two people on one maild can chat using their mailbox addresses or exact,
enabled aliases that each lead to one local mailbox. A mailbox takes
precedence when an address is also an alias key. Catch-alls, disabled aliases,
aliases with several targets and aliases without a local mailbox target get
the same refusal as an unknown address. A temporary alias store error asks
the client to retry.

Send a first line with the `https://mixviu.ai/jmap/chat` property of
`Email/set`. The `from` address is optional and defaults to your mailbox.
An explicit `from` must belong to your mailbox.

```json
{
  "https://mixviu.ai/jmap/chat": {
    "from": "alice@example.net",
    "to": "sales@example.org",
    "lineId": "b0d6724a-6f60-44ae-a199-0b81463eec4b",
    "text": "Are you free this afternoon?"
  }
}
```

`Chat/lookup` takes the same `to` and optional `from`. Use `topic` and
`lineId` together to recover a chat after losing the response to its first
send. A recovery hit uses no slot while the account is below the limit of 30
lookups per minute. Once the limit is reached, every lookup returns `rateLimit`.
A standing chat has no topic and belongs to one pair of
addresses and the mailboxes behind them.
Writing to `sales@example.org` and to its mailbox starts two standing chats.
A contact with both addresses can query both in one mixed `Email/query`
using the chat property's `person` list.

Later lines supply the chat `id`, their own UUID `lineId` and `text`. The
chat keeps its first addresses in both directions. `Chat/get` gives the
caller's `myAddress` and the peer's chat address. An alias appears without the
mailbox's display name. `Chat/lines` gives `from` and `to` on lines in chats
that use an alias. Mail headers, mixed list rows, sorting, search and
`Chat/people` also use the chat addresses.

Every send, including a retry, checks that both addresses still lead to the
same mailboxes and that the domains of both addresses and both mailboxes
share the sender's `chat_group`. A limited account's recipient list checks the
address used in the chat. An alias to your own mailbox counts as yourself.
Removing, disabling or repointing an alias leaves its chat readable. If the
alias moves to another mailbox, a first line starts a separate chat. Bringing
back the original mapping restores sending in the old chat. Retry a failed
line with its original UUID and content. Rate limits, quota and read marks
belong to the mailboxes.

Group sends and lookups accept mailbox addresses, including between machines. An alias pair cannot be
promoted to a group. Local pair lookup only resolves targets on this maild,
so an alias cannot start a chat between machines.

## Files in chats

People can send each other files of any size in chats. This is off until the
node's Mix config turns it on (standalone config has the same key at its top
level):

```mix
maild: {
    files: true
}
```

The files themselves are in blobd, which must run on the same node and must have
no lane. While it doesn't answer or has a lane, the session leaves out the
account capability `https://mixviu.ai/jmap/files`, and the rest of maild works
as before. Before you turn files on:

- set blobd's limits for the store and for one owner. Each account is an owner
  of its own, and those limits are all that bounds what it can keep;
- maild must be able to read blobd's files through the group `blob`;
- uploads land in `MAILD_STAGE_DIRECTORY` first, or else in `stage` beside the
  database. blobd must be able to read it, and it belongs on the file system of
  blobd's store, so that taking a file over costs no second copy. maild empties
  it when it starts.

Files are off by default because blobd trusts every program on the node's Bus:
any of them can list these pins, take them away and so have files deleted. Leave
files off on a node where other people can use the Bus, such as a shared or
demonstration desk.

maild pins each file for every account that has it in a chat line, and for 24
hours after an upload. It gives the pin back when the last of these is gone, also
after files are turned off again. A deleted account's files go the same way.

The warning "an account with files is not in the accounts database" means that
an account's mail store has files, but the accounts database neither has that
account nor recorded its deletion. Most likely it is the wrong database, or an
old copy. maild then gives back none of that account's files: they stay in blobd
and count as that owner's. With the right database, the next start of maild goes
on as usual. For an account that is gone for good there is no supported way yet
to give them back.

An account can have four uploads in progress, and they count against its share.
Each may take ten minutes and the time its length needs at 256 KiB a second. A
download may take ten minutes and the time that the bytes sent so far need at
64 KiB a second, so one that the client doesn't read ends after about ten
minutes. The client can go on with a range. Until a download ends, its file
counts in the account's share, also when it has been deleted.

## Retrying an EmailSubmission

An `EmailSubmission/set` create may include `https://mixviu.ai/jmap/mail:key`,
a case-sensitive string of 1 to 128 visible ASCII characters (`!` through
`~`). Use one key per send per account. Retry with the same `emailId`,
`identityId`, envelope (including hold parameters) and `sendAt`. A change
returns `alreadyExists` with the first submission as `existingId`; a key of
another form returns `invalidProperties`. So keep the draft with its key until
the answer is there. A refused create leaves the key free.

A retry returns the original create result even after the draft is gone or
a hold has been released or cancelled. It costs no send allowance and repeats
no filing actions. Ask for the key by name in `EmailSubmission/get` and use
`undoStatus` and `deliveryStatus` there for the current outcome. Acceptance
means maild has durable work for the recipients. Immediate local deliveries
run before the reply and any deferred work resumes from the queue.

The key expires with the submission. Deleting the account removes its rows.
The delivery worker sweeps finished submissions after their receipts, history
and pending work have cleared (`delivery_retention_days` defaults to 30,
zero disables age-based removal). Cancelling a hold also trims cancelled
submissions to the latest 200 per account.

## Calendar invitations in mail

The PIM account capability advertises `mailInvitation.property`. Ask for
`https://mixviu.ai/jmap/mail:invitation` by name in `Email/get`. The value
is null when there is no invitation or the mail is in Junk or Trash.
Otherwise it has `method`, `uid`, `sequence`, `stamp` (Unix seconds),
`occurrence`, `organiser`, `sentBy`, `me`, `start`, `title` and `state`.
`at` is the start in Unix milliseconds, as in `Item/query`, or null if its
time zone is unknown. `over` says that the last date has ended.
`me` is the invited mailbox or sender alias, or null. Treat every string
in the sender's `item` as plain text. Links and alarms are omitted.
`event` identifies a matching saved event by `id`, `calendarId` and
`answer`, with `told` (the last answer queued here and its Unix time
`at`, or null). Without a match, `event` is null. On REQUEST and CANCEL,
`conflict` says whose saved event has the same id: `own`, `organiser`
(another one's) or null. Reading never schedules or replies.
The PIM capability lists supported actions under `mailInvitation.can`.
Use the card's `can` for the buttons. It also checks whether you may send
to this organiser.

`Item/query` includes just `method`, `state`, `start` and `title` under
`invitation` on matching mail rows. A request you have not answered is
`ask`; `unread` stays the Seen flag of the mail. `changed` is a request
or cancellation awaiting a change to your calendar. Other states are
`yes`, `maybe`, `no`, `added` (added quietly or outside the guest list),
`cancelled`, `old` and `view`. A saved organiser version orders by
`SEQUENCE`, then `DTSTAMP`. A date's first change compares stamps first.
Without that history, or after a phone uploads a higher sequence, `old`
needs a lower sequence and, for a first change, a stamp that isn't later.
A phone may rewrite the document stamp. `title` is the sender's text,
cut at 200 characters. Refresh on calendar and mail state changes.
`CalendarEvent/get` reads `answer` from the guest line and sets
`item.organiser.me`. It returns `told` for the series and
`item.changes[occurrence].told` for a date answered separately.

### Answering an invitation

Send a `CalendarEvent/set` create with the mail ID and an event calendar.

```json
{"create":{"visit":{"invitation":"6cd90773-ba7a-4cac-a71a-9f1814097b83","calendarId":"f5a48211-b782-4f3f-84c3-4fd301ce89a3","answer":"yes"}}}
```

The result gives `id`, `uid`, `calendarId` and `sent` (whether a mail went to
the organiser), using the existing calendar if you already hold the event.
An update gives `sent` alone. Use `yes`, `maybe` or `no` to reply.
Only create accepts `add`, which saves quietly. To change your answer,
update the event ID with `answer`. Either call can name one `occurrence`
by its original local start. Series answers skip dates answered separately.
Keep item edits in a separate entry.

A changed answer queues one reply from the invited address to the
organiser. Repeating an answer, even one set on a phone, sends nothing.
Use `{"resend":true}` on update to send the stored answer again. Replies
stay out of Sent. Removing the event tells nobody. Answer `no` to decline.
People sharing an alias each see `ask` and can answer as the same guest.
The organiser keeps the last answer.

A newer invitation gives `invitationChanged`. Apply the change first.
An old one gives `invalidProperties`. Answer the event by ID instead.
Conflicting organisers, cancellations, invalid dates and mixed fields
also give `invalidProperties`. For `eventOver`, add quietly. Send
restrictions give the same errors as EmailSubmission, including
`forbiddenToSend` with `missingContacts` on contacts-only accounts.
You can still add quietly. A refusal saves nothing.

Only local delivery records invitations. It takes the first readable
method document among the first 20 MIME parts, excluding attached mail.
Copies and moves retain the summary. A redirect checks the destination's
addresses again. Sent copies, APPEND, uploads, imports and old mail have
no summary. An invitation by itself says nothing about sender verification.

## Ingress authentication

Email/get returns the read-only `https://mixviu.ai/jmap/mail:verifiedFrom`
property by default or by name. It is null unless maild verified the single
From address at delivery. An empty envelope sender (`MAIL FROM:<>`) marks
automatic mail and always gives null, even if DKIM passes or a local
account may send as that address. A verified result contains the lower-case
`address` and `how`. For `local`, the submitting account may send as that address.
For outside mail, **verification proves the domain, not the person**.
The exact From domain must pass DKIM with From, To, Cc and Subject named
in the signature, even when a field is absent, or pass MAIL FROM SPF.
The signature must also cover `Date` and every Content-Type,
Content-Transfer-Encoding, Content-Disposition, Sender and Bcc line of the
mail's own header: they decide how the signed body is read and which people
are shown, so whoever holds the mail could otherwise change what it says. Its
`Date` may be at most 7 days before the arrival and 1 day after it.
DKIM takes precedence when the header block has unambiguous field names
and boundaries. Addresses use lower-case DNS A-labels for the domain.
Copies and moves within the account retain the result.
Uploads, imports, APPEND and older messages have no result.

SMTP AUTH local delivery records `auth=pass smtp.auth=<account>` under the
configured hostname. MX delivery records the verifier's SPF, DKIM, DMARC, ARC
and iprev results. Both remove sender-supplied Authentication-Results claiming
that hostname before adding the trusted result; other authserv-ids are kept.
The account pvalue is quoted and escaped unless it is a plain dot-atom address.
Non-ASCII account values are quoted strings containing raw UTF-8, not RFC 2047
encoded words. Only top-level Authentication-Results headers are stripped:
a nested message/rfc822 part is message content and must never supply trusted
authentication results. If a recipient script removes the current SMTP A-R,
the scoped store restores that delivery's canonical result before storage.
The same provenance boundary runs on every new visible MailStore message
(APPEND, JMAP create/import, local queue delivery and admin submission). Only
a scoped store for the current verified SMTP delivery may retain its freshly
written result. Opaque uploads are not delivered messages; filing them applies
this boundary. Copy/move only changes memberships of already stored items.
ARC-Authentication-Results remain part of the independently verified ARC chain.
Local submission retains the internal DNS verification results for filtering,
verdict diagnostics and automatic reply checks; it does not authenticate a
From mailbox merely because the submission account authenticated.

Authoritative sender domains can set `dmarc_policy: enforce` to refuse external
mail without a published DMARC record and a DMARC aligned pass covering each
enforcing header-From domain. A domain publishing no record is refused under
enforce, even if SPF or DKIM passes.
This gate covers header-From only, not Sender or Resent-From. After enabling
enforce, watch `ownDomainDmarcFail` 550 rates: the local hard-Fail+TempError
precedence can permanently refuse mail during a transient mechanism failure.
When the wire DMARC token is corrected, mail-auth's parenthetical commentary
and `policy.dmarc=` text still describe its own view, not the mapped outcome.
Multi-From claims conservatively require the exact evaluated domain. Temporary
DMARC errors defer with 451; permanent evaluation errors count as no aligned
pass. This gate does not honour ARC overrides, even a validated ARC chain. `monitor` (default) and
`off` do not refuse mail at this sender-policy gate. `policy_subdomains: true`
explicitly extends both SPF and DMARC sender policy to otherwise unconfigured
subdomains; an exact domain row takes precedence. Existing rows default to
exact matching. Token ingress applies opted-in sender checks before 250 and
emits the structured `maild.token_pre250_auth` timing measurement (microseconds,
message bytes and verifier_call_succeeded), including failed verifier calls. It never keys
this work or the measurement on token validity.

### `maild.submit`

Mail sent with the Bus command `maild.submit` has `verifiedFrom` set to
null on local delivery, including queue retries. The command names an
account without signing in to it.
Mail sent to another machine is signed with the domain's DKIM key like its
other mail and is verified there as mail from that domain.
