#!/usr/bin/env python3
"""The verdict on rows 12k, 12j and 12-mic-first to 12-call-back-new-default of system_volume_proof.py, from the
rows.txt files under the folders given.

  call_count.py [--linux] DIR...
  call_count.py --self-test

Passes when, for every kind of call, at least 90 were measured with AudioSync
and 90 without it, none of those with AudioSync was heard on the receiver R,
every one played on A, the computer's own output, and each speaker lost no
more music a call than A does without AudioSync. Lost is all the music over
20 dB down, not the longest hole alone; dipped, over 6 dB down, is printed
beside it, as is row 12j: apps that start as the capture thread stands still.

It fails too when one call of the other rows was heard on R, one caller wasn't
on the output it belongs on, too few were counted, or an app that only listens
costs the music more than it should. A call or a change counts while R plays
the music, or a caller there wouldn't show. Row 12-mic-first-late is a known
rest: it is printed and never passes or fails.

With --linux, the verdict on the rows 12-linux-*, by kind of call: FAIL when
one call was heard on R at all or one caller wasn't on his output, else
UNTESTED when too few were counted, none included. FAIL too when an output was
louder than the level set for it at any moment of them, or when the check on that
misses the row made 6 dB too loud on purpose. Where the default output moves to
A in a call, A may play AudioSync's copy beside the original for 20 ms, no louder
than the two together, and neither A nor R may be silent for longer than a listener lets pass
(TAKEN_OVER). What the music lost on R is printed
only, as these rows have no side without AudioSync.
"""

import collections
import math
import pathlib
import re
import sys
import tempfile

ROW = re.compile(r"^ROW row=12k-(.+)-(with|without)-audiosync-(\d+) ")
STALL = re.compile(r"^ROW row=12j-")
KINDS = ("first", "later", "later-playing", "late-5s", "late-60s")
CALLS = 90
# Of the 6 s from when its sound is asked for; Chrome's connection takes up to half a second.
PLAYED = 4000
# The ways a caller could still reach R, and the calls (mic-first) or changes in calls each needs at least; a full run
# has 96, 100, 150, 100 and 30.
WAYS = {"mic-first": 60, "call-first-speaker": 50, "call-new-default": 90, "call-own-speakers": 50, "call-back-new-default": 20}
WAY = re.compile(rf"^(ROW|CHANGE) row=12-({'|'.join(WAYS)}|mic-first-late|mic-only-first|mic-only-second)-(\d+) ")
# In ms: how much of the music R plays beside a call that counts and beside a change that counts, and of a call's 4 s its
# own output does.
BESIDE_A_CALL, BESIDE_A_CHANGE, CALLER = 2000, 100, 2000
# How soon the caller is on a new default output once the only speaker dropped, in ms; else before the next change.
FOLLOWS = 1000
# Sessions of an app that only listens: at most two holes of about 13 ms, which read 7 to 10, in the first minute. Music
# that never came is no hole but counts as lost; recorded music ran up to 16 ms off the clock in 226 s.
MICROPHONES, HOLES, HOLE_MS, LOST_MS = 5, 2, 20, 100
# Linux: how many calls of each kind are needed, and beside which of a call's changes R must play the music for it to count.
LINUX = {"together": (90, "call-begins"), "mic-first": (20, "call-begins"), "running": (20, "speaker-heard"),
         "new-default": (20, "call-begins", "default-to-C", "default-to-A"),
         "output-left": (20, "call-begins", "output-left", "output-back"), "no-speaker": (20, "speaker-heard")}
