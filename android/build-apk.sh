#!/usr/bin/env bash
#
# Build the Teleport Viewer APK without Gradle or Android Studio.
#
# It uses the Android SDK command-line tools, aapt2 and d8 directly. The first
# run downloads the command-line tools (if needed), platform 35 and build-tools
# 35.0.0 into $TELEPORT_ANDROID_SDK / $ANDROID_HOME / ~/Android/Sdk.
#
# Output: android/build/teleport-viewer-debug.apk
#
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP="$ROOT/app/src/main"
BUILD="$ROOT/build"

SDK="${TELEPORT_ANDROID_SDK:-${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}}}"
API="${API_LEVEL:-35}"
BUILD_TOOLS="${BUILD_TOOLS_VERSION:-35.0.0}"
CMDLINE_TOOLS_VERSION="${CMDLINE_TOOLS_VERSION:-13114758}"
JDK_DIR="${TELEPORT_JDK:-$ROOT/.toolchain/jdk-21}"

setup_java() {
    if command -v javac >/dev/null 2>&1 && command -v keytool >/dev/null 2>&1; then
        return
    fi

    if [[ -x "$JDK_DIR/bin/javac" ]]; then
        export JAVA_HOME="$JDK_DIR"
        export PATH="$JDK_DIR/bin:$PATH"
        return
    fi

    echo "No JDK found; downloading Temurin JDK 21..."
    case "$(uname -m)" in
        x86_64|amd64) JDK_ARCH=x64 ;;
        aarch64|arm64) JDK_ARCH=aarch64 ;;
        *) echo "error: unsupported CPU architecture $(uname -m)" >&2; exit 1 ;;
    esac

    mkdir -p "$(dirname "$JDK_DIR")"
    local tmp
    tmp="$(mktemp -d)"
    curl -fL --retry 3 -o "$tmp/jdk.tar.gz" \
        "https://api.adoptium.net/v3/binary/latest/21/ga/linux/${JDK_ARCH}/jdk/hotspot/normal/eclipse"
    mkdir -p "$JDK_DIR"
    tar -xzf "$tmp/jdk.tar.gz" -C "$JDK_DIR" --strip-components=1
    rm -rf "$tmp"

    export JAVA_HOME="$JDK_DIR"
    export PATH="$JDK_DIR/bin:$PATH"
}

setup_java

ANDROID_JAR="$SDK/platforms/android-$API/android.jar"
AAPT2="$SDK/build-tools/$BUILD_TOOLS/aapt2"
D8="$SDK/build-tools/$BUILD_TOOLS/d8"
ZIPALIGN="$SDK/build-tools/$BUILD_TOOLS/zipalign"
APKSIGNER="$SDK/build-tools/$BUILD_TOOLS/apksigner"
SDKMANAGER="$SDK/cmdline-tools/latest/bin/sdkmanager"

for tool in curl unzip zip tar javac keytool java; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "error: required tool '$tool' not found" >&2
        exit 1
    fi
done

ensure_cmdline_tools() {
    if [[ -x "$SDKMANAGER" ]]; then
        return
    fi

    echo "Downloading Android command-line tools..."
    mkdir -p "$SDK/cmdline-tools"
    local tmp
    tmp="$(mktemp -d)"
    curl -fL --retry 3 -o "$tmp/tools.zip" \
        "https://dl.google.com/android/repository/commandlinetools-linux-${CMDLINE_TOOLS_VERSION}_latest.zip"
    unzip -q "$tmp/tools.zip" -d "$tmp"
    rm -rf "$SDK/cmdline-tools/latest"
    mv "$tmp/cmdline-tools" "$SDK/cmdline-tools/latest"
    rm -rf "$tmp"
}

ensure_packages() {
    if [[ -f "$ANDROID_JAR" && -x "$AAPT2" && -x "$D8" ]]; then
        return
    fi

    echo "Installing Android platform $API and build-tools $BUILD_TOOLS..."
    # Accept the SDK licenses non-interactively.
    yes | "$SDKMANAGER" --sdk_root="$SDK" --licenses >/dev/null 2>&1 || true
    "$SDKMANAGER" --sdk_root="$SDK" \
        "platforms;android-$API" "build-tools;$BUILD_TOOLS"
}

