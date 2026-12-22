#!/usr/bin/env python3
"""The verdict on rows 12k and 12j of system_volume_proof.py, from the rows.txt files under the folders given.

  call_count.py DIR...
  call_count.py --self-test

Passes when, for every kind of call, at least 90 were measured with AudioSync
and 90 without it, none of those with AudioSync was heard on the receiver R,
every one played on A, the computer's own output, and each speaker lost no
more music a call than A does without AudioSync. Lost is all the music over
20 dB down, not the longest hole alone; dipped, over 6 dB down, is printed
beside it, as is row 12j: apps that start as the capture thread stands still.
"""

import collections
import pathlib
import re
import sys
import tempfile

ROW = re.compile(r"^ROW row=12k-(.+)-(with|without)-audiosync-(\d+) ")
STALL = re.compile(r"^ROW row=12j-")
KINDS = ("first", "later", "later-playing", "late-5s", "late-60s")
CALLS = 90
# Of the 6 s from when its sound is asked for; Chrome's connection takes up to half a second.
PLAYED = 4000


def median(values):
    return sorted(values)[len(values) // 2]


def share(values):
    return f"{sum(v > 0 for v in values)}/{len(values)}, median {median(values):.0f} ms, longest {max(values):.0f} ms"


def each(values):
    return sum(values) / len(values)


def main(folders):
    calls, stalls, unmeasured = collections.defaultdict(list), collections.defaultdict(list), []
    for path in sorted(path for folder in folders for path in pathlib.Path(folder).rglob("rows.txt")):
        for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
            values = dict(part.split("=", 1) for part in line.split() if "=" in part)
            if " verdict=NOT_MEASURED " in line:
                unmeasured.append(f"{path.parent.name}: {line[4:]}")
            elif STALL.match(line):
                stalls[round(float(values["stalled_ms"]), -1) > 0].append(values)
            elif found := ROW.match(line):
                calls[found[1], found[2]].append((f"{path.parent.name} session {found[3]} at {values['at']}", values))
    passed, bad = True, []
    for kind in KINDS:
        ours, alone = calls[kind, "with"], calls[kind, "without"]
        print(f"CALLS {kind}: {len(ours)} with AudioSync, {len(alone)} without")
        if not ours or not alone:
            passed = False
            continue

        def ms(side, key):
            return [float(values[key]) for _, values in side]

        heard, usual = ms(ours, "r_call_ms"), each(ms(alone, "a_lost_ms"))
        silent = sum(played < PLAYED for played in ms(ours, "a_call_ms") + ms(alone, "a_call_ms"))
        lost = {name: ms(ours, f"{name}_lost_ms") for name in "ar"}
        print(f"  heard on R {share(heard)}\n  not played whole on A {silent}/{len(ours) + len(alone)}")
        for side in (ours, alone):
            opened = [float(values.get("mic_ms", "nan")) for _, values in side]
            print(f"  microphone open {'with' if side is ours else 'without'} AudioSync after {share(opened)}")
        for name, side in (("a", ours), ("r", ours), ("a", alone)):
            print(f"  music lost on {name.upper()} {'with' if side is ours else 'without'} AudioSync "
                  f"{share(ms(side, f'{name}_lost_ms'))}, {each(ms(side, f'{name}_lost_ms')):.1f} ms a call; "
                  f"dipped {share(ms(side, f'{name}_dipped_ms'))}")
        passed &= (min(len(ours), len(alone)) >= CALLS and max(heard) == 0 and silent == 0
                   and all(each(values) <= usual for values in lost.values()))
        bad += [f"  {kind}, {where}: R plays {values['r_call_ms']} ms of the call from {values['r_call_from_ms']} ms, A "
                f"{values['a_call_ms']} ms; music lost R {values['r_lost_ms']} ms (longest hole {values['r_gap_ms']}), A {values['a_lost_ms']} ms"
                for where, values in ours
                if float(values["r_call_ms"]) > 0 or float(values["a_call_ms"]) < PLAYED
                or max(float(values["r_lost_ms"]), float(values["a_lost_ms"])) > usual]
    if bad:
        print("\n".join(["Calls with AudioSync that broke a rule:", *bad]))
    for still, starts in sorted(stalls.items()):
        lost = [float(values["app_lost_ms"]) for values in starts]
        gone = sum(ms >= float(values["app_measured_ms"]) for ms, values in zip(lost, starts))
        print(f"STARTS of an app in a call, {'the capture thread standing still' if still else 'no stall'}: "
              f"sound lost on R from 1 s on {share(lost)}, silent throughout {gone}")
    if unmeasured:
        print("\n".join(["NOT MEASURED:", *unmeasured]))
    print("PASS" if passed else "FAIL")
    return 0 if passed else 1


def self_test():
    """One set of rows that passes and, per rule, one that breaks it alone."""
    def verdict(change=lambda kind, side, n: {}, calls=CALLS):
        with tempfile.TemporaryDirectory() as folder:
            with open(pathlib.Path(folder) / "rows.txt", "w", encoding="utf-8") as out:
                for kind in KINDS:
                    for side in ("with", "without"):
                        for n in range(calls):
                            values = {"at": "00:00:00.000Z", "a_call_ms": 5600, "a_lost_ms": 0, "a_dipped_ms": 0, "a_gap_ms": 0}
                            if side == "with":
                                values |= {"r_call_ms": 0, "r_call_from_ms": "nan", "r_lost_ms": 0, "r_dipped_ms": 0, "r_gap_ms": 0}
                            values |= change(kind, side, n)
                            out.write(f"ROW row=12k-{kind}-{side}-audiosync-{n} system=windows verdict=REPORT "
                                      + " ".join(f"{key}={value}" for key, value in values.items()) + "\n")
            return main([folder]) == 0

    def once(kind, side, **values):
        return lambda k, s, n: values if (k, s, n) == (kind, side, 7) else {}

    cases = [("all clean", verdict(), True),
             ("one call heard on R", verdict(once("late-60s", "with", r_call_ms=20)), False),
             ("one call not on A", verdict(once("later", "with", a_call_ms=0)), False),
             ("a call never played without AudioSync", verdict(once("first", "without", a_call_ms=0)), False),
             ("music lost on R", verdict(once("later-playing", "with", r_lost_ms=10)), False),
             ("music lost on A", verdict(once("first", "with", a_lost_ms=30)), False),
             ("as much lost without AudioSync", verdict(lambda k, s, n: {"a_lost_ms": 10} | ({"r_lost_ms": 10} if s == "with" else {})), True),
             ("a call short", verdict(calls=CALLS - 1), False)]
    wrong = [name for name, got, wanted in cases if got != wanted]
    print("self-test: " + (f"wrong for {', '.join(wrong)}" if wrong else f"{len(cases)} cases right"))
    return 1 if wrong else 0


if __name__ == "__main__":
    sys.exit(self_test() if sys.argv[1:] == ["--self-test"] else main(sys.argv[1:]))
