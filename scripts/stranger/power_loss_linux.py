#!/usr/bin/env python3
"""Runner-only, as root: which volume a power cut would leave on Linux.

WirePlumber's state folder and AudioSync's settings folder are on a small file
system in an image file. After each volume write the image is copied at set
times while it stays mounted; nothing is synced or unmounted. What reached the
image is what the file system handed to its disk, so each copy, mounted later,
is the disk after a power cut at that time.

A control file written without fsync beside each volume write shows that
copying forces nothing out: the early copies must lack its contents.

    sudo -E python3 scripts/stranger/power_loss_linux.py <distribution's image> <ext4|btrfs> <idle|busy> <folder>
"""

import csv
import os
import queue
import re
import subprocess
import sys
import threading
import time
from pathlib import Path

import power_loss

DISTRO, KIND, HALF, WORK = sys.argv[1], sys.argv[2], sys.argv[3], Path(sys.argv[4]).resolve()
IMAGE = Path("/var/power-loss.img")
CUT = Path("/mnt/cut")
LOOK = Path("/mnt/look")
COPIES = Path("/dev/shm/power-loss")
WRITES = 12
TIMES = (
    [0.25 * n for n in range(1, 13)]
    + [3 + 0.5 * n for n in range(1, 19)]
    + [12 + n for n in range(1, 29)]
    + [45, 50, 60]
)
OPTIONS = {"ext4": "loop", "btrfs": "loop,compress=zstd:1"}[KIND]

WORK.mkdir(parents=True, exist_ok=True)
result = open(WORK / "result.txt", "a", encoding="utf-8", buffering=1)


def log(text):
    line = f"{time.strftime('%H:%M:%S')} {text}"
    print(line, flush=True)
    result.write(line + "\n")


def run(*command):
    return subprocess.run(command, check=True, text=True, capture_output=True).stdout.strip()


class Container:
    """power_loss_in_container.sh, at the other end of a pipe."""

    def __init__(self, command):
        self.process = subprocess.Popen(
            command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace"
        )
        self.lines = queue.Queue()
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self):
        for line in self.process.stdout:
            self.lines.put(line.strip())
            log(line.rstrip())
        self.lines.put(None)

    def expect(self, word, seconds):
        while True:
            line = self.lines.get(timeout=seconds)
            if line is None:
                raise SystemExit(f"the container ended before it said {word}")
            if line.startswith(word + " "):
                return line.split(maxsplit=1)[1]

    def order(self, text):
        self.process.stdin.write(text + "\n")
        self.process.stdin.flush()


def state_text(root):
    folder = root / "state/wireplumber"
    return {path.name: path.read_text(errors="replace") for path in sorted(folder.glob("*")) if path.is_file()}


def holds(texts, level):
    return any(
        abs(float(number) - level) <= level * 0.003
        for text in texts.values()
        for number in re.findall(r"\d+\.\d+", text)
    )


def live_time(began, level, found, stop):
    """When WirePlumber's own file, as programs read it, has the new volume."""
    seen = None
    folder = CUT / "state/wireplumber"
    while not stop.is_set():
        now = [(entry.name, entry.inode(), entry.stat().st_mtime_ns) for entry in os.scandir(folder)]
        if now != seen:
            seen = now
            try:
                if holds(state_text(CUT), level):
                    found.append(time.time() - began)
                    return
            except FileNotFoundError:
                seen = None
        time.sleep(0.005)


def take_copies(began):
    taken = []
    for at in TIMES:
        time.sleep(max(0, began + at - time.time()))
        copy = COPIES / f"{at:05.2f}.img"
        start = time.time() - began
        run("cp", "--sparse=always", "--reflink=never", str(IMAGE), str(copy))
        taken.append((copy, start, time.time() - began))
    return taken


def look(copy, checks):
    """The answers of `checks` on one copy, as the next boot would read it."""
    mounted = subprocess.run(["mount", "-o", OPTIONS, str(copy), str(LOOK)], text=True, capture_output=True)
    if mounted.returncode:
        return {name: "unreadable: " + mounted.stderr.strip() for name in checks}
    try:
        return {name: check(LOOK) for name, check in checks.items()}
    finally:
        run("umount", str(LOOK))


def survived(answers, name):
    """The end of the first copy from which on every copy has `name`."""
    time_of = None
    for (_, _, end), answer in answers:
        if answer[name] == "new":
            time_of = end if time_of is None else time_of
        else:
            time_of = None
    return time_of


def control_check(name, contents):
    def check(root):
        path = root / name
        return "new" if path.exists() and path.read_bytes() == contents else "missing"

    return check


def write_control(name):
    contents = os.urandom(8192)
    (CUT / name).write_bytes(contents)
    return contents


def inspect(taken, checks):
    answers = [(copy, look(copy[0], checks)) for copy in taken]
    for copy, _, _ in taken:
        copy.unlink()
    return answers


def shown(answers, name):
    """The answers in order of time, equal neighbours joined."""
    spans = []
    for (_, start, end), answer in answers:
        if spans and spans[-1][0] == answer[name]:
            spans[-1][2] = end
        else:
            spans.append([answer[name], start, end])
    return ", ".join(f"{state} {start:.2f}-{end:.2f}" for state, start, end in spans)


