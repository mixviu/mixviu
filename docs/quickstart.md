# Headless quickstart

Build the shell and service host, then make a real Bus call as your own user.
You need x86-64 Linux, Git, a C compiler and linker, and rustup. The pinned
Rust toolchain is fetched on first use. Allow extra time for an uncached
toolchain or dependency download; five minutes is a target, not a cold-build
guarantee. No desktop, root access or installed MixViu prefix is needed.

## Build

In your existing shell:

```text
git clone https://github.com/mixviu/mixviu mixviu
cd mixviu
cargo build --locked -p mix --bin mix
cargo build --locked -p mixd --bin mixd --no-default-features --features noded
target/debug/mix -c 'print(6 * 7)'
```

```text
42
```

Keep the Cargo invocations separate: building `mix` and `mixd` together
unifies incompatible shell and service features, which the build guard
refuses. This smaller `mixd` build includes only the `noded` personality.

## Open the REPL

```text
target/debug/mix
```

Type this in Mix:

```mix
print(6 * 7)
```

```text
42
```

## Start a private Bus and service

Continue in that REPL. These variables point at your clone and a fresh scratch
directory. The explicit broker account trusts your own user, and `listen: []`
disables TCP listeners. All calls use the scratch Unix socket. The socket
contract requires traversable ancestors, so only this new scratch directory
is set to mode 0755; existing directories are left alone.

```mix
$repo = realpath(".")
$scratch = trim(run_argv_must(["mktemp", "-d", "/tmp/mixviu-demo.XXXXXX"]))
run_argv_must(["chmod", "0755", $scratch])
export MIX_BIN = $repo .. "/target/debug"
export MIX_ROOT = $scratch
export MIX_NODE_CONFIG = $scratch .. "/node.conf.mix"
export MIX_BUS_SOCKET = $scratch .. "/bus.sock"
export MIX_BROKER_ACCOUNT = trim(run_argv_must(["id", "-un"]))
export MIX_DAILY_HUB = $scratch .. "/daily"
export MIX_DAILY_MEDIA = $repo .. "/media"
write_file($scratch .. "/node.conf.mix", "node: \"quickstart\"\nnoded: {listen: [], unix_socket: \"" .. $scratch .. "/bus.sock\"}\n")
run_argv_must(["ln", "-s", $repo .. "/target/debug/mixd", $scratch .. "/noded"])
$broker = spawn([$scratch .. "/noded", "serve", "--no-monitor", "--no-log"], {cwd: $scratch, stdout: {file: $scratch .. "/noded.log"}, stderr: {file: $scratch .. "/noded.log", append: true}, die_with_parent: true})
sleep(1)
$service = spawn([$repo .. "/target/debug/mixd", "serve", $repo .. "/services/daily/scripts/daily.mix", "--name", "daily"], {cwd: $scratch, stdout: {file: $scratch .. "/daily.log"}, stderr: {file: $scratch .. "/daily.log", append: true}, die_with_parent: true})
sleep(1.5)
```

`noded` is an argv[0] personality of `mixd`, hence the scratch symlink.
The existing `daily` service exposes the media pipeline's actions. Here we
only read a day's status; no pipeline runs, credentials or hardware are needed.
The monitor and traffic logger are disabled for this short session.

## Discover and execute

```mix
send daily daily.actions
print($rc)
send daily daily.execute body={id: "status", params: {date: "2026-12-04"}}
print($rc)
```

The long action listing is omitted below with `...`. The REPL displays each
reply automatically; `print($rc)` then shows its status code.

```text
...
0
{date: 2026-12-04, schema: mixviu.daily.status/1, stages: {manifest.build: {state: pending}, post.write: {state: pending}, review: {state: pending}, screencast.record: {state: pending}, script.write: {state: pending}, tts.render: {state: pending}, video.assemble: {state: pending}, visuals.render: {state: pending}}}
0
```

`0` means the request succeeded. `actions` describes the service's interface
as data; `execute` selects one action by its `id`. A new day's stages are
pending because this example has not run the pipeline.

## Shut down

In the same REPL, stop both children before removing their scratch files:

```mix
print(kill($service))
sleep(0.5)
print(kill($broker))
sleep(0.5)
run_argv_must(["rm", "-rf", "--", $scratch])
exit
```

```text
true
true
```

If a call fails, inspect the scratch `daily.log` and `noded.log` before
cleanup. Keep these commands in one REPL so the process IDs remain available.

## Where next

For a local signed desktop release, use `--release-dir DIR --trust-file FILE`
with [mixit try](try.md#testing-an-unpublished-build) or
[mixit install](install.md#upgrade-a-proxmox-desk-installed-with-mixit).
Keep `revoked_signers` beside your trust file or pass `--revoked-file FILE`
with a list outside the release directory. Mixit checks the published list
too when GitHub is reachable and uses your trust-side list alone offline.

Check the [laptop services safety map](services.md) before starting more services.
See [Alpha known limits and support](known-limits.md) for platform coverage
and how to get help.

Read `mix man overview` and `mix man syntax` (also available in the
[manual](../engines/mix/README.md)), then the [architecture](architecture.md) and
[contributor guide](../CONTRIBUTING.md).
