#!/usr/bin/env bash
# Builds and plays Tests/mac-orders.swift on the release's SystemMaster.swift and on this commit's, into
# .build/mac-orders/without.log and with.log, and compares them; what is worse with goes into *-with.txt beside them.
# The release's commit must be in the clone.
# It opens no window, plays nothing and touches no volume or device.
set -euo pipefail
cd "$(dirname "$0")/.."
RELEASE=a36fd13911f66627db49f81a1553d4a31841ee4f
OUT=.build/mac-orders
mkdir -p "$OUT/release"
{
  echo 'SRC=Sources/AudioSync'
  sed -n '/^CORE=/,/^}/p' Tests/run-tests.sh
} > "$OUT/build.sh"
# shellcheck source=/dev/null
. "$OUT/build.sh"
scripts/build_core.sh > "$OUT/core.log" 2>&1 || { tail -20 "$OUT/core.log"; exit 1; }
git show "$RELEASE:Sources/AudioSync/SystemMaster.swift" > "$OUT/release/SystemMaster.swift"
build with Tests/mac-orders.swift "${APP_PARTS[@]}" "${ENGINE_PARTS[@]}" -- "${CORE[@]}"
build without Tests/mac-orders.swift "${APP_PARTS[@]/#SystemMaster.swift/../../$OUT/release/SystemMaster.swift}" \
  "${ENGINE_PARTS[@]}" -- "${CORE[@]}"
for which in without with; do
  echo "== $which the repairs"
  # The speakers of a MacBook as they come: plain use first, then a quit, a kill or another output within 5 s.
  "$OUT/$which/run" 2>&1 | tee "$OUT/$which.log" | grep --line-buffered -E '^(RESULT )?MACBOOK [PW]' || true
  grep -q 'of the fixed steps failed' "$OUT/$which.log" || echo "$which ended early"
  grep -E '^two curves, .* (no kill|within 5 s)' "$OUT/$which.log" || true
  grep -E 'FAIL|^RESULT [^sM]' "$OUT/$which.log" | cut -c1-230 || true
done
# SAME: one curve, MACBOOK: outputs with one volume as a MacBook's speakers, ONE: two curves on those, TWO: also on those
# with a volume per channel.
for mac in MACBOOK SAME ONE TWO; do
  prefix="$mac seed"
  if [ "$mac" = SAME ]; then prefix=seed; fi
  for which in without with; do
    sed -n "s/^$prefix \([0-9]*\): \(.*\)/\1 \2/p" "$OUT/$which.log" > "$OUT/$mac-$which.txt"
  done
  awk 'FILENAME == ARGV[1] { known[$1] = 1; next } !($1 in known)' "$OUT/$mac-without.txt" "$OUT/$mac-with.txt" > "$OUT/$mac-only-with.txt"
  awk '$3 != "dB" { next } FILENAME == ARGV[1] { over[$1] = $2; next } ($1 in over) && $2 > over[$1] + 0.1' \
    "$OUT/$mac-without.txt" "$OUT/$mac-with.txt" > "$OUT/$mac-louder-with.txt"
  echo "== $mac: random orders red without $(wc -l < "$OUT/$mac-without.txt"), with $(wc -l < "$OUT/$mac-with.txt"), only with" \
    "$(wc -l < "$OUT/$mac-only-with.txt"), without a kill among them" \
    "$(grep -cvE '(after |; )kill(;|$)' "$OUT/$mac-only-with.txt" || true), too loud both ways and louder with" \
    "$(wc -l < "$OUT/$mac-louder-with.txt")"
done
