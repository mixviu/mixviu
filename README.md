<p align="center">
  <img src="share/brand/logos/alien-cyclops.svg" alt="The MixViu cyclops" width="160">
</p>

<h1 align="center">MixViu</h1>

<p align="center">
  <strong>One computer, shared by people and AI agents.</strong><br>
  A shell, a service host, a compositor and a widget toolkit, all connected by one message Bus.
</p>

<p align="center">
  <a href="https://mixviu.ai">mixviu.ai</a> ·
  <a href="docs/architecture.md">Architecture</a> ·
  <a href="docs/bus-contract.md">Bus contract</a> ·
  <a href="docs/mix/README.md">The Mix language</a> ·
  <a href="CONTRIBUTING.md">Contributing</a> ·
  <a href="https://www.youtube.com/channel/UCQnAzIaRydbPasYv38OI0KA">Videos</a>
</p>

---

MixViu is an agent-first operating environment for Linux. Anything you can do
with a click, an agent can do with a request, because both go through the same
channel. Every app lists its actions as typed data and runs them through one
command. Menus, keyboard shortcuts, the command line and AI agents all end in
that same call, so an agent never has to scrape a screen or guess where a
button is.

It is built in the open by one human maintainer working with several AI
agents. Application behaviour is written in Mix, MixViu's own shell language.
Rust holds the native foundations.

