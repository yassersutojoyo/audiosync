#!/usr/bin/env python3
"""Counts the calls of row 12n where the music fell over 20 dB on a speaker, with
AudioSync streaming and without it, from the rows.txt files under the folders given,
and how long each call leaked: heard on the receiver, and the music in its microphone.

  hole_count.py DIR...

A is the computer's speaker and R the AirPlay receiver; S, the system's own
output while AudioSync streams, is counted apart, since a gap there is not ours.
Fails when the calls with AudioSync break off more often or longer than the
released 0.9.4 did (10 in 120, none over 70 ms), when the call is heard on the
receiver for a median over 200 ms or longer than on ef9d24ef0 (1170 ms, run
50568423411), or when its microphone hears sound longer than there (65 ms, with
one 5 ms poll of slack). Row 12c's CPU and memory are printed beside.
"""

import pathlib
import re
import sys

ROW = re.compile(r"^ROW row=12g-music-in-calls-(with|without)-audiosync-(\d+) ")
RATE_LIMIT = 10 / 120
LONGEST_LIMIT = 70
LEAK_MEDIAN_LIMIT = 200
LEAK_LONGEST_LIMIT = 1170
MIC_LONGEST_LIMIT = 70
COST = re.compile(r"^ROW row=12c-cost-three-players-\d+ ")


def median(values):
    return sorted(values)[len(values) // 2] if values else 0


def spread(values):
    if not values:
        return "none measured"
    return (f"{sum(v > 0 for v in values)}/{len(values)} over 0, median {median(values):.0f} ms, "
            f"longest {max(values):.0f} ms")


def main(folders):
    calls = {"with": 0, "without": 0}
    holes = {"with": [], "without": []}
    lengths = []
    leaks = {"r": [], "mic": [], "s": []}
    first, later = [0, 0], [0, 0]
    system_gaps = 0
    for folder in folders:
        for path in sorted(pathlib.Path(folder).rglob("rows.txt")):
            for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
                if COST.match(line):
                    print("COST " + " ".join(part for part in line.split() if part.startswith(("cpu_", "private_"))))
                found = ROW.match(line)
                if not found:
                    continue
                side, round_ = found[1], found[2]
                values = dict(part.split("=", 1) for part in line.split() if "=" in part)
                call = 1
                while f"{call}_a_gap_ms" in values:
                    calls[side] += 1
                    gaps = {name: float(values.get(f"{call}_{name}_gap_ms", 0)) for name in "ars"}
                    if side == "with":
                        system_gaps += gaps["s"] > 0
                        leaks["s"].append(gaps["s"])
                        split = first if call == 1 else later
                        split[0] += gaps["a"] > 0 or gaps["r"] > 0
                        split[1] += 1
                        for key, field in (("r", f"{call}_r_call_ms"), ("mic", f"{call}_mic_heard_ms")):
                            if field in values:
                                leaks[key].append(float(values[field]))
                    if gaps["a"] > 0 or gaps["r"] > 0:
                        if side == "with":
                            lengths.append(max(gaps["a"], gaps["r"]))
                        holes[side].append(
                            f"{path.parent.name} round {round_} call {call}: "
                            + ", ".join(f"{name.upper()} {gaps[name]:.0f} ms, lowest {values[f'{call}_{name}_lowest']} dB"
                                       for name in "ar" if f"{call}_{name}_lowest" in values)
                            + f", zero holes {values.get(f'{call}_capture_zero_holes', '-')}"
                            + f", filled frames {values.get(f'{call}_capture_filled_frames', '-')}")
                    call += 1
    for side in ("with", "without"):
        print(f"HOLES {side} AudioSync: {len(holes[side])}/{calls[side]}"
              + "".join(f"\n  {hole}" for hole in holes[side]))
    print(f"system output gaps while AudioSync streams: {system_gaps}/{calls['with']}, {spread(leaks['s'])}")
    print(f"holes with AudioSync in first calls {first[0]}/{first[1]}, in later calls {later[0]}/{later[1]}")
    print(f"LEAK call heard on R in its first 2 s: {spread(leaks['r'])}")
    print(f"LEAK sound in the call's microphone in its first 2 s: {spread(leaks['mic'])}")
    if not calls["with"] or not calls["without"]:
        return 1
    rate, longest = len(holes["with"]) / calls["with"], max(lengths, default=0)
    leak, mic = leaks["r"] or [0], leaks["mic"] or [0]
    passed = (rate <= RATE_LIMIT and longest <= LONGEST_LIMIT and median(leak) <= LEAK_MEDIAN_LIMIT
              and max(leak) <= LEAK_LONGEST_LIMIT and max(mic) <= MIC_LONGEST_LIMIT)
    print(f"{'PASS' if passed else 'FAIL'}: holes with AudioSync {rate:.1%} (limit {RATE_LIMIT:.1%}), "
          f"longest {longest:.0f} ms (limit {LONGEST_LIMIT} ms); call on R median {median(leak):.0f} ms "
          f"(limit {LEAK_MEDIAN_LIMIT}), longest {max(leak):.0f} ms (limit {LEAK_LONGEST_LIMIT}); "
          f"microphone longest {max(mic):.0f} ms (limit {MIC_LONGEST_LIMIT})")
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