ensure_cmdline_tools
ensure_packages

for path in "$ANDROID_JAR" "$AAPT2" "$D8" "$ZIPALIGN" "$APKSIGNER"; do
    if [[ ! -e "$path" ]]; then
        echo "error: expected Android SDK component missing: $path" >&2
        exit 1
    fi
done

echo "Using SDK: $SDK"
echo "Using Java: $(command -v javac)"

rm -rf "$BUILD"
mkdir -p "$BUILD/gen" "$BUILD/classes" "$BUILD/dex"

echo "Compiling resources..."
"$AAPT2" compile --dir "$APP/res" -o "$BUILD/resources.zip"

# Generate R.java from the phone manifest. Both variants share the same
# resources and package, so one R.java is enough.
"$AAPT2" link \
    -o "$BUILD/phone-unsigned.apk" \
    -I "$ANDROID_JAR" \
    --manifest "$APP/AndroidManifest.xml" \
    --java "$BUILD/gen" \
    "$BUILD/resources.zip"

echo "Compiling Java..."
find "$APP/java" "$BUILD/gen" -name '*.java' > "$BUILD/sources.txt"
javac --release 8 -encoding UTF-8 \
    -classpath "$ANDROID_JAR" \
    -d "$BUILD/classes" \
    @"$BUILD/sources.txt"

echo "Dexing..."
mapfile -t CLASSES < <(find "$BUILD/classes" -name '*.class')
"$D8" --release --min-api 24 --lib "$ANDROID_JAR" \
    --output "$BUILD/dex" "${CLASSES[@]}"

KEYSTORE="$ROOT/debug.keystore"
if [[ ! -f "$KEYSTORE" ]]; then
    keytool -genkeypair \
        -keystore "$KEYSTORE" \
        -storetype PKCS12 \
        -storepass android \
        -keypass android \
        -alias androiddebugkey \
        -dname "CN=Android Debug,O=Android,C=US" \
        -keyalg RSA -keysize 2048 -validity 10000 \
        >/dev/null 2>&1
fi

build_variant() {
    local manifest="$1"
    local name="$2"
    local unsigned="$BUILD/$name-unsigned.apk"
    local with_dex="$BUILD/$name-with-dex.apk"
    local aligned="$BUILD/$name-aligned.apk"
    local output="$BUILD/$name.apk"

    echo "Packaging $name..."
    "$AAPT2" link \
        -o "$unsigned" \
        -I "$ANDROID_JAR" \
        --manifest "$manifest" \
        "$BUILD/resources.zip"

    cp "$unsigned" "$with_dex"
    zip -q -j "$with_dex" "$BUILD/dex/classes.dex"
    "$ZIPALIGN" -f 4 "$with_dex" "$aligned"

    "$APKSIGNER" sign \
        --ks "$KEYSTORE" \
        --ks-key-alias androiddebugkey \
        --ks-pass pass:android \
        --key-pass pass:android \
        --out "$output" \
        "$aligned"

    "$APKSIGNER" verify "$output" >/dev/null
    echo "  $output"
    ls -lh "$output" | awk '{print "  " $5}'
}

build_variant "$APP/AndroidManifest.xml" "teleport-viewer-debug"
build_variant "$ROOT/app/src/tv/AndroidManifest.xml" "teleport-viewer-tv-debug"

echo
echo "APKs:"
echo "  $BUILD/teleport-viewer-debug.apk      (phone/tablet)"
echo "  $BUILD/teleport-viewer-tv-debug.apk   (Android TV)"
echo
echo "Install with:"
echo "  adb install -r $BUILD/teleport-viewer-debug.apk"
echo "  adb install -r $BUILD/teleport-viewer-tv-debug.apk"
