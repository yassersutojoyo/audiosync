#!/usr/bin/env python3
"""How much later the PC's own output plays a sound than an AirPlay speaker,
with every delay at its default, for .github/workflows/output-latency.yml.
Run by windows_output_latency.ps1 on a clean Windows runner.

  output_latency.py --card ID --app EXE --work DIR --rx "COMMAND" --rx2 "COMMAND"
                    --rx-address A --rx2-address B --plan 48000:start*10,44100:resume*5

A player plays a train of bursts on the default output, as any app does. The
installed app captures it and plays it on the PC's own output (a Scream sound
card) and on a fake AirPlay speaker (latency_rx), switched on and off by its
phone page. Every time is Windows' performance counter in 100 ns:

  loop   the output's WASAPI loopback, by the capture time Windows gives each packet
  card   the Scream driver's own stream, by the moment it takes each packet
  rx     latency_rx: when the sender's sync packets say the burst is heard

The known answers, on the same machine:

  own    a burst this script plays on the card itself, with no AudioSync: where
         IAudioClock says it is played, against loop and card
  shift  a start read twice, the second time with 20 ms of AirPlay delay, which the PC's output waits: it must
         read 20 more
  late   a start read twice, the loopback recorder opened only between the two
  two    a start with a second receiver: both must play at once
  clock  the counter in the receivers' containers against this side's

One line per start goes to starts.csv. Standard library only.
"""

import argparse
import array
import collections
import csv
import ctypes
import json
import math
import os
import shutil
import socket
import statistics
import struct
import subprocess
import sys
import threading
import time
import urllib.parse

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from remote import Remote, pairing_code, wait  # noqa: E402

PORT, SCREAM_PORT, CLOCK_PORT = 18731, 4010, 7999
PEAK, LOUD, HUM = 0.5, 0.15, 0.01
# Uneven, so a gap near a whole period can't pass for a small one.
BURSTS_S, CYCLE_S, BURST_S, QUIET_S = (0.1, 0.9, 1.9), 3.0, 0.01, 0.2
SETTLE_S, MEASURE_S, HELPERS_S = 6.0, 9.0, 2.5
PAUSE_S = 15.0
SHIFT_MS = 20
AUDIO_CLIENT = "{1CB9AD4C-DBFA-4C32-B178-C2F568A703B2}"
RX = ("Latency One", "Latency Two")


def counter():
    count, frequency = ctypes.c_longlong(), ctypes.c_longlong()
    ctypes.windll.kernel32.QueryPerformanceCounter(ctypes.byref(count))
    ctypes.windll.kernel32.QueryPerformanceFrequency(ctypes.byref(frequency))
    return count.value * 10_000_000 // frequency.value


def guid(text):
    raw = (ctypes.c_byte * 16)()
    ctypes.windll.ole32.CLSIDFromString(ctypes.c_wchar_p(text), ctypes.byref(raw))
    return raw


def call(face, slot, *args):
    """Calls a COM method by its vtable slot."""
    kinds = [type(a) if isinstance(a, ctypes._SimpleCData) else ctypes.c_void_p for a in args]
    table = ctypes.cast(face, ctypes.POINTER(ctypes.POINTER(ctypes.c_void_p)))[0]
    result = ctypes.WINFUNCTYPE(ctypes.c_long, ctypes.c_void_p, *kinds)(table[slot])(face, *args)
    if result < 0:
        raise OSError(f"COM slot {slot}: 0x{result & 0xFFFFFFFF:08X}")
    return result


def create(cls, iid):
    ole32 = ctypes.windll.ole32
    ole32.CoInitializeEx(None, 0)
    face = ctypes.c_void_p()
    result = ole32.CoCreateInstance(guid(cls), None, 23, guid(iid), ctypes.byref(face))
    if result < 0:
        raise OSError(f"CoCreateInstance {cls}: 0x{result & 0xFFFFFFFF:08X}")
    return face


def devices():
    return create("{BCDE0395-E52F-467C-8E3D-C4579291692E}", "{A95664D2-9614-4F35-A746-DE8DB63617E6}")


