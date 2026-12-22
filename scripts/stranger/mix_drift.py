#!/usr/bin/env python3
"""Says from a log of mix_drift.rs how far two apps in one mix moved apart, and what the mix lost.

  mix_drift.py drift.log [made-up-50.log ...]

"As captured" is how far one app's frames fell behind the other's before the mix. The mix sums them
frame by frame, so the listener hears the app that fell behind too early, by as much: that is "in the
mix". It lets the distance grow to 60 ms, then plays silence in that app.
The result to look for is the line "RESULT apart"; the last line is the verdict:

  SAME      both apps keep one time, so the mix never has to put them right
  DRIFT     they slip, with the time until the mix first puts them right
  UNTESTED  they keep one time, but the two outputs' clocks agreed too, as two sound cards' may not
  VOID      the run says nothing: a log cut short, or an app that didn't play
"""

import pathlib
import statistics
import sys

RATE = 48_000
AFTER_MINUTES = (10, 30, 60)
SAME_PPM = 0.5
# MAX_LAG_FRAMES in desktop/src/audio/mix.rs.
ALLOWED_MS = 60


def read(path):
    run, apps = {}, {"music": [], "game": []}
    for line in pathlib.Path(path).read_text(encoding="utf-8").splitlines():
        kind, *pairs = line.split()
        values = dict(pair.split("=", 1) for pair in pairs)
        if kind == "run":
            run = values
            continue
        row = {key: float(values[key]) for key in ("t", "end", "frames", "played", "heard_at")}
        for side in ("captured", "mix"):
            row[side] = [int(count) for count in values[side].split(",")]
        apps[values["name"]].append(row)
    return run, apps


def level(points, minute):
    """The middle value of the minute that starts then."""
    return statistics.median(value for t, value in points if minute <= t / 60 < minute + 1)


def ppm(points):
    """How fast `points`, in ms, grow."""
    return statistics.linear_regression(*zip(*points)).slope * 1e3


def lost(rows, side):
    """What was lost after the first second: holes, and ms silent, cut and doubled."""
    holes, *frames = (last - first for first, last in zip(rows[0][side], rows[-1][side]))
    return [holes, *(count * 1e3 / RATE for count in frames)]


def told(counts):
    holes, silent, cut, doubled = counts
    return f"{holes} holes, {silent:.0f} ms silent, {cut:.0f} ms of its sound cut, {doubled:.0f} ms doubled"


def main(path):
    run, apps = read(path)
    minutes = float(run["minutes"])
    for name, rows in apps.items():
        if len(rows) < 0.95 * minutes * 60:
            return "VOID", f"{name}: {len(rows)} of {minutes * 60:.0f} seconds logged"
        if (silent := lost(rows, "captured")[1]) > 0.01 * minutes * 60e3:
            return "VOID", f"{name} itself was silent for {silent:.0f} ms"
    marks = [mark for mark in AFTER_MINUTES if mark < minutes] or [minutes - 1]

    def after(points):
        start = level(points, 0)
        return ", ".join(f"{mark:g} min {level(points, mark) - start:+.2f} ms" for mark in marks)

    slips, clocks = {}, {}
    for name, rows in apps.items():
        slips[name] = [(row["t"], (row["end"] - row["frames"] / RATE) * 1e3) for row in rows]
        clocks[name] = -ppm([(row["t"], (row["end"] - row["played"] / RATE) * 1e3) for row in rows])
        first = next((row["t"] for row in rows if row["mix"][0] > rows[0]["mix"][0]), None)
        print(f"RESULT {name}: behind the computer's clock after {after(slips[name])}; "
              f"in the mix {told(lost(rows, 'mix'))}"
              + (f", the first after {first / 60:.1f} min" if first else "")
              + f"; its own {told(lost(rows, 'captured'))}; its output runs {clocks[name]:+.2f} ppm fast")
    pairs = list(zip(apps["music"], apps["game"]))
    captured = [(one[0], one[1] - two[1]) for one, two in zip(slips["game"], slips["music"])]
    heard = [(music["t"], (game["heard_at"] - music["heard_at"]) * 1e3) for music, game in pairs]
    print(f"RESULT apart: game behind music as captured after {after(captured)}; "
          f"game ahead of music in the mix {level(heard, 0):+.2f} ms at the start, and further by {after(heard)}")
    drift = ppm(captured)
    if abs(drift) > SAME_PPM:
        first = ALLOWED_MS / abs(drift) * 1e3 / 60
        return "DRIFT", (f"{'game' if drift > 0 else 'music'} falls behind by {abs(drift):.2f} ppm, "
                         f"so the mix first puts it right after about {first:.0f} min")
    if run.get("outputs") == "2" and abs(clocks["music"] - clocks["game"]) <= SAME_PPM:
        return "UNTESTED", f"{drift:+.2f} ppm apart, but the two outputs' clocks agree too"
    return "SAME", f"{drift:+.2f} ppm apart"


if __name__ == "__main__":
    failed = False
    for log in sys.argv[1:]:
        print(f"{pathlib.Path(log).stem}:")
        verdict, text = main(log)
        print(f"VERDICT {verdict}: {text}")
        failed |= verdict == "VOID"
    sys.exit(failed)
