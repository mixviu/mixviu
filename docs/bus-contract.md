# The MixViu Bus application contract

**Version 1.1.0, 2027-01-02.** The rules any program follows to be a MixViu
application on the Bus, and the rules any caller (a script, a menu, an agent)
can rely on. Each change bumps the version and adds a dated entry to the
[changelog](#changelog). What MixViu is and why the Bus is the only boundary
is in [architecture.md](architecture.md); this page does not restate it.

The contract is published under the repository's licence, MIT OR
Apache-2.0. Anyone may implement it. Say which version you implement (see
[Naming](../NAMING.md) for how to say so).

## 1. Transport

There is one transport, the Bus. Commands are named `owner.verb`. Every name
is lowercase, and dots separate the segments. Commands are routed by the node
daemon, `noded`, which also checks who may call them. A request carries a
JSON object body and gets one reply: an integer `rc` and a body. `rc` 0 means
success. The [Bus guide](mix/bus.md) covers `send`, `emit`, `publish`, `on`
and serve mode from Mix.

MCP and other protocols are edge adapters. They translate to Bus calls and
never reach an application any other way (see [§7](#7-agents)).

## 2. Discovery

Every service answers two protocol commands:

- `HELP` returns a JSON list of command descriptors
  `{name, args, description, read_only}`. `HELP` itself comes first, and
  every served command follows once, in a stable order. `read_only` is true
  exactly for commands the service declares as queries; false also covers
  "not declared".
- `app.describe` returns the same list, unless the service documents a richer
  describe object.

On `noded` and `log`, both replies start with `HELP` and `app.describe`, in
that order. The remaining rows describe the commands served at that address.
The logger's observation connection (`log-observe-<pid>`) answers both with
an empty list because it only consumes events. An unknown command gets
rc 10 and a body with `error_code` set to `UNKNOWN_COMMAND`, a `message` and
a `hint` naming `HELP`. The broker also keeps its `error` header.

Local callers can describe the broker. With remote policy enforced, both
commands require a matching allow just like `noded.list`. Without one the
broker returns rc 10 and `remote_not_allowed`. A true `read_only` means the
command changes nothing observable by another caller. Local socket and
operator restrictions still apply.

A connected service also publishes its command names to the broker with
`noded.commands.set` (`mix --serve` does this for you). Bus history prints
only names the broker can vouch for this way.

`noded.list` includes the integer `meta["noded.commands"]` on each
registration. It counts distinct names in the current manifest and is zero
when none are declared. The count reveals no names and says nothing about
whether the service answers discovery. Session rows include it when the
broker has a registration and can show metadata. Name-only rows stay strings.

`noded.commands.owner {command}` answers `{command, services}`: the local
services that declare this exact command, by name. The list is empty when none
does, and has several names when more than one does. Only a program on the same
machine may ask, through the local Unix socket.

Discovery grants nothing. Being able to see a command does not authorise a
call to it.

## 3. Actions: `<app>.actions`

An application exposes what it can do as data. `<app>.actions` takes `{}`
and returns `{actions: [row, ...]}`, one row per command:

| Field | Type | Meaning |
|---|---|---|
| `id` | string | Dotted command id, stable across releases, e.g. `file.refresh` |
| `label` | string | Human label, already localised |
| `menu` | string or null | The menu it appears in, if any |
| `shortcut` | string or null | Key chord, e.g. `Ctrl+R` |
| `more` | list of strings | Further chords, when present |
| `enabled` | boolean | Whether `execute` would run it now |
| `reason` | string or null | Why it is disabled, written for a person |
| `checked` | boolean or null | Toggle state, for toggles only |
| `class` | string | `intent`, `query`, `input` or `system` (below) |
| `schema` | JSON Schema or null | The `params` it accepts; null when it takes none or has no published schema |
| `args` | object | Argument names mapped to type and meaning. A trailing `?` marks an optional name and is omitted when calling. |
| `command` | string | Direct Bus command accepting the listed arguments as its body. When absent, call `<app>.execute` with the row's `id`. |
| `args_path` | list of strings | Where to put the arguments in the request body when it differs from the default. The default is `["params"]` for execute and the body itself for a direct command. |

Callers must ignore fields they don't know, and applications may add
metadata. A disabled command gives its `reason`, so an agent can tell the
person why.

**Classes.**
- `intent`: changes what the application holds or what another caller sees.
- `query`: changes nothing another caller could observe.
- `input`: synthetic low-level input.
- `system`: session plumbing, such as showing a window.

When in doubt, a command is `intent`.

## 4. Execute: `<app>.execute`

`<app>.execute {id, params?}` runs one command. The body is exactly those
two fields, and unknown fields are refused. Menus, keyboard shortcuts, the
command palette, scripts and agents all end in this same call, and the
application checks enablement and parameters every time, whoever is asking.

- **Success:** rc 0, with the command's result as the body.
- **Failure:** a non-zero rc and a body `{error_code, message}`. `message` is
  for a person and is passed through unchanged. Version 1.0 recommends these
  codes:
  - `UNKNOWN_ACTION`: no such id;
  - `DISABLED`: the message gives the reason;
  - `ARGUMENT`: bad `params`;
  - `UNAVAILABLE`, `BUSY`, `CONFLICT`: state refusals.

  Existing applications do not all use these yet (some send
  `INVALID_ARGUMENT`), so callers must treat any non-zero rc as failure and
  show the message. Making the codes uniform is a planned 1.x change.
- **Retries:** an execute is never replayed by the transport. A caller that
  resends a mutation is responsible for it. Where an application offers
  `request_id` deduplication, it documents it in `app.describe`.

## 5. What happened: `<app>.action.executed`

After running an `intent`, `input` or `system` command, an application
publishes it on the topic `<app>.action.executed`. Queries are not
published. The event body (version 2) is:

`{v: 2, run, seq, at_ms, id, origin, params, result, dropped}`

- `run`: this process's run token. `seq` increases within a run.
- `origin`: how the command was reached: `menu`, `shortcut`, `palette`, `ui`
  (any other control), `bus` (`execute`) or `macro`.
- `params` and `result`: inline up to 4096 bytes of compact JSON. A larger
  value is replaced by `{bytes, sha256}`.
- `dropped`: how many events were lost to a full queue since the last one.

A watcher sees the same stream whether a person clicked or an agent called.

For `remote.action.executed`, `params` and `result` are always empty
objects. File names, paths and peer details stay in authorised RPC replies.

## 6. Bus history

The broker records every message as metadata: direction, source, target,
command, outcome, rc, size and correlation id. Only names the broker vouches
for are printed. Others are replaced by fixed labels or per-boot handles, so
history does not leak account, customer or mailbox names. History never
reorders or drops a row. The rules are in
[BUS-HISTORY.md](../services/noded/BUS-HISTORY.md).

## 7. Agents

AI clients reach applications through [mix-mcp](mix-mcp/README.md), which
exposes three generic tools for this contract:

| Tool | Bus call |
|---|---|
| `app_describe {service}` | `app.describe` |
| `app_actions {service}` | `<service>.actions` |
| `app_execute {service, id, params?}` | `<service>.execute` |

There is never one MCP tool per action. An application that follows this
contract is usable by agents with no adapter work at all.

## 8. Hosted applications

Some applications don't speak the Bus themselves, such as an upstream program
with its own command interface or its own MCP server. One of these joins
through an **adapter**: a separate Bus service, usually a `mix --serve`
script, that represents the program on the Bus. The program gets no Bus
client and no Bus credentials. An adapter follows §§2 to 6 like any
application, and also:

1. **Says it is an adapter.** `app.describe` returns a describe object with a
   `hosted` member:

   `{upstream, upstream_version, adapter_version, mode, limits}`

   `mode` is `window` (driving a live window) or `headless`. `limits` is a
   list of plain-language limitations.
2. **Claims no schema it lacks.** If the program gives no parameter schema,
   `schema` is null. The adapter does not invent one from a generic object.
3. **Doesn't switch modes silently.** If the window it drives has gone,
   `execute` fails with `UNAVAILABLE`. It never falls back to headless
   operation or to another document.
4. **Bounds every call.** Each call has a timeout and an output limit. A
   timeout or a lost program is reported, not retried, and a mutation is
   never replayed.
5. **Keeps document contents out of events.** The `params` and `result` in
   `.action.executed` must not carry document contents or credentials. Use
   references (paths, ids) and the size/hash form.
6. **Doesn't widen authority.** Only the program's own command set is
   exposed. No raw pass-through and no UI-drive commands until an adapter
   version documents them.

An adapter changes nothing for callers. The test of a correct adapter is that
the generic tools in §7 drive it with no change to mix-mcp.

## 9. Example

Discover and run, from Mix. `send` sets `$rc`, `$result` and `$reply`, which
is the parsed reply body:

```mix
send monitor app.describe body={}
send monitor monitor.actions body={}
$rows = $result.actions
print(filter($rows, fn($r) = $r.enabled and $r.class == "intent"))

send monitor monitor.execute body={id: "file.refresh"}
if $rc != 0 then
  print($reply.message)
end
```

Watch what happens, from a `mix --serve` service:

```mix
subscribe("monitor.action.executed")
on "monitor.action.executed"
  print $event.body.id, $event.body.origin
end
```

The same three steps from an agent are `app_describe {service:"monitor"}`,
`app_actions {service:"monitor"}` and
`app_execute {service:"monitor", id:"file.refresh"}`.

## 10. Stability

- **1.x** releases only add things: new optional fields, new recommended
  error codes, new adapter rules that existing adapters already meet.
- A field is removed or its meaning changed only in **2.0**, with the old
  form accepted for at least one release.
- The command registry (`docs/docs/spec/bus/commands.conf.mix`) records each
  command's owner, version, class and schema.

## Changelog

- **1.1.0, 2027-01-02.** Added broker and logger discovery, structured
  unknown-command replies and the optional command count in `noded.list`.
- **1.0.0, 2026-12-09.** First published version. It describes the contract
  as built at the Solstice release:
  - discovery (HELP, `app.describe`, command manifests);
  - `<app>.actions` rows and `<app>.execute {id, params?}`;
  - `.action.executed` v2 events;
  - Bus history projection;
  - the mix-mcp mapping;
  - rules for hosted-application adapters.
