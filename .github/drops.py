"""What a short drop of the only speaker AudioSync plays on does to the computer's
sound, and what is left once AudioSync is done, with no default ever picked: two
versions, on a PipeWire and WirePlumber of its own per row.

AS_MODE=storm: other clients bind the default metadata without pause from the drop
until 2 s after the return. AS_MODE=quiet: nothing here binds it anew from 1 s before
the drop until 5 s after the return; the app's own log stands in for the looks."""
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import traceback
import urllib.request
from datetime import datetime, timezone

SILENT = "audiosync-silent"
SPEAKER = "speakers"
LEVELS = {"desk": 0.40, "speakers": 0.84, "headset": 0.60}
PLUGGED = ["desk", "speakers", "headset"]
# How often it is gone for 100 ms, 100 ms apart.
SCENES = {"once": 1, "three times": 3}
ENDINGS = ["last speaker off", "quit"]
PORT = 48123
MODE = os.environ.get("AS_MODE", "")
VERSIONS = os.environ.get("AS_VERSIONS", "ours,v0.9.4").split(",")
BINDERS = 3
STAMP = re.compile(r"^(\d{4}-\d\d-\d\dT[\d:.]+)Z (.*)$", re.M)
EXPECTED = {
    "once": "ours: on nothing for more than 2 s only where the log names the wait for a cleared default, "
            "PINNED no more often than v0.9.4; v0.9.4: PINNED in every row, on desk or speakers",
    "three times": "ours: on nothing for more than 2 s only where the log names the wait for a cleared default, "
                   "PINNED no more often than v0.9.4; v0.9.4: PINNED in every row, on desk or speakers",
    "storm": "undone, without the fresh read inside the wait: a wait for a default runs out in one row at least; ours: one read "
             "afresh per write and per mismatch at most, his own sound direct no more often and no longer than undone; "
             "both notices lost: silent no more often than v0.9.4",
    "quiet": "ours: a silence of more than 2 s in no row; how often a notice gets lost without our looks is what this counts",
}


def run(*command):
    return subprocess.run(command, capture_output=True, text=True, timeout=20).stdout


def props(thing):
    return (thing.get("info") or {}).get("props") or {}


def dumped(text):
    """The objects by ID; pw-dump adds a list of each change that comes while it runs."""
    things, text = {}, text.strip()
    if not text:
        raise ValueError("nothing dumped")
    while text:
        listed, end = json.JSONDecoder().raw_decode(text)
        for thing in listed:
            if "id" in thing:
                things[thing["id"]] = thing
                if "info" in thing and thing["info"] is None:
                    del things[thing["id"]]
        text = text[end:].strip()
    return things


def graph():
    """The sinks by name, the default ones, and who plays into what."""
    for _ in range(20):
        dump = run("pw-dump")
        try:
            things = dumped(dump)
            break
        except ValueError as error:
            why = error
            time.sleep(0.1)
    else:
        raise RuntimeError(f"pw-dump, {len(dump)} characters: {why}; it is {dump[:500]!r} ... {dump[-500:]!r}")
    sinks, defaults, plays = {}, {}, {}
    for t in things.values():
        if props(t).get("media.class") == "Audio/Sink":
            sinks[props(t)["node.name"]] = t
        for entry in t.get("metadata") or []:
            if entry["subject"] == 0 and isinstance(entry["value"], dict):
                defaults[entry["key"]] = entry["value"].get("name")
    for t in things.values():
        if t["type"].endswith(":Link"):
            source = things.get(t["info"]["output-node-id"], {})
            sink = things.get(t["info"]["input-node-id"], {})
            if props(source).get("media.class") == "Stream/Output/Audio" and props(sink).get("media.class") == "Audio/Sink":
                client = things.get(props(source).get("client.id"), {})
                pid = props(client).get("pipewire.sec.pid")
                plays.setdefault(pid, set()).add(props(sink).get("node.name"))
    return sinks, defaults, plays


def volume(sink):
    said = (sink["info"].get("params") or {}).get("Props") or [{}]
    levels = said[0].get("channelVolumes") or [float("nan")]
    muted = " muted" if said[0].get("mute") else ""
    return f"{max(levels) ** (1 / 3):.2f}{muted}"


def view(player):
    sinks, defaults, plays = graph()
    default = defaults.get("default.audio.sink")
    return {
        "default": default,
        "configured": defaults.get("default.configured.audio.sink"),
        "volume": volume(sinks[default]) if default in sinks else None,
        "own sound in": sorted(map(str, plays.get(player.pid, ()))),
        "real outputs": sorted(set(sinks) - {SILENT}),
        "sinks": {n: [t["id"], int(props(t)["object.serial"])] for n, t in sinks.items() if n != SILENT},
    }


