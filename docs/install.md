# Install Solstice

Solstice is `1.0.0-preview.1`, a GitHub pre-release. **Arch x86_64 only;
desktop preview, proven in Proxmox CTs.** Binaries use the Arch glibc runtime;
other distributions and older glibc versions are not supported.

Download the bootstrap, installer and checksums from the same release, verify
the downloaded files, then run the installer (three shell lines):

```text
curl -fL --remote-name-all https://github.com/mixviu/mixviu/releases/download/v1.0.0-preview.1/mix-1.0.0-preview.1-x86_64-linux https://github.com/mixviu/mixviu/releases/download/v1.0.0-preview.1/install.mix https://github.com/mixviu/mixviu/releases/download/v1.0.0-preview.1/SHA256SUMS
sha256sum --ignore-missing -c SHA256SUMS && chmod +x mix-1.0.0-preview.1-x86_64-linux && mv mix-1.0.0-preview.1-x86_64-linux mix
./mix install.mix --profile server --version 1.0.0-preview.1 --prefix /home/user/.local/mix
```

Replace `/home/user` with your home directory. Set `PATH` to include
`/home/user/.local/mix/bin` and set `MIX_PREFIX=/home/user/.local/mix` in your
shell environment. A user prefix needs no root access.

For a system install, run the third line as root without `--prefix`: the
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
add `--from /path/to/assets`. The installer verifies the manifest and required
archives against `SHA256SUMS` before unpacking. Checksums detect corruption;
obtain the checksum file from the trusted release alongside the bootstrap.

Remove an installation, including all retained versions:

```text
mix /path/to/install.mix --prefix /home/user/.local/mix --remove
```

The running bootstrap must be outside the prefix being removed. Unrelated
prefixes are refused. External packages and user data are kept.

After installing MixViu, install the optional PhotoCraft system package as
root with `mix /opt/mix/install.mix --extra photocraft`. This downloads
PhotoCraft 0.24.2 directly from `storytold/photocraft` on GitHub, checks its
`SHA256SUMS.txt` and the SHA-256 pin in `etc/extras.conf.mix`, then runs
`pacman -U`. Arch x86_64 is required. It never uses the AUR; PhotoCraft is
not included in our archives and has no typed MixViu Bus actions yet.

Release maintainers: `tools/release_stage.mix --sign-cmd EXECUTABLE` invokes
that executable with the absolute `SHA256SUMS` path as its sole argument.
Use a wrapper executable when the signer needs options. Signing keys and
publication are managed separately.
