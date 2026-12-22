#!/usr/bin/env bash
# The session for scripts/stranger/network_proof.py: a session bus, headless
# PipeWire, WirePlumber and its PulseAudio server with a null sink as the
# default output (the computer's sound), and Xvfb, around the installed
# audiosync.
#
#   scripts/stranger/linux_network.sh <work folder> <heard_cast> <heard_rx> [--report-only] [<row>...]
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)

if [ "${1:-}" != --inside ]; then
  [ $# -ge 3 ] || { echo "usage: $0 <work folder> <heard_cast> <heard_rx> [--report-only] [<row>...]" >&2; exit 2; }
  mkdir -p "$1"
  exec dbus-run-session -- bash "$0" --inside "$@"
fi
shift
work=$(realpath "$1")
shift

export XDG_RUNTIME_DIR="$work/xdg-runtime" DISPLAY=:73
mkdir -p "$XDG_RUNTIME_DIR"
chmod 700 "$XDG_RUNTIME_DIR"
pids=()
trap 'kill "${pids[@]}" 2>/dev/null; wait 2>/dev/null || true' EXIT

Xvfb :73 -screen 0 1280x800x24 -nolisten tcp > "$work/xvfb.log" 2>&1 &
pids+=($!)
pipewire > "$work/pipewire.log" 2>&1 &
pids+=($!)
sleep 1
wireplumber > "$work/wireplumber.log" 2>&1 &
pids+=($!)
sleep 2
pipewire-pulse > "$work/pipewire-pulse.log" 2>&1 &
pids+=($!)
sleep 1
pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=rig-computer node.description=\"Rig Computer\" media.class=Audio/Sink object.linger=true audio.position=[FL FR] }" > /dev/null
sleep 1
pactl set-default-sink rig-computer

python3 -I "$here/network_proof.py" "$work" "$@"
