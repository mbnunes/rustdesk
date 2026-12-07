# RustDesk on FreeBSD 15 / GhostBSD 26 (Linuxulator)

This guide covers running the Linux build of RustDesk (including the Flutter GUI, X11/XLibre host capture, PulseAudio, and system service) on **FreeBSD 15** and **GhostBSD 26** via the FreeBSD Linux compatibility layer (**Linuxulator**).

## 1. Prerequisites on FreeBSD 15 / GhostBSD 26

Enable Linux compatibility (`linux_base-rl9`) and ensure Linux pseudo-filesystems are mounted:

```sh
sudo sysrc linux_enable="YES"
sudo service linux start
```

Verify `/etc/fstab` includes `linprocfs`, `linsysfs`, `tmpfs`, and `fdescfs` under `/compat/linux`:

```fstab
linprocfs   /compat/linux/proc     linprocfs   rw  0   0
linsysfs    /compat/linux/sys      linsysfs    rw  0   0
tmpfs       /compat/linux/dev/shm  tmpfs       rw,mode=1777    0   0
fdescfs     /compat/linux/dev/fd   fdescfs     rw,linrdlnk     0   0
```

Required FreeBSD/GhostBSD host components:
- X11 / XLibre desktop (e.g. MATE or XFCE)
- `consolekit2` (`ck-list-sessions`) for active seat/session detection
- `pulseaudio` (or PipeWire with PulseAudio compatibility)
- `sudo` and `xrandr`

## 2. Installing Linuxulator Runtime Packages

Install the required Rocky Linux 9 (`linux-rl9-*`) runtime packages via `pkg`:

```sh
sudo pkg install \
  linux_base-rl9 \
  linux-rl9-xorg-libs \
  linux-rl9-dri \
  linux-rl9-dbus-libs \
  linux-rl9-gtk3 \
  linux-rl9-libepoxy \
  linux-rl9-libxkbcommon \
  linux-rl9-xcb-util \
  linux-rl9-pulseaudio-libs \
  linux-rl9-alsa-plugins-pulseaudio \
  linux-rl9-libva \
  linux-rl9-libvdpau \
  linux-rl9-gstreamer1
```

If using an NVIDIA GPU, also install `linux-nvidia-libs` matching your FreeBSD NVIDIA driver version.

If building RustDesk with `--features linux-pkg-config` (dynamic codecs instead of static vcpkg libraries), also install:

```sh
sudo pkg install \
  linux-rl9-libvpx \
  linux-rl9-aom-libs \
  linux-rl9-opus \
  linux-rl9-curl
```

### Extra Rocky Linux 9 / EPEL 9 Libraries Not Packaged in FreeBSD Ports

Some shared libraries required or recommended by the official Linux RustDesk package do not have `linux-rl9-*` ports yet and should be extracted from Rocky Linux 9 / EPEL 9 `.rpm` packages into `/compat/linux`:

1. **`gstreamer1-plugins-base`** (Rocky Linux 9 AppStream) — provides `libgstapp-1.0.so.0` and `libgstvideo-1.0.so.0` (required when built with `scrap/wayland`).
2. **`xdotool` / `libxdo`** (EPEL 9) — provides `libxdo.so.3` (loaded via `dlopen`, recommended on X11/XLibre for cursor position and mouse control).
3. **`libayatana-appindicator-gtk3`** or **`libappindicator-gtk3`** (EPEL 9, optional) — required only for the system tray icon (`--tray`).

Extract any `.rpm` into `/compat/linux` using `tar`:

```sh
sudo tar -xf package.x86_64.rpm -C /compat/linux
```

## 3. Installing the Linux RustDesk Binary

Build the Linux x86_64 binary (either in a Rocky Linux 9 / Ubuntu container or Linux build host) from this branch, or extract the Linux RPM package into `/compat/linux`:

```sh
sudo tar -xf /path/to/rustdesk-*.x86_64.rpm -C /compat/linux
sudo ln -sf /compat/linux/usr/share/rustdesk/rustdesk /compat/linux/usr/bin/rustdesk
```

Verify that no shared libraries are missing:

```sh
/compat/linux/usr/bin/ldd /compat/linux/usr/share/rustdesk/rustdesk | grep "not found"
/compat/linux/usr/bin/ldd /compat/linux/usr/share/rustdesk/lib/librustdesk.so | grep "not found"
```

## 4. Installing the `rc.d` System Service

Copy the `rc.d` script and enable it:

```sh
sudo install -m 0555 res/freebsd/rustdesk.rc /usr/local/etc/rc.d/rustdesk
sudo service rustdesk enable
sudo service rustdesk start
```

If your binary is located elsewhere (for example `/usr/local/bin/rustdesk`), set `rustdesk_bin` in `/etc/rc.conf`:

```sh
sudo sysrc rustdesk_bin="/usr/local/bin/rustdesk"
```

## 5. Compatibility Changes Included in This Branch

- **ConsoleKit2 session fallback (`ck-list-sessions`)**: When `loginctl` is unavailable, seat0 session discovery (`get_values_of_seat0`, `is_active`, `is_active_and_seat0`, `get_display_from_session`) falls back to ConsoleKit2.
- **`XDG_RUNTIME_DIR` resolution**: Falls back to ConsoleKit's `XDG_RUNTIME_DIR` or `/var/run/xdg/<user>` when `/run/user/<uid>` does not exist, allowing PulseAudio and D-Bus to work from the root service.
- **MATE session detection**: Adds `mate-panel` and `mate-session` to X11 display/XAUTHORITY lookup for immediate detection on GhostBSD MATE.
- **FreeBSD `rc.d` service integration**: Falls back to `service <app> enable|disable|start|stop` when `systemctl` is unavailable and `/usr/local/etc/rc.d/<app>` exists.
- **`/proc`-based server shutdown**: Replaces GNU-specific `ps -ef` in `stop_rustdesk_servers()` with direct `/proc` traversal so FreeBSD `/bin/ps` is not misparsed.
- **`is_prelogin()` guard & `/compat/linux/usr` install path**: Prevents empty-username `getent passwd` calls from falsely reporting prelogin, and recognizes binaries installed under `/compat/linux/usr`.
