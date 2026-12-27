"""Opens each version three times without a start and counts the device rescans
the launch asks for, then moves macOS's default output to one that isn't listed.

launches.py <tool> <log folder> <v0.9.4's app> <the app before the guard> <our app>
Exits 1 unless ours asks as often as 0.9.4, the one before it once more, and the
moved default still asks for its rescan. Only for a throwaway CI Mac.
"""
import re
import subprocess
import sys
import time
from pathlib import Path

TOOL, LOGS, APPS = sys.argv[1], Path(sys.argv[2]), sys.argv[3:6]
DOMAIN = "io.github.yassersutojoyo.audiosync"
counts, moved, bad = {}, {}, []


def out(*command):
    return subprocess.run([str(c) for c in command], stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          text=True, errors="replace", timeout=60).stdout.strip()


print("outputs:\n" + out(TOOL, "outputs"))
for label, app in zip(("0.9.4", "before", "ours"), APPS):
    for number in (1, 2, 3):
        said = LOGS / f"launch-{label}-{number}.txt"
        out("defaults", "delete", DOMAIN)
        out("defaults", "write", DOMAIN, "permissionsUsedBefore", "-bool", "true")
        out(TOOL, "default", "BlackHole2ch_UID")
        time.sleep(1)
        out("open", "-n", "--env", "START=none", "--stdout", said, "--stderr", said, app)
        time.sleep(10)
        first = re.findall(r"(?m)^\d.* (RESCAN (?:asked by .*|begins))$", said.read_text(errors="replace"))
        out(TOOL, "default", "BlackHole16ch_UID")
        time.sleep(3)
        text = said.read_text(errors="replace")
        rest = re.findall(r"(?m)^\d.* (RESCAN (?:asked by .*|begins))$", text)[len(first):]
        pid = out("pgrep", "-f", app + "/Contents/MacOS/AudioSync").split()
        print(f"{label}, launch {number}: {first or 'no rescan'}; the default output moved: {rest or 'no rescan'}", flush=True)
        if "LAUNCHED" not in text or not pid:
            bad.append(f"{label}, launch {number}: the app doesn't stand: {text[-400:]}")
        counts.setdefault(label, []).append(first.count("RESCAN begins"))
        moved.setdefault(label, []).append(any("+Outputs.swift" in line for line in rest) and "RESCAN begins" in rest)
        if pid:
            out("kill", "-9", *pid)
        time.sleep(2)
out(TOOL, "default", "BlackHole2ch_UID")
print("rescans at the launch:", counts, "| the moved default asked for one:", moved)
if counts["ours"] != counts["0.9.4"]:
    bad.append("ours doesn't ask as often as 0.9.4")
if counts["before"] != [count + 1 for count in counts["0.9.4"]]:
    bad.append("the app before the guard doesn't ask once more than 0.9.4, so this proves nothing")
if not all(moved["ours"]):
    bad.append("a default output that isn't listed asks for no rescan")
print("\n".join(bad) or "as wanted")
sys.exit(1 if bad else 0)
