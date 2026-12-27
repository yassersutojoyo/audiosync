"""What the slow output was given, from its recording: each program's sound by
the way it came, told apart by how far behind the program it is."""
import glob
import re
import sys

import numpy as np
from noise import APP, OTHER, PERIOD

RATE = 48000
SEARCH = 8192
WINDOW = 960
HOP = 480
SAME = 8
REF = np.conj(np.fft.rfft(np.stack([APP, OTHER])))


def shifted(who, lag, start, length):
    return (APP, OTHER)[who][(start + np.arange(length) - lag) % PERIOD]


def paths(block, start):
    """The programs' (who, lag) in `block`, strongest first."""
    found, left = [], block.copy()
    for _ in range(8):
        spectrum = np.fft.rfft(left, PERIOD)
        score = np.fft.irfft(spectrum * REF, PERIOD) / (len(block) * 0.06**2)
        who, at = np.unravel_index(np.argmax(np.abs(score)), score.shape)
        rms = left.std() / 0.06
        if abs(score[who, at]) < max(0.03, 0.12 * rms):
            break
        found.append((int(who), int((at + start) % PERIOD)))
        basis = np.stack([shifted(w, lag, start, len(block)) for w, lag in found], 1)
        left = block - basis @ np.linalg.lstsq(basis, block, rcond=None)[0]
    return found


def apart(a, b):
    d = abs(a - b) % PERIOD
    return min(d, PERIOD - d) > SAME


def levels(sound, first, last):
    """Per hop: the frame, each program's ways with their levels, the rest."""
    seen = {}
    for start in range(first, last - SEARCH, 1920):
        for path in paths(sound[start : start + SEARCH], start):
            seen.setdefault(path, []).append(start)
    out = []
    for start in range(first, last - WINDOW, HOP):
        near = [p for p, at in seen.items() if min(abs(start - s - SEARCH // 2) for s in at) < SEARCH]
        block = sound[start : start + WINDOW]
        ways = [[], []]
        left = block
        if near:
            basis = np.stack([shifted(w, lag, start, WINDOW) for w, lag in near], 1)
            gains = np.linalg.lstsq(basis, block, rcond=None)[0]
            left = block - basis @ gains
            for (who, lag), gain in zip(near, gains):
                if gain < 0.02:
                    continue
                for way in ways[who]:
                    if not apart(way[0], lag):
                        way[1] += gain
                        break
                else:
                    ways[who].append([lag, float(gain)])
        out.append((start + WINDOW // 2, ways, float(left.std() / 0.06)))
    return out


def spans(rows, change):
    """The ways each program is heard, as spans in ms from the change."""
    lines, last = [], None
    for frame, ways, _ in rows:
        ms = round((frame - change) / 48)
        text = "; ".join(
            f"{name} " + (" + ".join(f"{g:.2f}" for _, g in sorted(w)) or "none")
            for name, w in zip(("app", "other"), ways)
        )
        shape = tuple(tuple(round(g, 1) for _, g in sorted(w)) for w in ways)
        if last and last[2] == shape:
            last[1] = ms
        else:
            last = [ms, ms, shape, text]
            lines.append(last)
    return [f"{a} to {b} ms: {t}" for a, b, _, t in lines if b - a >= 20]


def judge(folder, version):
    bad = []
    table = []
    for marks in sorted(glob.glob(f"{folder}/*.marks")):
        name = re.split(r"[\\/]", marks)[-1][:-6]
        text = open(marks).read()
        at = {k: int(v) for k, v in re.findall(r"^(PICK|CHANGE|END) (\d+)$", text, re.M)}
        clock = np.loadtxt(f"{folder}/{name}.f32.times")
        frame = lambda ns: int(np.interp(ns, clock[:, 0], clock[:, 1]))
        sound = np.fromfile(f"{folder}/{name}.f32", "<f4").reshape(-1, 2)[:, 0].astype(float)
        change, end = frame(at["CHANGE"]), min(frame(at["END"]), len(sound))
        pick = frame(at["PICK"]) if "PICK" in at else change
        rows = levels(sound, max(0, pick - RATE), end)
        before = [r for r in rows if r[0] < pick - 2400]
        after = [r for r in rows if r[0] >= change]
        late = [r for r in rows if r[0] >= end - RATE]
        said = lambda rows, who: float(np.median([sum(g for _, g in r[1][who]) for r in rows]))
        his = said(before, 0)
        for ok, what in (
            (his > 0.05, "the app's copy isn't heard before"),
            (said(before, 1) > 0.05, "the other program's copy isn't heard before"),
            (all(len(r[1][0]) == 1 for r in before[10:20]), "the app is heard twice before all"),
            (said(late, 0) > 0.05, "the app isn't heard at the end"),
            (said(late, 1) > 0.05, "the other program isn't heard at the end"),
            (np.median([r[2] for r in rows]) < 0.1, "the recording isn't explained by the two"),
        ):
            if not ok:
                bad.append(f"{version} {name}: {what}")
        def twice(rows):
            both = [r for r in rows if len([g for _, g in r[1][0] if g > 0.05 * his]) > 1]
            loud = max((np.hypot.reduce([g for _, g in r[1][0]]) for r in both), default=0.0)
            return 10 * len(both), float(loud)
        top = max((np.hypot.reduce([g for _, g in r[1][0]] or [0.0]) for r in after), default=0.0)
        waits, loud = twice([r for r in rows if pick <= r[0] < change])
        ms, both = twice(after)
        read = re.search(r"read_ms=(\d+).*faded_after_ms=(\d+)", text)
        table.append(
            f"TABLE {version} {name}: read {read[1]} ms, fade counted done after {read[2]} ms | his level "
            f"{his:.2f} | pick to change: app twice {waits} ms, {loud:.2f} | after the change: app twice "
            f"{ms} ms, {both:.2f}, loudest {top:.2f}, at the end {said(late, 0):.2f} | not explained "
            f"{max(r[2] for r in rows):.2f}"
        )
        print(f"\n== {version} {name}")
        print("\n".join(spans(rows, change)))
    print("\n" + "\n".join(table))
    if len(table) != 12:
        bad.append(f"{version}: {len(table)} scenes of 12")
    return bad


if __name__ == "__main__":
    unmet = judge(sys.argv[1], sys.argv[2])
    for line in unmet:
        print("UNMET", line)
    sys.exit(bool(unmet))
