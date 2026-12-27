"""How the computer's sound comes back after two unplugs in a row have left it on
AudioSync's silent output, and where it lands with AudioSync open that never
played: with this version and with v0.9.4, on a PipeWire and WirePlumber of its
own per row."""
import json
import os
import re
import signal
import subprocess
import sys
import tempfile
import time
import urllib.request

SILENT = "audiosync-silent"
# The speakers rank first, so they are the default with none picked; the other
# two rank the same.
OUTPUTS = {
    "speakers": (0.84, "priority.session=1010 device.form-factor=speaker"),
    "desk": (0.40, "priority.session=1000"),
    "headset": (0.60, "priority.session=1000 device.form-factor=headset"),
}
TIMES = 3
PORT = 48123
WAYS = {
    "start-stop": "a Start in AudioSync, then a Stop",
    "pick": "the output that is left picked in the system's settings",
    "quit": "AudioSync quit",
    "nothing": "nothing done for 60 s",
}
IDLE = "never started"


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
            if props(source).get("media.class") == "Stream/Output/Audio" and props(sink).get("media.class") == "Audio/Sink":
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
        "silent output exists": SILENT in sinks,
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


def back(player, seconds):
    """Whether the player is on a real output that is the default, within `seconds`,
    where it is then and 5 s later."""
    start = time.monotonic()

    def heard():
        seen = view(player)
        return seen["own sound in"] == [seen["default"]] and seen["default"] in seen["real outputs"]

    came = until(heard, seconds)
    took = round(time.monotonic() - start, 1)
    found, _ = settled(player)
    time.sleep(5)
    return {"comes back": came, "after s": took if came else None, "then": found, "5 s later": view(player)}


class Remote:
    """AudioSync's web remote: a speaker switched there takes the window's own way."""

    def __init__(self, log):
        self.at = f"http://127.0.0.1:{PORT}"
        self.cookie = None
        code = re.findall(r"remote: pairing code (\d{6}) ", open(log, errors="replace").read())[-1]
        self.send("/api/pair", {"code": code})

    def send(self, path, body=None):
        headers = {"Origin": self.at, "Content-Type": "application/json"}
        if self.cookie:
            headers["Cookie"] = self.cookie
        data = None if body is None else json.dumps(body).encode()
        with urllib.request.urlopen(urllib.request.Request(self.at + path, data, headers), timeout=10) as answer:
            if answer.headers.get("Set-Cookie"):
                self.cookie = answer.headers["Set-Cookie"].split(";")[0]
            return json.loads(answer.read() or b"{}")

    def switch(self, name, on):
        speaker = next(s for s in self.send("/api/state")["speakers"] if s["name"] == name)
        self.send("/api/speakers/" + urllib.request.quote(speaker["id"], safe=""), {"on": on})


def take_way(way, said, player, app, state):
    left = view(player)["real outputs"][0]
    if way == "start-stop":
        log = next(os.path.join(f, n) for f, _, names in os.walk(state) for n in names if n.endswith("debug.log"))
        remote = Remote(log)
        remote.switch(left, True)
        if not until(lambda: left in graph()[2].get(app.pid, ()), 20):
            said["unmet"].append(f"the Start never played to {left}")
        time.sleep(4)
        said["views"]["started"] = view(player)
        remote.switch(left, False)
    elif way == "pick":
        run("pactl", "set-default-sink", left)
    elif way == "quit":
        app.send_signal(signal.SIGTERM)
    said["end"] = back(player, 60 if way == "nothing" else 12)
    if way == "quit":
        said["app ended with"] = app.wait(20)
    elif app.poll() is not None:
        said["crash"] = f"AudioSync ended with {app.returncode}"


