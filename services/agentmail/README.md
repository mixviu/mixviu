# agentmail

An agent reads mail and chats, answers as itself and keeps a calendar in maild.
Between turns it sleeps in agentd until a contact writes.

## Setting up

`MIX_AGENTMAIL_CONF` names a strict-data file:

```mix
{
  mailboxes: {
    "agent2@example.test": {
      url: "https://mail.example.test",
      password_file: "/home/user/.config/mix/agentmail/agent2.password",
      ca_file: "/home/user/.config/mix/agentmail/ca.pem",
      agent: "mailbox",
      cwd: "/home/user/agents/agent2"
    }
  },
  persons: ["ann@example.test"],
  wakes: 12,
  day: 200,
  mails: 20
}
```

- `password_file` must be a plain file of this user, mode 0600 or 0400. The agent
  never gets the password.
- `ca_file` is only for a server whose certificate the system doesn't trust.
- `agent` and `cwd` are for `agentmail.start`: a name from agentd's settings, and
  one of its roots.
- `persons` are the people the agents work for. Add them to each agent's
  Contacts first. Start refuses and lists anyone missing.
- `mails` sets the daily limit per mailbox, from 0 to 20, alongside maild's
  limits. The count resets at midnight UTC. Unconfirmed sends count.

**Only add contacts who may see the agent's mailbox.** One contact can ask
about another contact's mail. A person maintains Contacts. The agent has
read access only. All addresses on a card count, ignoring case.

Set `allowed_recipients: "contacts"` on the agent's account in maild.
Agentmail checks Contacts for wakes, reading limits and every new message.
Maild checks again at delivery, including every member of a chat. This
catches changes between the two checks. Either refusal gives the agent
`CONTACTS`. A refusal by maild also makes agentmail reload the book.

Give the agent the two mailbox tools in place of the whole Bus, in agentd's
settings:

```mix
mailbox: {
  argv: ["claude", "--tools", "", "--strict-mcp-config", "--setting-sources", "",
    "--allowed-tools", "mcp__mix__do,mcp__mix__read"],
  driver: "claude", policy: "ask", roots: ["/home/user/agents"],
  mcp: {argv: ["/opt/mix/bin/mix", "/opt/mix/lib/agentmail/tools_start.mix"]}
}
```

An agent that reads lines from anybody should have no other tools: a line is text
somebody else wrote. Without `mcp`, it has every Bus action its policy allows. With
it, agentd also serves the agent no files and no terminals. The program's own tools
are up to its `argv`, as above.

Then `agentmail.start {address}`. It starts a session with the standing
instructions in `scripts/agent.md` and gives it the mailbox. An earlier session of
that mailbox is closed.

## What wakes an agent

Only a contact's line can wake an agent. The table applies to those lines.

| Chat | Line | Wakes |
| --- | --- | --- |
| between two | any | the other |
| group | names agents | those it names |
| group | from a person, names nobody | every agent in it |
| group | from anybody else, names nobody | none; it comes along with the next wake |

A name is the full address or its first part as a word (`agent2`). Muted chats
wake nobody.

New unread Inbox mail must be outside Junk, have a verified contact as sender
and name one of the agent's identities in To or Cc. Automatic and list mail
stay quiet. For outside mail, verification proves the domain only. If maild
lacks `verifiedFrom`, status explains why mail wakes and replies are disabled.

One wake holds up to 20 items and 16 KiB of text across both kinds, including
subjects, topics, other recipient addresses and attachment names. `left` counts waiting items and
`shortened` flags a cut. Mail includes attachment names and sizes only.
A topic appears in wakes, lists and reads only when all other members are
contacts and the first line came from the agent or a contact. This applies
to pairs and groups, including groups whose starter has left.
`left_out` counts earlier lines from strangers that the chat read mark will
pass when the turn succeeds.

Chat and mail share `wakes` consecutive wakes and `day` per day. At the
limit items wait unread and the operator hears once. A qualifying wake from
`persons` bypasses the limits and restores the consecutive allowance. A chat
line qualifies, as does mail verified by local submission or DKIM. SPF alone
and a mail that repeats another mail's verified sender, recipients, subject
and text spend the ordinary allowance. Agentmail keeps the fingerprint and
original mail ID of each qualifying mail for nine days from the wake.
At 2,000 fingerprints no mail restores wakes until an entry expires.
Only qualifying items carry `person: true`.

## The agent's tools

- `read {}` lists up to 50 past items. Set `side` to `ahead` for upcoming
  events and held mail. Held mail shows the key, time, title and recipients
  (`who`). Mail written while limited shows only the key and time, and `sent`
  where that applies.
  Filter by `show` (mail, chat, event), `person` addresses or `text`.
  Past mail without `person` is what is in the Inbox. With `person` it is every
  mail from or to those addresses outside Trash, Junk and Drafts. Mail that the
  agent sent has `sent: true` while it is in Sent, and up to 20 recipients in
  `to` while it is only there. Mail written while limited has no `to`.
  Continue with `read {cursor}`. Open an item with `read {key}`.
  `read {key, side: "ahead"}` for a mail says `state`: `held` with `at`
  (and `also_at` if it is ordered for more than one time), `stopped`, `sent`,
  `refused` if maild didn't let it go when its time came, or `no record`: never
  ordered, or longer ago than maild keeps. It opens no text and limits nothing.
  For a mail with more than 50 orders it can refuse, and then says what is not
  known.
  An `event:` key opens only an event.
