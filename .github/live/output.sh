#!/usr/bin/env bash
# The slow output NAME, made the way AS_KIND names; ends with SIGTERM.
set -euo pipefail
name=$1 ns=$2 file=$3 bluetooth=$4
here=$(dirname "$AS_SLOW")
common="node.name=$name node.description=\"Slow speaker\" media.class=Audio/Sink audio.position=[FL FR]"
[ "$bluetooth" = 1 ] && common+=" device.api=bluez5"
made=()
node=
end() {
  kill "${made[@]}" 2>/dev/null || true
  [ -z "$node" ] || pw-cli destroy "$node" >/dev/null
  exit 0
}
trap end TERM INT
case $AS_KIND in
  stream | auto)
    "$here/slow_sink" "$name" "$ns" "$file" "$bluetooth" "$AS_KIND" &
    made+=($!)
    ;;
  loopback)
    pw-loopback -n slow --capture-props="{ $common }" \
      --playback-props="{ node.name=$name-out media.class=Audio/Source audio.position=[FL FR] }" &
    made+=($!)
    sleep 0.7
    "$here/slow_sink" "$name-ear" "$ns" "$file" 0 "$name-out" &
    made+=($!)
    ;;
  null)
    pw-cli create-node adapter "{ factory.name=support.null-audio-sink object.linger=true monitor.passthrough=true monitor.channel-volumes=true $common }"
    sleep 0.7
    node=$(pw-dump | python3 -c "import json, sys
print(next(o['id'] for o in json.load(sys.stdin) if ((o.get('info') or {}).get('props') or {}).get('node.name') == '$name'))")
    "$here/slow_sink" "$name-ear" "$ns" "$file" 0 "$name" &
    made+=($!)
    ;;
esac
wait
