# Email on the generic Viu host

Run `viu run apps/email`. Accounts come from settingsd's `email.accounts`
and `email.default_account`. Open Email Settings to manage them, or use the
app's Bus commands with these JSON argument objects (these are not shell commands):

```text
email.account.set {"name":"Personal","url":"https://mail.example.test","email":"user@example.test"}
email.account.password.set {"id":"<returned-account-id>","password":"<your-password>"}
email.account.default {"id":"<returned-account-id>"}
```

`email.account.set` returns the new account ID; supply that ID to update an
existing account. Optional fields include `ca_path` (an absolute PEM file
path), `enabled`, `signature` and `identities`. Passwords stay in the app's
private `secrets.conf.mix` file, separate from settingsd and account readbacks.
Keep that file private; do not put credentials in command history or logs.

The old positional accounts catalogue is a compatibility startup input,
not the current account authority: settingsd's live account snapshot replaces
it. Use Email Settings or the commands above for persistent configuration.
When settingsd is unavailable, cached accounts are shown read-only.

Select an account to open its inbox. Its folders, calendars and address books stay
folded until you open them, and the app remembers which you opened. Reads and
sends use authenticated JMAP HTTPS; sending uploads MIME, creates the email,
submits it and files it in Sent. No `submit_service` setting is needed.
Server replies distinguish sent, filed and uncertain outcomes; acceptance does not confirm delivery.

Paged lists and reader modes are implemented. The current acceptance inventory
in [the port record](../../docs/ports/email.md#round-6-acceptance-record-2026-11-07-accepted)
records attachment transfers/previews, draft save/restore, document/close gates
and calendar/contact CRUD. These are separate from durable outbox/restart
reconciliation; this README does not promise that pending sends survive restart.
Older checkpoints retain their historical open items and the superseded
catalogue/submission route.

## Calendar invitations

On accounts offering `mailInvitation`, open the mail to see the invitation
above its text. **Yes**, **Maybe** and **No** send the organiser an email.
**Add, organiser isn't told** saves the event quietly. Choose a calendar
when more than one takes events. **Change** shows the current answer and
the available alternatives, including **Send the answer again** when offered.
A series answer covers every date. An invitation for a single date is
handled by the server.

An unanswered invitation stays bold even when the mail is read. The calendar
icon and the word before the subject show its state. Changes on other devices
appear through live updates. A sender warning means the server could not
confirm the From address.

`email.list` includes the invitation summary on matching rows of the one list
(Inbox and a person's items). Other folders list their mails without it; opening
the mail shows it.
`email.get` and `email.open` return `invitation` with `method`, `title`, `start`,
`organiser`, `me`, `state`, `can` and `told`. Treat sender text as untrusted.

```text
email.invitation.answer {"id":"mail-id","answer":"maybe","calendar":"calendar-id"}
```

Use a mail `key` from `email.list` or an `id` with an optional `account`.
The optional `calendar` defaults to the selected event calendar or the first
available one. It only applies to a new event. The command leaves the reader
in place. Answers `yes`, `maybe` and `no` notify the organiser by email.
Use `add` to save silently. Success returns the event ID in `event` and the
confirmed `state`. A refusal includes the reason and a hint. If confirmation
fails, repeat the same answer safely. A retry never requests a resend.

`viu run apps/email --fixture` is a separate synthetic-list measurement mode
that cannot contact a mail server.
