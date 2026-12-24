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
  "$OUT/$which/run" > "$OUT/$which.log" 2>&1 || echo "$which ended early"
  echo "== $which the repairs"
  grep -E '^two curves, .* (no kill|within 5 s)' "$OUT/$which.log" || true
  grep -E 'FAIL|^RESULT [^s]' "$OUT/$which.log" | cut -c1-230 || true
done
# Everything on the Mac whose outputs read what they tell for a position.
plain() { grep -E '^(one curve|seed |order |RESULT one curve|RESULT [0-9]|[^ ]+ (PASS|FAIL) )' "$OUT/$1.log"; }
if cmp <(plain without) <(plain with); then
  echo "== On one curve not one number differs, in $(plain with | wc -l | tr -d ' ') lines"
fi
# ONE: two curves on outputs with one volume, TWO: also on those with a volume per channel.
for mac in ONE TWO; do
  for which in without with; do
    sed -n "s/^$mac seed \([0-9]*\): \(.*\)/\1 \2/p" "$OUT/$which.log" > "$OUT/$mac-$which.txt"
  done
  awk 'FILENAME == ARGV[1] { known[$1] = 1; next } !($1 in known)' "$OUT/$mac-without.txt" "$OUT/$mac-with.txt" > "$OUT/$mac-only-with.txt"
  awk '$3 != "dB" { next } FILENAME == ARGV[1] { over[$1] = $2; next } ($1 in over) && $2 > over[$1] + 0.1' \
    "$OUT/$mac-without.txt" "$OUT/$mac-with.txt" > "$OUT/$mac-louder-with.txt"
  echo "== $mac: red without $(wc -l < "$OUT/$mac-without.txt"), with $(wc -l < "$OUT/$mac-with.txt"), only with" \
    "$(wc -l < "$OUT/$mac-only-with.txt"), without a kill among them" \
    "$(grep -cvE '(after |; )kill(;|$)' "$OUT/$mac-only-with.txt" || true), too loud both ways and louder with" \
    "$(wc -l < "$OUT/$mac-louder-with.txt")"
done
