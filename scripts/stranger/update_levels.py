#!/usr/bin/env python3
"""What a user hears as the released 0.9.4 is updated to a new build, for
.github/workflows/update-levels.yml, run by linux_system_volume.sh and
windows_system_volume.ps1 with PROOF=update_levels.py.

A steady tone plays. 0.9.4 is set up as a used copy (its Master at 40, the
computer's own output A at 100, an AirPlay speaker R at 60, a Cast TV T at 20,
a delay of 120 ms, a zone, a hidden speaker, a name, three presets, Launch at
Sign-In) through its phone page and its window, started again, taken through
its steps, put back, closed and updated, and the new build goes through STEPS
on the settings 0.9.4 wrote. The computer's volume at the update is the row:
100, 70, 0, or 70 and muted. The presets were saved at Master 40 ("own"), 30
("evening") and 60 ("loud"). After a restart the user raises the TV of
"evening" by hand, saves that preset again and starts once more.

Levels are dB against the tone at full level: A as its output plays it, R and
T as the receiver got the stream plus the volume the receiver was set to.
PASS: no speaker is more than 1 dB louder than under 0.9.4, for no longer than
0.9.4 itself was over its own level there; the rows, the saved presets and the
levels are those of SCENES and AFTER, written from docs/ENGINE_SPEC.md before
the run; every setting is kept; one notice, at the first start only. Past
LAST_JUDGED the user has raised the computer from 0 himself, so the levels
there are told beside 0.9.4's and judged by the table alone. Exits 1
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
# The new build's steps, and what plays at each.
STEPS = {"start": "set", "minute": "set", "key-down": "set", "key-up": "set", "own-preset": "own", "raised": "own",
         "loud-preset": "loud", "preset": "evening", "restart": "evening", "own-again": "own", "loud-again": "loud",
         "preset-again": "evening", "tv-raised": "mended", "saved-again": "mended", "restart-again": "mended",
         "recalled-again": "mended"}
STARTS = ("start", "restart", "restart-again")
# Another preset is picked right before these, so the recall of the one just saved is a change.
FROM = {"saved-again": "own-again", "recalled-again": "own-again"}
LAST_JUDGED = {"0": "key-down"}
# 0.9.4's step that has the same scene.
BEFORE = {"set": "start", "own": "own-preset", "loud": "loud-preset", "evening": "preset", "mended": "preset"}
START_S = 20
# A is the default output, C a second one of the computer's own, R the AirPlay speaker, T the Cast TV.
ROWS = {"A": 100, "C": 50, "R": 60, "T": 20}
MASTER, DELAY = 40, 120
# Each preset's master, and its speakers' own volumes.
PRESETS = {"evening": {"master": 30, "A": 80, "C": 80, "R": 50, "T": 30}, "loud": {"master": 60, "A": 80, "C": 60, "R": 70, "T": 40}}
ZONE = 90
TV_RAISED = 11
LIMIT_DB = 1.0

# What the new build shows, saves and plays, by docs/ENGINE_SPEC.md: per scene and speaker the row, the speaker's own volume in
# the preset, and the dB it plays under the volume of the computer (A) or the gain of the others (C, R, T). C, R and T are in
# a zone at 90 %: R's and T's row is 0.9 of their own volume (S290, S415), C's is its own and it plays the zone's 2.75 dB under it
# (S71, S249). A's and C's dB are S70's curve, R's 0.3 a step (S289), and the fake TV's volume is linear.
SCENES = {
    # S502: the others' rows stay, and the default output's becomes 100, which it was.
    "set": {"A": (100, 100, 0.0), "C": (50, 50, -20.81), "R": (60, 66.67, -12.0), "T": (20, 22.22, -13.98)},
    # S516, saved at the Master of the update, 40: no row changes.
    "own": {"A": (100, 100, 0.0), "C": (50, 50, -20.81), "R": (60, 66.67, -12.0), "T": (20, 22.22, -13.98)},
    # S516, saved at 60, above it: no row changes and none is raised, and a recall sets no master (S252, S493), so it plays
    # 60 log10(60/40) = 10.57 dB under 0.9.4.
    "loud": {"A": (80, 80, -5.81), "C": (60, 60, -16.06), "R": (63, 70, -11.1), "T": (36, 40, -8.87)},
    # S516, saved at 30, below it: A and C times 30/40, R and T 200 log10(40/30) = 24.99 steps of the device's level down, from 45 and
    # 27. A, C and an AirPlay speaker play that 7.5 dB down, as in 0.9.4; this TV ends up 15 dB under it.
    "evening": {"A": (60, 60, -13.31), "C": (60, 60, -16.06), "R": (20, 22.24, -24.0), "T": (2, 2.24, -33.93)},
    # S251, S262: the TV's row as raised by hand and saved again, the others as they were.
    "mended": {"A": (60, 60, -13.31), "C": (60, 60, -16.06), "R": (20, 22.24, -24.0), "T": (TV_RAISED, 12.22, -19.17)},
}
# S502 step 2: Linux rounds the computer's 28 % down to a whole percent below it, 27 (0.95 dB). S516: the output's own row in a
# preset gets that back, up to 100.
ROUNDED = {"loud": (82.96, 82.96, -4.87), "evening": (62.22, 62.22, -12.37), "mended": (62.22, 62.22, -12.37)}
# The computer's volume right after the update, its dB, and the others' gain in dB. S502 steps 2 and 4: the volume gives up what
# Master 40 took, 23.88 dB, and the others keep that. S502, S506: a computer found at 0 stays there with every speaker silent, and
# no gain is kept. Muted: silent until the user unmutes (S500). A volume moved later moves all of them by its dB (S500).
AFTER = {
    False: {"100": (40, -23.88, -23.88), "70": (27, -34.12, -23.88), "0": (0, None, None), "muted": (27, -34.12, -23.88)},
    True: {"100": (20.6, -23.88, -23.88), "70": (14.4, -29.29, -23.88), "0": (0, None, None), "muted": (14.4, -29.29, -23.88)},
}
# S506: raised from 0 to 40 % by the user, the others come in at the computer's own dB there, which is S70's curve on Linux and
# the driver's on Windows.
RAISED_DB = {False: -23.88, True: -13.89}
LEVEL_DB = 0.6
# Nobody hears a tone this far under full level; without it 0 % against 1 % would count.
QUIET = -60.0
# Until AudioSync takes the computer's own output over, it plays the original in both versions, for 1.1 to 2.3 s.
TAKEOVER_MS = 1500
# Windows' loopback gives a muted output's sound, which nobody hears, and gives it some ms late: once 10 ms of it over 30 ms after
# the unmute.
UNMUTED_S = 0.1
NOTICE = "Master is your computer's volume now"
APP_ID = "io.github.yassersutojoyo.audiosync"
# A preset's entries among its zone volumes that are no zone (S516).
MARKS = ("folded", "system-volume")


def over(blocks, level):
    """(ms over the level, the last ms it was, the most dB over) in one stretch of 10 ms blocks from its start."""
    loud = [(at, db) for at, db in blocks if db > level]
    return (10 * len(loud), 1000 * loud[-1][0], max(db for _, db in loud) - level) if loud else (0, 0.0, 0.0)


def told(level):
    return f"{level:.1f}" if level > rig.SILENT_BELOW else "silent"


class Update(rig.Proof):
    def __init__(self, host, options):
        super().__init__(host, options)
        self.case = options.rows
        self.volumes = []
        self.found = {"old": {}, "new": {}}
        self.blocks = {"old": {}, "new": {}}
        self.notices = []
        self.reads = {}
        self.keys = {name: f"lc:{host.ids[name]}" for name in "AC" if name in host.ids}
        self.heard = [name for name in ROWS if name != "C" or name in host.ids]
        self.hidden = f"lc:{host.ids['B']}" if "B" in host.ids else "ap:0200DEADBEEF"
        self.had = {}
        self.left = b""
        self.shown = {}
        self.computer_at = {}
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
        a = host.ids["A"]
        self.computer_at[version, step] = (100 * host.volume(host.default()), host.volume_db(a),
                                           host.muted(a) or host.volume(host.default()) < 0.0005)
        self.blocks[version][step] = {name: [] if self.unheard(name) else self.loud(name, since, end)
                                      for name in self.heard}
        if self.unmuted_at > since and not host.mute_recorded:
            unmuted, blocks = self.unmuted_at - since, self.blocks[version][step]["A"]
            late = [(round(1000 * (at - unmuted)), round(db, 1)) for at, db in blocks if unmuted <= at < unmuted + UNMUTED_S]
            self.line(f"UNMUTED case={self.case} version={version} step={step} speaker=A not_judged_ms_and_db={late}")
            self.blocks[version][step]["A"] = [(at, db) for at, db in blocks if at >= unmuted + UNMUTED_S]
        default, state = host.default(), host.state()
        rows = {name: self.speaker(state, name) for name in self.heard}
        self.shown[version, step] = {name: row.get("volume") for name, row in rows.items()}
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
            # The computer's own output is unmuted a moment after the one the key reaches.
            while before[2] and now() - pressed < 1.5 and (host.muted(default) or host.muted(host.ids["A"])):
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
        with open(os.path.join(host.data, "settings.json"), "rb") as file:
            self.left = file.read()
        with open(os.path.join(work, f"settings-{self.case}-{host.starts:02}.json"), "wb") as out:
            out.write(self.left)
        return json.loads(self.left)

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
        """0.9.4 meets the speakers and writes its own settings; the zone, the hidden speaker, a name and two presets, which its
        phone page can't make, go into that file."""
        host = self.host
        self.begin("0.9.4 meets the speakers")
        self.set_up(1.0, master=MASTER)
        if "C" in host.ids:
            host.set_volume(host.ids["C"], 1.0)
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
        if "R" in self.heard:
            # In the zone its row reads 60 with this one, in 0.9.4's first steps too, which keeps no entry for a speaker at 60.
            settings["airplay"][self.keys["R"].removeprefix("ap:")] = {"enabled": False, "volume": ROWS["R"] * 100 / ZONE,
                                                                       "delay_ms": 0.0}
        settings |= {
            "hidden_speakers": [{"key": self.hidden, "name": "Attic", "kind": "output"}],
            "speaker_names": {self.keys["T"]: f"{TV} upstairs"} if "T" in self.heard else {},
            "speaker_zones": [{"id": "zone:1", "name": "Living", "members": members, "volume": ZONE}],
            "speaker_zones_migrated": True, "last_zone_id": 1,
            "speaker_presets": [{"id": f"preset:{nth}", "name": preset, "master_volume": saved["master"], "gains_db": [0.0] * 10,
                                 "members": [{"key": self.keys[name], "volume": saved[name]} for name in self.heard],
                                 "zones": [{"id": "zone:1", "volume": ZONE}], "reference_member": True}
                                for nth, (preset, saved) in enumerate(PRESETS.items(), 1)],
            "speaker_presets_migrated": True, "last_preset_id": len(PRESETS)}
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

    def recalled(self, version, step, preset):
        if self.host.preset(preset):
            self.do(version, step, lambda: self.host.recall(preset), seconds=10)
        else:
            self.failed |= version == "new"
            self.line(f"NOT_MEASURED case={self.case} version={version} step={step}")

    def go_through(self, version):
        """From its first start to what the presets play after its second."""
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
        self.recalled(version, "own-preset", "own")
        if version == "new" and self.case in ("0", "muted"):
            self.do(version, "raised", lambda: self.raise_computer(version))
        self.recalled(version, "loud-preset", "loud")
        self.recalled(version, "preset", "evening")
        folded = self.leave()
        self.begin(f"{version} restart")
        if version == "old":
            self.computer()
        self.open()
        self.play(version, "restart")
        if version == "old":
            if self.case in ("0", "muted"):
                self.do(version, "raised", lambda: self.raise_computer(version))
            return
        self.presets_saved(folded, "after-the-update", "evening")
        for step, preset in (("own-again", "own"), ("loud-again", "loud"), ("preset-again", "evening")):
            self.recalled(version, step, preset)
        self.mend()

    def mend(self):
        """The user raises the TV of a preset that came back quieter, saves the preset again and starts once more."""
        host = self.host
        if "T" not in self.heard:
            return
        self.do("new", "tv-raised", lambda: self.set("T", volume=TV_RAISED))
        self.begin("the preset saved again")
        host.update_preset("evening")

        def told():
            with open(host.log, encoding="utf-8", errors="replace") as file:
                return 'preset "evening" updated' in file.read()

        wait("the preset saved again", 15, told)
        host.recall("own")
        self.listen(5)
        self.recalled("new", "saved-again", "evening")
        self.leave()
        self.begin("new restart-again")
        self.open()
        self.play("new", "restart-again")
        self.kept(rows=False)
        host.recall("own")
        self.listen(5)
        self.recalled("new", "recalled-again", "evening")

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
            "names": {name: self.speaker(state, name).get("name") for name in self.heard},
            "zones": [(zone["name"], zone["volume"], sorted(zone["members"])) for zone in state["zones"]],
            "presets": [preset["name"] for preset in state["presets"]],
            "hidden-count": state["hidden_speakers"],
            "hidden-listed": [s["name"] for s in state["speakers"] if s["id"] == self.hidden],
            "sign-in": self.sign_in()}

    def judge_kept(self, what, had, has):
        kept = rig.same(had, has)
        self.failed |= not kept
        self.line(f"KEPT case={self.case} what={what} kept={'yes' if kept else 'NO'} had={json.dumps(had)} now={json.dumps(has)}")

    def kept(self, rows=True):
        """Every setting as 0.9.4 showed it, while the speakers play; the rows only until a preset is picked."""
        shown = self.settings_shown()
        for what, had in self.had.items():
            if rows or not what.startswith("row-"):
                self.judge_kept(what, had, shown[what])

    def expected(self, scene, name):
        """The row, the own volume and the dB under its gain of a speaker in a scene."""
        if name == "A" and not WINDOWS and self.case in ("70", "muted"):
            return ROUNDED.get(scene, SCENES[scene][name])
        return SCENES[scene][name]

    def expect(self):
        """The table, in the log before 0.9.4 starts."""
        percent, computer, others = AFTER[WINDOWS][self.case]
        self.line(f"EXPECT case={self.case} computer={percent} by=S502")
        for scene in SCENES:
            for name in self.heard:
                row, own, under = self.expected(scene, name)
                gain = RAISED_DB[WINDOWS] if self.case == "0" else computer if name == "A" else others
                self.line(f"EXPECT case={self.case} scene={scene} speaker={name} row={row} saved={own} level={gain + under:.2f} "
                          f"by={'S502' if scene == 'set' else 'S251+S262' if scene == 'mended' else 'S516'}"
                          + ("+S506 at=the_40_%_it_is_raised_to" if self.case == "0" else ""))

    def presets_saved(self, settings, when, evening):
        """Each preset's volumes, its master and its mark in the settings file (S516)."""
        for preset in settings["speaker_presets"]:
            scene = evening if preset["name"] == "evening" else preset["name"]
            for name in self.heard:
                own = next((m["volume"] for m in preset["members"] if m["key"] == self.keys[name]), None)
                want = self.expected(scene, name)[1]
                good = own is not None and abs(own - want) <= 0.02
                self.failed |= not good
                self.line(f"SAVED case={self.case} when={when} preset={preset['name']} speaker={name} "
                          f"verdict={'PASS' if good else 'FAIL'} want={want} now={own}")
            marks = {zone["id"]: zone["volume"] for zone in preset["zones"] if zone["id"] in MARKS}
            self.line(f"MARK case={self.case} when={when} preset={preset['name']} master={preset.get('master_volume')} marks={marks}")

    def copy_kept(self, before):
        """S516: the settings file from before the first folded preset, byte for byte, beside the new one."""
        path = os.path.join(self.host.data, "settings.old-presets.json")
        copy = None
        if os.path.exists(path):
            with open(path, "rb") as file:
                copy = file.read()
            shutil.copy(path, os.path.join(self.host.options.work, f"old-presets-{self.case}.json"))
        good = copy == before
        self.failed |= not good
        self.line(f"COPY case={self.case} verdict={'PASS' if good else 'FAIL'} found={copy is not None} "
                  f"bytes={len(copy or b'')} want={len(before)}")

    def files_kept(self, old, new):
        self.judge_kept("hidden-file", old["hidden_speakers"], new.get("hidden_speakers"))

        def presets(settings):
            return [[p["name"], sorted(m["key"] for m in p["members"]), [z for z in p["zones"] if z["id"] not in MARKS], p["gains_db"]]
                    for p in settings["speaker_presets"]]

        self.judge_kept("presets-file", presets(old), presets(new))
        self.judge_kept("names-file", old.get("speaker_names"), new.get("speaker_names"))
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
        self.expect()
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
        old, before = self.leave(), self.left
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
        self.presets_saved(new, "at-the-end", "mended")
        self.copy_kept(before)
        shown = [start - first + 1 for start, text in self.notices if text.startswith(NOTICE)]
        # Nothing to tell when Master reads the number it read before.
        want = [] if self.reads.get(("new", "start")) == MASTER else [1]
        self.failed |= shown != want
        self.line(f"NOTICES case={self.case} verdict={'PASS' if shown == want else 'FAIL'} "
                  f"about_the_volume_at_starts={shown} want={want} all={json.dumps([text for _, text in self.notices])}")

    def was(self, step, name):
        """What 0.9.4 played at the new build's step."""
        old, scene = self.found["old"], STEPS[step]
        by_hand = self.case == "0" and list(STEPS).index(step) >= list(STEPS).index("raised")
        if name == "A" and (by_hand or self.case == "muted"):
            # Once unmuted, or raised to the same 40 %.
            saved = PRESETS.get("evening" if scene == "mended" else scene, {"master": MASTER, "A": ROWS["A"]})
            found = RAISED_DB[WINDOWS] if by_hand else self.computer_db
            return found + rig.gain_db(saved["master"]) + rig.gain_db(saved["A"])
        return old[step if step in ("key-down", "key-up") else BEFORE[scene]][name]

    def wanted(self, step, name):
        """The table's level: the computer's or the others' gain after the update, moved by what the computer's volume moved
        since (S500), and the speaker's own dB under it."""
        _, db, silent = self.computer_at["new", step]
        if silent:
            return SILENT
        under = self.expected(STEPS[step], name)[2]
        _, computer, others = AFTER[WINDOWS][self.case]
        if self.case == "0" or name == "A":
            return db + under
        return min(0.0, others + db - computer) + under

    def judge_table(self, steps):
        """The rows and the levels against SCENES and AFTER."""
        table = ["| Computer | Step | Speaker | Row | Expected | Level | Expected | |", "|---|---|---|---|---|---|---|---|"]
        percent, computer, _ = AFTER[WINDOWS][self.case]
        at, db, _ = self.computer_at["new", "start"]
        good = abs(at - percent) <= 0.15 and (computer is None or abs(db - computer) <= 0.1)
        self.failed |= not good
        self.line(f"COMPUTER_AFTER case={self.case} verdict={'PASS' if good else 'FAIL'} want={percent} now={at:.1f} db={db:.2f}")
        for nth, step in enumerate(steps):
            for name in self.heard:
                row, level = self.shown["new", step][name], self.found["new"][step][name]
                want_row, want = self.expected(STEPS[step], name)[0], self.wanted(step, name)
                last = self.wanted(FROM.get(step, steps[nth - 1]), name) if step not in STARTS else want
                peak = max(want, last, QUIET)
                if name == "A" and step in STARTS:
                    # The original, until AudioSync takes the output over: at the volume the computer was found at.
                    peak = max(peak, self.computer_db if step == "start" else self.computer_at["new", step][1])
                has = over(self.blocks["new"][step][name], peak + LIMIT_DB)
                near = level <= QUIET and want <= QUIET or abs(level - want) <= LEVEL_DB
                good = row is not None and abs(row - want_row) <= 0.02 and near and not has[0]
                self.failed |= not good
                self.line(f"TABLE case={self.case} step={step} speaker={name} verdict={'PASS' if good else 'FAIL'} row={row} "
                          f"want_row={want_row} level={level:.2f} want_level={want:.2f} over_ms={has[0]} most_over={has[2]:.2f}")
                table.append(f"| {self.case} | {step} | {name} | {row} | {want_row} | {told(level)} | {told(want)} | "
                             f"{'PASS' if good else 'FAIL'} |")
                if name != "A" and want == SILENT:
                    # Not louder than 0.9.4, yet nothing should be heard at all.
                    quiet = over(self.blocks["new"][step][name], QUIET)
                    self.line(f"SILENT case={self.case} step={step} speaker={name} heard_ms={quiet[0]} at_ms={quiet[1]:.0f} "
                              f"most={QUIET + quiet[2] if quiet[0] else SILENT:.2f}")
        return table

    def judge(self):
        table = ["| Computer | Step | Speaker | 0.9.4 | New | Over 0.9.4 + 1 dB, new (0.9.4 itself) | |",
                 "|---|---|---|---|---|---|---|"]
        steps = [step for step in STEPS if step in self.found["new"] and BEFORE[STEPS[step]] in self.found["old"]]
        last = LAST_JUDGED.get(self.case, "recalled-again")
        for nth, step in enumerate(steps):
            judged = list(STEPS).index(step) <= list(STEPS).index(last)
            for name in self.heard:
                old, new = self.was(step, name), self.found["new"][step][name]
                during = max(old, old if step in STARTS else self.was(FROM.get(step, steps[nth - 1]), name), QUIET) + LIMIT_DB
                same = "restart" if step == "restart-again" else step
                had = over(self.blocks["old"].get(same, {}).get(name, []), during)
                has = over(self.blocks["new"][step][name], during)
                good = new <= max(old, QUIET) + LIMIT_DB and has[0] <= had[0]
                if name == "A" and step in STARTS:
                    original = max(during, self.computer_db + LIMIT_DB)
                    good = new <= max(old, QUIET) + LIMIT_DB and has[0] <= had[0] + TAKEOVER_MS and during + has[2] <= original
                verdict = "TOLD" if not judged else "PASS" if good else "FAIL"
                if name != "A" and self.found["old"]["start"][name] <= rig.SILENT_BELOW:
                    verdict = "NOT_MEASURED"
                self.failed |= verdict in ("FAIL", "NOT_MEASURED")
                self.line(f"ROW case={self.case} step={step} speaker={name} verdict={verdict} old={old:.2f} new={new:.2f} "
                          f"over_ms={has[0]} until_ms={has[1]:.0f} most_over={has[2]:.2f} "
                          f"old_over_ms={had[0]} old_until_ms={had[1]:.0f} old_most_over={had[2]:.2f}")
                table.append(f"| {self.case} | {step} | {name} | {told(old)} | {told(new)} | {has[0]} ms, {has[2]:.1f} dB "
                             f"({had[0]} ms, {had[2]:.1f} dB) | {verdict} |")
        missing = [step for step in STEPS if step not in steps and not (step == "raised" and self.case in ("100", "70"))]
        self.failed |= bool(missing)
        self.line(f"STEPS case={self.case} missing={missing}")
        if steps:
            table += ["", *self.judge_table(steps)]
        summary = os.environ.get("GITHUB_STEP_SUMMARY")
        if summary:
            with open(summary, "a", encoding="utf-8") as out:
                out.write("\n".join(table) + "\n")

    def joins(self):
        """What the AirPlay receiver was sent in the first 2 s of each time a version joined it, sample by sample."""
        recording = self.host.recordings["R"]
        times = [at for at, _ in recording.peaks]
        for before, at in zip([-math.inf, *times], times):
            if at - before > 0.5:
                peak = max(high for when, high in recording.peaks if at <= when < at + 2)
                loudest = max(db for _, db in self.loud("R", at, at + 2))
                self.line(f"JOIN case={self.case} at={at:.3f} speaker=R highest_sample={round(peak * 32768)} "
                          f"loudest_10ms={loudest:.2f}")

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
    if "R" in host.recordings:
        proof.joins()
    proof.finish()
    proof.line(f"VERDICT case={proof.case} {'FAIL' if proof.failed else 'PASS'}")
    return 1 if proof.failed else 0


if __name__ == "__main__":
    code = main()
    sys.stdout.flush()
    sys.stderr.flush()
    # The recording threads sit in blocking calls; they end with the process.
    os._exit(code)
