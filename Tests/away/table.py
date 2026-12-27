"""Turns one scene's lines into a table row, or a crash report into its stack.

table.py row <scene> <lines file>: exits 1 when the row has a gap.
table.py crash <report folder>: prints the newest report's crashed thread.
"""
import json
import re
import sys
from pathlib import Path


def crash(folder):
    reports = sorted(Path(folder).glob("AudioSync*.ips"), key=lambda path: path.stat().st_mtime)
    if not reports:
        print("no crash report")
        return
    report = json.loads(reports[-1].read_text().split("\n", 1)[1])
    print("crash:", report.get("exception"), report.get("asi"))
    images = report.get("usedImages", [])
    for frame in report["threads"][report.get("faultingThread", 0)]["frames"][:60]:
        name = images[frame["imageIndex"]].get("name", "?")
        print("  ", name, frame.get("symbol", hex(frame.get("imageOffset", 0))))


def row(scene, path):
    app, meter, answers = [], [], []
    for line in Path(path).read_text().splitlines():
        kind, at, rest = line.split(None, 2)
        {"AWAY": app, "METER": meter, "RECEIVER": answers}[kind].append((float(at), rest))
    states = [(at, text) for at, text in app if " session " in text]
    runs = [(at, text) for at, text in states if "session runs" in text]
    if not runs:
        print(f"ROW {scene} | no session ran")
        return 1
    began = runs[0][0]
    over = next((at for at, text in states if at > began and "session runs" not in text), None)
    stop = next((at for at, text in app if "STOP:" in text), None)
    end = stop or over
    last = max(((at, text) for at, text in runs if end and at <= end), default=runs[-1])[1]
    by_hand = any("turn-off called by hand" in text for _, text in app)
    refused = [at for at, text in answers if " 40" in text]
    left = next((at for at, text in states if at > began and "AABBCCDDEEFF" not in text.split("AirPlay on", 1)[1]
                 .split("local on")[0]), None)
    if "held" in scene:
        turned = "its switch stays on" if "BlackHole16ch" in last.split("local on", 1)[1].split("]")[0] else "it went off"
    elif left and (stop is None or left <= stop):
        turned = f"off {left - began:.1f} s after the start" + (" (turn-off called by hand)" if by_hand else "")
    else:
        turned = "its switch stays on"
    during = [text for at, text in meter if end and began + 1 < at < end]
    before = [text for at, text in meter if at < began + 1]
    during = during or before[-1:]
    after = next(((at, text) for at, text in meter if end and at >= end and "HEARD" in text), None)
    cells = {
        "session started": "yes",
        "refusals answered": str(len(refused)) if "held" not in scene else "none, the output is held",
        "the refusing speaker": turned,
        "session": f"runs until Stop, {stop - began:.0f} s" if stop
        else (f"ends by itself after {over - began:.1f} s" if over else ""),
        "own mute": "the tap mutes" if "MUTES" in last else "no muting tap",
        "capture has had sound": last.split("capture has had sound ", 1)[1].split(",")[0],
        "measured sound meanwhile": " / ".join(sorted(set(during))),
        "sound back": f"{max(0, after[0] - end):.2f} s after the {'Stop' if stop else 'end'}, {after[1]}" if after else "",
    }
    if during and all("HEARD" in text for text in during):
        cells["sound back"] = "it was never gone"
    print(f"ROW {scene} | " + " | ".join(f"{name}: {value or 'MISSING'}" for name, value in cells.items()))
    return 0 if all(cells.values()) else 1


if sys.argv[1] == "crash":
    crash(sys.argv[2])
else:
    sys.exit(row(sys.argv[2], sys.argv[3]))
