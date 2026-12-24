#!/usr/bin/env python3
"""Whether the system's volume moves every speaker, measured on the installed
app for .github/workflows/system-volume-proof.yml.

The wrapper (windows_system_volume.ps1 or linux_system_volume.sh) gives the
runner three outputs: A, the computer's speaker and the default; B, a second
speaker at 100%; C, headphones AudioSync has never met. An optional fake
AirPlay receiver R gives the stream's gain before the speaker's own volume.
A 1 kHz tone plays to whatever the default output is; each output is recorded
as 10 ms blocks of what it plays, in dB against the tone.

  system_volume_proof.py --a ID --b ID --c ID --app EXE --work DIR
                         [--receiver COMMAND] [--rows 6,1,4,5] [--new-rules] [--only-receiver]
                         [--monitor-before-volume]

Prints one line per measured row, "ROW row=... verdict=... key=value ...", and
adds the same to rows.txt, with every block in blocks-<rows>.csv. Rows 2 and 3 go
on from row 1's session, so 1 runs all three. Row 7, Windows only, plays the
tone in every channel of the captured output, and row 8 starts AudioSync from an
app that plays on another output. Row 4c, Windows only, prints the default's move
to C and back second by second. Rows 9, 9o, 9p and 9u, Windows only: a streamed
app closed before AudioSync and opened again, on an output of its own, paused or
silent meanwhile, and recorded by the version before (--update-to). Row 11: the
level after an unmute once AudioSync captures A itself. Row 12: a call app, with
a microphone open and a tone of its own, while the whole system streams; row 13
mutes in the middle of that call; row 12m, Linux only, has the app record what
outputs play in place of a microphone, and row 12f has a noise filter on the
microphone and an equalizer as the default output. Row 14, Windows only: A turned into a 7.1
output and back while it is captured; row 14a with one or two apps as the source. Rows 12k and 12j,
Windows with REAL_APPS only, are counted by call_count.py: 12k what of each call the receiver plays and all the
music each speaker loses, with AudioSync and without it; 12j an app that starts in a call as AudioSync's capture
thread stands still. 12k1 and 12j1 are one session of each. The rows 12-mic-first to 12-call-back-new-default, also
counted there, are the ways a caller could still reach the receiver: an app that opens its microphone before any
sound of its own, one that never plays, and an output or a speaker changed during the call. Row 12-own-output, on
both systems: the computer's own output switched on and off while the receiver plays, without a call and in one.
12-each is one session of every one of the 12- rows. Without --new-rules a row only
reports; with it a row passes or fails against the rules of the build that
makes the master the system volume. Exits 1 when a row failed or could not be
measured. It changes volumes and the default output, so it refuses to run
anywhere but on a CI runner. Standard library only, plus the AT-SPI bindings
on Linux. --self-test, anywhere, checks how music that skips or plays twice is told from the rest.
"""

import argparse
import array
import collections
import contextlib
import ctypes
import datetime
import faulthandler
import http.server
import json
import math
import operator
import os
import re
import shutil
import socket
import statistics
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import wave

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from call_count import whole  # noqa: E402
from remote import Remote, pairing_code, wait  # noqa: E402

WINDOWS = sys.platform == "win32"
PORT = 18731
RECEIVER = "Stranger Receiver"
TONE_PEAK = 0.25
TONE_DB = 20 * math.log10(TONE_PEAK / math.sqrt(2))
# Whole cycles in a 10 ms block, so neither tone shows in the other's level.
MUSIC_HZ, CALL_HZ = 1000, 1700
# A second app's tone, for two apps read apart.
SECOND_HZ = 1300
# Two tones in the music, 34 dB under it, whose loudness goes round once a second a quarter turn apart: they tell which part
# of the second a block is, as the music's own tone is the same every ms.
MARKS_HZ, MARK = (1200, 1900), 0.02
# The call's own sound comes at 0 to -20 dB; the click of a cut in the music reaches -25 in its band (run 50977560112).
CALL_HEARD = -20.0
# A call is on the other speakers until the first check that finds it, every 0.5 s.
CALL_START_LIMIT = 700
# What a speaker still plays of the sound it already had: the stream's delay with an AirPlay speaker in it.
STREAM_DELAY = 0.2
SILENT = -150.0
# The quietest level a row expects is about -57 dB.
SILENT_BELOW = -80.0
SETTLE = 5.0
# The longest step, the 20 switches, takes about 220 s.
STEP_LIMIT = 330
SWITCH_SECONDS = 8
# Row 12k's calls: how long after the microphone each one's sound starts, or None when the app's sound plays before it.
CALL_KINDS = {"first": 0.3, "later": 0.3, "later-playing": None, "late-5s": 5, "late-60s": 60}
# How long row 12j's capture thread stands still, in ms; 0 is the same start without it.
STALLS = (0, 120, 160, 200)
ROUND_TRIPS = 5
# The player is mpv (its path in MPV) and the call one in Chrome, in place of this script's stand-ins.
REAL_APPS = os.environ.get("REAL_APPS") == "true"
now = time.perf_counter
# An app counts as out of its call 3 s after AudioSync last saw its microphone open, which it looks at every 0.5 s.
MUTED_AT_MOST = 2.4


def until(seconds, step):
    """Whether `step` came to hold within so many seconds."""
    end = now() + seconds
    while now() < end:
        if step():
            return True
        time.sleep(0.02)
    return False


def clock():
    """UTC to the millisecond, as the app's log has it."""
    return datetime.datetime.now(datetime.timezone.utc).strftime("%H:%M:%S.%f")[:-3] + "Z"


def gain_db(percent):
    """The local volume curve (engine spec S70): 60 log10 of the slider."""
    return 60 * math.log10(percent / 100) if percent > 0 else SILENT


def block_db(samples):
    mean = sum(map(operator.mul, samples, samples)) / max(1, len(samples))
    return max(SILENT, 10 * math.log10(mean) - TONE_DB) if mean > 0 else SILENT


WAVES = {}


def tone_dbs(samples, hertz=(MUSIC_HZ, CALL_HZ, SECOND_HZ)):
    """The level of the music and of the call in a 10 ms block of one channel, in dB against the tone."""
    size = len(samples)
    if (size, hertz) not in WAVES:
        WAVES[size, hertz] = [[[turn(2 * math.pi * hz / 100 * i / size) for i in range(size)] for turn in (math.sin, math.cos)]
                              for hz in hertz]
    return [max(SILENT, 10 * math.log10(2 * sum(sum(map(operator.mul, samples, wave)) ** 2 for wave in waves)
                                        / size ** 2 + 1e-30) - TONE_DB) for waves in WAVES[size, hertz]]


def music_second(rate):
    """The second of music that the players repeat."""
    first, second = MARKS_HZ
    return [TONE_PEAK * (math.sin(MUSIC_HZ * t) + MARK * ((1 + math.sin(t) / 2) * math.sin(first * t)
                                                          + (1 + math.cos(t) / 2) * math.sin(second * t)))
            for t in (2 * math.pi * i / rate for i in range(rate))]


def music_order(blocks, before):
    """The music in 10 ms blocks of the receiver as they came: the ms it skips, the ms it plays twice, and how much louder
    than the first `before` blocks the loudest one is, in dB. A jump under 2 ms doesn't count."""
    heard = []
    for data in blocks:
        left = [s / 32768 for s in array.array("h", data)[0::2]]
        level, tones = block_db(left), tone_dbs(left, (MUSIC_HZ, *MARKS_HZ))
        up, along = (2 * (10 ** ((mark - tones[0]) / 20) / MARK - 1) for mark in tones[1:])
        # With a cut in it, a block holds more than the three tones.
        other = 10 ** (level / 10) - sum(10 ** (tone / 10) for tone in tones)
        clean = other < 1e-6 * 10 ** (tones[0] / 10) and 0.8 < math.hypot(up, along) < 1.2
        heard.append((level, 1000 * math.atan2(up, along) / (2 * math.pi) if clean else None))
    if sum(place is None for _, place in heard[:before]) > before / 2:
        raise RuntimeError("the music does not tell which part of it is played")
    steady = statistics.median(level for level, _ in heard[:before])
    skipped, twice, quiet, last = 0.0, 0.0, 0.0, None
    for n, (level, place) in enumerate(heard):
        if place is None or abs(level - steady) > 0.5:
            quiet += 10 * max(0, 1 - 10 ** ((level - steady) / 10))
            continue
        moved = (place - last[1] - 10 * (n - last[0]) + 500) % 1000 - 500 if last else 0
        if moved > 2:
            skipped += moved
        elif moved + quiet < -2:
            # Music that waited for a silence came later, not twice.
            twice -= moved + quiet
        last, quiet = (n, place), 0.0
    return skipped, twice, max(level for level, _ in heard) - steady


def needs_real_apps(rows):
    """The rows that measure nothing with this script's own player and call app."""
    return [row for row in rows if row.startswith(("12-", "12k", "12j"))]


def self_test():
    """`music_order` on a second of music with one fault each, and the rows that need the real apps."""
    second = array.array("h", [round(32767 * s) for s in music_second(44100) for _ in range(2)]).tobytes()
    fade = [i / 220 for i in range(220)]

    def order(change=lambda music: music):
        music = change(second * 3)
        return music_order([music[i:i + 1764] for i in range(0, len(music) - 1763, 1764)], 30)

    def cut(at, frames, instead=b""):
        return lambda music: music[:4 * at] + instead + music[4 * (at + frames):]

    def again(at, frames):
        return lambda music: music[:4 * (at + frames)] + music[4 * at:]

    def by(at, gains):
        def change(music):
            samples = array.array("h", music)
            for i, gain in enumerate(gains):
                for channel in range(2):
                    samples[2 * (at + i) + channel] = round(samples[2 * (at + i) + channel] * gain)
            return samples.tobytes()
        return change

    ms = 44.1
    # What is skipped, played twice and louder, each to within 1.
    cases = {"whole": (order(), 0, 0, 0),
             "30 ms skipped": (order(cut(50000, round(30 * ms))), 30, 0, 0),
             "a packet skipped": (order(cut(50000, 352)), 8, 0, 0),
             "10 ms twice": (order(again(50000, 441)), 0, 10, 0),
             "a whole block twice": (order(again(441 * 110, 441)), 0, 10, 0),
             "a packet twice": (order(again(50000, 352)), 0, 8, 0),
             "a block in the place of the next": (order(lambda music: music[:1764 * 111] + music[1764 * 110:1764 * 111] + music[1764 * 112:]),
                                                  10, 10, 0),
             "a change of what is captured": (order(by(50000, [*fade[::-1], *[0] * 132, *fade])), 0, 0, 0),
             "music that waits 25 ms": (order(cut(50000, 0, bytes(4 * round(25 * ms)))), 0, 0, 0),
             "25 ms of silence in the music's place": (order(by(50000, [0] * round(25 * ms))), 0, 0, 0),
             "10 ms of two copies": (order(by(50000, [2] * 441)), 0, 0, 5)}
    wrong = [f"{name} ({', '.join(f'{value:.1f}' for value in found)})" for name, (found, *wanted) in cases.items()
             if any(abs(value - want) > 1 for value, want in zip(found, wanted))]
    # A counted row with the stand-ins measured nothing, one refusal a session (run 51175730718).
    rows = {"12-own-output": True, "12-mic-first": True, "12k1": True, "12j": True, "12": False, "12n": False, "6": False}
    wrong += [f"row {row} with the stand-ins" for row, refused in rows.items() if bool(needs_real_apps(["8", row])) != refused]
    # Packets of 352 frames written as each one's first is due, up to 2 ms late, one of them read in two parts.
    class Pipe:
        def __init__(self):
            samples = array.array("h", [round(32767 * s) for s in click_second(44100) for _ in range(2)]).tobytes() * 6
            packets = [(100 + p * 352 / 44100 + 0.002 * (p * 7919 % 100) / 100, samples[1408 * p:1408 * (p + 1)]) for p in range(740)]
            at, packet = packets[300]
            self.parts = [*packets[:300], (at, packet[:1001]), (at, packet[1001:]), *packets[301:], (at, b"")]

        def read1(self, _):
            global now
            at, data = self.parts.pop(0)
            now = lambda: at
            return data

    global now
    clicks, clock_before = Clicks("R", 44100), now
    clicks_pipe(clicks, Pipe())
    now = clock_before
    off = [1000 * (clicks.placed(frame) - 100 - n) for n, frame in enumerate(clicks.heard)]
    wrong += [f"clicks ({[round(ms, 2) for ms in off]})"] if len(off) != 6 or max(map(abs, off)) > 0.1 else []
    print("self-test: " + (f"wrong for {', '.join(wrong)}" if wrong else f"{len(cases) + len(rows)} cases right"))
    return 1 if wrong else 0


class Recording:
    """10 ms blocks of one output: (when, dB against the tone), and (when, music, call) apart."""

    def __init__(self, name):
        self.name = name
        self.blocks = []
        self.tones = []
        self.seconds = []
        # The receiver's last 6 s as it came, for a fault worth listening to.
        self.raw = collections.deque(maxlen=600)

    def save_raw(self, path):
        with wave.open(path, "wb") as out:
            out.setnchannels(2)
            out.setsampwidth(2)
            out.setframerate(44100)
            out.writeframes(b"".join(self.raw))

    def add(self, at, samples, left):
        self.blocks.append((at, block_db(samples)))
        music, voice, second = tone_dbs(left)
        self.tones.append((at, music, voice))
        self.seconds.append((at, second))

    def music(self, start, end):
        return [music for at, music, _ in list(self.tones) if start <= at < end]

    def second(self, start, end):
        return [db for at, db in list(self.seconds) if start <= at < end]

    def call_heard(self, start, end, lone=False):
        """When the call was heard: a lone block is a click in the music, which holds every frequency, unless `lone` blocks
        count too."""
        found = [(at, call > CALL_HEARD) for at, _, call in list(self.tones) if start <= at < end]
        return [at for i, (at, on) in enumerate(found)
                if on and (lone or any(near for _, near in found[max(0, i - 1):i] + found[i + 1:i + 2]))]

    def call_level(self, start, end):
        return statistics.median([call for at, _, call in list(self.tones) if start <= at < end] or [SILENT])

    def music_gap(self, start, end, steady):
        """The longest stretch of music over 20 dB under its steady level, in ms."""
        longest = run = 0
        for music in self.music(start, end):
            run = run + 1 if music < steady - 20 else 0
            longest = max(longest, run)
        return 10 * longest

    def music_lost(self, start, end, steady, under=20):
        """All the music that came over `under` dB below its steady level, or by more than 50 ms not at all, in ms:
        a window's ends move by 20 ms with how the blocks arrive."""
        levels = self.music(start, end)
        # The receiver's come in bursts on a busy runner: what came up to 0.4 s after the end is late, not lost.
        missing = min(1000 * (end + late - start) - 10 * len(self.music(start, end + late)) for late in (0, 0.1, 0.2, 0.3, 0.4))
        return 10 * sum(music < steady - under for music in levels) + (round(missing) if missing > 50 else 0)

    def music_played(self, start, end):
        """The music loud enough that the call beside it would count as heard, in ms."""
        return 10 * sum(music > CALL_HEARD for music in self.music(start, end))

    def holes(self, start, end, steady):
        """Each hole in the music as (when, the ms of music it took): a change of what is captured, 5 ms out and 5 ms in with
        3 ms between, takes 7 to 10."""
        found, begun, gone = [], None, 0.0
        for at, music in [*((at, music) for at, music, _ in list(self.tones) if start <= at < end), (end, steady)]:
            if music < steady - 1:
                begun, gone = begun or at, gone + 10 * (1 - 10 ** ((music - steady) / 20))
            elif begun:
                found += [(begun, gone)] if gone >= 5 else []
                begun, gone = None, 0.0
        return found

    def gap_start(self, start, end, steady):
        """When the music first fell over 20 dB under its steady level."""
        return next((at for at, music, _ in list(self.tones) if start <= at < end and music < steady - 20), math.nan)

    def stall(self, start, end):
        """The longest time no block came at all, in ms. The receiver's come through a pipe, so some lag is normal."""
        times = [start, *(at for at, *_ in list(self.tones) if start <= at < end), end]
        return 1000 * max(later - at for at, later in zip(times, times[1:]))

    def span(self, start, end):
        return [db for at, db in list(self.blocks) if start <= at < end]

    def level(self, seconds=2.0):
        """The median block; silence when the output had nothing to play."""
        end = now() - 0.1
        levels = self.span(end - seconds, end)
        return statistics.median(levels) if len(levels) >= seconds * 50 else SILENT

    def longest_gap(self, start, end):
        """The longest stretch with no sound, in ms, a stopped recorder's included."""
        heard = [start, *(at for at, db in list(self.blocks) if start <= at < end and db > SILENT_BELOW), end]
        return 1000 * max(later - at for at, later in zip(heard, heard[1:]))

    def longest_off(self, start, end, level):
        """The longest stretch of sound over 0.5 dB off `level`, in ms: two copies of a steady tone add up
        or cancel by their phases, so a copy over the app's own sound shows either way."""
        longest = run = 0
        for db in self.span(start, end):
            run = run + 1 if db > SILENT_BELOW and abs(db - level) > 0.5 else 0
            longest = max(longest, run)
        return 10 * longest

    def first_sound(self, start):
        return next((at for at, db in list(self.blocks) if at >= start and db > SILENT_BELOW), math.inf)

    def peak(self, start, end):
        return max(self.span(start, end), default=SILENT)


