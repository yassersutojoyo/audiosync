#!/bin/bash
# Checks the script the .deb and the .rpm run before their files go,
# desktop/linux/before-removal.sh: a removal asks the running copy to quit and
# waits for it, since the app itself puts back the output levels it changed; an
# upgrade leaves it running, and one that doesn't answer is never killed. A
# copy of the shell stands in for the program and writes the level it keeps.
# Usage: Tests/removaltest.sh (run by Tests/run-tests.sh).
set -o errexit -o nounset -o pipefail
cd "$(dirname "$0")/.."
[ -L "/proc/$$/exe" ] || { echo "  SKIP  package removal (no /proc here)"; exit 0; }
tmp=$(readlink -f "$(mktemp -d "${TMPDIR:-/tmp}/audiosync-removal-test-XXXXXX")")
app=
trap 'kill -KILL $app 2>/dev/null || true; rm -rf "$tmp"' EXIT
failures=0
cp "$(readlink -f "/proc/$$/exe")" "$tmp/stand-in"
sed "s|^program=.*|program=$tmp/stand-in|" desktop/linux/before-removal.sh > "$tmp/script"
cat > "$tmp/app" <<'END_APP'
level=$1
trap 'sleep 1; echo 40 > "$level"; exit 143' TERM
[ "$2" = answers ] || trap '' TERM
echo 90 > "$level"
while :; do sleep 0.1; done
END_APP

removal() {   # removal <name> <answers|hangs> <script argument> <the level after> <runs|ended>
  local after state=ended
  rm -f "$tmp/level"
  "$tmp/stand-in" "$tmp/app" "$tmp/level" "$2" &
  app=$!
  while [ ! -s "$tmp/level" ]; do sleep 0.1; done
  sh "$tmp/script" "$3" > "$tmp/out" || echo "  the script failed" >> "$tmp/out"
  after=$(cat "$tmp/level")
  if kill -0 "$app" 2>/dev/null; then state=runs; fi
  if [ "$after $state" = "$4 $5" ] && ! grep -q failed "$tmp/out"; then
    echo "  PASS  $1"
  else
    echo "  FAIL  $1: level $after, the copy $state: $(cat "$tmp/out")"
    failures=$((failures + 1))
  fi
  kill -KILL "$app" 2>/dev/null || true
  wait "$app" 2>/dev/null || true
}

removal "removing the .deb waits until the copy has put the level back" answers remove 40 ended
removal "removing the .rpm waits until the copy has put the level back" answers 0 40 ended
removal "upgrading the .deb leaves the copy running" answers upgrade 90 runs
removal "upgrading the .rpm leaves the copy running" answers 1 90 runs
removal "a copy that doesn't answer is left running" hangs remove 90 runs

[ "$failures" = 0 ] || { echo "FAILED: $failures"; exit 1; }
echo "PASSED"
