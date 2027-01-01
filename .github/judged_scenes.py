"""Which scene jobs a workflow plays without judging them, which scene tests the final workflow leaves out, which judge file defines a name twice, and whether the judge still catches the faults it puts into a scene's row."""

import ast
import collections
import glob
import os
import re
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
NAME = "Off at 0.76, he sets 0.2, nothing between, On {} ms after the fade, fade 20, Off 100 ms after a look, {}"
# Why a test has no row.
NO_ROW = {"scene_of_the_5000": "prints 156 short scenes to read, asserts nothing, and no judge compares it",
          "orders_traced": "prints two drawn orders look by look to read, asserts nothing, and no judge compares it"}
# Tests that play a part of another test's orders.
WITHIN = {"a_wait_after_his_pick_or_start_line_by_line": "replugged_line_by_line", "started_in_a_fade_line_by_line": "replugged_line_by_line"}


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


def without_a_row():
    """The tests of the scene files that no row of the final scenes plays, by name and why; a row plays every test its text is part of."""
    with open(os.path.join(HERE, "workflows", "final-scenes.yml"), encoding="utf-8") as file:
        rows = re.findall(r"- \{ fault: level-(?:both|head),.*?tests: ([\w:]+)", file.read())
    tests = []
    for name in ("level_after_kill_tests.rs", "any_order_lines.py"):
        with open(os.path.join(HERE, name), encoding="utf-8") as file:
            tests += re.findall(r"^#\[test\]\n(?:(?:#|//).*\n)*fn (\w+)", file.read(), re.M)
    left = [test for test in tests if not any(row in test for row in rows)]
    idle = sorted({row for row in rows if not any(row in test for test in tests)})
    why = NO_ROW | {test: f"its orders are among those of {whole}" for test, whole in WITHIN.items()}
    due = [test for test in left if test not in why]
    print(f"TESTS OF THE SCENE FILES: {len(tests)}, {len(tests) - len(left)} with a row among {len(rows)} rows")
    for test in left:
        print(f"WITHOUT A ROW {test}: {why.get(test, 'no reason kept')}")
    if due or idle:
        print(f"RED TESTS WITHOUT A ROW [{', '.join(due)}], ROWS WITHOUT A TEST [{', '.join(idle)}]")
    return bool(due or idle)


def defined_twice(text):
    """The names a judge file defines more than once at its top level, with their lines; a name made anew from its own value is one name."""
    lines = collections.defaultdict(list)
    for one in ast.parse(text).body:
        if isinstance(one, (ast.FunctionDef, ast.ClassDef)):
            lines[one.name].append(one.lineno)
        elif isinstance(one, (ast.Import, ast.ImportFrom)):
            for name in one.names:
                lines[name.asname or name.name].append(one.lineno)
        elif isinstance(one, (ast.Assign, ast.AnnAssign)) and one.value:
            read = {part.id for part in ast.walk(one.value) if isinstance(part, ast.Name)}
            for target in one.targets if isinstance(one, ast.Assign) else [one.target]:
                for part in ast.walk(target):
                    if isinstance(part, ast.Name) and isinstance(part.ctx, ast.Store) and part.id not in read:
                        lines[part.id].append(one.lineno)
    return {name: at for name, at in lines.items() if len(at) > 1}


def names_twice():
    """Whether a judge file defines a name twice, and whether each way to do so, put into same_ends.py, is seen."""
    twice = []
    for path in sorted(glob.glob(os.path.join(HERE, "*.py"))):
        with open(path, encoding="utf-8") as file:
            text = file.read()
        twice += [f"{os.path.basename(path)}: {name} at lines {at}" for name, at in defined_twice(text).items()]
        if os.path.basename(path) == "same_ends.py":
            judge = text
    print(f"{'RED ' if twice else ''}NAMES DEFINED TWICE: {len(twice)} [{'; '.join(twice)}]")
    plants = {"end_of": "def end_of(side):\n    return side\n", "FOUND": "FOUND = {}\n", "math": "import numpy as math\n"}
    missed = [name for name, more in plants.items() if list(defined_twice(f"{judge}\n{more}")) != [name]]
    print(f"{'RED ' if missed else ''}NAMES PUT IN TWICE: {len(plants) - len(missed)} of {len(plants)} seen {missed or ''}")
    return bool(twice or missed)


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
    rowless = without_a_row()
    doubled = names_twice()
    with tempfile.TemporaryDirectory() as folder:
        logs = [os.path.join(folder, name) for name in ("v094.txt", "now.txt")]
        for log, version in zip(logs, ("0.9.4", "0.9.5")):
            with open(log, "w", encoding="utf-8") as file:
                file.write(played(version, version != "0.9.4"))
        run = subprocess.run([sys.executable, os.path.join(HERE, "same_ends.py"), *logs], capture_output=True, text=True, encoding="utf-8")
    planted = [line for line in run.stdout.splitlines() if line.startswith("PLANTED SCENE ROW ")]
    caught = sum(line.endswith("red as wanted") for line in planted)
    # Two in a stretch that has a bound, its level and its END, one in a row without any, one row missing.
    good = run.returncode == 0 and caught == len(planted) == 4
    print("\n".join(planted + [line for line in run.stdout.splitlines() if line.startswith(("RED ", "COMPARED "))]) + run.stderr[-600:])
    print(f"{'' if good else 'RED '}FAULTS PUT INTO A SCENE: {caught} of {len(planted)} caught")
    sys.exit(bool(left) or rowless or doubled or not good)


main()
