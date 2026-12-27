"""Fails where an output's volume differs between two logs of the same orders (this branch only)."""
import collections
import re
import sys

LATE = "a settings file read late lowers a level a crash left at once (S525)"
LATE_KILL = "a slider moved back to the level a late read lowered to keeps the level last played"
PICKS = "on Linux the system picks its own default again, so the key moves another output (S477)"
NAMED = {
    "slid 2, a kill, back to 0.2 after the late read": LATE_KILL,
    "slid 2, a kill, back to 0.2 before the late read": LATE,
    "slid 3, a kill, back to 0.25 after the late read": LATE,
    "slid 3, a kill, back to 0.25 before the late read": LATE,
    "1390 saved": LATE,
    "late read after a crash": LATE,
}
CLEARED = "the default none picked is left to the system again (S477, 24e3f5207)"
READ_LATE = "a default held at a crash comes back once the settings file reads (S469, c3e100380)"
KEPT_ON = "an AirPlay speaker on over a quit stays on, 0.9.4 saves it as off (38e943b9d, CHANGELOG)"
KEPT_ON_DEFAULT = "the default stays the silent output for the speaker kept on over the quit"
PORT = "0.9.4 plays an output moved to another port and the computer's own sound at once for a poll (S522)"
WAITS = "a speaker where the computer plays starts a look later, and the computer plays elsewhere than in 0.9.4"
DEN = {"02005E005301"}
# What an output ends at in both versions.
CONTROLS = {"slid 1, a quit": 0.9, "slid 3, a kill, back to 0.25 after the late read": 0.25}
SCENE = re.compile(
    r"LEVEL \S+ scene (.*), linux (true|false), (.*?): master.*?default (.*?), running"
    r".*?playing (\[.*?\]), started.*?levels \[(.*?)\], other port (\S+?),.* on (\[.*\])"
)
ORDER = re.compile(r"SAME \S+ (\d+) (true|false) \d+ (.*?): \[([^\]]*)\] (\S+) (\[.*\]) on (\[.*\])")


def read(path):
    orders, others = collections.OrderedDict(), collections.Counter()
    cleared = False
    with open(path, encoding="utf-8", errors="replace") as log:
        for line in log:
            cleared |= line.startswith("CLEARED ")
            if found := SCENE.match(line):
                name, linux, act, default, playing, levels, port, on = found.groups()
                levels = f"{levels}, {port}"
            elif found := ORDER.match(line):
                name, linux, act, levels, default, playing, on = found.groups()
            else:
                if line.startswith("LEVEL "):
                    others[line.split(" ", 2)[2]] += 1
                continue
            speakers = sorted(re.findall(r'\.([\w-]+)"', playing))
            levels = [float(level) for level in levels.split(", ")]
            orders.setdefault((name, linux), []).append((act, default, levels, speakers, cleared, set(re.findall(r'"([^"]*)"', on))))
            cleared = False
    return orders, others


def doubled(steps):
    """Whether only 0.9.4 leaves the default audible beside an output just moved, for this step alone."""
    was, now = steps[0]
    return (
        was[0].startswith("Port(")
        and was[3] == now[3] != []
        and "cable" in now[1]
        and "cable" not in was[1]
        and (len(steps) < 2 or steps[1][0][1] == steps[1][1][1])
    )


def waits(steps, at, causes):
    """Whether each speaker only one version plays at step `at` stood where the other's computer played."""
    if not causes & {CLEARED, READ_LATE} or at + 1 >= len(steps):
        return False
    after = steps[at + 1]
    if after[0][3] != after[1][3]:
        return False
    for side, (one, other) in enumerate((steps[at], steps[at][::-1])):
        missing = set(other[3]) - set(one[3])
        stood = set(re.findall(r'\}\.([\w-]+)', steps[at - 1][side][1]))
        # A default none picked follows an output just plugged in.
        if CLEARED in causes and one[0].startswith("Plug"):
            stood |= set(re.findall(r'\.([\w-]+)"', one[0]))
        if not missing <= stood:
            return False
    return True


