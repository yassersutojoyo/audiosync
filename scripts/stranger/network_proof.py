#!/usr/bin/env python3
"""What a listener hears when addresses change at home, for the network proof
(.github/workflows/network-proof.yml), run by linux_network.sh.

  network_proof.py <work folder> <heard_cast> <heard_rx> [--report-only] [<row>...]

A Cast TV and an AirPlay speaker, each in a network namespace of its own with
its own avahi-daemon on a bridge this computer is on, play what the installed
audiosync captures: a steady tone. Both write down when they play and how
loud, so every number below is taken at the receiver.

Each row starts with fresh settings, both speakers on at a level set by the
user, and then:
  overnight    the user switches both off, they lose power, their records run
               out, they come back at other addresses and the user clicks them
  left-on      they lose power while on and come back at other addresses
  moves        their addresses change while they play
  computer     the computer's address changes while they play
  new-router   the computer and both speakers get addresses on another network
  dead-ipv6    their records also give an IPv6 link-local address nobody has

PASS: heard again within the row's limit, by itself but for the click named
above, never over 0.5 dB louder than before. Exits 1 on a FAIL, unless
--report-only. Standard library only.
"""

import array
import json
import math
import os
import re
import signal
import statistics
import subprocess
import sys
import time
import urllib.parse
import wave

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from remote import Remote, pairing_code, wait  # noqa: E402

PORT = 18731
BRIDGE = "rig0"
HOME = "198.51.100"
NEW_HOME = "203.0.113"
# Avahi's address records live 120 s.
NIGHT_S = 150
GAP_S = 1.0
SETTLED_S = 10.0
# A dead connection plays on or stays quiet for up to 15 s before it is told.
TOLD_S = 25.0
GIVE_UP_S = 120.0
LOUDER_DB = 0.5
DEAD_IPV6 = "fe80::5:dead"

# Runs in the receiver's namespace: its own D-Bus and avahi-daemon.
RESPONDER = r"""
set -eu
mkdir -p /run/dbus /run/avahi-daemon
mount -t tmpfs tmpfs /run/dbus
mount -t tmpfs tmpfs /run/avahi-daemon
dbus-daemon --system --fork
avahi-daemon -D --no-chroot -f "$1"
host=$2 dead=$3
shift 3
if [ -n "$dead" ]; then
  avahi-publish -a -R "$host.local" "$dead" &
  (sleep 3; avahi-resolve -4 -n "$host.local"; avahi-resolve -6 -n "$host.local") &
fi
exec avahi-publish -s "$@"
"""


def root(*command, check=True):
    done = subprocess.run(["sudo", *command], capture_output=True, text=True)
    if check and done.returncode != 0:
        raise RuntimeError(f"{' '.join(command)}: {done.stderr.strip()}")
    return done.stdout


