#!/bin/bash
# Checks what the AppImage's entry point, desktop/linux/AppRun, tells the user
# on a system the program can't load on: started from a file manager or the app
# menu, its terminal output goes nowhere, so a desktop notification has to say
# why. A fake ldd and program answer as the loader does, and a fake notify-send
# keeps what it was given.
# Usage: Tests/appruntest.sh (run by Tests/run-tests.sh).
set -o errexit -o nounset -o pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d "${TMPDIR:-/tmp}/audiosync-apprun-test-XXXXXX")
trap 'rm -rf "$tmp"' EXIT
failures=0
mkdir -p "$tmp/bin" "$tmp/appdir/usr/bin"
cat > "$tmp/bin/ldd" <<'END'
#!/bin/sh
case $LOADER in *'=>'*) echo "	$LOADER" ;; *) echo "$LOADER" >&2; exit 1 ;; esac
END
printf '#!/bin/sh\necho "glibc 2.35"\n' > "$tmp/bin/getconf"
cat > "$tmp/bin/notify-send" <<'END'
#!/bin/sh
echo "$*" > "$NOTIFIED"
END
cat > "$tmp/appdir/usr/bin/audiosync" <<'END'
#!/bin/sh
echo "$LOADER" >&2
exit 127
END
chmod +x "$tmp/bin"/* "$tmp/appdir/usr/bin/audiosync"

tells() {   # tells <name> <the loader's line> <what the notification must name>
  rm -f "$tmp/notified"
  LOADER=$2 NOTIFIED=$tmp/notified APPDIR=$tmp/appdir PATH="$tmp/bin:$PATH" \
    sh desktop/linux/AppRun > /dev/null 2>&1 || true
  if grep -qi "$3" "$tmp/notified" 2>/dev/null; then
    echo "  PASS  $1"
  else
    echo "  FAIL  $1: notified '$(cat "$tmp/notified" 2>/dev/null)'"
    failures=$((failures + 1))
  fi
}

tells "without libpipewire, names PipeWire" "libpipewire-0.3.so.0 => not found" pipewire
tells "on glibc 2.35, names glibc" \
  "audiosync: /lib/x86_64-linux-gnu/libc.so.6: version \`GLIBC_2.39' not found (required by audiosync)" glibc
tells "without OpenSSL 3, names OpenSSL" "libssl.so.3 => not found" 'openssl\|libssl'

[ "$failures" = 0 ] || { echo "FAILED: $failures"; exit 1; }
echo "PASSED"
