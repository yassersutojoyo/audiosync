#!/usr/bin/env python3
"""Whether music keeps playing each time AudioSync's streaming goes off and on,
measured on the installed app for .github/workflows/linux-stop-loop.yml.

Steady tones, one per player and each at its own pitch, play to the default
output while streaming is switched on and off. After every switch each
player's level on the output that should carry it is read beside what
PipeWire says of it: its links, its target and the default output. A player
that isn't heard leaves a dump of the whole graph and its own stack, and one that
ended is started again, so each check is of a live player.

  linux_stop_loop.py --work DIR [--app EXE] [--loops 60] [--players pw-play,paplay,mpv,aplay,gst]
                     [--receiver COMMAND] [--control capture+outputs] [--player-debug]

Without --app nothing but the default output moves, between a real output and
a null sink, as AudioSync moves it: the control that rules AudioSync in or
out. Prints one line per check and one SUMMARY line; exits 1 when a player
fell silent. Refuses to run anywhere but on a CI runner.
"""

import argparse
import array
import json
import math
import os
import re
import subprocess
import sys
import threading
import time
import urllib.parse
import wave

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from remote import Remote, pairing_code, wait  # noqa: E402

RATE = 48000
PORT = 18731
PEAK = 0.08
HEARD = 0.004
SINKS = ("proof-speakers", "proof-second", "proof-headphones")
CONTROL_SINK = "control-silent"
PITCH = {"pw-play": 1000, "paplay": 700, "mpv": 1500, "aplay": 2100, "gst": 2700}
NODE = {"aplay": "alsa_playback.aplay"}
RECEIVER = "Stranger Receiver"


def run(*words, timeout=20):
    return subprocess.run(words, capture_output=True, text=True, timeout=timeout).stdout


def now():
    return time.strftime("%H:%M:%S") + f".{int(time.time() * 1000) % 1000:03}"