LINUX_ROW = re.compile(rf"^(ROW|CHANGE) row=(12-linux-({'|'.join(LINUX)})-\d+-\d+) ")
OUTPUTS = "acr"
# Where the original takes over from AudioSync's copy on A, at a move of the default output to A in a call, which AudioSync
# is told of afterwards. How long A and R may be silent then and as the call begins, in ms, as (median, longest): A so
# briefly that nobody hears a drop-out, R no longer than before the repair (run 51420294587). And how long A may play both,
# and how loud: no louder than the two together, 6 dB and what the measurement is off.
TAKEN_OVER = "new-default"
A_SILENT, R_SILENT, BOTH_ON_A_MS, BOTH_DB = (100, 100), (0, 100), 20, 6.5
OVER = re.compile(r"^OVER row=(12-\S+) ")
# The row made 6 dB too loud on purpose, which the check on the levels must find on every output.
TOO_LOUD, SO_MUCH = re.compile(r"^ROW row=12-linux-too-loud-"), 5.5
# R's music beside each such change, of its 3 s or more, in ms.
BESIDE_ON_LINUX = 2000


def median(values):
    return sorted(values)[len(values) // 2]


def share(values):
    if not values:
        return "none measured"
    return f"{sum(v > 0 for v in values)}/{len(values)}, median {median(values):.0f} ms, longest {max(values):.0f} ms"


def each(values):
    return sum(values) / len(values)


def levels(rows, name):
    """How often an output was louder than the level set for it, from a row's first call to the end of its last."""
    over = [float(values[f"{name}_over_ms"]) for values in rows]
    most = max((float(values[f"{name}_most_db"]) for values in rows), default=float("nan"))
    return f"{name.upper()} {share(over)}, the most it read {f'{most:+.2f} dB' if most > -100 else 'silent'}"


def louder(kind, values):
    """Whether an output was too loud; what A plays as the original takes over is judged by itself."""
    return any(float(values[f"{name}_over_ms"]) > 0 for name in OUTPUTS if name != "a" or kind != TAKEN_OVER)


def numbers(rows, key):
    return [value for _, values in rows if (value := float(values[key])) == value]


def takeovers(way, calls, returns, stretches):
    """Prints how the original took over from AudioSync's copy on A; whether that holds. `returns` are the moves to A, none
    where the call's beginning is one, and `stretches` the lines of what was too loud."""
    begins = {name: numbers(calls, key) for name, key in (("A", "a_start_gap_ms"), ("R", "start_gap_ms"))}
    moved = numbers(returns, "a_gap_ms")
    on_a = [values for line in stretches if (values := dict(part.split("=", 1) for part in line.split() if "=" in part))["output"] == "A"]
    # The blocks follow each other without a gap, though they arrive in bursts, which `for_ms` counts too.
    both = [float(values["blocks_ms"]) for values in on_a if values["what"] == "music"]
    taken = len(returns or calls)
    loudest = max(numbers([("", values) for values in on_a], "over_db"), default=0)
    print(f"TAKEN OVER {way}: as the call began, music silent on A {share(begins['A'])}, on R {share(begins['R'])}\n"
          + (f"  at a move to A, music silent on A {share(moved)}\n" if returns else "")
          + f"  copy and original both on A in {len(both)} of {taken}, longest {max(both, default=0):.0f} ms, "
            f"most {loudest:+.2f} dB")

    def within(gaps, most):
        return bool(gaps) and median(gaps) <= most[0] and max(gaps) <= most[1]

    return (within(begins["A"], A_SILENT) and within(begins["R"], R_SILENT) and (not returns or within(moved, A_SILENT))
            and len(both) == len(on_a) and max(both, default=0) <= BOTH_ON_A_MS and loudest <= BOTH_DB)


def lines(folders):
    """Each line of the rows.txt files, with its folder's name and its values."""
    for path in sorted(path for folder in folders for path in pathlib.Path(folder).rglob("rows.txt")):
        for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
            yield path.parent.name, line, dict(part.split("=", 1) for part in line.split() if "=" in part)


def off_his_output(change):
    """Whether the caller was off the output he belongs on: late, gone for half of what was left, or on another one as well.
    Chrome's first connection may take seconds, so the beginning of a call has no limit."""
    after = float(change["caller_after_ms"])
    return (not after <= (math.inf if change["what"] == "call-begins" else FOLLOWS)
            or float(change["caller_ms"]) < (float(change["measured_ms"]) - after) / 2
            or float(change["caller_elsewhere_after_1s_ms"]) > 0)


def linux(folders):
    """The verdict on the calls on Linux: PASS, FAIL or UNTESTED."""
    kinds, unmeasured = {kind: collections.defaultdict(lambda: {"changes": []}) for kind in LINUX}, []
    stretches, too_loud = collections.defaultdict(list), []
    for where, line, values in lines(folders):
        if " verdict=NOT_MEASURED " in line:
            unmeasured.append(f"{where}: {line[4:]}")
        elif found := OVER.match(line):
            stretches[where, found[1]].append(line)
        elif TOO_LOUD.match(line):
            too_loud.append(values)
        elif found := LINUX_ROW.match(line):
            call = kinds[found[3]][where, found[2]]
            if found[1] == "ROW":
                call["row"] = values
            else:
                call["changes"].append(values)
    verdicts, bad = [], []
    for kind, (needed, *beside) in LINUX.items():
        calls = {name: call for name, call in kinds[kind].items() if "row" in call}
        played = [{change["what"] for change in call["changes"] if float(change["r_played_ms"]) >= BESIDE_ON_LINUX}
                  for call in calls.values()]
        counted = sum(whats.issuperset(beside) for whats in played)
        heard = {name: ms for name, call in calls.items() if (ms := float(call["row"]["r_call_ms"])) > 0}
        lost = [(name, change) for name, call in calls.items() for change in call["changes"] if off_his_output(change)]
        loud = [name for name, call in calls.items() if louder(kind, call["row"])]
        wrong = kind == TAKEN_OVER and calls and not takeovers(
            kind, [(name, call["row"]) for name, call in calls.items()],
            [(name, change) for name, call in calls.items() for change in call["changes"] if change["what"] == "default-to-A"],
            [line for name in calls for line in stretches[name]])
        verdicts.append("FAIL" if heard or lost or loud or wrong else "PASS" if counted >= needed else "UNTESTED")
        print(f"CALLS {kind}: {verdicts[-1]}, {counted} of {len(calls)} calls counted, {needed} needed\n"
              f"  heard on R {len(heard)}/{len(calls)}"
              + (f", of these median {median(heard.values()):.0f} ms, longest {max(heard.values()):.0f} ms" if heard else ""))
        print("  louder than set: " + "; ".join(levels([call["row"] for call in calls.values()], name) for name in OUTPUTS))
        for what in dict.fromkeys(change["what"] for call in calls.values() for change in call["changes"]):
            changes = [change for call in calls.values() for change in call["changes"] if change["what"] == what]
            after = [ms for change in changes if (ms := float(change["caller_after_ms"])) == ms]
            print(f"  {what}: caller on {changes[0]['caller_on']} after "
                  + (f"median {median(after):.0f} ms, longest {max(after):.0f} ms" if after else "no time at all")
                  + f", not so in {sum(change is off for _, off in lost for change in changes)}/{len(changes)}"
                  + (f"; music lost on R {share([float(change['r_lost_ms']) for change in changes])}" if what in beside else ""))
        opened = [ms for call in calls.values() if (ms := float(call["row"]["start_lost_ms"])) == ms]
        if opened and kind != "together":
            print(f"  music lost on R from the microphone to the sound {share(opened)}")
        bad += [f"  {take}, {name}, at {calls[take, name]['row']['at']}: R plays {ms:.0f} ms of the call from "
                f"{calls[take, name]['row']['r_call_from_ms']} ms, its microphone open after {calls[take, name]['row']['mic_ms']} ms"
                for (take, name), ms in heard.items()]
        bad += [f"  {take}, {name}, {change['what']} at {change['at']}: the caller on {change['caller_on']} after "
                f"{change['caller_after_ms']} ms for {change['caller_ms']} of {change['measured_ms']} ms, elsewhere "
                f"{change['caller_elsewhere_ms']}, {change['caller_elsewhere_after_1s_ms']} ms of it later than 1 s"
                for (take, name), change in lost]
        bad += [f"  {take}: {line}" for take, name in loud for line in stretches[take, name]]
    missed = [name.upper() for name in OUTPUTS if not all(float(values[f"{name}_most_db"]) >= SO_MUCH and float(values[f"{name}_over_ms"]) > 0
                                                          for values in too_loud)]
    verdicts.append("FAIL" if missed else "PASS" if too_loud else "UNTESTED")
    print(f"CHECK of the levels, a call made 6 dB too loud: {verdicts[-1]}, "
          + ("; ".join(levels(too_loud, name) for name in OUTPUTS) if too_loud else "not measured")
          + (f"; missed on {', '.join(missed)}" if missed else ""))
    if bad:
        print("\n".join(["Calls that broke a rule:", *bad]))
    if unmeasured:
        print("\n".join(["NOT MEASURED:", *unmeasured]))
    verdict = next(verdict for verdict in ("FAIL", "UNTESTED", "PASS") if verdict in verdicts)
    print(verdict)
    return verdict


def ways(rows, changes):
    """Prints what the ways a caller could still reach R came to; whether all hold, and what doesn't."""
    passed, bad = True, []
    for way, needed in WAYS.items():
        calls, first = rows[way], way == "mic-first"
        counts, beside, after = (calls, BESIDE_A_CALL, "a_call_from_ms") if first else (changes[way], BESIDE_A_CHANGE, "caller_after_ms")
        counted = sum(float(values["r_played_ms"]) >= beside for _, values in counts)
        limit = FOLLOWS if way == "call-back-new-default" else float("inf")
        lost = [(where, values) for where, values in counts
                if (float(values["a_call_ms"]) < CALLER if first else not float(values[after]) <= limit)]
        heard = [(where, values) for where, values in calls if float(values["r_call_ms"]) > 0]
        print(f"WAY {way}: {len(calls)} calls, {counted} of {len(counts)} {'calls' if first else 'changes'} counted, {needed} needed\n"
              f"  heard on R {share(numbers(calls, 'r_call_ms'))}\n"
              f"  caller not on the output it belongs on {len(lost)}/{len(counts)}, the last one there after "
              f"{max(numbers(counts, after), default=float('nan')):.0f} ms\n"
              f"  music lost on R as the call began {share(numbers(calls, 'start_lost_ms'))}"
              + ("" if first else f"; at a change {share(numbers(counts, 'r_lost_ms'))}"))
        passed &= counted >= needed and not heard and not lost
        bad += [f"  {way}, {where}: R plays {values['r_call_ms']} ms of the call from {values['r_call_from_ms']} ms"
                for where, values in heard]
        bad += [f"  {way}, {where}, {values.get('what', 'first sound')}: the caller on its output after {values[after]} ms, elsewhere for "
                f"{values.get('caller_elsewhere_ms', 'unknown')} ms, R plays {values['r_call_ms']} ms of it" for where, values in counts
                if (where, values) in lost or not first and float(values["r_call_ms"]) > 0]
    late = rows["mic-first-late"]
    counted = sum(float(values["r_played_ms"]) >= BESIDE_A_CALL for _, values in late)
    print(f"KNOWN REST mic-first-late, neither a pass nor a fail: {counted} of {len(late)} calls counted\n"
          f"  heard on R {share(numbers(late, 'r_call_ms'))}")
    for which, most in (("first", HOLES), ("second", 0)):
        opened = rows[f"mic-only-{which}"]
        counted = [(where, values) for where, values in opened
                   if min(float(values["a_played_ms"]), float(values["r_played_ms"])) >= 0.9 * float(values["measured_ms"])]
        print(f"WAY mic-only, {which} microphone: {len(counted)} of {len(opened)} counted, {MICROPHONES} needed")
        passed &= len(counted) >= MICROPHONES
        for name in "ar":
            holes, later, longest, lost = (numbers(counted, f"{name}_{key}")
                                           for key in ("holes", "holes_later", "longest_ms", "lost_ms"))
            print(f"  holes in the music on {name.upper()}: at most {max(holes, default=0):.0f} in the first minute, "
                  f"{sum(later):.0f} later, longest {max(longest, default=0):.1f} ms; lost at most {max(lost, default=0):.0f} ms")
            over = [where for (where, _), *found in zip(counted, holes, later, longest, lost)
                    if found[0] > most or found[1] or found[2] > HOLE_MS or found[3] > LOST_MS]
            passed &= not over
            bad += [f"  mic-only, {which} microphone, {where}: the music on {name.upper()} loses more than it may" for where in over]
    return passed, bad


def main(folders):
    calls, stalls, unmeasured = collections.defaultdict(list), collections.defaultdict(list), []
    rows, changes = collections.defaultdict(list), collections.defaultdict(list)
    for where, line, values in lines(folders):
        if " verdict=NOT_MEASURED " in line:
            unmeasured.append(f"{where}: {line[4:]}")
        elif STALL.match(line):
            stalls[round(float(values["stalled_ms"]), -1) > 0].append(values)
        elif found := WAY.match(line):
            kept = rows if found[1] == "ROW" else changes
            kept[found[2]].append((f"{where} session {found[3]} at {values['at']}", values))
        elif found := ROW.match(line):
            calls[found[1], found[2]].append((f"{where} session {found[3]} at {values['at']}", values))
    passed, bad = True, []
    for kind in KINDS:
        ours, alone = calls[kind, "with"], calls[kind, "without"]
        print(f"CALLS {kind}: {len(ours)} with AudioSync, {len(alone)} without")
        if not ours or not alone:
            passed = False
            continue

        def ms(side, key):
            return [float(values[key]) for _, values in side]

        heard, usual = ms(ours, "r_call_ms"), each(ms(alone, "a_lost_ms"))
        silent = sum(played < PLAYED for played in ms(ours, "a_call_ms") + ms(alone, "a_call_ms"))
        lost = {name: ms(ours, f"{name}_lost_ms") for name in "ar"}
        print(f"  heard on R {share(heard)}\n  not played whole on A {silent}/{len(ours) + len(alone)}")
        for side in (ours, alone):
            opened = [float(values.get("mic_ms", "nan")) for _, values in side]
            print(f"  microphone open {'with' if side is ours else 'without'} AudioSync after {share(opened)}")
        for name, side in (("a", ours), ("r", ours), ("a", alone)):
            print(f"  music lost on {name.upper()} {'with' if side is ours else 'without'} AudioSync "
                  f"{share(ms(side, f'{name}_lost_ms'))}, {each(ms(side, f'{name}_lost_ms')):.1f} ms a call; "
                  f"dipped {share(ms(side, f'{name}_dipped_ms'))}")
        passed &= (min(len(ours), len(alone)) >= CALLS and max(heard) == 0 and silent == 0
                   and all(each(values) <= usual for values in lost.values()))
        bad += [f"  {kind}, {where}: R plays {values['r_call_ms']} ms of the call from {values['r_call_from_ms']} ms, A "
                f"{values['a_call_ms']} ms; music lost R {values['r_lost_ms']} ms (longest hole {values['r_gap_ms']}), A {values['a_lost_ms']} ms"
                for where, values in ours
                if float(values["r_call_ms"]) > 0 or float(values["a_call_ms"]) < PLAYED
                or max(float(values["r_lost_ms"]), float(values["a_lost_ms"])) > usual]
    held, broken = ways(rows, changes)
    passed &= held
    bad += broken
    if bad:
        print("\n".join(["Calls with AudioSync that broke a rule:", *bad]))
    for still, starts in sorted(stalls.items()):
        lost = [float(values["app_lost_ms"]) for values in starts]
        gone = sum(ms >= float(values["app_measured_ms"]) for ms, values in zip(lost, starts))
        print(f"STARTS of an app in a call, {'the capture thread standing still' if still else 'no stall'}: "
              f"sound lost on R from 1 s on {share(lost)}, silent throughout {gone}")
    if unmeasured:
        print("\n".join(["NOT MEASURED:", *unmeasured]))
    print("PASS" if passed else "FAIL")
    return 0 if passed else 1


def linux_cases():
    """The Linux verdict on made-up rows: what each case differs in, the verdict and the one wanted."""
    quiet = {f"{name}_over_ms": 0 for name in OUTPUTS} | {f"{name}_most_db": 0.01 for name in OUTPUTS}

    def verdict(change=lambda kind, what, n: {}, calls=lambda kind: LINUX[kind][0], check=lambda name: 6.02, over=()):
        """`change` gives what differs in a line, whose `what` is "row" for the call's own, or None for no such line; `check`
        what each output read in the row made too loud, or None for no such row; `over` for how long A was too loud."""
        with tempfile.TemporaryDirectory() as folder:
            with open(pathlib.Path(folder) / "rows.txt", "w", encoding="utf-8") as out:
                out.writelines(f"OVER row=12-linux-new-default-1-1 output=A what=music blocks_ms={ms} over_db={db}\n" for ms, db in over)
                if check:
                    out.write("ROW row=12-linux-too-loud-1-9 " + " ".join(
                        f"{name}_most_db={check(name)} {name}_over_ms={3000 if check(name) > 0.5 else 0}" for name in OUTPUTS) + "\n")
                for kind, (_, *beside) in LINUX.items():
                    begins = ["call-begins"] if "call-begins" not in beside else []
                    for n in range(calls(kind)):
                        for what in (*begins, *beside, "row"):
                            values = {"at": "00:00:00.000Z", "r_call_ms": 0}
                            if what == "row":
                                values |= {"r_call_from_ms": "nan", "mic_ms": 120, "start_lost_ms": 0, "start_gap_ms": 0, "a_start_gap_ms": 0} | quiet
                            else:
                                values |= {"what": what, "caller_on": "C" if what in ("default-to-C", "output-left") else "A",
                                           "caller_after_ms": 200, "caller_ms": 2800, "caller_elsewhere_ms": "C:30",
                                           "caller_elsewhere_after_1s_ms": 0, "measured_ms": 3000,
                                           "r_played_ms": 0 if what in begins else 3000, "r_lost_ms": 10, "a_gap_ms": 30}
                            if (differs := change(kind, what, n)) is not None:
                                start = "ROW" if what == "row" else "CHANGE"
                                out.write(f"{start} row=12-linux-{kind}-{n % 5 + 1}-{n // 5 + 1} "
                                          + " ".join(f"{key}={value}" for key, value in (values | differs).items()) + "\n")
            return linux([folder])

    def once(kind, what, **values):
        return lambda *line: values if line == (kind, what, 7) else {}

    cases = [("all clean", verdict(), "PASS"),
             ("nothing measured", verdict(calls=lambda kind: 0), "UNTESTED"),
             ("a slow connection", verdict(once("together", "call-begins", caller_after_ms=11000, caller_ms=3900, measured_ms=15000)), "PASS"),
             ("a caller late on a new output", verdict(once("new-default", "default-to-C", caller_after_ms=1100, caller_ms=1900)), "FAIL"),
             ("a caller nowhere once his output left",
              verdict(once("output-left", "output-left", caller_after_ms="nan", caller_ms=0)), "FAIL"),
             ("a caller also on the output before", verdict(once("new-default", "default-to-A", caller_elsewhere_after_1s_ms=20)), "FAIL"),
             ("a caller lost once the speaker is heard", verdict(once("no-speaker", "speaker-heard", caller_ms=400)), "FAIL"),
             ("a call heard on R and another kind not measured",
              verdict(once("together", "row", r_call_ms=10), lambda kind: 0 if kind == "running" else LINUX[kind][0]), "FAIL"),
             ("music lost on R", verdict(once("together", "call-begins", r_lost_ms=500)), "PASS"),
             *((f"one block too loud on {name.upper()}", verdict(once("new-default", "row", **{f"{name}_over_ms": 10})), "FAIL")
               for name in "cr"),
             ("copy and original for 20 ms at every move", verdict(over=((20, 6),) * 20), "PASS"),
             ("more than copy and original on A once", verdict(over=((10, 7),)), "FAIL"),
             ("copy and original for 30 ms once", verdict(over=((30, 6),)), "FAIL"),
             ("A silent for longer at a move to it", verdict(once("new-default", "default-to-A", a_gap_ms=110)), "FAIL"),
             ("A silent for longer at a move away from it", verdict(once("new-default", "default-to-C", a_gap_ms=400)), "PASS"),
             ("R silent for longer as a call begins", verdict(once("new-default", "row", start_gap_ms=110)), "FAIL"),
             ("A silent for 100 ms in every move to it",
              verdict(lambda *line: {"a_gap_ms": 100} if line[:2] == ("new-default", "default-to-A") else {}), "PASS"),
             ("a check that misses 6 dB on R", verdict(check=lambda name: 0.02 if name == "r" else 6.02), "FAIL"),
             ("a check never tried", verdict(check=None), "UNTESTED")]
    for kind, (needed, *beside) in LINUX.items():
        cases += [(f"10 ms of one call of {kind} on R", verdict(once(kind, "row", r_call_ms=10, r_call_from_ms=300)), "FAIL"),
                  (f"no {kind}", verdict(calls=lambda other: 0 if other == kind else LINUX[other][0]), "UNTESTED"),
                  (f"one {kind} short", verdict(calls=lambda other: LINUX[other][0] - (other == kind)), "UNTESTED")]
        cases += [(f"one {kind} with no music on R at {what}", verdict(once(kind, what, r_played_ms=0)), "UNTESTED") for what in beside]
    return [(f"Linux: {name}", got, wanted) for name, got, wanted in cases]


def self_test():
    """One set of rows that passes and, per rule, one that breaks it alone."""
    def verdict(change=lambda kind, side, n: {}, calls=CALLS):
        """`change` gives what differs in a row, or None for a row that isn't there."""
        with tempfile.TemporaryDirectory() as folder:
            with open(pathlib.Path(folder) / "rows.txt", "w", encoding="utf-8") as out:
                def row(start, kind, side, n, **values):
                    if (differs := change(kind, side, n)) is not None:
                        values |= differs
                        out.write(f"{start} at=00:00:00.000Z " + " ".join(f"{key}={value}" for key, value in values.items()) + "\n")

                for kind in KINDS:
                    for side in ("with", "without"):
                        for n in range(calls):
                            values = {"a_call_ms": 5600, "a_lost_ms": 0, "a_dipped_ms": 0, "a_gap_ms": 0}
                            if side == "with":
                                values |= {"r_call_ms": 0, "r_call_from_ms": "nan", "r_lost_ms": 0, "r_dipped_ms": 0, "r_gap_ms": 0}
                            row(f"ROW row=12k-{kind}-{side}-audiosync-{n}", kind, side, n, **values)
                for way, needed in WAYS.items():
                    for n in range(needed if way == "mic-first" else needed // 10):
                        played = {"a_call_ms": 3900, "a_call_from_ms": 90, "r_played_ms": 3900} if way == "mic-first" else {}
                        row(f"ROW row=12-{way}-{n}", way, "call", n, r_call_ms=0, r_call_from_ms="nan", start_lost_ms=70, **played)
                    for n in range(0 if way == "mic-first" else needed):
                        row(f"CHANGE row=12-{way}-{n // 10}", way, "change", n, what="default-to-C", caller_after_ms=200, r_call_ms=0,
                            caller_elsewhere_ms="A:30", r_played_ms=1900, r_lost_ms=30)
                for n in range(MICROPHONES):
                    row(f"ROW row=12-mic-first-late-{n}", "mic-first-late", "call", n, r_call_ms=60, r_played_ms=3900)
                    for which, holes in (("first", HOLES), ("second", 0)):
                        row(f"ROW row=12-mic-only-{which}-{n}", "mic-only", which, n, measured_ms=1000, a_played_ms=1000, r_played_ms=1000,
                            a_holes=0, a_holes_later=0, a_longest_ms=0, a_lost_ms=0,
                            r_holes=holes, r_holes_later=0, r_longest_ms=10.2, r_lost_ms=20)
            return main([folder]) == 0

    def once(kind, side, nth=7, **values):
        return lambda k, s, n: values if (k, s, n) == (kind, side, nth) else {}

    def without(kind, *sides):
        return lambda k, s, n: None if k == kind and s in sides else {}

    cases = [("all clean", verdict(), True),
             ("one call heard on R", verdict(once("late-60s", "with", r_call_ms=20)), False),
             ("one call not on A", verdict(once("later", "with", a_call_ms=0)), False),
             ("a call never played without AudioSync", verdict(once("first", "without", a_call_ms=0)), False),
             ("music lost on R", verdict(once("later-playing", "with", r_lost_ms=10)), False),
             ("music lost on A", verdict(once("first", "with", a_lost_ms=30)), False),
             ("as much lost without AudioSync",
              verdict(lambda k, s, n: {"a_lost_ms": 10} | ({"r_lost_ms": 10} if s == "with" else {}) if k in KINDS else {}), True),
             ("a call short", verdict(calls=CALLS - 1), False),
             ("the known rest heard on R for longer", verdict(once("mic-first-late", "call", 2, r_call_ms=500)), True),
             ("the known rest not measured", verdict(without("mic-first-late", "call")), True),
             ("a caller late on a new default", verdict(once("call-new-default", "change", caller_after_ms=1500)), True),
             ("a caller late once the only speaker dropped", verdict(once("call-back-new-default", "change", caller_after_ms=1500)), False),
             ("a third hole for an app that only listens", verdict(once("mic-only", "first", 2, r_holes=HOLES + 1)), False),
             ("a hole after the first minute", verdict(once("mic-only", "first", 2, r_holes_later=1)), False),
             ("a long hole", verdict(once("mic-only", "first", 2, a_longest_ms=90)), False),
             ("music that never came", verdict(once("mic-only", "second", 2, r_lost_ms=300)), False),
             ("a hole for the second microphone", verdict(once("mic-only", "second", 2, r_holes=1)), False),
             ("a microphone short", verdict(once("mic-only", "second", 2, r_played_ms=0)), False),
             ("no app that only listens", verdict(without("mic-only", "first", "second")), False)]
    for way in WAYS:
        side = "call" if way == "mic-first" else "change"
        cases += [(f"one call of {way} heard on R", verdict(once(way, "call", 1, r_call_ms=10)), False),
                  (f"one caller of {way} never on its output",
                   verdict(once(way, side, a_call_ms=0, a_call_from_ms="nan", caller_after_ms="nan")), False),
                  (f"one of {way} with no music on R", verdict(once(way, side, r_played_ms=0)), False),
                  (f"no {way}", verdict(without(way, "call", "change")), False)]
    cases += linux_cases()
    wrong = [name for name, got, wanted in cases if got != wanted]
    print("self-test: " + (f"wrong for {', '.join(wrong)}" if wrong else f"{len(cases)} cases right"))
    return 1 if wrong else 0


if __name__ == "__main__":
    if sys.argv[1:2] == ["--linux"]:
        sys.exit(0 if linux(sys.argv[2:]) == "PASS" else 1)
    sys.exit(self_test() if sys.argv[1:] == ["--self-test"] else main(sys.argv[1:]))
