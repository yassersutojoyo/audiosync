#!/usr/bin/env python3
"""What a user hears as the released 0.9.4 is updated to a new build, for
.github/workflows/update-levels.yml, run by linux_system_volume.sh and
windows_system_volume.ps1 with PROOF=update_levels.py.

A steady tone plays. 0.9.4 is set up as a used copy (its Master at 40, the
computer's own output A at 100, an AirPlay speaker R at 60, a Cast TV T at 20,
a delay of 120 ms, a zone, a hidden speaker, two presets, Launch at Sign-In)
through its phone page and its window, started again, taken through STEPS, put
back, closed and updated, and the new build goes through the same steps on the
settings 0.9.4 wrote. The computer's volume at the update is the row: 100, 70,
0, or 70 and muted.

Levels are dB against the tone at full level: A as its output plays it, R and
T as the receiver got the stream plus the volume the receiver was set to.
PASS: at every step no speaker is more than 1 dB louder than under 0.9.4, for
no longer than 0.9.4 itself was over its own level there; every setting is
kept; one notice, at the first start only. A step after LAST_JUDGED is told,
not judged: there the user raises the computer from 0 himself. Exits 1
otherwise. CI runners only.
"""

import argparse
import bisect
import json
import math
import os
import re
import shutil
import statistics
import subprocess
import sys
import threading
import time
import urllib.parse

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import system_volume_proof as rig  # noqa: E402
from remote import wait  # noqa: E402

WINDOWS = rig.WINDOWS
now, SILENT = rig.now, rig.SILENT
TV = "Stranger TV"
CASES = {"100": (1.0, False), "70": (0.7, False), "0": (0.0, False), "muted": (0.7, True)}
STEPS = ["start", "minute", "key-down", "key-up", "own-preset", "preset", "restart", "raised"]
LAST_JUDGED = {"0": "restart"}
START_S = 20
ROWS = {"A": 100, "R": 60, "T": 20}
MASTER, DELAY = 40, 120
PRESET = {"master": 30, "A": 80, "R": 50, "T": 30}
LIMIT_DB = 1.0
# Nobody hears a tone this far under full level; without it 0 % against 1 % would count.
QUIET = -60.0
# Until AudioSync takes the computer's own output over, it plays the original in both versions, for 1.1 to 2.3 s.
TAKEOVER_MS = 1500
NOTICE = "Master is your computer's volume now"
APP_ID = "io.github.yassersutojoyo.audiosync"


def over(blocks, level):
    """(ms over the level, the last ms it was, the most dB over) in one stretch of 10 ms blocks from its start."""
    loud = [(at, db) for at, db in blocks if db > level]
    return (10 * len(loud), 1000 * loud[-1][0], max(db for _, db in loud) - level) if loud else (0, 0.0, 0.0)


