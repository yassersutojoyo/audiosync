"""Judges what drops.py leaves, one JSON and one debug log per play. drops_judge.py
<folder> takes the 400 plays each of this version and v0.9.4, drops_judge.py storm
<folder> and drops_judge.py quiet <folder> the 40 each of one such job, storm also
with the fresh read inside the wait undone, and
drops_judge.py planted shows each clause turning red on a row planted against it."""
import copy
import glob
import json
import os
import re
import sys

SILENT, SPEAKER = "audiosync-silent", "speakers"
LEVELS = {"desk": "0.40", SPEAKER: "0.84", "headset": "0.60"}  # as drops.py sets them
SCENES, ENDINGS = ["once", "three times"], ["last speaker off", "quit"]
VERSIONS = ["ours", "v0.9.4"]
STORMED = ["undone", "ours", "v0.9.4"]
PLAYS = 100
LONG = 2000  # what counts as a silence, and how long the app waits for a cleared default
LOOK = 500  # the app's regular look; it reads the default afresh at the second one
WORST = 4  # waits that ran out in one play without the wait's read, in the storm of run 53109492329
SETTLES = 1000  # an output opening, and the watcher's own looks around it
NOT_MOVED = "default output: not moved, the Console role didn't move: "
NEVER_PLAYED = f"after the pick AudioSync never played to {SPEAKER}"  # as drops.py says it
CORRECTED = "default output: PipeWire's notice of a changed default was lost, read afresh"
IN_THE_WAIT = "default output: a default set wasn't told, read afresh"
RAN_OUT = re.compile(r"default output: (?:not moved, the \w+ role didn't move|\w+ couldn't be (?:cleared|restored)\b)")
OUTSIDE = "default output: the default output was changed outside AudioSync"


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
        # Each read in a wait: ms from the write to the read, and to the wait's end.
        self.waits = [(int(at), int(ended)) for at, ended in re.findall(r"^READ (\d+)$(?:\n(?!READ |WAITED ).*$)*\nWAITED (\d+)$", errors, re.M)]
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
        app = [(at, value) for at, name, value in said["events"] if name == "the app" and at >= 0]
        self.waited = [at for at, value in app if value == IN_THE_WAIT]
        # When a wait's own read ended that wait, the other way a lost notice is made good.
        self.ended_wait = [at for at, (_, to) in zip(self.waited, self.waits) if to < LONG] if len(self.waited) == len(self.waits) else []
        self.ran_out = [at for at, value in app if RAN_OUT.match(value)]
        self.outside = [at for at, value in app if value == OUTSIDE]
        self.binds = said.get("binds", 0)
        self.desk = left["default"] == "desk"
        self.pinned = left["configured"] is not None
        self.elsewhere = any(left[key] != was[key] for key in ("default", "volume", "own sound in"))
        self.left, self.levels, self.again = left, said.get("levels", {}), said.get("again", {})
        self.never_played = NEVER_PLAYED in (said.get("unmet") or [])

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

    def made_good_by_a_wait(self):
        """The reads that ended a wait after the notice was lost and before AudioSync played again."""
        if not self.lost:
            return []
        since = self.lost[0][0]
        again = self.plays_again(since)
        return [at for at in self.ended_wait if at >= since and (again is None or at <= again)]

    def asked_again(self):
        """How often a look of it read the default afresh, and how often twice for one mismatch."""
        twice, opened, waits = 0, True, 0
        for said in self.mismatches:
            if said == "a write":
                continue
            if said == "in the wait":
                waits += 1
            elif said == "asked" and waits:
                waits -= 1
            else:
                twice += said == "asked" and not opened
                opened = said != "asked"
        return self.mismatches.count("asked") - self.mismatches.count("in the wait"), twice

    def asked_in_a_wait(self):
        """How often a write read the default afresh, and how often one did twice."""
        each, twice = 0, 0
        for said in self.mismatches:
            each = 0 if said == "a write" else each + (said == "in the wait")
            twice += said == "in the wait" and each > 1
        return self.mismatches.count("in the wait"), twice

    def direct(self):
        """Each stretch of LONG or more with his own sound off the silent output."""
        merged = []
        for since, to, value in self.own:
            if value.startswith(SILENT):
                continue
            if merged and merged[-1][1] == since:
                merged[-1][1] = to
            else:
                merged.append([since, to])
        return [(since, to) for since, to in merged if to - since >= LONG]

    def doubled(self):
        """Where a real output has his own sound direct while AudioSync plays too."""
        direct = [(a, b) for a, b, value in self.own if not value.startswith(SILENT) and value != "nowhere"]
        return both(direct, [(a, b) for a, b, value in self.plays if value != "nothing"])

    def why_direct(self, since, to):
        """What the app logged by the end of such a stretch that kept his sound there."""
        ran_out = sum(since <= at <= to + LOOK for at in self.ran_out)
        why = [f"{ran_out} waits for a default ran out"] if ran_out else []
        if any(since <= at <= to for at in self.outside):
            why.append("the switch ended as changed outside AudioSync")
        if any(since <= at <= to + LOOK for at in self.corrected):
            why.append("the look read it afresh")
        if any(since <= at <= to for at in self.waited):
            why.append("the wait read it afresh")
        return ", ".join(why) or "NO CAUSE LOGGED"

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
        by_wait = row.made_good_by_a_wait()
        how = f"corrected at {row.corrected}" if row.corrected else f"corrected by the wait's read at {by_wait}" if by_wait else "corrected at no time"
        print(f"MET {row.name}: the notice of the default lost at {since} ms, {how}, AudioSync played again at {again}")
        if not row.corrected and not by_wait:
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
    said = {"met": len(lost), "by a look": sum(bool(row.corrected) for row in lost),
            "by a wait": sum(not row.corrected and bool(row.made_good_by_a_wait()) for row in lost), "both": len(twice)}
    for name, found in (("met", lost), ("both", twice)):
        ends = sum(row.silent_to_the_end() for row in found)
        said[name + " silent"] = sum(row.silent() > LONG for row in found) - ends
        said[name + " to the end"] = ends
    said["else"] = sum(row.silent() > LONG for row in rows if row not in lost and row not in twice)
    return said