def click_second(rate):
    """A second of the click train: 20 ms of the tone, then the tone 50 dB down, so no silence is taken for a pause."""
    return [TONE_PEAK * (1 if i < rate // 50 else 0.003) * math.sin(2 * math.pi * MUSIC_HZ * i / rate) for i in range(rate)]


class Clicks(Recording):
    """A recording whose clicks are timed to the frame."""

    def __init__(self, name, rate):
        super().__init__(name)
        self.rate = rate
        self.frames = 0
        self.dues = collections.deque(maxlen=20000)
        self.heard = []
        self.loud = -rate

    def add(self, at, samples, left):
        if max(map(abs, left), default=0.0) > TONE_PEAK / 4:
            for i, sample in enumerate(left):
                if abs(sample) > TONE_PEAK / 4:
                    if self.frames + i - self.loud > 0.3 * self.rate:
                        self.heard.append(self.frames + i)
                    self.loud = self.frames + i
        self.frames += len(left)

    def due(self, at, frame):
        """`frame` was played by `at`, never later: what came soonest after its own frame places the rest."""
        self.dues.append((at, frame))

    def placed(self, frame):
        return min((at + (frame - due) / self.rate for at, due in list(self.dues) if abs(due - frame) <= self.rate), default=math.nan)


def clicks_pipe(recording, stream):
    """The receiver's 16-bit stereo, whose sender writes a packet of 352 frames as its first one is due. Half a packet says
    nothing of when, nor does the one after it."""
    held, whole = b"", False
    while data := stream.read1(1 << 16):
        at, before = now(), whole
        whole = len(data) % 1408 == 0
        if whole and before:
            recording.due(at, recording.frames + len(held) // 4)
        held += data
        size = len(held) // 4 * 4
        recording.add(at, None, [sample / 32768 for sample in array.array("h", held[:size])[0::2]])
        held = held[size:]


def tell_wire(port):
    """What the Scream card sends as it plays, over UDP to this computer: its clicks' times."""
    from scream_window import HEADER, to_s16_stereo

    sock, heard = socket.socket(socket.AF_INET, socket.SOCK_DGRAM), Clicks("wire", 48000)
    sock.bind(("127.0.0.1", port))
    while True:
        packet, at = sock.recv(65536), now()
        if len(packet) <= HEADER:
            continue
        rate, pcm = to_s16_stereo(packet)
        if rate != 48000:
            print(f"the card runs at {rate} Hz", flush=True)
            continue
        heard.add(at, None, [sample / 32768 for sample in array.array("h", pcm)[0::2]])
        # A packet comes once its last frame is played.
        heard.due(at, heard.frames)
        while heard.heard and heard.frames - heard.heard[0] > heard.rate:
            print(f"onset {heard.placed(heard.heard.pop(0)):.6f}", flush=True)


def record_pipe(recording, stream, rate, kind):
    """Blocks from interleaved stereo PCM arriving in real time."""
    size = rate // 100 * 2 * (4 if kind == "f" else 2)
    while True:
        data = stream.read(size)
        if len(data) < size:
            return
        samples = array.array(kind, data)
        if kind == "h":
            recording.raw.append(data)
            samples = array.array("f", [s / 32768 for s in samples])
        recording.add(now(), samples, samples[0::2])


def open_thread(pid, name):
    """Windows: a process's thread by its name, which Rust gives it, to stall it with; None with no such thread."""
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

    class Entry(ctypes.Structure):
        _fields_ = [*((field, ctypes.c_ulong) for field in ("size", "usage", "thread", "process")),
                    ("priority", ctypes.c_long), ("delta", ctypes.c_long), ("flags", ctypes.c_ulong)]

    kernel32.CreateToolhelp32Snapshot.restype = kernel32.OpenThread.restype = ctypes.c_void_p
    snapshot = ctypes.c_void_p(kernel32.CreateToolhelp32Snapshot(4, 0))
    entry, found = Entry(size=ctypes.sizeof(Entry)), None
    more = kernel32.Thread32First(snapshot, ctypes.byref(entry))
    while more and not found:
        # Suspend and resume, and read the name.
        thread = ctypes.c_void_p(kernel32.OpenThread(0x802, False, entry.thread) if entry.process == pid else None)
        text = ctypes.c_void_p()
        if thread and kernel32.GetThreadDescription(thread, ctypes.byref(text)) >= 0:
            found = thread if ctypes.wstring_at(text) == name else None
            kernel32.LocalFree(text)
        if thread and not found:
            kernel32.CloseHandle(thread)
        more = kernel32.Thread32Next(snapshot, ctypes.byref(entry))
    kernel32.CloseHandle(snapshot)
    return found


def stall(thread, ms):
    """Keeps the thread from running for `ms` and lets it go; how long it stood still, in ms."""
    kernel32, began = ctypes.WinDLL("kernel32", use_last_error=True), now()
    if ms:
        if kernel32.SuspendThread(thread) == -1:
            raise ctypes.WinError(ctypes.get_last_error())
        time.sleep(ms / 1000)
        kernel32.ResumeThread(thread)
    kernel32.CloseHandle(thread)
    return 1000 * (now() - began)


def rise(blocks, before):
    """From the first sound on, for a second: when it came, how far the level fell again from its highest, and
    how far it went over `before`."""
    first = next((ms for ms, db in blocks if db > SILENT_BELOW), math.nan)
    top, fall = SILENT, 0.0
    for db in (db for ms, db in blocks if first <= ms < first + 1000):
        top = max(top, db)
        fall = max(fall, top - db)
    return first, fall, max((db for _, db in blocks), default=SILENT) - before


def run_call_app(**parts):
    """An app in a call: each part, its microphone or its tone, runs while its switch is on, told by words on
    standard input."""
    switches = {}
    for name, run in parts.items():
        switches[name] = on = threading.Event()

        def keep(name=name, run=run, on=on):
            while on.wait():
                try:
                    run(on, lambda: print(f"call app: {name} open at {clock()}", flush=True))
                    print(f"call app: {name} closed at {clock()}", flush=True)
                except OSError as error:
                    print(f"call app: {name}: {error}, opened again", flush=True)
                    time.sleep(0.2)

        threading.Thread(target=keep, daemon=True).start()
    for word in map(str.strip, sys.stdin):
        name, _, state = word.partition(" ")
        (switches[name].set if state == "on" else switches[name].clear)()
    os._exit(0)


def call_wave():
    """10 ms of the call's tone at 48 kHz."""
    return [TONE_PEAK * math.sin(2 * math.pi * CALL_HZ * i / 48000) for i in range(480)]


CALL_PAGE = """<!doctype html><title>Call</title><audio id=far></audio><script>
const say = text => ask('/said', {method: 'POST', body: text});
const pause = ms => new Promise(done => setTimeout(done, ms));
// A request Chrome drops is made again, and told.
async function ask(path, options) {
  for (let dropped = null; ; await pause(100)) {
    try {
      const text = await (await fetch(path, options)).text();
      if (dropped) await say('request dropped, ' + dropped);
      return text;
    } catch (error) {
      dropped = error;
    }
  }
}
setInterval(() => fetch('/alive').catch(() => {}), 1000);
let context = location.hash === '#silent' ? null : new AudioContext();
let mic = null, meter = null, far = null, video = null;
const gathered = pc => new Promise(done => {
  const check = () => pc.iceGatheringState === 'complete' && done();
  pc.addEventListener('icegatheringstatechange', check);
  check();
});
async function act(word) {
  if (word === 'mic on' && !mic) {
    mic = await navigator.mediaDevices.getUserMedia({audio: true});
    if (!context) return say('mic open');
    const analyser = context.createAnalyser(), samples = new Float32Array(analyser.fftSize);
    context.createMediaStreamSource(mic).connect(analyser);
    say('mic open');
    let heard = null;
    meter = setInterval(() => {
      analyser.getFloatTimeDomainData(samples);
      const loud = samples.some(s => Math.abs(s) > 0.01);
      if (loud !== heard) { heard = loud; say(loud ? 'mic hears sound' : 'mic is silent'); }
    }, 10);
  } else if (word === 'mic off' && mic) {
    clearInterval(meter);
    mic.getTracks().forEach(track => track.stop());
    mic = null;
    say('mic closed');
  } else if (word === 'video on' && !video) {
    // Sound that has nothing to do with the call, as a video in the next tab: a minute and a half of one tone.
    const rate = 48000, words = new Int16Array(22 + 90 * rate), bytes = words.byteLength;
    words.set([0x4952, 0x4646, bytes - 8, (bytes - 8) >> 16, 0x4157, 0x4556, 0x6d66, 0x2074, 16, 0, 1, 1, rate, 0,
               2 * rate, (2 * rate) >> 16, 2, 16, 0x6164, 0x6174, bytes - 44, (bytes - 44) >> 16]);
    for (let i = 22; i < words.length; i++) words[i] = 32767 * TONE_PEAK * Math.sin(2 * Math.PI * SECOND_HZ * i / rate);
    video = new Audio(URL.createObjectURL(new Blob([words], {type: 'audio/wav'})));
    await video.play();
    say('video plays');
  } else if (word === 'tone on' && !far) {
    // The far end's voice comes through a WebRTC connection to this page, as a call's does.
    const one = new RTCPeerConnection(), two = new RTCPeerConnection();
    const tone = context.createOscillator(), gain = context.createGain(), out = context.createMediaStreamDestination();
    tone.frequency.value = CALL_HZ;
    gain.gain.value = TONE_PEAK;
    tone.connect(gain).connect(out);
    tone.start();
    one.addTrack(out.stream.getAudioTracks()[0], out.stream);
    two.ontrack = e => { const audio = document.getElementById('far'); audio.srcObject = e.streams[0]; audio.play(); };
    await one.setLocalDescription();
    await gathered(one);
    await two.setRemoteDescription(one.localDescription);
    await two.setLocalDescription();
    await gathered(two);
    await one.setRemoteDescription(two.localDescription);
    far = {one, two, tone};
    say('tone open');
  } else if (word === 'first sound' && !far) {
    // The page's first sound at all, at its full level from the first frame.
    context = new AudioContext();
    const tone = context.createOscillator(), gain = context.createGain();
    tone.frequency.value = CALL_HZ;
    gain.gain.value = TONE_PEAK;
    tone.connect(gain).connect(context.destination);
    tone.start();
    far = {tone};
    say('tone open');
  } else if (word.startsWith('pitch ') && far) {
    far.tone.frequency.value = Number(word.slice(6));
  } else if (word === 'tone off' && far) {
    far.tone.stop();
    far.one?.close();
    far.two?.close();
    document.getElementById('far').srcObject = null;
    far = null;
    say('tone closed');
  }
}
(async () => {
  await context?.resume();
  say('ready');
  for (let nth = 0; ;) {
    const word = await ask('/word/' + nth);
    if (!word) continue;
    nth += 1;
    await act(word).catch(error => say('error ' + error));
  }
})();
</script>""".replace("CALL_HZ", str(CALL_HZ)).replace("SECOND_HZ", str(SECOND_HZ)).replace("TONE_PEAK", str(TONE_PEAK))


# What the page says once it did as told.
CALL_ANSWERS = {"mic on": "mic open", "mic off": "mic closed", "tone on": "tone open", "first sound": "tone open",
                "tone off": "tone closed", "video on": "video plays"}


class HungPage(Exception):
    """A call whose page stopped doing what it was told: its numbers say nothing of the call."""


def real_call_app(silent):
    """A call in Chrome, its microphone at the default settings, switched by the stand-in's words on standard input
    and printing its lines; the page fetches the words from a server on loopback. A `silent` one opens no output
    before its first sound."""
    words, taken, heard, told = [], set(), [now()], threading.Condition()

    class Page(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            body = page = CALL_PAGE
            heard[0] = now()
            if self.path == "/alive":
                body = ""
            elif self.path.startswith("/word/"):
                nth = int(self.path[len("/word/"):])
                with told:
                    body = words[nth] if told.wait_for(lambda: len(words) > nth, 20) else ""
                    taken.update([nth] if body else [])
                    told.notify_all()
            data = body.encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/html" if body is page else "text/plain")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_POST(self):
            said = self.rfile.read(int(self.headers["Content-Length"])).decode()
            print(f"call app: {said} at {clock()}", flush=True)
            self.send_response(204)
            self.end_headers()

        def log_message(self, *_):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Page)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    chrome = os.environ.get("CHROME") or r"C:\Program Files\Google\Chrome\Application\chrome.exe"
    browser = subprocess.Popen([chrome, f"--user-data-dir={tempfile.mkdtemp(prefix='proof-chrome-')}", "--no-first-run",
                                "--no-default-browser-check", "--use-fake-ui-for-media-stream",
                                "--autoplay-policy=no-user-gesture-required", "--disable-background-timer-throttling",
                                "--disable-renderer-backgrounding", "--disable-backgrounding-occluded-windows",
                                f"--app=http://127.0.0.1:{server.server_port}/{'#silent' if silent else ''}"],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def watch(nth):
        with told:
            fetched = told.wait_for(lambda: nth in taken, 5)
        if not fetched:
            print(f"call app: '{words[nth]}' not fetched after 5 s, the page last heard of {now() - heard[0]:.1f} s ago, "
                  f"at {clock()}", flush=True)

    for word in map(str.strip, sys.stdin):
        with told:
            words.append(word)
            told.notify_all()
        threading.Thread(target=watch, args=(len(words) - 1,), daemon=True).start()
    # Chrome's audio runs in a child process, which must go with the call.
    subprocess.run(["taskkill", "/PID", str(browser.pid), "/T", "/F"] if WINDOWS else ["kill", str(browser.pid)],
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=False)
    os._exit(0)


def linux_call_app(second):
    """One process with a capture and a playback stream, which the command-line players can't be."""
    simple = ctypes.CDLL("libpulse-simple.so.0")
    simple.pa_simple_new.restype = ctypes.c_void_p

    class Spec(ctypes.Structure):
        _fields_ = [("format", ctypes.c_int), ("rate", ctypes.c_uint32), ("channels", ctypes.c_uint8)]

    def opened(direction, channels, device=None):
        error = ctypes.c_int()
        # Maximum, target, prebuffer, smallest request and fragment; 50 ms for the two that set the delay.
        size = 48000 * channels * 4 // 20
        lengths = (ctypes.c_uint32 * 5)(0xFFFFFFFF, size, 0xFFFFFFFF, 0xFFFFFFFF, size)
        stream = simple.pa_simple_new(None, b"Call", direction, device, b"call", ctypes.byref(Spec(5, 48000, channels)),
                                      None, lengths, ctypes.byref(error))
        if not stream:
            raise OSError(f"pa_simple_new gave {error.value}")
        return ctypes.c_void_p(stream)

    def use(act, stream, data, size):
        error = ctypes.c_int()
        if act(stream, data, ctypes.c_size_t(size), ctypes.byref(error)) < 0:
            raise OSError(f"the sound server gave {error.value}")

    def mic(on, tell, device=None):
        stream, heard = opened(2, 1, device), ctypes.create_string_buffer(1920)
        tell()
        while on.is_set():
            use(simple.pa_simple_read, stream, heard, 1920)
        simple.pa_simple_free(stream)

    def tone(on, tell):
        stream = opened(1, 2)
        block = array.array("f", [s for s in call_wave() for _ in range(2)]).tobytes()
        tell()
        while on.is_set():
            use(simple.pa_simple_write, stream, block, len(block))
        simple.pa_simple_flush(stream, None)
        simple.pa_simple_free(stream)

    def meter(device):
        return lambda on, tell: mic(on, tell, device)

    run_call_app(mic=mic, tone=tone, meter_second=meter(f"{second}.monitor".encode()),
                 meter_default=meter(b"@DEFAULT_MONITOR@"))


class Host:
    """What both systems share; the subclasses talk to the sound system."""

    # Whether a recording of an output falls silent with the output's mute.
    mute_recorded = True
    # Whether it carries the output's volume; without it the volume is added to the level.
    volume_recorded = True

    def __init__(self, options):
        self.options = options
        self.app = None
        self.remote = None
        self.ids = {name: sink for name, sink in (("A", options.a), ("B", options.b), ("C", options.c)) if sink}
        self.recordings = {name: Recording(name) for name in self.ids}
        self.starts = 0
        self.call_app = None
        self.call_said = []
        self.call_told = []

    def play_again(self, wanted="play"):
        """Only Linux needs a new player per row."""

    def save_state(self, why):
        """Only Linux has a sound server to ask."""

    def start_receiver(self):
        if not self.options.receiver:
            return
        log = open(os.path.join(self.options.work, f"receiver-{self.options.rows}.log"), "ab")
        self.receiver = subprocess.Popen(self.options.receiver, shell=True, stdout=subprocess.PIPE, stderr=log)
        receiver = self.recordings.setdefault("R", Recording("R"))
        if isinstance(receiver, Clicks):
            threading.Thread(target=clicks_pipe, args=(receiver, self.receiver.stdout), daemon=True).start()
            return
        threading.Thread(target=record_pipe, args=(receiver, self.receiver.stdout, 44100, "h"), daemon=True).start()

    def played(self, name, seconds=2.0):
        if name in self.ids and not self.mute_recorded and self.muted(self.ids[name]):
            return SILENT
        level = self.recordings[name].level(seconds)
        if name in self.ids and not self.volume_recorded:
            level = max(SILENT, level + self.volume_db(self.ids[name]))
        return level

    def state(self):
        status, text = self.remote.call("GET", "/api/state")
        return json.loads(text) if status == 200 else None

    def record(self, recording, sink):
        # Without dont-reconnect WirePlumber moves the default output's recorder along with the default.
        pipe = subprocess.Popen(["parecord", "--raw", "--format=float32le", "--rate=48000", "--channels=2",
                                 "--latency-msec=20", "--property=node.dont-reconnect=true", "-d", f"{sink}.monitor"],
                                stdout=subprocess.PIPE)
        threading.Thread(target=record_pipe, args=(recording, pipe.stdout, 48000, "f"), daemon=True).start()
        return pipe

    def start_recorders(self):
        """Linux records for the whole run."""

    def call_python(self):
        return sys.executable

    def open_call_app(self, silent=False):
        self.call_app = subprocess.Popen([self.call_python(), "-I", "-u", os.path.abspath(__file__), "--helper",
                                          ("realcall-silent" if silent else "realcall") if REAL_APPS else "call", self.ids.get("B", "")],
                                         stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        # What the call app says, kept with when it came, so a row can tell when its microphone heard sound.
        self.call_said = said = []
        self.call_told = []

        def echo(out=self.call_app.stdout):
            for line in out:
                said.append((now(), line.rstrip()))
                print(line, end="", flush=True)

        threading.Thread(target=echo, daemon=True).start()
        # Chrome takes a few seconds to open; a call told before its page is up would start late.
        started = now()
        while REAL_APPS and now() - started < 60 and not any(": ready at " in line for _, line in list(said)):
            time.sleep(0.1)

    def tell_call(self, words):
        self.call_told.append((now(), words))
        self.call_app.stdin.write(words + "\n")
        self.call_app.stdin.flush()

    def unanswered(self, began):
        """What the call app was told since `began` and never said it did."""
        said = [(at, line) for at, line in list(self.call_said) if at >= began]
        return [words for at, words in self.call_told if at >= began and words in CALL_ANSWERS
                and not any(when >= at and f": {CALL_ANSWERS[words]} at " in line for when, line in said)]

    def open_mic(self):
        """Into a call: the ms until its microphone was open, NaN when it was not after 30 s. Chrome's first took 11 s on a
        busy runner, and a sound asked for meanwhile is over before it starts."""
        told, started = len(self.call_said), now()
        self.tell_call("mic on")
        while now() - started < 30:
            if any(": mic open at " in line for _, line in self.call_said[told:]):
                return 1000 * (now() - started)
            time.sleep(0.01)
        return math.nan

    def end_call_app(self):
        if self.call_app:
            if REAL_APPS:
                # The end of its input closes Chrome with it; a kill would leave Chrome in the call.
                self.call_app.stdin.close()
                try:
                    self.call_app.wait(15)
                except subprocess.TimeoutExpired:
                    pass
            self.call_app.kill()
            self.call_app.wait(10)
            self.call_app = None

    def fresh(self, settings):
        """The app gone and the settings file as an earlier version left it."""
        self.quit()
        shutil.rmtree(self.data, ignore_errors=True)
        os.makedirs(self.data)
        with open(os.path.join(self.data, "settings.json"), "w", encoding="utf-8") as out:
            json.dump(settings, out)

    def start(self):
        """AudioSync open, as a person has it, with nothing pressed."""
        # A dump of the app may be uploaded; the job's tokens stay out of it.
        mine = {key: value for key, value in os.environ.items() if not key.startswith(("GH_", "ACTIONS_"))}
        env = dict(mine, AUDIOSYNC_DEBUG="1", AUDIOSYNC_WEB_REMOTE="1", AUDIOSYNC_WEB_REMOTE_PORT=str(PORT))
        self.starts += 1
        if os.path.exists(self.log):
            os.remove(self.log)
        self.app = self.open_app(env)
        self.remote = Remote(PORT)

        def paired():
            code = pairing_code(self.log)
            try:
                return code and self.remote.call("POST", "/api/pair", {"code": code})[0] == 200
            except OSError:
                return None

        wait("the pairing", 60, paired)
        wait("the first state", 30, self.state)

    def launch(self, receiver_row=100):
        self.start()
        if "R" in self.recordings:
            speaker = wait("the receiver", 60, lambda: self.speaker(RECEIVER))
            path = "/api/speakers/" + urllib.parse.quote(speaker["id"], safe="")
            self.remote.call("POST", path, {"volume": receiver_row})
            self.remote.call("POST", path, {"on": True})
            wait("the receiver on", 60, lambda: (self.speaker(RECEIVER) or {}).get("on"))
        self.stream(True)
        # The network session and the start lead come before steady sound.
        time.sleep(SETTLE + 3)
        self.tell("started")

    def open_app(self, env):
        return subprocess.Popen([self.options.app], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                **self.group)

    def tell(self, when):
        """Only Windows has numbers to tell."""

    def speaker(self, name):
        speakers = (self.state() or {}).get("speakers", [])
        return next((s for s in speakers if name in s["name"] and s.get("available")), None)

    def turn(self, part, on):
        """The switch of the speaker with this in its name or its ID, moved as a paired phone moves it."""
        speaker = next(s for s in self.state()["speakers"] if part in s["name"] or part in s["id"])
        self.remote.call("POST", "/api/speakers/" + urllib.parse.quote(speaker["id"], safe=""), {"on": on})

    def quit(self):
        """Streaming off first, so every restore record is settled."""
        if not self.app:
            return
        if self.app.poll() is None:
            self.tell("ending")
            try:
                # The stand-in output remembers its slider; left where a row ended, it could pass for the next one's 70%.
                if not self.options.new_rules and self.default() not in self.ids.values():
                    self.set_volume(self.default(), 0.9)
                self.stream(False)
                time.sleep(3)
            except (Exception, SystemExit) as error:  # noqa: BLE001 - the app may be what failed
                print(f"quit: streaming not switched off: {error}", flush=True)
        self.end_app()
        self.app = None
        if os.path.exists(self.log):
            shutil.copy(self.log, os.path.join(self.options.work, f"app-{self.options.rows}-{self.starts:02}.log"))


class Linux(Host):
    group = {"start_new_session": True}

    def __init__(self, options):
        super().__init__(options)
        self.volume_recorded = not options.monitor_before_volume
        self.data = os.path.join(os.environ["XDG_DATA_HOME"], "audiosync")
        self.log = os.path.join(os.environ["XDG_STATE_HOME"], "audiosync", "debug.log")
        for name, sink in self.ids.items():
            self.record(self.recordings[name], sink)
        self.tone = tone = os.path.join(os.environ["TMPDIR"], "tone.wav")
        self.player = None
        second = array.array("h", [round(32767 * s) for s in music_second(48000) for _ in range(2)]).tobytes()
        with wave.open(tone, "wb") as out:
            out.setnchannels(2)
            out.setsampwidth(2)
            out.setframerate(48000)
            for _ in range(30 * 60):
                out.writeframes(second)
        self.play_again()

    def play_again(self):
        """A new player per row: one outlived by AudioSync's own sink can stay silent."""
        if self.player:
            self.player.kill()
            self.player.wait(10)
        self.player = subprocess.Popen(["pw-play", self.tone])

    def save_state(self, why, tag="silent"):
        """The sound server's whole graph and links at a moment nothing played, or at a moment `tag` names."""
        name = os.path.join(self.options.work, f"{tag}-{self.options.rows}-{time.strftime('%H%M%S')}")
        player = self.player.poll()
        print(f"silent: {why}; player {'running' if player is None else f'ended {player}'}; "
              f"default {self.default()}; {os.path.basename(name)}", flush=True)
        for command, ending in ((["pw-dump"], "pw-dump.json"), (["pw-link", "-l", "-I"], "links.txt"),
                                (["wpctl", "status"], "wpctl.txt"), (["pw-cli", "ls", "Node"], "nodes.txt"),
                                (["pactl", "list", "sink-inputs"], "sink-inputs.txt")):
            try:
                with open(f"{name}-{ending}", "wb") as out:
                    subprocess.run(command, stdout=out, stderr=subprocess.STDOUT, timeout=20, check=False)
            except (OSError, subprocess.TimeoutExpired) as error:
                print(f"silent: {command[0]}: {error}", flush=True)

    def node_states(self, *names):
        dump = json.loads(subprocess.run(["pw-dump"], check=True, capture_output=True, text=True, timeout=20).stdout)
        found = {info.get("props", {}).get("node.name"): info.get("state") for info in (o.get("info") or {} for o in dump)}
        return [found.get(name) for name in names]

    def pactl(self, *words):
        return subprocess.run(["pactl", *words], check=True, capture_output=True, text=True, timeout=20).stdout.strip()

    def default(self):
        return self.pactl("get-default-sink")

    def set_default(self, sink):
        self.pactl("set-default-sink", sink)

    def sink(self, name):
        return next(s for s in json.loads(self.pactl("--format=json", "list", "sinks")) if s["name"] == name)

    def volume(self, sink):
        return max(v["value"] for v in self.sink(sink)["volume"].values()) / 65536

    def volume_db(self, sink):
        return gain_db(100 * self.volume(sink))

    def muted(self, sink):
        return self.sink(sink)["mute"]

    def set_volume(self, sink, level):
        self.pactl("set-sink-volume", sink, str(round(level * 65536)))

    def set_mute(self, sink, mute):
        self.pactl("set-sink-mute", sink, "1" if mute else "0")

    def step_up(self, sink):
        self.pactl("set-sink-volume", sink, "+5%")

    def stream(self, on):
        import gi
        gi.require_version("Atspi", "2.0")
        from gi.repository import Atspi, GLib

        def switch():
            desktop = Atspi.get_desktop(0)
            for i in range(desktop.get_child_count()):
                try:
                    app = desktop.get_child_at_index(i)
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

        node = wait("the Streaming switch", 30, switch)
        states = node.get_state_set()
        is_on = states.contains(Atspi.StateType.CHECKED) or states.contains(Atspi.StateType.PRESSED)
        if is_on != on:
            node.get_action_iface().do_action(0)
        print(f"streaming: was {is_on}, asked {on}", flush=True)

    def end_app(self):
        try:
            os.killpg(self.app.pid, 15)
            self.app.wait(15)
        except (ProcessLookupError, subprocess.TimeoutExpired):
            self.app.kill()


def make_windows():
    from ctypes import POINTER, byref, c_float, c_int, c_long, c_longlong, c_uint, c_ulong, c_void_p, c_wchar_p, cast

    ole32 = ctypes.windll.ole32
    ole32.CoCreateInstance.argtypes = [c_void_p, c_void_p, c_ulong, c_void_p, c_void_p]

    def guid(text):
        raw = (ctypes.c_byte * 16)()
        ole32.CLSIDFromString(c_wchar_p(text), byref(raw))
        return raw

    def call(face, slot, *args, check=True):
        """Calls a COM method by its vtable slot."""
        kinds = [type(a) if isinstance(a, ctypes._SimpleCData) else c_void_p for a in args]
        method = ctypes.WINFUNCTYPE(c_long, c_void_p, *kinds)(cast(face, POINTER(POINTER(c_void_p)))[0][slot])
        result = method(face, *args)
        if check and result < 0:
            raise OSError(f"COM slot {slot}: 0x{result & 0xFFFFFFFF:08X}")
        return result

    def create(cls, iid):
        ole32.CoInitializeEx(None, 0)
        face = c_void_p()
        result = ole32.CoCreateInstance(byref(guid(cls)), None, 23, byref(guid(iid)), byref(face))
        if result < 0:
            raise OSError(f"CoCreateInstance {cls}: 0x{result & 0xFFFFFFFF:08X}")
        return face

    def devices():
        return create("{BCDE0395-E52F-467C-8E3D-C4579291692E}", "{A95664D2-9614-4F35-A746-DE8DB63617E6}")

    def release(face):
        call(face, 2, check=False)

    def activate(sink, iid):
        enumerator, device, face = devices(), c_void_p(), c_void_p()
        call(enumerator, 5, c_wchar_p(sink), byref(device))
        call(device, 3, byref(guid(iid)), c_ulong(23), c_void_p(), byref(face))
        release(device)
        release(enumerator)
        return face

    def default_id(enumerator, flow=0, role=0):
        device, text = c_void_p(), c_void_p()
        if call(enumerator, 4, c_int(flow), c_int(role), byref(device), check=False) < 0:
            return None
        call(device, 5, byref(text))
        release(device)
        found = ctypes.wstring_at(text)
        ole32.CoTaskMemFree(text)
        return found

    AUDIO_CLIENT = "{1CB9AD4C-DBFA-4C32-B178-C2F568A703B2}"
    QUERY = ctypes.WINFUNCTYPE(c_long, c_void_p, c_void_p, POINTER(c_void_p))
    COUNT = ctypes.WINFUNCTYPE(c_ulong, c_void_p)
    COMPLETED = ctypes.WINFUNCTYPE(c_long, c_void_p, c_void_p)

    def completion(done):
        """An IActivateAudioInterfaceCompletionHandler that any thread may call. The caller keeps it alive."""
        known = [bytes(guid(iid)) for iid in ("{00000000-0000-0000-C000-000000000046}",
                                              "{41D949AB-9862-444A-80F6-C261334DA5EB}",
                                              "{94EA2B94-E9CC-49E0-C0FF-EE64CA8F5B90}")]

        def query(this, iid, out):
            found = ctypes.string_at(iid, 16) in known
            out[0] = this if found else None
            return 0 if found else -2147467262

        def completed(_this, _operation):
            done.set()
            return 0

        slots = (QUERY(query), COUNT(lambda _: 1), COUNT(lambda _: 1), COMPLETED(completed))
        table = (c_void_p * 4)(*(cast(slot, c_void_p) for slot in slots))
        face = (c_void_p * 1)(ctypes.addressof(table))
        return face, table, slots

    def activate_default_path():
        """The default output as browsers and call apps open it: Windows moves the stream with the app's output."""
        ole32.CoInitializeEx(None, 0)
        done, operation, result, unknown = threading.Event(), c_void_p(), c_long(), c_void_p()
        handler = completion(done)
        code = ctypes.windll.mmdevapi.ActivateAudioInterfaceAsync(
            c_wchar_p("{E6327CAD-DCEC-4949-AE8A-991E976A79D2}"), byref(guid(AUDIO_CLIENT)), None, handler[0],
            byref(operation))
        if code < 0 or not done.wait(5):
            raise OSError(f"ActivateAudioInterfaceAsync: 0x{code & 0xFFFFFFFF:08X}")
        call(operation, 3, byref(result), byref(unknown))
        if result.value < 0:
            raise OSError(f"the default path: 0x{result.value & 0xFFFFFFFF:08X}")
        return service_of(unknown, AUDIO_CLIENT)

    def open_stream(sink, flags, client=None):
        """A shared-mode client in the mix format: client, rate, channels."""
        client, form = client or activate(sink, AUDIO_CLIENT), c_void_p()
        call(client, 8, byref(form))
        head = ctypes.string_at(form, 16)
        channels, rate = int.from_bytes(head[2:4], "little"), int.from_bytes(head[4:8], "little")
        if int.from_bytes(head[14:16], "little") != 32:
            raise OSError("the mix format is not 32-bit float")
        call(client, 3, c_int(0), c_ulong(flags), c_longlong(2_000_000), c_longlong(0), form, c_void_p())
        return client, rate, channels

    def service(client, iid):
        face = c_void_p()
        call(client, 14, byref(guid(iid)), byref(face))
        return face

    def record(recording, sink):
        """The endpoint's loopback, stamped with Windows' own capture time."""
        while True:
            try:
                client, rate, channels = open_stream(sink, 0x20000)
                capture = service(client, "{C8ADBD64-E71E-48A0-A4DE-185C395CD317}")
                call(client, 10)
                size, held, due = rate // 100 * channels, array.array("f"), 0.0
                got = empty = 0
                told = now()
                while True:
                    if now() - told >= 1:
                        # Told with no frames too, so a recorder that stopped isn't taken for silence.
                        print(f"status frames={got} empty={empty}", flush=True)
                        got = empty = 0
                        told = now()
                    data, frames, flags, position = c_void_p(), c_uint(), c_ulong(), c_longlong()
                    if call(capture, 3, byref(data), byref(frames), byref(flags), c_void_p(), byref(position)) != 0:
                        time.sleep(0.004)
                        continue
                    at, count = position.value / 1e7, frames.value * channels
                    got += frames.value
                    empty += frames.value if flags.value & 2 else 0
                    if held and abs(at - due) > 0.02:
                        held = array.array("f")
                    if flags.value & 2:
                        held.extend([0.0] * count)
                    else:
                        held.frombytes(ctypes.string_at(data, count * 4))
                    call(capture, 4, frames)
                    due = at + frames.value / rate
                    while len(held) >= size:
                        block = held[:size]
                        left = block[0::channels]
                        if channels > 2:
                            block = left + block[1::channels]
                        recording.add(due - len(held) / channels / rate, block, left)
                        held = held[size:]
            except OSError as error:
                print(f"recording {recording.name}: {error}, opened again", flush=True)
                time.sleep(0.5)

    every_channel = threading.Event()
    # "play", "pause" with the stream kept, or "close" with none open.
    wanted = ["play"]

    def play(fixed=None, tells=False, peak=TONE_PEAK, hz=MUSIC_HZ, clicks=False):
        """The tone on the default output, moving with it as apps do: in front left and right as
        Windows places a stereo app, or in every channel while `every_channel` is set. On the
        output `fixed` when given."""
        cycle, phase, enumerator = [peak * math.sin(2 * math.pi * hz * i / 48000) for i in range(480)], 0, devices()
        if clicks:
            cycle = click_second(48000)
        while True:
            while wanted[0] == "close":
                time.sleep(0.005)
            try:
                sink = fixed or default_id(enumerator)
                client, rate, channels = open_stream(sink, 0)
                if rate != 48000:
                    raise OSError(f"{sink} runs at {rate} Hz")
                render, size = service(client, "{F294ACFC-3146-4483-A7BF-ADDCA7C260E2}"), c_uint()
                call(client, 4, byref(size))
                wrote, told, total, started = 0, now(), 0, False
                while (fixed or default_id(enumerator)) == sink and wanted[0] != "close":
                    if started != (wanted[0] == "play"):
                        started = not started
                        call(client, 10 if started else 11)
                        if tells and started:
                            print(f"moved {time.time():.3f} {sink}", flush=True)
                    if not started:
                        time.sleep(0.005)
                        continue
                    if tells and now() - told >= 1:
                        print(f"status sink={sink} wrote={wrote}", flush=True)
                        wrote, told = 0, now()
                    padding, data = c_uint(), c_void_p()
                    call(client, 6, byref(padding))
                    frames = min(size.value, 2400) - padding.value
                    if frames > 0:
                        sounding = channels if every_channel.is_set() else 2
                        samples = array.array("f", [cycle[(phase + i) % len(cycle)] if c < sounding else 0.0
                                                    for i in range(frames) for c in range(channels)])
                        call(render, 3, c_uint(frames), byref(data))
                        ctypes.memmove(data, samples.tobytes(), len(samples) * 4)
                        call(render, 4, c_uint(frames), c_ulong(0))
                        phase = (phase + frames) % len(cycle)
                        wrote += frames
                        total += frames
                    time.sleep(0.005)
                if tells:
                    print(f"left {sink} {total}", flush=True)
                call(client, 11)
                release(render)
                release(client)
            except OSError as error:
                print(f"player: {error}, opened again", flush=True)
                time.sleep(0.2)

    def call_mic(on, tell):
        client, _, channels = open_stream(default_id(devices(), 1), 0)
        capture = service(client, "{C8ADBD64-E71E-48A0-A4DE-185C395CD317}")
        call(client, 10)
        tell()
        heard = None
        while on.is_set():
            data, frames, flags = c_void_p(), c_uint(), c_ulong()
            if call(capture, 3, byref(data), byref(frames), byref(flags), c_void_p(), c_void_p()) == 0:
                samples = [] if flags.value & 2 else array.array("f", ctypes.string_at(data, frames.value * channels * 4))
                loud = max(map(abs, samples), default=0.0) > 0.01
                if frames.value and loud != heard:
                    heard = loud
                    print(f"call app: mic {'hears sound' if loud else 'is silent'} from {clock()}", flush=True)
                call(capture, 4, frames)
            else:
                time.sleep(0.005)
        call(client, 11)
        release(capture)
        release(client)

    def call_tone(on, tell):
        client, rate, channels = open_stream(None, 0, activate_default_path())
        if rate != 48000:
            raise OSError(f"the default path runs at {rate} Hz")
        render, size, wave, phase = service(client, "{F294ACFC-3146-4483-A7BF-ADDCA7C260E2}"), c_uint(), call_wave(), 0
        call(client, 4, byref(size))
        call(client, 10)
        tell()
        while on.is_set():
            padding, data = c_uint(), c_void_p()
            call(client, 6, byref(padding))
            frames = min(size.value, 2400) - padding.value
            if frames > 0:
                samples = array.array("f", [wave[(phase + i) % 480] if c < 2 else 0.0
                                            for i in range(frames) for c in range(channels)])
                call(render, 3, c_uint(frames), byref(data))
                ctypes.memmove(data, samples.tobytes(), len(samples) * 4)
                call(render, 4, c_uint(frames), c_ulong(0))
                phase = (phase + frames) % 480
            time.sleep(0.005)
        call(client, 11)
        release(render)
        release(client)

    def relay(source, target):
        """What an equalizer on a virtual cable does: the cable, its loopback or its recording side, played on to a speaker."""
        client, rate, channels = open_stream(source, 0 if source.startswith("{0.0.1.") else 0x20000)
        out, out_rate, out_channels = open_stream(target, 0)
        if rate != out_rate:
            raise OSError(f"the cable runs at {rate} Hz, the speaker at {out_rate} Hz")
        capture = service(client, "{C8ADBD64-E71E-48A0-A4DE-185C395CD317}")
        render, size = service(out, "{F294ACFC-3146-4483-A7BF-ADDCA7C260E2}"), c_uint()
        call(out, 4, byref(size))
        call(client, 10)
        call(out, 10)
        while True:
            data, frames, flags = c_void_p(), c_uint(), c_ulong()
            if call(capture, 3, byref(data), byref(frames), byref(flags), c_void_p(), c_void_p()) != 0:
                time.sleep(0.002)
                continue
            heard = array.array("f", [0.0] * (frames.value * channels))
            if not flags.value & 2:
                heard = array.array("f", ctypes.string_at(data, frames.value * channels * 4))
            call(capture, 4, frames)
            padding, buffer = c_uint(), c_void_p()
            call(out, 6, byref(padding))
            count = min(frames.value, size.value - padding.value)
            if count > 0:
                samples = array.array("f", [heard[i * channels + c] if c < min(2, channels) else 0.0
                                            for i in range(count) for c in range(out_channels)])
                call(render, 3, c_uint(count), byref(buffer))
                ctypes.memmove(buffer, samples.tobytes(), len(samples) * 4)
                call(render, 4, c_uint(count), c_ulong(0))

    def answer_for_the_interface(held, app):
        """At each line on the input, asks Windows for the interface that gives an app its own output, by AudioSync's own
        call: the class by its name, in the multithreaded apartment, entered and left each time. AudioSync's other threads
        keep that apartment alive; with `held`, so does this process. After a failure also from a single-threaded apartment
        and at the library itself, where it then reads the output of the process `app`."""
        combase = ctypes.WinDLL("combase")
        name = "Windows.Media.Internal.AudioPolicyConfig"
        iid = guid("{AB3D4648-E242-459F-B02F-541C70306324}" if sys.getwindowsversion().build >= 21390
                   else "{2A59116D-6C4F-45E0-A74F-707E3FEF9258}")
        text, cookie = c_void_p(), c_void_p()
        combase.WindowsCreateString(c_wchar_p(name), c_uint(len(name)), byref(text))

        def code(result):
            return f"0x{result & 0xFFFFFFFF:08X}"

        def asked(activate):
            base, face, read = c_void_p(), c_void_p(), c_void_p()
            result = activate(base)
            if result < 0:
                return code(result)
            told = call(base, 0, byref(iid), byref(face), check=False)
            if told < 0:
                return f"{code(result)}, its interface {code(told)}"
            reads = call(face, 26, c_uint(int(app)), c_int(0), c_int(0), byref(read), check=False)
            return f"{code(result)}, its interface {code(told)}, reads an app's output {code(reads)}"

        def by_name(base):
            return combase.RoGetActivationFactory(text, byref(guid("{AF86E2E0-B12D-4C6A-9C5A-D7AA65101E90}")), byref(base))

        def at_the_library(base):
            return ctypes.WinDLL("AudioSes.dll", winmode=0x800).DllGetActivationFactory(text, byref(base))

        def from_an_apartment(flags, activate):
            kind, qualifier = c_int(-9), c_int(-9)
            entered = ole32.CoInitializeEx(None, flags)
            ole32.CoGetApartmentType(byref(kind), byref(qualifier))
            told = asked(activate)
            if entered >= 0:
                ole32.CoUninitialize()
            return f"CoInitializeEx({flags}) {code(entered)}, apartment {kind.value}/{qualifier.value}: {told}"

        if held:
            combase.CoIncrementMTAUsage(byref(cookie))
        for line in sys.stdin:
            told = [from_an_apartment(0, by_name)]
            if told[0].split(": ")[1].startswith("0x8") and "library" in line:
                threads = threading.Thread(target=lambda: told.append(f"single-threaded, {from_an_apartment(2, by_name)}"))
                threads.start()
                threads.join()
                told.append(f"at the library, {from_an_apartment(0, at_the_library)}")
                told.append(f"by name again, {from_an_apartment(0, by_name)}")
            print(" | ".join(told), flush=True)
        os._exit(0)

    def helper(kind, sink="", app=""):
        """A player or a recorder as a process of its own, as a user's are: AudioSync captures the whole
        tree of a process that plays on another output, and this script started AudioSync."""
        def start():
            return subprocess.Popen([app], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).pid

        if kind == "call":
            run_call_app(mic=call_mic, tone=call_tone)
        if kind.startswith("realcall"):
            real_call_app(kind.endswith("silent"))
        if kind == "relay":
            relay(sink, app)
        if kind == "interface":
            answer_for_the_interface(sink == "held", app)
        if kind == "middle":
            print(start(), flush=True)
            os._exit(0)

        def obey():
            for word in map(str.strip, sys.stdin):
                if word in ("play", "pause", "close"):
                    wanted[0] = word
                else:
                    (every_channel.set if word == "every" else every_channel.clear)()
            os._exit(0)

        threading.Thread(target=obey, daemon=True).start()
        if kind == "onsets":
            class Told(Clicks):
                def add(self, at, samples, left):
                    # Windows stamps what an output plays, so its blocks bear their own time.
                    first = self.frames
                    super().add(at, samples, left)
                    for frame in self.heard:
                        print(f"onset {at + (frame - first) / 48000:.6f}", flush=True)
                    self.heard.clear()

            record(Told(sink, 48000), sink)
        if kind == "wire":
            tell_wire(int(sink))
        if kind == "record":
            class Printed(Recording):
                def add(self, at, samples, left):
                    print(f"{at:.4f} {block_db(samples):.2f} " + " ".join(f"{db:.2f}" for db in tone_dbs(left)), flush=True)

            record(Printed(sink), sink)
        if app:
            # 30 dB down the launcher adds 0.3 dB at most to the app that plays on the default.
            peak = TONE_PEAK / 10 ** 1.5 if kind.endswith("-beside-another") else TONE_PEAK
            threading.Thread(target=play, args=(sink, False, peak), daemon=True).start()
            time.sleep(3)
            if kind.startswith("start-through"):
                middle = [sys.executable, "-I", os.path.abspath(__file__), "--helper", "middle", "", app]
                # Not this process's input: `obey` is reading it, and Python hangs at its start on such a pipe.
                done = subprocess.run(middle, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, timeout=60, check=True)
                print(int(done.stdout), flush=True)
            else:
                print(start(), flush=True)
            while True:
                time.sleep(60)
        wanted[0] = sink or "play"
        if kind == "play-clicks":
            play(tells=True, clicks=True)
        play(tells=True, hz=SECOND_HZ if kind == "play-second" else MUSIC_HZ)

    def start_helper(*words, env=None, python=sys.executable):
        return subprocess.Popen([python, "-I", "-u", os.path.abspath(__file__), "--helper", *words],
                                stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=env)

    def start_recorder(recording, sink):
        process = start_helper("record", sink)
        recording.status = (0.0, "")

        def read():
            for line in process.stdout:
                if line.startswith("status "):
                    recording.status = (now(), line[7:].strip())
                    continue
                try:
                    at, db, music, voice, *second = map(float, line.split())
                except ValueError:
                    print(f"recorder {recording.name}: {line.strip()}", flush=True)
                    continue
                recording.blocks.append((at, db))
                recording.tones.append((at, music, voice))
                recording.seconds.extend((at, db) for db in second)

        threading.Thread(target=read, daemon=True).start()
        return process

    def told_onsets(kind, where):
        """The process that times clicks, and the list it fills."""
        process, onsets = start_helper(kind, where), []

        def read():
            for line in process.stdout:
                if line.startswith("onset "):
                    onsets.append(float(line.split()[1]))
                elif not line.startswith("status "):
                    print(f"{kind}: {line.strip()}", flush=True)

        threading.Thread(target=read, daemon=True).start()
        return process, onsets

    METER = "{C02216F6-8C67-4B5B-9D00-D008E73E0064}"

    def service_of(session, iid):
        face = c_void_p()
        call(session, 0, byref(guid(iid)), byref(face))
        return face

    class Started:
        """An app another process started, by its ID."""

        def __init__(self, pid):
            self.pid = pid

        def poll(self):
            listed = subprocess.run(["tasklist", "/NH", "/FI", f"PID eq {self.pid}"], capture_output=True, text=True,
                                    timeout=30).stdout
            return None if str(self.pid) in listed else 0

        def wait(self, seconds):
            wait("the app's end", seconds, lambda: self.poll() is not None)

        def kill(self):
            subprocess.Popen(["taskkill", "/PID", str(self.pid), "/F"])

    # Another writer than AudioSync, as the volume flyout is.
    writer = guid("{6E9D0C54-3C0B-4B0E-9B0D-3F2B6D6A51C7}")

    class Windows(Host):
        group = {}

        def __init__(self, options):
            super().__init__(options)
            self.data = os.path.join(os.environ["LOCALAPPDATA"], "AudioSync")
            self.log = os.path.join(os.environ["TEMP"], "audiosync-debug.log")
            self.enumerator = devices()
            self.recorders = []
            self.start_recorders()
            self.player = self.starter = self.relay_app = None
            self.player_python = sys.executable
            self.starter_sink, self.starter_kind = None, "start"
            self.play_again()

        def start_recorders(self):
            self.recorders += [(name, start_recorder(self.recordings[name], sink)) for name, sink in self.ids.items()
                               if name not in dict(self.recorders)]

        def record(self, recording, sink):
            return start_recorder(recording, sink)

        def stop_recorders(self, names="ABC"):
            for name, process in self.recorders:
                if name in names:
                    process.kill()
                    process.wait(10)
            self.recorders = [(name, process) for name, process in self.recorders if name not in names]

        def be_there(self, name, there):
            """An endpoint gone or back, which every stream on it notices as an unplugged one: the way that did it, and when it
            was asked. First as the Sound window's Disable has it; pnputil answered 0 for the endpoint's own device and Windows
            still listed it (run 51312605297), so last comes the device of its driver, with all that one's outputs."""
            sink = self.ids.get(name, name)

            def state():
                device, found = c_void_p(), c_ulong()
                call(self.enumerator, 5, c_wchar_p(sink), byref(device))
                call(device, 6, byref(found))
                release(device)
                return found.value

            def visible():
                # Undocumented, the slot after the one that sets the default.
                policy = create("{870AF99C-171D-4F9E-AF0D-E63DF40C2BC9}", "{F8679F50-850A-41CF-9C72-430F290290C8}")
                return f"0x{call(policy, 14, c_wchar_p(sink), c_int(there), check=False) & 0xFFFFFFFF:08X}"

            def pnputil(device):
                done = subprocess.run(["pnputil", f"/{'enable' if there else 'disable'}-device", device], capture_output=True,
                                      text=True, timeout=60)
                return f"{done.returncode} {done.stdout.strip()} {done.stderr.strip()}"

            def driver():
                script = (f"(Get-PnpDeviceProperty -InstanceId 'SWD\\MMDEVAPI\\{sink}' -KeyName "
                          "'DEVPKEY_Device_Parent').Data")
                found = subprocess.run(["pwsh", "-NoProfile", "-Command", script], capture_output=True, text=True, timeout=60)
                return pnputil(found.stdout.strip())

            for way, act in (("policy", visible), ("endpoint-device", lambda: pnputil(f"SWD\\MMDEVAPI\\{sink}")),
                             ("driver-device", driver)):
                asked = now()
                said = act()
                gone = until(10, lambda: (state() == 1) == there)
                print(f"{name} {'back' if there else 'out'} by {way}: {said}, state {state()}", flush=True)
                if gone:
                    return way, asked
            raise RuntimeError(f"{name} is {'not back' if there else 'still there'}")

        def unplug(self, name):
            self.stop_recorders(name)
            return self.be_there(name, False)

        def plug(self, name, record=True):
            self.be_there(name, True)
            if record:
                self.start_recorders()

        def drop_receiver(self):
            """The receiver ends in the middle of the stream. Its container stays, whose processes this machine sees as its own."""
            subprocess.run(["taskkill", "/IM", "stranger_rx.exe", "/F"], capture_output=True, check=True, timeout=30)
            self.receiver.wait(20)

        def play_again(self, wanted="play"):
            if REAL_APPS and (not self.player or self.player.poll() is not None):
                # The tone made by FFmpeg inside mpv, which follows the default output as it does with a file.
                tone = (f"{TONE_PEAK}*(sin(2*PI*{MUSIC_HZ}*t)+{MARK}*((1+sin(2*PI*t)/2)*sin(2*PI*{MARKS_HZ[0]}*t)"
                        f"+(1+cos(2*PI*t)/2)*sin(2*PI*{MARKS_HZ[1]}*t)))")
                with open(os.path.join(self.options.work, "mpv.log"), "a", encoding="utf-8") as log:
                    self.player = subprocess.Popen([os.environ["MPV"], "--no-config", "--no-video", "--no-input-terminal",
                                                    "--volume=100", f"av://lavfi:aevalsrc={tone}|{tone}:s=48000"],
                                                   stdin=subprocess.PIPE, stdout=log, stderr=subprocess.STDOUT, text=True)
                self.player_moves, self.player_left = [], []
                self.player_status = self.player_moved = (0.0, "")
            if not self.player or self.player.poll() is not None:
                self.player = player = start_helper("play", wanted, python=self.player_python)
                self.player_moves = []
                self.player_left = []
                self.player_status = (0.0, "")
                self.player_moved = (0.0, "")

                def read():
                    for line in player.stdout:
                        if line.startswith("status "):
                            self.player_status = (now(), line[7:].strip())
                        elif line.startswith("moved "):
                            at, sink = line.split()[1:]
                            self.player_moved = (float(at), sink)
                            self.player_moves.append(self.player_moved)
                        elif line.startswith("left "):
                            sink, frames = line.split()[1:]
                            self.player_left.append((sink, int(frames)))
                        else:
                            print(line.strip(), flush=True)

                threading.Thread(target=read, daemon=True).start()

        def time_clicks(self, kind, where):
            return told_onsets(kind, where)

        def click(self):
            """The click train in the place of the music, which follows the default as the music does."""
            self.player.kill()
            self.player.wait(10)
            self.player = start_helper("play-clicks", "play")
            threading.Thread(target=self.player.stdout.read, daemon=True).start()

        def silence(self):
            self.player.kill()

        def tell_player(self, word):
            self.player.stdin.write(word + "\n")
            self.player.stdin.flush()

        def player_of_its_own(self, exe):
            """The player under an executable no other process runs: Windows keeps an app's output by it."""
            self.player.kill()
            self.player.wait(10)
            self.player_python = os.path.join(os.path.dirname(sys.executable), exe)
            if not os.path.exists(self.player_python):
                shutil.copy(sys.executable, self.player_python)

        def relay(self, source, target):
            """Under an executable of its own, as an equalizer app is."""
            path = os.path.join(os.path.dirname(sys.executable), "proofeq.exe")
            if not os.path.exists(path):
                shutil.copy(sys.executable, path)
            self.relay_app = start_helper("relay", source, target, python=path)
            return self.relay_app

        def second_player(self, python, kind="play"):
            return start_helper(kind, "play", python=python)

        def microphone(self):
            return default_id(devices(), 1)

        def calls_on(self):
            """The output Windows uses for calls."""
            return self.label(default_id(self.enumerator, role=2))

        def call_python(self):
            """Under an executable of its own: AudioSync leaves an app out by its executable, and this
            script's player must stay in."""
            path = os.path.join(os.path.dirname(sys.executable), "proofcall.exe")
            if not os.path.exists(path):
                shutil.copy(sys.executable, path)
            return path

        def set_layout(self, sink, channels, mask):
            """The output's speakers, as the sound settings' Configure does, at 48 kHz."""
            # Undocumented, as windows_8ch_fold.ps1 has it: 16-bit PCM for the device, 32-bit float for the mix.
            policy = create("{870AF99C-171D-4F9E-AF0D-E63DF40C2BC9}", "{F8679F50-850A-41CF-9C72-430F290290C8}")

            def form(bits, kind):
                block = channels * bits // 8
                return struct.pack("<HHIIHHHHI", 0xFFFE, channels, 48000, 48000 * block, block, bits, 22, bits, mask) + bytes(
                    guid(f"{{0000000{kind}-0000-0010-8000-00AA00389B71}}"))

            call(policy, 6, c_wchar_p(sink), ctypes.create_string_buffer(form(16, 1)),
                 ctypes.create_string_buffer(form(32, 3)))

        def quit_as_a_person(self):
            script = os.path.join(os.path.dirname(os.path.abspath(__file__)), "windows_quit.ps1")
            old = ["-OldFront"] if os.environ.get("OLD_FRONT") == "true" else []
            done = subprocess.run(["pwsh", "-NoProfile", "-File", script, str(self.app.pid), self.options.work, *old],
                                  capture_output=True, text=True, timeout=150)
            print(done.stdout.strip(), done.stderr.strip(), flush=True)
            if done.returncode:
                self.end_app()
            self.app = None
            return "killed" if done.returncode else "ctrl-q"

        def audiosync_pids(self):
            listed = subprocess.run(["tasklist", "/NH", "/FO", "CSV", "/FI", "IMAGENAME eq audiosync.exe"],
                                    capture_output=True, text=True, timeout=30).stdout
            return [int(line.split('","')[1]) for line in listed.splitlines() if line.startswith('"audiosync.exe"')]

        def audiosync_processes(self):
            return len(self.audiosync_pids())

        def wait_and_weigh(self, seconds):
            """Waits while the guard does: the CPU time it took, in ms, or -1 with no guard there."""
            kernel32, pids = ctypes.windll.kernel32, self.audiosync_pids()
            kernel32.OpenProcess.restype = c_void_p

            def spent(process):
                times = [c_longlong() for _ in range(4)]
                if not kernel32.GetProcessTimes(c_void_p(process), *map(byref, times)):
                    raise ctypes.WinError()
                return (times[2].value + times[3].value) / 10_000

            guards = [kernel32.OpenProcess(0x1000, False, pid) for pid in pids]
            before = [spent(guard) for guard in guards if guard]
            time.sleep(seconds)
            return sum(spent(guard) for guard in guards if guard) - sum(before) if before else -1.0

        def policy(self):
            """Windows' undocumented per-app output, as the app's wasapi/app_output.rs declares it."""
            ole32.CoInitializeEx(None, 0)
            combase, name, factory = ctypes.windll.combase, c_void_p(), c_void_p()
            text = "Windows.Media.Internal.AudioPolicyConfig"
            combase.WindowsCreateString(c_wchar_p(text), c_uint(len(text)), byref(name))
            result = combase.RoGetActivationFactory(name, byref(guid("{AB3D4648-E242-459F-B02F-541C70306324}")),
                                                    byref(factory))
            combase.WindowsDeleteString(name)
            if result < 0:
                raise OSError(f"the per-app output: 0x{result & 0xFFFFFFFF:08X}")
            return factory

        def set_app_output(self, sink, pid=None):
            """The player's output, or that of the app this process belongs to; none of its own when `sink` is empty."""
            combase, name = ctypes.windll.combase, c_void_p()
            text = rf"\\?\SWD#MMDEVAPI#{sink}#{{e6327cad-dcec-4949-ae8a-991e976a79d2}}" if sink else ""
            combase.WindowsCreateString(c_wchar_p(text), c_uint(len(text)), byref(name))
            for role in (0, 1):
                call(self.policy(), 25, c_uint(pid or self.player.pid), c_int(0), c_int(role), name)
            combase.WindowsDeleteString(name)

        def call_process(self, sink):
            """The one of Chrome's processes that plays the call, which is on `sink` from here on."""
            listed = subprocess.run(["tasklist", "/FI", "IMAGENAME eq chrome.exe", "/FO", "CSV", "/NH"],
                                    capture_output=True, text=True, timeout=60).stdout
            for pid in (int(line.split('","')[1]) for line in listed.splitlines() if '","' in line):
                with contextlib.suppress(OSError):
                    self.set_app_output(sink, pid)
                    return pid
            raise RuntimeError("none of Chrome's processes takes an output of its own")

        def app_output(self):
            """What the player is set to, per role: an output's label, or "default"."""
            combase, told = ctypes.windll.combase, []
            combase.WindowsGetStringRawBuffer.restype = c_wchar_p
            for role in (0, 1):
                name = c_void_p()
                if call(self.policy(), 26, c_uint(self.player.pid), c_int(0), c_int(role), byref(name), check=False) < 0:
                    told.append("unread")
                    continue
                text = combase.WindowsGetStringRawBuffer(name, None) or ""
                told.append(self.label(text.split("#")[2]) if text.count("#") > 2 else text or "default")
                combase.WindowsDeleteString(name)
            return "+".join(told)

        def sign_in_entry(self):
            import winreg

            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, r"Software\Microsoft\Windows\CurrentVersion\Run") as key:
                try:
                    return bool(winreg.QueryValueEx(key, "AudioSync Restore Outputs")[0])
                except FileNotFoundError:
                    return False

        def update(self, setup):
            log = os.path.join(self.options.work, "update.log")
            done = subprocess.run([setup, "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/ALLUSERS", f"/LOG={log}"],
                                  timeout=240)
            if done.returncode:
                raise RuntimeError(f"the update ended with {done.returncode}")

        def version(self):
            asked = f"(Get-Item '{self.options.app}').VersionInfo.ProductVersion + ' ' + (Get-FileHash '{self.options.app}').Hash"
            return "-".join(subprocess.run(["pwsh", "-NoProfile", "-Command", asked], capture_output=True, text=True,
                                           timeout=60).stdout.split())[:24]

        def open_app(self, env):
            if not self.starter_sink:
                return super().open_app(env)
            self.starter = start_helper(self.starter_kind, self.starter_sink, self.options.app, env=env)
            return Started(int(self.starter.stdout.readline()))

        def others(self):
            """The active outputs that aren't A, B or C: VB-CABLE's, AudioSync's stand-in among them."""
            found, count = c_void_p(), c_uint()
            call(self.enumerator, 3, c_int(0), c_ulong(1), byref(found))
            call(found, 3, byref(count))
            sinks = []
            for i in range(count.value):
                device, text = c_void_p(), c_void_p()
                call(found, 4, c_uint(i), byref(device))
                call(device, 5, byref(text))
                sinks.append(ctypes.wstring_at(text))
                ole32.CoTaskMemFree(text)
                release(device)
            release(found)
            return [sink for sink in sinks if sink not in self.ids.values()]

        def label(self, sink):
            return next((name for name, found in self.ids.items() if found == sink), f"other-{(sink or 'none')[-7:-1]}")

        def process_names(self):
            names = {process.pid: f"recorder-{name}" for name, process in self.recorders}
            names |= {self.player.pid: "player", self.app.pid: "app"}
            if self.starter:
                names[self.starter.pid] = "launcher"
            if self.relay_app:
                names[self.relay_app.pid] = "relay"
            return names

        def routes(self, lines):
            """When and how each of these log lines says the whole system is captured."""
            names, told = self.process_names(), []
            for line in lines:
                if "whole system: captured" in line:
                    at = datetime.datetime.fromisoformat(line.split()[0].replace("Z", "+00:00")).timestamp()
                    apps = line.split("processes [")[1].split("]")[0].split(", ") if "processes [" in line else []
                    told.append((at, "+".join(["endpoint" if "from endpoint" in line else "process-loopback-alone",
                                               *(names.get(int(pid), pid) for pid in apps if pid)])))
            return told

        def copies(self, lines, name, changed):
            """When AudioSync's copy on this output started and stopped, in ms after `changed`."""
            told = []
            for line in lines:
                for what in ("started", "stopped"):
                    if f"({self.ids[name]}) {what}:" in line:
                        at = datetime.datetime.fromisoformat(line.split()[0].replace("Z", "+00:00")).timestamp()
                        told.append(f"{1000 * (at - changed):.0f}:{what}")
            return told

        def playing(self):
            """The processes with an active session on each output and the peak each meter reads, the
            output's own first, as AudioSync tells a player from a recorder by them."""
            names = self.process_names()

            def peak(meter):
                read = c_float()
                call(meter, 3, byref(read))
                release(meter)
                return f"{read.value:.3f}"

            told = []
            for sink in [*self.ids.values(), *self.others()]:
                manager, sessions, count = activate(sink, "{77AA99A0-1BD6-484F-8BC7-2C654C9A9B6F}"), c_void_p(), c_int()
                call(manager, 5, byref(sessions))
                call(sessions, 3, byref(count))
                found = []
                for i in range(count.value):
                    session, state, pid = c_void_p(), c_int(), c_ulong()
                    call(sessions, 4, c_int(i), byref(session))
                    call(session, 3, byref(state))
                    control = service_of(session, "{BFB7FF88-7239-4FC9-8FA2-07C950BE9C6D}")
                    call(control, 14, byref(pid))
                    release(control)
                    if state.value == 1:
                        found.append(f"{names.get(pid.value, 'process')}-{pid.value}={peak(service_of(session, METER))}")
                    release(session)
                release(sessions)
                release(manager)
                told.append(f"{self.label(sink)}={peak(activate(sink, METER))}:{'+'.join(sorted(found)) or '-'}")
            return " ".join(told)

        def new_log_lines(self, seen):
            """The app's log lines past the first `seen` on its route, default output and stand-in."""
            with open(self.log, encoding="utf-8", errors="replace") as log:
                lines = log.read().splitlines()
            words = ("captur", "default", "whole system", "silent", "endpoint", "sound", "level:", "started", "stopped",
                     "session", "error", "failed", "muted", "double", "format")
            return len(lines), [line for line in lines[seen:] if any(word in line for word in words)]

        def facts(self, sink):
            """What decides how AudioSync treats a capture of this output."""
            hardware, form = c_ulong(), c_void_p()
            call(activate(sink, "{1CB9AD4C-DBFA-4C32-B178-C2F568A703B2}"), 8, byref(form))
            head = ctypes.string_at(form, 8)
            call(self.endpoint(sink), 19, byref(hardware))
            return (f"channels={head[2]} rate={int.from_bytes(head[4:8], 'little')} hardware_support={hardware.value} "
                    f"hardware_volume={bool(hardware.value & 1)} at={100 * self.volume(sink):.0f} "
                    f"db={self.volume_db(sink):.2f} muted={self.muted(sink)}")

        def raw_loopback(self, sink):
            """Its loopback at 100% and 70% with the tone on it and AudioSync off."""
            heard, before = Recording("raw"), self.volume(sink)
            recorder = start_recorder(heard, sink)
            self.set_default(sink)
            levels = []
            for level in (1.0, 0.7):
                self.set_volume(sink, level)
                time.sleep(2)
                levels.append(f"raw_{100 * level:.0f}={heard.level(1.0):.2f} "
                              f"says_{100 * level:.0f}={self.volume_db(sink):.2f}")
            recorder.kill()
            self.set_volume(sink, before)
            return " ".join(levels)

        def tell(self, when):
            print(f"captured output, {when}: {self.facts(self.default())}", flush=True)
            # A lost runner keeps only what was printed.
            with open(self.log, encoding="utf-8", errors="replace") as log:
                told = [line[:300].rstrip() for line in log
                        if any(word in line for word in ("captur", "moved to", " dB", "gain", "channels", "limit"))]
                log.seek(0)
                failed = sum("the double-audio check failed" in line for line in log)
            print("app log: " + "\napp log: ".join(told[-12:]), flush=True)
            print(f"double-audio check failed: {failed} times in the log so far", flush=True)

        def all_channels(self, on):
            self.tell_player("every" if on else "stereo")

        def endpoint(self, sink):
            return activate(sink, "{5CDF2C82-841E-4546-9722-0CF74078229A}")

        def default(self):
            return default_id(self.enumerator)

        def set_default(self, sink, roles=range(3)):
            # Undocumented, as windows_default_device.ps1 has it.
            policy = create("{870AF99C-171D-4F9E-AF0D-E63DF40C2BC9}", "{F8679F50-850A-41CF-9C72-430F290290C8}")
            for role in roles:
                call(policy, 13, c_wchar_p(sink), c_int(role))

        def per_app_library(self, path=None):
            """Where Windows loads the interface from that gives an app its own output; with `path`, moved there first. Only
            the right to restore files may write that key."""
            import winreg
            key = r"SOFTWARE\Microsoft\WindowsRuntime\ActivatableClassId\Windows.Media.Internal.AudioPolicyConfig"
            if path:
                advapi32, kernel32 = ctypes.WinDLL("advapi32", use_last_error=True), ctypes.WinDLL("kernel32")
                kernel32.GetCurrentProcess.restype = c_void_p
                token, opened = c_void_p(), c_void_p()
                if not advapi32.OpenProcessToken(c_void_p(kernel32.GetCurrentProcess()), 0x28, byref(token)):
                    raise ctypes.WinError(ctypes.get_last_error())
                for right in ("SeBackupPrivilege", "SeRestorePrivilege"):
                    wanted = ctypes.create_string_buffer(struct.pack("<IQI", 1, 0, 2))
                    if not advapi32.LookupPrivilegeValueW(None, c_wchar_p(right), byref(wanted, 4)):
                        raise ctypes.WinError(ctypes.get_last_error())
                    advapi32.AdjustTokenPrivileges(token, 0, wanted, 0, None, None)
                    if ctypes.get_last_error():
                        raise ctypes.WinError(ctypes.get_last_error())
                # REG_OPTION_BACKUP_RESTORE.
                failed = advapi32.RegCreateKeyExW(c_void_p(winreg.HKEY_LOCAL_MACHINE), c_wchar_p(key), 0, None, 4, 0x2, None, byref(opened), None)
                if failed:
                    raise ctypes.WinError(failed)
                failed = advapi32.RegSetValueExW(opened, c_wchar_p("DllPath"), 0, 1, c_wchar_p(path), 2 * len(path) + 2)
                advapi32.RegCloseKey(opened)
                if failed:
                    raise ctypes.WinError(failed)
            with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, key) as found:
                return winreg.QueryValueEx(found, "DllPath")[0]

        def interface_asker(self, apartment):
            """A process that asks for the interface behind an app's own output when told to."""
            return start_helper("interface", apartment, str(self.player.pid))

        def volume(self, sink):
            level = c_float()
            call(self.endpoint(sink), 9, byref(level))
            return level.value

        def volume_db(self, sink):
            level = c_float()
            call(self.endpoint(sink), 8, byref(level))
            return level.value

        def muted(self, sink):
            mute = c_int()
            call(self.endpoint(sink), 15, byref(mute))
            return bool(mute.value)

        def set_volume(self, sink, level):
            call(self.endpoint(sink), 7, c_float(level), byref(writer))

        def set_mute(self, sink, mute):
            call(self.endpoint(sink), 14, c_int(mute), byref(writer))

        def step_up(self, sink):
            call(self.endpoint(sink), 17, byref(writer))

        def stream(self, on):
            script = os.path.join(os.path.dirname(os.path.abspath(__file__)), "windows_streaming_switch.ps1")
            done = subprocess.run(["pwsh", "-NoProfile", "-File", script, str(self.app.pid), "on" if on else "off"],
                                  capture_output=True, text=True, timeout=90)
            print(done.stdout.strip(), done.stderr.strip(), flush=True)
            if done.returncode:
                raise RuntimeError("the Streaming switch could not be used")

        def end_app(self):
            subprocess.run(["taskkill", "/PID", str(self.app.pid), "/F"], capture_output=True, check=False,
                           timeout=30)
            self.app.wait(15)

    return Windows, helper


class Proof:
    def __init__(self, host, options):
        self.host = host
        self.new_rules = options.new_rules
        self.only_receiver = options.only_receiver
        self.out = open(os.path.join(options.work, "rows.txt"), "a", encoding="utf-8")
        self.failed = False
        self.round = 0
        self.reference = {}
        self.names = [name for name in "AB" if name in host.ids]
        self.step = ("", math.inf)
        self.marks, self.last = [], {}
        self.mark_every_change()
        threading.Thread(target=self.watch, daemon=True).start()

    def begin(self, step):
        self.step = (step, now() + STEP_LIMIT)
        print(f"{time.strftime('%H:%M:%S')} {step}", flush=True)

    def watch(self):
        """Ends the process when a step hangs, in a sound system call for one; the wrapper runs the next rows."""
        while now() < self.step[1]:
            time.sleep(1)
        self.line(f"ROW row={self.step[0]} verdict=NOT_MEASURED why=hung for {STEP_LIMIT} s")
        faulthandler.dump_traceback(all_threads=True)
        if self.host.app:
            self.host.app.kill()
        os._exit(3)

    def mark_every_change(self):
        """Notes when the rig changes anything, and whether that turns the volume up."""
        host = self.host

        def marked(name, up):
            act = getattr(host, name)

            def noted(*given):
                self.marks.append((now(), clock(), " ".join([name, *(str(g)[-12:] for g in given)]), up(*given)))
                return act(*given)
            setattr(host, name, noted)

        marked("set_volume", lambda sink, level: level > host.volume(sink) + 0.001)
        marked("step_up", lambda sink: True)
        for name in ("set_mute", "set_default", "stream", "start", "end_app"):
            marked(name, lambda *_: False)

    def louder(self, row):
        """Every stretch a speaker played more than 0.5 dB over its last steady level with no volume turned up."""
        end = now()
        for (at, when, what, up), (until, *_) in zip(self.marks, [*self.marks[1:], (end,)]):
            for name in self.names:
                blocks = [(t, db) for t, db in list(self.host.recordings[name].blocks) if at <= t < until]
                last = self.last.get(name)
                over = [(t, db) for t, db in blocks if last is not None and db > last + 0.5]
                if over and not up:
                    self.line(f"LOUDER row={row} speaker={name} after={what.replace(' ', '_')} at={when} last={last:.2f} "
                              f"peak={max(db for _, db in over):.2f} from_ms={1000 * (over[0][0] - at):.0f} "
                              f"to_ms={1000 * (over[-1][0] - at):.0f} blocks_10ms={len(over)}")
                steady = [db for t, db in blocks if t >= until - 1.5]
                # A quick change has no steady end, and the speaker keeps the level before it.
                if len(steady) >= 75 and until - at >= 4 and statistics.median(steady) > SILENT_BELOW:
                    self.last[name] = statistics.median(steady)
        self.marks = [(end, clock(), "going on", False)]

    def line(self, text):
        print(text, flush=True)
        self.out.write(text + "\n")
        self.out.flush()

    def answered(self, row, at, began):
        """Tells of a call whose page lost a request, and gives up on one whose page stopped answering."""
        dropped = [line for when, line in list(self.host.call_said) if when >= began and ": request dropped, " in line]
        if dropped:
            self.line(f"DROPPED row={row} at={at} requests={len(dropped)} why={dropped[0].partition(', ')[2]}")
        if silent := self.host.unanswered(began):
            self.line(f"HUNG row={row} at={at} words={'+'.join(words.replace(' ', '-') for words in silent)}")
            raise HungPage(f"{row}: the page never answered {', '.join(silent)}")

    def row(self, row, checks, judged=False, **numbers):
        """`checks` are the new rules as (what, holds); a `judged` row passes or fails without --new-rules too."""
        broken, judged = [what for what, holds in checks if not holds], judged or self.new_rules
        verdict = "REPORT" if not judged else "FAIL" if broken else "PASS"
        self.failed |= verdict == "FAIL"
        told = " ".join(f"{k}={f'{v:.2f}' if isinstance(v, float) else v}" for k, v in numbers.items())
        self.louder(row)
        self.line(f"ROW row={row} system={'windows' if WINDOWS else 'linux'} "
                  f"rules={'new' if judged else 'none'} verdict={verdict} {told} "
                  f"against_new_rules={'+'.join(broken) or 'none'}")

    def levels(self, tag):
        """Every speaker's level, the slider's position and the master the app shows."""
        host = self.host
        found = {f"{name.lower()}_{tag}": host.played(name) for name in self.names}
        if all(found[f"{name.lower()}_{tag}"] < SILENT_BELOW for name in self.names):
            host.save_state(f"no speaker plays at {tag}")
        found[f"slider_{tag}"] = 100 * host.volume(host.default())
        found[f"a_volume_{tag}"] = 100 * host.volume(host.ids["A"])
        found[f"master_{tag}"] = float(host.state()["master"]["volume"])
        return found

    def others(self):
        """The speakers that aren't the default output."""
        return [name.lower() for name in self.names if name != "A"]

    def set_up(self, volume, mute=False, master=100, row=100, own=True):
        """`own` is whether the computer's own output is on in AudioSync."""
        host = self.host
        host.fresh({"version": 3, "show_virtual_devices": not WINDOWS, "master_volume": master,
                    "outputs": {host.ids[n]: {"enabled": own, "volume": row, "delay_ms": 0} for n in "AB" if n in host.ids}})
        host.start_recorders()
        for name, level in (("A", volume), ("B", 1.0), ("C", 0.4)):
            if name not in host.ids:
                continue
            host.set_mute(host.ids[name], False)
            host.set_volume(host.ids[name], level)
        host.set_default(host.ids["A"])
        host.play_again()
        time.sleep(3)
        heard = host.played("A")
        # Without this a dead player would read as every speaker silent.
        if volume > 0 and abs(heard - host.volume_db(host.ids["A"])) > 0.5:
            host.save_state("the tone before AudioSync starts")
            raise RuntimeError(f"the tone plays at {heard:.2f} dB on the default output before AudioSync starts")
        if self.only_receiver:
            host.stop_recorders()
        host.set_mute(host.ids["A"], mute)
        time.sleep(1)
        self.marks, self.last = [], {"A": host.recordings["A"].level()} if volume > 0 else {}

    def move(self, level=None, mute=None, step=False):
        """What the volume flyout or a key does: to the default output."""
        target = self.host.default()
        if level is not None:
            self.host.set_volume(target, level)
        if step:
            self.host.step_up(target)
        if mute is not None:
            self.host.set_mute(target, mute)
        time.sleep(SETTLE)

    def calibrate(self):
        """What the recordings show of an output's own volume and mute."""
        host, a, c = self.host, self.host.ids["A"], self.host.ids.get("C")
        host.set_default(a)
        seen = {}
        for tag, level, mute in (("100", 1.0, False), ("70", 0.7, False), ("30", 0.3, False), ("0", 0.0, False),
                                 ("muted", 0.7, True)):
            host.set_mute(a, mute)
            host.set_volume(a, level)
            time.sleep(2)
            seen[tag] = host.recordings["A"].level(1.0)
            seen[f"{tag}_says"] = host.volume_db(a)
        host.set_mute(a, False)
        host.mute_recorded = seen["muted"] < SILENT_BELOW
        if c:
            host.set_default(c)
            host.set_volume(c, 1.0)
            time.sleep(2)
            seen["follows_c"], seen["left_a"] = host.recordings["C"].level(1.0), host.recordings["A"].level(1.0)
        self.line("CALIBRATION " + " ".join(f"{k}={v:.2f}" for k, v in seen.items())
                  + f" mute_recorded={host.mute_recorded}")
        off = [t for t in ("100", "70", "30")
               if abs(seen[t] - (seen[f"{t}_says"] if host.volume_recorded else 0)) > 0.5]
        if off or c and (abs(seen["follows_c"]) > 0.5 or seen["left_a"] > SILENT_BELOW):
            host.save_state("the calibration")
            raise SystemExit(f"the recordings don't show what the outputs play: {off or 'the default move'}")

    def outputs(self):
        """Windows: every output's format, kind of volume and raw loopback, before AudioSync starts."""
        host = self.host
        for name, sink in [*host.ids.items(), *((f"other{i}", s) for i, s in enumerate(host.others()))]:
            self.line(f"OUTPUT {name} {host.facts(sink)} {host.raw_loopback(sink)}")

    def every_channel(self):
        """The tone in front left and right, then in every channel of the captured output."""
        host = self.host
        self.set_up(0.7)
        host.launch()
        steps = self.levels("stereo")
        host.all_channels(True)
        began = now()
        time.sleep(20)
        steps.update(self.levels("every"))
        host.all_channels(False)
        climb = [statistics.median(host.recordings["B"].span(began + s, began + s + 1) or [SILENT]) for s in range(20)]
        self.line("CLIMB b_per_second=" + ",".join(f"{db:.2f}" for db in climb))
        time.sleep(SETTLE)
        steps.update(self.levels("stereo_again"))
        self.row("7-tone-in-every-channel", [], **steps)

    def started_by_a_player(self, kind="start"):
        """AudioSync started by an app that plays on another output, whose process tree it is then in."""
        host = self.host
        host.starter_kind = kind
        self.set_up(0.7)
        if not kind.endswith("-beside-another"):
            host.silence()
        host.starter_sink = host.ids.get("C", host.ids["A"])
        heard = self.others()[0]
        began = now()
        host.launch()
        steps = self.levels("on")
        default, launcher = host.default(), host.starter_sink
        steps["launcher_on_default"] = default == launcher
        steps["launcher_plays_on"] = next(name for name, sink in host.ids.items() if sink == launcher)
        self.line(f"PLAYING {host.playing()}")
        steps["route"] = ",".join(route for _, route in host.routes(host.new_log_lines(0)[1])) or "process-loopback-alone"
        time.sleep(10)
        steps[f"{heard}_end"] = host.played(heard.upper())
        climb = [statistics.median(host.recordings[heard.upper()].span(began + s, began + s + 1) or [SILENT])
                 for s in range(round(now() - began) - 1)]
        self.line(f"CLIMB {heard}_per_second=" + ",".join(f"{db:.2f}" for db in climb))
        # From 8 s before the end on, well past the start.
        steps[f"{heard}_furthest_off"] = max(climb[-8:], key=abs)
        self.row({"start": "8a-started-by-an-app-playing-on-another-output",
                  "start-through": "8b-started-by-it-through-a-process-that-ended",
                  "start-beside-another": "8c-started-by-it-while-another-app-plays-on-the-default",
                  "start-through-beside-another": "8d-the-same-through-a-process-that-ended"}[kind],
                 [(f"{heard}_at_the_tone_{tag}_0.5dB", abs(steps[f"{heard}_{tag}"]) <= 0.5)
                  for tag in ("on", "end", "furthest_off")]
                 + [("launcher_not_on_default", default != launcher)], **steps)
        host.quit()
        host.starter.kill()
        host.starter_sink = None

    def started_through_another(self):
        self.started_by_a_player("start-through")

    def started_beside_another(self):
        self.started_by_a_player("start-beside-another")

    def started_through_another_beside_one(self):
        self.started_by_a_player("start-through-beside-another")

    def start_at_70(self):
        self.set_up(0.7)
        direct = self.host.played("A")
        self.host.launch()
        got = self.levels("on")
        self.row("1-start-at-70", [
            ("a_kept_1dB", abs(got["a_on"] - direct) <= 1),
            *((f"{s}_kept_1dB", abs(got[f"{s}_on"]) <= 1) for s in self.others()),
            ("slider_at_70", abs(got["slider_on"] - 70) <= 1),
            ("master_is_slider", abs(got["master_on"] - got["slider_on"]) <= 1),
        ], a_before=direct, **got)

    def sweep(self):
        steps = {}
        for tag, level in (("70", None), ("50", 0.5), ("30", 0.3), ("back", 0.7)):
            if level is not None:
                self.move(level)
            steps.update(self.levels(tag))
        checks = []
        for tag in ("50", "30"):
            fall = steps[f"a_{tag}"] - steps["a_70"]
            checks.append((f"a_falls_at_{tag}", fall < -1))
            checks += [(f"{s}_follows_at_{tag}", abs(steps[f"{s}_{tag}"] - steps[f"{s}_70"] - fall) <= 1)
                       for s in self.others()]
        checks += [(f"{s}_back_0.5dB", abs(steps[f"{s}_back"] - steps[f"{s}_70"]) <= 0.5)
                   for s in ["a", *self.others()]]
        checks += [(f"master_is_the_computers_{tag}", abs(steps[f"master_{tag}"] - steps[f"a_volume_{tag}"]) <= 1)
                   for tag in ("70", "50", "30", "back")]
        self.row("2-sweep-70-50-30-70", checks, **steps)
        for tag, level in (("m50", 50), ("m70", 70)):
            self.marks.append((now(), clock(), f"master {level}", level == 70))
            self.host.remote.call("POST", "/api/master", {"volume": level})
            time.sleep(SETTLE)
            steps.update(self.levels(tag))
        self.row("2b-master-moved-in-audiosync",
                 [(f"computer_at_{level}", abs(steps[f"a_volume_m{level}"] - level) <= 1) for level in (50, 70)]
                 + [(f"{s}_as_by_the_computer_{level}", abs(steps[f"{s}_m{level}"] - steps[f"{s}_{level}"]) <= 1)
                    for s in ["a", *self.others()] for level in (50, 70)],
                 **{key: value for key, value in steps.items() if "_m" in key})

    def edges(self):
        host = self.host
        self.move(0.4)
        checks, numbers = [], {}
        for edge, on in (("stop", False), ("start", True)):
            before = {n: host.played(n) for n in self.names}
            began = now()
            host.stream(on)
            time.sleep(SETTLE + 4)
            for name in self.names:
                after = host.played(name)
                over = host.recordings[name].peak(began, now()) - max(before[name], after)
                key = f"{name.lower()}_{edge}"
                numbers.update({f"{key}_before": before[name], f"{key}_after": after, f"{key}_over": over})
                checks.append((f"{key}_over_1dB", over <= 1))
            checks.append((f"a_same_over_{edge}", abs(numbers[f"a_{edge}_after"] - before["A"]) <= 1))
            numbers[f"a_volume_{edge}"] = 100 * host.volume(host.ids["A"])
            checks.append((f"computer_still_at_40_{edge}", abs(numbers[f"a_volume_{edge}"] - 40) <= 1))
        self.row("3-stop-and-start-at-40", checks, **numbers)

    def quit_and_relaunch(self):
        steps = self.levels("before")
        self.relaunched(steps)
        self.row("3b-quit-and-relaunch-at-40", self.kept(steps), **steps)

    def relaunched(self, steps, receiver_row=100):
        """AudioSync quit while it streams, as a person does, and opened again."""
        host = self.host
        shutil.copy(host.log, os.path.join(host.options.work, f"app-{host.options.rows}-{host.starts:02}-before-quit.log"))
        if WINDOWS:
            steps["quit_by"] = host.quit_as_a_person()
        else:
            host.end_app()
            host.app = None
        time.sleep(SETTLE)
        steps["a_quit"], steps["a_volume_quit"] = host.played("A"), 100 * host.volume(host.ids["A"])
        steps["default_back"] = host.default() == host.ids["A"]
        host.launch(receiver_row)
        steps.update(self.levels("again"))

    def kept(self, steps):
        return [("a_same_after_the_quit", abs(steps["a_quit"] - steps["a_before"]) <= 1),
                ("default_back", steps["default_back"]),
                *((f"computer_kept_{tag}", abs(steps[f"a_volume_{tag}"] - steps["a_volume_before"]) <= 1)
                  for tag in ("quit", "again")),
                *((f"{s}_same_again_0.5dB", abs(steps[f"{s}_again"] - steps[f"{s}_before"]) <= 0.5)
                  for s in ["a", *self.others()])]

    def default_change_in_silence(self):
        """The default moved to C at 40% and back while the volume is muted or at 0: nothing comes in by itself."""
        host = self.host
        for how, quiet, loud in (("muted", {"mute": True}, {"mute": False}), ("zero", {"level": 0.0}, {"level": 0.7})):
            self.set_up(0.7)
            host.launch()
            steps = self.levels("first")
            self.move(**quiet)
            steps.update(self.levels("quiet"))
            host.set_default(host.ids["C"])
            time.sleep(SETTLE + 4)
            steps.update(self.levels("on_c"))
            self.move(step=True)
            steps.update(self.levels("c_stepped"))
            host.set_default(host.ids["A"])
            time.sleep(SETTLE + 4)
            steps.update(self.levels("back"))
            self.move(**loud)
            steps.update(self.levels("loud"))
            self.row(f"4e-default-changed-while-{how}",
                     [(f"{s}_silent_{tag}", steps[f"{s}_{tag}"] < SILENT_BELOW)
                      for s in self.others() for tag in ("quiet", "on_c", "back")]
                     + [(f"{s}_not_louder_{tag}", steps[f"{s}_{tag}"] <= steps[f"{s}_first"] + 0.5)
                        for s in self.others() for tag in ("c_stepped", "loud")]
                     + [(f"{s}_comes_in_{tag}", steps[f"{s}_{tag}"] > SILENT_BELOW)
                        for s in self.others() for tag in ("c_stepped", "loud")], **steps)

    def default_change(self, streaming):
        host = self.host
        self.set_up(0.7)
        host.launch()
        steps = self.levels("first")
        for tag, name in (("other", "C"), ("back", "A")):
            before = {n: host.played(n) for n in self.names}
            if not streaming:
                host.stream(False)
                time.sleep(3)
            began = now()
            host.set_default(host.ids[name])
            time.sleep(2)
            if not streaming:
                host.stream(True)
            time.sleep(SETTLE + 4)
            for n in self.names[1:]:
                steps[f"{n.lower()}_most_over_{tag}"] = host.recordings[n].peak(began, now()) - before[n]
            steps.update(self.levels(tag))
        self.row("4a-default-changed-while-streaming" if streaming else "4b-default-changed-between-sessions",
                 [(f"{s}_still_{tag}", abs(steps[f"{s}_{tag}"] - steps[f"{s}_first"]) < 0.5)
                  for s in self.others() for tag in ("other", "back")], **steps)

    def change_while_streaming(self):
        self.default_change(True)

    def timeline(self):
        """Second by second, the default moved to an output AudioSync doesn't play on and back: what each
        speaker plays, whether its recorder still gets frames, where the player plays, and the app's log."""
        host = self.host
        self.set_up(0.7)
        host.launch()
        seen, _ = host.new_log_lines(0)
        silent, gaps = {}, {}
        for tag, name, seconds in (("before", None, 5), ("other", "C", 30), ("back", "A", 30)):
            began, at, changed = now(), clock(), time.time()
            if name:
                host.set_default(host.ids[name])
            print(f"TL default set to {name or 'nothing new'} at {at}", flush=True)
            for second in range(seconds):
                time.sleep(max(0, began + second + 1.15 - now()))
                told = []
                for who in [*self.names, "C"]:
                    recording = host.recordings[who]
                    blocks = recording.span(began + second, began + second + 1)
                    level = statistics.median(blocks) if blocks else None
                    at, status = getattr(recording, "status", (now(), ""))
                    alive = f" {status} {'' if now() - at < 3 else 'RECORDER STOPPED'}" if status else ""
                    told.append(f"{who}={'none' if level is None else f'{level:.1f}'} blocks={len(blocks)}{alive}")
                    if who != "C" and (level is None or level < SILENT_BELOW):
                        silent.setdefault(f"{who.lower()}_silent_s_{tag}", []).append(second)
                at, status = host.player_status
                wrote = status.split("wrote=")[-1] if now() - at < 3 else "STOPPED"
                moved, sink = host.player_moved
                if name and second == 1:
                    print(f"TL the player moved to {host.label(sink)} {1000 * (moved - changed):.0f} ms after the change",
                          flush=True)
                print(f"TL {tag} +{second:02} {clock()} {'; '.join(told)}; "
                      f"default={host.label(host.default())} player_wrote={wrote} on {host.playing()}", flush=True)
                seen, lines = host.new_log_lines(seen)
                for line in lines:
                    print(f"TL app {line[:330]}", flush=True)
            for who in self.names:
                gaps[f"{who.lower()}_longest_gap_ms_{tag}"] = host.recordings[who].longest_gap(began, began + seconds)
        self.row("4c-default-changed-second-by-second",
                 [("no_speaker_silent", not silent)],
                 **gaps, **({key: ",".join(map(str, found)) for key, found in silent.items()} or {"silent_s": "none"}))

    def switches(self):
        """The default moved to C and back again and again, since a fault can hang on the moment. Per switch:
        each speaker's longest gap and whether it stayed silent to the end, and when the player and the app's
        capture moved, in ms after the change."""
        host = self.host
        self.set_up(0.7)
        host.launch()
        seen, lines = host.new_log_lines(0) if WINDOWS else (0, [])
        self.line(f"ROUTE at the start: {','.join(route for _, route in host.routes(lines)) if lines else 'not told'}")
        stuck = {f"{who}_{name}": 0 for who in self.names for name in "CA"}
        late, longest, doubled = [], dict.fromkeys(stuck, 0.0), {"C": 0, "A": 0}
        for number in range(1, 2 * ROUND_TRIPS + 1):
            name = "C" if number % 2 else "A"
            began, changed = now(), time.time()
            host.set_default(host.ids[name])
            time.sleep(max(0, began + SWITCH_SECONDS + 0.3 - now()))
            end, told = began + SWITCH_SECONDS, []
            moved, sink = host.player_moved if WINDOWS else (changed + 1e-6, host.ids[name])
            follows = 1000 * (moved - changed) if sink == host.ids[name] and moved > changed else math.nan
            for who in self.names:
                recording, key = host.recordings[who], f"{who}_{name}"
                gap, last = recording.longest_gap(began, end), recording.span(end - 2, end)
                silent = not last or statistics.median(last) < SILENT_BELOW
                stuck[key] += silent
                longest[key] = max(longest[key], gap)
                # The player's own move is silence no app can fill.
                if not gap <= follows + 500:
                    late.append(f"{number}{who}")
                if who in host.ids:
                    off = recording.longest_off(began, end, host.volume_db(host.ids[who]) if host.volume_recorded else 0)
                    doubled[name] = max(doubled[name], off)
                    told.append(f"{who} off_level_ms={off}")
                told.append(f"{who} gap_ms={gap:.0f} blocks={len(recording.span(began, end))} "
                            f"{'SILENT TO THE END' if silent else 'plays'}")
            seen, lines = host.new_log_lines(seen) if WINDOWS else (0, [])
            routes = [f"{1000 * (at - changed):.0f}:{route}" for at, route in host.routes(lines)] if lines else []
            self.line(f"SWITCH {number:02} to={name} {'; '.join(told)}; player_ms={follows:.0f} "
                      f"route_ms={','.join(routes) or 'none'} "
                      f"copy_on_a_ms={','.join(host.copies(lines, 'A', changed)) if lines else 'none'}")
            if WINDOWS and max(recording.longest_gap(began, end) for recording in map(host.recordings.get, self.names)) > 250:
                print(f"PLAYING {host.playing()}", flush=True)
                for line in lines:
                    print(f"SWITCH app {line[:330]}", flush=True)
        self.row("4d-default-changed-again-and-again",
                 [("none_silent_to_the_end", not any(stuck.values())), ("no_gap_past_the_move", not late)],
                 each_way=ROUND_TRIPS, **{f"{key.lower()}_silent_to_the_end": n for key, n in stuck.items()},
                 **{f"{key.lower()}_longest_gap_ms": gap for key, gap in longest.items()},
                 **{f"off_level_ms_to_{key.lower()}": off for key, off in doubled.items()},
                 gaps_500ms_past_the_players=",".join(late) or "none")

    def unmuted(self, level):
        """The receiver around a mute and the unmute 5 s later: plain, then with the default moved to C and
        back in between, then plain again, where AudioSync captures A itself."""
        host = self.host
        self.round += 1
        self.set_up(level)
        host.launch()
        steps, checks = {}, []
        for tag in ("plain", "switched", "plain_again"):
            before = host.played("R")
            for what, mute in (("mute", True), ("unmute", False)):
                if tag == "switched" and not mute:
                    for name in "CA":
                        host.set_default(host.ids[name])
                        time.sleep(SETTLE)
                began = now()
                host.set_mute(host.default(), mute)
                time.sleep(SETTLE)
                blocks = [(1000 * (at - began), db) for at, db in list(host.recordings["R"].blocks) if at >= began]
                key = f"{tag}_{what}"
                steps[f"{key}_loudest_over_before"] = max(db for _, db in blocks) - before
                checks.append((f"{key}_no_louder", steps[f"{key}_loudest_over_before"] <= 0.5))
                if mute:
                    steps[f"{key}_sounds_until_ms"] = max((at for at, db in blocks if db > SILENT_BELOW), default=0.0)
                else:
                    steps[f"{key}_first_sound_ms"] = min((at for at, db in blocks if db > SILENT_BELOW), default=math.nan)
                    steps[f"{key}_quieter_until_ms"] = max((at for at, db in blocks if db < before - 0.5), default=0.0)
            checks.append((f"{tag}_back_0.5dB", abs(host.played("R") - before) <= 0.5))
            steps[f"{tag}_before"] = before
        self.row(f"4m-unmuted-at-{100 * level:.0f}-{self.round}", checks, **steps)

    def unmuted_at_70(self):
        self.unmuted(0.7)

    def unmuted_at_20(self):
        self.unmuted(0.2)

    def comes_back(self, level):
        """The receiver at three unmutes once the default has been to C and back, each from a capture of A itself:
        the default moved while muted, then a plain mute, then one after another move. A pause before a mute
        puts AudioSync back where it starts from, since it may keep another way of capturing until one."""
        host = self.host
        self.round += 1
        self.set_up(level)
        host.launch()
        steps, checks = {}, []

        def there_and_back():
            for name in "CA":
                host.set_default(host.ids[name])
                time.sleep(SETTLE)

        for tag in ("moved_while_muted", "plain", "moved_before"):
            if tag == "moved_before":
                there_and_back()
            host.tell_player("pause")
            time.sleep(2)
            host.tell_player("play")
            time.sleep(SETTLE)
            before = host.played("R")
            host.set_mute(host.default(), True)
            time.sleep(SETTLE)
            if tag == "moved_while_muted":
                there_and_back()
            began = now()
            host.set_mute(host.default(), False)
            time.sleep(SETTLE)
            blocks = [(1000 * (at - began), db) for at, db in list(host.recordings["R"].blocks) if at >= began]
            first, fall, over = rise(blocks, before)
            if fall > 0.5:
                host.recordings["R"].save_raw(os.path.join(host.options.work, f"notch-{self.round}-{tag}-{clock().replace(':', '')}.wav"))
            steps |= {f"{tag}_before": before, f"{tag}_first_sound_ms": first, f"{tag}_falls_by": fall, f"{tag}_over_before": over}
            checks += [(f"{tag}_rises_once", first < 2000 and fall <= 0.5), (f"{tag}_no_louder", over <= 0.5),
                       (f"{tag}_back_0.5dB", abs(host.played("R") - before) <= 0.5)]
        self.row(f"11-unmuted-on-a-at-{100 * level:.0f}-{self.round}", checks, **steps)

    def comes_back_at_70(self):
        self.comes_back(0.7)

    def comes_back_at_20(self):
        self.comes_back(0.2)

    def start_for_a_call(self, prepare=lambda: None, own=True, silent=False):
        """AudioSync streaming the whole system, the call app open with nothing on, and each speaker's music level."""
        host = self.host
        self.round += 1
        self.set_up(0.7, own=own)
        prepare()
        host.launch()
        host.open_call_app(silent)
        time.sleep(3)
        return {name: statistics.median(host.recordings[name].music(now() - 2, now()) or [SILENT]) for name in self.names}

    def call_lines(self):
        with open(self.host.log, encoding="utf-8", errors="replace") as log:
            return [line for line in log if " call: " in line]

    def tell_calls(self):
        with open(self.host.log, encoding="utf-8", errors="replace") as log:
            told = [line[:300].rstrip() for line in log if any(word in line.lower() for word in ("call", "microphone", "listen"))]
        print("app log: " + "\napp log: ".join(told[-20:]), flush=True)

    def call(self, silent_for=0.3):
        """A call while the music streams: joined as call apps do, the microphone first and the sound `silent_for`
        seconds later, then a second one that starts with the app's sound already in the stream."""
        host = self.host
        steady = self.start_for_a_call()
        own = host.volume_db(host.ids["A"])
        steps, checks = {f"{name.lower()}_music": db for name, db in steady.items()}, []
        for tag in ("joined", "playing"):
            began = now()
            host.tell_call("mic on")
            if tag == "joined":
                time.sleep(silent_for)
                host.tell_call("tone on")
            sounds = now() if tag == "joined" else began + STREAM_DELAY
            time.sleep(10)
            closed = now()
            host.tell_call("mic off")
            time.sleep(9)
            end = now() - 0.5
            level = host.recordings["A"].call_level(sounds + 3, closed)
            steps[f"{tag}_a_call_level"] = level
            checks.append((f"{tag}_on_the_original_output", abs(level - own) <= 1))
            for name in self.names:
                recording, key = host.recordings[name], f"{tag}_{name.lower()}"
                if name != "A":
                    steps[f"{key}_call_at_start_ms"] = 10 * len(recording.call_heard(sounds, sounds + 2))
                    steps[f"{key}_call_later_ms"] = 10 * len(recording.call_heard(sounds + 2, closed))
                    again = 1000 * (next(iter(recording.call_heard(closed, end)), math.nan) - closed)
                    steps[f"{key}_captured_again_ms"] = again
                    checks += [(f"{key}_gone_in_time", steps[f"{key}_call_at_start_ms"] <= CALL_START_LIMIT),
                               (f"{key}_absent", steps[f"{key}_call_later_ms"] == 0),
                               (f"{key}_captured_again_after_3s", 2800 <= again <= 4800)]
                steps[f"{key}_music_gap_ms"] = recording.music_gap(began - 1, end, steady[name])
                steps[f"{key}_music_lowest"] = min(recording.music(began - 1, end), default=SILENT) - steady[name]
                steps[f"{key}_stall_ms"] = recording.stall(began - 1, end)
                checks.append((f"{key}_no_gap", steps[f"{key}_music_gap_ms"] == 0 and steps[f"{key}_stall_ms"] <= 100))
        host.end_call_app()
        self.tell_calls()
        self.row(f"12-call-sound-after-{silent_for}s-{self.round}", checks, **steps)

    def call_silent_for_5(self):
        self.call(5)

    def call_silent_for_60(self):
        self.call(60)

    def gaps_in_calls(self, streaming, calls=5, row="12g", fresh=False, system_recorder=True):
        """Five calls, each speaker's music beside the system's own output, which AudioSync's stand-in is while it
        streams, and the app's log lines over each call."""
        host = self.host
        if streaming:
            self.start_for_a_call()
        else:
            self.round += 1
            self.set_up(0.7)
            host.open_call_app()
            time.sleep(3)
        system, kind = host.default(), "with" if streaming else "without"
        heard = {name: host.recordings[name] for name in (self.names if streaming else ["A"])}
        recorder = None
        if streaming and system_recorder:
            heard["S"] = Recording("S")
            recorder = host.record(heard["S"], system)
            time.sleep(3)
        steady = {name: statistics.median(r.music(now() - 2, now()) or [SILENT]) for name, r in heard.items()}
        steps = {"system_output": host.label(system) if WINDOWS else system, "system_recorder": bool(recorder),
                 **({} if WINDOWS else {"noise_filter": host.node_states("proof-filter-input")[0]}),
                 **{f"{name.lower()}_music": db for name, db in steady.items()}}
        checks, offset = [], time.time() - now()
        stamped = re.compile(r"^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d+)Z (.*)")
        breaks = re.compile(r"discontinuities (\d+), gap fill (\d+).*?zero holes (\d+)")
        for call in range(1, calls + 1):
            if fresh:
                # As row 12f has it: a new app whose sound has played in the stream for 12 s when its call starts.
                host.end_call_app()
                host.open_call_app()
                time.sleep(3)
                host.tell_call("tone on")
                time.sleep(10)
                if call == 1 and not WINDOWS:
                    # What drives the graph and at which quantum, from before the mic opens to after the call.
                    with open(os.path.join(host.options.work, f"pw-top-{row}-{self.round}.txt"), "w") as out:
                        try:
                            subprocess.Popen(["pw-top", "-b", "-n", "30"], stdout=out, stderr=subprocess.STDOUT)
                        except OSError as error:
                            out.write(f"pw-top: {error}\n")
                time.sleep(2)
            began = now()
            host.tell_call("mic on")
            sounds = began
            if not fresh:
                time.sleep(0.3)
                host.tell_call("tone on")
                sounds = now()
            time.sleep(10 if fresh else 6)
            host.tell_call("mic off")
            time.sleep(9 if fresh else 6)
            end = now() - 0.5
            gaps = {}
            for name, recording in heard.items():
                key = f"{call}_{name.lower()}"
                gaps[name] = steps[f"{key}_gap_ms"] = recording.music_gap(began - 1, end, steady[name])
                steps[f"{key}_gap_at_ms"] = 1000 * (recording.gap_start(began - 1, end, steady[name]) - began)
                steps[f"{key}_lowest"] = min(recording.music(began - 1, end), default=SILENT) - steady[name]
                steps[f"{key}_stall_ms"] = recording.stall(began - 1, end)
                if name != "S":
                    checks.append((f"{key}_no_gap", gaps[name] == 0))
                if name == "R":
                    # The call heard on the receiver from its first sound: what leaving it out has to keep short.
                    steps[f"{key}_call_ms"] = 10 * len(recording.call_heard(sounds, sounds + 2))
                # Where the call's own tone breaks off and comes back around the mic opening, before it is left out.
                tones = [(at, call > CALL_HEARD) for at, _, call in list(recording.tones) if began - 0.5 <= at < began + 2]
                off = next((i for i, (_, on) in enumerate(tones) if not on and i and tones[i - 1][1]), None)
                back = next((at for at, on in tones[off:] if on), math.nan) if off is not None else math.nan
                steps[f"{key}_call_off_at_ms"] = 1000 * (tones[off][0] - began) if off is not None else math.nan
                steps[f"{key}_call_back_at_ms"] = 1000 * (back - began)
            # How long the call's microphone heard sound in its first 2 s: the music, while the cable is the default.
            heard_ms, since = 0.0, None
            for at, line in [said for said in list(host.call_said) if began <= said[0] < began + 2]:
                if "mic hears sound" in line and since is None:
                    since = at
                elif ("mic is silent" in line or "mic closed" in line) and since is not None:
                    heard_ms, since = heard_ms + at - since, None
            if since is not None:
                heard_ms += began + 2 - since
            steps[f"{call}_mic_heard_ms"] = 1000 * heard_ms
            ours = any(gaps[name] for name in heard if name != "S")
            steps[f"{call}_whose"] = "none" if not any(gaps.values()) else "system" if gaps.get("S") else \
                "audiosync" if streaming and ours else "system"
            counts = []
            with open(host.log, encoding="utf-8", errors="replace") if streaming else open(os.devnull) as log:
                for line in log:
                    found = stamped.match(line)
                    if not found:
                        continue
                    at = datetime.datetime.fromisoformat(found[1] + "+00:00").timestamp() - offset
                    told = breaks.search(line)
                    if told and at < end:
                        counts.append((at, int(told[1]), int(told[2]), int(told[3])))
                    if began - 1 <= at < end and not told and " level: " not in line:
                        print(f"call {kind} {call}: {1000 * (at - began):+.0f} ms {found[2][:200]}", flush=True)
                        if found[2].startswith("call: ") and "left out" in found[2]:
                            steps.setdefault(f"{call}_left_out_at_ms", 1000 * (at - began))
                        if "moved to" in found[2]:
                            steps.setdefault(f"{call}_moved_at_ms", 1000 * (at - began))
            before = [c for c in counts if c[0] < began] or [(0, 0, 0, 0)]
            if counts:
                steps[f"{call}_capture_breaks"] = counts[-1][1] - before[-1][1]
                steps[f"{call}_capture_filled_frames"] = counts[-1][2] - before[-1][2]
                steps[f"{call}_capture_zero_holes"] = counts[-1][3] - before[-1][3]
        if recorder:
            recorder.kill()
            with open(os.path.join(host.options.work, f"blocks-S-{self.round}.csv"), "w", encoding="ascii") as out:
                out.writelines(f"S,{at:.4f},{music:.2f}\n" for at, music, _ in list(heard["S"].tones))
        host.end_call_app()
        if streaming:
            self.tell_calls()
        self.row(f"{row}-music-in-calls-{kind}-audiosync-{self.round}", checks, **steps)

    def eq_relay(self, through=True, late=False, poll=False):
        """An equalizer as Windows users run one, the default output a virtual cable whose sound it plays on to
        the speaker, with AudioSync streaming the whole system to the receiver alone; against the same without it."""
        host, how = self.host, "started-after-audiosync" if late else "through-the-relay" if through else "without-a-relay"
        self.round += 1
        self.set_up(0.7)
        cable = host.ids["C"]
        host.set_volume(cable, 1.0)
        began = host.default()
        if through and not late:
            host.relay(cable, host.ids["A"])
            host.set_default(cable)
            time.sleep(3)
        path = os.path.join(host.data, "settings.json")
        with open(path, encoding="utf-8") as file:
            settings = json.load(file)
        settings["outputs"][host.ids["A"]]["enabled"] = False
        with open(path, "w", encoding="utf-8") as out:
            json.dump(settings, out)
        try:
            host.launch()
            host.open_call_app()
            time.sleep(4)
            late_steps = {}
            if late:
                late_steps["default_before_the_relay"] = host.label(host.default())
                offset, started = time.time() - now(), now()
                # The cable's loopback can't open once AudioSync plays on CABLE Input (0x8889000A, run 50349122040),
                # so the late relay records the cable's recording side, as an equalizer app does.
                late_steps["relay_records"] = host.microphone()
                host.relay(late_steps["relay_records"], host.ids["A"])
                time.sleep(15)
                known = self.reference.get("r_music", math.nan)
                off = [at for at, music, _ in list(host.recordings["R"].tones)
                       if started <= at < started + 15 and abs(music - known) > 1]
                late_steps["r_doubled_ms"] = 1000 * (max(off) - started) if off else 0
                with open(host.log, encoding="utf-8", errors="replace") as log:
                    told = [datetime.datetime.fromisoformat(line.split()[0].replace("Z", "+00:00")).timestamp() - offset - started
                            for line in log if "another app uses the silent endpoint's cable" in line]
                told = [at for at in told if at > -1]
                late_steps["notice_after_the_relay_ms"] = 1000 * told[0] if told else math.nan
            # The script's own recorders on A play no sound, yet AudioSync takes them as apps and so hears A.
            names = [name for name in ("A", "C", "R") if name in self.names]
            steps = {"default_output": host.label(host.default()), **late_steps}
            for name in names:
                music = host.recordings[name].music(now() - 3, now()) or [SILENT]
                steps[f"{name.lower()}_music"] = statistics.median(music)
                steps[f"{name.lower()}_music_spread"] = max(music) - min(music)
            checks = []
            if through:
                known = self.reference.get("r_music")
                if known is not None:
                    steps["r_music_without"] = known
                    checks.append(("r_music_as_without", abs(steps["r_music"] - known) <= 1))
                checks.append(("reference_measured", "r_music" in self.reference))
                checks.append(("r_no_echo", steps["r_music_spread"] <= 1))
            else:
                self.reference = {"r_music": steps["r_music"]}
            measured, call_began, wall = now() - 3, now(), time.time() - now()
            host.tell_call("mic on")
            time.sleep(0.3)
            host.tell_call("tone on")
            sounds = now()
            if poll:
                # Which endpoint the player's session plays on and how loud, from mic on, as Windows reports it.
                with open(os.path.join(host.options.work, f"sessions-{self.round}.txt"), "w", encoding="utf-8") as out:
                    while now() < sounds + 3:
                        at = datetime.datetime.fromtimestamp(time.time(), datetime.timezone.utc).isoformat(timespec="milliseconds")
                        out.write(f"{at} +{1000 * (now() - call_began):.0f} {host.playing()}\n")
            time.sleep(max(0, sounds + 8 - now()))
            closed = now()
            host.tell_call("mic off")
            time.sleep(4)
            for name in names:
                recording, key = host.recordings[name], name.lower()
                steps[f"{key}_call_level"] = recording.call_level(sounds + 3, closed)
                steps[f"{key}_call_at_start_ms"] = 10 * len(recording.call_heard(sounds, sounds + 2))
                steps[f"{key}_call_later_ms"] = 10 * len(recording.call_heard(sounds + 2, closed))
                steps[f"{key}_music_gap_ms"] = recording.music_gap(call_began - 1, closed + 3, steps[f"{key}_music"])
            r, steady = host.recordings["R"], self.reference.get("r_music", steps["r_music"])
            steps["r_dip_at_call_start_ms"] = r.music_gap(call_began - 0.5, sounds + 1.5, steady)
            steps["r_dip_at_call_end_ms"] = r.music_gap(closed - 0.5, closed + 2, steady)
            steps["r_dip_start_after_mic_ms"] = 1000 * (r.gap_start(call_began - 0.5, sounds + 1.5, steady) - call_began)
            with open(host.log, encoding="utf-8", errors="replace") as log:
                restored = [datetime.datetime.fromisoformat(line.split()[0].replace("Z", "+00:00")).timestamp() - wall - call_began
                            for line in log if "default output:" in line and " restored to " in line]
            steps["restored_after_mic_ms"] = 1000 * min((at for at in restored if at > -5), key=abs, default=math.nan)
            back = r.music(closed + 1, closed + 4) or [SILENT]
            steps["r_music_after_call"] = statistics.median(back)
            switches = [(call_began - 0.5, sounds + 1.5), (closed - 0.5, closed + 2)]
            steps["r_doubled_blocks"] = sum(1 for at, music, _ in list(r.tones) if measured <= at < closed + 4
                                            and not any(a <= at < z for a, z in switches) and music - steady > 1)
            checks += [("r_call_not_heard", steps["r_call_at_start_ms"] <= 20 and steps["r_call_later_ms"] == 0),
                       ("r_music_back_after_call", abs(steps["r_music_after_call"] - steady) <= 1),
                       ("r_no_doubled_block", steps["r_doubled_blocks"] == 0)]
            checks += [("r_call_gone_in_time", steps["r_call_at_start_ms"] <= CALL_START_LIMIT),
                       ("r_call_absent", steps["r_call_later_ms"] == 0)]
            _, lines = host.new_log_lines(0)
            captured = sorted({route for _, route in host.routes(lines)})
            print(f"captured {how} {self.round}: " + " | ".join(captured or ["no route line"]), flush=True)
            print(f"playing {how} {self.round}: {host.playing()}", flush=True)
            steps["captured_with_relay"] = any("relay" in route for route in captured)
            if through:
                checks.append(("relay_not_captured_too", not steps["captured_with_relay"]))
            host.end_call_app()
            self.tell_calls()
            if late:
                checks.append(("r_doubled_under_3s", steps["r_doubled_ms"] < 3000))
                host.quit()
                steps["default_after_quit"] = host.label(host.default())
                checks.append(("default_back_where_it_began", host.default() == began))
            self.row(f"12r-eq-relay-{how}-{self.round}", checks, **steps)
        finally:
            if host.relay_app:
                host.relay_app.kill()
                host.relay_app.wait(10)
                host.relay_app = None

    def eq_relay_without(self):
        self.eq_relay(False, poll=True)

    def eq_relay_polled(self):
        self.eq_relay(False, poll=True)

    def eq_relay_late(self):
        self.eq_relay(True, True)

    def gaps_in_calls_with_audiosync(self):
        self.gaps_in_calls(True)

    def gaps_in_calls_without_audiosync(self):
        self.gaps_in_calls(False)

    def counted_calls(self, streaming, *kinds):
        """A session's calls, each hung up before the next but for `later-playing`: there the app's sound goes on
        between the two calls at another pitch, so what a speaker plays at the call's was played with the microphone open."""
        host, side = self.host, "with" if streaming else "without"
        if not REAL_APPS:
            raise RuntimeError("the call and the player are the real ones here: REAL_APPS=true")
        if streaming:
            steady = self.start_for_a_call()
        else:
            self.round += 1
            self.set_up(0.7)
            host.open_call_app()
            time.sleep(3)
            steady = {"A": statistics.median(host.recordings["A"].music(now() - 2, now()) or [SILENT])}
        if min(steady.values()) < SILENT_BELOW:
            raise RuntimeError(f"a speaker has no music before the call: {steady}")
        for kind, following in zip(kinds, (*kinds[1:], None)):
            steps, began = {"at": clock()}, now()
            steps["mic_ms"] = host.open_mic()
            if CALL_KINDS[kind] is None:
                host.tell_call(f"pitch {CALL_HZ}")
            else:
                time.sleep(CALL_KINDS[kind])
                host.tell_call("tone on")
            sounds = now()
            time.sleep(6)
            closed = now()
            host.tell_call("tone off" if following is None or CALL_KINDS[following] is not None else f"pitch {SECOND_HZ}")
            host.tell_call("mic off")
            time.sleep(6)
            end = now() - 0.5
            self.answered(f"12k-{kind}-{side}-audiosync-{self.round}", steps["at"], began)
            for name, level in steady.items():
                recording, key = host.recordings[name], name.lower()
                heard = recording.call_heard(sounds, closed) if name == "A" else recording.call_heard(began, end)
                steps |= {f"{key}_music": level, f"{key}_call_ms": 10 * len(heard),
                          f"{key}_call_from_ms": 1000 * (heard[0] - began) if heard else math.nan,
                          f"{key}_lost_ms": recording.music_lost(began - 1, end, level),
                          f"{key}_dipped_ms": recording.music_lost(began - 1, end, level, 6),
                          f"{key}_gap_ms": recording.music_gap(began - 1, end, level)}
                steps |= self.between_calls(name, closed, end, level)
            self.row(f"12k-{kind}-{side}-audiosync-{self.round}",
                     [("r_call_not_heard", not steps.get("r_call_ms")),
                      *((f"{name.lower()}_music_whole", steps[f"{name.lower()}_lost_ms"] == 0) for name in steady)], **steps)
        host.end_call_app()

    def between_calls(self, name, closed, end, steady):
        """The holes in a speaker's music from when a call was hung up, before the next one. AudioSync takes the app as out of
        its call 3 s after."""
        recording, key = self.host.recordings[name], f"{name.lower()}_between"
        if not recording.music_played(closed - 1, closed):
            return {}
        holes = [ms for _, ms in recording.holes(closed, end, steady)]
        return {f"{key}_holes": len(holes), f"{key}_longest_ms": max(holes, default=0.0),
                f"{key}_lost_ms": recording.music_lost(closed, end, steady)}

    def calls_from_the_start(self):
        self.counted_calls(True, "first", "later", "later-playing")

    def call_sound_5_s_late(self):
        self.counted_calls(True, "late-5s")

    def call_sound_60_s_late(self):
        self.counted_calls(True, "late-60s")

    def calls_without_audiosync(self):
        self.counted_calls(False, *CALL_KINDS)

    def routes_told(self):
        """The app's log lines on what is captured, on the call, on the default output and on the receiver."""
        words = (" whole system: ", " call: ", " app output: ", " default output: ", f'AirPlay speaker "{RECEIVER}"')
        with open(self.host.log, encoding="utf-8", errors="replace") as log:
            return [line[:300].rstrip() for line in log if any(word in line for word in words)]

    def tell_routes(self, said):
        print("app log: " + "\napp log: ".join(self.routes_told()[said:]), flush=True)

    def begin_call(self):
        """Into a call whose sound goes on without a pause until `end_call`."""
        host, self.changes = self.host, []
        began, at, said = now(), clock(), len(self.routes_told())
        self.ongoing = began, said, {"at": at, "mic_ms": self.in_a_call()}
        host.tell_call("tone on")
        time.sleep(3)

    def in_a_call(self):
        opened = self.host.open_mic()
        if math.isnan(opened):
            raise RuntimeError("the call's microphone did not open within 30 s")
        return opened

    def changed(self, what="", output="A"):
        """What is about to change in the call and the output the caller belongs on from then; with nothing, the last
        change ends here."""
        if self.changes:
            self.changes[-1][-1] = min(self.changes[-1][-1], now())
        if what:
            self.changes.append([now(), clock(), what, output, math.inf])

    def end_call(self, kind, steady, closed=math.inf, checks=(), **steps):
        """Hangs up: a line for each change up to the next one, the call's row, and what AudioSync's log says of it."""
        host, receiver, row = self.host, self.host.recordings["R"], f"12-{kind}-{self.round}"
        self.changed()
        hung_up = now()
        host.tell_call("tone off")
        host.tell_call("mic off")
        time.sleep(3)
        began, said, told = self.ongoing
        self.answered(row, told["at"], began)
        end = min(closed, now() - 0.5)
        for n, (at, when, what, output, following) in enumerate(self.changes, 1):
            following = min(following, closed)
            caller = host.recordings[output].call_heard(at, following)
            elsewhere = [f"{name}:{10 * len(host.recordings[name].call_heard(at, following))}" for name in host.ids if name != output]
            self.line(f"CHANGE row={row} n={n} what={what} at={when} caller_on={output} "
                      f"caller_after_ms={1000 * (caller[0] - at) if caller else math.nan:.0f} caller_ms={10 * len(caller)} "
                      f"caller_elsewhere_ms={'+'.join(elsewhere) or 'none'} "
                      f"r_call_ms={10 * len(receiver.call_heard(at, following))} r_played_ms={receiver.music_played(at, following)} "
                      f"r_lost_ms={receiver.music_lost(at, following, steady)} r_gap_ms={receiver.music_gap(at, following, steady)}")
        heard, first = receiver.call_heard(began, end), self.changes[0][0] if self.changes else end
        # The receiver isn't on yet as some of these calls begin.
        on = receiver.music_played(began - 1, began) > 0
        steps = told | steps | {
            "changes": len(self.changes), "r_music": steady, "r_call_ms": 10 * len(heard),
            "r_call_from_ms": 1000 * (heard[0] - began) if heard else math.nan,
            "start_lost_ms": receiver.music_lost(began, first, steady) if on else math.nan,
            "start_gap_ms": receiver.music_gap(began, first, steady) if on else math.nan}
        time.sleep(3)
        steps |= self.between_calls("R", hung_up, now() - 0.5, steady)
        self.row(row, [("r_call_not_heard", not heard), *checks], judged=bool(checks), **steps)
        self.tell_routes(said)

    def first_sound(self, kind, silent_for):
        """A call in an app that made no sound before in this run of AudioSync: its microphone, then its first sound
        `silent_for` seconds later. Of that every block counts, a lone one too."""
        host, receiver = self.host, self.host.recordings["R"]
        steady = self.start_for_a_call(lambda: host.stop_recorders("C"), silent=True)["R"]
        began, at, said = now(), clock(), len(self.routes_told())
        opened = self.in_a_call()
        time.sleep(silent_for)
        sounds = now()
        host.tell_call("first sound")
        time.sleep(4)
        closed = now()
        host.tell_call("tone off")
        host.tell_call("mic off")
        time.sleep(3)
        end = now() - 0.5
        time.sleep(3)
        self.answered(f"12-{kind}-{self.round}", at, began)
        caller, heard = host.recordings["A"].call_heard(sounds, closed), receiver.call_heard(sounds, end, lone=True)
        self.row(f"12-{kind}-{self.round}", [("r_call_not_heard", not heard)], at=at, mic_ms=opened, a_call_ms=10 * len(caller),
                 a_call_from_ms=1000 * (caller[0] - sounds) if caller else math.nan, r_music=steady, r_call_ms=10 * len(heard),
                 r_call_from_ms=1000 * (heard[0] - sounds) if heard else math.nan, r_played_ms=receiver.music_played(sounds, closed),
                 start_lost_ms=receiver.music_lost(began, end, steady), start_gap_ms=receiver.music_gap(began, end, steady),
                 **self.between_calls("R", closed, now() - 0.5, steady))
        self.tell_routes(said)

    def microphone_first(self):
        self.first_sound("mic-first", 1)

    def microphone_first_late(self):
        self.first_sound("mic-first-late", 70)

    def microphone_alone(self):
        """An app that only listens, for 90 s and then again for 20 s, and each hole in the music meanwhile. C's recorder runs
        throughout: an app on the cable's other output keeps the default on A, so its own move makes no hole."""
        host = self.host
        if "C" not in host.ids:
            raise RuntimeError("this row needs the cable's 16-channel output as C")
        steady = self.start_for_a_call(silent=True)
        for which, seconds in (("first", 90), ("second", 20)):
            began, at, said = now(), clock(), len(self.routes_told())
            steps = {"at": at, "mic_ms": self.in_a_call()}
            # AudioSync counts it as a call for 60 s and looks again every 3 s.
            minute = now() + 65
            time.sleep(seconds)
            host.tell_call("mic off")
            time.sleep(8)
            end = now() - 0.5
            self.answered(f"12-mic-only-{which}-{self.round}", at, began)
            for name, level in steady.items():
                recording, key = host.recordings[name], name.lower()
                holes = recording.holes(began, end, level)
                steps |= {f"{key}_holes": sum(when < minute for when, _ in holes),
                          f"{key}_holes_later": sum(when >= minute for when, _ in holes),
                          f"{key}_longest_ms": max((ms for _, ms in holes), default=0.0),
                          f"{key}_lost_ms": recording.music_lost(began, end, level),
                          f"{key}_played_ms": recording.music_played(began, end)}
            self.row(f"12-mic-only-{which}-{self.round}", [], **steps, measured_ms=1000 * (end - began))
            self.tell_routes(said)

    def sound_after_a_call(self, earlier=0):
        """A call hung up while its Chrome goes on with other sound, as a video in the next tab does, and the first
        speaker switched on so many seconds `earlier`: how long both the computer's output and the receiver play that
        sound in the 15 s after. The default leaves the computer's output while the app is kept there; AudioSync takes
        the app back into the stream 3 s after the microphone closed, and from then only the receiver should play it. In
        a longer call the default stays: the runner's one microphone is the cable's, and only v0.9.4 moves it then."""
        host, second, a = self.host, 0.1, self.host.ids["A"]
        self.start_for_a_call(lambda: host.stop_recorders("C"), own=False)
        host.turn(RECEIVER, False)
        time.sleep(2)
        began, at, said = now(), clock(), len(self.routes_told())
        host.tell_call("video on")
        time.sleep(2)
        steps = {"mic_ms": self.in_a_call()}
        host.tell_call("tone on")
        host.stream(True)
        time.sleep(4)
        host.turn(RECEIVER, True)
        switched = now()
        moved = until(earlier, lambda: host.default() != a) and now()
        time.sleep(max(0, switched + earlier - now()))
        closed, hung_up = now(), clock()
        host.tell_call("mic off")
        host.tell_call("tone off")
        moved = moved or until(5, lambda: host.default() != a) and now()
        time.sleep(closed + 16 - now())
        row = f"12-sound-after-call-{self.round}"
        self.answered(row, at, began)

        def plays(name, start, end):
            """The tenths of a second from `start` in most of which the video is heard."""
            heard = collections.Counter(int((when - start) / second) for when, db in list(host.recordings[name].seconds)
                                        if start <= when < end and db > CALL_HEARD)
            return {tenth for tenth, blocks in heard.items() if blocks > 5}

        on_a, on_r = plays("A", closed, closed + 15), plays("R", closed, closed + 15)
        self.row(row, [("once", len(on_a & on_r) <= 1)], at=at, hung_up=hung_up, **steps,
                 moved_ms=1000 * (moved - closed) if moved else math.nan,
                 a_in_call_ms=100 * len(plays("A", closed - 2, closed)),
                 both_ms=100 * len(on_a & on_r), a_ms=100 * len(on_a), r_ms=100 * len(on_r),
                 neither_ms=100 * (150 - len(on_a | on_r)), a_until_ms=100 * max(on_a, default=-1) + 100,
                 r_from_ms=100 * min(on_r) if on_r else math.nan)
        self.tell_routes(said)

    def sound_after_a_call_with_a_speaker_on(self):
        self.sound_after_a_call(earlier=6)

    def outputs_of_its_own_after_a_new_default(self, listens=False):
        """How soon after the default moves from A to C a Chrome kept on A heeds a change of its own output, without
        AudioSync: set to C or to none of its own once, or set to C every 250 ms. With `listens` its microphone is open,
        as in a call."""
        host, a, c = self.host, self.host.ids["A"], self.host.ids["C"]
        self.round += 1
        self.set_up(0.7)
        host.open_call_app()
        if listens:
            self.in_a_call()
        host.tell_call("tone on")
        time.sleep(3)
        pid = host.call_process(a)
        once = [(what, sink, wait, 1) for wait in range(50, 900, 100) for what, sink in (("C", c), ("none", ""))]
        for what, sink, wait, times in (once + [("C-again", c, 50, 5)]) * 3:
            host.set_app_output(a, pid)
            host.set_default(a)
            time.sleep(2)
            moved, puts = now(), []
            host.set_default(c)
            for n in range(times):
                time.sleep(max(0, moved + (wait + 250 * n) / 1000 - now()))
                host.set_app_output(sink, pid)
                puts.append(f"{1000 * (now() - moved):.0f}")
            time.sleep(moved + 3 - now())
            heard = {name: [at for at, _, voice in list(host.recordings[name].tones) if moved <= at < moved + 3 and voice > CALL_HEARD]
                     for name in "AC"}
            # The last run on C, past a lone block as the stream opens and goes back.
            on_c = next((at for before, at in reversed(list(zip([0, *heard["C"]], heard["C"]))) if at - before > 0.05), math.nan)
            self.line(f"OWN row=12-own-after-default-{self.round} listens={listens} set={what} put_ms={'+'.join(puts)} "
                      f"on_c_from_ms={1000 * (on_c - moved):.0f} on_a_until_ms={1000 * (max(heard['A'], default=math.nan) - moved):.0f} "
                      f"c_ms={10 * len(heard['C'])} a_ms={10 * len(heard['A'])}")
        host.set_app_output("", pid)
        host.set_default(a)
        host.tell_call("tone off")

    def outputs_of_its_own_after_a_new_default_in_a_call(self):
        self.outputs_of_its_own_after_a_new_default(listens=True)

    def default_returns(self):
        """The default output moved from A, which AudioSync plays on too, to C and back ten times while music streams: for
        how long A plays the original and AudioSync's copy together once it is the default again, how long it is silent
        when it stops being that, and what the receiver plays meanwhile."""
        host = self.host
        self.round += 1
        self.set_up(0.7)
        host.set_volume(host.ids["C"], 0.7)
        host.launch()
        time.sleep(3)
        found = {name: {"loud": [], "gap": []} for name in "AC"}
        for number in range(1, 11):
            for name in "CA":
                began, at = now(), clock()
                host.set_default(host.ids[name])
                time.sleep(2.5)
                told = []
                for who in "AR":
                    blocks = [(1000 * (when - began), db) for when, db in list(host.recordings[who].blocks) if began <= when < began + 2.3]
                    steady = statistics.median([db for ms, db in blocks if ms > 1300] or [SILENT])
                    loud = [ms for ms, db in blocks if db > steady + 1]
                    # Two copies may cancel as well as add up.
                    off = [ms for ms, db in blocks if db > steady - 20 and abs(db - steady) > 1]
                    gap = 10 * sum(db < steady - 20 for _, db in blocks)
                    if who == "A":
                        found[name]["loud"].append(10 * len(loud))
                        found[name]["gap"].append(gap)
                    told.append(f"{who.lower()}_loud_ms={10 * len(loud)} {who.lower()}_loud_until_ms={max(loud, default=-10) + 10:.0f} "
                                f"{who.lower()}_most_db={max((db for _, db in blocks), default=SILENT) - steady:.1f} "
                                f"{who.lower()}_off_ms={10 * len(off)} {who.lower()}_off_until_ms={max(off, default=-10) + 10:.0f} "
                                f"{who.lower()}_gap_ms={gap}")
                self.line(f"RETURN row=12-default-return-{self.round} n={number} to={name} at={at} t={began:.4f} {' '.join(told)}")
        most = 120 if WINDOWS else 60
        self.row(f"12-default-return-{self.round}", [("a_loud_too_long", max(found["A"]["loud"]) <= most)],
                 a_loud_median_ms=statistics.median(found["A"]["loud"]), a_loud_worst_ms=max(found["A"]["loud"]),
                 a_gap_median_ms=statistics.median(found["C"]["gap"]), a_gap_worst_ms=max(found["C"]["gap"]))

    def default_unplugged(self):
        """C, the default the user picked and then turned down, is unplugged while A plays on as an extra speaker: when the
        source's own sound starts on A and how far over AudioSync's copy there, when the system has moved its default, when
        AudioSync's log says it was told, and how soon a volume written to A is heard. `spare_ms` is what a volume written
        at that move would be heard ahead of the source's own sound."""
        host, a, c = self.host, self.host.ids["A"], self.host.ids["C"]
        self.round += 1
        self.set_up(0.7)
        host.launch()
        host.set_volume(c, 0.7)
        host.set_default(c)
        time.sleep(SETTLE)
        host.set_volume(c, 0.4)
        time.sleep(SETTLE)
        heard = host.recordings["A"]
        moves = []

        def watch():
            end = now() + 40
            while host.default() == c and now() < end:
                time.sleep(0.002)
            moves.append(now())

        copy, began, left = heard.level(), now(), time.time()
        watcher = threading.Thread(target=watch, daemon=True)
        watcher.start()
        host.unplug("C")
        watcher.join(45)
        time.sleep(SETTLE)
        direct, default = heard.level(), host.default()
        original = next((when for when, db in list(heard.blocks) if when >= began and db > copy + 1), math.nan)
        with open(host.log, encoding="utf-8", errors="replace") as log:
            notices = [line.split()[0] for line in log if "reported a change of the outputs" in line]
        notices = [datetime.datetime.fromisoformat(at.replace("Z", "+00:00")).timestamp() - left for at in notices]
        told = next((after for after in notices if after >= 0), math.nan)
        wrote = now()
        host.set_volume(a, 0.4)
        time.sleep(1)
        lower = next((when for when, db in list(heard.blocks) if when >= wrote and db < direct - 1), math.nan)
        host.plug("C")
        moved = moves[0] if moves else math.nan
        self.row(f"12-default-unplugged-{self.round}", [], default="A" if default == a else default,
                 copy_db=copy - (0 if WINDOWS else gain_db(40)), direct_db=direct, original_ms=1000 * (original - began),
                 moved_ms=1000 * (moved - began), told_ms=1000 * told, write_heard_ms=1000 * (lower - wrote),
                 spare_ms=1000 * (original - moved - (lower - wrote)))

    def headphones_out(self, silent):
        """The headphones in use (C, turned down from 70 to 40) leave while A, an extra speaker, plays AudioSync's copy: every
        10 ms window of A's first 3 s against its level before, and of the 3 s before as the measure's own. With `silent`
        AudioSync has its silent output, else none is free for it, as on a computer without one. Then Stop."""
        host, a, c = self.host, self.host.ids["A"], self.host.ids["C"]
        self.round += 1
        self.set_up(0.7)
        if silent:
            # Its recorder is an app on the cable, whose other output AudioSync then leaves alone.
            host.stop_recorders("C")
        else:
            # v0.9.4 took that other output beside the recorder all the same (run 51356106169).
            for sink in host.others():
                host.be_there(sink, False)
        host.launch()

        def called(sink):
            return {a: "A", c: "C", None: "none"}.get(sink, "silent_output")

        first = host.default()
        host.set_volume(c, 0.7)
        host.set_default(c)
        time.sleep(SETTLE)
        host.set_volume(c, 0.4)
        time.sleep(SETTLE)
        moves = []

        def watch():
            end = now() + 40
            while host.default() == c and now() < end:
                time.sleep(0.002)
            moves.append(now())

        threading.Thread(target=watch, daemon=True).start()
        before = {name: host.recordings[name].level() for name in "AR"}
        way, began = host.unplug("C")
        try:
            time.sleep(max(0, began + 4 - now()))
            default, found = host.default(), {}
            for name in "AR":
                for tag, start in (("", began), ("_as_before", began - 3.1)):
                    blocks = [(1000 * (at - start), db) for at, db in list(host.recordings[name].blocks) if start <= at < start + 3]
                    off = [(ms, db - before[name]) for ms, db in blocks if abs(db - before[name]) > 1]
                    loud = [ms for ms, by in off if by > 1]
                    key = name.lower()
                    found |= {f"{key}_most{tag}": max((db for _, db in blocks), default=SILENT) - before[name],
                              f"{key}_loud_ms{tag}": 10 * len(loud), f"{key}_soft_ms{tag}": 10 * (len(off) - len(loud)),
                              f"{key}_missing_ms{tag}": 3000 - 10 * len(blocks)}
                    if not tag:
                        found |= {f"{key}_loud_from_ms": min(loud, default=math.nan), f"{key}_loud_until_ms": max(loud, default=math.nan)}
                found[f"{name.lower()}_after"] = host.recordings[name].level(1.0)
            # At another level after than before, only what is over both levels, or off both and not silent, is two sounds.
            blocks = [(1000 * (at - began), db) for at, db in list(host.recordings["A"].blocks) if began - 0.1 <= at < began + 3]
            levels = before["A"], found["a_after"]
            found |= {"a_two_sounds_ms": 10 * sum(db > max(levels) - 20 and all(abs(db - level) > 1 for level in levels) for _, db in blocks),
                      "a_over_both_ms": 10 * sum(db > max(levels) + 1 for _, db in blocks),
                      "a_silent_ms": 10 * sum(db < min(levels) - 20 for _, db in blocks)}
            changed = [ms for ms, db in blocks if abs(db - before["A"]) > 1]
            first = min(changed, default=0)
            self.line(f"PULL row=12-headphones-out-{self.round} from_ms={first:.0f} "
                      + " ".join(f"{db:.1f}" for ms, db in blocks if first - 50 <= ms < first + 450))
            host.stream(False)
            time.sleep(3)
            stopped = {"a_stopped": host.recordings["A"].level(1.0), "default_stopped": called(host.default())}
        finally:
            host.plug("C", record=False)
        self.row(f"12-headphones-out{'' if silent else '-no-silent-output'}-{self.round}",
                 [("a_not_within_1_db", not found["a_loud_ms"] + found["a_soft_ms"])], way=way,
                 default_at_start=called(first), default_after=called(default),
                 moved_ms=1000 * (moves[0] - began) if moves else math.nan,
                 a_before=before["A"], r_before=before["R"], **found, **stopped)

    def headphones_out_with_a_silent_output(self):
        self.headphones_out(True)

    def headphones_out_without_one(self):
        self.headphones_out(False)

    def headphones_out_in_a_call(self):
        """The headphones a call is heard on leave and come back five times: the caller goes to A and never to the receiver."""
        host, c = self.host, self.host.ids["C"]
        steady = self.start_for_a_call(lambda: host.set_volume(c, 0.7))["R"]
        host.set_default(c)
        time.sleep(SETTLE)
        self.begin_call()
        for _ in range(5):
            self.changed("headphones-out", "A")
            host.unplug("C")
            time.sleep(4)
            self.changed("headphones-back", "C")
            host.plug("C")
            host.set_default(c)
            time.sleep(4)
        self.end_call("headphones-out-call", steady)

    def end_cable_call(self, kind, steady, **steps):
        """Ends a call with the cable as the default: each time, the caller on the output named from 3 s after the change."""
        self.changed()
        checks = [(what, 10 * len(self.host.recordings[output].call_heard(at + 3, end)) >= 900 * (end - at - 3))
                  for at, _, what, output, end in self.changes]
        self.end_call(kind, steady, checks=checks, **steps)

    def cable_call_on_a_headset(self):
        """The cable is the default since before AudioSync started and the headset (B) is the output for calls: it is pulled
        out in the call and comes back. Neither card is on in AudioSync, so only the call plays there, on one at a time:
        machines were lost with two."""
        host = self.host
        steady = self.start_for_a_call(lambda: (host.stop_recorders("C"), host.set_default(host.ids["C"], (0, 1)),
                                                host.set_default(host.ids["B"], (2,))), own=False)["R"]
        self.begin_call()
        self.changed("headset", "B")
        time.sleep(8)
        self.changed("headset-out", "A")
        host.unplug("B")
        try:
            time.sleep(8)
            out = host.calls_on()
            self.changed("headset-back", "B")
        finally:
            # Its recorder alone: `plug` would start the cable's too.
            host.plug("B", record=False)
            host.recorders.append(("B", host.record(host.recordings["B"], host.ids["B"])))
        time.sleep(8)
        self.end_cable_call("cable-call-headset", steady, calls_on_when_out=out, calls_on_when_back=host.calls_on())

    def cable_call_as_its_recorder_stops(self):
        """An app plays the cable on to A, as an equalizer does, so the call is heard there; it stops during the call."""
        host = self.host
        steady = self.start_for_a_call(lambda: (host.stop_recorders("C"), host.set_default(host.ids["C"]),
                                                host.set_default(host.ids["A"], (2,)),
                                                host.relay(host.microphone(), host.ids["A"])), own=False)["R"]
        try:
            self.begin_call()
            self.changed("through-the-recorder")
            time.sleep(8)
            self.changed("recorder-stopped")
        finally:
            host.relay_app.kill()
            host.relay_app.wait(10)
            host.relay_app = None
        time.sleep(8)
        self.end_cable_call("cable-call-recorder", steady)

    def cable_call_after_a_failed_start(self):
        """Windows can't give the interface for an app's own output as AudioSync starts, and can again before the call.
        Beside AudioSync two processes ask for it before and after, and a new one after."""
        host = self.host
        library = host.per_app_library()
        askers = {}

        def ask(name, when, words="ask"):
            asker = askers.get(name) or askers.setdefault(name, host.interface_asker(name.split()[-1]))
            asker.stdin.write(words + "\n")
            asker.stdin.flush()
            answer = asker.stdout.readline().strip() or "none"
            self.line(f"INTERFACE row=12-cable-call-failed-start-{self.round} at={clock()} process={name.replace(' ', '-')} entry={when} "
                      f"answer={answer}")
            return answer

        try:
            steady = self.start_for_a_call(lambda: (host.stop_recorders("C"), host.set_default(host.ids["C"]),
                                                    host.per_app_library(library + ".gone")))["R"]
            missing = [ask(name, "missing") for name in ("held", "left")]
        finally:
            print(f"the interface's library: {host.per_app_library(library)}", flush=True)
        for name in ("held", "left"):
            ask(name, "back")
        ask("new held", "back")
        if not all(answer.endswith(": 0x8007007E") for answer in missing):
            raise RuntimeError("Windows had the interface at AudioSync's start")
        self.begin_call()
        self.changed("after-a-failed-start")
        time.sleep(8)
        for name in ("held", "left"):
            ask(name, "back-for-long", "ask, then at the library")
        ask("new after the call held", "back-for-long")
        with open(host.log, encoding="utf-8", errors="replace") as log:
            told = [line.strip() for line in log if "the per-app interface, asked" in line or "moved to" in line]
        print("app log: " + "\napp log: ".join(told[:6] + told[6:][-3:]), flush=True)
        for asker in askers.values():
            asker.kill()
        self.end_cable_call("cable-call-failed-start", steady)

    def output_latency(self):
        """The computer's own output against the receiver, six starts of streaming from one launch: when each click of a train
        is heard on R after A, by A's loopback and by what the test card sends as it plays. The measure's own error is A's
        clicks read by two recorders, and how far from a second apart one place hears two clicks played a second apart."""
        host, a, receiver = self.host, self.host.ids["A"], self.host.recordings["R"]
        self.round += 1
        self.set_up(1.0)
        host.stop_recorders()
        host.click()
        (first, a1), (second, a2), (wire, card) = timers = [host.time_clicks("onsets", a), host.time_clicks("onsets", a),
                                                            host.time_clicks("wire", "4010")]
        try:
            host.launch()
            print(f"default: {'A' if host.default() == a else 'silent output'}", flush=True)
            for start in range(1, 7):
                if start > 1:
                    host.stream(False)
                    time.sleep(2)
                    host.stream(True)
                    time.sleep(SETTLE)
                began, known = now(), len(receiver.heard)
                time.sleep(6.5)
                ended = now() - 1.2
                r = [t for t in map(receiver.placed, receiver.heard[known:]) if began <= t < ended]
                heard = {"loop": [t for t in a1 if began - 0.5 <= t < ended + 0.5], "again": [t for t in a2 if began - 0.5 <= t < ended + 0.5],
                         "card": [t for t in card if began - 0.5 <= t < ended + 0.5]}

                def after(ones, others):
                    """How long after its nearest of `others` each of `ones` is, in ms."""
                    return [1000 * (t - min(others, key=lambda o: abs(o - t))) for t in ones if others]

                def apart(times):
                    return [1000 * (later - at - round(later - at)) for at, later in zip(times, times[1:])]

                gaps = {"r_after_loop": after(r, heard["loop"]), "r_after_card": after(r, heard["card"]),
                        "card_after_loop": after(heard["card"], heard["loop"]), "loop_twice": after(heard["loop"], heard["again"]),
                        "r_apart": apart(r), "loop_apart": apart(heard["loop"]), "card_apart": apart(heard["card"])}
                self.line(f"LATENCY round={self.round} start={start} clicks={len(r)}/{len(heard['loop'])}/{len(heard['card'])} "
                          + " ".join(f"{key}={statistics.median(values):.3f} {key}_worst={max(values, key=abs):.3f}"
                                     for key, values in gaps.items() if values))
        finally:
            host.silence()
            for process, _ in timers:
                process.kill()

    def pipe_delay(self):
        """How long a line takes into the receiver's container and back: what the receiver's sound may be read late by."""
        shell = subprocess.Popen(["docker", "exec", "-i", "stranger-rx", "cmd", "/q", "/k", "echo ready"], stdin=subprocess.PIPE,
                                 stdout=subprocess.PIPE, text=True, bufsize=1)
        while "ready" not in shell.stdout.readline():
            pass
        trips = []
        for n in range(60):
            asked = now()
            shell.stdin.write(f"echo trip{n}\n")
            shell.stdin.flush()
            while f"trip{n}" not in shell.stdout.readline():
                pass
            trips.append(1000 * (now() - asked))
            time.sleep(0.05)
        shell.kill()
        self.line(f"PIPE there_and_back_ms median={statistics.median(trips):.3f} least={min(trips):.3f} most={max(trips):.3f}")

    def call_as_the_first_speaker_comes_on(self):
        """The first speaker switched on in a call: once it is heard, the default leaves the output that is captured. The
        runner's one microphone is the cable's, and AudioSync keeps the default off a cable an app records, so the
        caller's is muted for that move, too briefly for the app to count as out of its call; open again, it takes the
        default back."""
        host, a = self.host, self.host.ids["A"]
        steady = self.start_for_a_call(lambda: host.stop_recorders("C"), own=False)["R"]
        host.turn(RECEIVER, False)
        time.sleep(2)
        self.begin_call()
        closed = math.inf
        for n in range(5):
            # With no speaker on, the computer plays by itself and its output is captured.
            host.stream(True)
            time.sleep(1)
            host.turn(RECEIVER, True)
            muted = now()
            host.tell_call("mic off")
            moved = until(MUTED_AT_MOST - 0.5, lambda: host.default() != a)
            if moved:
                self.changed("first-speaker-heard")
                time.sleep(min(0.5, max(0, muted + MUTED_AT_MOST - 0.3 - now())))
            self.in_a_call()
            if now() - muted > MUTED_AT_MOST:
                closed = muted + MUTED_AT_MOST
                break
            if moved and until(4, lambda: host.default() == a):
                self.changed("microphone-open-again")
            time.sleep(2)
            self.changed()
            # The last one plays on, for its music after the call.
            if n < 4:
                host.turn(RECEIVER, False)
                time.sleep(0.5)
        self.end_call("call-first-speaker", steady, closed)

    def call_as_the_computers_own_output_is_ticked(self):
        """The computer's own output switched on in a call while it still plays by itself, as the receiver starts, and off
        again. Later it would start no copy here: the default stays on it through a call on this runner."""
        host = self.host
        steady = self.start_for_a_call(lambda: host.stop_recorders("C"), own=False)["R"]
        host.turn(RECEIVER, False)
        time.sleep(2)
        self.begin_call()

        def plays():
            return sum(line.endswith(": playing") for line in self.routes_told())

        for n in range(5):
            host.stream(True)
            time.sleep(1)
            before = plays()
            host.turn(RECEIVER, True)
            if not until(10, lambda: plays() > before):
                raise RuntimeError("the receiver did not play within 10 s")
            for what, on in (("own-output-on", True), ("own-output-off", False)):
                self.changed(what)
                host.turn(host.ids["A"], on)
                time.sleep(2)
            self.changed()
            if n < 4:
                host.turn(RECEIVER, False)
                time.sleep(0.5)
        self.end_call("call-own-speakers", steady)

    def own_output_beside_the_receiver(self):
        """The computer's own output switched on and off again, the receiver having played for 5 s: without a call, then in
        one. On Windows a copy starts there only while the default is off it, which a call on this runner undoes."""
        host, receiver = self.host, self.host.recordings["R"]
        steady = self.start_for_a_call((lambda: host.stop_recorders("C")) if WINDOWS else lambda: None, own=False)["R"]

        def copies():
            with open(host.log, encoding="utf-8", errors="replace") as log:
                return sum(' output "' in line and " started: " in line for line in log)

        held = []
        for beside in ("no-call", "call"):
            if beside == "call":
                self.begin_call()
            for _ in range(2):
                time.sleep(5)
                if receiver.music_played(now() - 5, now()) < 4500:
                    raise RuntimeError("the receiver did not play for 5 s")
                for what in ("on", "off"):
                    at, when, started = now(), clock(), copies()
                    host.turn(host.ids["A"], what == "on")
                    time.sleep(3.5)
                    blocks = list(receiver.raw)[-int(100 * (now() - at)) - 30:]
                    skipped, twice, louder = music_order(blocks, 30)
                    tick = {"at": when, "copies": copies() - started, "r_lost_ms": receiver.music_lost(at, at + 3, steady),
                            "r_skipped_ms": round(skipped, 1), "r_twice_ms": round(twice, 1), "r_louder_db": round(louder, 2)}
                    held.append(whole(tick))
                    self.line(f"TICK row=12-own-output-{self.round} beside={beside} what={what} "
                              + " ".join(f"{key}={value}" for key, value in tick.items()))
        self.end_call("own-output", steady, checks=[("r_music_whole", all(held))])

    def call_through_new_defaults(self):
        """The default output changed ten times under a call that follows it, 2 s apart."""
        host = self.host
        steady = self.start_for_a_call(lambda: host.set_volume(host.ids["C"], 0.7))["R"]
        self.begin_call()
        for name in "CA" * 5:
            self.changed(f"default-to-{name}", name)
            host.set_default(host.ids[name])
            time.sleep(2)
        self.end_call("call-new-default", steady)

    def call_after_the_only_speaker_dropped(self):
        """A call AudioSync sent to the computer's output, the only speaker dropping out of it, then another default
        output; the speaker comes back, and the default changes twice more."""
        host, receiver = self.host, self.host.recordings["R"]
        steady = self.start_for_a_call(lambda: (host.stop_recorders("C"), host.set_volume(host.ids["C"], 0.7)), own=False)["R"]
        self.begin_call()
        # Only now: before the call its recorder would keep the default off the cable, and the call would be sent nowhere.
        host.start_recorders()
        time.sleep(4)
        if host.default() != host.ids["A"]:
            raise RuntimeError("the default output is not the computer's own during the call")
        self.changed("only-speaker-dropped")
        host.drop_receiver()
        time.sleep(3)
        self.changed("default-to-C-with-no-speaker", "C")
        host.set_default(host.ids["C"])
        time.sleep(3)
        started = now()
        host.start_receiver()
        if not until(60, lambda: receiver.music_played(now() - 1, now()) >= 500):
            raise RuntimeError("the receiver did not play again within 60 s")
        back = 1000 * (now() - started)
        time.sleep(3)
        for name in "AC":
            self.changed(f"default-to-{name}", name)
            host.set_default(host.ids[name])
            time.sleep(2)
        self.end_call("call-back-new-default", steady, receiver_back_ms=back)

    def apps_after_a_stall(self):
        """Apps that start in a call, which has AudioSync capture each app by a stream of its own, as the capture thread
        stands still: what of each one's sound the receiver plays from a second later on."""
        host = self.host
        steady, receiver = self.start_for_a_call()["R"], host.recordings["R"]
        if steady < SILENT_BELOW:
            raise RuntimeError(f"the receiver has no music before the call: {steady:.2f} dB")
        host.open_mic()
        time.sleep(0.3)
        host.tell_call("tone on")
        time.sleep(6)
        for start in range(8):
            # Gone for a moment when the capture opens again.
            capture = wait("the capture thread", 10, lambda: open_thread(host.app.pid, "audiosync-capture"))
            app = host.second_player(sys.executable, "play-second")
            try:
                while not (line := app.stdout.readline()).startswith("moved "):
                    if not line:
                        raise RuntimeError("the second app ended")
                at, began = clock(), now()
                stalled = stall(capture, STALLS[start % len(STALLS)])
                time.sleep(6)
                end = now() - 0.5
                sound = receiver.second(began + 1, end)
                lost = 10 * sum(db < steady - 20 for db in sound)
                first = next((when for when, db in list(receiver.seconds) if when >= began and db > steady - 20), math.nan)
                self.row(f"12j-app-after-a-stall-{self.round}-{start}", [("app_whole", lost == 0)], at=at, stalled_ms=stalled,
                         app_first_at_ms=1000 * (first - began), app_lost_ms=lost, app_measured_ms=10 * len(sound),
                         music_lost_ms=receiver.music_lost(began - 1, end, steady))
            finally:
                app.kill()
                app.wait(10)
            time.sleep(2)
        host.end_call_app()

    def cost_with_three_players(self):
        """AudioSync's CPU, in % of one core, and private memory while it streams the whole system with three
        players on the default output and no call."""
        host = self.host
        self.start_for_a_call()
        others = [host.second_player(sys.executable) for _ in range(2)]
        time.sleep(10)
        pid = host.audiosync_pids()[0]

        def sample():
            told = subprocess.run(["pwsh", "-NoProfile", "-Command",
                                   f"$p = Get-Process -Id {pid}; \"$($p.TotalProcessorTime.TotalMilliseconds) "
                                   f"$($p.PrivateMemorySize64)\""], capture_output=True, text=True, timeout=60).stdout.split()
            return time.monotonic(), float(told[0]), int(told[1])

        began, cpu_before, _ = sample()
        time.sleep(30)
        ended, cpu_after, memory = sample()
        for other in others:
            other.kill()
            other.wait(10)
        host.end_call_app()
        self.row(f"12c-cost-three-players-{self.round}", [],
                 cpu_percent_of_a_core=100 * (cpu_after - cpu_before) / 1000 / (ended - began),
                 private_mb=memory / 2**20)

    def gaps_with_a_filtered_microphone(self):
        self.gaps_in_calls(True, 3, "12h", True)

    def gaps_with_a_filtered_microphone_unrecorded(self):
        self.gaps_in_calls(True, 3, "12h-unrecorded", True, False)

    def gaps_with_a_filtered_microphone_unrecorded_6(self):
        self.gaps_in_calls(True, 6, "12q", True, False)

    def meter(self):
        """An app that plays and records what an output plays, as a level meter does: no call, so it stays in."""
        host = self.host
        steady = self.start_for_a_call()
        host.tell_call("tone on")
        time.sleep(SETTLE)
        steps, checks = {}, []
        for tag in ("second", "default"):
            began = now()
            host.tell_call(f"meter_{tag} on")
            time.sleep(10)
            host.tell_call(f"meter_{tag} off")
            time.sleep(4)
            end = now() - 0.5
            for name in self.others():
                recording = host.recordings[name.upper()]
                steps[f"{tag}_{name}_app_missing_ms"] = 10 * (len(recording.music(began, end)) - len(recording.call_heard(began, end)))
                steps[f"{tag}_{name}_music_gap_ms"] = recording.music_gap(began, end, steady[name.upper()])
                checks += [(f"{tag}_{name}_{what}", steps[f"{tag}_{name}_{what}_ms"] == 0) for what in ("app_missing", "music_gap")]
        host.end_call_app()
        self.tell_calls()
        steps["call_lines"] = len(self.call_lines())
        self.row(f"12m-app-recording-an-output-{self.round}", [*checks, ("no_call", not steps["call_lines"])], **steps)

    def filters_without_the_equalizer(self):
        self.filters(False)

    def filters(self, through=True):
        """A noise filter that always listens to the microphone and an equalizer as the default output, both in one
        process as PipeWire's own filter service runs them, are no call; a real call then leaves alone. Without
        `through` the same with A as the default output, which the other speakers are held to."""
        host, equalizer = self.host, "proof-eq" if through else self.host.ids["A"]

        if not through:
            self.reference = {}

        def prepare():
            if not through:
                if host.node_states("proof-filter-input") != ["running"]:
                    raise RuntimeError("the noise filter does not run")
                return
            path = os.path.join(host.data, "settings.json")
            with open(path, encoding="utf-8") as file:
                settings = json.load(file)
            settings["outputs"][equalizer] = settings["outputs"].pop(host.ids["A"])
            with open(path, "w", encoding="utf-8") as out:
                json.dump(settings, out)
            host.set_volume(host.ids["A"], 1.0)
            host.set_volume(equalizer, 0.7)
            host.set_default(equalizer)
            host.play_again()
            time.sleep(3)
            states, heard = host.node_states("proof-filter-input", "proof-eq-output"), host.recordings["A"].level()
            if states != ["running", "running"] or abs(heard - host.volume_db(equalizer)) > 1:
                host.save_state("the filters before AudioSync starts")
                raise RuntimeError(f"the filters are {states} and the speaker behind the equalizer plays at {heard:.2f} dB")
            host.save_state("the equalizer is the default and the music plays, before AudioSync starts", "graph-before")

        steady = self.start_for_a_call(prepare)
        if through:
            host.save_state("about 10 s after the whole system started streaming", "graph-streaming")
        own = host.volume_db(equalizer)
        steps, checks = {}, []

        def music(tag, start, end):
            for name in self.names:
                recording, key = host.recordings[name], f"{tag}_{name.lower()}"
                steps[f"{key}_music"] = statistics.median(recording.music(start, end) or [SILENT])
                steps[f"{key}_music_gap_ms"] = recording.music_gap(start, end, steady[name])
                steps[f"{key}_call"] = recording.call_level(start, end)
                checks.append((f"{key}_music_stays", steps[f"{key}_music_gap_ms"] == 0
                               and abs(steps[f"{key}_music"] - (own if name == "A" else 0)) <= 1))
                if through and name != "A" and f"{key}_music" in self.reference:
                    checks.extend([(f"{key}_{what}_as_without", abs(steps[f"{key}_{what}"] - self.reference[f"{key}_{what}"]) <= 1)
                               for what in ("music", "call") if tag == "no_call" or what == "music"])

        host.tell_call("tone on")
        time.sleep(2)
        began = now()
        time.sleep(10)
        end = now() - 0.5
        music("no_call", began, end)
        for name in self.names:
            recording, key = host.recordings[name], f"no_call_{name.lower()}_app_missing_ms"
            steps[key] = 10 * (len(recording.music(began, end)) - len(recording.call_heard(began, end)))
            checks.append((key, steps[key] == 0))
        steps["no_call_lines"] = len(self.call_lines())
        checks.append(("no_call_line", not steps["no_call_lines"]))
        began = now()
        host.tell_call("mic on")
        time.sleep(10)
        closed = now()
        host.tell_call("mic off")
        time.sleep(9)
        end = now() - 0.5
        music("call", began, end)
        steps["call_a_level"] = host.recordings["A"].call_level(began + 3, closed)
        checks.append(("call_on_the_original_output", abs(steps["call_a_level"] - own) <= 1))
        for name in self.others():
            recording, left = host.recordings[name.upper()], began + STREAM_DELAY
            steps[f"call_{name}_at_start_ms"] = 10 * len(recording.call_heard(left, left + 2))
            steps[f"call_{name}_later_ms"] = 10 * len(recording.call_heard(left + 2, closed))
            again = 1000 * (next(iter(recording.call_heard(closed, end)), math.nan) - closed)
            steps[f"call_{name}_captured_again_ms"] = again
            checks += [(f"call_{name}_gone_in_time", steps[f"call_{name}_at_start_ms"] <= CALL_START_LIMIT),
                       (f"call_{name}_absent", steps[f"call_{name}_later_ms"] == 0),
                       (f"call_{name}_captured_again_after_3s", 2800 <= again <= 4800)]
        left_out = [line for line in self.call_lines() if "left out" in line]
        steps["left_out_lines"] = len(left_out)
        checks.append(("only_the_call_app_left_out", len(left_out) == 1 and "python" in left_out[0]))
        host.end_call_app()
        self.tell_calls()
        if through:
            checks.append(("reference_measured", bool(self.reference)))
        else:
            self.reference = steps
        self.row(f"12f-filters-on-the-microphone-and-{'the-output' if through else 'not-the-output'}-{self.round}", checks, **steps)

    def muted_in_a_call(self):
        """Three mutes and unmutes during one call. A 10 ms notch is accepted where AudioSync leaves the call out again."""
        host = self.host
        steady = self.start_for_a_call()
        host.tell_call("mic on")
        time.sleep(0.3)
        host.tell_call("tone on")
        time.sleep(SETTLE)
        steps, checks = {}, []
        for number in (1, 2, 3):
            muted = now()
            host.set_mute(host.default(), True)
            time.sleep(4)
            unmuted = now()
            host.set_mute(host.default(), False)
            time.sleep(6)
            end = now() - 0.5
            for name in self.names:
                if name == "A":
                    continue
                recording, key = host.recordings[name], f"{number}_{name.lower()}"
                heard = recording.call_heard(muted, end)
                back = next((at for at, music, _ in list(recording.tones) if at >= unmuted and music > steady[name] - 1), math.nan)
                steps[f"{key}_call_ms"] = 10 * len(heard)
                steps[f"{key}_call_last_ms"] = 1000 * (max(heard, default=unmuted) - unmuted)
                steps[f"{key}_music_back_ms"] = 1000 * (back - unmuted)
                steps[f"{key}_music_gap_ms"] = recording.music_gap(back, end, steady[name])
                steps[f"{key}_stall_ms"] = recording.stall(unmuted, end)
                checks += [(f"{key}_call_gone_again", not recording.call_heard(end - 2, end)),
                           (f"{key}_music_goes_on", back - unmuted < 1 and steps[f"{key}_music_gap_ms"] <= 20
                            and steps[f"{key}_stall_ms"] <= 100),
                           (f"{key}_music_level", abs(statistics.median(recording.music(end - 2, end) or [SILENT])
                                                      - steady[name]) <= 0.5)]
        host.end_call_app()
        self.tell_calls()
        self.row(f"13-muted-in-a-call-{self.round}", checks, **steps)

    def capture_counts(self):
        """What AudioSync's last status line counts of its capture: breaks, and the frames it filled in for them."""
        with open(self.host.log, encoding="utf-8", errors="replace") as log:
            found = re.findall(r"discontinuities (\d+), gap fill (\d+)", log.read())
        return [int(n) for n in found[-1]] if found else [0, 0]

    def surround(self):
        """A from stereo to 7.1, back, and there and back within a second, while AudioSync captures it."""
        host = self.host
        self.round += 1
        host.quit()
        host.set_layout(host.ids["A"], 2, 0x3)
        time.sleep(3)
        self.set_up(0.7)
        host.launch()
        for name in "CA":
            host.set_default(host.ids[name])
            time.sleep(SETTLE)
        self.layout_changes("14-layout")

    def surround_apps(self, count):
        """The changes of row 14 with `count` players chosen as the source, each under an executable of its own."""
        host = self.host
        self.round += 1
        host.quit()
        host.set_layout(host.ids["A"], 2, 0x3)
        time.sleep(3)
        host.play_again()
        exes = [f"proofapp{self.round}{n}.exe" for n in "ab"[:count]]
        host.player_of_its_own(exes[0])
        self.set_up(0.7)
        others = []
        for exe in exes[1:]:
            path = os.path.join(os.path.dirname(sys.executable), exe)
            if not os.path.exists(path):
                shutil.copy(sys.executable, path)
            others.append(host.second_player(path))
        time.sleep(2)
        path = os.path.join(host.data, "settings.json")
        with open(path, encoding="utf-8") as file:
            settings = json.load(file)
        with open(path, "w", encoding="utf-8") as out:
            json.dump(settings | {"source_mix": {"mode": "only", "apps": [{"executable": exe, "name": exe} for exe in exes]}}
                      if count > 1 else settings | {"source": {"kind": "app", "executable": exes[0], "name": exes[0]}}, out)
        host.launch()
        try:
            if count == 1 and self.round == 1:
                # The reopen this would cause has no log line, so only the levels tell.
                try:
                    self.layout_changes("14a-1-app-microphone", host.microphone(), [("to-mono", [(1, 0x4)])])
                except (OSError, RuntimeError) as error:
                    self.line(f"ROW row=14a-1-app-microphone verdict=NOT_MEASURED why={type(error).__name__}: {error}")
            self.layout_changes(f"14a-{count}-app{'s' if count > 1 else ''}")
        finally:
            for player in others:
                player.kill()
                player.wait(10)

    def two_apps_two_tones(self):
        """Two players chosen as the source, each its own tone, and a call that starts while both play:
        each tone once on every speaker at the level it has alone."""
        host = self.host
        self.round += 1
        host.quit()
        host.play_again()
        exes = [f"proofapp{self.round}{n}.exe" for n in "ab"]
        host.player_of_its_own(exes[0])
        self.set_up(0.7)
        path = os.path.join(host.data, "settings.json")
        with open(path, encoding="utf-8") as file:
            settings = json.load(file)
        with open(path, "w", encoding="utf-8") as out:
            json.dump(settings | {"source_mix": {"mode": "only", "apps": [{"executable": exe, "name": exe} for exe in exes]}}, out)
        second = os.path.join(os.path.dirname(sys.executable), exes[1])
        if not os.path.exists(second):
            shutil.copy(sys.executable, second)
        other = None
        host.launch()
        try:
            time.sleep(6)
            alone = {name: statistics.median(host.recordings[name].music(now() - 3, now()) or [SILENT]) for name in self.names}
            other = host.second_player(second, "play-second")
            time.sleep(8)
            steps, checks = {}, []

            def read(span, tag):
                start, end = span
                for name in self.names:
                    recording, key = host.recordings[name], name.lower()
                    for tone, levels in (("first", recording.music(start, end)), ("second", recording.second(start, end))):
                        levels = levels or [SILENT]
                        steps[f"{key}_{tone}_{tag}"] = statistics.median(levels)
                        steps[f"{key}_{tone}_{tag}_spread"] = max(levels) - min(levels)
                        doubled = sum(1 for db in levels if db - alone[name] > 1)
                        steps[f"{key}_{tone}_{tag}_doubled_blocks"] = doubled
                        checks.extend([(f"{key}_{tone}_{tag}_at_its_level", abs(steps[f"{key}_{tone}_{tag}"] - alone[name]) <= 1),
                                       (f"{key}_{tone}_{tag}_once", doubled == 0)])

            for name in self.names:
                steps[f"{name.lower()}_alone"] = alone[name]
                checks.append((f"{name.lower()}_heard_alone", alone[name] > SILENT_BELOW))
            read((now() - 5, now()), "both")
            host.open_call_app()
            time.sleep(2)
            call_began = now()
            host.tell_call("mic on")
            time.sleep(0.3)
            host.tell_call("tone on")
            sounds = now()
            time.sleep(8)
            closed = now()
            host.tell_call("mic off")
            time.sleep(4)
            read((sounds + 2, closed), "in_call")
            read((closed + 1, closed + 4), "after_call")
            for name in self.names:
                recording, key = host.recordings[name], name.lower()
                steps[f"{key}_call_at_start_ms"] = 10 * len(recording.call_heard(sounds, sounds + 2))
                steps[f"{key}_call_later_ms"] = 10 * len(recording.call_heard(sounds + 2, closed))
                steps[f"{key}_first_gap_ms"] = recording.music_gap(call_began - 1, closed + 3, alone[name])
                if name == "R":
                    checks.append(("r_call_absent", steps["r_call_at_start_ms"] + steps["r_call_later_ms"] == 0))
            print(f"playing two-tones {self.round}: {host.playing()}", flush=True)
            host.end_call_app()
            self.tell_calls()
            self.row(f"14a-two-apps-two-tones-{self.round}", checks, **steps)
        finally:
            if other:
                other.kill()
                other.wait(10)

    def surround_one_app(self):
        self.surround_apps(1)

    def surround_two_apps(self):
        self.surround_apps(2)

    def layout_changes(self, label, a=None, changes=None):
        """Each change of `changes` to the output or input `a`, A by default, and every speaker before and after it."""
        host, stereo, wide = self.host, (2, 0x3), (8, 0x63F)
        a = a or host.ids["A"]
        for how, layouts in changes or (("to-7.1", [wide]), ("to-stereo", [stereo]), ("there-and-back", [wide, stereo])):
            before = {name: host.played(name) for name in self.names}
            counted, (seen, _) = self.capture_counts(), host.new_log_lines(0)
            changed = now()
            host.set_layout(a, *layouts[0])
            for layout in layouts[1:]:
                time.sleep(max(0.0, changed + 0.5 - now()))
                host.set_layout(a, *layout)
            took = 1000 * (now() - changed)
            time.sleep(15)
            facts, lines = host.facts(a), host.new_log_lines(seen)[1]
            if not facts.startswith(f"channels={layouts[-1][0]} "):
                raise RuntimeError(f"{how}: {a} is {facts}")
            if len(layouts) > 1 and took > 1000:
                raise RuntimeError(f"there and back took {took:.0f} ms")
            steps, checks = {"change_took_ms": took}, []
            for name in self.names:
                recording, key = host.recordings[name], name.lower()
                off = [at for at, db in list(recording.blocks) if changed <= at < changed + 14 and abs(db - before[name]) > 1]
                steps |= {f"{key}_before": before[name], f"{key}_gap_ms": recording.longest_gap(changed, changed + 14),
                          f"{key}_last_off_ms": 1000 * (off[-1] - changed) if off else 0.0,
                          f"{key}_loudest_over": recording.peak(changed, changed + 14) - before[name]}
                for second in (3, 13):
                    level = statistics.median(recording.span(changed + second, changed + second + 1) or [SILENT])
                    steps[f"{key}_after_{second}s"] = level
                    if name != "A":
                        checks.append((f"{key}_after_{second}s_1dB", before[name] > SILENT_BELOW and abs(level - before[name]) <= 1))
            breaks, filled = (after - earlier for after, earlier in zip(self.capture_counts(), counted))
            steps |= {"capture_breaks": breaks, "capture_filled_ms": filled / 48,
                      "reopened_ms": ",".join(f"{1000 * (at - (time.time() - now())) - 1000 * changed:.0f}:{route}"
                                              for at, route in host.routes(lines)) or "not-told"}
            for line in lines:
                if "status:" not in line and "level:" not in line:
                    print(f"app log: {line[:260]}", flush=True)
            self.row(f"{label}-{how}-{self.round}", checks, **steps)

    def change_between_sessions(self):
        self.default_change(False)

    def opened(self, press=None):
        """The player opened, or `press`ed: to its first sound, and from there to sound on A, in ms."""
        host, started, offset = self.host, now(), time.time() - now()
        (press or host.play_again)()
        try:
            wait("the player on A", 20, lambda: host.recordings["A"].first_sound(started) < math.inf)
        except (Exception, SystemExit) as error:  # noqa: BLE001 - silence is the fault looked for
            print(f"opened: {error}", flush=True)
        heard = host.recordings["A"].first_sound(started)
        first = next((at - offset for at, _ in host.player_moves if at - offset >= started), math.nan)
        return {"open_to_sound_ms": 1000 * (heard - first), "start_to_sound_ms": 1000 * (heard - started)}

    def stream_one_app(self, exe):
        """The source set to the player alone, under this executable, and AudioSync started."""
        host = self.host
        path = os.path.join(host.data, "settings.json")
        with open(path, encoding="utf-8") as file:
            settings = json.load(file)
        with open(path, "w", encoding="utf-8") as out:
            json.dump(settings | {"source": {"kind": "app", "executable": exe, "name": exe}}, out)
        host.launch()
        return path

    def quit_round(self):
        """The steps of the round whose Ctrl+Q failed, up to the quit; the quit script tells what it saw."""
        host = self.host
        self.round += 1
        exe = f"proofplayer{self.round}.exe"
        host.player_of_its_own(exe)
        self.set_up(0.7)
        self.stream_one_app(exe)
        host.player.kill()
        host.player.wait(10)
        time.sleep(3)
        ended = host.quit_as_a_person()
        with open(host.log, encoding="utf-8", errors="replace") as log:
            for line in log:
                if any(word in line for word in ("main window", "event loop", "AudioSync quits")):
                    print(f"QUIT app {line[:160].rstrip()}", flush=True)
        shutil.copy(host.log, os.path.join(host.options.work, f"app-10-quit-{self.round:02}.log"))
        self.row(f"10-quit-{self.round:02}", [("by_the_key", ended == "ctrl-q")], ended_by=ended)

    def left_on_the_silent_output(self):
        """The recorded apps and the sign-in entry AudioSync still has."""
        with open(os.path.join(self.host.data, "settings.json"), encoding="utf-8") as file:
            record = json.load(file).get("app_output") or {}
        return "+".join([app["exe"] for app in record.get("apps", [])] + ["entry"] * self.host.sign_in_entry()) or "none"

    def closed_before_audiosync(self, way="closed", own_output=False, update=False):
        """One app streams; it is closed, AudioSync is quit, and the app is opened again. `way` is what
        the app does meanwhile: `silent` opens long before it plays, `held` too with its stream open,
        `paused` plays half a second and pauses, and `kept-paused` and `kept-silent` never close."""
        host, a = self.host, self.host.ids["A"]
        self.round += 1
        exe = f"proofplayer{self.round}.exe"
        host.player_of_its_own(exe)
        self.set_up(0.7)
        steps = {"version": host.version()}
        if own_output:
            host.set_default(host.ids["C"])
            wait("the player on C", 10, lambda: host.player_moved[1] == host.ids["C"])
            host.set_app_output(a)
            wait("the player on A", 10, lambda: host.player_moved[1] == a)
        steps.update(default=host.label(host.default()), app_set_to=host.app_output())
        host.player.kill()
        host.player.wait(10)
        time.sleep(1)
        steps.update({f"usual_{key}": ms for key, ms in self.opened().items()})
        self.stream_one_app(exe)
        steps.update(self.levels("on"))
        steps["app_plays_on"] = host.label(host.player_moved[1])
        self.line(f"PLAYING {host.playing()}")
        kept = way.startswith("kept")
        if kept:
            host.tell_player("pause" if way == "kept-paused" else "close")
        else:
            host.player.kill()
            host.player.wait(10)
        time.sleep(3)
        steps["ended_by"] = host.quit_as_a_person()
        time.sleep(4)
        if update:
            shutil.copy(host.log, os.path.join(host.options.work, "app-9u-before.log"))
            steps.update(guards_of_the_old=host.audiosync_processes(), record_of_the_old=self.left_on_the_silent_output())
            self.begin("the update")
            host.update(host.options.update_to)
            steps.update(new_version=host.version(), record_after_update=self.left_on_the_silent_output())
            host.start()
            time.sleep(SETTLE)
            steps["new_ended_by"] = host.quit_as_a_person()
            time.sleep(4)
        steps.update(default_back=host.default() == (host.ids["C"] if own_output else a),
                     guards_waiting=host.audiosync_processes(), record_waiting=self.left_on_the_silent_output())
        if way in ("silent", "held"):
            host.play_again("close" if way == "silent" else "pause")
        # A different point of the guard's look each round.
        steps["guard_cpu_ms_in_60_s"] = host.wait_and_weigh(60)
        time.sleep(0.6 * self.round)
        steps["guards_before_play"] = host.audiosync_processes()
        host.player_left = []
        if way == "paused":
            steps.update({f"first_{key}": ms for key, ms in self.opened(
                lambda: (host.play_again(), time.sleep(1.5), host.tell_player("pause"))).items()})
            time.sleep(10)
        steps.update(self.opened(None if way == "closed" else lambda: host.tell_player("play")))
        sounding = now()
        while host.audiosync_processes() and now() - sounding < 15:
            time.sleep(0.2)
        steps["guard_gone_ms"] = 1000 * (now() - sounding)
        steps["guards_left"] = host.audiosync_processes()
        time.sleep(3)
        steps["lost_ms"] = sum(frames for sink, frames in host.player_left if sink != a) / 48
        steps["a_end"] = host.played("A")
        steps["app_set_to_end"] = host.app_output()
        steps["outputs_opened"] = ",".join(host.label(sink) for _, sink in host.player_moves) or "none"
        steps["record_left"] = self.left_on_the_silent_output()
        with open(host.log, encoding="utf-8", errors="replace") as log:
            for line in log:
                if any(word in line for word in ("app output", "guard", "source", "default output")):
                    print(f"CLOSED app {line[:300].rstrip()}", flush=True)
        name = f"9-{way}{'-own-output' * own_output}{'-record-of-0.9.4' * update}-{self.round}"
        shutil.copy(host.log, os.path.join(host.options.work, f"app-{name}.log"))
        self.row(name,
                 [("streamed_app_was_moved", steps["app_plays_on"] != "A"),
                  ("heard_within_0.3_s", steps["open_to_sound_ms"] <= 300),
                  ("at_its_level", abs(steps["a_end"] - host.volume_db(a)) <= 0.5),
                  ("its_own_setting_back", steps["app_set_to_end"] == steps["app_set_to"]),
                  ("guard_gone", not steps["guards_left"]), ("record_empty", steps["record_left"] == "none"),
                  ("default_back", steps["default_back"])], **steps)

    def opened_silent(self):
        self.closed_before_audiosync("silent")

    def opened_with_its_stream_held(self):
        self.closed_before_audiosync("held")

    def opened_and_paused(self):
        self.closed_before_audiosync("paused")

    def kept_paused(self):
        self.closed_before_audiosync("kept-paused")

    def kept_silent(self):
        self.closed_before_audiosync("kept-silent")

    def closed_with_an_output_of_its_own(self):
        self.closed_before_audiosync(own_output=True)

    def closed_under_the_version_before(self):
        self.closed_before_audiosync(update=True)

    def update(self):
        host = self.host
        for master in (27, 100):
            self.set_up(0.7, master=master, row=60)
            # What the version before plays: the output's volume, the master and the row.
            old = {"a": host.volume_db(host.ids["A"]) + gain_db(master) + gain_db(60),
                   "b": gain_db(master) + gain_db(60), "r": gain_db(master)}
            self.last = {name: old[name.lower()] for name in self.names}
            host.launch(receiver_row=60)
            got = self.levels("after")
            names = ["a", *self.others()]
            self.row(f"5-update-master-{master}-row-60",
                     [(f"{s}_same_1dB", abs(got[f"{s}_after"] - old[s]) <= 1) for s in names],
                     **{f"{s}_before": old[s] for s in names}, **got)
            steps = {key.replace("_after", "_before"): value for key, value in got.items()}
            self.relaunched(steps, receiver_row=60)
            self.row(f"5b-relaunched-after-the-update-master-{master}", self.kept(steps), **steps)

    def silent(self, steps, *tags):
        return [(f"{s}_silent_{tag}", steps[f"{s}_{tag}"] < SILENT_BELOW)
                for s in ["a", *self.others()] for tag in tags]

    def quiet(self, steps, usual):
        """One step up from 0: at least 10 dB under the usual level."""
        return [(f"{s}_quiet_stepped", steps[f"{s}_stepped"] <= usual - 10) for s in ["a", *self.others()]]

    def start_muted(self):
        self.set_up(0.7, mute=True)
        self.host.launch()
        steps = self.levels("muted")
        self.move(step=True)
        steps.update(self.levels("stepped"))
        self.move(mute=False)
        steps.update(self.levels("unmuted"))
        self.row("6a-start-muted", [*self.silent(steps, "muted", "stepped"),
                                    *((f"{s}_back_1dB", abs(steps[f"{s}_unmuted"]) <= 1) for s in self.others())],
                 **steps)

    def start_at_zero(self):
        a = self.host.ids["A"]
        self.set_up(0.0)
        self.host.launch()
        steps = self.levels("zero")
        self.move(step=True)
        steps.update(self.levels("stepped"), a_says_stepped=self.host.volume_db(a))
        self.move(0.7)
        steps.update(self.levels("70"), a_says_70=self.host.volume_db(a))
        self.row("6b-start-at-0", [*self.silent(steps, "zero"), *self.quiet(steps, 0),
                                   *((f"{s}_at_slider_{tag}", abs(steps[f"{s}_{tag}"] - steps[f"a_says_{tag}"]) <= 1)
                                     for s in self.others() for tag in ("stepped", "70"))], **steps)

    def muted_while_streaming(self):
        self.set_up(0.7)
        self.host.launch()
        steps = self.levels("on")
        for tag, change in (("muted", {"mute": True}), ("unmuted", {"mute": False}), ("zero", {"level": 0.0}),
                            ("stepped", {"step": True}), ("back", {"level": 0.7})):
            self.move(**change)
            steps.update(self.levels(tag))
        self.row("6c-muted-and-0-while-streaming",
                 [*self.silent(steps, "muted", "zero"), *self.quiet(steps, steps["a_on"]),
                  *((f"{s}_back_{tag}", abs(steps[f"{s}_{tag}"] - steps[f"{s}_on"]) <= 0.5)
                    for s in ["a", *self.others()] for tag in ("unmuted", "back"))], **steps)

    def run(self, rows):
        self.begin("calibrate")
        self.calibrate()
        if WINDOWS:
            self.begin("outputs")
            self.outputs()
        if rows == ["15"]:
            self.host.recordings["R"] = Clicks("R", 44100)
        self.host.start_receiver()
        if "R" in self.host.recordings:
            self.names.append("R")
        if self.only_receiver:
            self.names = ["R"]
        counted = [[self.calls_from_the_start], [self.call_sound_5_s_late], [self.call_sound_60_s_late], [self.calls_without_audiosync]]
        # The ways a caller could still reach the receiver, and how many sessions of each a full count has.
        ways = {"12-mic-first": (32, self.microphone_first), "12-mic-first-late": (8, self.microphone_first_late),
                "12-mic-only": (6, self.microphone_alone), "12-call-first-speaker": (10, self.call_as_the_first_speaker_comes_on),
                "12-call-own-speakers": (10, self.call_as_the_computers_own_output_is_ticked),
                "12-call-new-default": (15, self.call_through_new_defaults),
                "12-call-back-new-default": (10, self.call_after_the_only_speaker_dropped),
                "12-own-output": (6, self.own_output_beside_the_receiver),
                "12-sound-after-call": (12, self.sound_after_a_call)}
        cable_calls = {"12-cable-call-headset": self.cable_call_on_a_headset,
                       "12-cable-call-recorder": self.cable_call_as_its_recorder_stops,
                       "12-cable-call-failed-start": self.cable_call_after_a_failed_start}
        # Each list goes on from the session its first row started.
        plans = {"6": [[self.start_muted], [self.start_at_zero], [self.muted_while_streaming]],
                 "1": [[self.start_at_70, self.sweep, self.edges, self.quit_and_relaunch]],
                 "4": [[self.change_while_streaming], [self.change_between_sessions]],
                 "4c": [[self.timeline]],
                 "4d": [[self.switches]],
                 "4e": [[self.default_change_in_silence]],
                 "4m": [[self.unmuted_at_70], [self.unmuted_at_20]] * 3,
                 "5": [[self.update]],
                 "11": [[self.comes_back_at_70], [self.comes_back_at_20]] * 2,
                 "11s": [[self.comes_back_at_70], [self.comes_back_at_20]],
                 "12": [[self.call], [self.call_silent_for_5], [self.call_silent_for_60], [self.call], [self.call_silent_for_5]],
                 "12m": [[self.meter]],
                 "12r": [[self.eq_relay_without], [self.eq_relay], [self.eq_relay]] * 2,
                 "12t": [[self.eq_relay_polled]] * 2,
                 "12s": [[self.eq_relay_without], [self.eq_relay_late], [self.eq_relay_late], [self.eq_relay]],
                 "12q": [[self.gaps_with_a_filtered_microphone_unrecorded_6]],
                 "12h": [[self.gaps_with_a_filtered_microphone_unrecorded], [self.gaps_with_a_filtered_microphone]] * 2,
                 "12g": [[self.gaps_in_calls_without_audiosync], [self.gaps_in_calls_with_audiosync]] * 2,
                 # Row 12g's count, 30 calls a side; with first, as the side without reads the app's log.
                 "12n": [[self.gaps_in_calls_with_audiosync], [self.gaps_in_calls_without_audiosync]] * 6,
                 "12c": [[self.cost_with_three_players]] * 3,
                 "12k": counted * 6,
                 "12k1": counted,
                 "12j": [[self.apps_after_a_stall]] * 12,
                 "12j1": [[self.apps_after_a_stall]],
                 **{row: [[step]] * sessions for row, (sessions, step) in ways.items()},
                 **{row: [[step]] * 6 for row, step in cable_calls.items()},
                 **{f"{row}-once": [[step]] for row, step in cable_calls.items()},
                 "12-sound-after-call-earlier": [[self.sound_after_a_call_with_a_speaker_on]] * 12,
                 "12-own-after-default": [[self.outputs_of_its_own_after_a_new_default]],
                 "12-default-return": [[self.default_returns]] * 4,
                 "12-default-unplugged": [[self.default_unplugged]] * 10,
                 "12-headphones-out": [[self.headphones_out_with_a_silent_output]] * 10,
                 "12-headphones-out-no-silent-output": [[self.headphones_out_without_one]] * 10,
                 "12-headphones-out-call": [[self.headphones_out_in_a_call]] * 2,
                 "15": [[self.pipe_delay]] + [[self.output_latency]] * 5,
                 "12-own-after-default-call": [[self.outputs_of_its_own_after_a_new_default_in_a_call]],
                 "12-each": [[step] for _, step in ways.values()],
                 "12f": [[self.filters_without_the_equalizer], [self.filters], [self.filters]] * 2,
                 "13": [[self.muted_in_a_call]] * 3,
                 "14": [[self.surround]] * 3,
                 "14a": [[self.surround_one_app]] * 3 + [[self.surround_two_apps]],
                 "14t": [[self.two_apps_two_tones]] * 2,
                 "14b": [[self.surround_two_apps]],
                 "7": [[self.every_channel]],
                 "8b": [[self.started_through_another]],
                 "8d": [[self.started_through_another_beside_one]],
                 "9": [[self.closed_before_audiosync]],
                 "9o": [[self.closed_with_an_output_of_its_own]] * 4,
                 "9p": [[self.opened_silent], [self.opened_with_its_stream_held], [self.opened_and_paused],
                        [self.kept_paused], [self.kept_silent]],
                 "9u": [[self.closed_under_the_version_before]],
                 "10": [[self.quit_round]] * 12,
                 "8": [[self.started_beside_another], [self.started_through_another_beside_one],
                       [self.started_by_a_player], [self.started_through_another]]}
        for steps in (steps for row in rows for steps in plans[row]):
            # A session whose page hung is run again, twice at most.
            for step in steps * 3 if len(steps) == 1 else steps:
                self.begin(step.__name__)
                try:
                    step()
                    if len(steps) == 1:
                        break
                except HungPage as error:
                    print(f"run again: {error}", flush=True)
                except (Exception, SystemExit) as error:  # noqa: BLE001 - the other rows still count
                    self.failed = True
                    self.line(f"ROW row={step.__name__} verdict=NOT_MEASURED why={type(error).__name__}: {error}")
                    break
                finally:
                    self.host.end_call_app()
        self.begin("quit")
        self.host.quit()
        with open(os.path.join(self.host.options.work, f"blocks-{self.host.options.rows}.csv"), "w", encoding="ascii") as out:
            for recording in self.host.recordings.values():
                out.writelines(f"{recording.name},{at:.4f},{db:.2f},{music:.2f},{voice:.2f}\n"
                               for (at, db), (_, music, voice) in zip(list(recording.blocks), list(recording.tones)))
        return 1 if self.failed else 0


def main():
    if sys.argv[1:] == ["--self-test"]:
        return self_test()
    if os.environ.get("GITHUB_ACTIONS") != "true":
        print("system_volume_proof.py changes volumes and the default output: CI runners only", file=sys.stderr)
        return 2
    if sys.argv[1:2] == ["--helper"]:
        make_windows()[1](*sys.argv[2:]) if WINDOWS else linux_call_app(sys.argv[3])
    parser = argparse.ArgumentParser()
    for name in ("a", "app", "work"):
        parser.add_argument(f"--{name}", required=True)
    # One output alone has the receiver as its second speaker.
    for name in ("b", "c"):
        parser.add_argument(f"--{name}", default="")
    parser.add_argument("--receiver", default="")
    parser.add_argument("--rows", default="6,1,4,5")
    parser.add_argument("--new-rules", action="store_true")
    # Windows, row 9u: the installer of the version that takes over the record.
    parser.add_argument("--update-to", default="")
    # Windows: without this script's recorders beside AudioSync, which it captures as it would an app.
    parser.add_argument("--only-receiver", action="store_true")
    # Linux: the outputs' monitors carry the sound before the volume, as a real card's do.
    parser.add_argument("--monitor-before-volume", action="store_true")
    options = parser.parse_args()
    if WINDOWS and not REAL_APPS and (short := needs_real_apps(options.rows.split(","))):
        print(f"rows {', '.join(short)} need mpv and Chrome: REAL_APPS=true", file=sys.stderr)
        return 2
    host = (make_windows()[0] if WINDOWS else Linux)(options)
    return Proof(host, options).run(options.rows.split(","))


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