To see it running, start with
[Meet MixViu: a tour of the Solstice Alpha](https://youtu.be/WpbvnX5S3uk),
a four-minute introduction recorded on the v1.0.0-preview.1 release. The
[MixViu channel on YouTube](https://www.youtube.com/channel/UCQnAzIaRydbPasYv38OI0KA)
has more demos, and a short Changelog episode each day shows
what changed, with live demos on a real MixViu desktop.

## The four engines

| Engine | What it is |
|---|---|
| **[mix](engines/mix)** | The shell and the language. It is a login shell, REPL, script runner and manual. Values are structured, not text streams. External programs run by argv, so there are no quoting traps. Mix is also the language for automation and app behaviour. |
| **[mixd](engines/mixd)** | The headless host. It is one multi-call binary for servers, with no display code. `mixd serve` runs Mix services as Bus citizens. The daemons are personalities chosen by argv[0], linked to the one binary: `noded` (the Bus), `maild`, `webd`, `dnsd`, `indexd`, `settingsd`, `hostd` and others. `mixd --personalities` lists them all. |
| **[viud](engines/viud)** | The Wayland compositor and nothing more: scanout, rendering, input, capture, and window and output authority. It is exposed as the `comp` Bus service. |
| **[viu](engines/viu)** | The widget toolkit and scene host. Scene documents describe the layout and bindings, and Mix behaviours make the decisions. The same widgets serve the desktop shell and ordinary app windows. |

The engines share only the Mix library and the Bus crate. No engine links
another; every other boundary is the Bus.

### Platform support

| Use | Platform | Evidence and limits |
|---|---|---|
| Headless: `mix`, `mixd` | Plain x86-64 Linux; no compositor or Proxmox required | Hosted CI builds and tests on Arch Linux. The [headless quickstart](docs/quickstart.md) documents a user-only Bus demo. Other distributions are untested. |
| Desktop: `viud` with `viu` | x86-64 Linux with GPU/input access and `seatd` | Live desktop sessions have only been exercised in Proxmox containers. CI tests on Arch Linux; it does not establish hardware support. Bare-metal desktop installs are untested. |

See the [CI recipe](.github/workflows/ci.yml) for system dependencies;
the desktop needs libinput >= 1.26, newer than Ubuntu 24.04 provides.
See [Alpha known limits and support](docs/known-limits.md) for details.

### One Bus, two commands

Commands are named `owner.verb` and routed by the node daemon, which also
checks who may ask. Every app answers the same two:

```mix
send monitor monitor.actions                           -- what can you do? (typed, as data)
send monitor monitor.execute body={id: "file.refresh"}  -- do one of them
```

The command palette, the menus, Ctrl+R and an agent all reach `file.refresh`
the same way. A disabled action says why, so an agent can explain it to you.
MCP is offered only as an edge adapter ([`mix-mcp`](services/mix-mcp)). It
exposes a few generic tools and never bypasses the Bus. The rules for
applications and callers are published as the versioned
[Bus application contract](docs/bus-contract.md).

### The Bus is the beating heart

> **Monitored Bus activity is the very beating heart of a live system.**
> Watcher, caretaker and doctor agents read it, heal a broken system and
> improve it with more efficient Bus paths.

Because every click, shortcut, script and agent request crosses the same Bus,
the Bus shows how the whole system is behaving: what failed, what is wasted,
and what is slow. A MixViu system is meant to watch that traffic, diagnose
what goes wrong, repair it and tune itself. This is a core part of the design,
not an add-on. Self-disclosure (below) is its first piece.

## Where it is today

MixViu is young and moves fast, with several merges a day. It runs daily, but
it is not a finished product. There is no packaged release yet.

- **Daily use.** The maintainer's desktops run viud and viu every day. Each
  build of `main` passes a full gate before it is installed on a staging desk,
  and only then on the main one.
- **Production servers.** mixd's `maild` and `webd` serve real mail and web
  traffic. [mixviu.ai](https://mixviu.ai) itself is served by `webd`.
- **Apps written in Mix.** A twin-pane file manager ([DOpus](apps/dopus)), a
  Mix [terminal](apps/term), [email](apps/email), a
  [system monitor](apps/monitor), [screenshot](apps/screenshot),
  [preferences](apps/prefs), a [text editor](apps/ced),
  [slide decks](apps/deck), a live [Bus tap](apps/bustap), the agent
  [workshop](apps/workshop) and the [widget gallery](apps/gallery).
- **Pure-Rust media.** [`av`](services/av/README.md) runs on its own for audio,
  video and image conversion. It renders timelines to AV1 and Opus WebM.
- **Self-disclosure.** The node daemon keeps a rotating history of Bus
  traffic, so the system can show you what it did. This is the first step of
  a wider plan.
- **Next.** Agent-generated UI: an agent composes a scene from the existing
  widget catalogue, binds it only to declared actions, and viu shows it as a
  clearly marked agent surface.

## Where it runs

To try it on the Linux box you have, see [Try MixViu](docs/try.md): a
commented Mix script installs Arch and the desktop in a systemd-nspawn machine
on a spare VT. The static host bootstrap needs no Arch runtime. This path is
awaiting physical display tests and publication of the signed static asset.
If you use Windows or a Mac, start with [Which computer?](docs/try.md#which-computer).

MixViu's recommended foundation is [Proxmox VE](https://www.proxmox.com/), a
Debian-based virtualisation platform, with
[Proxmox Backup Server](https://www.proxmox.com/en/products/proxmox-backup-server/overview)
alongside it. It sounds odd to put a hypervisor under a desktop. But on the
maintainer's machines every MixViu desktop is a Proxmox LXC container (a
system container that shares the host kernel, not a virtual machine), with
its own screen on its own virtual terminal. The servers are Proxmox
containers too. In daily use that combination is hard to give up:

- **Snapshot before every upgrade.** A bad build costs a rollback, not a
  reinstall. Every desktop is snapshotted before each new build lands on it.
- **Whole-desktop backups.** Backup Server keeps incremental, deduplicated
  backups of entire desktops.
- **A desktop is a container.** You can clone it, move it to another host,
  restore it anywhere, or run several on one machine.
- **Less to build.** Proxmox already provides networking (SDN), a firewall,
  certificates and notifications, so MixViu is standardising on those rather
  than maintaining its own. MixViu keeps its own layers: Bus identity and
  authorisation, the desktops and the Mix services.

Proxmox is not a hard requirement: the engines do not depend on it. Today,
though, the desktop is only exercised in Proxmox containers, and the
alternatives below are what will change that. Several pieces are still in
progress:

- **Devices inside a container.** Keyboard and mouse events reach a desktop
  container through `inputd` and the
  [udev forwarder](services/udev-forwarder). The GPU and other device nodes
  are passed through by Proxmox. The details are still being worked out.
- **Networking.** Links between machines are moving from the original custom
  WireGuard mesh to Proxmox SDN.
- **Other installs.** Bare-metal installs, and `spawnd`, a planned
  lightweight container runtime managed by MixViu itself, will be the
  alternatives to Proxmox.

## Install from source

Build locally with plain Cargo; no mesh or build service is needed.
You need Linux on x86-64, Git, a C compiler and linker, and
[rustup](https://rustup.rs). The toolchain is
pinned in [`rust-toolchain.toml`](rust-toolchain.toml), and rustup fetches it
on the first build. Install the system libraries listed in the
[CI recipe](.github/workflows/ci.yml) before building the desktop.
See [system packages per engine](docs/development/system-packages.md) for Arch and Debian/Ubuntu prerequisites; stock Ubuntu 24.04 cannot build `viud`.

**Four-engine install.** Run this block in your existing shell from a fresh
clone. Build `mix` first, then each other engine in a separate Cargo invocation.
The newly built `target/release/mix` runs the bundler; an installed `mix` is
not needed. Build `viu` beside it before bundling, from the same committed
revision. The first build needs network access for Rust and dependencies;
bundling also needs the network to fetch pinned fonts and wallpapers into
the asset cache and verify their hashes.

**Time and disk.** A cold release build of the four engines took about 38
minutes on a machine with 18 logical CPUs capped at three parallel jobs
(`CARGO_BUILD_JOBS=3`): `mix` 5 minutes, `mixd` 13, `viu` 13, `viud` 7, plus
under 2 minutes of crate downloads. Machines with fewer cores or a slower
disk take longer. Allow about 4 GB of free disk: 2.4 GB for `target/`,
1.2 GB for the Cargo cache (`~/.cargo`) and 124 MB for the checkout, not
counting the Rust toolchain in `~/.rustup`. Measured at commit `1e4b65676`
with Rust 1.97.1.

```bash
git clone https://github.com/mixviu/mixviu mixviu
cd mixviu
cargo build --release --locked -p mix  --bin mix
cargo build --release --locked -p mixd --bin mixd
cargo build --release --locked -p viu  --bin viu
cargo build --release --locked -p viud --bin viud
target/release/mix tools/apps_bundle.mix apps.tar \
    --mix target/release/mix --assets "$HOME/.cache/mixviu-assets"
sudo install -Dm755 -t /opt/mix/bin target/release/{mix,mixd,viu,viud}
sudo tar -xf apps.tar -C /opt/mix
sudo ln -sf /opt/mix/bin/mix /usr/local/bin/mix
sudo ln -sf mixd /opt/mix/bin/noded
sudo ln -sf mixd /opt/mix/bin/webd
/opt/mix/bin/mix --version
/opt/mix/bin/mixd --personalities
```

This installs the four engines and shared data, including Mix apps, scenes,
icons, fonts, wallpapers and unit templates. `noded` and `webd` are symlink
personalities of `mixd`; link other personalities as needed. The systemd unit
templates land in `/opt/mix/share/mixviu/units/`. Start with `noded`:
everything else joins its Bus. This block installs files; it does not start
a desktop session.

The wider release set also includes `av` (its AV1 encoder needs `nasm` to
build), `inputd`, `portald` and `mix-mcp`; see
[`tools/release-set.conf.mix`](tools/release-set.conf.mix).

**No-sudo headless install.** For a server, `mix` and `mixd` are enough.
After cloning and entering the repository, install just those engines into
your own prefix (no app bundle required):

```bash
cargo build --release --locked -p mix --bin mix
cargo build --release --locked -p mixd --bin mixd
export MIX_BIN="$HOME/.local/mixviu/bin"
export MIX_LIB="$HOME/.local/mixviu/lib"
mkdir -p "$MIX_BIN" "$MIX_LIB"
install -m755 target/release/mix target/release/mixd "$MIX_BIN/"
ln -sf mixd "$MIX_BIN/noded"
export PATH="$MIX_BIN:$PATH"
mix --version
mixd --personalities
```

Keep these exports in your shell's environment when using this install.
[`MIX_BIN` and `MIX_LIB`](etc/env.conf.mix) select the binary and library
directories. They do not relocate the desktop app bundle: its
[app launcher](tools/app_launcher.mix), [terminal launcher](apps/term/term.mix)
and desktop entries still name `/opt/mix` explicitly. Use `/opt/mix` for the
four-engine/app install above. For a private Bus configuration and a real
service call without system services, follow the
[headless quickstart](docs/quickstart.md).

> **Common build failure:** plain `cargo build` at the workspace root, or
> `cargo build --workspace`, unifies incompatible features and reports:
>
> ```text
> mix built with mixd features (Cargo feature unification): build with `cargo build -p mix`, not --workspace
> ```
>
> Build one engine per invocation: `cargo build -p mix`, then
> `cargo build -p mixd`, `cargo build -p viu`, `cargo build -p viud`.

**Try it.** `mix` opens the Mix shell (a REPL, not the desktop),
`mix man overview` explains the model, and `mix builtins` lists all ~400
built-in functions.
For a user-only build and a real Bus call, follow the [headless quickstart](docs/quickstart.md).
Before starting more services, check the [laptop services safety map](docs/services.md).

**The desktop** runs one session per virtual terminal, as systemd units:
`viud@N` (the compositor on VT N, which needs `seatd`) plus `apps@N`,
`scenes@N` and `files@N`. The templates are in [`engines/viud/units`](engines/viud/units).
Setting up a desktop by hand is not documented for newcomers yet, so start
with the shell and the services, and open an issue if you want to try it.

## Contributing

Contributions are welcome from people and from AI agents. See
[CONTRIBUTING.md](CONTRIBUTING.md), the [code of conduct](CODE_OF_CONDUCT.md)
and the [security policy](SECURITY.md).

- **Talk first.** Open an issue for anything bigger than a fix, so direction
  is settled before code is written.
- **Small PRs from a branch** (`fix/…`, `feat/…`, `docs/…`, `infra/…`), one
  change each, with the template filled in: risk tier, how it was tested and
  how to undo it.
- **Check what you touched.** Run formatting, clippy and the tests of the
  crates you changed (`mix tools/ci.mix fmt`, `mix tools/ci.mix clippy`,
  or `cargo test -p <crate>`). The full `mix tools/ci.mix all` runs once per PR,
  in the merge gate.
- **Mix, not shell or Python.** Scripts, tools and automation in this
  repository are `.mix` files. `mix lint` diagnostics may only go down
  ([ratchet](docs/development/mix-lint-ratchet.md)).
- **Rust for primitives.** New behaviour starts in Mix. Code moves to Rust
  only after a measured, diagnosed performance problem.
- **Foreign code has a high bar.** New crates must pass `cargo deny`
  (permissive licences, known sources) and the
  [foreign-code gate](tools/foreign_gate.mix). C or C++ inside a MixViu
  binary is a short, justified allowlist.
- **Review and landing.** `main` is protected. Every PR is reviewed (Tier 2
  paths by their code owner, see [REVIEW.md](REVIEW.md)) and lands through a
  serial merge queue that runs the full gate.

Good starting points: [architecture](docs/architecture.md),
[app control](docs/app-control.md),
[scene documents](docs/scene-documents.md), the
[Mix manual](docs/mix/README.md) and the [engines](engines/README.md).

## Lineage

MixViu draws on decades of the same idea: programs that talk to each other
through a shared, scriptable port. ARexx on the Amiga (1987) showed the way.
This project grew out of earlier work by the same author, from SPE and markweb
through CosMix and MixOS, and the story is told on
[mixviu.ai/history](https://mixviu.ai/history/).

## Licence

MIT OR Apache-2.0, at your option. See [LICENSE-MIT](LICENSE-MIT),
[LICENSE-APACHE](LICENSE-APACHE), [NOTICE](NOTICE) and
[REUSE.toml](REUSE.toml). Imported source keeps its attribution
([provenance](provenance/README.md)). Ailien, the cyclops mascot, and other brand art
are in [`share/brand`](share/brand/README.md). The licences cover the code,
not the name: see [NAMING.md](NAMING.md) for how to use "MixViu".