def other_default(linux, steps):
    """The causes of a default output other than in 0.9.4, and the first step without one."""
    causes, picked, cleared, held, quit_on = set(), False, False, False, False
    for at, (was, now) in enumerate(steps, 1):
        act = was[0]
        picked |= act.startswith(("Default(", "DefaultNow("))
        held |= act.startswith(("Kill", "Quit")) and act.endswith("(true)")
        cleared |= now[4]
        quit_on |= act.startswith("Quit") and DEN <= now[5]
        kept = quit_on and now[5] - was[5] == DEN and was[5] <= now[5]
        if kept:
            causes.add(KEPT_ON)
        elif was[5] != now[5]:
            return causes, f"step {at}, {act}: on in 0.9.4 {sorted(was[5])}, now {sorted(now[5])}"
        if was[1] == now[1]:
            continue
        if held and "cable" in was[1] and not was[3]:
            causes.add(READ_LATE)
        elif linux and not picked and cleared:
            causes.add(CLEARED)
        elif kept:
            causes.add(KEPT_ON_DEFAULT)
        elif doubled(steps[at - 1 :]):
            causes.add(PORT)
        else:
            return causes, f"step {at}, {act}: default 0.9.4 {was[1]}, now {now[1]}"
    return causes, None


(old, was_said), (new, now_said) = read(sys.argv[1]), read(sys.argv[2])
named, defaults, red = collections.Counter(), collections.Counter(), []
starts = collections.Counter()
systems = collections.Counter(linux for _, linux in old)
red += [f"only 0.9.4: {line}" for line in was_said - now_said]
red += [f"only now: {line}" for line in now_said - was_said]
if not (old or was_said) or old.keys() != new.keys():
    red.append(f"{len(old)} orders against {len(new)}")
for key in old.keys() & new.keys():
    steps = list(zip(old[key], new[key]))
    if [step[0] for step in old[key]] != [step[0] for step in new[key]]:
        red.append(f"{key}: other steps")
        continue
    causes, unnamed = other_default(key[1] == "true", steps)
    defaults.update((cause, key[1]) for cause in causes)
    if unnamed:
        red.append(f"{key}, {unnamed}")
    for at, (was, now) in enumerate(steps[:-1]):
        if was[3] == now[3]:
            continue
        if waits(steps, at, causes):
            starts[(WAITS, key[1])] += 1
        else:
            red.append(f"{key}, step {at + 1}, {was[0]}: 0.9.4 plays {was[3]}, now {now[3]}")
    if key[0] in CONTROLS:
        ends = [side[2][1] for side in steps[-1]]
        if any(abs(end - CONTROLS[key[0]]) > 0.002 for end in ends):
            red.append(f"{key}: the headset ends at {ends}, not {CONTROLS[key[0]]}")
    for at, (was, now) in enumerate(steps, 1):
        same = all(abs(one - two) <= 0.002 for one, two in zip(was[2], now[2]))
        if same and (at < len(steps) or was[3] == now[3]):
            continue
        if was[0] == "KeyDown" and was[1] != now[1] and CLEARED in causes:
            named[PICKS] += 1
        elif key[0] in NAMED:
            named[NAMED[key[0]]] += 1
            louder = any(
                two > one + 0.002
                for was, now in steps[at - 1 :]
                for one, two in zip(was[2], now[2])
            )
            if louder != (NAMED[key[0]] == LATE_KILL):
                red.append(f"{key}: louder than 0.9.4 {louder}")
        else:
            red.append(f"{key}, step {at}, {was[0]}: 0.9.4 {was[2:]}, now {now[2:]}")
        break
print(f"SYSTEMS {systems['false']} on Windows, {systems['true']} on Linux")
print(f"ENDS {len(old)} orders and {was_said.total()} lines, {sum(named.values())} named, {len(red)} red")
for name, count in named.items():
    print(f"NAMED {count} orders: {name}")
for (cause, linux), count in sorted(defaults.items()):
    print(f"DEFAULT {count} orders on {'Linux' if linux == 'true' else 'Windows'}: {cause}")
for (cause, linux), count in sorted(starts.items()):
    print(f"PLAYING {count} steps on {'Linux' if linux == 'true' else 'Windows'}: {cause}")
for line in red:
    print(f"RED {line}")
sys.exit(bool(red))
