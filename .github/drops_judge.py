"""Judges what drops.py leaves, one JSON and one debug log per play. drops_judge.py
<folder> takes the 400 plays each of this version and v0.9.4, drops_judge.py storm
<folder> and drops_judge.py quiet <folder> the 40 each of one such job, storm also
with the repair undone, and
drops_judge.py planted shows each clause turning red on a row planted against it."""
import copy
import glob
import json
import os
import re
import sys

SILENT, SPEAKER = "audiosync-silent", "speakers"
SCENES, ENDINGS = ["once", "three times"], ["last speaker off", "quit"]
VERSIONS = ["ours", "v0.9.4"]
STORMED = ["undone", "ours", "v0.9.4"]
PLAYS = 100
LONG = 2000  # what counts as a silence, and how long the app waits for a cleared default
LOOK = 500  # the app's regular look; it reads the default afresh at the second one
SETTLES = 1000  # an output opening, and the watcher's own looks around it
NOT_MOVED = "default output: not moved, the Console role didn't move: "
CORRECTED = "default output: PipeWire's notice of a changed default was lost, read afresh"


def spans(said, what, first):
    """Each value of `what` from the drop on, as (from ms, to ms, value)."""
    changes = [(at, value) for at, name, value in said["events"] if name == what and at < said["watched to ms"]]
    at, spanned = 0, []
    for next_at, value in changes:
        spanned.append((at, max(at, next_at), first))
        at, first = max(at, next_at), value
    return [span for span in [*spanned, (at, said["watched to ms"], first)] if span[1] > span[0]]


def both(ones, others):
    """Where two lists of (from, to) overlap."""
    return [(max(a, c), min(b, d)) for a, b in ones for c, d in others if min(b, d) > max(a, c)]


def longest(pieces):
    return max((to - since for since, to in pieces), default=0)


class Row:
    def __init__(self, name, version, scene, ending, said, log, errors=""):
        self.name, self.version, self.line = name, version, (scene, ending)
        self.log, self.end = log, said["watched to ms"]
        self.mismatches = re.findall(r"^MISMATCH (.*)$", errors, re.M)
        after = [(said["back ms"], self.end)]
        self.plays = spans(said, "AudioSync plays on", SPEAKER)
        self.own = spans(said, "own sound", SILENT + " 1.00")
        self.nothing = both([(a, b) for a, b, value in self.plays if value == "nothing"], after)
        self.had = said["before"]["default"]
        self.corrected = [at for at, name, value in said["events"] if name == "the app" and value == CORRECTED]
        looks = [(a, b) for a, b, value in spans(said, "default seen", SILENT) if value == SILENT]
        told = [(a, b) for a, b, value in spans(said, "default", SILENT) if value != SILENT]
        # A shorter one than two looks may be a notice on its way.
        self.lost = [piece for piece in both(looks, told) if piece[1] - piece[0] > 2 * LOOK]
        left, was = said["after"][-1][1], said["before"]
        self.differs = any(line.startswith("default: ") for line in said.get("differ", []))
        # Neither the configured default's notice nor the default's came, as the app tells it.
        self.both_lost = next((at for at, name, value in said["events"] if name == "the app" and at >= 0 and value.startswith(NOT_MOVED)), None)
        self.binds = said.get("binds", 0)
        self.desk = left["default"] == "desk"
        self.pinned = left["configured"] is not None
        self.elsewhere = any(left[key] != was[key] for key in ("default", "volume", "own sound in"))

    def own_on(self, output):
        return [(a, b) for a, b, value in self.own if value.split(" ")[0] == output]

    def silences(self):
        return both(self.nothing, self.own_on(SILENT))

    def silent(self):
        """How long at a stretch neither he nor AudioSync was heard."""
        return longest(self.silences())

    def silent_to_the_end(self):
        return any(to == self.end and to - since > LONG for since, to in self.silences())

    def plays_again(self, since):
        return next((max(a, since) for a, b, value in self.plays if value != "nothing" and b > since), None)

    def asked_again(self):
        """How often it read the default afresh, and how often twice for one mismatch."""
        twice, opened = 0, True
        for said in self.mismatches:
            twice += said == "asked" and not opened
            opened = said != "asked"
        return self.mismatches.count("asked"), twice

    def not_the_wait(self):
        """What keeps its long stretch on nothing from being the wait for a cleared default."""
        since, to = max(self.nothing, key=lambda piece: piece[1] - piece[0])
        missing = []
        if "couldn't be cleared" not in self.log:
            missing.append("the app never logged that the default couldn't be cleared")
        off = to - since - sum(b - a for a, b in both([(since, to)], self.own_on(self.had)))
        if off > LOOK:
            missing.append(f"his own sound was off {self.had} for {off} ms of it")
        if to - since > LONG + LOOK:
            missing.append(f"it took {to - since} ms")
        if self.plays_again(to) is None:
            missing.append("AudioSync never played again")
        return missing