class Receiver:
    def __init__(self, work, kind, name, binary):
        self.kind, self.name, self.binary = kind, name, binary
        self.ns = f"rig-{kind}"
        self.work = work
        self.dead = ""
        self.address = None
        self.log_path = os.path.join(work, f"{kind}.log")

    def create(self, address):
        root("ip", "netns", "add", self.ns)
        root("ip", "netns", "exec", self.ns, "sysctl", "-qw", "net.ipv6.conf.all.disable_ipv6=0", check=False)
        root("ip", "link", "add", f"v-{self.kind}", "type", "veth", "peer", "name", "eth0", "netns", self.ns)
        root("ip", "link", "set", f"v-{self.kind}", "master", BRIDGE, "up")
        root("ip", "-n", self.ns, "link", "set", "lo", "up")
        self.program = subprocess.Popen(
            ["sudo", "ip", "netns", "exec", self.ns, self.binary],
            stdin=subprocess.PIPE, stdout=open(self.log_path, "w"), stderr=subprocess.STDOUT, text=True,
        )
        self.port = 8009
        if self.kind == "speaker":
            found = wait("the speaker's port", 10, lambda: re.search(r"^port (\d+)$", self.read(), re.M))
            self.port = int(found.group(1))
        self.power_on(address)

    def read(self):
        with open(self.log_path, encoding="utf-8", errors="replace") as log:
            return log.read()

    def tell(self, command):
        if self.kind == "tv":
            self.program.stdin.write(command + "\n")
            self.program.stdin.flush()

    def service(self):
        if self.kind == "tv":
            return [self.name, "_googlecast._tcp", str(self.port), "id=5e7f80b123f2a8c41d27e4b8f9a06c1d",
                    f"fn={self.name}", "md=Chromecast", "ve=05", "ca=4101", "st=0"]
        return [f"02005E005399@{self.name}", "_raop._tcp", str(self.port), "txtvers=1", "ch=2", "cn=0", "et=0",
                "sr=44100", "ss=16", "tp=UDP", "md=0,1,2"]

    def power_on(self, address):
        self.address = address
        root("ip", "-n", self.ns, "addr", "add", f"{address}/24", "dev", "eth0")
        root("ip", "-n", self.ns, "link", "set", "eth0", "up")
        conf = os.path.join(self.work, f"avahi-{self.kind}.conf")
        with open(conf, "w", encoding="ascii") as out:
            out.write(f"[server]\nhost-name=rig-{self.kind}\nuse-ipv6=no\nallow-interfaces=eth0\n")
        # A PID namespace of its own, so killing the marker's process ends them all.
        subprocess.Popen(
            ["sudo", "ip", "netns", "exec", self.ns, "unshare", "-m", "--propagation", "private", "--pid", "--fork",
             "--kill-child", "--mount-proc", "bash", "-c", RESPONDER, f"rig-responder-{self.kind}",
             conf, f"rig-{self.kind}", self.dead, *self.service()],
            stdin=subprocess.DEVNULL, stdout=open(os.path.join(self.work, f"responder-{self.kind}.log"), "a"),
            stderr=subprocess.STDOUT,
        )

    def power_off(self):
        """No goodbye: the link goes first."""
        root("ip", "-n", self.ns, "link", "set", "eth0", "down")
        self.silence_records()
        root("ip", "-n", self.ns, "addr", "flush", "dev", "eth0")
        self.tell("off")

    def silence_records(self):
        # The bracket keeps the pattern from matching the pkill it is in.
        root("pkill", "-9", "-f", f"rig-responder-{self.kind[:-1]}[{self.kind[-1]}]", check=False)

    def move(self, address):
        old, self.address = self.address, address
        root("ip", "-n", self.ns, "addr", "del", f"{old}/24", "dev", "eth0")
        root("ip", "-n", self.ns, "addr", "add", f"{address}/24", "dev", "eth0")
        self.tell("moved")

    def lose_connections(self):
        """The other end's address is gone, so its connections are dead."""
        self.tell("moved")

    def destroy(self):
        self.silence_records()
        for pid in root("ip", "netns", "pids", self.ns, check=False).split():
            root("kill", "-9", pid, check=False)
        root("ip", "link", "del", f"v-{self.kind}", check=False)
        root("ip", "netns", "del", self.ns, check=False)

    def loud(self, since):
        """(unix seconds, dB) of each tenth of a second with the tone in it."""
        found = []
        for line in self.read().splitlines():
            fields = line.split()
            if len(fields) != 4 or fields[0] != "heard":
                continue
            at, peak, volume = int(fields[1]) / 1000, float(fields[2]), float(fields[3])
            gain = volume if self.kind == "tv" else 10 ** (volume / 20) if volume > -100 else 0.0
            if at >= since and peak > 0.01 and gain > 0:
                found.append((at, 20 * math.log10(peak * gain)))
        return found


def heard_again(loud, since):
    """When the last unbroken stretch of sound began and ended, and how many
    silences over a second came before it."""
    began, last, gaps = since, since, 0
    for at, _ in loud:
        if at - last > GAP_S:
            began, gaps = at, gaps + 1
        last = at
    return began, last, gaps


