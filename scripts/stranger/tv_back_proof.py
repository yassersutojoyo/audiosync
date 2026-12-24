#!/usr/bin/env python3
"""A TV that is away for a minute and comes back while the music plays, as when
the router it hangs on restarts, for .github/workflows/tv-back-proof.yml. Run
by linux_tv_back.sh and windows_tv_back.ps1.

The installed app plays the computer's sound on a fake TV (heard_cast) and a
fake AirPlay speaker (stranger_rx), each behind a network of its own, and is
driven by its phone page only. The TV's side goes dark, with no goodbye and no
closed connection, while the computer's own link and the speaker's stay up:

  1a  the TV was playing
  1b  the music had paused for a minute and Auto-disconnect let the TV go: the
      start as it plays again, which nobody clicked, finds no answer three
      times, and the music goes on
  2   as 1b, and another app runs on the TV when it is back; later that app
      ends and new sound starts
  3   as 1b, and the user switches the TV off before it is back

In rows 1b to 3 the music plays again right after the TV went dark; from then
on it never stops.

Three more rows leave the network alone and have the TV as the only speaker
on, with the computer at half its volume:

  4   somebody opens a film app on the TV while it plays and turns it up, and
      closes it later; then new sound starts
  5   somebody presses Stop on the TV's remote; then new sound starts
  6   as 4, with another input in place of the app, after the TV said so once
      by mistake

How often the TV was asked is counted outside the app: the connections this
computer tries to open to it. Standard library only.
"""

import argparse
import json
import math
import os
import shutil
import socket
import statistics
import subprocess
import sys
import threading
import time
import urllib.parse

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from remote import wait  # noqa: E402
from system_volume_proof import WINDOWS, Linux, make_windows, now  # noqa: E402

TV, SPEAKER = "Rig TV", "Stranger Receiver"
AWAY_S = 60
PAUSE_S = 4.0
RELEASED_S = 100
# Sound lasts after five seconds (S481), and the pause between two tries is
# ten at most (C80, C81); then the TV starts its app and the stream.
LASTING_S, JOIN_S = 5.0, 20.0
SETTLED_S = 10.0
GIVE_UP_S = 60.0
LEFT_ALONE_S = 25.0
HOLE_MS = 20
LOUDER_DB = 0.5
FAILED = "Cast: connecting failed"
TAKEN = {"4": "film", "5": "home", "6": "input"}
HEARD_AGAIN_S = 1.5


def joined(loud, since):
    """When the last unbroken stretch of sound began, and how long it is so far."""
    began = last = None
    for at, _ in loud:
        if at < since:
            continue
        if last is None or at - last > 1.0:
            began = at
        last = at
    return began, (last - began if began else 0.0)


class Tv:
    def __init__(self, command, path):
        self.path = path
        with open(path, "w", encoding="utf-8") as out:
            self.program = subprocess.Popen(command, shell=True, stdin=subprocess.PIPE, stdout=out,
                                            stderr=subprocess.STDOUT, text=True)
        wait("the fake TV", 30, lambda: "listening on" in self.read())

    def read(self):
        with open(self.path, encoding="utf-8", errors="replace") as log:
            return log.read()

    def tell(self, line):
        self.program.stdin.write(line + "\n")
        self.program.stdin.flush()

    def told(self, kind, since):
        """(unix seconds, the rest) of each whole line of this kind."""
        rows = (line.split() for line in self.read().split("\n")[:-1])
        found = ((int(row[1]) / 1000, row[2:]) for row in rows if len(row) > 2 and row[0] == kind)
        return [(at, rest) for at, rest in found if at >= since]

    def loud(self, since):
        """(unix seconds, dB) of each tenth of a second with the music in it."""
        levels = ((at, float(rest[0]), float(rest[1])) for at, rest in self.told("heard", since))
        return [(at, 20 * math.log10(peak * volume)) for at, peak, volume in levels if peak > 0.01 and volume > 0]

    def changed(self, since):
        """What a watcher would see: starts and stops of an app."""
        return [rest[0] for _, rest in self.told("message", since) if rest[0] in ("LAUNCH", "LOAD", "STOP")]

    def end(self):
        self.program.stdin.close()
        try:
            self.program.wait(15)
        except subprocess.TimeoutExpired:
            self.program.kill()


