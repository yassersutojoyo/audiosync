"""Where the computer's sound lands when the only speaker that is on is
unplugged, and then the output it landed on: without AudioSync, with this
version and with v0.9.4, on a PipeWire and WirePlumber of its own per row."""
import json
import os
import signal
import subprocess
import sys
import tempfile
import time

SILENT = "audiosync-silent"
# The speakers rank first, so they are the default with none picked; the other
# two rank the same.
OUTPUTS = {
    "speakers": (0.84, "priority.session=1010 device.form-factor=speaker"),
    "desk": (0.40, "priority.session=1000"),
    "headset": (0.60, "priority.session=1000 device.form-factor=headset"),
}
TIMES = 3


def run(*command):
    return subprocess.run(command, capture_output=True, text=True, timeout=20).stdout


def props(thing):
    return (thing.get("info") or {}).get("props") or {}


def graph():
    """The sinks by name, the default ones, and who plays into what."""
    for _ in range(20):
        try:
            things = {t["id"]: t for t in json.loads(run("pw-dump")) if "id" in t}
            break
        except ValueError:
            time.sleep(0.1)
    sinks, defaults, plays = {}, {}, {}
    for t in things.values():
        if props(t).get("media.class") == "Audio/Sink":
            sinks[props(t)["node.name"]] = t
        for entry in t.get("metadata") or []:
            if entry["subject"] == 0 and isinstance(entry["value"], dict):
                defaults[entry["key"]] = entry["value"].get("name")
    for t in things.values():
        if t["type"].endswith(":Link"):
            source = things.get(t["info"]["output-node-id"], {})
            sink = things.get(t["info"]["input-node-id"], {})
            if props(source).get("media.class") == "Stream/Output/Audio":
                client = things.get(props(source).get("client.id"), {})
                pid = props(client).get("pipewire.sec.pid")
                plays.setdefault(pid, set()).add(props(sink).get("node.name"))
    return sinks, defaults, plays


def volume(sink):
    said = (sink["info"].get("params") or {}).get("Props") or [{}]
    levels = said[0].get("channelVolumes") or [float("nan")]
    muted = " muted" if said[0].get("mute") else ""
    return f"{max(levels) ** (1 / 3):.2f}{muted}"


def view(player):
    sinks, defaults, plays = graph()
    default = defaults.get("default.audio.sink")
    return {
        "default": default,
        "configured": defaults.get("default.configured.audio.sink"),
        "volume": volume(sinks[default]) if default in sinks else None,
        "own sound in": sorted(map(str, plays.get(player.pid, ()))),
        "real outputs": sorted(set(sinks) - {SILENT}),
    }


def until(true, seconds):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if true():
            return True
        time.sleep(0.1)
    return False


def settled(player):
    """What stays the same for 1.5 s, and after how long it came."""
    start = same = time.monotonic()
    last = view(player)
    while time.monotonic() - same < 1.5 and time.monotonic() - start < 12:
        time.sleep(0.1)
        now = view(player)
        if now != last:
            last, same = now, time.monotonic()
    return last, round(same - start, 1)


