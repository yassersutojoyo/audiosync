#!/bin/bash
# Builds the vendored mediaremote-adapter (vendor/mediaremote-adapter, BSD-3-Clause)
# as a universal framework for Apple silicon and Intel Macs:
#
#   scripts/build_mediaremote_adapter.sh OUT_DIR   ->   OUT_DIR/MediaRemoteAdapter.framework
#
# The app doesn't link it: /usr/bin/perl, which macOS lets read the Now Playing
# center, loads it through the adapter's script (Contents/Resources/mediaremote-adapter.pl).
# Built with clang alone, the way the adapter's own CMakeLists.txt at ca788dc builds it,
# so the Mac needs no CMake. build.sh signs it with the app.
set -euo pipefail

[ $# -eq 1 ] || { echo "usage: $0 OUT_DIR" >&2; exit 2; }
ROOT=$(cd "$(dirname "$0")/.." && pwd)
SRC="$ROOT/vendor/mediaremote-adapter"
NAME=MediaRemoteAdapter
mkdir -p "$1"
fw="$(cd "$1" && pwd)/$NAME.framework"
version="$fw/Versions/A"

rm -rf -- "$fw"
mkdir -p "$version/Resources"
sources=()
for dir in adapter private utility; do
  for m in "$SRC/src/$dir"/*.m; do sources+=("$m"); done
done
xcrun clang -dynamiclib -arch arm64 -arch x86_64 -fobjc-arc -fvisibility=default -O2 \
  -I "$SRC/include" -I "$SRC/src" "${sources[@]}" \
  -framework Foundation -framework AppKit -framework UniformTypeIdentifiers \
  -install_name "@rpath/$NAME.framework/Versions/A/$NAME" -o "$version/$NAME"
cat > "$version/Resources/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key><string>$NAME</string>
  <key>CFBundleIdentifier</key><string>io.github.yassersutojoyo.audiosync.$NAME</string>
  <key>CFBundleName</key><string>$NAME</string>
  <key>CFBundlePackageType</key><string>FMWK</string>
  <key>CFBundleShortVersionString</key><string>0.1</string>
  <key>CFBundleVersion</key><string>0.1.0</string>
</dict>
</plist>
EOF
ln -s A "$fw/Versions/Current"
ln -s "Versions/Current/$NAME" "$fw/$NAME"
ln -s Versions/Current/Resources "$fw/Resources"
