#!/usr/bin/env python3
"""The verdict on rows 12k, 12j and 12-mic-first to 12-own-output of system_volume_proof.py, from the rows.txt files
under the folders given.

  call_count.py [--rows ROW,...] DIR...
  call_count.py --self-test

Passes when, for every kind of call, at least 90 were measured with AudioSync
and 90 without it, none of those with AudioSync was heard on the receiver R,
every one played on A, the computer's own output, and each speaker lost no
more music a call than A does without AudioSync. Lost is all the music over
20 dB down, not the longest hole alone; dipped, over 6 dB down, is printed
beside it, as is row 12j: apps that start as the capture thread stands still.

It fails too when one call of the other rows was heard on R, one caller wasn't
on the output it belongs on, an output was louder than the level set for it at
any moment, too few were counted, or an app that only listens
costs the music more than it should. A call or a change counts while R plays
the music, or a caller there wouldn't show. Row 12-mic-first-late is a known
rest: it is printed and never passes or fails. So are the holes in the music
between two calls, for every kind of call.

A call whose page in Chrome stopped answering is told with HUNG and run again;
it fails when a larger share of the calls hung with AudioSync than without. A
call whose page lost a request and made it again was measured whole: DROPPED
only prints how many, on both sides.

Where the original takes over from AudioSync's copy on A, as a call begins or
the default output moves to A in it, A may play both for 20 ms, in 8 of 75 when
AudioSync itself gave the default output back, and neither A nor R may be silent
for longer than a listener lets pass (TAKEN_OVER).

It fails too when, after a call, the computer's own output and R both play what
else the call's app plays (row 12-sound-after-call), or R never gets it back.

It fails too when the computer's own output, switched on or off beside R as it
plays, costs R more than 20 ms of music or has it play any twice or louder.

With --rows it judges those rows alone, for a run that measured no others; a
row that is one round of each is still judged as a whole count, which it fails.
"""

import collections
import contextlib
import io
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
WAY = re.compile(rf"^(ROW|CHANGE) row=12-({'|'.join(WAYS)}|mic-first-late|mic-only-first|mic-only-second|sound-after-call)-(\d+) ")
# In ms: how much of the music R plays beside a call that counts and beside a change that counts, and of a call's 4 s its
# own output does.
BESIDE_A_CALL, BESIDE_A_CHANGE, CALLER = 2000, 100, 2000
# How soon the caller is on a new default output once the only speaker dropped, in ms; else before the next change.
FOLLOWS = 1000
# Sessions of an app that only listens: at most two holes of about 13 ms, which read 7 to 10, in the first minute. Music
# that never came is no hole but counts as lost; recorded music ran up to 16 ms off the clock in 226 s.
MICROPHONES, HOLES, HOLE_MS, LOST_MS = 5, 2, 20, 100
REST = "12-mic-first-late"
OUTPUTS = "acr"
# Where the original takes over from AudioSync's copy on A: as a call begins that gives the default output back to A, and at
# a move to A in a call. How long A and R may be silent then, in ms, as (median, longest): A so briefly that nobody hears a
# drop-out, R no longer than before the repair (run 51420294587). And how long A may play both, and in how many of them.
# Another app's move of the default output is told to AudioSync afterwards, so there the number of them has no limit, but A
# may be no louder than the two together, 6 dB and what the measurement is off.
TAKEN_OVER, MOVED_BY_ANOTHER = ("mic-first", "call-new-default"), ("call-new-default",)
A_SILENT, R_SILENT, BOTH_ON_A_MS, BOTH_ON_A, BOTH_DB = (40, 100), (0, 100), 20, 8 / 75, 6.5
OVER = re.compile(r"^OVER row=(12-\S+) ")
# The own output switched on and off beside a receiver that plays: how often each, without a call and in one; the ms of
# music that may go; and how much louder, in dB, a block may read.
OWN, TICKS, TICK_MS, LOUDER = "12-own-output", 10, 20, 0.5
TICK = re.compile(rf"^(ROW|TICK) row={OWN}-(\d+) ")
# The app's other sound after a call: how many calls, the ms both may play it, and how soon R does again; the app counts as
# out of its call after 3 s. The other row switches the speaker on earlier in the call.
AFTER, AFTER_CALLS, BOTH_MS, BACK_MS = "12-sound-after-call", 10, 100, 5000
EARLIER = f"{AFTER}-earlier"
PAGE = re.compile(r"^(HUNG|DROPPED) row=(\S+) ")
# The rows that can be judged alone.
ALONE = {"12k", "12-mic-only", REST, OWN, AFTER, EARLIER, *(f"12-{way}" for way in WAYS)}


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
    # Some rows run without an output C.
    if name == "c" and not (rows := [values for values in rows if "c_over_ms" in values]):
        return "C not there"
    over = [float(values[f"{name}_over_ms"]) for values in rows]
    most = max((float(values[f"{name}_most_db"]) for values in rows), default=float("nan"))
    return f"{name.upper()} {share(over)}, the most it read {f'{most:+.2f} dB' if most > -100 else 'silent'}"