def activate(sink, iid):
    device, face = ctypes.c_void_p(), ctypes.c_void_p()
    call(devices(), 5, ctypes.c_wchar_p(sink), ctypes.byref(device))
    call(device, 3, guid(iid), ctypes.c_ulong(23), ctypes.c_void_p(), ctypes.byref(face))
    return face


def default_id(enumerator):
    device, text = ctypes.c_void_p(), ctypes.c_void_p()
    call(enumerator, 4, ctypes.c_int(0), ctypes.c_int(0), ctypes.byref(device))
    call(device, 5, ctypes.byref(text))
    call(device, 2)
    found = ctypes.wstring_at(text)
    ctypes.windll.ole32.CoTaskMemFree(text)
    return found


def policy():
    # Undocumented, as windows_8ch_fold.ps1 has it.
    return create("{870AF99C-171D-4F9E-AF0D-E63DF40C2BC9}", "{F8679F50-850A-41CF-9C72-430F290290C8}")


def set_rate(sink, rate):
    """The output's rate, as the sound settings' Default Format does: 16-bit stereo, 32-bit float for the mix."""
    def form(bits, kind):
        block = 2 * bits // 8
        return struct.pack("<HHIIHHHHI", 0xFFFE, 2, rate, rate * block, block, bits, 22, bits, 3) + bytes(
            guid(f"{{0000000{kind}-0000-0010-8000-00AA00389B71}}"))

    call(policy(), 6, ctypes.c_wchar_p(sink), ctypes.create_string_buffer(form(16, 1)),
         ctypes.create_string_buffer(form(32, 3)))


def set_default(sink):
    for role in range(3):
        call(policy(), 13, ctypes.c_wchar_p(sink), ctypes.c_int(role))


def full_volume(sink):
    volume = activate(sink, "{5CDF2C82-841E-4546-9722-0CF74078229A}")
    call(volume, 7, ctypes.c_float(1.0), ctypes.c_void_p())
    call(volume, 14, ctypes.c_int(0), ctypes.c_void_p())


def mix_rate(client):
    form = ctypes.c_void_p()
    call(client, 8, ctypes.byref(form))
    head = ctypes.string_at(form, 16)
    channels, rate, bits = struct.unpack("<HI", head[2:8]) + struct.unpack("<H", head[14:16])
    if bits != 32:
        raise OSError("the mix format is not 32-bit float")
    return form, rate, channels


def open_stream(sink, flags):
    """A shared-mode client in the mix format, 100 ms of buffer."""
    client = activate(sink, AUDIO_CLIENT)
    form, rate, channels = mix_rate(client)
    call(client, 3, ctypes.c_int(0), ctypes.c_ulong(flags), ctypes.c_longlong(1_000_000), ctypes.c_longlong(0), form,
         ctypes.c_void_p())
    return client, rate, channels


def service(client, iid):
    face = ctypes.c_void_p()
    call(client, 14, guid(iid), ctypes.byref(face))
    return face


class Onsets:
    """Bursts found in a stream of frames whose marks say when a frame passed.

    A burst's time is its frame's distance from the marks within a second of
    it: `pick` turns their offsets into one."""

    def __init__(self, rate, pick):
        self.rate, self.pick = rate, pick
        self.restart()

    def restart(self):
        self.marks, self.waiting, self.loud, self.last = collections.deque(), [], None, None

    def mark(self, frame, at):
        if self.last is not None and abs(at - self.last[1] - (frame - self.last[0]) * 1e7 / self.rate) > 500_000:
            self.restart()
        self.last = (frame, at)
        self.marks.append((frame, at - frame * 1e7 / self.rate))
        while self.waiting and frame > self.waiting[0] + self.rate:
            burst = self.waiting.pop(0)
            while self.marks[0][0] < burst - self.rate:
                self.marks.popleft()
            offsets = [offset for at_frame, offset in self.marks if at_frame <= burst + self.rate]
            if len(offsets) < 100:
                continue
            at = self.pick(offsets) + burst * 1e7 / self.rate
            rough = statistics.quantiles(offsets, n=20)
            print(f"onset {at:.0f} {(rough[-1] - rough[0]) / 10:.0f}", flush=True)
        while not self.waiting and self.marks and self.marks[0][0] < frame - 2 * self.rate:
            self.marks.popleft()

    def look(self, first, samples, loud):
        """`samples` of one channel, whose first is the stream's frame `first`."""
        if not samples or max(max(samples), -min(samples)) < loud:
            return
        for index, sample in enumerate(samples):
            if abs(sample) >= loud:
                frame = first + index
                if self.loud is None or frame - self.loud > QUIET_S * self.rate:
                    self.waiting.append(frame)
                self.loud = frame


