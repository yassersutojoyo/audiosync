#!/usr/bin/env bash
# The Linux half of .github/workflows/system-volume-proof.yml: headless
# PipeWire, WirePlumber and its PulseAudio server with three null sinks as the
# outputs, whose monitors carry the sink's own volume so a recording is what
# the speaker plays, the fake AirPlay receiver in a network namespace as
# linux_receiver.sh has it, Xvfb, the tray stand-in and the accessibility bus,
# then system_volume_proof.py on the installed audiosync.
#
#   scripts/stranger/linux_system_volume.sh <work folder> <sni_watcher_stub> <stranger_rx> [--new-rules] [--rows ...]
set -euo pipefail
[ "${GITHUB_ACTIONS:-}" = true ] || { echo "$0 changes volumes and the default output: CI runners only" >&2; exit 2; }

self=$(realpath "$0")
here=$(dirname "$self")
if [ "${1:-}" != --inside ]; then
  [ $# -ge 3 ] || { echo "usage: $0 <work folder> <sni_watcher_stub> <stranger_rx> [options]" >&2; exit 2; }
  mkdir -p "$1"
  exec dbus-run-session -- "$self" --inside "$@"
fi
shift
work=$(realpath "$1") stub=$2 rx=$(realpath "$3")
shift 3

export XDG_RUNTIME_DIR="$work/xdg-runtime" TMPDIR="$RUNNER_TEMP/system-volume" XDG_STATE_HOME="$work/state" \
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
for name in speakers second headphones; do
  pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=proof-$name node.description=\"Proof $name\" media.class=Audio/Sink object.linger=true monitor.channel-volumes=true audio.position=[FL FR] }" > /dev/null
done
sleep 1

"$stub" > "$work/tray-host.out" 2>&1 &
pids+=($!)
dbus-send --session --print-reply --dest=org.a11y.Bus /org/a11y/bus org.freedesktop.DBus.Properties.Set \
  string:org.a11y.Status string:IsEnabled variant:boolean:true > /dev/null

# A namespace of its own: the app never lists a service at this computer's address.
sudo ip netns add stranger-rx
sudo ip link add stranger-rx0 type veth peer name stranger-rx1 netns stranger-rx
sudo ip addr add 198.51.100.1/24 dev stranger-rx0
sudo ip link set stranger-rx0 up
sudo ip -n stranger-rx addr add 198.51.100.2/24 dev stranger-rx1
sudo ip -n stranger-rx link set stranger-rx1 up
sudo ip -n stranger-rx link set lo up

status=0
python3 -I -u "$here/system_volume_proof.py" --a proof-speakers --b proof-second --c proof-headphones \
  --app "$(command -v audiosync)" --work "$work" \
  --receiver "sudo ip netns exec stranger-rx sudo -u $(id -un) -- '$rx' 198.51.100.2 'Stranger Receiver'" "$@" || status=$?
sudo pkill -f "$rx" || true
exit "$status"
