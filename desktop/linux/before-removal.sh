#!/bin/sh
# The .deb's prerm and the .rpm's preun. A removal while AudioSync runs is a
# normal quit: SIGTERM runs the app's quit steps (spec S351), which put back
# every output level it changed. This only asks and waits, at most 10 s.
case ${1:-} in
  remove | 0) ;;
  *) exit 0 ;;   # an upgrade
esac
program=/usr/bin/audiosync
pids=
for process in /proc/[0-9]*; do
  case $(readlink "$process/exe" 2>/dev/null) in
    "$program" | "$program (deleted)") pids="$pids ${process#/proc/}" ;;
  esac
done
[ -n "$pids" ] || exit 0

# shellcheck disable=SC2086 # one PID per word
kill -TERM $pids 2>/dev/null || true
tries=100
for pid in $pids; do
  while readlink "/proc/$pid/exe" >/dev/null 2>&1; do
    if [ "$tries" = 0 ]; then
      echo "AudioSync is still running after 10 s. Quit it from its tray icon."
      exit 0
    fi
    tries=$((tries - 1))
    sleep 0.1
  done
done
exit 0