def logged(text):
    """The lines of AudioSync's log, with the wall clock."""
    return [(datetime.fromisoformat(at).replace(tzinfo=timezone.utc).timestamp(), line) for at, line in STAMP.findall(text)]


def until(true, seconds):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if true():
            return True
        time.sleep(0.1)
    return False


class Watch:
    """What the system says, each time it changes, with the wall clock: "default" and
    "configured" from the monitor, the rest from looks one after the other."""

    def __init__(self, player, app):
        self.events, self.looks, self.stop, self.last, self.broke = [], [], False, {}, []
        self.said = subprocess.Popen(["stdbuf", "-oL", "pw-metadata", "-m", "0"], stdout=subprocess.PIPE, text=True)
        self.began = time.time()
        self.threads = [threading.Thread(target=self.guarded, args=(self.listen,))]
        if MODE != "quiet":
            self.threads.append(threading.Thread(target=self.guarded, args=(self.look, player, app)))
        for thread in self.threads:
            thread.start()

    def guarded(self, does, *given):
        try:
            does(*given)
            if not self.stop:
                self.broke.append(f"{does.__name__} ended by itself")
        except Exception:
            self.broke.append(f"{does.__name__}: {traceback.format_exc()}")

    def note(self, what, value, at):
        if self.last.get(what, "never seen") != value:
            self.last[what] = value
            self.events.append((at, what, value))

    def listen(self):
        for line in self.said.stdout:
            at = time.time()
            key = re.search(r"key:'default\.(configured\.)?audio\.sink'", line)
            if key:
                name = re.search(r'"name": ?"([^"]+)"', line)
                self.note("configured" if key[1] else "default", name and name[1], at)

    def look(self, player, app, once=False):
        before = time.time()
        while not self.stop:
            sinks, defaults, plays = graph()
            at = time.time()
            seen = {
                "default seen": defaults.get("default.audio.sink"),
                "configured seen": defaults.get("default.configured.audio.sink"),
                "speakers there": SPEAKER in sinks,
                "own sound": " and ".join(f"{n} {volume(sinks[n])}" for n in sorted(plays.get(player.pid, ())) if n in sinks) or "nowhere",
                "AudioSync plays on": " and ".join(sorted(plays.get(app.pid, ()))) or "nothing",
            }
            self.looks.append((before, at, seen))
            before = at
            for what, value in seen.items():
                self.note(what, value, at)
            if once:
                return

    def tell(self, text):
        """What the app's log says up to the one look, in place of the looks not taken."""
        look, at = self.looks.pop(), self.began
        seen = {"own sound": SILENT + " by the log", "AudioSync plays on": SPEAKER}
        told = [(at, at, dict(seen))]
        for then, line in logged(text):
            if then < self.began or then > look[0]:
                continue
            if re.match(r'output "speakers" \(speakers\) started: ', line):
                seen["AudioSync plays on"] = SPEAKER
            elif re.match(r'output "speakers" \(speakers\) stopped', line):
                seen["AudioSync plays on"] = "nothing"
            elif line.startswith("default output: moved to the silent endpoint"):
                seen["own sound"] = SILENT + " by the log"
            elif re.match(r"default output: Console (cleared|restored|couldn't be)", line):
                seen["own sound"] = "a real output by the log"
                # The app says so only once its wait of 2 s is over.
                then = max(at, then - 2) if "couldn't be" in line else then
            else:
                continue
            told.append((at, then, dict(seen)))
            at = then
        self.looks = [*told, (at, *look[1:])]
        real = [event for event in self.events if event[1] in ("default", "configured")]
        self.events, self.last = [], {what: value for _, what, value in real}
        for _, then, said in self.looks:
            for what, value in said.items():
                self.note(what, value, then)
        self.events += real

    def end(self):
        self.stop = True
        self.ended = time.time()
        self.said.terminate()
        for thread in self.threads:
            thread.join()
        times = [self.began, *(at for _, at, _ in self.looks), self.ended]
        self.longest_gap = max(b - a for a, b in zip(times, times[1:]))
        if self.longest_gap > 2 and MODE != "quiet":
            self.broke.append(f"{self.longest_gap:.1f} s without a look")
        return sorted(self.events, key=lambda event: event[0])

    def disagreements(self):
        """Looks whose default or configured one the monitor hadn't said by then."""
        found = {}
        for before, at, seen in self.looks:
            for what in ("default", "configured"):
                told = [(t, v) for t, w, v in self.events if w == what and t <= at]
                known = [v for t, v in told if t >= before - 0.05] + [v for t, v in told if t < before - 0.05][-1:]
                if told and what + " seen" in seen and seen[what + " seen"] not in known:
                    found.setdefault((what, f"monitor {known[0]}, look {seen[what + ' seen']}"), []).append(at)
        return found

    def longest_nothing(self, since):
        """How long AudioSync played on nothing at a stretch after `since`, and in how many looks."""
        before = [seen["AudioSync plays on"] for _, at, seen in self.looks if at < since][-1:]
        longest, looks = (0.0, 0), 0
        start = since if before == ["nothing"] else None
        for at, seen in [(at, seen) for _, at, seen in self.looks if at >= since] + [(self.ended, None)]:
            nothing = seen and seen["AudioSync plays on"] == "nothing"
            if start is not None and not nothing:
                longest, start, looks = max(longest, (at - start, looks)), None, 0
            elif nothing:
                start, looks = start or at, looks + 1
        return longest

    def off_silent(self, since, to):
        """The ms between `since` and `to` the computer's own sound was on a real output."""
        total = 0.0
        ends = [at for _, at, _ in self.looks[1:]] + [self.ended]
        for (_, at, seen), end in zip(self.looks, ends):
            if seen["own sound"] != "nowhere" and not seen["own sound"].startswith(SILENT):
                total += max(0.0, min(end, to) - max(at, since))
        return round(1000 * total)