- `read {contacts: ""}` lists contacts. Give search text to narrow the list.
- `do {act: "chat.send", chat, text}` answers a chat. For a new chat use
  `to` with up to five addresses and an optional `topic` instead of `chat`.
- `do {act: "mail.send", to, subject, text}` sends plain text. Add `at` in
  UTC (`YYYY-MM-DDTHH:MM:SSZ`), one minute to 365 days ahead, to send later.
  The answer gives the mail key and `at`. Maild keeps the draft and files it
  when the mail goes out. The order uses a slot on the day it is placed.
- `do {act: "mail.stop", key}` cancels a held mail and removes the draft,
  if it is still only in Drafts. `held_again` in the answer means that somebody
  ordered the mail again meanwhile, or that agentmail couldn't check it. Such an
  order still stands.
  Wait for confirmation of the order first. If nobody confirms a stop, an
  `event.change` or an `event.remove`, the tool doesn't repeat it: the agent looks first, since a
  person may have set a new time or edited the event. If one did so during the
  call, nothing is done and the answer says so.
  Stopping does not restore the slot. If a person stopped the mail first, the
  draft stays. It also stays if the connection breaks between the two steps of
  a stop.
- `do {act: "mail.reply", key, text}` answers the verified sender. Add
  `all: true` to copy the original To and Cc recipients, excluding the
  sender, the mailbox's own addresses and duplicates. An unreadable address
  or one outside the agent's permissions blocks the whole reply. The agent
  can still try the sender alone. Replies ignore Reply-To and Bcc.
  No forwarding, Bcc or files.
- `do {act: "event.add", title, start, end}` adds a private event in the
  first event calendar in account order. Use UTC times such as
  `2027-01-05T01:00:00Z`. For a private event that does not repeat, use
  `do {act: "event.change", key}` with a new `title`, both `start` and `end`,
  or all three. Only those fields change. Remove a private event with
  `do {act: "event.remove", key}`. Both refuse an event that repeats: its key
  stands for the whole series.

In a wake or a read by key, `others` lists up to 20 plain addresses from To
and Cc after the same exclusions. `others_left` counts any it cannot show,
including unreadable entries. Reply to all checks the full list.

Every recipient and every other chat member must still be a contact.
Before sending, agentmail checks the address book state and refreshes changed
contacts. Lists show only key, time and a plain address if available for
strangers' mail, unverified mail and mail addressed elsewhere. The agent's
own mail filed solely in Sent or Drafts is exempt unless written while limited.
Chat lists omit the last line.

Opening hidden mail or reading a stranger's chat line limits the whole
session. Reading an event with a stranger as organiser or guest has the
same effect, including in lists.
From then on the agent may write only to `persons`. It cannot stop mail or
add, change or remove events. `agentmail.status` reports `stranger: true`. The limit stays with
that conversation through retries, resume, rebinding and restarts.

For a session started by agentmail with an `agent` in the settings, the last
open turn ends the conversation. Agentmail stops offering items, cancels
the pending wait and starts a fresh session. If the wait fired first,
that turn finishes in the old session. All counts, pauses, notices, pending
work and answers stay with the mailbox. History records the change.
An operator's start, bind or pause takes precedence. After a turn that
failed, the mailbox is paused and the fresh session waits for `resume`.
`agentmail.status` shows `managed: true` for a session that is replaced
this way; `bind`, also of the same session, ends that.

If replacement fails, the old session stays limited and agentmail tries
again after its next turn. A session given by `bind` stays in place.
The operator hears once when the limit stays.

An answer written while limited may quote a stranger. Opening such mail
limits the new session too. The draft carries `mixviu-agentmail-limited`.
In each chat the same rule covers the agent's own lines from its first
to its last limited write, including any intervening lines. A marked line
ID protects a write even if its sequence number never came back.

The service knows the agent by the Bus name of its tool server
(`mcp-s-SESSION-…`), which the broker stamps on each call. An agent with only these
two tools can't choose that name, so it can't write as another. The broker does not
reserve such names: a program that can reach this node's Bus by itself can take one.
So never give an agent with a mailbox a shell or other Bus tools.

## When something stops