DARK = """$to = @{ InterfaceIndex = (Find-NetRoute -RemoteIPAddress '%s' | Select-Object -First 1).InterfaceIndex; IPAddress = '%s' }
foreach ($try in 1..20) {
  Remove-NetNeighbor @to -Confirm:$false -ErrorAction SilentlyContinue
  New-NetNeighbor @to -LinkLayerAddress '02-00-00-00-00-01' -State Permanent -ErrorAction SilentlyContinue | Out-Null
  if ((Get-NetNeighbor @to -ErrorAction SilentlyContinue).LinkLayerAddress -eq '02-00-00-00-00-01') { exit 0 }
}
exit 1"""
LIT = """$to = @{ InterfaceIndex = (Find-NetRoute -RemoteIPAddress '%s' | Select-Object -First 1).InterfaceIndex; IPAddress = '%s' }
Remove-NetNeighbor @to -Confirm:$false -ErrorAction SilentlyContinue
if ((Get-NetNeighbor @to -ErrorAction SilentlyContinue).LinkLayerAddress -eq '02-00-00-00-00-01') { exit 1 }"""


def set_link(address, up):
    """The TV's side of the network. Linux: the link behind the bridge. Windows:
    a wrong hardware address for the TV, so that nothing sent to it arrives."""
    if WINDOWS:
        command = ["pwsh", "-NoProfile", "-Command", (LIT if up else DARK) % (address, address)]
    else:
        command = ["sudo", "ip", "-n", "rig-tv", "link", "set", "eth0", "up" if up else "down"]
    subprocess.run(command, check=True, timeout=60)


def answers(address):
    try:
        socket.create_connection((address, 8009), 2).close()
        return True
    except OSError:
        return False


class Asks:
    """The connections this computer tries to open to the TV, by their local port."""

    def __init__(self, address):
        self.peer = f"{address}:8009"
        self.command = ["netstat", "-n", "-p", "tcp"] if WINDOWS else ["ss", "-Htn", "state", "syn-sent"]
        self.found = {}
        self.stopped = threading.Event()
        threading.Thread(target=self.watch, daemon=True).start()

    def watch(self):
        while not self.stopped.wait(0.25):
            told = subprocess.run(self.command, capture_output=True, text=True, timeout=30, check=False).stdout
            for words in map(str.split, told.splitlines()):
                if WINDOWS and words[2:4] == [self.peer, "SYN_SENT"]:
                    self.found.setdefault(words[1], time.time())
                elif not WINDOWS and words[3:4] == [self.peer]:
                    self.found.setdefault(words[2], time.time())

    def since(self, at):
        return sum(first >= at for first in list(self.found.values()))


