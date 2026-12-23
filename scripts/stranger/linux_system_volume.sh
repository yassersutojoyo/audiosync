#!/usr/bin/env bash
# The Linux half of .github/workflows/system-volume-proof.yml: headless
# PipeWire, WirePlumber and its PulseAudio server with three null sinks as the
# outputs, whose monitors carry the sink's own volume so a recording is what
# the speaker plays (the default-change row uses three with a real card's
# monitors, before the volume, since AudioSync captures one there), the fake
# AirPlay receiver in a network namespace as linux_receiver.sh has it, Xvfb, the tray stand-in and the accessibility bus,
# then system_volume_proof.py on the installed audiosync.
#
#   scripts/stranger/linux_system_volume.sh <work folder> <sni_watcher_stub> <stranger_rx> [rows, 6,1,4,5] [--new-rules]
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
rows=${4:-6,1,4,5}
shift 3
[ $# -eq 0 ] || shift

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
# The rows that pull the headphones out need a computer's own speaker and headphones: AudioSync counts an output with no
# device behind it as virtual and never leaves the computer on one.
declare -A own=()
if [[ "$rows" == *pulled* ]]; then
  own=([proof-speakers]='device.id=9001 device.form-factor=internal' [proof-headphones]='device.id=9004 device.form-factor=headphone')
  # A sound card's priority on the speaker, less on the headphones: they are in use only for being picked.
  if [ -n "${PROOF:-}" ]; then
    own[proof-speakers]+=' priority.session=1000 priority.driver=1000' own[proof-headphones]+=' priority.session=900 priority.driver=900'
  fi
  export REAL_HEADPHONES=${own[proof-headphones]} REAL_SPEAKERS=${own[proof-speakers]}
fi
for name in speakers second headphones; do
  for kind in proof:true plain:false; do
    timeout 20 pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=${kind%:*}-$name node.description=\"${kind%:*} $name\" media.class=Audio/Sink object.linger=true monitor.channel-volumes=${kind#*:} ${own[${kind%:*}-$name]:-} audio.position=[FL FR] }" > /dev/null
  done
done
# The microphone of row 12's call app.
timeout 20 pw-cli create-node adapter '{ factory.name=support.null-audio-sink node.name=proof-mic media.class=Audio/Source/Virtual object.linger=true audio.position=[MONO] }' > /dev/null
sleep 1
timeout 20 pactl set-default-source proof-mic
# Row 12f's filters, in the configuration folder of PipeWire's own filter service.
mkdir -p "$XDG_CONFIG_HOME/pipewire/filter-chain.conf.d"
cat > "$XDG_CONFIG_HOME/pipewire/filter-chain.conf.d/proof.conf" <<'EOF'
context.modules = [
  { name = libpipewire-module-filter-chain
    args = {
      node.description = "Filtered microphone"
      media.name = "Filtered microphone"
      filter.graph = { nodes = [ { type = builtin name = noise label = bq_highpass control = { "Freq" = 100.0 "Q" = 0.7 } } ] }
      audio.position = [ MONO ]
      capture.props = { node.name = "proof-filter-input" target.object = "proof-mic" }
      playback.props = { node.name = "proof-filtered-mic" media.class = Audio/Source }
    }
  }
  { name = libpipewire-module-filter-chain
    args = {
      node.description = "Equalizer"
      media.name = "Equalizer"
      filter.graph = { nodes = [ { type = builtin name = bass label = bq_peaking control = { "Freq" = 60.0 "Q" = 1.0 "Gain" = 3.0 } } ] }
      audio.channels = 2
      audio.position = [ FL FR ]
      capture.props = { node.name = "proof-eq" media.class = Audio/Sink }
      playback.props = { node.name = "proof-eq-output" target.object = "proof-speakers" }
    }
  }
]
EOF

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

# One process per row, so one that hangs costs its own row only.
status=0
for row in ${rows//,/ }; do
  kind=proof monitor=()
  [[ "$row" != 4* ]] || { kind=plain monitor=(--monitor-before-volume); }
  second=$kind-second
  # The counted calls have the receiver as their second speaker, as on Windows.
  [[ "$row" != 12-linux* && "$row" != *pulled* ]] || second=
  if [ "$row" = 12f ] || [ "$row" = 12h ] || [ "$row" = 12q ]; then
    pipewire -c filter-chain.conf > "$work/filters.out" 2>&1 &
    pids+=($!)
    for _ in $(seq 20); do
      names=$(timeout 20 pactl list short sinks; timeout 20 pactl list short sources)
      [[ "$names" != *proof-eq* || "$names" != *proof-filtered-mic* ]] || break
      sleep 1
    done
    # On failure the row itself says what is missing.
    timeout 20 pactl set-default-source proof-filtered-mic || true
  fi
  timeout -k 10 "${ROW_SECONDS:-900}" python3 -I -u "$here/${PROOF:-system_volume_proof.py}" --a "$kind-speakers" --b "$second" \
    --c "$kind-headphones" --app "$(command -v audiosync)" --work "$work" --rows "$row" "${monitor[@]}" \
    --receiver "sudo ip netns exec stranger-rx sudo -u $(id -un) -- '$rx' 198.51.100.2 'Stranger Receiver'" "$@" || status=1
  sudo pkill -f "$rx" || true
  # The player outlives its row and would play into the next one.
  pkill -x 'pw-play|mpv' || true
done
exit "$status"
