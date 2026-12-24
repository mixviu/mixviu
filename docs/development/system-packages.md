# System packages for building MixViu

These tables cover x86-64 Linux, default engine features and workspace tests.
Start with the common tools, then add the rows for your engine. Package
dependencies pull in the corresponding runtime libraries. Debian/Ubuntu
headers usually need a separate `-dev` package; Arch includes them with the
library.

The Arch baseline is **both** `pacman` commands in the
[CI recipe](../../.github/workflows/ci.yml), plus its `base-devel` container.
The Debian 13 (trixie) and Ubuntu 24.04 (noble) names were checked against
their package catalogues on 9 December 2026. Catalogue links are labelled
Debian (D) and Ubuntu (U). These mappings are not evidence of a successful
Debian or Ubuntu build; CI compiles on Arch.

## Common tools: all four engines

| What it is for | Arch package | Debian/Ubuntu package |
|---|---|---|
| C/C++ compiler, linker, libc headers and make for bundled native code | `base-devel` | `build-essential` ([D](https://packages.debian.org/trixie/build-essential), [U](https://packages.ubuntu.com/noble/build-essential)) |
| Checkout and Git dependencies | `git` | `git` ([D](https://packages.debian.org/trixie/git), [U](https://packages.ubuntu.com/noble/git)) |
| Rust toolchain manager | `rustup` | `rustup` ([D](https://packages.debian.org/trixie/rustup), [U](https://packages.ubuntu.com/noble/rustup)) |
| `pkg-config` library discovery | `pkgconf` | `pkgconf` ([D](https://packages.debian.org/trixie/pkgconf), [U](https://packages.ubuntu.com/noble/pkgconf)) |

[`rust-toolchain.toml`](../../rust-toolchain.toml) pins Rust and requests
`rustfmt` and `clippy`. Rustup installs that toolchain on the first Cargo
invocation in the checkout. Do not substitute the distribution's `rustc`
for the pin. [Rustup](https://rustup.rs) is also available upstream.

Build each engine in its own Cargo invocation: `cargo build --locked -p mix`,
then `-p mixd`, `-p viu` or `-p viud`. The compile-time assertion in
[`engines/mix/src/main.rs`](../../engines/mix/src/main.rs) rejects service
features unified into the shell by a workspace-wide build.

Ubuntu 24.04's `pkgconf` package [provides `/usr/bin/pkg-config`](https://packages.ubuntu.com/noble/amd64/pkgconf/filelist).
A separate `pkg-config` package is not needed for that command.

## Engine libraries

| Engine | What it is for | Arch package | Debian/Ubuntu package |
|---|---|---|---|
| `mix` | No extra system library development packages beyond the common tools | — | — |
| `mixd` | No extra system library development packages beyond the common tools | — | — |
| `viu`, `viud` | Wayland client/server and EGL integration | `wayland` | `libwayland-dev` ([D](https://packages.debian.org/trixie/libwayland-dev), [U](https://packages.ubuntu.com/noble/libwayland-dev)) |
| `viu`, `viud` | Keyboard layout handling | `libxkbcommon` | `libxkbcommon-dev` ([D](https://packages.debian.org/trixie/libxkbcommon-dev), [U](https://packages.ubuntu.com/noble/libxkbcommon-dev)) |
| `viu`, `viud` | Mesa EGL/GLES rendering; runtime driver also needed | `mesa` | `libegl-dev`, `libgles-dev` ([D EGL](https://packages.debian.org/trixie/libegl-dev), [D GLES](https://packages.debian.org/trixie/libgles-dev), [U EGL](https://packages.ubuntu.com/noble/libegl-dev), [U GLES](https://packages.ubuntu.com/noble/libgles-dev)) |
| `viud` | Input devices; **libinput >= 1.26** | `libinput` | `libinput-dev` ([D](https://packages.debian.org/trixie/libinput-dev), [U](https://packages.ubuntu.com/noble/libinput-dev)); see release limits below |
| `viud` | DRM/KMS and GBM buffers | `libdrm`, `mesa` | `libdrm-dev`, `libgbm-dev` ([D DRM](https://packages.debian.org/trixie/libdrm-dev), [D GBM](https://packages.debian.org/trixie/libgbm-dev), [U DRM](https://packages.ubuntu.com/noble/libdrm-dev), [U GBM](https://packages.ubuntu.com/noble/libgbm-dev)) |
| `viud` | libseat session access | `seatd` | `libseat-dev` ([D](https://packages.debian.org/trixie/libseat-dev), [U](https://packages.ubuntu.com/noble/libseat-dev)) |
| `viud` | udev device discovery | `systemd-libs` | `libudev-dev` ([D](https://packages.debian.org/trixie/libudev-dev), [U](https://packages.ubuntu.com/noble/libudev-dev)) |
| `viud` | Pixman software renderer | `pixman` | `libpixman-1-dev` ([D](https://packages.debian.org/trixie/libpixman-1-dev), [U](https://packages.ubuntu.com/noble/libpixman-1-dev)) |
| `viud` | PulseAudio client binding in `drivers` | `libpulse` | `libpulse-dev` ([D](https://packages.debian.org/trixie/libpulse-dev), [U](https://packages.ubuntu.com/noble/libpulse-dev)) |

On Arch, [`systemd-libs` includes `libudev.h` and `libudev.pc`](https://archlinux.org/packages/core/x86_64/systemd-libs/files/).
It provides the development files as well as the runtime library.

The dependency sources are the engine manifests:
[`mix`](../../engines/mix/Cargo.toml),
[`mixd`](../../engines/mixd/Cargo.toml),
[`viu`](../../engines/viu/Cargo.toml),
[`viud`](../../engines/viud/Cargo.toml), plus
[`lib-viu`](../../libraries/viu/Cargo.toml),
[`drivers`](../../engines/viud/crates/drivers/Cargo.toml) and the workspace's
[`smithay` features](../../Cargo.toml). Smithay's
[`build.rs`](../../vendor/smithay/build.rs) probes `gbm` and compiles C API
checks. [`Cargo.lock`](../../Cargo.lock) records the native bindings,
including `wayland-sys`, `gbm-sys`, `input-sys`, `libseat-sys`,
`libudev-sys`, `pixman-sys` and `libpulse-sys`. A lockfile entry alone does
not mean every engine links it.

SQLite is **bundled**: the workspace's
[`rusqlite` declaration](../../Cargo.toml) enables `bundled`.
Neither `sqlite` nor `libsqlite3-dev` is required for that build.
The [foreign-code policy](../../tools/foreign.conf.mix) also records bundled
`ring` crypto and mimalloc, and `mixd`'s Oniguruma and sqlite-vec code.
Those need a C compiler, not system OpenSSL, Oniguruma or SQLite headers.
The same policy forbids display, GPU, input and audio libraries in the
`mix` and `mixd` binaries.

### libinput release limits

The [CI recipe](../../.github/workflows/ci.yml) states **libinput >= 1.26**
for `viud`'s tablet dial API and explicitly excludes Ubuntu 24.04's version.

| Distribution | Catalogue version | Meets this minimum? |
|---|---|---|
| [Debian 13 (trixie)](https://packages.debian.org/trixie/libinput-dev) | 1.28.1 | Yes |
| [Ubuntu 24.04 LTS (noble)](https://packages.ubuntu.com/noble/libinput-dev) | 1.25.0 | **No. Stock 24.04 cannot build the default `viud`.** |
| [Ubuntu 26.04 LTS (resolute)](https://packages.ubuntu.com/resolute/libinput-dev) | 1.31.1 | Yes, for this minimum |
| [Ubuntu 26.10](https://packages.ubuntu.com/stonking/libinput-dev) | 1.31.3 | Yes, for this minimum |

Stock Ubuntu 24.04 fails this minimum. Ubuntu 26.04 LTS and 26.10 meet it.
Ubuntu 25.10 also met it, but [reached end of life on 9 July 2026](https://discourse.ubuntu.com/t/ubuntu-25-10-questing-quokka-reached-end-of-life-on-9-july-2026/85017)
and is omitted from the install choices above. Use a supported release with
compatible libinput and development files. The 24.04 restriction concerns
the compositor; it does not apply to `mix` or `mixd`.

## Workspace tests, media and runtime coverage

For the workspace test recipe, install the common tools and the union of
the engine rows, then these packages. The table also accounts for CI's
runtime and font packages; they are not all engine link dependencies.

| What it is for | Arch package | Debian/Ubuntu package |
|---|---|---|
| Bindgen and generated SPA C shims for `portald` ScreenCast and `media-out` playback | `clang`, `pkgconf`, `libpipewire` (the test job uses `pipewire`) | `clang`, `libclang-dev`, `libpipewire-0.3-dev`, `libspa-0.2-dev` ([D clang](https://packages.debian.org/trixie/clang), [D libclang](https://packages.debian.org/trixie/libclang-dev), [D PipeWire](https://packages.debian.org/trixie/libpipewire-0.3-dev), [D SPA](https://packages.debian.org/trixie/libspa-0.2-dev), [U clang](https://packages.ubuntu.com/noble/clang), [U libclang](https://packages.ubuntu.com/noble/libclang-dev), [U PipeWire](https://packages.ubuntu.com/noble/libpipewire-0.3-dev), [U SPA](https://packages.ubuntu.com/noble/libspa-0.2-dev)) |
| AV1 x86 assembly in `rav1d`, and `rav1e` when its `asm` feature is enabled | `nasm` | `nasm` ([D](https://packages.debian.org/trixie/nasm), [U](https://packages.ubuntu.com/noble/nasm)) |
| D-Bus C binding for workspace MPRIS coverage / optional `desktop-dbus`; session bus at runtime | `dbus` | `libdbus-1-dev`, `dbus` ([D headers](https://packages.debian.org/trixie/libdbus-1-dev), [D bus](https://packages.debian.org/trixie/dbus), [U headers](https://packages.ubuntu.com/noble/libdbus-1-dev), [U bus](https://packages.ubuntu.com/noble/dbus)) |
| XCB runtime library for desktop compatibility coverage; no XCB headers needed | `libxcb` | `libxcb1` ([D](https://packages.debian.org/trixie/libxcb1), [U](https://packages.ubuntu.com/noble/libxcb1)) |
| ALSA library in the CI environment; no `alsa-sys` in the current lockfile | `alsa-lib` | `libasound2-dev` ([D](https://packages.debian.org/trixie/libasound2-dev), [U](https://packages.ubuntu.com/noble/libasound2-dev)) |
| Mesa EGL vendor library and DRI drivers for `viu`/`viud` at runtime | `mesa` | `libegl-mesa0`, `libgl1-mesa-dri` ([D EGL](https://packages.debian.org/trixie/libegl-mesa0), [D DRI](https://packages.debian.org/trixie/libgl1-mesa-dri), [U EGL](https://packages.ubuntu.com/noble/libegl-mesa0), [U DRI](https://packages.ubuntu.com/noble/libgl1-mesa-dri)) |
| Font discovery/configuration environment and FreeType from CI; current font parsing/rasterisation also uses Rust crates | `fontconfig`, `freetype2` | `fontconfig`, `libfontconfig-dev`, `libfreetype-dev` ([D tools](https://packages.debian.org/trixie/fontconfig), [D headers](https://packages.debian.org/trixie/libfontconfig-dev), [D FreeType](https://packages.debian.org/trixie/libfreetype-dev), [U tools](https://packages.ubuntu.com/noble/fontconfig), [U headers](https://packages.ubuntu.com/noble/libfontconfig-dev)) |
| Vulkan loader for `viu` and GPU tests (runtime, no Vulkan SDK headers needed) | `vulkan-icd-loader` | `libvulkan1` ([D](https://packages.debian.org/trixie/libvulkan1), [U](https://packages.ubuntu.com/noble/libvulkan1)) |
| Mesa Vulkan driver for GPU tests, including software rendering; choose the driver for your GPU when running the desktop | e.g. `vulkan-swrast` (additional to CI's explicit list) | `mesa-vulkan-drivers` ([D](https://packages.debian.org/trixie/mesa-vulkan-drivers), [U](https://packages.ubuntu.com/noble/mesa-vulkan-drivers)) |
| Native compositor session at runtime | `seatd` | `seatd` ([D](https://packages.debian.org/trixie/seatd), [U](https://packages.ubuntu.com/noble/seatd)) |
| ScreenCast/playback server at runtime | `pipewire` | `pipewire` ([D](https://packages.debian.org/trixie/pipewire), [U](https://packages.ubuntu.com/noble/pipewire)) |
| DejaVu fonts for text and tests | `ttf-dejavu` | `fonts-dejavu-core` ([D](https://packages.debian.org/trixie/fonts-dejavu-core), [U](https://packages.ubuntu.com/noble/fonts-dejavu-core)) |
| UI font: CI uses Adwaita; Cantarell is a different fallback family on Debian/Ubuntu | `adwaita-fonts` | `fonts-cantarell` ([D](https://packages.debian.org/trixie/fonts-cantarell), [U](https://packages.ubuntu.com/noble/fonts-cantarell)); not an exact font match |
| Colour emoji | `noto-fonts-emoji` | `fonts-noto-color-emoji` ([D](https://packages.debian.org/trixie/fonts-noto-color-emoji), [U](https://packages.ubuntu.com/noble/fonts-noto-color-emoji)) |
| CI's network utilities, including the `hostname` command | `inetutils` | `hostname` ([D](https://packages.debian.org/trixie/hostname), [U](https://packages.ubuntu.com/noble/hostname)); covers that command, not the whole Arch utilities suite |

PipeWire belongs to the separate [`portald`](../../services/portald/Cargo.toml)
and [`media-out`](../../libraries/media/out/Cargo.toml) crates, not the
headless engines. Their `pipewire-sys` and `libspa-sys` dependencies are
explicitly admitted in the [foreign-code policy](../../tools/foreign.conf.mix).
[`media-av1`](../../libraries/media/av1/Cargo.toml) enables decoder assembly
by default; its `asm` feature also enables encoder assembly. These are
bundled assembly builds, so no system `libaom` or `libdav1d-dev` is needed.

The default `viud` does not need FFmpeg. Its opt-in `capture-ffmpeg` feature
has separate libav 8.x requirements: the graphics
[`build.rs`](../../engines/viud/crates/graphics/build.rs) probes `libavutil`,
`libavcodec`, `libavformat`, `libavfilter` and `libswscale` only when that
feature is enabled. The tables above do not cover that optional path.

Use the repository's [test recipe](../../tools/ci.mix) rather than a single
workspace-wide Cargo invocation. Installing libraries does not provide GPU,
input or session permissions for hardware tests. See the
[source install guide](../../README.md#install-from-source) for build order
and the current desktop setup limits.