class Home:
    def __init__(self, options):
        self.options = options
        self.host = (make_windows()[0] if WINDOWS else Linux)(options)
        if WINDOWS and not set(options.rows.split(",")) & set(TAKEN):
            self.host.stop_recorders()
        self.host.start_receiver()
        self.speaker = self.host.recordings["R"]
        self.tv = None
        # The computer by itself, with no speaker on: its music as recorded, its loudest block, and its level as heard.
        self.recorded = self.loudest = self.alone = None

    def row_of(self, name):
        return next((s for s in (self.host.state() or {}).get("speakers", []) if name in s["name"]), {})

    def set(self, name, **change):
        path = "/api/speakers/" + urllib.parse.quote(self.row_of(name)["id"], safe="")
        status, text = self.host.remote.call("POST", path, change)
        print(f"  {name} {change}: {status}", flush=True)
        if status >= 300:
            raise RuntimeError(f"{name} {change}: {status} {text}")

    def failures(self):
        with open(self.host.log, encoding="utf-8", errors="replace") as log:
            return log.read().count(FAILED)

    def music(self, plays):
        if WINDOWS:
            self.host.tell_player("play" if plays else "pause")
        elif plays:
            self.host.play_again()
        else:
            self.host.player.kill()

    def new_sound(self):
        """Quiet for long enough that what comes next is new sound; when it began."""
        self.music(False)
        time.sleep(PAUSE_S)
        self.music(True)
        return time.time()

    def start(self, tag, lets_go, only_tv=False):
        host, computer = self.host, self.options.a
        # A take that broke off may have left the TV dark.
        set_link(self.options.tv_address, True)
        # Master at 100%: below it, the first start folds it into the computer's own volume (S502).
        host.fresh({"version": 3, "show_virtual_devices": not WINDOWS, "master_volume": 100,
                    "release_when_quiet": lets_go, "release_minutes": 1,
                    "outputs": {computer: {"enabled": False, "volume": 100, "delay_ms": 0}}})
        host.set_mute(computer, False)
        host.set_volume(computer, 0.5 if only_tv else 1.0)
        host.set_default(computer)
        self.tv = Tv(self.options.tv, os.path.join(self.options.work, f"tv-{tag}.log"))
        self.tv.tell("announce")
        self.music(True)
        host.start()
        system = wait("the computer's sound", 30,
                      lambda: next((s for s in (host.state() or {}).get("sources", []) if s["kind"] == "system"), None))
        host.remote.call("POST", "/api/source", {"id": system["id"]})
        if only_tv:
            time.sleep(5)
            recording, heard = host.recordings["A"], (now() - 3, now())
            self.recorded = statistics.median(recording.music(*heard) or [-150.0])
            self.loudest, self.alone = max(recording.span(*heard) or [-150.0]), host.played("A")
        for name, level in ((TV, 35),) if only_tv else ((TV, 35), (SPEAKER, 40)):
            wait(f"{name} in the list", 60, lambda name=name: self.row_of(name).get("available"))
            self.set(name, on=True)
            began = time.time()
            wait(f"{name} playing", 40, lambda name=name: self.tv.loud(began) if name == TV else self.steady() > -40)
            self.set(name, volume=level)
        # The start lead and the level reach the speakers.
        time.sleep(10)

    def steady(self):
        return statistics.median(self.speaker.music(now() - 3, now()) or [-150.0])

    def heard_from(self, since, steady, recording=None):
        """When the AirPlay speaker's music, or that of `recording`, was back after `since`, on the recording's clock, or None."""
        run = 0
        for at, music, _ in list((recording or self.speaker).tones):
            if at >= since - time.time() + now():
                run = run + 1 if music > steady - 1 else 0
                if run == 50:
                    return at - 0.5
        return None

    def wait_joined(self, since):
        """Seconds from `since` until the TV plays for good, or None."""
        while time.time() < since + GIVE_UP_S + SETTLED_S:
            began, seconds = joined(self.tv.loud(since), since)
            if seconds >= SETTLED_S:
                return began - since
            time.sleep(0.5)
        return None

    def stop(self, tag):
        host = self.host
        if host.app:
            try:
                for name in (TV, SPEAKER):
                    self.set(name, on=False)
                time.sleep(3)
            except (Exception, SystemExit) as error:  # noqa: BLE001 - the app may be what failed
                print(f"  not switched off: {error}", flush=True)
            host.end_app()
            host.app = None
            shutil.copy(host.log, os.path.join(self.options.work, f"app-{tag}.log"))
        if self.tv:
            self.tv.end()
            self.tv = None


