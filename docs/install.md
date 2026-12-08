# Install Solstice

Solstice is `1.0.0-preview.1`, a GitHub pre-release. **Arch x86_64 only;
desktop preview, proven in Proxmox CTs.** Binaries use the Arch glibc runtime;
other distributions and older glibc versions are not supported.

OpenSSH is a prerequisite: install `openssh` (`pacman -S openssh`) before
bootstrapping. Releases are signed with one Ed25519 key, fingerprint
`SHA256:tUxpB9HCtW8K7kQTEfhS1iutkxk5u8X3drw8igQd5gs`, published independently
of GitHub at https://mixviu.ai/release-key/.

Fetch `allowed_signers` and `revoked_signers` **once**, from the release,
and keep them beside `install.mix`. Every allowed key line must name
`release@mixviu` and carry `namespaces="mixviu-release"`. Copy the public key
type (`ssh-ed25519`) and base64 key from that line into `release-key.pub`.
Run `ssh-keygen -lf release-key.pub` and compare its SHA256 fingerprint with
[the release key fingerprint](https://mixviu.ai/release-key), independently
of GitHub. Stop if it differs. Keep this pinned trust root for later installs;
do not replace it from moving `main` or download it on every verification.

```text
curl -fL --remote-name-all https://github.com/mixviu/mixviu/releases/download/v1.0.0-preview.1/allowed_signers https://github.com/mixviu/mixviu/releases/download/v1.0.0-preview.1/revoked_signers
```

After checking that fingerprint, download the bootstrap, installer, checksum
list and signature from the same release. Verify the signature with system
tools **before running either downloaded program**:

```text
curl -fL --remote-name-all https://github.com/mixviu/mixviu/releases/download/v1.0.0-preview.1/mix-1.0.0-preview.1-x86_64-linux https://github.com/mixviu/mixviu/releases/download/v1.0.0-preview.1/install.mix https://github.com/mixviu/mixviu/releases/download/v1.0.0-preview.1/SHA256SUMS
curl -fLO https://github.com/mixviu/mixviu/releases/download/v1.0.0-preview.1/SHA256SUMS.sig
ssh-keygen -Y verify -f allowed_signers -r revoked_signers -I release@mixviu -n mixviu-release -s SHA256SUMS.sig < SHA256SUMS
```

Stop on any failure. Require exactly one checksum entry for each bootstrap
file and verify both files before making Mix executable:

```text
test "$(grep -cE '^[0-9a-f]{64}  mix-1\.0\.0-preview\.1-x86_64-linux$' SHA256SUMS)" = 1 && test "$(grep -cE '^[0-9a-f]{64}  install\.mix$' SHA256SUMS)" = 1 && grep -E '^[0-9a-f]{64}  (mix-1\.0\.0-preview\.1-x86_64-linux|install\.mix)$' SHA256SUMS > bootstrap.SHA256SUMS && sha256sum -c bootstrap.SHA256SUMS
```

Only after verification succeeds:

```text
chmod +x mix-1.0.0-preview.1-x86_64-linux
mv mix-1.0.0-preview.1-x86_64-linux mix
./mix install.mix --profile server --version 1.0.0-preview.1 --prefix /home/user/.local/mix
```

Replace `/home/user` with your home directory. Set `PATH` to include
`/home/user/.local/mix/bin` and set `MIX_PREFIX=/home/user/.local/mix` in your
shell environment. A user prefix needs no root access.

For a system install, run the installer as root without `--prefix`: the
default is `/opt/mix`, with a managed `/usr/local/bin/mix` link. The installer
prints its changes and asks for `yes`; `--yes` skips that prompt.

Choose `--profile desktop` to install server plus the desktop and Mix apps.
Installation puts unit templates under `share/mixviu/units`; it does not
enable services or start a session. Review and configure the templates before
enabling them. Their `@{prefix}` placeholders need your chosen prefix.

Re-run the command to upgrade. Versions remain in `<prefix>.versions`, and
the prefix link switches after verification and extraction succeed. Keep
your configuration and data outside these immutable version directories.
`--version latest` follows GitHub's latest non-pre-release; use an explicit
version for Solstice. Release tags use `v` followed by the version.

For offline installation, download the release assets into one directory and
add `--from /path/to/assets`. Keep `SHA256SUMS.sig` with the assets. The installer
verifies the signature using pinned `allowed_signers` and `revoked_signers`
beside its own script, then requires every selected asset to exist with
exactly one checksum entry. Every archive passes before any unpacking begins.
`--trust FILE` overrides only the allowed-signers file; revocations still come
from the pinned file beside the installer. Trust files are never fetched by
the installer. Missing OpenSSH or any failed verification stops installation.

For tests and offline rehearsals only, `--insecure-no-sig --from DIR` skips
signature verification and prints a loud warning. Checksums remain mandatory.
This switch is refused without `--from`; never use it for a public install.

Remove an installation, including all retained versions:

```text
mix /path/to/install.mix --prefix /home/user/.local/mix --remove
```

The running bootstrap must be outside the prefix being removed. Unrelated
prefixes are refused. External packages and user data are kept.

After installing MixViu, install the optional PhotoCraft system package as
root with `mix /opt/mix/install.mix --extra photocraft`. This downloads
PhotoCraft 0.24.2 directly from `storytold/photocraft` on GitHub and checks it
before anything is installed:

- `SHA256SUMS.txt.asc` and the package's `.sig` must both be signed by the
  release key whose fingerprint is pinned in `etc/extras.conf.mix`. They are
  checked in a temporary GnuPG home, so nothing changes in pacman's keyring
  or yours.
- The package must match `SHA256SUMS.txt` and the SHA-256 pin.

Then it runs `pacman -U`. Arch x86_64 is required, and the AUR is never
used. `--from DIR` takes the release files from a directory instead of
GitHub. `--extra photocraft --remove` runs `pacman -R ai.storyteller.photocraft`
(the package's own name) and nothing else. PhotoCraft is not included in our archives and has no typed
MixViu Bus actions yet.

To let AI agents use PhotoCraft, each user opts in from a terminal inside
their desktop session:

```
mix /opt/mix/install.mix --extra photocraft --agents
```

This writes PhotoCraft's own agent list,
`ArtCraft/mcp/apps.json`, and `ArtCraft/flags.toml` in that session's
config home (`$XDG_CONFIG_HOME`, or `~/.config`). Outside a session, pass
the session's config home as `--config-home DIR`; it refuses to guess.
`--agents --remove` takes PhotoCraft out of the list, and removes the list
when it is empty, which turns agents off. PhotoCraft is an independent
project, not affiliated with MixViu.

Release maintainers: `tools/release_stage.mix --sign-cmd EXECUTABLE` invokes
that executable with the absolute `SHA256SUMS` path as its sole argument.
The command must write `SHA256SUMS.sig` (OpenSSH signing namespace
`mixviu-release`). Use a wrapper executable when the signer needs options.
Signing keys and publication are managed separately. A signature identifies
what the release process published; it does not prove a clean or reproducible
build. The bootstrap must be verified with system tools before the installer
can verify its archives.

After release verification, the installer checks the selected profile's packages
with `pacman -T`. Root installs print missing packages and ask for confirmation
before `pacman -S --needed` (`--yes` confirms). User installs print the exact
`sudo pacman -S --needed ...` command and stop, so install those packages and
re-run. `--skip-deps` bypasses these checks when you manage dependencies yourself;
it does not bypass release verification. Removal leaves system packages installed.

<!-- release-deps:start -->
## System packages

Generated from `etc/release/deps.conf.mix`. Arch x86_64 requires `glibc`
and `openssh` for both profiles. Additional packages that provide the binaries'
direct dynamic libraries (pacman installs their own dependencies):

- Server: `libgcc`.
- Desktop (in addition to server): `libgcc`, `libinput`, `libpipewire`, `libpulse`, `libstdc++`, `libxkbcommon`, `mesa`, `pixman`, `seatd`, `systemd-libs`.

Mesa supplies userspace graphics libraries; ensure the appropriate Mesa
drivers for the host GPU are installed and available to the desktop.
<!-- release-deps:end -->