class Remote:
    """AudioSync's web remote, which has no Stop: it can only switch a speaker off."""

    def __init__(self, text):
        self.at, self.cookie = f"http://127.0.0.1:{PORT}", None
        self.send("/api/pair", {"code": re.findall(r"remote: pairing code (\d{6}) ", text)[-1]})

    def send(self, path, body=None):
        headers = {"Origin": self.at, "Content-Type": "application/json"}
        if self.cookie:
            headers["Cookie"] = self.cookie
        data = None if body is None else json.dumps(body).encode()
        with urllib.request.urlopen(urllib.request.Request(self.at + path, data, headers), timeout=10) as answer:
            if answer.headers.get("Set-Cookie"):
                self.cookie = answer.headers["Set-Cookie"].split(";")[0]
            return json.loads(answer.read() or b"{}")

    def switch_off(self, name):
        speaker = next(s for s in self.send("/api/state")["speakers"] if s["name"] == name)
        self.send("/api/speakers/" + urllib.request.quote(speaker["id"], safe=""), {"on": False})


def stop(binders):
    while binders:
        binder = binders.pop()
        os.killpg(binder.pid, signal.SIGKILL)
        binder.wait()


def after(player, seconds):
    """Each change in the `seconds` after the ending, the last one being what is left."""
    start, seen = time.monotonic(), []
    while not seen or time.monotonic() - start < seconds:
        now = view(player)
        now = {k: now[k] for k in ("configured", "default", "volume", "own sound in")}
        if not seen or seen[-1][1] != now:
            seen.append((round(1000 * (time.monotonic() - start)), now))
        time.sleep(0.05)
    return seen


