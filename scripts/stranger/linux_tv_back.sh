#!/usr/bin/env bash
# The Linux half of .github/workflows/tv-back-proof.yml: headless PipeWire,
# WirePlumber and its PulseAudio server with a null sink as the computer's
# sound, Xvfb, and a bridge this computer is on with the fake TV and the fake
# AirPlay speaker behind it, each in a network namespace of its own, so the
# TV's link can end while the computer's stays up; then tv_back_proof.py on
# the installed audiosync.
#
#   scripts/stranger/linux_tv_back.sh <work folder> <heard_cast> <stranger_rx> [options of tv_back_proof.py]
set -euo pipefail
[ "${GITHUB_ACTIONS:-}" = true ] || { echo "$0 makes networks and changes the default output: CI runners only" >&2; exit 2; }

self=$(realpath "$0")
here=$(dirname "$self")
if [ "${1:-}" != --inside ]; then
  [ $# -ge 3 ] || { echo "usage: $0 <work folder> <heard_cast> <stranger_rx> [options]" >&2; exit 2; }
  mkdir -p "$1"
  exec dbus-run-session -- "$self" --inside "$@"
fi
shift
work=$(realpath "$1") tv=$(realpath "$2") rx=$(realpath "$3")
shift 3

export XDG_RUNTIME_DIR="$work/xdg-runtime" TMPDIR="$RUNNER_TEMP/tv-back" XDG_STATE_HOME="$work/state" \
  XDG_CONFIG_HOME="$work/config" XDG_DATA_HOME="$work/data" XDG_CACHE_HOME="$work/cache" DISPLAY=:73 \
  SLINT_BACKEND=winit-software
mkdir -p "$XDG_RUNTIME_DIR" "$TMPDIR" "$XDG_STATE_HOME" "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_CACHE_HOME"
chmod 700 "$XDG_RUNTIME_DIR"
pids=()
trap 'kill "${pids[@]}" 2>/dev/null || true' EXIT

Xvfb :73 -screen 0 1280x800x24 -nolisten tcp > "$work/xvfb.out" 2>&1 &
pids+=($!)
pipewire > "$work/pipewire.out" 2>&1 &
pids+=($!)
sleep 1
wireplumber > "$work/wireplumber.out" 2>&1 &
pids+=($!)
sleep 2
pipewire-pulse > "$work/pipewire-pulse.out" 2>&1 &
pids+=($!)
sleep 1
timeout 20 pw-cli create-node adapter '{ factory.name=support.null-audio-sink node.name=rig-computer node.description="Rig Computer" media.class=Audio/Sink object.linger=true monitor.channel-volumes=true audio.position=[FL FR] }' > /dev/null
sleep 1

sudo ip link add rig0 type bridge mcast_snooping 0
sudo ip addr add 198.51.100.1/24 dev rig0
sudo ip link set rig0 up
last=11
for name in rig-tv rig-speaker; do
  sudo ip netns add "$name"
  sudo ip link add "v-$name" type veth peer name eth0 netns "$name"
  sudo ip link set "v-$name" master rig0 up
  sudo ip -n "$name" link set lo up
  sudo ip -n "$name" addr add "198.51.100.$last/24" dev eth0
  sudo ip -n "$name" link set eth0 up
  last=$((last + 1))
done

me=$(id -un)
python3 -I -u "$here/tv_back_proof.py" --a rig-computer --app "$(command -v audiosync)" --work "$work" \
  --tv "sudo ip netns exec rig-tv sudo -u $me -- '$tv' 198.51.100.11" --tv-address 198.51.100.11 \
  --receiver "sudo ip netns exec rig-speaker sudo -u $me -- '$rx' 198.51.100.12 'Stranger Receiver'" "$@"