def ends_elsewhere(rows):
    """What ours leaves where the computer's sound ends on another output than before: that
    output at its own level, and a pick of the speaker that holds through a Start and a Stop."""
    red = []
    for version in STORMED:
        found = [row for row in rows if row.version == version and row.elsewhere]
        pins = sum(row.pinned for row in rows if row.version == version)
        other = sum(row.pinned for row in found)
        print(f"COUNT {version}: ENDS ELSEWHERE THAN BEFORE in {len(found)} rows, another output left pinned in {other} of them; "
              f"an output left pinned in {pins} rows in all; after his pick AudioSync never played in {sum(row.never_played for row in found)}")
        for row in found:
            print(f"ELSEWHERE {row.name}: on {row.left['default']} at {row.left['volume']}, pinned {row.left['configured']}; levels {row.levels}; "
                  + "; ".join(f"{when} {state['default']} at {state['volume']}, pinned {state['configured']}" for when, state in row.again.items()))
            if version != "ours":
                continue
            moved = [name for name, level in LEVELS.items() if row.levels.get(name) != level]
            if moved:
                red.append(f"(k) {row.name}: the level of {' and '.join(moved)} isn't its own at the end")
            for when, default in (("picked", SPEAKER), ("streams", SILENT), ("stopped", SPEAKER)):
                state = row.again.get(when)
                if not state or state["default"] != default or (default == SPEAKER and (state["volume"], state["own sound in"]) != (LEVELS[SPEAKER], [SPEAKER])):
                    red.append(f"(k) {row.name}: {SPEAKER} picked again doesn't hold, {when}")
    return red