class Recorder:
    """The last second of one output's monitor."""

    def __init__(self, sink):
        self.held = b""
        self.pipe = subprocess.Popen(["parecord", "--raw", "--format=s16le", f"--rate={RATE}", "--channels=1",
                                      "--latency-msec=20", "--property=node.dont-reconnect=true", "-d",
                                      f"{sink}.monitor"], stdout=subprocess.PIPE)
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        while data := self.pipe.stdout.read(RATE // 50 * 2):
            self.held = (self.held + data)[-RATE * 2:]

    def level(self, pitch):
        """The amplitude of `pitch` over the last 0.4 s."""
        count = RATE * 2 // 5
        samples = array.array("h", self.held[-count * 2:])
        if len(samples) < count:
            return 0.0
        step = 2 * math.pi * pitch / RATE
        real = sum(s * math.cos(step * i) for i, s in enumerate(samples))
        imaginary = sum(s * math.sin(step * i) for i, s in enumerate(samples))
        return 2 * math.hypot(real, imaginary) / count / 32768


class Capture(Recorder):
    """The left channel of what the control's capture wrote, judged the same way."""

    def __init__(self, path):
        self.path = path

    def level(self, pitch):
        try:
            with open(self.path, "rb") as file:
                size = os.fstat(file.fileno()).st_size - 44
                file.seek(44 + max(0, size - RATE * 4) // 4 * 4)
                both = array.array("h", file.read(RATE * 4)[:max(0, min(size, RATE * 4)) // 4 * 4])
            self.held = both[::2].tobytes()
        except FileNotFoundError:
            self.held = b""
        return super().level(pitch)


def loudness(held):
    """The RMS of the last 0.4 s: above zero without the pitch means the wrong sound, not silence."""
    samples = array.array("h", held[-RATE * 4 // 5:])
    return math.sqrt(sum(s * s for s in samples) / len(samples)) / 32768 if samples else 0.0


class LongRecorder(Recorder):
    """The same through a file, asking for a long cycle: the 20 ms one would keep every player's cycle short."""

    made = 0
    latency = dict.fromkeys(SINKS, "8192")

    def __init__(self, sink):
        LongRecorder.made += 1
        self.path = os.path.join(os.environ["TMPDIR"], f"recorder-{LongRecorder.made}.wav")
        self.pipe = subprocess.Popen(["pw-record", "--target", sink, "--latency", self.latency[sink], "--format", "s16",
                                      "--channels", "1", "--rate", str(RATE), "-P",
                                      "{ stream.capture.sink=true node.dont-reconnect=true }", self.path])

    def level(self, pitch):
        try:
            with open(self.path, "rb") as file:
                size = os.fstat(file.fileno()).st_size - 44
                file.seek(44 + max(0, size - RATE * 2) // 2 * 2)
                self.held = file.read(RATE * 2)
        except FileNotFoundError:
            self.held = b""
        self.held = self.held[:len(self.held) // 2 * 2]
        return super().level(pitch)

    def stop(self):
        self.pipe.kill()
        self.pipe.wait(5)
        if os.path.exists(self.path):
            os.remove(self.path)


class Loop:
    def __init__(self, options):
        self.options = options
        self.app = self.remote = None
        self.launches = 0
        self.real = SINKS[0]
        self.log = os.path.join(os.environ["XDG_STATE_HOME"], "audiosync", "debug.log")
        self.data = os.path.join(os.environ["XDG_DATA_HOME"], "audiosync")
        self.out = open(os.path.join(options.work, "checks.txt"), "a", encoding="utf-8")
        self.recorders = {sink: (LongRecorder if options.long else Recorder)(sink) for sink in SINKS}
        self.players = {}
        self.counts = {}
        self.good = set()
        self.silent = {}
        self.died = {}
        self.died_in = None
        self.parts = []
        threading.Thread(target=self.watch, daemon=True).start()
        for name in options.players.split(","):
            self.players[name] = self.play(name)

    def watch(self):
        """Every link made or removed, with its time, into links.txt."""
        with open(os.path.join(self.options.work, "links.txt"), "w", encoding="utf-8") as out:
            pipe = subprocess.Popen(["stdbuf", "-oL", "pw-link", "--links", "--monitor", "--id"], text=True,
                                    stdout=subprocess.PIPE).stdout
            for text in pipe:
                out.write(f"{now()} {text}")
                out.flush()

    def line(self, text):
        print(text, flush=True)
        self.out.write(text + "\n")
        self.out.flush()

    def play(self, name):
        tone = os.path.join(os.environ["TMPDIR"], f"{name}.wav")
        cycle = array.array("h", [round(32767 * PEAK * math.sin(2 * math.pi * PITCH[name] * (i // 2) / RATE))
                                  for i in range(RATE // 5)])
        with wave.open(tone, "wb") as out:
            out.setnchannels(2)
            out.setsampwidth(2)
            out.setframerate(RATE)
            for _ in range(60 * 60):
                out.writeframes(cycle.tobytes() * 10)
        command = {"pw-play": ["pw-play", tone], "paplay": ["paplay", tone],
                   "mpv": ["mpv", "--no-config", "--no-video", "--ao=pipewire", tone],
                   "aplay": ["aplay", "-q", "-D", "pipewire", tone],
                   "gst": ["gst-launch-1.0", "-q", "filesrc", f"location={tone}", "!", "wavparse", "!",
                           "audioconvert", "!", "pipewiresink",
                           "stream-properties=props,media.class=Stream/Output/Audio,node.name=gst"]}[name]
        if name == "pw-play" and self.options.player_latency:
            command.insert(1, f"--latency={self.options.player_latency}")
        env = dict(os.environ)
        if self.options.player_debug:
            env["PIPEWIRE_DEBUG"] = "pw.stream:4,pw.context:4"
        out = open(os.path.join(self.options.work, f"player-{name}.log"), "ab")
        return subprocess.Popen(command, env=env, stdout=out, stderr=out)

    def set_default(self, sink):
        run("pw-metadata", "0", "default.configured.audio.sink", json.dumps({"name": sink}), "Spa:String:JSON")

    def graph(self):
        """Each player's node state, links and target, and the default output."""
        dump = json.loads(run("pw-dump") or "[]")
        nodes = {o["id"]: o["info"] for o in dump if o["type"].endswith(":Node") and o.get("info")}
        names = {i: n["props"].get("node.name", "?") for i, n in nodes.items()}
        default = target = None
        targets = {}
        for item in dump:
            if item["type"].endswith(":Metadata") and item.get("props", {}).get("metadata.name") == "default":
                for entry in item.get("metadata", []):
                    if entry["key"] == "default.audio.sink":
                        default = entry["value"].get("name")
                    elif entry["key"] == "default.configured.audio.sink":
                        target = entry["value"].get("name")
                    elif entry["key"].startswith("target."):
                        targets.setdefault(entry["subject"], []).append(f"{entry['key']}={entry['value']}")
        found = {}
        for name in self.players:
            mine = [i for i, n in nodes.items() if n["props"].get("media.class") == "Stream/Output/Audio"
                    and NODE.get(name, name) in (n["props"].get("node.name", ""), n["props"].get("application.name", ""),
                                 n["props"].get("application.process.binary", ""))]
            links = [f"{names.get(o['info']['input-node-id'])}:{o['info']['state']}" for o in dump
                     if o["type"].endswith(":Link") and o.get("info") and o["info"]["output-node-id"] in mine]
            found[name] = (f"id={'+'.join(map(str, mine))} state={'+'.join(nodes[i]['state'] for i in mine)} "
                           f"links={'+'.join(sorted(links)) or 'none'} "
                           f"target={'+'.join(t for i in mine for t in targets.get(i, [])) or 'none'}")
        return default, target, found, dump

    def sound(self, recorder, name):
        """The player's level; by loudness when it is alone, since AudioSync's copy may run at another speed."""
        level = recorder.level(PITCH[name])
        return loudness(recorder.held) * math.sqrt(2) if self.options.loudness else level

    def check(self, loop, phase):
        """Every player heard on the output that carries it now, else a dump."""
        default, configured, found, dump = self.graph()
        # While streaming, AudioSync plays into its own outputs; the control only moves the player away.
        # One app plays on in the speaker while AudioSync's copy plays in the second output, unless the speaker
        # has a copy too, which may cancel it.
        app_source = self.options.source == "app"
        if phase == "on" and app_source and self.options.app:
            carriers = SINKS[1:2] if self.options.speaker else (self.real, SINKS[1])
        elif phase == "on" and not app_source:
            carriers = SINKS[:1]
        else:
            carriers = (self.real,)
        if phase == "switched":
            carriers = (self.real, SINKS[1]) if self.options.app else (self.real,)
        carrier = "+".join(carriers)
        quiet = []
        if self.options.long:
            self.line(f"{now()} loop={loop} phase={phase} quantum={self.quantum()}")
        for name, player in self.players.items():
            level = min(self.sound(self.recorders[sink], name) for sink in carriers)
            if level < HEARD and self.options.long:
                # A recorder can lose its sound the way a player does: ask new ones.
                for sink in carriers:
                    self.recorders[sink].stop()
                    self.recorders[sink] = LongRecorder(sink)
                time.sleep(1.5)
                level = min(self.sound(self.recorders[sink], name) for sink in carriers)
                each = " ".join(f"{sink}={self.sound(self.recorders[sink], name):.4f}/rms{loudness(self.recorders[sink].held):.4f}"
                                for sink in carriers)
                self.line(f"{now()} loop={loop} phase={phase} player={name} again with new recorders: {each}")
            if phase in ("on", "switched") and "join" in self.options.control and app_source:
                taken = self.sound(self.capture, name)
                self.line(f"{now()} loop={loop} phase={phase} player={name} level={level:.4f} "
                          f"capture={taken:.4f}/rms{loudness(self.capture.held):.4f}")
                level = min(level, taken)
            if phase == "on" and not self.options.app and not app_source:
                # The control sink has no recorder; a running link is all it can show.
                level = PEAK if f"links={CONTROL_SINK}:active" in found[name] else 0.0
            self.counts[name] = self.counts.get(name, 0) + 1
            heard = level >= HEARD
            if not heard:
                quiet.append(name)
                if player.poll() is None and not self.options.loudness and len(self.silent.get(name, [])) < 3:
                    self.stack(name, f"{loop}-{phase}")
                self.silent.setdefault(name, []).append(f"{loop}{phase}")
            self.line(f"{now()} loop={loop} phase={phase} player={name} level={level:.4f} heard={heard} on={carrier} "
                      f"default={default} configured={configured} exit={player.poll()} {found[name]}")
        if quiet:
            self.dump(f"silent-{loop}-{phase}", dump)
        elif phase not in self.good:
            self.good.add(phase)
            self.dump(f"good-{loop}-{phase}", dump)
        for name, player in self.players.items():
            if player.poll() is not None:
                self.died_in = loop
                self.died.setdefault(name, []).append(f"{loop}{phase}:{player.returncode}")
                self.players[name] = self.play(name)
                time.sleep(1)
        return quiet

    def quantum(self):
        """The cycle of each output that runs, from pw-top's fullest reading."""
        found = {}
        for row in run("pw-top", "-b", "-n", "3").splitlines():
            words = row.split()
            if len(words) > 3 and words[-1] in (*SINKS, "audiosync-silent") and words[2].isdigit():
                found[words[-1]] = max(found.get(words[-1], 0), int(words[2]))
        return ",".join(f"{name}:{value}" for name, value in sorted(found.items()) if value) or "none"

    def stack(self, name, tag):
        with open(os.path.join(self.options.work, f"stack-{name}-{tag}.txt"), "w", encoding="utf-8") as out:
            out.write(run("sudo", "-E", "gdb", "-p", str(self.players[name].pid), "-iex",
                          "set debuginfod enabled on", "-batch", "-ex", "thread apply all bt full", timeout=180))

    def dump(self, tag, graph):
        with open(os.path.join(self.options.work, f"{tag}.json"), "w", encoding="utf-8") as out:
            json.dump(graph, out, indent=1)
        with open(os.path.join(self.options.work, f"{tag}.txt"), "w", encoding="utf-8") as out:
            out.write(now() + "\n")
            for words in (("pw-link", "-l", "-I"), ("wpctl", "status", "-n"), ("pw-metadata", "0"),
                          ("pw-top", "-b", "-n", "3"), ("pactl", "list", "sink-inputs")):
                out.write(f"== {' '.join(words)}\n{run(*words)}\n")

    def tail(self):
        try:
            with open(self.log, encoding="utf-8", errors="replace") as log:
                return log.read()
        except FileNotFoundError:
            return ""

    def launch(self):
        self.launches += 1
        if self.launches == 1 or self.options.source == "app":
            os.makedirs(self.data, exist_ok=True)
            enabled = SINKS[:2]
            source = {"kind": "system"}
            if self.options.source == "app":
                enabled = SINKS[:2] if self.options.speaker else SINKS[1:2]
                name, player = next(iter(self.players.items()))
                source = {"kind": "app", "name": name,
                          "executable": os.path.basename(os.readlink(f"/proc/{player.pid}/exe"))}
            with open(os.path.join(self.data, "settings.json"), "w", encoding="utf-8") as out:
                json.dump({"version": 3, "show_virtual_devices": True, "master_volume": 100, "source": source,
                           "outputs": {s: {"enabled": True, "volume": 100, "delay_ms": 0} for s in enabled}}, out)
        if os.path.exists(self.log):
            os.remove(self.log)
        env = dict(os.environ, AUDIOSYNC_DEBUG="1", AUDIOSYNC_WEB_REMOTE="1", AUDIOSYNC_WEB_REMOTE_PORT=str(PORT))
        self.app = subprocess.Popen([self.options.app], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                    start_new_session=True)
        if self.options.receiver:
            self.remote = Remote(PORT)

            def paired():
                code = pairing_code(self.log)
                try:
                    return code and self.remote.call("POST", "/api/pair", {"code": code})[0] == 200
                except OSError:
                    return None

            def speaker():
                state = json.loads(self.remote.call("GET", "/api/state")[1])
                return next((s for s in state["speakers"] if RECEIVER in s["name"] and s.get("available")), None)

            wait("the pairing", 60, paired)
            found = wait("the receiver", 60, speaker)
            self.remote.call("POST", "/api/speakers/" + urllib.parse.quote(found["id"], safe=""), {"on": True})
        wait("the Streaming switch", 60, self.switch_node)
        time.sleep(2)
        if not self.streaming():
            self.switch(True)

    def streaming(self):
        log = self.tail()
        return len(re.findall(r"start \(\w+\): ", log)) > log.count("session ended: ")

    def switch_node(self):
        import gi
        gi.require_version("Atspi", "2.0")
        from gi.repository import Atspi, GLib

        desktop = Atspi.get_desktop(0)
        for index in range(desktop.get_child_count()):
            try:
                app = desktop.get_child_at_index(index)
                if app is None or app.get_process_id() != self.app.pid:
                    continue
                nodes = [app]
                while nodes:
                    node = nodes.pop()
                    actions = node.get_action_iface()
                    if node.get_name() == "Streaming" and actions and actions.get_n_actions() > 0:
                        return node
                    nodes += [n for n in map(node.get_child_at_index, range(node.get_child_count())) if n]
            except GLib.Error:
                continue
        return None

    def switch(self, on):
        if not self.options.app:
            self.control(on)
            return
        wait("the Streaming switch", 30, self.switch_node).get_action_iface().do_action(0)
        deadline = time.monotonic() + 15
        while self.streaming() != on:
            if time.monotonic() > deadline:
                raise SystemExit(f"streaming did not go {'on' if on else 'off'}")
            time.sleep(0.05)

    def control(self, on):
        """Moves the default as AudioSync does, with the parts --control names beside it."""
        parts = self.options.control
        if self.options.source == "app":
            # The default stays; with join, a capture of AudioSync's cycle takes the player's own ports.
            if on and "join" in parts:
                path = os.path.join(os.environ["TMPDIR"], "capture.wav")
                if os.path.exists(path):
                    os.remove(path)
                self.capture = Capture(path)
                passive = "node.passive=true " if "passive" in parts else ""
                self.parts.append(subprocess.Popen(
                    ["pw-record", "--target", "0", "--latency", "8192" if "slow" in parts else "1024", "--format", "s16",
                     "--channels", "2", "--rate", str(RATE), "-P", "{ node.name=control-capture " + passive + "}", path]))
                time.sleep(0.5)
                name = next(iter(self.players))
                for side in ("FL", "FR"):
                    run("pw-link", f"{NODE.get(name, name)}:output_{side}", f"control-capture:input_{side}")
            for process in [] if on else self.parts:
                process.kill()
                process.wait(5)
            if not on:
                self.parts = []
            return
        if not on:
            for process in self.parts:
                process.kill()
                process.wait(5)
            self.parts = []
            time.sleep(0.02)
            self.set_default(self.real)
            return
        if not parts:
            self.set_default(CONTROL_SINK)
            return
        direct = any(part in parts for part in ("direct", "before", "after", "bridge", "own"))
        if "before" not in parts:
            self.set_default(CONTROL_SINK)
        if "after" in parts or "late" in parts:
            time.sleep(1)
        if "capture" in parts or direct:
            target = "0" if direct else CONTROL_SINK
            self.parts.append(subprocess.Popen(
                ["pw-record", "--target", target, "--latency", "8192" if "slow" in parts else "1024", "--channels", "2", "--rate", "48000", "-P",
                 "{ node.name=control-capture stream.capture.sink=true node.passive=true }",
                 os.path.join(os.environ["TMPDIR"], "capture.wav")]))
        if direct:
            # The player's own links into the capture, as AudioSync makes them until the player is in the new default.
            for _ in range(50):
                if "control-capture" in run("pw-link", "-i"):
                    break
                time.sleep(0.005)
            linked = [f"{NODE.get(name, name)}:output" for name in (self.players if "every" in parts else ["pw-play"])]
            if "bridge" in parts:
                linked = [f"{self.real}:monitor"]
            elif "own" in parts:
                linked = []
            for player in linked:
                for side in ("FL", "FR"):
                    run("pw-link", "-L", f"{player}_{side}", f"control-capture:input_{side}")
            if "before" in parts:
                time.sleep(1)
                self.set_default(CONTROL_SINK)
            time.sleep(1 if "before" in parts or "after" in parts else 0.1)
            for side in ("FL", "FR"):
                run("pw-link", "-L", *(["-P"] if "passive" in parts else []), f"{CONTROL_SINK}:monitor_{side}",
                    f"control-capture:input_{side}")
                for player in linked:
                    run("pw-link", "-d", f"{player}_{side}", f"control-capture:input_{side}")
        if "outputs" in parts:
            for sink in SINKS[:2]:
                self.parts.append(subprocess.Popen(
                    ["pw-play", "--target", sink, "--latency", "1024", "-P", f"{{ node.name=control-{sink} }}",
                     os.path.join(os.environ["TMPDIR"], "pw-play.wav")]))

    def quit(self):
        if self.app and self.app.poll() is None:
            os.killpg(self.app.pid, 15)
            self.app.wait(20)
        with open(os.path.join(self.options.work, "app.log"), "a", encoding="utf-8") as out:
            out.write(f"#### launch {self.launches}\n{self.tail()}")

    def heard(self, sink, seconds):
        """Over the last `seconds` from `sink`, in 5 ms steps: the longest silence, and the time off the tone's level."""
        with open(self.recorders[sink].path, "rb") as file:
            count = round(RATE * seconds)
            file.seek(44 + max(0, (os.fstat(file.fileno()).st_size - 44) // 2 - count) * 2)
            samples = array.array("h", file.read(count * 2))
        step = RATE // 200
        longest = silent = off = 0
        for at in range(0, len(samples) - step, step):
            peak = max(map(abs, samples[at:at + step])) / 32768 / PEAK
            silent = silent + 5 if peak < 0.25 else 0
            longest = max(longest, silent)
            off += 5 * (0.25 <= peak < 0.85 or peak > 1.15)
        return longest, off

    def logged(self, since, sink, what):
        """How many ms after `since` the app logged `what` of the output `sink`."""
        def day(text):
            hours, minutes, seconds = text.split(":")
            return 3600 * int(hours) + 60 * int(minutes) + float(seconds)
        for line in self.tail().splitlines():
            stamp = line[11:23]
            if stamp >= since and f"({sink}) {what}" in line:
                return round(1000 * (day(stamp) - day(since)))
        return None

    def take(self, source, linked):
        """Links the control's capture to `source`'s two ports, or unlinks it."""
        for side in ("FL", "FR"):
            run("pw-link", *([] if linked else ["-d"]), f"{source}_{side}", f"control-capture:input_{side}")

    def ended(self, sink, seconds):
        """When the last loud sample of the last `seconds` came from `sink`, in seconds from that window's start."""
        with open(self.recorders[sink].path, "rb") as file:
            count = round(RATE * seconds)
            file.seek(44 + max(0, (os.fstat(file.fileno()).st_size - 44) // 2 - count) * 2)
            samples = array.array("h", file.read(count * 2))
        loud = [at for at, sample in enumerate(samples) if abs(sample) > PEAK * 32768 / 4]
        return loud[-1] / RATE if loud else 0.0

    def copy(self, sink):
        """A silent stream in `sink` with the quantum AudioSync's copy asks for."""
        path = os.path.join(os.environ["TMPDIR"], "copy.wav")
        if not os.path.exists(path):
            with wave.open(path, "wb") as out:
                out.setnchannels(2)
                out.setsampwidth(2)
                out.setframerate(RATE)
                out.writeframes(bytes(RATE * 4 * 600))
        return subprocess.Popen(["pw-play", "--latency=1024/48000", "--target", sink, "-P",
                                 "{ node.name=control-copy node.dont-reconnect=true }", path])

    def follow(self):
        """The default moved to and from a playing output while the whole system streams, or without AudioSync."""
        speakers, second, headphones = SINKS
        self.set_default(self.real)
        time.sleep(3)
        if self.options.app:
            self.launch()
            time.sleep(5)
        self.set_default(headphones)
        time.sleep(4)
        name = next(iter(self.players))
        numbers = {"start": [], "stop": [], "hole": [], "double": [], "third": []}
        silent = []
        control = self.options.control
        copy = self.copy(speakers) if "copy" in control else None
        if "relink" in control or "stay" in control:
            # AudioSync's capture: on the player as it moves, then on its new output's monitor once the copy left.
            self.parts.append(subprocess.Popen(
                ["pw-record", "--target", "0", "--latency", "1024", "--format", "s16", "--channels", "2", "--rate",
                 str(RATE), "-P", "{ node.name=control-capture node.passive=true }",
                 os.path.join(os.environ["TMPDIR"], "capture.wav")]))
            time.sleep(1)
            self.take(f"{name}:output" if "stay" in control else f"{headphones}:monitor", True)
        for loop in range(1, self.options.loops + 1):
            for sink in (speakers, headphones):
                since = now()
                began = time.time()
                self.set_default(sink)
                if control and sink == speakers:
                    if "relink" in control:
                        self.take(f"{name}:output", True)
                        self.take(f"{headphones}:monitor", False)
                    # The app takes the faded copy away at its next 500 ms poll.
                    time.sleep(max(0, self.options.leave / 1000 - (time.time() - began)))
                    if copy:
                        copy.kill()
                        copy.wait(5)
                    if "relink" in control:
                        self.take(f"{speakers}:monitor", True)
                        self.take(f"{name}:output", False)
                elif control:
                    if "relink" in control:
                        self.take(f"{headphones}:monitor", True)
                        self.take(f"{speakers}:monitor", False)
                    if copy:
                        copy = self.copy(speakers)
                # Off the poll's beat, so the waits spread over its 500 ms.
                pause = 3 + loop * 0.037 % 0.5
                time.sleep(pause)
                carried, _ = self.heard(sink, 1)
                muted = self.options.mute_at == loop and sink == speakers and carried <= 900
                if muted:
                    # Proof that the loop sees a silent player: this one is muted on purpose.
                    node = self.graph()[2][name].split()[0].removeprefix("id=")
                    run("wpctl", "set-mute", node, "1")
                    time.sleep(1.5)
                    was, (carried, _) = carried, self.heard(sink, 1)
                    run("wpctl", "set-mute", node, "0")
                    self.line(f"MUTED on purpose: node {node}, {was} ms silent of the last second before, {carried} after")
                    time.sleep(1)
                if carried > 900:
                    silent.append(f"{loop}{'a' if sink == speakers else 'b'}")
                    player = self.players[name]
                    # The player left its old output as the default moved: both recorders run equally late.
                    old = headphones if sink == speakers else speakers
                    sounded = self.ended(sink, pause + 0.5) - self.ended(old, pause + 0.5)
                    self.line(f"{since} loop={loop} to={sink} SILENT exit={player.poll()} "
                              f"sounded {sounded * 1000:.0f} ms after the move")
                    if not muted and len(silent) <= 3:
                        self.dump(f"silent-{loop}", self.graph()[3])
                        self.stack(name, f"{loop}")
                    if self.options.stop_at_silent:
                        break
                    player.kill()
                    player.wait(5)
                    self.players[name] = self.play(name)
                    time.sleep(4)
                    continue
                if control and "relink" in control and loop == 1:
                    self.dump(f"control-{'speakers' if sink == speakers else 'headphones'}", self.graph()[3])
                if not self.options.app:
                    continue
                third, _ = self.heard(second, pause + 0.3)
                hole, off = self.heard(speakers, pause + 0.3)
                numbers["third"].append(third)
                key, what = ("stop", "stopped") if sink == speakers else ("start", "started")
                numbers[key].append(self.logged(since, speakers, what))
                numbers["double" if sink == speakers else "hole"].append(off if sink == speakers else hole)
                self.line(f"{since} loop={loop} to={sink} {key}={numbers[key][-1]} hole={hole} off={off} third={third} ms")
            if silent and self.options.stop_at_silent:
                break
        if self.app:
            self.quit()
        if copy and copy.poll() is None:
            copy.kill()
        for key, values in numbers.items():
            known = sorted(value for value in values if value is not None)
            if known:
                self.line(f"SUMMARY {key} n={len(values)} missing={len(values) - len(known)} min={known[0]} "
                          f"median={known[len(known) // 2]} p90={known[len(known) * 9 // 10]} max={known[-1]} ms")
        self.line(f"SUMMARY silent {name} {len(silent)}/{2 * self.options.loops} {' '.join(silent)}")
        return 0

    def run(self):
        options = self.options
        self.set_default(self.real)
        time.sleep(3)
        if quiet := self.check(0, "before"):
            raise SystemExit(f"not heard before anything switched: {quiet}")
        settle_on, settle_off = (4, 3) if options.app else (1.5, 1.5)
        end = time.monotonic() + 60 * options.minutes
        done = 0
        for loop in range(1, options.loops + 1):
            if time.monotonic() > end:
                break
            if options.app and loop % 10 == 1:
                if self.app:
                    self.quit()
                self.launch()
            else:
                self.switch(True)
            time.sleep(settle_on)
            self.check(loop, "on")
            if options.switch_default:
                for _ in range(options.changes):
                    self.real = SINKS[2] if self.real == SINKS[0] else SINKS[0]
                    self.set_default(self.real)
                    time.sleep(3)
                    self.check(loop, "switched")
            self.switch(False)
            time.sleep(settle_off)
            self.check(loop, "off")
            done = loop
            if options.source == "app":
                if self.app and self.died_in == loop:
                    # The source quit with its player, so the session went over to the whole system.
                    self.quit()
                    self.launch()
                    self.switch(False)
                    time.sleep(settle_off)
                continue
            if options.switch_default:
                continue
            # Every third loop the default moves between sessions, as a user picking headphones does.
            if loop % 3 == 0:
                self.real = SINKS[2] if self.real == SINKS[0] else SINKS[0]
                self.set_default(self.real)
                time.sleep(1.5)
                self.check(loop, "moved")
        if self.app:
            self.quit()
        self.line(f"SUMMARY loops={done} app={bool(options.app)} receiver={bool(options.receiver)} "
                  + " ".join(f"{n}={len(self.silent.get(n, []))}/{c}" for n, c in self.counts.items())
                  + f" silent={json.dumps(self.silent)} died={json.dumps(self.died)}")
        return 1 if self.silent or self.died else 0


def main():
    if os.environ.get("GITHUB_ACTIONS") != "true":
        print("linux_stop_loop.py moves the default output: CI runners only", file=sys.stderr)
        return 2
    parser = argparse.ArgumentParser()
    parser.add_argument("--work", required=True)
    parser.add_argument("--app", default="")
    parser.add_argument("--receiver", default="")
    parser.add_argument("--players", default="pw-play,paplay,mpv,aplay,gst")
    parser.add_argument("--loops", type=int, default=60)
    parser.add_argument("--minutes", type=float, default=25)
    parser.add_argument("--control", default="", help="capture, outputs and one of direct (the player linked as it moves), before (linked through the "
                             "whole move) and after (linked once it has moved), each for pw-play, or with every for "
                             "all players, bridge (the old output's monitor, until the new one's is linked), own (the "
                             "new output's monitor alone), late (the capture comes 1 s after the move), slow (it asks "
                             "for a long cycle), passive (its links are passive), joined by +")
    parser.add_argument("--source", default="system", choices=("system", "app"),
                        help="app: AudioSync takes the one player alone, which plays on in the speaker")
    parser.add_argument("--speaker", action="store_true", help="with --source app, AudioSync plays in the speaker too")
    parser.add_argument("--switch-default", action="store_true", help="another default output in each session")
    parser.add_argument("--follow", action="store_true", help="time the copies while the default moves in one stream")
    parser.add_argument("--changes", type=int, default=1, help="with --switch-default, how many in each session")
    parser.add_argument("--loudness", action="store_true", help="judge one lone player by loudness, not by its pitch")
    parser.add_argument("--long", action="store_true", help="recorders that leave a lone player its long cycle")
    parser.add_argument("--short-headphones", action="store_true", help="with --long, a short cycle on the third output")
    parser.add_argument("--leave", type=int, default=50, help="with --follow's controls, when the copy leaves, in ms")
    parser.add_argument("--stop-at-silent", action="store_true", help="with --follow, end at the first silence")
    parser.add_argument("--mute-at", type=int, default=0, help="with --follow, the loop whose player is muted on purpose")
    parser.add_argument("--player-latency", default="", help="the latency pw-play asks for, such as 1024/48000")
    parser.add_argument("--player-debug", action="store_true")
    options = parser.parse_args()
    receiver = None
    if options.receiver:
        receiver = subprocess.Popen(options.receiver, shell=True, stdout=subprocess.DEVNULL,
                                    stderr=open(os.path.join(options.work, "receiver.log"), "wb"))
    if options.short_headphones:
        LongRecorder.latency[SINKS[2]] = "960"
    loop = Loop(options)
    try:
        return loop.follow() if options.follow else loop.run()
    finally:
        for player in (*loop.players.values(), *(r.pipe for r in loop.recorders.values()), receiver):
            if player and player.poll() is None:
                player.terminate()


if __name__ == "__main__":
    try:
        code = main()
    except SystemExit as stop:
        print(f"SUMMARY not measured: {stop}", flush=True)
        code = 3
    sys.stdout.flush()
    os._exit(code)
