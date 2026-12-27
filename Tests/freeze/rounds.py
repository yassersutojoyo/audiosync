"""Starts both versions as a click does, leaves macOS's recording question
unanswered, presses Stop and prints every pause of the main thread over 1 s,
one stack in the first pause on each side of the Stop, and every device rescan.

rounds.py <v0.9.4's app> <our app> <tool> <log folder> press|auto <seconds> <rounds>
A moment past 90 s, when macOS gives up on the start, also gets a stack from there.
The version that goes first alternates. Exits 1 when an app ends by itself or a
round reaches no Stop. Only for a throwaway CI Mac: it clears the app's settings.
"""
import re
import subprocess
import sys
import time
from pathlib import Path

OLD, OURS, TOOL, LOGS = (Path(a) for a in sys.argv[1:5])
START, MOMENT, ROUNDS = sys.argv[5], sys.argv[6], int(sys.argv[7])
DOMAIN = "io.github.yassersutojoyo.audiosync"
HEAR, FREE = "BlackHole2ch_UID", "BlackHole16ch_UID"
WATCHED = 35          # seconds after the Stop, or after the last pause that follows it
LATE = int(MOMENT) > 90
rows, bad = [], []


def out(*command, limit=60):
    try:
        return subprocess.run([str(c) for c in command], stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                              text=True, errors="replace", timeout=limit).stdout.strip()
    except subprocess.TimeoutExpired:
        return f"NO ANSWER within {limit} s"


def print_stack(app, file):
    """The main thread from our first frame on, with files and lines."""
    text = file.read_text(errors="replace") if file.exists() else ""
    image = re.search(r"(?m)^\s*(0x\w+)\s+-\s+0x\w+\s.*/AudioSync\s*$", text)
    main = next((t for t in re.split(r"(?m)^(?=    \d+ Thread_)", text.split("Total number in stack")[0])
                 if "main-thread" in t.split("\n", 1)[0]), "")
    if not main or not image:
        print("       no stack:", text[:200])
        return
    symbols = Path(str(app) + ".dSYM") / "Contents/Resources/DWARF/AudioSync"
    ours = False
    for line in main.rstrip().split("\n")[1:70]:
        call = re.sub(r"\s+load address.*|\s+\[0x.*", "", line).strip("+!:| \t")
        at = re.search(r"\(in AudioSync\).*?\[(0x[0-9a-f]+)", line)
        if at and "AudioSync_main" not in line:
            ours = True
            # A frame's address is where it returns to, so one byte back is the call.
            places = out("atos", "-i", "-o", symbols, "-arch", "x86_64", "-l", image.group(1),
                         hex(int(at.group(1), 16) - 1)).split("\n")
            print("       ", " < ".join(p[-110:] for p in places if "compiler-generated" not in p) or call[:160])
        elif ours:
            print("          ", call[:150])
    if not ours:
        print("       none of our frames; the deepest calls:", main.rstrip().split("\n")[-3:])


