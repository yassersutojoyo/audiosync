#!/usr/bin/env bash
# Plays the first start after the update from 0.9.4 with another default output before the first one shows its lower
# volume (LEFT_PART in Tests/mac-orders.swift) on the sources of ba48773d2, three times, twice with the same hash seed.
# It opens no window, plays nothing and touches no volume or device.
set -euo pipefail
cd "$(dirname "$0")/.."
OUT=.build/mac-left
mkdir -p "$OUT"
# The trees of ba48773d2f96e84c6fbad1fdb60e5b4ae236ac13, which Tests/mac-orders.swift is compiled with.
git diff --quiet HEAD -- Sources core
test "$(git rev-parse HEAD:Sources HEAD:core | xargs)" = \
  "9cfb3412235815d69bfb392162acf4082cd9257e 3a84e6ee05852319cf9c8eb8c80ecbb03f68403e"
echo "Sources and core are those of ba48773d2"
{
  echo 'SRC=Sources/AudioSync'
  sed -n '/^CORE=/,/^}/p' Tests/run-tests.sh
} > "$OUT/build.sh"
# shellcheck source=/dev/null
. "$OUT/build.sh"
[ -f core/target/universal-apple-darwin/release/libaudiosync_core.a ] || scripts/build_core.sh
build left Tests/mac-orders.swift "${APP_PARTS[@]}" "${ENGINE_PARTS[@]}" -- "${CORE[@]}"
for run in random fixed-1 fixed-2; do
  seed=()
  [ "$run" = random ] || seed=(SWIFT_DETERMINISTIC_HASHING=1)
  pids=()
  for part in 0 1 2 3 4; do
    env ${seed[@]+"${seed[@]}"} LEFT_PART=$part "$OUT/left/run" > "$OUT/$run-$part.log" 2>&1 &
    pids+=($!)
  done
  for pid in "${pids[@]}"; do wait "$pid"; done
  for part in 0 1 2 3 4; do cat "$OUT/$run-$part.log"; done > "$OUT/$run.log"
  rm "$OUT/$run"-[0-4].log
  test "$(grep -c '^END OF LEFT' "$OUT/$run.log")" = 5
  echo "== $run ended at $(date -u +%H:%M:%S)"
done
cat "$OUT/random.log"
cmp "$OUT/fixed-1.log" "$OUT/fixed-2.log" && echo "the same with the same hash seed"
cmp "$OUT/random.log" "$OUT/fixed-1.log" && echo "the same with a random hash seed"
