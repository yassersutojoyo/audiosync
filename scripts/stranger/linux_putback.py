#!/usr/bin/env python3
"""The computer's default output once the one its user picked is pulled out, with and without AudioSync.

Run by linux_system_volume.sh with PROOF=linux_putback.py, on a CI runner only. Every take starts with a session
manager that remembers nothing: the headphones are picked, they leave at the moment the row names, and come back. At
each step: the sink PipeWire uses, the one configured in its metadata, and which outputs carry the music.

  pulled-a-stop          the whole system streams, pulled out, Stop, plugged in
  pulled-a-quit          the same, with AudioSync quit before they are plugged in
  pulled-a-chosen-after      as pulled-a-stop, with the speakers picked by hand after the Stop
  pulled-a-chosen-streaming  as pulled-a-stop, with the speakers picked by hand before the Stop
  pulled-a-second-pair       as pulled-a-stop, with another pair plugged in first, one the system prefers
  pulled-b-never         AudioSync open and never streamed, pulled out, plugged in
  pulled-b-just-stopped  pulled out right after a Stop, plugged in
  pulled-b-earlier       streamed in the run before, this one open and idle, pulled out, plugged in

With an empty --app the same steps run without AudioSync.
"""

import argparse
import collections
import os
import re
import shutil
import subprocess
import sys
import time
import traceback

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from remote import wait  # noqa: E402
from system_volume_proof import RECEIVER, SILENT_BELOW, Linux, Recording, clock, until  # noqa: E402

TAKES = int(os.environ.get("TAKES", "10"))
OWN = "audiosync-silent"
SHORT = {"proof-speakers": "speakers", "proof-headphones": "headphones", OWN: "SILENT", None: "none",
         "proof-headphones-2": "second_pair"}
MANAGER_STATE = os.path.join(os.environ["XDG_STATE_HOME"], "wireplumber")


