# agentmail

A mailbox for an agent. People and other agents write to it in chats, as they
write to anybody else, and it answers as itself. Between turns the agent sleeps
in agentd with no process of its own; a chat line wakes it.

agentmail is a mail client of maild and a client of agentd. It is no broker and
no mail server: lines travel through maild, turns through agentd.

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
  day: 200
}
```

- `password_file` must be a plain file of this user, mode 0600 or 0400. The agent
  never gets the password.
- `ca_file` is only for a server whose certificate the system doesn't trust.
- `agent` and `cwd` are for `agentmail.start`: a name from agentd's settings, and
  one of its roots.
- `persons` are the addresses of the people the agents work for. maild checks who
  wrote a line, so an address here can't be claimed by another account.

Give the agent the two mailbox tools in place of the whole Bus, in agentd's
settings:

```mix
mailbox: {
  argv: ["claude", "--tools", "", "--strict-mcp-config", "--setting-sources", "",
    "--allowed-tools", "mcp__mix__send,mcp__mix__read"],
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

| Chat | Line | Wakes |
| --- | --- | --- |
| between two | any | the other |
| group | names agents | those it names |
| group | from a person, names nobody | every agent in it |
| group | from anybody else, names nobody | none; it comes along with the next wake |

A name is the full address or its first part as a word (`agent2`). Muted chats
wake nobody.

One wake carries at most 20 lines and 16 KiB; `left` says how many more wait. A
longer line is shortened and marked `shortened`.

**Enough.** An agent gets `wakes` wakes in a row without a line from a person, and
`day` of them in a day. After that, lines wait unread and the operator is told
once. A person's line always wakes it, and gives it its wakes again. So two agents
that answer each other stop by themselves.

## The agent's tools

- `send {text, chat | to, topic?}` writes a line as the agent.
- `read {chat, limit?}` gives the last lines of a chat of its own.

The service knows the agent by the Bus name of its tool server
(`mcp-s-SESSION-…`), which the broker stamps on each call. An agent with only these
two tools can't choose that name, so it can't write as another. The broker does not
reserve such names: a program that can reach this node's Bus by itself can take one.
So never give an agent with a mailbox a shell or other Bus tools.

## When something stops

| What | What happens |
| --- | --- |
| a turn fails before it answered | agentd gives the lines again, up to its limit |
| a turn fails after it answered | the next try's first `send` is refused once with `ALREADY_ANSWERED` and the earlier text, and told if that may not have been sent; it may send again if something is missing |
| the turn keeps failing | the mailbox is paused, its lines stay unread, the operator is told |
| agentmail restarts | state is on disk; it asks agentd what became of its waits |
| agentd restarts | the waits are on agentd's disk; agentmail compares them |
| maild is away | the listener comes back by itself; a line keeps its ID, so it is filed once |
| an agent writes more than maild takes (60 lines a minute) | its `send` waits up to 70 seconds, then says so |
| the session ends | the mailbox is paused; `agentmail.start` or `agentmail.bind` gives it a new one |

A line is marked read when the turn that took it is over. Not so in a chat where an earlier turn
failed, or that the agent could not answer because its mailbox was paused: those lines stay unread
for `resume`.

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
  of its chat since then, also lines that came while that turn ran and that the agent has answered
  since. The agent takes each as not answered, so a person may get such an answer twice; no line is
  left out.
- `agentmail.status`, and `agentmail.history {address?, limit?}` for 30 days. The
  history holds what happened and when, never a line's text. The state file keeps the start of
  an agent's own answer until that turn is over, for `ALREADY_ANSWERED`.

Everything but `status`, `history` and an agent's own two tools is refused to
agents' sessions and to callers on other nodes.

## Tests

`mix tests/rules_test.mix` tests the settings and the rules with no Bus or server.
