#!/usr/bin/env python3
"""What the sound card gets as the user unmutes the computer, for
.github/workflows/unmute-levels.yml, run by windows_system_volume.ps1 with
PROOF=unmute_levels.py. Windows only.

update_levels.py records an output by its loopback, which carries a muted
output's sound at full level. Here the Scream card's own stream, what Windows
hands the driver after the output's volume and mute, is recorded beside it:
ten unmutes without AudioSync, ten under 0.9.4, and twenty under the new build,
by the mute key and by the volume key. Each time the player pauses a moment
before the next mute, as between two songs.

PASS: from 0.3 s before an unmute to 1.5 s after it, the card and both network
speakers never play more than 1 dB over the level they settle at. A 20 ms burst
made on purpose has to show, or the run proves nothing. Exits 1 otherwise.
"""

import array
import bisect
import ctypes
import math
import os
import socket
import statistics
import struct
import subprocess
import sys
import tempfile
import time
import wave

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import update_levels  # noqa: E402
from update_levels import rig  # noqa: E402

now = rig.now
CARD_PORT, CARD_HEADER = 4010, 5
MUTE, DOWN, UP = 0xAD, 0xAE, 0xAF
BEFORE, AFTER, SETTLED = 0.3, 1.5, 1.0
LEVEL = 0.14
TIMES = 10
LIMIT_DB = 1.0


def record_card(path):
    """Each packet of the card's stream with when it came."""
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 1 << 22)
    sock.bind(("127.0.0.1", CARD_PORT))
    with open(path, "wb", buffering=0) as out:
        while True:
            packet = sock.recv(65536)
            if len(packet) > CARD_HEADER:
                out.write(struct.pack("<dI", now(), len(packet)) + packet)


def left_channel(packet):
    """The left samples of one packet, 1.0 at full scale."""
    width, channels = packet[1] // 8, packet[2]
    body, frame = packet[CARD_HEADER:], width * channels
    full = 1 << (8 * width - 1)
    return [int.from_bytes(body[at:at + width], "little", signed=True) / full
            for at in range(0, len(body) - frame + 1, frame)]


class Pieces:
    """Stamped pieces of one channel."""

    def __init__(self):
        self.when, self.sound = [], []

    def cut(self, start, end):
        first, last = bisect.bisect_left(self.when, start), bisect.bisect_left(self.when, end)
        return [sample for nth in range(first, last) for sample in self.sound_of(nth)]


class Card(Pieces):
    def __init__(self, path):
        super().__init__()
        with open(path, "rb") as file:
            data = file.read()
        at = 0
        while at + 12 <= len(data):
            when, size = struct.unpack_from("<dI", data, at)
            if at + 12 + size > len(data):
                break
            self.when.append(when)
            self.sound.append(data[at + 12:at + 12 + size])
            at += 12 + size

    def sound_of(self, nth):
        return left_channel(self.sound[nth])


class Loopback(Pieces):
    def __init__(self, path):
        super().__init__()
        size = 8 + 480 * 4
        with open(path, "rb") as file:
            while len(data := file.read(size)) == size:
                self.when.append(struct.unpack_from("<d", data)[0])
                self.sound.append(data[8:])

    def sound_of(self, nth):
        return array.array("f", self.sound[nth])


def peak(samples):
    return max(map(abs, samples), default=0.0)


def step(samples):
    """The largest jump from one sample to the next: a cut in a tone, which is heard as a click, is a large one."""
    return max((abs(b - a) for a, b in zip(samples, samples[1:])), default=0.0)


def db(value, over=rig.TONE_PEAK):
    return max(rig.SILENT, 20 * math.log10(value / over)) if value > 0 and over > 0 else rig.SILENT


def around(sound, at):
    """What one recording has around an unmute at `at`."""
    before, after = sound.cut(at - BEFORE, at), sound.cut(at, at + AFTER)
    settled = sound.cut(at + SETTLED, at + AFTER)
    level, every = peak(settled), before + after
    blocks = [peak(after[i:i + 240]) for i in range(0, len(after), 240)]
    limit = level * 10 ** (LIMIT_DB / 20)
    loud = [5 * nth for nth, block in enumerate(blocks) if block > limit]
    first = next((5 * nth for nth, block in enumerate(blocks) if block > level / 10), -1)
    return {"frames": len(after), "before": db(peak(before)), "level": db(level), "over": db(peak(every), level) if level else math.inf,
            "loud_until": loud[-1] + 5 if loud else 0, "first": first,
            "quiet": 5 * sum(1 for nth, block in enumerate(blocks) if 5 * nth >= first and block < level / 2),
            "step": step(every) / step(settled) if step(settled) else math.inf}


