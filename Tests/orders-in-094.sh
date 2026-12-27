#!/bin/bash
# Plays the scenes of Tests/ordertest.swift once more in a program made of v0.9.4's own sources and the AppDelegate functions copied out of them,
# and compares every volume with what ordertest.swift holds for 0.9.4. Then once for each stand-in that decides a volume, with that one lying:
# at least one scene must notice. For the macOS runner only; nothing of it is in the app.
#
# Usage: Tests/orders-in-094.sh <the acts ordertest.swift wrote with ORDERS_TAPE>, or compile: only builds it and lists every error
#        Tests/orders-in-094.sh <the acts> values: only the comparison, without the eight orders and the lying stand-ins
set -o errexit -o nounset -o pipefail
cd "$(dirname "$0")/.."
tape=$1
work=$(mktemp -d "${TMPDIR:-/tmp}/audiosync-094-XXXXXX")
trap 'git worktree remove --force "$work/tag" 2> /dev/null || true; rm -rf "$work"' EXIT

git rev-parse -q --verify 'v0.9.4^{commit}' > /dev/null || git fetch --quiet --depth 1 origin tag v0.9.4
git worktree add --quiet --detach "$work/tag" v0.9.4
bash "$work/tag/scripts/build_core.sh" > "$work/core.txt" 2>&1 || { tail -40 "$work/core.txt"; exit 1; }

# The list of sources and the copying of members are run-tests.sh's: the tag's own list, today's copying.
parts=$(sed -n '/^ENGINE_PARTS=(/,/)$/p; /^APP_PARTS=(/,/)$/p' "$work/tag/Tests/run-tests.sh")
[ -n "$parts" ] || { echo "❌ v0.9.4's list of sources isn't where it was"; exit 1; }
ENGINE_PARTS=() APP_PARTS=()
eval "$parts"
eval "$(sed -n '/^members() {/,/^}/p' Tests/run-tests.sh)"
SRC="$work/tag/Sources/AudioSync"
{
  printf 'import AppKit\nimport CAudioSyncCore\nimport CoreAudio\n'
  members AppDelegate AppDelegate+DeviceVolume.swift followDeviceVolumes systemVolume systemMuted setSystemVolume followLocalVolumes \
    putBackLocalVolumes recoverLocalVolumes playingLocalVolumes saveLocalVolumes
  members AppDelegate AppDelegate+Outputs.swift effectiveGain setLocalEnabled stopIfIdle noteSessionSpeaker setLocalVolume reconcileLocal \
    followMovedOutputs attachableLocal syncLocalOutputs
  members AppDelegate AppDelegate+Engine.swift stopEngine refreshStreamingViews
  members AppDelegate AppDelegate.swift devicesChanged
} > "$work/cut.swift"

# The stand-ins both programs play on, from the one file that holds them.
{
  printf 'import AppKit\nimport CAudioSyncCore\nimport CoreAudio\nimport Foundation\n\n'
  sed -n '/^\/\/ MARK: Time$/,/^typealias AppAudioDevices = AudioDevices$/p' Tests/ordertest.swift
  printf '\nextension AppDelegate {\n'
  sed -n '/^    enum AudioDevices {$/,/^    \/\/\/ The master.s reader; it never reports a change/p' Tests/ordertest.swift | sed '$d'
  printf '}\n'
} > "$work/stand.swift"

