# inputd

The input broker: keys become Bus commands, the user keys stay the user's, and the keyboard grab follows the VT.

Documentation: [`docs/inputd/README.md`](../../docs/inputd/README.md).

- `src/`: the daemon (Bus service, keymap file, evdev and uinput, the VT-aware grab).
- `../../libraries/inputd-schema`: the wire contract and user-key definition.
- `../../libraries/inputd-core`: the pure resolver and press-latched interceptor.
- `units/`: `inputd.service` (Bus only).
- `examples/inputd-grab.conf.example`: a drop-in that turns the grab on.

Use `--grab-keyboards --vt N` to intercept physical keyboards on VT N.
inputd discovers devices as they connect and disconnect, including
separate keyboard and consumer-control interfaces on composite devices.
Standalone pointer nodes stay with the compositor.
Use `--grab-name NAME` to select the first available keyboard-capable node
with an exact name, or `--grab DEVICE` to select a specific event node.
Both accept keyd's virtual keyboard. Explicit selections
log missing or refused devices and wait for them to become available.
The grab re-emits keyboard keys on a shared virtual keyboard. A grabbed node
with relative or absolute axes gets a companion with matching axis, button
and miscellaneous capabilities. It forwards complete reports until the grab
ends. Keyboard-only scan codes are discarded.

Each reader tracks its own modifiers, so a binding chord must be played
on one device. Unbound pass-through keys use one virtual keyboard.
`input.devices` reports the grabs and skipped nodes with reasons. After
10 seconds without a grab while active, inputd logs a warning and sends
one `notify.send` for that interval.

Tests: `cargo test -p inputd -p inputd-core -p inputd-schema`. None needs a device.

The keymap lives in the **configuration directory**, `<etc>/inputd/keymap.json`.
The root unit pins that path with `--keymap`. Manual privileged runs still
honour `STATE_DIRECTORY`, the paths root overrides and an explicit `--keymap`.

**Existing bindings are not carried automatically.** Before enabling the new
unit, the installer must copy the old state directory's `keymap.json` and
backups into `<etc>/inputd`, retaining the old data until acceptance. The
directory must be root-owned and mode 0700; the keymap must be mode 0600.
The scoped tmpfiles rule creates/corrects the directory idempotently. The
daemon's writable sandbox is that directory only. If no new keymap exists,
the daemon seeds the original built-in defaults, without personal bindings.

Logging is optional: the standard `RUST_LOG` filter takes precedence over
the inputd override. Missing or invalid filters fall back to the original
`info` behaviour; ignored invalid overrides print one stderr line. No
installed defaults file is needed for logging or headless startup.