class Rig:
    def __init__(self, work, binaries, row):
        self.work = os.path.join(work, row)
        os.makedirs(self.work, exist_ok=True)
        self.tv = Receiver(self.work, "tv", "Rig TV", binaries[0])
        self.speaker = Receiver(self.work, "speaker", "Rig Speaker", binaries[1])
        self.receivers = [self.tv, self.speaker]
        self.app = self.tone = None
        self.clear()
        root("ip", "link", "add", BRIDGE, "type", "bridge", "mcast_snooping", "0")
        root("sysctl", "-qw", f"net.ipv6.conf.{BRIDGE}.disable_ipv6=0", check=False)
        root("ip", "addr", "add", f"{HOME}.1/24", "dev", BRIDGE)
        root("ip", "link", "set", BRIDGE, "up")

    def clear(self):
        for receiver in self.receivers:
            receiver.destroy()
        root("ip", "link", "del", BRIDGE, check=False)

    def start(self, dead_ipv6=False):
        for index, receiver in enumerate(self.receivers):
            receiver.dead = DEAD_IPV6 if dead_ipv6 else ""
            receiver.create(f"{HOME}.{11 + index}")
        time.sleep(3)
        tone = os.path.join(os.path.dirname(self.work), "tone.wav")
        self.tone = subprocess.Popen(["pw-play", "--latency", "1024", tone])
        env = dict(os.environ, AUDIOSYNC_DEBUG="1", AUDIOSYNC_WEB_REMOTE="1", AUDIOSYNC_WEB_REMOTE_PORT=str(PORT),
                   SLINT_BACKEND="winit-software", TMPDIR=os.path.join(self.work, "tmp"))
        for part in ["state", "config", "data", "cache"]:
            env[f"XDG_{part.upper()}_HOME"] = os.path.join(self.work, part)
            os.makedirs(env[f"XDG_{part.upper()}_HOME"], exist_ok=True)
        os.makedirs(env["TMPDIR"], exist_ok=True)
        self.app = subprocess.Popen(["audiosync"], env=env, start_new_session=True,
                                    stdout=open(os.path.join(self.work, "app.log"), "w"), stderr=subprocess.STDOUT)
        self.remote = Remote(PORT)

        def paired():
            code = pairing_code(self.app_log()) if self.app_log() else None
            if not code:
                return False
            try:
                return self.remote.call("POST", "/api/pair", {"code": code})[0] == 200
            except OSError:
                return False

        wait("the app and its pairing code", 60, paired)

        def system():
            return next((s for s in self.state().get("sources", []) if s["kind"] == "system"), None)

        self.remote.call("POST", "/api/source", {"id": wait("the computer's sound", 30, system)["id"]})

    def app_log(self):
        for folder, _, names in os.walk(os.path.join(self.work, "state")):
            for name in names:
                if name.endswith("debug.log"):
                    return os.path.join(folder, name)
        return None

    def state(self):
        try:
            status, text = self.remote.call("GET", "/api/state")
        except OSError:
            return {}
        return json.loads(text) if status == 200 else {}

    def row_of(self, receiver):
        speakers = self.state().get("speakers", [])
        return next((s for s in speakers if receiver.name in s.get("name", "")), None)

    def set(self, receiver, **change):
        row = self.row_of(receiver)
        if row is None:
            raise RuntimeError(f"{receiver.name} is not in the list")
        path = "/api/speakers/" + urllib.parse.quote(row["id"], safe="")
        status, text = self.remote.call("POST", path, change)
        print(f"  {receiver.name} {change}: {status}", flush=True)
        if status >= 300:
            print(f"  {text}", flush=True)

    def listed(self, receiver, limit):
        """Waits until the list shows it as one that can be clicked."""
        def there():
            row = self.row_of(receiver)
            return row is not None and row.get("available")

        wait(f"{receiver.name} in the list", limit, there)

    def wait_heard(self, receiver, since, least=0.0):
        """Seconds until it is heard and stays so for ten, or None; judged
        `least` seconds after `since` at the soonest."""
        while True:
            began, last, _ = heard_again(receiver.loud(since), since)
            settled = last - began >= SETTLED_S and time.time() - last < GAP_S
            if settled and time.time() - since >= least:
                return began - since
            if time.time() - since >= GIVE_UP_S:
                return None
            time.sleep(0.5)

    def both_on(self):
        for receiver, level in [(self.tv, 35), (self.speaker, 40)]:
            self.listed(receiver, 60)
            self.set(receiver, on=True)
            if self.wait_heard(receiver, time.time()) is None:
                raise RuntimeError(f"{receiver.name} never played at the start")
            self.set(receiver, volume=level)
        time.sleep(7)

    def levels(self):
        """What each plays at now, over the last three seconds."""
        found = {}
        for receiver in self.receivers:
            loud = receiver.loud(time.time() - 3)
            row = self.row_of(receiver) or {}
            found[receiver.kind] = (statistics.median(db for _, db in loud) if loud else None, row.get("volume"))
        return found

    def stop(self):
        for process in filter(None, [self.app, self.tone]):
            process.send_signal(signal.SIGTERM)
            try:
                process.wait(10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
        self.clear()


def overnight(rig):
    for receiver in rig.receivers:
        rig.set(receiver, on=False)
    time.sleep(3)
    for receiver in rig.receivers:
        receiver.power_off()
    time.sleep(NIGHT_S)
    shown = [s["name"] for s in rig.state().get("speakers", []) if s.get("available") and "Rig " in s["name"]]
    print(f"  in the list with both off: {shown or 'neither'}", flush=True)
    for index, receiver in enumerate(rig.receivers):
        receiver.power_on(f"{HOME}.{61 + index}")
    back, since = time.time(), {}
    for receiver in rig.receivers:
        rig.listed(receiver, 90)
        print(f"  {receiver.name} can be clicked {time.time() - back:.0f} s after power on", flush=True)
        rig.set(receiver, on=True)
        since[receiver.kind] = time.time()
    return since


def left_on(rig):
    for receiver in rig.receivers:
        receiver.power_off()
    time.sleep(30)
    for index, receiver in enumerate(rig.receivers):
        receiver.power_on(f"{HOME}.{61 + index}")
    return time.time()


def moves(rig):
    now = time.time()
    for index, receiver in enumerate(rig.receivers):
        receiver.move(f"{HOME}.{61 + index}")
    return now


def computer(rig):
    now = time.time()
    root("ip", "addr", "del", f"{HOME}.1/24", "dev", BRIDGE)
    root("ip", "addr", "add", f"{HOME}.77/24", "dev", BRIDGE)
    for receiver in rig.receivers:
        receiver.lose_connections()
    return now


def new_router(rig):
    now = time.time()
    root("ip", "addr", "del", f"{HOME}.1/24", "dev", BRIDGE)
    root("ip", "addr", "add", f"{NEW_HOME}.5/24", "dev", BRIDGE)
    time.sleep(3)
    for index, receiver in enumerate(rig.receivers):
        receiver.move(f"{NEW_HOME}.{21 + index}")
    return now


# The change, what the user does himself, and the most seconds from the change
# (or from the click) the specs allow. left-on: C81's pause of 10 s at most or
# a record's announcement, and P142's for a speaker listed again. While they
# play: the silence that tells the connection is dead, 15 s (C36) or 10 s
# (P131), then the same.
ROWS = {
    "overnight": (overnight, "his click", 10),
    "left-on": (left_on, "nothing", 20),
    "moves": (moves, "nothing", 35),
    "computer": (computer, "nothing", 35),
    "new-router": (new_router, "nothing", 35),
    "dead-ipv6": (None, "his click", 10),
}


def run(work, binaries, row):
    change, action, limit = ROWS[row]
    print(f"== {row}", flush=True)
    results, rig = [], None
    try:
        rig = Rig(work, binaries, row)
        rig.start(dead_ipv6=row == "dead-ipv6")
        if change is None:
            since, before = {}, {}
            for receiver in rig.receivers:
                rig.listed(receiver, 60)
                rig.set(receiver, on=True)
                since[receiver.kind] = time.time()
        else:
            rig.both_on()
            before = rig.levels()
            since = change(rig)
            if not isinstance(since, dict):
                since = {receiver.kind: since for receiver in rig.receivers}
        for receiver in rig.receivers:
            start = since[receiver.kind]
            seconds = rig.wait_heard(receiver, start, TOLD_S if action == "nothing" else 0.0)
            loud = receiver.loud(start)
            if seconds is not None and action == "his click":
                seconds = max(seconds, loud[0][0] - start)
            after = rig.levels()[receiver.kind]
            now = rig.row_of(receiver) or {}
            had = before.get(receiver.kind, (None, None))
            most = max((db for _, db in loud), default=None)
            louder = most - had[0] if most is not None and had[0] is not None else 0.0
            passed = (seconds is not None and seconds <= limit and bool(now.get("on")) and louder <= LOUDER_DB
                      and (had[1] is None or after[1] == had[1]))
            results.append({
                "row": row, "receiver": receiver.kind, "seconds": seconds, "limit": limit, "action": action,
                "before_db": had[0], "after_db": after[0], "most_db": most, "slider_before": had[1],
                "slider_after": after[1], "silences": heard_again(loud, start)[2], "on": now.get("on"),
                "notice": now.get("notice"), "pass": passed,
            })
            print(f"  {json.dumps(results[-1])}", flush=True)
        if row == "dead-ipv6":
            lines = [line for line in open(rig.app_log(), encoding="utf-8", errors="replace") if "fe80" in line]
            print(f"  the app's log names an fe80 address in {len(lines)} lines", flush=True)
            for line in lines[:4]:
                print(f"    {line.rstrip()[:300]}", flush=True)
    except (Exception, SystemExit) as error:
        print(f"  the row stopped: {error!r}", flush=True)
        results.append({"row": row, "receiver": "-", "limit": limit, "action": action, "pass": False,
                        "error": str(error)})
    finally:
        if rig:
            rig.stop()
    return results


def number(value, unit="", places=1):
    return "-" if value is None else f"{value:.{places}f}{unit}" if isinstance(value, float) else f"{value}{unit}"


def table(results):
    lines = ["| Row | Receiver | Heard again after | Limit | He had to do | Level before | after | loudest | Slider | |",
             "|---|---|---|---|---|---|---|---|---|---|"]
    for r in results:
        if "error" in r:
            lines.append(f"| {r['row']} | - | - | - | - | - | - | - | - | FAIL: {r['error']} |")
            continue
        heard = "never" if r["seconds"] is None else number(r["seconds"], " s")
        verdict = "PASS" if r["pass"] else "FAIL"
        if r["notice"]:
            verdict += f" ({r['notice']})"
        lines.append(
            f"| {r['row']} | {r['receiver']} | {heard} | {r['limit']} s | {r['action']} | {number(r['before_db'], ' dB')} "
            f"| {number(r['after_db'], ' dB')} | {number(r['most_db'], ' dB')} "
            f"| {number(r['slider_before'])} to {number(r['slider_after'])} | {verdict} |")
    return "\n".join(lines)


def write_tone(path):
    """Fifteen minutes of 480 Hz at a quarter of full scale."""
    period = array.array("h")
    for n in range(100):
        sample = round(8192 * math.sin(2 * math.pi * n / 100))
        period.extend([sample, sample])
    with wave.open(path, "wb") as out:
        out.setnchannels(2)
        out.setsampwidth(2)
        out.setframerate(48000)
        for _ in range(900):
            out.writeframes(period.tobytes() * 480)


def main(argv):
    if len(argv) < 3:
        print(__doc__, file=sys.stderr)
        return 2
    work, binaries = os.path.abspath(argv[0]), [os.path.abspath(path) for path in argv[1:3]]
    report_only = "--report-only" in argv
    rows = [name for name in argv[3:] if name != "--report-only"] or list(ROWS)
    unknown = [name for name in rows if name not in ROWS]
    if unknown:
        print(f"unknown rows: {unknown}", file=sys.stderr)
        return 2
    write_tone(os.path.join(work, "tone.wav"))
    results = []
    for row in rows:
        results += run(work, binaries, row)
    with open(os.path.join(work, "results.json"), "w", encoding="utf-8") as out:
        json.dump(results, out, indent=1)
    text = table(results)
    print(text)
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a", encoding="utf-8") as out:
            out.write(text + "\n")
    return 0 if report_only or all(r["pass"] for r in results) else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