def louder(way, values):
    """Whether an output was too loud; what A plays as the original takes over is judged by itself."""
    return any(float(values[f"{name}_over_ms"]) > 0 for name in OUTPUTS
               if (name != "c" or "c_over_ms" in values) and not (name == "a" and way in TAKEN_OVER))


def numbers(rows, key):
    return [value for _, values in rows if (value := float(values.get(key, "nan"))) == value]


def whole(tick):
    """Whether the receiver's music went on past a switch of the computer's own output."""
    return (float(tick["r_lost_ms"]) + float(tick["r_skipped_ms"]) <= TICK_MS and float(tick["r_twice_ms"]) == 0
            and float(tick["r_louder_db"]) <= LOUDER)


def between(rows, name):
    """The holes in a speaker's music from when a call was hung up, before the next one."""
    holes, longest, lost = (numbers(rows, f"{name}_between_{key}") for key in ("holes", "longest_ms", "lost_ms"))
    if not holes:
        return "  holes in the music between two calls, " + name.upper() + ": none measured"
    return (f"  holes in the music between two calls, {name.upper()}: after {sum(n > 0 for n in holes)}/{len(holes)} calls, at most "
            f"{max(holes):.0f}, longest {max(longest):.1f} ms; lost at most {max(lost):.0f} ms")


def own_output(rows, ticks):
    """Prints what the own output's switch did to R's music; whether all holds, and what doesn't."""
    passed, bad = True, [f"  own-output, {where}: R plays {values['r_call_ms']} ms of the call" for where, values in rows
                         if float(values["r_call_ms"]) > 0]
    for beside, said in (("no-call", "without a call"), ("call", "in a call")):
        on, off = ([values for _, values in ticks if (values["beside"], values["what"]) == (beside, what)] for what in ("on", "off"))
        copies = sum(float(values["copies"]) > 0 for values in on)
        # Without a call the switch starts a copy there; one that didn't changed nothing.
        counted = min(copies if beside == "no-call" else len(on), len(off))
        both = [("", values) for values in on + off]
        print(f"WAY own-output, {said}: switched on {len(on)} times, a copy started at {copies}, and off {len(off)}; {TICKS} needed\n"
              f"  music on R lost {share(numbers(both, 'r_lost_ms'))}; skipped {share(numbers(both, 'r_skipped_ms'))}; "
              f"twice {share(numbers(both, 'r_twice_ms'))}; loudest {max(numbers(both, 'r_louder_db'), default=0):+.2f} dB")
        passed &= counted >= TICKS
    print(between(rows, "r"))
    bad += [f"  own-output, {where}, {values['what']} beside {values['beside']}: R loses {values['r_lost_ms']} ms, skips "
            f"{values['r_skipped_ms']}, plays {values['r_twice_ms']} twice, {values['r_louder_db']} dB louder"
            for where, values in ticks if not whole(values)]
    return passed and not bad, bad


