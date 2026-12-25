#!/usr/bin/env bash
# Runner-only, started by power_loss_linux.py: PipeWire and WirePlumber in the
# distribution's own container, a virtual output with music on it, WirePlumber's
# state folder on the file system the measurement copies.
set -euo pipefail
if [ "${1:-}" != inside ]; then
  if command -v apt-get > /dev/null; then
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -q > /dev/null
    apt-get install -y --no-install-recommends pipewire pipewire-bin wireplumber dbus dbus-user-session \
      dbus-bin python3 procps strace libfontconfig1 libssl3t64 libasound2t64 > /dev/null
  else
    dnf install -y -q --setopt=install_weak_deps=False pipewire pipewire-utils wireplumber dbus-daemon \
      python3 procps-ng strace fontconfig openssl-libs alsa-lib > /dev/null
  fi
  exec dbus-run-session -- bash "$0" inside
fi

XDG_RUNTIME_DIR=$(mktemp -d)
export XDG_RUNTIME_DIR XDG_STATE_HOME=/cut/state
mkdir -p "$XDG_STATE_HOME"
pipewire > /work/pipewire.log 2>&1 < /dev/null &
sleep 1
wireplumber > /work/wireplumber.log 2>&1 < /dev/null &
wireplumber=$!
sleep 3
for sink in a b; do
  pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=as-$sink node.description=\"AudioSync $sink\" media.class=Audio/Sink object.linger=true audio.position=[FL FR] }" < /dev/null
done
sleep 1
wireplumber --version | tail -1
wpctl status
wpctl set-default "$(wpctl status | sed -n 's/^[^0-9]* \([0-9]*\)\. AudioSync a .*/\1/p' | sed -n 1p)"
python3 -c "
import math, struct, sys, wave
with wave.open(sys.argv[1], 'wb') as f:
    f.setnchannels(2); f.setsampwidth(2); f.setframerate(48000)
    second = b''.join(struct.pack('<hh', s, s) for s in (int(8000 * math.sin(2 * math.pi * 440 * n / 48000)) for n in range(48000)))
    f.writeframes(second * 300)
" /tmp/music.wav
(while pw-play /tmp/music.wav; do :; done) > /dev/null 2>&1 < /dev/null &
sleep 2
timeout 240 strace -f -tt -e trace=fsync,fdatasync,sync,syncfs,rename,renameat,renameat2 \
  -p "$wireplumber" -o /work/wireplumber.strace < /dev/null &
echo "READY $(id -un)"
while read -r order amount; do
  if [ "$order" = raise ]; then
    wpctl set-volume @DEFAULT_AUDIO_SINK@ "$amount"
    echo "RAISED $(wpctl get-volume @DEFAULT_AUDIO_SINK@)"
    continue
  fi
  # The test's first write comes right after its OUTPUT line.
  { bin/desktop-tests --ignored --nocapture --test-threads=1 "$TEST" < /dev/null 2>&1 || true; } |
    while IFS= read -r line; do
      now=$EPOCHREALTIME
      echo "$line"
      case "$line" in
        *"OUTPUT "*)
          echo "WROTE $now"
          sleep 2
          pkill -KILL -x desktop-tests
          echo "LOWERED $(wpctl get-volume @DEFAULT_AUDIO_SINK@)"
          ;;
      esac
    done
done
