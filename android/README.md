# Teleport Viewer for Android

Android clients for OBS Teleport. The same source tree builds a **phone/tablet
APK** and an **Android TV APK**: both discover senders on the LAN, show them in
a menu and open a full-screen viewer with audio.

| Phone source menu | Phone viewer |
|---|---|
| ![Android source menu](../docs/android-sources.png) | ![Android viewer](../docs/android-viewer.png) |

| Android TV sources | Android TV launcher |
|---|---|
| ![Android TV source menu](../docs/android-tv-sources.png) | ![Android TV launcher banner](../docs/android-tv-launcher.png) |

## Features

- Live menu of sources discovered through the same multicast announcements as
  the OBS plugin (`239.255.255.250:9999`).
- Manual host/port connection for networks where multicast is blocked.
- Deep link for scripting:
  `teleportviewer://watch?host=192.168.1.10&port=9998&name=studio`
- Full-screen video with aspect-preserving letterboxing.
- Audio playback for all libobs sample formats via `AudioTrack`.
- **Low latency mode** (default): decode only the newest frame and drop stale
  ones. **Full-frame mode**: decode every frame in order, accepting more
  latency if the device cannot keep up.
- Dedicated audio and video threads, so slow decoding or a full audio sink
  never stalls the network reader.
- Automatic reconnect; taps do not leave the stream stuck.
- Android TV build with leanback launcher banner, D-pad focus handling and
  10-foot layouts.
- No AndroidX, no Gradle, no third-party runtime dependencies.

## Build

From the repository root:

```sh
./android/build-apk.sh
```

The script downloads its own toolchain on first use:

- Temurin JDK 21 into `android/.toolchain/` (temporary, git-ignored) if no JDK
  is available
- Android command-line tools, platform 35 and build-tools 35.0.0 into
  `~/Android/Sdk` (or `$ANDROID_HOME`)

Then it compiles resources with `aapt2`, Java with `javac`, dexes with `d8`,
aligns with `zipalign` and signs with a local debug keystore.

Outputs:

```
android/build/teleport-viewer-debug.apk       # phone / tablet
android/build/teleport-viewer-tv-debug.apk    # Android TV
```

Install:

```sh
adb install -r android/build/teleport-viewer-debug.apk
adb install -r android/build/teleport-viewer-tv-debug.apk
```

The APKs are signed with `android/debug.keystore` (generated on first build,
git-ignored). Replace it with a release keystore before distributing a
production build.