def told_direct(rows):
    """One version's stretches with his own sound direct: rows, rows to the end, the longest."""
    found, ends, most, causes = 0, 0, 0, {}
    for row in rows:
        for since, to in row.direct():
            why = row.why_direct(since, to)
            causes[why] = causes.get(why, 0) + 1
            heard = [f"{value} for {min(to, b) - max(since, a)} ms" for a, b, value in row.own if b > since and a < to]
            twice = sum(b - a for a, b in both([(since, to)], [(a, b) for a, b, value in row.plays if value != "nothing"]))
            print(f"OWN SOUND DIRECT {row.name}: from {since} to {to} ms, {to - since} ms"
                  + (", to the end" if to == row.end else "") + f": {', '.join(heard)}; AudioSync played too for {twice} ms of it; {why}")
        stretches = row.direct()
        found += bool(stretches)
        ends += any(to == row.end for _, to in stretches)
        most = max(most, longest(stretches))
    return {"rows": found, "ends": ends, "most": most, "causes": causes}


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
        waited, again = row.asked_in_a_wait()
        if again:
            red.append(f"(e) {row.name}: {again} fresh reads beyond one per write")
        if row.version == "ours" and waited != len(row.waited):
            red.append(f"(e) {row.name}: {waited} fresh reads in a wait, {len(row.waited)} logged")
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
    if not any(row.ran_out for row in rows if row.version == "undone"):
        red.append("the storm made no wait run out, nothing proven")
    alone = [row for row in ours if row.both_lost is None]
    red += heard(alone) + corrected(alone)
    counts = {version: count([row for row in rows if row.version == version]) for version in STORMED}
    for version, said in counts.items():
        print(f"COUNT {version}, {sum(row.version == version for row in rows)} plays: "
              f"THE DEFAULT'S NOTICE LOST {said['met']}, corrected by a look {said['by a look']}, by a wait's read {said['by a wait']}, "
              f"not corrected {said['met'] - said['by a look'] - said['by a wait']}; "
              f"nothing heard for more than {LONG} ms {said['met silent']}, to the end {said['met to the end']} | "
              f"BOTH NOTICES LOST {said['both']}; nothing heard for more than {LONG} ms {said['both silent']}, "
              f"to the end {said['both to the end']} | nothing heard without a lost notice {said['else']}")
    for name, what in (("both silent", f"for more than {LONG} ms"), ("both to the end", "to the end")):
        if counts["ours"][name] > counts["v0.9.4"][name]:
            red.append(f"(f) both notices lost, nothing heard {what} in {counts['ours'][name]} rows, v0.9.4 in {counts['v0.9.4'][name]}")
    direct = {version: told_direct([row for row in rows if row.version == version]) for version in STORMED}
    for version, said in direct.items():
        causes = "; ".join(f"{times} times: {why}" for why, times in sorted(said["causes"].items())) or "none"
        print(f"COUNT {version}: HIS OWN SOUND DIRECT for {LONG} ms or more in {said['rows']} rows, to the end in {said['ends']}, "
              f"the longest {said['most']} ms; {causes}")
    for name, what in (("rows", "rows"), ("ends", "rows to the end"), ("most", "ms at most")):
        if direct["ours"][name] > direct["undone"][name]:
            red.append(f"(g) his own sound direct: {direct['ours'][name]} {what}, without the wait's read {direct['undone'][name]}")
    red += judge_waits(rows, ours) + ends_elsewhere(rows)
    print(f"{len(rows)} plays, {sum(row.asked_again()[0] for row in ours)} fresh reads at a look of ours, "
          f"{sum(row.asked_in_a_wait()[0] for row in ours)} in a wait")
    return red


