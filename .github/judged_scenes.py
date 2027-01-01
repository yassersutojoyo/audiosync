"""Which scene jobs a workflow plays without judging them, and whether the judge still catches the faults it puts into a scene's row."""

import glob
import os
import re
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
NAME = "Off at 0.76, he sets 0.2, nothing between, On {} ms after the fade, fade 20, Off 100 ms after a look, {}"


def skipped(path):
    """The scenes left out by the condition of the step that runs the judge, or all where no step runs it."""
    with open(path, encoding="utf-8") as file:
        text = file.read()
    scenes = sorted(set(re.findall(r"fault: level-(?:both|undo-[\w-]+),.*?tests: ([\w:]+)", text)))
    judges = [step for step in re.split(r"\n\s+- ", text) if re.search(r"run:.*same_ends\.py", step)]
    if scenes and not judges:
        return scenes
    conditions = [line for step in judges for line in step.splitlines() if re.match(r"\s*if:", line)]
    return sorted({one for line in conditions for one in re.findall(r"matrix\.(?:tests|only)[^&|]*?'([^']+)'", line)} | {"false" for line in conditions if "false" in line})


def played(version, sooner):
    """A log of 240 rows, 32 of them on Linux with the copy of ours 350 ms sooner, the rest alike."""
    lines = []
    for row in range(240):
        linux = row < 32
        waits = 50 if linux and sooner else 400
        spans = f"0.76 for {waits} ms (nothing), 0.76 for {450 - waits} ms (AudioSync's copy), 0.20 for 8000 ms (AudioSync's copy)"
        if not linux:
            spans = "0.20 for 8000 ms (the computer's own sound)"
        name = NAME.format(row, "Linux" if linux else "Windows")
        lines.append(f"BESIDE {version} {name} | started after {waits} ms, its copy never; {spans}; writes []; ends at 0.20, he set 0.20: his last level")
    return "\n".join([*lines, "test audio::clock_set_between_an_off_and_an_on ... ok", ""])


def main():
    left = [f"{os.path.basename(path)}: {one}" for path in sorted(glob.glob(os.path.join(HERE, "workflows", "*.yml"))) for one in skipped(path)]
    print(f"{'RED ' if left else ''}SCENE JOBS WITHOUT A JUDGE: {len(left)} [{', '.join(left)}]")
    with tempfile.TemporaryDirectory() as folder:
        logs = [os.path.join(folder, name) for name in ("v094.txt", "now.txt")]
        for log, version in zip(logs, ("0.9.4", "0.9.5")):
            with open(log, "w", encoding="utf-8") as file:
                file.write(played(version, version != "0.9.4"))
        run = subprocess.run([sys.executable, os.path.join(HERE, "same_ends.py"), *logs], capture_output=True, text=True, encoding="utf-8")
    planted = [line for line in run.stdout.splitlines() if line.startswith("PLANTED SCENE ROW ")]
    caught = sum(line.endswith("red as wanted") for line in planted)
    # One in a stretch that has a bound, one in a row without any, one row missing.
    good = run.returncode == 0 and caught == len(planted) == 3
    print("\n".join(planted + [line for line in run.stdout.splitlines() if line.startswith(("RED ", "COMPARED "))]) + run.stderr[-600:])
    print(f"{'' if good else 'RED '}FAULTS PUT INTO A SCENE: {caught} of {len(planted)} caught")
    sys.exit(bool(left) or not good)


main()
