# Linux x86_64 setup

[Project home](../README.md) · [Install CLI](#install-or-build-the-linux-cli) ·
[Set up sync](#set-up-linux-sync) · [Build Studio](#build-linux-studio) ·
[CLI & automation](cli-and-automation.md) · [All docs](README.md)

## Headless Linux (x86_64)

The CLI runs without a display server. Ubuntu 24.04 x86_64 is the CI-tested
target for the prebuilt archive. Other distributions and ARM64 are not covered
by that check. The headless archive does not contain Studio; [a separate prebuilt Studio package](distributions.md) includes both Studio and CLI. Windows tray, login startup
and `sync --background` are not available on Linux.

### Install or build the Linux CLI

Download an archive and its matching `.sha256` from the
[latest stable release](https://github.com/danhuupham/Weibo2GPhotos/releases/latest).
Choose `weibo2gphotos-studio-linux-x86_64.tar.gz` for Studio and CLI, or
`weibo2gphotos-linux-x86_64.tar.gz` for the headless CLI. For a development
build instead, follow the [CI snapshot instructions](distributions.md#use-a-ci-snapshot).

In a fresh download directory containing only your archive and its checksum,
set `package` to the name of the package you chose, without `.tar.gz`:

```bash
package=weibo2gphotos-studio-linux-x86_64  # or weibo2gphotos-linux-x86_64
sha256sum -c "$package.tar.gz.sha256" && tar -xzf "$package.tar.gz"
w2g="$PWD/$package/weibo2gphotos"
ort_setup="$PWD/$package/support/install-linux-ort.py"
```

If verification or extraction fails, stop. Otherwise, continue to
[choose a Linux library](#choose-a-linux-library). To open Studio with the
desktop package, run `"$w2g" app` after selecting your app home.

Alternatively, install Git, `build-essential`, `pkg-config` and `libssl-dev` on
Debian or Ubuntu, plus the Rust toolchain pinned in
[`rust-toolchain.toml`](../rust-toolchain.toml), and build from source:

```bash
git clone https://github.com/danhuupham/Weibo2GPhotos.git
cd Weibo2GPhotos
cargo build --release --locked -p weibo2gphotos --features native-webgpu --bin weibo2gphotos
w2g="$PWD/target/release/weibo2gphotos"
```

### Choose a Linux library

Keep the app home in a writable, persistent directory. Never share it between
active Windows and Linux processes.

**Existing library:** Export `W2G_HOME` pointing to your app home. Keep your
configuration and skip the setup block.

**New library:** Run this from the checkout or the directory where you extracted
the archive. Help and local credential checks do not load face screening.

```bash
export W2G_HOME="${W2G_HOME:-$HOME/.local/share/weibo2gphotos}"
mkdir -p -- "$W2G_HOME"
if [ ! -e "$W2G_HOME/config.toml" ] && [ ! -e "$W2G_HOME/state.sqlite3" ]; then
  example="$(dirname -- "$w2g")/config.example.toml"
  [ -f "$example" ] || example="./config.example.toml"
  cp -- "$example" "$W2G_HOME/config.toml"
fi
"$w2g" --help
"$w2g" auth status
```

### Set up Linux sync

[Faces only mode](cli-and-automation.md#choose-a-photo-screening-mode) requires
the pinned YuNet model. New x86_64 device-picker builds already link ONNX
Runtime and ship Dawn in `lib/libwebgpu_dawn.so`. Keep that library beside
the executable in its `lib/` subdirectory when installing. Source builds
copy the same library next to the development binary. For a plain CPU-only source build omit `native-webgpu`.
Physical GPU inference requires a Vulkan-capable device and driver; headless
CPU screening does not. `all_photos` does not initialize face inference.

**v0.1.0 release only:** the Linux binary loads a separate ONNX Runtime 1.31
CPU library. On Ubuntu 24.04 x86_64 with CPython 3.12 and pip, install it
once into a new directory using the release's hash-pinned helper:

```bash
ORT_DYLIB_PATH=$(python3 "$ort_setup" "$HOME/.local/share/w2g-ort") && export ORT_DYLIB_PATH
```

The app downloads and verifies the pinned YuNet model on first use if it is
missing. If the host cannot reach the model source, put a copy that matches the
[pinned SHA-256](../crates/w2g-media/src/yunet.rs) in the
[`models/` path under the app home](../crates/w2g-core/src/paths.rs) before
running a sync.

For authenticated sync, mount already-authorized credentials as owner-only
regular files (mode `0400` or `0600`) named `GP_AUTH_DATA` and, optionally,
`WEIBO_COOKIE` in a private directory outside the checkout. Set
`W2G_CREDENTIALS_DIR` to its path or use systemd's `CREDENTIALS_DIRECTORY`. The
CLI reads these files without writing back. Check readiness with
`"$w2g" auth status`; rotate or remove the files through the service that
mounted them, not through `auth set`, `auth qr-login`, `auth google-login` or
`auth clear`. Never put the files in the repository or the app configuration.

Choose [screening](cli-and-automation.md#choose-a-photo-screening-mode) in
the app home's `config.toml`. Uploads use [Weibo metadata](cli-and-automation.md#weibo-photo-metadata). [Save the profile and bind its Google Photos destination](cli-and-automation.md#bind-a-google-photos-destination).
In Bash, use `"$w2g"` instead of `& $w2g`. Replace `Aster Vale` with the
saved album title and check the plan locally:

```bash
"$w2g" sync --plan --album "Aster Vale"
```

When ready to upload, run `"$w2g" sync --album "Aster Vale"` in the foreground
or under a service manager. Stop it with Ctrl+C or SIGTERM. For recurring jobs, use
[the schedule CLI](cli-and-automation.md#configure-schedules-and-windows-startup-from-the-cli).
Give the service the same app home and runtime environment as your shell.

## Build Linux Studio

[Download prebuilt Linux Studio](distributions.md) or build it from source with the `gpui-studio` feature. It needs
a graphical session and a working Vulkan driver. On Ubuntu 24.04 x86_64, install
the repository's pinned Rust toolchain and these packages:

```bash
sudo apt-get install git build-essential pkg-config libssl-dev libfontconfig1-dev \
  libwayland-dev libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev \
  libvulkan1 mesa-vulkan-drivers
git clone https://github.com/danhuupham/Weibo2GPhotos.git
cd Weibo2GPhotos
cargo build --locked -p weibo2gphotos --features gpui-studio,native-webgpu
w2g="$PWD/target/debug/weibo2gphotos"
```

Use the same app home, configuration and
[read-only credential files](#set-up-linux-sync) as the Linux CLI. Export
`W2G_HOME` for your existing library or follow the
[new library setup](#choose-a-linux-library) with the variables above.
Run Studio in the foreground:

```bash
"$w2g" app
```

Only the optional source-built sibling `weibo2gphotos-studio` uses the same app home without `app`; the Studio download needs just one executable.
**Settings** → **Accounts** shows mounted credential status; rotate the files
outside the app and restart. Do not run Studio, the foreground scheduler and a
standalone watcher on the same state at the same time.

In a second terminal, set the same `w2g` and `W2G_HOME`. After the database
is initialized, `"$w2g" status --json` shows Studio state and `"$w2g" quit`
closes Studio. There is no Linux tray, `--minimized`, Windows login startup, or
`sync --background`; use the foreground CLI on headless hosts.

The [native Linux smoke](../.github/scripts/smoke-linux-studio.sh) checks a
visible X11 window under Xvfb with software Vulkan, authenticated local status,
and clean shutdown. That smoke does not verify Wayland, every Studio operation,
or native Windows behavior. There is no macOS build.
