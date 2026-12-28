#!/usr/bin/env bash
# Plays drops.py on this runner: drops.sh <once|three times> <part> <plays> <out>.
set -euo pipefail
mkdir -p "$4" "$RUNNER_TEMP/sound"
python3 - "$RUNNER_TEMP/sound/app.wav" <<'SOUND'
import random, sys, wave
with wave.open(sys.argv[1], "wb") as sound:
    sound.setparams((2, 2, 48000, 0, "NONE", ""))
    sound.writeframes(random.Random(1).randbytes(48000 * 4) * 180)
SOUND
export AS_SOUND="$RUNNER_TEMP/sound/app.wav"
export AS_BIN_ours="$RUNNER_TEMP/audiosync-ours"
export AS_BIN_v0_9_4="$RUNNER_TEMP/audiosync-v0.9.4"
export AS_BIN_undone="$RUNNER_TEMP/audiosync-undone"
export AUDIOSYNC_DEBUG=1 SLINT_BACKEND=winit-software DISPLAY=:74
Xvfb :74 -screen 0 1280x800x24 -nolisten tcp > "$4/xvfb.txt" 2>&1 &
sleep 1
pipewire --version
wireplumber --version
dpkg-query -W pipewire wireplumber
python3 .github/drops.py all "$1" "$2" "$3" "$4"