def judge_waits(rows, ours):
    """Whether the read ends waits, and what waits that ran out leave behind in each version."""
    red, ended, doubled = [], 0, {}
    for row in ours:
        for at, to in row.waits:
            ended += to < LONG
            print(f"READ IN A WAIT {row.name}: {at} ms after the write, the wait {'ended' if to < LONG else 'RAN OUT'} at {to} ms, {to - at} ms after the read")
        if len(row.waits) != row.asked_in_a_wait()[0]:
            red.append(f"(i) {row.name}: {row.asked_in_a_wait()[0]} fresh reads in a wait, {len(row.waits)} with their end")
        if len(row.ran_out) > WORST:
            red.append(f"(i) {row.name}: {len(row.ran_out)} waits ran out, more than {WORST}")
    if not ended:
        red.append("(i) no wait ended by its fresh read")
    for version in STORMED:
        found = [row for row in rows if row.version == version]
        for row in found:
            if row.ran_out and row.outside:
                print(f"ENDED ITSELF {row.name}: waits ran out at {row.ran_out} ms, the switch ended as changed outside AudioSync at {row.outside} ms")
        twice = [longest(row.doubled()) for row in found if row.doubled()]
        doubled[version] = len(twice), max(twice, default=0)
        print(f"COUNT {version}: HEARD TWICE, his own sound direct while AudioSync plays too, in {len(twice)} rows, the longest {doubled[version][1]} ms; "
              f"at most {max((len(row.ran_out) for row in found), default=0)} waits ran out in one row")
    for at, what in enumerate(("rows", "ms at most")):
        if doubled["ours"][at] > doubled["undone"][at]:
            red.append(f"(j) heard twice: {doubled['ours'][at]} {what}, without the wait's read {doubled['undone'][at]}")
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
    red += [f"(h) {row.name}: {len(row.waited)} fresh reads in a wait" for row in rows if row.waited]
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


def broken(said, version):
    """Why a play can't be judged, or None. A second run that never plays breaks a play of
    ours; of the other two it is what they do after his pick, and is counted."""
    unmet = said.get("unmet") or []
    if version != "ours" and unmet == [NEVER_PLAYED] and "after" in said:
        unmet = []
    return unmet or said.get("stopped") or (None if "after" in said else "no ending")


