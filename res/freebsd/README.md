# RustDesk Native on FreeBSD 15 / GhostBSD 26

This branch (`freebsd-native`) compiles and runs RustDesk **natively on FreeBSD 15 / GhostBSD 26** (`x86_64-unknown-freebsd`) over X11/XLibre and PulseAudio, without requiring Linuxulator.

> **Note on GUI:** Flutter does not have an official native FreeBSD desktop target and Sciter does not distribute FreeBSD binaries. This branch includes a **native GTK3 GUI** (`src/gtk_ui/`) modeled after the Linux desktop client: 2-column home window (formatted local ID, show/hide one-time password, Recent Sessions, Favorites, LAN discovery), full tabbed **Settings** (General/Theme/Language, Security/Permanent Password/2FA/Permissions/IP Whitelist, Network/ID-Relay/Direct IP/SOCKS5 Proxy, Display), multi-tab remote desktop viewer with a collapsible centered floating toolbar (monitor switcher, Shrink/Original 1:1, quality, codec, actions, recording, screenshot, keyboard/audio/clipboard controls), integrated Chat, dual-pane File Transfer, and an incoming connection manager (`--cm`) with Accept/Dismiss, live per-session permissions, and host-side Chat.

## 1. Install Native FreeBSD Build & Runtime Dependencies

```sh
sudo pkg install \
  rust pkgconf git llvm19 \
  libvpx aom libyuv opus \
  pulseaudio dbus gtk3 \
  gstreamer1 gstreamer1-plugins \
  libX11 libXtst libXrandr libXfixes libxcb libxkbcommon xdotool \
  consolekit2 sudo xrandr
```

`llvm19` provides the `libclang` that bindgen needs; the clang in the base system does not ship it.

## 2. Build & Test Natively on FreeBSD

Initialize submodules (if not already done) and build with `linux-pkg-config` so `scrap` and `magnum-opus` link against system FreeBSD packages via `pkg-config`:

```sh
git submodule update --init --recursive
export LIBCLANG_PATH=/usr/local/llvm19/lib
cargo test -p base
cargo test --lib --features linux-pkg-config
cargo build --release --bin rustdesk --features linux-pkg-config
```

## 3. Install Binary, Desktop Launcher, and `rc.d` Service

You can use the helper script (builds `--release` automatically if missing, installs `/usr/local/bin/rustdesk`, icon, and MATE/XDG menu entry):

```sh
./res/freebsd/install.sh --build                # build & install GUI/CLI + desktop launcher
./res/freebsd/install.sh --build --with-service # also install, enable, and start rc.d service
./res/freebsd/install.sh --uninstall            # remove installed files and disable service
```

Or install manually:

```sh
sudo install -m 0755 target/release/rustdesk /usr/local/bin/rustdesk
sudo install -d /usr/local/share/icons/hicolor/128x128/apps
sudo install -m 0644 res/128x128.png /usr/local/share/icons/hicolor/128x128/apps/rustdesk.png
sudo install -m 0644 res/freebsd/rustdesk.desktop /usr/local/share/applications/rustdesk.desktop
sudo install -m 0555 res/freebsd/rustdesk.rc /usr/local/etc/rc.d/rustdesk
sudo service rustdesk enable
sudo service rustdesk start
```

### Usage (GUI & CLI)

```sh
rustdesk                                              # open native GTK3 main window
rustdesk --connect <REMOTE_ID>                        # open remote viewer directly
rustdesk --connect <REMOTE_ID> --password <PW>        # connect with password
rustdesk --file-transfer <REMOTE_ID>                  # open dual-pane file transfer directly
rustdesk --version
rustdesk --get-id
sudo rustdesk --password "your-permanent-password"
rustdesk --server                                     # run host server directly in current X11 session
rustdesk --tray                                       # start GTK3 system tray icon
```

## 4. Architecture & Changes in This Branch

- **Workspace & crates**: Enables `target_os = "freebsd"` across `libs/base`, `libs/scrap` (X11/XCB + `pkg-config`), `libs/enigo` (X11/libxdo/tfc), `libs/libxdo-sys-stub`, and `src/`.
- **Native GTK3 GUI** (`src/gtk_ui.rs`): Lightweight native FreeBSD desktop client built on `gtk 0.18` / `cairo` implementing `InvokeUiSession` directly against RustDesk's session engine.
- **Patched third-party crates** ([libs/freebsd-patches/](../../libs/freebsd-patches/)): Local `[patch]` entries enabling `target_os = "freebsd"` on `rdev`, `tfc`, `magnum-opus`, `arboard`, `tray-icon`, `muda`, and `system_shutdown`.
- **Native FreeBSD IPC authentication** (`src/ipc/auth.rs`): Uses `getpeereid`, `LOCAL_PEERCRED` (`xucred.cr_pid`), and `sysctl(CTL_KERN, KERN_PROC, KERN_PROC_PATHNAME, pid)`.
- **ConsoleKit2 & GhostBSD integration**: Falls back to `ck-list-sessions`, `/var/run/xdg/<user>`, `procstat -e` for process environment inspection, MATE desktop session detection (`mate-panel` / `mate-session`), and FreeBSD `rc.d` (`service`).
- **Audio & Input**: Uses PulseAudio (`libpulse-binding` / `pulsectl`, spawning `start_pa` inside `--server`) and X11 input (`enigo` / `rdev` / `tfc` / `libxdo`), keeping Linux-only `evdev`/`uinput`/`drm` disabled on FreeBSD.