Prebuilt phone and Android TV APKs are attached to
[GitHub releases](https://github.com/phedders/TeleportViewer/releases) as
debug-signed convenience builds. F-Droid packaging is planned and will use
F-Droid's own signing key.

### Toolchain overrides

| Variable | Default |
|----------|---------|
| `TELEPORT_ANDROID_SDK` | `$ANDROID_HOME`, `$ANDROID_SDK_ROOT`, `$HOME/Android/Sdk` |
| `TELEPORT_JDK` | `android/.toolchain/jdk-21` |
| `API_LEVEL` | `35` |
| `BUILD_TOOLS_VERSION` | `35.0.0` |
| `CMDLINE_TOOLS_VERSION` | `13114758` |

## Using the app

- **Discovery menu**: the app joins the Teleport multicast group on every IPv4
  interface and listens for announcements. Sources expire 5 seconds after their
  last announcement.
- **Permissions**: `INTERNET` for the TCP stream,
  `CHANGE_WIFI_MULTICAST_STATE` / `ACCESS_WIFI_STATE` for the multicast lock
  (Android otherwise filters multicast on Wi-Fi). No runtime permission prompt
  is needed.
- **Manual connect**: use the *Manual* button if the network blocks multicast.
- **Viewer**: back returns to the menu. The screen stays awake while watching.
- **Connection routing**: the client binds the TCP socket to the Wi-Fi/Ethernet
  network that owns the destination subnet before falling back to the system
  default network. If a VPN is active it tries the default route first, so a
  VPN that provides LAN access keeps working. This avoids the common Android
  problem where mobile data remains the default when Wi-Fi has no internet
  access.
- **Diagnostics**: failures are shown in the viewer (`Reconnecting: timed out`,
  `Connection refused`, ...) and logged:

  ```sh
  adb logcat -s TeleportClient TeleportDiscovery TeleportAudio
  ```
- **Deep link**: useful from a browser, QR code or `adb`:

  ```sh
  adb shell "am start -a android.intent.action.VIEW \
    -d 'teleportviewer://watch?host=192.168.1.10&port=9998&name=studio'"
  ```

## Latency vs. full frames

The **Low latency** checkbox is enabled by default. It controls what happens
when decoding cannot keep up or the network delivers a burst:

| Mode | Behaviour | Use when |
|------|-----------|----------|
| Low latency (default) | Newest frame wins; older decoded frames and queued audio are dropped | Monitoring, live camera, remote control |
| Full frames | Every frame is decoded in order; a bounded queue absorbs jitter | You need every frame and can tolerate growing latency |

Latency is verified with the clock sender:

```sh
python3 tools/fake_sender.py --clock --port 9998
```

The frame displays the sender's wall clock; compare it with the host clock.
The phone client stays within roughly one frame plus the audio buffer in low
latency mode. The mode is logged on connect:

```sh
adb logcat -s TeleportClient
# mode: low latency (drop stale frames)
# mode: full frames (keep every frame)
```

## Android TV

The TV build is the same code with a leanback manifest:

- `LEANBACK_LAUNCHER` category and `android.software.leanback` required.
- TV banner (`android:banner`) shown in the launcher.
- `screenOrientation="landscape"` for the source menu.
- Larger `television` dimension overrides for a 10-foot UI.
- D-pad navigation: up/down selects a source, center opens it, back returns to
  the menu. Buttons and the low-latency checkbox are reachable with the D-pad.
- Connect over ADB (enable network debugging on the TV):

  ```sh
  adb connect <tv-ip>:5555
  adb install -r android/build/teleport-viewer-tv-debug.apk
  ```

Deep links work on TV too, which is handy for testing without a remote:

```sh
adb shell "am start -a android.intent.action.VIEW \
  -d 'teleportviewer://watch?host=192.168.1.10&port=9998&name=studio'"
```

## Emulator testing

The Android emulator NAT does not forward multicast, so the discovery menu will
stay empty there. Start the synthetic sender on the host and use the manual
connection or a deep link with `10.0.2.2` (the emulator's alias for the host):

```sh
python3 tools/fake_sender.py --port 9998
adb shell "am start -a android.intent.action.VIEW \
  -d 'teleportviewer://watch?host=10.0.2.2&port=9998&name=emulator'"
```

For TV, use an Android TV system image (`system-images;android-36;android-tv;x86_64`)
and the `tv_1080p` device profile. Discovery can be tested by injecting an
announcement from inside the emulator:

```sh
adb shell "printf '%s' '{\"Name\":\"tv-test\",\"Port\":9998,\"AudioAndVideo\":true,\"Version\":\"tv\"}' \
  | toybox timeout 1 nc -u -w1 239.255.255.250 9999"
```

The Java protocol parser, video/audio path, discovery menu and TV D-pad focus
have been exercised against the synthetic sender on Android 15/17 emulators and
a physical Android 17 phone.

## Source layout

| File | Role |
|------|------|
| `MainActivity.java` | Discovery menu, manual connect, deep links |
| `TeleportDiscovery.java` | Multicast socket, JSON announcements, expiry |
| `ViewerActivity.java` | Full-screen video UI and lifecycle |
| `TeleportClient.java` | TCP reader, frame dropping/full-frame modes, reconnect |
| `PcmPlayer.java` | PCM conversion, bounded queue, AudioTrack playback |
| `Settings.java` | Low-latency preference |
| `res/` | Phone and `television` layouts, banner, icons |
| `src/tv/AndroidManifest.xml` | Leanback/TV manifest |

The wire format is the same as the desktop client and is documented in
[../docs/protocol.md](../docs/protocol.md).

## Limitations

- Android's multicast filtering varies by device/network; manual connect is the
  fallback.
- In full-frame mode, latency can grow without bound if the decoder is slower
  than the source; the queue itself is capped at 512 frames.
- Audio and video are not timestamp-synchronized (same as the desktop client).
- No recording, no background playback (the stream stops when the viewer is
  paused).
- Portrait/landscape rotation of the menu is supported; the viewer is locked to
  sensor landscape to match typical 16:9 sources.
- Debug-signed APKs only; use your own release key for distribution.
