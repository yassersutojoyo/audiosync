#!/usr/bin/env bash
# Plays the logic suite's part on the master's volume, as of this commit, on the sources of each commit it is given.
# It opens no window, plays nothing and touches no volume or device.
set -euo pipefail
cd "$(dirname "$0")/.."
OUT=.build/master-return
mkdir -p "$OUT"
{
  echo 'SRC=Sources/AudioSync'
  sed -n '/^CORE=/,/^}/p' Tests/run-tests.sh
} > "$OUT/build.sh"
# shellcheck source=/dev/null
. "$OUT/build.sh"
TEST=$OUT/master.swift
sed -n -e '1,/^\/\/ MARK: Volume curve/p' -e '/^\/\/ MARK: The master is the default/,$p' Tests/logictest.swift > "$TEST"
wc -l "$TEST"
broken=0
for scene in "$@"; do
  git checkout -q "$scene" -- Sources
  started=$SECONDS
  if ! SWIFT_OPT=-Onone build logic "$TEST" "${APP_PARTS[@]}" "${ENGINE_PARTS[@]}" -- "${CORE[@]}" \
    > "$OUT/$scene-build.log" 2>&1; then
    echo "== $scene does not compile"
    grep -A4 'error:' "$OUT/$scene-build.log" | head -60
    broken=1
    continue
  fi
  built=$SECONDS
  "$OUT/logic/run" > "$OUT/$scene.log" 2>&1 || true
  echo "== $scene: built in $((built - started)) s, played in $((SECONDS - built)) s"
  tail -n 3 "$OUT/$scene.log" | cut -c1-300
  grep -n 'FAIL' "$OUT/$scene.log" | cut -c1-900 || true
  grep -E '^ *(seed [0-9]+:|\[")' "$OUT/$scene.log" | cut -c1-420 | head -120 || true
done
git checkout -q HEAD -- Sources
exit "$broken"
