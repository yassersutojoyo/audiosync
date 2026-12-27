"""Presses Stop in two builds of the app and prints whether the main thread
freezes, for how long, and where it stands meanwhile.

freeze.py <v0.9.4's app> <our app> <tool> <log folder> question|others. Two
rounds, the second in the other order. "opened" cases start the app through `open`, as a click does,
so macOS asks for AudioSync itself and nobody answers; "from the shell" cases run
under whatever this machine already allows its own shell.
Exits 1 when an app ends by itself or its start never begins.
Only for a throwaway CI Mac: it clears the app's settings and may restart coreaudiod.
"""
import os
import re
import subprocess
import sys
import threading
import time
from pathlib import Path

OLD, OURS, TOOL, LOGS = (Path(a) for a in sys.argv[1:5])
PART = sys.argv[5]
DOMAIN = "io.github.yassersutojoyo.audiosync"
DEBUG = Path("/tmp/audiosync-debug.log")
HEAR, FREE = "BlackHole2ch_UID", "BlackHole16ch_UID"
QUESTION = "opened, Stop 20 s into the start"
WAITED = "opened, Stop when the start got through or after 200 s"
SYSTEM = "from the shell, system capture"
INPUT = "from the shell, input capture"
HELD = "from the shell, system capture, output held, speaker away"
LONGEST = 300
rows, bad = [], []


def out(*command, limit=60):
    try:
        return subprocess.run([str(c) for c in command], stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                              text=True, errors="replace", timeout=limit).stdout.strip()
    except subprocess.TimeoutExpired:
        return f"NO ANSWER within {limit} s"


def write(key, *value):
    out("defaults", "write", DOMAIN, key, *value)


def log_lines():
    return DEBUG.read_text(errors="replace").split("\n") if DEBUG.exists() else []


def show(lines, indent="     "):
    print("\n".join(indent + line[:240] for line in lines))


def sample(pid, name):
    file = LOGS / (name + ".txt")
    said = out("sudo", "sample", pid, "1", "-file", file)
    if not file.exists():
        return f"no sample: {said[:300]}"
    out("sudo", "chmod", "644", file)
    return file.read_text(errors="replace")


def main_calls(text):
    """The calls the main thread is in, without their sample counts."""
    main = re.search(r"(?m)^    \d+ Thread_\S+.*main-thread.*\n((?:    [ +!:|].*\n)*)", text)
    return re.findall(r"\[(0x[0-9a-f]+)", main.group(1)) if main else []


def print_stacks(app, text):
    """The main thread and every thread inside Core Audio, with our own files and lines."""
    image = re.search(r"(?m)^\s*(0x\w+)\s+-\s+0x\w+\s.*/AudioSync\s*$", text)
    symbols = Path(str(app) + ".dSYM") / "Contents/Resources/DWARF/AudioSync"
    if "Thread_" not in text:
        print("   ", text[:300])
        return
    for thread in re.split(r"(?m)^(?=    \d+ Thread_)", text.split("Total number in stack")[0])[1:]:
        main = "main-thread" in thread.split("\n", 1)[0]
        if not main and not re.search(r"HALC|HALB|AudioDevice|AudioObject|capture-teardown", thread):
            continue
        print("   --", "MAIN THREAD" if main else "another thread")
        for line in thread.rstrip().split("\n")[:80 if main else 25]:
            print("   ", re.sub(r"\s+load address.*", "", line).strip()[:230])
            at = re.search(r"\(in AudioSync\).*?\[(0x[0-9a-f]+)", line)
            if at and image:
                # A frame's address is where it returns to, so one byte back is the call.
                places = out("atos", "-i", "-o", symbols, "-arch", "x86_64", "-l", image.group(1),
                             hex(int(at.group(1), 16) - 1)).split("\n")
                print("          line:", " < ".join(re.sub(r"\(in AudioSync\) ", "", p)[-90:] for p in places))


