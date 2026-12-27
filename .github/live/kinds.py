"""Tries each way to make the slow output and prints the first the session
manager takes as the default, that reports its delay and records a player."""
import json
import os
import subprocess
import sys
import time

import numpy as np

NAME, NS = "as-bt", 250_000_000


def run(*command):
    done = subprocess.run(command, capture_output=True, text=True, timeout=20)
    return (done.stdout + done.stderr).strip()


def say(*words):
    print("KIND", *words, file=sys.stderr, flush=True)


def default():
    return run("pw-metadata", "0", "default.audio.sink")


def pick(name):
    value = json.dumps({"name": name})
    return run("pw-metadata", "0", "default.configured.audio.sink", value, "Spa:String:JSON")


def takes(name):
    """The ms until `name` is the default, None when it isn't within 5 s."""
    start = time.monotonic()
    while time.monotonic() < start + 5:
        if f'"{name}"' in default():
            return round(1000 * (time.monotonic() - start))
        time.sleep(0.02)
    return None


def numbers(value):
    if isinstance(value, dict):
        value = list(value.values())
    if isinstance(value, list):
        return [n for part in value for n in numbers(part)]
    return [value] if isinstance(value, (int, float)) else []


def delays():
    """What the output's input ports report, in ns, and the node itself."""
    objects = json.loads(subprocess.run(["pw-dump"], capture_output=True, text=True).stdout)
    info = lambda o: o.get("info") or {}
    node = next((o for o in objects if (info(o).get("props") or {}).get("node.name") == NAME), None)
    if node is None:
        return [], None
    found = []
    for port in objects:
        props = info(port).get("props") or {}
        if props.get("node.id") == node["id"] and info(port).get("direction") == "input":
            found += numbers((info(port).get("params") or {}).get("Latency"))
    return found, node


def tried(kind, out):
    raw = f"{out}/probe-{kind}.f32"
    env = dict(os.environ, AS_KIND=kind)
    output = subprocess.Popen([os.environ["AS_SINK"], NAME, str(NS), raw, "1"], stdout=2, env=env)
    try:
        time.sleep(3)
        _, node = delays()
        if node is None:
            say(kind, "no such output")
            return False
        say(kind, "wpctl set-default says:", run("wpctl", "set-default", str(node["id"])) or "nothing")
        by_wpctl = takes(NAME)
        pick("as-a")
        takes("as-a")
        pick(NAME)
        by_metadata = takes(NAME)
        player = subprocess.Popen(["pw-play", f"{out}/app.wav"], stdout=2)
        time.sleep(2)
        reported = delays()[0]
        player.kill()
        player.wait()
        sound = np.fromfile(raw, "<f4")
        heard = float(np.abs(sound).max()) if len(sound) else 0.0
        slow = max(reported, default=0) >= NS * 0.9
        say(kind, f"default after ms: by wpctl {by_wpctl}, by metadata {by_metadata};",
            f"reports {reported}; recorded peak {heard:.3f}")
        if by_metadata is None:
            say(kind, json.dumps(node["info"]["props"]))
            say(run("pw-metadata", "0"))
            say(run("wpctl", "status"))
        return by_metadata is not None and by_metadata < 300 and slow and heard > 0.01
    finally:
        pick("as-a")
        time.sleep(1)
        output.terminate()
        output.wait()
        time.sleep(1)


for kind in ("stream", "auto", "loopback", "null"):
    if tried(kind, sys.argv[1]):
        say("chosen:", kind)
        print(kind)
        sys.exit()
sys.exit("no kind of output is taken as the default with its delay reported")