for folder in (CUT, LOOK, COPIES):
    folder.mkdir(parents=True, exist_ok=True)
size = {"ext4": 64, "btrfs": 256}[KIND]
run("dd", "if=/dev/zero", f"of={IMAGE}", "bs=1M", f"count={size}")
if KIND == "ext4":
    run("mkfs.ext4", "-q", "-E", "lazy_itable_init=0,lazy_journal_init=0", str(IMAGE))
else:
    run("mkfs.btrfs", "-q", str(IMAGE))
run("mount", "-o", OPTIONS, str(IMAGE), str(CUT))
title = f"Linux {DISTRO} {KIND} {HALF}"
log(f"{title}: kernel {os.uname().release}")
log(next(line for line in open("/proc/mounts") if f" {CUT} " in line).strip())
for name in ("dirty_writeback_centisecs", "dirty_expire_centisecs", "dirty_background_ratio", "laptop_mode"):
    log(f"vm.{name} = {Path('/proc/sys/vm', name).read_text().strip()}")

container = Container(
    [
        "docker", "run", "-i", "--rm", "--privileged", "-e", "GITHUB_ACTIONS",
        "-v", f"{CUT}:/cut", "-v", f"{Path.cwd()}:/w", "-v", f"{WORK}:/work", "-w", "/w",
        "-e", f"TEST={power_loss.TEST}", DISTRO, "bash", "scripts/stranger/power_loss_in_container.sh",
    ],
)
container.expect("READY", 600)
container.order("raise 0.66")
container.expect("RAISED", 30)
time.sleep(12)
if HALF == "busy":
    for _ in range(os.cpu_count()):
        subprocess.Popen(["nice", "-n", "10", "sh", "-c", "while :; do :; done"])
    subprocess.Popen(["sh", "-c", "while :; do dd if=/dev/zero of=/var/busy.bin bs=1M count=1024 2> /dev/null; done"])
    time.sleep(3)
for name, text in state_text(CUT).items():
    log(f"state file {name}:\n{text}")

log("the control alone: one file written without fsync, no volume write")
began = time.time()
contents = write_control("control-0")
answers = inspect(take_copies(began), {"control": control_check("control-0", contents)})
log(f"control alone: {shown(answers, 'control')}")
controls = [survived(answers, "control")]

rows = []
level = power_loss.FIRST_LEVEL**3
for n in range(1, WRITES + 1):
    # The volume it had before is old and long on the disk, as before an update.
    position = 0.74 + 0.02 * n
    container.order(f"raise {position:.2f}")
    container.expect("RAISED", 30)
    old = position**3
    time.sleep(4)
    if not holds(state_text(CUT), old):
        log(f"the raised level {old:.4f} is not in the state file after 4 s")
    run("sync", "-f", str(CUT))
    time.sleep(power_loss.pause(1, 8))
    container.order("lower")
    began = float(container.expect("WROTE", 60))
    order = f"lowered {n}"
    power_loss.save_settings(CUT / "config/AudioSync/settings.json", order)
    saved = time.time() - began
    contents = write_control(f"control-{n}")
    found, stop = [], threading.Event()
    watcher = threading.Thread(target=live_time, args=(began, level, found, stop))
    watcher.start()
    taken = take_copies(began)
    stop.set()
    watcher.join()

    def volume(root):
        texts = state_text(root)
        if holds(texts, level):
            return "new"
        if holds(texts, old):
            return "old"
        return "neither (" + " ".join(f"{name}:{len(text)}" for name, text in texts.items()) + ")"

    def settings(root):
        path = root / "config/AudioSync/settings.json"
        if not path.exists():
            return "missing"
        return "new" if f'"order":"{order}"' in path.read_text() else "old"

    answers = inspect(
        taken,
        {"volume": volume, "settings": settings, "control": control_check(f"control-{n}", contents)},
    )
    row = {
        "n": n,
        "from": round(position, 2),
        "settings_call_s": saved,
        "live_s": found[0] if found else None,
        "settings_s": survived(answers, "settings"),
        "volume_s": survived(answers, "volume"),
        "control_s": survived(answers, "control"),
    }
    danger = [
        end - start
        for (_, start, end), answer in answers
        if answer["settings"] == "new" and answer["volume"] != "new"
    ]
    row["copies_in_danger"] = len(danger)
    rows.append(row)
    controls.append(row["control_s"])
    log(f"WRITE {row}")
    for name in ("volume", "settings", "control"):
        log(f"  {name}: {shown(answers, name)}")
container.process.stdin.close()

with open(WORK / "writes.csv", "w", newline="", encoding="utf-8") as file:
    table = csv.DictWriter(file, rows[0].keys())
    table.writeheader()
    table.writerows(rows)
for name, key in (
    ("the state file has the new volume", "live_s"),
    ("the settings survive a power cut", "settings_s"),
    ("the new volume survives a power cut", "volume_s"),
):
    power_loss.summary(log, title, name, [row[key] for row in rows])
power_loss.summary(log, title, "a file without fsync survives", controls)
gaps = [
    max(0.0, row["volume_s"] - row["settings_s"])
    for row in rows
    if row["volume_s"] is not None and row["settings_s"] is not None
]
power_loss.summary(log, title, "settings on the disk, volume not yet", gaps)
