#!/usr/bin/env bash
# Plays the logic suite of this commit on the sources each scene names: `old` is ef831e679, `head` this commit, and a
# commit's hash this commit without it. It opens no window, plays nothing and touches no volume or device.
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
broken=0
for scene in "$@"; do
  git checkout -q HEAD -- Sources
  case $scene in
    old) git checkout -q ef831e679 -- Sources ;;
    head) ;;
    *) git diff "$scene" "$scene~1" -- Sources | git apply --3way ;;
  esac
  started=$SECONDS
  if ! SWIFT_OPT=-Onone build logic Tests/logictest.swift "${APP_PARTS[@]}" "${ENGINE_PARTS[@]}" -- "${CORE[@]}" \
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
if [ "$*" = old ]; then
  echo "== this commit's sources"
  parts=("${APP_PARTS[@]/#/Sources/AudioSync/}" "${ENGINE_PARTS[@]/#/Sources/AudioSync/}")
  swiftc -typecheck -swift-version 5 "${parts[@]}" -I Sources/CAudioSyncCore 2>&1 | grep -A4 'error:' | head -60 || echo "they compile"
fi
exit "$broken"