def listen(kinds):
    """Words on the standard input, handed to `kinds`; its end ends this helper."""
    def obey():
        for word in map(str.strip, sys.stdin):
            kinds(word)
        os._exit(0)

    threading.Thread(target=obey, daemon=True).start()


def play(sink):
    """The train on `sink`, or on the default output and moving with it as apps do.

    On a sink of its own it says where IAudioClock puts each burst. "close"
    leaves no stream open, "play" opens one."""
    wanted, enumerator = ["close"], devices()
    listen(lambda word: wanted.__setitem__(0, word))
    while True:
        while wanted[0] != "play":
            time.sleep(0.005)
        try:
            on = sink or default_id(enumerator)
            client, rate, channels = open_stream(on, 0)
            train = array.array("f")
            starts = [int(at * rate) for at in BURSTS_S]
            for frame in range(int(CYCLE_S * rate)):
                value = HUM * math.sin(2 * math.pi * 300 * frame / rate)
                for start in starts:
                    if start <= frame < start + int(BURST_S * rate):
                        value += PEAK * math.sin(2 * math.pi * 1000 * (frame - start) / rate)
                train.extend([value if channel < 2 else 0.0 for channel in range(channels)])
            train, whole, block = train.tobytes(), int(CYCLE_S * rate), 4 * channels
            first_loud = next(i for i in range(rate) if PEAK * math.sin(2 * math.pi * 1000 * i / rate) >= LOUD)
            render, size, latency = service(client, "{F294ACFC-3146-4483-A7BF-ADDCA7C260E2}"), ctypes.c_uint(), ctypes.c_longlong()
            call(client, 4, ctypes.byref(size))
            call(client, 5, ctypes.byref(latency))
            clock, frequency = service(client, "{CD63314F-3FBA-4A1B-812C-EF96358728E7}"), ctypes.c_ulonglong()
            call(clock, 3, ctypes.byref(frequency))
            print(f"moved {on} rate={rate} buffer={size.value} stream_latency_ms={latency.value / 1e4:.2f}", flush=True)
            onsets, wrote, planned, queued = Onsets(rate, statistics.median), 0, 0, []
            started = False
            while wanted[0] == "play" and (sink or default_id(enumerator)) == on:
                padding, data = ctypes.c_uint(), ctypes.c_void_p()
                call(client, 6, ctypes.byref(padding))
                frames = min(size.value - padding.value, whole - wrote % whole)
                if frames > 0:
                    call(render, 3, ctypes.c_uint(frames), ctypes.byref(data))
                    at = wrote % whole * block
                    ctypes.memmove(data, train[at:at + frames * block], frames * block)
                    call(render, 4, ctypes.c_uint(frames), ctypes.c_ulong(0))
                    wrote += frames
                if not started:
                    call(client, 10)
                    started = True
                if sink:
                    position, at = ctypes.c_ulonglong(), ctypes.c_ulonglong()
                    call(clock, 4, ctypes.byref(position), ctypes.byref(at))
                    while planned < wrote:
                        onsets.waiting += [planned + start + first_loud for start in starts]
                        planned += whole
                    call(client, 6, ctypes.byref(padding))
                    if position.value:
                        frame = position.value * rate / frequency.value
                        onsets.mark(frame, at.value)
                        queued.append((wrote - padding.value - frame) / rate * 1000)
                time.sleep(0.004)
            call(client, 11)
            for face in (clock, render, client):
                ctypes.WINFUNCTYPE(ctypes.c_ulong, ctypes.c_void_p)(
                    ctypes.cast(face, ctypes.POINTER(ctypes.POINTER(ctypes.c_void_p)))[0][2])(face)
            if queued:
                print(f"past_the_buffer_and_not_played_ms {statistics.median(queued):.1f}", flush=True)
        except OSError as error:
            print(f"player: {error}, opened again", flush=True)
            time.sleep(0.2)


