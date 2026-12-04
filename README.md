# teleport-viewer

[![CI](https://github.com/phedders/TeleportViewer/actions/workflows/ci.yml/badge.svg)](https://github.com/phedders/TeleportViewer/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/phedders/TeleportViewer)](https://github.com/phedders/TeleportViewer/releases)

This repository uses Git's SHA-256 object format; cloning requires Git 2.30 or
newer.

A standalone viewer for [OBS Teleport](https://github.com/fzwoch/obs-teleport)
streams. It receives the same JPEG + PCM feed the OBS plugin sends, so you can
watch a Teleport source **without installing OBS on the viewing machine**.

Three clients are included:

1. **Native window** — winit + softbuffer, with audio playback and a HUD.
   Runs natively on **Wayland** and **X11** (the backend is selected at runtime),
   discovers sources live and lets you switch with `1`-`9` or `Tab`.
2. **Browser client** — an optional built-in MJPEG HTTP server. It needs no
   display server at all and is ideal for headless boxes, SSH sessions or
   showing the feed to several people at once.
3. **Android app** — a menu of discovered sources, then a full-screen viewer
   with audio. Builds both a phone/tablet APK and an Android TV APK with a
   leanback launcher banner and D-pad navigation. See
   [android/README.md](android/README.md).

```
$ teleport-viewer --list
Discovered 2 stream(s):

  NAME         ADDRESS              A/V   VERSION
  studio-pc    192.168.1.10:9998    yes   1.0.0
  stage-left   192.168.1.11:41273   yes   1.0.0

$ teleport-viewer --stream studio
# native window opens, audio plays

$ teleport-viewer --http 0.0.0.0:8080
# open http://<this-host>:8080/ in any browser
```

![Linux client with HUD](docs/linux-hud.png)

## Features

- Multicast discovery using the same `239.255.255.250:9999` announcements as
  the OBS plugin (the sender's real port is discovered automatically, which
  matters because OBS Teleport uses a random port by default).
- Direct connection with `--connect host:port`.
- Native window on Wayland or X11, resizable, aspect-ratio preserving,
  letterboxed.
- HUD overlay with source, protocol/version, resolution, JPEG frame rate,
  packet/drop/byte counters and audio format. Hidden by default; toggle with
  `H` or `?`, or start with `--hud`.
- Live source list from multicast discovery; select sources with `1`-`9`,
  `Tab` / `Shift+Tab` or the arrow keys without leaving the viewer.
- Audio playback through the default device: all libobs sample formats
  (u8/s16/s32/float, interleaved or planar), channel mapping and linear
  resampling to the device rate.
- Browser MJPEG mode with `/`, `/stream.mjpg`, `/snapshot.jpg` and `/status`.
- Android app with a discovery menu, manual connect, deep links and audio.
- Low-latency frame dropping or full-frame playback, selectable in the
  Android clients.
- Android TV build with leanback banner, 10-foot UI and D-pad focus.
- Bounded queues: a slow decoder drops frames instead of increasing latency.
- Automatic reconnect when the sender disconnects.
- Logging with `-v` / `-vv`.

## Build

Requires Rust 1.86 or newer.

Linux build dependencies (Debian/Ubuntu):

```sh
sudo apt install build-essential pkg-config \
    libasound2-dev libxkbcommon-dev libwayland-dev libx11-dev
```

Fedora:

```sh
sudo dnf install gcc pkg-config alsa-lib-devel \
    libxkbcommon-devel wayland-devel libX11-devel
```

```sh
cargo build --release
./target/release/teleport-viewer --help
```

The release profile enables thin LTO; build time is mostly winit/softbuffer.

Android:

```sh
./android/build-apk.sh
adb install -r android/build/teleport-viewer-debug.apk
adb install -r android/build/teleport-viewer-tv-debug.apk
```

The Android build downloads its own JDK/SDK toolchain on first use and does not
need Gradle or Android Studio. See [android/README.md](android/README.md).

## Linux packages

`VERSION.txt` is the package version (currently `0.5.0`); `Cargo.toml` must
match it. The Makefile builds the release binary and native packages:

```sh
make release        # cargo build --release
make deb            # Debian/Ubuntu package (host glibc)
make deb-trixie     # Debian 13 (trixie) package built in Docker
make rpm            # RPM package (rpmbuild)
make dist           # host deb + rpm
make dist-all       # host deb + rpm + trixie deb
make apk            # phone + Android TV APKs
make install        # install to /usr (use DESTDIR for staging)
```

Artifacts are written to `dist/`:

```
dist/teleport-viewer_0.5.0-1_amd64.deb
dist/teleport-viewer-0.5.0-1.x86_64.rpm
dist/trixie/teleport-viewer_0.5.0-1_amd64.deb
```

`make deb-trixie` builds the package inside `debian:trixie-slim` using pinned
Rust 1.86, so it is compatible with Debian 13 stable regardless of the host
glibc. It requires Docker. The trixie package depends on `libc6 (>= 2.41)`;
the host Debian package uses the host glibc version.

Tagged releases (`v*`) are built by `.github/workflows/release.yml` and publish
the Debian/RPM packages plus `SHA256SUMS` on GitHub Releases. Release packages
are built on Ubuntu 24.04 and require glibc 2.39 or newer.

Packages install:

```
/usr/bin/teleport-viewer
/usr/share/applications/teleport-viewer.desktop
/usr/share/icons/hicolor/256x256/apps/teleport-viewer.png
/usr/share/man/man1/teleport-viewer.1
/usr/share/doc/teleport-viewer/{README.md,protocol.md,LICENSE}
```

The Debian package depends on `libasound2t64 | libasound2`, `libc6 (>= 2.43)`
and `libgcc-s1`. The RPM requires `alsa-lib`, `glibc >= 2.43` and `libgcc`.
The host Debian/RPM packages reflect the build host's glibc; use `make
deb-trixie` for a Debian 13 compatible package.

To install without root, stage it:

```sh
make install DESTDIR="$PWD/stage" PREFIX=/usr
```

## Usage

```
Usage: teleport-viewer [OPTIONS]

Options:
  -c, --connect <HOST:PORT>  Connect directly instead of discovering a sender
  -l, --list                 List discovered streams and exit
      --stream <NAME>        Only use discovered streams whose name contains this
      --timeout <SECONDS>    Discovery wait [default: 5]
      --no-audio             Do not play audio
      --hud                  Show the HUD at startup (toggle with H or ?)
      --http [<ADDR:PORT>]   Serve MJPEG over HTTP instead of opening a window
                             [default listen address: 127.0.0.1:8080]
  -v, --verbose...           Increase log verbosity
  -h, --help
  -V, --version
```

Examples:

```sh
# Discover and open the first stream
teleport-viewer

# Pick a stream by name (case-insensitive substring)
teleport-viewer --stream studio

# Skip discovery
teleport-viewer --connect 192.168.1.10:9998

# Start with the HUD visible (default is a clean video view)
teleport-viewer --hud

# Find the port to use with --connect
teleport-viewer --list --timeout 3

# Browser client on the LAN
teleport-viewer --http 0.0.0.0:8080

# Headless / no audio device
teleport-viewer --no-audio --connect 192.168.1.10:9998
```

### Window controls

| Key | Action |
|-----|--------|
| `1`-`9` | Connect to the nth source in the discovered list |
| `M` | Open or close the full source menu |
| `Up` / `Down`, `Home` / `End` | Move the menu selection |
| `Enter` / `Space` | Watch the selected source in the menu |
| Mouse | Hover a menu row, click to watch it |
| `Tab` / `Shift+Tab` | Next / previous source |
| `Right` / `Left`, `PageDown` / `PageUp`, `]` / `[` | Cycle sources |
| `F` or `F11` | Toggle fullscreen |
| `H` or `?` | Show/hide the HUD (hidden by default) |
| `I` | Log the current stream summary |
| `Esc` | Close the menu, leave fullscreen, or quit |
| `Q` | Quit |

The HUD lists up to nine discovered sources, shows `>` on the selected one and
displays the protocol version, resolution, JPEG frame rate, dropped/packet
counters, received bytes and audio rate/channels/format.

Press `M` to see every discovered source, including more than nine, with its
address, port, version and audio/video capability. The menu scrolls
automatically as you move the selection, and rows can be clicked with the
mouse.

![Linux source menu](docs/linux-sources-menu.png)

### Setting up the sender

In OBS: `Tools -> Teleport`, enable **Teleport Enabled**, and optionally set a
name and a fixed port. A Teleport **source** can be used instead of the output
for async sources. The viewer only needs the announced name/address.

If discovery is blocked, use a fixed port in the sender and `--connect`.

## Wayland and X11

winit chooses the backend at runtime:

- If `WAYLAND_DISPLAY` (or `WAYLAND_SOCKET`) is set, the Wayland backend is used.
- Otherwise, if `DISPLAY` is set, the X11 backend is used.

Both backends are compiled in, including keyboard handling through xkbcommon.

```sh
# Force X11 (for example under XWayland)
env -u WAYLAND_DISPLAY ./target/release/teleport-viewer

# Force Wayland
WAYLAND_DISPLAY=wayland-1 DISPLAY= ./target/release/teleport-viewer
```

On a tiling compositor the window may be tiled to an aspect ratio different
from the video. The viewer letterboxes the image, so nothing is cropped.

The browser client (`--http`) is display-server agnostic and works with no
`DISPLAY`/`WAYLAND_DISPLAY` at all.

## HTTP client

| Route           | Description                                        |
|-----------------|----------------------------------------------------|
| `/`             | Minimal full-window viewer page                    |
| `/stream.mjpg`  | `multipart/x-mixed-replace` MJPEG stream            |
| `/snapshot.jpg` | Newest frame, or `503` before the first frame      |
| `/status`       | JSON: name, connected, width, height, frames, clients |

The HTTP mode passes JPEG frames through without decoding (except once to learn
the resolution), so it is cheap enough for small machines. **Audio is not
forwarded in browser mode.**

The server is unauthenticated. Bind to `127.0.0.1` (the default) unless you
intend to share the feed on a trusted LAN.

## Android client

The app in [android/](android/README.md) shows a menu of discovered sources.
Tap one to watch. A manual host/port dialog covers networks where multicast is
blocked, and a deep link is available for scripting. Both a phone APK and an
Android TV APK are built.

![Android source menu](docs/android-sources.png)

```sh
adb install -r android/build/teleport-viewer-debug.apk
adb install -r android/build/teleport-viewer-tv-debug.apk
adb shell "am start -a android.intent.action.VIEW \
  -d 'teleportviewer://watch?host=192.168.1.10&port=9998&name=studio'"
```

The Android viewer defaults to **low latency** mode, which drops stale frames to
keep the picture current. Untick *Low latency* for full-frame playback if you
prefer to never skip a frame.

The debug APK is built with `./android/build-apk.sh` (no Gradle required).
Prebuilt phone and TV APKs are attached to
[GitHub releases](https://github.com/phedders/TeleportViewer/releases) as
debug-signed convenience builds. F-Droid packaging is planned; F-Droid will
build and sign its own release.

## Testing without OBS

`tools/fake_sender.py` implements the sender side of the protocol with a color
bar test pattern and a 440 Hz tone:

```sh
python3 -m pip install pillow
./tools/fake_sender.py --port 9998 --name fake

# in another terminal:
./target/release/teleport-viewer --connect 127.0.0.1:9998
./target/release/teleport-viewer --list --timeout 3
./target/release/teleport-viewer --connect 127.0.0.1:9998 --http 0.0.0.0:8080
```

It also sends the same multicast announcement, so discovery can be tested
end-to-end.

## Architecture

| Module             | Responsibility                                              |
|--------------------|-------------------------------------------------------------|
| `src/protocol.rs`  | Packet framing, JPEG/WAVE headers, audio format enum        |
| `src/discovery.rs` | Multicast group join, announcement parsing                  |
| `src/transport.rs` | TCP receiver thread, bounded channel, reconnect loop        |
| `src/decode.rs`    | JPEG decode into `0x00RRGGBB` framebuffer                   |
| `src/audio.rs`     | PCM conversion, channel map, resampling, cpal playback      |
| `src/window.rs`    | winit event loop, softbuffer surface, HUD and scaling        |
| `src/hud.rs`       | Bitmap-font overlay and HUD panels                          |
| `src/hud/font.rs`  | 5x7 ASCII font used by the HUD                              |
| `src/http.rs`      | Standalone MJPEG HTTP server                                |
| `src/main.rs`      | CLI, stream discovery/selection, mode dispatch              |
| `android/`         | Android discovery menu and viewer                           |
| `packaging/`       | Debian control, RPM spec, desktop file, icon and man page   |
| `Makefile`         | Release, install, deb, rpm and APK targets                  |
| `VERSION.txt`      | Package version source used by the Makefile                 |

The wire format is documented in [docs/protocol.md](docs/protocol.md).

## Limitations

- Video and audio are played as they arrive; OBS timestamps are parsed but not
  yet used for strict lip-sync. Audio is buffered up to ~4 seconds and old
  samples are dropped to keep latency bounded.
- Audio is best-effort: if the device cannot be opened, video continues.
- No recording/muxing to a file yet.
- No HDR/color management. Teleport sends 8-bit JPEG; the embedded color matrix
  is parsed but not applied.
- No encryption or authentication (the OBS Teleport protocol itself has none).
- No NDI compatibility, by design — Teleport is not NDI.
- Hardware decoding is not used; 1080p JPEG decoding is comfortable on a modern
  CPU, 4K may be heavier.

## License

GPL-2.0-or-later. The protocol was reverse engineered from the GPL-2.0
obs-teleport plugin by Florian Zwoch.
