# Teleport Viewer for Android

An Android client for OBS Teleport. It discovers senders on the LAN and shows
them as a menu; tapping a source opens a full-screen viewer with audio.

| Source menu | Viewer |
|---|---|
| ![Android source menu](../docs/android-sources.png) | ![Android viewer](../docs/android-viewer.png) |

## Features

- Live menu of sources discovered through the same multicast announcements as
  the OBS plugin (`239.255.255.250:9999`).
- Manual host/port connection for networks where multicast is blocked.
- Deep link for scripting:
  `teleportviewer://watch?host=192.168.1.10&port=9998&name=studio`
- Full-screen video with aspect-preserving letterboxing.
- Audio playback for all libobs sample formats via `AudioTrack`.
- Automatic reconnect; taps do not leave the stream stuck.
- No AndroidX, no Gradle, no third-party runtime dependencies. The APK is
  around 60 KB.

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

Output:

```
android/build/teleport-viewer-debug.apk
```

Install on a connected device or emulator:

```sh
adb install -r android/build/teleport-viewer-debug.apk
```

The APK is signed with `android/debug.keystore` (generated on first build,
git-ignored). Replace it with a release keystore before distributing.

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
  default network. This avoids the common Android problem where mobile data
  remains the default when Wi-Fi has no internet access.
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

## Emulator testing

The Android emulator NAT does not forward multicast, so the discovery menu will
stay empty there. Start the synthetic sender on the host and use the manual
connection or a deep link with `10.0.2.2` (the emulator's alias for the host):

```sh
python3 tools/fake_sender.py --port 9998
adb shell "am start -a android.intent.action.VIEW \
  -d 'teleportviewer://watch?host=10.0.2.2&port=9998&name=emulator'"
```

The Java-side protocol parser and video/audio path have been exercised this way
against the synthetic sender on an Android 15 emulator.

## Source layout

| File | Role |
|------|------|
| `MainActivity.java` | Discovery menu, manual connect, deep links |
| `TeleportDiscovery.java` | Multicast socket, JSON announcements, expiry |
| `ViewerActivity.java` | Full-screen video UI and lifecycle |
| `TeleportClient.java` | TCP packet reader, JPEG decode, reconnect |
| `PcmPlayer.java` | PCM conversion and AudioTrack playback |
| `res/` | Theme, layouts, launcher icons |

The wire format is the same as the desktop client and is documented in
[../docs/protocol.md](../docs/protocol.md).

## Limitations

- Android's multicast filtering varies by device/network; manual connect is the
  fallback.
- Audio and video are not timestamp-synchronized (same as the desktop client).
- No recording, no background playback (the stream stops when the viewer is
  paused).
- Portrait/landscape rotation of the menu is supported; the viewer is locked to
  sensor landscape to match typical 16:9 sources.
- Debug-signed APK only; use your own release key for distribution.
