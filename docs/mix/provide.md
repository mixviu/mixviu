# provide — swap builtins in a test

`provide MAP … end` runs its body with the named builtins replaced by your own
functions. It is for tests: the code under test calls `read_file` or `run` as
it always does, and gets the fake.

```mix
fn page_size()
  return to_number(trim(read_file("/etc/page.conf"))) ?? 40
end

provide {read_file: fn($path) = "50\n"}
  print(page_size())      -- 50
end
```

The body runs in the current scope, like the body of an `if`. The fakes go
away however the body ends: normally, by an error, or by `return`, `break`,
`continue` or `exit`. `provide` is a reserved word, and still works as a map
key (`{provide: 1}`).

## What you can swap

- Every builtin that reaches outside the script: files, processes, the
  network, databases, the environment.
- `time`, `now_iso`, `monotonic`, `uuid`, `random`, `random_password` and
  `sleep`. Each is separate: with only `time` faked, `now_iso` is real.
- The statements `send` and `emit`: see [Bus messages](#bus-messages).

Any other name raises `PROVIDE_NAME`, with the nearest real name, before the
body runs. So does a value that is not a function or `"real"`. `exit` and
`panic` always stay real.

The name of a declared `fn` is only a string, so `{run: fake_run}` is refused.
Assign a lambda, `$fake_run = fn($cmd, $opts = nil) … end`, and write
`{run: $fake_run}`.

## Nothing real slips through

One fake closes its whole class. Fake `run`, and every other way to start a
process raises `PROVIDE_UNFAKED` inside the block, so the test still holds
when the code changes from `run` to `run_argv` or `sh`.

| Class | Some members |
|---|---|
| `process` | `run`, `run_argv`, `spawn`, `kill`, `chdir`, `export`, shell syntax, `ssh_run` and the other ssh builtins |
| `fs-write` | `write_file`, `mkdir`, `remove`, `sqlopen` |
| `network` | `http_get`, `tcp_connect`, `uevent_send`, the ssh builtins |
| `bus` | `send`, `emit`, `address` lines, `publish`, `clip_get` |
| `db`, `jmap` | `db_query`, `jmap` |

`mix builtins NAME` prints a builtin's main class. The ssh builtins start a
local `ssh`, so a fake in `process` or in `network` closes them. `fs-read` and
`env` never close: you can fake `read_file`, and `is_dir` still reads the disk.

A refusal fails the block even if the code under test catches it. The first one
is raised again when the body ends, also by `return`, `break`, `continue` or
`exit`. If the body ends with an error of its own, that error stays and
mentions the refusal. Of nested blocks, the one that fails is the innermost one
that closed the class. To test for a refusal, put the `try` around that block.

To let one call through on purpose, say so in the same map. Shell syntax
(`sh`, `$(…)`, a pipe to a command) goes by the name `sh`:

```mix
provide {run: $fake_run, run_argv: "real", sh: "real"}
  …
end
```

The rules hold inside a fake as well. A fake that calls another faked builtin
gets that fake, and one that calls its own name is refused.

Blocks nest, and the innermost fake wins. An outer fake answers a call that no
inner block fakes, even if an inner block says `"real"` or closed the class.
When no open block fakes the name, every block that closed the class must let
it through.

## Parameters and arguments

A fake must accept every call the builtin accepts. `run_argv` takes a list and
an optional map, so its fake is `fn($argv, $opts = nil)`. A fake with the wrong
parameters raises `PROVIDE_ARITY` before the body runs, with the list to copy.
When a builtin has no upper limit, or the host adds it, the count is checked at
each call instead: a `PROVIDE_ARITY` there fails the block even if it is
caught, as a refusal does.

Each call is checked against the real builtin's contract, for the number of
arguments and their types. Checks on a value, such as a number's range, belong
to the real builtin and are not repeated.

## Bus messages

A fake `send` gets the target, the command and the map of arguments, and always
returns `{rc, result, reply}`. The script reads them back as `$rc`, `$result`
and `$reply`, as it does after a real send. No Bus is needed.

```mix
provide {send: fn($target, $command, $args) = {rc: 0, result: 14, reply: {size: 14}}}
  send "settingsd" settings.get key="font.size"
  print($rc .. " " .. $reply.size)      -- 0 14
end
```

- A failed send is an answer too: `{rc: 10, result: "no such key", reply: nil}`,
  or `rc: -3` for a host with no Bus.
- Anything else, a missing field included, raises `PROVIDE_REPLY`, and fails the
  block even if it is caught, as a refusal does. A `raise`
  in the fake is an error in the test, not a failed send.
- `timeout=` is taken out before the fake sees the arguments.
- Lines in an `address` block go to the same fake. So do `publish`, `clip_get`
  and `clip_set`, as the message they would send: `publish` arrives as
  `("noded", "topic.publish", {name, retain, body})`, and the clipboard as
  `("clipd", "clipboard.get", {body})`. An entry of their own wins:
  `clip_get: fn($selection_or_mime = nil, $mime = nil) = "text"`.
- `emit` has an entry of its own, with the same three parameters. What it
  returns is ignored.
- `bus_call`, `port_exists`, `subscribe`, `unsubscribe`, `reply`,
  `noded_register` and `bus_reconnect` need their own entries.

## Recording calls

A fake can `push` to a list at the script's top level:

```mix
$calls = []
$run = fn($cmd, $opts = nil)
  push($calls, $cmd)
  return ""
end
provide {run: $run}
  deploy("web1")
end
print($calls)
```

Write a fake of several lines before the block, as here: inside a map, a new
line does not end a statement.

The list must be a top-level variable; the fake may be made anywhere. A lambda
copies the local variables of the function it is made in, so a `push` to a
local list changes the copy, and the list outside stays empty.

## Handlers, timers and modules

- The fakes belong to the code that runs the block. An `on` handler or a task
  that runs meanwhile keeps the real builtins.
- `task_start`, `timer_once`, `interval` and `on` are refused inside the block,
  because their work runs after the fakes have gone. You can fake all but `on`.
- `fs_watch`, `net_watch` and `uevent_watch` are refused too, until the map
  fakes them or lets them through. Write `fs_watch: "real"` when `fs_wait` uses
  the watch inside the block.
- `require` works inside the block for a module that is already loaded. A
  first load is refused, because the module would keep what it worked out from
  the fakes. Require it before the block. `include` follows the same rule.
- `source` runs inside the block, and what it sets there from the fakes stays
  set. Source a settings file before the block.
- A function that the host adds, such as `ai`, may reach anything. It is
  refused once a class is closed, until the map names it.

## Tests only

The file that holds the block must be a test: under a `test` or `tests`
directory, or named `test.mix`, `*-test.mix` or `*_test.mix`. `mix -c`, the
prompt and stdin work too. An `on` handler is judged by the file that defines
it. Anywhere else, under `--serve` or under a capability policy, the block
raises `PROVIDE_TEST_ONLY`. `mix lint` applies the same rule to the same file.

## What it does not cover

- Child processes, and the body that `ssh_mix` runs on another host.
- A builtin that another builtin uses inside the engine: a fake `read_file`
  does not change what `load_data` reads.

## Errors

| Code | Meaning | Lint |
|---|---|---|
| `PROVIDE_NAME` | Not a map, a name that can't be swapped, or a value that isn't a function or `"real"` | `MIX-E1591` |
| `PROVIDE_ARITY` | The fake can't take every call the builtin takes | `MIX-E1592` |
| `PROVIDE_UNFAKED` | A real call that the block closed, raised at the call and, if caught there, as the block ends | |
| `PROVIDE_REPLY` | A fake `send` returned something other than `{rc, result, reply}` | |
| `PROVIDE_TEST_ONLY` | The file isn't a test, or the script runs under `--serve` or a policy | `MIX-E1590` |

## See also

- [errors](errors.md) · [functions](functions.md) · [modules](modules.md) ·
  [Bus messaging](bus.md) · [capabilities](capabilities.md) for the classes · [lint](lint.md)
