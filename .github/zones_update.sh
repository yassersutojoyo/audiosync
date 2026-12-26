#!/usr/bin/env bash
# Puts the zones' scene into this tree and into a tree of 0.9.4 beside it.
set -euo pipefail
put() {
  cp .github/zones_update_tests.rs "$1/desktop/src/audio/controller/zones_update_tests.rs"
  sed -i '0,/^mod log_lines_tests;$/s//mod log_lines_tests;\n#[cfg(test)]\nmod zones_update_tests;/' "$1/desktop/src/audio/controller.rs"
  grep -q 'mod zones_update_tests' "$1/desktop/src/audio/controller.rs"
  git -C "$1" log -1 --format='SCENE ON %H %s'
}
old=$RUNNER_TEMP/v094
mkdir -p "$RUNNER_TEMP/zones"
git fetch -q --depth 1 origin tag v0.9.4
git worktree add -q -f "$old" v0.9.4
put "$old"
sed -i '/HEAD ONLY/d' "$old/desktop/src/audio/controller/zones_update_tests.rs"
put "$PWD"