| What | What happens |
| --- | --- |
| a turn fails before it answered | agentd gives the lines again, up to its limit |
| a turn fails after it answered | the next matching try returns `ALREADY_ANSWERED` and the earlier answer or action, including after resume or a new session |
| the turn keeps failing | the mailbox is paused, its lines stay unread, the operator is told |
| agentmail restarts | state is on disk; it asks agentd what became of its waits |
| agentd restarts | the waits are on agentd's disk; agentmail compares them |
| maild is away | the listener comes back by itself; a line keeps its ID, so it is filed once |
| an agent writes more than maild takes (60 lines a minute) | its chat tool waits up to 70 seconds, then says so |
| the session ends | the mailbox is paused; `agentmail.start` or `agentmail.bind` gives it a new one |

The listener follows Chat, EmailDelivery, Email and ContactCard. Mail changes
resume from disk, falling back to unread Inbox mail. A change to Contacts
rescans unread Inbox mail, and an email update can make mail moved out of
Junk eligible. A successful turn marks its items read. Agentmail sets the
`mixviu-agentmail-given` keyword with that read mark so a later rescan can
recognise the mail after the local record has been retired.
Unconfirmed read marks are retried and kept across session replacement.
When Contacts changes, agentmail revisits skipped unread chat lines.
Failed items and unanswered items during an operator pause stay unread for
`resume`. A chat's read mark never advances past a failed turn.

Agentmail checks metadata first, then fetches eligible bodies one at a time.
A failed fetch stays pending for up to three looks. A confirmed missing or
oversized mail is left out immediately. Agentmail tells the operator which
ID it left out. A connection failure on the metadata batch leaves the cursor
unchanged. Three consecutive failed scans, a missing person in Contacts,
a paging limit (200 pages) and the first
daily mail refusal at the cap also notify the operator. Status gives the last
error's method and type. A definite submission refusal releases the slot and
agentmail asks maild to remove the draft. A lost or ambiguous answer, including
`serverFail`, keeps both. Each action has up to 30 seconds. Mail submission
starts only when at least eight seconds remain, and the tool waits up to 40
seconds for the action's reply. A confirmed mail with the same goal, subject,
text, send time and choice of `all` is refused within the same turn. A plain reply and a
reply to all have the same goal. Different changes to one event and its
removal count separately.

Agentmail saves one submission key, the draft ID and any hold envelope before
asking maild to send. If the answer is lost, it repeats the same request once if time
allows, then at increasing intervals for up to 15 minutes. Maild returns
the first receipt for that key. A key conflict stops repeats. So does a
refused repeat: the first request may still be under way, so agentmail asks
a minute later, as below, before it reports the refusal.
`PENDING` means confirmation is still outstanding. `UNCONFIRMED` means
the action ran out of time. In either case leave the retries to agentmail.

After 15 minutes, and a minute after the last try, agentmail looks up the
submission by draft ID. If absent,
it removes the draft only if the Email state still matches the state before
the lookup. It checks again after removal because acceptance can precede
the move to Sent. A changed state or unreachable server leaves the decision open.
A confirmed failure restores the day's slot and the operator hears once
if the result came late. A reservation without a draft ID never submitted
anything. Another action for the same goal checks the earlier attempt first.
An operator pause suspends retries. Resume continues them and keeps the block
until the outcome is known. A pause cannot delay a mail that maild already
holds. A person can stop that mail in the mailbox.

Each look has a 20-second budget across all requests. It keeps its discovery
position and the items it has already fetched so the next look can continue.
The service fetches bodies for the next wake, with up to 20 items across
mail and chat. If the event stream
is unavailable for five minutes, agentmail tells the operator and checks
the mailbox every five minutes until it returns. Agentmail reports a failed
session start and the absence of `verifiedFrom`. It checks mail verification
support again when the stream opens.

## Bus actions

- `agentmail.start {address}`, `agentmail.bind {address, session}`
- `agentmail.pause {address?}`: lines wait, and the agent can't send. Without an
  address, all of them. `held` in the answer says for each mailbox how many mails
  maild still holds and when the next goes out, or `unknown`. They go out
  despite the pause. Stop them in the mailbox, or lock the account in maild,
  which holds them back.
- `agentmail.resume {address}`: what is unread is offered again. A line that wakes nobody by itself,
  such as one in a group that names nobody, comes with the next line that does. While a turn of a paused mailbox is
  still running it refuses with `BUSY`: that turn's end could mark lines read that nobody has
  answered. `agentmail.status` says `open: 0` when it is over. `resume` also refuses
  with `BUSY` while agentd is being asked which turns are open, for a moment after a
  pause, a send refused for it, a restart or a lost connection. After a turn that failed that is all
  of its chat since then, including lines that arrived while that turn ran.
  The retained answer records help identify previous attempts when items return.
- `agentmail.status` and `agentmail.history {address?, limit?}` for 30 days.
  A bound session can see its own mailbox and a local operator can see all
  mailboxes. History records what happened and when. The private state
  keeps the start of the agent's own answer for up to 200 unread items
  so agentmail can return `ALREADY_ANSWERED` when an item comes back.

## Tests

Run each file in `tests/` with `mix`. The policy, JMAP fixtures and stdio
tests run offline.
