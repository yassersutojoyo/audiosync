"""Fails where an output's volume differs between two logs of the same orders (this branch only)."""
import atexit
import builtins
import collections
import contextlib
import io
import itertools
import math
import os
import re
import subprocess
import sys

told_red, leaves = [], []


def print(*what, **how):
    """What it prints as red, kept for the last line."""
    if what and sys.stdout is sys.__stdout__ and str(what[0]).startswith("RED "):
        told_red.append(str(what[0]).split("\n", 1)[0])
    builtins.print(*what, **how)


@atexit.register
def tell_why():
    """The last line of a red run, whether or not a line of it is red."""
    if leaves and not leaves[0]:
        return
    kinds = collections.Counter(what for line in told_red for what in ("NOT COMPARED", "UNMET", "ROWS", "MISSING") if f"{what} " in line[:60] or what == "UNMET" and "PREMISE NOT MET" in line)
    said = f"{len(told_red)} RED lines, {dict(kinds) or 'no row missing and no premise unmet'}, the first: {told_red[0][:240]}" if told_red else "NO LINE OF IT SAYS WHY"
    print(f"WHY RED: {'the judge broke off, ' if not leaves else ''}{said}")


def leave(bad):
    leaves.append(bool(bad))
    sys.exit(bool(bad))


def tests_in(path):
    """The names of the tests a log says it ran."""
    with open(path, encoding="utf-8", errors="replace") as log:
        return {got[1] for line in log if (got := re.match(r"test \S*::(\w+) ", line))}


def tell_compared(was, now, how):
    """The one line every judge ends with: the rows of each version and how finely their whole course was compared."""
    scenes = ", ".join(sorted(tests_in(sys.argv[2]))) or "no test named"
    print(f"{'RED ' if not was or not now else ''}COMPARED {scenes} | 0.9.4 {was} rows | ours {now} rows | {how}")


def not_compared(was, now):
    """Each row that one version alone played."""
    for name in sorted(was.keys() ^ now.keys(), key=str):
        print(f"RED NOT COMPARED, twin {name} missing in {'ours' if name in was else '0.9.4'}")
    return was.keys() != now.keys()


LATE = "a settings file read late lowers a level a crash left at once (S525)"
LATE_KILL = "a slider moved back to the level a late read lowered to keeps the level last played"
PICKS = "on Linux the system picks its own default again, so the key moves another output (S477)"
NAMED = {
    "slid 2, a kill, back to 0.2 after the late read": LATE_KILL,
    "slid 2, a kill, back to 0.2 before the late read": LATE,
    "slid 3, a kill, back to 0.25 after the late read": LATE,
    "slid 3, a kill, back to 0.25 before the late read": LATE,
    "1390 saved": LATE,
    "drawn 39236": LATE,
    "late read after a crash": LATE,
}
CLEARED = "the default none picked is left to the system again (S477, 24e3f5207)"
READ_LATE = "a default held at a crash comes back once the settings file reads (S469, c3e100380)"
KEPT_ON = "an AirPlay speaker on over a quit stays on, 0.9.4 saves it as off (38e943b9d, CHANGELOG)"
KEPT_ON_DEFAULT = "the default stays the silent output for the speaker kept on over the quit"
PORT = "0.9.4 plays an output moved to another port and the computer's own sound at once for a poll (S522)"
WAITS = "a speaker where the computer plays starts a look later, and the computer plays elsewhere than in 0.9.4"
RESTARTS = "after a launch, a speaker that asks for a code starts the others in 0.9.4 only"
JOINED = "a speaker that joins a zone keeps the level heard, in 0.9.4 the zone turns it down (S518)"
ROW = 0.6**3
DEN = {"02005E005301"}
LOFT = {"02005E005302"}
IDS = ["speakers", "headset", "desk", "desk-moved"]
# What an output ends at in both versions.
CONTROLS = {"slid 1, a quit": 0.9, "slid 3, a kill, back to 0.25 after the late read": 0.25}
# The replug rows with the speakers left plugged in, his level in the stream and the one found before it, which both give back after the Stop.
LEFT_IN = {**dict.fromkeys(("50001", "50011", "50020"), (0.37, 0.9)), **dict.fromkeys(("50031", "50131"), (0.9, 0.2))}
# Unplugged while the copy plays, found at 0.20 and set to 0.90: the name of a level given back after a replug falls if ours is louder here.
MIRRORS = {"50030", "50130"}
# The level both versions read after the replug and after the next Stop, by row: the mirror's, and 0.90 where 50002 is unplugged a look sooner or later.
RULED = {str(base + row): level for base in (50_000, 50_100) for row, level in ((30, 0.2), (60, 0.9), (61, 0.9), (62, 0.9), (63, 0.9))}
# The mirror unplugged between the Stop and the next look, after the put-back, and with the Stop at once: both versions' levels are printed alone.
MIRRORS_TOLD = {str(base + row) for base in (50_034, 50_134) for row in range(3)}
# Unplugged while it streams, then a Stop and a quit or a kill, replugged, his 0.50 and one more stream.
QUIT_OWED = {"50037", "50038", "50137", "50138"}
# The replug with a quit before the stream's look, by the row with the unplug in the stream whose end rules it.
OWED_BY_TWIN = {"50033": "50037", "50133": "50137"}
OWED_AT_THE_END = "a level owed since before a quit goes back at the next Stop, as 0.9.4 does where the unplug came in the stream"
# Order 226 with the file readable from the start and the stream begun just before his pick.
READ_226 = {"50044", "50144"}
# The same with a wait between his pick and the unplug.
READ_AND_WAITED = {"50045", "50145"}
# Order 226 where his pick comes before 0.9.4's first look at the stream, as drawn and with 3500 ms after it.
# How long the output he picked sounds in ours alone, and then the speakers, in ms.
PICKED_SOONER = {"226": (0, 8500), **dict.fromkeys(("50040", "50140"), (0, 500)), **dict.fromkeys(("50043", "50143", "50045", "50145"), (3500, 500))}
PICK_KEPT = ("with the settings file read late, his pick comes in the look ours took the silent output in and before 0.9.4 has: "
             "ours plays the computer's own sound on it at its own level until the unplug, then on the speakers at his level until the Stop")
PICK_KEPT_READABLE = ("with the settings file readable, his pick comes in the look of the Start, and 0.9.4 goes back to the silent output: "
                      "ours plays the computer's own sound on it at its own level until the unplug, then on the speakers at his level until the Stop")
# With 600 ms before that pick and the copy 0.9.4 leaves out there: how long ours plays it, in ms.
COPY_BEFORE_PICK = {"50141": 600}
COPY_KEPT = "ours took the silent output before his pick and plays the copy there at Master times the speaker's level until he picks"
# The system's move back by row: the loudest level he hears by it, and for how many ms; the last three also with a stream in between.
DEFAULT_OUTS = {"50130": (0.2, 1500), "50133": (0.5, 600), "50134": (0.2, 1500), "50136": (0.2, 1500),
                "50132": (0.9, 11600), "50137": (0.9, 11600), "50138": (0.9, 11600)}
STREAM_BETWEEN = {"50132", "50137", "50138"}
# The steps an output he had comes back in, its volume untouched by ours, first and last as the log counts them.
COMES_BACK = {"427": (25, 29), "522": (13, 18)}
# The steps after streaming where the computer's own sound plays in ours alone.
AFTER_STREAMING = {"521": (17, 26), "498": (34, 34), "538": (37, 38)}
# Those of them after a kill or a quit, where ours has given back what 0.9.4 still owes.
OWED_BACK = {"521", "538"}
OWED_NOW = "no stream since a kill or a quit: ours gave back the level 0.9.4 still owes there, not above his last, and the computer's own sound plays at it"
OWN_AFTER = "streaming is over in both, and the output plays at the level both read there, not above his last"
STOPS_ALONE = {"50172"}
STOPS_NOW = "ours stops after the last Off, 0.9.4 runs on, without a silent output on Linux; he hears the same at every step"
DEFAULT_OUT = "with no stream, the output both versions had last as the default is plugged in again and the system goes back to it"
# The rows below name their steps, first and last as the log counts them, and every bound of a step is in the function beside its name.
KEEPS_HIS = {"477": ("desk", 41, 41), "27704": ("desk", 39, 41)}
KEEPS_NAME = "the output stands at his own last level there, 0.9.4 went back to the one before it; the copy is no louder a gain than 0.9.4's"
AWAY = {"582": (28, 41)}
AWAY_NAME = "ours has its silent output as the default where 0.9.4 has the headset, and plays nothing but a copy on the headset, no louder than 0.9.4 there and silent from his Mute on"
LEVEL_KEPT = {"592": (25, 27), "50181": (25, 27)}
LEVEL_KEPT_NAME = "after a kill, the default was unplugged and ours leaves the next one to Linux; what ours wrote there is the level it read"
SOONER_TO_MUTE = {"307": (13, 14)}
SOONER_TO_MUTE_NAME = "ours starts the copy at most one look sooner, at no more than 0.9.4's Master and row, until his Mute"
ITS_OWN_KEY = {"314": (24, 24)}
ITS_OWN_KEY_NAME = "his volume key moved each version's own default, every output stands where he or the start left it, and the gain is the same"
# Order 582 where 0.9.4 has the silent output too before the kill, and a stream that gets the computer's own output as its only speaker and loses it.
TAKEN_582 = {"50050", "50150"}
# The found level ours puts back sooner than 0.9.4 after an ordinary Stop: the output and its steps, first and last as the log counts them, on Windows.
SOONER_BACK = {"98": ("desk", 23, 26)}
SOONER_BACK_NAME = ("after an ordinary Stop ours puts the found level back at its next look, 0.9.4 waits for its own copy to fade and puts the same "
                    "one back at most 500 ms later; ours is the quieter one until then")
# The level 0.9.4 still owes there and writes at its next launch, which ours paid at the one before: on Linux.
LAUNCH_EARLY = {"171": ("speakers", 18, 28)}
# The steps where the computer's own sound plays in ours alone at the level both versions read there: on Windows.
READ_IN_BOTH = {"143": ("desk", 36, 41)}
OWN_389 = {"50070", "50071", "50072", "50073", "50170", "50171", "50172"}
# Order 592 with 600 ms after the Start that ours plays a look later: the loudest he may hear on the headset there.
PLAYS_AFTER_A_LOOK = {"50081": 0.0346, "50181": 0.0346}
# The only speaker, his default, on and off again at once or 100 to 600 ms after the On, on Windows and on Linux.
OFF_AGAIN = {str(base + row) for base in (50_082, 50_182) for row in range(13)}
# The same On and Off at once, each at another age of the app's last look.
AGES = {"false": [str(50_084 + row) for row in range(5)], "true": [str(50_184 + row) for row in range(5)]}
ENDS_AT_THE_OFF = ("his default switched on and off again before 0.9.4 on Linux counted it for the session, a look after its copy starts: "
                   "its session runs on there, ours ends at the Off as both do on Windows")
# Order 226 as drawn, and with time before his pick or after it, on each system.
LOOKS_226 = {"226", *(str(base + row) for base in (50_040, 50_140) for row in range(4))}
SCENE = re.compile(
    r"LEVEL \S+ scene (.*), linux (true|false), (.*?): master.*?default (.*?), running"
    r" (\S+), playing (\[.*?\]), started.*?levels \[(.*?)\], other port (\S+?),.* on (\[.*\])"
)
ORDER = re.compile(r"SAME \S+ (\d+) (true|false) \d+ (.*?): \[([^\]]*)\] (\S+) (\[.*\]) on (\[.*\]) gains (\[.*\]) running (\S+)")


def read(path):
    orders, others = collections.OrderedDict(), collections.Counter()
    cleared = False
    with open(path, encoding="utf-8", errors="replace") as log:
        for line in log:
            cleared |= line.startswith("CLEARED ")
            if found := SCENE.match(line):
                name, linux, act, default, running, playing, levels, port, on = found.groups()
                gains = playing
                levels = f"{levels}, {port}"
            elif found := ORDER.match(line):
                name, linux, act, levels, default, playing, on, gains, running = found.groups()
            else:
                if line.startswith("LEVEL "):
                    others[line.split(" ", 2)[2]] += 1
                continue
            gains = {id: float(gain) for id, gain in re.findall(r'\.([\w-]+)", ([-\d.e]+)\)', gains)}
            speakers = sorted(re.findall(r'\.([\w-]+)"', playing))
            if speakers != sorted(gains):
                sys.exit(f"{path}: no gain in {line}")
            levels = [float(level) for level in levels.split(", ")]
            on = set(re.findall(r'"([^"]*)"', on))
            step = (act, default, levels, speakers, cleared, on, running == "true", gains)
            orders.setdefault((name, linux), []).append(step)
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


def restarted(steps, at):
    """Whether a speaker that asks for a code began a session in 0.9.4 alone since the launch."""
    since = max((i for i in range(at + 1) if steps[i][0][0].startswith("Quit")), default=None)
    if since is None:
        return False
    acts = [was[0] for was, _ in steps[: at + 1]]
    asked = any(act.startswith("Loft { asks: true") for act in acts)
    was, now = steps[at]
    alone = was[5] == now[5] and not LOFT & now[5]
    return asked and alone and not {"Start", "Stop"} & set(acts[since:]) and was[6] and not now[6]


def loud(one, id):
    """The app's gain for a speaker, times the volume its output reads."""
    return one[7][id] * one[2][IDS.index(id)]


def memory(path):
    """What each step wrote to each output, and the levels found and remembered after it."""
    steps = {}
    with open(path, encoding="utf-8", errors="replace") as log:
        for line in log:
            if got := re.match(r"MEMO \S+ (\d+) (\w+) (\d+) wrote \[(.*?)\] found (.*) remembered (.*) left ", line):
                writes = re.findall(r'\.([\w-]+)", ([\d.e-]+)\)', got[4])
                found, remembered = (
                    {id: float(level) for id, level in re.findall(r'\.([\w-]+)": ([\d.e-]+)', one)}
                    for one in (got[5], got[6])
                )
                steps[got[1], got[2], int(got[3])] = [(id, float(level)) for id, level in writes], found, remembered
    return steps


def choices(path):
    """What each step drew by itself, and the zone and presets it met."""
    steps = {}
    with open(path, encoding="utf-8", errors="replace") as log:
        for line in log:
            if got := re.match(r"CHOSE \S+ (\d+) (\w+) (\d+) (.*)$", line):
                steps.setdefault((got[1], got[2]), {})[int(got[3])] = got[4]
    return steps


def by_writes(key, steps, at, i):
    """Why output `i` reads another level now than in 0.9.4 after step `at`, by what each wrote there."""
    one, two = (side[2][i] for side in steps[at])
    kept = two == (steps[at - 1][1][2][i] if (act := his_act(steps[at], 1, i)) is None else act)
    nothing = [], {}, {}
    sides = [memos.get((*key, at), nothing) for memos in (was_memo, now_memo)]
    before = [memos.get((*key, at - 1), nothing) for memos in (was_memo, now_memo)]
    was_put, now_put = ([level for id, level in side[0] if id == IDS[i]] for side in sides)
    if was_put and not now_put and kept and abs(was_put[-1] - one) < 0.002:
        if abs(before[0][1].get(IDS[i], -1.0) - one) < 0.002 and IDS[i] not in before[1][1]:
            return OWES
    if now_put and abs(now_put[-1] - two) < 0.002 and abs(sides[1][2].get(IDS[i], -1.0) - two) < 0.002:
        return ITS_LAST
    return None


def set_while_it_played(key, steps, at, i):
    """His last level on output `i` before ours paid the found one: the step he set it at, and whether the copy played there then."""
    two = steps[at][1][2][i]
    paid = max((j for j in range(1, at + 1) if any(id == IDS[i] and abs(level - two) < 0.002 for id, level in
                now_memo.get((*key, j), ([], {}, {}))[0])), default=None)
    if paid is None:
        return None
    for j in range(paid, 0, -1):
        act = re.match(r"DeviceLevel\((\d), ([\d.]+)", steps[j][1][0])
        if act and (int(act[1]) == i or act[1] == "3" and steps[j - 1][1][1].endswith("." + IDS[i])):
            found = now_memo.get((*key, j), ([], {}, {}))[1].get(IDS[i], -1.0)
            return j + 1, float(act[2]), paid + 1, steps[j][1][6] and IDS[i] in steps[j][1][3] and abs(found - two) < 0.002
    return None


def unread(steps, at, i, excused, writes):
    """Whether only 0.9.4 reads output `i`, at a level it read before and wrote at this step."""
    was, now = steps[at][0][2][i], steps[at][1][2][i]
    if now != -1.0 or was == -1.0:
        return False
    before = {one[2][i] for one, _ in steps[:at]}
    return i in excused or was in before and any(id == IDS[i] and abs(to - was) < 0.002 for id, to in writes)


def stays(steps, at, i):
    """The found level 0.9.4 alone puts back, right after a start in a fade, where only the computer plays."""
    was, now = steps[at]
    touched = max((j for j in range(1, at) if steps[j][0][0].startswith("DeviceLevel")
                   and steps[j][1][2][i] == now[2][i] != steps[j - 1][1][2][i]), default=None)
    if touched is None or not now[6] or IDS[i] in was[3] + now[3]:
        return None
    if any(one[2][i] != other[2][i] for one, other in steps[touched:at]):
        return None
    begun = max((j for j in range(1, at + 1) if steps[j][1][6] and not steps[j - 1][1][6]), default=0)
    ended = max((j for j in range(1, begun) if steps[j - 1][1][6] and not steps[j][1][6]), default=None)
    if ended is None or any(one[0].startswith("Wait") for one, _ in steps[ended:begun]):
        return None
    return was[2][i] if was[2][i] in {one[2][i] for one, _ in steps[:touched]} else None


def set_before_the_end(steps, at, i):
    """Whether his level dates from the stream before the one that starts in its fade."""
    his = steps[at][1][2][i]
    touched = max(j for j in range(1, at) if steps[j][0][0].startswith("DeviceLevel")
                  and steps[j][1][2][i] == his != steps[j - 1][1][2][i])
    return any(steps[j - 1][1][6] and not steps[j][1][6] for j in range(touched + 1, at + 1))


def set_last(steps, side):
    """The level he set last on each output and at which step; a volume key counts on the output that is the default in that version's own log then."""
    his = {}
    for at, pair in enumerate(steps, 1):
        if act := re.match(r"DeviceLevel\((\d), ([\d.]+)", pair[side][0]):
            for i, id in enumerate(IDS):
                if int(act[1]) == i or act[1] == "3" and pair[side][1].endswith("." + id):
                    his[i] = float(act[2]), at, act[1] == "3"
    return his


def ends_at_his(steps):
    """The outputs that end above 0.9.4 but not above what he set last there in ours, by output: both ends and his level."""
    his, (was, now) = set_last(steps, 1), steps[-1]
    return {i: (was[2][i], now[2][i], *his[i]) for i in his if now[2][i] > was[2][i] + 0.002 and now[2][i] <= his[i][0] + 0.002}


def raised(steps, i, by):
    """The same steps with ours ending `by` higher on output `i`."""
    was, now = steps[-1]
    levels = [level + by * (one == i) for one, level in enumerate(now[2])]
    return [*steps[:-1], (was, (*now[:2], levels, *now[3:]))]


def over_his_level(steps):
    """The first and last step where an output that sounds in ours stands above 0.9.4's level and above the one he set last, by output."""
    his, over = {}, {}
    for at, (was, now) in enumerate(steps, 1):
        if act := re.match(r"DeviceLevel\((\d), ([\d.]+)", now[0]):
            for i, id in enumerate(IDS):
                if int(act[1]) == i or act[1] == "3" and now[1].endswith("." + id):
                    his[i] = float(act[2])
        for i, id in enumerate(IDS):
            sounds = id in now[3] or now[1].endswith("." + id)
            if i in his and sounds and was[2][i] >= 0 and now[2][i] > max(was[2][i], his[i]) + 0.002:
                over.setdefault(i, []).append((at, was[2][i], now[2][i], his[i]))
    return over


def his_act(step, side, i):
    """The level his slider or volume key sets on output `i` in that version, or None."""
    act = re.match(r"DeviceLevel\((\d), ([\d.]+)", step[side][0])
    mine = act and (int(act[1]) == i or act[1] == "3" and step[side][1].endswith("}." + IDS[i]))
    return float(act[2]) if mine else None


def parted_since(key, steps, at, i):
    """Why output `i` has read another level than in 0.9.4 since the step the two parted, if only his own acts moved it after."""
    first = at
    while first and abs(steps[first - 1][0][2][i] - steps[first - 1][1][2][i]) > 0.002:
        first -= 1
    if not first:
        return None
    for side in (0, 1):
        for j in range(first + 1, at + 1):
            level, before = steps[j][side][2][i], steps[j - 1][side][2][i]
            if level != before and his_act(steps[j], side, i) != level:
                return None
    was, now = steps[first]
    one, two = was[2][i], now[2][i]
    hit = [his_act(steps[first], side, i) for side in (0, 1)]
    if was[1] != now[1] and was[0].startswith("DeviceLevel(3, "):
        kept = [side[2][i] == (steps[first - 1][n][2][i] if hit[n] is None else hit[n]) for n, side in enumerate((was, now))]
        return KEY_SINCE if all(kept) and (hit[0] is None) != (hit[1] is None) else None
    if (key[0], key[1]) == ("98", "false") and IDS[i] == SOONER_BACK["98"][0]:
        return SOONER_BACK_NAME if sooner_back(key, steps, at)[0] else None
    if lowered_early(key, steps, first, i):
        return LATE
    nothing = [], {}, {}
    (was_put, was_found, _), (now_put, now_found, _) = (memos.get((*key, first), nothing) for memos in (was_memo, now_memo))
    puts = [[level for id, level in put if id == IDS[i]] for put in (was_put, now_put)]
    looked = any(one[0].startswith("Wait") for one, _ in steps[first : at + 1])
    if puts[1] and not puts[0] and not looked and abs(puts[1][-1] - two) < 0.002 and abs(was_found.get(IDS[i], -1.0) - two) < 0.002 and IDS[i] not in now_found:
        return FOUND_FIRST
    his, played = set_last(steps[: first + 1], 1).get(i), [j for j in range(first) if any(IDS[i] in side[3] for side in steps[j])]
    if puts[0] and not puts[1] and his and two == his[0] and his[1] - 1 > max(played, default=-1) and steps[his[1] - 1][1][6]:
        return IN_THE_WAIT
    return None


def begins(steps, at, side, i):
    """The steps where a version's copy began to play on output `i`."""
    plays = [IDS[i] in step[side][3] for step in steps[: at + 1]]
    return [j for j, now in enumerate(plays) if now and not (j and plays[j - 1])]


def cause_of(steps, at, i):
    """Why output `i` reads another level than in 0.9.4, from what both versions did."""
    was, now = steps[at]
    act, one, two = was[0], was[2][i], now[2][i]
    if set_to := re.match(r"DeviceLevel\(3, ([\d.]+)", act):
        heard = [side[1].split(".")[-1] for side in (was, now)]
        reads = [side[2][IDS.index(id)] for side, id in zip((was, now), heard) if id in IDS]
        if was[1] != now[1] and all(read in (float(set_to[1]), -1.0) for read in reads):
            return MOVES_OTHER
    ended = not was[6] and not now[6]
    held = any(step[0][0].startswith(("Kill(true", "Quit(true")) for step in steps[: at + 1])
    before = {side[2][i] for step in steps[:at] for side in step}
    if held and ended and two < one and two in before and act.startswith(("ReadFile", "Kill", "Quit")):
        return LATE
    if IDS[i] in now[3] and IDS[i] not in steps[at - 1][1][3]:
        touched = max((j for j in range(1, at) if steps[j][0][0].startswith("DeviceLevel")
                       and steps[j][1][2][i] == two != steps[j - 1][1][2][i] and steps[j][1][6]), default=None)
        if touched is not None:
            over = next((j for j in range(touched + 1, at) if not steps[j][1][6]
                         or steps[j][0][0] == f'Off("{{0.0.0.00000000}}.{IDS[i]}")'), None)
            if over and not any(step[0][0].startswith("Wait") for step in steps[touched:over]):
                return AT_THE_END
    plays = [begins(steps, at, side, i) for side in (0, 1)]
    stood = [IDS[i] in side[3] for side in steps[at - 1]]
    # The level each copy found as it last started there.
    noted = [steps[plays[side][-1] - 1][side][2][i] if plays[side] else None for side in (0, 1)]
    if ended and (plays[0] != plays[1] or stood[0] != stood[1] or noted[0] != noted[1]):
        agreed = steps[at - 1][0][2][i], steps[at - 1][1][2][i]
        ends = [{steps[j - 1][side][2][i] for j in plays[side] if j} | {agreed[side]} for side in (0, 1)]
        if one in ends[0] and two in ends[1]:
            return PAID
    return None


ENDED = "the order ends before that look"


def met_again(steps, at, same):
    """Whether both versions agree again by the app's next look, or a stream ends before it."""
    for one, other in steps[at + 1 :]:
        if same(one, other) or not (one[6] and other[6]):
            return True
        if one[0].startswith("Wait"):
            return False
    return ENDED


def default_a_look_apart(steps, at):
    """Whether one version holds the default out already and the other does so by its next look."""
    was, now = steps[at]
    return (
        was[6] and now[6]
        and ("cable" in was[1]) != ("cable" in now[1])
        and met_again(steps, at, lambda one, other: one[1] == other[1])
    )


def waits_there(steps, at, id):
    """Whether output `id` was the computer's own as this stream or its switch began, and plays by the next look."""
    began = max((j for j in range(at + 1) if not steps[j][1][6] or not any(on.endswith("}." + id) for on in steps[j][1][5])),
                default=0)
    return steps[began][1][1].endswith("}." + id) and met_again(steps, at, lambda _, other: id in other[3])


def beside_its_own(steps, at):
    """Why another set of copies plays at step `at`, or None: each output's own reason."""
    was, now = steps[at]
    names = set()
    for id in set(was[3]) ^ set(now[3]):
        on = all(any(name.endswith("}." + id) or name == id for name in side[5]) for side in (was, now))
        there = now[1].endswith("}." + id)
        if not (on and was[6] and now[6]):
            return None
        if id in was[3] and there and was[1] == now[1]:
            names.add(OWN_SOUND)
        elif id in was[3] and waits_there(steps, at, id):
            names.add(FREES if waits_there(steps, at, id) is True else f"{FREES}: {ENDED}")
        elif id in now[3] and not there and was[1] == now[1]:
            met = met_again(steps, at, lambda one, other: id in one[3] or id not in other[3])
            if not met:
                return None
            names.add(SOONER if met is True else f"{SOONER}: {ENDED}")
        else:
            return None
    return names or None


def masters(steps, chose):
    """After each step: his last Master above 0, whether his last act left it muted, and his rows.

    What he does while the settings file can't be read counts once it reads."""
    up, silent, rows, unread, held, presets, told = 100.0, False, {}, False, {}, [], []
    for at, ((act, *_), _) in enumerate(steps):
        if there := re.search(r"presets (\d+)$", chose.get(at, "")):
            presets = presets[: int(there[1])]
        if act.startswith(("Quit", "Kill")):
            unread = act.endswith("(true)")
        elif act == "Mute":
            silent = not silent
        elif act.startswith("Master("):
            level = float(act[7:-1])
            silent = level < 0.5
            up = up if silent else level
        elif act.startswith("Row("):
            speaker, level = act[4:-1].split(", ")
            if int(speaker) < len(IDS) - 1:
                rows = {**rows, IDS[int(speaker)]: float(level)}
        elif act == "SavePreset":
            presets.append((up, silent, rows))
        elif act.startswith("Recall(") and int(act[7:-1]) < len(presets):
            up, silent, rows = presets[int(act[7:-1])]
        told.append((up, silent, rows))
    return told


def muted(steps, chose):
    """The steps where a mute stands otherwise than in 0.9.4, and why, each step judged by itself."""
    lost = unread = launched = pressed = False
    by, his, seen = {}, masters(steps, chose), {}
    for at, (was, now) in enumerate(steps):
        act = was[0]
        if act.startswith(("Quit", "Kill")):
            launched, unread = True, act.endswith("(true)")
        elif act.startswith("ReadFile"):
            unread = False
        elif act in ("Mute", "Master(0.0)"):
            lost |= unread
            pressed |= launched
        elif act.startswith("Master"):
            lost = pressed = False
        if act.startswith(("Row", "Master", "Zone", "Recall", "NewZone", "JoinZone", "LeaveZone", "DeleteZone")):
            seen = {}
        ones = {id: (was[7][id], now[7][id]) for id in set(was[3]) & set(now[3])}
        up, silent, rows = his[at]
        if ones and lost and all(one == 0 < two for one, two in ones.values()):
            # Each sounds as before the mute: as last heard there, or at his Master and row.
            as_before = all(
                abs(two - seen.get(id, -1.0)) < 1e-5 or abs(two - (up * rows.get(id, 60.0) / 1e4) ** 3) < 1e-5
                for id, (_, two) in ones.items()
            )
            if silent:
                by[at] = None, f"MUTE LOST, he muted last, Master {up}"
            elif as_before:
                by[at] = MUTE_READ, f"his Master {up}"
            else:
                by[at] = None, f"not at the gain from before the mute, Master {up}, heard {seen}"
        elif ones and pressed and all(one > 0 and two > 0 for one, two in ones.values()):
            if any(two > one + 1e-5 for one, two in ones.values()):
                ratios = [(two / one) ** (1 / 3) for one, two in ones.values()]
                good = all(abs(ratio - up / 50) < 0.002 for ratio in ratios)
                by[at] = (UNMUTES if good else None), f"his Master {up}, ratios {[round(ratio, 3) for ratio in ratios]}"
        for id, (one, two) in ones.items():
            if two > 0 and by.get(at, ("",))[0] is not None:
                seen[id] = two
    return by


def sound(one):
    """What plays, as volume x gain."""
    parts = [f"{id} {one[2][IDS.index(id)]} x {one[7][id]} = {loud(one, id):.4f}" for id in one[3]]
    return ", ".join(parts) or "none"


def louder(steps, at):
    """The speakers sent more than 0.9.4 sends them, now or a step later, or than it sends any other now."""
    was, now = steps[at]
    for id in now[3]:
        like = next((one for one, _ in steps[at : at + 2] if id in one[3]), None)
        most = like[7][id] if like else max(was[7].values(), default=0.0)
        if now[7][id] <= most + 1e-5:
            continue
        # A copy that starts sooner is held against the one 0.9.4 starts later, if it still does.
        if not like and any(name.startswith(SOONER) for name in beside_its_own(steps, at) or ()):
            heard = next((j for j in range(at, len(steps)) if id in steps[j][0][3] or not steps[j][0][6]), None)
            turned = heard and any(re.match("Mute|Master|Row|Zone|.*Zone|Recall", one[0]) for one, _ in steps[at + 1 : heard + 1])
            if not heard or turned or id not in steps[heard][0][3] or now[7][id] <= steps[heard][0][7][id] + 1e-5:
                continue
        zoned = any(re.match(rf'(Join|New)Zone\(.*\b{id}"', one[0]) for one, _ in steps[: at + 1])
        yield zoned and now[7][id] <= ROW, f"{id} {sound(now)}, 0.9.4 {sound(like or was)}"


GIVEN_BACK = ("after the last speaker the default goes back a little sooner than in 0.9.4, within one fade: ours at the system's "
              "notice, 0.9.4 at its look, to the same output")
PAID_APART = "after the last speaker the same found level goes back a step sooner or later than in 0.9.4, within one fade, and the END is equal"


def within_the_fade(key, steps, at, alike):
    """The step where both versions are alike again after a stream's end, with no start and at most one wait on the way."""
    if key not in now_real or steps[at][0][6] or steps[at][1][6]:
        return None
    if not any(real[key][at - 1][7] for real in (was_real, now_real)):
        return None
    for n in range(at + 1, len(steps)):
        if steps[n][0][6] or steps[n][1][6]:
            return None
        if alike(*steps[n]):
            return n
        if steps[n][0][0].startswith("Wait"):
            return None
    return None


def given_back(key, steps, at):
    """Whether ours alone has given the default back at step `at`, and 0.9.4 gives it to the same output in that fade."""
    was, now = steps[at]
    if "cable" not in was[1] or "cable" in now[1] or not within_the_fade(key, steps, at, lambda one, two: one[1] == two[1]):
        return False
    return was_real[key][at][6]


def paid_apart(key, steps, at, i):
    """Whether both write one found level to output `i` in that fade, one of them later, with an equal END."""
    n = within_the_fade(key, steps, at, lambda one, two: abs(one[2][i] - two[2][i]) <= 0.002)
    if n is None or abs(steps[-1][0][2][i] - steps[-1][1][2][i]) > 0.002:
        return False
    began = max(j for j in range(at) if steps[j][0][6] or steps[j][1][6])
    paid = [{round(level, 2) for j in range(began, n + 1) for id, level in memo.get((*key, j), ([], {}, {}))[0] if id == IDS[i]}
            for memo in (was_memo, now_memo)]
    return len(paid[0]) == 1 and paid[0] == paid[1]


BACK_LATER = "ours ends its stream a moment after 0.9.4 or on the silent output it took first, so its default is back within 500 ms, one fade or look"


def back_later(key, steps, at):
    """Whether ours alone still holds the default at step `at`, its stream just ended, and both have one default again within 500 ms; and why not."""
    was, now = steps[at]
    if key not in now_real or was[6] or now[6] or "cable" in was[1] or "cable" not in now[1]:
        return False, "not ours alone on the silent output after a stream"
    end = at
    while end and not steps[end - 1][1][6]:
        end -= 1
    if not end:
        return False, "no stream of ours ended"
    (_, _, _, _, _, his_on, his_runs, _), ours = steps[end - 1]
    act = steps[end][0][0]
    reads = next((j for j in range(end - 1, 0, -1) if now_real[key][j - 1][1] and not now_real[key][j][1]), None)
    if act.startswith("Off(") and ours[5] == DEN and not his_on and not his_runs:
        why = "the AirPlay speaker kept on over the quit in ours alone was its last"
    elif act == "Stop" and reads and his_runs and "cable" in ours[1] and "cable" not in steps[end - 1][0][1] and clock_between(key, reads, end) <= 500:
        why = "the file was read less than a look before the Stop, and 0.9.4 never took the silent output"
    else:
        return False, f"{act} ends it by no known road"
    again = next((n for n in range(end, len(steps)) if steps[n][0][1] == steps[n][1][1]), None)
    if again is None or clock_between(key, end, again) > 500:
        return False, "no one default again within 500 ms"
    if act != "Stop" and "cable" in steps[again][1][1]:
        return False, "the next stream starts before ours gives the default back"
    for one, two in steps[end:again]:
        if one[1] != was[1] or two[3] or any(abs(a - b) > 0.002 for a, b in zip(one[2], two[2])):
            return False, "another default, a copy or another level meanwhile"
    return True, f"{why}, one default again {clock_between(key, end, again)} ms later at step {again + 1}"


def clock_between(key, first, last):
    """The milliseconds from one step to another by ours' clock, or more than any bound without one."""
    return now_clock[(*key, last)][0] - now_clock[(*key, first)][0] if (*key, first) in now_clock and (*key, last) in now_clock else 1e9


def back_later_planted(key, steps, at):
    """Each fault of such an end, and whether its step is left without the name."""
    again = next(n for n in range(at, len(steps)) if steps[n][0][1] == steps[n][1][1])
    # A Stop's next stream takes the silent output in both, so there the fault is another output than 0.9.4's.
    stuck = steps[at][1][1] if "cable" not in steps[again][1][1] else "}.none"
    change = lambda since, until, other: [(was, other(now)) if since <= n < until else (was, now) for n, (was, now) in enumerate(steps)]
    clock = now_clock[(*key, again)]
    now_clock[(*key, again)] = (clock[0] + 501, *clock[1:])
    late = not back_later(key, steps, at)[0]
    now_clock[(*key, again)] = clock
    return {
        "501 ms more": late,
        "the default never back": not back_later(key, change(again, len(steps), lambda now: (now[0], stuck, *now[2:])), at)[0],
        "a level 0.01 higher": not back_later(key, change(at, again, lambda now: (*now[:2], [level + 0.01 for level in now[2]], *now[3:])), at)[0],
        "a copy still playing": not back_later(key, change(at, again, lambda now: (*now[:3], [IDS[0]], *now[4:])), at)[0],
    }


BACK_SOONER = "his default switched on and off again: ours gives it back sooner than 0.9.4"


def ends_at_the_off(key, steps, at):
    """Whether 0.9.4's session alone runs on at step `at`, since an Off of the headset in order 354 or one of the Linux rows that play it,
    with no Start, Stop or other switch since, and ours no louder anywhere."""
    if key[1] != "true" or key[0] not in OFF_AGAIN | {"354"} or not steps[at][0][6] or steps[at][1][6]:
        return False
    off = next(n for n in range(at, -1, -1) if n == 0 or re.match(r"Start|Stop|On\(|Off\(|Recall|Quit|Kill", steps[n][0][0]))
    if not re.match(r'Off\(".*headset"', steps[off][0][0]) or not all(side[6] for side in steps[off - 1]):
        return False
    was, now = steps[at]
    return now[1] in (was[1], steps[off - 1][1][1]) and all(level <= hears(was)[id] + 5e-4 for id, level in hears(now).items())


def other_default(key, steps):
    """The causes of a default output other than in 0.9.4, and the first step without one."""
    linux = key[1] == "true"
    causes, picked, cleared, held, quit_on = set(), False, False, False, False
    asked = unread = False
    for at, (was, now) in enumerate(steps, 1):
        act = was[0]
        unread = act.endswith("(true)") if act.startswith(("Quit", "Kill")) else unread and not act.startswith("ReadFile")
        picked |= act.startswith(("Default(", "DefaultNow("))
        held |= act.startswith(("Kill", "Quit")) and act.endswith("(true)")
        cleared |= now[4]
        # With its settings file unread the launch shows none on until it reads.
        quit_on |= act.startswith("Quit") and at > 1 and DEN <= now[5] | steps[at - 2][1][5]
        quit_on |= act.startswith("Quit") and kept_over_the_quit(key, at - 1)
        if act.startswith(("Quit", "Kill")):
            asked = False
        asked |= act == "Start" or act.startswith(("On(", "Recall"))
        kept = quit_on and now[5] - was[5] == DEN and was[5] <= now[5]
        if kept:
            causes.add(KEPT_ON)
        elif was[5] != now[5]:
            return causes, f"step {at}, {act}: on in 0.9.4 {sorted(was[5])}, now {sorted(now[5])}"
        if restarted(steps, at - 1):
            causes.add(RESTARTS)
            continue
        if ends_at_the_off(key, steps, at - 1):
            causes.add(ENDS_AT_THE_OFF)
            continue
        if was[6] != now[6]:
            if not kept or not now[6] or not asked:
                return causes, f"step {at}, {act}: a session in 0.9.4 {was[6]}, now {now[6]}"
            causes.add(KEPT_ON_DEFAULT)
        if was[1] == now[1]:
            continue
        if held and "cable" in was[1] and not was[3]:
            causes.add(READ_LATE)
        elif linux and not picked and cleared:
            causes.add(CLEARED)
        elif kept and asked:
            causes.add(KEPT_ON_DEFAULT)
        elif doubled(steps[at - 1 :]):
            causes.add(PORT)
        elif unread and "cable" in was[1] and "cable" not in now[1]:
            causes.add(UNWRITTEN)
        elif default_a_look_apart(steps, at - 1):
            causes.add(LOOKS if default_a_look_apart(steps, at - 1) is True else f"{LOOKS}: {ENDED}")
        elif given_back(key, steps, at - 1):
            causes.add(GIVEN_BACK)
        elif not now[6] and "cable" not in was[1] and linux_picks(key, steps, at - 1)[0]:
            causes.add(LINUX_PICKS)
        elif back_later(key, steps, at - 1)[0]:
            causes.add(BACK_LATER)
        elif key[0] in OFF_AGAIN and not was[6] and not now[6] and "cable" in was[1] and "cable" not in now[1]:
            causes.add(BACK_SOONER)
        else:
            return causes, f"step {at}, {act}: default 0.9.4 {was[1]}, now {now[1]}"
    return causes, None




FOUND_SOONER = ("the copy starts as the app hears of the silent output, 0.9.4 at its next look, so a volume he turns in between is his "
                "change in ours and the level found in 0.9.4, and each version puts back what it found")


LOOK_MS = 500


def spans_of(line):
    """Each level a BESIDE line tells, with when it began."""
    found, at = [], 0
    for level, ms in re.findall(r"(-?[\d.]+) for (\d+) ms", line):
        found.append((at, round(float(level) * 100)))
        at += int(ms)
    return found


def writes_of(line):
    """What the app itself wrote there, and when."""
    return [(int(ms), round(float(to) * 100)) for ms, to in re.findall(r"\((\d+), ([\d.]+)\)", re.search(r"writes \[(.*?)\]", line)[1])]


def end_of(line):
    return round(float(re.search(r"ends at ([\d.]+)", line)[1]) * 100)


def began_at(line):
    """When the copy began, and the level noted as found there."""
    got = re.search(r"its copy after (\d+) ms with Some\(([\d.]+)\) noted", line)
    return (int(got[1]), round(float(got[2]) * 100)) if got else None


def found_sooner(name, was, now):
    """What keeps a row from that cause: Linux, his turn between the two copies' starts and inside one look of the On, and the END the level found."""
    look, turn = re.search(r"a look (\d+) ms after On", name), re.search(r"turned from ([\d.]+) to [\d.]+ after (\d+) ms", name)
    if not look or not name.startswith("switched on, "):
        return None
    look, ours, theirs, faults = int(look[1]), began_at(now), began_at(was), []
    if not name.endswith(", Linux"):
        faults.append("on Windows both start at once, so no row may part")
    if not ours:
        return [*faults, "ours has no copy there"]
    stood = [level for at, level in spans_of(now) if at <= ours[0]][-1]
    steps = [at for (at, level), (_, before) in zip(spans_of(now)[1:], spans_of(now)) if level < before]
    turns = [int(turn[2])] if turn else [at for at in steps if ours[0] <= at < look]
    if look > LOOK_MS or not turns or not all(ours[0] <= at < look for at in turns):
        faults.append(f"OUTSIDE THE WINDOW: he turns it at {turns} ms, ours starts at {ours[0]} ms and 0.9.4 looks at {look} ms")
    if theirs and theirs[0] != look or not theirs and writes_of(was):
        faults.append(f"0.9.4 doesn't start at its look: {theirs}")
    if turn and ours[1] != round(float(turn[1]) * 100) or ours[1] != stood:
        faults.append(f"ours noted {ours[1]} as found, the speaker stood at {stood}")
    if end_of(now) != ours[1] or [level for _, level in writes_of(now)] != [ours[1]]:
        faults.append(f"NOT THE LEVEL FOUND: ends at {end_of(now)} by {writes_of(now)}, found {ours[1]}")
    return faults


HELD_KEY = ("a key held across a restart: every step he pressed counts once in ours, 0.9.4 writes a level over some of them, so ours ends at his level "
            "and those steps alone")
HELD_STEPS = 30


def held_key(name, was, now):
    """What keeps a row from that cause: ours wrote nothing, each change is one step, and END is his level and every step he pressed."""
    got = re.search(r" his ([\d.]+), volume (up|down) held across it", name)
    if not got:
        return None
    his, step, faults = round(float(got[1]) * 100), 1 if got[2] == "up" else -1, []
    theirs, ours = ([b - a for (_, a), (_, b) in zip(side, side[1:]) if a != b] for side in map(spans_of, (was, now)))
    # A second of the key is 30 steps, and the scene's key goes no lower than 0.02.
    pressed = HELD_STEPS + ("a step as the capture opens" in name)
    wanted = min(his + step * pressed, 100)
    if writes_of(now):
        faults.append(f"A WRITE OF OURS: {writes_of(now)}")
    if set(ours) - {step}:
        faults.append(f"A CHANGE THAT IS NO STEP OF HIS: {sorted(set(ours) - {step})}")
    if end_of(now) != wanted or spans_of(now)[-1][1] != wanted:
        faults.append(f"NOT HIS STEPS ALONE: ends at {end_of(now)}, his {his} and {pressed} steps are {wanted}")
    if len(ours) not in (theirs.count(step), theirs.count(step) + (end_of(was) == 2)):
        faults.append(f"{len(ours)} steps after the change, {theirs.count(step)} in 0.9.4")
    return faults


SET_LAST = ("he sets a level after the Off and 0.9.4 puts the found one over it at a later look; ours has given the found one back at the Off, "
            "so his stays")
OFF_IN_FADE = ("on Windows 0.9.4 looks at the default every 3 s, so an Off sooner after his pick finds its copy still there and goes on at his level; "
               "ours ended that copy at the pick and the Off gave the found level back")


def looked_after(path):
    """How long after his pick each row's app first read that default; None where it never did."""
    with open(path, encoding="utf-8", errors="replace") as log:
        found = (re.match(r"LOOKED \S+ (.*?) \| (never|\d+)", line) for line in log)
        return {one[1]: None if one[2] == "never" else int(one[2]) for one in found if one}


def before_the_look(got, name, there, on=0):
    """What keeps an Off, or with `on` the On that many ms after it, from falling between his pick of the default and 0.9.4's look at it."""
    picked, look, faults = int(got[3]), looked_after(sys.argv[1]).get(name), []
    if got[5] != "Windows":
        faults.append("on Linux no row may part")
    if look is None or picked + on >= look:
        faults.append(f"FOR A RULING: OUTSIDE THE WINDOW, the {'On' if on else 'Off'} {picked + on} ms after his pick, 0.9.4 looked {'at no printed time' if look is None else f'{look} ms after it'}")
    if got[4] != "playing" or there.get(name) != "still there at the Off":
        faults.append(f"OUTSIDE THE WINDOW: picked while {got[4]}, 0.9.4's copy {there.get(name)}")
    return faults


def switched_back_on(name, was, now, there):
    """What keeps an Off and On from one of those two causes."""
    got = OFF_ON.match(name)
    on = got and re.search(r"On (\d+) ms after Off", got[1])
    if not on:
        return None, None
    faults = ["on Linux no row may part"] if got[5] != "Windows" else []
    if set_to := re.search(r"he sets ([\d.]+)", got[1]):
        his = round(float(set_to[1]) * 100)
        at = next((at for at, level in spans_of(now) if level == his), None)
        if end_of(now) != his or at is None or any(ms >= at for ms, _ in writes_of(now)):
            faults.append(f"NOT HIS LAST LEVEL: ends at {end_of(now)}, he set {his} at {at} ms, ours wrote {writes_of(now)}")
        if not any(at is not None and at < ms <= int(on[1]) and level == round(float(got[2]) * 100) for ms, level in writes_of(was)):
            faults.append(f"0.9.4 puts no found level over his before the On: {writes_of(was)}")
        return SET_LAST, faults
    found = round(float(got[2]) * 100)
    faults = before_the_look(got, name, there, int(on[1]))
    if end_of(now) != found or writes_of(now) != [(0, found)]:
        faults.append(f"NOT THE LEVEL FOUND: ends at {end_of(now)} by {writes_of(now)}, found {found}")
    return OFF_IN_FADE, faults


def louder_end(name, was, now, there):
    """The cause of an END above 0.9.4's, and what takes the row past its bound."""
    if "ends at" not in was:
        return None, []
    for cause, faults in ((FOUND_SOONER, found_sooner(name, was, now)), (HELD_KEY, held_key(name, was, now)), switched_back_on(name, was, now, there)):
        if faults is not None:
            return cause, faults
    return None, []


def set_off(path):
    with open(path, encoding="utf-8", errors="replace") as log:
        found = (re.match(r"SETOFF \S+ (.*?) \| looked (\w+) \| first (\S+)(.*?) \| end (\S+ \S+ .*?) \| his (\S+) \| (.*)$", line.strip()) for line in log)
        return {one[1]: (one[2] == "true", one[3], one[5], one[4], one[7], one[6]) for one in found if one}


def defaults_since_the_off(path):
    """Each clock scene's defaults in turn since the Off, and when each came."""
    found = {}
    with open(path, encoding="utf-8", errors="replace") as log:
        for line in log:
            if got := re.match(r"CLOCK \S+ (Off at .*, (?:Linux|Windows)): Off$", line.rstrip()):
                found[got[1]] = []
            elif (got := re.match(r"CLOCK \S+ (Off at .*, (?:Linux|Windows)): (\d+) ms: .*?default (\S+),", line)) and got[1] in found:
                name = got[3].rsplit(".", 1)[-1]
                if not found[got[1]] or found[got[1]][-1][0] != name:
                    found[got[1]].append((name, int(got[2])))
    return found


WAIT = re.compile(r"WAIT \S+ (the default moved by (\w+), .*?, (?:Linux|Windows)) \| (.*?), switched (\w+) \| moved by \[(.*?)\], went \[(.*?)\] \| "
                  r"streams (\w+), kept as his pick (\w+), the copy (.*?) \| settled ([\d.]+) (.*?), default (\S+) \| peak ([\d.]+) \| (.*?) \| "
                  r"after the Stop ([\d.]+) (.*?), speakers at ([\d.]+), default (\S+), peak ([\d.]+) \| (.*?) \| "
                  r"own \[(.*?)\] until (\d+) ms \| found \[(.*?)\]$")
DROP = re.compile(r"DROP \S+ ((\w+), the last speaker (\w+), back after (\d+) ms, Master (\d+), (\d+) ms after a look at the default, \w+) \| "
                  r"own \[(.*?)\] until (\d+) ms \| the copy (?:after (\d+) ms|never) \| settled ([\d.]+) (.*?), default (\S+) \| moved by \[(.*?)\], went \[(.*?)\] \| "
                  r"after the Stop ([\d.]+), default (\S+) at ([\d.]+), his pick (yes|no|none picked), last by (.*?) \| found \[(.*?)\] \| (.*?) \| (.*)$")
LAST = re.compile(r"LAST \S+ (.*?, (?:Linux|Windows)) \| (\d+) ms at ([\d.]+), from (.*?) to (.*?) \| the app's own (\d+) ms \| the level back (.*?) \| went \[(.*?)\] \| ends at (.*)$")

PLAIN = re.compile(r"PLAIN \S+ (.*?, (?:Linux|Windows)) \| (.*)$")
ONE_APP = re.compile(r"ONEAPP \S+ (one app, moved by (\w+) .*?, (?:Linux|Windows)) \| (.*)$")


skips = collections.Counter()


def skip(check, why):
    """A row a name's check does not take, counted with the reason; the check gives no name."""
    skips[check, why] += 1


@atexit.register
def tell_skips():
    if not skips:
        print("SKIPPED 0 rows by any name's check")
    for (check, why), count in sorted(skips.items()):
        print(f"SKIPPED {count} rows by {check}: {why}")


def rows_like(row, path):
    with open(path, encoding="utf-8", errors="replace") as log:
        return {got[1]: got.groups() for line in log if (got := row.match(line.rstrip()))}


def own_of(said):
    """Each output the computer's own sound played on: for how many ms, and how high it read."""
    return {name: (int(ms), float(read)) for name, ms, read in re.findall(r"([\w-]+) (\d+) ms at ([\d.]+)", said)}


def found_of(said):
    return {name: float(read) for name, read in re.findall(r"([\w-]+) (-?[\d.]+)", said)}


def total(own):
    return sum(ms for ms, _ in own.values()), max((read for _, read in own.values()), default=0.0)


HIS = 0.9 * ROW
SOONER_COPY = "on Linux the copy starts before 0.9.4's first look after a start, at his Master, 0.19 and 400 ms at most, and the END is equal"
FOUND_THERE = "Linux chooses the output (DEFAULT-OUT A), at that output's found level at most"
GIVEN_AT = "the computer's own sound is given back (HEARD-634 A), at the level the output stood at then, until the first start after the file reads"
NO_NUMBER = "NO NUMBER GIVEN"
# The found level of each output of the clock scenes.
FOUND = {"speakers": 0.5, "headset": 0.6, "desk": 0.4, "cable": 0.0}
bounds, over_bounds = {}, collections.Counter()


def way(one, two):
    """Each 100 ms where ours is louder: how loud, 0.9.4 there, and what plays."""
    return [(b[0], a[0], b[1]) for a, b in zip(rows_of(one), rows_of(two)) if b[0] > a[0] + 0.002]


def less(one, two):
    """Each 100 ms where ours is quieter: when, what 0.9.4 plays there and what ours does."""
    return [(at * 100, a, b) for at, (a, b) in enumerate(zip(rows_of(one), rows_of(two))) if b[0] < a[0] - 0.002]


UNCAUSED = "PARTS WITHOUT A CAUSE"


def sooner_at(name, his, ends):
    """The level a copy may start at sooner: his Master, on Linux and with an equal END only."""
    return min(his, HIS) if name.endswith(", Linux") and abs(float(ends[0]) - float(ends[1])) <= 0.002 else None


def held_to(name, one, two, copy_at, cause=None, level=None, most=None):
    """The faults of the 100 ms where ours is louder. A copy that starts sooner has his level and 400 ms; anything else
    needs a cause with a level and a length, and without a number it is red and says so."""
    over = way(one, two)
    if not over:
        return []
    loud, there, what = max(over)
    ms, copies = len(over) * 100, all("own sound" not in what for _, _, what in over)
    if copies and copy_at is not None:
        cause, level, most = SOONER_COPY, copy_at, 400
    said = f"{name}: ours louder for {ms} ms, up to {loud:.4f} for {there:.4f}, {what}"
    if cause is None:
        return [f"LOUDER {said}: no cause"]
    if level is None:
        over_bounds[cause] += 1
        return [f"{NO_NUMBER} {said}: {cause}"]
    count, worst, longest_yet, _ = bounds.get(cause, (0, 0.0, 0, 0))
    bounds[cause] = count + 1, max(worst, loud), max(longest_yet, ms), max(bounds.get(cause, (0, 0, 0, 0.0))[3], level)
    if loud > level + 0.002 or most is not None and ms > most:
        return [f"OVER ITS BOUND {said}, allowed {level:.4f} for {'the step' if most is None else f'{most} ms'}: {cause}"]
    return []


def tell_bounds():
    for cause, (count, worst, ms, level) in sorted(bounds.items()):
        print(f"BOUND {count} rows, at most {worst:.4f} for {ms} ms, allowed up to {level:.4f}: {cause}")
    for cause, count in sorted(over_bounds.items()):
        print(f"{NO_NUMBER} {count} rows: {cause}")


HEARS_IT = ("the system tells ours that the last speaker left and it gives the default back at once, 0.9.4 at its next look; the speaker is back before that look, "
            "so only ours plays the computer's own sound, at the found level, for the drop and 10 ms at most")
PICK_LOST = ("the speakers were back before 0.9.4 looked, so it never saw that drop and his pick is back after the Stop; ours heard of it, "
             "so the desk plays then, at its found level")
EITHER_END = ("the speakers were gone as he picked them on Linux: 0.9.4 sets the desk for good, ours leaves his pick, and either end is fine, "
              "at its found level")
BACK_AT_ONCE = ("the system tells ours at once that the speaker left and is back, so its copy plays there with the default on the silent output; "
                "0.9.4 plays the computer's own sound until its next look, or on")
LINUX_CHOOSES = "he never picked a default: ours leaves it to Linux, whose own choice has another found level than the output 0.9.4 sets, and not for longer"


def own_cause(one, two):
    """Why the computer's own sound past Master plays longer or louder than in 0.9.4, its outputs at their found levels."""
    was, now, found = own_of(one[20]), own_of(two[20]), found_of(two[22])
    if any(read > found[name] + 0.002 for name, (_, read) in now.items()):
        return skip("HEARS IT and LINUX CHOOSES", "above the found level")
    first, away = re.match(r"(\w+) at (\d+) ms", two[5]), re.search(r"back after (\d+) ms", two[2])
    if not was and one[3] == "true" and not one[5] and first and int(first[2]) <= 60 and two[4].startswith("the app") and away and total(now)[0] <= int(away[1]) + 10:
        return HEARS_IT
    if "picked before false" in one[0] and two[4].startswith("the app clears it, the system chooses") and one[4].startswith("the app sets") and total(now)[0] <= total(was)[0]:
        return LINUX_CHOOSES
    return skip("HEARS IT and LINUX CHOOSES", "not the drop alone and not Linux's own choice")


def quieter_waits(name, one, two):
    """Why the computer's own sound is not heard where 0.9.4 plays it in the wait, by when each took the silent output; none where it does not show."""
    causes, left = [], []
    took = [re.search(r"cable at (\d+) ms", side[5]) for side in (one, two)]
    ours_at = int(took[1][1]) if took[1] else 0 if "default cable before the move" in two[2] else None
    theirs_at = int(took[0][1]) if took[0] else float("inf")
    for at, a, b in less(one[13], two[13]):
        own = "own sound" in a[1] and ("own sound" not in b[1] or b[0] < a[0])
        if own and ours_at is not None and ours_at <= 160 and ours_at < theirs_at and at < theirs_at:
            causes.append(BACK_AT_ONCE)
        else:
            left.append(f"at {at} ms {b[1]}, 0.9.4 {a[1]}")
    for at, a, b in less(one[19], two[19]):
        if "moved by Linux, picked before false" in name and one[17] != two[17] and "own sound" in a[1] and "own sound" in b[1]:
            causes.append(FOUND_THERE)
        elif "moved by Linux, picked before true" in name and own_cause(one, two) == HEARS_IT and (one[15], two[15]) == ("own sound on speakers", "own sound on desk"):
            causes.append(PICK_LOST)
        else:
            left.append(f"at {at} ms after the Stop {b[1]}, 0.9.4 {a[1]}")
    return sorted(set(causes)), left


HEARD_IT_GO = ("the system told ours that the last speaker left, so ours took the silent output again as it was back and gives his pick back "
               "after its own fade; 0.9.4 never looked while it was gone and left his pick playing")


def silent_from(spans):
    """How long nothing local plays from the start on, in ms."""
    first = next((at for at, (_, what) in enumerate(rows_of(spans)) if what != "nothing local"), None)
    return first * 100 if first is not None else -1


CONTROL = ", back after 600 ms"
PLACE = re.compile(r"the last speaker \w+|, \d+ ms after a look|" + CONTROL)


def heard_it_go(name, was, one, two, left, saw, sees):
    """What the log says of a row where only ours heard the last speaker go and took the silent output again, and what keeps it from
    the family rule: ours silent no longer after the Stop than 0.9.4's rows of the same fade that saw the speaker go."""
    if not all("after the Stop nothing local" in said for said in left):
        return skip("the family rule after a drop", "it parts elsewhere than in a silence after the Stop")
    if "cable at" not in two[5]:
        return skip("the family rule after a drop", "ours did not take the silent output again")
    if "cable at" in one[5]:
        return skip("the family rule after a drop", "0.9.4 took the silent output again too")
    all_was = rows_like(WAIT, sys.argv[1])
    seen = [old for old, side in all_was.items() if PLACE.sub("", old) == PLACE.sub("", name) and "cable at" in side[5]]
    told = [old for old in seen if saw.get(old) and all(saw[old])]
    placed = [old for old in told or seen if re.search(r"\d+ ms after a look", old)[0] in name and CONTROL in old]
    lengths = sorted({silent_from(all_was[old][19]) for old in placed or told or seen})
    ours, whys = silent_from(two[19]), []
    if not sees.get(name) or not all(sees[name]):
        whys.append("ours has no log line of its own that it saw the speaker go")
    if not told:
        whys.append("no row of 0.9.4 with this fade has a log line of its own that it saw the speaker go")
    if lengths and ours > lengths[-1]:
        whys.append(f"SILENT LONGER THAN THE CONTROL: {ours} ms, 0.9.4 {lengths[-1]} ms")
    if (one[14], one[15], one[17]) != (two[14], two[15], two[17]):
        whys.append(f"the END: {two[14]} {two[15]}, 0.9.4 {one[14]} {one[15]}")
    if sorted(int(re.match(r"at (\d+) ms", said)[1]) for said in left) != list(range(0, ours, 100)):
        whys.append("ours is quieter past its own silence too")
    return (f"switched {two[3]}, went [{two[5]}], 0.9.4 switched {one[3]}, went [{one[5]}]; silent {ours} ms after the Stop, 0.9.4's {len(told)} rows "
            f"by its own log and {len(seen)} by the output, {lengths} ms"), whys


def judge_waits(was, now):
    """The computer's own sound past Master is never louder nor longer than in 0.9.4 but for an asserted cause, nor is what plays on."""
    counts, causes, elsewhere, wrong = collections.Counter(), collections.Counter(), collections.Counter(), False
    either_ends = 0
    saw, sees = drops_read(sys.argv[1]), drops_read(sys.argv[2])
    was = {name: side for name, side in was.items() if CONTROL not in name}
    wrong = not_compared(was, now)
    for name in sorted(was.keys() & now.keys()):
        one, two = was[name], now[name]
        owns = [total(own_of(side[20])) for side in (one, two)]
        more = owns[1][0] > owns[0][0] or owns[1][1] > owns[0][1] + 0.002
        cause = own_cause(one, two) if more else None
        reds = []
        if more and not cause:
            reds.append(f"the computer's own sound past Master for {owns[1][0]} ms at {owns[1][1]:.2f}, 0.9.4 {owns[0][0]} ms at {owns[0][1]:.2f}")
        if float(two[9]) > float(one[9]) + 5e-4:
            reds.append(f"plays on at {two[9]}, 0.9.4 at {one[9]}")
        if two[8] == "never" != one[8]:
            reds.append("the copy never comes back")
        chosen = "picked before false" in name and two[4].startswith("the app clears it, the system chooses")
        # Each of Linux's own choices is held to the found level of the output it is.
        there = max((found_of(two[22])[re.search(r"own sound on (\w+)", what)[1]] for spans in (13, 19) for _, _, what in way(one[spans], two[spans])
                     if "own sound" in what), default=0.0)
        over = way(one[13], two[13])
        beside_it = max((float(re.search(r"copy on speakers x ([\d.]+)", what)[1]) for _, _, what in over if "copy on speakers" in what), default=0.0)
        reds += held_to("while it streams", one[13], two[13], sooner_at(name, float(two[9]), (one[9], two[9])),
                        FOUND_THERE if chosen else cause, there + 0.5 * beside_it if chosen or cause == HEARS_IT else None)
        if cause == HEARS_IT:
            print(f"HEARD THE DROP {name}: ours own sound [{two[20]}], {two[2].rsplit(', ', 1)[1]}, END {two[14]} on the {two[17]}, 0.9.4 {one[14]} on the {one[17]}")
        either = ("moved by Linux, picked before true, the last speaker Unplugged, another one's fade true" in name
                  and (one[17], two[17], one[15], two[15]) == ("desk", "speakers", "own sound on desk", "own sound on speakers"))
        ends_by = FOUND_THERE if chosen else EITHER_END if either else None
        reds += held_to(f"after the Stop, END on the {two[17]}, 0.9.4 on the {one[17]}", one[19], two[19], None, ends_by, there if ends_by else None)
        either_ends += either
        quiet, left = quieter_waits(name, one, two)
        if heard := left and heard_it_go(name, was, one, two, left, saw, sees):
            print(f"HEARD IT GO {name}: {heard[0]}")
            quiet, left = quiet + [HEARD_IT_GO] * (not heard[1]), [f"{HEARD_IT_GO}, but {why}" for why in heard[1]]
        reds += [f"{UNCAUSED}: {said}" for said in left]
        if reds:
            reds.append(f"both ends: 0.9.4 {one[14]} {one[15]}, ours {two[14]} {two[15]}")
        if float(two[14]) > found_of(two[22]).get(two[17], 0.0) + 0.002:
            reds.append(f"{two[14]} after the Stop, over the found level of the {two[17]}")
        same = [(side[6], side[7], side[9], side[10], side[11], side[14], side[15], side[16], side[17]) for side in (one, two)]
        kind = "RED" if reds else "by cause" if cause else "alike" if same[0] == same[1] and owns[0] == owns[1] else "by cause"
        road = re.search(r"moved by \w+, picked before \w+, the last speaker \w+, another one's fade \w+", name)[0] + ", " + name.rsplit(", ", 1)[1]
        counts[road, kind] += 1
        causes[cause] += bool(cause)
        causes.update(quiet)
        wrong |= bool(reds)
        if one[17] != two[17]:
            elsewhere[f"0.9.4 on the {one[17]} at {one[16] if one[17] == 'speakers' else one[14]}, now on the {two[17]} at {two[16] if two[17] == 'speakers' else two[14]}", road] += 1
        if kind != "alike":
            print(f"{'RED' if reds else 'OWN'} {name}: {'; '.join(reds) or '; '.join([cause] * bool(cause) + quiet) or 'the same sound'}")
            for version, side in (("0.9.4", one), ("now", two)):
                print(f"    {version}: own sound [{side[20]}] until {side[21]} ms | {side[2]}, switched {side[3]}, moved by [{side[4]}], went [{side[5]}], kept {side[7]}, the copy {side[8]}, {side[13]} | after the Stop {side[14]} {side[15]}, level {side[16]}, default {side[17]}, {side[19]}")
    for (road, kind), count in sorted(counts.items()):
        print(f"WAITS {count} {kind}: {road}")
    print(f"EITHER END {either_ends} rows")
    for cause, count in causes.items():
        if cause:
            print(f"NAMED {count} scenes: {cause}")
    tell_bounds()
    for (said, road), count in sorted(elsewhere.items()):
        print(f"ENDS ELSEWHERE {count}, after the Stop {said}: {road}")
    for version, rows in (("0.9.4", was), ("now", now)):
        fades = collections.Counter(re.sub(r"^\d+ on, ", "", side[2]) for side in rows.values())
        for what, count in sorted(fades.items()):
            print(f"FADED {version} {count}: {what}")
    return wrong or not now


def spread(values):
    values = sorted(values)
    return f"{values[0]}" if values[0] == values[-1] else f"{values[0]}-{values[-1]}"


LINUX_CHOSE = ("he never picked a default: ours clears it as the stream ends or its speaker is gone, and Linux chooses an output; "
               "0.9.4 sets one itself (DEFAULT-OUT A)")


def drop_faults(was, now):
    """What ours does wrong in one drop, by its own reason each."""
    own, found, away = own_of(now[6]), found_of(now[19]), int(now[3])
    faults = {}
    over = [f"{read:.2f} on the {output}, found at {found[output]:.2f}" for output, (_, read) in own.items() if read > found[output] + 0.002]
    if float(now[16]) > found[now[15]] + 0.002:
        over.append(f"{now[16]} on the {now[15]} after the Stop, found at {found[now[15]]:.2f}")
    ends = held_to("after the Stop", was[21], now[21], None)
    if ends and now[1] != "LinuxNeverPicked":
        over += ends
    elif ends:
        faults["CHOSEN"] = f"END {now[14]} on the {now[15]}, 0.9.4 {was[14]} on the {was[15]}: {LINUX_CHOSE}"
    if over:
        faults["LEVEL"] = "; ".join(over)
    if total(own)[0] > away + 10:
        faults["LONGER"] = f"{total(own)[0]} ms of the computer's own sound, the drop's {away} and 10 at most"
    if was[17] == "yes" != now[17]:
        # A drop shorter than two looks may go unseen in 0.9.4.
        faults["PICK" if away >= 1000 or now[1] == "WindowsGivesItBack" else "SHORT"] = f"after the Stop on the {now[15]}, his pick lost; 0.9.4 on the {was[15]}, his pick kept"
    if now[8] is None:
        faults["COPY"] = "the copy never comes back"
    if now[1] == "LinuxNeverPicked" and was[14:17] != now[14:17]:
        cleared = now[12].count("the app clears it, the system chooses")
        if cleared < 2 or now[18] != "the system, as the app cleared it" or was[18] != "the app" or "the app clears" in was[12]:
            faults["CAUSE"] = f"never seen: {LINUX_CHOSE}; ours last by {now[18]}, 0.9.4 by {was[18]}"
    return faults


# A drop 0.9.4 never saw: ours hears of it and the default goes on, so his pick is lost in ours alone. By system and ms of the drop.
UNSEEN = {("LinuxPicked", 100): 8, ("LinuxPicked", 300): 4, ("WindowsLeavesIt", 100): 8, ("WindowsLeavesIt", 300): 4}


# A drop where he never picked a default: ours leaves it to Linux, 0.9.4 to the output it found.
CHOSEN = 48


def quieter_drop(one, two):
    """The 100 ms of a drop where ours is quieter by none of: its copy back at once, an end already named."""
    away, prompt = int(two[3]), two[8] is not None and int(two[8]) <= 150
    left = [f"at {at} ms {b[1]}, 0.9.4 {a[1]}" for at, a, b in less(one[20], two[20])
            if not (prompt and at >= away - 100 and "own sound" in a[1] and "own sound" not in b[1])]
    # Another END is told by its own names.
    after = [] if one[14:16] != two[14:16] else less(one[21], two[21])
    return left + [f"at {at} ms after the Stop {b[1]}, 0.9.4 {a[1]}" for at, a, b in after]


def heard_the_drop(name, was, two, left, saw, sees):
    """What the logs say of a drop only ours took the silent output again after, and what keeps it from being 0.9.4 with the drop seen:
    ours' own line that it saw the drop, a row of 0.9.4 that did, a silence no longer than there, and an equal END."""
    one, place = was[name], re.compile(r"back after \d+ ms|, \d+ ms after a look")
    seen = [side for old, side in was.items() if place.sub("", old) == place.sub("", name) and saw.get(old) and all(saw[old]) and "cable at" in side[13]]
    ours, lengths, whys = silent_from(two[21]), sorted({silent_from(side[21]) for side in seen}), []
    if not all("after the Stop nothing local" in said for said in left) or "cable at" not in two[13] or "cable at" in one[13]:
        whys.append("not a silence after the Stop by the silent output that ours alone took again")
    if not sees.get(name) or not all(sees[name]):
        whys.append("ours has no log line of its own that it saw the drop")
    if not seen:
        whys.append("no row of 0.9.4 with this fade has a log line of its own that it saw the drop")
    elif ours > lengths[-1]:
        whys.append(f"SILENT LONGER THAN THE CONTROL: {ours} ms, 0.9.4 {lengths[-1]} ms")
    if one[14:18] != two[14:18]:
        whys.append(f"the END: {two[14:18]}, 0.9.4 {one[14:18]}")
    return f"went [{two[13]}], 0.9.4 [{one[13]}]; silent {ours} ms after the Stop, 0.9.4's {len(seen)} rows that saw the drop {lengths} ms", whys


def judge_drops(was, now):
    """The computer's own sound past Master stays at the found level of its output and ends with the drop, and no pick is lost that 0.9.4 keeps."""
    table, wrong = collections.defaultdict(lambda: ([], [])), not_compared(was, now)
    reasons, chosen, beside_it, unseen = collections.Counter(), collections.Counter(), [], collections.Counter()
    saw, sees, heard = drops_read(sys.argv[1]), drops_read(sys.argv[2]), 0
    for name in sorted(was.keys() & now.keys(), key=lambda name: (now[name][1], int(now[name][3]), name)):
        faults = drop_faults(was[name], now[name])
        if left := quieter_drop(was[name], now[name]):
            told, whys = heard_the_drop(name, was, now[name], left, saw, sees)
            if whys:
                faults["UNCAUSED"] = "; ".join(left[:3] + whys)
            else:
                heard += 1
                print(f"NAMED HEARD IT GO {name}: {told}: {HEARD_IT_GO}")
        reasons.update(faults.keys())
        if over := way(was[name][20], now[name][20]):
            loud, there, what = max(over)
            beside_it.append((loud, there, len(over) * 100, name, what))
        for at, (version, side) in enumerate((("0.9.4", was[name]), ("now", now[name]))):
            own, away, lag = own_of(side[6]), int(side[3]), side[8]
            print(f"DROPPED {version} {name}: own sound [{side[6]}] until {side[7]} ms, the copy {f'{lag} ms after the drop' if lag else 'never'}, settled {side[9]} {side[10]}; "
                  f"after the Stop default {side[15]} at {side[16]}, his pick {side[17]}, last by {side[18]}; moved by [{side[12]}], went [{side[13]}]")
            table[side[1], away][at].append((own, lag, side[15], side[16], side[17], side[18], bool(faults) if at else total(own)[0] > away + 10))
        for reason, said in faults.items():
            if reason == "CHOSEN":
                print(f"NAMED CHOSEN {name}: {said}")
                continue
            if reason == "SHORT" and (now[name][1], int(now[name][3])) in UNSEEN:
                unseen[now[name][1], int(now[name][3])] += 1
                print(f"NAMED {name}: {said}; 0.9.4 never saw the drop")
                continue
            wrong = True
            print(f"RED {reason} {name}: {said}")
        if now[name][1] == "LinuxNeverPicked" and "CAUSE" not in faults:
            levels = [f"at most {total(own_of(side[6]))[1]:.2f} in the drop, {side[16]} on the {side[15]} after the Stop" for side in (now[name], was[name])]
            print(f"CHOSEN {name}: ours {levels[0]}; 0.9.4 {levels[1]}")
            chosen[(now[name][3], *levels)] += 1
    for (away, ours, theirs), count in sorted(chosen.items(), key=lambda one: int(one[0][0])):
        print(f"NAMED {count} drops of {away} ms, ours {ours}; 0.9.4 {theirs}: {LINUX_CHOSE}")
    for loud, there, ms, name, what in sorted(beside_it, reverse=True):
        print(f"BESIDE 0.9.4 {name}: ours up to {loud:.4f} for {there:.4f}, louder for {ms} ms, {what}")
    for (system, away), count in UNSEEN.items():
        short = unseen[system, away] != count
        wrong |= short
        print(f"{'RED ' if short else ''}UNSEEN {system}, back after {away} ms: his pick lost in {unseen[system, away]}, {count} named")
    print(f"HEARD IT GO {heard} rows, each beside 0.9.4's rows that saw the drop")
    left = sum(now[name][1] == "LinuxNeverPicked" for name in now)
    short = reasons["CHOSEN"] != (CHOSEN if left else 0)
    wrong |= short
    print(f"{'RED ' if short else ''}LEFT TO LINUX {reasons['CHOSEN']} drops, {CHOSEN} named")
    print("REASONS " + ", ".join(f"{reason} {reasons[reason]}" for reason in ("LEVEL", "LONGER", "PICK", "COPY", "CAUSE", "SHORT", "CHOSEN")))
    for (system, away), sides in table.items():
        for version, rows in zip(("0.9.4", "now"), sides):
            ends = collections.Counter(f"{one[2]} at {one[3]}, his pick {one[4]}, last by {one[5]}" for one in rows)
            outputs = collections.Counter(output for one in rows for output in one[0])
            print(f"TABLE {system}, back after {away} ms | {version} | {len(rows)} rows | own sound {spread([total(one[0])[0] for one in rows])} ms, at most "
                  f"{max(total(one[0])[1] for one in rows):.2f}, on {', '.join(f'{output} in {count}' for output, count in sorted(outputs.items())) or 'none'} | "
                  f"the copy {spread([int(one[1]) for one in rows if one[1]] or [-1])} ms after the drop, never in {sum(one[1] is None for one in rows)} | {sum(one[6] for one in rows)} {'red' if version == 'now' else 'longer than the drop'} | "
                  f"after the Stop {'; '.join(f'{count} on {end}' for end, count in sorted(ends.items()))}")
    return wrong or not now


def judge_plain(was, now):
    """With every fade long over the whole row is as in 0.9.4: what is heard, the default and who wrote it."""
    wrong = not_compared(was, now)
    for name in sorted(was.keys() & now.keys()):
        one, two = was[name][-1], now[name][-1]
        if one == two:
            print(f"ALIKE {name}: {two}")
        elif sooner_copy(name, one, two):
            print(f"NAMED {name}: {SOONER_COPY}\n    0.9.4: {one}\n    now:   {two}")
        else:
            wrong = True
            print(f"RED {name}, the two part:\n    0.9.4: {one}\n    now:   {two}")
    print(f"PLAIN ROWS {len(was)} in 0.9.4, {len(now)} now, {sum(was[name][-1] == now[name][-1] for name in was.keys() & now.keys())} alike")
    tell_bounds()
    return wrong or not now


def sooner_copy(name, one, two):
    """Only the first look after the On parts, by a copy that starts sooner and within its bound."""
    ones, twos = one.split(" | "), two.split(" | ")
    apart = [(a, b) for a, b in zip(ones, twos) if a != b]
    if len(ones) != len(twos) or len(apart) != 1 or not apart[0][1].startswith("after the On "):
        return False
    a, b = map(rows_of, apart[0])
    sooner = [at for at in range(min(len(a), len(b))) if a[at] != b[at]]
    copies = all(a[at][1] == "nothing local" and "copy" in b[at][1] and "own sound" not in b[at][1] for at in sooner)
    if len(a) != len(b) or not copies or max(sooner) >= 4 or sooner_at(name, HIS, (0, 0)) is None:
        return False
    return not held_to("after the On", *apart[0], sooner_at(name, HIS, (0, 0)))


FOLLOW = re.compile(r"FOLLOW \S+ ((.*?), moved .*?, (Linux|Windows)) \| (.*)$")
PAYBACK = re.compile(r"PAYBACK \S+ (.*?, (?:Linux|Windows)) \| \[(.*?)\] \| (.*)$")


FIRST_LOOK = re.compile(r"the first look at (\d+) ms with (\d+) fades, (\d+) a stream's, stream (\w+), default kept (\w+), app kept (\w+)")


READS = re.compile(r"his move \[(.*?)\]; the den \[(.*?)\]; looks \[(.*?)\]")
WENT = re.compile(r"the sound went \[(.*?)\]")
KEPT_4 = ("his pick was younger than 0.9.4's look: ours is from start to end what 0.9.4 is with the same pick once it has seen it "
          "(PICK-KEPT 4)")
UNLIKE_THE_OLD = "NOT AS 0.9.4 WITH THE CHANGE SEEN"
NOTICED = "the notice: ours does at once what 0.9.4 does from its own look at his change on, and with an older change the two are equal"
JOINS_NOW = "the den joins in the look that gives the default back: ours takes the silent output at once, 0.9.4 at its next look"


def read_since(side):
    """When this version first read his move, in ms from the Off, and by what."""
    told = READS.search(side)
    first = re.match(r"read at (-?\d+) ms by ([^,]+)", told[1]) if told else None
    return (int(first[1]), first[2]) if first else (None, "never")


def parted_by(name, one, two):
    """Why a row that is nowhere longer, nor louder past its bound, still parts; none where the state does not show it."""
    if one[3:] != two[3:]:
        return skip("THE NOTICE and JOINS NOW", "the END or the Stop parts")
    a, b = rows_of(one[1]), rows_of(two[1])
    parts = [at * 100 for at, (had, has) in enumerate(zip(a, b)) if had != has]
    quiet = less(one[1], two[1])
    if len(a) != len(b) or not parts:
        return None
    (theirs, _), (ours, _) = read_since(one[0]), read_since(two[0])
    own = all("own sound" in had[1] for _, had, _ in quiet)
    if theirs is not None and ours is not None and ours < theirs and max(parts) < theirs and own:
        return NOTICED
    if not quiet and name.endswith(", Linux"):
        return SOONER_COPY
    joins = [re.search(r"on at (\d+) ms", told[2]) if (told := READS.search(side)) else None for side in (one[0], two[0])]
    takes = [[int(ms) for ms in re.findall(r"cable at (\d+) ms", WENT.search(side)[1])] if WENT.search(side) else [] for side in (one[0], two[0])]
    if all(joins) and joins[0][1] == joins[1][1] and takes[0] and own:
        at, last = int(joins[0][1]), takes[0][-1]
        # The silent output is taken at the look after the one that switched the den on, in ours no later.
        if at < last <= at + 510 and max(parts) < last + 10 and (not takes[1] or takes[1][-1] < last):
            return JOINS_NOW
    return None


JOINS_SOONER = ("a speaker joins: ours takes the silent output at once, 0.9.4 at its next look and plays the computer's own sound beside "
                "the joined speaker's copy until then; never louder, and the END is equal")


def the_step(one, two, old):
    """The computer's own sound and its copy there together, louder than 0.9.4 at this age: how long, how high, and the most it may be, which is
    the found level and the copy at the gain 0.9.4 plays it at with the old pick."""
    over = [(at, has) for at, (had, has) in enumerate(zip(rows_of(one[1]), rows_of(two[1])))
            if has[0] > had[0] + 0.002 and (both := OWN_AND_COPY.search(has[1])) and has[0] > FOUND[both[1]] + 0.002]
    if not over or not old:
        return None
    out = OWN_AND_COPY.search(over[0][1][1])[1]
    gain = max((float(gain) for side in old for gain in re.findall(r"copy on \w+ x ([\d.]+)", side[1])), default=0.0)
    return longest(at in {at for at, _ in over} for at in range(over[-1][0] + 1)), max(has[0] for _, has in over), FOUND[out] * (1 + gain)


OWN_AND_COPY = re.compile(r"own sound on (\w+) and copy on \1 x ")


FAMILY = ("the family rule: until our own log reads his change ours is 0.9.4 at the same age, and from then on 0.9.4 with the change seen")
SEEN_THERE = "an old change, which 0.9.4 had read by its own log before the act, so this is 0.9.4 with the change seen: equal"
SAME_AGE = "our own log has not read his change, so ours is held to 0.9.4 at the same age: equal"
COPY_STAYS = ("the silent output was gone before ours read his pick: ours moves the computer's own sound off the headset at once and keeps its copy there, "
              "0.9.4 does so at a later look and plays no copy there for 400 ms; at most the copy's 0.0162 louder for that long, and the END is equal")
LOST = "READ AND STILL LOST"
READ_ALIKE = "0.9.4 at the same age read his change too, at the same ms by its own log, and ours is equal to it from start to end"
DEFAULT_READ = re.compile(r"the default read \[(.*?)\]")
JOINS_AND_LETS_GO = ("a speaker joins: his pick is let go in 0.9.4 at the same age too, at its look {} ms after the join, in ours at the join; "
                     "0.9.4 with the change seen keeps his pick")


def read_log(name, side):
    """When this version's own log says it read his change and let go of it, in ms from the event; none where the pick's own time is not told."""
    age, told = re.search(r"moved (\d+) ms before", name), READS.search(side)
    if not age or not told:
        return None
    return [(int(ms), what == "read") for what, ms in re.findall(r"(read|let go) at (-?\d+) ms", told[1]) if int(ms) >= -int(age[1])]


def by_our_log(name, was, one, two):
    """The faults of a row held to 0.9.4 at the same age until our own log reads his change, and to 0.9.4 with the change seen from then on."""
    told = read_log(name, two[0])
    old = [was.get(AGE.sub(f"moved {ms} ms before", name)) for ms in (3500, 10000)]
    if told is None or not all(old):
        return skip("THE FAMILY RULE", "his move has no time of its own, or no row with the change 3.5 and 10 s old")
    read = next((ms for ms, is_read in told if is_read), None)
    here, same = rows_of(two[1]), rows_of(one[1])
    faults = []
    for seen in (row[-1].split(" | ") for row in old):
        there = rows_of(seen[1])
        if not len(here) == len(same) == len(there):
            return ["the rows are not equally long"]
        for at, has in enumerate(here):
            before, after = read is None or at * 100 < read, read is not None and (at + 1) * 100 > read
            if not (before and has == same[at] or after and has == there[at]):
                faults.append(f"at {at * 100} ms ours {has[0]:.4f} {has[1]}, held to {(there if after else same)[at][0]:.4f}")
        held = one if read is None else seen
        if (held[3], held[4], held[6]) != (two[3], two[4], two[6]):
            faults.append(f"the END: ours {two[3]}, held to {held[3]}")
    return faults


def read_alike(name, one, two):
    """Whether both versions' own logs tell the same reads at the same ms and one of them is of the output he moved to, after his move."""
    moved = re.search(r"moved (-?\d+) ms after the poll", name)
    if not moved:
        return skip("READ ALIKE", "his move is told from before the event, the family rule judges it")
    if one[1:] != two[1:]:
        return skip("READ ALIKE", "ours parts from 0.9.4 at the same age")
    if "one app" in name:
        told = [found[1] if (found := READS.search(side[0])) else "" for side in (one, two)]
        return told[0] == told[1] and "read at" in told[0]
    told = [found[1] if (found := DEFAULT_READ.search(side[0])) else "" for side in (one, two)]
    return told[0] == told[1] and any(int(ms) >= int(moved[1]) for ms in re.findall(r"(?:headset|desk) at (-?\d+) ms", told[0]))


def copy_stays(name, one, two):
    """Whether, on Windows, ours is louder than 0.9.4 at the same age by its copy on the headset alone, a poll at most, with an equal END."""
    if "the silent output is gone" not in name or not name.endswith(", Windows"):
        return skip("COPY STAYS", "not a row where the silent output is gone on Windows")
    if (one[3], one[4], one[6]) != (two[3], two[4], two[6]):
        return skip("COPY STAYS", "the END or the Stop parts")
    told = read_log(name, two[0])
    over = [(had, has) for had, has in zip(rows_of(one[1]), rows_of(two[1])) if has[0] > had[0] + 0.002]
    copies = all(had[1] == "own sound on speakers" and has[1] == "own sound on speakers and copy on headset x 0.027" and has[0] - had[0] <= 0.0162 + 1e-6 for had, has in over)
    return told is not None and not any(is_read and ms <= 0 for ms, is_read in told) and copies and len(over) <= 4


def the_young_pick(name, was, one, two):
    """What is louder before the way back, and the END, apart: each beside 0.9.4 at this age and with the change 3.5 and 10 s old."""
    back = int(re.search(r", gap (\d+)", name)[1]) * (2 if name.startswith("b, ") else 1)
    old = [was[row][-1].split(" | ") for ms in (3500, 10000) if (row := AGE.sub(f"moved {ms} ms before", name)) in was]
    here, there = rows_of(two[1]), rows_of(one[1])
    over = [at for at, (had, has) in enumerate(zip(there, here)) if has[0] > had[0] + 0.002]
    as_old = [[rows_of(side[1])[at] for at in over] == [here[at] for at in over] for side in old]
    began = [re.search(r"his move \[read at (-?\d+) ms", side[0]) for side in (one, two)]
    loud = f"{over[0] * 100}-{over[-1] * 100 + 100} ms, {max(here[at][0] for at in over):.4f} for {max(there[at][0] for at in over):.4f}" if over else "nowhere"
    return (f"louder {loud}, the way back at {back} ms, all before it {all(at * 100 < back for at in over)}, his pick read {[side and int(side[1]) for side in began]} ms, "
            f"0.9.4's own highest {max(had[0] for had in there):.4f}, as 0.9.4 with the old change {as_old}; END ours {two[3]}, 0.9.4 {one[3]}, "
            f"0.9.4 with the old change {[side[3] for side in old]}")


def heard_of(row):
    """A row's sound without the copy on an output that is gone: the scene reads that output at -1, and nothing is heard there."""
    parts = re.search(r"copy on \w+ x ([\d.]+) and own sound on (\w+)", row[1])
    if parts and abs(row[0] + float(parts[1]) - FOUND[parts[2]]) < 5e-4:
        return FOUND[parts[2]], f"own sound on {parts[2]}"
    return row


def joins_sooner(name, one, two):
    """From when to when 0.9.4 alone still has the computer's own sound after a speaker joined, by the row's own clock: the join, ours' end of
    it, 0.9.4's end and its look there, and the most either plays between. None where a condition is missed; `first` is where the rows part."""
    dens = [re.search(r"on at (\d+) ms", told[2]) if (told := READS.search(side[0])) else None for side in (one, two)]
    went = [re.findall(r"(\w+) at (\d+) ms", WENT.search(side[0])[1]) if WENT.search(side[0]) else [] for side in (one, two)]
    looks = APP_LOOKS.search(one[0])
    if not all(dens) or dens[0][1] != dens[1][1] or not looks:
        return skip("JOINS SOONER", "no join told, or not at the same ms")
    if one[3:] != two[3:]:
        return skip("JOINS SOONER", "the END parts")
    if not went[0] or went[0][-1][0] != "cable":
        return skip("JOINS SOONER", "0.9.4 does not go to the silent output")
    # The rows with no fade hear from 5 s after the Off on, where the speaker is lost.
    begun = 5000 if "with no fade" in name else 0
    join, theirs = int(dens[0][1]) - begun, int(went[0][-1][1])
    looked = [int(ms) - begun for ms in looks[1].split(", ") if ms]
    a, b = (list(map(heard_of, rows_of(side[1]))) for side in (one, two))
    parts = [at * 100 for at, (had, has) in enumerate(zip(a, b)) if had != has]
    if len(a) != len(b) or not parts or any(has[0] > had[0] + 0.002 for had, has in zip(a, b)) or parts[-1] >= theirs:
        return None
    if not any(ms <= theirs and (theirs - ms) % 3000 == 0 for ms in looked[-1:]) and theirs not in looked:
        return None
    ours = int(went[1][-1][1]) if went[1] and went[1][-1][0] == "cable" else None
    between = [(a[at // 100], b[at // 100]) for at in parts if at >= join]
    if not between or not all("own sound" in had[1] and has == (0.0, "nothing local") for had, has in between):
        return None
    return {"first": parts[0], "join": join, "ours": ours, "theirs": theirs, "0.9.4": max(had[0] for had, _ in between), "now": max(has[0] for _, has in between)}


UNSET = ("nothing was configured before the stream and ours clears its default as it ends, so Linux chooses the output (DEFAULT-OUT A), "
         "at that output's found level at most")
EARLY_LOOK = ("ours looks 50 ms after the system tells that the last speaker left and clears its default then, so Linux chooses the output "
              "until a speaker plays; 0.9.4 sets its output at its next look")
EARLY_SOONER = ("ours looks 50 ms after the system tells that the last speaker left and gives the computer's sound back then, 0.9.4 at its next look")
BOTH_AT_ONCE = ("as the speaker is back its copy plays beside the computer's sound until ours looks, one look at most: the found level and the copy at "
                "his Master together")
DROP_SEEN = ("the recorded output is lost at a drop, as in 0.9.4's rows of the same scene that saw it; ours sees the short drops too")
ONE_LOOK_MS = 500
STEP = "THE STEP"
CONFIGURED = re.compile(r"a default configured before the stream (\w+), the default moved by \[(.*?)\]")
MOVED_LAST = re.compile(r"at the end the default moved by \[(.*?)\]")


def left_unset(one, two, faults):
    """Nothing was configured before the stream and ours clears its own default as the stream ends: the computer's own
    sound is then where Linux chose, at that output's found level, and nothing is louder while it streams."""
    before, last = [CONFIGURED.search(side[0]) for side in (one, two)], [MOVED_LAST.search(side[0]) for side in (one, two)]
    if not all(before) or not all(last):
        return skip("DEFAULT-OUT A", "the row does not tell who moved the default")
    if any(got[1] != "false" for got in before):
        return skip("DEFAULT-OUT A", "a default was configured before the stream")
    ours, theirs = last[1][1], last[0][1]
    chose = re.search(r"the app clears it, the system chooses (\w+)", ours)
    if not chose or "the app clears it" in theirs or "the app clears it" in before[0][2] or "the app clears it" not in before[1][2]:
        return skip("DEFAULT-OUT A", "ours did not clear the default, or 0.9.4 did too")
    there = f"own sound on {chose[1]}"
    ends = re.match(r"ends at ([\d.]+) (.*?), ", two[6])
    allowed = all(fault.startswith(("LOUDER after the Stop", "LONGER after the Stop", "END after the Stop", "ELSEWHERE after the Stop",
                                    "LOUDER after his pick", "PARTS WITHOUT")) for fault in faults)
    heard = [sound for sound, what in rows_of(two[4]) if what != "nothing local"]
    if not allowed or one[3] != two[3]:
        return skip("DEFAULT-OUT A", "it parts in another way than by the output Linux chose after the Stop")
    if ends[2] != there or not all(what in ("nothing local", there) for _, what in rows_of(two[4])):
        return skip("DEFAULT-OUT A", "another sound than that of the output Linux chose")
    if max(heard) > FOUND[chose[1]] + 0.002:
        return skip("DEFAULT-OUT A", "above the found level of the output Linux chose")
    return True


def drops_told(path):
    """When the speakers came back after each drop, in ms from the first one, by the rows' own GONE lines."""
    told = collections.defaultdict(list)
    with open(path, encoding="utf-8", errors="replace") as log:
        for line in log:
            if one := re.match(r"GONE \S+ (.*?) \| drop \d+ at (\d+) ms, back at (\d+) ms, ", line):
                told[one[1]].append((int(one[2]), int(one[3])))
    return {name: [back - drops[0][0] for _, back in drops] for name, drops in told.items()}


def pieces_of(name, one, two, drops):
    """The stretches in which ours may be louder while it streams: the kind, from and to which ms, and the output whose found level holds.
    Each begins at a read of the default by ours' own log and ends at a read by either log, at a speaker's return, or with the stream."""
    reads = [[(who, int(ms)) for who, ms in re.findall(r"(\w+) at (\d+) ms", got[1])] if (got := DEFAULT_READ.search(side[0])) else [] for side in (one, two)]
    joined = re.search(r"on at (\d+) ms", READS.search(two[0])[2])
    backs = drops.get(name, []) if "three times" in name else [int(joined[1])] if joined else []
    chose = set(re.findall(r"the system chooses (\w+)", re.sub(r"at the end the default moved by \[.*?\]", "", two[0]))) if name.endswith("Linux") else set()
    over, pieces = len(rows_of(two[1])) * 100, []
    for (who, begins), (_, ends) in zip(reads[1], reads[1][1:] + [("", over)]):
        if who == "cable" or who not in FOUND:
            continue
        if who in chose:
            pieces.append(("LINUX CHOSE", begins, ends, who))
            back = min((ms for ms in backs if begins <= ms < ends), default=None) if "three times" in name else None
            pieces += [("BOTH AT ONCE", back, ends, out) for out in sorted(chose) if back is not None]
            continue
        back = min((ms for ms in backs if ms >= begins), default=ends)
        look = min((ms for there, ms in reads[0] if ms >= begins), default=ends)
        pieces.append(("SOONER", begins, min(back, look, ends), who))
        if back < ends:
            pieces.append(("BOTH AT ONCE", back, ends, who))
    return pieces, reads[0], backs


def outside_pieces(one, two, pieces, theirs, backs):
    """Every 100 ms in which ours is louder past its pieces or their levels, or quieter other than from a speaker's return to 0.9.4's look."""
    outside, both = [], []
    his = max((float(gain) for gain in re.findall(r"copy on \w+ x ([\d.]+)", one[1] + one[4])), default=0.0)
    waits = [(back, min((ms for who, ms in theirs if who == "cable" and ms >= back), default=back)) for back in backs]
    for at, (had, has) in enumerate(zip(map(heard_of, rows_of(one[1])), map(heard_of, rows_of(two[1])))):
        start = at * 100
        said = f"at {start} ms {has[0]:.4f} {has[1]}, 0.9.4 {had[0]:.4f} {had[1]}"
        if has[0] < had[0] - 0.002:
            if not any(start + 100 > begins and start < ends for begins, ends in waits):
                outside.append(f"QUIETER OUTSIDE THE JOIN: {said}")
            continue
        if has[0] <= had[0] + 0.002:
            continue
        here = [(kind, begins, ends, out) for kind, begins, ends, out in pieces if start + 100 > begins and start < ends and f"own sound on {out}" in has[1]]
        if not here:
            outside.append(f"LOUDER OUTSIDE THE PIECES: {said}")
        elif any(kind != "BOTH AT ONCE" and has[0] <= FOUND[out] + 0.002 for kind, _, _, out in here):
            continue
        elif not (together := [one for one in here if one[0] == "BOTH AT ONCE"]):
            outside.append(f"ABOVE THE FOUND LEVEL {FOUND[here[0][3]]}: {said}")
        else:
            _, begins, ends, out = together[0]
            copy = re.search(r"copy on (\w+) x ", has[1])
            most, part = FOUND[copy[1]] * his if copy else 0.0, has[0] - FOUND[out]
            both.append(f"at {start} ms the {out} {FOUND[out]:.4f} and the copy {part:.4f}, at his Master {most:.4f}, for {ends - begins} ms")
            if part > most + 0.0005:
                outside.append(f"THE COPY ABOVE HIS MASTER {most:.4f}: {said}")
            if ends - begins > ONE_LOOK_MS:
                outside.append(f"LONGER THAN ONE LOOK, {ends - begins} ms: {said}")
    (had, _), (has, _) = (total(own_of(side[2])) for side in (one, two))
    if has - had > sum(ends - begins for kind, begins, ends, _ in pieces if kind != "BOTH AT ONCE" or not any(one[0] == "LINUX CHOSE" for one in pieces)):
        outside.append(f"LONGER THAN THE PIECES: the computer's own sound {has} ms, 0.9.4 {had} ms")
    return outside, both


def as_the_drop_seen(name, two, was, saw, sees, pieces):
    """What keeps ours from ending as 0.9.4's rows of the same scene that saw each drop, by both versions' own logs, and which rows those are."""
    if not sees.get(name) or not all(sees[name]):
        return ["AFTER THE STOP: ours has no log line of its own that it saw each drop"], []
    twins = [old for old in was if GONE_FOR.sub("", old) == GONE_FOR.sub("", name) and saw.get(old) and all(saw[old])]
    if not twins:
        return ["AFTER THE STOP: no row of 0.9.4 saw each drop"], []
    whys = []
    # The found level and the copy together have a bound of their own.
    alone = [sound for at, (sound, _) in enumerate(rows_of(two[1]))
             if not any(kind == "BOTH AT ONCE" and at * 100 + 100 > begins and at * 100 < ends for kind, begins, ends, _ in pieces)]
    for old in twins:
        there = was[old][-1].split(" | ")
        peaks = [[max(sound for sound, _ in rows_of(there[at])) for at in (1, 4)], [max(alone), max(sound for sound, _ in rows_of(two[4]))]]
        if there[6] != two[6]:
            whys.append(f"NOT THE END OF 0.9.4 WITH THE DROP SEEN: {two[6]}, there {there[6]}")
        if any(ours > theirs + 0.002 for theirs, ours in zip(*peaks)):
            whys.append(f"LOUDER THAN 0.9.4 WITH THE DROP SEEN: at most {peaks[1]}, there {peaks[0]}")
    return whys, twins


def early_look(name, one, two, faults, was, told):
    """What the look 50 ms after the last speaker left explains, and what it leaves red; none where the row parts in another way."""
    if "the whole system" not in name or not re.search(r"the last is lost|the speakers drop and return", name) or one[1:] == two[1:]:
        return None
    rest = [fault for fault in faults if fault != UNCAUSED and not fault.startswith(("LOUDER ", "LONGER ")) and " after the Stop" not in fault]
    if not faults or rest:
        return skip("THE EARLY LOOK", "the row parts in another way too") if rest else None
    drops, saw, sees = told
    pieces, theirs, backs = pieces_of(name, one, two, drops)
    if not pieces:
        return skip("THE EARLY LOOK", "ours has no logged read of another output than the silent one")
    outside, both = outside_pieces(one, two, pieces, theirs, backs)
    causes = [cause for kind, cause in (("LINUX CHOSE", EARLY_LOOK), ("SOONER", EARLY_SOONER)) if any(piece[0] == kind for piece in pieces)]
    causes += [BOTH_AT_ONCE] * bool(both)
    if one[4:] != two[4:]:
        after = [fault for fault in faults if " after " in fault]
        if name.endswith("Linux"):
            causes.append(UNSET)
            if not left_unset(one, two, after):
                outside.append(f"AFTER THE STOP: not by Linux's own choice: {'; '.join(after)}")
        else:
            whys, twins = as_the_drop_seen(name, two, was, saw, sees, pieces)
            causes.append(f"{DROP_SEEN}: {', '.join(twins)}")
            outside += whys
    said = ", ".join(f"{kind} {out} at {FOUND[out]:.2f} at most from {begins} to {ends} ms" for kind, begins, ends, out in pieces)
    print(f"PIECES {name}: {said}{'; BOTH ' * bool(both)}{'; '.join(both)}{'; ' * bool(outside)}{'; '.join(outside)}")
    return outside, "; then ".join(causes)


def old_apart(name, was, one, two):
    """Why a row parts from 0.9.4's with the change 3.5 or 10 s old, for how long, and by how much either way."""
    said = []
    for ms in (3500, 10000):
        old = was[AGE.sub(f"moved {ms} ms before", name)][-1].split(" | ")
        for when, at in (("while it streams", 1), ("after the Stop", 4)):
            there, here = rows_of(old[at]), rows_of(two[at])
            parts = [(i * 100, a, b) for i, (a, b) in enumerate(zip(there, here)) if a != b]
            if not parts and len(there) == len(here):
                continue
            over, under = [(b[0], a[0]) for _, a, b in parts if b[0] > a[0] + 0.002], [(a[0], b[0]) for _, a, b in parts if a[0] > b[0] + 0.002]
            moved, poll = re.search(r"moved (-?\d+) ms after the poll", name), 10 if ", fade 20," in name else 100
            if moved and parts and parts[-1][0] < poll + int(moved[1]):
                cause = f"until his move, {poll + int(moved[1])} ms after the Off, the sound is not there yet"
            elif one[1:] == two[1:]:
                cause = "0.9.4's own row of this age is equal to ours from start to end, so its look at the default falls elsewhere with the change older"
            else:
                cause = "NO CAUSE SEEN"
            longest_over = f"louder for {len(over) * 100} ms, up to {max(over)[0]:.4f} for {max(over)[1]:.4f}" if over else "never louder"
            longest_under = f"quieter for {len(under) * 100} ms, down from {max(under)[0]:.4f} to {max(under)[1]:.4f}" if under else "never quieter"
            said.append(f"{ms} ms, {when}, {parts[0][0] if parts else len(here) * 100}-{parts[-1][0] + 100 if parts else len(there) * 100} ms: {longest_over}, {longest_under}: {cause}")
    return "; ".join(said) or "the END alone"


def old_twins(was, now):
    """For each kind of row and system whether every one with an old change is equal; the silent output's own rows are old by their next act."""
    twins = {}
    for name in was.keys() & now.keys():
        picked, gap = re.search(r"moved (\d+) ms before", name), int(re.search(r", gap (\d+)", name)[1])
        old = gap >= 3500 if now[name][1].startswith(("f, ", "g, ")) else picked and int(picked[1]) >= 3500
        if old:
            alike = was[name][-1].split(" | ")[1:] == now[name][-1].split(" | ")[1:]
            twins.setdefault((now[name][1], now[name][2]), []).append(alike)
    return {which: all(rows) for which, rows in twins.items()}


def first_look_only(old, new):
    """Whether the copy alone starts sooner than there, at his Master at most and 400 ms at most."""
    a, b = rows_of(old), rows_of(new)
    parts = [(there, here) for there, here in zip(a, b) if there != here]
    return (len(a) == len(b) and bool(parts) and len(parts) <= 4
            and all(there[1] == "nothing local" and "copy" in here[1] and "own sound" not in here[1] and here[0] <= HIS + 0.002 for there, here in parts))


AGE = re.compile(r"moved -?\d+ ms (?:before|after the poll)")


def beside_the_old(name, was, two):
    """Ours beside 0.9.4's same row with the change 3.5 s and 10 s old, from start to end: the verdict, and what differs."""
    old = [was.get(AGE.sub(f"moved {ms} ms before", name)) for ms in (3500, 10000)]
    if not all(old):
        return "NOT PLAYED", "twin " + " and ".join(AGE.sub(f"moved {ms} ms before", name) for ms, row in zip((3500, 10000), old) if not row) + " missing"
    verdicts, said = [], ""
    for there in (row[-1].split(" | ") for row in old):
        ends = (there[3], there[6]) == (two[3], two[6])
        same = [there[at] == two[at] for at in (1, 4)]
        first = name.endswith(", Linux") and ends and same[1] and first_look_only(there[1], two[1])
        verdicts.append("EQUAL" if ends and all(same) else "FIRST LOOK" if first else "APART")
        if verdicts[-1] != "EQUAL":
            said = f"0.9.4 with the old change {there[1]}, {there[3]}, then {there[4]}, {there[6]}; now {two[1]}, {two[3]}, then {two[4]}, {two[6]}"
    return max(verdicts, key=["EQUAL", "FIRST LOOK", "APART"].index), said


APP_LOOK = re.compile(r"fade (\d+), gap \d+, (the app's look in the fade|the app's look just before the Off|no look of the app due), ")
APP_LOOKS = re.compile(r"the app's output looked at \[(.*?)\] ms, left due \[(.*?)\] ms")
OWN_BACK = re.compile(r"the app's own sound back after (\w+) ms")


ONE_POLL = 500
def looks_only_as_he_moves(name, seen):
    """0.9.4 looks as he moves the app, and next 3 s later, so none falls in the fade of a younger move."""
    moved = re.search(r"moved (\d+) ms before", name)
    return moved and int(moved[1]) < 3000 and any(abs(ms + int(moved[1])) <= 50 for ms in seen[0])


def app_look_faults(name, one, two, looks):
    """A row named for a look in the fade has one there in 0.9.4, and the app's own sound comes back no later than there."""
    faults, asked = [], APP_LOOK.search(name)
    if asked:
        fade, which = int(asked[1]), asked[2]
        seen = [[[int(ms) for ms in times.split(", ") if ms] for times in APP_LOOKS.search(side).groups()] for side in (one, two)]
        inside = [any(0 <= ms <= fade for times in side for ms in times) for side in seen]
        looks[(which, *inside)] += 1
        if "in the fade" in which and not inside[0]:
            if name.endswith(", Linux"):
                looks[("none to ask for: Linux moves no app, so neither version looks at it", *inside)] += 1
            elif looks_only_as_he_moves(name, seen[0]):
                looks[("none to ask for: 0.9.4 looked as he moved it, and looks again 3 s later", *inside)] += 1
            else:
                faults.append("UNMET: 0.9.4 had no look of the app in the fade")
    backs = [OWN_BACK.search(side) for side in (one, two)]
    if any(backs):
        had, has = (float("inf") if back[1] == "no" else int(back[1]) for back in backs)
        print(f"PUT BACK {name}: after {has} ms, 0.9.4 {had} ms")
        if has > had:
            faults.append(f"SILENT LONGER: the app's own sound is back after {has} ms, 0.9.4 {had} ms")
    return faults


REFUSAL = re.compile(r"REFUSAL \S+ (refusal, (.*?), fade .*?, (Linux|Windows)) \| (.*)$")


def judge_refusals(was, now):
    """While the system refuses and after it, ours is never above 0.9.4 nor quieter, and ends where 0.9.4 does, on the silent output too."""
    wrong, counts, silent = not_compared(was, now), collections.Counter(), collections.Counter()
    for name in sorted(was.keys() & now.keys()):
        one, two = was[name][-1].split(" | "), now[name][-1].split(" | ")
        faults = []
        there, here = rows_of(one[1]), rows_of(two[1])
        for version, side in (("0.9.4", one), ("now", two)):
            silent[version] += re.search(r"default (\w+) and", side[3])[1] == "cable"
        if one[3] != two[3]:
            faults.append(f"THE END: ours {two[3]}, 0.9.4 {one[3]}")
        if told := re.search(r"in a minute [^;]*", two[0]):
            print(f"A MINUTE {name}: {told[0]}; 0.9.4: {re.search(r'in a minute [^;]*', one[0])[0]}")
        over = [at * 100 for at, (had, has) in enumerate(zip(there, here)) if has[0] > had[0] + 0.002]
        under = [at * 100 for at, (had, has) in enumerate(zip(there, here)) if has[0] < had[0] - 0.002]
        if len(there) != len(here):
            faults.append("the rows are not equally long")
        if over:
            faults.append(f"LOUDER {len(over) * 100} ms from {over[0]} ms, up to {max(here[at // 100][0] for at in over):.4f} for {there[over[0] // 100][0]:.4f}")
        if under:
            faults.append(f"QUIETER {len(under) * 100} ms from {under[0]} ms to {under[-1] + 100} ms, {here[under[0] // 100][0]:.4f} for {there[under[0] // 100][0]:.4f}")
        kind = "RED" if faults else "ALIKE"
        wrong |= bool(faults)
        counts[now[name][1], now[name][2], kind] += 1
        print(f"{kind} {name}: {'; '.join(faults) or 'equal'}\n    0.9.4: {' | '.join(one)}\n    now:   {' | '.join(two)}")
    for (group, system, kind), count in sorted(counts.items()):
        print(f"REFUSALS {count} {kind}, {group}, {system}")
    print(f"LEFT ON THE SILENT OUTPUT at the end, of {len(now)} rows: 0.9.4 {silent['0.9.4']}, now {silent['now']}")
    return wrong


def as_he_acts(side):
    """Whether this version had read the default as it was when he last acted; none where that is not told."""
    told = re.search(r"as he acts \[([^\]]*)\]", side)
    return None if not told or not told[1] else ": read at" in told[1].split(", ")[-1]


def judge_follow(was, now):
    """After his pick or move no 100 ms, no length of the computer's own sound and no END is above 0.9.4's, and the sound is where it is there."""
    groups, wrong = collections.defaultdict(list), not_compared(was, now)
    causes, stops, looks = collections.Counter(), collections.Counter(), collections.Counter()
    red_reads, silent = collections.Counter(), collections.Counter()
    twins, stretches, log_says = old_twins(was, now), collections.Counter(), collections.Counter()
    stretched, told_drops = [], (drops_told(sys.argv[2]), drops_read(sys.argv[1]), drops_read(sys.argv[2]))
    finds, kept, reached, by_whom, by_rule = [], [], *(collections.Counter() for _ in range(3))
    for name in sorted(was.keys() & now.keys()):
        one, two = was[name][-1].split(" | "), now[name][-1].split(" | ")
        faults, worst = [], (0.0, 0)
        for when, spans, own, end in (("while it streams", 1, 2, 3), ("after the Stop", 4, 5, 6)):
            ends = [float(re.match(r"ends at (-?[\d.]+)", side[end])[1]) for side in (one, two)]
            faults += held_to(when, one[spans], two[spans], sooner_at(name, HIS, ends))
            for loud, there, _ in way(one[spans], two[spans]):
                worst = max(worst, (loud - there, len(way(one[spans], two[spans])) * 100))
            (had, high), (has, higher) = (total(own_of(side[own])) for side in (one, two))
            if has > had or higher > high + 0.002:
                faults.append(f"LONGER {when}: the computer's own sound {has} ms at {higher:.2f}, 0.9.4 {had} ms at {high:.2f}")
            if ends[1] > ends[0] + 0.002:
                faults.append(f"END {when}: {ends[1]:.4f}, 0.9.4 {ends[0]:.4f}")
            if one[end].split(", ", 1)[1] != two[end].split(", ", 1)[1]:
                faults.append(f"ELSEWHERE {when}: {two[end]}, 0.9.4 {one[end]}")
        apart = app_look_faults(name, one[0], two[0], looks)
        if one[1:] == two[1:]:
            apart = [fault for fault in apart if not fault.startswith("SILENT LONGER")]
        faults += apart
        cause = None
        twin = twins.get((now[name][1], now[name][2]))
        # The silent output's own rows are picked in the fade, and Linux moves nothing as a headset is plugged in.
        picked = AGE.search(name) and not name.startswith(("f, ", "g, ", "e by Linux")) and not re.search(r"moved by nobody|NOT PLAYED", one[0])
        verdict, told = beside_the_old(name, was, two) if picked else (None, "")
        if not picked:
            skip("0.9.4 WITH THE CHANGE SEEN", "his move has no age" if not AGE.search(name) else "nobody moved the default, or the row is not played"
                 if re.search(r"moved by nobody|NOT PLAYED", one[0]) else f"the scene {name[:10]!r} is judged at the same age alone")
        if verdict:
            by_rule[now[name][1], now[name][2], verdict, "as at this age" if one[1:] == two[1:] else "parted at this age"] += 1
        beside = [one] + [was[old][-1].split(" | ") for ms in (3500, 10000) if (old := AGE.sub(f"moved {ms} ms before", name)) in was]
        taken = [joins_sooner(name, side, two) for side in beside if side[1:] != two[1:]] if " joins" in name and not faults else []
        if " joins" in name and faults:
            skip("JOINS SOONER", "the row is louder, longer or ends elsewhere")
        by_join = bool(taken) and all(one and one["ours"] is not None and 0 <= one["ours"] - one["join"] <= 10 and one["first"] >= one["join"] - 99 for one in taken)
        if by_join:
            longest_join = max(taken, key=lambda one: one["theirs"] - one["join"])
            stretched.append((now[name][2], longest_join["theirs"] - longest_join["join"], name, longest_join))
        at = joins_sooner(name, one, two) if " joins" in name and not faults and one[1:] != two[1:] else None
        # Ours alone is silent, and only from the join to 0.9.4's look; the END is equal.
        joins_alone = bool(at) and at["ours"] is not None and 0 <= at["ours"] - at["join"] <= 10 and at["first"] >= at["join"] - 99
        read_then = as_he_acts(two[0])
        # Ours acts on nothing it has not read; an old change is its own old twin where 0.9.4 had read it by its log.
        seen_there = any(is_read and ms <= 0 for ms, is_read in read_log(name, one[0]) or [])
        same_age = one[1:] == two[1:] and (read_then is False or re.search(r"moved (3500|10000) ms before", name) and seen_there)
        by_log = by_our_log(name, was, one, two) if verdict in ("EQUAL", "APART") and "the whole system" in name else None
        if by_log is not None:
            log_says[now[name][1], now[name][2], verdict, "holds" if not by_log else "FAILS"] += 1
        if by_log and verdict == "EQUAL":
            faults.append(f"NOT BY OUR OWN LOG: {'; '.join(by_log[:3])}")
        if verdict == "APART" and by_log == []:
            print(f"BY OUR OWN LOG {name}: {FAMILY if one[1:] != two[1:] else SAME_AGE}")
            cause = FAMILY if one[1:] != two[1:] else cause
        elif verdict == "APART" and same_age and "the whole system" in name:
            print(f"BY {'OUR OWN' if read_then is False else 'THE OLD'} LOG {name}: {SAME_AGE if read_then is False else SEEN_THERE}")
        elif verdict == "APART" and copy_stays(name, one, two):
            faults, cause = [], COPY_STAYS
            if any(is_read and ms <= 0 for ms, is_read in read_log(name, two[0])):
                faults.append(f"{LOST}: his move [{READS.search(two[0])[1]}], ours {two[3]}, {told}")
        elif by_join and verdict == "APART":
            cause = JOINS_SOONER
        elif verdict == "APART" and read_alike(name, one, two):
            print(f"BY BOTH LOGS {name}: {READ_ALIKE}")
        elif verdict and ("the whole system" in name or one[1:] != two[1:]):
            if verdict == "APART":
                print(f"OLD CHANGE APART {name}: {old_apart(name, was, one, two)}")
                finds.append((*worst, name, "also from the same age" if one[1:] != two[1:] else "equal at the same age", told))
            if verdict in ("NOT PLAYED", "APART"):
                if joins_alone and verdict == "APART":
                    cause = JOINS_AND_LETS_GO.format(at["theirs"] - at["join"])
                    print(f"ONLY QUIETER {name}: silent from the join at {at['join']} ms, 0.9.4 from its look at {at['theirs']} ms; the END is equal")
                else:
                    faults.append(f"NOT COMPARED, {told}" if verdict == "NOT PLAYED" else f"{UNLIKE_THE_OLD}: {told}")
            elif verdict == "EQUAL" and one[1:] != two[1:]:
                kept.append((*worst, name, f"now {two[3]}, after {two[6]}; 0.9.4 at this age {one[3]}, after {one[6]}"))
                cause = KEPT_4
            elif one[1:] != two[1:]:
                cause = SOONER_COPY
            elif name.startswith("a, "):
                print(f"NO FIND, equal to 0.9.4 with the change 3.5 and 10 s old, both played, and at the same age: {name}: {two[3]}, after {two[6]}")
        elif verdict is None and joins_alone:
            cause = JOINS_AND_LETS_GO.format(at["theirs"] - at["join"])
            print(f"ONLY QUIETER {name}: silent from the join at {at['join']} ms, 0.9.4 from its look at {at['theirs']} ms; the END is equal")
        if "moved by " in one[0]:
            by_whom[now[name][1], now[name][2], re.search(r"moved by ([^;]*?)(?:, the default looked|;|$)", one[0])[1]] += 1
        if "NOT PLAYED" in one[0]:
            by_whom[now[name][1], now[name][2], "NOT PLAYED: Linux keeps the default the app configured"] += 1
        if (seen := APP_LOOKS.search(one[0])) and "one app" in name:
            gap = int(re.search(r", gap (\d+)", name)[1])
            inside = any(0 <= int(ms) <= gap for ms in seen[1].split(", ") if ms)
            reached[now[name][1], inside, "ALIKE" if one[1:] == two[1:] else cause or "PARTED, NO CAUSE" if faults else "PARTED"] += 1
        if one[1:] != two[1:] and not faults and not joins_alone and cause not in (KEPT_4, SOONER_COPY, JOINS_SOONER, FAMILY, COPY_STAYS):
            cause = parted_by(name, one, two)
            if not cause:
                faults.append(UNCAUSED)
            elif cause == NOTICED and not twin:
                faults.append("ITS OLD TWIN IS NOT EQUAL" if twin is False else f"NOT COMPARED, twin {AGE.sub('moved 3500 ms before', name)} missing")
            elif cause == JOINS_NOW:
                stretch = [total(own_of(side[2]))[0] for side in (one, two)]
                stretches[(now[name][1], now[name][2], *stretch)] += 1
        if early := early_look(name, one, two, faults, was, told_drops):
            faults, cause = early
        if "e by Linux" in name:
            moved = [re.search(r"the default moved by \[(.*?)\]", side[0])[1] for side in (one, two)]
            if not any("the system chooses" in who for who in moved):
                faults.append("UNMET: Linux moved the default in neither version")
        if re.search(r"^b, .* the whole system, moved (3500|10000) ms before, 400 ms .*, gap 50, Windows$", name):
            between = [50 <= int(FIRST_LOOK.search(side[0])[1]) <= 100 for side in (one, two)]
            if not all(between) or not one[3].startswith("ends at 0.0162 copy on headset"):
                faults.append(f"THE CONTROL OF b: a look between the changes {between}, 0.9.4 {one[3]}, wanted at 0.0162 as its copy")
        if name.startswith("b, "):
            print(f"HIS PICK READ {name}: " + "; ".join(f"{version} [{told[1]}], looks [{told[3]}]" for version, side in (("0.9.4", one), ("now", two)) if (told := READS.search(side[0]))))
        old = [was[row][-1].split(" | ") for ms in (3500, 10000) if (row := AGE.sub(f"moved {ms} ms before", name)) in was]
        if verdict in ("EQUAL", "APART") and "the whole system" in name and one[1:] != two[1:] and (step := the_step(one, two, old)):
            ms, high, most = step
            print(f"THE STEP {name}: {high:.4f} for {ms} ms, at most {most:.4f} for 100 ms; {the_young_pick(name, was, one, two)}")
            if ms > 100:
                faults.append(f"{STEP} IS LONGER THAN 100 MS: {ms} ms")
            if high > most + 0.0005:
                faults.append(f"{STEP} IS ABOVE THE FOUND LEVEL AND THE COPY AT HIS MASTER: {high:.4f} for {most:.4f}")
        uncaused = [fault for fault in faults if fault.startswith((UNCAUSED, STEP, UNLIKE_THE_OLD, "NOT COMPARED", "ITS OLD TWIN", "UNMET", "THE CONTROL", "NOT BY OUR", LOST))]
        named = bool(cause) and not uncaused and (not faults or cause in (KEPT_4, SOONER_COPY, FAMILY) and not apart)
        wrong |= bool(faults) and not named
        kind = "NAMED" if named else "RED" if faults else "ALIKE"
        if kind == "RED" and picked:
            red_reads[now[name][1], now[name][2], {None: "not told", True: "read", False: "not read"}[read_then], one[1:] == two[1:]] += 1
        if "refuses to move" in name:
            for version, side in (("0.9.4", one), ("now", two)):
                silent[version, now[name][2]] += "default cable " in side[6]
        if named and not faults:
            causes[now[name][1], now[name][2], kind, cause] += 1
        if faults:
            causes[now[name][1], now[name][2], kind, cause or "NO CAUSE SEEN"] += 1
            faults.insert(0, f"CAUSE {cause or 'NO CAUSE SEEN'}")
        way_out = "after his pick" if "he picks the desk" in name else "after the Stop"
        stops[f"{way_out} 0.9.4 {one[6]}; now {two[6]}", now[name][1], now[name][2]] += 1
        groups[now[name][1], now[name][2]].append((worst, kind, name))
        print(f"{kind} {name}: {'; '.join(faults) or cause or 'equal'}\n    0.9.4: {' | '.join(one)}\n    now:   {' | '.join(two)}")
    for (group, system), rows in sorted(groups.items(), key=lambda one: max(one[1])[0], reverse=True):
        kinds = collections.Counter(kind for _, kind, _ in rows)
        (more, ms), _, name = max(rows)
        print(f"FOLLOWS {group}, {system}: {len(rows)} rows, {', '.join(f'{count} {kind}' for kind, count in sorted(kinds.items()))}; "
              f"worst {more:.4f} louder, {ms} ms{f', {name}' if ms else ''}")
    for (group, system, read_then, alike), count in sorted(red_reads.items()):
        print(f"READ AS HE ACTS {count} red rows, {group}, {system}: his change {read_then} by ours, {'equal to' if alike else 'apart from'} 0.9.4 of the same age")
    for (version, system), count in sorted(silent.items()):
        print(f"LEFT ON THE SILENT OUTPUT, the system refusing: {version} {count} rows, {system}")
    for (group, system, kind, cause), count in sorted(causes.items()):
        print(f"CAUSED {count} {kind}, {group}, {system}: {cause}")
    for loud, ms, name, age, said in sorted(finds, reverse=True):
        print(f"FIND, parts from 0.9.4 with the change 3.5 and 10 s old, {age}, there {loud:.4f} louder for {ms} ms: {name}: {said}")
    for loud, ms, name, said in sorted(kept, reverse=True):
        print(f"NO FIND, equal to 0.9.4 with the change 3.5 and 10 s old, both played, and parts from the same age only, {loud:.4f} louder, {ms} ms: {name}: {said}")
    for (group, system), count in sorted(collections.Counter((name.split(", moved ")[0], name.rsplit(", ", 1)[1]) for _, _, name, _ in kept).items()):
        print(f"PICK-KEPT 4 {count} rows, {group}, {system}")
    for (group, system, verdict, there), count in sorted(by_rule.items()):
        print(f"BESIDE THE OLD CHANGE {count} rows, {group}, {system}: {verdict}, {there}")
    for (group, system, verdict, there), count in sorted(log_says.items()):
        print(f"THE FAMILY RULE {there} in {count} rows, {group}, {system}: {verdict} beside the old change")
    for (group, system, who), count in sorted(by_whom.items()):
        print(f"MOVED BY {count} rows, {group}, {system}: {who}")
    for (group, inside, what), count in sorted(reached.items()):
        print(f"REACHED {count} rows, {group}: 0.9.4 looked at the app from the Off to the next act {inside}: {what}")
    for (group, system, had, has), count in sorted(stretches.items()):
        print(f"JOINED {count} rows, {group}, {system}: the computer's own sound {has} ms, 0.9.4 {had} ms")
    for (group, system), alike in sorted(twins.items()):
        print(f"OLD TWIN {'equal' if alike else 'NOT EQUAL'}: {group}, {system}")
    for system, ms, name, at in sorted(stretched, key=lambda row: row[1:3], reverse=True):
        print(f"JOINS SOONER {name}: a speaker joins at {at['join']} ms, ours takes the silent output at {at['ours']} ms, 0.9.4 at its look at {at['theirs']} ms, {ms} ms: "
              f"ours {at['now']:.4f}, 0.9.4 {at['0.9.4']:.4f} of its own sound beside the joined speaker's copy")
    if stretched:
        print(f"JOINS SOONER, {len(stretched)} rows, longest {max(row[1] for row in stretched)} ms from the join on")
    for (which, then, here), count in sorted(looks.items()):
        print(f"APP LOOKS {count} rows, {which}: one in the fade in 0.9.4 {then}, now {here}")
    for (said, group, system), count in sorted(stops.items(), key=str):
        print(f"GIVEN BACK {count}, {group}, {system}: {said}")
    print(f"NO CAUSE SEEN {sum(count for (_, _, _, cause), count in causes.items() if cause == 'NO CAUSE SEEN')} rows")
    tell_bounds()
    return wrong or not now


MEANT = re.compile(r"MEANT \S+ ((.*?), his level of the speakers ([\d.]+).*?, (Linux|Windows)) \| (.*)$")


def judge_meant(was, now):
    """Rows CHANGELOG has 0.9.4 differ in on purpose: the computer's own sound is never above the level he last chose there."""
    wrong, rows = not_compared(was, now), []
    for name in was.keys() & now.keys():
        one, two = was[name][-1].split(" | "), now[name][-1].split(" | ")
        his, faults = float(now[name][2]), []
        (had, high), (has, higher) = (total(own_of(side[2])) for side in (one, two))
        beside = longest("own sound" in what and "copy on" in what for _, what in rows_of(two[1]))
        if higher > his + 0.002:
            faults.append(f"ABOVE HIS LEVEL: {higher:.2f}, he chose {his:.2f}")
        if "one app to another" in name and not two[0].endswith((" speakers", " none")):
            faults.append(f"STILL SILENT: {two[0]}")
        after = [total(own_of(side[5])) for side in (one, two)]
        if after[1][1] > max(his, after[0][1]) + 0.002 or one[6] != two[6]:
            faults.append(f"PARTED after the Stop: up to {after[1][1]:.2f}, {two[6]}; 0.9.4 {after[0][1]:.2f}, {one[6]}")
        wrong |= bool(faults)
        rows.append((higher - his, has, name, faults, f"own sound {has} ms at {higher:.2f}, 0.9.4 {had} ms at {high:.2f}; beside a copy {beside} ms; "
                     f"{two[0]}, 0.9.4 {one[0]}", one, two))
    for _, _, name, faults, said, one, two in sorted(rows, key=lambda row: row[:3], reverse=True):
        print(f"{'RED' if faults else 'MEANT'} {name}: {'; '.join(faults + [said])}\n    0.9.4: {' | '.join(one)}\n    now:   {' | '.join(two)}")
    return wrong or not now


CALLS = re.compile(r"CALLS \S+ (.*?, Windows) \| (.*)$")


def judge_calls(was, now):
    """The call and the one app end where they do in 0.9.4, each step on the way too, and an app is noted as often as there and kept as one noted once."""
    wrong = not_compared(was, now)
    for name in sorted(was.keys() & now.keys()):
        one, two = was[name][1].split(" | "), now[name][1].split(" | ")
        faults = [f"ours {has}, 0.9.4 {had}" for had, has in zip(one[1:], two[1:]) if had != has]
        if "default speakers and speakers" not in two[-1] or "calls kept 0" not in two[-1] or "the call's app's none" not in two[-1] or "the app's setting none" not in two[-1]:
            faults.append(f"THE END: {two[-1]}")
        if noted := re.search(r"noted (\d+) times.*, kept as noted once (\w+)", two[0]):
            if noted[2] != "true" or two[0] != one[0]:
                faults.append(f"NOTED: {two[0]}, 0.9.4 {one[0]}")
        wrong |= bool(faults)
        print(f"{'RED' if faults else 'AS IN 0.9.4'} {name}: {'; '.join(faults) or two[0]}")
    return wrong or not now


def judge_payback(was, now):
    """The found level and the output go back in 0.9.4's order, and the computer's own sound is on no longer nor louder than there."""
    wrong, too_loud = not_compared(was, now), collections.Counter()
    for name in sorted(was.keys() & now.keys()):
        faults = []
        sent = [[one.rsplit(" at ", 1)[0] for one in side[1].split(", ")] for side in (was[name], now[name])]
        if sent[0] != sent[1]:
            faults.append(f"sent [{', '.join(sent[1])}], 0.9.4 [{', '.join(sent[0])}]")
        (had, high), (has, higher) = (total(own_of(side[2])) for side in (was[name], now[name]))
        if has > had or higher > high + 0.002:
            faults.append(f"the computer's own sound {has} ms at {higher:.2f}, 0.9.4 {had} ms at {high:.2f}")
        for version, over in (("0.9.4", high > 0.502), ("now", higher > 0.502)):
            too_loud[version] += over
        wrong |= bool(faults)
        print(f"{'RED' if faults else 'ALIKE'} {name}: {'; '.join(faults)}\n    0.9.4: [{was[name][1]}] {was[name][2]}\n    now:   [{now[name][1]}] {now[name][2]}")
    print(f"BEFORE ITS LEVEL the output sounds past its found level in {too_loud['0.9.4']} of {len(was)} rows in 0.9.4, {too_loud['now']} of {len(now)} now")
    return wrong or not now


RETRY = re.compile(r"RETRY \S+ (.*? after a look, let go after (\d+) ms, (Linux|Windows)) \| tried at \[(.*?)\] ms \| kept off \[(.*?)\] \| back after (\w+) ms \| plays at ([\d.]+)$")


TRIES_AT_ONCE = "on Linux ours tries the speakers as it hears that the default left them, 0.9.4 at its next look, so ours is back a poll sooner at most"


def judge_retries(was, now):
    """The speakers another app held are back no later than in 0.9.4 and at its level, and no try of ours waits longer."""
    wrong, counts = not_compared(was, now), collections.Counter()
    for name in sorted(was.keys() & now.keys(), key=lambda name: (now[name][2], name.split(",")[0], int(now[name][1]))):
        one, two = was[name], now[name]
        (tried, longest), (tries, longer) = ((at, max([b - a for a, b in zip([0, *at], at)]))
                                             for at in ([int(ms) for ms in side[3].split(", ")] for side in (one, two)))
        late = "no" in (one[5], two[5]) or int(two[5]) - int(one[5])
        kind = "NEVER BACK" if late is True else "ALIKE" if not late else "LATER" if late > 0 else "SOONER"
        first = [int(side[3].split(", ")[0]) for side in (one, two)]
        named = kind == "SOONER" and late >= -500 and now[name][2] == "Linux" and first[1] < first[0]
        faults = [kind] if kind != "ALIKE" and not named else []
        if longer > longest:
            faults.append(f"a try waits {longer} ms, {longest} in 0.9.4")
        if one[6] != two[6]:
            faults.append(f"plays at {two[6]}, {one[6]} in 0.9.4")
        wrong |= bool(faults)
        counts[now[name][2], "a plain control" if int(now[name][1]) <= 10000 else "a step of 0.5 s", kind, late] += 1
        print(f"{'RED' if faults else 'NAMED' if named else 'ALIKE'} {name}: {'; '.join(faults) or TRIES_AT_ONCE * named}\n    0.9.4: tried at {one[3]}, kept off {one[4]}, back after {one[5]} ms at {one[6]}"
              f"\n    now:   tried at {two[3]}, kept off {two[4]}, back after {two[5]} ms at {two[6]}")
    for (system, which, kind, late), count in sorted(counts.items(), key=str):
        print(f"RETRIES {count} {kind}, {system}, {which}: {late} ms after 0.9.4")
    return wrong or not now


def judge_one_app(was, now):
    """Long after the fade every row is as in 0.9.4; in the fade the app's own sound is never longer nor louder than there."""
    plain = {name for name in now if "the fade's end" in name}
    if plain:
        return judge_plain(was, now)
    wrong, counts = not_compared(was, now), collections.Counter()
    for name in sorted(was.keys() & now.keys()):
        one, two = was[name][-1], now[name][-1]
        # From the Off to the On, then from the On.
        parts = [[total(own_of(said)) for said in re.findall(r"own \[(.*?)\] until", side)] for side in (one, two)]
        owns = [(sum(ms for ms, _ in side), max(read for _, read in side)) for side in parts]
        more = any(b[0] > a[0] or b[1] > a[1] + 0.002 for a, b in zip(*parts))
        kind = "ALIKE" if one == two else "RED"
        wrong |= kind == "RED"
        counts[now[name][1], kind] += 1
        print(f"{kind} {name}{'' if more or one == two else ', ' + UNCAUSED}, the app's own sound {owns[1][0]} ms at {owns[1][1]:.2f}, 0.9.4 {owns[0][0]} ms at {owns[0][1]:.2f}\n    0.9.4: {one}\n    now:   {two}")
    for (mover, kind), count in sorted(counts.items()):
        print(f"ONE APP {count} {kind}: {mover}")
    return wrong or not now


def judge_lasts(was, now):
    """How long the computer's own sound plays there over the found level, never longer or louder than in 0.9.4."""
    groups, wrong = collections.defaultdict(list), not_compared(was, now)
    for name in sorted(was.keys() & now.keys()):
        one, two = was[name], now[name]
        for version, side in (("0.9.4", one), ("now", two)):
            print(f"LASTS {version} {name}: {side[1]} ms at {side[2]}, from {side[3]} to {side[4]}, the app's own {side[5]} ms, the level back {side[6]}, went [{side[7]}], ends {side[8]}")
        groups[re.sub(r", Off \d+ ms after a look", "", name)].append((int(one[1]), int(two[1]), one[2], two[2], int(one[5]), int(two[5])))
        if int(two[1]) > int(one[1]) or float(two[2]) > float(one[2]) or int(two[5]) > int(one[5]) or one[8] != two[8]:
            wrong = True
            print(f"RED {name}: 0.9.4 {one[1]} ms at {one[2]}, now {two[1]} ms at {two[2]}")
        elif one[1:] != two[1:]:
            wrong = True
            print(f"RED {UNCAUSED} {name}: 0.9.4 {one[1:]}, now {two[1:]}")
    for version, side in (("0.9.4", was), ("now", now)):
        for which in ("fading", "faded"):
            rows = [one for name, one in side.items() if ("an older speaker" in name) == (which == "fading")]
            loud = [one for one in rows if int(one[1])]
            print(f"OVER THE FOUND LEVEL {version}, {'an older speaker still fades' if which == 'fading' else 'the last speaker alone fades'}: {len(loud)} of {len(rows)} rows, "
                  f"{spread([int(one[1]) for one in loud] or [0])} ms at {spread([float(one[2]) for one in loud] or [0.0])}")
    for name, rows in sorted(groups.items()):
        said = [f"{version} {min(row[i] for row in rows)}-{max(row[i] for row in rows)} ms at {max(row[i + 2] for row in rows)}, the app's own "
                f"{min(row[i + 4] for row in rows)}-{max(row[i + 4] for row in rows)} ms" for i, version in enumerate(("0.9.4", "now"))]
        print(f"FOUND LEVEL {name}, {len(rows)} places in the look: {'; '.join(said)}")
    return wrong or not now


CHANGE_HEARD = ("ours hears at once that the default changes as the speaker leaves or returns, 0.9.4 at its next look: the computer's own sound is back, "
                "and the copy again, at most one look sooner, on the same output and with the same END")
KEEPS_LAST = "the level he sets as the app switches the speaker stays, 0.9.4 puts the found one over it as the copy starts"


def default_moves(path):
    """Where each scene's default went after the change, and when."""
    with open(path, encoding="utf-8", errors="replace") as log:
        found = (re.match(r"WRITES \S+ (.*?, (?:Linux|Windows)) \| default \[(.*?)\] \| app", line) for line in log)
        return {got[1]: [(out, int(ms)) for out, ms in re.findall(r"Console (\S+) at (\d+) ms on \S+ in (?!the start)[^,\]]* done", got[2])] for got in found if got}


def noticed_at_once(name, one, two, theirs, ours, was_line, now_line):
    """What keeps a row from that cause, by when each default moved."""
    if not name.startswith(("PlugDrops ", "UnpluggedThenOn ")):
        return None
    faults, sooner = [], [was[1] - now[1] for was, now in zip(theirs, ours)]
    # On Linux ours leaves the default to the system; the own sound below has to be on the output 0.9.4 sets.
    if name.endswith(", Linux") and ours[:1] and ours[0][0] == "none" and theirs:
        ours = [(theirs[0][0], ours[0][1]), *ours[1:]]
    if not ours or [out for out, _ in theirs] != [out for out, _ in ours] or theirs[0][1] % LOOK_MS:
        return [f"the defaults went {ours}, in 0.9.4 {theirs}"]
    if sooner[0] <= 0 or not all(0 <= ms <= LOOK_MS for ms in sooner):
        faults.append(f"MORE THAN ONE LOOK SOONER: {sooner} ms")
    if one[2] != two[2] or one[5] != two[5]:
        faults.append(f"ANOTHER END: {two[2]}, 0.9.4 {one[2]}")
    a, b = rows_of(one[4]), rows_of(two[4])
    own = f"own sound on {ours[0][0]}"
    level = max((sound for sound, what in a if what == own), default=0.0)
    loud = [at for at, (x, y) in enumerate(zip(a, b)) if y[0] > x[0] + 0.002]
    if any(own not in b[at][1] or b[at][0] > level + 0.002 for at in loud) or loud != list(range(len(loud))) or len(loud) * 100 > sooner[0]:
        faults.append(f"LOUDER ELSEWHERE than its own sound at {level} until 0.9.4's look: {[(at * 100, b[at]) for at in loud]}")
    quiet = less(one[4], two[4])
    if quiet and (len(sooner) < 2 or len(quiet) * 100 > sooner[1] + 100 or any(had[1] != own or not has[1].startswith("copy on ") for _, had, has in quiet)):
        faults.append(f"QUIETER ELSEWHERE than where the copy is back sooner: {quiet[:3]}")
    if writes_of(was_line) != writes_of(now_line):
        faults.append(f"ANOTHER WRITE THERE: 0.9.4 {writes_of(was_line)}, ours {writes_of(now_line)}")
    began = spans_of(was_line)
    for at, ((_, had), (sound, what)) in enumerate(zip(a, b)):
        if (copy := re.fullmatch(r"copy on headset x ([\d.]+)", what)) and not had.startswith("copy on "):
            until = [*(start for start, _ in began[1:]), math.inf]
            his = max((level / 100 for (start, level), end in zip(began, until) if start < (at + 1) * 100 and end > at * 100), default=0.0)
            if sound > his * float(copy[1]) + 0.002:
                faults.append(f"ABOVE HIS LEVEL at {at * 100} ms: the copy at {sound:.4f}, his level {his:.2f} there makes {his * float(copy[1]):.4f}")
    return faults


def keeps_last(name, one, two, was_line, now_line):
    """What keeps a row from that cause."""
    if not name.startswith(("AppToSystem ", "SystemToApp ", "SourceRefusedThenStart ")):
        return None
    his, faults = round(float(two[5]) * 100), []
    if one[5] != two[5] or end_of(now_line) != his or writes_of(now_line) or float(two[2].split()[0]) != float(two[5]):
        faults.append(f"NOT HIS LAST LEVEL: ends at {end_of(now_line)}, his {his}, ours wrote {writes_of(now_line)}")
    if [level for _, level in writes_of(was_line)] != [end_of(was_line)]:
        faults.append(f"0.9.4 wrote {writes_of(was_line)} and ends at {end_of(was_line)}")
    if way(one[4], two[4]):
        faults.append("LOUDER THAN 0.9.4 on the way")
    return faults


def judge_set_off(was, now, was_defaults, now_defaults):
    """Alike once 0.9.4 looked between the fade's end and the On, and at the END with no On; ours at the older level has no name yet and stays red."""
    counts, odd, older = collections.Counter(), [], []
    between, by_row = "sets 0.2", collections.Counter()
    moved, lines, named = [default_moves(path) for path in sys.argv[1:3]], [beside(path) for path in sys.argv[1:3]], collections.Counter()
    for name in sorted(was.keys() | now.keys()):
        one, two = was.get(name), now.get(name)
        if not one or not two:
            odd.append(f"{name}: played by one version")
            continue
        for version, row in (("0.9.4", one), ("now", two)):
            print(f"ROW {version} {name}: first {row[1]}{row[3]}, his {row[5]}, end {row[2]}, 0.9.4 looked {one[0]} | {row[4]}")
        said = f"{name}: the copy begins at 0.9.4 {one[1]}, now {two[1]}; END 0.9.4 {one[2]}, now {two[2]}; 0.9.4 {'had' if one[0] else 'had not'} looked"
        without = "no On after it" in name
        faults = None
        if one[1:5] != two[1:5]:
            faults, cause = noticed_at_once(name, one, two, *(side.get(name, []) for side in moved), *(side.get(name, "writes [(0, 0)]" if side is lines[0] else "writes []") for side in lines)), CHANGE_HEARD
            if faults is None and name in lines[0] and name in lines[1]:
                faults, cause = keeps_last(name, one, two, *(side[name] for side in lines)), KEEPS_LAST
        if faults is not None:
            odd += [f"{said}; {fault}: {cause}" for fault in faults]
            over = way(one[4], two[4])
            odd += held_to(name, one[4], two[4], None, cause, max((sound for sound, _ in rows_of(one[4])), default=0.0), LOOK_MS) if over else []
            named[cause] += not faults
            by_row["red" if faults else "named", name.rsplit(", ", 1)[1]] += 1
            counts[name.split(" at 0.76")[0] + f", On, {'looked' if one[0] else 'not looked'}", "past its bound" if faults else "named"] += 1
            continue
        same = one[1:3] == two[1:3] and one[1] != "never"
        # The copy he switched on starts sooner on Linux, at the level 0.9.4 starts it at.
        begins = float(one[1]) * 0.216 if same else None
        over = held_to(name, one[4], two[4], sooner_at(name, begins, (one[2].split()[1], two[2].split()[1])) if same else None)
        odd += over
        quiet = less(one[4], two[4])
        if quiet:
            odd.append(f"{UNCAUSED} {name}: {quiet[:3]}")
        by_row["equal" if one[4] == two[4] else "red" if over or quiet else "a copy sooner", name.rsplit(", ", 1)[1]] += 1
        if one[1:3] == two[1:3]:
            kind = "alike"
        elif not without and not one[0] and one[1] == one[5] == two[5] and "never" not in (one[1], two[1]) and float(two[1]) > float(two[5]):
            kind = "ours at the older level"
            older.append(said)
        else:
            kind = "anything else"
            odd.append(f"{said}; the defaults since the Off, 0.9.4 {was_defaults.get(name)}, now {now_defaults.get(name)}")
        road = "" if between in name else name.split(" at 0.76")[0] + ", "
        counts[road + ("no On" if without else f"On, {'looked' if one[0] else 'not looked'}"), kind] += 1
    for line in odd:
        print(f"RED ANYTHING ELSE {line}")
    for line in older:
        print(f"RED OLDER LEVEL, no name yet: {line}")
    for (when, kind), count in sorted(counts.items()):
        print(f"SETOFF {when}: {count} {kind}")
    for (kind, system), count in sorted(by_row.items()):
        print(f"SETOFF ROW BY ROW {system}: {count} {kind}")
    for cause, count in named.items():
        print(f"NAMED {count} scenes: {cause}")
    tell_bounds()
    return bool(odd or older or not now)


ACT = re.compile(r"ACT \S+ (.*?) \| (.*?) \| (from .*?) \| the window: (.*)$")


def acts(path):
    with open(path, encoding="utf-8", errors="replace") as log:
        found = (ACT.match(line.rstrip()) for line in log)
        return {one[1]: one.groups()[1:] for one in found if one}


def judge_acts(was, now):
    """A volume he moves while it streams is heard and shown at 0.9.4's ms and level."""
    red, times = [], collections.Counter()
    for name in sorted(was.keys() | now.keys()):
        one, two = was.get(name), now.get(name)
        if not one or not two:
            red.append(f"{name}: played by one version")
            continue
        for version, row in (("0.9.4", one), ("now", two)):
            print(f"ACT {version} {name}: {' | '.join(row)}")
        for what, had, has in zip(("volume", "sound", "window"), one, two):
            times[what, "alike" if had == has else "APART"] += 1
            if had != has:
                red.append(f"{name}, the {what}: 0.9.4 {had}, now {has}")
    for line in red:
        print(f"RED {line}")
    for (what, kind), count in sorted(times.items()):
        print(f"ACTS the {what}: {count} {kind}")
    return bool(red) or not now


def beside(path):
    lines = {}
    with open(path, encoding="utf-8", errors="replace") as log:
        for line in log:
            if line.startswith("BESIDE "):
                name, _, result = line.split(" ", 2)[2].strip().partition(" | ")
                lines[name] = result
    return lines


KEPT = re.compile(r"KEPT \S+ (.*?) \| (\S+) (\S+)$")
STAYS = "his level stays through a restart onto an output left to the computer, 0.9.4 puts the found one back"
UNREAD = "0.9.4 writes the found level to an output whose volume does not read, now it waits until it reads (S472, S512)"
MOVES_OTHER = "the default is another output, by a cause named above, so its volume keys move another one"
AT_THE_END = "a level he sets less than a look before the stream ends is the one played at next, 0.9.4 forgets it"
PAID = "the copy played there in one version only, or not as long, and each puts back what it found"
ONCE = "the found level goes back once, as that stream ends; 0.9.4 had paid it early and leaves his last one"
LATER_KEPT = "a level set in the stream before stays through a start in its fade, 0.9.4 puts the found one back"
OWES = "each output AudioSync played on gets its found level back: 0.9.4 played there before the default moved off it"
ITS_LAST = "the copy starts at the level he last set there, sooner than in 0.9.4 or where 0.9.4 lost it"
IN_THE_WAIT = "a volume set while a start waits stays, 0.9.4 goes back to the one before it"


OWN_SOUND = "the output is the default, so the computer's own sound plays there and the copy ends at once"
FREES = "a speaker where the computer plays starts a look later, once the computer's sound has left it"
LOOKS = "the default moves to the silent output a look sooner or later than in 0.9.4, or the stream ends first"
UNWRITTEN = "the default stays while the settings file can't be written, 0.9.4 moves it (S469)"
SOONER = "the copy starts as the app hears of a change, 0.9.4 waits for its next look"
UNMUTES = "unmuting after a launch goes back to the Master from before the mute, 0.9.4 forgot it and takes 50"
MUTE_READ = "a mute or a Master at 0 set before the settings file reads stays, 0.9.4 loses it, so the next press does the opposite"
# What an output reads in 0.9.4 and now where each order was read by hand: at a step's PAID line, or at the end.
PAYS = {"103": ("headset", 0.41), "276": ("speakers", 0.93), "335": ("desk", 0.63),
        "376": ("desk", 0.51), "397": ("desk", 0.51), "469": ("desk", 0.01)}
ENDS = {"417": ("headset", 0.44, 0.2), "27704": ("desk", 0.02, 0.61),
        "477": ("desk", 0.2, 0.9), "562": ("desk", 0.9, 0.9),
        "196": ("desk", 0.9, 0.9), "41214": ("speakers", 0.9, 0.9)}
BOTH_PRESSES = "ours follows both his Mute presses, 0.9.4 lost the first when the settings file read"
# A look at each volume report put a found level back early in these, so without it they are 0.9.4's.
NO_LOOK = "35 376 397 103 280 218 6 101 249".split()
# The speakers' found level and his own in the stream before, in the rows that start again inside a 500 ms fade.
KEPT_IN_FADE = {"50080": (0.47, 0.69), "50180": (0.47, 0.69)}
IN_THE_FADE = "the found level is back in the wait"
# What an order must part by; without that cause it is red.
MUST_PART = {"6": BOTH_PRESSES}
# Both versions end at his last level there; the order no longer reaches the moment its old number was read at.
BOTH_LAST = {"289": "speakers", "17118": "speakers", "27909": "speakers"}
BY_NUMBER = {*PAYS, *ENDS, *BOTH_LAST, "237"}


def both_presses(key, steps):
    """The steps where one version is silent and the other sounds since a Mute he pressed with the settings file unread."""
    found, ours, theirs, lost = set(), 0, 0, False
    for at, (was, now) in enumerate(steps):
        act = was[0]
        if act == "Mute":
            ours, theirs = ours + 1, theirs + 1
            lost |= now_real[key][at - 1][1] if at else False
        elif act.startswith("ReadFile"):
            theirs = 0
        elif act.startswith(("Master", "Quit", "Kill", "Recall")):
            ours, theirs, lost = 0, 0, False
        gains = {id: (was[7][id], now[7][id]) for id in was[7].keys() & now[7].keys()}
        if lost and gains and was[3] == now[3] and was[1] == now[1] and ours % 2 != theirs % 2:
            if all((one == 0) == (theirs % 2 == 1) and (two == 0) == (ours % 2 == 1) for one, two in gains.values()):
                found.add(at)
    return found


def by_cause(key, steps, parted):
    """The causes of an order whose END is equal, and the steps each stands for; every other step stays red."""
    if [side[1:3] for side in steps[-1]][0] != [side[1:3] for side in steps[-1]][1]:
        return None, set()
    # The AirPlay speaker a quit leaves on in the file of ours alone (KEPT_ON), and nothing else apart there.
    quits = {at for at, (was, now) in enumerate(steps) if was[1:5] == now[1:5] and was[6:] == now[6:] and now[5] - was[5] == DEN and kept_over_the_quit(key, at)}
    left, causes, theirs = {at - 1 for at, _ in parted} - quits, [KEPT_ON] if quits else [], set(quits)
    for cause, found in ((BOTH_PRESSES, both_presses(key, steps)),):
        if left & found:
            causes.append(cause)
            theirs |= left & found
            left -= found
    return "; ".join(causes) or None, theirs


def parted_steps(steps):
    """Each step where an output's level, the default, or who plays and how loud is not 0.9.4's."""
    for at, (one, two) in enumerate(steps, 1):
        gains = one[7].keys() == two[7].keys() and all(abs(one[7][id] - two[7][id]) <= 1e-5 for id in one[7])
        levels = all(abs(had - has) <= 0.002 for had, has in zip(one[2], two[2]))
        if not (gains and levels) or one[1] != two[1] or one[5:7] != two[5:7]:
            yield at, f"{one[0]}: 0.9.4 {one[2]} on {one[1].rsplit('.')[-1]}, {sound(one)}; now {two[2]} on {two[1].rsplit('.')[-1]}, {sound(two)}"
OFF_ON = re.compile(r"(Off, .*?), found (\S+) his 0.5, the default picked (\d+) ms before while (\w+), .*, (\w+)$")


def off_on_ends(set_to, found, picked, playing, system, there):
    """Where a speaker switched off ends in 0.9.4 and now, by whether 0.9.4's copy is still there at the Off."""
    # 0.9.4 looks at the default every 3 s of the scene's clock (v0.9.4 controller.rs:130, 1978), and he picks it 9,600 ms in.
    # That look between the Off and the On lets go of the picked default, and the found level goes back over any he set.
    on = re.search(r"On (\d+) ms after Off", set_to)
    if there and system == "Windows" and on and int(picked) < 12_000 - 9_600 < int(picked) + int(on[1]):
        return found, 0.4 if "0.4" in set_to else found
    late = set_to.startswith(("Off, On 600", "Off, he sets 0.4, On 600"))
    if set_to == "Off, nothing more":
        return (found, found) if playing == "playing" else None
    if playing == "stopped":
        both = 0.5 if late or "0.4" not in set_to else 0.4
        return both, both
    if "0.4" in set_to:
        return (0.5, 0.4) if there and late else (0.4, 0.4)
    # On Linux 0.9.4 leaves out the picked default at its next look (v0.9.4 controller.rs:2027), so that copy has ended before
    # the Off and the found level goes back at the poll after it (device_volume.rs:353), as in ours.
    # On Windows it looks at the default every 3 s only, and an On right after an Off before that look keeps his.
    return (0.5, found) if there else (found, found)


def changed_over(path):
    """When the copy on the output he picked as the default ended, None while it still played at the Off."""
    with open(path, encoding="utf-8", errors="replace") as log:
        found = (re.match(r"CHANGED \S+ (.*?) \| (.*)$", line.strip()) for line in log)
        return {one[1]: one[2] for one in found if one}


def judge_changed(was, now):
    """0.9.4 plays on there until it looks: never past its half second on Linux, up to 3 s on Windows, ours until the notice."""
    red = 0
    for name, ours in now.items():
        picked, system = int(re.search(r"picked (\d+) ms", name)[1]), name.rsplit(", ", 1)[1]
        after = [None if line == "still there at the Off" else int(re.match(r"\d+", line)[0]) for line in (was[name], ours)]
        limit = 500 if system == "Linux" else 3000
        good = after[1] is not None and after[1] <= 100 and (after[0] is not None and after[0] <= limit or
                                                               after[0] is None and system == "Windows" and picked < limit)
        red += not good
        if "Off, nothing more" in name or not good:
            print(f"{'CHANGED' if good else 'RED'} {name}: 0.9.4 {was[name]}, now {ours}")
    return bool(red)


def judge_off_on(was, now, there):
    """Every scene of a speaker switched off, by the rule each version follows there."""
    red = 0
    for name, line in now.items():
        if not (scene := OFF_ON.match(name)):
            continue
        ends = [float(re.search(r"ends at ([\d.]+)", one)[1]) if "ends at" in one else None
                for one in (was.get(name, ""), line)]
        stays = there.get(name) == "still there at the Off" if there else scene[3] == "500" and scene[5] == "Windows"
        wanted = off_on_ends(scene[1], float(scene[2]), *scene.groups()[2:], stays and scene[4] == "playing")
        good = ends[0] == ends[1] if wanted is None else tuple(ends) == wanted
        red += not good
        print(f"{'OFFON' if good else 'RED'} {name}: ends 0.9.4 {ends[0]}, now {ends[1]}, wanted {wanted or 'the same'}")
        if scene[1] in ("Off, nothing more", "Off, On 300 ms after Off") and scene[4] == "playing":
            for version, one in (("0.9.4", was.get(name, "")), ("now", line)):
                heard = one.split("; ")[1] if "; " in one else "NOT PLAYED"
                print(f"HEARD {version} {name}: {heard}")
    return bool(red)


def ordinary(path):
    with open(path, encoding="utf-8", errors="replace") as log:
        found = (re.match(r"ORDINARY \S+ (.*?) \| ([\d.]+), heard ([\d.]+) (.*)$", line.strip()) for line in log)
        return {one[1]: (float(one[2]), float(one[3]), one[4]) for one in found if one}


def judge_ordinary(was, now):
    """After a session on his default, the level found before it is back in both, and the computer plays there at it."""
    red = 0
    for name in sorted(was.keys() | now.keys()):
        found = float(re.search(r"found ([\d.]+)", name)[1])
        wanted = found, found, "own sound on headset"
        good = was.get(name) == now.get(name) == wanted
        red += not good
        print(f"{'ORDINARY' if good else 'RED'} {name}: 0.9.4 {was.get(name)}, now {now.get(name)}")
        if name in was and was[name] != wanted:
            print(f"RED {name}: 0.9.4 does not put the found level back")
    if now:
        print(f"ORDINARY {len(now)} scenes, {red} red")
    return bool(red)


def kept(path):
    with open(path, encoding="utf-8", errors="replace") as log:
        found = (KEPT.match(line.strip()) for line in log)
        return {one[1]: (float(one[2]), float(one[3])) for one in found if one}


def next_sessions(path):
    with open(path, encoding="utf-8", errors="replace") as log:
        found = (re.match(r"NEXT \S+ (.*?) \| (.*)$", line.strip()) for line in log)
        return {one[1]: one[2] for one in found if one}


def turned(path):
    with open(path, encoding="utf-8", errors="replace") as log:
        found = (re.match(r"TURNED \S+ (.*?) \| \[(.*)\]$", line.strip()) for line in log)
        return {one[1]: [float(read) for read in one[2].split(", ")] for one in found if one}


def judge_turned(was, now):
    """In the wait, before the end, after it, in the next session and after its Stop."""
    red = 0
    for name, reads in now.items():
        found, his, later = map(float, re.search(r"found (\S+) his (\S+) then ([\d.]+)", name).groups())
        for version, got, wanted in (
            ("0.9.4", was.get(name), [found, later, later, later, 0.4]),
            ("now", reads, [his, later, found, found, 0.4]),
        ):
            red += got != wanted
            print(f"{'TURNS' if got == wanted else 'RED'} {version} {name}: {got}, wanted {wanted}")
    return bool(red)


def judge_kept(was, now):
    """What each version reads before the Stop and after it, by the scene's own levels."""
    red, named = [], collections.Counter()
    for name, ends in now.items():
        found, before = map(float, re.search(r"found (\S+) his ([\d.]+)", name).groups())
        moved = re.search(r"he sets ([\d.]+) in the wait", name)
        his = float(moved[1]) if moved else before
        old = was.get(name)
        # The whole system on an output it plays on itself: no copy was there when he set it.
        uncopied = name.startswith(("SystemToApp, no silent", "SenderWithSystem, no silent"))
        wanted = (his, his) if uncopied else (his, found)
        if ends != wanted:
            red.append(f"{name}: now {ends}, not {wanted}")
        if name.startswith("AppToSystem, no silent output") or "the computer's own sound there" in name:
            # In 0.9.4 nothing is owed any more, so a level set later stays through the Stop.
            if old != (found, found):
                red.append(f"{name}: 0.9.4 {old}, not {(found, found)}")
            named[STAYS] += old != ends
        elif moved and not uncopied:
            if old != (before, found):
                red.append(f"{name}: 0.9.4 {old}, not {(before, found)}")
            named[IN_THE_WAIT] += old != ends
        elif old != ends:
            red.append(f"{name}: 0.9.4 {old}, now {ends}")
    for cause, count in named.items():
        print(f"NAMED {count} scenes: {cause}")
    for line in red:
        print(f"RED {line}")
    print(f"KEPT {len(now)} scenes, {len(red)} red")
    return bool(red)


REAL = re.compile(r"REAL \S+ (\d+) (\w+) (\d+) master ([\d.]+) unread (\w+) rows \[(.*)\] engaged (\w+) switched (\w+) holds (\w+) fades (\d+)"
                  r" ?(?:network (\[.*\]))?$")
GIVES_BACK = "0.9.4 stays on the silent output after a kill or quit there with the settings file unread, ours gives his speaker back"
READ_SINCE = "0.9.4 stays on the silent output since a launch with the settings file unread, which has read since in ours"
NO_TIME = "his pick stays through a Stop and a start with no look between, 0.9.4 goes to the silent output"
OWN_PICK = "he picked another default while AudioSync streamed, and the default stays a real one"


def reals(path):
    """After each step: the Master the app has, whether its settings file is unread, each output's row and zone,
    whether a network speaker plays, and whether the switch has a record of his speaker or holds the default out, is engaged, and how many fades run."""
    steps = {}
    with open(path, encoding="utf-8", errors="replace") as log:
        for line in log:
            if got := REAL.match(line):
                rows = re.findall(r'\("([\w-]+)", ([-\d.]+), ([-\d.]+)\)', got[6])
                rows = {id: (float(row), float(zone)) for id, row, zone in rows}
                steps.setdefault((got[1], got[2]), {})[int(got[3])] = float(got[4]), got[5] == "true", rows, got[11] not in (None, "[]"), got[8] == "true", got[9] == "true", got[7] == "true", int(got[10])
    return steps


def disks(path):
    """The network speakers each version's file has on after each step."""
    steps = {}
    with open(path, encoding="utf-8", errors="replace") as log:
        for line in log:
            if got := re.match(r"DISK \S+ (\d+) (\d+) network speakers on in the file (\[.*?\])", line):
                steps[got[1], int(got[2])] = set(re.findall(r'"([^"]*)"', got[3]))
    return steps


def kept_over_the_quit(key, at):
    """Whether the quit at step `at` left the den on in this version's file only."""
    return DEN <= now_disk.get((key[0], at), set()) and not DEN & was_disk.get((key[0], at), DEN)


def hears(side):
    """What each output sends: the computer's own sound at gain 1, and the copy, at the volume it reads."""
    own = [id for id in IDS if side[1].endswith("}." + id)]
    return {id: side[2][i] * ((id in own) + side[7].get(id, 0.0)) for i, id in enumerate(IDS) if side[2][i] >= 0}


TAKEN_BACK = ("no speaker is on and there since the file read, or since the first start after it, so ours has the computer's own "
              "sound back at its own level; 0.9.4 has no record of his speaker and stays silent")
ALL_AT_HIS_ZERO = "every output it plays on reads a 0 he set there last, 0.9.4 put the found level back"
HIS_ZERO = "the output reads the 0 he set there last, in 0.9.4 his volume key moved it from there"
ZERO_BACK = ("the output was found at 0, which ours puts back as the stream ends; 0.9.4 put it back while it streamed and leaves "
             "his last level (LINE-STOP)")
BOTH_OWN = "the default none picked is the system's (S477, 24e3f5207), and 0.9.4 plays the computer's own sound on another output"
KEY_SINCE = "his volume key moved another output than in 0.9.4, as the default is another by a cause named above, and only he has moved either since"
FOUND_FIRST = "the found level goes back as the copy ends, 0.9.4 still owes the same one and puts it back at its next look or launch"
KEPT_SILENT = "the AirPlay speaker kept on over the quit is on in ours alone, so the default is the silent output for it"
A_LOOK = "a speaker starts, or the default moves, a look later than in 0.9.4, and is heard by the app's next look"
HELD_BOTH = "a speaker turned on while the settings file can't be written leaves the default where it is until the stream ends"


def speaker_there(side):
    """Whether an output that is on is plugged in."""
    return any(side[2][i] >= 0 and any(on.endswith("}." + id) for on in side[5]) for i, id in enumerate(IDS))


def taken_back(key, steps, at, id):
    launch = last_launch(steps, at)
    if launch is None or "cable" not in steps[at][0][1] or not steps[at][1][1].endswith("}." + id):
        return False
    started = any(was[6] and now[6] and "cable" in was[1] and was[1] == now[1] and was[3] and now[3]
                  and not now_real[key][j][1] and now_real[key][j][4] and not was_real[key][j][4]
                  for j, (was, now) in enumerate(steps[: at + 1]) if j > launch)
    now = steps[at][1]
    level = abs(hears(now)[id] - now[2][IDS.index(id)]) < 1e-5
    read = next((j for j in range(launch, at + 1) if not now_real[key][j][1]), at)
    never_on = not any(side[5] for step in steps[read : at + 1] for side in step)
    return (started or never_on) and level and not was_real[key][at][4] and not now[3] and not speaker_there(now)


def at_his_zero(steps, at, id):
    """Whether ours reads 0 there and 0 is the last level he set on it, by its slider or its key."""
    i = next(i for i, one in enumerate(IDS) if id == one or id.endswith("}." + one))
    told = [act for (act, *_), _ in steps[: at + 1] if act.startswith(f"DeviceLevel({i}, ")]
    return steps[at][1][2][i] == 0 and bool(told) and told[-1].startswith(f"DeviceLevel({i}, 0.0,")


def zero_goes_back(key, steps, at, i):
    """Whether ours put a found level of 0 back on output `i` as the stream ended, where 0.9.4 had put it back while it streamed,
    before his last level."""
    def put(memos, j):
        return any(id == IDS[i] and level == 0 for id, level in memos.get((*key, j), ([], {}, {}))[0])

    paid = max((j for j in range(1, at + 1) if put(now_memo, j)), default=None)
    if paid is None or any(act.startswith(f"DeviceLevel({i}, ") for (act, *_), _ in steps[paid + 1 : at + 1]):
        return False
    his = max((j for j in range(1, paid) if steps[j][0][0].startswith(f"DeviceLevel({i}, ")), default=0)
    ends = steps[paid][1][0].startswith(("Off", "Stop", "Wait")) and not steps[paid][1][6]
    owed = now_memo.get((*key, paid - 1), ([], {}, {}))[1].get(IDS[i]) == 0
    return ends and owed and any(put(was_memo, j) and steps[j][0][6] for j in range(1, his))


def why_silent(key, steps, at, met, causes):
    """Why ours alone is silent, and whether that is allowed."""
    was, now = steps[at]
    if met is True and (beside_its_own(steps, at) or waits(steps, at, causes) or default_a_look_apart(steps, at) is True):
        return A_LOOK, True
    for i, id in enumerate(IDS):
        if now[1] == was[1] and now[1].endswith("}." + id):
            if now[2][i] == -1.0 != was[2][i]:
                return UNREAD, True
            told = [act for (act, *_), _ in steps[: at + 1] if act.startswith(f"DeviceLevel({i}, ")]
            if now[2][i] == 0 and told and told[-1].startswith(f"DeviceLevel({i}, 0.0,"):
                return HIS_ZERO, True
            if now[2][i] == 0 and zero_goes_back(key, steps, at, i):
                return ZERO_BACK, True
    if now[3] and all(at_his_zero(steps, at, id) for id in now[3]):
        return ALL_AT_HIS_ZERO, True
    quit_at = last_launch(steps, at)
    if quit_at is not None and now[5] - was[5] == DEN and "cable" in now[1] and kept_over_the_quit(key, quit_at):
        return KEPT_SILENT, True
    return "silent in ours alone, " + ("until the next look" if met is True else "until the order ends" if met else "past the next look"), False


def held_in_both(key, steps):
    """The steps of a stream that leaves the default for want of a file, and those not equal in both."""
    crash = picked = False
    held, apart = 0, []
    for at, (was, now) in enumerate(steps):
        if was[0] in ("Quit(true)", "Kill(true)"):
            crash, picked = at > 0 and "cable" in steps[at - 1][1][1], False
        elif was[0].startswith(("Quit", "Kill")):
            picked = False
        picked |= was[0].startswith("Default")
        sides = was_real[key][at], now_real[key][at]
        waits_out = all(side[5] and not side[4] for side in sides)
        if crash and not picked and waits_out and not sides[1][1] and was[6] and now[6] and speaker_there(now):
            held += 1
            # The volumes themselves are judged step by step below.
            if was[1] != now[1] or was[7].keys() != now[7].keys() or any(abs(was[7][id] - now[7][id]) > 1e-5 for id in was[7]):
                apart.append(f"{key}, step {at + 1}, {was[0]}: HELD in both, 0.9.4 {was[7]} on {was[1]}, now {now[7]} on {now[1]}")
    return held, apart


def pays_early(steps, at, i, owed, agreed):
    """Whether one version reads the found level `owed` and the other the level `agreed` before it, ours the found one only with its stream over."""
    was, now = steps[at]
    return sorted((was[2][i], now[2][i])) == sorted((owed, agreed)) and (now[2][i] == agreed or not now[6] or not was[3])


def level_cause(key, steps, at, i):
    one, two = (side[2][i] for side in steps[at])
    return (replugged(key, steps, at, i) or paid_at_launch(key, steps, at, i) or cause_of(steps, at, i) or paid_later(key, steps, at, i) or by_writes(key, steps, at, i) or paid_apart(key, steps, at, i) and PAID_APART
            or parted_since(key, steps, at, i) or ((one_look_early(key, steps, at, IDS[i]) or (False,))[0] and ONE_LOOK_EARLY))


def last_launch(steps, at):
    return max((j for j in range(at + 1) if steps[j][0][0].startswith(("Quit", "Kill"))), default=None)


def gives_back(key, steps, at, id):
    """Whether 0.9.4 was killed or quit on the silent output and launched with its file unread, and ours wrote no volume."""
    stuck = at
    while stuck and "cable" in steps[stuck - 1][0][1]:
        stuck -= 1
    held = [j for j in range(stuck + 1, at + 1) if steps[j][0][0] in ("Quit(true)", "Kill(true)") and was_real[key][j][1]]
    if not held or "cable" not in steps[at][0][1] or not steps[at][1][1].endswith("}." + id):
        return None
    launch = last_launch(steps, at)
    if held[-1] != launch or not all(now_real[key][j][1] for j in range(launch, at + 1)):
        return TAKEN_BACK if taken_back(key, steps, at, id) else READ_SINCE
    # What he sets himself is recorded as a write too.
    wrote = any(one == id for j in range(launch, at + 1) if not steps[j][0][0].startswith("DeviceLevel")
                for one, _ in now_memo.get((*key, j), [[]])[0])
    return "ours wrote a volume at the give-back" if wrote else GIVES_BACK


def why_heard(key, steps, at, id, causes):
    """The cause of a louder output, and whether it is allowed."""
    if cause := gives_back(key, steps, at, id):
        return cause, cause in (GIVES_BACK, TAKEN_BACK)
    acts = [was[0] for was, _ in steps[: at + 1]]
    picks = [j for j, act in enumerate(acts) if act.startswith(("Default(", "DefaultNow(")) and steps[j][1][1].endswith("}." + id)]
    runs = [now[6] for _, now in steps[: at + 1]]
    begun = max((j for j in range(1, at + 1) if runs[j] and not runs[j - 1]), default=0)
    if picks and picks[-1] < begun and not any(act.startswith("Wait") for act in acts[picks[-1] : begun]):
        return NO_TIME, False
    if any(act.startswith(("Default(", "DefaultNow(")) for act in acts[begun:]):
        return OWN_PICK, False
    if key[1] == "true" and CLEARED in causes:
        own = [one for one in IDS if steps[at][0][1].endswith("}." + one) and hears(steps[at][0]).get(one, 0) > 5e-4]
        return (BOTH_OWN, True) if own and own != [id] and not any(act.startswith("Default") for act in acts) else (CLEARED, False)
    return "NO CAUSE", False


# What an order may be louder by: its first and last step, the output, the level and for how many ms, and why. A name is
# in here only once its own row in the replay gave it these numbers.
EARNED = {}
HOLES = {
    "NO STREAM": "louder with no stream in either version",
    "MISSING": "a step one version printed no line for",
    "FIRST": "louder at the first step that parts",
    "LATER": "louder after the first step that parts",
    "OUTSIDE": "louder in an order with a name, outside its steps or output",
    "OVER": "louder than its name's level, or for longer",
    "END": "an output ends above 0.9.4",
}


GIVES_BACK_LATER = "0.9.4 stays on the silent output since a kill or quit there with the settings file unread, ours gives his speaker back at the next launch, whose file reads"
CARRIED = collections.defaultdict(set)


def file_unread(key, steps, at):
    """Whether ours had its settings file unread as it wrote at this step, the step that reads it included."""
    lines = now_real.get(key, {})
    return any(j in lines and lines[j][1] for j in ((at - 1, at) if steps[at][0][0].startswith("ReadFile") else (at,)))


def lowered_early(key, steps, at, i):
    """Whether ours put back a level a kill or quit left with the file unread (S525), below his own, and 0.9.4 puts the same one back at a launch after it."""
    his, mine = set_last(steps[: at + 1], 1).get(i), written_last(steps, at, 1, i)
    if not his or not mine or mine[1] > his[0]:
        return False
    if last_launch(steps, mine[0] - 1) is None or not file_unread(key, steps, mine[0] - 1):
        return False
    for j in range(mine[0], len(steps)):
        act, before, left = steps[j][0][0], steps[j - 1][0][2][i], steps[j][0][2][i]
        if act.startswith("DeviceLevel"):
            return False
        if left != before:
            return left == mine[1] and act.startswith(("Quit", "Kill"))
    return False


def own_at_his(key, steps, at, id):
    """Whether ours plays the computer's own sound alone there, at the level he set last or at one both versions left at the same step."""
    now, i = steps[at][1], IDS.index(id)
    his = set_last(steps[: at + 1], 1).get(i)
    if not now[1].endswith("}." + id) or abs(hears(now)[id] - now[2][i]) > 1e-5:
        return False
    if his and abs(now[2][i] - his[0]) <= 0.002 or lowered_early(key, steps, at, i):
        return True
    written = [written_last(steps, at, side, i) for side in (0, 1)]
    return steps[at][0][2][i] == now[2][i] and written[0] == written[1] and (written[0] is not None or not his)


def sooner_back(key, steps, at):
    """Whether ours put the found level back after an ordinary Stop and 0.9.4 the same one at most 500 ms later, with nothing louder in ours before that; and what was read."""
    id, begins, last = SOONER_BACK[key[0]]
    i, first = IDS.index(id), begins - 1
    if not first <= at < last < len(steps):
        return False, "not one of its steps"
    level, above = steps[first][1][2][i], steps[first][0][2][i]
    stop = next((j for j in range(first, 0, -1) if all(steps[j - 1][side][6] and not steps[j][side][6] for side in (0, 1))), None)
    theirs = next((j for j in range(first, len(steps)) if steps[j][0][2][i] != above), None)
    if stop is None or theirs is None:
        return False, "no Stop both versions made before it, or 0.9.4 never leaves its level"
    ms = clock_between(key, first, theirs)
    louder_at = [j + 1 for j in range(first, theirs + 1) for one, loud in hears(steps[j][1]).items() if loud > hears(steps[j][0]).get(one, 0.0) + 5e-4]
    good = (steps[stop][0][0] == "Stop" and not any(steps[j][0][0].startswith(("Kill", "Quit", "Start")) for j in range(stop, first + 1))
            and not file_unread(key, steps, first) and puts_there(now_memo, key, first, i) and same_level(puts_there(now_memo, key, first, i)[-1], level)
            and same_level(found_there(was_memo, key, first, i), level) and was_real[key][first][7] and not now_real[key][first][7]
            and same_level(steps[theirs][0][2][i], level) and all(steps[j][1][2][i] == level for j in range(first, theirs + 1))
            and level < above and not louder_at and ms <= 500)
    return good, (f"the Stop at step {stop + 1}; ours writes {level} to the {id} at step {first + 1}, {now_clock.get((*key, first), ('?',))[0]} ms, 0.9.4 still at {above} "
                  f"with {was_real[key][first][7]} copies fading and at {steps[theirs][0][2][i]} at step {theirs + 1}, {ms} ms later; louder in ours at {louder_at or 'no step'}")


def sooner_back_planted(key, steps):
    """Each fault of such a level, and whether its first step is left without the name."""
    id, begins, last = SOONER_BACK[key[0]]
    i, first = IDS.index(id), begins - 1
    theirs = next(j for j in range(first, len(steps)) if steps[j][0][2][i] == steps[first][1][2][i])
    clock, real = now_clock[(*key, theirs)], now_real[key][first]
    named = lambda rows=steps: parted_since(key, rows, first, i) is not None
    faults = {}
    now_clock[(*key, theirs)] = (now_clock[(*key, first)][0] + 600, *clock[1:])
    faults["0.9.4 reaching it 600 ms later"] = not named()
    now_clock[(*key, theirs)] = clock
    faults["ours 0.01 above what 0.9.4 reaches"] = not named(with_ours(steps, first, levels=up_by(steps[first][1], i)))
    faults["ours with its own copy still playing there"] = not named(with_ours(steps, first, plays=[id], gains={id: 1.0}, default="}.cable", levels=[1.0] * 4))
    # The same rows pass as read late only with a kill before them and the file unread, so neither is dead.
    crashed = [tuple(("Kill(true)", *side[1:]) for side in pair) if j == first - 1 else pair for j, pair in enumerate(steps)]
    now_real[key][first] = (real[0], True, *real[2:])
    faults["read late without a crash before it"] = lowered_early(key, crashed, first, i) and not lowered_early(key, steps, first, i)
    now_real[key][first] = real
    faults["read late with the file read"] = not lowered_early(key, crashed, first, i)
    return faults


def launch_early(key, steps, at, owes=None):
    """Whether ours stands at the level 0.9.4 still owes there and writes at its next launch, paid by ours at its last one and not above his last; and the pair."""
    i = IDS.index(LAUNCH_EARLY[key[0]][0])
    one, two = (side[2][i] for side in steps[at])
    owed, put = owes or still_owes(key, at, i), gave_back(key, steps, at, i) if last_launch(steps, at) is not None else None
    later = next((j for j in range(at + 1, len(steps)) if steps[j][0][0].startswith(("Kill", "Quit"))), None)
    wrote = puts_there(was_memo, key, later, i) if later is not None else []
    his = set_last(steps[: at + 1], 1).get(i, (None,))[0]
    good = None not in (owed, put, his) and wrote and same_level(two, owed) and same_level(two, put) and same_level(wrote[-1], owed) and two <= his + 1e-6
    return bool(good), (f"ours {two}, which it wrote at step {last_launch(steps, at) + 1 if put is not None else 'none'}; 0.9.4 at {one} owes {owed} and writes "
                        f"{wrote[-1] if wrote else 'nothing'} at its next launch, step {later + 1 if later is not None else 'none'}; his last {his}")


def launch_early_planted(key, steps, at):
    i = IDS.index(LAUNCH_EARLY[key[0]][0])
    quiet = [tuple((re.sub(rf"^(DeviceLevel\({i}, )[\d.]+", r"\g<1>0.01", side[0]), *side[1:]) for side in pair) for pair in steps]
    return {"ours 0.01 above what 0.9.4 owes": not launch_early(key, with_ours(steps, at, levels=up_by(steps[at][1], i)), at)[0],
            "0.9.4 owing 0.01 less": not launch_early(key, steps, at, still_owes(key, at, i) - 0.01)[0],
            "his last there at 0.01": not launch_early(key, quiet, at)[0]}


def read_in_both(key, steps, at):
    """Whether ours plays nothing but the computer's own sound there, at the level both versions read on that output; and the three values."""
    id, was, now = READ_IN_BOTH[key[0]][0], *steps[at]
    i = IDS.index(id)
    good = now[1].endswith("}." + id) and not now[3] and was[2][i] >= 0 and was[2][i] == now[2][i] and abs(hears(now)[id] - was[2][i]) <= 1e-5
    return good, f"the {id} at {now[2][i]}, 0.9.4 reads {was[2][i]}; 0.9.4's copy {was[2][i] * was[7].get(id, 0.0):.4f}; his Master {now_real[key][at][0]:.0f}"


def read_in_both_planted(key, steps, at):
    i = IDS.index(READ_IN_BOTH[key[0]][0])
    was, now = steps[at]
    theirs = [*steps[:at], ((*was[:2], up_by(was, i), *was[3:]), now), *steps[at + 1 :]]
    return {"a level 0.9.4 doesn't read": not read_in_both(key, with_ours(steps, at, levels=up_by(steps[at][1], i)), at)[0],
            "0.9.4 reading another level": not read_in_both(key, theirs, at)[0],
            "a copy of ours beside it": not read_in_both(key, with_ours(steps, at, plays=[IDS[i]], gains={IDS[i]: 0.1}), at)[0]}


# Of the rows named by number: where their steps stand, the system they have them on, the check and its faults.
BY_ROW = ((LAUNCH_EARLY, "true", "LAUNCH EARLY", launch_early, launch_early_planted),
          (READ_IN_BOTH, "false", "READ IN BOTH", read_in_both, read_in_both_planted))


def by_row(key, steps):
    """The red lines of such a row: each step that doesn't hold, and each fault put in that stays without one."""
    wrong = []
    for rows, linux, said, holds, planted in BY_ROW:
        if key[0] not in rows or key[1] != linux:
            continue
        _, first, last = rows[key[0]]
        if last > len(steps):
            return [f"{key}: UNMET, {said} has steps to {last}, the row {len(steps)}"]
        for at in range(first - 1, last):
            good, values = holds(key, steps, at)
            print(f"{said} {key}, step {at + 1}, {steps[at][0][0]}: {values}, {'holds' if good else 'NOT HELD'}")
            faults = planted(key, steps, at) if good else {}
            for fault, caught in faults.items():
                print(f"PLANTED {key}, step {at + 1}: {fault} is {'red' if caught else 'NOT RED'}")
            wrong += [] if good else [f"{key}, step {at + 1}: {said} {values}"]
            wrong += [f"{key}, step {at + 1}: {said} with {fault} isn't red" for fault, caught in faults.items() if not caught]
    if key[0] in SOONER_BACK and key[1] == "false":
        _, first, last = SOONER_BACK[key[0]]
        good, values = sooner_back(key, steps, first - 1)
        print(f"SOONER BACK {key}, steps {first} to {last}: {values}, {'holds' if good else 'NOT HELD'}")
        for fault, caught in sooner_back_planted(key, steps).items() if good else ():
            print(f"PLANTED {key}, step {first}: {fault} is {'red' if caught else 'NOT RED'}")
            wrong += [] if caught else [f"{key}: a level put back sooner with {fault} isn't red"]
        wrong += [] if good else [f"{key}, step {first}: SOONER BACK {values}"]
    return wrong


def back_from_a_kill(key, steps, at, id):
    """The step where ours gave his speaker back at a launch and its name, where 0.9.4 is on the silent output since a kill or
    quit there with the settings file unread: for the steps up to the first start after the file reads, while only the
    computer's own sound plays, at a level both read."""
    was, now = steps[at]
    i = IDS.index(id)
    if "cable" not in was[1] or not own_at_his(key, steps, at, id):
        return None
    back = at
    while back and steps[back - 1][0][1] == was[1] and steps[back - 1][1][1] == now[1]:
        back -= 1
    if not back or not steps[back][0][0].startswith(("Quit", "Kill")):
        return None
    stuck = back
    while stuck and "cable" in steps[stuck - 1][0][1]:
        stuck -= 1
    if not any(steps[j][0][0] in ("Quit(true)", "Kill(true)") and was_real[key][j][1] for j in range(stuck, back + 1)):
        return None
    begun = [j for j in range(back + 1, at + 1) if any(steps[j][side][6] and not steps[j - 1][side][6] for side in (0, 1))]
    if any(not now_real[key][j][1] for j in begun):
        return None
    return back, GIVES_BACK if now_real[key][back][1] else GIVES_BACK_LATER


def written_last(steps, at, side, i):
    """The last step before `at` that left output `i` at another level than he set there himself, and the level."""
    for j in range(at, 0, -1):
        if steps[j][side][2][i] != steps[j - 1][side][2][i]:
            act = re.match(r"DeviceLevel\((\d)", steps[j][side][0])
            his = act and (int(act[1]) == i or act[1] == "3" and steps[j][side][1].endswith("}." + IDS[i]))
            return None if his else (j + 1, steps[j][side][2][i])
    return None


def carries(key, steps, at, id):
    """Whether a louder step is the speaker given back after a kill; above what he set there last only by one write, at the same step and to the same level in both."""
    back, i = back_from_a_kill(key, steps, at, id), IDS.index(id)
    if back is None:
        return False
    his = set_last(steps[: at + 1], 1).get(i)
    written = [written_last(steps, at, side, i) for side in (0, 1)]
    his_own = his is not None and steps[at][1][2][i] <= his[0] + 0.002
    if not his_own and (written[0] != written[1] or his is not None and written[0] is None):
        return False
    wrote = (None, None) if his_own else written
    CARRIED[key, back[0] + 1, back[1], id, steps[at][1][2][i], his and his[0], wrote[0], wrote[1]].add(at + 1)
    return True


def write_in_ours_alone(key, steps, row):
    """Whether a carried row whose level ours alone wrote 0.01 higher, and one it wrote a step sooner, is red at each of its steps."""
    (_, _, _, id, _, _, _, (wrote, _)), carried = row
    i, before = IDS.index(id), {one: set(at) for one, at in CARRIED.items()}
    red = []
    for first, by in (wrote - 1, 0.01), (wrote - 2, 0.0):
        level = steps[wrote - 1][1][2][i] + by
        other = [(was, (*now[:2], [level if one == i else old for one, old in enumerate(now[2])], *now[3:])) if first <= at < max(carried) else (was, now)
                 for at, (was, now) in enumerate(steps)]
        said = " ".join(said for hole, _, said in louder_steps(key, other) if hole != "END")
        red.append(all(f", step {at}, " in said for at in carried))
    CARRIED.clear()
    CARRIED.update(before)
    return red


SILENT_SINCE = "with no stream, 0.9.4 leaves the computer on the silent output since a kill or quit there with the settings file unread, ours gives its own sound back"
SILENT_THERE = "0.9.4 leaves the computer on the silent output and nothing is heard, ours gives its own sound back there, at the level both read or he set there last, since"
PAID_GONE = ("an output unplugged before its level from before Start was given back gets it at the replug, or at the next Stop; "
             "0.9.4 does the same, except when the unplug falls in the same look as the end of the fade")
OWED_GONE = "an output unplugged before its level from before Start was given back still waits for it, no louder than in 0.9.4, which gave it back already"
PAID_EARLY = "the level found before the stream goes back after the stream, 0.9.4 put the same one back while it still ran"
LINUX_PICKS = "the default was unplugged and ours leaves the next one to Linux, 0.9.4 picks another; each plays at its own level"
COPY_SOONER = "ours starts the copy at his pick, 0.9.4 at its next look; at his Master and row"
COPY_WAITS = "the output was the default in 0.9.4 as he switched it on, so its copy waits for the next look there; at his Master and row"
HIS_KEY = "the same copy, louder by his volume key alone: in 0.9.4 another output was the default as he pressed it"
FADE_RUNS = "in 0.9.4 the fade of the stream before still runs there, so its copy waits for the next look; at no more than his Master and row"
ROW_JOINED = "a speaker joined to a zone plays at the default row, 0.9.4 keeps an older one; at his Master and row"
AT_HIS_LAST = "the same default in both, at the level he set there last, which 0.9.4 took back"
BOUNDED = collections.defaultdict(set)


def copy_at_his(key, steps, at, id):
    """Whether ours plays only the copy there, at no more than the Master both versions have, its row and its zone."""
    now, mine = steps[at][1], now_real[key][at]
    row, zone = mine[2].get(id, (60.0, 100.0))
    level = now[2][IDS.index(id)] * (mine[0] * row * zone / 1e6) ** 3
    return id in now[3] and not now[1].endswith("}." + id) and mine[0] <= was_real[key][at][0] and hears(now)[id] <= level + 1e-4


def unplugged_to(steps, at):
    """Whether the last output that was the default in both was unplugged, with no pick of his since it was."""
    if "cable" in steps[at][0][1] + steps[at][1][1]:
        return False
    both = max((j for j in range(at) if steps[j][0][1] == steps[j][1][1] and "cable" not in steps[j][0][1]), default=-1)
    i = next(i for i, id in enumerate(IDS) if both < 0 or steps[both][0][1].endswith("}." + id))  # the rig starts on the first
    picked = [int(got[1]) for j in range(both + 1, at + 1) if (got := re.match(r"Default\((\d)", steps[j][0][0])) and steps[j][1][2][int(got[1])] >= 0]
    return any(steps[j][0][0] == f"Unplug({i})" for j in range(both + 1, at + 1)) and not picked


def movers(path):
    """Who last moved the default output by each step, and to where, by order and step."""
    steps, seed = collections.defaultdict(list), None
    with open(path, encoding="utf-8", errors="replace") as log:
        for line in log:
            if got := re.match(r"FADES \S+ (\d+) ", line):
                seed = got[1]
            elif got := re.match(r"MOVED \S+ step (\d+) (.*) to (\S+)$", line.rstrip()):
                steps[seed].append((int(got[1]) - 1, got[2], got[3].split(".")[-1]))
    return steps


def linux_takes(steps, at, side=1):
    """The output PipeWire takes as measured on 1.0.5, the outputs at equal priority: the last one he picked or began on, if it is there, else the first plugged in."""
    plugged, had, desk = [0, 1, 2], 0, 2
    for pair in steps[: at + 1]:
        act = pair[side][0]
        if got := re.match(r"(Default|Unplug)\((\d)", act):
            i = desk if got[2] == "2" else int(got[2])
            if got[1] == "Unplug":
                plugged = [one for one in plugged if one != i]
            elif i in plugged:
                had = i
        elif got := re.match(r'Plug\(".*?([\w-]+)"', act):
            i = IDS.index(got[1])
            desk = max(i, 2) if i >= 2 else desk
            # The same device in its other port leaves the first one.
            plugged = [one for one in plugged if i < 2 or one != 5 - i]
            plugged += [i] if i not in plugged else []
        elif act == "Port(desk)" and desk not in plugged:
            desk = 5 - desk
            plugged.append(desk)
    return had if had in plugged else next(iter(plugged), None), had


def found_in_both(key, steps, at, i):
    """Whether 0.9.4 puts back the level it found on output `i` at this step and ours the same one there; a quit prints no write, so the level both show counts."""
    (was, now), found = steps[at], found_there(was_memo, key, at - 1, i)
    if not same_level(found, was[2][i]):
        return False
    if was[0].startswith("Quit"):
        return was[2][i] == now[2][i]
    wrote = [puts_there(memos, key, at, i)[-1:] for memos in (was_memo, now_memo)]
    return all(put and same_level(put[0], found) for put in wrote)


def put_by_both(key, steps, at, i):
    """Whether both versions' printed writes to output `i` at this step end at the level both read there."""
    wrote = [puts_there(memos, key, at, i)[-1:] for memos in (was_memo, now_memo)]
    return all(put and same_level(side[2][i], put[0]) for put, side in zip(wrote, steps[at]))


def rig_gives(steps, side, j, i):
    """The level the act at this step gives the output it plugs in, or the one it left with."""
    told = re.search(r", ([\d.]+)\)$", steps[j][side][0])
    return float(told[1]) if told else next((pair[side][2][i] for pair in reversed(steps[:j]) if pair[side][2][i] >= 0), -1.0)


def stands_there(steps, side, since, at, i, key=None, printed=None):
    """The level output `i` has in that version, if it stood there since step `since` or he set it there himself in that version's own log; and which.
    With `key`, for 0.9.4 only, the found level both versions put back at the same step counts too. With `printed`, the order whose writes are all printed,
    so do the level the rig gives an output as it is plugged in and one that both versions' printed writes put there."""
    his, wrong, found, before = None, None, None, steps[since][side][2][i]
    for j in range(since + 1, at + 1):
        level = steps[j][side][2][i]
        # An unplugged output reads -1 and comes back at the level it had.
        if level < 0 or level == before:
            continue
        if before >= 0 and (key and found_in_both(key, steps, j, i) or printed and put_by_both(printed, steps, j, i)):
            his, wrong, found = None, None, j
        elif printed and steps[j - 1][side][2][i] < 0 and not puts_there((was_memo, now_memo)[side], printed, j, i) and same_level(level, rig_gives(steps, side, j, i)):
            his = wrong = found = None
        elif (before >= 0 or printed) and his_act(steps[j], side, i) != level:
            wrong = wrong or f"{IDS[i]} from {before} to {level} at step {j + 1}, not by him"
        elif before >= 0:
            his = j
        before = level
    if wrong:
        return False, wrong
    if found is not None and his is None:
        return True, f"{IDS[i]} at {steps[at][side][2][i]}, the found level both put back at step {found + 1}, {steps[found][side][0]}"
    return True, f"{IDS[i]} at {steps[at][side][2][i]}, {'there before' if his is None else f'set by him at step {his + 1}, {steps[his][side][0]}'}"


def why_left(key, steps, at):
    """Each step that made ours leave the default to Linux, before the move that stands at this step and since his own output was last ours' default:
    a kill, a quit with the file unread, or that output unplugged; and why there is none."""
    moves = [one for one in now_moved_by.get(key[0], ()) if one[0] <= at]
    moved = moves[-1][0] if moves else at
    his = linux_takes(steps, moved)[1]
    since = max([j for j in range(moved) if steps[j][1][1].endswith("}." + IDS[his])] + [j for j, _, to in moves[:-1] if to == IDS[his]], default=-1)
    reasons = []
    for j in range(since + 1, moved + 1):
        act = steps[j][1][0]
        if act.startswith("Kill"):
            reasons.append((j, f"a kill at step {j + 1}"))
        elif act.startswith("Quit") and j and now_real.get(key, {}).get(j - 1, (0, False))[1]:
            reasons.append((j, f"a quit with the file unread at step {j + 1}"))
        elif act == f"Unplug({min(his, 2)})":
            reasons.append((j, f"his {IDS[his]} unplugged at step {j + 1}"))
    acts = ", ".join(f"{steps[j][1][0]} at step {j + 1}" for j in range(since + 1, moved + 1) if steps[j][1][0].startswith(("Stop", "Quit", "Start")))
    return reasons, f"nothing made ours leave it to Linux at step {moved + 1}: his {IDS[his]} last the default at step {since + 1}, since then {acts or 'no end'}"


def before_the_silent_one(moves, steps, moved):
    """The output that was ours' default right before its last move to the silent one ahead of this step, and that move's step, by the printed lines only."""
    n = next((n for n in range(len(moves) - 1, -1, -1) if moves[n][2] == "cable" and moves[n][0] <= moved), None)
    if n is None:
        return None, None
    while n and moves[n - 1][0] == moves[n][0] and moves[n - 1][2] == "cable":
        n -= 1
    at = moves[n][0]
    if n and moves[n - 1][0] == at:
        return moves[n - 1][2], at
    column = steps[at - 1][1][1].split(".")[-1] if at else None
    return column if not n or moves[n - 1][2] == column else None, at


def put_as_he_was_away(key, steps, at, his):
    """Where among 0.9.4's moves, the silent output aside, its app last set the default it has while his output was away, with no other move since."""
    app = [(n, one) for n, one in enumerate(was_moved_by.get(key[0], ())) if one[0] <= at and one[2] != "cable"]
    theirs = steps[at][0][1].split(".")[-1]
    run = list(itertools.takewhile(lambda one: one[1][1:] == ("the app", theirs), reversed(app)))
    return next((n for n, one in run if steps[one[0]][0][2][his] < 0), None), app


def own_back(key, steps, at, printed=False):
    """Whether ours ended on his own output, back since its unplug, while 0.9.4 stays on the one its app picked: each assert, whether it holds and what was read."""
    (was, now), moves = steps[at], [one for one in now_moved_by.get(key[0], ()) if one[0] <= at]
    if not moves:
        return [(False, "no line says who moved ours")]
    i = next((i for i, id in enumerate(IDS) if now[1].endswith("}." + id)), None)
    theirs, moved = was[1].split(".")[-1], moves[-1][0]
    takes, his = linux_takes(steps, moved, 1)
    picked = [j for j in range(moved + 1) if steps[j][1][0] == f"Default({min(his, 2)})" and steps[j][1][2][his] >= 0]
    first, silent = before_the_silent_one(moves[:-1], steps, moved)
    both = max((j for j in range(at) if steps[j][0][1] == steps[j][1][1] and "cable" not in steps[j][0][1]), default=0)
    stood, level = stands_there(steps, 1, both, at, i, printed=key if printed else None) if i is not None else (False, "no output")
    wrote = [j + 1 for j in range(both + 1, at + 1) if i is not None and not (printed and put_by_both(key, steps, j, i)) and (puts_there(now_memo, key, j, i) or any(
        id == IDS[i] for _, put, _ in now_leaves.get((key[0], j), ()) for id, _ in put))]
    theirs_too = [j + 1 for j in range(both + 1, at + 1) if i is not None and puts_there(was_memo, key, j, i)]
    n, app = put_as_he_was_away(key, steps, at, his)
    put = was_moved_by[key[0]][n] if n is not None else app[-1][1] if app else (0, "nobody", "none")
    return [
        (takes == his == i, f"ours ends on {now[1].split('.')[-1]}, {'his pick of step ' + str(picked[-1] + 1) if picked else 'he picked none and began on'} {IDS[his]}, {'plugged in' if takes == his else 'not there'}"),
        (first == IDS[his], f"ours' default right before its move to the silent output at step {silent + 1 if silent is not None else 'none'} was {first}"),
        (stood and not wrote, f"ours {level}, {'written by ours at step ' + str(wrote[0]) if wrote else 'no write of ours'}, "
                              f"{f'written by 0.9.4 at step {theirs_too[0]}' if theirs_too else 'none of 0.9.4'} since step {both + 1}"),
        (n is not None and put[0] < moved, f"0.9.4's {theirs} put there by {put[1]} at step {put[0] + 1}, {steps[put[0]][0][0]}, with the {IDS[his]} {'away' if n is not None else 'there or moved since'}"),
    ]


def own_back_planted(key, steps, at, printed=False):
    """Each fault of his own output being back, and whether the asserts and the name both fall."""
    moved = [one for one in now_moved_by[key[0]] if one[0] <= at][-1][0]
    his = linux_takes(steps, moved)[1]
    gone = max(j for j in range(moved) if steps[j][1][0] == f"Unplug({min(his, 2)})")
    lost = lambda rows: not all(held for held, _ in own_back(key, rows, at, printed)) and not linux_picks(key, rows, at, printed, printed)[0]
    plugs = [(j, "") for j in range(gone, moved + 1) if steps[j][1][0].startswith("Plug(") and f'.{IDS[his]}"' in steps[j][1][0]]
    faults = {f"the return of the {IDS[his]} taken out": bool(plugs) and lost(without(steps, plugs))}
    movers = was_moved_by[key[0]]
    n = put_as_he_was_away(key, steps, at, his)[0]
    kept = movers[n]
    movers[n] = (kept[0], "he", kept[2])
    faults["0.9.4's output picked by him"] = lost(steps)
    movers[n] = kept
    other = next(one for one in (2, 1, 0) if one != his and steps[moved][1][2][one] >= 0)
    free = next((j for j in range(gone + 1, moved) if not steps[j][1][0].startswith(("Plug", "Unplug", "Start", "Stop", "Quit", "Kill"))), None)
    picks = [tuple((f"Default({other})", *side[1:]) for side in pair) if j == free else pair for j, pair in enumerate(steps)]
    faults[f"his pick of the {IDS[other]} before the Stop"] = free is not None and lost(picks)
    return faults


def without(steps, reasons):
    """The order with those steps taken out of both logs."""
    gone = {j for j, _ in reasons}
    return [tuple(("Wait(0)", *side[1:]) for side in pair) if j in gone else pair for j, pair in enumerate(steps)]


def linux_picks(key, steps, at, unmoved=False, printed=False):
    """Whether ours plays the computer's own sound on the output Linux takes by itself: the default both had was unplugged
    with no pick of his since, both read one level there or he set ours himself, and ours wrote none to it, or with `unmoved` only the level it and 0.9.4 read there; and why not."""
    now, was = steps[at][1], steps[at][0]
    i = next((i for i, id in enumerate(IDS) if now[1].endswith("}." + id)), None)
    if key[1] != "true" or i is None or not unplugged_to(steps, at):
        return False, "the default both had isn't the one unplugged, or he picked one since"
    both = max((j for j in range(at) if steps[j][0][1] == steps[j][1][1] and "cable" not in steps[j][0][1]), default=-1)
    takes, had = linux_takes(steps, at)
    puts = [(j, to) for j in range(both + 1, at + 1) for to in
            [*puts_there(now_memo, key, j, i), *(to for _, put, _ in now_leaves.get((key[0], j), ()) for id, to in put if id == IDS[i])]]
    wrote = [j for j, to in puts if not (unmoved and j and same_level(to, steps[j - 1][1][2][i]) and same_level(to, steps[j][0][2][i])) and not (printed and put_by_both(key, steps, j, i))]
    last = next((one for one in reversed(now_moved_by.get(key[0], ())) if one[0] <= at), None)
    his = set_last(steps[: at + 1], 1).get(i)
    if abs(was[2][i] - now[2][i]) > 1e-6 and not (his and his[1] - 1 > both and his[0] == now[2][i]):
        return False, f"0.9.4 reads {was[2][i]} there, ours {now[2][i]}"
    if wrote:
        return False, f"ours wrote a level there at step {wrote[0] + 1}"
    if takes != i:
        return False, f"the rig's choice, {IDS[i]} where PipeWire takes {IDS[takes]}"
    if last and (not last[1].startswith(("Linux, left to it by the app", "the system, ")) or last[2] != IDS[i]):
        return False, f"{last[1]} moved the default to {last[2]} at step {last[0] + 1}"
    theirs = next((n for n, id in enumerate(IDS) if was[1].endswith("}." + id)), None)
    stands = [stands_there(steps, side, max(both, 0), at, one, key if side == 0 else None, key if printed else None) for side, one in ((1, i), (0, theirs)) if one is not None]
    if not all(held for held, _ in stands):
        return False, f"a level nobody left there: {' and '.join(said for held, said in stands if not held)}"
    back = any(steps[j][0][0].startswith("Unplug(") for j in range(both + 1, at)) and had == i
    if back and not last:
        return False, "who moved the default back to the output he had isn't printed"
    if not last and any(now_moved_by.values()):
        return False, "no line says who moved the default"
    left, none = why_left(key, steps, at)
    if not left and not all(held for held, _ in own_back(key, steps, at, printed)):
        return False, f"{none}; his own output back: {'; '.join(('' if held else 'NOT ') + said for held, said in own_back(key, steps, at, printed))}"
    return True, (f"{'back, the one he had' if back else 'the first plugged in'}, moved by {last[1] if last else 'no line says who'}; "
                  f"{'; '.join(f'{who} {said}' for who, (_, said) in zip(('ours', '0.9.4'), stands))}")


def linux_planted(key, steps, at):
    """Each fault of such a step, and whether it loses the name."""
    i = next(i for i, id in enumerate(IDS) if steps[at][1][1].endswith("}." + id))
    (was, now), memo = steps[at], now_memo.get((*key, at), ([], {}, {}))
    other = next(one for one in range(3) if one != i)

    def loses(was=was, now=now, last=None, put=None, before=steps[:at]):
        if last:
            now_moved_by[key[0]].append((at, *last))
        now_memo[(*key, at)] = (put or memo[0], *memo[1:])
        try:
            return not linux_picks(key, [*before, (was, now), *steps[at + 1 :]], at)[0]
        finally:
            now_memo[(*key, at)] = memo
            if last:
                now_moved_by[key[0]].remove((at, *last))

    up = [level + 0.01 * (one == i) for one, level in enumerate(now[2])]
    return {
        "a level 0.01 higher in ours": loses(now=(*now[:2], up, *now[3:])),
        "a level ours wrote there": loses(put=[(IDS[i], now[2][i])]),
        "another output than PipeWire takes": loses(now=(now[0], "x}." + IDS[other], *now[2:])),
        "his own pick of it": loses(was=(f"Default({min(i, 2)})", *was[1:]), now=(f"Default({min(i, 2)})", *now[1:])),
        "the app moving it there": loses(last=("the app", IDS[i])),
        "a level there he never set": loses(now=(*now[:2], [0.005 if one == i else level for one, level in enumerate(now[2])], *now[3:]),
                                            was=(*was[:2], [0.005 if one == i else level for one, level in enumerate(was[2])], *was[3:])),
    }


def left_planted(key, steps, at):
    """Each fault in why ours left the default to Linux, or in a found level both put back, and whether the step loses the name."""
    reasons, _ = why_left(key, steps, at)
    if not reasons:
        return own_back_planted(key, steps, at)
    bare = without(steps, reasons)
    faults = {f"{' and '.join(said for _, said in reasons)} taken out": not why_left(key, bare, at)[0] and not linux_picks(key, bare, at)[0]}
    i = next((n for n, id in enumerate(IDS) if steps[at][0][1].endswith("}." + id)), None)
    back = re.search(r"0\.9\.4 \S+ at \S+ the found level both put back at step (\d+)", linux_picks(key, steps, at)[1])
    if back:
        j = int(back[1]) - 1
        memo, now = now_memo.get((*key, j), ([], {}, {})), steps[j][1]
        for fault, put, level in (("ours writing another found level", [(IDS[i], now[2][i] + 0.01)], now[2][i] + 0.01), ("ours writing none", [], steps[j - 1][1][2][i])):
            now_memo[(*key, j)] = (put, *memo[1:])
            rows = with_ours(steps, j, levels=[level if n == i else one for n, one in enumerate(now[2])])
            faults[fault] = not linux_picks(key, rows, at)[0]
            now_memo[(*key, j)] = memo
    return faults


def told_why_left(key, steps):
    """Prints why ours left the default to Linux at each step with that name, and gives the faults that aren't red."""
    wrong, planted = [], set()
    for at, (was, now) in enumerate(steps):
        if was[1] == now[1]:
            continue
        good, why = linux_picks(key, steps, at)
        if not good:
            if why.startswith("nothing made ours"):
                print(f"LEFT TO LINUX {key}, step {at + 1}, {now[0]}: NO NAME, {why}")
            continue
        reasons = why_left(key, steps, at)[0]
        said = " and ".join(said for _, said in reasons) or "his own output is back: " + "; ".join(said for _, said in own_back(key, steps, at))
        print(f"LEFT TO LINUX {key}, step {at + 1}, {now[0]}: {said}; {why}")
        for fault, caught in left_planted(key, steps, at).items():
            if not caught:
                wrong.append(f"{key}, step {at + 1}: {fault} isn't red")
            if (fault, caught) not in planted:
                print(f"PLANTED {key}, step {at + 1}: {fault} is {'red' if caught else 'NOT RED'}")
            planted.add((fault, caught))
    return wrong


def silent_there(key, steps, at, id):
    """The name of the computer's own sound given back in ours where 0.9.4 plays nothing on its silent output: with the
    act that began it, and not while his Mute stands."""
    (was, now), i = steps[at], IDS.index(id)
    his = set_last(steps[: at + 1], 1).get(i)
    same = was[2][i] == now[2][i] or his and abs(now[2][i] - his[0]) <= 0.002
    if "cable" not in was[1] or hears(was) and max(hears(was).values()) > 5e-4 or not same or masters(steps, now_chose.get(key, {}))[at][1]:
        return None
    begun = at
    while begun and "cable" in steps[begun - 1][0][1] and steps[begun - 1][1][1] == now[1] and id not in steps[begun - 1][1][3]:
        begun -= 1
    file = ", the settings file unread" if was_real[key][begun][1] else ""
    return f"{SILENT_THERE} {steps[begun][0][0].split('(')[0]}{file}"


def leavings(path):
    """What a quit or a kill wrote and left owed before the next launch's first line: by order and step, in turn."""
    steps, seed = {}, None
    with open(path, encoding="utf-8", errors="replace") as log:
        for line in log:
            if got := re.match(r"FADES \S+ (\d+) ", line):
                seed = got[1]
            elif got := re.match(r"LEAVES \S+ step (\d+) (.*?) wrote \[(.*?)\] found (.*) remembered ", line):
                wrote = [(id, float(level)) for id, level in re.findall(r'\.([\w-]+)", ([\d.e-]+)\)', got[3])]
                found = {id: float(level) for id, level in re.findall(r'\.([\w-]+)": ([\d.e-]+)', got[4])}
                steps.setdefault((seed, int(got[1]) - 1), []).append((got[2], wrote, found))
    return steps


PAID_AT_LAUNCH = "the level from before Start, owed since an earlier launch, goes back at a quit or a kill, no louder than in 0.9.4, which still owes the same one at the end"


def paid_at_launch(key, steps, at, i, owes=None):
    """That name, where ours wrote the level it owed there once at a quit or a kill with no stream, and 0.9.4 none since
    and owes the same one, `owes` if planted, the last time its book is printed."""
    was, now, id = steps[at][0][2][i], steps[at][1][2][i], IDS[i]
    put = [(j, level) for j in range(at + 1) for _, wrote, _ in now_leaves.get((key[0], j), ()) for to, level in wrote if to == id]
    paid, level = put[-1] if put else (None, None)
    if paid is None or not same_level(level, now) or now > was or steps[paid][1][6] or any(pair[1][2][i] != now for pair in steps[paid : at + 1]):
        return None
    since = [(j, to) for j in range(paid + 1, at + 1) for to in puts_there(now_memo, key, j, i)]
    theirs = [to for j in range(paid, len(steps)) for to in puts_there(was_memo, key, j, i)]
    theirs += [to for j in range(paid, len(steps)) for _, wrote, _ in was_leaves.get((key[0], j), ()) for one, to in wrote if one == id]
    booked = [found.get(id, -1.0) for j in range(paid, len(steps)) for _, _, found in was_leaves.get((key[0], j), ())[1:]]
    owed = next((found[id] for j in range(paid, -1, -1) for _, _, found in reversed(now_leaves.get((key[0], j), ())) if id in found), -1.0)
    if since or theirs or not booked or not same_level(level, owed):
        return None
    return PAID_AT_LAUNCH if all(same_level(level, one) for one in ([owes] if owes else booked)) else None


def paid_at_launch_planted(key, steps, at, i):
    """Each fault of such a level, and whether its step is left without a name."""
    now = steps[at][1][2][i]

    def levels(side, to):
        return (*side[:2], [to if one == i else old for one, old in enumerate(side[2])], *side[3:])

    return {
        "ours 0.01 above the level it owed": paid_at_launch(key, [*steps[:at], (steps[at][0], levels(steps[at][1], now + 0.01)), *steps[at + 1 :]], at, i) is None,
        "0.9.4 owing 0.01 more at the end": paid_at_launch(key, steps, at, i, now + 0.01) is None,
        "ours louder than 0.9.4": paid_at_launch(key, [*steps[:at], (levels(steps[at][0], now - 0.01), steps[at][1]), *steps[at + 1 :]], at, i) is None,
        "ours writing it in a stream": paid_at_launch(key, [(was, (*side[:6], True, side[7])) for was, side in steps], at, i) is None,
    }


def puts_there(memos, key, at, i):
    return [level for id, level in memos.get((*key, at), ([],))[0] if id == IDS[i]]


def found_there(memos, key, at, i):
    return memos.get((*key, at), ([], {}, {}))[1].get(IDS[i], -1.0)


def same_level(one, other):
    return one >= 0 and abs(one - other) <= 1e-6


def replug_of(key, steps, at, i):
    """The step output `i` was unplugged at, the one it is listed again at, and the level from before Start both versions owed it then."""
    gone = [all(side[2][i] < 0 for side in pair) for pair in steps[: at + 1]]
    back = max((j for j in range(1, at + 1) if gone[j - 1] and not gone[j]), default=None)
    if back is None:
        return None
    left = max((j + 1 for j in range(back) if not gone[j]), default=0)
    ran = max((j for j in range(left) if steps[j][1][6]), default=None)
    if ran is None:
        return None
    level = found_there(now_memo, key, ran, i)
    owed = same_level(level, found_there(was_memo, key, ran, i)) and all(same_level(level, found_there(now_memo, key, j, i)) for j in range(ran, back))
    return (left, back, level) if owed else None


def replugged(key, steps, at, i):
    """The name of a level ours gives back at the replug or the next Stop, once and exactly as found, never while the copy
    plays there nor over a level he set since the replug with no stream; or of one it still owes there."""
    if (debt := replug_of(key, steps, at, i)) is None:
        return None
    left, back, level = debt
    was, now = steps[at][0][2][i], steps[at][1][2][i]
    if not any(same_level(level, to) and steps[j][0][2][i] < 0 for j in range(left, at + 1) for to in puts_there(was_memo, key, j, i)):
        return None
    if any(his_act(steps[j], 1, i) is not None and not steps[j][1][6] for j in range(back, at + 1)):
        return None
    puts = [(j, to) for j in range(left, at + 1) for to in puts_there(now_memo, key, j, i)]
    if not puts:
        waits = same_level(level, was) and now <= was and same_level(level, found_there(now_memo, key, at, i))
        return OWED_GONE if waits and now == steps[left - 1][1][2][i] else None
    (paid, to), = puts if len(puts) == 1 else [(at, -1.0)]
    if not same_level(level, to) or any(not same_level(level, side[1][2][i]) for side in steps[paid : at + 1]):
        return None
    if steps[paid][1][6] or IDS[i] in steps[paid][1][3] or steps[paid][1][2][i] < 0:
        return None
    ended = max((j for j in range(back, paid + 1) if steps[j - 1][1][6] and not steps[j][1][6]), default=back)
    return PAID_GONE if not any(one[0].startswith("Wait") for one, _ in steps[ended + 1 : paid]) else None


def mirrored(key, steps):
    """The mirror row step by step, and its red lines: not unplugged while the copy plays, never listed again, or ours louder."""
    gone = next((at for at, (was, _) in enumerate(steps) if was[0] == "Unplug(0)"), None)
    played = gone and all(side[6] and IDS[0] in side[3] and side[2][0] == 0.9 for side in steps[gone - 1])
    back = next((at for at in range(gone or 0, len(steps)) if steps[at][0][0].startswith("Plug(")), None)
    if not played or back is None or not any(pair[1][1].endswith("}." + IDS[0]) for pair in steps[back:]):
        return [f"{key}: UNMET, the speakers weren't unplugged at 0.9 under the copy, or not picked after the replug"]
    wrong = []
    for at in range(gone, len(steps)):
        was, now = steps[at]
        print(f"MIRROR {key}, step {at + 1}, {was[0]}: speakers 0.9.4 {was[2][0]}, now {now[2][0]}; heard 0.9.4 {hears(was).get(IDS[0], 0.0):.4f}, now {hears(now).get(IDS[0], 0.0):.4f}")
        if now[2][0] > was[2][0] + 0.002:
            wrong.append(f"{key}, step {at + 1}, {was[0]}: MIRROR, now {now[2][0]} over 0.9.4's {was[2][0]}, so no replug keeps its name")
    return wrong


def replugged_rows(key, steps):
    """The speakers' level in both versions from the last unplug on, and the red lines of a row that has another than its ruled one
    after the replug or the next Stop, or that wasn't unplugged when its name says."""
    gone = next((at for at in range(len(steps) - 1, 0, -1) if steps[at][0][0] == "Unplug(0)"), None)
    back = next((at for at in range(gone or 0, len(steps)) if re.match(r'Plug\(".*speakers"', steps[at][0][0])), None)
    if gone is None or back is None:
        return [f"{key}: UNMET, the speakers aren't unplugged and plugged in again"]
    both = lambda at: f"0.9.4 {steps[at][0][2][0]}, now {steps[at][1][2][0]}"
    starts = next((at for at in range(back, len(steps)) if steps[at][0][0] == "Start"), len(steps))
    points = {"before the unplug": gone - 1, "at the end": len(steps) - 1}
    points.update({"after the replug": starts - 1} if not steps[back][0][6] and not steps[back][1][6] else {})
    for when, at in points.items():
        print(f"REPLUGGED {key}, {when}, step {at + 1}, {steps[at][0][0]}: speakers {both(at)}")
    if key[0] not in RULED:
        return []
    wrong, streams = [], [side[6] for side in steps[gone - 1]]
    if key[0][-1] in "02" and not all(streams) or key[0][-1] in "13" and any(streams):
        wrong.append(f"{key}: UNMET, a stream runs {streams} as the speakers are unplugged")
    level = RULED[key[0]]
    return wrong + [f"{key}, step {points[when] + 1}: RULED {level} {when}, {both(points[when])}" for when in points if when != "before the unplug"
                    and any(abs(side[2][0] - level) > 0.002 for side in steps[points[when]])]


def quit_owed_rows(key, steps):
    """The speakers' level in both versions after the replug, his 0.50, the next Start and at the end, and what each still owes
    before that Start; red where the two part, or where the speakers weren't unplugged in the stream and seen by a look."""
    acts = [was[0] for was, _ in steps]
    gone = acts.index("Unplug(0)") if "Unplug(0)" in acts else 0
    his = next((at for at in range(gone, len(acts)) if acts[at].startswith("DeviceLevel(0, 0.5,")), None)
    if not gone or his is None or "Start" not in acts[his:] or not all(side[6] for pair in steps[gone - 1 : gone + 2] for side in pair):
        return [f"{key}: UNMET, the speakers aren't unplugged in the stream and seen by a look before its Stop"]
    start, wrong = acts.index("Start", his), []
    for when, at in (("after the replug", his - 1), ("after his 0.50", start - 1), ("after the Start", start), ("at the end", len(steps) - 1)):
        was, now = (side[2][0] for side in steps[at])
        print(f"QUIT OWED {key}, {when}, step {at + 1}, {acts[at]}: speakers 0.9.4 {was}, now {now}")
        if abs(was - now) > 0.002:
            wrong.append(f"{key}, step {at + 1}: QUIT OWED, {when} the speakers read 0.9.4 {was}, now {now}")
    for when, at in (("before the quit", his - 3), ("before the Start", start - 1)):
        owes = [found_there(memos, key, at, 0) for memos in (was_memo, now_memo)]
        print(f"QUIT OWED {key}, {when}, step {at + 1}: still owed to the speakers 0.9.4 {owes[0] if owes[0] >= 0 else 'nothing'}, now {owes[1] if owes[1] >= 0 else 'nothing'}")
    return wrong


def twin_ends(key):
    """The speakers' level in both versions at the end of the row that rules this one on its system, or None without such a row."""
    twin = (OWED_BY_TWIN[key[0]], key[1])
    if twin not in old or twin not in new:
        return None
    rows = list(zip(old[twin], new[twin]))
    with contextlib.redirect_stdout(io.StringIO()):
        unmet = any("UNMET" in line for line in quit_owed_rows(twin, rows))
    return None if unmet else tuple(side[2][0] for side in rows[-1])


def owed_at_the_end(key, steps, ends):
    """The steps from the last Stop on where ours has the level it found before the quit, written once after that Stop, and
    `ends` is that level in both versions of the row that rules this one; nothing else parts but each version's own default."""
    stop = next((at for at in range(len(steps) - 1, 0, -1) if steps[at][0][0] == "Stop"), 0)
    start = next((at for at in range(stop, 0, -1) if steps[at][0][0] == "Start"), 0)
    level = found_there(now_memo, key, stop, 0)
    puts = [(at, to) for at in range(start, len(steps)) for to in puts_there(now_memo, key, at, 0)]
    if not start or not ends or any(abs(end - level) > 1e-6 for end in ends) or len(puts) != 1 or not same_level(puts[0][1], level):
        return set()
    if not any(was[0].startswith("Quit") for was, _ in steps[:start]) or puts[0][0] <= stop:
        return set()
    last = next((one for one in reversed(now_moved_by.get(key[0], ())) if one[0] < len(steps)), (0, "the app"))
    alike = lambda was, now: was[1] == now[1] or key[1] == "true" and last[1] not in ("the app", "he") and all(
        side[1] == steps[start - 1][n][1] for n, side in enumerate((was, now)))
    return {at for at in range(puts[0][0], len(steps)) for was, now in [steps[at]]
            if same_level(now[2][0], level) and was[2][1:] == now[2][1:] and was[3] == now[3] and was[5:] == now[5:] and not now[6] and alike(was, now)}


def owed_planted(key, steps):
    """Each fault of such a row, and whether its steps are left without the name; the row that rules it stands at ours' end."""
    end = steps[-1][1][2][0]
    above = [(was, (*now[:2], [now[2][0] + 0.01, *now[2][1:]], *now[3:])) for was, now in steps]
    return {"a name without the row that rules it at ours' end": bool(owed_at_the_end(key, steps, (end, end))) and not owed_at_the_end(key, steps, None),
            "0.9.4 at his 0.5 there": not owed_at_the_end(key, steps, (0.5, end)),
            "another level than the found one": not owed_at_the_end(key, above, (end, end)) and not owed_at_the_end(key, above, (end + 0.01, end + 0.01))}


def pick_kept(key, steps):
    """The steps where ours plays the output he picked at its own level until its unplug, and then the speakers' own sound at his
    level until the Stop, where 0.9.4 plays its copy or nothing; and the looks and ms from the step ours took the silent output
    to his pick. No steps without the premise, or past the row's ms."""
    gone = next((at for at in range(len(steps) - 1, 0, -1) if steps[at][0][0].startswith("Unplug(") and steps[at][0][6]), None)
    pick = next((at for at in range(gone or 0, 0, -1) if steps[at][0][0].startswith("Default(")), None)
    if pick is None or not now_real[key][pick - 1][6] or not now_real[key][pick - 1][4]:
        return set(), "ours hadn't taken the silent output before his pick"
    took = pick - 1
    while took and now_real[key][took - 1][6]:
        took -= 1
    times = [now_clock.get((*key, at)) for at in range(took, pick + 1)]
    looks, ms = len({one[1] for one in times if one}) - 1, times[-1][0] - times[0][0] if None not in times else -1
    said = f"his pick {looks} looks and {ms} ms after ours took the silent output at step {took + 1}"
    if key[0] in READ_AND_WAITED:
        if ms < 0 or looks > 1 or steps[took][0][0] != "Start" or any(now_real[key][at][1] for at in range(len(steps))):
            return set(), f"more than one look passed, or the file wasn't readable from before the Start: {said}"
    elif ms < 0 or looks > 1 or steps[took][0][0] != "ReadFile" or any(was_real[key][at][6] for at in range(took, pick + 1)):
        return set(), f"0.9.4 had looked, more than one look passed, or the file wasn't read late: {said}"
    stop = next((at for at in range(gone, len(steps)) if steps[at][0][0] == "Stop"), None)
    if stop is not None and (steps[-1][0][1:5] != steps[-1][1][1:5] or steps[-1][0][6:] != steps[-1][1][6:]):
        return set(), f"the two part after the Stop: {said}"
    silent, kept = [one[1] for one in masters(steps, now_chose.get(key, {}))], set()
    for at in range(gone, len(steps) if stop is None else stop):
        was, now = steps[at]
        his = set_last(steps[: at + 1], 1).get(0, (-1.0,))[0]
        ours = now[1].endswith("}." + IDS[0]) and not now[3] and not now[7] and abs(now[2][0] - his) <= 1e-6
        theirs = "cable" in was[1] and set(was[3]) <= {IDS[0]}
        if ours and theirs and was[2] == now[2] and was[5] == now[5] and was[6] and now[6] and not silent[at] \
                and not any(now_memo.get((*key, one), ([],))[0] for one in range(pick, at + 1)):
            kept.add(at)
    picked = int(steps[pick][0][0][8])
    for at in range(pick + 1, gone):
        was, now = steps[at]
        his = set_last(steps[: at + 1], 1).get(picked, (-1.0,))[0]
        ours = now[1].endswith("}." + IDS[picked]) and abs(now[2][picked] - his) <= 1e-6 and (was[3], was[7]) == (now[3], now[7])
        if ours and "cable" in was[1] and was[2] == now[2] and was[5] == now[5] and was[6] and now[6] and not silent[at] \
                and not any(now_memo.get((*key, one), ([],))[0] for one in range(pick, at + 1)):
            kept.add(at)
    lasts = [waited(steps, {at for at in kept if (at < gone) == first}) for first in (True, False)]
    said += f"; the {IDS[picked]} {lasts[0]} ms and then the speakers {lasts[1]} ms in ours alone"
    if any(ms > most for ms, most in zip(lasts, PICKED_SOONER[key[0]])):
        return set(), f"longer than {PICKED_SOONER[key[0]]}: {said}"
    return kept, said


def waited(steps, at):
    """The ms of the waits among these steps."""
    return sum(int(steps[one][0][0][5:-1]) for one in at if steps[one][0][0].startswith("Wait("))


def longer(steps, at):
    """The order with the last wait among these steps 1 ms longer."""
    last = max(one for one in at if steps[one][0][0].startswith("Wait("))
    return [tuple((f"Wait({waited(steps, {last}) + 1})", *side[1:]) for side in pair) if one == last else pair for one, pair in enumerate(steps)]


def pick_lasts(key, steps):
    """How long the output he picked sounds in ours alone, and how long after ours 0.9.4 takes the silent output, in ms; by whether the file reads late."""
    gone = next(at for at in range(len(steps) - 1, 0, -1) if steps[at][0][0].startswith("Unplug(") and steps[at][0][6])
    pick = next(at for at in range(gone, 0, -1) if steps[at][0][0].startswith("Default("))
    took = next(at for at in range(pick, 0, -1) if not now_real[key][at - 1][6])
    theirs = next((at for at in range(took, len(steps)) if was_real[key][at][6]), None)
    id = IDS[int(steps[pick][0][0][8])]
    alone = {at for at in range(pick, gone) if hears(steps[at][1]).get(id, 0.0) > hears(steps[at][0]).get(id, 0.0) + 5e-4}
    lasts = waited(steps, alone), now_clock[(*key, theirs)][0] - now_clock[(*key, took)][0] if theirs is not None else -1
    late = any(now_real[key][at][1] for at in range(len(steps)))
    print(f"PICK LASTS {key}, file {'late' if late else 'readable'}: his {id} sounds in ours alone for {lasts[0]} ms, 0.9.4 takes the silent output {lasts[1]} ms after ours")
    pick_times["late" if late else "readable"].append(lasts)


def copy_before_pick(key, steps):
    """The steps before his pick where ours alone plays the copy on the silent output both have, at exactly Master times the
    speaker's level, no longer than the row's ms; and what it plays at and the step it ends at."""
    gone = next((at for at in range(len(steps) - 1, 0, -1) if steps[at][0][0].startswith("Unplug(") and steps[at][0][6]), 0)
    pick = next((at for at in range(gone, 0, -1) if steps[at][0][0].startswith("Default(")), None)
    if pick is None or not now_real[key][pick - 1][6]:
        return set(), "ours hadn't taken the silent output before his pick"
    kept, id = set(), IDS[0]
    for at in range(1, pick):
        was, now = steps[at]
        if id in was[3] or now[3] != [id] or not now_real[key][at][6]:
            continue
        master, _, rows, *_ = now_real[key][at]
        gain = (master / 100 * rows[id][0] / 100 * rows[id][1] / 100) ** 3
        alike = was[1] == now[1] and "cable" in now[1] and was[2] == now[2] and was[3] == [] and was[5:7] == now[5:7] and now[6]
        if alike and abs(now[7][id] - gain) <= 1e-7 and not puts_there(now_memo, key, at, 0):
            kept.add(at)
    ends = next((at for at in range(pick, len(steps)) if id not in steps[at][1][3]), len(steps) - 1)
    said = (f"ours alone plays it {waited(steps, kept)} ms before his pick at step {pick + 1}, at most "
            f"{max((hears(steps[at][1])[id] for at in kept), default=0.0):.4f}; it is gone at step {ends + 1}, {steps[ends][0][0]}")
    return (kept if waited(steps, kept) <= COPY_BEFORE_PICK[key[0]] else set()), said


def copy_planted(key, steps, kept):
    """Each fault of such a copy, and whether its steps are left without the name."""
    above = [(was, (*now[:7], {**now[7], IDS[0]: now[7][IDS[0]] + 1e-5})) if at in kept else (was, now) for at, (was, now) in enumerate(steps)]
    return {"a gain 0.00001 above Master times the level": not copy_before_pick(key, above)[0],
            "the copy 1 ms longer before his pick": not copy_before_pick(key, longer(steps, kept))[0]}


def comes_back(key, steps):
    """The red lines of a row whose output he had isn't moved back to by the system at its first step, or where ours writes a volume or moves the default around it."""
    first, last = (one - 1 for one in COMES_BACK[key[0]])
    moves = [one for one in now_moved_by.get(key[0], ()) if first <= one[0] <= last]
    id = next((id for id in IDS if steps[first][1][1].endswith("}." + id)), None)
    wrote = [at + 1 for at in range(first - 1, last + 1) if not steps[at][0][0].startswith("DeviceLevel") and now_memo.get((*key, at), ([],))[0]]
    apart = [at + 1 for at in range(first, last + 1) if steps[at][1][1] != steps[first][1][1] or steps[at][0][2] != steps[at][1][2]]
    good = id and [(at, who.startswith("the system"), to) for at, who, to in moves] == [(first, True, id)] and (*key, first) in now_memo
    print(f"COMES BACK {key}, steps {first + 1} to {last + 1}: {id}, moved {[f'{who} to {to} at step {at + 1}' for at, who, to in moves]}, "
          f"ours wrote {wrote or 'nothing'}, most he hears {max(hears(now).get(id, 0.0) for _, now in steps[first : last + 1]):.4f} for {waited(steps, set(range(first, last + 1)))} ms")
    return [] if good and not wrote and not apart else [f"{key}, step {first + 1}: COMES BACK not as ruled, {moves}, wrote {wrote}, apart at {apart}"]


def comes_back_planted(key, steps):
    """Each fault of such a row, and whether it is red."""
    first = COMES_BACK[key[0]][0] - 1
    at = next(n for n, one in enumerate(now_moved_by[key[0]]) if one[0] == first)
    move, memo = now_moved_by[key[0]][at], now_memo[(*key, first)]
    now_moved_by[key[0]][at] = (first, "the app", move[2])
    faults = {"the app moving it back": bool(comes_back(key, steps))}
    now_moved_by[key[0]][at] = move
    now_memo[(*key, first)] = ([(move[2], 0.9)], *memo[1:])
    faults["a write of ours there"] = bool(comes_back(key, steps))
    now_memo[(*key, first)] = memo
    return faults


def still_owes(key, at, i):
    """The level 0.9.4 has still to give back to this output, in its memory or in the file it left at the last quit or kill."""
    for j in range(at, -1, -1):
        if (found := found_there(was_memo, key, j, i)) >= 0:
            return found
        if puts_there(was_memo, key, j, i):
            return None
        if left := was_leaves.get((key[0], j)):
            return left[-1][2].get(IDS[i])
    return None


def gave_back(key, steps, at, i):
    """The last level ours wrote to this output since the last kill or quit, that one included."""
    for j in range(at, last_launch(steps, at) - 1, -1):
        if put := [*(to for _, wrote, _ in now_leaves.get((key[0], j), ()) for id, to in wrote if id == IDS[i]), *puts_there(now_memo, key, j, i)]:
            return put[-1]
    return None


def after_streaming(key, steps, told=True, owes=still_owes):
    """The steps of such a row that hold: no stream in either version, and the output that plays in ours at the level both read,
    or after a kill or quit at the one ours wrote and 0.9.4 still owes, not above his last there; and a red line for the others."""
    kept, wrong = set(), []
    for at in range(AFTER_STREAMING[key[0]][0] - 1, AFTER_STREAMING[key[0]][1]):
        was, now = steps[at]
        i = next((i for i, id in enumerate(IDS) if now[1].endswith("}." + id)), 0)
        his = set_last(steps[: at + 1], 1).get(i, (None,))[0]
        over = was[6] or now[6]
        owed, put = (owes(key, at, i), gave_back(key, steps, at, i)) if key[0] in OWED_BACK and last_launch(steps, at) is not None else (None, None)
        if key[0] in OWED_BACK:
            held = None not in (owed, put) and same_level(put, owed) and same_level(now[2][i], put) and not was[3] and was[5] == now[5] and all(
                same_level(one, two) or one == two for n, (one, two) in enumerate(zip(was[2], now[2])) if n != i)
        else:
            held = abs(was[2][i] - now[2][i]) <= 1e-6
        if not over and held and his is not None and now[2][i] <= his + 1e-6 and not now[3]:
            kept.add(at)
        owed = owed if key[0] in OWED_BACK else found_there(was_memo, key, at, i)
        said = f"ours {now[2][i]}, wrote {put}, 0.9.4 reads {was[2][i]} and owes {owed if (owed or -1.0) >= 0 else 'nothing'}, his last {his}"
        if told:
            print(f"AFTER STREAMING {key}, step {at + 1}, {was[0]}: {IDS[i]} {said}, {'a stream runs' if over else 'no stream'}, {'holds' if at in kept else 'NOT CARRIED'}")
        if at not in kept:
            wrong.append(f"{key}, step {at + 1}: AFTER STREAMING {said}")
    return kept, wrong[:1]


def after_planted(key, steps, kept):
    """Each fault of such a step, and whether it is left without the name."""
    def every(change):
        return [change(was, now) if at in kept else (was, now) for at, (was, now) in enumerate(steps)]

    up = lambda side: (*side[:2], [level + 0.01 * (side[1].endswith("}." + id)) for level, id in zip(side[2], IDS)], *side[3:])
    if key[0] in OWED_BACK:
        quiet = [tuple((re.sub(r"^(DeviceLevel\(\d, )[\d.]+", r"\g<1>0.01", side[0]), *side[1:]) for side in pair) for pair in steps]
        return {"ours 0.01 above what it wrote": not after_streaming(key, every(lambda was, now: (was, up(now))), False)[0],
                "0.9.4 owing 0.01 less": not after_streaming(key, steps, False, lambda *of: still_owes(*of) - 0.01)[0],
                "a stream still running": not after_streaming(key, every(lambda was, now: (was, (*now[:6], True, now[7]))), False)[0],
                "his last there at 0.01": not after_streaming(key, quiet, False)[0]}
    return {"ours 0.01 above what 0.9.4 reads": not after_streaming(key, every(lambda was, now: (was, up(now))), False)[0],
            "a stream still running": not after_streaming(key, every(lambda was, now: (was, (*now[:6], True, now[7]))), False)[0],
            "both 0.01 above his last": not after_streaming(key, every(lambda was, now: ((*was[:2], up(now)[2], *was[3:]), up(now))), False)[0]}


def stops_alone(key, steps):
    """The steps from the last Off on where ours has stopped and 0.9.4 runs on, if he hears the same at every step of the order."""
    off = next((at for at in range(len(steps) - 1, 0, -1) if steps[at][0][0].startswith("Off(")), len(steps))
    if key[0] not in STOPS_ALONE or any(hears(was) != hears(now) or was[1:4] != now[1:4] or was[5] != now[5] for was, now in steps):
        return set()
    return {at for at in range(off, len(steps)) if steps[at][0][6] and not steps[at][1][6]}


def stops_planted(key, steps):
    """Each fault of such a row, made of this one with ours stopped after the last Off, and whether it is left without the name."""
    off = next(at for at in range(len(steps) - 1, 0, -1) if steps[at][0][0].startswith("Off("))

    def made(up=0.0, was_runs=True):
        return [pair if at < off else ((*pair[0][:6], was_runs, pair[0][7]), (*pair[1][:2], [pair[1][2][0] + up, *pair[1][2][1:]], *pair[1][3:6], not was_runs, pair[1][7]))
                for at, pair in enumerate(steps)]

    named = len(stops_alone(key, made())) == len(steps) - off
    return {"him hearing 0.01 more in ours": named and not stops_alone(key, made(0.01)),
            "0.9.4 stopping and ours running on": named and not stops_alone(key, made(was_runs=False)),
            "another row with the same steps": named and not stops_alone(("50072", key[1]), made())}


def readable_planted(key, steps):
    """The row with 0.9.4 back on the silent output and ours on the output he picked through the wait, which has the name for its
    own ms alone: whether 1 ms more, or ours 0.01 louder there, is left without it."""
    gone = next(at for at in range(len(steps) - 1, 0, -1) if steps[at][0][0].startswith("Unplug(") and steps[at][0][6])
    pick = next(at for at in range(gone, 0, -1) if steps[at][0][0].startswith("Default("))
    picked, other = int(steps[pick][0][0][8]), list(steps)
    for at in range(pick + 1, gone):
        was, now = steps[at]
        other[at] = ((was[0], "}.cable", now[2], now[3], *was[4:5], *now[5:]), (now[0], "}." + IDS[picked], *now[2:]))
    waits = set(range(pick + 1, gone))
    if not waits:
        return {}
    if not waits <= pick_kept(key, other)[0]:
        return {"a wait ours alone plays his pick through, which the name has to carry,": False}
    louder = [(was, (*now[:2], up_by(now, picked), *now[3:])) if at in waits else (was, now) for at, (was, now) in enumerate(other)]
    return {"his pick in ours alone for 1 ms more": not waits & pick_kept(key, longer(other, waits))[0],
            "his pick in ours alone 0.01 louder": not waits & pick_kept(key, louder)[0]}


def pick_planted(key, steps, kept):
    """Each fault of such a row, and whether its steps are left without the name."""
    first = min(kept)
    pick = next(at for at in range(first, 0, -1) if steps[at][0][0].startswith("Default("))
    took = next(at for at in range(pick - 1, 0, -1) if not now_real[key][at - 1][6])
    ours = lambda change: [(was, change(now)) if at in kept else (was, now) for at, (was, now) in enumerate(steps)]
    mutes = [((("Mute", *was[1:]), ("Mute", *now[1:])) if at == first + 1 else (was, now)) for at, (was, now) in enumerate(steps)]
    silent = [one[1] for one in masters(mutes, now_chose.get(key, {}))]
    faults = {
        "another level in ours": not pick_kept(key, ours(lambda now: (*now[:2], [now[2][0] + 0.01, *now[2][1:]], *now[3:])))[0],
        "1 ms longer": not pick_kept(key, longer(steps, kept))[0],
        "another default than that output": not pick_kept(key, ours(lambda now: (now[0], "}." + IDS[1], *now[2:])))[0],
        "his Mute over it": silent[first + 1] and not any(silent[at] for at in pick_kept(key, mutes)[0]),
    }

    def with_line(lines, at, line):
        before = lines[at]
        lines[at] = line
        try:
            return not pick_kept(key, steps)[0]
        finally:
            lines[at] = before

    real, memo, clock = was_real[key][pick], now_memo.get((*key, first), ([], {}, {})), now_clock[(*key, took)]
    faults["0.9.4 had looked at his pick"] = with_line(was_real[key], pick, (*real[:6], True, *real[7:]))
    faults["a write of ours"] = with_line(now_memo, (*key, first), ([(IDS[0], steps[first][1][2][0])], *memo[1:]))
    between = now_clock[(*key, took + 1)]
    now_clock[(*key, took + 1)] = (between[0], clock[1] + 100)
    faults["his pick two looks after"] = with_line(now_clock, (*key, pick), (now_clock[(*key, pick)][0], clock[1] + 600))
    now_clock[(*key, took + 1)] = between
    return faults


def default_out(key, steps, at):
    """Whether the output both had last as the default was unplugged and is back, the system went back to it with no pick of his
    and no move of the app's since, and it stands at the level both read or at the found one ours gave back there; and why not."""
    was, now = steps[at]
    both = max((j for j in range(at) if steps[j][0][1] == steps[j][1][1] and "cable" not in steps[j][0][1]), default=None)
    # The rig starts on the first output.
    i = next(i for i, id in enumerate(IDS) if both is None or steps[both][0][1].endswith("}." + id))
    both = -1 if both is None else both
    acts = [pair[0][0] for pair in steps[: at + 1]]
    gone = max((j for j in range(both + 1, at + 1) if acts[j] == f"Unplug({i})"), default=None)
    back = gone is not None and next((j for j in range(gone, at + 1) if acts[j] == f'Plug("{{0.0.0.00000000}}.{IDS[i]}")'), None)
    if key[1] != "true" or not back or was[6] or now[6]:
        return False, "the output both had last isn't unplugged and plugged in again, or a stream runs"
    if any(act.startswith(("Default(", "DefaultNow(")) for act in acts[both + 1 :]):
        return False, "he picked an output since"
    moves = [one for one in now_moved_by.get(key[0], ()) if back <= one[0] <= at]
    start = next((j for j in range(at, back, -1) if steps[j][1][6] and not steps[j - 1][1][6]), None)
    if start and key[0] in STREAM_BETWEEN:
        stop = next(j for j in range(at, start, -1) if steps[j - 1][1][6])
        if any(abs(pair[0][2][i] - pair[1][2][i]) > 1e-6 for pair in steps[start - 1 : at + 1]):
            return False, "the two read another level there since the Start"
        if alone := [j + 1 for j in range(start, at + 1) if puts_there(now_memo, key, j, i) != puts_there(was_memo, key, j, i)]:
            return False, f"ours wrote a level 0.9.4 didn't, at step {alone[0]}"
        if moves[0][1:] == (moves[0][1], IDS[i]) and moves[0][1].startswith("the system") and all(to == "cable" for step, _, to in moves[1:] if step < stop):
            moves = [one for one in moves if one[0] >= stop]
    if not moves or any(one[1] in ("the app", "he") or one[2] != IDS[i] for one in moves):
        return False, f"the default moved since the replug by {[f'{who} to {to} at step {step + 1}' for step, who, to in moves] or 'nobody'}"
    if not now[1].endswith("}." + IDS[i]) or "cable" in was[1] or was[3] or now[3] or was[5] != now[5] or any(
            abs(one - two) > 1e-6 for n, (one, two) in enumerate(zip(was[2], now[2])) if n != i):
        return False, "something else parts there"
    if abs(was[2][i] - now[2][i]) <= 1e-6:
        return True, f"both read {now[2][i]}"
    if replugged(key, steps, at, i) == PAID_GONE:
        return True, f"0.9.4 reads {was[2][i]}, ours the found {now[2][i]} it put back: {PAID_GONE}"
    return False, f"0.9.4 reads {was[2][i]}, ours {now[2][i]}"


def default_out_planted(key, steps, at):
    """Each fault of such a step, and whether it is left without the name."""
    (was, now), i = steps[at], next(i for i, id in enumerate(IDS) if steps[at][1][1].endswith("}." + id))
    gone = max(j for j in range(at) if steps[j][0][0] == f"Unplug({i})")
    picks = [(("Default(1)", *pair[0][1:]), ("Default(1)", *pair[1][1:])) if j == gone + 1 else pair for j, pair in enumerate(steps)]
    above = [*steps[:at], (was, (*now[:2], [level + 0.01 * (n == i) for n, level in enumerate(now[2])], *now[3:])), *steps[at + 1 :]]
    faults = {"his pick of another output after the unplug": not default_out(key, picks, at)[0],
              "0.01 above the level it stands at": not default_out(key, above, at)[0]}
    memo = now_memo.get((*key, at), ([], {}, {}))
    if any(pair[1][6] and not before[1][6] for before, pair in zip(steps[gone:at], steps[gone + 1 : at])):
        now_memo[(*key, at)] = ([(IDS[i], now[2][i] + 0.01)], *memo[1:])
        faults["a write of ours alone"] = not default_out(key, steps, at)[0]
        now_memo[(*key, at)] = memo
    now_moved_by[key[0]].append((at, "the app", IDS[i]))
    faults["the app moving it there"] = not default_out(key, steps, at)[0]
    now_moved_by[key[0]].pop()
    if abs(was[2][i] - now[2][i]) > 1e-6:
        put = next(j for j in range(gone, at + 1) if puts_there(now_memo, key, j, i))
        memo = now_memo[(*key, put)]
        now_memo[(*key, put)] = ([], *memo[1:])
        faults["no write of ours that put it back"] = not default_out(key, steps, at)[0]
        now_memo[(*key, put)] = memo
    return faults


def default_outs(key, steps):
    """The steps the system's move back covers in such a row, none of them past the row's level and ms; and why not at the others."""
    kept, told = set(), []
    for at, (was, now) in enumerate(steps):
        if was[6] or now[6] or was[1] == now[1] or not any(two > hears(was).get(id, 0.0) + 5e-4 for id, two in hears(now).items()):
            continue
        yes, why = default_out(key, steps, at)
        kept |= {at} if yes else set()
        if not yes:
            told.append(f"not step {at + 1}, {why}")
    most, ms = max((max(hears(steps[at][1]).values()) for at in kept), default=0.0), waited(steps, kept)
    said = "; ".join([f"at most {most:.4f} for {ms} ms", *told])
    if most > DEFAULT_OUTS[key[0]][0] + 1e-6 or ms > DEFAULT_OUTS[key[0]][1]:
        return set(), f"past {DEFAULT_OUTS[key[0]]}: {said}"
    return kept, said


def with_ours(steps, at, **parts):
    """The order with parts of ours changed at this step: act, default, levels, plays, runs or gains."""
    names = ("act", "default", "levels", "plays", "cleared", "on", "runs", "gains")
    now = tuple(parts.get(name, one) for name, one in zip(names, steps[at][1]))
    return [*steps[:at], (steps[at][0], now), *steps[at + 1 :]]


def up_by(side, i, more=0.01):
    return [level + more * (n == i) for n, level in enumerate(side[2])]


def but(was, now, *parts):
    """Whether two sides are the same except for these parts of them."""
    return all(one == two for n, (one, two) in enumerate(zip(was, now)) if n not in (0, 4, *parts))


@contextlib.contextmanager
def ours_wrote(key, at, i, level):
    """Ours with one more write to this output at this step."""
    memo = now_memo.get((*key, at))
    now_memo[(*key, at)] = ([*(memo or ([],))[0], (IDS[i], level)], *(memo or ([], {}, {}))[1:])
    try:
        yield
    finally:
        now_memo.pop((*key, at)) if memo is None else now_memo.update({(*key, at): memo})


def keeps_his(key, steps, at):
    """Whether only the level of the row's output parts there, ours is exactly his last, and the copy's gain is no higher
    than 0.9.4's; in order 27704 it is the same."""
    (was, now), id = steps[at], KEEPS_HIS[key[0]][0]
    i = IDS.index(id)
    his = set_last(steps[: at + 1], 1).get(i, (-1.0,))[0]
    gains = now[7] == was[7] if key[0] == "27704" else all(gain <= was[7].get(one, -1.0) for one, gain in now[7].items())
    return but(was, now, 2, 7) and same_level(his, now[2][i]) and gains and was[2][:i] == now[2][:i] and was[2][i + 1 :] == now[2][i + 1 :]


def keeps_planted(key, steps, at):
    now, id = steps[at][1], KEEPS_HIS[key[0]][0]
    i = IDS.index(id)
    return {"ours 0.01 above his last": not keeps_his(key, with_ours(steps, at, levels=up_by(now, i)), at),
            "the copy at a gain 1e-6 higher": not keeps_his(key, with_ours(steps, at, gains={**now[7], id: now[7][id] + 1e-6}), at),
            "another output 0.01 higher": not keeps_his(key, with_ours(steps, at, levels=up_by(now, (i + 1) % 3)), at)}


def away(key, steps, at):
    """Whether ours has the silent output or the headset as its default there, plays at most a copy on the headset, never above what
    0.9.4 plays on it and at gain 0 from his Mute on, and has written no level since the row's first step."""
    was, now = steps[at]
    first = AWAY[key[0]][0] - 1
    wrote = any(now_memo.get((*key, j), ([],))[0] or any(put for _, put, _ in now_leaves.get((key[0], j), ())) for j in range(first, at + 1))
    return (but(was, now, 1, 3, 7) and not was[3] and not wrote and ("cable" in now[1] or now[1].endswith("}." + IDS[1]))
            and set(now[3]) <= {IDS[1]} and hears(now).get(IDS[1], 0.0) <= hears(was).get(IDS[1], 0.0) + 1e-6
            and not (any(steps[j][0][0] == "Mute" for j in range(first, at + 1)) and any(now[7].values())))


def away_planted(key, steps, at):
    now = steps[at][1]
    with ours_wrote(key, at, 1, now[2][1]):
        wrote = not away(key, steps, at)
    copy = lambda loud: with_ours(steps, at, default="}.cable", plays=[IDS[1]], gains={IDS[1]: loud / now[2][1]})
    muted = copy(1e-3)
    muted[at] = tuple(("Mute", *side[1:]) for side in muted[at])
    return {"the headset's copy 0.01 above what 0.9.4 plays there": not away(key, copy(hears(steps[at][0])[IDS[1]] + 0.01), at),
            "a gain on the headset's copy at his Mute": not away(key, muted, at),
            "the speakers as ours' default": not away(key, with_ours(steps, at, default="}." + IDS[0]), at),
            "a copy on the desk": not away(key, with_ours(steps, at, plays=[IDS[2]], gains={IDS[2]: 0.0}), at),
            "a level ours wrote": wrote}


def level_kept(key, steps, at):
    """Whether only the default parts there, Linux took ours, and every level ours wrote to it is the one it and 0.9.4 read."""
    was, now = steps[at]
    return but(was, now, 1) and not now[3] and not now[6] and linux_picks(key, steps, at, unmoved=True)[0]


def level_kept_planted(key, steps, at):
    now = steps[at][1]
    i = next(i for i, id in enumerate(IDS) if now[1].endswith("}." + id))
    with ours_wrote(key, at, i, now[2][i] + 0.01):
        wrote = not level_kept(key, steps, at)
    return {"a write of ours that moves the level": wrote,
            "ours 0.01 higher": not level_kept(key, with_ours(steps, at, levels=up_by(now, i)), at),
            "a stream running in ours": not level_kept(key, with_ours(steps, at, runs=True), at)}


def sooner_to_mute(key, steps, at):
    """Whether only copies ours started at most one look before 0.9.4's part there, at no more than 0.9.4's Master times
    row, and his Mute has them at gain 0 by the time 0.9.4 starts them."""
    was, now = steps[at]
    early = set(now[3]) - set(was[3])
    if not early or not but(was, now, 3, 7) or not set(was[3]) <= set(now[3]):
        return False
    master, _, rows = was_real[key][at][:3]
    for id in early:
        begun = at
        while begun and id in steps[begun - 1][1][3]:
            begun -= 1
        starts = next((n for n in range(at, len(steps)) if id in steps[n][0][3]), None)
        mute = next((n for n in range(at, starts or 0) if steps[n][0][0] == "Mute"), None)
        row, zone = rows[id]
        if mute is None or steps[mute][1][7].get(id, 0.0) or steps[starts][1][7].get(id, 0.0) or now[7][id] > (master * row * zone / 1e6) ** 3 + 1e-6:
            return False
        if now_clock[(*key, starts)][0] - now_clock[(*key, begun)][0] > 500:
            return False
    return True


def sooner_planted(key, steps, at):
    now = steps[at][1]
    id = next(iter(set(now[3]) - set(steps[at][0][3])))
    mute = next(n for n in range(at, len(steps)) if steps[n][0][0] == "Mute")
    starts = next(n for n in range(at, len(steps)) if id in steps[n][0][3])
    clock = now_clock[(*key, starts)]
    now_clock[(*key, starts)] = (clock[0] + 500, *clock[1:])
    late = not sooner_to_mute(key, steps, at)
    now_clock[(*key, starts)] = clock
    return {"the gain 0.001 higher": not sooner_to_mute(key, with_ours(steps, at, gains={**now[7], id: now[7][id] + 0.001}), at),
            "500 ms more before 0.9.4 starts": late,
            "his Mute not heeded": not sooner_to_mute(key, with_ours(steps, mute, gains=now[7]), at)}


def his_key(key, steps, at):
    """Whether only levels part there, each output standing in each version at the one he last set there in its own log, or where
    the order began, with no write of ours to an output that plays and the same gains."""
    was, now = steps[at]
    if not but(was, now, 2) or was[7] != now[7]:
        return False
    for n, side in enumerate((was, now)):
        his = set_last(steps[: at + 1], n)
        if any(level >= 0 and not same_level(level, his.get(i, (steps[0][n][2][i],))[0]) for i, level in enumerate(side[2])):
            return False
    return not any(puts_there(now_memo, key, j, IDS.index(id)) or any(to == id for _, put, _ in now_leaves.get((key[0], j), ()) for to, _ in put)
                   for id in now[3] for j in range(at + 1))


def his_key_planted(key, steps, at):
    now = steps[at][1]
    id = now[3][0]
    i = IDS.index(id)
    with ours_wrote(key, at, i, now[2][i]):
        wrote = not his_key(key, steps, at)
    return {"ours 0.01 higher there": not his_key(key, with_ours(steps, at, levels=up_by(now, i)), at),
            "a level ours wrote there": wrote,
            "the copy at a gain 1e-6 higher": not his_key(key, with_ours(steps, at, gains={**now[7], id: now[7][id] + 1e-6}), at)}


STEP_RULES = ((KEEPS_HIS, KEEPS_NAME, keeps_his, keeps_planted), (AWAY, AWAY_NAME, away, away_planted),
              (LEVEL_KEPT, LEVEL_KEPT_NAME, level_kept, level_kept_planted),
              (SOONER_TO_MUTE, SOONER_TO_MUTE_NAME, sooner_to_mute, sooner_planted), (ITS_OWN_KEY, ITS_OWN_KEY_NAME, his_key, his_key_planted))


def ruled_steps(key, steps):
    """The steps of an order whose whole difference a ruling covers, each by its name, and the red lines of a planted fault that gets through."""
    ruled, faults, wrong = {}, {}, []
    if key[0] in OWED_BY_TWIN:
        ends = twin_ends(key)
        ruled.update(dict.fromkeys(owed_at_the_end(key, steps, ends), OWED_AT_THE_END))
        print(f"OWED {key}: '{OWED_BY_TWIN[key[0]]}' ends at {ends or 'nothing, it is missing or UNMET'} in 0.9.4 and now, {'carried' if ruled else 'NOT CARRIED'}")
        faults.update(owed_planted(key, steps))
    if key[0] in PICKED_SOONER:
        kept, why = pick_kept(key, steps)
        print(f"PICK KEPT {key}: {len(kept)} steps, {why}")
        readable = key[0] in READ_AND_WAITED
        ruled.update(dict.fromkeys(kept, PICK_KEPT_READABLE if readable else PICK_KEPT))
        faults.update(readable_planted(key, steps) if readable else pick_planted(key, steps, kept) if kept else {})
    if key[0] in PICKED_SOONER or key[0] in READ_226:
        pick_lasts(key, steps)
    if key[0] in COPY_BEFORE_PICK:
        kept, why = copy_before_pick(key, steps)
        print(f"COPY KEPT {key}: {len(kept)} steps, {why}")
        ruled.update(dict.fromkeys(kept, COPY_KEPT))
        faults.update(copy_planted(key, steps, kept) if kept else {})
    if key[0] in COMES_BACK:
        wrong += comes_back(key, steps)
        with contextlib.redirect_stdout(io.StringIO()):
            faults.update({} if wrong else comes_back_planted(key, steps))
    if key[0] in AFTER_STREAMING:
        kept, said = after_streaming(key, steps)
        wrong += said
        ruled.update(dict.fromkeys(kept, OWED_NOW if key[0] in OWED_BACK else OWN_AFTER))
        faults.update(after_planted(key, steps, kept) if kept else {})
    if key[0] in STOPS_ALONE:
        kept = stops_alone(key, steps)
        print(f"STOPS ALONE {key}: {len(kept)} steps, {'carried' if kept else 'both versions do the same there, nothing to carry'}")
        ruled.update(dict.fromkeys(kept, STOPS_NOW))
        faults.update(stops_planted(key, steps))
    if key[0] in DEFAULT_OUTS and key[1] == "true":
        outs, why = default_outs(key, steps)
        for at in outs:
            faults.update({f"{fault}, step {at + 1},": caught for fault, caught in default_out_planted(key, steps, at).items()})
        faults.update({"1 ms longer on it": not default_outs(key, longer(steps, outs))[0]} if outs else {})
        print(f"DEFAULT OUT {key}: {len(outs)} steps, {why}")
        ruled.update({at: DEFAULT_OUT for at in outs if at not in ruled})
        if key[0] in STREAM_BETWEEN:
            was, now = steps[-1]
            print(f"LOUD PAIR {key}, step {len(steps)}: he hears the {IDS[0]} at {hears(now).get(IDS[0], 0.0):.4f} in ours, his last {set_last(steps, 1)[0][0]}; "
                  f"0.9.4 stands at {was[2][0]:.4f} there and he hears {hears(was).get(IDS[0], 0.0):.4f}")
    for rows, name, holds, planted in STEP_RULES:
        if key[0] not in rows:
            continue
        first, last = rows[key[0]][-2:]
        kept = {at for at in range(first - 1, last) if holds(key, steps, at)}
        print(f"STEPS {key}, {first} to {last}: {len(kept)} carried{''.join(f', not step {at + 1}' for at in range(first - 1, last) if at not in kept)}: {name}")
        ruled.update(dict.fromkeys(kept, name))
        for at in kept:
            for fault, caught in planted(key, steps, at).items():
                faults[fault] = faults.get(fault, True) and caught
    for at in sorted(ruled):
        heard = [", ".join(f"{id} {level:.4f}" for id, level in hears(side).items() if level) or "nothing" for side in steps[at]]
        print(f"RULED STEP {key}, step {at + 1}, {steps[at][0][0]}: 0.9.4 {heard[0]}, now {heard[1]}: {ruled[at]}")
    for fault, caught in faults.items():
        print(f"PLANTED {key}: {fault} is {'red' if caught else 'NOT RED'}")
    return ruled, wrong + [f"{key}: {fault} isn't red" for fault, caught in faults.items() if not caught]


def by_a_ruling(line):
    """Whether a red line tells of steps or of an end that a ruling covers whole."""
    got = re.match(r"\('(.*?)', '(\w+)'\)", line)
    steps = by_ruling.get(got.groups(), {}) if got else {}
    if not steps or "isn't red" in line or "SLIPPED" in line or "UNMET" in line:
        return False
    if span := re.search(r"steps from (\d+) to (\d+), most at step", line):
        return all(at in steps for at in range(int(span[1]) - 1, int(span[2])))
    if step := re.match(r"\('.*?', '\w+'\), step (\d+)", line):
        return int(step[1]) - 1 in steps
    return bool(re.match(r"\('.*?', '\w+'\): the \w+ ends at ", line)) and len(old[got.groups()]) - 1 in steps


def own_output_rows(key, steps):
    """Whether each version's stream runs and what he hears as the computer's own output is turned on and off again as the only speaker."""
    begun = next((at for at, (was, _) in enumerate(steps) if was[0] == "Start"), None)
    off = next((at for at in range(len(steps) - 1, begun or 0, -1) if steps[at][0][0].startswith("Off(")), None)
    if begun is None or off is None or any(side[5] or not side[6] for side in steps[begun]):
        return [f"{key}: UNMET, a speaker is on at the Start, or no stream begins there"]
    if any(side[6] or not side[1].endswith("}." + IDS[0]) or abs(side[2][0] - steps[0][0][2][0]) > 0.002 for pair in steps[:begun] for side in pair):
        return [f"{key}: UNMET, turning the speakers off before the Start starts a stream or moves the default or a level"]
    sources = [one.get(key[0], "") for one in picked_sources]
    print(f"OWN OUTPUT {key}: source 0.9.4 {sources[0]}, now {sources[1]}")
    if any(one.startswith("system,") == (key[0] in ("50071", "50073", "50171")) for one in sources) or sources[0] != sources[1]:
        return [f"{key}: UNMET, the sources are {sources}"]
    for when, at in (("after the last Off", off), ("at the end", len(steps) - 1)):
        print(f"OWN OUTPUT {key}, {when}, step {at + 1}: running 0.9.4 {steps[at][0][6]}, now {steps[at][1][6]}")
    for at in range(begun, len(steps)):
        for version, side in zip(("0.9.4", "now"), steps[at]):
            print(f"OWN OUTPUT {key}, step {at + 1}, {side[0]}, {version}: running {side[6]}, default {side[1].rsplit('.', 1)[-1]}, he hears {heard_from(side)}")
    return []


def taken_before_the_kill(key, steps):
    """Order 582's twin from the Start before its last kill with the file unread, and a red line unless both versions have the silent output then."""
    kill = next((at for at in range(len(steps) - 1, 0, -1) if steps[at][0][0] == "Kill(true)"), 0)
    for at in range(max(kill - 3, 0), len(steps)):
        for version, side in zip(("0.9.4", "now"), steps[at]):
            print(f"TAKEN {key}, step {at + 1}, {side[0]}, {version}: running {side[6]}, default {side[1].rsplit('.', 1)[-1]}, he hears {heard_from(side)}")
    if not kill or any("cable" not in side[1] or not side[6] for side in steps[kill - 1]):
        return [f"{key}: UNMET, the silent output isn't taken in both versions before the kill"]
    return []


def kept_in_fade(key, steps):
    """The red lines of a row where the speakers don't read his level in both versions from before the Stop to the next one, where
    ours writes a level there, where the row ends elsewhere than at the found one, or where no start waited for the fade."""
    found, his = KEPT_IN_FADE[key[0]]
    start = max(at for at, (was, _) in enumerate(steps) if was[0] == "Start")
    stop, wrong = start - 2, []
    points = {"just before the Stop": stop - 1, "in the fade": start - 1, "at the Start": start, "after the Start": start + 1, "at the end": len(steps) - 1}
    for when, at in points.items():
        wants, reads = found if when == "at the end" else his, [side[2][0] for side in steps[at]]
        print(f"KEPT IN FADE {key}, {when}, step {at + 1}, {steps[at][0][0]}: speakers 0.9.4 {reads[0]}, now {reads[1]}, "
              f"fades {was_real[key][at][7]} and {now_real[key][at][7]}, wrote {puts_there(was_memo, key, at, 0)} and {puts_there(now_memo, key, at, 0)}")
        if any(abs(read - wants) > 0.002 for read in reads):
            back = when != "at the end" and abs(reads[1] - found) <= 0.002
            wrong.append(f"{key}, step {at + 1}: {f'{IN_THE_FADE}, ' if back else ''}the speakers read 0.9.4 {reads[0]}, now {reads[1]} {when}, not {wants}")
    for side, (real, name) in enumerate(((was_real, "0.9.4"), (now_real, "now"))):
        if steps[stop][side][0] != "Stop" or not all(real[key][at][7] for at in range(stop, start + 1)) or steps[start][side][3] or not steps[start + 1][side][3]:
            wrong.append(f"{key}, step {start + 1}: not reached, {name} has no start that waits for a fade there")
    for at in range(stop, start + 2):
        if put := puts_there(now_memo, key, at, 0):
            wrong.append(f"{key}, step {at + 1}: {IN_THE_FADE if any(abs(level - found) <= 0.002 for level in put) else 'a level in the wait'}, ours wrote {put}")
    return wrong


def kept_in_fade_planted(key, steps):
    found = KEPT_IN_FADE[key[0]][0]
    start = max(at for at, (was, _) in enumerate(steps) if was[0] == "Start")
    low = lambda at: with_ours(steps, at, levels=[found, *steps[at][1][2][1:]])
    faults = {f"ours reads the found level at step {at + 1}": any(IN_THE_FADE in line for line in kept_in_fade(key, low(at))) for at in (start - 1, start, start + 1)}
    with ours_wrote(key, start + 1, 0, found):
        faults["ours writes the found level and his again"] = any(IN_THE_FADE in line for line in kept_in_fade(key, steps))
    faults["ours 0.01 higher at the end"] = bool(kept_in_fade(key, with_ours(steps, len(steps) - 1, levels=up_by(steps[-1][1], 0))))
    for real, name in ((was_real, "0.9.4"), (now_real, "ours")):
        whole = real[key]
        real[key] = {**whole, start: (*whole[start][:7], 0, *whole[start][8:])}
        faults[f"the fade over at the Start in {name}"] = any("not reached" in line for line in kept_in_fade(key, steps))
        real[key] = whole
    return faults


def both_last(key, steps):
    """The red line of an order whose output doesn't end at his own last level in both versions."""
    i = IDS.index(BOTH_LAST[key[0]])
    ends, his = [side[2][i] for side in steps[-1]], set_last(steps, 1).get(i, (None,))[0]
    print(f"BOTH LAST {key}: {IDS[i]} ends 0.9.4 {ends[0]}, now {ends[1]}, his last {his}")
    return [] if his is not None and all(same_level(end, his) for end in ends) else [f"{key}: {IDS[i]} ends 0.9.4 {ends[0]}, now {ends[1]}, not both at his last {his}"]


def both_last_planted(key, steps):
    i = IDS.index(BOTH_LAST[key[0]])
    was, now = steps[-1]
    theirs = (*was[:2], up_by(was, i), *was[3:])
    return {"ours 0.01 higher at the end": bool(both_last(key, with_ours(steps, len(steps) - 1, levels=up_by(now, i)))),
            "0.9.4 0.01 higher at the end": bool(both_last(key, [*steps[:-1], (theirs, now)])),
            "both 0.01 above his last": bool(both_last(key, [*steps[:-1], (theirs, (*now[:2], up_by(now, i), *now[3:]))]))}


def told_planted(key, steps, tells):
    """The row with one fault, and whether it is red: another level at the end, a wait after his pick, a speaker on at the Start, or 0.9.4 with its own output before the kill."""
    other = list(steps)
    if tells is replugged_rows:
        (was, now), fault = steps[-1], "0.9.4 at 0.37 at the end"
        other[-1] = ((*was[:2], [0.37, *was[2][1:]], *was[3:]), now)
    elif tells is quit_owed_rows:
        (was, now), fault = steps[-1], "ours 0.01 higher at the end"
        other[-1] = (was, (*now[:2], [now[2][0] + 0.01, *now[2][1:]], *now[3:]))
    elif tells is readable_rows:
        gone, fault = max(at for at, (was, _) in enumerate(steps) if was[0].startswith("Unplug(") and was[6]), "another step between his pick and the unplug"
        other.insert(gone, (("Wait(600)", *steps[gone - 1][0][1:]), ("Wait(600)", *steps[gone - 1][1][1:])))
    elif tells is own_output_rows:
        at, fault = next(at for at, (was, _) in enumerate(steps) if was[0] == "Start"), "a speaker on at the Start"
        other[at] = ((*steps[at][0][:5], {IDS[0]}, *steps[at][0][6:]), steps[at][1])
    else:
        at, fault = next(at for at in range(len(steps) - 1, 0, -1) if steps[at][0][0] == "Kill(true)") - 1, "0.9.4 never on the silent output"
        other[at] = ((steps[at][0][0], "}." + IDS[1], *steps[at][0][2:]), steps[at][1])
    with contextlib.redirect_stdout(io.StringIO()):
        return fault, bool(tells(key, other))


def heard_from(side):
    """Each output he hears, whether by the copy or as the computer's own sound, and its level."""
    return ", ".join(f"{id} {'own sound' if side[1].endswith('}.' + id) else 'copy'} {level:.4f}" for id, level in hears(side).items() if level) or "nothing"


def readable_rows(key, steps):
    """Order 226 with its file readable: both versions from the Start before his pick on, and whether they come to where the late
    read leads, 0.9.4 on the silent output and ours on a real one after the unplug; red only where the row isn't what it says."""
    gone = next((at for at in range(len(steps) - 1, 0, -1) if steps[at][0][0].startswith("Unplug(") and steps[at][0][6]), 0)
    pick = gone - 1
    if key[0] in READ_AND_WAITED and steps[pick][0][0] == "Wait(3500)":
        pick -= 1
    if pick < 2 or not steps[pick][0][0].startswith("Default(") or steps[pick - 1][0][0] != "Start" or any(side[6] for side in steps[pick - 2]) or any(
            real[key][at][1] for real in (was_real, now_real) for at in range(len(steps))) or not any(was[0] == "Stop" for was, _ in steps[gone:]):
        return [f"{key}: UNMET, the file isn't readable all along, or Start, his pick, the unplug and a Stop don't follow"]
    for at in range(pick - 1, len(steps)):
        for version, side, real in zip(("0.9.4", "now"), steps[at], (was_real, now_real)):
            one = real[key][at]
            print(f"READABLE {key}, step {at + 1}, {side[0]}, {version}: default {side[1].split('.')[-1]}, engaged {one[6]}, switched {one[4]}, he hears {heard_from(side)}")
    was, now = steps[gone]
    there = "cable" in was[1] and "cable" not in now[1]
    print(f"READABLE {key}: with no late file read, where order 226 parts is {'REACHED' if there else 'NOT REACHED'} at step {gone + 1}")
    return []


def plays_after_a_look(key, steps):
    """The red lines of order 592 with a wait after its Start, unless ours plays the headset by the end of it, no louder than 592 may."""
    at = next((at for at in range(1, len(steps)) if steps[at][0][0] == "Wait(600)" and steps[at - 1][0][0] == "Start"), None)
    if at is None or any(side[6] for side in steps[at - 2]) or not all(side[6] for side in steps[at - 1]):
        return [f"{key}: UNMET, no stream begins right before a wait of 600 ms"]
    for n in range(at - 1, at + 3):
        ms = now_clock[(*key, n)][0] - now_clock[(*key, at - 1)][0]
        for version, side in zip(("0.9.4", "now"), steps[n]):
            print(f"AFTER A LOOK {key}, step {n + 1}, {side[0]}, {version}: {ms} ms after the Start, "
                  f"default {side[1].rsplit('.', 1)[-1]}, plays {side[3]}, he hears {heard_from(side)}")
    now, most = steps[at][1], PLAYS_AFTER_A_LOOK[key[0]]
    if IDS[1] not in now[3] or not now[7].get(IDS[1]):
        return [f"{key}, step {at + 1}: ours still plays no copy on the headset 600 ms after the Start"]
    loud = hears(now)[IDS[1]]
    return [f"{key}, step {at + 1}: the headset's copy at {loud:.4f} a look after the Start, more than {most}"] if loud > most else []


def plays_planted(key, steps):
    at = next(at for at in range(1, len(steps)) if steps[at][0][0] == "Wait(600)" and steps[at - 1][0][0] == "Start")
    now = steps[at][1]
    return {"no copy after the wait": bool(plays_after_a_look(key, with_ours(steps, at, plays=[], gains={}))),
            "the headset's copy 0.01 louder after the wait": bool(plays_after_a_look(key, with_ours(steps, at, gains={**now[7], IDS[1]: (PLAYS_AFTER_A_LOOK[key[0]] + 0.01) / now[2][1]})))}


def on_and_off(steps):
    """The steps of the On, of the Off after it and of the next Start."""
    on = next((at for at, (was, _) in enumerate(steps) if re.match(r'On\(".*headset"', was[0])), None)
    off = next((at for at in range(on or 0, len(steps)) if re.match(r'Off\(".*headset"', steps[at][0][0])), None)
    again = next((at for at in range(off or 0, len(steps)) if steps[at][0][0] == "Start"), None)
    return (on, off, again) if on and off and again else None


AT_THE_NOTICE = "the copy starts as the app hears of the moved default, 0.9.4 on Linux at its next look, no louder than 0.9.4 plays it on Windows"


def at_the_notice(key, steps, at, id):
    """Whether ours plays the copy on the headset between his On and the next look, at most as loud as 0.9.4 in the Windows row."""
    if key[0] not in OFF_AGAIN or key[1] != "true" or id != IDS[1] or not on_and_off(steps):
        return False
    on, off, _ = on_and_off(steps)
    there = old.get((str(int(key[0]) - 100), "false"), ())
    if not on <= at < off or len(there) != len(steps) or now_clock[(*key, at)][1] > now_clock[(*key, on)][0]:
        return False
    return hears(steps[at][1])[id] <= hears(there[at])[id] + 5e-4


def after_the_off(key, steps, n, met):
    """How many ms after the Off version `n`, 0.9.4 or ours, first meets `met`, before the next Start."""
    _, off, again = on_and_off(steps)
    at = next((at for at in range(off, again) if met(steps[at][n])), None)
    return float("inf") if at is None else clock_between(key, off, at)


def back_after(key, steps, n):
    return after_the_off(key, steps, n, lambda side: side[1].endswith("}." + IDS[1]))


def in_ms(ms):
    return "never, in 3000 ms," if ms == float("inf") else f"{ms} ms after the Off"


def off_again(key, steps, twins=None):
    """Prints how old the app's list of outputs and its last look are at the On, and when each version's session ends and the headset is
    the default again after the Off. Red: a level that parts, a volume ours wrote, a louder output,
    a session of ours that runs on past the next look, and the headset back later than on Windows, or than in 0.9.4 there."""
    found, id = on_and_off(steps), IDS[1]
    if not found or any(side[5] or not side[6] or not side[1].endswith("}." + id) for side in steps[found[0] - 1]):
        return [f"{key}: UNMET, no stream runs with no speaker on and the headset as the default before he switches it on and off"]
    on, off, again = found
    twin = (str(int(key[0]) - 100), "false") if key[1] == "true" else key
    twins = twins or (steps if twin == key else list(zip(old.get(twin, ()), new.get(twin, ()))))
    if len(twins) != len(steps) or not on_and_off(twins) or on_and_off(twins) != found:
        return [f"{key}: UNMET, no row {twin} with the same steps"]
    wrong, told = [], None
    for version, ages in (("0.9.4", was_ages), ("now", now_ages)):
        read, looked = ages.get((*key, on - 1), (None, None))
        print(f"OFF AGAIN {key}, {version}: the On comes {read} ms after the list of the outputs was last read, {looked} ms after the last look")
    for at in range(on, len(steps)):
        was, now = steps[at]
        here = "; ".join(f"{version} session {side[6]}, default {side[1].rsplit('.', 1)[-1]}, he hears {heard_from(side)}" for version, side in zip(("0.9.4", "now"), steps[at]))
        if here != told or at in (off, again):
            print(f"OFF AGAIN {key}, step {at + 1}, {was[0]}, {clock_between(key, off, at)} ms from the Off: {here}")
        told = here
        if any(abs(one - two) > 0.002 for one, two in zip(was[2], now[2])):
            wrong.append(f"{key}, step {at + 1}: the levels are 0.9.4 {was[2]}, now {now[2]}")
        if put := [*now_memo.get((*key, at), ([],))[0], *(one for _, puts, _ in now_leaves.get((key[0], at), ()) for one in puts)]:
            wrong.append(f"{key}, step {at + 1}: ours wrote {put}")
        for one, level in hears(now).items():
            most = hears(was).get(one, 0.0)
            if at < off:
                # The copy starts at the system's notice, in 0.9.4 on Linux at its next look.
                most = max(most, hears(twins[at][0]).get(one, 0.0))
            elif one == id and not was[6] and not now[6] and "cable" in was[1] and not now[3]:
                most = was[2][1]
            if level > most + 5e-4:
                wrong.append(f"{key}, step {at + 1}: louder than 0.9.4, the {one} at {level:.4f}, not at most {most:.4f}")
    over = [after_the_off(key, steps, n, lambda side: not side[6]) for n in (0, 1)]
    look = next((at for at in range(off + 1, again) if now_clock[(*key, at)][1] > now_clock[(*key, off)][0]), again)
    print(f"OFF AGAIN {key}: the session ends in 0.9.4 {in_ms(over[0])} now {in_ms(over[1])} the next look {clock_between(key, off, look)} ms after it")
    if over[1] > clock_between(key, off, look):
        wrong.append(f"{key}, step {off + 1}: RUNS ON, ours ends {in_ms(over[1])} not by the look {clock_between(key, off, look)} ms after it")
    if key[1] == "false" and over[0] == float("inf"):
        wrong.append(f"{key}, step {off + 1}: UNMET, 0.9.4 runs on on Windows")
    back = [back_after(key, steps, n) for n in (0, 1)]
    there = back_after(twin, twins, 1 if key[1] == "true" else 0)
    print(f"OFF AGAIN {key}: the headset is the default again in 0.9.4 {in_ms(back[0])} now {in_ms(back[1])} "
          f"{'ours on Windows' if key[1] == 'true' else '0.9.4 on Windows'} {in_ms(there)}")
    if back[1] > there:
        wrong.append(f"{key}, step {off + 1}: BACK LATER, the headset is the default again {in_ms(back[1])} "
                     f"{'ours on Windows' if key[1] == 'true' else '0.9.4'} {in_ms(there)}")
    return wrong


def off_again_planted(key, steps):
    on, off, again = on_and_off(steps)
    now = steps[off][1]
    with ours_wrote(key, off, 1, now[2][1]):
        wrote = bool(off_again(key, steps))
    runs = steps
    for at in range(off, again):
        runs = with_ours(runs, at, runs=True)
    twin, twins = key, steps
    if key[1] == "true":
        twin = (str(int(key[0]) - 100), "false")
        twins = list(zip(old[twin], new[twin]))
    there, later, back = back_after(twin, twins, 1 if key[1] == "true" else 0), steps, steps[on - 1][1][1]
    for at in range(off, again):
        ms = clock_between(key, off, at)
        later = with_ours(later, at, default=steps[on][1][1] if ms < there + 100 else back)
    faults = {"the headset 0.01 higher in ours": bool(off_again(key, with_ours(steps, off, levels=up_by(now, 1)))),
              "a level ours wrote": wrote,
              "a copy of ours on the desk": any("louder" in line for line in off_again(key, with_ours(steps, off, plays=[IDS[2]], gains={IDS[2]: 0.01}))),
              "a session that runs on in ours": any("RUNS ON" in line for line in off_again(key, runs))}
    if there != float("inf"):
        faults["the headset back 100 ms later than on Windows"] = any("BACK LATER" in line for line in off_again(key, later))
    return faults


def ends_at_the_off_planted(key, steps, at):
    """Whether the cause covers no louder output there, no other order, and no step after a Start."""
    louder = with_ours(steps, at, plays=[IDS[1]], gains={IDS[1]: 1.5})
    started = [*steps[:at], tuple(("Start", *side[1:]) for side in steps[at]), *steps[at + 1:]]
    return {"a louder output": not ends_at_the_off(key, louder, at),
            "another order": not ends_at_the_off(("350", key[1]), steps, at),
            "a Start since": not ends_at_the_off(key, started, at)}


def ages_at(path):
    """After each step of these rows, how many ms ago the app read the list of the outputs and looked."""
    with open(path, encoding="utf-8", errors="replace") as log:
        lines = [re.match(r"LIST \S+ (\d+) (\w+) (\d+) read (\d+) ms ago, looked (\d+) ms ago", line) for line in log]
    return {(got[1], got[2], int(got[3])): (int(got[4]), int(got[5])) for got in lines if got}


def told_apart(key, steps):
    """Who plays, the default, the switch and the speakers' level from the step the file is read in, in both versions;
    what he hears around the unplug and after the last Stop; and the red lines of a row without either."""
    read = next((at for at in range(1, len(steps)) if steps[at][0][0] == "ReadFile" and now_real[key][at - 1][1] and not now_real[key][at][1]), None)
    if read is None:
        return [f"{key}: UNMET, the file is never read late"]
    for at in range(read, len(steps)):
        for version, side, real in zip(("0.9.4", "now"), steps[at], (was_real, now_real)):
            one = real[key][at]
            print(f"LOOKS {key}, step {at + 1}, {side[0]}, {version}: {sound(side)}, default {side[1].split('.')[-1]}, engaged {one[6]}, switched {one[4]}, "
                  f"holds {one[5]}, speakers at {side[2][0]} heard {hears(side).get(IDS[0], 0.0):.4f}")
    gone = next((at for at in range(read, len(steps)) if steps[at][0][0].startswith("Unplug(") and steps[at][0][6]), None)
    stop = next((at for at in range(len(steps) - 1, read, -1) if steps[at][0][0] == "Stop" and steps[at - 1][0][6]), None)
    for n, version in enumerate(("0.9.4", "now")):
        if gone:
            print(f"HE HEARS {key}, {version}, around step {gone + 1}, {steps[gone][n][0]}: before {heard_from(steps[gone - 1][n])} | after {heard_from(steps[gone][n])}")
        if stop:
            print(f"HE HEARS {key}, {version}, after step {stop + 1}, Stop: {heard_from(steps[stop][n])}; at the end {heard_from(steps[-1][n])}")
    if gone is None or stop is None and key[0] != "226":
        return [f"{key}: UNMET, no output is unplugged while it plays, or no Stop ends it"]
    return []


def replug_planted(key, steps, at, i):
    """Each fault of a level given back after a replug, and whether its step is left without a name."""
    left, back, _ = replug_of(key, steps, at, i)
    paid = next(j for j in range(back, at + 1) if puts_there(now_memo, key, j, i))
    id, memo = IDS[i], now_memo[(*key, paid)]

    def left_red(change, puts=None, since=paid, last=at):
        other = [pair if j < since else (pair[0], change(j, pair[1])) for j, pair in enumerate(steps[: at + 1])]
        now_memo[(*key, paid)] = (memo[0] if puts is None else puts, *memo[1:])
        try:
            return replugged(key, other, last, i) is None
        finally:
            now_memo[(*key, paid)] = memo

    def at_level(side, to, act=None):
        return (act or side[0], side[1], [to if one == i else old for one, old in enumerate(side[2])], *side[3:])

    above = steps[paid][1][2][i] + 0.01
    his = f"DeviceLevel({i}, 0.11, true)"
    faults = {
        "0.01 above the found level": left_red(lambda j, side: at_level(side, above), [(id, above)]),
        "written while a stream runs": left_red(lambda j, side: (*side[:6], True, side[7]) if j == paid else side),
        "written while the copy plays there": left_red(lambda j, side: (*side[:3], [*side[3], id], *side[4:]) if j == paid else side),
        "written over his level, set there since with no stream": left_red(lambda j, side: (his, *side[1:6], False, side[7]) if j == back else side, since=back),
        "his level after it not held": left_red(lambda j, side: (his, *side[1:]) if j == at else side),
        "written twice": left_red(lambda j, side: side, [(id, above - 0.01)] * 2),
    }
    if paid > back + 1:
        faults["written in the stream before that Stop"] = left_red(lambda j, side: (*side[:6], True, side[7]), since=back)
    return faults


def paid_later(key, steps, at, i):
    """The name of a found level that ours alone wrote after the stream, once, where 0.9.4 had written the same one before."""
    level = steps[at][1][2][i]
    wrote = [next((to for id, to in reversed(now_memo.get((*key, j), ([],))[0]) if id == IDS[i]), None) for j in range(at + 1)]
    paid = max((j for j, to in enumerate(wrote) if to is not None), default=None)
    if not paid or abs(wrote[paid] - level) > 1e-6 or steps[paid][1][6] or any(steps[j][1][2][i] != level for j in range(paid, at + 1)):
        return None
    if abs(now_memo.get((*key, paid - 1), ([], {}, {}))[1].get(IDS[i], -1.0) - level) > 1e-6:
        return None
    for j in range(paid + 1, len(steps)):
        act = his_act(steps[j], 1, i)
        if act is not None and abs(steps[j][1][2][i] - act) > 0.002:
            return None
    begun = max((j for j in range(1, paid) if steps[j][1][6] and not steps[j - 1][1][6]), default=0)
    for j in range(paid - 1, begun, -1):
        if any(id == IDS[i] and abs(to - level) <= 1e-6 for id, to in was_memo.get((*key, j), ([],))[0]):
            if IDS[i] in was_memo[(*key, j)][1]:
                return None
            return PAID_EARLY if steps[j][0][2][i] >= 0 and steps[j][0][6] else None
    return None


def mute_planted(key, steps, row):
    """Whether his Mute in such a row turns red each of its steps the mute stands at: pressed at its start, and again at
    the first step left once an act of his in the order has undone it."""
    _, named = row
    before, left = {one: set(at) for one, at in BOUNDED.items()}, set(named)
    while left:
        press = min(left)
        other = [((("Mute", *was[1:]), ("Mute", *now[1:])) if at == press else (was, now)) for at, (was, now) in enumerate(steps, 1)]
        silent = [one[1] for one in masters(other, now_chose.get(key, {}))]
        stands = {at for at in left if all(silent[press - 1 : at])}
        said = " ".join(said for hole, _, said in louder_steps(key, other) if hole != "END")
        BOUNDED.clear()
        BOUNDED.update(before)
        if not stands or not all(f", step {at}, " in said for at in stands):
            return False
        left -= stands
    return True


def key_elsewhere(key, steps, row):
    """Whether a row that rests on his volume key is red once another output was the default in ours as he pressed it; None if it rests on none."""
    (_, _, id), named = row
    i, before = IDS.index(id), {one: set(at) for one, at in BOUNDED.items()}
    his = {at: set_last(steps[:at], 1).get(i) for at in named}
    keyed = {at for at, one in his.items() if one and one[2] and steps[at - 1][0][2][i] != steps[at - 1][1][2][i]}
    if not keyed:
        return None
    pressed = {his[at][1] for at in keyed}
    other = [(was, (now[0], "cable", *now[2:])) if at in pressed else (was, now) for at, (was, now) in enumerate(steps, 1)]
    said = " ".join(said for hole, _, said in louder_steps(key, other) if hole != "END")
    BOUNDED.clear()
    BOUNDED.update(before)
    return all(f", step {at}, " in said for at in keyed - pressed)


def bound(key, steps, at, id):
    """The name of a louder step whose level it holds to, or None."""
    (was, now), i = steps[at], IDS.index(id)
    if key not in now_real or key not in was_real:
        return None
    if at_the_notice(key, steps, at, id):
        return AT_THE_NOTICE
    mute = muted(steps, now_chose.get(key, {})).get(at, (None,))[0]
    if mute and id in was[7] and not now[1].endswith("}." + id):
        return mute
    if id in was[7] and id in now[7] and now[7][id] <= was[7][id] + 1e-5 and not now[1].endswith("}." + id):
        his = set_last(steps[: at + 1], 1).get(i)
        return HIS_KEY if his and his[2] and abs(now[2][i] - his[0]) <= 0.002 and was[1] != steps[his[1] - 1][1][1] else None
    if copy_at_his(key, steps, at, id):
        if id in was[3]:
            joined = any(re.match(rf'(Join|New)Zone\(.*\b{id}"', one[0]) for one, _ in steps[: at + 1])
            return ROW_JOINED if joined and now[7][id] <= ROW else None
        for begins, name in ("Default(", COPY_SOONER), ("On(", COPY_WAITS):
            act = max((j for j in range(1, at + 1) if steps[j][0][0].startswith(begins)), default=None)
            if act is None or was[1] != now[1] or any(one[0].startswith("Wait(") for one, _ in steps[act : at + 1]):
                continue
            own = next((steps[j][0][1] for j in range(act - 1, -1, -1) if "cable" not in steps[j][0][1]), "")
            if all(any(on.endswith("}." + id) for on in side[5]) for side in (was, now)) and own.endswith("}." + id):
                return name
        played = max((j for j in range(at) if id in steps[j][0][3]), default=None)
        waits = played is not None and was_real[key][at][7] and not any(one[0].startswith("Wait(") for one, _ in steps[played + 1 : at + 1])
        return FADE_RUNS if waits and was[1] == now[1] else None
    alone = now[1].endswith("}." + id) and abs(hears(now)[id] - now[2][i]) <= 1e-5
    if alone and was[1] == now[1] and was[2][i] != now[2][i] and (later := replugged(key, steps, at, i) or paid_later(key, steps, at, i)):
        return later
    if not own_at_his(key, steps, at, id):
        return None
    if "cable" in was[1] and not was[6] and not now[6]:
        stuck = at
        while stuck and "cable" in steps[stuck - 1][0][1]:
            stuck -= 1
        held = any(steps[j][0][0] in ("Quit(true)", "Kill(true)") and was_real[key][j][1] for j in range(stuck, at + 1))
        if held:
            return SILENT_SINCE
    if name := silent_there(key, steps, at, id):
        return name
    if was[1] != now[1] and hears(was) and linux_picks(key, steps, at)[0]:
        return LINUX_PICKS
    return AT_HIS_LAST if was[1] == now[1] and was[2][i] != now[2][i] else None


def louder_is_red(key, steps, row):
    """Whether ours 0.01 louder at a bounded row's steps is red at each of them."""
    (_, _, id), named = row
    i, before = IDS.index(id), {one: set(at) for one, at in BOUNDED.items()}
    other = []
    for at, (was, now) in enumerate(steps, 1):
        if at in named and id in now[7]:
            now = (*now[:7], {**now[7], id: now[7][id] + 0.01})
        elif at in named:
            now = (*now[:2], [level + 0.01 * (one == i) for one, level in enumerate(now[2])], *now[3:])
        other.append((was, now))
    said = " ".join(said for hole, _, said in louder_steps(key, other) if hole != "END")
    BOUNDED.clear()
    BOUNDED.update(before)
    return all(f", step {at}, " in said for at in named)


ONE_LOOK_EARLY = "ours starts the copy at most one look sooner than 0.9.4, at the level 0.9.4 reaches at its own start"


def one_look_early(key, steps, at, id):
    """Whether the copy ours plays there, and 0.9.4 doesn't yet, is the one 0.9.4 starts at the same level within a look; and why not.
    None where no copy of ours is ahead."""
    if id not in steps[at][1][3] or id in steps[at][0][3]:
        return None
    begun = at
    while begun and id in steps[begun - 1][1][3] and id not in steps[begun - 1][0][3]:
        begun -= 1
    if begun and id in steps[begun - 1][0][3]:
        return False, "0.9.4 has stopped it there"
    starts = next((n for n in range(at + 1, len(steps)) if id in steps[n][0][3]), None)
    if starts is None or not all(side[6] for pair in steps[begun : starts + 1] for side in pair):
        return False, "0.9.4 never starts it in that stream"
    if any(was[1] != now[1] or id not in now[3] for was, now in steps[begun:starts]):
        return False, "the default is another output meanwhile, or ours stops it"
    first, last = (now_clock.get((*key, n), (None,))[0] for n in (begun, starts))
    if first is None or last is None:
        return False, "the steps have no clock"
    his, ours = hears(steps[starts][0])[id], [hears(now)[id] for _, now in steps[begun:starts]]
    said = f"from step {begun + 1}, {last - first} ms before 0.9.4, at {max(ours):.4f}, and 0.9.4 starts at {his:.4f}"
    if last - first > 500:
        return False, f"more than one look: {said}"
    i, there = IDS.index(id), steps[starts][0]
    if any(abs(level - his) > 5e-4 for level in ours) or any(
            abs(now[2][i] - there[2][i]) > 0.002 or abs(now[7][id] - there[7][id]) > 1e-3 for _, now in steps[begun:starts]):
        return False, f"another level: {said}"
    return True, said


def one_look_planted(key, steps, at, id):
    """Each fault of such a start, and whether its step is left without the name."""
    i, clock = IDS.index(id), now_clock[(*key, at)]

    def left_red(other):
        return not one_look_early(key, other, at, id)[0]

    def ours(change):
        return [(was, change(now)) if n == at else (was, now) for n, (was, now) in enumerate(steps)]

    faults = {
        "its output 0.01 higher": left_red(ours(lambda now: (*now[:2], [level + 0.01 * (one == i) for one, level in enumerate(now[2])], *now[3:]))),
        "its gain 0.01 higher": left_red(ours(lambda now: (*now[:7], {**now[7], id: now[7][id] + 0.01}))),
        "no start in 0.9.4": left_red([((*was[:3], [one for one in was[3] if one != id], *was[4:]), now) for was, now in steps]),
    }
    now_clock[(*key, at)] = (clock[0] - 501, *clock[1:])
    begun = at == 0 or id not in steps[at - 1][1][3]
    if begun:
        faults["501 ms more"] = left_red(steps)
    now_clock[(*key, at)] = clock
    return faults


ONE_LOOK_LATE = "a copy 0.9.4 starts waits at most one look in ours, and in that gap nothing is louder than in 0.9.4"


def one_look_late(key, steps, at, id):
    """Whether the copy 0.9.4 alone plays there starts in ours within a look and no louder, or is unplugged or picked as
    the computer's output before that look; and why not."""
    def ahead(n):
        return id in steps[n][0][3] and id not in steps[n][1][3]

    i, begun = IDS.index(id), at
    while begun and ahead(begun - 1):
        begun -= 1
    if not ahead(at) or begun and (id in steps[begun - 1][0][3] or id in steps[begun - 1][1][3]):
        return False, "0.9.4 doesn't start it there"
    own = lambda n: any(steps[j][0][0].startswith("Default(") and all(side[1].endswith("}." + id) for side in steps[j]) for j in range(begun + 1, n + 1))
    end = next((n for n in range(begun + 1, len(steps)) if not ahead(n) or own(n)), None)
    if end is None or clock_between(key, begun, end) > 500:
        return False, "more than one look"
    for n in range(begun, end):
        was, now = (hears(side) for side in steps[n])
        if any(level > was.get(one, 0.0) + 5e-4 for one, level in now.items()):
            return False, "something is louder in ours in the gap"
    was, now = steps[end]
    if id in now[3]:
        if hears(now)[id] > hears(was).get(id, 0.0) + 5e-4:
            return False, "ours starts it louder than 0.9.4 plays it at that moment"
        how = f"ours starts it at {hears(now)[id]:.4f}, 0.9.4 plays it at {hears(was)[id]:.4f}"
    elif was[2][i] < 0 and now[2][i] < 0:
        how = "it is unplugged before ours' next look"
    elif own(end):
        how = "he picks it as the computer's output before ours' next look"
    else:
        return False, "ours never starts it"
    return True, f"{id} from step {begun + 1} to {end + 1}, {clock_between(key, begun, end)} ms, {how}"


def one_look_late_planted(key, steps, at, id):
    """Each fault of such a wait, and whether its step is left without the name."""
    i, was = IDS.index(id), steps[at][0]

    def left_red(change):
        return not one_look_late(key, [(one, change(two)) if n == at else (one, two) for n, (one, two) in enumerate(steps)], at, id)[0]

    def louder(two):
        return (*two[:2], [1.0 if one == i else level for one, level in enumerate(two[2])], *two[3:7], {**two[7], id: hears(was)[id] + 0.01})

    faults = {"ours 0.01 louder there in the gap": left_red(louder)}
    # Two looks: the gap began that much sooner by the clock.
    begun = at
    while begun and id in steps[begun - 1][0][3] and id not in steps[begun - 1][1][3]:
        begun -= 1
    clock = now_clock[(*key, begun)]
    now_clock[(*key, begun)] = (clock[0] - 1000, *clock[1:])
    faults["two looks"] = left_red(lambda two: two)
    now_clock[(*key, begun)] = clock
    return faults


def own_at_his_key(key, steps, at):
    """Whether ours plays the computer's own sound at his last volume key there, and wrote nothing to that output since,
    where 0.9.4 plays its copy no quieter on the silent output a kill or quit left it on with the settings file unread."""
    was, now = steps[at]
    alone = set(was[3]) - set(now[3])
    if len(alone) != 1 or not set(now[3]) < set(was[3]) or "cable" not in was[1]:
        return False
    id, = alone
    i, stuck = IDS.index(id), at
    while stuck and "cable" in steps[stuck - 1][0][1]:
        stuck -= 1
    held = any(steps[j][0][0] in ("Quit(true)", "Kill(true)") and was_real[key][j][1] for j in range(stuck, at + 1))
    his = set_last(steps[: at + 1], 1).get(i)
    if not held or not now[1].endswith("}." + id) or not his or not his[2] or abs(now[2][i] - his[0]) > 0.002:
        return False
    return not any(puts_there(now_memo, key, j, i) for j in range(his[1], at + 1)) and hears(now)[id] <= hears(was)[id] + 5e-4


def own_at_his_key_planted(key, steps, at):
    """Each fault of such a level, and whether its step is left without the name."""
    was, now = steps[at]
    id, = set(was[3]) - set(now[3])
    i, memo = IDS.index(id), now_memo.get((*key, at), ([], {}, {}))
    other = [*steps[:at], (was, (*now[:2], [level + 0.01 * (one == i) for one, level in enumerate(now[2])], *now[3:]))]
    faults = {"ours 0.01 higher": not own_at_his_key(key, other, at)}
    now_memo[(*key, at)] = ([*memo[0], (id, now[2][i])], *memo[1:])
    faults["a level ours wrote there"] = not own_at_his_key(key, steps, at)
    now_memo[(*key, at)] = memo
    return faults


def louder_steps(key, steps):
    """Every step where an output is louder than in 0.9.4, streaming or not, by the hole it would have slipped through;
    a name covers its own steps up to its level and length, and nothing else of its order."""
    found, parted, spent, name = [], False, 0, EARNED.get(key)
    for at, (was, now) in enumerate(steps, 1):
        his = {i: one[0] for i, one in set_last(steps[:at], 1).items()}
        ms = int(was[0][5:-1]) if was[0].startswith("Wait(") else 0
        one, two = hears(was), hears(now)
        over = [id for id in two if two[id] > one.get(id, 0.0) + 5e-4]
        for id in over:
            i = IDS.index(id)
            said = f"{id} {two[id]:.4f}, 0.9.4 {one.get(id, 0.0):.4f}, reads {now[2][i]} and {was[2][i]}, his {his.get(i, 'never set')}, {ms} ms"
            if name and name[0] <= at <= name[1] and name[2] == id:
                spent += ms
                if two[id] <= name[3] + 5e-4 and spent <= name[4]:
                    print(f"EARNED {key}, step {at}, {was[0]}: {said}: {name[5]}")
                    continue
                hole = "OVER"
            elif not name and carries(key, steps, at - 1, id):
                continue
            elif not name and (why := bound(key, steps, at - 1, id) or ((one_look_early(key, steps, at - 1, id) or (False,))[0] and ONE_LOOK_EARLY)):
                BOUNDED[key, why, id].add(at)
                continue
            else:
                hole = "OUTSIDE" if name else "NO STREAM" if not was[6] and not now[6] else "LATER" if parted else "FIRST"
            found.append((hole, two[id] - one.get(id, 0.0), f"{key}, step {at}, {was[0]}: {said}"))
        parted |= was[1:4] != now[1:4] or bool(over) or any(abs(one.get(id, 0.0) - two.get(id, 0.0)) > 5e-4 for id in one.keys() | two.keys())
    kept, last = ends_at_his(steps), set_last(steps, 1)
    for i, (one, two) in enumerate(zip(steps[-1][0][2], steps[-1][1][2])):
        if two > one + 0.002 and i not in kept and replugged(key, steps, len(steps) - 1, i) != PAID_GONE:
            found.append(("END", two - one, f"{key}: the {IDS[i]} ends at {two}, 0.9.4 at {one}, his {last.get(i, ('never set',))[0]}"))
    return found


# One fault for each hole: the order, its step as the log counts it, the output, how much louder, and the name the judge has of that order.
PLANTS = {
    "NO STREAM": (("249", "true"), 6, "headset", 0.0015, None),
    "MISSING": (("6", "true"), 32, None, None, None),
    "LATER": (("6", "true"), 25, "desk", 0.05, None),
    "OUTSIDE": (("6", "true"), 25, "desk", 0.05, (20, 25, "desk", 0.1038, 0, "planted")),
    "OVER": (("6", "true"), 25, "desk", 0.05, (20, 29, "desk", 0.1038, 7500, "planted")),
}
JUDGE_BEFORE = "3a8538fcf64c959e3c6ed1a9de690d53eaafb24f"


def planted_line(line, hole):
    """The line as the fault leaves it: a copy or the computer's own sound louder, or no line."""
    key, step, id, more, _ = PLANTS[hole]
    if hole == "MISSING":
        got = REAL.match(line)
        return None if got and (got[1], got[2]) == key and int(got[3]) == step else line
    if not line.startswith("SAME ") or line.split(" ", 5)[2:5] != [*key, str(step)]:
        return line
    got = ORDER.match(line)
    if hole == "NO STREAM":
        levels = [float(level) + more * (one == id) for one, level in zip(IDS, got[4].split(", "))]
        return line[:got.start(4)] + ", ".join(f"{level:g}" for level in levels) + line[got.end(4):]
    gains = re.sub(rf'(\.{id}", )([-\d.e]+)', lambda gain: f"{gain[1]}{float(gain[2]) + more}", got[8])
    return line[:got.start(8)] + gains + line[got.end(8):]


def judge_planted(was, now):
    """Each fault put into ours: the judge before this one stays green on the log, this one turns red at the fault and for its hole."""
    wrong, folder = 0, os.path.dirname(now)
    before, log = os.path.join(folder, "judge_before.py"), os.path.join(folder, "planted.txt")
    subprocess.run(["git", "fetch", "-q", "--depth", "1", "origin", JUDGE_BEFORE], check=True)
    with open(before, "wb") as script:
        script.write(subprocess.run(["git", "show", f"{JUDGE_BEFORE}:.github/same_ends.py"], check=True, capture_output=True).stdout)
    with open(now, encoding="utf-8", errors="replace") as ours:
        lines = ours.readlines()
    for hole, (key, step, *_) in PLANTS.items():
        left = [planted_line(line, hole) for line in lines]
        with open(log, "w", encoding="utf-8") as planted:
            planted.writelines(line for line in left if line is not None)
        old = subprocess.run([sys.executable, before, was, log], capture_output=True, text=True)
        new = subprocess.run([sys.executable, __file__, was, log], capture_output=True, text=True, env={**os.environ, "AUDIOSYNC_PLANT": hole})
        said = [line for line in new.stdout.splitlines() if line.startswith(f"RED {hole} {key}, step {step + 1},")]
        right = left != lines and old.returncode == 0 and new.returncode == 1 and said
        wrong += not right
        print(f"PLANTED {hole} in {key}, step {step + 1}: the judge before {'red' if old.returncode else 'green'}, this one {'red' if said else 'green there'}")
        print("\n".join(["  before: " + line for line in old.stdout.splitlines() if line.startswith("ENDS ")] + ["  now:    " + line for line in said + [line for line in new.stdout.splitlines() if line.startswith("HOLES ")]]))
    print(f"PLANTS {len(PLANTS)}, {wrong} not as wanted")
    return wrong


def judge_heard(key, steps, causes):
    """Each output louder than in 0.9.4 and than his level by what is heard, and each silence of ours alone."""
    mine, his = now_real[key], masters(steps, now_chose.get(key, {}))
    found = []
    for at, (was, now) in enumerate(steps):
        if not was[6] and not now[6]:
            continue
        one, two = hears(was), hears(now)
        if (was[1], was[3]) != (now[1], now[3]):
            for id in two.keys() & one.keys():
                row, zone = mine[at][2].get(id, (60.0, 100.0))
                level = now[2][IDS.index(id)] * (mine[at][0] * row * zone / 1e6) ** 3
                if two[id] > one[id] + 5e-4 and two[id] > level + 5e-4:
                    cause, allowed = why_heard(key, steps, at, id, causes)
                    found.append((at, "louder", cause, allowed))
                    print(f"HEARD {key}, step {at + 1}, {was[0]}: {id} 0.9.4 {one[id]:.4f}, now {two[id]:.4f}, his level "
                          f"{level:.4f}, Master {mine[at][0]:g}, unread {mine[at][1]}: {cause}")
        if was[6] and now[6] and not sum(two.values()) and sum(one.values()) > 5e-4 and not his[at][1] and not mine[at][3]:
            met = met_again(steps, at, lambda a, b: sum(hears(b).values()) > 0)
            cause, allowed = why_silent(key, steps, at, met, causes)
            found.append((at, "silent", cause, allowed))
            print(f"SILENT {key}, step {at + 1}, {was[0]}: 0.9.4 {one} on {was[1]}, now {two} on {now[1]}, {sorted(now[3])}, "
                  f"Master {mine[at][0]:g}: {cause}")
    return found


def after_an_unread_launch(key, steps):
    """After a launch on the silent output with the file unread: his speaker stays the default at each Stop and quit
    before it reads, and the first start after it reads is as in 0.9.4."""
    wrong, starts, waits_for_a_start = [], 0, False
    for at in range(1, len(steps)):
        was, now = steps[at]
        unread = now_real[key][at][1]
        if was[0] in ("Quit(true)", "Kill(true)") and unread and "cable" in steps[at - 1][0][1]:
            waits_for_a_start = True
        before = steps[at - 1][1]
        # A kill undoes nothing, and with no output left the silent one is all there is.
        ended = before[6] and not now[6] and not was[0].startswith("Kill")
        # A quit gives it back at once, a Stop by the look after its fade.
        later = at if was[0].startswith("Quit") else next(
            (j for j in range(at, len(steps)) if steps[j][0][0].startswith(("Wait", "Quit", "Kill")) or steps[j][1][6]), None)
        looked = later is not None and (later == at or steps[later][0][0].startswith("Wait") and not steps[later][1][6])
        back = steps[later][1] if looked else now
        if ended and looked and now_real[key][at - 1][1] and "cable" not in before[1] and "cable" in back[1] and max(back[2]) >= 0:
            wrong.append(f"{key}, step {at + 1}, {was[0]}: his speaker isn't the default after the end")
        if waits_for_a_start and not unread and was[5] and now[5] and was[6] and now[6] and not before[6]:
            starts, waits_for_a_start = starts + 1, False
            if not met_again(steps, at - 1, lambda a, b: a[6] and b[6] and (a[1], a[3]) == (b[1], b[3])):
                wrong.append(f"{key}, step {at + 1}, {was[0]}: the start after the file read isn't as in 0.9.4")
    return wrong, starts


WINDOW = re.compile(r"WINDOW \S+ ((\w+), network (\w+), fade (\d+), picked (\d+) ms before, next look (\d+) ms after, "
                    r"gap (\d+)(?:, the default just looked at)?, (\w+)) \| (.*) \| (.*) \| ends on (\w+) at ([\d.]+)$")


def windows(path):
    with open(path, encoding="utf-8", errors="replace") as log:
        return {scene[1]: scene for line in log if (scene := WINDOW.search(line.rstrip()))}


UNPICKED = re.compile(r"WINDOW \S+ ((\w+), network (\w+), fade (\d+), no pick, next look (\d+) ms after, "
                      r"gap (\d+)(?:, the default just looked at)?, (\w+)) \| (.*) \| (.*) \| ends on (\w+) at ([\d.]+)$")


def unpicked(path):
    with open(path, encoding="utf-8", errors="replace") as log:
        return {scene[1]: scene for line in log if (scene := UNPICKED.search(line.rstrip()))}


def nothing_heard(scene):
    return int(re.search(r"nothing heard for (\d+) ms", scene[0])[1])


def judge_unpicked(was, now, was_picked, now_picked):
    """How long the computer's outputs are silent over a source change with no pick at all, beside the same change after a pick."""
    red, gaps, apart = [], collections.Counter(), collections.Counter()
    for name, two in now.items():
        if name not in was:
            red.append(f"{name}: not played in 0.9.4")
            continue
        old, new = nothing_heard(was[name]), nothing_heard(two)
        gaps[two[2], two[7], two[3], f"fade {two[4]}", old, new] += 1
        red += held_to(name, was[name][9], two[9], sooner_at(name, HIS, (was[name][11], two[11])))
        if new and not old:
            red.append(f"{name}: nothing heard for {new} ms, 0.9.4 without a gap")
        if (was[name][10], was[name][11]) != (two[10], two[11]):
            red.append(f"{name}: ends on {two[10]} at {two[11]}, 0.9.4 on {was[name][10]} at {was[name][11]}")
    for name, two in now_picked.items():
        alone = now.get(re.sub(r"picked \d+ ms before", "no pick", name))
        if alone is None or name not in was_picked:
            continue
        mine, old, new = nothing_heard(alone), nothing_heard(was_picked[name]), nothing_heard(two)
        # Where 0.9.4 had not looked at his pick yet, the same change with a pick it has long seen is the measure.
        old_picks = [was_picked.get(re.sub(r"picked \d+ ms before", f"picked {ms} ms before", name)) for ms in (3000, OLD_PICK)]
        unseen = two[2] in ("ThereAndBack", "AppPickedQuits") and looked(was_picked[name]) == "no" and all(old_picks)
        seen = min(map(nothing_heard, old_picks)) if unseen else 0
        what = [f"{seen} ms with a pick it has long seen"] if new > max(old, seen) else []
        apart[two[2], two[8], "as long as in 0.9.4" if new == old else "shorter" if new < old else f"{new} ms, 0.9.4 {old} ms, {seen} ms with an old pick"] += 1
        if what:
            red.append(f"{name}: nothing heard for {new} ms, 0.9.4 {old}: {' and '.join(what)}")
    for (road, system, network, fade, old, new), count in sorted(gaps.items()):
        print(f"NO PICK {count} {road}, {system}, network {network}, {fade}: nothing heard for {old} ms in 0.9.4, {new} ms now")
    for (road, system, what), count in sorted(apart.items()):
        print(f"WITH A PICK {count} {road}, {system}: our gap {what}")
    for line in red:
        print(f"RED {line}")
    return not_compared(was, now) or bool(red)


def loudest(spans):
    """How loud each 100 ms are."""
    bins = []
    for start, end, sum in re.findall(r"(\d+)-(\d+) ms ([\d.]+)", spans):
        bins += [float(sum)] * ((int(end) - int(start)) // 100)
    return bins


PICK_SEEN = ("ours sees his pick at once and plays on at his level; 0.9.4 had not looked since, ends its copy at the change only "
             "and leaves the computer on his pick, and once it has looked both end the same")
BOTH_ONCE = ("a source change before 0.9.4 looked: it plays the computer's own sound and the copy from his pick to the change, "
             "ours for a moment at the pick and half a second at most after the change")
OLD_COPY = ("a source change before 0.9.4 looked at his pick: its copy still plays there, so its new session waits for that fade; ours plays what 0.9.4 "
            "does once it has seen the pick, own sound and copy for 500 ms at most")
OLD_PICK = 5000


def rows_of(spans):
    """How loud each 100 ms are, and what is heard."""
    rows = []
    for start, end, sum, what in re.findall(r"(\d+)-(\d+) ms (-?[\d.]+) ([^;]*)", spans):
        # An output that is gone reads below 0: nothing is heard there.
        rows += [(max(float(sum), 0.0), what.strip())] * ((int(end) - int(start)) // 100)
    return rows


def longest(flags):
    """The longest stretch of these 100 ms, in ms."""
    most = run = 0
    for flag in flags:
        run = run + 1 if flag else 0
        most = max(most, run)
    return most * 100


def beside_the_copy(scene):
    """How long the computer's own sound and the copy were both on the headset at most."""
    if both := re.search(r"both for (\d+) ms", scene[9]):
        return int(both[1])
    return longest("own sound on headset" in what and "copy on headset" in what for _, what in rows_of(scene[10]))


def looked(scene):
    """How often this version looked at the default since his pick."""
    got = re.search(r"looked at (\d+) times since his pick", scene[9])
    return f"{'yes' if int(got[1]) else 'no'}" if got else "not printed"


def why_ends_apart(one, two):
    """Why the default ends elsewhere than in 0.9.4, by what each version had at the end of the stream."""
    copies = tuple(re.search(r"copy (true|false),", scene[9])[1] == "true" for scene in (one, two))
    road, fade, picked, look, gap = two[2], *(int(two[at]) for at in (4, 5, 6, 7))
    looks = [re.search(r"fades at the first look (\d+), (\d+) of them a stream's", scene[9]) for scene in (one, two)]
    if road in ("ThereAndBack", "AppPickedQuits") and (one[11], two[11]) == ("headset", "cable"):
        ends_at_his = abs(float(two[12]) - HIS) < 0.002
        return PICK_SEEN if copies == (True, False) and looked(one) == "no" and ends_at_his else None
    return None


def judge_source_change(one, two, counts, stretches, alone):
    """Ours stands at own sound and copy longer than 0.9.4 only with his pick inside one fade before, half a second at most."""
    name, system, fade, picked, gap = two[1], two[8], int(two[4]), int(two[5]), int(two[7])
    was, now = (beside_the_copy(scene) for scene in (one, two))
    stretches[system] = max(stretches.get(system, (0, 0))[0], was), max(stretches.get(system, (0, 0))[1], now)
    red = []
    # The rig's clock goes by 10 ms.
    if now > 510:
        red.append(f"{name}: {now} ms at own sound and copy, over half a second")
    if now > was:
        copies = [re.search(r"copy (true|false),", scene[9])[1] for scene in (one, two)]
        before = "own sound on headset and copy on headset" in one[9]
        alone.append((picked, fade))
        print(f"SOURCE ALONE {name}: {now} ms at own sound and copy, 0.9.4 {was}; 0.9.4 had looked since his pick: {looked(one)}, "
              f"at own sound and copy just before the change: {'yes' if before else 'no'}")
        if picked >= 1000:
            totals = [re.search(r"both for (\d+) ms in all since his pick", scene[9]) for scene in (one, two)]
            old, new = (int(total[1]) if total else None for total in totals)
            print(f"SINCE HIS PICK {name}: own sound and copy for {old} ms in all in 0.9.4, {new} ms now")
            if old is None or new >= old:
                red.append(f"{name}: OURS ALONE WITH A PICK {picked} ms OLD, {new} ms in all since the pick, 0.9.4 {old}")
        # The 30 of the run whose clock held an ended fade.
        if (fade, picked, two[6]) == (200, 300, "100") and "just looked at" not in name:
            counts["of the 30, still alone"] += 1
        named = looked(one) == "no" and before and copies == ["true", "false"]
        counts[f"{system}, {'alone' if not was else 'longer'}: {BOTH_ONCE if named else 'NO CAUSE'}"] += 1
        if not named:
            red.append(f"{name}: {now} ms at own sound and copy, 0.9.4 {was}, his pick {picked} ms before, fade {fade}, "
                       f"copy at the change in 0.9.4 {copies[0]}, now {copies[1]}")
    elif was and now and was != now and system == "Linux":
        red.append(f"{name}: {now} ms at own sound and copy, 0.9.4 {was}, not equally long")
    return red


def old_pick(name, was):
    """The same change in 0.9.4 with a pick it has long seen."""
    return was.get(re.sub(r"picked \d+ ms before", f"picked {OLD_PICK} ms before", name))


def past_the_old_copy(name, one, two, was):
    """What ours does past the bound of a source change 0.9.4 had not seen his pick at."""
    twin, picked, ms = old_pick(name, was), int(two[5]), beside_the_copy(two)
    if twin is None:
        return [f"NOT COMPARED, twin {re.sub(r'picked [0-9]+ ms before', f'picked {OLD_PICK} ms before', name)} missing"]
    loud, loud_then = max(loudest(two[10])), max(loudest(twin[10]))
    totals = [int(re.search(r"both for (\d+) ms in all since his pick", scene[9])[1]) for scene in (one, two)]
    print(f"OLD PICK {name}: ours at own sound and copy for {ms} ms, up to {loud:.4f}, {totals[1]} ms in all since his pick, silent for {nothing_heard(two)} ms, "
          f"END {two[12]} on the {two[11]}; 0.9.4 {totals[0]} ms in all; 0.9.4 with a pick {OLD_PICK} ms old for {beside_the_copy(twin)} ms, up to {loud_then:.4f}, "
          f"silent for {nothing_heard(twin)} ms, END {twin[12]} on the {twin[11]}")
    faults = []
    if looked(one) != "no":
        faults.append("0.9.4 had looked since his pick")
    if ms > 500 or ms > beside_the_copy(twin):
        faults.append(f"{ms} ms at own sound and copy, 0.9.4 with an old pick {beside_the_copy(twin)}")
    if loud > loud_then + 0.002:
        faults.append(f"up to {loud:.4f}, 0.9.4 with an old pick {loud_then:.4f}")
    if picked >= 1000 and totals[1] >= totals[0]:
        faults.append(f"{totals[1]} ms at both since a pick {picked} ms old, 0.9.4 {totals[0]}")
    return [f"PAST THE OLD PICK {name}: {'; '.join(faults)}"] if faults else []


def once_it_looked(was, now, seen):
    """At a pick 3 and 5 s before a source change 0.9.4 has looked, so both versions take the same course to the same end."""
    red, settings = [], collections.defaultdict(set)
    for name, two in now.items():
        if two[2] not in ("ThereAndBack", "AppPickedQuits") or name not in was:
            continue
        one = was[name]
        setting = two[2], two[8], re.sub(r"picked \d+ ms before, ", "", name)
        if name in seen:
            settings[setting].add(name)
        if int(two[5]) >= 3000 and (rows_of(one[10]) != rows_of(two[10]) or (one[11], one[12]) != (two[11], two[12])):
            red.append(f"{name}: another course than in 0.9.4, with a pick {two[5]} ms old")
    counts = collections.Counter()
    for (road, system, setting), names in settings.items():
        late = [re.sub(r"picked \d+ ms", f"picked {picked} ms", next(iter(names))) for picked in (3000, 5000)]
        same = all(name in now and name in was and (was[name][11], was[name][12]) == (now[name][11], now[name][12]) for name in late)
        counts[road, system, "same"] += same
        counts[road, system, "all"] += 1
        if not same:
            red.append(f"{setting}: ends apart with a pick before 0.9.4 looked, and not the same at 3 and 5 s")
    for road, system in sorted({key[:2] for key in counts}):
        print(f"ONCE IT LOOKED {road}, {system}: {counts[road, system, 'same']} of {counts[road, system, 'all']} settings end the same "
              f"in both versions at 3 and 5 s")
    return red


def picks_seen(was, now, parted):
    """The family's rule: with a pick of any age ours is 0.9.4's row with the same pick 3.5, 5 and 10 s old, from start to end."""
    red, rows, ways, ages = [], [], collections.Counter(), (3500, OLD_PICK, 10000)
    for name, two in now.items():
        for picked in ages:
            twin = was.get(re.sub(r"picked \d+ ms before", f"picked {picked} ms before", name))
            if twin is None:
                red.append(f"NOT COMPARED, twin {re.sub(r'picked [0-9]+ ms before', f'picked {picked} ms before', name)} missing")
                continue
            ends = (two[11], two[12]) == (twin[11], twin[12])
            verdict = ("EQUAL" if ends and rows_of(two[10]) == rows_of(twin[10])
                       else "FIRST LOOK" if two[8] == "Linux" and ends and first_look_only(twin[10], two[10]) else "APART")
            ways[two[2], two[8], "END parted at this age" if name in parted else "END as at this age", verdict] += 1
            if verdict == "APART":
                pairs = list(zip(loudest(twin[10]), loudest(two[10])))
                said = (f"END {two[12]} on the {two[11]}, there {twin[12]} on the {twin[11]}; {two[10]}; 0.9.4 with a pick {picked} ms old {twin[10]}")
                rows.append((max((b - a for a, b in pairs), default=0.0), f"{name}: {UNLIKE_THE_OLD}: {said}"))
    red += [f"{more:.4f} louder: {said}" for more, said in sorted(rows, reverse=True)]
    for (road, system, end, verdict), count in sorted(ways.items()):
        print(f"PICK-KEPT 4 {count} times beside an old pick, {road}, {system}, {end}: {verdict}")
    print(f"PICKS SEEN {len(now)} rows, {len(parted)} of them with an END parted at their age, each beside {len(ages)} old picks, {len(red)} red")
    return red


def judge_windows(was, now):
    """From which gap to which each version keeps the default he picked across a restart."""
    rows, differ = collections.defaultdict(list), collections.Counter()
    alone, parted, seen = [], collections.Counter(), set()
    red, causes, sources, silences, stretches = [], collections.Counter(), collections.Counter(), collections.Counter(), {}
    for name, two in now.items():
        one = was.get(name)
        if one is None:
            continue
        ends, heard = (one[11], two[11]), (loudest(one[10]), loudest(two[10]))
        over = [at * 100 for at, (a, b) in enumerate(zip(*heard)) if b > a + 0.002]
        under = [at * 100 for at, (a, b) in enumerate(zip(*heard)) if a > b + 0.002]
        kind = "same" if ends[0] == ends[1] else f"0.9.4 on {ends[0]}, now on {ends[1]}"
        said = f"{kind}; {len(over)} x 100 ms louder now, {len(under)} quieter"
        rows[(two[2], two[8], two[3], int(two[4]), int(two[5]), int(two[6]))].append((int(two[7]), said))
        cause = why_ends_apart(one, two) if ends[0] != ends[1] else None
        if ends[0] != ends[1]:
            parted[two[2], two[8], f"{one[11]} at {one[12]}", f"{two[11]} at {two[12]}", looked(one), cause or "RED, no cause"] += 1
            print(f"END PARTED {name}: 0.9.4 {one[11]} at {one[12]}, now {two[11]} at {two[12]}; 0.9.4 had looked since his pick: {looked(one)}: {cause or 'RED, no cause'}")
        if ends[0] != ends[1]:
            # The rule holds each to the old picks below.
            seen.add(name)
            cause = KEPT_4 if looked(one) == "no" else cause
        if cause:
            causes[cause, two[8]] += 1
        elif ends[0] != ends[1]:
            red.append(f"{name}: ends on {ends[1]} at {two[12]}, 0.9.4 on {ends[0]} at {one[12]}")
        change = two[2] in ("ThereAndBack", "AppPickedQuits")
        if change:
            red += judge_source_change(one, two, sources, stretches, alone)
        pairs = list(zip(rows_of(one[10]), rows_of(two[10])))
        over_his = [b for a, b in pairs if b[0] > a[0] + 0.002]
        old_copy = change and over_his and all(what.count("on headset") == 2 for _, what in over_his)
        causes[OLD_COPY, two[8]] += bool(old_copy)
        red += held_to(name, one[10], two[10], sooner_at(name, HIS, (one[12], two[12])), OLD_COPY if old_copy else None, 0.9 + HIS if old_copy else None)
        if old_copy:
            red += past_the_old_copy(name, one, two, was)
        silent = longest(b[0] == 0 < a[0] for a, b in pairs)
        if silent:
            silences[cause or "ends alike", two[8], silent] += 1
            if silent > 500 and not cause:
                red.append(f"{name}: silent for {silent} ms where 0.9.4 sounds")
        differ[(two[2], two[8], kind)] += 1
        if ends[0] != ends[1] or over or under:
            for version, scene in (("0.9.4", one), ("now", two)):
                print(f"WINDOWED {version} {name} | {scene[9]} | {scene[10]} | ends on {scene[11]} at {scene[12]}")
    red += once_it_looked(was, now, seen)
    red += picks_seen(was, now, seen)
    for (road, system, network, fade, picked, look), gaps in sorted(rows.items()):
        said = collections.defaultdict(list)
        for gap, what in sorted(gaps):
            said[what].append(str(gap))
        for what, at in said.items():
            print(f"GAPS {road}, {system}, network {network}, fade {fade}, picked {picked} before, look in {look}: gap {'/'.join(at)}: {what}")
    for (road, system, kind), count in sorted(differ.items()):
        print(f"WINDOWS {road}, {system}: {count} {kind}")
    for (cause, system), count in sorted(causes.items()):
        print(f"NAMED {count} windows on {system}: {cause}")
    tell_bounds()
    for (road, system, had, has, look, cause), count in sorted(parted.items()):
        print(f"ENDS PARTED {count} {road}, {system}: 0.9.4 {had}, now {has}; 0.9.4 had looked since his pick: {look}: {cause}")
    if any(two[2] in ("ThereAndBack", "AppPickedQuits") for two in now.values()):
        print(f"SOURCE CHANGE the 30 remain: {'yes' if sources['of the 30, still alone'] else 'no'}")
        for fade in sorted({fade for _, fade in alone}):
            print(f"SOURCE CHANGE fade {fade}: ours alone or longer with a pick {max(pick for pick, one in alone if one == fade)} ms before at most")
    for what, count in sorted(sources.items()):
        print(f"SOURCE CHANGE {count} windows on {what}")
    for system, (longest_was, longest_now) in sorted(stretches.items()):
        print(f"SOURCE CHANGE {system}: at most {longest_was} ms at own sound and copy in 0.9.4, {longest_now} ms now")
    for (cause, system, ms), count in sorted(silences.items()):
        print(f"SILENCE {count} windows on {system}, {ms} ms silent now only: {cause}")
    for line in red:
        print(f"RED {line}")
    print(f"PLAYED {len(was)} windows in 0.9.4, {len(now)} now, {len(red)} red")
    return not_compared(was, now) or bool(red)


TOLD = re.compile(r"TOLD \S+ (.*, (?:Linux|Windows)) \| (\d+) (.*?) \| default (\S+) then (\S+), streams (\w+), engaged (\w+), "
                  r"switched (\w+)(?:, held out at the act \w+)?(?:, the default moved by \[(?:.*?)\])?(?:, went \[.*?\](?:, held out then \[.*?\])?, next look \d+ ms after)? \| (.*) \| ends at ([\d.]+) (.*), his ([\d.]+)$")
NO_RECORD = ("0.9.4 began to stream with the silent output already the default since the crash, so it has no output to go back to "
             "once no speaker is on and there; ours has one and gives the computer's own sound back")
AT_ONCE = ("ours gives the computer's own sound back as the system reports the change, 0.9.4 at its next look, on the same output, "
           "with the same END and never above it")
LET_GO = ("on Linux both keep the copy off the speaker that was the default at the switch; ours hears at once that the silent output is it now, "
          "0.9.4 at its next look, and only then does the copy start there, with the same END and never above it")
LEFT_TO_LINUX = ("he never picked a default, so as the stream ends ours leaves it to Linux, which moves its own sound to an output it "
                 "chooses; 0.9.4 sets one itself (DEFAULT-OUT A)")
AFTER_LINUX = "the default already is another output by that choice, and he unplugs it: each version plays the computer's own sound on the one left"
QUIETER = "he picks a USB output: never louder than 0.9.4 and the same at the END, its old copy ends sooner"
SOUND_BACK = "since the file reads ours has given the computer's own sound back, 0.9.4 stays on the silent output until a stop"


def told(path):
    scenes = collections.OrderedDict()
    with open(path, encoding="utf-8", errors="replace") as log:
        for line in log:
            if got := TOLD.search(line.rstrip()):
                scenes.setdefault(got[1], []).append(got)
    return scenes


def besides(spans, gone):
    """Each sound of the step but the copy still fading on the output he unplugged."""
    sounds = {sound for span in spans.split("; ") for sound in span.split(" ms ", 1)[1].split(" ", 1)[1].split(" and ")}
    return {sound for sound in sounds if sound != "nothing local" and not (gone and sound.startswith(f"copy on {gone} "))}


def held_out(side):
    """The output the version left to the computer's own sound as he acted."""
    got = re.search(r"held out at the act (\w+)", side[0])
    return got[1] if got else "not printed"


def moved_by(side):
    got = re.search(r"the default moved by \[(.*?)\]", side[0])
    return (got[1] or "nobody") if got else "not printed"


def moves(side):
    """When the default moved after the act, to where, and when this version's next look came."""
    got = re.search(r"went \[(.*?)\].*?, next look (\d+) ms after", side[0])
    return ([(id, int(at)) for id, at in re.findall(r"(\w[\w-]*) at (\d+) ms", got[1])], int(got[2])) if got else ([], -1)


def told_at_once(one, two):
    """Whether ours gives the default back at the system's notice and 0.9.4 at its next look, to the same output,
    with the same END and never above it."""
    (was, look), (now, _) = moves(one), moves(two)
    if len(was) != 1 or len(now) != 1 or was[0][0] != now[0][0]:
        return False
    # The notice comes after 50 ms, the fade takes 20, and a scene passes in steps of 10.
    on_time = now[0][1] <= 90 and look <= was[0][1] <= look + 10
    never_above = all(row[0] <= float(one[10]) + 0.002 for row in rows_of(two[9]))
    return on_time and one[5] == two[5] and abs(float(one[10]) - float(two[10])) <= 0.002 and never_above


def own_sound_alone(side):
    """Whether the step ends with only the computer's own sound, on its default."""
    return side[11] == f"own sound on {side[5]}"


def left_to_linux(one, two):
    """Whether he never picked a default and Linux chooses it in ours as his speaker leaves, where 0.9.4 sets one itself."""
    if "he never picked a default" not in one[1] or not one[1].endswith(", Linux") or not two[3].startswith("he unplugs the "):
        return False
    cleared = re.match(r"the app clears it, the system chooses (\S+?)[:, ]", moved_by(two))
    return bool(cleared and cleared[1] == two[5]) and moved_by(one).startswith(f"the app sets {one[5]} for ") and own_sound_alone(one) and own_sound_alone(two)


def lets_go(one, two):
    """Whether both kept the copy off the speaker he switches on, ours until the system's notice and 0.9.4 until its next look."""
    speaker = held_out(one)
    if speaker in ("none", "not printed", "cable") or held_out(two) != speaker or not two[1].endswith(", Linux"):
        return False
    then = [re.search(r"held out then \[(\w[\w-]*) at (\d+) ms\]", side[0]) for side in (one, two)]
    if not all(then) or any(got[1] != "cable" for got in then):
        return False
    look, end = moves(one)[1], float(one[10])
    was, now = (int(got[2]) for got in then)
    # The notice comes after 50 ms, and a scene passes in steps of 10.
    on_time = now <= 60 and look <= was <= look + 10
    # The slot the look ends in already has the copy.
    silent = all(row[0] == 0.0 for row in rows_of(one[9])[: (look - 1) // 100])
    never_above = all(row[0] <= end + 0.002 for row in rows_of(two[9]))
    ends = one[5] == two[5] and one[11] == two[11] and abs(end - float(two[10])) <= 0.002
    return on_time and silent and never_above and ends and one[11].startswith(f"copy on {speaker} ")


SOUNDS = re.compile(r"SOUNDS \S+ (the headset on three times.*, (\w+)) \| (the \w+ On): (?:after (\d+) ms|never)$")


def sounds(path):
    with open(path, encoding="utf-8", errors="replace") as log:
        return {(got[1], got[3]): got for line in log if (got := SOUNDS.search(line.rstrip()))}


def judge_sounds(was, now, was_told, now_told):
    """Ours is heard at 0.9.4's ms on Windows, and never later on Linux, and never louder on either."""
    red, grid = [], collections.defaultdict(collections.Counter)
    for name, steps in now_told.items():
        for one, two in zip(was_told.get(name, []), steps):
            if name.startswith(ONS):
                red += held_to(f"{name}, {two[2]} {two[3]}", one[9], two[9], sooner_at(name, float(two[10]), (one[10], two[10])) if "copy on" in two[11] else None)
                if float(two[10]) > float(one[10]) + 0.002:
                    red.append(f"{name}, {two[2]} {two[3]}: ends at {two[10]}, 0.9.4 at {one[10]}")
    for (name, which), two in now.items():
        one = was.get((name, which))
        ms = [int(got[4]) if got and got[4] else None for got in (one, two)]
        grid[two[2], which][f"0.9.4 {ms[0]}, now {ms[1]}"] += 1
        if None in ms or ms[1] > ms[0] or two[2] == "Windows" and ms[1] != ms[0]:
            red.append(f"{name}, {which}: heard after {ms[1]} ms, 0.9.4 {ms[0]}")
    for (system, which), times in sorted(grid.items()):
        print(f"SOUNDS AFTER {system}, {which}, in ms: " + "; ".join(f"{said} x {count}" for said, count in sorted(times.items())))
    for line in red:
        print(f"RED {line}")
    return not_compared(was, now) or bool(red)


ONS = "the headset on three times"
ASKED = "he picks the speakers and switches them on"
CHAIN = re.compile(ASKED + r" (\d+) ms later, the speakers (.*?), (.*?) off before, fade (\d+), next look (\d+) ms after the Off, (\w+)$")


def meanwhile(one, two):
    """What 0.9.4 plays while ours is silent."""
    heard = collections.Counter(f"{a[0]:.4f} {a[1]}" for a, b in zip(rows_of(one[9]), rows_of(two[9])) if b[0] < 5e-4)
    return ", ".join(f"{sound} for {count * 100} ms" for sound, count in heard.items()) or "nothing, ours is not silent"


def asked_wants(look, on):
    """Whether either version leaves the computer's own sound on the speakers he picked, for an On `on` ms after the Off, his pick at 100:
    it has not looked at the default between his pick and the On."""
    return not range(look, on + 1, 500)


def checked(path):
    """When each step of a scene looked at the default, in ms since the act."""
    with open(path, encoding="utf-8", errors="replace") as log:
        found = (re.match(r"CHECKED \S+ (.*?) \| (\d+) \| \[(.*)\]", line) for line in log)
        return {(one[1], one[2]): [int(ms) for ms in one[3].split(", ") if ms] for one in found if one}


DOUBLE = "0.9.4 plays the computer's own sound and its copy there at once until it looks at the default, ours at most in the same 100 ms"


def judge_held(name, others, steps, wait, held, looks):
    """What the asked rows owe besides their END: the silences of a held output, the Stop, and 0.9.4's double sound."""
    on, stop, red = (others[-2], steps[-2]), (others[-1], steps[-1]), []
    quiet = [all(sound <= 5e-4 for sound, _ in rows_of(side[9])) for side in on]
    if held != "free" and wait >= 300 and not all(quiet):
        red.append(f"{name}: held and on {wait} ms after his pick, silent {quiet[0]} in 0.9.4 and {quiet[1]} now")
    if quiet[1] and not quiet[0] and wait >= 500:
        red.append(f"{name}: silent in ours alone for an On {wait} ms after his pick")
    back = [next((at * 100 for at, (_, what) in enumerate(rows_of(side[9])) if "own sound" in what), None) for side in stop]
    # 0.9.4 never took the default in such a row, so it has none to give back.
    most = 600 if on[0][8] == "false" else 0
    if None in back or back[1] - back[0] > most:
        red.append(f"{name}: after the Stop the computer's own sound is back at {back[1]} ms, 0.9.4 at {back[0]}, {most} later at most")
    twice = [[what.count(" on speakers") == 2 for _, what in rows_of(side[9])] for side in on]
    if any(ours and not theirs for theirs, ours in zip(*twice)) or len(twice[0]) != len(twice[1]):
        red.append(f"{name}: ours plays its copy beside the computer's own sound where 0.9.4 does not")
    if any(twice[0]):
        ends = max(at for at, both in enumerate(twice[0]) if both) * 100 + 100
        seen = looks.get((name, others[-2][2]))
        print(f"DOUBLE {name}: 0.9.4 plays both for {ends} ms, looks at the default at {seen}: {DOUBLE}")
        if seen is None or not any(ends - 100 < at <= ends for at in seen):
            red.append(f"{name}: 0.9.4 plays both for {ends} ms and looks at the default at {seen}, so not by that look")
    return red


def judge_asked(was, now):
    """After his pick and On each version plays what its own looks since the Off leave, and nothing else."""
    red, looks = [], checked(sys.argv[1])
    for name, steps in now.items():
        if not name.startswith(ASKED):
            continue
        others = was.get(name, [])
        if len(others) != len(steps):
            red.append(f"{name}: other steps")
            continue
        wait, held, last, fade, look, _ = CHAIN.match(name).groups()
        stays = asked_wants(int(look), 100 + int(wait))
        for version, on, stop in zip(("0.9.4", "now"), (others[-2], steps[-2]), (others[-1], steps[-1])):
            wanted = (0.2, "speakers") if stays else (0.0 if held != "free" else 0.2 * ROW, "cable")
            if abs(float(on[10]) - wanted[0]) > 2e-4 or on[5] != wanted[1]:
                red.append(f"{name}: {version} plays {on[10]} with the default on {on[5]}, wanted {wanted}")
            if abs(float(stop[10]) - 0.2) > 2e-4 or stop[5] != "speakers":
                red.append(f"{name}: {version} ends at {stop[10]} on {stop[5]} after the Stop")
        for step, (one, two) in enumerate(zip(others, steps), 1):
            peaks = [max(sound for sound, _ in rows_of(side[9])) for side in (one, two)]
            if float(two[10]) > float(one[10]) + 2e-4 or peaks[1] > peaks[0] + 2e-4:
                red.append(f"{name}, {step}: now ends at {two[10]}, at most {peaks[1]:.4f}, louder than 0.9.4 at {one[10]}, at most {peaks[0]:.4f}")
            red += held_to(f"{name}, {step}", one[9], two[9], sooner_at(name, HIS, (one[10], two[10])), "after his pick and On ours plays its copy before 0.9.4 looks")
        red += judge_held(name, others, steps, int(wait), held, looks)
        if stays:
            both = [(side[-2][10], side[-2][5], side[-1][10], side[-1][5]) for side in (others, steps)]
            if both[0] != both[1]:
                red.append(f"{name}: 0.9.4 {both[0]}, now {both[1]}, wanted equal")
            print(f"ASKED EQUAL {name}: after the On and the Stop 0.9.4 {' '.join(both[0])}, now {' '.join(both[1])}")
            for path in sys.argv[1:3]:
                with open(path, encoding="utf-8", errors="replace") as log:
                    print("".join(f"    {line}" for line in log if line.startswith("TOLD ") and f" {name} | " in line), end="")
    for line in red:
        print(f"RED {line}")
    return bool(red)


def tell_silences(was, now):
    """How long each version is silent once he switches on the speakers he picked."""
    told_of = collections.defaultdict(list)
    for name, steps in now.items():
        others = was.get(name)
        if not name.startswith(ASKED) or not others or len(others) != len(steps):
            continue
        wait, held, last, fade, look, system = CHAIN.match(name).groups()
        said = []
        for on, stop in (others[-2:], steps[-2:]):
            rows = [sound for sound, _ in rows_of(on[9])]
            after = [sound for sound, _ in rows_of(stop[9])]
            said.append((longest(sound < 5e-4 for sound in rows), max(rows), on[5], on[10], longest(sound < 5e-4 for sound in after), stop[5], stop[10]))
        print(f"SILENCES {name}: " + "; ".join(
            f"{version} silent {ms} ms after the On, at most {most:.4f}, default {default}, ends {end}, "
            f"then silent {after} ms after the Stop, default {then}, ends {last_end}"
            for version, (ms, most, default, end, after, then, last_end) in zip(("0.9.4", "now"), said))
            + f"; meanwhile 0.9.4 plays {meanwhile(others[-2], steps[-2])}, his 0.2 through Master and row would be {0.2 * ROW:.4f}")
        told_of[held, system, last, int(fade), int(look)].append((int(wait), *said))
    for key, waits in sorted(told_of.items()):
        line = ", ".join(f"{wait} ms: 0.9.4 {one[0]} and {one[3]}, now {two[0]} and {two[3]}" for wait, one, two in sorted(waits))
        alone = [wait for wait, one, two in sorted(waits) if two[0] > one[0]]
        print(f"SILENCE FROM {key}: {line}; longer in ours alone with the On after {alone or 'none'}")
    loud = [name for name, steps in now.items() if name.startswith(ASKED) and name in was
            for one, two in zip(was[name], steps) if float(two[10]) > float(one[10]) + 0.002]
    print(f"ASKED {sum(name.startswith(ASKED) for name in now)} scenes, {len(set(loud))} with a step that ends louder in ours")
    for name in sorted(set(loud)):
        print(f"LOUDER {name}")


HELD_LONGER = ("another app lets go: 0.9.4 had not looked since the Off and leaves the computer's own sound there, ours is as 0.9.4 is with his On "
               "1, 3 and 10 s later (135's cause)")
def as_with_a_later_on(name, step, two, was, now):
    """Ours ends as 0.9.4 does with his On 1, 3 and 10 s after his pick, is never above it, and never silent a poll longer; there ours is equal to it."""
    if not name.startswith("another app lets go") or " 100 ms later" not in name:
        return False
    for wait in (1000, 3000, 10000):
        later = name.replace(" 100 ms later", f" {wait} ms later")
        if len(was.get(later, [])) <= step or len(now.get(later, [])) <= step:
            return False
        there, here = was[later][step], now[later][step]
        heard = [rows_of(side[9]) for side in (there, two)]
        silent = [longest(sound <= 5e-4 for sound, _ in rows) for rows in heard]
        if (there[5], there[9], there[10]) != (here[5], here[9], here[10]) or (there[5], there[10]) != (two[5], two[10]):
            return False
        if max(sound for sound, _ in heard[1]) > max(sound for sound, _ in heard[0]) + 2e-4 or silent[1] > silent[0] + ONE_POLL:
            return False
    print(f"CONTROL {name}, {two[2]} {two[3]}: ours ends at {two[10]} on {two[5]}, as 0.9.4 does with his On 1, 3 and 10 s later")
    return True


def line_by_step(path, kind, name):
    """The rest of each step's line of that kind, by the step's number."""
    with open(path, encoding="utf-8", errors="replace") as log:
        found = (re.match(rf"{kind} \S+ {re.escape(name)} \| (\d+) \| (.*)$", line.rstrip()) for line in log)
        return {got[1]: got[2] for got in found if got}


NO_CRASH = "no crash first, he never picked a default"
FAILS = "every speaker off at Start, "
AUTO_FAILS = "auto-connect brings the default, "
NEW_ID = FAILS + "the default is back under a new id"
FOR_GOOD = FAILS + "the default is unplugged for good"
CAST_OFF = FAILS + "a connecting Cast speaker goes off"
AGAIN_354 = FAILS + "the default on and off again at once, one app, "
ONE_SOURCE = ", one app, "
WITH_PREMISE = (FAILS + "a Cast speaker appears", FAILS + "the Cast sender stops", NEW_ID, FOR_GOOD)
HIS_PICK = re.compile(r"(?:a|no) crash first, he picked the (\w+) before, ")
LEFT_TO_IT = ("the app clears it, the system chooses ", "the default is unplugged, the system chooses ")


def printed(kind, side, name):
    """That version's lines of that kind for a scene, 0 for 0.9.4 and 1 for ours."""
    return line_by_step(sys.argv[1 + side], kind, name)


def last_mover(side):
    return moved_by(side).split(" then ")[-1]


def stood_at(line, output):
    """The level a STANDS line has for that output."""
    return float(got[1]) if (got := re.search(rf"\b{output} (-?[\d.]+)", line or "")) else None


def end_told(side):
    return f"{side[10]} {side[11]}, default {side[5]}, streams {side[6]}"


def same_end(one, two, stream=True):
    return (one[5], one[11]) == (two[5], two[11]) and (one[6] == two[6] or not stream) and abs(float(one[10]) - float(two[10])) <= 0.002


def peak_of(side):
    return max((sound for sound, _ in rows_of(side[9])), default=0.0)


def parts_by_linux(twin, at, was, now, lines):
    """Without the crash the versions part only where Linux chose ours' default, which plays at its own level with no level written."""
    faults, wrote, stands = [], [lines("WROTE", side, twin) for side in (0, 1)], lines("STANDS", 1, twin)
    for one, two in zip(was.get(twin, []), now.get(twin, [])):
        if int(one[2]) > at or same_end(one, two):
            continue
        step, by = f"WITHOUT THE CRASH, {two[2]} {two[3]}", last_mover(two)
        stood = stood_at(stands.get(two[2]), two[5])
        print(f"PARTS {twin}, {two[2]} {two[3]}: 0.9.4 {end_told(one)}; ours {end_told(two)}, moved by {by}, its own level {stood}, "
              f"writes {[side.get(two[2], 'NOT PRINTED') for side in wrote]}")
        if not by.startswith(tuple(cause + two[5] + ":" for cause in LEFT_TO_IT)):
            faults.append(f"{step}: APART BY ANOTHER MOVE: {by}")
        if two[11] != f"own sound on {two[5]}" or stood is None or abs(stood - float(two[10])) > 0.002:
            faults.append(f"{step}: NOT AT ITS OWN LEVEL: {two[10]} {two[11]}, it stands at {stood}")
        if any("level " in side.get(two[2], "level not printed") for side in wrote):
            faults.append(f"{step}: A LEVEL WRITTEN or not printed: {[side.get(two[2]) for side in wrote]}")
    return faults


def not_as_without_the_crash(name, at, two, was, now, lines=printed):
    """What sets a row after the crash apart from the same row without one: the default, its level, what plays at the end and whether a
    stream runs, and nothing louder on the way. On Windows it is as both versions' row, on Linux as ours, whose own default is Linux' choice."""
    faults, twin, linux = [], name.replace("a crash first", NO_CRASH), name.endswith(", Linux")
    for version, side in (("0.9.4", was), ("ours", now)):
        if not (there := next((one for one in side.get(twin, []) if int(one[2]) == at), None)):
            faults.append(f"NO ROW WITHOUT THE CRASH in {version}")
            continue
        print(f"WITHOUT THE CRASH {version} {twin}, {at} {there[3]}: default {there[5]}, streams {there[6]}, heard {there[9]}, ends {there[10]} {there[11]}; "
              f"ours after the crash: {two[3]}, default {two[5]}, streams {two[6]}, heard {two[9]}, ends {two[10]} {two[11]}")
        if linux and version == "0.9.4":
            continue
        if two[3] != there[3] or not same_end(two, there):
            faults.append(f"NOT AS {version} WITHOUT THE CRASH: {two[10]} {two[11]}, there {there[10]} {there[11]}")
        elif peak_of(two) > peak_of(there) + 0.002:
            faults.append(f"LOUDER ON THE WAY than {version} without the crash")
    if linux:
        # Steps 2 and 3 are the crash and the file read, and no stream runs from there to his next On.
        again = next((int(one[2]) for one in now.get(name, []) if int(one[2]) > 3 and one[6] == "true"), at)
        for mine, there in zip(now.get(name, []), now.get(twin, [])):
            if again <= int(mine[2]) < at and (mine[3] != there[3] or not same_end(mine, there)):
                faults.append(f"NOT AS ours WITHOUT THE CRASH at {mine[2]} {mine[3]}: {end_told(mine)}, there {end_told(there)}")
        faults += parts_by_linux(twin, at, was, now, lines)
    return faults


def not_on_his_pick(name, was, now):
    """What keeps a scene whose default he picked from ending on it: ours in every one, after the crash as without it, and 0.9.4 where
    nothing crashed. After a crash 0.9.4 is silent with a pick or without one, which is printed with every other step that parts."""
    faults, pick, crash = [], HIS_PICK.match(name)[1], name.startswith("a crash first")
    others, steps = was.get(name, []), now.get(name, [])
    for one, two in zip(others, steps):
        if one[3] != two[3] or not same_end(one, two) or peak_of(two) > peak_of(one) + 0.002:
            print(f"PARTS WITH HIS PICK {name}, {two[2]} {two[3]}: 0.9.4 up to {peak_of(one):.4f}, {end_told(one)}; ours up to {peak_of(two):.4f}, {end_told(two)}")
    for version, side in (("ours", steps),) if crash else (("0.9.4", others), ("ours", steps)):
        if not side or (side[-1][5], side[-1][11]) != (pick, f"own sound on {pick}"):
            faults.append(f"{version} NOT ON HIS PICK, the {pick}: {end_told(side[-1]) if side else 'no row'}")
    if crash:
        there = now.get(name.replace("a crash first", "no crash first"), [])
        if not steps or not there or steps[-1][3] != there[-1][3] or not same_end(steps[-1], there[-1]):
            faults.append(f"ours NOT AS WITHOUT THE CRASH: {end_told(steps[-1]) if steps else 'no row'}, there {end_told(there[-1]) if there else 'no row'}")
        ends = f"{'silent' if others[-1][11] == 'nothing local' else 'NOT SILENT'}, {end_told(others[-1])}" if others else "no row"
        print(f"AFTER THE CRASH WITH HIS PICK {name}: 0.9.4 {ends}; ours {end_told(steps[-1]) if steps else 'no row'}")
    return faults


def more_written(was, now):
    """The writes of ours that 0.9.4 doesn't have as often, whenever in the step they come."""
    counts = [collections.Counter(re.findall(r'"([^"]*) at \d+ ms"', said or "")) for said in (was, now)]
    return sorted((counts[1] - counts[0]).elements())


def not_his_last_off(act, on, same_sound, more):
    """Why an end of the stream in ours alone isn't the one that may be: in the step of an Off he makes himself that leaves no speaker on,
    with the same sound heard throughout and no write more than in 0.9.4."""
    return [why for why, held in ((f"not an Off of his: {act}", act.startswith("Off(")), (f"on after it: {on}", on in ("[]", [])),
                                  ("another sound on the way", same_sound), (f"written more: {more}", not more)) if not held]


def back_no_later(one, two):
    """After how many ms the app's own sound is back in each version, where each is silent and then plays one sound to the end, the same in both,
    ours no later; none otherwise."""
    back, ends = [], []
    for side in (one, two):
        rows = rows_of(side[9])
        quiet = next((at for at, (sound, _) in enumerate(rows) if sound > 5e-4), len(rows))
        back.append(quiet * 100)
        ends.append(set(rows[quiet:]))
    return back if len(ends[0]) == 1 and ends[0] == ends[1] and back[1] <= back[0] else None


def ends_in_ours(name, others, steps, lines=printed):
    """Each end of a scene's stream in ours where it runs on in 0.9.4: the steps where it is his last Off, and what is wrong with the others."""
    off, faults, parted = set(), [], False
    for one, two in zip(others, steps):
        alone = (one[6], two[6]) == ("true", "false")
        if alone and not parted:
            on, wrote = lines("ON", 1, name).get(two[2], "not printed"), [lines("WROTE", side, name).get(two[2]) for side in (0, 1)]
            whys = not_his_last_off(two[3], on, rows_of(one[9]) == rows_of(two[9]), more_written(*wrote))
            back = back_no_later(one, two) if whys == ["another sound on the way"] and name.startswith(AGAIN_354) else None
            ruled = back and (f"his last Off, by order 354's ruled bound: the same sound back after {back[1]} ms, 0.9.4's after {back[0]} ms "
                              "(Linux differs: there up to 500 ms without the computer's sound)")
            whys = [] if ruled else whys
            print(f"ENDS IN OURS ALONE {name}, {two[2]} {two[3]}: {'; '.join(whys) or ruled or 'his last Off'}")
            off |= set() if whys else {two[2]}
            faults += [f"THE STREAM ENDS IN OURS ALONE at {two[2]} {two[3]}: {'; '.join(whys)}"] if whys else []
        parted = alone
    return off, faults


def orders_end(orders, bounds):
    """The same of the drawn orders, whose ruled bound stands where it names the step: order 354 and the rows that play it."""
    faults, seen = [], collections.Counter()
    for key, steps in orders:
        for at, (was, now) in enumerate(steps):
            if not was[6] or now[6] or at and steps[at - 1][0][6] and not steps[at - 1][1][6]:
                continue
            wrote = [[(id, level) for id, level in memos.get((*key, at), ([],))[0]] for memos in (was_memo, now_memo)]
            whys = not_his_last_off(now[0], sorted(now[5]), hears(was) == hears(now), [one for one in wrote[1] if one not in wrote[0]])
            ruled = whys == ["another sound on the way"] and bounds(key, steps, at)
            seen["its ruled bound" if ruled else "RED" if whys else "his last Off"] += 1
            faults += [f"{key}, step {at + 1}, {now[0]}: THE STREAM ENDS IN OURS ALONE: {'; '.join(whys)}"] if whys and not ruled else []
    return faults, seen


def as_in_094(name, others, steps, lines=printed):
    """What a scene with one app as the source, or one that ends by his Off, does unlike 0.9.4; none where a version's premise isn't met."""
    hows = [next(iter(lines("PREMISE", side, name).values()), "no line") for side in (0, 1)]
    for version, how in zip(("0.9.4", "ours"), hows):
        print(f"PREMISE {version} {name}: {how}")
    if "no line" in hows or [one[3] for one in others] != [two[3] for two in steps]:
        return [f"OTHER STEPS or no premise told: 0.9.4 {[one[3] for one in others]}, ours {[two[3] for two in steps]}"]
    if not all(how.startswith("met, ") for how in hows):
        print(f"NOT PLAYED {name}: its premise isn't met here, so it counts nowhere")
        return None
    off, faults = ends_in_ours(name, others, steps, lines)
    for one, two in zip(others, steps):
        at, step = two[2], f"{two[2]} {two[3]}"
        writes, reads = [lines("WROTE", side, name).get(at) for side in (0, 1)], [lines("STANDS", side, name).get(at) for side in (0, 1)]
        if None in writes + reads:
            return [*faults, f"{step}: NO LINE OF THE WRITES OR THE LEVELS"]
        if more := more_written(*writes):
            print(f"WRITTEN MORE {name}, {step}: {more}")
            faults += [f"{step}: A LEVEL WRITTEN that 0.9.4 doesn't: {more}"] if any(one.startswith("level ") for one in more) else []
        if not same_end(one, two, stream=False) or reads[0] != reads[1]:
            faults.append(f"{step}: APART at the END: 0.9.4 {end_told(one)}, levels {reads[0]}; ours {end_told(two)}, levels {reads[1]}")
        if peak_of(two) > peak_of(one) + 0.002:
            faults.append(f"{step}: LOUDER: up to {peak_of(two):.4f}, 0.9.4 {peak_of(one):.4f}")
        silent = [longest(sound <= 5e-4 for sound, _ in rows_of(side[9])) for side in (one, two)]
        if silent[1] > silent[0]:
            faults.append(f"{step}: SILENT for {silent[1]} ms, 0.9.4 for {silent[0]} ms")
    return faults


def copy_that_fails(name, others, steps, lines=printed):
    """What a scene of a default whose copy can't start does unlike 0.9.4, by where its steps end and what is heard, by no order of events."""
    faults, linux, auto = [], name.endswith(", Linux"), name.startswith(AUTO_FAILS)
    premised = name.startswith(WITH_PREMISE)
    wrote, stands = ([lines(kind, side, name) for side in (0, 1)] for kind in ("WROTE", "STANDS"))
    if not steps or [one[3] for one in others] != [two[3] for two in steps]:
        return [f"OTHER STEPS: 0.9.4 {[one[3] for one in others]}, ours {[two[3] for two in steps]}"]
    if name.startswith(FOR_GOOD):
        if not (steps[-1][3].startswith("Off") and len(steps) > 1):
            return [f"NO LAST OFF: {[two[3] for two in steps]}"]
    last_off, ends = ends_in_ours(name, others, steps, lines)
    faults += ends
    for one, two in zip(others, steps):
        at, step = two[2], f"{two[2]} {two[3]}"
        writes, reads = [side.get(at) for side in wrote], [side.get(at) for side in stands]
        if None in writes + reads:
            return [*faults, f"{step}: NO LINE OF THE WRITES OR THE LEVELS"]
        if any('"level ' in said for said in writes) or reads[0] != reads[1]:
            faults.append(f"{step}: A LEVEL WRITTEN OR MOVED: writes {writes}, levels {reads}")
        if "another app holds it" in name:
            if [one[part] for part in range(3, 13)] != [two[part] for part in range(3, 13)]:
                faults.append(f"{step}: APART: 0.9.4 {end_told(one)}, heard {one[9]}; ours {end_told(two)}, heard {two[9]}")
            continue
        if not same_end(one, two, stream=at not in last_off):
            faults.append(f"{step}: APART at the END: 0.9.4 {end_told(one)}; ours {end_told(two)}")
        stood = stood_at(reads[1], two[5])
        if two[11] != f"own sound on {two[5]}" or stood is None or abs(stood - float(two[10])) > 0.002:
            faults.append(f"{step}: NOT AT HIS LEVEL: {end_told(two)}, it stands at {stood}")
        if peak_of(two) > min(peak_of(one), stood or 0.0) + 0.002:
            faults.append(f"{step}: LOUDER: up to {peak_of(two):.4f}, 0.9.4 {peak_of(one):.4f}, his {stood}")
        silent = [longest(sound <= 5e-4 for sound, _ in rows_of(side[9])) for side in (one, two)]
        if silent[1] > silent[0]:
            faults.append(f"{step}: SILENT for {silent[1]} ms, 0.9.4 for {silent[0]} ms")
    last, said = steps[-1], [side[steps[-1][2]] for side in wrote]
    if premised:
        for version, side in (("0.9.4", 0), ("ours", 1)):
            how = next(iter(lines("PREMISE", side, name).values()), "no line")
            print(f"PREMISE {version} {name}: {how}")
            if not how.startswith("met, "):
                faults.append(f"PREMISE NOT MET in {version}: {how}")
    elif not auto and not others[-1][6] == last[6] == "true":
        faults.append(f"NO STREAM after the On: 0.9.4 {others[-1][6]}, ours {last[6]}")
    if "another app holds it" in name:
        if last[5] != "cable":
            faults.append(f"NOT ON THE SILENT OUTPUT: {last[5]}")
        return faults
    if any(", 0 notices" in one for one in said):
        faults.append(f"NO COPY FAILED: {said}")
    default = re.findall(r'"default ([^"]*)"', said[1])
    most = (2 if name.startswith(NEW_ID) else 1) * len(re.findall(r'"default ', said[0]))
    if premised and not name.startswith(FOR_GOOD):
        print(f"{'NAMED, THE DEFAULT TAKEN TWICE' if len(default) > most / 2 and name.startswith(NEW_ID) else 'WRITES OF THE DEFAULT'} {name}: ours {len(default)}, at most {most}")
        if len(default) > most:
            faults.append(f"THE DEFAULT WRITTEN TOO OFTEN: {len(default)} times, at most {most}: {default}")
    if not auto and not premised and not linux and not (default == [] or default[-1].startswith("speakers ") and all(re.fullmatch(r"(cable|speakers) 0\.00 at 0 ms", one) for one in default)):
        faults.append(f"ANOTHER WRITE OF THE DEFAULT: {default}")
    if not auto and not premised and linux and not last_mover(last).startswith(LEFT_TO_IT[0] + "speakers:"):
        faults.append(f"NOT LINUX' OWN CHOICE: {last_mover(last)}")
    print(f"FAILED COPY {name}: ours ends {end_told(last)}, set by {last_mover(last)}; {len(default)} writes of the default by ours, "
          f"{len(re.findall(r'.default ', said[0]))} by 0.9.4; silent for {silent[1]} ms, 0.9.4 for {silent[0]} ms")
    return faults


def judge_told(was, now):
    """Every step of a scene heard as in 0.9.4, with the same default, or after a crash by what each version kept."""
    red, named, equal, given_at = [], collections.Counter(), 0, {}
    quieter = collections.Counter()
    tell_silences(was, now)
    for name, steps in now.items():
        others = was.get(name, [])
        if not name.startswith((FAILS, AUTO_FAILS)):
            red += [f"{name}, {fault}" for fault in ends_in_ours(name, others, steps)[1]]
        if name.startswith((ASKED, ONS)):
            continue
        if name.startswith((FAILS, AUTO_FAILS)) or HIS_PICK.match(name):
            for version, number, side in (("0.9.4", 0, others), ("ours", 1, steps)):
                wrote, read = printed("WROTE", number, name), printed("STANDS", number, name)
                for one in side:
                    print(f"SHOWS {version} {name}, {one[2]} {one[3]}: streams {one[6]}, default {one[4]} then {one[5]}, moved by {moved_by(one)}, heard {one[9]}, "
                          f"ends {one[10]} {one[11]}, reads {read.get(one[2], 'NOT PRINTED')}, writes {wrote.get(one[2], 'NOT PRINTED')}")
            how = as_in_094 if ONE_SOURCE in name or name.startswith(CAST_OFF) else copy_that_fails
            faults = not_on_his_pick(name, was, now) if HIS_PICK.match(name) else how(name, others, steps)
            equal += len(steps) if faults == [] else 0
            red += [f"{name}, {fault}" for fault in faults or []]
            continue
        # Which output he unplugs next follows the default, so it is compared once the two are known to part.
        acts = [[re.sub(r"(?<=he unplugs the ).*", "next", side[3]) for side in sides] for sides in (others, steps)]
        if acts[0] != acts[1]:
            red.append(f"{name}: other steps, 0.9.4 {[one[3] for one in others]}, now {[two[3] for two in steps]}")
        read = began = streamed = before = parted = None
        on_silent = False
        for step, (one, two) in enumerate(zip(others, steps)):
            at = int(two[2])
            if name.startswith("a crash first"):
                read = at if two[3] == "ReadFile" else read
                if read and not began and one[6] == two[6] == "true":
                    began = at
                    # The default before the act that began it, and nothing moved or kept since.
                    on_silent = before == "cable" and one[8] == "false"
                    print(f"TOLD BEGAN {name}, {at} {one[3]}: 0.9.4 began with the default on {before}, switched {one[8]}")
            copies = "copy on" in one[11] and "copy on" in two[11]
            streamed = (one[8], two[8]) if copies else streamed
            a, b = rows_of(one[9]), rows_of(two[9])
            over = longest(y[0] > x[0] + 0.002 for x, y in zip(a, b))
            under = longest(x[0] > y[0] + 0.002 for x, y in zip(a, b))
            ends = float(one[10]), float(two[10])
            same = one[5] == two[5] and abs(ends[0] - ends[1]) <= 0.002
            before = one[5]
            if same and not over and not under:
                equal += 1
                print(f"TOLD ALIKE {name}, {at} {two[3]}: default {two[4]} then {two[5]}, heard {two[9]}, his {two[12]}")
                continue
            for version, side in (("0.9.4", one), ("now", two)):
                print(f"TOLD APART {version} {name}, {at} {side[3]}: default {side[4]} then {side[5]}, engaged {side[7]}, "
                      f"switched {side[8]}, moved by {moved_by(side)}, went {moves(side)[0]}, next look {moves(side)[1]}, heard {side[9]}, ends {side[10]} {side[11]}, his {side[12]}")
            gone = [side[3][15:] if side[3].startswith("he unplugs the ") else None for side in (one, two)]
            left = [besides(side[9], one_gone) for side, one_gone in zip((one, two), gone)]
            alone = one[5] == "cable" and not left[0] and all(sound.startswith("own sound on ") for sound in left[1]) and not under
            if one[3] != two[3]:
                print(f"TOLD NEXT {name}, {at}: 0.9.4 {one[3]}, now {two[3]}")
                if not parted:
                    red.append(f"{name}, {at}: 0.9.4 {one[3]}, now {two[3]}, with no cause named for the default")
                    continue
            named_before, level, most = named.copy(), None, None
            if left_to_linux(one, two):
                named[LEFT_TO_LINUX, name] += 1
                parted = "left to Linux"
            elif parted == "left to Linux" and one[4] == gone[1] != gone[0] == two[4] and own_sound_alone(one) and own_sound_alone(two):
                named[AFTER_LINUX, name] += 1
            elif read and not began and alone:
                named[SOUND_BACK, name] += 1
            elif began and on_silent and streamed == ("false", "true") and "unplugs" in two[3] and alone:
                named[NO_RECORD, name] += 1
                parted = parted or one[5] != two[5]
                level = float(two[10])
                red += [f"{name}, {at} {two[3]}: {fault}, ours louder up to {max(b)[0]:.4f} for {ends[0]:.4f}: {NO_RECORD}"
                        for fault in not_as_without_the_crash(name, at, two, was, now)]
            elif name.startswith("picks a USB output") and same and not over:
                named[QUIETER, name.rsplit(", ", 1)[1]] += 1
                quieter[name.rsplit(", ", 1)[1], under] += 1
            elif told_at_once(one, two) and not under:
                named[AT_ONCE, name] += 1
                level, most = float(one[10]), LOOK_MS
            elif lets_go(one, two) and not under:
                named[LET_GO, name] += 1
            elif not over and as_with_a_later_on(name, step, two, was, now):
                named[HELD_LONGER, name] += 1
            else:
                how = "at the END" if not same else "on the way"
                red.append(f"{name}, {at} {two[3]}: apart {how}, now {ends[1]:.4f} on {two[5]}, 0.9.4 {ends[0]:.4f} on {one[5]}, "
                           f"his {two[12]}; louder for {over} ms, quieter for {under} ms")
                continue
            cause = next(iter(named - named_before))[0]
            if cause in (LEFT_TO_LINUX, AFTER_LINUX):
                level = FOUND[two[5]]
            elif cause == SOUND_BACK:
                level = given_at.setdefault(name, max(sound for sound, _ in b))
            said = FOUND_THERE if cause in (LEFT_TO_LINUX, AFTER_LINUX) else GIVEN_AT if cause == SOUND_BACK else cause
            copy_at = sooner_at(name, ends[0], ends) if one[11].startswith("copy on") and "own sound" not in one[11] else None
            red += held_to(f"{name}, {at} {two[3]}", one[9], two[9], copy_at, said, level, most)
    for (cause, name), count in named.items():
        print(f"NAMED {count} steps, {name}: {cause}")
    tell_bounds()
    for line in red:
        print(f"RED {line}")
    for (system, ms), count in sorted(quieter.items()):
        print(f"QUIETER {count} scenes on {system}: {ms} ms")
    crashes = [name for name in now if name.startswith("a crash first") and not HIS_PICK.match(name)]
    for name in crashes:
        for cause in (SOUND_BACK, NO_RECORD):
            if not named[cause, name]:
                red.append(name)
                print(f"RED {name}: never seen: {cause}")
    print(f"PLAYED {len(was)} told scenes in 0.9.4, {len(now)} now, {equal} steps alike, {len(red)} red")
    return not_compared(was, now) or bool(red)


# A fade held past its own time and a premise that does not hold make the job red by themselves.
at_fault, fading = [], 0
SOURCE = re.compile(r"SOURCE \S+ (.*?) \| to \S+: (.*?), (\d+) ms for real, the next stream (.*)$")


def judge_across():
    """Ours with slow output sets beside 0.9.4 with quick ones: only a scene in which ours does other work can be that pair on one machine."""
    def work(path):
        scenes = collections.defaultdict(list)
        with open(path, encoding="utf-8", errors="replace") as file:
            for line in file:
                if told := SOURCE.search(line):
                    scenes[told[1]].append((told[2], told[4].strip()))
        return scenes
    ones, others = (work(path) for path in sys.argv[1:3])
    counts, apart = collections.Counter(), set()
    for scene in sorted(ones.keys() | others.keys()):
        one, two = ones.get(scene, []), others.get(scene, [])
        if [said for said, _ in one] != [said for said, _ in two]:
            apart.add(scene)
        for at in range(max(len(one), len(two))):
            had, has = (side[at] if at < len(side) else ("not played", "") for side in (one, two))
            counts[f"0.9.4 {had[0]}, now {has[0]}", had[1], has[1]] += 1
    for (said, had, has), count in sorted(counts.items(), key=str):
        print(f"WORK {count} changes of the source: {said}; the next stream in 0.9.4 {had}, now {has}")
    print(f"ACROSS {len(ones.keys() | others.keys())} scenes change the source, ours does other work in {len(apart)}; the others can't be this pair and are left out")
    wrong = not_compared(ones, others) or not ones
    judged = subprocess.run([sys.executable, *sys.argv], env={**os.environ, "AUDIOSYNC_ACROSS": ""}, capture_output=True, text=True, encoding="utf-8")
    for line in judged.stdout.splitlines():
        if line.startswith(("RED ", "NAMED ", "ALIKE ")):
            there = any(scene in line for scene in apart)
            counts[line.split(" ")[0], there] += 1
            if line.startswith("RED "):
                print(f"{'ACROSS' if there else 'NOT THIS PAIR, equal work:'} {line}")
                wrong |= there
    print("ACROSS rows, by verdict and by whether ours does other work: " + "; ".join(f"{one[0]} {one[1]} {count}" for one, count in sorted(counts.items(), key=str) if len(one) == 2))
    wrong |= not judged.stdout or "Traceback" in judged.stderr
    print(judged.stderr[-500:])
    return wrong


def written(path):
    """Each clock row's writes: every one with its time by the WRITES lines, or by the FOLLOW lines the default's done ones alone."""
    whole, part, scenes, read = {}, {}, set(), set()
    with open(path, encoding="utf-8", errors="replace") as log:
        for line in log:
            if seen := re.match(r"WRITES \S+ (.*) \| default \[(.*)\] \| app \[(.*)\]$", line.rstrip()):
                default, apps = ([one for one in side.split(", ") if one] for side in seen.groups()[1:])
                whole[seen[1]] = [one for one in default if one.endswith(" done")], apps, [one for one in default if one.endswith(" refused")]
            elif seen := FOLLOW.match(line.rstrip()):
                if any(is_read for _, is_read in read_log(seen[1], seen[4]) or []):
                    read.add(seen[1])
                moved = [one for side in re.findall(r"the default moved by \[([^\]]*)\]", seen[4]) for one in side.split(" then ")]
                done = [re.match(r"the app (?:sets (\w+) for (\w+)$|clears it,)", one) for one in moved]
                part[seen[1]] = [f"{one[2]} {one[1]}" if one[1] else "Console none" for one in done if one], [], []
            elif seen := re.match(r"(?:BESIDE|WINDOW) \S+ (.*?) \| ", line):
                scenes.add(seen[1])
    return whole or part, bool(whole), scenes | part.keys(), read


GONE_FOR = re.compile(r", the speakers gone for \d+ ms")


def drops_read(path):
    """The rows whose every drop of the speakers the version's own log told while they were gone."""
    seen = collections.defaultdict(list)
    with open(path, encoding="utf-8", errors="replace") as log:
        for line in log:
            if one := re.match(r"GONE \S+ (.*?) \| drop \d+ at \d+ ms, back at \d+ ms, by the app's own log (read|not read) \| ", line):
                seen[one[1]].append(one[2] == "read")
    return seen


def as_with_the_drop_seen(name, ours, was, saw, sees):
    """Ours has read each drop and makes no write but those of 0.9.4's rows of the same scene which read theirs, in their order."""
    seen = [old for old in was if saw.get(old) and all(saw[old])]
    twins = [old for old in seen if GONE_FOR.sub("", old) == GONE_FOR.sub("", name)]
    if not twins and name.startswith("e by Linux"):
        # A row of 0.9.4 whose premise no setup gives is left out; the writes after a drop are the same for an On of any age.
        twins = [old for old in seen if AGE.sub("", GONE_FOR.sub("", old)) == AGE.sub("", GONE_FOR.sub("", name))]
    if not twins or not sees.get(name) or not all(sees[name]):
        return []
    for old in twins:
        left = iter(" ".join(one.split(" ")[:2]) for one in was[old][0])
        # Where he never picked a default, ours clears it where 0.9.4 sets the output it found (DEFAULT-OUT A).
        unset = name.endswith("Linux") and name.startswith(("e by Linux", "the speakers drop"))
        if not all(any(what == there or unset and what == "Console none" and there == "Console desk" for there in left)
                   for what in (" ".join(one.split(" ")[:2]) for one in ours)):
            return []
    return twins


def judge_writes(was_path, now_path):
    """Ours writes the default and an app's output no more often than the 0.9.4 row it must equal; a refused try is told apart."""
    (was, *_), (now, whole, scenes, read) = written(was_path), written(now_path)
    red, kinds, tried = [], collections.Counter(), collections.Counter()
    saw, sees = drops_read(was_path), drops_read(now_path)
    for name in sorted(sees):
        for version, side, read_in in (("0.9.4", was, saw), ("now", now, sees)):
            steps = collections.defaultdict(list)
            for one in side.get(name, [[]])[0]:
                steps[one.split(" in ")[-1].removesuffix(" done")].append(" ".join(one.split(" ")[:4]))
            told = "; ".join(f"{step} [{', '.join(ones)}]" for step, ones in steps.items())
            print(f"DROPS in {version} {name}: seen in its own log {read_in.get(name)}; {told}")
    for name in sorted(was.keys() & now.keys()):
        twins = [was[old] for ms in (3500, 10000) if AGE.search(name) and (old := AGE.sub(f"moved {ms} ms before", name)) in was]
        for at, what in enumerate(("the default", "an app's output")):
            ours, theirs = now[name][at], was[name][at]
            retried = {one.split(" ")[0] for one in now[name][2]} if at == 0 else set()
            if retried and len(theirs) < len(ours) <= len(theirs) + len(retried):
                kinds[what, "as many and the retry of each role refused"] += 1
                continue
            if len(ours) <= len(theirs):
                kinds[what, "fewer" if len(ours) < len(theirs) else "as many"] += 1
                continue
            beside = f"{name}: {what} {len(ours)} times, 0.9.4 {len(theirs)}, with the old change {[len(twin[at]) for twin in twins]}; ours [{', '.join(ours)}], 0.9.4 [{', '.join(theirs)}]"
            if name in read and len(twins) == 2 and all(len(ours) <= len(twin[at]) for twin in twins):
                kinds[what, "more than at the same age, no more than with the change seen, which our own log has read"] += 1
                print(f"WRITES AS WITH THE CHANGE SEEN {beside}")
            elif at == 0 and (seen := as_with_the_drop_seen(name, ours, was, saw, sees)):
                kinds[what, "more than at the same age, the writes of 0.9.4 with the drop seen, by both versions' own logs"] += 1
                print(f"WRITES AS WITH THE DROP SEEN {beside}; the rows it saw: {seen}")
            else:
                kinds[what, "MORE"] += 1
                red.append(f"MORE WRITES {beside}")
        tries = now[name][2]
        tried[len(was[name][2]), len(tries)] += bool(tries or was[name][2])
        last = {}
        for one in tries:
            role, to, ms, on = re.match(r"(\w+) (\S+) at (\d+) ms on (\S*)(?: in .*)? refused", one).groups()
            if to not in ("cable",) and (on != "cable" or int(ms) - last.get((role, to), -1000) < 400):
                red.append(f"A TRY TOO MANY {name}: {one}, the one before it to that output at {last.get((role, to))} ms")
                break
            last[role, to] = int(ms)
    for version, side in (("0.9.4", was), ("now", now)):
        plays = collections.defaultdict(collections.Counter)
        for name in side:
            if re.search(r", play \d+", name):
                done = [" ".join(one.split(" ")[:2]) for one in side[name][0]]
                plays[re.sub(r", play \d+", "", name)][", ".join(done)] += 1
        for row, results in plays.items():
            print(f"REPLAYED in {version} {row}: " + "; ".join(f"{count} plays write [{one}]" for one, count in results.items()))
            if len(results) > 1:
                red.append(f"MORE THAN ONE RESULT in {version}: {row}")
    for (what, kind), count in sorted(kinds.items()):
        print(f"WRITTEN {count} rows, {what}: {kind}")
    for (theirs, ours), count in sorted(tried.items()):
        if count:
            print(f"TRIED {count} rows, refused writes: 0.9.4 {theirs}, now {ours}")
    kind = "every write" if whole else "the default's done writes only, no times, no app and no refused one"
    print(f"WRITES READ in {len(was.keys() & now.keys())} rows of {len(scenes)}, {kind}")
    return red


if os.environ.get("AUDIOSYNC_WRITES"):
    more = judge_writes(*sys.argv[1:3])
    print("\n".join(f"RED {one}" for one in more))
    leave(bool(more))
at_fault += judge_writes(*sys.argv[1:3])
if os.environ.get("AUDIOSYNC_ACROSS"):
    leave(judge_across())
for path in sys.argv[1:3]:
    with open(path, encoding="utf-8", errors="replace") as log:
        for line in log:
            fading += line.startswith("FADING ")
            if (results := re.match(r"RESULTS .*: (\d+) plays, (\d+) results$", line)) and results.groups() != ("20", "1"):
                at_fault.append(line.strip())
            if "UNMET " in line or line.startswith("FADING ") and line.rstrip().endswith(", HELD"):
                at_fault.append(line.strip())
for line in at_fault:
    print(f"RED {line}")
if fading:
    print(f"FADES {fading} seen as he acts, {sum(line.startswith('FADING ') for line in at_fault)} held past their time")
def rows_missing(row, *played):
    """A row a test promised and either version did not print is red."""
    missing, kind = False, row.pattern.split(" ")[0]
    for path, rows in zip(sys.argv[1:3], played):
        with open(path, encoding="utf-8", errors="replace") as log:
            lines = log.readlines()
        left = collections.Counter(line.strip().split(": ", 1)[1] for line in lines if line.startswith("LEFT OUT "))
        for why, count in left.items():
            print(f"LEFT OUT {count} rows, not promised in either version: {why}")
        broken = [line.split("UNMET ", 1)[1].rsplit(": ", 1)[0] for line in lines if line.startswith("UNMET ")]
        slow = [got for line in lines if (got := re.match(r"LET GO (.*) \| to \S+: (\d+) streams .*, (\d+) due .*, (\d+) ms for real$", line)) and int(got[4]) >= 30]
        if slow:
            kept = sum(int(got[2]) <= int(got[3]) and got[1] not in broken for got in slow)
            print(f"LET GO {len(slow)} changes of the source took 30 ms or more for real; {kept} of them let no stream go by the app's own log and are played")
        said = [re.match(r"ROWS (\S+) promised (\d+), played (\d+)", line) for line in lines]
        for one in filter(None, said):
            promised = sum(int(other[2]) for other in filter(None, said))
            short = one[2] != one[3] or promised != len(rows)
            missing |= short
            print(f"{'RED ' if short else ''}ROWS {one[1]}: {one[2]} promised, {one[3]} played, {len(rows)} read")
        told_rows = [(got[1], line) for line in lines if (got := re.search(rf"\b{kind} \d+\.\d+\.\d+ (.*?) \| ", line))]
        for name, line in told_rows:
            if name not in rows:
                print(f"NOT READ {name}: its line begins {line[:40]!r}")
        for name, count in collections.Counter(name for name, _ in told_rows).items():
            if count > 1:
                print(f"NOT READ {name}: {count} lines have this name, and the last one alone is read")
    return missing


CALLED = re.compile(r"CALLED \S+ (.*?, Windows) \| (.*) \| writes \[(.*)\]$")
CALL_LOOK = re.compile(r", \d+ ms after a look|, the app's look [^,]*|, no look of the app due")


def judge_called(was, now):
    """The call's app, the one app and the default end where they do in 0.9.4 with the same look, by no more writes; its row with the look in
    the fade stands beside it. This holds only while both versions look at the app at the same times, so a row whose looks differ is red."""
    looked = [{name: seen[1] for name, side in rows_like(FOLLOW, path).items() if (seen := APP_LOOKS.search(side[-1]))} for path in sys.argv[1:3]]
    wrong, sums = not_compared(was, now), collections.Counter()
    seen = {CALL_LOOK.sub("", name): side for name, side in was.items() if "look in the fade" in name}
    for name in sorted(was.keys() & now.keys()):
        ours, faults = now[name], {}
        steps = dict(one.split(": ", 1) for one in ours[1].split(" | "))
        for which, side in (("0.9.4 with its look in the fade", seen.get(CALL_LOOK.sub("", name))), ("0.9.4 with the same look", was[name])):
            if side is None:
                faults[which] = ["NOT PLAYED"]
                continue
            theirs = dict(one.split(": ", 1) for one in side[1].split(" | "))
            found = [
                f"{'ENDS' if when == 'after the Stop' else 'IS'} ELSEWHERE {when}: {mine}, there {their}"
                for when in ("6 s after the On", "before the Stop", "after the Stop")
                for mine, their in zip(steps[when].split("; "), theirs[when].split("; "))
                if mine != their and (when == "after the Stop" or not mine.startswith("disk"))
            ]
            for app in ("call", "player"):
                mine, their = ([one for one in told[2].split(", ") if one.startswith(app)] for told in (ours, side))
                if len(mine) > len(their):
                    found.append(f"MORE WRITES of the {app}: {len(mine)}, there {len(their)}")
            faults[which] = found
            print(f"BESIDE IT {which}, {name}: {side[1]} | writes [{side[2]}]")
        first, second = faults.values()
        theirs_at, ours_at = (side.get(name, "not told") for side in looked)
        print(f"LOOKED AT THE APP {name}: 0.9.4 [{theirs_at}] ms, now [{ours_at}] ms")
        if theirs_at != ours_at or theirs_at == "not told":
            second = [*second, f"THE LOOKS PART: at [{ours_at}] ms, 0.9.4 [{theirs_at}] ms"]
        wrong |= bool(second)
        what = re.search(r"put on (.*? after the On \w+)", name)[1]
        look = re.search(r"the app's look [^,]*|no look of the app due", name)[0]
        for which, found in faults.items():
            sums[look, what, which, " + ".join(sorted({one.split(":")[0] for one in found})) or "EQUAL"] += 1
        print(f"{'RED' if second else 'EQUAL'} {name}: now {ours[1]} | writes [{ours[2]}]; against the look in the fade [{'; '.join(first) or 'equal'}]; against the same look [{'; '.join(second) or 'equal'}]")
    for (look, what, which, found), count in sorted(sums.items()):
        print(f"SUM {look}: put on {what}: {count} rows against {which}: {found}")
    print(f"CALLED {len(now)} rows read in this version, {len(was)} in 0.9.4")
    wrong |= judge_follow(*(rows_like(FOLLOW, path) for path in sys.argv[1:3]))
    return wrong or not now


def told_louder(spans, at, sound, what):
    """The spans with one 100 ms of them at another sound."""
    rows = [(max(float(sum), 0.0), said.strip(), int(start), int(end)) for start, end, sum, said in re.findall(r"(\d+)-(\d+) ms (-?[\d.]+) ([^;]*)", spans)]
    left = []
    for had, said, start, end in rows:
        if start <= at < end:
            left += [(start, at, had, said), (at, at + 100, sound, what), (at + 100, end, had, said)]
        else:
            left.append((start, end, had, said))
    return "; ".join(f"{start}-{end} ms {had:.4f} {said}" for start, end, had, said in left if end > start)


def follow_faults(ones, others, green, drops):
    """For each kind of piece the judge names a row by, the first such row and the faults that take it past its bound."""
    faults, done = [], set()
    for name in sorted(green & ones.keys() & others.keys()):
        one, two = (side[name][-1].split(" | ") for side in (ones, others))
        old = [ones[row][-1].split(" | ") for ms in (3500, 10000) if (row := AGE.sub(f"moved {ms} ms before", name)) in ones]
        if "the whole system" in name and AGE.search(name) and (step := the_step(one, two, old)):
            at = next(at for at, row in enumerate(rows_of(two[1])) if abs(row[0] - step[1]) < 1e-6)
            faults.append((name, 1, told_louder(two[1], at * 100 + 100, step[1], rows_of(two[1])[at][1]), f"{STEP} IS LONGER THAN 100 MS"))
            break
    for name in sorted(green & ones.keys() & others.keys()):
        one, two = (side[name][-1].split(" | ") for side in (ones, others))
        if one[1:] == two[1:] or "the whole system" not in name or not re.search(r"the last is lost|the speakers drop and return", name):
            continue
        pieces, _, _ = pieces_of(name, one, two, drops)
        theirs, ours = rows_of(one[1]), rows_of(two[1])
        for kind, begins, ends, out in pieces:
            what = f"own sound on {out}"
            inside = next((at * 100 for at in range(begins // 100, min(len(ours), -(-ends // 100))) if what in ours[at][1] and ours[at][0] > theirs[at][0] + 0.002), None)
            if (kind, name[-5:]) in done or inside is None:
                continue
            if kind == "BOTH AT ONCE":
                sum, said = ours[inside // 100]
                if sum <= FOUND[out] + 0.002:
                    continue
                last = re.findall(r"cable at (\d+) ms", DEFAULT_READ.search(two[0])[1])[-1]
                late = DEFAULT_READ.sub(lambda got: got[0].replace(f"cable at {last} ms", f"cable at {int(last) + 600} ms").replace(f"speakers at {last} ms, ", ""), two[0])
                faults.append((name, 1, told_louder(two[1], inside, sum + 0.05, said), "THE COPY ABOVE HIS MASTER"))
                longer = two[1]
                for at in range(int(last) // 100 * 100, int(last) + 600, 100):
                    longer = told_louder(longer, at, sum, said)
                faults.append((name, {0: late, 1: longer}, None, "LONGER THAN ONE LOOK"))
                done.add((kind, name[-5:]))
                continue
            past = next((at for at in range(-(-ends // 100), len(ours)) if theirs[at][0] < FOUND[out] - 0.002
                         and not any(at * 100 + 100 > start and at * 100 < end for _, start, end, _ in pieces)), None)
            if past is not None:
                faults.append((name, 1, told_louder(two[1], inside, FOUND[out] + 0.1, what), "ABOVE THE FOUND LEVEL"))
                faults.append((name, 1, told_louder(two[1], past * 100, FOUND[out], what), "LOUDER OUTSIDE THE PIECES"))
                done.add((kind, name[-5:]))
        if "the speakers drop" in name and name.endswith("Windows") and one[6] != two[6] and "END" not in done:
            faults.append((name, 6, re.sub(r"ends at [\d.]+", "ends at 0.4500", two[6]), "NOT THE END OF 0.9.4 WITH THE DROP SEEN"))
            done.add("END")
    return faults


def sound_in_drops(path):
    """What is heard from the first drop on in every row whose speakers drop and return, as the row's own line tells it: the spans, and the
    computer's own sound counted each 10 ms."""
    told = {}
    for name, side in rows_like(FOLLOW, path).items():
        header, spans, own = side[-1].split(" | ")[:3]
        if "three times" in name:
            told[name] = spans, own
        elif " as the speakers are back" in name:
            heard = re.search(r"in the drop heard \[(.*?)\], (own \[.*?\] until \d+ ms)", header)
            told[name] = (heard[1].replace(", ", "; "), heard[2]) if heard else None
    told.update({name: (side[20], f"own [{side[6]}]") for name, side in rows_like(DROP, path).items()})
    told.update({name: (side[13], f"own [{side[20]}]") for name, side in rows_like(WAIT, path).items()})
    return told


def in_drops(told):
    """For how long the computer's own sound is heard, in ms, for how long by the 100 ms spans, and the loudest of those spans."""
    spans = [heard for heard in map(heard_of, rows_of(told[0])) if "own sound" in heard[1]]
    return total(own_of(told[1]))[0], len(spans) * 100, max((heard[0] for heard in spans), default=0.0)


DROP_LENGTH = re.compile(r", the speakers gone for (\d+) ms|, back after (\d+) ms")


def tell_own_in_drops():
    """A line for each row with drops: how long and how loud the computer's own sound is in them, in ours, in 0.9.4's same row, and in 0.9.4's row
    with the shortest drop that it saw; then the longest and the loudest of the job."""
    sides, saw = [sound_in_drops(path) for path in sys.argv[1:3]], drops_read(sys.argv[1])
    def said(got):
        return f"{got[0]} ms ({got[1]} ms by the 100 ms spans), at most {got[2]:.4f}"
    def length(name):
        return int(next(filter(None, got.groups()))) if (got := DROP_LENGTH.search(name)) else 100
    rows, silent = [], 0
    for name, told in sorted(sides[1].items()):
        if told is None or sides[0].get(name) is None:
            silent += 1
            continue
        alike = [old for old in sides[0] if sides[0][old] and any(saw.get(old, [])) and DROP_LENGTH.sub("", old) == DROP_LENGTH.sub("", name)]
        seen = min(alike, key=length, default=None)
        ours, same = in_drops(told), in_drops(sides[0][name])
        there = in_drops(sides[0][seen]) if seen else None
        rows.append((ours, same, there, name))
        print(f"OWN SOUND IN THE DROPS {name}: now {said(ours)}; 0.9.4 with this drop {said(same)}; "
              + (f"0.9.4 that saw a drop, {length(seen)} ms long, {said(there)}" if seen else "no row of 0.9.4 of this scene saw a drop"))
    if silent:
        print(f"OWN SOUND IN THE DROPS NOT TOLD in {silent} rows: the line says nothing of the time of the drop")
    if rows:
        for what, at in (("LONGEST", 0), ("LOUDEST", 2)):
            ours, same, there, name = max(rows, key=lambda row: (row[0][at], row[3]))
            print(f"OWN SOUND IN THE DROPS, THE {what} of {len(rows)} rows: now {said(ours)}; 0.9.4 with this drop {said(same)}; "
                  f"0.9.4 that saw a drop {said(there) if there else 'none'}: {name}")


def planted_twins(was, now, env):
    """A row taken out of ours, an old twin taken out of 0.9.4's, and an old change 0.9.4 never read: each red, and the last line says why."""
    rows, wrong, count = [rows_like(FOLLOW, path) for path in (was, now)], 0, 0
    kinds = [row for row in (FOLLOW, WAIT, DROP, LAST) if rows_like(row, was).keys() & rows_like(row, now).keys()]
    plants = []
    if kinds:
        name = next(name for name in sorted(rows_like(kinds[0], now)) if CONTROL not in name and name in rows_like(kinds[0], was))
        plants.append((1, name, None, f"RED NOT COMPARED, twin {name} missing in ours"))
    old = [name for name in sorted(rows[0].keys() & rows[1].keys()) if "moved 3500 ms before" in name and "the whole system" in name
           and "read at -" in rows[0][name][-1]]
    if old:
        plants.append((0, old[0], None, f"NOT COMPARED, twin {old[0]} missing"))
    for name in old:
        if rows[0][name][-1].split(" | ")[1:] == rows[1][name][-1].split(" | ")[1:] and beside_the_old(name, rows[0], rows[1][name][-1].split(" | "))[0] == "APART":
            plants.append((0, name, "read at -", f"RED {name}: "))
            break
    for side, name, text, why in plants:
        with open((was, now)[side], encoding="utf-8", errors="replace") as log:
            lines = log.readlines()
        start = re.compile(r"\w+ \d+\.\d+\.\d+ " + re.escape(name) + r" \| ")
        lines = [line.replace(text, "let go at -") if text and start.match(line) else line for line in lines if text or not start.match(line)]
        path = os.path.join(os.path.dirname(now), "planted_twin.txt")
        with open(path, "w", encoding="utf-8") as planted:
            planted.writelines(lines)
        paths = (path, now) if side == 0 else (was, path)
        left = subprocess.run([sys.executable, __file__, *paths], capture_output=True, text=True, encoding="utf-8", env=env)
        os.remove(path)
        said = left.stdout.splitlines()
        count, right = count + 1, left.returncode == 1 and any(why in line for line in said) and said[-1].startswith("WHY RED: ") and "RED lines" in said[-1]
        wrong += not right
        print(f"PLANTED TWIN {why[:200]}: {'red as wanted' if right else 'NOT AS WANTED'}; {said[-1][:120] if said else left.stderr[-300:]}")
    print(f"PLANTED TWINS {count}, {wrong} not as wanted")
    return wrong


def planted_rows(was, now):
    """Faults put into ours, each in a row the judge names: a silence longer than its control, a level above its bound, a sound past its
    piece, another END. The same judge turns each of them red for its own reason."""
    with open(now, encoding="utf-8", errors="replace") as ours:
        lines = ours.readlines()
    env = {**os.environ, "AUDIOSYNC_PLANT": "row"}
    before = subprocess.run([sys.executable, __file__, was, now], capture_output=True, text=True, encoding="utf-8", env=env).stdout.splitlines()
    red = {re.sub(r"^RED (?:[A-Z ]+ )?", "", line) for line in before if line.startswith("RED ")}
    plants, sides = [], [rows_like(WAIT, path) for path in (was, now)]
    for name in sorted(sides[0].keys() & sides[1].keys()):
        one, two = sides[0][name], sides[1][name]
        if "cable at" in two[5] and not one[5] and silent_from(one[19]) == 0 and (ours := silent_from(two[19])) > 0:
            control = max((silent_from(side[19]) for old, side in sides[0].items() if PLACE.sub("", old) == PLACE.sub("", name) and "cable at" in side[5]), default=0)
            plants.append((f"WAIT {{}} {name} |", f"0-{ours} ms 0.0000 nothing local; {ours}-", f"0-{control + 100} ms 0.0000 nothing local; {control + 100}-", "SILENT LONGER THAN THE CONTROL"))
            break
    if heard := next((got[1] for line in before if (got := re.match(r"NAMED HEARD IT GO (.*?): went", line))), None):
        after, drop = rows_like(DROP, now)[heard][21], f"DROP {{}} {heard} |"
        plants.append((drop, after, re.sub(r"^0-(\d+) ms (.*?); \d+-", r"0-1000 ms \2; 1000-", after), "SILENT LONGER THAN THE CONTROL"))
    follows = [rows_like(FOLLOW, path) for path in (was, now)]
    green = {got[1] for line in before if (got := re.match(r"NAMED (.*, (?:Linux|Windows)): ", line))}
    green = {name for name in green if not any(line.startswith(f"{name}:") for line in red)}
    for name, which, text, why in follow_faults(*follows, green, drops_told(now)):
        side = follows[1][name][-1].split(" | ")
        left = [(which if isinstance(which, dict) else {which: text}).get(at, one) for at, one in enumerate(side)]
        plants.append((f"FOLLOW {{}} {name} |", " | ".join(side), " | ".join(left), why))
    wrong = 0
    for start, old, new, why in plants:
        name = start.split("} ", 1)[1][:-2]
        log = os.path.join(os.path.dirname(now), "planted_row.txt")
        with open(log, "w", encoding="utf-8") as planted:
            planted.writelines(line.replace(old, new, 1) if re.match(re.escape(start).replace(r"\{\}", r"\S+"), line) else line for line in lines)
        left = subprocess.run([sys.executable, __file__, was, log], capture_output=True, text=True, encoding="utf-8", env=env).stdout.splitlines()
        os.remove(log)
        there = any(line.startswith(name + ":") for line in red)
        right = not there and any(line.startswith("RED ") and f"{name}: " in line and why in line for line in left)
        wrong += not right
        print(f"PLANTED ROW {why} in {name}: {'red as wanted' if right else 'NOT AS WANTED, red before' if there else 'NOT AS WANTED, still green'}")
    if plants:
        print(f"PLANTED ROWS {len(plants)}, {wrong} not as wanted")
    return wrong + planted_twins(was, now, env)


if os.environ.get("AUDIOSYNC_PLANT") != "row":
    tell_own_in_drops()
if os.environ.get("AUDIOSYNC_PLANT") != "row" and planted_rows(*sys.argv[1:3]):
    at_fault.append("A FAULT PUT INTO A ROW STAYS GREEN")
for row, judge in ((CALLED, judge_called), (WAIT, judge_waits), (DROP, judge_drops), (LAST, judge_lasts), (PLAIN, judge_plain), (ONE_APP, judge_one_app), (REFUSAL, judge_refusals), (CALLS, judge_calls), (FOLLOW, judge_follow), (PAYBACK, judge_payback), (MEANT, judge_meant), (RETRY, judge_retries)):
    ones, others = (rows_like(row, path) for path in sys.argv[1:3])
    if ones or others:
        part = {judge_called: "three moments and the writes, not the whole course", judge_lasts: "how long and how loud over the found level, not the whole course"}
        tell_compared(len(ones), len(others), part.get(judge, "the whole course, each step its rows tell"))
        leave(any([judge(ones, others), rows_missing(row, ones, others), bool(at_fault)]))
if os.environ.get("AUDIOSYNC_PLANT") == "all":
    leave(bool(judge_planted(sys.argv[1], sys.argv[2])))
# How many rows each scene plays in each version, by its own loops.
SCENE_ROWS = {"clock_he_changes_the_source": 128, "clock_the_sender_restarts": 128, "clock_a_key_held_across_a_restart": 128,
              "clock_set_as_the_app_switches": 324, "clock_off_and_on_again": 348, "clock_turned_down_as_it_starts": 38,
              "clock_told_he_unplugs_his_only_speaker": 28, "clock_told_after_a_crash_he_unplugs_his_only_speaker": 112, "clock_told_he_starts_with_none_on_and_the_default_whose_copy_fails": 6,
              "clock_told_auto_connect_brings_a_default_that_fails": 4,
              "clock_told_a_cast_speaker_appears_as_the_default_fails": 6, "clock_told_the_cast_sender_stops_as_the_default_fails": 6, "clock_told_the_default_he_switched_on_never_comes_back": 12, "clock_told_the_default_is_back_under_a_new_id_and_fails": 6,
              "clock_told_he_switches_a_connecting_cast_speaker_off_before_the_refusal_is_told": 10, "clock_told_the_one_app_s_output_on_and_off_again_at_once": 3,
              "clock_ordinary_session": 24, "clock_heard_as_he_moves_the_volume": 64, "clock_turned_between_a_stop_and_a_start": 24,
              "clock_turned_down_while_another_plays": 8, "clock_the_next_sessions_after_a_source_change": 4,
              "clock_turned_after_the_source_changed": 18, "clock_set_between_an_off_and_an_on": 240, "clock_turned_while_one_app_plays": 8,
              "clock_told_three_ons_of_the_headset": 360, "clock_told_he_picks_a_usb_output_and_unplugs_it": 216}


def scene_short(*played):
    """A scene is red unless every row of it was played in both versions."""
    short = False
    for version, path, count in zip(("0.9.4", "now"), sys.argv[1:3], played):
        with open(path, encoding="utf-8", errors="replace") as log:
            tests = {got[1] for line in log if (got := re.match(r"test \S*::(clock_\w+) ", line))}
        unknown = sorted(tests - SCENE_ROWS.keys())
        if unknown:
            print(f"SCENE ROWS in {version}: {count} played, no count is kept for {', '.join(unknown)}")
            continue
        wanted = sum(SCENE_ROWS[test] for test in tests)
        short |= count != wanted
        print(f"{'RED ' if count != wanted else ''}SCENE ROWS in {version}: {wanted} wanted, {count} played: {', '.join(sorted(tests)) or 'no scene named'}")
    return short


AFTER_THE_SWITCH = ("a session whose source he switched ends, and ours puts the level found before Start back at that Stop, Off or quit; "
                    "0.9.4 leaves the one he turned it to")


def switched_and_ended(path):
    """For each row the switch of the source it played, and when the session after it ended, by the app's own clock there."""
    rows = {}
    with open(path, encoding="utf-8", errors="replace") as log:
        for line in log:
            if got := re.match(r"CLOCK \S+ (.*, (?:Linux|Windows)): (.*)$", line.rstrip()):
                row = rows.setdefault(got[1], [None, False, None])
                if said := re.match(r"(\d+) ms: .*, session (true|false), ", got[2]):
                    if row[1] and said[2] == "false" and row[2] is None:
                        row[2] = int(said[1])
                    row[1] |= said[2] == "true"
                elif re.fullmatch(r"\w+", got[2]):
                    row[:] = [got[2], False, None]
    return {name: (switch, ended) for name, (switch, _, ended) in rows.items()}


def course(line):
    """The level of the computer's own sound and of the copy for each 10 ms a BESIDE line tells; 0 where that one doesn't play."""
    there = []
    for level, ms, what in re.findall(r"(-?[\d.]+) for (\d+) ms \((.*?)\)", line):
        there += [(max(float(level), 0.0), "own sound" in what, "copy" in what)] * (int(ms) // 10)
    return there


def louder_stretches(ones, twos):
    """Each run of 10 ms where ours plays louder than 0.9.4, by the computer's own sound or by the copy, and steady in both."""
    runs = []
    for at, (one, two) in enumerate(zip(ones, twos)):
        own = two[1] and two[0] > one[0] * one[1] + 0.002
        copy = two[2] and two[0] > one[0] * (one[1] or one[2]) + 0.002
        if not own and not copy:
            continue
        if runs and runs[-1][1] == at and runs[-1][2:] == [one, two]:
            runs[-1][1] = at + 1
        else:
            runs.append([at, at + 1, one, two])
    return runs


def why_louder(name, was, now, there, switched, run):
    """What names one louder stretch of ours, or why nothing does."""
    begins, ends, one, two = run[0] * 10, run[1] * 10, run[2], run[3]
    level, found = two[0], re.search(r"found ([\d.]+)", name)
    wrote = [float(to) for ms, to in re.findall(r"\((\d+), ([\d.]+)\)", re.search(r"writes \[(.*?)\]", now)[1]) if int(ms) <= begins]
    his = {float(to) for to in re.findall(r"\b(?:his|then|sets|from [\d.]+ to|turned to) ([\d.]+)", name)}
    if level in his and not any(same_level(level, to) for to in wrote) and (one[1] or not two[1]):
        return "HIS", "a level he set, and ours had written none like it by then"
    alone = not one[1] and not one[2] and two[2] and not two[1] and one[0] == level
    if alone and ends - begins <= 400 and name.endswith(", Linux") and end_of(was) == end_of(now):
        return "NAMED", SOONER_COPY
    if held_key(name, was, now) == []:
        return "NAMED", HELD_KEY
    cause, faults = louder_end(name, was, now, there)
    if cause and not faults and (round(level * 100) == end_of(now) or alone and ends - begins <= LOOK_MS):
        return "NAMED", cause
    if alone and ends - begins <= LOOK_MS and name in was_off and name in now_off:
        if noticed_at_once(name, was_off[name], now_off[name], *(default_moves(path).get(name, []) for path in sys.argv[1:3]), was, now) == []:
            return "NAMED", CHANGE_HEARD
    off = OFF_ON.match(name)
    if off and not begins and ends <= LOOK_MS and float(off[2]) == level and writes_of(now)[:1] == [(0, round(level * 100))] and not before_the_look(off, name, there):
        return "NAMED", OFF_IN_FADE
    switch, ended = switched.get(name, (None, None))
    if switch and ended is not None or name.startswith("turned a second after the source changed"):
        faults = []
        if switch not in ("AppToSystem", "SystemToApp"):
            faults.append("NO SWITCH OF THE SOURCE IN THAT SESSION")
        if ended is None or begins < ended:
            faults.append(f"BEFORE THE END OF THE SESSION: from {begins} ms, it ends at {ended} ms")
        if not found or float(found[1]) != level:
            faults.append(f"NOT THE LEVEL FOUND: {level:.2f}")
        put_back = writes_of(now)
        act = min((at for at, to in spans_of(now) if ended is not None and at > ended and (at, to) not in put_back), default=math.inf)
        after = [to for ms, to in put_back if ended is not None and ended <= ms < act]
        if not found or after != [round(float(found[1]) * 100)]:
            faults.append(f"NOT WRITTEN ONCE: from the end of the session to his next act ours writes {after}, found {found and found[1]}")
        return ("RED", "; ".join(faults)) if faults else ("NAMED", AFTER_THE_SWITCH)
    return "RED", "no cause named"


NO_SWITCH = "turned with no source change"


def tell_twins(was, now):
    """The same turn without a change of the source: what each version ends at and writes, for a ruling and not for this judge."""
    for name in sorted(name for name in was.keys() & now.keys() if name.startswith(NO_SWITCH)):
        sides = [f"{version} ends at {end_of(line) / 100:.2f}, writes {[(ms, to / 100) for ms, to in writes_of(line)]}" for version, line in (("0.9.4", was[name]), ("ours", now[name]))]
        print(f"TWIN {'ALIKE' if course(was[name]) == course(now[name]) and writes_of(was[name]) == writes_of(now[name]) else 'APART'} {name}: {'; '.join(sides)}")


def judge_courses(was, now, there, switched):
    """The whole of each row beside 0.9.4: a stretch louder in ours is at a level he set, inside a named bound, or red."""
    told, wrong, by = collections.Counter(), False, collections.defaultdict(list)
    tell_twins(was, now)
    for name in sorted(was.keys() & now.keys()):
        ones, twos = course(was[name]), course(now[name])
        told["rows"] += bool(ones and twos)
        if len(ones) != len(twos) or not ones:
            print(f"RED {name}: {len(ones) * 10} ms told in 0.9.4, {len(twos) * 10} in ours")
            wrong = True
        for run in louder_stretches(ones, twos):
            kind, why = ("TWIN", "") if name.startswith(NO_SWITCH) else why_louder(name, was[name], now[name], there, switched, run)
            told[kind] += 1
            (begins, ends, one, two) = run
            said = f"from {begins * 10} to {ends * 10} ms ours at {two[0]:.2f} ({'own sound' if two[1] else ''}{' and ' if two[1] and two[2] else ''}{'copy' if two[2] else ''}), 0.9.4 "
            said += f"at {one[0]:.2f} ({' and '.join(what for what, plays in (('own sound', one[1]), ('copy', one[2])) if plays) or 'silent'})"
            if kind == "NAMED":
                if why not in by:
                    print(f"FIRST OF ITS NAME {name}: from {begins * 10} ms: {why}")
                by[why].append((two[0] - one[0], (ends - begins) * 10, two[0], one[0]))
                if why == AFTER_THE_SWITCH:
                    print(f"ON THE WAY {name}: {said}; {switched[name][0]}, the session ended at {switched[name][1]} ms")
            elif kind == "RED":
                print(f"RED LOUDER ON THE WAY {name}: {said}: {why}")
                wrong = True
    for why, runs in by.items():
        _, _, level, other = max(runs)
        print(f"NAMED {len(runs)} stretches on the way, at most {level:.2f} where 0.9.4 is at {other:.2f}, {max(run[1] for run in runs)} ms at the longest: {why}")
    print(f"COURSES {told['rows']} rows compared from start to end; louder stretches: {told['HIS']} at a level he set, {told['NAMED']} named, {told['RED']} red, {told['TWIN']} beside a twin")
    return wrong or not told["rows"]


def raised_from(line, begins, by):
    """A BESIDE line with the stretch that holds that ms louder by so much."""
    at = 0
    for got in re.finditer(r"(-?[\d.]+) for (\d+) ms \(", line):
        at += int(got[2])
        if at > begins:
            return f"{line[: got.start()]}{float(got[1]) + by:.2f}{line[got.end(1):]}"
    return line


def scene_plants(was, now):
    """One fault for each bound a scene's row is named by: the line it goes into, the old text and the new, in one log or in both."""
    with open(now, encoding="utf-8", errors="replace") as log:
        lines = [line.rstrip("\n") for line in log]
    green, plants = {}, []
    here = subprocess.run([sys.executable, __file__, was, now], capture_output=True, text=True, encoding="utf-8", env={**os.environ, "AUDIOSYNC_PLANT": "row"})
    for line in here.stdout.splitlines():
        if got := re.match(r"NAMED (.*, (?:Linux|Windows)): ends at .*?: (.*)$", line):
            green.setdefault(got[2], got[1])
    def told_by(kind, name):
        return next((line for line in lines if re.match(rf"{kind} \S+ {re.escape(name)} \| ", line)), "")
    for cause, name in green.items():
        line = told_by("BESIDE", name)
        end = re.search(r"ends at ([\d.]+)", line)
        other = line.replace(end[0], f"ends at {float(end[1]) - 0.01:.2f}")
        if cause == HELD_KEY:
            other = line.replace(end[0], f"ends at {float(end[1]) + 0.01:.2f}")
            plants.append((name, line, other, "NOT HIS STEPS ALONE"))
            plants.append((name, line, line.replace("writes []", "writes [(510, 0.62)]"), "A WRITE OF OURS"))
        elif cause == SET_LAST:
            plants.append((name, line, line.replace("writes [(0, ", "writes [(300, 0.4), (0, "), "NOT HIS LAST LEVEL"))
        elif cause == OFF_IN_FADE:
            far = re.sub(r"picked \d+ ms before", "picked 3050 ms before", name)
            plants += [(name, line, other, "NOT THE LEVEL FOUND"), (far, name, far, "OUTSIDE THE WINDOW")]
            off, on = (int(re.search(words, name)[1]) for words in (r"picked (\d+) ms before", r"On (\d+) ms after Off"))
            if (look := looked_after(was).get(name)) is not None:
                plants += [(name, f"{name} | {look} ms after his pick", f"{name} | {to} after his pick", "OUTSIDE THE WINDOW") for to in (f"{off + on} ms", "never")]
        elif cause == FOUND_SOONER:
            late = re.sub(r"a look \d+ ms after On", "a look 510 ms after On", name)
            plants += [(name, line, other, "NOT THE LEVEL FOUND"), (late, name, late, "OUTSIDE THE WINDOW")]
            plants.append((name.replace(", Linux", ", Windows here"), name, name.replace(", Linux", ", Windows here"), "on Windows both start at once"))
    for line in here.stdout.splitlines():
        if got := re.match(r"ON THE WAY (.*?): from .* ours at ([\d.]+) ", line):
            there, switch = told_by("BESIDE", got[1]), next((line for line in lines if re.fullmatch(rf"CLOCK \S+ {re.escape(got[1])}: (?:AppToSystem|SystemToApp)", line)), "")
            plants.append((got[1], there, there.replace(f"{got[2]} for", f"{float(got[2]) - 0.01:.2f} for"), "NOT THE LEVEL FOUND"))
            plants.append((got[1], switch, switch + " not switched", "NO SWITCH OF THE SOURCE"))
            put_back = re.search(r"writes \[\((\d+), ([\d.]+)\)", there)
            if put_back:
                more = there.replace(put_back[0], f"{put_back[0]}, ({int(put_back[1]) + 100}, {put_back[2]})")
                plants.append((got[1], there, more, "NOT WRITTEN ONCE"))
                plants.append((got[1], there, there.replace(put_back[0], f"{put_back[0]}, ({int(put_back[1]) + 100}, 0.11)"), "NOT WRITTEN ONCE"))
            break
    for line in here.stdout.splitlines():
        if got := re.match(r"FIRST OF ITS NAME (.*?): from (\d+) ms: ", line):
            there = told_by("BESIDE", got[1])
            plants.append((got[1], there, raised_from(there, int(got[2]), 0.07), "LOUDER ON THE WAY"))
            # A row with a SETOFF line has its END held by that line.
            if line.endswith(SOONER_COPY) and got[1] not in set_off(now):
                end = re.search(r"ends at ([\d.]+)", there)
                plants.append((got[1], there, there.replace(end[0], f"ends at {float(end[1]) - 0.1:.2f}"), "LOUDER ON THE WAY"))
    for name in (name for name in beside(now) if not name.startswith(NO_SWITCH)):
        there = told_by("BESIDE", name)
        if (spans := re.findall(r"[\d.]+ for \d+ ms \([^)]*own[^)]*\)", there)) and int(spans[-1].split()[2]) >= 1000:
            last = there.rindex(spans[-1])
            plants.append((name, there, there[:last] + f"{float(spans[-1].split()[0]) + 0.07:.2f}" + there[last + len(spans[-1].split()[0]):], "LOUDER ON THE WAY"))
            break
    for road in ("PlugDrops ", "UnpluggedThenOn "):
        if line := next((line for line in lines if re.match(rf"WRITES \S+ {road}.*gap 300, .*, Windows \| ", line)), None):
            name = re.match(r"WRITES \S+ (.*?) \| ", line)[1]
            plants.append((name, line, re.sub(r"at 8650 ms", "at 8490 ms", line), "MORE THAN ONE LOOK SOONER"))
            there = told_by("SETOFF", name)
            plants.append((name, there, re.sub(r"\| end \S+", "| end 0.99", there), "ANOTHER END"))
        if line := next((line for line in lines if re.match(rf"WRITES \S+ {road}.*HeldKey, gap 300, .*, Linux \| ", line)), None):
            name = re.match(r"WRITES \S+ (.*?) \| ", line)[1]
            there, stood = told_by("SETOFF", name), told_by("BESIDE", name)
            plants += [(name, line, line.replace("at 8650 ms", "at 8490 ms"), "MORE THAN ONE LOOK SOONER"), (name, there, re.sub(r"\| end \S+", "| end 0.99", there), "ANOTHER END"),
                       (name, there, there.replace("own sound on speakers", "own sound on desk"), "LOUDER ELSEWHERE"), (name, stood, stood.replace("writes []", "writes [(2100, 0.74)]"), "ANOTHER WRITE THERE")]
            if road == "PlugDrops ":
                plants.append((name, there, re.sub(r"(\d+00 ms) 0\.1512", r"\1 0.1700", there), "ABOVE HIS LEVEL"))
    for road in ("AppToSystem ", "SystemToApp ", "SourceRefusedThenStart "):
        if line := next((line for line in lines if re.match(rf"BESIDE \S+ {road}at .*gap 300, fade 20, Windows \| ", line)), None):
            plants.append((re.match(r"BESIDE \S+ (.*?) \| ", line)[1], line, line.replace("writes []", "writes [(400, 0.2)]"), "NOT HIS LAST LEVEL"))
    if line := next((line for line in lines if re.search(r"TOLD \S+ a plain day.* \| \d+ he unplugs the speakers \| .*went \[desk at 50 ms\]", line)), None):
        name = re.search(r"TOLD \S+ (.*?) \| ", line)[1]
        plants.append((name, line, line.replace("went [desk at 50 ms]", "went [desk at 150 ms]"), "apart on the way"))
        plants.append((name, line, re.sub(r"(0-400 ms) \S+", r"\1 0.4100", line), "apart on the way"))
    return plants


def crash_plants():
    """A row of the sound given back after a crash with each of its faults, and the same row without one."""
    def row(level="0.4000", out="desk", streams="true", way=None):
        heard = way and f"0-400 ms {way} own sound on {out}; 400-2500 ms {level} own sound on {out}"
        return planted_step(level=level, out=out, streams=streams, heard=heard)
    name, twin, good = "a crash first, Windows", f"{NO_CRASH}, Windows", row()
    plants = (("no fault", good, good, good, None), ("another output in 0.9.4 without it", good, row(out="headset"), good, "NOT AS 0.9.4"),
              ("0.01 lower in 0.9.4 without it", good, row("0.3900"), good, "NOT AS 0.9.4"), ("0.01 lower in ours without it", good, good, row("0.3900"), "NOT AS ours"),
              ("no stream in ours without it", good, good, row(streams="false"), "NOT AS ours"), ("no row without it", good, None, good, "NO ROW"),
              ("0.01 louder on the way", row(way="0.4100"), good, good, "LOUDER ON THE WAY"))
    wrong = 0
    for what, two, *sides, why in plants:
        with contextlib.redirect_stdout(io.StringIO()):
            faults = not_as_without_the_crash(name, 9, two, *({twin: [side]} if side else {} for side in sides))
        right = not faults if why is None else bool(faults) and why in faults[0]
        wrong += not right
        print(f"PLANTED SCENE ROW after a crash, {what}: {'green' if not faults else 'red'}, {'as wanted' if right else 'NOT AS WANTED'}")
    return wrong + linux_twin_plants() + picked_plants() + failed_copy_plants()


def planted_step(act="he unplugs the speakers", at="9", out="desk", level="0.4000", streams="true", heard=None, sound=None, by="nobody", began="cable"):
    """A step as a TOLD line reads, its first field the line itself."""
    sound = sound or f"own sound on {out}"
    return TOLD.search(f"TOLD 0.9.5 planted, Linux | {at} {act} | default {began} then {out}, streams {streams}, engaged false, switched false, "
                       f"held out at the act none, the default moved by [{by}], went [], held out then [], next look 500 ms after | "
                       f"{heard or f'0-2500 ms {level} {sound}'} | ends at {level} {sound}, his 0.0000")


def planted_as_wanted(what, faults, why):
    right = not faults if why is None else any(why in fault for fault in faults)
    print(f"PLANTED SCENE ROW {what}: {'red' if faults else 'green'}, {'as wanted' if right else 'NOT AS WANTED'}")
    return not right


def linux_twin_plants():
    """The Linux row after a crash beside both versions' without one, where Linux moved ours to the headset and 0.9.4 took the desk."""
    name, twin, by = "a crash first, Linux", f"{NO_CRASH}, Linux", "the app clears it, the system chooses headset: the first real one"
    def ours(**parts):
        return planted_step(**{"out": "headset", "level": "0.6000", "by": by, **parts})
    def faults(two=None, there=None, wrote="[]", earlier=None, stands="headset 0.6000, desk 0.4000"):
        before = [planted_step("Off", "8", "cable", "0.3000", sound="copy on speakers") for _ in range(4)]
        two, before[2] = two or ours(), earlier or before[2]
        lines = lambda kind, _, __: {at: wrote if kind == "WROTE" else stands for at in ("8", "9") if wrote}
        with contextlib.redirect_stdout(io.StringIO()):
            return not_as_without_the_crash(name, 9, two, {twin: [before[0], planted_step(by="the app sets desk for Console")]},
                                            {twin: [before[1], there or ours()], name: [before[2], two]}, lines)
    plants = (("no fault", faults(), None), ("another output than ours without it", faults(there=ours(out="desk")), "NOT AS ours"),
              ("0.01 more than ours without it", faults(ours(level="0.6100")), "NOT AS ours"),
              ("an earlier step unlike ours without it", faults(earlier=planted_step("Off", "8", "cable", "0.3100", sound="copy on speakers")), "NOT AS ours WITHOUT THE CRASH at 8"),
              ("moved by the app without it", faults(there=ours(by="the app sets headset for Console")), "APART BY ANOTHER MOVE"),
              ("another level than it stands at", faults(stands="headset 0.5900, desk 0.4000"), "NOT AT ITS OWN LEVEL"),
              ("a level written without it", faults(wrote='["level headset 0.60 at 50 ms"]'), "A LEVEL WRITTEN"), ("no line of the writes", faults(wrote=None), "not printed"))
    return sum(planted_as_wanted(f"after a crash on Linux, {what}", found, why) for what, found, why in plants)


def picked_plants():
    """A scene whose default he picked as it is, 0.9.4 silent after the crash alone, and each way it can end elsewhere."""
    crashed, calm = (f"{crash} crash first, he picked the desk before, Linux" for crash in ("a", "no"))
    good, away, higher = planted_step(), planted_step(out="headset", level="0.6000"), planted_step(level="0.4100")
    silent = planted_step(out="cable", level="0.0000", streams="false", sound="nothing local")
    plants = (("no fault without the crash", calm, good, good, good, None), ("no fault after the crash", crashed, silent, good, good, None),
              ("0.9.4 elsewhere without the crash", calm, away, good, good, "0.9.4 NOT ON HIS PICK"),
              ("ours elsewhere without the crash", calm, good, away, away, "ours NOT ON HIS PICK"),
              ("ours elsewhere after the crash", crashed, silent, away, good, "ours NOT ON HIS PICK"),
              ("ours silent after the crash as 0.9.4 is", crashed, silent, silent, good, "ours NOT ON HIS PICK"),
              ("0.01 higher in ours after the crash", crashed, silent, higher, good, "ours NOT AS WITHOUT THE CRASH"))
    return sum(planted_as_wanted(f"on his pick, {what}", not_on_his_pick(name, {name: [one]}, {calm: [there], name: [two]}), why)
               for what, name, one, two, there, why in plants)


def failed_copy_plants():
    """A default whose copy can't start, by its cause, its system and who switched it on, and each way ours can part from 0.9.4."""
    moved = '["default cable 0.00 at 0 ms", "default speakers 0.00 at 0 ms"], 1 notices'
    OFF, QUIET = 'Off("speakers")', "[], 1 notices"
    linux_by = LEFT_TO_IT[0] + "speakers: the first real one"
    def heard(ms, level="0.3000"):
        return f"0-{ms} ms 0.0000 nothing local; {ms}-8000 ms {level} own sound on speakers"
    def step(**parts):
        return planted_step(**{"act": "On", "at": "2", "out": "speakers", "level": "0.3000", "heard": "0-8000 ms 0.3000 own sound on speakers", **parts})
    def faults(name, one, two, wrote=(moved, moved), stands="speakers 0.3000", premise=("met, as played",) * 2):
        kinds = {"WROTE": wrote, "STANDS": (stands,) * 2, "PREMISE": premise, "ON": ("[]",) * 2}
        lines = lambda kind, side, _: {"2": kinds[kind][side], **{at: said[kind] for at, said in off.items() if kind in said}} if wrote else {}
        sides, off = ([one], [two]), {}
        if name.startswith(FOR_GOOD):
            off = {"3": {"ON": "[]", "WROTE": QUIET, "STANDS": stands}}
            sides = ([one, step(act=OFF, at="3")], [two, step(act=OFF, at="3", streams="false")])
        with contextlib.redirect_stdout(io.StringIO()):
            return copy_that_fails(name, *sides, lines)
    held = lambda **parts: step(**{"out": "cable", "level": "0.0000", "sound": "nothing local", "heard": "0-8000 ms 0.0000 nothing local", **parts})
    on_linux, on_windows, busy, auto = FAILS + "it refuses the format, Linux", FAILS + "it refuses the format, Windows", FAILS + "another app holds it, Windows", AUTO_FAILS + "Linux"
    was, now = step(heard=heard(900), by="the app sets speakers for Console"), step(heard=heard(400), by=linux_by)
    plants = [(f"refused on Linux, {what}", faults(on_linux, was, two, **rest), why) for what, two, rest, why in (
        ("no fault", now, {}, None), ("the stream ended", step(heard=heard(400), by=linux_by, streams="false"), {}, "NO STREAM"),
        ("0.01 higher", step(heard=heard(400, "0.3100"), level="0.3100", by=linux_by), {}, "NOT AT HIS LEVEL"),
        ("louder on the way", step(heard="0-400 ms 0.3100 own sound on speakers; 400-8000 ms 0.3000 own sound on speakers", by=linux_by), {}, "LOUDER"),
        ("silent 100 ms longer", step(heard=heard(1000), by=linux_by), {}, "SILENT"), ("the default never back", held(), {}, "APART at the END"),
        ("given back by the app", step(heard=heard(400), by="the app sets speakers for Console"), {}, "NOT LINUX' OWN CHOICE"),
        ("a level written", now, {"wrote": (moved, '["level speakers 0.30 at 400 ms"], 1 notices')}, "A LEVEL WRITTEN"),
        ("no copy failed", now, {"wrote": ("[], 0 notices", "[], 0 notices")}, "NO COPY FAILED"), ("no line of the writes", now, {"wrote": None}, "NO LINE"))]
    plants += [(f"refused on Windows, {what}", faults(on_windows, step(), two, **rest), why) for what, two, rest, why in (
        ("no fault", step(), {}, None), ("silent for 100 ms", step(heard=heard(100)), {}, "SILENT"),
        ("a late write of the default", step(), {"wrote": (moved, moved.replace("speakers 0.00 at 0 ms", "speakers 0.00 at 500 ms"))}, "ANOTHER WRITE"),
        ("the default left on the silent output", step(), {"wrote": (moved, '["default cable 0.00 at 0 ms"], 1 notices')}, "ANOTHER WRITE"))]
    plants += [(f"held by another app, {what}", faults(busy, one, two), why) for what, one, two, why in (
        ("no fault", held(), held(), None), ("apart on the way", held(), held(heard="0-100 ms 0.3000 own sound on speakers; 100-8000 ms 0.0000 nothing local"), "APART"),
        ("the stream ended in both", held(streams="false"), held(streams="false"), "NO STREAM"), ("the default left in both", step(), step(), "NOT ON THE SILENT OUTPUT"))]
    plants += [(f"brought by auto-connect, {what}", faults(auto, was, two), why) for what, two, why in (
        ("no fault", now, None), ("the stream goes on in 0.9.4 alone", step(heard=heard(400), streams="false"), "APART at the END"), ("the default never back", held(), "APART at the END"))]
    for title in WITH_PREMISE:
        cause = title.removeprefix(FAILS)
        plants += [(f"{cause}, {what}", faults(title + ", Linux", was, two, **rest), why) for what, two, rest, why in (
            ("no fault", now, {}, None), ("the stream ends in ours alone", step(heard=heard(400), by=linux_by, streams="false"), {}, "THE STREAM ENDS IN OURS ALONE"),
            ("0.01 higher", step(heard=heard(400, "0.3100"), level="0.3100", by=linux_by), {}, "NOT AT HIS LEVEL"), ("the default never back", held(), {}, "APART at the END"),
            ("its premise not met in 0.9.4", now, {"premise": ("not met, x", "met, x")}, "PREMISE NOT MET in 0.9.4"), ("its premise not met in ours", now, {"premise": ("met, x", "not met, x")}, "PREMISE NOT MET in ours"))]
    def one_app(where="Windows", title=f"{FOR_GOOD} before its copy is tried, one app, ", wrote=(QUIET, QUIET), on="[]", met="met, x", act=OFF, theirs=None, **ours):
        kinds = {"WROTE": wrote, "STANDS": ("speakers 0.3000",) * 2, "PREMISE": ("met, x", met), "ON": (on, on)}
        with contextlib.redirect_stdout(io.StringIO()):
            return as_in_094(title + where, [step(act=act, **(theirs or {}))], [step(**{"act": act, "streams": "false", **ours})], lambda kind, side, _: {"2": kinds[kind][side]})
    loud = "0-400 ms 0.3100 own sound on speakers; 400-8000 ms 0.3000 own sound on speakers"
    plants += [(f"an end in ours alone, {what}", found, why) for what, found, why in (
        ("at his last Off", one_app(), None), ("at his last Off on Linux", one_app("Linux", CAST_OFF + ", "), None), ("nowhere", one_app(streams="true"), None),
        ("without an Off", one_app(act="Stop"), "THE STREAM ENDS IN OURS ALONE at 2 Stop: not an Off"), ("at the On", one_app(act="On"), "ENDS IN OURS ALONE"),
        ("with another speaker on", one_app(on='["kitchen"]'), "on after it"), ("who is on not printed", one_app(on="not printed"), "on after it"),
        ("elsewhere", one_app(out="cable"), "APART at the END"), ("louder on the way", one_app(heard=loud), "another sound on the way"),
        ("louder with the stream on", one_app(heard=loud, streams="true"), "LOUDER"), ("silent on the way", one_app(heard=heard(100)), "another sound on the way"),
        ("the default written", one_app(wrote=(QUIET, '["default speakers 0.00 at 0 ms"], 1 notices')), "written more"),
        ("a level written with the stream on", one_app(streams="true", wrote=(QUIET, '["level speakers 0.30 at 0 ms"], 1 notices')), "A LEVEL WRITTEN"),
        ("the same write later", one_app(wrote=('["default speakers 0.00 at 0 ms"], 1', '["default speakers 0.00 at 500 ms"], 1')), None))]
    def again(back, title=AGAIN_354, rest="", **more):
        """Order 354's end with one app as the run of 2 Jan printed it: the app's sound back after 2800 ms in 0.9.4, after `back` ms in ours."""
        spans = [f"0-{at} ms 0.0000 nothing local; {put}{at + 100 * bool(put)}-8000 ms 0.3000 own sound on speakers" for at, put in ((2800, ""), (back, rest))]
        return one_app(title=title, theirs={"heard": spans[0]}, **{"heard": spans[1], **more})
    plants += [(f"an end in ours alone, order 354 with one app, {what}", found, why) for what, found, why in (
        ("its sound back sooner", again(300), None), ("its sound back as late", again(2800), None), ("its sound back later", again(2900), "another sound on the way"),
        ("a level put in", again(300, rest="300-400 ms 0.3100 own sound on speakers; "), "another sound on the way"),
        ("a level written", again(300, wrote=(QUIET, '["level speakers 0.30 at 0 ms"], 1 notices')), "A LEVEL WRITTEN"),
        ("without an Off", again(300, act="Stop"), "not an Off"), ("a speaker still on", again(300, on='["kitchen"]'), "on after it"),
        ("in another scene", again(300, title=f"{FOR_GOOD} before its copy is tried, one app, "), "another sound on the way"))]
    plants.append(("one app, its premise not met", ["not played"] if one_app(met="not met, x", act="Stop") is None else None, "not played"))
    def taken(ours, theirs=1):
        return tuple("[" + ", ".join(['"default cable 0.00 at 0 ms", "default desk 0.00 at 500 ms"'] * takes) + "], 1 notices" for takes in (theirs, ours))
    plants += [(f"a default written {what}", faults(title + ", Linux", was, now, wrote=taken(ours)), why) for what, title, ours, why in (
        ("twice as often under a new id", NEW_ID, 2, None), ("a third time under a new id", NEW_ID, 3, "WRITTEN TOO OFTEN"), ("twice as often beside a Cast speaker", WITH_PREMISE[0], 2, "WRITTEN TOO OFTEN"))]
    return sum(planted_as_wanted(f"of a copy that fails, {what}", found, why) for what, found, why in plants)


def planted_scenes(was, now):
    """Each of those faults alone turns its row red for its own reason, and so does a row taken out of both logs."""
    wrong, both = crash_plants() if re.search("a crash first|, it refuses the format|" + "|".join(WITH_PREMISE), str(list(told(now)))) else 0, []
    for path in (was, now):
        with open(path, encoding="utf-8", errors="replace") as log:
            both.append(log.read())
    plants = scene_plants(was, now)
    if name := next(iter(beside(now) or {}), None):
        # Without a count kept for the scene, a row taken out of both can't be seen; one taken out of ours can.
        counted = tests_in(now) <= SCENE_ROWS.keys()
        plants.append((None, name, None, "RED SCENE ROWS in ") if counted else (name, name, "", "RED NOT COMPARED"))
    for name, old, new, why in plants:
        paths = []
        for side, (path, text) in enumerate(zip((was, now), both)):
            paths.append(os.path.join(os.path.dirname(now), f"planted_scene_{side}.txt"))
            with open(paths[-1], "w", encoding="utf-8") as file:
                file.write("".join(line for line in text.splitlines(True) if old not in line) if new is None or not new and side else text.replace(old, new or old))
        left = subprocess.run([sys.executable, __file__, *paths], capture_output=True, text=True, encoding="utf-8", env={**os.environ, "AUDIOSYNC_PLANT": "row"})
        for path in paths:
            os.remove(path)
        right = old != new and any(line.startswith("RED ") and why in line and (name is None or name in line) for line in left.stdout.splitlines())
        wrong += not right
        print(f"PLANTED SCENE ROW {why} in {name or 'the count'}: {'red as wanted' if right else 'NOT AS WANTED'}")
    print(f"PLANTED SCENE ROWS {len(plants)}, {wrong} not as wanted")
    return wrong


PLAYS = re.compile(r"(DEFAULT|COPY) \S+ linux (true|false), (.*), (\w+(?:\(.*?\))?): (.*)$")
PLAYS_STEPS = 544


def where_it_plays(path):
    """Each step of the scenes that follow the computer's own sound: what plays it and how loud, and what the headset's copy does."""
    scenes = collections.defaultdict(list)
    with open(path, encoding="utf-8", errors="replace") as log:
        for line in log:
            if not (got := PLAYS.match(line.rstrip())):
                continue
            kind, linux, name, act, said = got.groups()
            steps = scenes[f"{name}, {'Linux' if linux == 'true' else 'Windows'}"]
            if kind == "COPY":
                gain = re.search(r"plays at gain ([\d.e-]+)", said)
                steps.append([act, float(gain[1]) if gain else 0.0, said.removeprefix("headset ")])
            else:
                plays, level = re.match(r"computer plays (\w+) on \S+ at (-?[\d.e-]+),", said).groups()
                steps[-1] += [float(level) if plays == "true" else 0.0, said]
    return scenes


def judge_where_it_plays(was, now):
    """Every step is 0.9.4's: what is louder in ours comes first, and whatever else parts has no name and is red too."""
    wrong = not_compared(was, now)
    for version, scenes in (("0.9.4", was), ("now", now)):
        played = sum(map(len, scenes.values()))
        wrong |= played != PLAYS_STEPS
        print(f"{'RED ' if played != PLAYS_STEPS else ''}SCENE ROWS in {version}: {PLAYS_STEPS} wanted, {played} played: where_the_computer_plays")
    found = {"LOUDER": [], "PARTS": []}
    for name in sorted(was.keys() & now.keys()):
        if [one[0] for one in was[name]] != [two[0] for two in now[name]]:
            found["PARTS"].append(f"{name}: other steps")
            continue
        for at, (one, two) in enumerate(zip(was[name], now[name]), 1):
            over = [f"{what} {two[part]:.4f} for {one[part]:.4f}" for part, what in ((3, "the computer's own sound"), (1, "the headset's copy"))
                    if two[part] > one[part] + 0.002]
            if over or one != two:
                end = ", the END" if at == len(now[name]) else ""
                found["LOUDER" if over else "PARTS"].append(
                    f"{name}, {at} {two[0]}{end}: {', '.join(over) or 'not louder'}; 0.9.4 {one[4]}, headset {one[2]}; now {two[4]}, headset {two[2]}")
    for kind, rows in found.items():
        for row in rows:
            print(f"RED {kind} {row}")
    print(f"PLAYED {len(now)} scenes of where the computer plays, {len(found['LOUDER'])} steps louder in ours, {len(found['PARTS'])} part otherwise")
    return wrong or any(found.values())


def where_planted(was, now):
    """A level above 0.9.4's, a copy above its own, another output and a step not played each turn the scenes red."""
    import copy
    import io
    from contextlib import redirect_stdout
    name, wrong = min(was), 0
    def change(part, to):
        scenes = copy.deepcopy(was)
        scenes[name][-1][part] = to
        return scenes
    short = copy.deepcopy(was)
    short[name].pop()
    last = was[name][-1]
    for why, ours in (("RED LOUDER", change(3, last[3] + 0.1)), ("RED LOUDER", change(1, last[1] + 0.1)), ("RED PARTS", change(4, "another output")), ("RED SCENE ROWS", short)):
        with redirect_stdout(io.StringIO()) as said:
            judge_where_it_plays(was, ours)
        right = any(line.startswith(why) for line in said.getvalue().splitlines())
        wrong += not right
        print(f"PLANTED SCENE ROW {why} in {name}: {'red as wanted' if right else 'NOT AS WANTED'}")
    return wrong


# Each test that only tells its values, line by line: which lines, and how many one version prints.
LINES = {"a_plain_day": ("LEVEL SLIDER", 300), "ports_a_speaker_moves_between": ("LEVEL", 464), "twin_volume_down_after_a_stop": ("LEVEL", 80),
         "twin_an_output_in_another_port": ("LEVEL", 6), "where_a_volume_ends_after_a_kill": ("LEVEL", 12),
         "a_volume_set_in_a_fade_before_a_kill": ("FADE FILE", 88), "laptop_elsewhere": ("ORDER ACT HEARD", 238)}


def told_lines(path, kinds):
    with open(path, encoding="utf-8", errors="replace") as log:
        return [f"{got[1]} {got[2]}" for line in log if (got := re.match(rf"({kinds.replace(' ', '|')}) \d\S* (.*)$", line.rstrip()))]


CRASH_BACK = ("after a crash with the settings file unread ours gives the computer's sound back to the output it played on before, 0.9.4 leaves it on the "
              "silent one; at his last level there or the lower one a late file owes")


def written_there(path):
    """The levels the app wrote to the output at each step of that scene."""
    with open(path, encoding="utf-8", errors="replace") as log:
        found = (re.match(r"LEFT \S+ (found .*?): (\[.*\])$", line.rstrip()) for line in log)
        return {one[1]: [float(to) for to in re.findall(r"[\d.]+", one[2])] for one in found if one}


def after_the_crash(one, two, wrote):
    """What keeps a line from that cause."""
    words = re.compile(r"FADE found ([\d.]+), usb (\w+), linux \w+, (\S+): desk ([\d.]+), default (\S+)$")
    was, now = words.match(one), words.match(two)
    if not was or not now or was.groups()[:3] != now.groups()[:3]:
        return ["no cause named"]
    faults, his, level = [], 0.34, float(now[4])
    if now[3] not in ("ReadFile", "Polls(4)") or not was[5].endswith(".cable") or not now[5].endswith(".desk"):
        faults.append("NOT THE GIVE-BACK AFTER THE CRASH")
    if level > his + 0.002:
        faults.append(f"ABOVE HIS LAST LEVEL: {level}, his {his}")
    elif not same_level(level, his) and not (now[2] == "false" and same_level(level, float(now[1]))):
        faults.append(f"NEITHER HIS LAST LEVEL NOR THE FOUND ONE OWED: {level}")
    step = two.removeprefix("FADE ").rsplit(": desk ", 1)[0]
    if step not in wrote:
        faults.append("NO LINE SAYS WHAT OURS WROTE THERE")
    elif wrote[step] and (same_level(level, his) or len(wrote[step]) > 1 or not same_level(wrote[step][0], level)):
        faults.append(f"A WRITE OF OURS AT THE GIVE-BACK: {wrote[step]}")
    return faults


NETWORK_AWAY = ("the only speaker on is a network one out of reach or refusing at Start: ours leaves the computer on the silent output until his Stop or the "
                "row's Off and 0.9.4 on the speakers; the same level in both, never louder")
NETWORK_ASKS = "the only speaker on asks for a password: ours isn't running a minute on, 0.9.4 is; the computer's own sound on the same output at the same level"


def network_speaker_away(one, two):
    """Which of the two causes a line of the network speaker's scene has, and what keeps it from it."""
    at_rest = re.compile(r'HEARD (.*), linux (\w+), (a minute on|right after its row is off|a look after its row is off): default Some\("\{0\.0\.0\.00000000\}\.(\w+)"\), '
                         r"speakers at ([\d.]+), running (\w+), as before Start (\w+)$")
    after = re.compile(r"HEARD (.*), linux (\w+): as before Start Some\((\d+)\) ms after a Stop; after an ordinary one Some\((\d+)\) with an output playing, Some\((\d+)\) with one on the network$")
    was, now = at_rest.match(one), at_rest.match(two)
    if was and now and was.groups()[:3] == now.groups()[:3]:
        how, _, when, default, level, running, _ = now.groups()
        cause = NETWORK_ASKS if how == "asks for a password, Start" else NETWORK_AWAY
        wanted = {"a minute on": ("cable", "true"), "right after its row is off": ("cable", "false"), "a look after its row is off": ("speakers", "false")}
        faults = [] if cause == NETWORK_ASKS or how.startswith(("out of reach", "refuses")) else ["NO NETWORK SPEAKER AWAY"]
        if level != was[5]:
            faults.append(f"ANOTHER LEVEL: the speakers read {level}, {was[5]} in 0.9.4")
        if (default, running) != (("speakers", "false") if cause == NETWORK_ASKS else wanted[when]):
            faults.append(f"ours on the {default}, running {running}")
        if (was[4], was[6]) != ("speakers", "true"):
            faults.append(f"0.9.4 on the {was[4]}, running {was[6]}")
        return cause, faults
    was, now = after.match(one), after.match(two)
    if was and now and was.groups()[:2] == now.groups()[:2] and now[1].startswith(("out of reach", "refuses")):
        return NETWORK_AWAY, [] if int(now[3]) <= int(now[5]) else [f"LATER THAN AN ORDINARY STOP: {now[3]} ms, {now[5]} ms with a network speaker"]
    return None, ["no cause named"]


def lines_apart(was, now, wanted):
    """What keeps the two lists from being one and whole."""
    apart = [f"{len(side)} lines in {version}, {wanted} wanted" for version, side in (("0.9.4", was), ("ours", now)) if len(side) != wanted]
    return apart + [f"0.9.4 {one}; now {two}" for one, two in zip(was, now) if one != two]


if line_test := next(iter((tests_in(sys.argv[1]) | tests_in(sys.argv[2])) & LINES.keys()), None):
    kinds, wanted = LINES[line_test]
    was_lines, now_lines = (told_lines(path, kinds) for path in sys.argv[1:3])
    bad, back, left, away = [], 0, written_there(sys.argv[2]), collections.Counter()
    for fault in lines_apart(was_lines, now_lines, wanted):
        one, _, two = fault.removeprefix("0.9.4 ").partition("; now ")
        whys = after_the_crash(one, two, left) if line_test.startswith("a_volume_set_in_a_fade") and two else None
        if line_test == "laptop_elsewhere" and two:
            cause, whys = network_speaker_away(one, two)
            if not whys:
                away[cause] += 1
                print(f"NAMED {two}; 0.9.4 {one.split(': ', 1)[1]}: {cause}")
                for what, other in (("speakers 0.01 higher in ours", two.replace("speakers at 0.3,", "speakers at 0.31,")),
                                    ("ours on the headset", re.sub(r"(default .*\.)\w+(\"\))", r"\1headset\2", two)),
                                    ("back after 60 ms", re.sub(r"(as before Start Some\()\d+", r"\g<1>60", two))):
                    if other != two:
                        caught = bool(network_speaker_away(one, other)[1])
                        print(f"PLANTED {line_test}, {what}: {'red as wanted' if caught else 'NOT RED'}")
                        if not caught:
                            bad.append(f"A FAULT PUT INTO THE LINES STAYS GREEN: {what}")
                continue
        if whys == []:
            back += 1
            print(f"NAMED {two}; 0.9.4 {one.rsplit(', ', 1)[-1]}: {CRASH_BACK}")
            if back == 1:
                for what, other in (("above his last", two.replace("desk 0.", "desk 0.9", 1)), ("another level", re.sub(r"desk [\d.]+", "desk 0.100", two)), ("another output", two.replace(".desk", ".speakers")), ("a write", two)):
                    step = two.removeprefix("FADE ").rsplit(": desk ", 1)[0]
                    caught = bool(after_the_crash(one, two, {step: [0.34, 0.34]})) if what == "a write" else other != two and bool(after_the_crash(one, other, left))
                    print(f"PLANTED {line_test}, {what}: {'red as wanted' if caught else 'NOT RED'}")
                    if not caught:
                        bad.append(f"A FAULT PUT INTO THE LINES STAYS GREEN: {what}")
        else:
            bad.append(fault + (f": {'; '.join(whys)}" if whys else ""))
    for cause, count in away.items():
        print(f"NAMED {count} lines, none skipped: {cause}")
    for fault in bad:
        print(f"RED {fault}")
    for why, ours in (("one line not told", was_lines[:-1]), ("one line with another value", [*was_lines[:-1], "another value"]), ("no line in either", [])):
        caught = bool(lines_apart(was_lines if ours else [], ours, wanted))
        print(f"PLANTED {line_test}, {why}: {'red as wanted' if caught else 'NOT RED'}")
        if not caught:
            print("RED A FAULT PUT INTO THE LINES STAYS GREEN")
            bad.append(why)
    tell_compared(len(was_lines), len(now_lines), "the whole course, every line")
    print(f"PLAYED {line_test}: {len(was_lines)} lines in 0.9.4, {len(now_lines)} in ours, {wanted} wanted, {min(len(was_lines), len(now_lines))} compared, "
          f"{sum(one != two for one, two in zip(was_lines, now_lines))} apart")
    leave(bool(bad) or bool(at_fault))
was_plays, now_plays = where_it_plays(sys.argv[1]), where_it_plays(sys.argv[2])
if was_plays or now_plays:
    bad = bool(was_plays) and bool(where_planted(was_plays, now_plays))
    tell_compared(*(sum(map(len, side.values())) for side in (was_plays, now_plays)), "the whole course, every act")
    leave(judge_where_it_plays(was_plays, now_plays) or bad or bool(at_fault))
was_told, now_told = told(sys.argv[1]), told(sys.argv[2])
was_off, now_off = set_off(sys.argv[1]), set_off(sys.argv[2])
was_beside, now_beside = beside(sys.argv[1]), beside(sys.argv[2])
a_scene = any((was_told, now_told, was_off, now_off, was_beside, now_beside)) and not (windows(sys.argv[1]) or windows(sys.argv[2]))
if a_scene and os.environ.get("AUDIOSYNC_PLANT") != "row" and planted_scenes(*sys.argv[1:3]):
    at_fault.append("A FAULT PUT INTO A SCENE'S ROW STAYS GREEN")
    print(f"RED {at_fault[-1]}")
if a_scene:
    steps = [sum(map(len, side.values())) for side in (was_told, now_told)]
    if scene_short(*(steps if any(steps) else map(len, (was_off, now_off)) if was_off or now_off else map(len, (was_beside, now_beside)))):
        at_fault.append("not every row of the scene was played")
if (was_beside or now_beside) and a_scene and judge_courses(was_beside, now_beside, changed_over(sys.argv[1]), switched_and_ended(sys.argv[2])):
    at_fault.append("a stretch louder than 0.9.4 on the way")
if was_told or now_told:
    late = judge_sounds(sounds(sys.argv[1]), sounds(sys.argv[2]), was_told, now_told)
    asked = judge_asked(was_told, now_told)
    tell_compared(*steps, "the whole course, each 100 ms")
    leave(judge_told(was_told, now_told) or late or asked or bool(at_fault))
was_windows, now_windows = windows(sys.argv[1]), windows(sys.argv[2])
if was_windows or now_windows:
    gaps = judge_unpicked(unpicked(sys.argv[1]), unpicked(sys.argv[2]), was_windows, now_windows)
    tell_compared(len(was_windows), len(now_windows), "the whole course, each 100 ms")
    leave(judge_windows(was_windows, now_windows) or gaps or bool(at_fault))
if was_off or now_off:
    tell_compared(len(was_off), len(now_off), "the whole course, each 10 ms")
    leave(judge_set_off(was_off, now_off, *(defaults_since_the_off(path) for path in sys.argv[1:3])) or bool(at_fault))
was_acts, now_acts = acts(sys.argv[1]), acts(sys.argv[2])
if was_acts or now_acts:
    tell_compared(len(was_acts), len(now_acts), "the whole course, every change")
    leave(judge_acts(was_acts, now_acts) or bool(at_fault))
if was_beside or now_beside:
    # A bad level is a value here; only a scene one version never played is red.
    for name, now_ends in now_beside.items():
        was_ends = was_beside.get(name, "NOT PLAYED")
        print(f"{'EQUAL' if was_ends == now_ends else 'DIFFERS'} {name}")
        print(f"    0.9.4: {was_ends}")
        print(f"    now:   {now_ends}")
    for version, ends in (("0.9.4", was_beside), ("now", now_beside)):
        loud = [name for name, end in ends.items() if "LOUDER" in end]
        print(f"PLAYED {len(ends)} scenes in {version}, {len(loud)} end louder than his last level")
        for name in loud:
            print(f"LOUD {version} {name}")
    wrong = judge_kept(kept(sys.argv[1]), kept(sys.argv[2]))
    was_over, now_over = changed_over(sys.argv[1]), changed_over(sys.argv[2])
    wrong |= judge_off_on(was_beside, now_beside, was_over)
    wrong |= judge_changed(was_over, now_over)
    wrong |= judge_ordinary(ordinary(sys.argv[1]), ordinary(sys.argv[2]))
    ended, was_looks = collections.defaultdict(list), looked_after(sys.argv[1])
    for name, line in now_beside.items():
        there = was_beside.get(name, "")
        ends = [re.search(r"ends at ([\d.]+)", one) for one in (there, line)]
        if name.startswith("switched on, ") and name.endswith(", Windows") and there != line:
            print(f"RED {name}: PARTS ON WINDOWS, where every row is 0.9.4's")
            wrong = True
        if not name.startswith(NO_SWITCH) and ends[1] and float(ends[1][1]) > (float(ends[0][1]) if ends[0] else 0.0) + 0.002:
            why = f"ends at {ends[1][1]}, over 0.9.4's " + (ends[0][1] if ends[0] else "nothing")
            cause, faults = louder_end(name, there, line, was_over)
            if name in was_looks:
                why += f", 0.9.4 looked {was_looks[name]} ms after his pick"
            if cause and not faults:
                ended[cause].append((float(ends[1][1]), float(ends[0][1])))
                print(f"NAMED {name}: {why}: {cause}")
                continue
            print(f"RED {name}: {why}" + (f": {'; '.join(faults)}: {cause}" if cause else ""))
            wrong = True
    for cause, found in ended.items():
        loud, there = max(found, key=lambda one: one[0] - one[1])
        print(f"NAMED {len(found)} scenes, at most {loud:.2f} for {there:.2f}: {cause}")
    wrong |= judge_turned(turned(sys.argv[1]), turned(sys.argv[2]))
    was_next, now_next = next_sessions(sys.argv[1]), next_sessions(sys.argv[2])
    for name, now_reads in now_next.items():
        same = was_next.get(name) == now_reads
        print(f"{'EQUAL' if same else 'RED'} {name}: 0.9.4 {was_next.get(name)}, now {now_reads}")
        wrong |= not same
    tell_compared(len(was_beside), len(now_beside), "the whole course, each 10 ms")
    leave(not_compared(was_beside, now_beside) or wrong or bool(at_fault))


LATE_ROOM = 800
SHORT, WAITED_SHORT, OWN_TIMING = 10_000, 20_000, 40_000
SEVEN = [59, 66, 113, 149, 157, 161, 193]


def clocks(path):
    """The order's clock after each step, and the app's last look by it."""
    steps, model = {}, {}
    with open(path, encoding="utf-8", errors="replace") as log:
        for line in log:
            if got := re.match(r"CLOCK \S+ (\d+) (\w+) (\d+) (\d+) looked (\d+)", line):
                steps[got[1], got[2], int(got[3])] = int(got[4]), int(got[5])
            elif got := re.match(r"  MODEL (\d+), step (\d+): (.*)", line):
                model.setdefault(got[1], f"the test's book is red at step {got[2]}: {got[3]}")
    return steps, model


def with_the_gate_undone(path):
    """That side's lines alone, as a file of its own."""
    alone = path + ".ungated"
    with open(path, encoding="utf-8", errors="replace") as log, open(alone, "w", encoding="utf-8") as file:
        file.writelines(line.removeprefix("UNGATED ") for line in log if line.startswith("UNGATED "))
    return alone


def late_levels(key, sides, times):
    """Each level he set where a copy played, less than 800 ms before a Stop, a quit or that output's Off."""
    acts = [step[0] for step in sides[0]]
    for at, act in enumerate(acts):
        if not (got := re.match(r"DeviceLevel\((\d+), ([\d.]+), (\w+)\)", act)):
            continue
        i = int(got[1])
        id = IDS[i] if i < 2 else sides[0][at][1].rsplit(".", 1)[-1]
        if i == 2:
            id = next((one for one in IDS[2:] if any(one in side[at][3] for side in sides)), "desk")
        if id not in IDS or not any(id in side[at][3] for side in sides):
            continue
        for end in range(at + 1, len(acts)):
            if acts[end].startswith(f"DeviceLevel({i},") or times[0][(*key, end)][0] - times[0][(*key, at)][0] > LATE_ROOM:
                break
            if acts[end] in ("Stop", "Quit(true)", "Quit(false)") or re.fullmatch(rf'Off\(".*\.{id}"\)', acts[end]):
                yield at, end, id, float(got[2]), got[3] == "true"
                break


def next_level(side, end, id):
    """The step in which a copy plays on the output again, and the level it reads there."""
    return next(((at, side[at][2][IDS.index(id)]) for at in range(end + 1, len(side)) if id in side[at][3]), (None, None))


def over(level, than):
    return f"{20 * math.log10(max(level, 1e-9) / max(than, 1e-9)):+.1f} dB"


def held_by_the_rule(ours, old, his):
    """What goes to the maintainer's side with its values, and is no fault of the test's book."""
    if ours is None or old is None:
        return "PLAYED AGAIN IN ONE ONLY" if ours is not old else None
    if ours > old + 0.002:
        return "LOUDER THAN 0.9.4 AND OVER HIS LEVEL" if ours > his + 0.002 else "LOUDER THAN 0.9.4, NOT OVER HIS LEVEL"
    if ours < old - 0.002 and abs(old - his) < 0.002:
        return "SILENT OR QUIETER WHERE 0.9.4 PLAYS HIS LEVEL"
    return None


NAMES = ("ours", "ours with the gate undone", "0.9.4")


def late_rows(orders, times, memos, model):
    """One line per level, three columns; what the rule holds; the levels played again."""
    faults, held, played = [], {}, {}
    for key in sorted(orders, key=lambda key: int(key[0])):
        sides, system = orders[key], "Linux" if key[1] == "true" else "Windows"
        for at, end, id, his, told in late_levels(key, sides, times):
            began, ended = (times[0][(*key, step)][0] for step in (at, end))
            said, levels = [], []
            for name, side, time, memo in zip(NAMES, sides, times, memos):
                look = time[(*key, end - 1)][1] - began
                kept = [memo[(*key, step)][2].get(id) for step in (end - 1, end)]
                step, level = next_level(side, end, id)
                levels.append(level)
                if WAITED_SHORT <= int(key[0]) < OWN_TIMING and look <= 0:
                    faults.append(f"NO LOOK BETWEEN {key[0]} {system} step {at + 1}: {name} never looked between his level and the act")
                start = "never plays there again" if level is None else f"next plays {level:.2f} in step {step + 1}, {over(level, his)} of his"
                said.append(f"{name}: {'looked' if look > 0 else 'last looked'} {abs(look)} ms {'after' if look > 0 else 'before'} it, "
                            f"remembers {kept[0]} then {kept[1]}, {start}, END{side[-1][2][IDS.index(id)]:.2f}")
            again = sum(step[0].startswith("DeviceLevel(") for step in sides[0][end:])
            verdict = held_by_the_rule(levels[0], levels[2], his)
            keyed = verdict and "LOUDER" in verdict and next_level(sides[0], end, id)[0]
            if keyed and (later := set_last(list(zip(sides[2], sides[0]))[: keyed + 1], 1).get(IDS.index(id))) and later[1] > at + 1 and later[0] == levels[0]:
                print(f"LATER LEVEL OF HIS {key[0]} {system}: the {later[0]:.2f} ours plays in step {keyed + 1} is the one he set on the {id} in step {later[1]}")
                verdict = None
            where = f"{key[0]} {system} step {at + 1}"
            print(f"LATE LEVEL {where}: he sets the {id} to {his}, {'told' if told else 'untold'}, {ended - began} ms before "
                  f"{sides[0][end][0].split('(')[0]}: {verdict or 'NOT LOUDER THAN 0.9.4'} | {' | '.join(said)} | "
                  f"{again} levels set after | {model.get(key[0], 'the test book is green')}")
            if verdict:
                held[key[0]] = verdict
                faults.append(f"HELD {where}: {verdict}: ours {levels[0]}, 0.9.4 {levels[2]}, his {his}")
            if WAITED_SHORT <= int(key[0]) < OWN_TIMING:
                played.setdefault(int(key[0]), []).append((levels, his))
                for name, level in ((NAMES[0], levels[0]), (NAMES[2], levels[2])):
                    if (level is None and int(key[0]) < 30_000) or (level is not None and abs(level - his) >= 0.002):
                        faults.append(f"PAST THE LOOK {where}: {name} next plays the {id} at {level}, he set {his}")
            elif int(key[0]) >= SHORT:
                played.setdefault(int(key[0]), []).append((levels, his))
    return faults, held, played


def the_rule(played, held):
    """The 7 with the any-order test's own timing: red here, and the same in 0.9.4."""
    lines, faults = [], []
    for seed in SEVEN:
        own = [(levels[0], levels[2], his) for levels, his in played.get(OWN_TIMING + seed, [])]
        lost = [(ours, was, his) for ours, was, his in own if ours is not None and abs(ours - his) >= 0.002]
        if verdict := held.get(str(OWN_TIMING + seed)):
            lines.append(f"RULE {seed}: HELD, {verdict}")
        elif not own:
            faults.append(f"RULE {seed}: his level was not set before the act with the test's own timing")
        elif not lost:
            faults.append(f"RULE {seed}: NOT REPRODUCED, ours plays his level with the test's own timing: {own}")
        elif apart := [one for one in lost if abs(one[0] - one[1]) >= 0.002]:
            faults.append(f"RULE {seed}: PARTS from 0.9.4 with the test's own timing (ours, 0.9.4, his): {apart}")
        else:
            lines.append(f"RULE {seed}: the same in 0.9.4 with the test's own timing (ours, 0.9.4, his): {lost}")
    return lines, faults


def look_every(name):
    """How often that version's app looks by itself, from the lines of its code."""
    ref, view = "v0.9.4" if name == "0.9.4" else os.environ.get("GITHUB_SHA", "HEAD"), "desktop/src/view.rs"
    code = subprocess.run(["git", "show", f"{ref}:{view}"], capture_output=True, text=True, encoding="utf-8").stdout
    lines = [f"{view}:{at} {line.strip()}" for at, line in enumerate(code.splitlines(), 1)
             if "const POLL_INTERVAL" in line or ".start(TimerMode::Repeated, POLL_INTERVAL" in line]
    if len(lines) != 2:
        return None
    return "its own look: " + ", ".join(lines)


def tell_late_levels():
    paths = with_the_gate_undone(sys.argv[2]), sys.argv[1]
    (now_times, model), (free_times, _), (was_times, _) = (clocks(path) for path in (sys.argv[2], *paths))
    if not free_times:
        return []
    free, _ = read(paths[0])
    times, memos = (now_times, free_times, was_times), (now_memo, memory(paths[0]), was_memo)
    orders = {key: (new[key], free[key], old[key]) for key in new.keys() & free.keys() & old.keys()
              if len({tuple(step[0] for step in side[key]) for side in (new, free, old)}) == 1}
    faults, held, played = late_rows(orders, times, memos, model)
    if len(orders) != len(new):
        faults.append(f"three columns in {len(orders)} orders of {len(new)}")
    for name in NAMES:
        every = look_every(name)
        print(f"LOOKS {name}: {every}")
        if not every:
            faults.append(f"THE LOOK'S INTERVAL IS NOT IN THE CODE of {name}")
    print("LOOKS the rig: only in a wait and at the acts that end with a look, not every 500 ms")
    if any(SHORT <= int(key[0]) for key in orders):
        lines, wrong = the_rule(played, held)
        print("\n".join(lines))
        faults += wrong
        his = {seed: [([level] * 3, level) for _, level in ones] for seed, ones in played.items()}
        caught = sum("NOT REPRODUCED" in one for one in the_rule(his, {})[1])
        print(f"PLANTED his level played again in all 7: {caught} not reproduced")
        if caught != sum(OWN_TIMING + seed in played for seed in SEVEN):
            faults.append("HIS LEVEL PLAYED AGAIN COUNTS AS REPRODUCED")
        never = [{step: (now, 0) for step, (now, _) in one.items()} for one in times]
        with contextlib.redirect_stdout(io.StringIO()):
            caught = sum(one.startswith("NO LOOK BETWEEN") for one in late_rows(orders, never, memos, model)[0])
        print(f"PLANTED no look after his level: {caught} faults")
        if not caught:
            faults.append("NO LOOK AFTER HIS LEVEL STAYS GREEN")
        high = {key: ([(*step[:2], [level * 2 for level in step[2]], *step[3:]) for step in one], *rest)
                for key, (one, *rest) in orders.items()}
        with contextlib.redirect_stdout(io.StringIO()):
            caught = late_rows(high, times, memos, model)[0]
        print(f"PLANTED ours twice as high: {len(caught)} faults against {len(faults)}")
        if len(caught) <= len(faults):
            faults.append("OURS TWICE AS HIGH STAYS GREEN")
    print(f"LATE LEVELS {len(orders)} orders, {len(faults)} red")
    return faults


(old, was_said), (new, now_said) = read(sys.argv[1]), read(sys.argv[2])
named, defaults, red = collections.Counter(), collections.Counter(), []
starts, products, quieter, zoned = (collections.Counter() for _ in range(4))
was_memo, now_memo = memory(sys.argv[1]), memory(sys.argv[2])
was_leaves, now_leaves = leavings(sys.argv[1]), leavings(sys.argv[2])
was_moved_by, now_moved_by = movers(sys.argv[1]), movers(sys.argv[2])
now_clock = clocks(sys.argv[2])[0]
was_ages, now_ages = ages_at(sys.argv[1]), ages_at(sys.argv[2])
picked_sources = [{seed: said for line in open(path, encoding="utf-8", errors="replace") if line.startswith("SOURCE ") for _, _, seed, said in [line.rstrip().split(" ", 3)]}
                  for path in sys.argv[1:3]]
was_real, now_real = reals(sys.argv[1]), reals(sys.argv[2])
fallen, explained, by_ruling, pick_times = set(), {}, {}, collections.defaultdict(list)
holes, compared = collections.defaultdict(list), 0
heard_by, heard_starts = collections.defaultdict(set), 0
heard_steps = collections.Counter()
was_disk, now_disk = disks(sys.argv[1]), disks(sys.argv[2])
held_orders, held_steps = set(), 0
was_chose, now_chose = choices(sys.argv[1]), choices(sys.argv[2])
levelled, chose, back_in_the_wait = {}, collections.Counter(), set()
asserted, broken = collections.defaultdict(list), collections.defaultdict(set)
systems = collections.Counter(linux for _, linux in old)
red += tell_late_levels()
both = [(key, list(zip(old[key], new[key]))) for key in old if key in new]
ended, seen = orders_end(both, ends_at_the_off)
red += ended
print(f"ENDS IN OURS ALONE in {len(both)} orders: {dict(seen)}")
# One end more, at the first step that streams in both with an act that is no Off.
for key, steps in both:
    if at := next((at for at, pair in enumerate(steps) if at and pair[0][6] and pair[1][6] and not pair[1][0].startswith("Off(")), None):
        cut = [*steps[:at], (steps[at][0], (*steps[at][1][:6], False, *steps[at][1][7:]))]
        caught = orders_end([(key, cut)], ends_at_the_off)[0][-1:]
        print(f"PLANTED ORDER {key}, its stream ended at step {at + 1}, {steps[at][1][0]}: {'red as wanted' if caught else 'NOT RED'}")
        red += [] if caught else ["AN END WITHOUT AN OFF STAYS GREEN"]
        break
red += [f"only 0.9.4: {line}" for line in was_said - now_said]
red += [f"only now: {line}" for line in now_said - was_said]
if hole := os.environ.get("AUDIOSYNC_PLANT"):
    key, *_, name = PLANTS[hole]
    if name:
        EARNED[key] = name
RETURNS = "outputs_that_stop_leave_and_return"


def as_drawn(side):
    """That scene's acts in the words of the drawn orders: outputs by number, his key by the level it gave."""
    told = []
    for step in side:
        act, i = step[0], next((i for i, id in enumerate(IDS) if f'.{id}"' in step[0]), None)
        if got := re.match(r"(Unplug|DefaultNow)\(", act):
            act = f"{got[1].removesuffix('Now')}({min(i, 2)})"
        elif got := re.match(r"Level\(.*, ([\d.]+)\)", act):
            act = f"DeviceLevel({min(i, 2)}, {got[1]}, false)"
        elif act.startswith("PlugAt("):
            act = act.replace("PlugAt(", "Plug(")
        elif act.startswith("Port("):
            act = f'Plug("}}.{IDS[2] if step[2][2] >= 0 else IDS[3]}", {act[5:-1]})'
        elif act.startswith("KeyDown") and (on := next((n for n, id in enumerate(IDS) if step[1].endswith("." + id)), None)) is not None:
            act = f"DeviceLevel(3, {step[2][on]}, false)"
        told.append((act, *step[1:]))
    return told


LEFT, PLUGGED = "Linux, left to it by the app,", "the system, as an output was plugged in,"
MOVERS = {"the app clears it": LEFT, "the default is unplugged": "the system, as it was unplugged,", "an output is plugged in": PLUGGED}
# Each way a step of that scene may part, every one held by what its rows print.
NEVER_PICKED = "he never picked a default in this order, and Linux, to which the app left it, moved it; " + LINUX_PICKS
OWN_IS_BACK = "his own output is back, and ours plays there at its own level, while 0.9.4 stays on the one its app set as it was away"
PUT_BACK_IN_BOTH = "the output he had is plugged in and Linux, to which ours left the default, moves to it; both versions put his last level from before Start back there"
FOLLOWS = ("the default was another output right before both versions took the silent one, after Linux' own move, and each keeps its copy off the one it was; "
           "each copy at its output's own level times 0.9.4's gain")
KEPT_AWAY = "ours keeps the network speaker on over the quit and it isn't playing, so the computer stays on the silent output until his Stop or its Off; 0.9.4 forgets it"
LAST_OFF = "on Linux ours ends the stream at the last speaker's Off, 0.9.4 at its next look; the same default, outputs and levels"
ONE_LOOK = "on Windows ours is back on the silent output at once after the output changed its port, 0.9.4 at its next look; the same copy and the same END"
NETWORK_ID = re.compile(r"[0-9A-F]{12}")


def printed_by(path, pattern):
    """What each step of that scene prints on that line, by order and step."""
    rows = collections.defaultdict(dict)
    with open(path, encoding="utf-8", errors="replace") as log:
        for line in log:
            if got := re.match(pattern, line.rstrip()):
                rows[got[1], got[2]][int(got[3])] = got.groups()[3:]
    return rows


def default_of(side):
    return side[1].split(".")[-1]


def still(side):
    """What both versions have to agree on beside the default and whether a stream runs."""
    return side[2], side[3], side[7]


def plugged_back(key, steps, at):
    """Whether Linux moved ours to the output he had as it was plugged in, where both versions put his own level from before Start back."""
    (was, now), last = steps[at], next((one for one in reversed(now_moved_by.get(key[0], ())) if one[0] <= at), None)
    if last is None or last[1] != PLUGGED or last[2] != default_of(now):
        return [(False, f"the last move of ours is {last}, not the system's as an output was plugged in")]
    p, i = last[0], IDS.index(last[2])
    before = [one for one in now_moved_by[key[0]] if one[0] < p]
    wrote = [puts_there(memos, key, p, i) for memos in (was_memo, now_memo)]
    level, his = now[2][i], set_last(steps[:p], 1).get(i)
    started = his and next((j for j in range(his[1] - 1, p) if steps[j][1][6]), None)
    later = [j + 1 for j in range(p + 1, at + 1) for memos in (was_memo, now_memo) if puts_there(memos, key, j, i)]
    return [
        (True, f"moved to the {IDS[i]} by {last[1]} at step {p + 1}"),
        (bool(before) and before[-1][1] in (LEFT, PLUGGED), f"the move before it by {before[-1][1] if before else 'nobody'}"),
        (wrote[0] == wrote[1] and len(wrote[0]) == 1 and same_level(level, wrote[0][0]) and same_level(was[2][i], level),
         f"the {IDS[i]} reads {level}, 0.9.4 wrote {wrote[0]} there at step {p + 1}, ours {wrote[1]}"),
        (bool(his) and started is not None and not steps[his[1] - 1][1][6] and same_level(level, his[0]),
         f"his last level there is {his[0]} of step {his[1]}, the next stream from step {started + 1 if started is not None else 'none'}" if his else "he set no level there"),
        (not later and [one[2] for one in steps[at]][0] == now[2], f"written again at step {later[0]}" if later else "no write after it, every level the same"),
    ]


def follows(key, steps, at, by_linux):
    """Whether only the copies part, each version keeping its own off the output its default was right before it took the silent one."""
    sides, before = steps[at], []
    for n, moves in enumerate((was_moved_by, now_moved_by)):
        there = [one for one in moves.get(key[0], ()) if one[0] == at]
        if not there or there[-1][1:] != ("the app", "cable"):
            return [(False, "a version doesn't take the silent output at this step")]
        before.append(there[-2][2] if len(there) > 1 else default_of(steps[at - 1][n]))
    wanted = [{id for i, id in enumerate(IDS) if side[2][i] >= 0 and id != out and any(on.endswith("}." + id) for on in side[5])} for side, out in zip(sides, before)]
    gains = [set(side[7].values()) for side in sides]
    theirs = gains[0] or {gain for was, _ in steps[:at] for gain in was[7].values()}
    wrote = [[(id, level) for id, level in memos.get((*key, at), ([],))[0]] for memos in (was_memo, now_memo)]
    return [
        (before[0] != before[1] and at - 1 in by_linux, f"right before it 0.9.4's default was the {before[0]}, ours the {before[1]}, {'by the move named at step ' + str(at) if at - 1 in by_linux else 'by no named move'}"),
        ([set(side[3]) for side in sides] == wanted, f"0.9.4's copy on {sorted(sides[0][3])}, ours on {sorted(sides[1][3])}; on and there without that output {sorted(wanted[0])} and {sorted(wanted[1])}"),
        (gains[1] <= theirs, f"gains {sorted(gains[1])}, 0.9.4's {sorted(theirs)}"),
        (sides[0][2] == sides[1][2] and wrote[0] == wrote[1] and sides[0][6] == sides[1][6], f"levels {sides[0][2]} and {sides[1][2]}, writes {wrote[0]} and {wrote[1]}"),
    ]


def kept_away(key, steps, at, network):
    """Whether ours stays on the silent output for a network speaker that was on before the quit and isn't playing."""
    was, now = steps[at]
    on = lambda side: {one for one in side[5] if NETWORK_ID.fullmatch(one)}
    quit_at = max((j for j in range(1, at + 1) if steps[j][1][0].startswith(("Quit", "Kill"))), default=None)
    if quit_at is None or not on(now) or on(was):
        return [(False, "no network speaker that a quit leaves on in ours alone")]
    plays = network.get(key, {}).get(at)
    return [
        (all(on(side) == on(now) for side in steps[quit_at - 1]) and all(on(pair[1]) == on(now) for pair in steps[quit_at:at]),
         f"on in both before the {steps[quit_at][1][0]} of step {quit_at + 1} and in ours since"),
        (plays == ("",), f"{'NO LINE SAYS WHETHER IT PLAYS' if plays is None else 'it plays: ' + plays[0] if plays[0] else 'it plays nothing'}"),
        (default_of(now) == "cable" and not now[3] and now[2] == was[2], f"ours on the {default_of(now)}, its copy on {now[3]}, levels {was[2]} and {now[2]}"),
    ]


def last_off(key, steps, at):
    was, now = steps[at]
    if not now[0].startswith("Off(") or (was[6], now[6]) != (True, False) or default_of(was) != default_of(now):
        return [(False, "not an Off that ends the stream in ours first")]
    return [(key[1] == "true", "on Linux" if key[1] == "true" else "ON WINDOWS"),
            (not now[5], f"on in ours after it: {sorted(now[5])}"), (still(was) == still(now), "the same copies and levels"),
            (at + 1 < len(steps) and steps[at + 1][0][1:] == steps[at + 1][1][1:], "the next step is the same in both")]


def one_look(key, steps, at, waited):
    was, now = steps[at]
    if not now[0].startswith("Plug(") or default_of(now) != "cable" or default_of(was) == "cable" or was[6] != now[6]:
        return [(False, "not a port in which ours alone is on the silent output")]
    ms = waited.get(key, {}).get(at)
    return [(key[1] == "false", "on Windows" if key[1] == "false" else "ON LINUX"), (still(was) == still(now), "the same copies and levels"),
            (bool(at) and steps[at - 1][0][1:] == steps[at - 1][1][1:] and at + 1 < len(steps) and all(one[1:] == two[1:] for one, two in steps[at + 1:]), "the same a step before and at every step after"),
            (ms is not None and int(ms[0]) <= LOOK_MS, f"{ms[0] if ms else 'NO PRINTED'} ms after the act")]


def why_it_parts(key, steps, at, by_linux, network, waited):
    """The cause of a step that parts, with each assert read; or none, with what every cause that nearly fits misses."""
    (was, now), missed = steps[at], []
    theirs, ours = hears(was), hears(now)
    loud = max(ours.values(), default=0.0) > max(theirs.values(), default=0.0) + 5e-4 or any(level > theirs.get(id, 0.0) + 5e-4 for id, level in ours.items())
    good, why = linux_picks(key, steps, at, True, True)
    picked = [j + 1 for j in range(at + 1) if steps[j][1][0].startswith("Default(")]
    if good:
        return (LINUX_PICKS if picked else NEVER_PICKED), f"{why}; {f'he picks a default at step {picked[0]}' if picked else 'no pick of his in the order'}", loud, missed
    for cause, asserts in ((OWN_IS_BACK, own_back(key, steps, at, True) if loud and default_of(now) != "cable" else []),
                           (PUT_BACK_IN_BOTH, [] if loud else plugged_back(key, steps, at)), (FOLLOWS, follows(key, steps, at, by_linux)),
                           (KEPT_AWAY, [] if loud else kept_away(key, steps, at, network)), (LAST_OFF, [] if loud else last_off(key, steps, at)),
                           (ONE_LOOK, [] if loud else one_look(key, steps, at, waited))):
        if asserts and all(held for held, _ in asserts):
            return cause, "; ".join(said for _, said in asserts), loud, missed
        if asserts and (asserts[0][0] or cause == OWN_IS_BACK):
            missed.append((cause, "; ".join(("" if held else "NOT ") + said for held, said in asserts)))
    return None, why, loud, missed


def returns_planted(key, steps, at, cause, by_linux, network, waited):
    """Faults put into a named step, and whether each takes its name away."""
    was, now = steps[at]
    changed = lambda pair, j=at: [*steps[:j], pair, *steps[j + 1:]]
    lost = lambda rows, by=by_linux, net=network, ms=waited: why_it_parts(key, rows, at, by, net, ms)[0] != cause
    sounding = next((i for i, id in enumerate(IDS) if id in now[3] or default_of(now) == id), 0)
    higher = [level + 0.01 * (one == sounding) for one, level in enumerate(now[2])]
    faults = {"ours 0.01 higher there": lost(changed((was, (*now[:2], higher, *now[3:]))))}

    def with_memo(memos, j, puts):
        kept = memos.get((*key, j))
        memos[(*key, j)] = (puts, {}, {})
        try:
            return lost(steps)
        finally:
            memos[(*key, j)] = kept

    def with_mover(moves, n, one):
        kept, moves[key[0]][n] = moves[key[0]][n], one
        try:
            return lost(steps)
        finally:
            moves[key[0]][n] = kept

    last = max((n for n, one in enumerate(now_moved_by.get(key[0], ())) if one[0] <= at), default=None)
    if cause in (LINUX_PICKS, NEVER_PICKED):
        i = IDS.index(default_of(now))
        faults["his pick there"] = lost(changed(tuple((f"Default({min(i, 2)})", *side[1:]) for side in (was, now))))
        faults["moved by the app"] = with_mover(now_moved_by, last, (now_moved_by[key[0]][last][0], "the app", IDS[i]))
        faults["a write of ours there"] = with_memo(now_memo, at, [(IDS[i], now[2][i] + 0.01)])
        back = next((j for j in range(at, 0, -1) if steps[j - 1][1][2][i] < 0 <= steps[j][1][2][i]), None)
        if back is not None:
            faults["its level at the replug written by ours alone"] = with_memo(now_memo, back, [(IDS[i], now[2][i])])
        if cause == NEVER_PICKED:
            faults["a pick of his at the start"] = lost([tuple((f"Default({min(i, 2)})", *side[1:]) for side in steps[0]), *steps[1:]] if at else [])
    elif cause == OWN_IS_BACK:
        faults.update(own_back_planted(key, steps, at, True))
        faults["a write of ours alone there"] = with_memo(now_memo, at, [(default_of(now), now[2][IDS.index(default_of(now))])])
    elif cause == PUT_BACK_IN_BOTH:
        p, id, level = now_moved_by[key[0]][last][0], default_of(now), now[2][IDS.index(default_of(now))]
        faults["the write in 0.9.4 alone"], faults["the write in ours alone"] = with_memo(now_memo, p, []), with_memo(was_memo, p, [])
        faults["another value written by ours"] = with_memo(now_memo, p, [(id, level + 0.01)])
        faults["moved by the app"] = with_mover(now_moved_by, last, (p, "the app", id))
        faults["another last level of his"] = lost([tuple((re.sub(r"(DeviceLevel\(\d, )[\d.]+", r"\g<1>0.5", side[0]), *side[1:]) for side in pair) for pair in steps])
    elif cause == FOLLOWS:
        faults["no named move before it"] = lost(steps, by_linux - {at - 1})
        faults["another gain in ours"] = lost(changed((was, (*now[:7], {id: gain + 0.01 for id, gain in (now[7] or {IDS[1]: 0.216}).items()}))))
        faults["another output in ours"] = lost(changed((was, (*now[:3], [] if now[3] else was[3], *now[4:]))))
    elif cause == KEPT_AWAY:
        faults["it plays"] = lost(steps, net={key: {at: ('"02005E005301"',)}})
        faults["no line says whether it plays"] = lost(steps, net={})
        quit_at = max(j for j in range(at + 1) if steps[j][1][0].startswith(("Quit", "Kill")))
        faults["off before the quit"] = lost([tuple((*side[:5], set(), *side[6:]) for side in pair) if j < quit_at else pair for j, pair in enumerate(steps)])
    elif cause == LAST_OFF:
        windows = (key[0], "false")
        faults["on Windows"] = why_it_parts(windows, steps, at, by_linux, network, waited)[0] is None
        faults["another speaker still on in ours"] = lost(changed((was, (*now[:5], {"}.headset"}, *now[6:]))))
    elif cause == ONE_LOOK:
        faults["more than a look"] = lost(steps, ms={key: {at: (str(LOOK_MS + 20),)}})
        end = len(steps) - 1
        faults["another END"] = lost(changed((steps[end][0], (steps[end][1][0], "}.speakers", *steps[end][1][2:])), end))
    return faults


def who_moved(path):
    """For each order's step: the default before it and after it, whether the settings file is unread, and who moved it, in the drawn orders' words."""
    rows = collections.defaultdict(dict)
    with open(path, encoding="utf-8", errors="replace") as log:
        for line in log:
            if not (got := re.match(r"WHO \S+ (\d+) (\w+) (\d+) (.*): (\S+) to (\S+), unread (\w+), moved by \[(.*)\]$", line.rstrip())):
                continue
            seed, linux, at, act, stood, now, unread, said = got.groups()
            moved = []
            for one in said.split(" then "):
                if put := re.match(r"the app sets (\S+) for Console", one):
                    moved.append(("the app", put[1]))
                elif put := re.match(r"(.*), the system chooses ([\w-]+):", one):
                    moved.append((MOVERS.get(put[1], "someone the run doesn't name,"), put[2]))
            stands = now.split(".")[-1]
            if act.startswith("DefaultNow("):
                moved.insert(0, ("he", re.search(r"\.([\w-]+)\"", act)[1]))
            elif stood != now and (not moved or moved[-1][1] != stands):
                moved.append(("someone the run doesn't name,", stands))
            rows[seed, linux][int(at)] = stood.split(".")[-1], unread == "true", moved
    return rows


def moved_there(rows, key, at):
    if at not in rows.get(key, {}):
        return "no line says who moved it"
    _, unread, moved = rows[key][at]
    return f"{' then '.join(f'{one} to {to}' for one, to in moved) or 'nobody moved it'}{', the file unread' if unread else ''}"


def on_what_plays(steps, at):
    """The loudest output each version plays on, there and where the two began to part, and a level he set since on an output ours doesn't play on."""
    def loudest_of(side):
        return max(hears(side).items(), key=lambda one: (one[1], side[1].endswith("." + one[0])), default=("nothing", 0.0))
    first = next(j for j in range(at, -1, -1) if not j or steps[j - 1][0][1] == steps[j - 1][1][1])
    told = []
    for j in sorted({first, at}):
        (theirs, one), (ours, two) = map(loudest_of, steps[j])
        told.append(f"step {j + 1}: ours {two:.4f} on the {ours}, 0.9.4 {one:.4f} on the {theirs}, ours the {'louder' if two > one + 5e-4 else 'quieter' if one > two + 5e-4 else 'same'}")
    for j in range(first, at + 1):
        got = re.match(r'(Level|Slider)\("[^"]*\.([\w-]+)", ([\d.]+)\)', steps[j][1][0])
        if got and got[2] != loudest_of(steps[j][1])[0]:
            told.append(f"he sets the {got[2]} to {got[3]} at step {j + 1}, where ours isn't playing")
    return "; ".join(told)


def judge_returns():
    """The drawn orders of outputs that stop, leave and return: their numbers are their own, so no name of another drawing's order reaches them."""
    who = [who_moved(path) for path in sys.argv[1:3]]
    for side, moves in zip(who, (was_moved_by, now_moved_by)):
        for (seed, _), rows in side.items():
            moves[seed] = [(at, *one) for at, (_, _, moved) in sorted(rows.items()) for one in moved]
    puts = [printed_by(path, r"PUT \S+ (\d+) (\w+) (\d+) \[(.*)\], (\d+) ms after the act$") for path in sys.argv[1:3]]
    network = printed_by(sys.argv[2], r"NETWORK \S+ (\d+) (\w+) (\d+) plays on \[(.*)\]$")
    waited = {key: {at: (ms,) for at, (_, ms) in rows.items()} for key, rows in puts[1].items()}
    for memos, side in zip((was_memo, now_memo), puts):
        for key, rows in side.items():
            for at, (wrote, _) in rows.items():
                memos[(*key, at)] = [(id, float(to)) for id, to in re.findall(r'\("([\w-]+)", ([\d.e-]+)\)', wrote)], {}, {}
    faults, named_there, parts, planted = [], collections.Counter(), collections.Counter(), collections.Counter()
    by_cause, skipped = collections.defaultdict(list), collections.defaultdict(list)
    for key in sorted(old.keys() & new.keys(), key=lambda key: (int(key[0]), key[1])):
        if any(one[1] != two[1] for one, two in zip(old[key], new[key])):
            for at, (one, two) in enumerate(zip(old[key], new[key])):
                print(f"STEPS {key[0]} {'Linux' if key[1] == 'true' else 'Windows'}, {at + 1} {two[0]}: 0.9.4 {one[1].split('.')[-1]} {one[2]} {moved_there(who[0], key, at)}; ours {two[1].split('.')[-1]} {two[2]} {moved_there(who[1], key, at)}")
        steps, drawn = list(zip(old[key], new[key])), list(zip(as_drawn(old[key]), as_drawn(new[key])))
        system = "Linux" if key[1] == "true" else "Windows"
        if [one[0] for one, _ in steps] != [two[0] for _, two in steps] or len(old[key]) != len(new[key]):
            faults.append(f"{key[0]} {system}: other steps")
            continue
        by_linux = set()
        for at, (one, two) in enumerate(steps):
            if (one[1], one[2], one[3], one[6], one[7]) == (two[1], two[2], two[3], two[6], two[7]):
                continue
            theirs, ours = hears(one), hears(two)
            cause, why, loud, missed = why_it_parts(key, drawn, at, by_linux, network, waited)
            said = (f"{key[0]} {system}, step {at + 1}, {two[0]}: {'LOUDER, ' if loud else ''}0.9.4 {one[1].split('.')[-1]} {theirs}, now {two[1].split('.')[-1]} {ours}, "
                    f"levels {one[2]} and {two[2]}")
            if loud:
                print(f"PLAYS {key[0]} {system}, step {at + 1}: {on_what_plays(steps, at)}")
            for name, _ in missed:
                skipped[name].append(f"{key[0]} step {at + 1}")
            if cause and any(at not in side.get(key, {}) for side in (*who, *puts)):
                cause, why = None, f"NO LINE SAYS WHO MOVED THE DEFAULT OR WHAT WAS WRITTEN: {why}"
            parts["louder" if loud else "other"] += 1
            if cause:
                named_there["louder" if loud else "other"] += 1
                by_cause[cause].append(f"{key[0]} step {at + 1}")
                if cause in (LINUX_PICKS, NEVER_PICKED):
                    by_linux.add(at)
                for fault, caught in returns_planted(key, drawn, at, cause, by_linux, network, waited).items():
                    planted["red" if caught else "NOT RED"] += 1
                    print(f"PLANTED {key[0]} {system}, step {at + 1}, {fault}: {'red' if caught else 'NOT RED'}")
                    if not caught:
                        faults.append(f"{key[0]} {system}, step {at + 1}: {fault} isn't red")
                print(f"NAMED {said}: {cause}: {why}")
            else:
                faults.append(f"{said}: {why}{''.join(f'; NOT ENOUGH FOR {name[:60]}...: {what}' for name, what in missed)}")
    for cause in (NEVER_PICKED, LINUX_PICKS, OWN_IS_BACK, PUT_BACK_IN_BOTH, FOLLOWS, KEPT_AWAY, LAST_OFF, ONE_LOOK):
        print(f"ROWS {len(by_cause[cause])} named ({', '.join(by_cause[cause]) or 'none'}), {len(skipped[cause])} nearly and not by it ({', '.join(skipped[cause]) or 'none'}): {cause}")
    print(f"PLAYED {len(old)} orders in 0.9.4 and {len(new)} in ours of outputs that stop, leave and return; {parts['louder']} steps louder in ours, "
          f"{named_there['louder']} named; {parts['other']} part otherwise, {named_there['other']} named; faults put in: {dict(planted)}")
    tell_compared(sum(map(len, old.values())), sum(map(len, new.values())), "the whole course, every act")
    return faults


if tests_in(sys.argv[2]) == {RETURNS}:
    red += judge_returns()
    for fault in red:
        print(f"RED {fault}")
    leave(bool(red) or not old or old.keys() != new.keys())
if not old or old.keys() != new.keys():
    red.append(f"{len(old)} orders against {len(new)}")
for key in old.keys() & new.keys():
    steps = list(zip(old[key], new[key]))
    if [step[0] for step in old[key]] != [step[0] for step in new[key]]:
        red.append(f"{key}: other steps")
        holes["MISSING"].append((0.0, f"{key}: other steps"))
        continue
    compared += len(steps)
    for at in range(len(steps)):
        for version, lines in (("0.9.4", was_real), ("now", now_real)):
            if at not in lines.get(key, {}):
                holes["MISSING"].append((0.0, f"{key}, step {at + 1}, {steps[at][0][0]}: no line in {version}"))
    ones, others = was_chose.get(key, {}), now_chose.get(key, {})
    by_mute = {at + 1 for at, (cause, _) in muted(steps, others).items() if cause == MUTE_READ} if key in was_real and key in now_real else set()
    for i, (one, two, level, step, by_key) in ends_at_his(steps).items():
        caught = any(hole == "END" and f": the {IDS[i]} ends at " in said for hole, _, said in louder_steps(key, raised(steps, i, level - two + 0.01)))
        print(f"END AT HIS {key}: the {IDS[i]} ends at {two}, 0.9.4 at {one}, his {level} by {'the volume key' if by_key else 'its own slider'} "
              f"at step {step}; 0.01 above his is {'red' if caught else 'NOT RED'}")
        if not caught:
            red.append(f"{key}: an end 0.01 above his level isn't red")
    for hole, more, said in louder_steps(key, steps):
        step = re.search(r", step (\d+), ", said)
        if step and int(step[1]) in by_mute and int(step[1]) - 1 in both_presses(key, steps):
            print(f"BY HIS MUTE {hole} {said}: {MUTE_READ}")
            continue
        holes[hole].append((more, said))
    for row in [row for row in CARRIED.items() if row[0][0] == key and row[0][-1]]:
        caught = write_in_ours_alone(key, steps, row)
        print(f"BACK {key}, its write at step {row[0][-1][0]} 0.01 higher in ours alone is {'red' if caught[0] else 'NOT RED'}, a step sooner {'red' if caught[1] else 'NOT RED'}")
        if not all(caught):
            red.append(f"{key}: a write in ours alone isn't red")
    red += by_row(key, steps)
    red += told_why_left(key, steps)
    for row in [row for row in BOUNDED.items() if row[0][0] == key]:
        caught = louder_is_red(key, steps, row)
        most = max(hears(steps[at - 1][1])[row[0][2]] for at in row[1])
        ms = sum(int(act[5:-1]) for act in (steps[at - 1][0][0] for at in row[1]) if act.startswith("Wait("))
        print(f"BOUND {key}, steps {min(row[1])} to {max(row[1])}, {len(row[1])}: {row[0][2]} at most {most:.4f}, {ms} ms: {row[0][1]}; "
              f"0.01 higher is {'red' if caught else 'NOT RED'}")
        if not caught:
            red.append(f"{key}: 0.01 above a bound isn't red")
        if row[0][1].startswith(SILENT_THERE):
            caught = mute_planted(key, steps, row)
            print(f"PLANTED {key}, step {min(row[1])}: his Mute there is {'red' if caught else 'NOT RED'}")
            if not caught:
                red.append(f"{key}: his Mute over the computer's own sound isn't red")
        if row[0][1].startswith((SILENT_THERE, SILENT_SINCE)) and (caught := key_elsewhere(key, steps, row)) is not None:
            print(f"PLANTED {key}, steps {min(row[1])} to {max(row[1])}: his volume key with another default in ours is {'red' if caught else 'NOT RED'}")
            if not caught:
                red.append(f"{key}: a volume key on another default isn't red")
    slip = next((at for at in range(len(steps)) if ones.get(at) != others.get(at)), None)
    if key in was_chose or key in now_chose:
        chose["slipped" if slip is not None else "same"] += 1
        chose["choices"] += sum(line.count("Some(") + line.count("None") for line in others.values())
        if len(ones) != len(steps) or len(others) != len(steps):
            red.append(f"{key}: SLIPPED, choices of {len(ones)} and {len(others)} steps, not {len(steps)}")
            continue
    if slip is not None:
        red.append(f"{key}, step {slip + 1}, {steps[slip][0][0]}: SLIPPED, chose 0.9.4 {ones.get(slip)}, now {others.get(slip)}")
        continue
    mutes = muted(steps, others)
    causes, unnamed = other_default(key, steps)
    defaults.update((cause, key[1]) for cause in causes)
    if unnamed:
        red.append(f"{key}, {unnamed}")
    for at in range(len(steps)):
        if not ends_at_the_off(key, steps, at):
            continue
        if steps[at][0][0].startswith("Off("):
            there = list(itertools.takewhile(lambda n: ends_at_the_off(key, steps, n), range(at, len(steps) - 1)))
            silent = sum(clock_between(key, n, n + 1) for n in there if any(hears(steps[n][0]).values()) and not any(hears(steps[n][1]).values()))
            print(f"ENDS AT THE OFF {key}, step {at + 1}: {ENDS_AT_THE_OFF}; 0.9.4 plays on and ours is silent for {silent} ms")
        for fault, caught in ends_at_the_off_planted(key, steps, at).items():
            if steps[at][0][0].startswith("Off("):
                print(f"PLANTED {key}, step {at + 1}: {fault} there is {'red' if caught else 'NOT RED'}")
            if not caught:
                red.append(f"{key}, step {at + 1}: {fault} there isn't red")
    if key in now_real and len(now_real[key]) == len(was_real.get(key, ())) == len(steps):
        found = judge_heard(key, steps, causes)
        for at, kind, cause, allowed in found:
            heard_by[kind, cause, allowed].add(key[0])
            heard_steps[kind, cause, allowed] += 1
            if not allowed:
                red.append(f"{key}, step {at + 1}: HEARD {kind}, {cause}")
        held, apart = held_in_both(key, steps)
        if held:
            held_orders.add(key[0])
            held_steps += held
            red += [f"{one}: HEARD" for one in apart]
        wrong, begun = after_an_unread_launch(key, steps)
        heard_starts += begun
        red += [f"{one}: HEARD after an unread launch" for one in wrong]
    else:
        red.append(f"{key}: a line of the real Master is missing, {len(was_real.get(key, ()))} in 0.9.4 and {len(now_real.get(key, ()))} now for {len(steps)} steps")
    for at, (was, now) in enumerate(steps[:-1]):
        if was[3] == now[3]:
            continue
        if restarted(steps, at):
            continue
        if names := beside_its_own(steps, at):
            starts.update((name, key[1]) for name in names)
        elif (own := set(was[3]) - set(now[3])) and set(now[3]) < set(was[3]) and all(back_from_a_kill(key, steps, at, id) for id in own):
            starts[(GIVES_BACK, key[1])] += 1
            print(f"PLAYING {key}, step {at + 1}, {was[0]}: 0.9.4 {sound(was)}; now the computer's own sound on {now[1]}")
        elif waits(steps, at, causes):
            starts[(WAITS, key[1])] += 1
            print(f"PLAYING {key}, step {at + 1}, {was[0]}: 0.9.4 {sound(was)}; now {sound(now)}; then {sound(steps[at + 1][0])}; {sound(steps[at + 1][1])}")
        elif own_at_his_key(key, steps, at):
            starts[(SILENT_SINCE, key[1])] += 1
            print(f"PLAYING {key}, step {at + 1}, {was[0]}: 0.9.4 {sound(was)}; now the computer's own sound on {heard_from(now)}, his last key there: {SILENT_SINCE}")
            for fault, caught in own_at_his_key_planted(key, steps, at).items():
                print(f"PLANTED {key}, step {at + 1}: {fault} is {'red' if caught else 'NOT RED'}")
                if not caught:
                    red.append(f"{key}, step {at + 1}: the computer's own sound with {fault} isn't red")
        elif (alone := set(was[3]) - set(now[3])) and set(now[3]) < set(was[3]) and all(one_look_late(key, steps, at, id)[0] for id in alone):
            starts[(ONE_LOOK_LATE, key[1])] += 1
            for id in alone:
                print(f"WAITS {key}, step {at + 1}, {was[0]}: {one_look_late(key, steps, at, id)[1]}")
                for fault, caught in one_look_late_planted(key, steps, at, id).items():
                    print(f"PLANTED {key}, step {at + 1}, {id}: {fault} is {'red' if caught else 'NOT RED'}")
                    if not caught:
                        red.append(f"{key}, step {at + 1}: a copy of ours a look later with {fault} isn't red")
        else:
            red.append(f"{key}, step {at + 1}, {was[0]}: 0.9.4 plays {was[3]}, now {now[3]}")
    if key[0] in CONTROLS:
        ends = [side[2][1] for side in steps[-1]]
        if any(abs(end - CONTROLS[key[0]]) > 0.002 for end in ends):
            red.append(f"{key}: the headset ends at {ends}, not {CONTROLS[key[0]]}")
    if key[0] in LEFT_IN:
        back = [next((at for at in range(1, len(steps)) if not steps[at][side][6] and (steps[at - 1][side][2][0], steps[at][side][2][0]) == LEFT_IN[key[0]]), None) for side in (0, 1)]
        print(f"LEFT IN {key}: the speakers go back from {LEFT_IN[key[0]][0]} to {LEFT_IN[key[0]][1]} at step {back[0] and back[0] + 1} in 0.9.4 and {back[1] and back[1] + 1} now")
        if None in back or back[0] != back[1]:
            red.append(f"{key}: UNMET, the speakers left plugged in don't go back to {LEFT_IN[key[0]][1]} in both")
    if key[0] in MIRRORS:
        wrong = mirrored(key, steps)
        red += wrong
        if not any("UNMET" in line for line in wrong):
            over = [*steps[:-1], (steps[-1][0], (*steps[-1][1][:2], [steps[-1][0][2][0] + 0.01, *steps[-1][1][2][1:]], *steps[-1][1][3:]))]
            with contextlib.redirect_stdout(io.StringIO()):
                caught = any(f", step {len(steps)}, " in line for line in mirrored(key, over))
            print(f"PLANTED {key}, step {len(steps)}: ours 0.01 over 0.9.4 in the mirror row is {'red' if caught else 'NOT RED'}")
            if not caught:
                red.append(f"{key}: a louder mirror row isn't red")
    for rows, tells in ((RULED.keys() | MIRRORS_TOLD, replugged_rows), (QUIT_OWED, quit_owed_rows), (READ_226 | READ_AND_WAITED, readable_rows), (OWN_389, own_output_rows), (TAKEN_582, taken_before_the_kill)):
        if key[0] not in rows:
            continue
        red += (wrong := tells(key, steps))
        if key[0] in MIRRORS_TOLD:
            print(f"PLANTED {key}: none, its levels are printed and nothing is asserted of them")
        elif not wrong:
            fault, caught = told_planted(key, steps, tells)
            print(f"PLANTED {key}: {fault} is {'red' if caught else 'NOT RED'}")
            if not caught:
                red.append(f"{key}: {fault} isn't red")
    if key[0] in OFF_AGAIN:
        red += (wrong := off_again(key, steps))
        with contextlib.redirect_stdout(io.StringIO()):
            faults = {} if wrong else off_again_planted(key, steps)
        for fault, caught in faults.items():
            print(f"PLANTED {key}: {fault} is {'red' if caught else 'NOT RED'}")
            if not caught:
                red.append(f"{key}: {fault} isn't red")
    if key[0] in PLAYS_AFTER_A_LOOK:
        red += (wrong := plays_after_a_look(key, steps))
        with contextlib.redirect_stdout(io.StringIO()):
            faults = {} if wrong else plays_planted(key, steps)
        for fault, caught in faults.items():
            print(f"PLANTED {key}: {fault} is {'red' if caught else 'NOT RED'}")
            if not caught:
                red.append(f"{key}: {fault} isn't red")
    if key[0] in BOTH_LAST:
        red += (wrong := both_last(key, steps))
        with contextlib.redirect_stdout(io.StringIO()):
            faults = {} if wrong else both_last_planted(key, steps)
        for fault, caught in faults.items():
            print(f"PLANTED {key}: {fault} is {'red' if caught else 'NOT RED'}")
            if not caught:
                red.append(f"{key}: {fault} isn't red")
    if key[0] in KEPT_IN_FADE:
        red += (wrong := kept_in_fade(key, steps))
        back_in_the_wait.update({key[0]} if any(IN_THE_FADE in line for line in wrong) else ())
        with contextlib.redirect_stdout(io.StringIO()):
            faults = {} if wrong else kept_in_fade_planted(key, steps)
        for fault, caught in faults.items():
            print(f"PLANTED {key}: {fault} is {'red' if caught else 'NOT RED'}")
            if not caught:
                red.append(f"{key}: {fault} isn't red")
    by_ruling[key], wrong = ruled_steps(key, steps)
    red += wrong
    if key[0] in LOOKS_226:
        red += told_apart(key, steps)
        if key[0] != "226":
            unstopped = [tuple((side[0].replace("Stop", "Wait(0)"), *side[1:]) for side in pair) for pair in steps]
            with contextlib.redirect_stdout(io.StringIO()):
                caught = bool(told_apart(key, unstopped))
            print(f"PLANTED {key}: the row without its Stop is {'red' if caught else 'NOT RED'}")
            if not caught:
                red.append(f"{key}: a row without its Stop isn't red")
    for i, stretch in over_his_level(steps).items():
        loudest_at = max(stretch, key=lambda one: one[2] - max(one[1], one[3]))
        said = (f"{key}: the {IDS[i]} sounds at a level over his last, {len(stretch)} steps from {stretch[0][0]} to {stretch[-1][0]}, "
                f"most at step {loudest_at[0]}: now {loudest_at[2]}, 0.9.4 {loudest_at[1]}, his {loudest_at[3]}")
        late = {replugged(key, steps, at - 1, i) or paid_later(key, steps, at - 1, i) for at, *_ in stretch}
        if late <= {PAID_GONE, PAID_EARLY}:
            print(f"OVER HIS, the found level: {said}: {' and '.join(sorted(late))}")
        elif key[0] in ENDS:
            print(f"OVER HIS, read by hand before: {said}")
        else:
            red.append(said)
    if BACK_LATER in causes:
        for at in (at for at in range(len(steps)) if back_later(key, steps, at)[0]):
            print(f"BACK LATER {key}, step {at + 1}, {steps[at][0][0]}: default 0.9.4 {steps[at][0][1].split('.')[-1]}, now {steps[at][1][1].split('.')[-1]}: {back_later(key, steps, at)[1]}")
            for fault, caught in back_later_planted(key, steps, at).items():
                print(f"PLANTED {key}, step {at + 1}: an end with {fault} is {'red' if caught else 'NOT RED'}")
                if not caught:
                    red.append(f"{key}, step {at + 1}: a default back later with {fault} isn't red")
    if key[1] == "true":
        told = None
        for at, (was, now) in enumerate(steps):
            if was[1] == now[1] or "cable" in was[1] + now[1] or not unplugged_to(steps, at):
                continue
            yes, why = linux_picks(key, steps, at)
            said = f"{now[1].split('.')[-1]} in ours, {was[1].split('.')[-1]} in 0.9.4, {'LINUX TAKES IT' if yes else 'NOT SHOWN'}: {why}"
            if said != told:
                print(f"PICKED {key}, from step {at + 1}, {was[0]}: {said}")
                theirs = next((one for one in reversed(was_moved_by.get(key[0], ())) if one[0] <= at), None)
                if theirs:
                    print(f"PICKED {key}, step {at + 1}: 0.9.4's default last moved by {theirs[1]} to {theirs[2]} at step {theirs[0] + 1}")
                for fault, caught in linux_planted(key, steps, at).items() if yes else ():
                    print(f"PLANTED {key}, step {at + 1}: {fault} is {'red' if caught else 'NOT RED'}")
                    if not caught:
                        red.append(f"{key}, step {at + 1}: Linux's own pick with {fault} isn't red")
            told = said
    for i, id in enumerate(IDS):
        for at, (was, now) in enumerate(steps):
            if hears(now).get(id, 0.0) <= hears(was).get(id, 0.0) + 5e-4 or not (early := one_look_early(key, steps, at, id)):
                continue
            print(f"STARTS {key}, step {at + 1}, {was[0]}: {id}, {'NO FIND' if early[0] else 'NO NAME BY IT'}, {early[1]}")
            for fault, caught in one_look_planted(key, steps, at, id).items() if early[0] else ():
                print(f"PLANTED {key}, step {at + 1}, {id}: {fault} is {'red' if caught else 'NOT RED'}")
                if not caught:
                    red.append(f"{key}: a copy started sooner with {fault} isn't red")
        rows = [at for at, (was, now) in enumerate(steps) if abs(was[2][i] - now[2][i]) > 0.002 and paid_at_launch(key, steps, at, i)]
        for at in rows:
            was, now = steps[at]
            his = set_last(steps[: at + 1], 1).get(i, ("never set",))[0]
            print(f"AT LAUNCH {key}, step {at + 1}, {was[0]}: {id} now {now[2][i]}, 0.9.4 {was[2][i]} and owes {now[2][i]} at the end, his last {his}: {PAID_AT_LAUNCH}")
        for fault, caught in paid_at_launch_planted(key, steps, rows[-1], i).items() if rows else ():
            print(f"PLANTED {key}, step {rows[-1] + 1}, {id}: {fault} is {'red' if caught else 'NOT RED'}")
            if not caught:
                red.append(f"{key}: a level paid at a launch with {fault} isn't red")
        kinds = [replugged(key, steps, at, i) if abs(was[2][i] - now[2][i]) > 0.002 else None for at, (was, now) in enumerate(steps)]
        for name in (PAID_GONE, OWED_GONE):
            for at in (rows := [at for at, kind in enumerate(kinds) if kind == name]):
                was, now = steps[at]
                his = set_last(steps[: at + 1], 1).get(i, ("never set",))[0]
                alone = now[1].endswith("}." + id)
                print(f"REPLUG {key}, step {at + 1}, {was[0]}: {id} now {now[2][i]}, 0.9.4 {was[2][i]}, his last {his}, "
                      f"{'heard' if alone or id in now[3] else 'not heard'} {was[0][5:-1] if was[0].startswith('Wait(') else 0} ms: {name}")
            if rows and name == PAID_GONE:
                for fault, caught in replug_planted(key, steps, rows[-1], i).items():
                    print(f"PLANTED {key}, step {rows[-1] + 1}, {id}: {fault} is {'red' if caught else 'NOT RED'}")
                    if not caught:
                        red.append(f"{key}: a replug with {fault} isn't red")
            elif rows:
                over = [(was, (*now[:2], [was[2][i] + 0.01 if one == i else level for one, level in enumerate(now[2])], *now[3:])) for was, now in steps]
                caught = replugged(key, over, rows[-1], i) is None
                print(f"PLANTED {key}, step {rows[-1] + 1}, {id}: 0.01 above 0.9.4 while it waits is {'red' if caught else 'NOT RED'}")
                if not caught:
                    red.append(f"{key}: a louder wait after a replug isn't red")
    hidden, paid, owed, agreed = set(), set(), {}, {}
    for at, (was, now) in enumerate(steps, 1):
        same = True
        for i, (one, two) in enumerate(zip(was[2], now[2])):
            if abs(one - two) <= 0.002:
                hidden.discard(i)
                if i in owed and now[6] and was[0].startswith("Wait") and two == owed[i] != agreed[i]:
                    red.append(f"{key}, step {at}, {was[0]}: his {agreed[i]} for the {IDS[i]} lost, back to {two}")
                agreed[i] = two
                if i in paid:
                    # Paid: a second time would be another difference.
                    paid.discard(i)
                    del owed[i]
                continue
            if unread(steps, at - 1, i, hidden, was_memo.get((*key, at - 1), [[]])[0]):
                if i not in hidden:
                    print(f"UNREAD {key}, step {at}, {was[0]}: {IDS[i]} 0.9.4 {one}, now unread")
                    named[UNREAD] += 1
                hidden.add(i)
                continue
            if i not in owed and (found := stays(steps, at - 1, i)) is not None:
                owed[i] = found
                named[LATER_KEPT if set_before_the_end(steps, at - 1, i) else STAYS] += 1
            # What 0.9.4 puts back too early goes back here once the stream has ended.
            if i in owed and pays_early(steps, at - 1, i, owed[i], agreed[i]):
                print(f"STAYED {key}, step {at}, {was[0]}: {IDS[i]} 0.9.4 {one}, now {two}")
                if two == owed[i] != agreed[i] and i not in paid:
                    paid.add(i)
                    named[ONCE] += 1
                    asserted[ONCE].append((key, at))
                    if not pays_early(off := with_ours(steps, at - 1, levels=up_by(now, i)), at - 1, i, owed[i], agreed[i]) and not level_cause(key, off, at - 1, i):
                        broken[ONCE].add((key, at))
                    levelled.setdefault(key[0], []).append((IDS[i], two))
                    print(f"PAID {key}, step {at}, {was[0]}: {IDS[i]} his {agreed[i]}, 0.9.4 {one}, now {two}")
                continue
            same = False
        if same:
            for joined, more in louder(steps, at - 1):
                cause, by_his = mutes.get(at - 1, (None, ""))
                if cause:
                    starts[(cause, key[1])] += 1
                    print(f"MUTED {key}, step {at}, {was[0]}: {by_his}, {more}: {cause}")
                    continue
                more += f"; {by_his}" if by_his else ""
                more = f"{key}, step {at}, {was[0]}: louder than 0.9.4, {more}"
                if joined:
                    zoned[key[1]] += 1
                    print(f"JOINED {more}")
                else:
                    red.append(more)
            both = set(was[3]) & set(now[3])
            products[key[1]] += len(now[3])
            quieter[key[1]] += sum(now[7][id] < was[7][id] - 1e-5 for id in both)
        if same and (at < len(steps) or was[3] == now[3] or restarted(steps, at - 1) or beside_its_own(steps, at - 1)):
            continue
        if was[0] == "KeyDown" and was[1] != now[1] and CLEARED in causes:
            named[PICKS] += 1
        elif not same and all(
            abs(one - two) <= 0.002 or level_cause(key, steps, at - 1, i)
            for i, (one, two) in enumerate(zip(was[2], now[2]))
        ):
            for i, (one, two) in enumerate(zip(was[2], now[2])):
                if abs(one - two) > 0.002:
                    cause = level_cause(key, steps, at - 1, i)
                    named[cause] += 1
                    if cause == PAID:
                        asserted[PAID].append((key, at))
                        if not level_cause(key, with_ours(steps, at - 1, levels=up_by(now, i)), at - 1, i):
                            broken[PAID].add((key, at))
                    ends = [side[2][i] for side in steps[-1]]
                    print(f"CAUSED {key}, step {at}, {was[0]}: {IDS[i]} 0.9.4 {one}, now {two}, ends {ends}: {cause}")
                    his = set_while_it_played(key, steps, at - 1, i) if cause == PAID else None
                    if his and abs(his[1] - two) > 0.002:
                        print(f"HIS {key}: he set the {IDS[i]} to {his[1]} at step {his[0]}, the copy played there: {his[3]}; found {two} back at step {his[2]}")
                        if not his[3]:
                            red.append(f"{key}, step {at}: his {his[1]} for the {IDS[i]}, set before the copy played there, ends at the older {two}")
                    for version, memos in (("0.9.4", was_memo), ("now", now_memo)):
                        for step in range(max(at - 2, 0), at):
                            if (*key, step) in memos:
                                print(f"WROTE {version} {key}, step {step + 1}: {memos[(*key, step)]}")
        elif key[0] in NAMED:
            named[NAMED[key[0]]] += 1
            raised = any(
                two > one + 0.002
                for was, now in steps[at - 1 :]
                for one, two in zip(was[2], now[2])
            )
            if raised != (NAMED[key[0]] == LATE_KILL):
                red.append(f"{key}: louder than 0.9.4 {raised}")
        else:
            red.append(f"{key}, step {at}, {was[0]}: 0.9.4 {was[2:]}, now {now[2:]}")
for key in sorted(old.keys() & new.keys(), key=lambda key: (len(key[0]), key)):
    if key[0] not in NO_LOOK and key[0] not in BY_NUMBER:
        continue
    steps = list(zip(old[key], new[key]))
    parted = list(parted_steps(steps))
    ends = [f"{side[2]} on {side[1]}" for side in steps[-1]]
    print(f"NUMBER {key}: {f'parts at {len(parted)} steps' if parted else 'EQUAL to 0.9.4 at each step'}; END 0.9.4 {ends[0]}, now {ends[1]}")
    for at, said in parted:
        print(f"    step {at}, {said}")
    whole = all(len(real.get(key, ())) == len(steps) for real in (was_real, now_real))
    cause, theirs = by_cause(key, steps, parted) if key[0] in NO_LOOK and whole else (None, set())
    if key[0] in MUST_PART and MUST_PART[key[0]] not in (cause or ""):
        red.append(f"{key}: never seen: {MUST_PART[key[0]]}")
    elif cause:
        named[cause] += 1
        explained[str(key)] = theirs
        print(f"BY CAUSE {key}: {len(theirs)} of {len(parted)} steps, {cause}")
        parted = [(at, said) for at, said in parted if at - 1 not in theirs]
    if parted and key[0] in NO_LOOK:
        red.append(f"{key}: parts from 0.9.4 at {len(parted)} steps, first {parted[0][0]}, {parted[0][1]}")
    if not parted:
        fallen.add(key[0])
for linux, rows in AGES.items():
    for version, orders, ages in (("0.9.4", old, was_ages), ("now", new, now_ages)):
        there = [(row, linux) for row in rows if (row, linux) in orders]
        ons = [(key, next((at for at, step in enumerate(orders[key]) if re.match(r'On\(".*headset"', step[0])), 0)) for key in there]
        looked = [ages.get((*key, on - 1), (None, None))[1] for key, on in ons]
        if there and (len(there) < len(rows) or None in looked or len(set(looked)) < len(rows)):
            red.append(f"{rows}, {version}: UNMET, the On comes {looked} ms after the last look, not at {len(rows)} ages")
for (seed, linux), steps in old.items():
    if seed in fallen:
        continue
    ends = steps[-1][2], new.get((seed, linux), steps)[-1][2]
    wanted = [(id, had, has) for table in (ENDS,) if seed in table for id, had, has in [table[seed]]]
    for id, had, has in wanted:
        got = tuple(side[IDS.index(id)] for side in ends)
        print(f"READ {seed}: {id} ends 0.9.4 {got[0]}, now {got[1]}, wanted {had} and {has}")
        if got != (had, has):
            red.append(f"('{seed}', '{linux}'): {id} ends 0.9.4 {got[0]}, now {got[1]}, not {had} and {has}")
    if seed in PAYS and levelled.get(seed) != [PAYS[seed]]:
        red.append(f"('{seed}', '{linux}'): goes back {levelled.get(seed)}, not once {PAYS[seed]}")
for rule in (ONCE, PAID):
    at = [f"{key[0]} {'Linux' if key[1] == 'true' else 'Windows'} step {step}" for key, step in asserted[rule]]
    print(f"STILL ASSERTED at {len(at)} steps, {', '.join(at) or 'none here'}: {rule}")
    for key, step in asserted[rule]:
        caught = (key, step) in broken[rule]
        print(f"PLANTED {key}, step {step}: ours 0.01 above what it puts back is {'red' if caught else 'NOT RED'}")
        if not caught:
            red.append(f"{key}, step {step}: ours 0.01 above what it puts back isn't red")
# The same steps, told once more by the judges above; a louder one stays red.
def its_own(line):
    got = re.match(r"(\('.*?', '\w+'\)), step (\d+)", line)
    return got and "louder" not in line and int(got[2]) - 1 in explained.get(got[1], ())


for file, lasts in sorted(pick_times.items()):
    print(f"PICK LASTS longest of {len(lasts)} rows with the file {file}: his pick in ours alone {max(one for one, _ in lasts)} ms, 0.9.4 on the silent output {max(two for _, two in lasts)} ms after ours")
red = [line for line in red if not its_own(line) and not by_a_ruling(line)]
for hole in holes:
    holes[hole] = [row for row in holes[hole] if not by_a_ruling(row[1])]
for (key, back, name, id, level, his, was_wrote, now_wrote), carried in sorted(CARRIED.items(), key=lambda row: (len(row[0][0][0]), row[0][0], min(row[1]))):
    wrote = f", written at step {was_wrote[0]} to {was_wrote[1]} in 0.9.4 and at step {now_wrote[0]} to {now_wrote[1]} in ours" if was_wrote else ""
    print(f"BACK {key}, given back at step {back}, steps {min(carried)} to {max(carried)}, {len(carried)}: {id} at {level} in both, his {his}{wrote}: {name}")
print(f"CHOICES {chose['same']} orders made the same choices in both, {chose['choices']} choices, {chose['slipped']} slipped")
print(f"SYSTEMS {systems['false']} on Windows, {systems['true']} on Linux")
print(f"ENDS {len(old)} orders and {was_said.total()} lines, {sum(named.values())} named, {len(red)} red")
for linux, count in sorted(products.items()):
    system = "Linux" if linux == "true" else "Windows"
    print(f"GAINS {count} speakers playing on {system}, none louder than 0.9.4 unless red, {quieter[linux]} quieter")
for linux, count in sorted(zoned.items()):
    print(f"LOUDER {count} steps on {'Linux' if linux == 'true' else 'Windows'}: {JOINED}")
for name, count in named.items():
    print(f"NAMED {count} steps: {name}")
for (cause, linux), count in sorted(defaults.items()):
    print(f"DEFAULT {count} orders on {'Linux' if linux == 'true' else 'Windows'}: {cause}")
for (cause, linux), count in sorted(starts.items()):
    print(f"PLAYING {count} steps on {'Linux' if linux == 'true' else 'Windows'}: {cause}")
for (kind, cause, allowed), seeds in sorted(heard_by.items()):
    print(f"BY EAR {kind}, {'allowed' if allowed else 'RED'}: {len(seeds)} orders, {heard_steps[kind, cause, allowed]} steps: {cause}: "
          f"{' '.join(sorted(seeds, key=int))}")
print(f"BY EAR equal in both: {len(held_orders)} orders, {held_steps} steps: {HELD_BOTH}: {' '.join(sorted(held_orders, key=int))}")
print(f"BY EAR {len(now_real)} orders read, {heard_starts} starts with the file read after a launch on the silent output with it unread")
for line in red:
    print(f"RED {line}")
for hole, rows in holes.items():
    for _, said in sorted(rows, reverse=True):
        print(f"RED {hole} {said}")
print(f"STEPS {compared} compared in {len(old)} orders, names earned {len(EARNED)}")
print("HOLES " + ", ".join(f"{hole} {len(holes[hole])}" for hole in HOLES))
kinds = collections.defaultdict(set)
for line in red:
    seed = re.match(r"\('(.*?)', '(\w+)'\)", line)
    kind = "slipped" if "SLIPPED" in line else "by ear" if "HEARD" in line else "louder" if "louder than" in line else \
        "over his level" if "over his last" in line else "who plays" if re.search(r": 0\.9\.4 plays", line) else "level or default"
    if seed:
        kinds[seed.groups()].add(kind)
for kind in ("slipped", "by ear", "louder", "over his level", "level or default", "who plays"):
    seeds = sorted((key[0] for key, found in kinds.items() if kind in found), key=lambda seed: (len(seed), seed))
    print(f"REDS {len(seeds)} orders, {kind}: {' '.join(seeds)}")
if back_in_the_wait:
    others = {key[0] for key in kinds} - back_in_the_wait
    print(f"FOUND LEVEL IN THE WAIT {' '.join(sorted(back_in_the_wait))}, red in {'no other order' if not others else ' '.join(sorted(others))}")
for key in sorted(kinds, key=lambda key: (len(key[0]), key)):
    if key not in old or key not in new or kinds[key] == {"who plays"}:
        continue
    his = {}
    for one, _ in zip(old[key], new[key]):
        if act := re.match(r"DeviceLevel\((\d), ([\d.]+)", one[0]):
            his[act[1]] = act[2]
    print(f"REDEND {key}, {' and '.join(sorted(kinds[key]))}: 0.9.4 {old[key][-1][2]}, now {new[key][-1][2]}, he last set {his}")
tell_compared(sum(map(len, old.values())), sum(map(len, new.values())), "the whole course, every act")
leave(bool(red) or any(holes.values()))