def heard(ours):
    return [f"(a) {row.name}: nothing heard for {row.silent()} ms" for row in ours if row.silent() > LONG]


def corrected(ours):
    red = []
    met = [row for row in ours if row.lost]
    for row in met:
        since = row.lost[0][0]
        again = row.plays_again(since)
        print(f"MET {row.name}: the notice of the default lost at {since} ms, corrected at {row.corrected or 'no time'}, "
              f"AudioSync played again at {again}")
        if not row.corrected:
            red.append(f"(d) {row.name}: the default's notice was lost and the app never said it read it afresh")
        if again is None or again - since > 2 * LOOK + SETTLES:
            red.append(f"(d) {row.name}: AudioSync played again at {again}, the notice was lost at {since} ms")
    alone = [row for row in ours if row.corrected and not row.lost]
    for row in alone:
        again = row.plays_again(row.corrected[0])
        print(f"MET {row.name}: the app alone missed it, corrected at {row.corrected}, AudioSync played again at {again}")
        if again is None or again - row.corrected[0] > SETTLES:
            red.append(f"(d) {row.name}: corrected at {row.corrected[0]} ms, AudioSync played again at {again}")
    print(f"a lost notice of the default met in {len(met) + len(alone)} rows of ours" if met or alone
          else "a lost notice of the default: not met on real PipeWire in this run")
    return red


def of_each(rows, versions, plays):
    counts = {version: sum(row.version == version for row in rows) for version in versions}
    return [f"ROWS {version}: {count} of {plays}" for version, count in counts.items() if count != plays]


def count(rows):
    """One version's lost notices, counted the same way for each: the default's alone and
    both, each with its silences over LONG, those that last to the end apart."""
    lost = [row for row in rows if row.both_lost is None and (row.lost or row.corrected)]
    twice = [row for row in rows if row.both_lost is not None]
    said = {"met": len(lost), "corrected": sum(bool(row.corrected) for row in lost), "both": len(twice)}
    for name, found in (("met", lost), ("both", twice)):
        ends = sum(row.silent_to_the_end() for row in found)
        said[name + " silent"] = sum(row.silent() > LONG for row in found) - ends
        said[name + " to the end"] = ends
    said["else"] = sum(row.silent() > LONG for row in rows if row not in lost and row not in twice)
    return said


def judge_storm(rows, plays):
    """Whether the storm loses the notice with the repair undone, the repair holds in it, and
    both notices lost leave ours silent no more often than v0.9.4."""
    red = of_each(rows, STORMED, plays)
    for row in rows:
        asks, twice = row.asked_again()
        print(f"{row.name}: {row.binds} binds by the storm, silent for {row.silent()} ms at most, "
              + (f"{asks} fresh reads by the app, {len(row.corrected)} corrections logged" if row.version == "ours" else "no repair"))
        if not row.binds:
            red.append(f"STORM {row.name}: it bound nothing")
        if twice:
            red.append(f"(e) {row.name}: {twice} fresh reads beyond one per mismatch")
    ours = [row for row in rows if row.version == "ours"]
    if ours and not any(row.mismatches for row in ours):
        red.append("(e) the app's build counts no fresh read")
    for row in rows:
        if row.both_lost is None:
            continue
        own = [f"{value} from {since} to {to} ms, {to - since} ms" + (", still so at the end" if to == row.end else "")
               for since, to, value in row.own if not value.startswith(SILENT) and value != "nowhere"]
        print(f"BOTH LOST {row.name}: not moved at {row.both_lost} ms, his own sound on {'; '.join(own) or 'no real output'}, "
              f"silent for {row.silent()} ms at most")
    silent = sum(row.silent() > LONG for row in rows if row.version == "undone" and row.both_lost is None)
    if not silent:
        red.append("the storm made no lost notice, nothing proven")
    alone = [row for row in ours if row.both_lost is None]
    red += heard(alone) + corrected(alone)
    counts = {version: count([row for row in rows if row.version == version]) for version in STORMED}
    for version, said in counts.items():
        print(f"COUNT {version}, {sum(row.version == version for row in rows)} plays: "
              f"THE DEFAULT'S NOTICE LOST {said['met']}, corrected {said['corrected']}, not corrected {said['met'] - said['corrected']}; "
              f"nothing heard for more than {LONG} ms {said['met silent']}, to the end {said['met to the end']} | "
              f"BOTH NOTICES LOST {said['both']}; nothing heard for more than {LONG} ms {said['both silent']}, "
              f"to the end {said['both to the end']} | nothing heard without a lost notice {said['else']}")
    for name, what in (("both silent", f"for more than {LONG} ms"), ("both to the end", "to the end")):
        if counts["ours"][name] > counts["v0.9.4"][name]:
            red.append(f"(f) both notices lost, nothing heard {what} in {counts['ours'][name]} rows, v0.9.4 in {counts['v0.9.4'][name]}")
    print(f"{len(rows)} plays, {sum(row.asked_again()[0] for row in ours)} fresh reads by ours")
    return red


