"""Runner-only, as administrator: which volume a power cut would leave on Windows.

After each volume write it notes when the endpoint's value in the registry
changes, then reads the sectors of the SOFTWARE hive and its two logs straight
from the disk, below the file system, until they hold the new value. Nothing
is flushed: no RegFlushKey, no shadow copy, no service stopped.

The first write is AudioSync's own (the first one of its timing test); the
others call SetMasterVolumeLevel, as its driver does, each to a level of its
own, so an older record of the volume is never taken for the new one.

A control file written without a flush beside each volume write shows that
reading forces nothing out: the first reads must lack its contents.

    python scripts/stranger/power_loss_windows.py <test exe> <idle|busy> <folder>
"""

import csv
import ctypes
import mmap
import os
import platform
import struct
import subprocess
import sys
import threading
import time
import uuid
import winreg
from ctypes import wintypes
from pathlib import Path

import power_loss

TESTS, HALF, WORK = Path(sys.argv[1]).resolve(), sys.argv[2], Path(sys.argv[3]).resolve()
CONFIG = Path(os.environ["SystemRoot"], "System32", "config")
HIVE, LOGS = CONFIG / "SOFTWARE", [CONFIG / "SOFTWARE.LOG1", CONFIG / "SOFTWARE.LOG2"]
RENDER = r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render"
CONTROL = Path(os.environ["SystemDrive"] + "\\", "power-loss-control.bin")
WRITES = 12
LONGEST = 200.0

kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
kernel32.CreateFileW.restype = wintypes.HANDLE
kernel32.CreateFileW.argtypes = [
    wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, wintypes.LPVOID, wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE,
]
kernel32.DeviceIoControl.argtypes = [
    wintypes.HANDLE, wintypes.DWORD, wintypes.LPVOID, wintypes.DWORD, wintypes.LPVOID, wintypes.DWORD,
    ctypes.POINTER(wintypes.DWORD), wintypes.LPVOID,
]
kernel32.ReadFile.argtypes = [
    wintypes.HANDLE, wintypes.LPVOID, wintypes.DWORD, ctypes.POINTER(wintypes.DWORD), wintypes.LPVOID,
]
kernel32.SetFilePointerEx.argtypes = [wintypes.HANDLE, ctypes.c_longlong, wintypes.LPVOID, wintypes.DWORD]
kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
kernel32.GetCurrentProcess.restype = wintypes.HANDLE
kernel32.SetPriorityClass.argtypes = [wintypes.HANDLE, wintypes.DWORD]
INVALID = wintypes.HANDLE(-1).value
READ_ATTRIBUTES, GENERIC_READ = 0x80, 0x80000000
GET_RETRIEVAL_POINTERS, GET_VOLUME_DISK_EXTENTS = 0x00090073, 0x00560000
NO_BUFFERING, HIGH_PRIORITY = 0x20000000, 0x80
CHUNK = 4 << 20

WORK.mkdir(parents=True, exist_ok=True)
result = open(WORK / "result.txt", "a", encoding="utf-8", buffering=1)


def log(text):
    line = f"{time.strftime('%H:%M:%S')} {text}"
    print(line, flush=True)
    result.write(line + "\n")


def opened(path, access, flags=0):
    handle = kernel32.CreateFileW(str(path), access, 7, None, 3, flags, None)
    if handle == INVALID:
        raise ctypes.WinError(ctypes.get_last_error(), str(path))
    return handle


def control_code(handle, code, given, room):
    out = ctypes.create_string_buffer(room)
    used = wintypes.DWORD()
    if not kernel32.DeviceIoControl(handle, code, given, len(given or b""), out, room, ctypes.byref(used), None):
        raise ctypes.WinError(ctypes.get_last_error())
    return out.raw[: used.value]


class Disk:
    """The disk under the system volume, read by sector."""

    def __init__(self):
        drive = os.environ["SystemDrive"]
        volume = opened("\\\\.\\" + drive, 0)
        extents = control_code(volume, GET_VOLUME_DISK_EXTENTS, None, 1024)
        kernel32.CloseHandle(volume)
        count, disk, self.start = struct.unpack_from("<I4xI4xq", extents)
        numbers = [wintypes.DWORD() for _ in range(4)]
        kernel32.GetDiskFreeSpaceW(drive + "\\", *(ctypes.byref(number) for number in numbers))
        self.cluster = numbers[0].value * numbers[1].value
        self.handle = opened(f"\\\\.\\PhysicalDrive{disk}", GENERIC_READ, NO_BUFFERING)
        self.page = mmap.mmap(-1, CHUNK)
        self.address = ctypes.addressof(ctypes.c_char.from_buffer(self.page))
        log(f"disk {disk}, volume at {self.start}, {count} extent, cluster {self.cluster}")

    def runs(self, path):
        """Where the file's clusters lie: (first cluster on the volume, clusters)."""
        handle = opened(path, READ_ATTRIBUTES)
        try:
            out = control_code(handle, GET_RETRIEVAL_POINTERS, struct.pack("<q", 0), 1 << 20)
        finally:
            kernel32.CloseHandle(handle)
        count, at = struct.unpack_from("<I4xq", out)
        runs = []
        for n in range(count):
            end, cluster = struct.unpack_from("<qq", out, 16 + 16 * n)
            if cluster >= 0:
                runs.append((cluster, end - at))
            at = end
        return runs

    def read(self, path):
        contents = bytearray()
        for cluster, clusters in self.runs(path):
            offset, left = self.start + cluster * self.cluster, clusters * self.cluster
            while left:
                size = min(left, CHUNK)
                done = wintypes.DWORD()
                if not kernel32.SetFilePointerEx(self.handle, offset, None, 0) or not kernel32.ReadFile(
                    self.handle, self.address, size, ctypes.byref(done), None
                ):
                    raise ctypes.WinError(ctypes.get_last_error())
                contents += self.page[: done.value]
                offset, left = offset + done.value, left - done.value
        return contents


