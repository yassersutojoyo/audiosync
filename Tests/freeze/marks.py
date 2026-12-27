"""Adds the probe's lines to the app's sources in the current folder: who asked
for a device rescan, how long it read, and when the capture's tap, aggregate
device and device start came and went. Each edit stays on its line, so the line
numbers stay the version's own. Only for a throwaway CI Mac.
"""
from pathlib import Path

CAPTURE = "ProcessTapCapture.swift"
HERE = "_ file: String = #fileID, _ line: Int = #line"
EDITS = [
    ("AppDelegate.swift", "    func devicesChanged() {",
     f"    func devicesChanged({HERE}) {{ StopProbe.mark(\"RESCAN asked by \\(file):\\(line)\\(deviceRescanPending ? \", one waits already\" : \"\")\")"),
    ("AppDelegate.swift", "            self?.reconcileLocal(keepListed: true)\n            self?.pushSources()\n",
     "            StopProbe.mark(\"RESCAN begins\"); self?.reconcileLocal(keepListed: true); StopProbe.mark(\"RESCAN outputs read\")\n"
     "            self?.pushSources(); StopProbe.mark(\"RESCAN ends\")\n"),
    ("AppDelegate+Windows.swift", "inputDevices: [AudioDevices.Device]? = nil) {",
     f"inputDevices: [AudioDevices.Device]? = nil, {HERE}) {{ StopProbe.mark(\"SOURCES asked by \\(file):\\(line)\"); defer {{ StopProbe.mark(\"SOURCES read\") }}"),
    (CAPTURE, "var status = AudioHardwareCreateProcessTap(setup, &tap)", "{0}; StopProbe.mark(\"TAP made\")"),
    (CAPTURE, "status = AudioHardwareCreateAggregateDevice(settings as CFDictionary, &aggregate)",
     "{0}; StopProbe.mark(\"AGGREGATE made\")"),
    (CAPTURE, "            AudioHardwareDestroyAggregateDevice(aggregate)", "{0}; StopProbe.mark(\"AGGREGATE destroyed\")"),
    (CAPTURE, "let status = AudioDeviceStart(device, proc)",
     "StopProbe.mark(\"DEVICE start begins\"); {0}; StopProbe.mark(\"DEVICE start returned \\(status)\")"),
    (CAPTURE, "            AudioDeviceStop(device, proc)", "            StopProbe.mark(\"DEVICE stop begins\"); AudioDeviceStop(device, proc)"),
    (CAPTURE, "            AudioDeviceDestroyIOProcID(device, proc)", "{0}; StopProbe.mark(\"DEVICE stop done\")"),
]

for name, old, new in EDITS:
    path = Path("Sources/AudioSync") / name
    source = path.read_text(encoding="utf-8")
    if source.count(old) != 1:
        raise SystemExit(f"{name}: {source.count(old)} places for: {old}")
    path.write_text(source.replace(old, new.replace("{0}", old)), encoding="utf-8")