def read_row(path, scene, part, rows, red):
    version, play, ending = os.path.basename(path)[:-5].split("_")
    ending = ending.replace("-", " ")
    with open(path) as file:
        said = json.load(file)
    name = f"gone {scene}, {version}, then {ending}, {part}#{play}"
    if why := broken(said, version):
        red.append(f"BROKEN {name}: {why}")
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

    untold = without(lost, again, ("the app", CORRECTED))
    ran_out = {**good, "events": [*good["events"], [2300, "the app", kept + ": the default still reads audiosync-silent"]]}
    undone = {**untold, "events": [*untold["events"], *ran_out["events"][-1:]]}
    unmoved = {**untold, "events": [*undone["events"], [160, "own sound", SPEAKER + " 0.84"], [2300, "the app", NOT_MOVED + "it reads speakers"]]}
    unmoved["events"].sort()
    once = "MISMATCH a write\nMISMATCH a notice\nMISMATCH asked\nMISMATCH a notice\n"
    to_the_end = {**unmoved, "events": [event for event in unmoved["events"] if event[1] != "own sound"]}
    heard_again = {**to_the_end, "events": [*to_the_end["events"], [2400, *again]]}
    v094 = job("v0.9.4", untold)
    direct = {**good, "watched to ms": 20100, "events": [*good["events"], [400, "own sound", "desk 0.40"],
              [2500, "the app", kept + ": the default still reads audiosync-silent"], [2500, "own sound", SILENT + " 1.00"]]}
    longer = moved(direct, "own sound", SILENT + " 1.00", 4500)
    longer["events"].sort(key=lambda event: event[0])
    doubled = {**good, "events": [*good["events"], [900, "the app", kept + ": the default still reads audiosync-silent"],
               [1000, "own sound", "desk 0.40"], [2400, "the app", OUTSIDE], [2500, "own sound", SILENT + " 1.00"]]}
    read = "MISMATCH a write\nMISMATCH in the wait\nREAD 500\nMISMATCH asked\nWAITED 540\n"

    def mine(said, errors=once, waits=read, logged=1):
        """Ours, with a read that ended its wait."""
        return job("ours", {**said, "events": [*said["events"], *[[1200, "the app", IN_THE_WAIT]] * logged]}, errors + waits)

    desk = {"configured": "desk", "default": "desk", "volume": "0.40", "own sound in": ["desk"]}
    held = {"picked": was, "streams": {**was, "default": SILENT, "volume": "1.00"}, "stopped": was}
    ends = {**lost, "after": [[0, desk]], "levels": LEVELS, "again": held}
    # Nothing at a look corrects it; the read is logged at 1200 ms.
    by_the_read = moved(without(lost, ("the app", CORRECTED)), *again, 1300)
    late = moved(by_the_read, *again, 1100)
    storms = [
        ("a lost notice the wait's read makes good", [job("undone", undone), mine(by_the_read), v094], None),
        ("a lost notice, the wait ran out after its read", [job("undone", undone),
         mine(by_the_read, once * 2, read + read.replace("540", "2010"), 2), v094], None),
        ("a lost notice no read makes good", [job("undone", undone), mine(by_the_read, once, read.replace("540", "2010")), v094],
         ("(d) ", "no wait ended by its fresh read")),
        ("a lost notice, its read after AudioSync played again", [job("undone", undone), mine(late), v094], "(d) "),
        ("a storm the repair holds in", [job("undone", undone), mine(lost), v094], None),
        ("two mismatches, each read afresh once", [job("undone", undone), mine(lost, once * 2), v094], None),
        ("a storm that loses nothing", [job("undone", good), mine(good), job("v0.9.4", good)],
         "the storm made no wait run out, nothing proven"),
        ("a second read of one mismatch", [job("undone", undone), mine(lost, once + "MISMATCH asked\n" * 2), v094], "(e) "),
        ("a build that counts nothing", [job("undone", undone), job("ours", lost), v094],
         ("counts no fresh read", "no wait ended by its fresh read")),
        ("a storm that binds nothing", [job("undone", undone), Row("planted, ours", "ours", *line, lost, "", once), v094],
         ("it bound nothing", "no wait ended by its fresh read")),
        ("a silence with the repair", [job("undone", undone), mine(without(good, again)), v094], "(a) "),
        ("both notices lost, his own sound heard", [job("undone", unmoved), mine(unmoved), v094], None),
        ("both notices lost, nothing heard to the end, v0.9.4 the same",
         [job("undone", undone), mine(to_the_end), job("v0.9.4", to_the_end)], None),
        ("both notices lost, nothing heard to the end, v0.9.4 heard again",
         [job("undone", undone), mine(to_the_end), job("v0.9.4", heard_again)],
         "(f) both notices lost, nothing heard to the end in 1 rows, v0.9.4 in 0"),
        ("both notices lost, nothing heard for 2.1 s, v0.9.4 to the end",
         [job("undone", undone), mine(heard_again), job("v0.9.4", to_the_end)],
         "(f) both notices lost, nothing heard for more than 2000 ms in 1 rows, v0.9.4 in 0"),
        ("both notices lost in ours, one in v0.9.4", [job("undone", undone), mine(to_the_end), v094],
         "(f) both notices lost, nothing heard to the end in 1 rows, v0.9.4 in 0"),
        ("two reads in one wait", [job("undone", undone), mine(lost, once, read + read.split("\n", 1)[1], 2), v094], "beyond one per write"),
        ("a read in a wait the log doesn't name", [job("undone", undone), mine(lost, once, read, 0), v094], "1 fresh reads in a wait, 0 logged"),
        ("a read without its wait's end", [job("undone", undone), mine(lost, once, read * 2 + read.replace("WAITED 540\n", ""), 3), v094],
         "3 fresh reads in a wait, 2 with their end"),
        ("no wait ended by its read", [job("undone", undone), mine(lost, once, read.replace("540", "2010")), v094], "no wait ended by its fresh read"),
        ("five waits that ran out", [job("undone", undone), mine({**lost, "events": [*lost["events"], *ran_out["events"][-1:] * 5]}), v094],
         "5 waits ran out, more than 4"),
        ("heard twice, without the wait's read too", [job("undone", doubled), mine(doubled), v094], None),
        ("heard twice, not so without the wait's read", [job("undone", undone), mine(doubled), v094],
         ("(j) heard twice: 1 rows, without the wait's read 0", "(j) heard twice: 1500 ms at most, without the wait's read 0")),
        ("his own sound direct as long as without the wait's read", [job("undone", direct), mine(direct), v094], None),
        ("his own sound direct, not so without the wait's read", [job("undone", undone), mine(direct), v094],
         ("(g) his own sound direct: 1 rows", "(g) his own sound direct: 2100 ms at most", "(j) heard twice: 1 rows", "(j) heard twice: 2100 ms at most")),
        ("his own sound direct for longer", [job("undone", direct), mine(longer), v094],
         ("(g) his own sound direct: 4100 ms at most, without the wait's read 2100", "(j) heard twice: 4100 ms at most")),
        ("the speaker picked again holds", [job("undone", undone), mine(ends), v094], None),
        ("a level written to the desk", [job("undone", undone), mine({**ends, "levels": {**LEVELS, "desk": "0.84"}}), v094], "(k) "),
        ("the speaker picked again is lost at the Stop", [job("undone", undone), mine({**ends, "again": {**held, "stopped": desk}}), v094],
         "picked again doesn't hold, stopped"),
        ("the speaker picked again at the desk's level", [job("undone", undone), mine({**ends, "again": {**held, "stopped": {**was, "volume": "0.40"}}}), v094],
         "picked again doesn't hold, stopped"),
        ("an end elsewhere with no pick after it", [job("undone", undone), mine({**ends, "again": {}}), v094],
         ("doesn't hold, picked", "doesn't hold, streams", "doesn't hold, stopped")),
        ("a play too few in the storm", [job("undone", undone), v094], ("ROWS ours: 0 of 1", "no wait ended by its fresh read")),
    ]
    alone = {**good, "unmet": [NEVER_PLAYED]}
    tells = [
        ("a second run of ours that never plays", broken(alone, "ours"), [NEVER_PLAYED]),
        ("a second run without the wait's read that never plays", broken(alone, "undone"), None),
        ("a second run of v0.9.4 that never plays", broken(alone, "v0.9.4"), None),
        ("another fault beside it", broken({**alone, "unmet": [NEVER_PLAYED, "AudioSync broke"]}, "undone"), [NEVER_PLAYED, "AudioSync broke"]),
        ("a watcher that stopped beside it", broken({**alone, "stopped": ["no more lines"]}, "undone"), ["no more lines"]),
        ("a play without an ending", broken({"unmet": [NEVER_PLAYED]}, "undone"), [NEVER_PLAYED]),
        ("it is counted", [job("undone", alone).never_played, job("undone", good).never_played], [True, False]),
        ("the correction by a look, by a wait's read and by neither", [
            [said["by a look"], said["by a wait"], said["met"]] for said in (
                count([mine(lost)]), count([mine(by_the_read)]), count([mine(by_the_read, once, read.replace("540", "2010"))]))],
         [[1, 0, 1], [0, 1, 1], [0, 0, 1]]),
    ]
    for name, got, want in tells:
        failed += got != want
        print(f"\n-- planted: {name}\n  {got}\n  " + ("as it must be" if got == want else f"WRONG, it must be {want}"))
    quiets = [
        ("a quiet job", [job("ours", good), job("v0.9.4", undone)], None),
        ("a silence without our looks", [job("ours", undone), job("v0.9.4", good)], "(a) "),
        ("a read in a wait nothing held up", [job("ours", {**good, "events": [*good["events"], [1200, "the app", IN_THE_WAIT]]}), job("v0.9.4", good)], "(h) "),
    ]
    for judges, planted_jobs in ((judge_storm, storms), (judge_quiet, quiets)):
        for name, rows, says in planted_jobs:
            print(f"\n-- planted: {name}")
            red = judges(rows, 1)
            right = as_said(red, says)
            failed += not right
            print("\n".join(["  RED " + line for line in red] or ["  not red"]))
            print("  as it must be" if right else f"  WRONG, it must {'stay green' if says is None else 'only say: ' + str(says)}")
    print(f"\n{len(cases) + len(tells) + len(storms) + len(quiets)} cases, {failed} wrong")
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
