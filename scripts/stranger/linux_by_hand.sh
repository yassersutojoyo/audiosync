#!/usr/bin/env bash
# The app used by hand in a Linux session of its own, run by
# .github/workflows/by-hand-next.yml: headless PipeWire with six null sinks as
# the speakers, Xvfb on a low screen, a window manager, the stand-in tray host
# and the accessibility bus; linux_by_hand.py then starts the app and uses it
# with a real pointer and real keys (xdotool).
#
#   scripts/stranger/linux_by_hand.sh <audiosync> <sni_watcher_stub> <work folder> [lost_clicks.py|wayland_clicks.py]
#
# With lost_clicks.py named, that script measures instead and starts the window
# managers itself. SESSION_DISPLAY gives a second session a screen of its own.
# wayland_clicks.py measures on Wayland: labwc with no screen, in place of Xvfb.
set -euo pipefail

here=$(dirname "$(realpath "$0")")

if [ "${1:-}" != --inside ]; then
  [ $# -eq 3 ] || [ $# -eq 4 ] || { echo "usage: $0 <audiosync> <sni_watcher_stub> <work folder> [lost_clicks.py|wayland_clicks.py]" >&2; exit 2; }
  mkdir -p "$3/session/run"
  chmod 700 "$3/session/run"
  # Set before the session's bus starts: the accessibility bus keeps its socket there, and two sessions must not share one.
  XDG_RUNTIME_DIR=$(realpath "$3/session/run")
  export XDG_RUNTIME_DIR
  exec dbus-run-session -- "$0" --inside "$@"
fi
app=$(realpath "$2") stub=$(realpath "$3") work=$(realpath "$4") steps=${5:-linux_by_hand.py}

export XDG_RUNTIME_DIR="$work/session/run" TMPDIR="$work/session/tmp" XDG_STATE_HOME="$work/session/state" \
  XDG_CONFIG_HOME="$work/session/config" XDG_DATA_HOME="$work/session/data" XDG_CACHE_HOME="$work/session/cache" DISPLAY="${SESSION_DISPLAY:-:73}"
mkdir -p "$XDG_RUNTIME_DIR" "$TMPDIR" "$XDG_STATE_HOME" "$XDG_CONFIG_HOME" "$XDG_DATA_HOME/audiosync" "$XDG_CACHE_HOME"
chmod 700 "$XDG_RUNTIME_DIR"
pids=()
trap 'kill "${pids[@]}" 2>/dev/null; wait 2>/dev/null || true' EXIT

# A program of the session, its output in a file of its own.
run() {
  "$@" > "$work/session/$(basename "$1").out" 2>&1 &
  pids+=($!)
}
if [ "$steps" = wayland_clicks.py ]; then
  unset DISPLAY
  WLR_BACKENDS=headless WLR_RENDERER=pixman run labwc
  sleep 3
  export WAYLAND_DISPLAY=wayland-0
  wlr-randr --output HEADLESS-1 --custom-mode 1600x1000
else
  run Xvfb "$DISPLAY" -screen 0 1280x660x24 -nolisten tcp
fi
run pipewire
sleep 1
run wireplumber
sleep 2
run pipewire-pulse
sleep 1
i=0
for name in Speakers 'Desk Speaker' Headset Kitchen Bedroom Garden; do
  i=$((i + 1))
  pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=by-hand-$i node.description=\"$name\" media.class=Audio/Sink object.linger=true audio.position=[FL FR] }" > /dev/null
done
sleep 1
pactl set-default-sink by-hand-1
[ "$steps" != linux_by_hand.py ] || run openbox
run "$stub"
sleep 1
dbus-send --session --print-reply --dest=org.a11y.Bus /org/a11y/bus org.freedesktop.DBus.Properties.Set \
  string:org.a11y.Status string:IsEnabled variant:boolean:true > /dev/null || echo "accessibility bus: not switched on"

python3 -I "$here/$steps" "$app" "$work"