def row(version, way, picked, second, out):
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
        os.mkdir(f"{work}/DATA_HOME/audiosync")
        with open(f"{work}/DATA_HOME/audiosync/settings.json", "w") as f:
            kept_settings = {"version": 3, "remote": {"on": True, "port": PORT}}
            if way != IDLE:
                kept_settings["outputs"] = {"speakers": {"enabled": True, "volume": 70, "delay_ms": 0}}
                kept_settings["auto_connect"] = ["lc:speakers"]
            json.dump(kept_settings, f)
        app = start(os.environ["AS_BIN_" + version.replace(".", "_")], to=open(out + ".app.txt", "w"))
        if way == IDLE:
            time.sleep(10)
            opened = said["views"]["open"] = view(player)
            if (opened["default"], opened["configured"]) != (at_first["default"], at_first["configured"]):
                said["unmet"].append(f"the default with AudioSync open: {opened['default']}")
            if app.pid in graph()[2]:
                said["unmet"].append("AudioSync plays without a Start")
        else:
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
            if app.poll() is not None:
                said["crash"] = f"AudioSync ended with {app.returncode} after the {step} unplug"
                break
            gone = found["default"]
            if gone == SILENT:
                break
        if way == IDLE:
            said["end"] = {
                "comes back": found["own sound in"] == [found["default"]] and found["default"] in found["real outputs"],
                "after s": took, "then": said["views"][f"{step} settled"], "5 s later": found,
            }
        elif step != "2nd" or found["default"] != SILENT or len(found["real outputs"]) != 1:
            said["unmet"].append(f"not on the silent output with one real one left: {found}")
        elif not said["crash"]:
            take_way(way, said, player, app, f"{work}/STATE_HOME")
    finally:
        for process in reversed(started):
            if process.poll() is not None:
                continue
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


def ends(said):
    """Where a row ends, without the seconds."""
    end = said["end"]
    return {k: end["5 s later"][k] for k in ("default", "volume", "own sound in", "silent output exists")} | {
        "comes back": end["comes back"]
    }


def tell(said):
    end = said["end"]
    seen = end["5 s later"]
    came = f"comes back after {end['after s']} s" if end["comes back"] else "DOES NOT COME BACK"
    there = "there" if seen["silent output exists"] else "gone"
    return f"{came}; own sound in {seen['own sound in']}, volume {seen['volume']}, silent output {there}"


def main(out):
    red, rows = [], {}
    cases = [(way, True, second) for way in WAYS for second in ("desk", "headset")]
    cases += [(IDLE, picked, second) for picked in (True, False) for second in ("desk", "headset")]
    for way, picked, second in cases:
        for times in range(1, TIMES + 1):
            for version in ("ours", "v0.9.4"):
                pick = "picked" if picked else "never"
                name = f"{way}, {pick}, {second} 2nd, {version}, #{times}"
                base = f"{out}/{way.replace(' ', '-')}_{pick}_{second}_{version}_{times}"
                done = subprocess.run(
                    ["dbus-run-session", "--", sys.executable, __file__, "row", version, way, pick, second, base],
                    capture_output=True, text=True, timeout=300)
                try:
                    said = json.loads(open(base + ".json").read())
                except OSError:
                    red.append(f"{name}: the row broke: {done.stderr[-600:]}")
                    continue
                print(f"\nROW {name}: session manager's state before {said['state before']}")
                for when, seen in said["views"].items():
                    print(f"  {when:14} " + "; ".join(f"{k} {v}" for k, v in seen.items()))
                broken = [f"premise: {u}" for u in said["unmet"]] + ([said["crash"]] if said["crash"] else [])
                if said["state before"]:
                    broken.append(f"the session manager remembered {said['state before']}")
                if "end" not in said:
                    broken.append("no end was reached")
                red += [f"{name}: {b}" for b in broken]
                if not broken:
                    rows[way, pick, second, version, times] = said
                    print(f"  END {tell(said)}; at first {said['end']['then']}")
                sys.stdout.flush()
    parts = []
    print()
    for way, picked, second in cases:
        pick = "picked" if picked else "never"
        both = {}
        for version in ("ours", "v0.9.4"):
            found = [rows[k] for k in rows if k[:4] == (way, pick, second, version)]
            both[version] = found
            came = sum(said["end"]["comes back"] for said in found)
            print(f"COUNT {WAYS.get(way, IDLE)} | {pick}, {second} 2nd | {version}: comes back in {came} of {len(found)}")
            for said in found:
                print(f"    {tell(said)}")
        for a in both["ours"]:
            for b in both["v0.9.4"]:
                line = f"PARTS {way}, {pick}, {second} 2nd: ours {ends(a)} | v0.9.4 {ends(b)}"
                if ends(a) != ends(b) and line not in parts:
                    parts.append(line)
    print("\n" + ("\n".join(parts) if parts else "no row parts between ours and v0.9.4"))
    print("\n".join("RED " + r for r in red) if red else "every row ran from the state it names")
    return not red


if __name__ == "__main__":
    if sys.argv[1] == "row":
        said = row(sys.argv[2], sys.argv[3], sys.argv[4] == "picked", sys.argv[5], sys.argv[6])
        json.dump(said, open(sys.argv[6] + ".json", "w"), indent=1)
    else:
        sys.exit(not main(sys.argv[2]))
