"""Windows' default output once the headphones its user picked are pulled out during a stream and come back after Stop.

The rows of system_volume_proof.py that start with win-. A is the computer's own speaker, C the headphones, taken away and
given back through the audio policy. At each step: the output Windows uses, and which outputs carry the music.

  win-back       AudioSync streams the whole system, C out, Stop, C in; every second take quits AudioSync before C is back
  win-back-none  the same steps without AudioSync

The probes run without AudioSync, with the defaults it sets set here: what Windows does with an output named as the
default while it is away. S is the output AudioSync moves the default to.

  win-probe-now    S, C out, A, C in       what AudioSync does today
  win-probe-first  S, C out, C, A, C in    the absent C named, then A
  win-probe-after  S, C out, A, C, C in    A, then the absent C named
"""

import collections
import os
import shutil
import time
import traceback

from remote import wait
from system_volume_proof import RECEIVER, SILENT_BELOW, clock, until

SHORT = {"A": "speakers", "C": "headphones"}
NAMED = {"win-probe-now": "A", "win-probe-first": "CA", "win-probe-after": "AC"}


class Rest:
    def __init__(self, host, options):
        self.host, self.options, self.found = host, options, {}
        self.with_app = options.rows == "win-back"
        self.build = ("0.9.4" if options.update_to else "built") if self.with_app else "none"
        self.there = True

    def line(self, text):
        print(text, flush=True)
        with open(os.path.join(self.options.work, "rows.txt"), "a", encoding="utf-8") as out:
            out.write(text + "\n")

    def in_use(self):
        default = self.host.default()
        return "none" if default is None else next((SHORT[n] for n, sink in self.host.ids.items() if sink == default), "SILENT")

    def read(self, tag):
        levels = {name: self.host.played(name, 1.0) for name, _ in self.host.recorders}
        heard = "+".join(SHORT[name] for name in sorted(levels) if levels[name] > SILENT_BELOW) or "NOTHING"
        self.found[tag] = (self.in_use(), heard)
        told = " ".join(f"{SHORT[name]}={level:.1f}" for name, level in sorted(levels.items()))
        print(f"{clock()} {tag}: in use {self.found[tag][0]}, heard {heard} ({told})", flush=True)

    def out(self):
        self.host.unplug("C")
        self.there = False

    def back(self, record=True):
        self.host.plug("C", record=record)
        self.there = True

    def name(self, which):
        """The output set as the default, whatever Windows says to it."""
        try:
            self.host.set_default(self.host.ids[which])
            print(f"named {SHORT[which]}: accepted", flush=True)
        except Exception as error:  # noqa: BLE001 - a refusal is the answer
            print(f"named {SHORT[which]}: refused, {error}", flush=True)
            self.found[f"refused_{SHORT[which]}"] = ("refused", str(error)[-40:].replace(" ", "_"))
        time.sleep(1)
        self.found[f"named_{SHORT[which]}"] = (self.in_use(), "-")

    def picked(self):
        host, a, c = self.host, self.host.ids["A"], self.host.ids["C"]
        if host.app:
            host.quit()
        if not self.there:
            self.back(record=False)
        if self.with_app:
            host.fresh({"version": 3, "show_virtual_devices": False, "master_volume": 100,
                        "outputs": {a: {"enabled": False, "volume": 100, "delay_ms": 0}}})
        host.start_recorders()
        for sink, level in ((a, 0.7), (c, 0.4)):
            host.set_mute(sink, False)
            host.set_volume(sink, level)
        host.set_default(a)
        time.sleep(1)
        host.set_default(c)
        host.play_again()
        time.sleep(4)
        self.read("picked")
        if self.found["picked"] != ("headphones", "headphones"):
            raise RuntimeError(f"the headphones were not in use before the row: {self.found['picked']}")
        # Its recorder is an app on the cable, whose other output AudioSync then leaves alone.
        host.stop_recorders("C")

    def take(self, quits):
        host = self.host
        self.picked()
        if self.with_app:
            host.start()
            speaker = wait("the receiver", 60, lambda: host.speaker(RECEIVER))
            if not speaker.get("on"):
                host.turn(RECEIVER, True)
                wait("the receiver on", 60, lambda: (host.speaker(RECEIVER) or {}).get("on"))
            host.stream(True)
            if not until(20, lambda: self.in_use() == "SILENT"):
                raise RuntimeError(f"the default did not move for the stream: {self.in_use()}")
        time.sleep(5)
        self.read("before")
        self.out()
        time.sleep(4)
        self.read("pulled")
        if self.with_app:
            host.stream(False)
        time.sleep(4)
        self.read("stopped")
        if quits:
            if self.with_app:
                self.found["quit_by"] = (host.quit_as_a_person(), "-")
                if os.path.exists(host.log):
                    shutil.copy(host.log, os.path.join(self.options.work, f"app-{self.options.rows}-{host.starts:02}.log"))
            time.sleep(3)
            self.read("quit")
        self.back()
        time.sleep(6)
        self.read("back")

    def probe(self, names):
        host = self.host
        self.picked()
        host.set_default(host.others()[0])
        time.sleep(2)
        self.read("before")
        self.out()
        time.sleep(2)
        self.read("pulled")
        for which in names:
            self.name(which)
        time.sleep(2)
        self.read("stopped")
        self.back()
        time.sleep(6)
        self.read("back")

    def run(self, row):
        counts, lost, takes = collections.OrderedDict(), 0, 5 if row in NAMED else 10
        print(f"outputs beside A and C: {len(self.host.others())}", flush=True)
        if self.with_app:
            self.host.start_receiver()
        for number in range(1, takes + 1):
            self.found, quits = {}, row not in NAMED and number % 2 == 0
            print(f"--- {row} take {number}{' with a quit' if quits else ''}", flush=True)
            try:
                self.probe(NAMED[row]) if row in NAMED else self.take(quits)
            except (Exception, SystemExit) as error:  # noqa: BLE001 - one take lost is not the row
                traceback.print_exc()
                lost += 1
                self.line(f"LOST build={self.build} row={row} take={number} {str(error)[:160]}")
                if lost == number == 3:
                    break
                continue
            for tag, seen in self.found.items():
                counts.setdefault((quits, tag), collections.Counter())[seen] += 1
        if self.host.app:
            self.host.quit()
        if not self.there:
            self.back(record=False)
        for (quits, tag), seen in counts.items():
            for (use, heard), times in seen.most_common():
                self.line(f"CASE build={self.build} row={row}{' quit' if quits else ''} at={tag} in_use={use} heard={heard} n={times}")
        self.line(f"DONE build={self.build} row={row} takes={takes} lost={lost}")
        return 1 if lost > 2 else 0
