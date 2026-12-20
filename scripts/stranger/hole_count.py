#!/usr/bin/env python3
"""Counts the calls of row 12n where the music fell over 20 dB on a speaker, with
AudioSync streaming and without it, from the rows.txt files under the folders given.

  hole_count.py DIR...

A is the computer's speaker, B its second one on Linux, and R the AirPlay
receiver; S, the system's own output while AudioSync streams, is counted apart,
since a gap there is not ours. On Linux it counts the leaks too: the call heard
on B or R, and the music in the call's microphone.
"""

import pathlib
import re
import sys

ROW = re.compile(r"^ROW row=12g-music-in-calls-(with|without)-audiosync-(\d+) ")


def main(folders):
    calls = {"with": 0, "without": 0}
    holes = {"with": [], "without": []}
    system_gaps = 0
    leaks = {"with": [], "without": []}
    for folder in folders:
        for path in sorted(pathlib.Path(folder).rglob("rows.txt")):
            for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
                found = ROW.match(line)
                if not found:
                    continue
                side, round_ = found[1], found[2]
                values = dict(part.split("=", 1) for part in line.split() if "=" in part)
                call = 1
                while f"{call}_a_gap_ms" in values:
                    calls[side] += 1
                    gaps = {name: float(values.get(f"{call}_{name}_gap_ms", 0)) for name in "abrs"}
                    system_gaps += gaps["s"] > 0
                    heard = {name: sum(float(values.get(f"{call}_{name}_call_{when}_ms", 0)) for when in ("at_start", "later"))
                             for name in "br"}
                    mic = float(values.get(f"{call}_mic_music_ms", 0))
                    if any(heard.values()) or mic:
                        leaks[side].append(f"{path.parent.name} round {round_} call {call}: "
                                           + ", ".join(f"call on {name.upper()} {ms:.0f} ms" for name, ms in heard.items())
                                           + f", music in the mic {mic:.0f} ms, at most {values.get(f'{call}_mic_music_max')} dB")
                    if gaps["a"] > 0 or gaps["b"] > 0 or gaps["r"] > 0:
                        holes[side].append(
                            f"{path.parent.name} round {round_} call {call}: "
                            + ", ".join(f"{name.upper()} {gaps[name]:.0f} ms, lowest {values[f'{call}_{name}_lowest']} dB"
                                       for name in "abr" if f"{call}_{name}_lowest" in values)
                            + f", zero holes {values.get(f'{call}_capture_zero_holes', '-')}"
                            + f", filled frames {values.get(f'{call}_capture_filled_frames', '-')}")
                    call += 1
    for side in ("with", "without"):
        print(f"HOLES {side} AudioSync: {len(holes[side])}/{calls[side]}"
              + "".join(f"\n  {hole}" for hole in holes[side]))
    print(f"system output gaps while AudioSync streams: {system_gaps}/{calls['with']}")
    for side in ("with", "without"):
        print(f"LEAKS {side} AudioSync: {len(leaks[side])}/{calls[side]}" + "".join(f"\n  {leak}" for leak in leaks[side]))
    return 0 if calls["with"] and calls["without"] else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
