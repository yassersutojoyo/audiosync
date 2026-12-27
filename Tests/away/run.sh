#!/bin/bash
# Launches the built app with one speaker saved as on that never appears, lets
# a second, marked one appear and refuse, and prints what the session, the
# capture tap and the computer's own sound do (AwayProbe.swift, tool.swift).
# It judges no answer, but fails when
# the app ends by itself or a scene leaves a gap in the table. Only for a throwaway CI Mac: it changes the default
# output, the app's saved settings, a route and the packet filter.
# Usage, by absolute path: run.sh <app executable> <tool executable> <log folder>
set -o nounset -o pipefail
[ "${GITHUB_ACTIONS:-}" = true ] || { echo "only on a CI runner" >&2; exit 2; }
APP=$1 TOOL=$2 LOGS=$3
HERE=${0%/*}
DOMAIN=io.github.yassersutojoyo.audiosync
HEAR=BlackHole2ch_UID
LOCAL=BlackHole16ch_UID
AWAY=native:0A0A0A0A0A0A
REFUSER=AABBCCDDEEFF
PEER=192.0.2.2
PORT=5005
mkdir -p "$LOGS"

"$TOOL" default "$HEAR"

# Discovery passes over this Mac's own addresses, so the receiver gets one
# that only a route and a redirect lead back here.
sudo ifconfig lo0 alias 192.0.2.1 255.255.255.0   # puts the receiver's address on this Mac's own link
sudo route -n add -host "$PEER" 127.0.0.1
echo "rdr pass on lo0 inet proto tcp from any to $PEER port $PORT -> 127.0.0.1 port $PORT" | sudo pfctl -ef - 2>&1 | tail -3

python3 - "$LOGS/tone.wav" <<'PY'
import array, math, sys, wave
out = wave.open(sys.argv[1], "wb")
out.setnchannels(1); out.setsampwidth(2); out.setframerate(8000)
second = array.array("h", (int(9000 * math.sin(2 * math.pi * 440 * n / 8000)) for n in range(8000))).tobytes()
for _ in range(3000):
    out.writeframes(second)
out.close()
PY
afplay "$LOGS/tone.wav" & TONE=$!
"$TOOL" meter "$HEAR" > "$LOGS/meter.log" 2>&1 & METER=$!
for _ in {1..30}; do grep -q HEARD "$LOGS/meter.log" && break; sleep 1; done
echo "== the computer's own sound before any scene"
sed -n '1,5p' "$LOGS/meter.log"
grep -q HEARD "$LOGS/meter.log" || { echo "the computer's own sound was never heard" >&2; exit 1; }
failed=0

scene() {   # scene <name> <away|none> <password|refuse|hog> <seconds of session before Stop>
  local name=$1 away=$2 kind=$3 hold=$4 stand="" marked app began guard pid code
  local helpers=()
  echo; echo "======== $name"
  : > "$LOGS/receiver.log"
  defaults delete "$DOMAIN" > /dev/null 2>&1
  defaults write "$DOMAIN" permissionsUsedBefore -bool true
  if [ "$away" = away ]; then defaults write "$DOMAIN" enabledAirPlayIds -array "$AWAY"; fi
  marked="ap:native:$REFUSER"
  if [ "$kind" = hog ]; then
    marked="lc:$LOCAL"
    "$TOOL" hog "$LOCAL" > "$LOGS/hog.log" 2>&1 & helpers+=($!)
    sleep 2
    sed -n '1,3p' "$LOGS/hog.log"
  fi
  if [ "$kind" = password ]; then stand=password; fi
  defaults write "$DOMAIN" autoConnectSpeakers -array "$marked"
  began=$(wc -l < "$LOGS/meter.log")
  AUDIOSYNC_DEBUG=1 AWAY_SCENE="$name" AWAY_HOLD=$hold AWAY_STAND_IN=$stand AWAY_REFUSER=$REFUSER \
    "$APP" > "$LOGS/app.log" 2>&1 & app=$!
  if [ "$kind" != hog ]; then
    python3 -u "$HERE/receiver.py" "$PORT" "$kind" > "$LOGS/receiver.log" 2>&1 & helpers+=($!)
    sleep 8
    if nc -z -G 3 "$PEER" "$PORT"; then echo "the receiver answers"; else echo "the receiver does NOT answer"; fi
    dns-sd -P "$REFUSER@Refuser" _raop._tcp local "$PORT" speaker.local "$PEER" \
      txtvers=1 ch=2 cn=0 et=0 sr=44100 ss=16 tp=UDP md=0,1,2 > "$LOGS/dns.log" 2>&1 & helpers+=($!)
  fi
  ( sleep 240; kill -9 "$app" ) 2> /dev/null & guard=$!
  wait "$app"
  code=$?
  echo "app exit $code"
  kill "$guard" 2> /dev/null
  for pid in ${helpers[@]+"${helpers[@]}"}; do kill "$pid" 2> /dev/null; done
  { grep -h '^AWAY' "$LOGS/app.log"; tail -n +"$((began + 1))" "$LOGS/meter.log"; grep -h '^RECEIVER' "$LOGS/receiver.log"; } \
    | sort -s -k2,2n | cut -c 1-900 > "$LOGS/lines-$name.log"
  sed "s/^/[$name] /" "$LOGS/lines-$name.log"
  cp /tmp/audiosync-debug.log "$LOGS/debug-$name.log"
  grep -E 'capture|session|Refuser|stream|output|refus' "$LOGS/debug-$name.log" | cut -c 1-300 | sed -n '1,60p' | sed 's/^/    log: /'
  grep -v '^AWAY' "$LOGS/app.log" | sed -n '1,8p' | sed 's/^/    app: /'
  if [ "$code" != 0 ]; then
    sleep 15
    python3 "$HERE/table.py" crash "$HOME/Library/Logs/DiagnosticReports"
    echo "the app ended by itself in $name (exit $code)" >&2
    exit 1
  fi
  python3 "$HERE/table.py" row "$name" "$LOGS/lines-$name.log" >> "$LOGS/table.log" || failed=1
  sleep 4
}

scene password-with-away away password 100
scene password-without-away none password 60
scene refused-with-away away refuse 60
scene refused-without-away none refuse 60
scene held-output-with-away away hog 60
scene held-output-without-away none hog 60

kill "$TONE" "$METER" 2> /dev/null
echo; echo "======== the table"
sed -n '1,20p' "$LOGS/table.log"
exit "$failed"
