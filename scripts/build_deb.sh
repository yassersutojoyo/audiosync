#!/usr/bin/env bash
# Packs a Linux build of the desktop app into a .deb for the machine it runs on
# (amd64 or arm64), with the same files as the AppImage. Its one maintainer
# script asks a running copy to quit before a removal; dpkg's triggers refresh
# the menu and icon caches.
#
#   scripts/build_deb.sh <audiosync> <THIRD-PARTY-NOTICES.txt> <version> <output>
#
# Libraries come from the system, as for the AppImage; Depends names the ones
# the binary links, then the X11 ones winit loads by name. The package root is
# built next to <output> and removed.
set -euo pipefail

if [ $# -ne 4 ]; then
  echo "usage: $0 <audiosync> <THIRD-PARTY-NOTICES.txt> <version> <output>" >&2
  exit 2
fi
binary=$1 notices=$2 version=$3 output=$4
repo=$(cd "$(dirname "$0")/.." && pwd)
linux="$repo/desktop/linux"
id=io.github.yassersutojoyo.audiosync
root="${output%.deb}.debroot"

rm -rf "$root"
mkdir -p "$root/DEBIAN" "$root/usr/bin" "$root/usr/share/applications" \
  "$root/usr/share/icons/hicolor/256x256/apps" "$root/usr/share/metainfo" \
  "$root/usr/share/doc/audiosync"
install -m 755 "$linux/before-removal.sh" "$root/DEBIAN/prerm"
install -m 755 "$binary" "$root/usr/bin/audiosync"
install -m 644 "$linux/$id.desktop" "$root/usr/share/applications/$id.desktop"
install -m 644 "$linux/$id.metainfo.xml" "$root/usr/share/metainfo/$id.metainfo.xml"
install -m 644 "$repo/desktop/res/audiosync-256.png" "$root/usr/share/icons/hicolor/256x256/apps/$id.png"
install -m 644 "$notices" "$root/usr/share/doc/audiosync/THIRD-PARTY-NOTICES.txt"
{
  echo "Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/"
  echo "Upstream-Name: AudioSync"
  echo "Source: https://github.com/yassersutojoyo/audiosync"
  echo
  echo "Files: *"
  echo "Copyright: yassersutojoyo"
  echo "License: GPL-3.0-only"
  echo " AudioSync's own code is GPL-3.0-or-later; it compiles in Slint under GPL-3.0-only,"
  echo " so this binary as a whole is GPL-3.0-only."
  echo " The full text is in /usr/share/common-licenses/GPL-3. Third-party code"
  echo " compiled into audiosync is listed in THIRD-PARTY-NOTICES.txt here."
} > "$root/usr/share/doc/audiosync/copyright"
chmod 644 "$root/usr/share/doc/audiosync/copyright"

cat > "$root/DEBIAN/control" <<EOF
Package: audiosync
Version: $version
Architecture: $(dpkg --print-architecture)
Maintainer: yassersutojoyo <https://github.com/yassersutojoyo/audiosync/issues>
Installed-Size: $(du -sk --exclude=DEBIAN "$root" | cut -f1)
Depends: libc6 (>= 2.39), libfontconfig1, libssl3t64 | libssl3, libpipewire-0.3-0t64 | libpipewire-0.3-0, libx11-xcb1, libxcursor1, libxi6, libxkbcommon-x11-0, libxrandr2
Recommends: pipewire, wireplumber, libnotify-bin
Section: sound
Priority: optional
Homepage: https://github.com/yassersutojoyo/audiosync
Description: Play your computer's sound on speakers
 AudioSync plays this computer's sound on AirPlay and Google Cast speakers
 and on the outputs connected to it at the same time, with a delay for each
 speaker to line them up.
EOF

# The same commit builds the same .deb: every time stamp is the commit's,
# which dpkg-deb also takes for the archive members, and it sorts the files.
SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git -C "$repo" log -1 --format=%ct)}
export SOURCE_DATE_EPOCH
find "$root" -exec touch --no-dereference --date="@$SOURCE_DATE_EPOCH" {} +
dpkg-deb --root-owner-group -Zxz --build "$root" "$output"
rm -rf "$root"
(cd "$(dirname "$output")" && sha256sum "$(basename "$output")" > "$(basename "$output").sha256")
echo "Wrote $output"