def takeovers(way, calls, returns, stretches):
    """Prints how the original took over from AudioSync's copy on A; whether that holds. `returns` are the moves to A, none
    where the call's beginning is one, and `stretches` the lines of what was too loud."""
    outside = way in MOVED_BY_ANOTHER
    a_silent = (A_SILENT[1],) * 2 if outside else A_SILENT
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

    return (within(begins["A"], a_silent) and within(begins["R"], R_SILENT) and (not returns or within(moved, a_silent))
            and len(both) == len(on_a) and (outside or len(both) <= BOTH_ON_A * taken) and max(both, default=0) <= BOTH_ON_A_MS
            and loudest <= BOTH_DB)


def ways(rows, changes, judged, stretches):
    """Prints what the ways a caller could still reach R came to; whether all hold, and what doesn't."""
    passed, bad = True, []
    for way, needed in WAYS.items():
        if not judged(f"12-{way}"):
            continue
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
              + ("" if first else f"; at a change {share(numbers(counts, 'r_lost_ms'))}") + "\n" + between(calls, "r"))
        loud = [where for where, values in calls if louder(way, values)]
        print("  louder than set: " + "; ".join(levels([values for _, values in calls], name) for name in OUTPUTS))
        for what in dict.fromkeys(values["what"] for _, values in counts if not first):
            print(f"  music lost on R at {what} {share([float(values['r_lost_ms']) for _, values in counts if values['what'] == what])}")
        if way in TAKEN_OVER:
            returns = [change for change in changes[way] if change[1]["what"] == "default-to-A"]
            passed &= takeovers(way, calls, returns, [line for (of, _), told in stretches.items() if of == way for line in told])
        passed &= counted >= needed and not heard and not lost and not loud
        bad += [f"  {way}, {where}: {line}" for where in loud for line in stretches[way, where.rpartition(" at ")[0]]]
        bad += [f"  {way}, {where}: R plays {values['r_call_ms']} ms of the call from {values['r_call_from_ms']} ms"
                for where, values in heard]
        bad += [f"  {way}, {where}, {values.get('what', 'first sound')}: the caller on its output after {values[after]} ms, elsewhere for "
                f"{values.get('caller_elsewhere_ms', 'unknown')} ms, R plays {values['r_call_ms']} ms of it" for where, values in counts
                if (where, values) in lost or not first and float(values["r_call_ms"]) > 0]
    late = rows["mic-first-late"]
    counted = sum(float(values["r_played_ms"]) >= BESIDE_A_CALL for _, values in late)
    print(f"KNOWN REST mic-first-late, neither a pass nor a fail: {counted} of {len(late)} calls counted\n"
          f"  heard on R {share(numbers(late, 'r_call_ms'))}\n" + between(late, "r"))
    for which, most in (("first", HOLES), ("second", 0)) if judged("12-mic-only") else ():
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


def after_call(rows):
    """Prints on which speakers an app's other sound was after a call; whether it holds, and what doesn't."""
    counted = [(where, values) for where, values in rows
               if float(values["a_in_call_ms"]) >= 1000 and values["moved_ms"] != "nan"]
    both = numbers(counted, "both_ms")
    print(f"WAY sound-after-call: {len(counted)} of {len(rows)} calls counted, {AFTER_CALLS} needed\n"
          f"  in the 15 s after the call on the computer's output and on R at once {share(both)}\n"
          f"  on neither {share(numbers(counted, 'neither_ms'))}; R has it back after at most "
          f"{max(numbers(counted, 'r_from_ms'), default=float('nan')):.0f} ms")
    bad = [f"  sound-after-call, {where}: both play it for {values['both_ms']} ms, the computer's output until {values['a_until_ms']} "
           f"ms after the call, R from {values['r_from_ms']} ms" for where, values in counted
           if float(values["both_ms"]) > BOTH_MS or not float(values["r_from_ms"]) <= BACK_MS]
    return len(counted) >= AFTER_CALLS and not bad, bad