def values(path):
    """Every value under a key of HKLM, by name; the binary ones as bytes."""
    found = {}
    with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, path, 0, winreg.KEY_READ | winreg.KEY_WOW64_64KEY) as key:
        keys, count, _ = winreg.QueryInfoKey(key)
        for n in range(count):
            name, value, _ = winreg.EnumValue(key, n)
            found[name] = value if isinstance(value, bytes) else str(value)
        for n in range(keys):
            name = winreg.EnumKey(key, n)
            for below, value in values(path + "\\" + name).items():
                found[name + "\\" + below] = value
    return found


class Volume:
    """The default output's IAudioEndpointVolume (Core Audio, Microsoft Learn)."""

    def __init__(self):
        ole32 = ctypes.WinDLL("ole32")
        ole32.CoInitializeEx(None, 0)
        enumerator = ctypes.c_void_p()
        self._check(
            ole32.CoCreateInstance(
                self._guid("BCDE0395-E52F-467C-8E3D-C4579291692E"), None, 23,
                self._guid("A95664D2-9614-4F35-A746-DE8DB63617E6"), ctypes.byref(enumerator),
            )
        )
        device = ctypes.c_void_p()
        self._call(enumerator, 4, (ctypes.c_int, ctypes.c_int, ctypes.c_void_p), 0, 0, ctypes.byref(device))
        name = ctypes.c_wchar_p()
        self._call(device, 5, (ctypes.c_void_p,), ctypes.byref(name))
        self.id = name.value
        self.face = ctypes.c_void_p()
        self._call(
            device, 3, (ctypes.c_char_p, ctypes.c_uint32, ctypes.c_void_p, ctypes.c_void_p),
            self._guid("5CDF2C82-841E-4546-9722-0CF74078229A"), 23, None, ctypes.byref(self.face),
        )

    @staticmethod
    def _guid(text):
        return uuid.UUID(text).bytes_le

    @staticmethod
    def _check(code):
        if code < 0:
            raise OSError(f"0x{code & 0xFFFFFFFF:08X}")

    def _call(self, face, slot, types, *arguments):
        table = ctypes.cast(face, ctypes.POINTER(ctypes.POINTER(ctypes.c_void_p))).contents
        method = ctypes.WINFUNCTYPE(ctypes.c_long, ctypes.c_void_p, *types)(table[slot])
        self._check(method(face, *arguments))

    def set_db(self, db):
        self._call(self.face, 6, (ctypes.c_float, ctypes.c_void_p), db, None)

    def db(self):
        db = ctypes.c_float()
        self._call(self.face, 8, (ctypes.c_void_p,), ctypes.byref(db))
        return db.value


def by_audiosync():
    """One write by AudioSync's own driver; its start in Unix seconds."""
    test = subprocess.Popen(
        [str(TESTS), power_loss.TEST, "--ignored", "--nocapture", "--test-threads=1"],
        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace",
    )
    for line in test.stdout:
        now = time.time()
        log(line.rstrip())
        if "OUTPUT " in line:
            threading.Timer(2, test.kill).start()
            return now
    raise SystemExit("AudioSync's test ended before its first write")


def readable(value):
    return value[:40].hex(" ") if isinstance(value, bytes) else value[:80]


class Registry(threading.Thread):
    """Notes each change of the endpoint's values from `began` on."""

    def __init__(self, path):
        super().__init__(daemon=True)
        self.path = path
        self.before = values(path)
        self.changes = []
        self.done = threading.Event()
        self.start()

    def run(self):
        seen = self.before
        while not self.done.is_set():
            now = values(self.path)
            at = time.time()
            for name in now:
                if now[name] != seen.get(name):
                    self.changes.append((at, name, now[name]))
            seen = now
            time.sleep(0.002)


kernel32.SetPriorityClass(kernel32.GetCurrentProcess(), HIGH_PRIORITY)
title = f"Windows {platform.version()} {HALF}"
log(title)
disk = Disk()
control_file = open(CONTROL, "w+b", buffering=0)
control_file.write(os.urandom(65536))
os.fsync(control_file.fileno())
for path in (HIVE, *LOGS, CONTROL):
    start = time.perf_counter()
    contents = disk.read(path)
    log(f"{path.name}: {len(contents)} bytes in {len(disk.runs(path))} runs, read in {time.perf_counter() - start:.2f} s, starts {bytes(contents[:4])}")
