"""Windows' default output once the headphones its user picked are pulled out during a stream and come back after Stop.

The rows of system_volume_proof.py that start with win-. A is the computer's own speaker, C the headphones, taken away and
given back through the audio policy. At each step: the output Windows uses, and which outputs carry the music.

  win-back       AudioSync streams the whole system, C out, Stop, C in; every second take quits AudioSync before C is back
  win-back-none  the same steps without AudioSync
  win-picked     as win-back with no quit, and the user picks A, every second take S, after Stop and before C is back
  win-level      win-back with C a second Scream card, whose own slider is read at each step: at 30 % before the stream,
                 and last played through AudioSync at 80 %. The music plays on through the stream.
  win-level-moved  the same with C's row at 50, which a newer AudioSync folds into the slider; then the user moves Master
                 to 45 and the row to 80 in the stream, and Master to 90 once C is out

The probes run without AudioSync, with the defaults it sets set here for the console role as it does, and then what the
user picks before C is back, set for every role as the Sound settings do. S is the output AudioSync moves the default to.

  win-probe-first-uA, -uS   S, C out, the absent C named, A, the user picks A, or S, C in
  win-probe-after-uA, -uS   S, C out, A, the absent C named, the user picks A, or S, C in
  win-probe-user-uA, -uS    AudioSync never there: C out, the user picks A, or S, C in

With run 51431096825, which named every role and had no pick: C was used again after both orders, and not after A alone.
"""

import collections
import os
import shutil
import time
import traceback
import urllib.parse

from remote import wait
from system_volume_proof import RECEIVER, SILENT_BELOW, clock, until

SHORT = {"A": "speakers", "C": "headphones"}
NAMED = {f"win-probe-{how}-u{pick}": (named, pick) for how, named in (("first", "CA"), ("after", "AC"), ("user", ""))
         for pick in "AS"}