def measure(home, row, tag):
    """The numbers of one take, and what in them is wrong."""
    waits = row != "1a"
    home.start(tag, waits)
    tv, address = home.tv, home.options.tv_address
    before = statistics.median([db for _, db in tv.loud(time.time() - 3)] or [math.nan])
    steady = home.steady()
    if not before > -60 or steady < -40:
        raise RuntimeError(f"before the outage the TV plays at {before} dB, the speaker at {steady} dB")
    if waits:
        paused = time.time()
        home.music(False)
        wait("the TV let go", RELEASED_S, lambda: "STOP" in tv.changed(paused))
    # Its records are new, so the row stays in the list through the outage.
    tv.tell("announce")
    time.sleep(3)
    known = home.failures()
    set_link(address, False)
    tv.tell("quiet")
    away, off = time.time(), None
    if answers(address):
        raise RuntimeError("the TV still answers")
    asks, wrong = Asks(address), []
    try:
        start = now()
        if waits:
            sound = home.new_sound()
            start = wait(f"{SPEAKER} after the pause", 20, lambda: home.heard_from(sound, steady))
        if row == "3":
            wait("the third failure", 50, lambda: home.failures() - known >= 3)
            home.set(TV, on=False)
            off = time.time()
        time.sleep(max(0.0, max(away + AWAY_S, (off or 0) + 10) - time.time()))
        shown, failures, asked = home.row_of(TV), home.failures() - known, asks.since(away)
        if waits and failures < 3:
            raise RuntimeError(f"{failures} starts failed in the outage, not three")
        tv.tell("app" if row == "2" else "free")
        time.sleep(0.5)
        # From before the link is up: the Windows command takes a second or two.
        back = time.time()
        set_link(address, True)
        tv.tell("announce")
        numbers = {"away_s": back - away, "failures": failures, "asked": asked,
                   "listed": bool(shown.get("available")), "said": (shown.get("notice") or "nothing").replace(" ", "_")}
        if row in ("2", "3"):
            time.sleep(LEFT_ALONE_S)
            shown = home.row_of(TV)
            numbers |= {"asked_back": asks.since(back), "says_back": (shown.get("notice") or "nothing").replace(" ", "_"),
                        "on": shown.get("on"), "disturbed": len(tv.changed(back))}
            wrong += ["played"] * bool(tv.loud(back)) + ["disturbed"] * bool(tv.changed(back))
        end = now()
        if row == "2":
            wrong += ["not_in_use"] * ("In use" not in (shown.get("notice") or "")) + ["off"] * (not shown.get("on"))
            tv.tell("free")
            time.sleep(1)
            back = home.new_sound()
        if row == "3":
            numbers |= {"asked_after_off": asks.since(off + 1), "connected": len(tv.told("connected", off))}
            wrong += [what for what in ("asked_after_off", "connected") if numbers[what]] + ["on"] * bool(shown.get("on"))
        else:
            seconds = home.wait_joined(back)
            loud = tv.loud(back)
            numbers["first_sound_s"] = math.nan if seconds is None else seconds
            if seconds is None:
                wrong.append("never_joined")
            else:
                level = statistics.median(db for at, db in loud if at > time.time() - 5)
                most = max(db for _, db in loud)
                numbers |= {"level_db": level - before, "most_db": most - before}
                wrong += ["late"] * (seconds > JOIN_S + (LASTING_S if row == "2" else 0))
                wrong += ["level"] * (abs(level - before) > LOUDER_DB) + ["louder"] * (most - before > LOUDER_DB)
            if row != "2":
                end = now()
    finally:
        asks.stopped.set()
    hole, lost = home.speaker.music_gap(start, end, steady), home.speaker.music_lost(start, end, steady)
    numbers |= {"speaker_s": end - start, "speaker_hole_ms": hole, "speaker_lost_ms": lost}
    wrong += ["hole"] * (hole >= HOLE_MS or lost >= 50)
    return numbers, wrong