def judge_quiet(rows, plays):
    """How often a notice gets lost with no look of ours; only a silence is red."""
    red = of_each(rows, VERSIONS, plays)
    counts = []
    for version in VERSIONS:
        found = [row for row in rows if row.version == version]
        counts.append(f"{version} silent for more than {LONG} ms {len(heard(found))}, corrections logged {sum(len(row.corrected) for row in found)}, "
                      f"another default at the one look than the monitor said {sum(row.differs for row in found)}")
    print(f"{len(rows)} plays without our looks: " + "; ".join(counts))
    return red + heard([row for row in rows if row.version == "ours"])


def judge(rows, plays=PLAYS):
    red = []
    ours = [row for row in rows if row.version == "ours"]
    for scene in SCENES:
        for ending in ENDINGS:
            pinned, elsewhere, desk = {}, {}, {}
            for version in VERSIONS:
                found = [row for row in rows if row.version == version and row.line == (scene, ending)]
                pinned[version] = sum(row.pinned for row in found)
                elsewhere[version] = sum(row.elsewhere for row in found)
                desk[version] = sum(row.desk for row in found)
                if len(found) != plays:
                    red.append(f"ROWS gone {scene}, then {ending}, {version}: {len(found)} of {plays}")
            print(f"gone {scene}, then {ending}: PINNED ours {pinned['ours']}, v0.9.4 {pinned['v0.9.4']}; "
                  f"LEFT ON THE DESK ours {desk['ours']}, v0.9.4 {desk['v0.9.4']}; "
                  f"ELSEWHERE THAN BEFORE ours {elsewhere['ours']}, v0.9.4 {elsewhere['v0.9.4']}")
            for what, count in (("PINNED", pinned), ("ELSEWHERE THAN BEFORE", elsewhere)):
                if count["ours"] > count["v0.9.4"]:
                    red.append(f"(c) gone {scene}, then {ending}: {what} in {count['ours']} rows, v0.9.4 in {count['v0.9.4']}")

    waits = []
    for row in ours:
        if row.silent() <= LONG < longest(row.nothing):
            missing = row.not_the_wait()
            if missing:
                red.append(f"(b) {row.name}: on nothing for {longest(row.nothing)} ms, and {'; '.join(missing)}")
            else:
                waits.append(row)
                print(f"NAMED {row.name}: on nothing for {longest(row.nothing)} ms while a cleared default was waited for")
    before = sum(longest(row.nothing) > LONG for row in rows if row.version == "v0.9.4")
    print(f"on nothing for more than {LONG} ms: {len(waits)} named rows of ours, {before} of v0.9.4")
    if len(waits) > before:
        red.append(f"(b) {len(waits)} rows of ours waited for a cleared default, v0.9.4 had {before} over {LONG} ms")

    return red + heard(ours) + corrected(ours)


def read(folder):
    rows, red = [], []
    for path in sorted(glob.glob(f"{glob.escape(folder)}/dropped-*/*.json")):
        _, scene, part = os.path.basename(os.path.dirname(path)).rsplit("-", 2)
        read_row(path, scene, f"part {part} ", rows, red)
    return rows, red


def read_job(folder):
    rows, red = [], []
    for path in sorted(glob.glob(f"{glob.escape(folder)}/*.json")):
        read_row(path, SCENES[0], "", rows, red)
    return rows, red


def read_row(path, scene, part, rows, red):
    version, play, ending = os.path.basename(path)[:-5].split("_")
    ending = ending.replace("-", " ")
    with open(path) as file:
        said = json.load(file)
    name = f"gone {scene}, {version}, then {ending}, {part}#{play}"
    if said.get("unmet") or said.get("stopped") or "after" not in said:
        red.append(f"BROKEN {name}: {said.get('unmet') or said.get('stopped')}")
        return
    texts = []
    for kept in (".debug.log", ".app.txt"):
        with open(path[:-5] + kept, errors="replace") as file:
            texts.append(file.read())
    rows.append(Row(name, version, scene, ending, said, *texts))