def record_loopback(sink):
    """The card's loopback, by Windows' own capture time. "on" opens it, "off" closes it."""
    wanted = ["off"]
    listen(lambda word: wanted.__setitem__(0, word))
    while True:
        while wanted[0] != "on":
            time.sleep(0.01)
        try:
            client, rate, channels = open_stream(sink, 0x20000)
            capture = service(client, "{C8ADBD64-E71E-48A0-A4DE-185C395CD317}")
            call(client, 10)
            onsets, total = Onsets(rate, statistics.median), 0
            while wanted[0] == "on":
                data, frames, flags, at = ctypes.c_void_p(), ctypes.c_uint(), ctypes.c_ulong(), ctypes.c_ulonglong()
                if call(capture, 3, ctypes.byref(data), ctypes.byref(frames), ctypes.byref(flags), ctypes.c_void_p(),
                        ctypes.byref(at)) != 0:
                    time.sleep(0.004)
                    continue
                if not flags.value & 2:
                    samples = array.array("f", ctypes.string_at(data, frames.value * channels * 4))[0::channels]
                    onsets.look(total, samples, LOUD)
                call(capture, 4, frames)
                if not flags.value & 4:
                    onsets.mark(total, at.value)
                total += frames.value
            call(client, 11)
            for face in (capture, client):
                ctypes.WINFUNCTYPE(ctypes.c_ulong, ctypes.c_void_p)(
                    ctypes.cast(face, ctypes.POINTER(ctypes.POINTER(ctypes.c_void_p)))[0][2])(face)
        except OSError as error:
            print(f"loopback: {error}, opened again", flush=True)
            time.sleep(0.5)


def record_card():
    """What the Scream driver takes, as its datagrams come. They come in bunches, so the last of a bunch counts."""
    listen(lambda word: None)
    card = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    card.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 1 << 20)
    card.bind(("127.0.0.1", SCREAM_PORT))
    onsets, total = None, 0
    while True:
        packet = card.recv(65536)
        at = counter()
        rate = (44100 if packet[0] & 0x80 else 48000) * max(1, packet[0] & 0x7F)
        if packet[1] != 16:
            raise SystemExit(f"the card plays {packet[1]}-bit samples")
        if onsets is None or onsets.rate != rate:
            onsets, total = Onsets(rate, min), 0
            print(f"moved card rate={rate}", flush=True)
        samples = array.array("h", packet[5:])[0::packet[2]]
        onsets.look(total, samples, LOUD * 32768)
        total += len(samples)
        onsets.mark(total, at)


