"""Prints where each head's volumes leave 0.9.4's; fails only where an order was not played to its last step."""
import os
import re
import sys

folder, seeds = sys.argv[1], sys.argv[2].split()
OLD, HEADS = "v0.9.4", ["f0945388b", "82615ccda", "4d3f4f563"]
SAME = re.compile(r"SAME \S+ (\d+) (true|false) (\d+) (.*?): \[([^\]]*)\] ")
LOOK = re.compile(r"LOOK \S+ (\d+) (\d+): \[([^\]]*)\]")
OUTPUTS = ["speakers", "headset", "desk", "desk, other port"]


def read(tree):
    """The steps of each order, with a Wait's looks, and what went wrong."""
    orders, looks, bad = {}, [], []
    path = f"{folder}/{tree}.txt"
    if not os.path.exists(path):
        return orders, [f"{tree}: no log"]
    with open(path, encoding="utf-8", errors="replace") as log:
        for line in log:
            if found := LOOK.match(line):
                at, look, levels = found.groups()
                looks.append((f"step {int(at) - 1}, look {look}", [float(one) for one in levels.split(", ")]))
            elif found := SAME.match(line):
                seed, linux, at, act, levels = found.groups()
                end = (f"step {at}, {act}", [float(one) for one in levels.split(", ")])
                orders.setdefault(seed, []).append((linux, act, looks, end))
                looks = []
            elif line.startswith("PANIC") or re.match(r"LEFT .*: (?!0 )", line):
                bad.append(f"{tree}: {line.strip()}")
                looks = []
    return orders, bad


trees, red = {}, []
for tree in [OLD, *HEADS]:
    trees[tree], bad = read(tree)
    red += bad
for seed in seeds:
    acts = [step[:2] for step in trees[OLD].get(seed, [])]
    if not acts or acts[-1][1] != "Wait(8000)":
        red.append(f"{OLD}: order {seed} was not played to its last step")
    for head in HEADS:
        steps = trees[head].get(seed, [])
        if not steps or [step[:2] for step in steps] != acts:
            red.append(f"{head}: order {seed} was not played to its last step, or took other steps")
            continue
        apart = []
        for was, now in zip(trees[OLD][seed], steps):
            for (place, one), (_, other) in zip([*was[2], was[3]], [*now[2], now[3]]):
                for output, a, b in zip(OUTPUTS, one, other):
                    if abs(a - b) > 0.002:
                        apart.append(f"{place}: {output} {a} in 0.9.4, {b} here")
        system = "Linux" if steps[0][0] == "true" else "Windows"
        print(f"TABLE {seed} {system} {head}: {len(apart)} places, first {apart[0] if apart else 'none'}")
        for line in apart[1:]:
            print(f"  then {line}")
for line in red:
    print(f"RED {line}")
sys.exit(bool(red))
