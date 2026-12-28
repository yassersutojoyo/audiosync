"""Beside each louder row of a cross job (ours slow, 0.9.4 quick), 0.9.4's own row from the job where both are slow (this branch only).
Takes the log of the cross job and the log of the slow one."""
import collections
import re
import sys

ROW = re.compile(r"FOLLOW (\S+) (.*?, (?:Linux|Windows)) \| (.*)$")
PARTS = {"level by 100 ms": (0, 3), "length of the computer's own sound": (1, 4), "END": (2, 5)}


def rows(path):
    """What plays while it streams and after the Stop, by version and row."""
    with open(path, encoding="utf-8", errors="replace") as file:
        return {(got[1], got[2]): got[3].split(" | ")[1:] for line in file if (got := ROW.match(line.rstrip()))}


def unlike(one, two):
    return [name for name, parts in PARTS.items() if any(one[at] != two[at] for at in parts)]


cross, slow = sys.argv[1:3]
crossed, slowed = rows(cross), rows(slow)
counts = collections.Counter()
with open(cross, encoding="utf-8", errors="replace") as file:
    red = [line for line in file if line.startswith("ACROSS RED ") and "LOUDER" in line]
for line in red:
    name = re.match(r"ACROSS RED (.*?, (?:Linux|Windows)):", line)[1]
    ours, quick, had, again = (side.get((version, name)) for side, version in
                               ((crossed, "0.9.5"), (crossed, "0.9.4"), (slowed, "0.9.4"), (slowed, "0.9.5")))
    if None in (ours, quick, had, again):
        counts["a value missing"] += 1
        print(f"MISSING {name}")
        continue
    apart = unlike(had, ours)
    counts["0.9.4 slow is ours slow" if not apart else "0.9.4 slow is not ours slow"] += 1
    counts["ours is the same in both jobs" if not unlike(ours, again) else "ours differs between the two jobs"] += 1
    if apart:
        print(f"OURS {name}: apart from 0.9.4 slow in {', '.join(apart)}\n  ours slow   {' | '.join(ours)}\n"
              f"  0.9.4 slow  {' | '.join(had)}\n  0.9.4 quick {' | '.join(quick)}")
print(f"SLOW TWINS of {len(red)} louder rows: " + "; ".join(f"{what} {count}" for what, count in sorted(counts.items())))
