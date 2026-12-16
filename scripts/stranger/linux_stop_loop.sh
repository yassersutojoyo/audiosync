#!/usr/bin/env bash
# The setup half of .github/workflows/linux-stop-loop.yml: headless PipeWire,
# WirePlumber and its PulseAudio server with three null sinks as the outputs,
# the fake AirPlay receiver in a network namespace, Xvfb, the tray stand-in and
# the accessibility bus, then linux_stop_loop.py.
#
#   scripts/stranger/linux_stop_loop.sh <work folder> <sni_watcher_stub or -> <stranger_rx or -> [linux_stop_loop.py options]
#
# WP_DEBUG, when set, is WirePlumber's log setting; CONTROL_PRIORITY=0 gives
# the control's sink the priorities AudioSync gives its own.
set -euo pipefail
CONTROL_PRIORITY=${CONTROL_PRIORITY:-}
[ "${GITHUB_ACTIONS:-}" = true ] || { echo "$0 moves the default output: CI runners only" >&2; exit 2; }

self=$(realpath "$0")
here=$(dirname "$self")
if [ "${1:-}" != --inside ]; then
  [ $# -ge 3 ] || { echo "usage: $0 <work folder> <sni_watcher_stub or -> <stranger_rx or -> [options]" >&2; exit 2; }
  mkdir -p "$1"
  exec dbus-run-session -- "$self" --inside "$@"
fi
shift
work=$(realpath "$1") stub=$2 rx=$3
shift 3

export XDG_RUNTIME_DIR="$work/xdg-runtime" TMPDIR="$RUNNER_TEMP/stop-loop" XDG_STATE_HOME="$work/state" \
  XDG_CONFIG_HOME="$work/config" XDG_DATA_HOME="$work/data" XDG_CACHE_HOME="$work/cache" DISPLAY=:73 \
  DEBUGINFOD_URLS="${DEBUGINFOD_URLS:-https://debuginfod.ubuntu.com}" \
  SLINT_BACKEND=winit-software
mkdir -p "$XDG_RUNTIME_DIR" "$TMPDIR" "$XDG_STATE_HOME" "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_CACHE_HOME"
chmod 700 "$XDG_RUNTIME_DIR"
# A player that crashes leaves a core, whose stack is written out at the end.
ulimit -c unlimited
echo "$TMPDIR/core.%e.%p" | sudo tee /proc/sys/kernel/core_pattern > /dev/null
pids=()
trap 'kill "${pids[@]}" 2>/dev/null || true' EXIT

Xvfb :73 -screen 0 1280x800x24 -nolisten tcp > "$work/xvfb.out" 2>&1 &
pids+=($!)
pipewire > "$work/pipewire.out" 2>&1 &
pids+=($!)
sleep 1
env ${WP_DEBUG:+WIREPLUMBER_DEBUG="$WP_DEBUG"} wireplumber > "$work/wireplumber.out" 2>&1 &
pids+=($!)
sleep 2
pipewire-pulse > "$work/pipewire-pulse.out" 2>&1 &
pids+=($!)
sleep 1
for name in proof-speakers proof-second proof-headphones control-silent; do
  more=
  # AudioSync's own sink has these.
  [ "$name$CONTROL_PRIORITY" != control-silent0 ] || more='priority.session=0 priority.driver=0'
  pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=$name node.description=\"$name\" media.class=Audio/Sink object.linger=true audio.position=[FL FR] $more }" > /dev/null
done
sleep 1
{ pipewire --version; wireplumber --version; } > "$work/versions.txt" 2>&1 || true
cat "$work/versions.txt"

if [ "$stub" != - ]; then
  "$stub" > "$work/tray-host.out" 2>&1 &
  pids+=($!)
  dbus-send --session --print-reply --dest=org.a11y.Bus /org/a11y/bus org.freedesktop.DBus.Properties.Set \
    string:org.a11y.Status string:IsEnabled variant:boolean:true > /dev/null
fi

receiver=()
if [ "$rx" != - ]; then
  rx=$(realpath "$rx")
  # A namespace of its own: the app never lists a service at this computer's address.
  sudo ip netns add stranger-rx
  sudo ip link add stranger-rx0 type veth peer name stranger-rx1 netns stranger-rx
  sudo ip addr add 198.51.100.1/24 dev stranger-rx0
  sudo ip link set stranger-rx0 up
  sudo ip -n stranger-rx addr add 198.51.100.2/24 dev stranger-rx1
  sudo ip -n stranger-rx link set stranger-rx1 up
  sudo ip -n stranger-rx link set lo up
  receiver=(--receiver "sudo ip netns exec stranger-rx sudo -u $(id -un) -- '$rx' 198.51.100.2 'Stranger Receiver'")
fi

status=0
python3 -I -u "$here/linux_stop_loop.py" --work "$work" "${receiver[@]}" "$@" || status=$?
[ "$rx" = - ] || sudo pkill -f "$rx" || true
shopt -s nullglob
cores=("$TMPDIR"/core.*)
for core in "${cores[@]:0:3}"; do
  name=$(basename "$core")
  program=$(echo "$name" | cut -d. -f2)
  timeout 300 gdb -batch -ex 'set debuginfod enabled on' -ex 'thread apply all bt full' "$(command -v "$program" || command -v pw-cat)" "$core" \
    > "$work/$name.txt" 2>&1 || true
done
exit "$status"
