#!/usr/bin/env bash
# Checks out one tree, puts the orders in and prints them step by step.
set -euo pipefail
tree=$1
git checkout -q -f "$tree"
git log -1 --format='TREE %h %s'
python3 "$RUNNER_TEMP/any_order_lines.py" "$RUNNER_TEMP/orders.rs" desktop/src/audio/controller/any_order_lines_tests.rs "${tree#v}"
sed -i '0,/^mod log_lines_tests;$/s//mod any_order_lines_tests;\n#[cfg(test)]\nmod log_lines_tests;/' desktop/src/audio/controller.rs
grep -n 'mod any_order_lines_tests' desktop/src/audio/controller.rs
cd desktop
dbus-run-session -- cargo test --locked drawn_orders_line_by_line -- --nocapture > "$RUNNER_TEMP/$tree.txt"
grep -E '^(SAME|LOOK|CLEARED|LEFT|PANIC|  MODEL|test result)' "$RUNNER_TEMP/$tree.txt"
