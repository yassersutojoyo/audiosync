#!/usr/bin/env bash
# Builds and plays Tests/mac-orders.swift on the release's SystemMaster.swift and on this commit's, into
# .build/mac-orders/without.log and with.log, and compares them. The release's commit must be in the clone.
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
  echo "== $which the repair"
  grep -E '^two curves, two volume controls' "$OUT/$which.log" || true
  grep -E 'FAIL|^RESULT [^s]' "$OUT/$which.log" | cut -c1-230 || true
done
# Everything but the Mac whose outputs with a volume per channel answer two curves.
others() { grep -vE '^(two curves, two volume controls|TWO |RESULT two curves on every output)' "$OUT/$1.log"; }
if cmp <(others without) <(others with); then
  echo "== On every other Mac not one number differs, in $(others with | wc -l | tr -d ' ') lines"
fi
seeds() { sed -n 's/^TWO seed \([0-9]*\):.*/\1/p' "$OUT/$1.log" | sort; }
comm -13 <(seeds without) <(seeds with) | sort -n > "$OUT/only-with.txt"
echo "== Red only with the repair: $(wc -l < "$OUT/only-with.txt" | tr -d ' ')"
while read -r seed; do grep "^TWO seed $seed:" "$OUT/with.log"; done < "$OUT/only-with.txt" > "$OUT/only-with.log"
echo "without a kill among them: $(grep -cvE '(after |; )kill(;|$)' "$OUT/only-with.log" || true)"
