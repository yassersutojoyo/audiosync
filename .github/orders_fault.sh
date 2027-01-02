#!/usr/bin/env bash
# Puts a fault, or the scene of a level after a kill, into the tree the tests run on.
set -euo pipefail
case $1 in
  update) bash .github/zones_update.sh ;;
  level-*)
    cp .github/level_after_kill_tests.rs "$RUNNER_TEMP/scene.rs"
    cp .github/record_sends.py .github/same_ends.py .github/any_order_lines.py "$RUNNER_TEMP/"
    if [ -f desktop/src/audio/controller/any_order_tests.rs ]; then
      cp desktop/src/audio/controller/any_order_tests.rs "$RUNNER_TEMP/orders.rs"
    fi
    if [ "$1" = level-0.9.4 ]; then
      git fetch -q --depth 1 origin tag v0.9.4
      git checkout -q -f v0.9.4
      sed -i '/HEAD ONLY$/,/HEAD ONLY ENDS$/d' "$RUNNER_TEMP/scene.rs"
    fi
    if [[ $1 == level-undo-* ]]; then python3 .github/orders_fault.py "${1#level-}"; fi
    git log -1 --format='SCENE ON %H %s'
    python3 "$RUNNER_TEMP/record_sends.py"
    cp "$RUNNER_TEMP/scene.rs" desktop/src/audio/controller/level_after_kill_tests.rs
    sed -i '0,/^mod log_lines_tests;$/s//mod level_after_kill_tests;\n#[cfg(test)]\nmod log_lines_tests;/' desktop/src/audio/controller.rs
    python3 "$RUNNER_TEMP/any_order_lines.py" "$RUNNER_TEMP/orders.rs" desktop/src/audio/controller/any_order_lines_tests.rs "${1#level-}"
    sed -i '0,/^mod log_lines_tests;$/s//mod any_order_lines_tests;\n#[cfg(test)]\nmod log_lines_tests;/' desktop/src/audio/controller.rs
    grep -n 'mod level_after_kill_tests' desktop/src/audio/controller.rs
    sed -i '/fn reap(&mut self, wait: bool) {/,/let mut index = 0;/s/^\( *\)let mut index = 0;$/\1#[cfg(test)]\n\1let now = if wait { now } else { level_after_kill_tests::at_the_act(now) };\n&/' \
      desktop/src/audio/controller.rs
    [ "$(grep -c 'level_after_kill_tests::at_the_act(now)' desktop/src/audio/controller.rs)" = 1 ]
    ;;
  *) python3 .github/orders_fault.py "$1" ;;
esac
