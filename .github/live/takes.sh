#!/usr/bin/env bash
# 15 used takes a version on an output 20 ms late, the two versions in turn, each take in a
# process of its own and on a new session manager that remembers nothing; a take
# thrown out is made up for by one more.
set -euo pipefail
judge=$1
daemons=()
begin() {
  local fresh
  fresh=$(mktemp -d)
  mkdir -m 700 "$fresh/run" "$fresh/state" "$fresh/config"
  export XDG_RUNTIME_DIR="$fresh/run" XDG_STATE_HOME="$fresh/state" XDG_CONFIG_HOME="$fresh/config"
  pipewire >>"$1" 2>&1 &
  daemons=($!)
  sleep 1
  wireplumber >>"$1" 2>&1 &
  daemons+=($!)
  sleep 2
  pipewire-pulse >>"$1" 2>&1 &
  daemons+=($!)
  sleep 1
  for sink in a b; do
    pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=as-$sink media.class=Audio/Sink object.linger=true audio.position=[FL FR] }" >>"$1"
  done
  sleep 1
}
end() {
  kill "${daemons[@]}" || true
  wait "${daemons[@]}" || true
}
export AS_LATENCY=20
second=v0.9.4
[ "$FIRST" = ours ] || second=ours
for take in $(seq -w 1 25); do
  # Points spread over the half second between two polls, the other job in between.
  AS_PHASE=$(((10#$take - 1) * 33 % 500))
  [ "$FIRST" = ours ] || AS_PHASE=$((AS_PHASE + 16))
  export AS_PHASE
  for version in "$FIRST" "$second"; do
    [ "$(python3 "$judge" used "$AS_OUT" "$version" "$AS_LATENCY")" -lt 15 ] || continue
    export AS_TAKE="$AS_OUT/${version}_${AS_LATENCY}_$take"
    begin "$AS_TAKE.daemons.txt"
    timeout 60 "$(cat "$RUNNER_TEMP/$version.bin")" --ignored --nocapture --test-threads 1 \
      one_take_of_the_source_changed_with_no_pick >"$AS_TAKE.txt" 2>&1 || tail -5 "$AS_TAKE.txt"
    pkill -x slow_sink || true
    pkill -x pw-play || true
    end
    python3 "$judge" take "$AS_TAKE"
  done
  if [ "$take" = 01 ] && ! grep -qxE '[0-9]+' "$AS_OUT"/*_01.result; then
    echo "The first take of each version is no use: the job stops here."
    exit 1
  fi
done
