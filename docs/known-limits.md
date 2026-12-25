# Alpha known limits and support

## Platform and installation

- Headless builds and tests cover x86-64 Arch Linux. Other distributions are untested. See [platform support](../README.md#platform-support).
- Live `viud` and `viu` desktop sessions have been exercised in Proxmox containers. Bare-metal desktop installs are untested, and hosted CI does not establish hardware support. See [platform support](../README.md#platform-support).
- The desktop needs GPU and input access and `seatd`. Stock Ubuntu 24.04 lacks the libinput version needed to build `viud`. See [system packages](development/system-packages.md#libinput-release-limits).
- Running `viu` nested under another compositor is unverified. See the [documented desktop setup](../README.md#install-from-source).
- There are no prebuilt distro packages. Build one engine per Cargo invocation. See [install from source](../README.md#install-from-source).
- The desktop bundle expects `/opt/mix`. A user-owned prefix works for the headless engines. See [install from source](../README.md#install-from-source).
- The Alpha desktop targets a single-user desk, with a session on its own virtual terminal. See the [desktop and server kind](architecture.md#desktop-and-server-kind).
- Manual desktop setup is still undocumented for newcomers. The [quickstart](quickstart.md) covers a private, user-only Bus and a service call.
- A release signature says what the release process published. It does not prove a clean or reproducible build. The signing key is kept away from the build machines and the repository, but there is no dedicated or offline signing machine yet: whoever controls the maintainer's administrator account could sign with it. See [install](install.md).

## Services, apps and media

- Live host changes through `hostd` need privileges, and `inputd` hardware modes need access to input devices. See the [service map](services.md).
- `maild` and normal `webd` hosting need separate configuration and can read private keys or other credentials. Low ports require privileges or, where supported, activated sockets. See the [service map](services.md).
- Agent-generated UI assembled from the widget catalogue and bound to declared actions is still planned. See [what MixViu is](architecture.md#what-mixviu-is).
- `av` deliberately does not decode HEVC (H.265), which is patent-encumbered, so it cannot convert HEVC itself. Convert with another tool first, for example `ffmpeg -i clip.mov -c:v libaom-av1 -c:a libopus clip.webm`, then use `av` on `clip.webm`. When `av` meets HEVC it prints this command with your file names. See the [`av` guide](../services/av/README.md).

## Get help

Use the [GitHub issue tracker](https://github.com/mixviu/mixviu/issues) for
setup questions, bug reports and feature requests. Include your MixViu
version, distribution, install method and the steps you tried.
Report vulnerabilities privately using the [security policy](../SECURITY.md).
