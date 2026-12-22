#!/bin/bash
# Checks that the .deb and the .rpm name the libraries the app loads while it
# runs. winit opens the X11 ones by name (dlopen), so neither the linker's list
# nor a build shows one that is missing. The workflows install them by hand
# next to the packages, which hides it there too. A Recommends counts: apt and
# dnf install those by default. The app also needs PipeWire's daemon and session
# manager to run, so both packages recommend them.
# Usage: Tests/linuxdepstest.sh (run by Tests/run-tests.sh).
set -o errexit -o nounset -o pipefail
cd "$(dirname "$0")/.."
failures=0

names() {   # names <script> <tag pattern> <library's package>
  if grep -E "^($2):" "$1" | grep -qE "[ ,]$3([ ,(]|\$)"; then
    echo "  PASS  $1 names $3"
  else
    echo "  FAIL  $1 doesn't name $3"
    failures=$((failures + 1))
  fi
}

# The lists .github/workflows/linux.yml (Ubuntu) and stranger.yml (Fedora) install.
for library in libx11-xcb1 libxcursor1 libxkbcommon-x11-0 libxi6 libxrandr2; do
  names scripts/build_deb.sh 'Depends|Recommends' "$library"
done
for library in libX11-xcb libXcursor libxkbcommon-x11 libXi libXrandr; do
  names scripts/build_rpm.sh 'Requires|Recommends' "$library"
done
for service in pipewire wireplumber; do
  names scripts/build_deb.sh Recommends "$service"
  names scripts/build_rpm.sh Recommends "$service"
done

[ "$failures" = 0 ] || { echo "FAILED: $failures"; exit 1; }
echo "PASSED"
