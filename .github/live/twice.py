"""How long the app was heard twice after the source changed to it, per take,
from the recording, the app's log and the links it watched."""
import glob
import os
import re
import sys
from datetime import datetime, timezone

import heard
import numpy as np

heard.SEARCH = 4096
COPY = 0.343


def close(level, wanted):
    return 0.75 * wanted < level < 1.3 * wanted


def alone(rows, who):
    """The one way `who` is heard in `rows`, as (lag, level), else None."""
    ways = [r[1][who] for r in rows]
    if not ways or sum(len(w) == 1 for w in ways) < 0.9 * len(ways):
        return None
    lags, gains = zip(*(w[0] for w in ways if len(w) == 1))
    return float(np.median(lags)), float(np.median(gains))


def log_lines(path):
    lines = []
    for line in open(path, encoding="utf-8"):
        found = re.match(r"(\d{4}-\d\d-\d\dT[\d:.]+)Z (.*)", line)
        if found:
            at = datetime.fromisoformat(found[1]).replace(tzinfo=timezone.utc).timestamp()
            lines.append((at, found[2]))
    return lines


def judge(base):
    """(why it is thrown out or None, overlap in ms, the line to print)"""
    if not os.path.exists(base + ".marks"):
        return "the take ended early", 0, ""
    text = open(base + ".marks").read()
    unmet = re.findall(r"^UNMET (.*)$", text, re.M)
    if unmet:
        return unmet[0][:90], 0, ""
    at = {k: int(v) for k, v in re.findall(r"^(START|CHANGE|END) (\d+)$", text, re.M)}
    mono, wall = map(int, re.search(r"^CLOCK (\d+) (\d+)$", text, re.M).groups())
    since = lambda ns: (ns - at["CHANGE"]) / 1e6
    logged = lambda seconds: (seconds * 1e9 - wall + mono - at["CHANGE"]) / 1e6

    # The app also plays into AudioSync's own capture, which is no output.
    lands = re.search(r"^LANDED (.*)$", text, re.M)[1].replace(",audiosync-capture", "", 1)
    stored = re.search(r"^STORED (.*)$", text, re.M)[1]
    if not lands.startswith("as-bt "):
        return None, "elsewhere", f"ENDS ELSEWHERE: on {lands}, stored: {stored or 'none'}"

    clock = np.loadtxt(base + ".f32.times")
    frame = lambda ns: int(np.interp(ns, clock[:, 0], clock[:, 1]))
    sound = np.fromfile(base + ".f32", "<f4").reshape(-1, 2)[:, 0].astype(float)
    start, change, end = frame(at["START"]), frame(at["CHANGE"]), min(frame(at["END"]), len(sound))
    first = heard.levels(sound, max(0, start - 24000), start)
    rows = heard.levels(sound, change - 52800, end)
    between = lambda a, b: [r for r in rows if a <= r[0] < b]
    own = [alone([r for r in first if r[0] >= start - 19200], who) for who in (0, 1)]
    copy = [alone(between(change - 48000, change - 2400), who) for who in (0, 1)]
    late = alone(between(end - 19200, end - 4800), 0)
    if None in own or not all(close(level, 1) for _, level in own):
        return f"the two don't play straight into the output first: {own}", 0, ""
    if None in copy or not all(close(level, COPY) for _, level in copy):
        return f"not just the copies before the change: {copy}", 0, ""
    if not heard.apart(own[0][0], copy[0][0]):
        return "the copy can't be told from the app's own sound", 0, ""
    if late is None:
        return "no single app sound at the end", 0, ""
    if float(np.median([r[2] for r in rows])) > 0.1:
        return "the recording isn't explained by the two", 0, ""

    links = [(since(int(ns)), rest) for ns, rest in re.findall(r"^LINKS (\d+) (.*)$", text, re.M)]
    back = next((ms for ms, l in links if ms > 0 and "default=as-bt" in l), None)
    if back is None or not close(late[1], 1):
        return f"the app isn't back on its output at the end: {late}, default at {back}", 0, ""
    arrived = next((ms for ms, l in links if ms > 0 and "app=true" in l), None)
    linked = 0.0
    for (ms, line), (until, _) in zip(links, links[1:] + [(since(at["END"]), "")]):
        if ms > 0 and "app=true" in line and "copy=true" in line:
            linked += until - ms

    log = log_lines(base + ".log")
    n = next((i for i, (_, l) in enumerate(log) if re.match("default output: Console (restored|cleared)", l)), None)
    if n is None:
        return "the app never logged the default's return", 0, ""
    how = "cleared" if "cleared" in log[n][1] else "written"
    restored, took = logged(log[n][0]), 1000 * (log[n][0] - log[n - 1][0])
    found = next((logged(t) for t, l in log[n:] if l.startswith("double audio: the source")), None)
    polls = [(since(int(a)), since(int(b))) for a, b in re.findall(r"^POLL (\d+) (\d+)$", text, re.M)]
    until = next((b for a, b in polls if a - 1 <= restored <= b + 1), None)

    both = []
    for _, ways, _ in between(change, end):
        straight = sum(g for lag, g in ways[0] if not heard.apart(lag, late[0]))
        copied = sum(g for lag, g in ways[0] if heard.apart(lag, late[0]))
        if straight > 0.05 and copied > 0.05 * COPY:
            both.append((straight, copied))
    ms = 10 * len(both)
    levels = np.median(both, 0) if both else (late[1], 0.0)
    show = lambda value: "never" if value is None else f"{value:.0f}"
    return None, ms, (
        f"over 100 ms: {'YES' if ms > 100 else 'no'}, twice {ms} ms (links {linked:.0f}), own {levels[0]:.2f}, "
        f"copy {levels[1]:.2f} | default {how} in {took:.0f} ms, done at {restored:.0f}, default seen at {back:.0f}, "
        f"app back at {show(arrived)}, first check by {show(until)}, found by a check at {show(found)} | ends on {lands}, stored: {stored or 'none'}"
    )


def take(base):
    try:
        why, ms, line = judge(base)
    except Exception as error:
        why, ms, line = f"not judged: {error!r}", 0, ""
    print("TAKE", os.path.basename(base), "THROWN OUT " + why if why else line, flush=True)
    with open(base + ".result", "w") as out:
        out.write("out" if why else str(ms))
    if not why and ms != "elsewhere" and ms <= 100:
        os.remove(base + ".f32")


def results(folder, version, latency):
    names = glob.glob(f"{folder}/{version}_{latency}_*.result")
    return [open(name).read() for name in names]


def count(folder, wanted):
    enough = True
    for version in ("ours", "v0.9.4"):
        for latency in (20,):
            found = results(folder, version, latency)
            elsewhere = found.count("elsewhere")
            used = sorted(int(ms) for ms in found if ms not in ("out", "elsewhere"))
            enough = enough and len(used) >= wanted and not elsewhere
            print(
                f"COUNT {version} {latency} ms: takes {len(found)}, thrown out {found.count('out')}, ended elsewhere {elsewhere}, "
                f"used {len(used)}, over 100 ms {sum(ms > 100 for ms in used)}, longest {max(used, default=0)} ms, "
                f"median {np.median(used) if used else 0:.0f} ms, all {used}"
            )
    return enough


if __name__ == "__main__":
    if sys.argv[1] == "take":
        take(sys.argv[2])
    elif sys.argv[1] == "used":
        print(sum(ms != "out" for ms in results(*sys.argv[2:5])))
    else:
        sys.exit(not count(sys.argv[2], int(sys.argv[3])))