with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"SYSTEM\CurrentControlSet\Control\Session Manager\Configuration Manager") as key:
    for n in range(winreg.QueryInfoKey(key)[1]):
        log(f"Configuration Manager: {winreg.EnumValue(key, n)[:2]}")

volume = Volume()
log(f"output {volume.id} at {volume.db():.2f} dB")
endpoint = RENDER + "\\" + volume.id.rsplit(".", 1)[1]
before = values(endpoint)
for name, value in before.items():
    if len(value) <= 40:
        log(f"value {name} = {readable(value)}")
volume.set_db(-3.21)
time.sleep(10)
log(f"changed by the first write: {[name for name, value in values(endpoint).items() if value != before.get(name)]}")
if HALF == "busy":
    noises = [subprocess.Popen([sys.executable, "-c", "while True: pass"]) for _ in range(os.cpu_count())]
    noise = (
        "import os\nwhile True:\n    with open(r'%s', 'wb') as f:\n"
        "        for _ in range(512): f.write(bytes(1 << 20))" % (WORK.parent / "busy.bin")
    )
    noises.append(subprocess.Popen([sys.executable, "-c", noise]))
    time.sleep(3)

rows = []
for n in range(WRITES + 1):
    time.sleep(power_loss.pause(0, 30))
    logs_before = [disk.read(path) for path in LOGS]
    hive_before = disk.read(HIVE)
    registry = Registry(endpoint)
    if n == 0:
        began, order = by_audiosync(), "AudioSync to half way"
    else:
        db = -20.0 - 1.137 * n if n % 2 == 0 else -4.0 - 0.713 * n
        began, order = time.time(), f"SetMasterVolumeLevel {db:.3f} dB"
        volume.set_db(db)
    power_loss.save_settings(WORK / "settings" / "settings.json", order)
    saved = time.time() - began
    control = os.urandom(65536)
    control_file.seek(0)
    control_file.write(control)
    control_time = control_first = log_time = hive_time = None
    scans = []
    next_hive = 0.0
    while time.time() - began < LONGEST:
        start = time.time() - began
        if control_time is None:
            on_disk = disk.read(CONTROL) == control
            control_first = on_disk if control_first is None else control_first
            if on_disk:
                control_time = time.time() - began
        logs = [disk.read(path) for path in LOGS]
        # The last change is the level it settled on.
        settled = {name: value for _, name, value in registry.changes}
        patterns = [value for value in settled.values() if isinstance(value, bytes) and len(value) >= 8]
        fresh = [value for value in patterns if not any(value in old for old in (*logs_before, hive_before))]
        if log_time is None and fresh and any(all(value in log_ for value in fresh) for log_ in logs):
            log_time = time.time() - began
        if hive_time is None and start >= next_hive:
            next_hive = start + 5
            if fresh and all(value in disk.read(HIVE) for value in fresh):
                hive_time = time.time() - began
        scans.append(time.time() - began)
        if (log_time is not None or hive_time is not None) and control_time is not None:
            break
        time.sleep(0.2)
    registry.done.set()
    registry.join()
    reached = [time_ for time_ in (log_time, hive_time) if time_ is not None]
    row = {
        "n": n,
        "order": order,
        "settings_call_s": saved,
        "registry_first_s": registry.changes[0][0] - began if registry.changes else None,
        "registry_last_s": registry.changes[-1][0] - began if registry.changes else None,
        "log_s": log_time,
        "hive_s": hive_time,
        "volume_s": min(reached) if reached else None,
        "control_s": control_time,
        "control_in_first_read": control_first,
        "first_read_ended_s": scans[0],
        "reads": len(scans),
        "patterns": len(patterns),
        "fresh": len(fresh),
    }
    rows.append(row)
    log(f"WRITE {row}")
    for at, name, value in registry.changes[:12]:
        log(f"  {at - began:.3f} s {name} = {readable(value)}")
    if n == 1 and not any(row["registry_first_s"] for row in rows):
        log("the registry did not change after two writes; the audio service is stopped to see whether it stores then")
        whole = values(RENDER)
        subprocess.run(["net", "stop", "Audiosrv", "/y"], check=False)
        time.sleep(3)
        after = values(RENDER)
        log(f"changed by the stop: {[name for name in after if after[name] != whole.get(name)]}")
        break

with open(WORK / "writes.csv", "w", newline="", encoding="utf-8") as file:
    table = csv.DictWriter(file, rows[0].keys())
    table.writeheader()
    table.writerows(rows)
for name, key in (
    ("the registry has the new volume", "registry_last_s"),
    ("the new volume survives a power cut", "volume_s"),
    ("a file without a flush reaches the disk", "control_s"),
):
    power_loss.summary(log, title, name, [row[key] for row in rows])
log(f"reads that already had the control file the first time: {sum(bool(row['control_in_first_read']) for row in rows)} of {len(rows)}")
if HALF == "busy":
    for noise in noises:
        noise.kill()
