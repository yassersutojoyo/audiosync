#!/usr/bin/env bash
# Builds and plays Tests/mac-orders.swift on this commit's own code, into .build/mac-orders/orders.log.
# It opens no window, plays nothing and touches no volume or device.
set -euo pipefail
cd "$(dirname "$0")/.."
OUT=.build/mac-orders
mkdir -p "$OUT"
{
  echo 'SRC=Sources/AudioSync'
  sed -n '/^CORE=/,/^}/p' Tests/run-tests.sh
} > "$OUT/build.sh"
# shellcheck source=/dev/null
. "$OUT/build.sh"
scripts/build_core.sh > "$OUT/core.log" 2>&1 || { tail -20 "$OUT/core.log"; exit 1; }
build orders Tests/mac-orders.swift "${APP_PARTS[@]}" "${ENGINE_PARTS[@]}" -- "${CORE[@]}"
"$OUT/orders/run" > "$OUT/orders.log" 2>&1 || echo "it ended early"
sed -n '/^UPDATE/,/^END OF UPDATE/p' "$OUT/orders.log"
grep -E 'FAIL|^RESULT' "$OUT/orders.log" || true
