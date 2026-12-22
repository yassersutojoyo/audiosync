#!/usr/bin/env python3
"""The verdict on rows 15 and 16 of system_volume_proof.py, from the rows.txt files under the folders given.

  check_count.py linux-stalls DIR...
  check_count.py downgrade DIR...
  check_count.py --self-test

linux-stalls passes when AudioSync took no output for stalled in 90 pauses of
the music, 90 changes of the quantum and 90 starts on a suspended output, and
the music came back each time. The control, PipeWire itself standing still,
must be told as a stall, or a count of none says nothing about the app.

downgrade passes when, on Windows and on Linux, no speaker plays louder in the
version before than its user had it in this one, none is silent beside one
that plays, and every setting is still there.

Each ends in one line with PASS, FAIL or UNTESTED. UNTESTED is a count that
fell short with nothing wrong in it, and never passes: the exit code is 0 for
PASS alone.
"""

import pathlib
import sys

RUNS = 90
KINDS = {"silence": "pauses", "quantum": "quantum changes", "suspend": "starts on a suspended output"}
SPEAKERS = {"windows": "AR", "linux": "ABR"}
VISITS = ("16-quieter", "16-louder")
SCENES = ("left", "old", "new")
# In dB: how much louder counts, as in the rows' own checks, and what is silence.
LOUDER, SILENT_BELOW = 0.5, -80.0


def lines(folders):
    for path in sorted(path for folder in folders for path in pathlib.Path(folder).rglob("rows.txt")):
        yield from ((path.parent.name, line) for line in path.read_text(encoding="utf-8", errors="replace").splitlines())


def values(line):
    return dict(part.split("=", 1) for part in line.split() if "=" in part)


def verdict(name, faults, short, told):
    result = "FAIL" if faults else "UNTESTED" if short else "PASS"
    print("\n".join([*(f"  fault: {fault}" for fault in faults), *(f"  short: {what}" for what in short),
                     f"{name} {result}: {told}"]))
    return result


def linux_stalls(found):
    runs = {kind: [] for kind in (*KINDS, "control")}
    faults, short = [], []
    for where, line in found:
        if line.startswith("STALLRUN "):
            run = values(line)
            runs[run["kind"]].append(run)
            if run["kind"] != "control" and (run["stalls"] != "0" or run["fault"] != "none"):
                faults.append(f"{where}: {line}")
        elif " verdict=NOT_MEASURED " in line:
            short.append(f"{where}: {line}")
    counted = {kind: [run for run in of_kind if run["counted"] == "yes"] for kind, of_kind in runs.items()}
    stalls = {kind: sum(int(run["stalls"]) for run in of_kind) for kind, of_kind in runs.items()}
    for kind, what in KINDS.items():
        if len(counted[kind]) < RUNS:
            short.append(f"{len(counted[kind])} of {RUNS} {what}")
        for measured in ("back_ms", "gap_ms"):
            times = sorted(float(run[measured]) for run in counted[kind] if measured in run)
            if times:
                print(f"  {kind} {measured}: median {times[len(times) // 2]:.0f}, longest {times[-1]:.0f}")
    if not stalls["control"]:
        short.append("the control's stall was not told")
    starts = [run for run in counted["suspend"] if run["first_requested"].isdigit()]
    empty = [run for run in starts if run["first_requested"] == "0"]
    later = max((int(run["zero_buffers"]) for run in empty if run["zero_buffers"].isdigit()), default=0)
    return verdict("LINUX STALLS", faults, short,
                   ", ".join(f"{len(counted[kind])} {what} {stalls[kind]} stalls" for kind, what in KINDS.items())
                   + f"; first buffers with requested = 0: {len(empty)} of {len(starts)} starts, at most {later} in a row"
                   + f"; the control's stall was told {stalls['control']} times")