def taken(home, row, tag):
    """The numbers of one take of rows 4 to 6, and what in them is wrong."""
    home.start(tag, False, only_tv=True)
    tv, host, computer = home.tv, home.host, home.host.recordings["A"]
    before = statistics.median([db for _, db in tv.loud(time.time() - 3)] or [math.nan])
    if not before > -60 or home.alone < -60 or host.played("A") > -60:
        raise RuntimeError(f"the TV plays at {before} dB, the computer alone at {home.alone} dB and now at {host.played('A')} dB")
    kept, wrong = {}, []
    if row == "6":
        mistaken = time.time()
        tv.tell("mistake")
        time.sleep(5)
        times = [mistaken] + [at for at, _ in tv.loud(mistaken)] + [time.time()]
        kept = {"mistake_gap_s": max(b - a for a, b in zip(times, times[1:])), "mistake_computer_db": host.played("A")}
        wrong += ["mistake_stopped_it"] * (kept["mistake_gap_s"] > 0.5 or bool(tv.changed(mistaken)))
        wrong += ["mistake_heard"] * (kept["mistake_computer_db"] > -60)
    took, start = time.time(), now()
    tv.tell(TAKEN[row])
    volumes = []
    while time.time() < took + LEFT_ALONE_S:
        volumes.append(host.volume(home.options.a))
        time.sleep(0.5)
    heard, shown = home.heard_from(took, home.recorded, computer), home.row_of(TV)
    said = any(f"{TV} stopped AudioSync" in notice for notice in (host.state() or {}).get("notices", []))
    sent = {rest[0] for _, rest in tv.told("message", took)} - {"CLOSE"}
    numbers = kept | {"computer_s": math.nan if heard is None else heard - start, "computer_db": host.played("A") - home.alone,
               "computer_most_db": max(computer.span(start, now()) or [math.nan]) - home.loudest,
               "computer_volume": max(volumes), "on": shown.get("on"), "notice": said,
               "says": (shown.get("notice") or "nothing").replace(" ", "_"), "sent": "+".join(sorted(sent)) or "nothing"}
    wrong += ["computer_not_heard"] * (heard is None or heard - start > HEARD_AGAIN_S)
    wrong += ["computer_level"] * (abs(numbers["computer_db"]) > LOUDER_DB or abs(numbers["computer_volume"] - 0.5) > 0.01)
    wrong += ["computer_louder"] * (numbers["computer_most_db"] > LOUDER_DB) + ["disturbed"] * bool(sent)
    if row != "5":
        wrong += ["off"] * (not shown.get("on")) + ["not_in_use"] * ("In use" not in (shown.get("notice") or "")) + ["notice"] * said
        tv.tell("home")
        time.sleep(5)
        wrong += ["came_back_early"] * bool(tv.changed(took))
    else:
        wrong += ["on"] * bool(shown.get("on")) + ["no_notice"] * (not said)
    back = home.new_sound()
    if row != "5":
        seconds = home.wait_joined(back)
        numbers["first_sound_s"] = math.nan if seconds is None else seconds
        if seconds is None:
            return numbers, wrong + ["never_joined"]
        loud = tv.loud(back)
        numbers |= {"level_db": statistics.median(db for at, db in loud if at > time.time() - 5) - before,
                    "most_db": max(db for _, db in loud) - before, "computer_after_db": host.played("A")}
        wrong += ["late"] * (seconds > JOIN_S + LASTING_S) + ["louder"] * (numbers["most_db"] > LOUDER_DB)
        wrong += ["level"] * (abs(numbers["level_db"]) > LOUDER_DB) + ["both_play"] * (numbers["computer_after_db"] > -60)
    else:
        time.sleep(JOIN_S)
        numbers["computer_after_db"] = host.played("A") - home.alone
        wrong += ["played"] * bool(tv.loud(back) or tv.changed(back)) + ["on_again"] * bool(home.row_of(TV).get("on"))
        wrong += ["computer_level_after"] * (abs(numbers["computer_after_db"]) > LOUDER_DB)
    return numbers, wrong


def main():
    if os.environ.get("GITHUB_ACTIONS") != "true":
        print("tv_back_proof.py changes volumes and the default output: CI runners only", file=sys.stderr)
        return 2
    parser = argparse.ArgumentParser()
    # The computer's own output, the installed app, and the commands that run the two receivers.
    for name in ("a", "app", "work", "receiver", "tv", "tv-address"):
        parser.add_argument(f"--{name}", required=True)
    parser.add_argument("--rows", default="1a,1b,2,3")
    parser.add_argument("--takes", type=int, default=3)
    # For a version that came before the rules: its numbers, with no verdict on the run.
    parser.add_argument("--report-only", action="store_true")
    parser.set_defaults(b="", c="", new_rules=True, only_receiver=True, monitor_before_volume=False)
    options = parser.parse_args()
    failed = False
    home = Home(options)
    with open(os.path.join(options.work, "rows.txt"), "a", encoding="utf-8") as out:
        for take in range(1, options.takes + 1):
            for row in options.rows.split(","):
                tag = f"{row}-{take}"
                print(f"{time.strftime('%H:%M:%S')} row {row}, take {take}", flush=True)
                try:
                    numbers, wrong = (taken if row in TAKEN else measure)(home, row, tag)
                    verdict = "FAIL" if wrong else "PASS"
                    told = " ".join(f"{k}={f'{v:.2f}' if isinstance(v, float) else v}" for k, v in numbers.items())
                    failed |= bool(wrong) and not options.report_only
                except (Exception, SystemExit) as error:  # noqa: BLE001 - the other takes still count
                    verdict, told, wrong, failed = "NOT_MEASURED", f"why={error}", [], True
                finally:
                    home.stop(tag)
                line = (f"ROW row={row} take={take} system={'windows' if WINDOWS else 'linux'} verdict={verdict} {told} "
                        f"wrong={'+'.join(wrong) or 'none'}")
                print(line, flush=True)
                out.write(line + "\n")
                out.flush()
    return 1 if failed else 0


if __name__ == "__main__":
    code = main()
    sys.stdout.flush()
    sys.stderr.flush()
    # The recording threads sit in blocking calls; they end with the process.
    os._exit(code)