class Unmutes(update_levels.Update):
    def __init__(self, host, options):
        super().__init__(host, options)
        self.at = []
        self.card_file = os.path.join(tempfile.mkdtemp(), "card.raw")
        self.recorder = subprocess.Popen([sys.executable, "-I", "-u", os.path.abspath(__file__), "--card", self.card_file])

    def press(self, code):
        ctypes.windll.user32.keybd_event(code, 0, 1, 0)
        ctypes.windll.user32.keybd_event(code, 0, 3, 0)

    def silence(self, how):
        host = self.host
        if how == "itself":
            for sink in {host.default(), host.ids["A"]}:
                host.set_mute(sink, True)
            return
        if not host.muted(host.default()):
            self.press(MUTE)
            if not rig.until(2, lambda: host.muted(host.default())):
                raise RuntimeError("the mute key muted nothing")
        if how == "volume-key":
            time.sleep(0.5)
            self.press(DOWN)

    def unmute(self, how):
        host = self.host
        if how == "itself":
            for sink in {host.default(), host.ids["A"]}:
                host.set_mute(sink, False)
        else:
            self.press(MUTE if how == "mute-key" else UP)

    def turns(self, version, how):
        host, a = self.host, self.host.ids["A"]
        self.begin(f"{version} unmuted by {how}")
        for nth in range(1, TIMES + 1):
            self.silence(how)
            time.sleep(2.5)
            was = host.muted(a)
            at = now()
            self.unmute(how)
            if not rig.until(2, lambda: not host.muted(a)):
                raise RuntimeError(f"{how} did not unmute the output")
            took = now() - at
            time.sleep(2)
            self.at.append((f"{version}-{how}-{nth:02}", at))
            self.line(f"TURN what={version}-{how}-{nth:02} at={at:.3f} was_muted={was} unmuted_after_ms={1000 * took:.0f} "
                      f"a={100 * host.volume(a):.1f} a_db={host.volume_db(a):.2f} computer={100 * host.volume(host.default()):.1f}")
            host.tell_player("pause")
            time.sleep(0.5)
            host.tell_player("play")
            time.sleep(1.5)

    def without(self):
        """No AudioSync: what the card gets at 100 % and at LEVEL, a burst made on purpose, and ten unmutes."""
        host, a = self.host, self.host.ids["A"]
        self.begin("without AudioSync")
        host.set_default(a)
        self.line(f"OUTPUT {host.facts(a)}")
        host.set_mute(a, False)
        host.set_volume(a, 1.0)
        time.sleep(3)
        self.at.append(("plain-full", now()))
        time.sleep(2)
        host.set_volume(a, LEVEL)
        time.sleep(3)
        self.at.append(("plain-low", now()))
        self.line(f"LOW a_db={host.volume_db(a):.2f}")
        time.sleep(2)
        at = now()
        host.set_volume(a, 1.0)
        time.sleep(0.02)
        host.set_volume(a, LEVEL)
        self.at.append(("plain-burst", at))
        time.sleep(3)
        self.turns("without", "mute-key")

    def session(self, version, *ways):
        self.version = version
        self.begin(f"{version} start")
        self.open()
        self.play(version, "start")
        for how in ways:
            self.turns(version, how)
        self.leave()

    def run_case(self):
        self.begin("calibrate")
        self.calibrate()
        self.start_receivers()
        self.without()
        self.used_copy()
        self.computer()
        self.session("old", "itself")
        self.computer()
        self.begin("the update")
        self.update()
        self.session("new", "mute-key", "volume-key")

    def network(self, name, at):
        """The most a network speaker plays over the level it settles at, or None when it isn't heard."""
        if name not in self.heard:
            return None
        blocks = self.loud(name, at, at + 2)
        settled = statistics.median([level for when, level in blocks if when >= 1] or [rig.SILENT])
        return max(level for _, level in blocks) - settled if settled > rig.SILENT_BELOW else None

    def judge(self):
        self.begin("judging")
        card, loopback = Card(self.card_file), Loopback(os.environ["LOOPBACK_RAW"])
        if card.sound:
            self.line(f"CARD packets={len(card.sound)} header={card.sound[0][:CARD_HEADER].hex()}")
        for what, at in self.at:
            seen, heard = around(card, at), around(loopback, at)
            network = {name: self.network(name, at) for name in "RT"} if what.startswith(("old", "new")) else {}
            told = " ".join(f"{name}_{key}={value:.2f}" for name, found in (("card", seen), ("loopback", heard))
                            for key, value in found.items())
            told += "".join(f" {name}_over={'not heard' if over is None else f'{over:.2f}'}" for name, over in network.items())
            measured = seen["frames"] > 0.9 * 48000 * AFTER and seen["level"] > rig.SILENT_BELOW
            quiet = seen["over"] <= LIMIT_DB and all(over is None or over <= LIMIT_DB for over in network.values())
            if what == "plain-burst":
                quiet = not quiet
            verdict = "NOT_MEASURED" if not measured else "PASS" if quiet else "FAIL"
            self.failed |= verdict != "PASS"
            self.line(f"UNMUTE what={what} verdict={verdict} {told}")
            for name, sound in (("card", card), ("loopback", loopback)):
                samples = sound.cut(at - BEFORE, at + 0.7)
                with wave.open(os.path.join(self.host.options.work, f"{what}-{name}.wav"), "wb") as out:
                    out.setparams((1, 4, 48000, 0, "NONE", "not compressed"))
                    out.writeframes(array.array("i", [round(max(-1.0, min(1.0, s)) * (2 ** 31 - 1)) for s in samples]).tobytes())
        self.failed |= len(self.at) != 3 + 4 * TIMES


if __name__ == "__main__":
    if sys.argv[1:2] == ["--card"]:
        record_card(sys.argv[2])
    # The recorder of the loopback is a process of its own and reads this.
    os.environ["LOOPBACK_RAW"] = os.path.join(tempfile.mkdtemp(), "loopback.raw")
    update_levels.Update = Unmutes
    code = update_levels.main()
    sys.stdout.flush()
    sys.stderr.flush()
    # The recording threads sit in blocking calls; they end with the process.
    os._exit(code)