class Rest:
    def __init__(self, host, options):
        self.host, self.options, self.found = host, options, {}
        self.with_app = options.rows not in NAMED and options.rows != "win-back-none"
        self.build = ("0.9.4" if options.update_to else "built") if self.with_app else "none"
        self.there = True

    def line(self, text):
        print(text, flush=True)
        with open(os.path.join(self.options.work, "rows.txt"), "a", encoding="utf-8") as out:
            out.write(text + "\n")

    def in_use(self):
        """Windows' console default, and its multimedia one where that is another."""
        names = {sink: SHORT[name] for name, sink in self.host.ids.items()} | {None: "none"}
        console, multimedia = (names.get(self.host.default(role), "SILENT") for role in (0, 1))
        return console if console == multimedia else f"{console}/{multimedia}"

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

    def name(self, sink, tag, roles):
        """The output set as the default, whatever Windows says to it."""
        try:
            self.host.set_default(sink, roles)
        except Exception as error:  # noqa: BLE001 - a refusal is the answer
            print(f"{tag}: refused, {error}", flush=True)
            self.found[f"refused_{tag}"] = ("refused", str(error)[-40:].replace(" ", "_"))
        time.sleep(1)
        self.found[tag] = (self.in_use(), "-")
        print(f"{tag}: in use {self.in_use()}", flush=True)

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
            # Music in C at the start is another app on the cable, which a newer AudioSync then doesn't use.
            host.player.kill()
            host.player.wait(10)
            time.sleep(2)
            host.start()
            speaker = wait("the receiver", 60, lambda: host.speaker(RECEIVER))
            if not speaker.get("on"):
                host.turn(RECEIVER, True)
                wait("the receiver on", 60, lambda: (host.speaker(RECEIVER) or {}).get("on"))
            host.stream(True)
            if not until(20, lambda: self.in_use() == "SILENT"):
                raise RuntimeError(f"the default did not move for the stream: {self.in_use()}")
            host.play_again()
        time.sleep(5)
        self.read("before")
        self.out()
        time.sleep(4)
        self.read("pulled")
        if self.with_app:
            host.stream(False)
        time.sleep(4)
        self.read("stopped")
        if self.options.rows == "win-picked":
            pick = "S" if quits else "A"
            self.name({**host.ids, "S": host.others()[0]}[pick], "user_picked", range(3))
        elif quits:
            if self.with_app:
                self.found["quit_by"] = (host.quit_as_a_person(), "-")
                if os.path.exists(host.log):
                    shutil.copy(host.log, os.path.join(self.options.work, f"app-{self.options.rows}-{host.starts:02}.log"))
            time.sleep(3)
            self.read("quit")
        self.back()
        time.sleep(6)
        self.read("back")

    def sees(self, tag):
        """The output in use, C's own slider and mute, and how loud the music is in C."""
        host, c = self.host, self.host.ids["C"]
        own = f"{100 * host.volume(c):.0f}%{'_muted' if host.muted(c) else ''}" if self.there else "away"
        heard = host.played("C", 1.0) if self.there else SILENT_BELOW - 1
        self.found[tag] = (self.in_use(), f"{own}_{f'{heard:.1f}dB' if heard > SILENT_BELOW else 'not_heard'}")
        print(f"{clock()} {tag}: in use {self.found[tag][0]}, headphones {self.found[tag][1]}", flush=True)

    def level(self, quits, moved):
        host, a, c = self.host, self.host.ids["A"], self.host.ids["C"]
        if host.app:
            host.quit()
        if not self.there:
            self.back(record=False)
        for sink, level in ((a, 0.5), (c, 0.3)):
            host.set_mute(sink, False)
            host.set_volume(sink, level)
        kept = {} if moved else {"remembered": {c: 0.8}, "found": {}, "left": {c: host.volume(c)}}
        host.fresh({"version": 3, "show_virtual_devices": False, "master_volume": 100, "local_volumes": kept,
                    "outputs": {a: {"enabled": False, "volume": 100, "delay_ms": 0},
                                c: {"enabled": True, "volume": 50 if moved else 100, "delay_ms": 0}}})
        host.start_recorders()
        host.set_default(c)
        host.play_again()
        time.sleep(4)
        self.sees("found")
        if self.found["found"][0] != "headphones" or "not_heard" in self.found["found"][1]:
            raise RuntimeError(f"the headphones were not in use before the row: {self.found['found']}")
        host.start()
        speaker = wait("the receiver", 60, lambda: host.speaker(RECEIVER))
        if not speaker.get("on"):
            host.turn(RECEIVER, True)
            wait("the receiver on", 60, lambda: (host.speaker(RECEIVER) or {}).get("on"))
        host.stream(True)
        if not until(20, lambda: self.in_use() == "SILENT"):
            raise RuntimeError(f"the default did not move for the stream: {self.in_use()}")
        time.sleep(5)
        self.sees("streaming")
        if moved:
            row = next(s for s in host.state()["speakers"] if c in s["id"])
            path = "/api/speakers/" + urllib.parse.quote(row["id"], safe="")
            said = [host.remote.call("POST", "/api/master", {"volume": 45})[0], host.remote.call("POST", path, {"volume": 80})[0]]
            print(f"master to 45, the row to 80: {said}", flush=True)
            time.sleep(3)
            self.sees("moved")
        self.out()
        time.sleep(4)
        if moved:
            print(f"master to 90: {host.remote.call('POST', '/api/master', {'volume': 90})[0]}", flush=True)
            time.sleep(2)
        self.sees("pulled")
        host.stream(False)
        time.sleep(4)
        self.sees("stopped")
        if quits:
            self.found["quit_by"] = (host.quit_as_a_person(), "-")
            time.sleep(3)
        self.back()
        time.sleep(6)
        self.sees("back")
        if self.found["back"][0] != "headphones":
            host.set_default(c)
            time.sleep(4)
            self.sees("picked_by_hand")
        if os.path.exists(host.log):
            shutil.copy(host.log, os.path.join(self.options.work, f"app-{self.options.rows}-{host.starts:02}.log"))

    def probe(self, names, pick):
        host = self.host
        self.picked()
        sinks = {**host.ids, "S": host.others()[0]}
        if names:
            host.set_default(sinks["S"], (0, 1))
        time.sleep(2)
        self.read("before")
        self.out()
        time.sleep(2)
        self.read("pulled")
        for which in names:
            self.name(sinks[which], f"named_{SHORT[which]}", (0,))
        self.name(sinks[pick], "user_picked", range(3))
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
            print(f"--- {row} take {number}{(' picks S' if row == 'win-picked' else ' with a quit') if quits else ''}", flush=True)
            try:
                if row.startswith("win-level"):
                    self.level(quits, row == "win-level-moved")
                else:
                    self.probe(*NAMED[row]) if row in NAMED else self.take(quits)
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
                self.line(f"CASE build={self.build} row={row}{(' picks S' if row == 'win-picked' else ' quit') if quits else ''} at={tag} in_use={use} heard={heard} n={times}")
        self.line(f"DONE build={self.build} row={row} takes={takes} lost={lost}")
        return 1 if lost > 2 else 0