def downgrade(found):
    results = {}
    found = list(found)
    for system, speakers in SPEAKERS.items():
        faults, short, over, settings = [], [], {}, 0
        levels = {}
        for where, line in found:
            what = values(line)
            if line.startswith("BACK ") and what["system"] == system:
                levels.setdefault((what["visit"], what["scene"]), {})[what["speaker"]] = float(what["had"]), float(what["older"])
            elif line.startswith("KEPT ") and what["system"] == system:
                settings += 1
                if what["kept"] != "yes":
                    faults.append(f"{where}: {line}")
            elif f"-{system}-" in where and (line.startswith("NOT_SAVED ") or " verdict=NOT_MEASURED " in line):
                short.append(f"{where}: {line}")
        for visit in VISITS:
            for scene in SCENES:
                heard = levels.get((visit, scene), {})
                plays = [name for name, (_, older) in heard.items() if older >= SILENT_BELOW]
                for name in speakers:
                    here = f"{visit} {scene} speaker {name}"
                    had, older = heard.get(name, (SILENT_BELOW - 1, SILENT_BELOW - 1))
                    if older > max(had, SILENT_BELOW) + LOUDER:
                        faults.append(f"{here}: louder, {had:.2f} dB before and {older:.2f} dB in the version before")
                    elif had < SILENT_BELOW or not plays:
                        short.append(f"{here}: not measured")
                    elif name not in plays:
                        faults.append(f"{here}: silent in the version before, {had:.2f} dB before")
                    if had >= SILENT_BELOW and older >= SILENT_BELOW:
                        over[here] = older - had
        if not settings:
            short.append("no setting compared")
        for here, by in over.items():
            print(f"  {system} {here}: {by:+.2f} dB in the version before")
        loudest = f"at most {max(over.values()):+.2f} dB over what the user had" if over else "none to compare"
        results[system] = verdict(f"DOWNGRADE {system.upper()}", faults, short,
                                  f"{len(over)} of {len(VISITS) * len(SCENES) * len(speakers)} levels, {loudest}; "
                                  f"{settings} settings compared")
    print("DOWNGRADE MAC UNTESTED: its settings live elsewhere and need a Mac")
    worst = next(result for result in ("FAIL", "UNTESTED", "PASS") if result in results.values())
    print(f"DOWNGRADE {worst}: Windows {results['windows']}, Linux {results['linux']}")
    return worst


CHECKS = {"linux-stalls": linux_stalls, "downgrade": downgrade}


def self_test():
    def stalls(short="", stall="", fault="", control=1):
        for kind in KINDS:
            for run in range(RUNS):
                yield "a", (f"STALLRUN kind={kind} run={run} counted={'no' if kind == short and run == 5 else 'yes'} "
                            f"fault={'not-back' if kind == fault and run == 5 else 'none'} stalls={int(kind == stall and run == 5)} "
                            + ("first_requested=0 zero_buffers=2" if kind == "suspend" else "gap_ms=20"))
        yield "a", f"STALLRUN kind=control run=1 counted=yes fault=none stalls={control}"

    def back(older=-30.0, silent="", kept="yes", without="", had=-30.0):
        for system, speakers in SPEAKERS.items():
            for visit in VISITS:
                for scene in SCENES:
                    for name in speakers:
                        if scene != without:
                            level = -150.0 if name in silent else older
                            yield f"x-{system}-{visit}", (f"BACK system={system} visit={visit} scene={scene} speaker={name} "
                                                          f"had={had} now={had} older={level}")
                yield f"x-{system}-{visit}", f'KEPT system={system} visit={visit} what=zones kept={kept} had=[["Desk",90]] older=[]'

    late = [("a", "STALLRUN kind=silence run=end counted=no fault=none stalls=1")]
    hung = [("x-linux-16-louder", "ROW row=16-louder verdict=NOT_MEASURED why=hung for 330 s")]
    cases = [
        ("every run clean", linux_stalls, stalls(), "PASS"),
        ("a false stall", linux_stalls, stalls(stall="quantum"), "FAIL"),
        ("a false stall after the last run", linux_stalls, [*stalls(), *late], "FAIL"),
        ("the music stayed away", linux_stalls, stalls(fault="silence"), "FAIL"),
        ("a run that was not one", linux_stalls, stalls(short="suspend"), "UNTESTED"),
        ("a false stall in a short count", linux_stalls, stalls(short="suspend", stall="silence"), "FAIL"),
        ("a control that told nothing", linux_stalls, stalls(control=0), "UNTESTED"),
        ("no stall row at all", linux_stalls, [], "UNTESTED"),
        ("the same levels", downgrade, back(), "PASS"),
        ("half a dB louder", downgrade, back(older=-29.6), "PASS"),
        ("louder", downgrade, back(older=-29.0), "FAIL"),
        ("quieter", downgrade, back(older=-45.0), "PASS"),
        ("one speaker silent", downgrade, back(silent="R"), "FAIL"),
        ("every speaker silent", downgrade, back(silent="ABR"), "UNTESTED"),
        ("silent in both", downgrade, back(older=-150.0, had=-150.0), "UNTESTED"),
        ("heard only in the version before", downgrade, back(had=-150.0), "FAIL"),
        ("a setting lost", downgrade, back(kept="no"), "FAIL"),
        ("no preset saved", downgrade, back(without="new"), "UNTESTED"),
        ("a row that hung", downgrade, [*back(), *hung], "UNTESTED"),
        ("no level at all", downgrade, [], "UNTESTED"),
    ]
    wrong = [(name, got) for name, check, found, wanted in cases if (got := check(found)) != wanted]
    print(f"self-test: {len(cases) - len(wrong)} of {len(cases)} right {wrong or ''}".rstrip())
    return 1 if wrong else 0


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        sys.exit(self_test())
    if len(sys.argv) < 3 or sys.argv[1] not in CHECKS:
        sys.exit("usage: check_count.py linux-stalls|downgrade DIR... | --self-test")
    sys.exit(0 if CHECKS[sys.argv[1]](lines(sys.argv[2:])) == "PASS" else 1)