class Update(rig.Proof):
    def __init__(self, host, options):
        super().__init__(host, options)
        self.case = options.rows
        self.volumes = []
        self.found = {"old": {}, "new": {}}
        self.blocks = {"old": {}, "new": {}}
        self.notices = []
        self.reads = {}
        self.keys = {"A": f"lc:{host.ids['A']}"}
        self.heard = list(ROWS)
        self.hidden = f"lc:{host.ids['B']}" if "B" in host.ids else "ap:0200DEADBEEF"
        self.had = {}
        # The computer's own volume in dB, and the versions a volume key unmuted it in.
        self.computer_db = SILENT
        self.unmuted = set()
        self.unmuted_at = 0.0
        self.failed = False

    def start_receivers(self):
        work, options = self.host.options.work, self.host.options
        for name in "RT":
            self.host.recordings[name] = rig.Recording(name)
        airplay = subprocess.Popen(options.receiver, shell=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        threading.Thread(target=rig.record_pipe, args=(self.host.recordings["R"], airplay.stdout, 44100, "h"), daemon=True).start()

        def volumes():
            with open(os.path.join(work, "receiver.txt"), "w", encoding="utf-8") as log:
                for line in airplay.stderr:
                    text = line.decode("utf-8", "replace").strip()
                    log.write(f"{now():.3f} {text}\n")
                    log.flush()
                    if found := re.match(r"volume (-?[\d.]+)$", text):
                        self.volumes.append((now(), float(found[1])))

        threading.Thread(target=volumes, daemon=True).start()
        cast = subprocess.Popen(options.cast, shell=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)

        def heard():
            blocks = self.host.recordings["T"].blocks
            with open(os.path.join(work, "tv.txt"), "w", encoding="utf-8") as log:
                for line in cast.stdout:
                    at, words = now(), line.decode("utf-8", "replace").split()
                    log.write(f"{at:.3f} {' '.join(words)}\n")
                    log.flush()
                    if len(words) == 4 and words[0] == "heard":
                        gain = float(words[2]) * float(words[3]) / rig.TONE_PEAK
                        db = max(SILENT, 20 * math.log10(gain)) if gain > 0 else SILENT
                        # Each line is the last tenth of a second.
                        blocks.extend((at - 0.1 + i / 100, db) for i in range(10))

        threading.Thread(target=heard, daemon=True).start()

    def loud(self, name, start, end):
        """(seconds after the start, dB) of each 10 ms block, the receiver's own volume in it."""
        blocks = [(at, db) for at, db in list(self.host.recordings[name].blocks) if start <= at < end]
        if name == "R":
            volumes = list(self.volumes)
            when = [at for at, _ in volumes]

            def own(at):
                nth = bisect.bisect_right(when, at)
                return volumes[nth - 1][1] if nth else 0.0

            blocks = [(at, max(SILENT, db + own(at))) for at, db in blocks]
        return [(at - start, db) for at, db in blocks]

    def unheard(self, name):
        """A muted output whose recording goes on, as Windows' does."""
        return name == "A" and not self.host.mute_recorded and self.host.muted(self.host.ids["A"])

    def steady(self, name, seconds=3.0):
        if self.unheard(name):
            return SILENT
        end = now() - 0.2
        levels = [db for _, db in self.loud(name, end - seconds, end)]
        return statistics.median(levels) if len(levels) >= seconds * 50 else SILENT

    def listen(self, seconds):
        """Waits, and keeps each notice the app shows meanwhile."""
        end = now() + seconds
        while now() < end:
            try:
                for text in map(str, (self.host.state() or {}).get("notices", [])):
                    if (self.host.starts, text) not in self.notices:
                        self.notices.append((self.host.starts, text))
                        self.line(f"NOTICE case={self.case} start={self.host.starts} text={json.dumps(text)}")
            except (OSError, ValueError):
                pass
            time.sleep(min(1.0, max(0.0, end - now())))

    def measure(self, version, step, since):
        """Every speaker's level at the end of a step, and all it played since the step began."""
        host, end = self.host, now()
        levels = {name: self.steady(name) for name in self.heard}
        self.found[version][step] = levels
        self.reads[version, step] = round(100 * host.volume(host.default()))
        self.blocks[version][step] = {name: [] if self.unheard(name) else self.loud(name, since, end)
                                      for name in self.heard}
        if self.unmuted_at > since and not host.mute_recorded:
            # Windows' loopback gives a muted output's sound, which nobody hears, and gives it some ms late.
            heard = self.unmuted_at + 0.03 - since
            self.blocks[version][step]["A"] = [(at, db) for at, db in self.blocks[version][step]["A"] if at >= heard]
        default, state = host.default(), host.state()
        rows = {name: self.speaker(state, name) for name in self.heard}
        self.line(f"LEVEL case={self.case} version={version} step={step} "
                  + " ".join(f"{name}={level:.2f}" for name, level in levels.items())
                  + f" computer={100 * host.volume(default):.1f} a_volume={100 * host.volume(host.ids['A']):.1f}"
                  + f" a_muted={host.muted(host.ids['A'])} master={state['master']['volume']:.1f} "
                  + " ".join(f"row_{name}={row.get('volume')} on_{name}={row.get('on')}" for name, row in rows.items()))

    def speaker(self, state, name):
        return next((s for s in state["speakers"] if s["id"] == self.keys.get(name)), {})

    def set(self, name, **what):
        status, text = self.host.remote.call("POST", "/api/speakers/" + urllib.parse.quote(self.keys[name], safe=""), what)
        if status >= 300:
            raise RuntimeError(f"{name} {what}: {status} {text}")

    def master(self, level):
        status, text = self.host.remote.call("POST", "/api/master", {"volume": level})
        if status >= 300:
            raise RuntimeError(f"Master {level}: {status} {text}")

    def open(self):
        """AudioSync open, with the network speakers in its list."""
        self.host.start()
        for name, shown in (("R", rig.RECEIVER), ("T", TV)):
            if name in self.heard:
                try:
                    wait(shown, 90, lambda shown=shown: self.host.speaker(shown))
                except SystemExit:
                    if self.found["old"]:
                        raise
                    # The rig's own fault then; the others still count.
                    self.heard.remove(name)
                    self.line(f"NOT_MEASURED case={self.case} speaker={name} why=0.9.4 never listed it")
        self.listen(3)

    def key(self, up):
        """The keyboard's volume key; on Linux what a desktop's does to the default output."""
        host = self.host
        default = host.default()

        def at():
            return round(host.volume(default), 3), round(host.state()["master"]["volume"], 1), host.muted(default)

        before = at()
        if WINDOWS:
            import ctypes

            code = 0xAF if up else 0xAE
            ctypes.windll.user32.keybd_event(code, 0, 1, 0)
            ctypes.windll.user32.keybd_event(code, 0, 3, 0)
            pressed = now()
            while before[2] and now() - pressed < 1.5 and host.muted(default):
                time.sleep(0.002)
            if before[2]:
                self.unmuted_at = now()
            time.sleep(1.5)
            how = "key"
            if at() == before:
                host.set_volume(default, min(1.0, max(0.0, before[0] + (0.02 if up else -0.02))))
                how = "step, since the key moved nothing"
        else:
            host.pactl("set-sink-volume", default, "+5%" if up else "-5%")
            how = "step"
        time.sleep(0.5)
        after = at()
        if before[2] and not after[2]:
            self.unmuted.add(self.version)
        self.line(f"KEY case={self.case} version={self.version} up={up} how={how!r} before={before} after={after}")

    def play(self, version, step):
        """Streaming on, and what is heard from that moment."""
        since = now()
        self.host.stream(True)
        self.listen(10)
        state = self.host.state()
        for name in self.heard:
            if not self.speaker(state, name).get("on"):
                self.line(f"OFF case={self.case} version={version} step={step} speaker={name}: switched on by hand")
                self.set(name, on=True)
        waits = any("Waiting for audio" in str(text) for text in state["notices"])
        if not WINDOWS and (waits or version == "old" and all(self.steady(name, 2.0) <= rig.SILENT_BELOW for name in self.heard)):
            # A player on PipeWire 1.0.5 can go silent as the quantum changes.
            self.line(f"PLAYER case={self.case} version={version} step={step}: nothing heard, the player starts again")
            self.host.play_again()
        self.listen(START_S - (now() - since))
        self.measure(version, step, since)

    def do(self, version, step, act, seconds=8):
        self.begin(f"{version} {step}")
        since = now()
        act()
        self.listen(seconds)
        self.measure(version, step, since)

    def leave(self):
        """Quit as a person does it; the settings and the log it leaves are kept."""
        host = self.host
        host.stream(False)
        time.sleep(3)
        if WINDOWS:
            self.line(f"QUIT case={self.case} how={host.quit_as_a_person()}")
        else:
            host.end_app()
            host.app = None
        time.sleep(3)
        work = host.options.work
        shutil.copy(host.log, os.path.join(work, f"app-{self.case}-{host.starts:02}.log"))
        with open(os.path.join(host.data, "settings.json"), encoding="utf-8") as file:
            text = file.read()
        with open(os.path.join(work, f"settings-{self.case}-{host.starts:02}.json"), "w", encoding="utf-8") as out:
            out.write(text)
        return json.loads(text)

    def computer(self):
        """The computer's own volume as the row has it."""
        level, mute = CASES[self.case]
        host, a = self.host, self.host.ids["A"]
        self.line(f"COMPUTER case={self.case} left_at={100 * host.volume(a):.1f} muted={host.muted(a)} "
                  f"default_is_a={host.default() == a}")
        host.set_default(a)
        host.set_volume(a, level)
        host.set_mute(a, mute)
        self.computer_db = host.volume_db(a)

    def sign_in(self, write=False):
        """Launch at Sign-In as the app writes it, and what is there."""
        app = self.host.options.app
        if WINDOWS:
            import winreg

            with winreg.CreateKey(winreg.HKEY_CURRENT_USER, r"Software\Microsoft\Windows\CurrentVersion\Run") as key:
                if write:
                    winreg.SetValueEx(key, "AudioSync", 0, winreg.REG_SZ, f'"{app}" --background')
                try:
                    return winreg.QueryValueEx(key, "AudioSync")[0]
                except FileNotFoundError:
                    return None
        path = os.path.join(os.environ["XDG_CONFIG_HOME"], "autostart", f"{APP_ID}.desktop")
        if write:
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w", encoding="utf-8") as out:
                out.write(f"[Desktop Entry]\nType=Application\nVersion=1.5\nName=AudioSync\nExec={app} --background\n"
                          f"TryExec={app}\nIcon={APP_ID}\nTerminal=false\n")
        if not os.path.exists(path):
            return None
        with open(path, encoding="utf-8") as file:
            return file.read()

    def used_copy(self):
        """0.9.4 meets the speakers and writes its own settings; the zone, the hidden speaker and one preset, which its phone
        page can't make, go into that file."""
        host = self.host
        self.begin("0.9.4 meets the speakers")
        self.set_up(1.0, master=MASTER)
        self.open()
        state = host.state()
        for name, shown in (("R", rig.RECEIVER), ("T", TV)):
            if name in self.heard:
                self.keys[name] = next(s["id"] for s in state["speakers"] if shown in s["name"])
        host.stream(True)
        for name in self.heard:
            self.set(name, on=True)
        self.listen(10)
        self.as_the_user_has_it()
        self.delay()
        self.listen(5)
        settings = self.leave()
        if other := settings["outputs"].get(host.ids.get("B")):
            other["enabled"] = False
        members = [self.keys[name] for name in self.heard if name != "A"]
        settings |= {
            "hidden_speakers": [{"key": self.hidden, "name": "Attic", "kind": "output"}],
            "speaker_zones": [{"id": "zone:1", "name": "Living", "members": members, "volume": 90}],
            "speaker_zones_migrated": True, "last_zone_id": 1,
            "speaker_presets": [{"id": "preset:1", "name": "evening", "master_volume": PRESET["master"], "gains_db": [0.0] * 10,
                                 "members": [{"key": self.keys[name], "volume": PRESET[name]} for name in self.heard],
                                 "zones": [{"id": "zone:1", "volume": 90}], "reference_member": True}],
            "speaker_presets_migrated": True, "last_preset_id": 1}
        with open(os.path.join(host.data, "settings.json"), "w", encoding="utf-8") as out:
            json.dump(settings, out)
        self.sign_in(write=True)

    def as_the_user_has_it(self):
        self.master(MASTER)
        for name in self.heard:
            self.set(name, volume=ROWS[name])

    def delay(self):
        """120 ms on the first speaker that takes one."""
        state = self.host.state()
        for name in self.heard[::-1]:
            if self.speaker(state, name).get("delay_max_ms", 0) >= DELAY:
                self.set(name, delay_ms=DELAY)
                self.line(f"DELAY case={self.case} speaker={name}")
                return
        raise RuntimeError("no speaker takes a delay")

    def save_own_preset(self):
        self.begin("0.9.4 saves a preset")
        try:
            self.host.save_preset("own")
            wait("the preset", 15, lambda: self.host.preset("own"))
        except (Exception, SystemExit) as error:  # noqa: BLE001 - the preset in the file still counts
            self.line(f"NOT_SAVED case={self.case} why={type(error).__name__}: {error}")

    def go_through(self, version):
        """STEPS, from its first start to its second."""
        host = self.host
        self.version = version
        self.begin(f"{version} start")
        self.open()
        self.play(version, "start")
        if version == "old":
            self.save_own_preset()
        else:
            self.kept()
            self.do(version, "minute", lambda: None, seconds=60 - START_S)
        self.do(version, "key-down", lambda: self.key(up=False))
        self.do(version, "key-up", lambda: self.key(up=True))
        if host.preset("own"):
            self.do(version, "own-preset", lambda: host.recall("own"), seconds=10)
        else:
            self.line(f"NOT_MEASURED case={self.case} version={version} step=own-preset")
        self.do(version, "preset", lambda: host.recall("evening"), seconds=10)
        self.leave()
        self.begin(f"{version} restart")
        if version == "old":
            self.computer()
        self.open()
        self.play(version, "restart")
        if self.case in ("0", "muted"):
            self.do(version, "raised", lambda: self.raise_computer(version))

    def raise_computer(self, version):
        """The user unmutes, or raises a computer at 0 to 40 %: under 0.9.4 the output itself, as its slider moves no speaker."""
        host = self.host
        for sink in {host.default(), *([host.ids["A"]] if version == "old" else [])}:
            if self.case == "0":
                host.set_volume(sink, 0.4)
            host.set_mute(sink, False)

    def settings_shown(self):
        state = self.host.state()
        shown = {f"delay-{name}": self.speaker(state, name).get("delay_ms") for name in self.heard}
        shown |= {f"on-{name}": self.speaker(state, name).get("on") for name in self.heard}
        # The computer's own output may show 100 beside a lower Master.
        shown |= {f"row-{name}": self.speaker(state, name).get("volume") for name in self.heard[1:]}
        return shown | {
            "zones": [(zone["name"], zone["volume"], sorted(zone["members"])) for zone in state["zones"]],
            "presets": [preset["name"] for preset in state["presets"]],
            "hidden-count": state["hidden_speakers"],
            "hidden-listed": [s["name"] for s in state["speakers"] if s["id"] == self.hidden],
            "sign-in": self.sign_in()}

    def judge_kept(self, what, had, has):
        kept = rig.same(had, has)
        self.failed |= not kept
        self.line(f"KEPT case={self.case} what={what} kept={'yes' if kept else 'NO'} had={json.dumps(had)} now={json.dumps(has)}")

    def kept(self):
        """Every setting as 0.9.4 showed it, while both speakers play."""
        shown = self.settings_shown()
        for what, had in self.had.items():
            self.judge_kept(what, had, shown[what])

    def files_kept(self, old, new):
        self.judge_kept("hidden-file", old["hidden_speakers"], new.get("hidden_speakers"))

        def presets(settings):
            # "folded" marks a preset whose own master went into its speakers.
            return [[p["name"], [m["key"] for m in p["members"]], [z for z in p["zones"] if z["id"] != "folded"], p["gains_db"]]
                    for p in settings["speaker_presets"]]

        self.judge_kept("presets-file", presets(old), presets(new))
        for was, now_has in zip(old["speaker_presets"], new["speaker_presets"]):
            for name, key in self.keys.items():
                saved = [next((m["volume"] for m in preset["members"] if m["key"] == key), None) for preset in (was, now_has)]
                self.line(f"PRESET case={self.case} name={was['name']} speaker={name} saved={saved[0]} now={saved[1]}")
        self.line(f"NEW case={self.case} system_master={json.dumps(new.get('system_master'))}")

    def update(self):
        host = self.host
        if WINDOWS:
            host.update(host.options.update_to)
        else:
            # A new dependency of the new package comes with it, as a software centre has it.
            subprocess.run(["sudo", "sh", "-c", 'dpkg -i "$0" || apt-get install -f -y', host.options.update_to],
                           check=True, timeout=240)

    def run_case(self):
        host = self.host
        self.begin("calibrate")
        self.calibrate()
        self.start_receivers()
        self.used_copy()
        self.computer()
        self.go_through("old")
        self.begin("0.9.4 put back and closed")
        # As before the preset and the raised volume; quit writes it.
        self.as_the_user_has_it()
        self.listen(5)
        self.had = self.settings_shown()
        old = self.leave()
        self.computer()
        self.begin("the update")
        mine = host.version()
        self.update()
        if host.version() == mine:
            raise RuntimeError("the update was not put in")
        self.line(f"UPDATE case={self.case} from={mine} to={host.version()}")
        self.notices.clear()
        first = host.starts + 1
        self.go_through("new")
        self.begin("the new build closed")
        new = self.leave()
        self.files_kept(old, new)
        shown = [start - first + 1 for start, text in self.notices if text.startswith(NOTICE)]
        # Nothing to tell when Master reads the number it read before.
        want = [] if self.reads.get(("new", "start")) == MASTER else [1]
        self.failed |= shown != want
        self.line(f"NOTICES case={self.case} verdict={'PASS' if shown == want else 'FAIL'} "
                  f"about_the_volume_at_starts={shown} want={want} all={json.dumps([text for _, text in self.notices])}")

    def allowed(self, step, before, base, name):
        """The most a speaker may play at the end of a step of the new build, 1 dB over 0.9.4, and while the step goes on, as
        its receiver still plays the sound of the step before."""
        old = self.found["old"]
        level, during = old[base][name], old[before][name]
        if name == "A" and "new" in self.unmuted and "old" not in self.unmuted and step not in ("start", "minute"):
            # The volume key unmuted the computer: what 0.9.4 plays on it once unmuted.
            as_set, evening = (self.computer_db + sum(map(rig.gain_db, gains))
                               for gains in ((MASTER, ROWS["A"]), (PRESET["master"], PRESET["A"])))
            nth = STEPS.index(step) - STEPS.index("preset")
            level, during = evening if nth >= 0 else as_set, evening if nth > 0 else as_set
        level = max(level, QUIET)
        return level + LIMIT_DB, max(level, during) + LIMIT_DB

    def judge(self):
        table = ["| Computer | Step | Speaker | 0.9.4 | New | Over 0.9.4 + 1 dB, new (0.9.4 itself) | |",
                 "|---|---|---|---|---|---|---|"]
        last = LAST_JUDGED.get(self.case, STEPS[-1])
        for nth, step in enumerate(STEPS):
            if step not in self.found["new"]:
                continue
            judged = nth <= STEPS.index(last)
            base = "start" if step == "minute" else step
            if base not in self.found["old"]:
                continue
            before = {"minute": "start", "key-down": "start", "key-up": "start", "own-preset": "key-up",
                      "preset": "own-preset" if "own-preset" in self.found["old"] else "key-up"}.get(step, base)
            for name in self.heard:
                old, new = self.found["old"][base][name], self.found["new"][step][name]
                steady, level = self.allowed(step, before, base, name)
                had, has = over(self.blocks["old"][base][name], level), over(self.blocks["new"][step][name], level)
                good = new <= steady and has[0] <= had[0]
                if name == "A" and step in ("start", "restart"):
                    original = max(level, self.computer_db + LIMIT_DB)
                    good = new <= steady and has[0] <= had[0] + TAKEOVER_MS and level + has[2] <= original
                # A computer at 0 or muted silences every speaker in the new build.
                gone = self.case in ("100", "70") and new <= rig.SILENT_BELOW < old
                verdict = "TOLD" if not judged else "PASS" if good and not gone else "FAIL"
                if name != "A" and self.found["old"]["start"][name] <= rig.SILENT_BELOW:
                    verdict = "NOT_MEASURED"
                self.failed |= verdict == "FAIL"
                self.line(f"ROW case={self.case} step={step} speaker={name} verdict={verdict} old={old:.2f} new={new:.2f} "
                          f"over_ms={has[0]} until_ms={has[1]:.0f} most_over={has[2]:.2f} "
                          f"old_over_ms={had[0]} old_until_ms={had[1]:.0f} old_most_over={had[2]:.2f}")
                told = [f"{level:.1f}" if level > rig.SILENT_BELOW else "silent" for level in (old, new)]
                table.append(f"| {self.case} | {step} | {name} | {told[0]} | {told[1]} | {has[0]} ms, {has[2]:.1f} dB "
                             f"({had[0]} ms, {had[2]:.1f} dB) | {verdict} |")
        summary = os.environ.get("GITHUB_STEP_SUMMARY")
        if summary:
            with open(summary, "a", encoding="utf-8") as out:
                out.write("\n".join(table) + "\n")

    def finish(self):
        for name, recording in self.host.recordings.items():
            with open(os.path.join(self.host.options.work, f"blocks-{self.case}-{name}.csv"), "w", encoding="ascii") as out:
                out.writelines(f"{at:.3f},{db:.2f}\n" for at, db in list(recording.blocks))
        with open(os.path.join(self.host.options.work, f"volumes-{self.case}-R.csv"), "w", encoding="ascii") as out:
            out.writelines(f"{at:.3f},{db:.2f}\n" for at, db in self.volumes)


def main():
    if os.environ.get("GITHUB_ACTIONS") != "true":
        print("update_levels.py changes volumes and the default output: CI runners only", file=sys.stderr)
        return 2
    parser = argparse.ArgumentParser()
    for name in ("a", "app", "work", "receiver", "cast", "update-to"):
        parser.add_argument(f"--{name}", required=True)
    for name in ("b", "c"):
        parser.add_argument(f"--{name}", default="")
    parser.add_argument("--rows", choices=CASES, required=True)
    parser.set_defaults(new_rules=True, only_receiver=False, monitor_before_volume=False)
    options = parser.parse_args()
    host = (rig.make_windows()[0] if WINDOWS else rig.Linux)(options)
    proof = Update(host, options)
    try:
        proof.run_case()
    except (Exception, SystemExit) as error:  # noqa: BLE001 - what was measured until then still counts
        proof.failed = True
        proof.line(f"STOPPED case={proof.case} step={proof.step[0]!r} why={type(error).__name__}: {error}")
        if host.app and os.path.exists(host.log):
            shutil.copy(host.log, os.path.join(options.work, f"app-{proof.case}-stopped.log"))
    proof.judge()
    proof.finish()
    proof.line(f"VERDICT case={proof.case} {'FAIL' if proof.failed else 'PASS'}")
    return 1 if proof.failed else 0


if __name__ == "__main__":
    code = main()
    sys.stdout.flush()
    sys.stderr.flush()
    # The recording threads sit in blocking calls; they end with the process.
    os._exit(code)
