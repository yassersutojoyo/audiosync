"""Starts one AudioSync.app twice, 30 s each, and prints whether it stands.

stand.py <label> <AudioSync.app>. First through `open`, as a click does, then its
executable directly, which gives the exit code. Exits 1 only when a start
can't be judged: an app that ended by itself without a code or without a crash
stack. Only for a throwaway CI Mac: it clears the app's saved settings.
"""
import json
import subprocess
import sys
import time
from pathlib import Path

LABEL, APP = sys.argv[1], Path(sys.argv[2]).resolve()
BINARY = APP / "Contents/MacOS/AudioSync"
REPORTS = Path.home() / "Library/Logs/DiagnosticReports"
SECONDS = 30


def out(*command):
    return subprocess.run(command, capture_output=True, text=True).stdout.strip()


def running():
    return out("pgrep", "-f", str(BINARY)).split()


def fresh_start():
    out("defaults", "delete", "io.github.yassersutojoyo.audiosync")
    return set(REPORTS.glob("AudioSync*.ips"))


def named(frame, images):
    image = images[frame["imageIndex"]]
    name, offset = image.get("name", "?"), frame.get("imageOffset", 0)
    symbol = frame.get("symbol")
    if name == "AudioSync":
        symbol = out("atos", "-o", str(BINARY), "-arch", image.get("arch", "x86_64"), "-offset", hex(offset)) or symbol
    if symbol and symbol.startswith("$s"):
        symbol = out("xcrun", "swift-demangle", "-simplified", "-compact", symbol) or symbol
    return f"{name}  {symbol or hex(offset)}"


def stack(before):
    for _ in range(40):
        new = set(REPORTS.glob("AudioSync*.ips")) - before
        if new:
            break
        time.sleep(1)
    else:
        print("   no crash report within 40 s")
        return False
    time.sleep(2)
    report = json.loads(sorted(new)[-1].read_text().split("\n", 1)[1])
    print("   exception:", report.get("exception"), "\n   message:", report.get("asi"))
    images, crashed = report.get("usedImages", []), report.get("faultingThread", 0)
    for number, thread in enumerate(report.get("threads", [])):
        ours = any(images[f["imageIndex"]].get("name") == "AudioSync" for f in thread["frames"])
        if number != crashed and not ours:
            continue
        print(f"   thread {number}{', the one that crashed' if number == crashed else ''}, "
              f"{thread.get('queue', thread.get('name', ''))}")
        for frame in thread["frames"][:110 if number == crashed else 30]:
            print("     ", named(frame, images))
    return bool(report.get("threads"))


judged = True
print(f"== {LABEL}: version {out('plutil', '-extract', 'CFBundleShortVersionString', 'raw', '-o', '-', str(APP / 'Contents/Info.plist'))},"
      f" {out('lipo', '-archs', str(BINARY))}; macOS {out('sw_vers', '-productVersion')} {out('uname', '-m')}")
print("   displays:", " ".join(out("system_profiler", "SPDisplaysDataType").split()) or "none listed")

before = fresh_start()
print("-- opened as a click does:", out("open", str(APP)) or "open said nothing")
began = time.time()
time.sleep(3)
seen = running()
while running() and time.time() - began < SECONDS:
    time.sleep(0.5)
if running():
    print(f"   STANDS: still running after {SECONDS} s")
    out("pkill", "-f", str(BINARY))
    time.sleep(3)
else:
    print(f"   ENDED BY ITSELF within {time.time() - began:.0f} s (seen running at 3 s: {bool(seen)})")
    judged = stack(before) and judged

before = fresh_start()
print("-- its executable, for the exit code")
process = subprocess.Popen([str(BINARY)], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
try:
    said, _ = process.communicate(timeout=SECONDS)
    code = process.returncode
    print(f"   ENDED BY ITSELF, exit code {128 - code if code < 0 else code}; it said: {said.strip()[:600]}")
    judged = stack(before) and judged
except subprocess.TimeoutExpired:
    process.terminate()
    print(f"   STANDS: still running after {SECONDS} s; asked to quit, exit code {process.wait(20)}")
print(f"== {LABEL}: {'judged' if judged else 'NOT JUDGED'}")
sys.exit(0 if judged else 1)
