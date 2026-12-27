"""Cuts the app delegate's functions for the away-speaker scenes.

cut.py old <v0.9.4's Sources/AudioSync>: prints 0.9.4's functions, which
Tests/away/0.9.4.txt keeps.
cut.py make <Sources/AudioSync> <output>: writes AwayHost.swift once with
today's functions, once with 0.9.4's, and once for each line in FLIPS.
"""
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
OLD = [
    ("AppDelegate+NativeAirPlay.swift", ["playableAirPlay", "endNativePinSessions", "endNativeAttempt",
                                         "syncNativeSpeakers", "turnOffNativeSpeaker"]),
    ("AppDelegate+Engine.swift", ["startEngine", "startFinished", "stopEngine"]),
    ("AppDelegate+Outputs.swift", ["stopIfIdle", "noteSessionSpeaker"]),
    ("AppDelegate+CalibrateAll.swift", ["calibratePlayingIDs"]),
    ("AppDelegate+Windows.swift", ["streamingShown", "setStreaming"]),
    ("ProcessTapCapture.swift", ["configureTap"]),
]
NOW = OLD + [
    ("AppDelegate+NativeAirPlay.swift", ["removeNativeSpeakers", "nativeSwitchedOff"]),
    ("AppDelegate+Outputs.swift", ["followOwnOutput"]),
    ("AppDelegate+CalibrateAll.swift", ["calibratePlayingAirPlay"]),
]
TAP = """
    static func tapMutes(_ silent: Bool) -> Bool {
        let setup = CATapDescription(stereoMixdownOfProcesses: [])
        configureTap(setup%s)
        return setup.muteBehavior == .muted
    }

    func follow() {%s}
"""
# One line of today's functions each; the scenes must not pass with it changed.
FLIPS = [
    ("AwayFlipIdle", "stopIfIdle", "enabledAirPlay: playableAirPlay.union(castSwitchedOn)", "enabledAirPlay: castSwitchedOn"),
    ("AwayFlipTurnOff", "turnOffNativeSpeaker", "        stopIfIdle()\n", ""),
    ("AwayFlipTap", "configureTap", "silent ? .muted : .unmuted", "silent ? .unmuted : .muted"),
    ("AwayFlipStop", "setStreaming", "guard on else", "guard !on else"),
]


def cut(folder, wanted):
    found = {}
    for file, names in wanted:
        source = (Path(folder) / file).read_text(encoding="utf-8")
        for name in names:
            starts = list(re.finditer(rf"^    (?:private |static )*(?:func|var) {name}\b", source, re.M))
            if len(starts) != 1:
                sys.exit(f"{file}: {len(starts)} definitions of {name}, not 1")
            end = source.index("\n    }\n", starts[0].start()) + len("\n    }\n")
            found[name] = source[starts[0].start():end]
    return found


def make(folder, output):
    host = (HERE / "AwayHost.swift").read_text(encoding="utf-8")
    now = cut(folder, NOW)
    versions = [("AwayNow", now)]
    for name, function, line, changed in FLIPS:
        if now[function].count(line) != 1:
            sys.exit(f"{function}: {now[function].count(line)} times {line!r}, not 1")
        versions.append((name, {**now, function: now[function].replace(line, changed)}))
    header, host = host.split("final class AwayHost {", 1)
    parts = ["\n".join(line for line in header.splitlines() if line.startswith("import")) + "\n"]
    bodies = [(name, "\n".join(functions.values()) + TAP % (", silent: silent", " followOwnOutput() "))
              for name, functions in versions]
    bodies.append(("AwayOld", (HERE / "0.9.4.txt").read_text(encoding="utf-8") + TAP % ("", "")))
    for name, body in bodies:
        parts.append(("final class AwayHost {" + host).replace("    // CUT\n", body).replace("AwayHost", name))
    Path(output).write_text("\n".join(parts), encoding="utf-8")


if sys.argv[1] == "old":
    sys.stdout.reconfigure(encoding="utf-8", newline="\n")
    print("\n".join(cut(sys.argv[2], OLD).values()), end="")
else:
    make(sys.argv[2], sys.argv[3])