def row(version, picked, second, out):
    work = tempfile.mkdtemp(prefix="row-")
    for name in ("RUNTIME_DIR", "STATE_HOME", "CONFIG_HOME", "DATA_HOME", "CACHE_HOME"):
        os.environ["XDG_" + name] = f"{work}/{name}"
        os.mkdir(f"{work}/{name}", 0o700)
    os.environ["HOME"] = work
    said = {"unmet": [], "views": {}, "crash": None}
    kept = lambda: sorted(os.listdir(f"{work}/STATE_HOME"))
    said["state before"] = kept()
    log = open(out + ".daemons.txt", "w")
    started = []

    def start(*command, wait=0.0, to=log):
        started.append(subprocess.Popen(command, stdout=to, stderr=to))
        time.sleep(wait)
        return started[-1]

    try:
        start("pipewire", wait=1)
        start("wireplumber", wait=2)
        start("pipewire-pulse", wait=1)
        third = "headset" if second == "desk" else "desk"
        for name in ("speakers", second, third):
            level, extra = OUTPUTS[name]
            run("pw-cli", "create-node", "adapter",
                f"{{ factory.name=support.null-audio-sink node.name={name} node.description={name} "
                f"media.class=Audio/Sink device.bus=usb {extra} object.linger=true audio.position=[FL FR] }}")
            if not until(lambda: name in graph()[0], 5):
                said["unmet"].append(f"{name} was never plugged in")
                return said
            time.sleep(0.5)
            run("wpctl", "set-volume", str(graph()[0][name]["id"]), str(level))
        time.sleep(1)
        if picked:
            run("wpctl", "set-default", str(graph()[0]["speakers"]["id"]))
        player = start("pw-play", "--latency", "1024", os.environ["AS_SOUND"], wait=2)
        at_first = said["views"]["before"] = view(player)
        if at_first["default"] != "speakers" or at_first["own sound in"] != ["speakers"]:
            said["unmet"].append("the speakers aren't the default at first")
        if at_first["configured"] != ("speakers" if picked else None):
            said["unmet"].append(f"configured at first: {at_first['configured']}")
        app = None
        if version != "none":
            os.mkdir(f"{work}/DATA_HOME/audiosync")
            with open(f"{work}/DATA_HOME/audiosync/settings.json", "w") as f:
                speaker = {"enabled": True, "volume": 70, "delay_ms": 0}
                json.dump({"version": 3, "outputs": {"speakers": speaker}, "auto_connect": ["lc:speakers"]}, f)
            app = start(os.environ["AS_BIN_" + version.replace(".", "_")], to=open(out + ".app.txt", "w"))
            if not until(lambda: "speakers" in graph()[2].get(app.pid, ()), 40):
                said["unmet"].append("AudioSync never played to the speakers")
            time.sleep(4)
            streaming = said["views"]["streaming"] = view(player)
            if streaming["default"] != SILENT:
                said["unmet"].append(f"the default while it streams: {streaming['default']}")
        gone = "speakers"
        for step in ("1st", "2nd"):
            sinks = graph()[0]
            if gone not in sinks:
                said["unmet"].append(f"{step}: there is no {gone} to unplug")
                break
            run("pw-cli", "destroy", str(sinks[gone]["id"]))
            if not until(lambda: gone not in graph()[0], 5):
                said["unmet"].append(f"{gone} was never unplugged")
            found, took = settled(player)
            said["views"][f"{step} settled"] = found
            said[f"{step} settled after s"] = took
            time.sleep(5)
            said["views"][f"{step} 5 s later"] = found = view(player)
            if app and app.poll() is not None:
                said["crash"] = f"AudioSync ended with {app.returncode} after the {step} unplug"
                break
            gone = found["default"]
            if gone == SILENT:
                break
    finally:
        for process in reversed(started):
            process.send_signal(signal.SIGTERM)
            try:
                process.wait(5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
        said["state after"] = kept()
        for folder, _, names in os.walk(f"{work}/STATE_HOME"):
            for name in names:
                if name.endswith("debug.log"):
                    text = open(os.path.join(folder, name), errors="replace").read()
                    open(out + ".debug.log", "w").write(text)
                    if "panicked" in text:
                        said["crash"] = "a panic in the debug log"
    return said


def landed(said):
    """What is compared: every view after an unplug."""
    return {k: v for k, v in said["views"].items() if k[0] in "12"}


def main(out):
    red, rows = [], {}
    for times in range(1, TIMES + 1):
        for picked in (True, False):
            for second in ("desk", "headset"):
                for version in ("none", "ours", "v0.9.4"):
                    pick = "picked" if picked else "never"
                    name = f"{pick}, {second} 2nd, {version}, #{times}"
                    base = f"{out}/{pick}_{second}_{version}_{times}"
                    done = subprocess.run(
                        ["dbus-run-session", "--", sys.executable, __file__, "row", version, pick, second, base],
                        capture_output=True, text=True, timeout=240)
                    try:
                        said = json.loads(open(base + ".json").read())
                    except OSError:
                        red.append(f"{name}: the row broke: {done.stderr[-600:]}")
                        continue
                    rows[pick, second, version, times] = said
                    print(f"\nROW {name}: session manager's state before {said['state before']}, after {said['state after']}")
                    for when, seen in said["views"].items():
                        took = said.get(f"{when} after s")
                        print(f"  {when:14} " + "; ".join(f"{k} {v}" for k, v in seen.items())
                              + (f"; after {took} s" if took is not None else ""))
                        if when[0] in "12" and seen["default"] == SILENT and seen["real outputs"]:
                            red.append(f"{name}: {when}: on the silent output while {seen['real outputs']} are there")
                    red += [f"{name}: premise: {u}" for u in said["unmet"]]
                    red += [f"{name}: {said['crash']}"] if said["crash"] else []
                    if said["state before"]:
                        red.append(f"{name}: the session manager remembered {said['state before']}")
                    sys.stdout.flush()
    for (pick, second, version, times), said in rows.items():
        if version == "ours":
            against = "v0.9.4" if pick == "picked" else "none"
            other = rows.get((pick, second, against, times))
            for when in sorted(set(landed(said)) | set(landed(other or {"views": {}}))):
                a = said["views"].get(when)
                b = other and other["views"].get(when)
                if a != b:
                    red.append(f"{pick}, {second} 2nd, #{times}, {when}: ours {a} | {against} {b}")
    print("\n" + "\n".join("RED " + r for r in red) if red else "\nall rows as decided")
    return not red


if __name__ == "__main__":
    if sys.argv[1] == "row":
        said = row(sys.argv[2], sys.argv[3] == "picked", sys.argv[4], sys.argv[5])
        json.dump(said, open(sys.argv[5] + ".json", "w"), indent=1)
    else:
        sys.exit(not main(sys.argv[2]))