def permissions(began):
    """macOS's answers so far, only read, and what its own log says about asking."""
    asked = "select service, client, auth_value, auth_reason from access where service in " \
            "('kTCCServiceAudioCapture', 'kTCCServiceMicrophone', 'kTCCServiceScreenCapture')"
    for base in (Path.home(), Path("/")):
        file = base / "Library/Application Support/com.apple.TCC/TCC.db"
        print(f"   saved answers, {'user' if base != Path('/') else 'system'} (2 allowed, 0 denied):",
              out("sudo", "sqlite3", "-readonly", file, asked).replace("\n", "; ") or "none")
    said = out("log", "show", "--style", "compact", "--info", "--last", f"{int(time.monotonic() - began) + 5}s",
               "--predicate", 'process == "tccd" AND (eventMessage CONTAINS "AudioCapture"'
               ' OR eventMessage CONTAINS "Microphone" OR eventMessage CONTAINS "PROMPT")', limit=120).split("\n")
    telling = [line for line in said if re.search(r"PROMPT|RESULT|Refusing|denied|authValue", line)]
    print("   macOS's own log on asking:")
    show((telling or said)[:14])


def launch(label, app, case, title):
    print(f"\n======== {title}: {label}, {case}", flush=True)
    out("defaults", "delete", DOMAIN)
    # Skips AudioSync's own explanation before the system's question; no script clicks it.
    write("permissionsUsedBefore", "-bool", "true")
    write("autoConnectSpeakers", "-array", "lc:" + FREE)
    if case == INPUT:
        write("audioSourceBundleID", "-string", "input:" + HEAR)
    DEBUG.unlink(missing_ok=True)
    holder = None
    if case == HELD:
        write("enabledAirPlayIds", "-array", "native:0A0A0A0A0A0A")
        holder = subprocess.Popen([str(TOOL), "hog", FREE], stdout=subprocess.DEVNULL)
        time.sleep(2)
    began = time.monotonic()
    said_file = LOGS / "said.txt"
    said_file.unlink(missing_ok=True)
    binary = app / "Contents/MacOS/AudioSync"
    wait = "20" if case == QUESTION else "200"
    process = None
    if case in (QUESTION, WAITED):
        print("  ", out("open", "-n", "--env", "AUDIOSYNC_DEBUG=1", "--env", "STOP_IN_START=" + wait,
                        "--stdout", said_file, "--stderr", said_file, app) or "open said nothing")
        time.sleep(3)
        pid = next(iter(out("pgrep", "-f", binary).split()), "")
    else:
        with said_file.open("w") as sink:
            process = subprocess.Popen([str(binary)], stdout=sink, stderr=subprocess.STDOUT,
                                       env=dict(os.environ, AUDIOSYNC_DEBUG="1", STOP_IN_START=wait))
        pid = str(process.pid)

    def said():
        text = said_file.read_text(errors="replace").split("\n") if said_file.exists() else []
        return [(float(m[1]), m[2]) for m in (re.match(r"(\d+\.\d\d) ([A-Z]+.*)", line) for line in text) if m]

    def first(word):
        return next((when for when, line in said() if line.startswith(word)), None)

    def told(word):
        return next((line for _, line in said() if line.startswith(word)), f"no {word} line")

    def beats():
        return [when for when, line in said() if line.startswith("BEAT")]

    def alive():
        return process.poll() is None if process else bool(pid) and pid in out("pgrep", "-f", binary).split()

    def finish(row):
        if alive():
            out("kill", pid)
            asked = time.monotonic()
            while alive() and time.monotonic() - asked < 10:
                time.sleep(0.3)
            if alive():
                print("   it doesn't quit within 10 s of being asked, so it is killed")
                out("kill", "-9", pid)
                time.sleep(1)
        else:
            row = "ENDED BY ITSELF" + (f", exit code {process.returncode}" if process else "")
            print("  ", row)
            show(said_file.read_text(errors="replace").split("\n")[-12:] if said_file.exists() else [])
            bad.append(f"{title}: {label}, {case}: the app ended by itself")
        if holder:
            holder.kill()
        rows.append(f"{title} | {label} | {case} | {row}")
        answer = out(TOOL, "outputs", limit=20)
        if "NO ANSWER" in answer or FREE not in answer:
            print("   coreaudiod is stuck after this one, so it is restarted:", answer[:200])
            out("sudo", "killall", "coreaudiod")
            time.sleep(8)
            print("  ", out(TOOL, "default", HEAR))
        else:
            print("   coreaudiod answers")
        time.sleep(3)

    while alive() and first("STARTING") is None and first("RUNS") is None and time.monotonic() - began < 60:
        time.sleep(0.3)
    print("  ", told("LAUNCHED"))
    time.sleep(8)
    print("   windows on the screen during the start:", ", ".join(f"[{w}]" for w in out(TOOL, "windows").split("\n")))
    while alive() and first("STOP") is None and time.monotonic() - began < 290:
        time.sleep(0.1)
    stop, ran, starting = first("STOP"), first("RUNS"), first("STARTING")
    if stop is None:
        print("   no Stop could be pressed; the app's log says:")
        show(log_lines()[-25:])
        permissions(began)
        if case != INPUT:
            bad.append(f"{title}: {label}, {case}: no start began")
        finish("no start got as far as a Stop")
        return False
    opened = f"session after {ran - began:.0f} s" if ran else "start still open at the Stop"
    before = [when for when in beats() if when < stop]
    print(f"   start began {starting - began if starting else -1:.1f} s after the launch, {opened}; "
          f"{len(before)} heartbeats before the Stop, "
          f"the longest gap {max((b - a for a, b in zip(before, before[1:])), default=0):.1f} s")
    print("  ", told("STOP"))
    samples = []
    for second in (3, 40):
        while alive() and time.monotonic() - stop < second:
            time.sleep(0.05)
        if alive():
            name = re.sub(r"\W+", "-", f"{title}-{label}-{case}-{second}")
            samples.append((second, sample(pid, name)))
    # A start that was still open can come back later, after macOS gives up on it.
    least = 50 if ran else 130
    calls = [main_calls(text) for _, text in samples]
    held = len(calls) == 2 and calls[0] == calls[1] != [] and max(beats(), default=0) < stop + 35
    longest = 130 if held else LONGEST
    while alive() and time.monotonic() - stop < longest:
        now = time.monotonic()
        if now - stop > least and now - max(beats(), default=0) < 2.5:
            break
        time.sleep(0.5)
    now = time.monotonic()
    after = [when for when in beats() if when > stop]
    marks = [stop] + after + [now]
    gaps = [(a - stop, b - a) for a, b in zip(marks, marks[1:]) if b - a > 2.5]
    print("   heartbeats after the Stop, in s:", " ".join(f"{when - stop:.0f}" for when in after) or "none")
    log = log_lines()
    turn = next((i for i, line in enumerate(log) if "session stopping:" in line), len(log))
    print("   the app's log up to the Stop, its last lines, then from the Stop on:")
    show(log[max(0, turn - 45):turn])
    print("     ----")
    show(log[turn:turn + 25])
    for second, text in samples:
        print(f"   the sample {second} s after the Stop")
        print_stacks(app, text)
    permissions(began)
    print("   windows on the screen at the end:", ", ".join(f"[{w}]" for w in out(TOOL, "windows").split("\n")))
    row = opened
    for start, length in gaps:
        if start + length < now - stop - 0.1:
            row += f"; FROZE {start:.0f} s after the Stop for {length:.0f} s"
        else:
            row += f"; FROZE {start:.0f} s after the Stop, still hung after {length:.0f} s"
    if not gaps:
        row += "; no freeze"
    if ran:
        row += "; the log's 'session stopped' " + ("is there" if any("] session stopped" in line for line in log) else "is MISSING")
    finish(row)
    return bool(gaps)


apps = [("0.9.4", OLD), ("ours", OURS)]
froze = False
for title, order in (("round 1", apps), ("round 2", apps[::-1])):
    for case in ((QUESTION, WAITED) if PART == "question" else (SYSTEM, INPUT)):
        for label, app in order:
            froze = launch(label, app, case, title) or froze
if not froze and PART == "others":
    # Nothing froze, so the one state the earlier run had on top of these is tried too.
    for label, app in apps + apps[::-1]:
        launch(label, app, HELD, "extra")
print("\n======== the table")
print("\n".join(rows))
if bad:
    print("\nNOT AN ANSWER:\n" + "\n".join(bad))
sys.exit(1 if bad else 0)