def round_of(label, app, number):
    print(f"\n==== {START}, Stop at {MOMENT} s, round {number}: {label}, {time.strftime('%H:%M:%S', time.gmtime())}", flush=True)
    out("defaults", "delete", DOMAIN)
    # Skips AudioSync's own explanation before the system's question; no script clicks it.
    out("defaults", "write", DOMAIN, "permissionsUsedBefore", "-bool", "true")
    if START == "press":
        out("defaults", "write", DOMAIN, "enabledLocalUIDs", "-array", FREE)
    else:
        out("defaults", "write", DOMAIN, "autoConnectSpeakers", "-array", "lc:" + FREE)
    said_file, binary = LOGS / "said.txt", app / "Contents/MacOS/AudioSync"
    said_file.unlink(missing_ok=True)
    began = time.monotonic()
    out("open", "-n", "--env", "AUDIOSYNC_DEBUG=1", "--env", "START=" + START, "--env", "STOP_IN_START=" + MOMENT,
        "--stdout", said_file, "--stderr", said_file, app)
    stacks, told, pid, checked, up = {}, [], "", 0.0, True
    stop = start = None
    while True:
        time.sleep(0.2)
        now = time.monotonic()
        text = said_file.read_text(errors="replace") if said_file.exists() else ""
        told = [(float(m[1]), m[2]) for m in re.finditer(r"(?m)^(\d+\.\d\d) ([A-Z]+.*)$", text)]
        if now - checked > 2:
            pid, checked = next(iter(out("pgrep", "-f", binary).split()), ""), now
            up = bool(pid) or now - began < 8
        if not up:
            break
        start = next((t for t, w in told if w.startswith(("STARTING", "ON pressed"))), None)
        stop = next((t for t, w in told if w.startswith("STOP pressed")), None)
        beat = max((t for t, w in told if w.startswith(("BEAT", "LAUNCHED"))), default=now)
        side = "after" if stop else "past the give-up" if start and beat - start > 80 else "before"
        if now - beat > 3 and side not in stacks and pid:
            file = LOGS / f"{START}-{MOMENT}-{number}-{label}-{side}.txt"
            said = out("sudo", "sample", pid, "1", "-file", file)
            out("sudo", "chmod", "644", file)
            stacks[side] = (now, file)
            if not file.exists():
                print("   no sample:", said[:200])
        if stop:
            pauses = [float(w.split()[2]) for t, w in told if w.startswith("PAUSE") and float(w.split()[2]) > stop]
            if (now - beat < 2 and now - max(pauses + [stop]) > WATCHED) or now - stop > 130:
                break
        elif now - began > (300 if LATE else 160):
            break
    end = time.monotonic()
    windows = out(TOOL, "windows").count("UserNotificationCenter")
    zero = start or began
    pauses = [tuple(float(x) for x in w.split()[1:3]) for t, w in told if w.startswith("PAUSE")]
    beats = [t for t, w in told if w.startswith("BEAT")]
    if up and beats and end - beats[-1] > 2:
        pauses.append((beats[-1], end))
        print("   the last pause was still going on when the round ended")
    if not up:
        print("   ENDED BY ITSELF:", text[-600:])
        bad.append(f"round {number}, {label}: ended by itself")
    elif stop is None and not LATE:
        bad.append(f"round {number}, {label}: no Stop")
    print(f"   seconds are counted from the start; question windows on the screen at the end: {windows}")
    for when, what in told:
        if not what.startswith(("BEAT", "PAUSE", "SOURCES")):
            print(f"   {when - zero:8.2f}  {what}")
    asked = None
    for when, what in told:
        if what.startswith("SOURCES asked"):
            asked = (when, what)
        elif what == "SOURCES read" and asked and when - asked[0] > 0.2:
            print(f"   {asked[0] - zero:8.2f}  {asked[1]}, took {when - asked[0]:.2f} s")
    split = stop or end
    shown = [[], []]
    for a, b in pauses:
        if b < zero - 0.5:
            continue
        shown[b > split + 0.2].append(f"{a - zero:.1f} for {b - a:.1f} s")
    print("   PAUSES before the Stop:", "; ".join(shown[0]) or "none", "| after:", "; ".join(shown[1]) or "none")
    for side, (when, file) in stacks.items():
        print(f"   main thread {when - zero:.1f} s in, {side}{'' if side.startswith('past') else ' the Stop'}:")
        print_stack(app, file)
    rows.append(f"{START} {MOMENT} | {number} | {label} | {f'Stop at {stop - zero:.1f}' if stop else 'NO STOP'} | before: {'; '.join(shown[0]) or 'none'}"
                f" | after: {'; '.join(shown[1]) or 'none'}")
    if pid:
        out("kill", pid)
        time.sleep(3)
        if pid in out("pgrep", "-f", binary).split():
            print("   it doesn't quit when asked, so it is killed")
            out("kill", "-9", pid)
    time.sleep(3)
    answer = out(TOOL, "outputs", limit=20)
    if FREE not in answer:
        print("   coreaudiod is stuck after this one, so it is restarted:", answer[:200])
        out("sudo", "killall", "coreaudiod")
        time.sleep(8)
        out(TOOL, "default", HEAR)


whole = time.monotonic()
for number in range(1, ROUNDS + 1):
    order = [("0.9.4", OLD), ("ours", OURS)]
    for label, app in order if number % 2 else order[::-1]:
        round_of(label, app, number)
        sys.stdout.flush()
print("\n==== macOS asking for AudioSync, unanswered each time")
log = out("log", "show", "--style", "compact", "--info", "--last", f"{int(time.monotonic() - whole) + 10}s", "--predicate",
          'process == "tccd" AND eventMessage CONTAINS "AUTHREQ_PROMPTING"', limit=300)
print("\n".join(re.sub(r"Resp:.*", "", line)[:230] for line in log.split("\n") if "PROMPTING" in line))
print("saved answer for AudioSync:", out("sudo", "sqlite3", "-readonly", Path.home() / "Library/Application Support/com.apple.TCC/TCC.db",
      f"select service, auth_value from access where client = '{DOMAIN}'") or "none")
print("\n==== the table\n" + "\n".join(rows))
if bad:
    print("\nNOT AN ANSWER:\n" + "\n".join(bad))
sys.exit(1 if bad else 0)