def row(version, scene, ending, out):
    work = tempfile.mkdtemp(prefix="row-")
    for name in ("RUNTIME_DIR", "STATE_HOME", "CONFIG_HOME", "DATA_HOME", "CACHE_HOME"):
        os.environ["XDG_" + name] = f"{work}/{name}"
        os.mkdir(f"{work}/{name}", 0o700)
    os.environ["HOME"] = work
    state = f"{work}/STATE_HOME"
    said = {"unmet": [], "stopped": [], "gone ms": [], "events": [], "state before": sorted(os.listdir(state))}
    debug = lambda: next(os.path.join(f, n) for f, _, names in os.walk(state) for n in names if n.endswith("debug.log"))
    log = open(out + ".daemons.txt", "w")
    started, binders = [], []

    def start(*command, wait=0.0, to=log):
        started.append(subprocess.Popen(command, stdout=to, stderr=to))
        time.sleep(wait)
        return started[-1]

    def plug(name):
        """How long the command took."""
        rank = 1100 if name == SPEAKER else 1000
        began = time.time()
        run("pw-cli", "create-node", "adapter",
            f"{{ factory.name=support.null-audio-sink node.name={name} node.description={name} "
            f"media.class=Audio/Sink device.bus=usb priority.session={rank} object.linger=true audio.position=[FL FR] }}")
        return time.time() - began

    def level(name):
        if not until(lambda: name in graph()[0], 5):
            said["unmet"].append(f"{name} was never plugged in")
            return None
        number = str(graph()[0][name]["id"])
        run("wpctl", "set-volume", number, str(LEVELS[name]))
        return number

    def launched(to):
        """AudioSync, which starts streaming to the speaker by itself."""
        with open(f"{work}/DATA_HOME/audiosync/settings.json", "w") as f:
            speaker = {"enabled": True, "volume": 70, "delay_ms": 0}
            json.dump({"version": 3, "outputs": {SPEAKER: speaker}, "auto_connect": ["lc:" + SPEAKER],
                       "remote": {"on": True, "port": PORT}}, f)
        return start(os.environ["AS_BIN_" + version.replace(".", "_")], to=open(out + to, "w"))

    def picked_again(app):
        """He picks the speaker in the system's sound settings; then a launch that streams, and a quit."""
        if app.poll() is None:
            app.send_signal(signal.SIGTERM)
            app.wait(20)
        run("wpctl", "set-default", str(graph()[0][SPEAKER]["id"]))
        time.sleep(1)
        picked = {"picked": view(player)}
        app = launched(".again.app.txt")
        if not until(lambda: SPEAKER in graph()[2].get(app.pid, ()), 40):
            said["unmet"].append(f"after the pick AudioSync never played to {SPEAKER}")
            return picked
        time.sleep(4)
        picked["streams"] = view(player)
        app.send_signal(signal.SIGTERM)
        picked["stopped"] = after(player, 5)[-1][1]
        return picked

    watch = None
    try:
        start("pipewire")
        until(lambda: '"PipeWire:Interface:Core"' in run("pw-dump"), 5)
        start("wireplumber", wait=2)
        start("pipewire-pulse")
        until(lambda: os.path.exists(f"{work}/RUNTIME_DIR/pulse/native"), 5)
        takes = []
        for name in PLUGGED:
            takes.append(plug(name))
            time.sleep(0.5)
            level(name)
        time.sleep(1)
        player = start("pw-play", "--latency", "1024", os.environ["AS_SOUND"], wait=2)
        before = said["before"] = view(player)
        if before["configured"] or before["default"] != SPEAKER or before["own sound in"] != [before["default"]]:
            said["unmet"].append(f"at first: {before}")
            return said
        os.mkdir(f"{work}/DATA_HOME/audiosync")
        app = launched(".app.txt")
        if not until(lambda: SPEAKER in graph()[2].get(app.pid, ()), 40):
            said["unmet"].append(f"AudioSync never played to {SPEAKER}")
            return said
        time.sleep(4)
        during = view(player)
        if (during["default"], during["configured"]) != (SILENT, SILENT):
            said["unmet"].append(f"while it streams: {during}")
        number = str(graph()[0][SPEAKER]["id"])
        watch = Watch(player, app)
        time.sleep(1)
        lefts = []
        if MODE == "storm":
            open(f"{work}/binds", "w").close()
            loop = f"while :; do pw-metadata 0 > /dev/null 2>&1; echo >> {work}/binds; done"
            binders += [subprocess.Popen(["sh", "-c", loop], start_new_session=True) for _ in range(BINDERS)]
        for turn in range(SCENES[scene]):
            if turn:
                time.sleep(max(0.0, back + 0.1 - time.time()))
            run("pw-cli", "destroy", number)
            left = time.time()
            lefts.append(left)
            time.sleep(max(0.0, left + 0.1 - min(takes) - time.time()))
            plug(SPEAKER)
            back = time.time()
            said["gone ms"].append(round(1000 * (back - left)))
            if MODE != "quiet":
                number = level(SPEAKER)
        time.sleep(max(0.0, back + 2 - time.time()))
        longer = watch.last.get("AudioSync plays on") == "nothing"
        if binders:
            stop(binders)
            said["binds"] = len(open(f"{work}/binds").readlines())
        time.sleep(max(0.0, back + (10 if MODE == "storm" else 5) - time.time()))
        if MODE == "quiet":
            watch.look(player, app, once=True)
            watch.tell(open(debug(), errors="replace").read())
            level(SPEAKER)
        else:
            longer |= watch.last.get("default seen") != SILENT or not watch.last.get("own sound", "").startswith(SILENT)
            if longer and not watch.broke:
                time.sleep(max(0.0, back + 20 - time.time()))
        events, begin = watch.end(), lefts[0]
        ended = time.time()
        if ending == "quit":
            app.send_signal(signal.SIGTERM)
        else:
            try:
                Remote(open(debug(), errors="replace").read()).switch_off(SPEAKER)
            except Exception as error:
                said["unmet"].append(f"the speaker couldn't be switched off: {error!r}")
        said["after"] = after(player, 5)
        if ending == "quit":
            said["app ended with"] = app.poll()
        text = open(debug(), errors="replace").read()
        events += [(at, "the app", line) for at, line in logged(text) if line.startswith(("default output: ", "event: output "))]
        events.append((ended, "THE ENDING", ending))
        events.sort(key=lambda event: event[0])
        ms = lambda at: round(1000 * (at - begin))
        said["events"] = [[ms(at), what, value] for at, what, value in events if at >= begin - 0.05 or what == "the app"]
        said["back ms"], said["watched to ms"] = ms(back), ms(watch.ended)
        said["looks"], said["longest gap ms"] = len(watch.looks), round(1000 * watch.longest_gap)
        said["stopped"] = watch.broke
        said["differ"] = [f"{what}: {how}, in {len(at)} looks from {ms(at[0])} to {ms(at[-1])} ms"
                          for (what, how), at in watch.disagreements().items()]
        nothing, looks = watch.longest_nothing(back)
        said["nothing"] = [round(1000 * nothing), looks]
        said["off silent"] = [watch.off_silent(left, to) for left, to in zip(lefts, [*lefts[1:], watch.ended])]
        if ending != "quit" and not re.search(r"the user switched .*speakers.* off", text):
            said["unmet"].append("the app never took the switch off")
        if "panicked" in text or app.poll() not in ((None, 128 + signal.SIGTERM) if ending == "quit" else (None,)):
            said["unmet"].append(f"AudioSync broke, it ended with {app.poll()}")
        if not {"default", "configured"} <= set(watch.last):
            said["stopped"].append("the monitor never said the default")
        said["levels"] = {name: volume(sink) for name, sink in graph()[0].items()}
        if MODE == "storm" and elsewhere(said) and not said["unmet"]:
            shutil.copy(debug(), out + ".debug.log")
            said["again"] = picked_again(app)
    finally:
        stop(binders)
        if watch and not watch.stop:
            watch.end()
        try:
            shutil.copy(debug(), out + (".again.debug.log" if "again" in said else ".debug.log"))
        except StopIteration:
            pass
        for process in reversed(started):
            if process.poll() is not None:
                continue
            process.send_signal(signal.SIGTERM)
            try:
                process.wait(5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
    return said


def marks(said):
    """What is wrong with the row."""
    left = said["after"][-1][1]
    found = []
    if left["configured"] is not None:
        found.append(f"PINNED on {left['configured']}")
    if said["nothing"][0] > 2000:
        found.append(f"PLAYS ON NOTHING for {said['nothing'][0]} ms after the return, in {said['nothing'][1]} looks")
    return found


def elsewhere(said):
    """Whether the computer's sound ends up on another output or volume than before."""
    left, was = said["after"][-1][1], said["before"]
    return any(left[k] != was[k] for k in ("default", "volume", "own sound in"))


def shown(state):
    return (f"configured {state['configured']}, default {state['default']}, own sound on "
            f"{' and '.join(state['own sound in']) or 'nothing'}, volume {state['volume']}")


def main(scene, part, plays, out):
    expected = EXPECTED[MODE or scene]
    print(f"EXPECTED, written before the run, gone {scene}: {expected}\n")
    broken, rows = [], {version: [] for version in VERSIONS}
    for play in range(1, plays + 1):
        ending = ENDINGS[play % 2]
        for version in rows:
            name = f"gone {scene}, {version}, then {ending}, part {part} #{play}"
            base = f"{out}/{version}_{play}_{ending.replace(' ', '-')}"
            try:
                done = subprocess.run(
                    ["dbus-run-session", "--", sys.executable, __file__, "row", version, scene, ending, base],
                    capture_output=True, text=True, timeout=240)
            except subprocess.TimeoutExpired:
                done = None
            try:
                said = json.load(open(base + ".json"))
            except (OSError, ValueError):
                said = {"unmet": [f"the row broke: {done.stderr[-2500:] if done else 'no end in 240 s'}"]}
            unread = [text for text in [*said["unmet"], *said.get("stopped", [])] if "pw-dump, " in text]
            if MODE == "storm" and unread:
                print(f"UNREAD {name}, the job stops here:\n{unread[0]}", flush=True)
                return False
            print(f"\nROW {name}")
            for at, what, value in said.get("events", []):
                if at >= -50:
                    print(f"  {at:6} ms  {what}: {value}")
            if said["unmet"] or said["state before"] or "after" not in said:
                broken.append(f"{name}: {said['unmet'] or said.get('state before') or 'no ending'}")
                print("BROKEN " + broken[-1], flush=True)
                continue
            print(f"  gone {said['gone ms']} ms, back at {said['back ms']}, watched to {said['watched to ms']}; "
                  f"{said['looks']} looks, longest gap {said['longest gap ms']} ms")
            for differ in said["differ"]:
                print(f"  THE MONITOR AND THE LOOKS DIFFER, {differ}")
            if "binds" in said:
                print(f"  {said['binds']} binds by the storm")
            print(f"  own sound off the silent output, per drop: {said['off silent']} ms; "
                  f"AudioSync on nothing after the return at most {said['nothing'][0]} ms, in {said['nothing'][1]} looks")
            print(f"  before AudioSync: {shown(said['before'])}")
            for at, state in said["after"]:
                print(f"  {at:6} ms after {ending}: {shown(state)}")
            for when, state in said.get("again", {}).items():
                print(f"  he picks {SPEAKER} again, {when}: {shown(state)}")
            wrong = marks(said)
            if ending == "quit":
                print(f"  AudioSync had ended by then with {said['app ended with']}")
            print(f"  {'; '.join(wrong) or 'nothing pinned'}; {'ELSEWHERE than before' if elsewhere(said) else 'plays where it played before'}")
            if said["stopped"]:
                broken.append(f"{name}: WATCHER STOPPED, not counted: {said['stopped']}")
                print("BROKEN " + broken[-1], flush=True)
            else:
                rows[version].append((ending, said))
            if version == "ours" and (wrong or said["differ"] or said["stopped"]):
                print("  AudioSync's whole log of this row:")
                print("".join("    | " + line for line in open(base + ".debug.log", errors="replace")), flush=True)
        if not any(rows.values()):
            print("no row of the first play is of use: the job stops here")
            return False
    print(f"\nEXPECTED {expected}")
    for ending in ENDINGS:
        for version, all_rows in rows.items():
            found = [said for way, said in all_rows if way == ending]
            pinned = [said["after"][-1][1]["configured"] for said in found]
            pinned = [name for name in pinned if name]
            off = [sum(said["off silent"]) for said in found]
            print(f"TABLE gone {scene}, then {ending}, {version}: {len(found)} rows; PINNED {len(pinned)} {sorted(set(pinned))}; "
                  f"left on the desk {sum(said['after'][-1][1]['default'] == 'desk' for said in found)}; "
                  f"elsewhere than before {sum(map(elsewhere, found))}; on nothing for more than 2 s {sum(said['nothing'][0] > 2000 for said in found)}, "
                  f"longest {max((said['nothing'][0] for said in found), default=0)} ms; own sound off the silent output in {sum(ms > 0 for ms in off)} rows, "
                  f"longest {max(off, default=0)} ms; monitor and looks differ in {sum(bool(said['differ']) for said in found)}; "
                  f"watched on to 20 s {sum(said['watched to ms'] - said['back ms'] > 15000 for said in found)}")
    for version, all_rows in rows.items():
        print(f"OWN SOUND ms per row, gone {scene}, {version}: {[sum(said['off silent']) for _, said in all_rows]}")
    last = []
    for ending in ENDINGS:
        stay = {version: [said["after"][-1][1]["configured"] for way, said in all_rows if way == ending]
                for version, all_rows in rows.items()}
        stay = {version: [name for name in names if name] for version, names in stay.items()}
        last.append(f"gone {scene}, then {ending}: " + ", ".join(
            f"{version} {len(names)} {sorted(set(names))}" for version, names in stay.items()))
    print("\n".join("BROKEN " + b for b in broken) or "no row broke; drops_judge.py judges all parts together")
    print("PINNED " + "; ".join(last), flush=True)
    return not broken


if __name__ == "__main__":
    if sys.argv[1] == "row":
        said = row(*sys.argv[2:6])
        json.dump(said, open(sys.argv[5] + ".json", "w"), indent=1)
    else:
        sys.exit(not main(sys.argv[2], int(sys.argv[3]), int(sys.argv[4]), sys.argv[5]))