def pages(faults, counts):
    """Prints how many calls' pages stopped answering or lost a request; whether no larger a share hung with AudioSync."""
    shares = []
    for side in ("with", "without"):
        hung, dropped = ([line for what, line in faults[side] if what == kind] for kind in ("HUNG", "DROPPED"))
        # A hung call has no row; one that only lost a request has.
        whole = counts[side] + len(hung)
        print(f"PAGES {side} AudioSync: {len(hung)} of {whole} calls hung and were run again, {len(dropped)} lost a request")
        shares.append(len(hung) / max(whole, 1))
    print("".join(f"  {line}\n" for side in faults for _, line in faults[side]), end="")
    return shares[0] <= shares[1]


def main(folders, only=()):
    calls, stalls, unmeasured = collections.defaultdict(list), collections.defaultdict(list), []
    rows, changes, own = collections.defaultdict(list), collections.defaultdict(list), {"ROW": [], "TICK": []}
    faults, stretches = {"with": [], "without": []}, collections.defaultdict(list)
    for path in sorted(path for folder in folders for path in pathlib.Path(folder).rglob("rows.txt")):
        for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
            values = dict(part.split("=", 1) for part in line.split() if "=" in part)
            if " verdict=NOT_MEASURED " in line:
                unmeasured.append(f"{path.parent.name}: {line[4:]}")
            elif found := PAGE.match(line):
                faults["without" if "-without-audiosync-" in found[2] else "with"].append((found[1], f"{path.parent.name}: {line}"))
            elif found := OVER.match(line):
                way, _, session = found[1][len("12-"):].rpartition("-")
                stretches[way, f"{path.parent.name} session {session}"].append(line)
            elif STALL.match(line):
                stalls[round(float(values["stalled_ms"]), -1) > 0].append(values)
            elif found := WAY.match(line):
                kept = rows if found[1] == "ROW" else changes
                kept[found[2]].append((f"{path.parent.name} session {found[3]} at {values['at']}", values))
            elif found := TICK.match(line):
                own[found[1]].append((f"{path.parent.name} session {found[2]} at {values['at']}", values))
            elif found := ROW.match(line):
                calls[found[1], found[2]].append((f"{path.parent.name} session {found[3]} at {values['at']}", values))
    only = set(only) if ALONE.issuperset(only) else set()
    # The known rest alone is nothing to judge.
    passed, bad = only != {REST}, []

    def judged(row):
        return not only or row in only

    for kind in KINDS if judged("12k") else ():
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
            print(between(side, name) + f" {'with' if side is ours else 'without'} AudioSync")
        passed &= (min(len(ours), len(alone)) >= CALLS and max(heard) == 0 and silent == 0
                   and all(each(values) <= usual for values in lost.values()))
        bad += [f"  {kind}, {where}: R plays {values['r_call_ms']} ms of the call from {values['r_call_from_ms']} ms, A "
                f"{values['a_call_ms']} ms; music lost R {values['r_lost_ms']} ms (longest hole {values['r_gap_ms']}), A {values['a_lost_ms']} ms"
                for where, values in ours
                if float(values["r_call_ms"]) > 0 or float(values["a_call_ms"]) < PLAYED
                or max(float(values["r_lost_ms"]), float(values["a_lost_ms"])) > usual]
    held, broken = ways(rows, changes, judged, stretches)
    passed &= held
    bad += broken
    if judged(OWN):
        held, broken = own_output(own["ROW"], own["TICK"])
        passed &= held
        bad += broken
    if judged(AFTER) or EARLIER in only:
        held, broken = after_call(rows["sound-after-call"])
        passed &= held
        bad += broken
    counts = {side: sum(len(kept) for (_, of), kept in calls.items() if of == side) for side in faults}
    counts["with"] += sum(map(len, rows.values())) + len(own["ROW"])
    passed &= pages(faults, counts)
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


