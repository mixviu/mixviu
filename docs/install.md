# Install MixViu

The current release is `1.0.0-alpha.2`, a GitHub pre-release. **Arch x86_64 only;
desktop preview, proven in Proxmox CTs.** Binaries use the Arch glibc runtime;
other distributions and older glibc versions cannot use that desktop binary
directly. The standalone host bootstrap is `mixit`, the static (musl) build of the Mix
shell with Try MixViu built in. Non-Arch hosts use it for the
[Try MixViu nspawn path](try.md); the desktop inside that machine uses Arch
and the normal glibc release. The static asset is named
`mixit-VERSION-x86_64-linux` and is covered by the same signed SHA256SUMS.
It must be staged and signed in a release before these download links work.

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
curl -fL --remote-name-all https://github.com/mixviu/mixviu/releases/download/v1.0.0-alpha.2/allowed_signers https://github.com/mixviu/mixviu/releases/download/v1.0.0-alpha.2/revoked_signers
```

After checking that fingerprint, download the bootstrap, installer, checksum
list and signature from the same release. Verify the signature with system
tools **before running either downloaded program**:

```text
curl -fL --remote-name-all https://github.com/mixviu/mixviu/releases/download/v1.0.0-alpha.2/mix-1.0.0-alpha.2-x86_64-linux https://github.com/mixviu/mixviu/releases/download/v1.0.0-alpha.2/install.mix https://github.com/mixviu/mixviu/releases/download/v1.0.0-alpha.2/SHA256SUMS
curl -fLO https://github.com/mixviu/mixviu/releases/download/v1.0.0-alpha.2/SHA256SUMS.sig
ssh-keygen -Y verify -f allowed_signers -r revoked_signers -I release@mixviu -n mixviu-release -s SHA256SUMS.sig < SHA256SUMS
```

Stop on any failure. Require exactly one checksum entry for each bootstrap
file and verify both files before making Mix executable:

```text
test "$(grep -cE '^[0-9a-f]{64}  mix-1\.0\.0-alpha\.2-x86_64-linux$' SHA256SUMS)" = 1 && test "$(grep -cE '^[0-9a-f]{64}  install\.mix$' SHA256SUMS)" = 1 && grep -E '^[0-9a-f]{64}  (mix-1\.0\.0-alpha\.2-x86_64-linux|install\.mix)$' SHA256SUMS > bootstrap.SHA256SUMS && sha256sum -c bootstrap.SHA256SUMS
```

Only after verification succeeds:

```text
chmod +x mix-1.0.0-alpha.2-x86_64-linux
mv mix-1.0.0-alpha.2-x86_64-linux mix
./mix install.mix --profile server --version 1.0.0-alpha.2 --prefix /home/user/.local/mix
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
Beside the units, `<service>.sysusers.conf` declares a service's account and
`<service>.tmpfiles.conf` its directories. `share/layout/host.tmpfiles.conf`
declares the directories of the per-host services, `noded` included. Replace
the `@{...}` placeholders in these files too. Create the accounts first, then
the directories, then start the units.
On first start with an empty scene directory, the shipped desktop scene
service installs and enables the factory scenes, including the top bar and
launcher. Existing scene profiles keep their layout.

Install optional semantic indexing with `mix install.mix --with-indexd`.
Use the same version and prefix options as your base install. The installer
downloads the signed indexd overlay and installs the standalone binary,
`indexd.service`, its sysusers and tmpfiles templates, and an example config.
Keep `--with-indexd` on upgrades of an indexing node. If the current
install has indexd and you omit the flag, confirm the change at the prompt
or pass `--yes` for a non-interactive upgrade. See the
[indexd setup](../services/indexd/README.md) before enabling the service.

Re-run the command to upgrade. The profile is kept unless you pass
`--profile`. Versions remain in `<prefix>.versions`, and
the prefix link switches after verification and extraction succeed. Keep
your configuration and data outside these immutable version directories.
`--version latest` follows GitHub's latest non-pre-release; use an explicit
version until `1.0.0`. Release tags use `v` followed by the version.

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
This switch requires `--from`. Installing the indexd overlay with
`--with-indexd` always requires a valid signature.

Remove an installation, including all retained versions:

```text
mix /path/to/install.mix --prefix /home/user/.local/mix --remove
```

The running bootstrap must be outside the prefix being removed. Unrelated
prefixes are refused. External packages and user data are kept.

After installing MixViu, each user can add the optional Craft apps: the
official ArtCraft apps (PhotoCraft, VectorCraft, WordCraft and the rest) and
approved community apps. They are independent projects, not affiliated with
MixViu. As the desktop user, not root:

```
mix /opt/mix/install.mix --extra photocraft
```

This asks releasesd to install the app's latest release, or the release
named with `--version TAG`, into `~/.local/opt/photocraft`. The release is
the plain Linux tarball from the app's own GitHub releases; nothing is
repackaged, no system package manager is involved and the AUR is never
used. Before it is unpacked, the tarball must match:

- the release's `SHA256SUMS.txt`;
- GitHub's own digest of the asset;
- an OpenPGP signature, checked in a temporary GnuPG home, by the release key
  whose fingerprint is pinned in releasesd's catalogue. This applies to apps
  that publish one, which is every official app.

The apps, their repositories and their pinned keys are in
`services/releasesd/scripts/catalogues/craft.mx`. They also appear under
Preferences › Software. `--extra photocraft --remove` removes the app and its
links. Releasesd keeps the previous version for a one-step rollback. These
apps have no typed MixViu Bus actions yet.

Firefox is one click away under Applications, Other: click its download icon
to install and open it. Thunderbird uses the same path. No browser is installed
by default. The Mozilla kind uses the desktop-role edge tools `gpg` (signed
hash verification), `xz` (decompression) and `ldd` (runtime library checks).
Missing system libraries block activation and name the required sonames and
known Arch packages. Install those packages yourself, then retry; automatic
system package installation through hostd is planned.

The `firefox` and `thunderbird` commands and their desktop entries start the
same small Mix script, so they need the `mix` that MixViu installs. It keeps one profile
across updates. Before this, the command on its own could open a different
profile from the desktop entry. To open that one, run `firefox -P` and choose
it.

"Make default" in an older Firefox or Thunderbird could write its own desktop
entry, `userapp-Firefox-*.desktop` or `userapp-Thunderbird-*.desktop`, naming one
installed version. Releasesd points such an entry at the same script when it
links the app. It leaves alone an entry for a copy it did not install, and one
that is read-only.

To let AI agents use an app, each user opts in from a terminal inside their
desktop session:

```
mix /opt/mix/install.mix --extra photocraft --agents
```

This writes the app's own agent list, `ArtCraft/mcp/apps.json`, and
`ArtCraft/flags.toml`, into that session's config home (`$XDG_CONFIG_HOME`, or
`~/.config`). Outside a session, pass the session's config home as
`--config-home DIR`; it refuses to guess. `--agents --remove` takes the app
out of the list, and removes the list when it is empty, which turns agents
off.

Release maintainers: `tools/release_stage.mix --sign-cmd EXECUTABLE` invokes
that executable with the absolute `SHA256SUMS` path as its sole argument.
The command must write `SHA256SUMS.sig` (OpenSSH signing namespace
`mixviu-release`). Use a wrapper executable when the signer needs options.
Signing keys and publication are managed separately. A signature identifies
what the release process published; it does not prove a clean or reproducible
build. The bootstrap must be verified with system tools before the installer
can verify its archives.

On the build service, run `mix tools/release_static.mix` before staging.
It builds only `mix` for `x86_64-unknown-linux-musl` with
`-C target-feature=+crt-static`, rejects ELF interpreter/shared-library entries,
prints `ldd`, and places `mixit` beside the normal release binaries.
The worker needs that Rust target and a musl C compiler (bundled SQLite and
ring compile for musl). `release_stage_check.mix` includes this build.
When staging from a fetched release set, supply the CBC-built `mixit`
from the same commit alongside the Arch binaries in `--bin DIR`.
`release_stage.mix` adds the versioned bootstrap and `try-mixviu.mix`
to the manifest and SHA256SUMS before invoking the signer.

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
- Desktop (in addition to server): `libgcc`, `libinput`, `libpipewire`, `libstdc++`, `libxkbcommon`, `mesa`, `pixman`, `seatd`, `systemd-libs`.

Mesa supplies userspace graphics libraries; ensure the appropriate Mesa
drivers for the host GPU are installed and available to the desktop.
<!-- release-deps:end -->

## Upgrade a Proxmox desk installed with mixit

On the Proxmox node, use the CT ID from `mixit install create`. The CT must
be running and its ownership marker must match the local install receipt.
Take a CT snapshot before upgrading if you want a rollback point.

```text
sudo ./mixit install --id 246 --version 1.0.0-alpha.2 --dry-run upgrade
sudo ./mixit install --id 246 --version 1.0.0-alpha.2 upgrade
```

Substitute the published version you want. With a local release set, replace
`--version` with `--release-dir /path/to/assets --trust-file /path/to/trust/allowed_signers`.
Create and upgrade both require `revoked_signers` beside the trust file.
Use `--revoked-file /path/to/trust/local-revocations` to select another list
outside the release directory. When GitHub is reachable, mixit also checks
the current published list. Either list can revoke a signer. Offline, mixit
prints a notice and uses the trust-side list alone.

The signed manifest identifies the local upgrade version. `--yes` skips the
prompt. `--force` allows an equal or older release.

The dry run verifies the release and lists the units and session restart.
The upgrade checks that guest packages are present, then restarts the existing
desktop session with the new binaries and rendered units. It keeps the
session settings, account, home, node configuration and host console in place.
If the readiness probe fails, the install receipt records the failure and
the rollback command for the operator.