def as_said(red, says):
    """Whether `red` is one line for each of `says`, which is one text, some or None."""
    says = [says] if isinstance(says, str) else says or []
    return len(red) == len(says) and all(text in line for text, line in zip(says, red))


def planted():
    """A good row and a row of each kind the clauses are about, and what each must say."""
    was = {"configured": None, "default": SPEAKER, "volume": "0.84", "own sound in": [SPEAKER]}
    good = {"before": was, "after": [[0, was]], "back ms": 100, "watched to ms": 5100, "events": [
        [14, "AudioSync plays on", "nothing"], [20, "default", SPEAKER], [21, "default seen", SPEAKER],
        [90, "default", SILENT], [95, "default seen", SILENT], [330, "AudioSync plays on", SPEAKER]]}
    waited = {**good, "watched to ms": 20100, "events": [
        [14, "AudioSync plays on", "nothing"], [182, "own sound", SPEAKER + " 0.84"],
        [2196, "own sound", SILENT + " 1.00"], [2196, "AudioSync plays on", SPEAKER]]}
    kept = "default output: Console couldn't be cleared"
    lost = {**good, "watched to ms": 20100, "events": [
        [14, "AudioSync plays on", "nothing"], [20, "default", SPEAKER], [21, "default seen", SPEAKER],
        [300, "default seen", SILENT], [700, "the app", CORRECTED], [900, "AudioSync plays on", SPEAKER]]}

    def without(said, *gone):
        return {**said, "events": [event for event in said["events"] if event[1:] not in [list(g) for g in gone]]}

    def moved(said, what, value, at):
        said = copy.deepcopy(said)
        next(event for event in said["events"] if event[1:] == [what, value])[0] = at
        return said

    def left(**changes):
        return {**good, "after": [[0, {**was, **changes}]]}

    again = ("AudioSync plays on", SPEAKER)
    line = SCENES[0], ENDINGS[0]
    cases = [
        ("nothing planted", [], None),
        ("a wait for a cleared default, no more than v0.9.4", [("ours", waited, kept), ("v0.9.4", waited, "")], None),
        ("a lost notice, corrected", [("ours", lost, "")], None),
        ("nothing heard", [("ours", without(good, again), "")], "(a) "),
        ("a wait the log doesn't name", [("ours", waited, ""), ("v0.9.4", waited, "")], "never logged"),
        ("a wait with his sound on desk", [("ours", {**waited, "events": [
            [at, what, "desk 0.40" if value == SPEAKER + " 0.84" else value] for at, what, value in waited["events"]]}, kept),
            ("v0.9.4", waited, "")], "his own sound was off speakers"),
        ("a wait of 2.7 s", [("ours", moved(moved(waited, *again, 2800), "own sound", SILENT + " 1.00", 2800), kept),
                             ("v0.9.4", waited, "")], "it took 2700 ms"),
        ("a wait it never plays after", [("ours", {**without(waited, again, ("own sound", SILENT + " 1.00")),
                                                   "watched to ms": 2300}, kept),
                                         ("v0.9.4", waited, "")], "never played again"),
        ("more waits than v0.9.4", [("ours", waited, kept)], "(b) 1 rows of ours waited"),
        ("a pinned output", [("ours", left(configured="desk"), "")], "PINNED in 1 rows"),
        ("another volume", [("ours", left(volume="0.40"), "")], "ELSEWHERE THAN BEFORE in 1 rows"),
        ("a lost notice the app never names", [("ours", without(lost, ("the app", CORRECTED)), "")], "never said it read it afresh"),
        ("a lost notice corrected late", [("ours", moved(lost, *again, 2400), "")],
         ("nothing heard for 2300 ms", "played again at 2400, the notice was lost at 300")),
        ("one only the app missed, played late", [("ours", without(moved(lost, *again, 1900), ("default seen", SILENT)), "")],
         "corrected at 700 ms, AudioSync played again at 1900"),
        ("a row too few", [("ours", None, "")], "ROWS gone once"),
    ]
    failed = 0
    for name, plants, says in cases:
        rows = [Row(f"good, {version}", version, scene, ending, good, "")
                for version in VERSIONS for scene in SCENES for ending in ENDINGS for _ in range(3)]
        for version, said, log in plants:
            rows.remove(next(row for row in rows if row.version == version and row.line == line))
            if said:
                rows.append(Row(f"planted, {version}", version, *line, said, log))
        print(f"\n-- planted: {name}")
        red = judge(rows, plays=3)
        right = as_said(red, says)
        failed += not right
        print("\n".join(["  RED " + line for line in red] or ["  not red"]))
        print("  as it must be" if right else f"  WRONG, it must {'stay green' if says is None else 'only say: ' + str(says)}")

    def job(version, said, errors=""):
        return Row(f"planted, {version}", version, *line, {**said, "binds": 90}, "", errors)

    undone = without(lost, again, ("the app", CORRECTED))
    unmoved = {**undone, "events": [*undone["events"], [160, "own sound", SPEAKER + " 0.84"], [2300, "the app", NOT_MOVED + "it reads speakers"]]}
    unmoved["events"].sort()
    once = "MISMATCH a write\nMISMATCH a notice\nMISMATCH asked\nMISMATCH a notice\n"
    to_the_end = {**unmoved, "events": [event for event in unmoved["events"] if event[1] != "own sound"]}
    heard_again = {**to_the_end, "events": [*to_the_end["events"], [2400, *again]]}
    v094 = job("v0.9.4", undone)
    storms = [
        ("a storm the repair holds in", [job("undone", undone), job("ours", lost, once), v094], None),
        ("two mismatches, each read afresh once", [job("undone", undone), job("ours", lost, once * 2), v094], None),
        ("a storm that loses nothing", [job("undone", good), job("ours", good, once), job("v0.9.4", good)],
         "the storm made no lost notice, nothing proven"),
        ("a second read of one mismatch", [job("undone", undone), job("ours", lost, once + "MISMATCH asked\n" * 2), v094], "(e) "),
        ("a build that counts nothing", [job("undone", undone), job("ours", lost), v094], "counts no fresh read"),
        ("a storm that binds nothing", [job("undone", undone), Row("planted, ours", "ours", *line, lost, "", once), v094], "it bound nothing"),
        ("a silence with the repair", [job("undone", undone), job("ours", without(good, again), once), v094], "(a) "),
        ("both notices lost, his own sound heard", [job("undone", undone), job("ours", unmoved, once), v094], None),
        ("both notices lost, nothing heard to the end, v0.9.4 the same",
         [job("undone", undone), job("ours", to_the_end, once), job("v0.9.4", to_the_end)], None),
        ("both notices lost, nothing heard to the end, v0.9.4 heard again",
         [job("undone", undone), job("ours", to_the_end, once), job("v0.9.4", heard_again)],
         "(f) both notices lost, nothing heard to the end in 1 rows, v0.9.4 in 0"),
        ("both notices lost, nothing heard for 2.1 s, v0.9.4 to the end",
         [job("undone", undone), job("ours", heard_again, once), job("v0.9.4", to_the_end)],
         "(f) both notices lost, nothing heard for more than 2000 ms in 1 rows, v0.9.4 in 0"),
        ("both notices lost in ours, one in v0.9.4", [job("undone", undone), job("ours", to_the_end, once), v094],
         "(f) both notices lost, nothing heard to the end in 1 rows, v0.9.4 in 0"),
        ("a silence of both notices only", [job("undone", to_the_end), job("ours", lost, once), v094],
         "the storm made no lost notice, nothing proven"),
        ("a play too few in the storm", [job("undone", undone), v094], "ROWS ours: 0 of 1"),
    ]
    quiets = [
        ("a quiet job", [job("ours", good), job("v0.9.4", undone)], None),
        ("a silence without our looks", [job("ours", undone), job("v0.9.4", good)], "(a) "),
    ]
    for judges, planted_jobs in ((judge_storm, storms), (judge_quiet, quiets)):
        for name, rows, says in planted_jobs:
            print(f"\n-- planted: {name}")
            red = judges(rows, 1)
            right = as_said(red, says)
            failed += not right
            print("\n".join(["  RED " + line for line in red] or ["  not red"]))
            print("  as it must be" if right else f"  WRONG, it must {'stay green' if says is None else 'only say: ' + str(says)}")
    print(f"\n{len(cases) + len(storms) + len(quiets)} cases, {failed} wrong")
    return not failed


if __name__ == "__main__":
    if sys.argv[1] == "planted":
        sys.exit(not planted())
    if sys.argv[1] in ("storm", "quiet"):
        rows, red = read_job(sys.argv[2])
        red += (judge_storm if sys.argv[1] == "storm" else judge_quiet)(rows, 40)
    else:
        rows, red = read(sys.argv[1])
        red += judge(rows)
    print("\n".join("RED " + line for line in red) or "GREEN: every clause holds")
    print(f"judged {len(rows)} plays")
    sys.exit(bool(red))