class Helper:
    """One of the above, or a receiver, in a process of its own, and what it said."""

    def __init__(self, command, note):
        self.onsets, self.lines, self.note = [], [], note
        self.process = subprocess.Popen(command, shell=isinstance(command, str), stdin=subprocess.PIPE,
                                        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        for line in self.process.stdout:
            words = line.split()
            if words[:1] == ["onset"]:
                self.onsets.append((int(words[1]), float(words[2])))
            elif words:
                self.lines.append(line.strip())
                self.note(line.strip())

    def tell(self, word):
        self.process.stdin.write(word + "\n")
        self.process.stdin.flush()

    def between(self, start, end):
        return [(at, rough) for at, rough in list(self.onsets) if start <= at < end]


def gaps(late, early):
    """The ms from each time of `early` to the nearest of `late`."""
    return [min(((a - b) / 1e4 for a, _ in late), key=abs) for b, _ in early] if late else []


def told(values):
    return f"{statistics.median(values):.2f}" if values else ""


def ms(seconds_at):
    return seconds_at * 10_000_000


class Rig:
    def __init__(self, options):
        self.options, self.app, self.remote = options, None, None
        self.data = os.path.join(os.environ["LOCALAPPDATA"], "AudioSync")
        self.log = os.path.join(os.environ["TEMP"], "audiosync-debug.log")
        self.launches = 0
        me = [sys.executable, "-I", "-u", os.path.abspath(__file__), "--helper"]

        def noted(name):
            return lambda line: self.note(f"  {name}: {line}")

        self.player = Helper([*me, "play"], noted("player"))
        self.own = Helper([*me, "play", options.card], noted("own"))
        self.loop = Helper([*me, "loop", options.card], noted("loop"))
        self.card = Helper([*me, "card"], noted("card"))
        self.rx = [Helper(command, noted(f"rx{number}")) for number, command in enumerate((options.rx, options.rx2), 1)]
        fields = ("label", "rate", "case", "launch", "first_on", "loop_open", "bursts", "loop_ms", "card_ms", "clock_ms",
                  "spread_ms", "two_ms", "trip_us", "set_ms")
        self.out = open(os.path.join(options.work, "starts.csv"), "w", encoding="utf-8", newline="")
        self.rows = csv.DictWriter(self.out, fields)
        self.rows.writeheader()
        # How much later than the card the clock says a sound plays, per rate and with the loopback open or
        # closed, from the script's own bursts.
        self.over = {}

    def note(self, line):
        line = f"{time.strftime('%H:%M:%S')} {line}"
        print(line, flush=True)
        with open(os.path.join(self.options.work, "result.txt"), "a", encoding="utf-8") as out:
            out.write(line + "\n")

    def tie(self, number, address):
        """The counter inside a receiver's container less this side's, by the shortest of 300 round trips."""
        asked = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        asked.settimeout(1)
        best = None
        for _ in range(300):
            before = counter()
            asked.sendto(b"?", (address, CLOCK_PORT))
            try:
                there = int(asked.recv(64))
            except socket.timeout:
                continue
            after = counter()
            if best is None or after - before < best[0]:
                best = (after - before, there - (before + after) / 2)
        if best is None:
            raise RuntimeError(f"receiver {number} never answered the clock question")
        self.note(f"CLOCK rx{number} counter_apart_ms={best[1] / 1e4:.4f} shortest_trip_ms={best[0] / 1e4:.4f}")

    def known(self, rate, times):
        """The script's own bursts on the card, with no AudioSync: the clock against the two recordings, every
        other time without the loopback, whose recorder could change how far ahead Windows fills the card."""
        for index in range(times):
            loop_open = index % 2 == 0
            self.loop.tell("on" if loop_open else "off")
            self.own.tell("play")
            time.sleep(1.5)
            start = counter()
            time.sleep(6)
            end = counter()
            time.sleep(HELPERS_S)
            self.own.tell("close")
            time.sleep(1.5)
            clock = self.own.between(start, end)
            loop = gaps(clock, self.loop.between(start, end)) if loop_open else []
            card = gaps(clock, self.card.between(start, end))
            self.note(f"OWN rate={rate} loop_open={int(loop_open)} bursts={len(clock)}/{len(loop)}/{len(card)} clock_after_loop_ms={told(loop)} "
                      f"clock_after_card_ms={told(card)} rough_us={told([rough for _, rough in clock])}")
            if card:
                self.over.setdefault((rate, loop_open), []).append(statistics.median(card))

    def state(self):
        status, text = self.remote.call("GET", "/api/state")
        return json.loads(text) if status == 200 else {}

    def row(self, name):
        return next((s for s in self.state().get("speakers", []) if name in s["name"]), {})

    def set(self, name, **change):
        path = "/api/speakers/" + urllib.parse.quote(self.row(name)["id"], safe="")
        status, text = self.remote.call("POST", path, change)
        if status >= 300:
            raise RuntimeError(f"{name} {change}: {status} {text}")

    def launch(self):
        """The app as after a first install, so every delay is its default."""
        shutil.rmtree(self.data, ignore_errors=True)
        os.makedirs(self.data)
        with open(os.path.join(self.data, "settings.json"), "w", encoding="utf-8") as out:
            json.dump({"version": 3, "show_virtual_devices": False, "master_volume": 100}, out)
        if os.path.exists(self.log):
            os.remove(self.log)
        mine = {key: value for key, value in os.environ.items() if not key.startswith(("GH_", "ACTIONS_"))}
        self.launches += 1
        self.app = subprocess.Popen([self.options.app], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=dict(
            mine, AUDIOSYNC_DEBUG="1", AUDIOSYNC_WEB_REMOTE="1", AUDIOSYNC_WEB_REMOTE_PORT=str(PORT)))
        self.remote = Remote(PORT)

        def paired():
            code = pairing_code(self.log)
            try:
                return code and self.remote.call("POST", "/api/pair", {"code": code})[0] == 200
            except OSError:
                return None

        wait("the pairing", 60, paired)
        system = wait("the computer's sound", 30,
                      lambda: next((s for s in self.state().get("sources", []) if s["kind"] == "system"), None))
        self.remote.call("POST", "/api/source", {"id": system["id"]})
        for name in ("Scream", *RX):
            wait(f"{name} in the list", 60, lambda name=name: self.row(name).get("available"))
            self.set(name, on=False)
            self.set(name, volume=100)
        self.note("rows " + " ".join(f"{s['name']!r}:{s['kind']}:delay={s['delay_ms']}:on={s['on']}"
                                     for s in self.state()["speakers"]))
        time.sleep(2)

    def end_app(self):
        if self.app:
            subprocess.run(["taskkill", "/PID", str(self.app.pid), "/F"], capture_output=True, check=False, timeout=30)
            self.app.wait(15)
            self.app = None
            shutil.copy(self.log, os.path.join(self.options.work, f"app-{self.launches:02}.log"))
            time.sleep(1)

    def heard(self, helper, since):
        return any(at >= since for at, _ in list(helper.onsets))

    def window(self, rate, case, first_on, loop_open):
        """Reads the bursts of MEASURE_S once the start has settled, notes them and gives the card's and the loopback's."""
        time.sleep(SETTLE_S)
        start = counter()
        time.sleep(MEASURE_S)
        end = counter()
        time.sleep(HELPERS_S)
        heard = self.rx[0].between(start, end)
        card = gaps(self.card.between(start - ms(1), end + ms(1)), heard)
        loop = gaps(self.loop.between(start - ms(1), end + ms(1)), heard) if loop_open else []
        two = gaps(self.rx[1].between(start - ms(1), end + ms(1)), heard) if case == "two" else []
        if len(heard) < 6 or not card or loop_open and not loop or case == "two" and not two:
            raise RuntimeError(f"bursts: receiver {len(heard)}, card {len(card)}, loopback {len(loop)}, second {len(two)}")
        over = statistics.median(self.over[rate, loop_open])
        row = {"label": self.options.label, "rate": rate, "case": case, "launch": self.launches, "first_on": first_on,
               "loop_open": int(loop_open), "bursts": len(heard), "loop_ms": told(loop), "card_ms": told(card),
               "clock_ms": f"{statistics.median(card) + over:.2f}", "spread_ms": f"{max(card) - min(card):.2f}",
               "two_ms": told(two), "trip_us": f"{max(trip for _, trip in heard):.0f}",
               "set_ms": self.row(RX[0])["delay_ms"]}
        self.rows.writerow(row)
        self.out.flush()
        self.note("START " + " ".join(f"{key}={value}" for key, value in row.items()))
        return statistics.median(card), statistics.median(loop) if loop else None

    def measure(self, rate, case, index):
        """One start, by hand on two rows, one after the other."""
        first_on = ("computer", "airplay")[index % 2]
        # The recorder is a program of its own on that output: every other pair of starts goes without it.
        loop_open = index % 4 < 2 and case != "late"
        self.loop.tell("on" if loop_open else "off")
        names = ["Scream", RX[0]] if first_on == "computer" else [RX[0], "Scream"]
        if case == "two":
            names.append(RX[1])
        try:
            for name in names:
                self.set(name, on=True)
                time.sleep(0.5)
            began = counter()
            wait("both heard", 40, lambda: self.heard(self.card, began) and self.heard(self.rx[0], began))
            if case == "resume":
                time.sleep(4)
                self.player.tell("close")
                time.sleep(PAUSE_S)
                self.player.tell("play")
            first = self.window(rate, case, first_on, loop_open)
            if case == "shift":
                # The app has no delay field for an output that is the reference; the AirPlay delay holds it back.
                self.set(RX[0], delay_ms=SHIFT_MS)
                second = self.window(rate, case, first_on, loop_open)
                self.note(f"SHIFT rate={rate} set_ms={SHIFT_MS} card_reads_ms={second[0] - first[0]:.2f}"
                          + (f" loop_reads_ms={second[1] - first[1]:.2f}" if loop_open else ""))
            if case == "late":
                self.loop.tell("on")
                second = self.window(rate, case, first_on, True)
                self.note(f"LATE rate={rate} card_moved_ms={second[0] - first[0]:.2f} loop_ms={second[1]:.2f}")
        finally:
            if case == "shift":
                self.set(RX[0], delay_ms=0)
            for name in ("Scream", *RX):
                self.set(name, on=False)
            self.player.tell("play")
            time.sleep(3)

    def run(self):
        for number, helper in enumerate(self.rx, 1):
            wait(f"receiver {number}", 60, lambda helper=helper: helper.lines)
        self.tie(1, self.options.rx_address)
        self.tie(2, self.options.rx2_address)
        missed, current = 0, None
        for part in self.options.plan.split(","):
            kind, times = part.split("*")
            rate, case = kind.split(":")
            self.player.tell("close")
            self.end_app()
            set_default(self.options.card)
            if rate != current:
                full_volume(self.options.card)
                set_rate(self.options.card, int(rate))
                time.sleep(2)
                self.loop.tell("on")
                self.known(rate, self.options.known)
                current = rate
            self.player.tell("play")
            time.sleep(1)
            self.launch()
            for index in range(int(times)):
                try:
                    self.measure(rate, case, index)
                except (Exception, SystemExit) as error:  # noqa: BLE001 - the other starts still count
                    missed += 1
                    self.note(f"NOT_MEASURED rate={rate} case={case} why={error}")
        self.player.tell("close")
        self.end_app()
        self.loop.tell("on")
        time.sleep(1)
        self.known(current, self.options.known)
        self.tie(1, self.options.rx_address)
        self.tie(2, self.options.rx2_address)
        self.note(f"not measured: {missed}")
        return 1 if missed else 0


def main():
    if os.environ.get("GITHUB_ACTIONS") != "true":
        print("output_latency.py changes the default output, its format and volume: CI runners only", file=sys.stderr)
        return 2
    if sys.argv[1:2] == ["--helper"]:
        ctypes.windll.winmm.timeBeginPeriod(1)
        {"play": lambda: play(sys.argv[3] if len(sys.argv) > 3 else None), "loop": lambda: record_loopback(sys.argv[3]),
         "card": record_card}[sys.argv[2]]()
    parser = argparse.ArgumentParser()
    for name in ("card", "app", "work", "rx", "rx2", "rx-address", "rx2-address", "plan", "label"):
        parser.add_argument(f"--{name}", required=True)
    parser.add_argument("--known", type=int, default=6)
    return Rig(parser.parse_args()).run()


if __name__ == "__main__":
    code = main()
    sys.stdout.flush()
    # The threads that read the helpers sit in blocking calls.
    os._exit(code)
