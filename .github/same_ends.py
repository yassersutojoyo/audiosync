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
# What an output ends at in both versions.
CONTROLS = {"slid 1, a quit": 0.9, "slid 3, a kill, back to 0.25 after the late read": 0.25}
SCENE = re.compile(
    r"LEVEL \S+ scene (.*), linux (true|false), (.*?): master.*?default (.*?), running"
    r".*?playing (\[.*?\]), started.*?levels \[(.*?)\], other port (\S+?),"
)
ORDER = re.compile(r"SAME \S+ (\d+) (true|false) \d+ (.*?): \[([^\]]*)\] (\S+) (\[.*\])")


def read(path):
    orders, others = collections.OrderedDict(), collections.Counter()
    cleared = False
    with open(path, encoding="utf-8", errors="replace") as log:
        for line in log:
            cleared |= line.startswith("CLEARED ")
            if found := SCENE.match(line):
                name, linux, act, default, playing, levels, port = found.groups()
                levels = f"{levels}, {port}"
            elif found := ORDER.match(line):
                name, linux, act, levels, default, playing = found.groups()
            else:
                if line.startswith("LEVEL "):
                    others[line.split(" ", 2)[2]] += 1
                continue
            speakers = sorted(re.findall(r'\.([\w-]+)"', playing))
            levels = [float(level) for level in levels.split(", ")]
            orders.setdefault((name, linux), []).append((act, default, levels, speakers, cleared))
            cleared = False
    return orders, others


def other_default(linux, steps):
    """The causes of a default output other than in 0.9.4, and the first step without one."""
    causes, picked, cleared, held = set(), False, False, False
    for at, (was, now) in enumerate(steps, 1):
        act = was[0]
        picked |= act.startswith(("Default(", "DefaultNow("))
        held |= act.startswith(("Kill", "Quit")) and act.endswith("(true)")
        cleared |= now[4]
        if was[1] == now[1]:
            continue
        if held and "cable" in was[1] and not was[3]:
            causes.add(READ_LATE)
        elif linux and not picked and cleared:
            causes.add(CLEARED)
        else:
            return causes, f"step {at}, {act}: default 0.9.4 {was[1]}, now {now[1]}"
    return causes, None


(old, was_said), (new, now_said) = read(sys.argv[1]), read(sys.argv[2])
named, defaults, red = collections.Counter(), collections.Counter(), []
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
print(f"ENDS {len(old)} orders and {was_said.total()} lines, {sum(named.values())} named, {len(red)} red")
for name, count in named.items():
    print(f"NAMED {count} orders: {name}")
for (cause, linux), count in sorted(defaults.items()):
    print(f"DEFAULT {count} orders on {'Linux' if linux == 'true' else 'Windows'}: {cause}")
for line in red:
    print(f"RED {line}")
sys.exit(bool(red))
