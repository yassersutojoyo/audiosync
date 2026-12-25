#!/usr/bin/env bash
# Runner-only: PipeWire with WirePlumber on the sound card the kernel has,
# music on it, and the desktop test that times how long a volume AudioSync
# writes takes to show.
#
#   dbus-run-session -- scripts/stranger/linux_write_times.sh <desktop test binary> <folder>
set -euo pipefail
tests=$(realpath "$1")
mkdir -p "$2"
work=$(realpath "$2")
XDG_RUNTIME_DIR=$(mktemp -d)
XDG_STATE_HOME=$(mktemp -d)
export XDG_RUNTIME_DIR XDG_STATE_HOME
trap 'kill $(jobs -p) 2> /dev/null || true' EXIT

pipewire > "$work/pipewire.log" 2>&1 &
sleep 1
wireplumber > "$work/wireplumber.log" 2>&1 &
sleep 5
pipewire --version | tail -1
wireplumber --version | tail -1
wpctl status
output=$(wpctl inspect @DEFAULT_AUDIO_SINK@ || true)
echo "$output"
case "$output" in *alsa_output*) ;; *) echo "UNTESTED: PipeWire made no output of the card"; exit 1 ;; esac
timeout 5 pw-metadata 0 || true
wpctl set-default "$(echo "$output" | sed -n '1s/^id \([0-9]*\),.*/\1/p')"
sleep 1
timeout 5 pw-metadata 0 || true
amixer -c 0 sget Master || true

python3 -c "
import math, struct, sys, wave
with wave.open(sys.argv[1], 'wb') as f:
    f.setnchannels(2); f.setsampwidth(2); f.setframerate(48000)
    second = b''.join(struct.pack('<hh', s, s) for s in (int(8000 * math.sin(2 * math.pi * 440 * n / 48000)) for n in range(48000)))
    f.writeframes(second * 300)
" "$work/music.wav"
pw-play "$work/music.wav" &
sleep 2
pw-link -l
WRITE_TIMES_OUT="$work/writes.csv" "$tests" --ignored --nocapture --test-threads=1 how_long_a_written_volume_takes_to_show 2>&1 | tee "$work/result.txt"
pw-link -l | grep -A1 pw-play || echo 'the music had stopped'
wpctl get-volume @DEFAULT_AUDIO_SINK@
amixer -c 0 sget Master || true
rm "$work/music.wav"