def self_test():
    """One set of rows that passes and, per rule, one that breaks it alone."""
    def verdict(change=lambda kind, side, n: {}, calls=CALLS, only=(), told=None, faults=(), over=()):
        """`change` gives what differs in a row, or None for a row that isn't there; `faults` are pages' lines, `over` what
        was too loud."""
        with tempfile.TemporaryDirectory() as folder:
            with open(pathlib.Path(folder) / "rows.txt", "w", encoding="utf-8") as out:
                out.writelines(f"{fault} at=00:00:00.000Z words=tone-on\n" for fault in faults)
                out.writelines(f"OVER row=12-{way}-1 output=A what={what} blocks_ms={ms} over_db={db[0] if db else 6}\n"
                               for way, what, ms, *db in over)

                def row(start, kind, side, n, **values):
                    if (differs := change(kind, side, n)) is not None:
                        values |= differs
                        out.write(f"{start} at=00:00:00.000Z " + " ".join(f"{key}={value}" for key, value in values.items()) + "\n")

                for kind in KINDS:
                    for side in ("with", "without"):
                        for n in range(calls):
                            values = {"a_call_ms": 5600, "a_lost_ms": 0, "a_dipped_ms": 0, "a_gap_ms": 0, **no_holes("a")}
                            if side == "with":
                                values |= {"r_call_ms": 0, "r_call_from_ms": "nan", "r_lost_ms": 0, "r_dipped_ms": 0, "r_gap_ms": 0,
                                           **no_holes("r")}
                            row(f"ROW row=12k-{kind}-{side}-audiosync-{n}", kind, side, n, **values)
                for way, needed in WAYS.items():
                    for n in range(needed if way == "mic-first" else needed // 10):
                        played = {"a_call_ms": 3900, "a_call_from_ms": 90, "r_played_ms": 3900} if way == "mic-first" else {}
                        row(f"ROW row=12-{way}-{n}", way, "call", n, r_call_ms=0, r_call_from_ms="nan", start_lost_ms=70, start_gap_ms=0,
                            a_start_gap_ms=30, **no_holes("r"), **played,
                            **{f"{name}_over_ms": 0 for name in OUTPUTS}, **{f"{name}_most_db": 0.01 for name in OUTPUTS})
                    for n in range(0 if way == "mic-first" else needed):
                        row(f"CHANGE row=12-{way}-{n // 10}", way, "change", n, what=f"default-to-{'CA'[n % 2]}", caller_after_ms=200,
                            r_call_ms=0, caller_elsewhere_ms="A:30", r_played_ms=1900, r_lost_ms=30, a_gap_ms=30)
                for n in range(MICROPHONES):
                    row(f"ROW row=12-mic-first-late-{n}", "mic-first-late", "call", n, r_call_ms=60, r_played_ms=3900, **no_holes("r"))
                    for which, holes in (("first", HOLES), ("second", 0)):
                        row(f"ROW row=12-mic-only-{which}-{n}", "mic-only", which, n, measured_ms=1000, a_played_ms=1000, r_played_ms=1000,
                            a_holes=0, a_holes_later=0, a_longest_ms=0, a_lost_ms=0,
                            r_holes=holes, r_holes_later=0, r_longest_ms=10.2, r_lost_ms=20)
                for n in range(AFTER_CALLS):
                    row(f"ROW row={AFTER}-{n}", "sound-after-call", "call", n, a_in_call_ms=2000, moved_ms=1900, both_ms=0, a_until_ms=3100, neither_ms=300,
                        r_from_ms=3400)
                for n in range(TICKS // 2):
                    row(f"ROW row={OWN}-{n}", "own-output", "call", n, r_call_ms=0, **no_holes("r"))
                    for nth, beside in enumerate(("no-call", "no-call", "call", "call")):
                        for what in ("on", "off"):
                            row(f"TICK row={OWN}-{n}", "own-output", f"{beside}-{what}", 2 * n + nth % 2, beside=beside, what=what,
                                copies=int((beside, what) == ("no-call", "on")), r_lost_ms=10, r_skipped_ms=0.0, r_twice_ms=0.0, r_louder_db=0.01)
            with contextlib.redirect_stdout(told or sys.stdout):
                return main([folder], only) == 0

    def no_holes(name):
        return {f"{name}_between_holes": 0, f"{name}_between_longest_ms": 0, f"{name}_between_lost_ms": 0}

    def holes_told(kind, side, name):
        """Whether the verdict has the one hole between two calls under this kind of call, and passes."""
        told = io.StringIO()
        planted = {f"{name}_between_holes": 1, f"{name}_between_longest_ms": 9.8, f"{name}_between_lost_ms": 10}
        passed = verdict(once(kind, side, 1, **planted), told=told)
        own = next(part for part in re.split(r"\n(?=CALLS|WAY|KNOWN)", told.getvalue()) if f" {kind}" in part.partition("\n")[0])
        return passed and re.findall(r"calls, ([AR]): after (\d+)/\d+ calls, at most 1, longest 9.8 ms", told.getvalue()) == re.findall(
            r"calls, ([AR]): after (1)/", own) == [(name.upper(), "1")]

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
             ("a video on both after a call", verdict(once("sound-after-call", "call", both_ms=11600)), False),
             ("a video that never comes back to R", verdict(once("sound-after-call", "call", r_from_ms="nan")), False),
             ("a video not on A in the call", verdict(once("sound-after-call", "call", a_in_call_ms=0)), False),
             ("a default still on A after a call", verdict(once("sound-after-call", "call", moved_ms="nan")), False),
             ("no video after a call", verdict(without("sound-after-call", "call")), False),
             ("no app that only listens", verdict(without("mic-only", "first", "second")), False)]
    ours, alone = "HUNG row=12k-first-with-audiosync-3", "HUNG row=12k-first-without-audiosync-4"
    cases += [("a page hung with AudioSync", verdict(faults=[ours]), False),
              ("a page hung without AudioSync", verdict(faults=[alone]), True),
              ("a page hung on each side", verdict(faults=[ours, alone]), True),
              ("two pages hung with AudioSync and one without", verdict(faults=[ours, ours, alone]), False),
              ("a request lost with AudioSync and made again", verdict(faults=[ours.replace("HUNG", "DROPPED")]), True)]
    for way in TAKEN_OVER:
        # Eight of 75, of the calls or the moves to A made up here.
        few = int(8 / 75 * (WAYS[way] if way == "mic-first" else WAYS[way] // 2))

        def every(**values):
            return lambda k, s, n: values if (k, s) == (way, "call") else {}
        cases += [(f"copy and original for 20 ms in {few} of {way}", verdict(over=[(way, "music", 20)] * few), True),
                  (f"copy and original in one more of {way}", verdict(over=[(way, "music", 10)] * (few + 1)), way in MOVED_BY_ANOTHER),
                  (f"more than copy and original on A in one of {way}", verdict(over=[(way, "music", 10, 7)]), False),
                  (f"copy and original for 30 ms in one of {way}", verdict(over=[(way, "music", 30)]), False),
                  (f"a caller too loud on A in one of {way}", verdict(over=[(way, "call", 10)]), False),
                  (f"A silent for 100 ms in one of {way}", verdict(once(way, "call", 1, a_start_gap_ms=100)), True),
                  (f"A silent for longer in one of {way}", verdict(once(way, "call", 1, a_start_gap_ms=110)), False),
                  (f"A silent for 50 ms in every one of {way}", verdict(every(a_start_gap_ms=50)), way in MOVED_BY_ANOTHER),
                  (f"R silent for longer in one of {way}", verdict(once(way, "call", 1, start_gap_ms=110)), False),
                  (f"R silent for 10 ms in every one of {way}", verdict(every(start_gap_ms=10)), False)]
    cases += [("A silent for longer at a move to it", verdict(once("call-new-default", "change", a_gap_ms=110)), False),
              ("A silent for longer at a move away from it", verdict(once("call-new-default", "change", 6, a_gap_ms=400)), True)]
    for way in WAYS:
        side = "call" if way == "mic-first" else "change"
        cases += [(f"one call of {way} heard on R", verdict(once(way, "call", 1, r_call_ms=10)), False),
                  *((f"one block of {way} too loud on {name.upper()}", verdict(once(way, "call", 1, **{f"{name}_over_ms": 10})), False)
                    for name in OUTPUTS if name != "a" or way not in TAKEN_OVER),
                  (f"one caller of {way} never on its output",
                   verdict(once(way, side, a_call_ms=0, a_call_from_ms="nan", caller_after_ms="nan")), False),
                  (f"one of {way} with no music on R", verdict(once(way, side, r_played_ms=0)), False),
                  (f"no {way}", verdict(without(way, "call", "change")), False)]
    def other_than(*kept):
        return lambda k, s, n: {} if k in kept else None

    alone = ("12-call-own-speakers", "12-mic-first-late")
    cases += [("a row alone", verdict(other_than("call-own-speakers"), only=alone[:1]), True),
              ("a row alone beside the known rest", verdict(other_than("call-own-speakers", "mic-first-late"), only=alone), True),
              ("a row alone, heard on R", verdict(once("call-own-speakers", "call", 1, r_call_ms=10), only=alone[:1]), False),
              ("another row that was asked for and isn't there", verdict(other_than("call-own-speakers"), only=["12-mic-only", *alone]), False),
              ("the calls of 12k alone", verdict(lambda k, s, n: {} if k in KINDS else None, only=["12k"]), True),
              ("the calls of 12k that were asked for and aren't there", verdict(other_than(*WAYS), only=["12k"]), False),
              ("the known rest alone", verdict(only=alone[1:]), False),
              ("one round of each", verdict(other_than(*WAYS, "mic-only", "own-output"), only=["12-each"]), False)]
    cases += [(f"a hole between two calls of {kind}, {side}, {name.upper()}", holes_told(kind, side, name), True)
              for kind, side, name in [*((kind, *of) for kind in KINDS for of in (("with", "a"), ("with", "r"), ("without", "a"))),
                                       *((way, "call", "r") for way in (*WAYS, "mic-first-late"))]]
    cases += [("the video after a call alone", verdict(other_than("sound-after-call"), only=[AFTER]), True),
              ("the video after a call with a speaker on alone", verdict(other_than("sound-after-call"), only=[EARLIER]), True),
              ("the own output's switch alone", verdict(other_than("own-output"), only=[OWN]), True),
              ("no switch of the own output", verdict(lambda k, s, n: None if k == "own-output" else {}), False),
              ("switches in a call short", verdict(lambda k, s, n: None if (s, n) == ("call-on", 3) else {}), False),
              ("no copy without a call", verdict(once("own-output", "no-call-on", 3, copies=0)), False),
              ("the call beside the switch heard on R", verdict(once("own-output", "call", 2, r_call_ms=20)), False)]
    for side in ("no-call-on", "no-call-off", "call-on", "call-off"):
        cases += [(f"20 ms lost at {side}", verdict(once("own-output", side, 3, r_lost_ms=20)), True),
                  (f"more lost at {side}", verdict(once("own-output", side, 3, r_lost_ms=30)), False),
                  (f"a hole and a skip at {side}", verdict(once("own-output", side, 3, r_skipped_ms=12.0)), False),
                  (f"a block twice at {side}", verdict(once("own-output", side, 3, r_twice_ms=8.0)), False),
                  (f"a louder block at {side}", verdict(once("own-output", side, 3, r_louder_db=0.8)), False)]
    wrong = [name for name, got, wanted in cases if got != wanted]
    print("self-test: " + (f"wrong for {', '.join(wrong)}" if wrong else f"{len(cases)} cases right"))
    return 1 if wrong else 0


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        sys.exit(self_test())
    alone = sys.argv[1:2] == ["--rows"]
    sys.exit(main(sys.argv[3 if alone else 1:], [row for row in sys.argv[2].split(",") if row] if alone else ()))