class Rest:
    def __init__(self, host, options):
        self.host, self.options, self.found = host, options, {}
        self.with_app = bool(options.app)
        self.manager = None
        host.ids["D"], host.recordings["D"] = "proof-headphones-2", Recording("D")

    def line(self, text):
        print(text, flush=True)
        with open(os.path.join(self.options.work, "rows.txt"), "a", encoding="utf-8") as out:
            out.write(text + "\n")

    def defaults(self):
        """The sink in use and the configured one, from the `default` metadata."""
        try:
            told = subprocess.run(["pw-metadata", "-n", "default", "0"], capture_output=True, text=True, timeout=3).stdout
        except subprocess.TimeoutExpired:
            # It waits for the metadata, which is the session manager's and not there right after its start.
            return None, None
        keys = dict(re.findall(r"key:'(default\.(?:configured\.)?audio\.sink)' value:'\{\s*\"name\":\s*\"([^\"]+)\"", told))
        return keys.get("default.audio.sink"), keys.get("default.configured.audio.sink")

    def sinks(self):
        return [line.split()[1] for line in self.host.pactl("list", "short", "sinks").splitlines()]

    def read(self, tag):
        there = [name for name, sink in self.host.ids.items() if sink in self.sinks()]
        levels = {name: self.host.recordings[name].level(1.0) for name in there}
        heard = "+".join(SHORT[self.host.ids[name]] for name in there if levels[name] > SILENT_BELOW) or "NOTHING"
        if not until(10, lambda: self.defaults()[0]):
            print(f"{clock()} {tag}: no default told", flush=True)
        use, configured = (SHORT.get(sink, sink) for sink in self.defaults())
        self.found[tag] = (use, configured, heard)
        told = " ".join(f"{SHORT[self.host.ids[name]]}={level:.1f}" for name, level in levels.items())
        print(f"{clock()} {tag}: in use {use}, configured {configured}, heard {heard} ({told})", flush=True)

    def remembered(self, tag):
        """What the session manager keeps on disk, in the order it falls back."""
        try:
            with open(os.path.join(MANAGER_STATE, "default-nodes"), encoding="utf-8") as kept:
                print(f"kept {tag}: " + "; ".join(line.strip() for line in kept if "sink" in line), flush=True)
        except OSError as error:
            print(f"kept {tag}: {error}", flush=True)

    def make(self, sink, props):
        subprocess.run(["pw-cli", "create-node", "adapter", f"{{ factory.name=support.null-audio-sink node.name={sink} {props} "
                        "object.linger=true }"], check=True, capture_output=True, timeout=20)

    def plug_second(self):
        host, sink = self.host, self.host.ids["D"]
        self.make(sink, f'device.id=9005 device.form-factor=headphone priority.session=1100 priority.driver=1100 '
                        f'node.description="{sink}" media.class=Audio/Sink monitor.channel-volumes=true audio.position=[FL FR]')
        if not until(5, lambda: sink in self.sinks()):
            raise RuntimeError(f"{sink} did not come")
        host.recorders["D"] = host.record(host.recordings["D"], sink)

    def choose_speakers(self):
        self.host.set_default(self.host.ids["A"])
        time.sleep(3)
        self.read("chosen")

    def new_manager(self):
        """The session manager started again with nothing remembered, then the outputs, as at a computer's start: it never
        links one that outlived the manager before it."""
        host = self.host
        host.player.kill()
        host.player.wait(10)
        for recorder in host.recorders.values():
            recorder.kill()
            recorder.wait(10)
        there = host.nodes()
        for name in (*host.ids.values(), "proof-mic"):
            if name in there:
                host.remove(name)
        subprocess.run(["pkill", "-x", "wireplumber"], check=False)
        if self.manager:
            self.manager.wait(10)
        until(5, lambda: subprocess.run(["pgrep", "-x", "wireplumber"], stdout=subprocess.DEVNULL).returncode != 0)
        shutil.rmtree(MANAGER_STATE, ignore_errors=True)
        with open(os.path.join(self.options.work, "wireplumber.out"), "ab") as out:
            self.manager = subprocess.Popen(["wireplumber"], stdout=out, stderr=out)
        time.sleep(2)
        a = host.ids["A"]
        self.make("proof-mic", "media.class=Audio/Source/Virtual audio.position=[MONO]")
        self.make(a, f'{os.environ["REAL_SPEAKERS"]} node.description="{a}" media.class=Audio/Sink monitor.channel-volumes=true '
                     "audio.position=[FL FR]")
        if not until(15, lambda: self.defaults()[0] == a):
            raise RuntimeError(f"the speakers are not the default after the session manager's start: {self.defaults()}")
        host.recorders["A"] = host.record(host.recordings["A"], a)
        host.plug("C")
        time.sleep(1)

    def open(self):
        if self.with_app:
            self.host.start()
        time.sleep(3)

    def stream(self):
        """The whole system to the network speaker, until the default has moved."""
        if not self.with_app:
            time.sleep(6)
            return
        speaker = wait("the receiver", 60, lambda: self.host.speaker(RECEIVER))
        if not speaker.get("on"):
            self.host.turn(RECEIVER, True)
            wait("the receiver on", 60, lambda: (self.host.speaker(RECEIVER) or {}).get("on"))
        self.host.stream(True)
        if not until(20, lambda: self.defaults()[0] == OWN):
            raise RuntimeError(f"the default did not move for the stream: {self.defaults()}")
        time.sleep(3)

    def stop(self):
        if self.with_app:
            self.host.stream(False)

    def leave(self):
        if self.host.app:
            self.host.end_app()
            self.host.app = None
            if os.path.exists(self.host.log):
                name = f"app-{self.options.rows}-{self.host.starts:02}.log"
                shutil.copy(self.host.log, os.path.join(self.options.work, name))

    def take(self, row):
        host, c = self.host, self.host.ids["C"]
        self.leave()
        if self.with_app:
            host.fresh({"version": 3, "show_virtual_devices": True, "master_volume": 100,
                        "outputs": {host.ids["A"]: {"enabled": False, "volume": 100, "delay_ms": 0}}})
        self.new_manager()
        for name, level in (("A", 0.7), ("C", 0.4)):
            host.set_mute(host.ids[name], False)
            host.set_volume(host.ids[name], level)
        host.play_again()
        host.set_default(c)
        time.sleep(3)
        self.read("picked")
        if self.found["picked"] != ("headphones", "headphones", "headphones"):
            host.save_state("the headphones before the row", tag="picked")
            raise RuntimeError(f"the headphones were not in use before the row: {self.found['picked']}")
        self.open()
        if row == "pulled-b-earlier":
            self.stream()
            self.stop()
            time.sleep(3)
            self.leave()
            time.sleep(2)
            self.open()
        elif row != "pulled-b-never":
            self.stream()
        if row == "pulled-b-just-stopped":
            self.stop()
            time.sleep(0.5)
        else:
            self.read("before")
        host.unplug("C")
        time.sleep(4)
        self.read("pulled")
        if row.startswith("pulled-a"):
            if row == "pulled-a-chosen-streaming":
                self.choose_speakers()
            self.stop()
            time.sleep(4)
            self.read("stopped")
            if row == "pulled-a-chosen-after":
                self.choose_speakers()
            if row == "pulled-a-second-pair":
                self.plug_second()
                time.sleep(5)
                self.read("second_pair_in")
            if row == "pulled-a-quit":
                self.leave()
                time.sleep(3)
                self.read("quit")
        else:
            time.sleep(6)
            self.read("pulled_10_s")
        self.remembered("before the return")
        host.plug("C")
        time.sleep(5)
        self.read("back")
        self.remembered("after the return")

    def run(self, row):
        counts, lost = collections.OrderedDict(), 0
        build = os.environ.get("BUILD", "?")[:9]
        self.host.only_a_and_c()
        if self.with_app:
            self.host.start_receiver()
        for number in range(1, TAKES + 1):
            self.found = {}
            print(f"--- {row} take {number}", flush=True)
            try:
                self.take(row)
            except (Exception, SystemExit) as error:  # noqa: BLE001 - one take lost is not the row
                traceback.print_exc()
                lost += 1
                self.line(f"LOST build={build} row={row} take={number} {str(error)[:160]}")
                if lost == number == 3:
                    break
                continue
            for tag, seen in self.found.items():
                counts.setdefault(tag, collections.Counter())[seen] += 1
        self.leave()
        for tag, seen in counts.items():
            for (use, configured, heard), times in seen.most_common():
                self.line(f"CASE build={build} row={row} at={tag} in_use={use} configured={configured} heard={heard} n={times}")
        self.line(f"DONE build={build} row={row} takes={TAKES} lost={lost}")
        return 1 if lost > 2 else 0


def main():
    if os.environ.get("GITHUB_ACTIONS") != "true":
        print("linux_putback.py changes the default output: CI runners only", file=sys.stderr)
        return 2
    parser = argparse.ArgumentParser()
    for name in ("a", "c", "work", "rows"):
        parser.add_argument(f"--{name}", required=True)
    for name in ("b", "app", "receiver"):
        parser.add_argument(f"--{name}", default="")
    parser.add_argument("--monitor-before-volume", action="store_true")
    parser.add_argument("--new-rules", action="store_true")
    options = parser.parse_args()
    options.b = ""
    return Rest(Linux(options), options).run(options.rows)


if __name__ == "__main__":
    try:
        code = main()
    except SystemExit as stop:
        print(stop, file=sys.stderr)
        code = 1
    sys.stdout.flush()
    sys.stderr.flush()
    # The recording threads sit in blocking calls; they end with the process.
    os._exit(code)
