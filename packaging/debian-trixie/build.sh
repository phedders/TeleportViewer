#!/usr/bin/env bash
#
# Build the Debian package inside a Debian 13 (trixie) container.
# Invoked by `make deb-trixie`; the source tree is mounted read-only at /src
# and the output directory at /out.
#
set -euo pipefail

cd /src

VERSION="$(cat VERSION.txt)"
PKG="teleport-viewer"
ARCH="$(dpkg --print-architecture)"
RELEASE="1"
GLIBC_VERSION="$(ldd --version 2>&1 | awk 'NR == 1 { print $NF }')"
STAGE="/tmp/${PKG}-pkgroot"

rm -rf "$STAGE"
mkdir -p "$STAGE/DEBIAN"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-/tmp/target}"

echo "Building ${PKG} ${VERSION} for ${ARCH} against glibc ${GLIBC_VERSION}..."
cargo build --release --locked

install -Dm755 "$CARGO_TARGET_DIR/release/$PKG" "$STAGE/usr/bin/$PKG"
install -Dm644 packaging/"$PKG".desktop \
    "$STAGE/usr/share/applications/$PKG.desktop"
install -Dm644 packaging/"$PKG".png \
    "$STAGE/usr/share/icons/hicolor/256x256/apps/$PKG.png"
install -Dm644 packaging/"$PKG".1 \
    "$STAGE/usr/share/man/man1/$PKG.1"
install -Dm644 README.md "$STAGE/usr/share/doc/$PKG/README.md"
install -Dm644 docs/protocol.md "$STAGE/usr/share/doc/$PKG/protocol.md"
install -Dm644 LICENSE "$STAGE/usr/share/doc/$PKG/LICENSE"

find "$STAGE" -type d -exec chmod 755 {} +
size="$(du -sk "$STAGE/usr" | cut -f1)"

sed -e "s/@VERSION@/${VERSION}/g" \
    -e "s/@RELEASE@/${RELEASE}/g" \
    -e "s/@ARCH@/${ARCH}/g" \
    -e "s/@GLIBC@/${GLIBC_VERSION}/g" \
    -e "s/@SIZE@/${size}/g" \
    packaging/deb/control.in > "$STAGE/DEBIAN/control"

(cd "$STAGE" && find usr -type f -print0 | sort -z | xargs -0 md5sum > DEBIAN/md5sums)

mkdir -p /out
OUTPUT="/out/${PKG}_${VERSION}-${RELEASE}_${ARCH}.deb"
dpkg-deb --root-owner-group -Zxz --build "$STAGE" "$OUTPUT"

echo "Built $OUTPUT"
