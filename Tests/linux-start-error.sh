#!/usr/bin/env bash
# The Linux start error test, run by .github/workflows/linux.yml: the AppImage
# started as the app menu starts it, on a system where PipeWire doesn't run.
# Nobody sees its terminal output there, so a desktop notification must name
# PipeWire. A fake notify-send keeps what it was given.
#
#   Tests/linux-start-error.sh <AppImage> [work folder]
#
# The AppImage must have the PipeWire backend, as the release has. Needs Xvfb.
set -euo pipefail
if [ $# -lt 1 ]; then
  echo "usage: $0 <AppImage> [work folder]" >&2
  exit 2
fi
appimage=$(realpath "$1")
work=$(realpath -m "${2:-.build/start-error}")
rm -rf "$work"
mkdir -p "$work"/{bin,run,tmp,state,config,data,cache}
chmod 700 "$work/run"
cat > "$work/bin/notify-send" <<EOF
#!/bin/sh
echo "\$*" >> "$work/notified"
EOF
chmod +x "$work/bin/notify-send"

Xvfb :72 -screen 0 1280x800x24 -nolisten tcp > "$work/xvfb.out" 2>&1 &
xvfb_pid=$!
trap 'kill "$xvfb_pid" 2>/dev/null || true' EXIT
sleep 1

# An empty runtime folder has no PipeWire socket.
code=0
env PATH="$work/bin:$PATH" DISPLAY=:72 SLINT_BACKEND=winit-software APPIMAGE_EXTRACT_AND_RUN=1 \
  XDG_RUNTIME_DIR="$work/run" TMPDIR="$work/tmp" XDG_STATE_HOME="$work/state" \
  XDG_CONFIG_HOME="$work/config" XDG_DATA_HOME="$work/data" XDG_CACHE_HOME="$work/cache" \
  timeout 60 "$appimage" > "$work/app.out" 2>&1 || code=$?
cat "$work/app.out"
echo "exit code $code; notified: $(cat "$work/notified" 2>/dev/null || echo nothing)"
if [ "$code" = 0 ] || [ "$code" = 124 ]; then
  echo "the app didn't stop without PipeWire" >&2
  exit 1
fi
grep -q PipeWire "$work/notified" || { echo "no notification names PipeWire" >&2; exit 1; }
