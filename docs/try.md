# Try MixViu on the Linux box you have

This path is awaiting a signed release containing `mixit` and physical
display tests on Arch and a non-Arch host. It is not yet a verified hardware
support claim. The commands below are the release procedure users will follow.

## In short

- **What it does:** puts Arch and MixViu into one removable machine on your
  disk and starts a MixViu desk on a spare virtual terminal. Your own desktop
  keeps running; you switch between the two with a key.
- **What you need:** a recent x86_64 Linux desktop with systemd, Wayland, a
  GPU and 12 GiB free under `/var/lib`.
- **Three steps:** download `mixit`, match its SHA-256 checksum against
  the value on the independently hosted [MixViu release-key page](https://mixviu.ai/release-key/),
  then run `sudo ./mixit try`. If the checksum for your release has yet
  to be published there, follow the [signature procedure](#verify-the-bootstrap-and-standalone-script-with-the-release-signature) under Advanced.
  The bootstrap prints every host path it will change and asks for one `yes`.
- **Only looking?** Add `--dry-run`: it checks and prints, and changes nothing.
- **Switch:** **Ctrl+Alt+F2** (or the key the script prints) for MixViu, and
  the printed return key for your own desktop.
- **Remove it:** `sudo ./mixit try remove`. It deletes the trial's home folder too;
  [copy your files out first](#using-it).

## Which computer?

MixViu runs on Linux with an x86-64 (Intel or AMD) processor. It does not run
directly on Windows or macOS, and there is no ARM build of the desktop yet.

| You have | Best option |
|---|---|
| An x86-64 Linux computer | Follow this page. |
| A Windows PC or a Mac | Add a small separate computer, such as an Intel NUC or a similar x86-64 mini PC, and put Linux on it. |
| A Windows PC or Intel Mac, and no room for a second computer | Run Linux in a virtual machine with 3D graphics turned on (untested). |
| An Apple silicon Mac, and no room for a second computer | Nothing yet. The desktop needs an ARM build first. |
| A Raspberry Pi or another ARM computer | Nothing yet, for the same reason. |

**Why a separate mini PC?** MixViu gets its own graphics, screen and keyboard,
and your main computer stays as it is. You can set it up in two ways:

- **Proxmox VE** with MixViu in a container. MixViu's own desktops run this way
  on mini PCs with AMD and Intel graphics. See
  [Where it runs](../README.md#where-it-runs).
- **An ordinary Linux desktop**, then the trial on this page.

**What is untested:** virtual machines, and this trial on physical hardware.
A virtual machine must give Linux a DRM card and a render node, or the trial
will refuse to start. If you try either one, please
[tell us how it went](https://github.com/mixviu/mixviu/issues).

## What you need

Use a recent x86_64 Linux desktop booted with systemd, a Wayland login, GPU
with a DRM card and render node, keyboard, and a free VT between 2 and 6.
Allow 12 GiB under `/var/lib`. No Proxmox or preinstalled MixViu image is needed.
The host keeps its desktop; Arch and MixViu live in one removable machine.

## Download, verify and run

1. Download the `mixit-…-x86_64-linux` file from a [GitHub release](https://github.com/mixviu/mixviu/releases) and save it as `mixit`.
2. Run `sha256sum mixit` and compare the full value with the entry for
   the exact release tag and original asset filename on the independently
   hosted [MixViu release-key page](https://mixviu.ai/release-key/). Stop if the
   values differ. If that page has yet to list the checksum for your asset,
   follow the [signature procedure](#verify-the-bootstrap-and-standalone-script-with-the-release-signature)
   under Advanced before running the binary.
3. Make the file executable and start the trial.

```text
chmod +x mixit
sudo ./mixit try
```

The bootstrap contains the trial script and the MixViu release key.
`--dry-run` only checks and prints. `--yes` skips confirmation. The bootstrap
reports missing host tools and the distro's install command, then stops.
It never installs host packages. An unknown release date in `os-release`
produces a warning.

## Using it

The script prints the selected VT and your return VT. Use **Ctrl+Alt+F2**
(or the printed function key) for MixViu and the printed return key for your
host desktop. It switches once on start; the host Wayland session keeps its VT.
From the host terminal:

```text
sudo ./mixit try status
sudo ./mixit try stop
sudo ./mixit try start
```

To remove the trial, first stop it and copy out what you want to keep. Its home
folder is `/var/lib/machines/mixviu-try/home/mix` on the host, and reading it needs
`sudo`:

```text
sudo ./mixit try stop
sudo cp -aT /var/lib/machines/mixviu-try/home/mix ~/mixviu-home && sudo chown -R "$USER:" ~/mixviu-home
```

If you already have a `~/mixviu-home`, use another name in both places. Stop if the
command reports an error. Links are copied as links. Check the copy. Then this
deletes the trial **and its home folder**:

```text
sudo ./mixit try remove
```

## Upgrade an existing trial

Plain `try` and `start` keep the installed release. To keep using Solstice with
a newer `mixit`, run `sudo ./mixit try --version 1.0.0-preview.1 start`. For
Alpha 2, use `1.0.0-alpha.2`. Finish any incomplete installation with its
original start command first.

To move to a newer release, download and verify its `mixit` as above. Save
your work in the trial, return to the host and run

```text
sudo ./mixit try stop
sudo ./mixit try upgrade --dry-run
sudo ./mixit try upgrade
```

For a new upgrade, the dry run verifies the release and shows both signing
fingerprints without changing the trial. An equal version or a pending
rollback or cleanup needs no download and skips those checks. Check the
plan before typing `yes`. Use `--yes` to skip the prompt, including when
there is no terminal. On a console-only host add `--headless-host` to both
upgrade commands. Upgrade refuses a running trial.

Allow at least 6 GiB free on the trial filesystem and an internet connection
for Arch. The script checks the full allowance again when resuming before
the release switch. This estimate still needs a physical measurement.
Upgrade keeps the account, its home folder, device groups, installed extras,
VT and scale. Only upgrade can switch release source or signer. A new
upgrade defaults to the release selected by this `mixit`. Use `--version V`
to select another release. For a signed local candidate, use the
[local trust options](#testing-an-unpublished-build) with `upgrade`.

### What upgrade removes

The script saves its next step in `progress.json` before each action.
Two directories are emptied **before the new desk is ready**. After updating
the guest keyring, Arch packages and desktop dependencies, it empties
`/var/cache/pacman/pkg`. It then copies the entire settings profile and
empties `/root/release` before staging the new installer. Both paths are
inside the trial. Rollback does not recover those downloads.

The new version installs beside the old one. The checkpoint stays on the
old release until the session, settings, app service and desktop frame pass
the readiness check. Only then does the script record the new release,
remove the old and stray desktop versions, empty `/root/release` again and
remove the saved profile copies. It refuses symlinks in the version store.

### Recover after interruption

Run `sudo ./mixit try status` to see the saved step. If the trial is
running, save your work and stop it. Repeat the same upgrade command with
the same local trust options. An interrupted upgrade uses its saved target
unless you explicitly request a different version, which it refuses.

Before the switch, upgrade retries the unfinished step. After the switch,
a failure rendering units, booting, launching or probing the desktop restores
the old release link and settings. If interrupted before the new release is
recorded, the next upgrade finishes that rollback. Follow the printed
`--version` command to start the old desk. **Arch packages stay updated.**
Profile copies stay available until a successful upgrade. Once the new
release is recorded, only cleanup remains. It is safe to repeat.

The same version prints `already on V` and succeeds. To go back after a
successful upgrade, follow the stop, copy and remove instructions above,
then start with the desired version. Removal deletes the trial and its home
folder.

## Advanced

Everything below is detail: what the script checks, what runs inside the
machine, and how to adjust or diagnose it. You do not need it for a first try.

### Verify the bootstrap and standalone script with the release signature

Follow [the release-key verification](install.md) first. Pin
`allowed_signers` and `revoked_signers`, check the public key fingerprint
independently at <https://mixviu.ai/release-key/>, and keep both trust files
beside the script. Download the four files from the same release and verify
the manifest signature and the exact checksum entries for both downloads.
Run these commands in your existing shell, stopping if any verification fails.
For another version, use its release tag and exact asset filename throughout.

```text
curl -fL --remote-name-all https://github.com/mixviu/mixviu/releases/download/v1.0.0-preview.1/mixit-1.0.0-preview.1-x86_64-linux https://github.com/mixviu/mixviu/releases/download/v1.0.0-preview.1/try-mixviu.mix https://github.com/mixviu/mixviu/releases/download/v1.0.0-preview.1/SHA256SUMS https://github.com/mixviu/mixviu/releases/download/v1.0.0-preview.1/SHA256SUMS.sig
ssh-keygen -Y verify -f allowed_signers -r revoked_signers -I release@mixviu -n mixviu-release -s SHA256SUMS.sig < SHA256SUMS
test "$(grep -cE '^[0-9a-f]{64}  mixit-1\.0\.0-preview\.1-x86_64-linux$' SHA256SUMS)" = 1 && test "$(grep -cE '^[0-9a-f]{64}  try-mixviu\.mix$' SHA256SUMS)" = 1 && grep -E '^[0-9a-f]{64}  (mixit-1\.0\.0-preview\.1-x86_64-linux|try-mixviu\.mix)$' SHA256SUMS > try.SHA256SUMS && sha256sum -c try.SHA256SUMS
chmod +x mixit-1.0.0-preview.1-x86_64-linux
mv mixit-1.0.0-preview.1-x86_64-linux mixit
sudo ./mixit try
```

To use the verified standalone script, run `sudo ./mixit try-mixviu.mix`.

### What the script verifies and installs

It verifies the official Arch bootstrap with GnuPG/WKD and the pinned primary
fingerprint `3E80CA1A8B89F69CBA57D98A76A5EF9054449A5C`, then initialises Arch's
keyring and updates only the new machine. See [Arch's verification
instructions](https://archlinux.org/download/). It verifies the MixViu release
with OpenSSH and reuses the desktop installer in Arch. For a new install or upgrade,
the embedded bootstrap checks the release manifest and signature against its
embedded key, the release's `revoked_signers` and the current revocation list
in the MixViu GitHub repository. If its key has since been revoked, an older
bootstrap reports a signature error and refuses to proceed. Download the
current bootstrap and use a release signed by a trusted key. The standalone
script uses the trust files you placed beside it.
Allow time for downloads and package installation. Failed runs keep their
progress for a retry or removal.

### What runs in the trial

The trial starts the desktop release's session target, including the shell,
settings, wallpaper, notifications, private D-Bus session and PipeWire audio.
The plan lists three omissions:

- `hostd.service` needs host-management privileges that the guest drops.
- `hostd.socket` would activate `hostd`.
- `inputd.service` needs `/dev/uinput` for host input injection. Seatd and
  libinput handle the trial's keyboard and pointer.

XWayland is disabled, matching the desk install's native Wayland setup.
The desktop service seeds the factory scenes on first start. The trial
reports a ready desk after the guest Bus confirms a visible top bar and a
full-frame capture shows more than one colour with the pointer excluded.
If either check fails, the script prints the failing check and the guest
journal command.

### Display scale

On the first start, the trial estimates output scale from connected displays'
DRM modes and EDID sizes. A single scale applies to all outputs, so it uses
the highest estimate. It aims for roughly 96 logical DPI in quarter steps
from 1 to 3, with a step up to 2 when a 4K display rounds to 1.75. When no
usable display size is available, the plan shows scale 1 and the command
to override it.

Use a decimal from 0.5 to 4 to set the scale explicitly:

`sudo ./mixit try --scale 2.5 start`

The trial saves the selected scale. Running `start` with a different scale
changes the guest session environment and restarts a running desktop session
using the existing installation. Include your original release and host
options when rerunning `start`.

### Browser

No browser is preinstalled. Setup installs `gtk3` and `alsa-lib` inside the
machine so Firefox's one-click Install can work. The dry run prints a dated
estimate of their extra download against the desktop baseline with an empty
package cache. Firefox is one click away under Applications, Other.

### The VT, removal and diagnostics

The trial masks the host getty and autovt units on its VT at runtime. Stop
releases those masks. The trial refuses a persistent override for that VT
and rolls back new masks if either unit cannot be masked. A later startup
failure prints the command to release the VT. Removal also deletes the trial root, state, nspawn
configuration and unit drop-in, plus any empty parent directories it created.
It keeps your downloaded bootstrap, script and trust files. Use `journalctl -u
systemd-nspawn@mixviu-try.service` and `journalctl -M mixviu-try` for diagnostics.
With the machine stopped, read the last guest boot from its journal directory.

```sh
sudo journalctl -D /var/lib/machines/mixviu-try/var/log/journal -b 0 --no-pager \
  -u 'session@*.target' -u 'viud@*.service' -u 'noded@*.service' -u 'seatd@*.service'
```

### Isolation and devices

The machine shares the host network namespace for outbound connections and
runs no network services. The quickstart masks network and clock services
before boot, drops network administration and other host-sensitive
capabilities, and uses the host's resolver configuration. Its Bus uses a Unix
socket.
It binds DRM, input, the selected VT, udev metadata and optional sound devices.
Seatd handles the seat; PipeWire and WirePlumber run in the machine. Device
sharing requires privileges: this is for trusted software, not hostile apps.

### Not covered

ARM, X11-only hosts, missing VTs, nested desktops and proprietary GPU
driver compatibility are not covered. Audio, hotplug, suspend and switching
back still require the physical test matrix. Recent distro versions are the
target, not a guarantee from the host distro's name alone.

### Testing an unpublished build

Use a lab release set and keep its independently trusted `allowed_signers`
and revocation list in a separate directory. From the release directory,
check the signature and the stamped files before running the trial:

```text
ssh-keygen -Y verify -f ../trust/allowed_signers -r ../trust/revoked_signers -I release@mixviu -n mixviu-release -s SHA256SUMS.sig < SHA256SUMS &&
  sha256sum -c SHA256SUMS
```

After both checks succeed:

```text
chmod +x mixit-1.0.0-preview.1-x86_64-linux
ln -s mixit-1.0.0-preview.1-x86_64-linux mixit
sudo ./mixit try --release-dir . --trust-file ../trust/allowed_signers --dry-run
sudo ./mixit try --release-dir . --trust-file ../trust/allowed_signers start
```

The trial requires `revoked_signers` beside `--trust-file`. Use
`--revoked-file ../trust/lab-revocations` to select a different list outside
the release directory. The trial checks the published list too when it can
reach GitHub and refuses a signer revoked in either list. Offline, it prints
a notice and uses the trust-side list alone. The installer verifies all
signed assets. Arch bootstrap and package downloads still need internet
access. On a console-only host, add
`--headless-host` to both commands. The compositor drives the physical GPU
and VT directly, so a host graphical login is unnecessary. You still need a
working DRM card and render node, an input device, and a connected display
to see the desk. The return key goes to the host text console.
