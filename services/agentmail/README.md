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
subjects, topics and attachment names. `left` counts waiting items and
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
and text spend the ordinary allowance. The mailbox remembers the last 200
distinct fingerprints with their original mail IDs. Only qualifying items
carry `person: true`.

## The agent's tools

- `read {}` lists up to 50 past items. Set `side` to `ahead` for upcoming
  events. Filter by `show` (mail, chat, event), `person` addresses or `text`.
  Continue with `read {cursor}`. Open an item with `read {key}`.
- `read {contacts: ""}` lists contacts. Give search text to narrow the list.
- `do {act: "chat.send", chat, text}` answers a chat. For a new chat use
  `to` with up to five addresses and an optional `topic` instead of `chat`.
- `do {act: "mail.send", to, subject, text}` sends plain text.
  `do {act: "mail.reply", key, text}` answers only the verified sender.
  No forwarding, Bcc, files or automatic retry of unconfirmed mail.
- `do {act: "event.add", title, start, end}` adds a private event in the
  first event calendar in account order. Use UTC times such as
  `2027-01-05T01:00:00Z`. Remove a private event with
  `do {act: "event.remove", key}`.

Every recipient and every other chat member must still be a contact.
Before writing, agentmail checks the address book state and refreshes changed
contacts. Lists show only key, time and a plain address if available for
strangers' mail, unverified mail and mail addressed elsewhere. The agent's
own mail filed solely in Sent or Drafts is exempt.

Opening hidden mail or reading a stranger's chat line limits the whole
session. Reading an event with a stranger as organiser or guest has the
same effect, including in lists.
From then on the agent may write only to `persons` and cannot add or remove
events. `agentmail.status` reports `stranger: true`. The operator hears once.
The limit survives retries, resume, binding the same session and restarts.
An older session with no record of its reads starts limited. Only starting
a new session or binding a different session lifts it.
Binding back to an earlier session forgets that session's limit.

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
seconds for the action's reply. A confirmed mail with the same goal, subject
and text is refused within the same turn.

Agentmail checks maild for a submission for that draft before allowing
another send to the same goal. A matching record confirms the earlier send.
The absence of a record leaves the block in place, since local delivery can
happen before maild records the submission. After 15 minutes, agentmail
tells the operator once. A successful `agentmail.resume {address}` clears
unconfirmed blocks, including old ones without draft IDs. Check Sent before
resuming a mailbox with an unconfirmed submission. The send may have happened.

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
  address, all of them.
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