sources=()
for part in "${APP_PARTS[@]}" "${ENGINE_PARTS[@]}"; do sources+=("$SRC/$part"); done
check() {   # what is compiled is the tag's, byte for byte, but for the word `private` before a copied function
  python3 -I - "$work" "$1" "${sources[@]}" << 'PY'
import hashlib, re, subprocess, sys
work, cut = sys.argv[1:3]
def tag(path):
    return subprocess.run(["git", "show", "v0.9.4:" + path], stdout=subprocess.PIPE, check=True).stdout
folder = "Sources/AudioSync/"
for path in sys.argv[3:]:
    name = path.rsplit("/", 1)[1]
    if open(path, "rb").read() != tag(folder + name):
        sys.exit("❌ " + name + " is not v0.9.4's")
print("  v0.9.4:", len(sys.argv) - 3, "whole sources, byte for byte:", " ".join(path.rsplit("/", 1)[1] for path in sys.argv[3:]))
texts = {name: tag(folder + name).decode() for name in
         ["AppDelegate+DeviceVolume.swift", "AppDelegate+Outputs.swift", "AppDelegate+Engine.swift", "AppDelegate.swift"]}
plain = {name: text.replace("    private func ", "    func ") for name, text in texts.items()}
body = open(cut, encoding="utf-8").read()
blocks = [block for part in re.findall(r"^extension AppDelegate \{\n(.*?)^\}\n", body, re.S | re.M)
          for block in re.split(r"(?m)(?<=^    \}\n)", part) if block.strip()]
known = 0
for block in blocks:
    pieces = [block] if any(block in text for text in plain.values()) else block.splitlines(True)
    if len(pieces) > 1 and not all(re.match(r"    func .*\{.*\}$", line) for line in pieces[:1]):
        sys.exit("❌ a copied function is not v0.9.4's text:\n" + block)
    if len(pieces) > 1:   # a function on one line stands before the next one
        pieces = [pieces[0], "".join(pieces[1:])]
    for piece in pieces:
        homes = [name for name, text in plain.items() if text.count(piece) == 1]
        if len(homes) != 1:
            sys.exit("❌ a copied function is not v0.9.4's text:\n" + piece)
        name = re.search(r"func (\w+)", piece).group(1)
        line = plain[homes[0]][:plain[homes[0]].index(piece)].count("\n") + 1
        print("   ", homes[0] + ":" + str(line), name, len(piece.encode()), "bytes, sha256", hashlib.sha256(piece.encode()).hexdigest()[:16])
        known += 1
if known != 21:
    sys.exit("❌ %d functions copied out of v0.9.4, not 21" % known)
PY
}
check "$work/cut.swift"
sed 's/deadline: .now() + LocalVolumeMemory.putBackAfterS/deadline: .now() - LocalVolumeMemory.putBackAfterS/' "$work/cut.swift" > "$work/byte.swift"
cmp -s "$work/cut.swift" "$work/byte.swift" && { echo "❌ no byte is changed"; exit 1; }
if check "$work/byte.swift" > "$work/byte.txt" 2>&1; then echo "❌ a changed byte goes unnoticed"; exit 1; fi
grep -q "a copied function is not v0.9.4's text" "$work/byte.txt" || { cat "$work/byte.txt"; exit 1; }
echo "  one byte changed in a copied function: refused"
echo "  by hand, from Tests/ordertest.swift, the same text for both ($(shasum -a 256 "$work/stand.swift" | cut -c1-16)): the clock, the Mac's outputs and volumes,"
echo "    their list, the engine with its starts and fades, the main queue, the uptime, an output's data source and parts"
echo "  by hand, in Tests/orderstag.swift: $(grep -oE '^    (func|init|var) ?[A-Za-z]*(\(| *:.*\{ [^d])' Tests/orderstag.swift | sed -E 's/^ *(func|var)? *//; s/[(:].*//' | sort -u | tr '\n' ' ')"

cp Tests/orderstag.swift "$work/main.swift"
core="$work/tag/core/target/universal-apple-darwin/release"
swiftc -Onone -continue-building-after-errors -swift-version 5 "$work/main.swift" "$work/stand.swift" "$work/cut.swift" "${sources[@]}" -I "$work/tag/Sources/CAudioSyncCore" \
  -L "$core" -laudiosync_core -framework Security -framework CoreFoundation -o "$work/run"
if [ "$tape" = compile ]; then exit 0; fi

status=0
"$work/run" "$tape" > "$work/played.txt" || status=1
cat "$work/played.txt"
if [ "${2:-}" = values ]; then exit "$status"; fi
# The orders that stood apart here while their speaker was unplugged: both 0.9.4s at the first look after each replug and at the end.
python3 -I - "$tape" "$work/played.txt" << 'EOF' || status=1
import re, sys
orders = ["2220", "2204", "14490", "95157", "48787", "9023", "9025", "21273"]
looks, back, count, name, gone = {}, {}, {}, "", set()
for line in open(sys.argv[1], encoding="utf-8"):
    act = line.rstrip("\n").split("\t")
    if act[0] == "scene":
        name, gone = act[1], set()
    elif act[0] == "gone":
        gone.add(act[2])
    elif act[0] == "listed" and act[2] in gone:
        gone.discard(act[2])
        port = act[2] + "/0"
        back.setdefault((name, port), []).append(count.get((name, port), 0))
    elif act[0] == "look":
        count[name, act[2]] = count.get((name, act[2]), 0) + 1
for line in open(sys.argv[2], encoding="utf-8"):
    if found := re.fullmatch(r"    (.+), (\S+/\d+): ([\d.|, ]+)\n", line):
        looks[found[1], found[2]] = [look.split("|") for look in found[3].split(", ")]
apart = 0
for order in orders:
    ports = [key for key in looks if f"order {order} at its own times" in key[0]]
    if not ports:
        print(f"  order {order}: not played")
        apart += 1
    for key in ports:
        returns = [looks[key][at] for at in back.get(key, [])]
        said = ", ".join(f"back {itself} and {cut}" for itself, cut, _ in returns) or "never plugged in again"
        end = looks[key][-1]
        differs = any(itself != cut for itself, cut, _ in [*returns, end])
        apart += differs
        print(f"  {'NOT EQUAL' if differs else 'equal'}: {key[0]}, {key[1]}, v0.9.4 itself and its cut functions: {said}; end {end[0]} and {end[1]}")
sys.exit(1 if apart else 0)
EOF
for lie in "reports withheld" list clock start engine store levels; do
  if ORDERS_LIE=$lie "$work/run" "$tape"; then
    echo "❌ no scene notices the stand-in for $lie lying"
    status=1
  fi
done
# A report carries no volume: the app reads the output again and keeps what stands there. One too many follows a write that changed nothing,
# so it stores what is stored already, and no scene can notice it.
ORDERS_LIE="one report too many" "$work/run" "$tape" || true
# What this program's own AppDelegate does by hand, each left out once: the scenes that then come out otherwise are the ones it decides.
for part in "start by hand" "model push" "network rows"; do
  echo "  the $part decides:"
  ORDERS_LIE=$part "$work/run" "$tape" || true
done
exit "$status"
