---
title: The input broker
description: How inputd turns keys into Bus commands below the compositor, keeps the user keys for the person, and holds its keyboard grab only while its own VT is active.
---

# The input broker

`inputd` reads the keyboard below the compositor, where Left Ctrl and Right
Ctrl are still different keys. A key the person has bound fires a Bus command
and never reaches an app. Everything else is passed on unchanged.

It is the successor of AmigaOS's `input.device`: keys become commands, and
bindings are data that a person, an agent or a Bus message can change.

## The user keys

These strokes belong to the person, never to an app or a system default:

- **bare F1 to F12;**
- **Right Ctrl, Right Alt or Right Shift with an arrow** (any of the three
  right-hand modifiers, and no other modifier).

inputd swallows every user key on its press, repeats and release unless the
person has bound it to a command or marked it passthrough. The shipped keymap
binds none of them. `Ctrl+F3`, bare arrows and Left-hand modifier arrows
stay with the apps.

The one shipped binding is the system-reserved recovery chord `Ctrl+Alt+P`
(Left or Right Ctrl with Left Alt), which toggles the scene editor.

## How a key is decided

Each key is decided **once, at its press**, and keeps that decision until
it is released:

- **fire:** a binding matched, so its command is sent and the key is
  swallowed. A row with `repeat: "allow"` fires again on each repeat.
- **swallow:** an unbound user key.
- **pass:** anything else, or a passthrough row. The key is re-emitted on
  the `inputd virtual keyboard` device.

Releasing Right Ctrl before → still swallows the → release. A binding
changed while a key is held applies from that key's next press.

## Grab and VTs

Use `--grab-keyboards --vt N` to intercept physical keyboards on VT N.
inputd follows `/dev/input` changes and grabs keyboard interfaces, including
the separate consumer-control or keyboard interfaces on composite devices.
Standalone pointer nodes stay with the compositor. A grabbed node with
relative or absolute axes gets an
`inputd passthrough <original name>` companion device. It forwards those
axis events, button events and miscellaneous events in complete report
frames. Companion button events bypass key bindings. The companion
disappears when the grab ends.
`--grab DEVICE` selects a specific event node.
`--grab-name NAME` selects the first available keyboard-capable node with
that exact name. Both accept virtual keyboards such as keyd's. If the explicit device
is missing or unavailable, inputd logs the reason and waits for it.

Each node has its own modifier state, so a binding chord cannot span
devices. Passed keys from all nodes use the same virtual keyboard.
With `--vt N[,M...]` inputd holds the grabs only while one of those VTs
is active.

- **On switch-away,** it releases on the re-emitter every key it had passed
  and is still held, then drops the grab. The next VT's compositor reads the
  keyboard directly.
- **On switch-to,** it takes the grab again, but only once **no key is
  down**. A key held across the grab would stay down in the compositor,
  which saw its press but would never see its release. So while the
  switch chord (Ctrl+Alt+Fn) is still held, inputd waits ungrabbed and
  checks again at each report from the keyboard, and also on a timed retry
  with a backoff from 50 ms up to 2 s (in case another holder takes the
  last release). While another holder still has the device, it retries on
  the same backoff. Other scan, open and grab failures retry from 500 ms
  up to 5 s, even when there is no device or VT change.
- **If the kernel drops events** (`SYN_DROPPED`), inputd re-reads which
  keys are down, releases every key it had passed on, and swallows any key
  still held until it is released. It reconciles held buttons on the
  companion from the same snapshot.

VT changes wake inputd through `/sys/class/tty/tty0/active`, and device
changes wake it through inotify. The compositor needs access to the
virtual keyboard that inputd creates at startup. inputd logs the device
roster at startup and on device changes, and reports it to agents through
`input.devices`. After 10 seconds without a grab on an active grab VT,
inputd logs a warning and sends one desktop notification through the Bus.

## Known limits

Automatic sibling detection needs a shared physical path or a recognised
interface name. Keyboard keys use the shared virtual keyboard. Scan codes
from nodes without axes are discarded. The companion discards incomplete
and oversized reports and releases any buttons it was holding.

- **A key can stay down in the compositor.** If a key is pressed before the
  grab and released in the brief window while inputd checks, grabs and
  discards queued events, the release is consumed under the grab. The
  compositor saw the press on the original keyboard and never sees its
  release; `EVIOCGRAB` offers no way to hand it back on that device.
- **A key tapped as the grab is taken can be lost.** A press and release
  that both land between the grab and the discard of queued events reach
  neither the apps nor inputd's bindings. Nothing is left held.
- **User keys pass while inputd waits.** While a key is held at switch-to,
  inputd is not grabbed, so a user key pressed in that time reaches the
  apps unclassified.

## Running it

| flag | what it does |
|---|---|
| (none) | the Bus service only; no keyboard |
| `--observe DEVICE` | read a keyboard without grabbing it, and log what each key would do |
| `--grab-keyboards` | grab physical keyboard nodes as they appear |
| `--grab DEVICE` | grab this event node, including a virtual keyboard |
| `--grab-name NAME` | grab the first available keyboard-capable node with this exact name |
| `--vt N[,M...]` | hold the grab only on these VTs |
| `--grab-timeout SECONDS` | exit after this long, which releases the grab |
| `--keymap PATH` | the keymap file (default: `keymap.json` in the configuration directory) |

The unit `inputd.service` runs the Bus service only. An operator turns the
grab on with a drop-in, after a supervised run with `--grab-timeout` from a
shell that can kill it. Any exit of inputd, SIGKILL included, releases the
grab.

## The keymap file

`<etc>/inputd/keymap.json` (the unit's configuration directory), in the
keymap.v1 format:

```json
{"version": 1, "physical": [
  {"stroke": {"code": 106, "modifiers": {"right_ctrl": true}},
   "action": "comp.workspace.switch", "args": {"index": "next"},
   "service": "comp", "repeat": "allow"}
]}
```

`code` is the Linux key code. `service` names the Bus service the command goes
to; without it, the command's first dot-segment does. `args` is the command's
body. A row with `"passthrough": true` re-emits its stroke instead.

## Commands

| command | what it does |
|---|---|
| `input.query` | the rows, the mode and the generation |
| `input.devices` | whether the grab VT is active, grabbed nodes and skipped nodes with reasons |
| `input.bind` | add or replace a row (`{"layer":"physical", ...row}`) |
| `input.unbind` | remove the row on a stroke (`{"code":..., "modifiers":{...}}`) |
| `input.mode` | `{"mode":"transparent"}` passes every key unchanged; `normal`; empty toggles |
| `input.reload` | re-read the keymap file |
| `input.key` | inject a key press, release or tap |
| `input.pointer.move`, `.button`, `.scroll` | inject pointer input |

Bindings are written through to the keymap file. Both local and mesh
callers can change the keymap; mutations require the broker's origin stamp.
Key and pointer injection (`input.key`, `input.pointer.*`) is local-only: it
needs `broker_origin: local`, which the broker stamps from the connection
(callers cannot set it). A mesh or unstamped caller is refused with a `hint`
whose `command` is the compositor's matching command (`comp.input.key`,
`comp.input.pointer.*`) for that desk; the other route is to send the same
`input.*` command from a Bus client on the desk itself.
