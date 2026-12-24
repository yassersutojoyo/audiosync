#!/usr/bin/env python3
"""A package used the way somebody does who updates from 0.9.4: the first start
with 0.9.4's settings, the window moved, resized and pressed on its top row
before each kind of click, the other windows opened, moved and used, a tone on
two outputs, the tray, and a quit and a new start. Real pointer and keys, on
X11 under Xfce's window manager or on Wayland under WAYLAND_UNDER.

    use_round.py <audiosync> <work folder>

USE_SETTINGS is the settings file; with USE_MAKE set the app makes it instead.
USE_REVIVE ends what a drag leaves behind in a version without the repair.
USE_PHOTO only moves the window and takes its picture.
"""

import array
import fcntl
import math
import os
import re
import shutil
import subprocess
import sys
import time
import wave

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import linux_by_hand as hand  # noqa: E402
import wayland_clicks as wl  # noqa: E402
from gi.repository import Atspi, Gio, GLib  # noqa: E402
from linux_by_hand import APP, SETTINGS, SWITCHES, WORK, box, find, level, on, pause, record, saved  # noqa: E402

UNDER = os.environ.get("WAYLAND_UNDER", "")
NAME = UNDER or "xfwm4"
MAIN = "AudioSync"
PRESET = "Evening mix"
FILE = os.environ["USE_SETTINGS"]
CODES = {"Escape": 1, "q": 16, "ctrl": 29, "shift": 42, "Page_Down": 109}
place_of = {}


class XPointer:
    at = 0, 0

    def to(self, x, y):
        self.at = int(x), int(y)
        hand.xdo("mousemove", *self.at)

    def button(self, down, which=wl.LEFT):
        hand.xdo("mousedown" if down else "mouseup", 1 if which == wl.LEFT else 3)


class Record:
    """The app's own Wayland record: its windows by title, and what the pointer is over."""

    def __init__(self):
        self.read_to = 0
        self.forget()

    def forget(self):
        self.surface, self.window, self.title, self.over = {}, {}, {}, None
        self.shown = set()
        if os.path.exists(wl.RECORD):
            self.read_to = os.path.getsize(wl.RECORD)

    def read(self):
        with open(wl.RECORD, "rb") as file:
            file.seek(self.read_to)
            text = file.read()
        text = text[:text.rfind(b"\n") + 1]
        self.read_to += len(text)
        for line in text.decode(errors="replace").splitlines():
            if m := re.search(r"get_xdg_surface\(new id xdg_surface[@#](\d+), wl_surface[@#](\d+)\)", line):
                self.surface[m[1]] = m[2]
            elif m := re.search(r"xdg_surface[@#](\d+)\.get_toplevel\(new id xdg_toplevel[@#](\d+)\)", line):
                self.window[m[2]] = self.surface.get(m[1])
            elif m := re.search(r"xdg_toplevel[@#](\d+)\.set_title\(\"(.*)\"\)", line):
                self.title[self.window.get(m[1])] = m[2]
            elif m := re.search(r"xdg_toplevel[@#](\d+)\.destroy\(", line):
                self.title.pop(self.window.pop(m[1], None), None)
            elif m := re.search(r"wl_surface[@#](\d+)\.attach\((\w+)", line):
                (self.shown.discard if m[2] in ("nil", "null") else self.shown.add)(m[1])
            elif m := re.search(r"wl_pointer[@#]\d+\.enter\(\d+, wl_surface[@#](\d+), ([-\d.]+), ([-\d.]+)\)", line):
                self.over = m[1], float(m[2]), float(m[3])
            elif (m := re.search(r"wl_pointer[@#]\d+\.motion\(\d+, ([-\d.]+), ([-\d.]+)\)", line)) and self.over:
                self.over = self.over[0], float(m[1]), float(m[2])
            elif re.search(r"wl_pointer[@#]\d+\.leave\(", line):
                self.over = None
        return self

    def under(self):
        """The title and the place on it, None over anything else."""
        self.read()
        title = self.title.get(self.over[0]) if self.over else None
        return (title, round(self.over[1]), round(self.over[2])) if title else None


told = Record()


def application():
    """By its name: an AppImage starts the app as a program of its own."""
    desktop = Atspi.get_desktop(0)
    for i in range(desktop.get_child_count()):
        try:
            app = desktop.get_child_at_index(i)
            with open(f"/proc/{app.get_process_id()}/comm", encoding="utf-8") as comm:
                if comm.read().strip() == "audiosync":
                    return app
        except (GLib.Error, OSError, AttributeError):
            continue
    return None


def window(title):
    app = application()
    for i in range(app.get_child_count() if app else 0):
        one = app.get_child_at_index(i)
        if one and one.get_name() == title:
            return one
    return None


def open_now(title):
    if not UNDER:
        return hand.drawn(title)
    return any(one == title and surface in told.shown for surface, one in told.read().title.items()) and window(title) is not None


def place(title):
    """The window's inside on the screen: x, y, width, height."""
    if not UNDER:
        return box(window(title))
    x, y = place_of.get(title, (500, 300))
    spots = [wl.pointer.at, (x + 150, y + 100), (800, 500), (800, 350), (500, 500)]
    spots += [(across, down) for down in range(80, 1000, 90) for across in range(80, 1600, 110)]
    for spot in spots:
        wl.pointer.to(*spot)
        time.sleep(0.12 if spot in spots[:5] else 0.05)
        over = told.under()
        if over and over[0] == title:
            time.sleep(0.15)
            over = told.under()
            if over and over[0] == title:
                place_of[title] = wl.pointer.at[0] - over[1], wl.pointer.at[1] - over[2]
                return *place_of[title], *box(window(title))[2:]
    raise RuntimeError(f"the pointer finds no window '{title}'")


def middle(name, title=MAIN, along=0.5):
    """A control's middle on the screen, once it has stopped moving."""
    was = None
    for _ in range(12):
        # A menu may hang out of the window it belongs to.
        node = find(name, 3, window(title)) or find(name, 2)
        if node is None:
            raise RuntimeError(f"nothing named '{name}' in '{title}'")
        frame, x, y, w, h = box(window(title)), *box(node)
        at = x - frame[0], y - frame[1], w, h
        if at == was:
            break
        was = at
        time.sleep(0.25)
    left, top, _, _ = place(title)
    return left + at[0] + at[2] * along, top + at[1] + at[3] // 2


def click(name, title=MAIN, along=0.5):
    x, y = middle(name, title, along)
    for off in (24, 10, 0):
        wl.pointer.to(x - off, y + off // 2)
        time.sleep(0.03)
    time.sleep(0.25)
    wl.click()
    time.sleep(0.3)


def keys(*names):
    if not UNDER:
        hand.key("+".join(names))
        return
    for name in names:
        wl.pointer.key(CODES[name], True)
        time.sleep(0.04)
    for name in reversed(names):
        wl.pointer.key(CODES[name], False)
        time.sleep(0.04)
    time.sleep(0.2)


def drag_main(do, turn):
    """True when the window did what the hand did."""
    x, y, w, h = place(MAIN)
    way = -1 if turn % 2 else 1
    by = {"moved": (50 * way, 30 * way), "resized": (0, -50 * way), "pressed on its top row": (0, 0)}[do]
    wl.slide(*((x + w // 2, y + h - 4) if do == "resized" else (x + 300, y + 24)), *by)
    time.sleep(0.3)
    place_of[MAIN] = (x + by[0], y + by[1]) if do == "moved" else (x, y)
    if os.environ.get("USE_REVIVE"):
        wl.pointer.to(place_of[MAIN][0] + 120, place_of[MAIN][1] + h - 90)
        for _ in range(2):
            wl.click(wl.RIGHT)
            time.sleep(0.25)
    now = place(MAIN)
    want = (x, y, w, h + by[1]) if do == "resized" else (x + by[0], y + by[1], w, h)
    did = all(abs(a - b) <= 3 for a, b in zip(now, want, strict=True))
    if not did:
        print("the main window was at", (x, y, w, h), "and is", do, "to", now, "instead of", want, flush=True)
    return did


def gear():
    click("Options")
    if find("Settings…", 1.5) is None:
        return False
    keys("Escape")
    return pause(lambda: find("Settings…", 0) is None, 2)


def row_menu():
    click("Options for Desk Speaker")
    if find("Hide Speaker", 1.5) is None:
        return False
    keys("Escape")
    return pause(lambda: find("Hide Speaker", 0) is None, 2)


def volume(name):
    return level(find(f"{name} volume", 5, window(MAIN)))


def slider(to=0.8):
    click("Desk Speaker volume", along=to)
    return pause(lambda: abs(volume("Desk Speaker") - 100 * to) < 6, 1.5)


def streaming():
    return on(find("Streaming", 5, window(MAIN)))


def switch():
    was = streaming()
    click("Streaming")
    return pause(lambda: streaming() != was, 3)


def preset():
    """Its row brings Desk Speaker back to the preset's 40."""
    click(PRESET)
    return pause(lambda: abs(volume("Desk Speaker") - 40) < 2, 2)


def quiet():
    for _ in range(6):
        said = next((n.get_name() for n in hand.every(window(MAIN)) if n.get_name().startswith("Dismiss: ")), None)
        if said is None:
            return
        print("notice:", said, flush=True)
        click(said)
        time.sleep(0.4)


def controls():
    if find(PRESET, 0.5, window(MAIN)) is None:
        click("Presets")
    did = 0
    counts = {}
    for do in ("moved", "resized", "pressed on its top row"):
        for name, act in (("the gear", gear), ("a row's … button", row_menu), ("a slider", slider), ("a preset", preset), ("the streaming switch", switch)):
            did += drag_main(do, len(counts))
            worked = bool(act())
            counts[do, name] = worked
            print(do, name, worked, flush=True)
            if not worked:
                picture(f"lost-{do}-{name}".replace(" ", "-").replace("…-", "").replace("'", ""))
            if name == "the streaming switch":
                time.sleep(3)
                quiet()
    record(NAME, "the main window moved, resized and pressed on its top row", did == len(counts), f"it did what the hand did {did} of {len(counts)}")
    for name in dict.fromkeys(name for _, name in counts):
        lost = [do for (do, one), worked in counts.items() if one == name and not worked]
        record(NAME, f"the first click on {name} after each", not lost, f"counted {3 - len(lost)} of 3" + (f"; not after it was {', '.join(lost)}" if lost else ""))
    if streaming():
        switch()


def picture(name):
    try:
        if UNDER == "mutter":
            screen_cast(os.path.join(WORK, f"{name}.png"))
        elif not UNDER or os.environ.get("DISPLAY"):
            hand.grab().save(os.path.join(WORK, f"{name}.png"))
    except Exception as error:  # noqa: BLE001 - the round goes on without the picture
        print("no picture:", type(error).__name__, error, flush=True)


def screen_cast(path):
    """GNOME's own screen cast over PipeWire, one frame of it."""
    bus = Gio.bus_get_sync(Gio.BusType.SESSION)
    name = "org.gnome.Mutter.ScreenCast"

    def ask(at, interface, method, arguments=None):
        return bus.call_sync(name, at, interface, method, arguments, None, Gio.DBusCallFlags.NONE, 10000).unpack()

    session = ask("/org/gnome/Mutter/ScreenCast", name, "CreateSession", GLib.Variant("(a{sv})", ({},)))[0]
    stream = ask(session, f"{name}.Session", "RecordMonitor", GLib.Variant("(sa{sv})", ("Meta-0", {"cursor-mode": GLib.Variant("u", 1)})))[0]
    node = []
    bus.signal_subscribe(name, f"{name}.Stream", "PipeWireStreamAdded", stream, None, Gio.DBusSignalFlags.NONE, lambda *said: node.append(said[5].unpack()[0]))
    ask(session, f"{name}.Session", "Start")
    end = time.time() + 6
    while not node and time.time() < end:
        GLib.MainContext.default().iteration(False)
        time.sleep(0.02)
    if not node:
        raise RuntimeError("no stream from the screen cast")
    taking = subprocess.Popen(["gst-launch-1.0", "-q", "pipewiresrc", f"path={node[0]}", "num-buffers=8", "!", "videoconvert", "!", "pngenc", "!", "multifilesink", f"location={path}"])
    x, y = wl.pointer.at
    for i in range(60):
        if taking.poll() is not None:
            break
        wl.pointer.to(x + i % 2 * 3, y)
        time.sleep(0.1)
    if taking.poll() is None:
        taking.kill()
    ask(session, f"{name}.Session", "Stop")


def peak(output):
    """The loudest sample one second of this output plays, 0 to 100."""
    try:
        heard = subprocess.run(["parec", "--raw", "--format=s16le", "--rate=48000", "--channels=2", "--latency-msec=50", "-d", f"by-hand-{output}.monitor"], stdout=subprocess.PIPE, timeout=1.4, check=False).stdout
    except subprocess.TimeoutExpired as end:
        heard = end.stdout or b""
    samples = array.array("h", heard[:len(heard) // 4 * 4])
    return round(max((abs(s) for s in samples), default=0) / 327.67, 2)


def sound():
    tone = os.path.join(os.environ["TMPDIR"], "tone.wav")
    with wave.open(tone, "wb") as file:
        file.setparams((2, 2, 48000, 0, "NONE", ""))
        file.writeframes(array.array("h", (v for i in range(48000 * 60) for v in [int(9800 * math.sin(i * math.tau * 440 / 48000))] * 2)).tobytes())
    playing = subprocess.Popen(["sh", "-c", f"while pw-play '{tone}'; do :; done"], start_new_session=True)
    try:
        time.sleep(1)
        quiet()
        drag_main("moved", 0)
        started = switch() and streaming()
        time.sleep(4)
        quiet()
        both = peak(2), peak(3)
        record(NAME, "streaming to two outputs", started and min(both) > 0.1, f"a tone on the computer's own output plays on Desk Speaker at {both[0]} % and on Headset at {both[1]} %")
        slider(0.9)
        time.sleep(1.5)
        loud = peak(2)
        slider(0.2)
        time.sleep(1.5)
        soft = peak(2)
        record(NAME, "a speaker's volume from 90 to 20", 0 < soft < loud / 2, f"its sound {loud} % to {soft} %")
        drag_main("moved", 1)
        stopped = switch() and not streaming()
        time.sleep(3)
        after = peak(2), peak(3)
        record(NAME, "streaming stopped", stopped and max(after) < 0.05, f"both outputs at {after[0]} % and {after[1]} %")
    finally:
        os.killpg(playing.pid, 15)


def by_gear(entry):
    def way():
        click("Options")
        click(entry)
    return way


def theme(title, name):
    click(name, title)
    return pause(lambda: saved().get("appearance") == name.lower(), 5)


def toggle(title, name):
    was = on(find(name, 5, window(title)))
    click(name, title)
    return pause(lambda: on(find(name, 5, window(title))) != was, 4)


def read_on(title):
    """The Guide has no control to click: its text, and the page after it."""
    x, y, w, h = place(title)
    was = box(find("First Steps", 5, window(title)))[1]
    wl.pointer.to(x + w // 2, y + h // 2)
    time.sleep(0.25)
    wl.click()
    keys("Page_Down")
    return pause(lambda: box(find("First Steps", 5, window(title)))[1] < was - 50, 3)


def others():
    """Each other window, opened after the main one moved: used, moved by its title bar, used again, closed."""
    for turn, (title, way, first, second) in enumerate((
            ("Settings", by_gear("Settings…"), lambda t: theme(t, "Dark"), lambda t: theme(t, "Light")),
            ("Equalizer", lambda: click("Equalizer"), lambda t: toggle(t, "Equalizer"), lambda t: toggle(t, "Equalizer")),
            ("Web Remote", by_gear("Web Remote…"), lambda t: toggle(t, "Web Remote"), lambda t: toggle(t, "Web Remote")),
            ("AudioSync Guide", by_gear("AudioSync Guide"), None, read_on),
            ("About AudioSync", by_gear("About AudioSync"), None, lambda t: (click("OK", t), pause(lambda: not open_now(t), 3))[1]))):
        steps = {}
        # The sessions share the machine, and only one of them can have the remote's port.
        alone = open(f"{FILE}.lock", "w", encoding="utf-8") if title == "Web Remote" else None
        if alone:
            fcntl.flock(alone, fcntl.LOCK_EX)
        try:
            steps["the main window moved"] = drag_main("moved", turn)
            way()
            steps["opened"] = pause(lambda t=title: open_now(t), 8)
            time.sleep(1)
            if first:
                steps["used"] = first(title)
            x, y, w, h = place(title)
            # Away from the screen's edge, where a compositor holds a window back.
            by = (70 if x + w < 1500 else -70), (45 if y + h < 900 else -45)
            wl.slide(x + w // 2, y - 12, *by)
            time.sleep(0.5)
            place_of[title] = x + by[0], y + by[1]
            now = place(title)
            steps["moved by its title bar"] = abs(now[0] - x - by[0]) <= 3 and abs(now[1] - y - by[1]) <= 3
            if not steps["moved by its title bar"]:
                print(title, "was at", (x, y, w, h), "is at", now, flush=True)
            if second:
                steps["used after that"] = second(title)
            picture(f"window-{title.replace(' ', '-')}")
            if open_now(title):
                keys("Escape")
            steps["closed"] = pause(lambda t=title: not open_now(t), 4)
            steps["the main window's gear after that"] = gear()
            text = ""
        except Exception as error:  # noqa: BLE001 - the next window is still tried
            text = f"; stopped: {type(error).__name__} {error} (line {error.__traceback__.tb_lineno})"
            picture(f"stopped-{title.replace(' ', '-')}")
            if open_now(title):
                keys("Escape")
        if alone:
            alone.close()
        wrong = [step for step, worked in steps.items() if not worked]
        record(NAME, title, not wrong and not text, ", ".join(step for step in steps if step not in wrong) + (f"; NOT: {', '.join(wrong)}" if wrong else "") + text)


def tray():
    drag_main("moved", 0)
    click("Close")
    gone = pause(lambda: not open_now(MAIN), 5)
    alive = hand.state["process"].poll() is None
    names = subprocess.run(["dbus-send", "--session", "--print-reply", "--dest=org.freedesktop.DBus", "/org/freedesktop/DBus",
                            "org.freedesktop.DBus.ListNames"], capture_output=True, text=True, check=True).stdout
    item = next(w.strip('"') for w in names.split() if "StatusNotifierItem" in w)
    subprocess.run(["dbus-send", "--session", "--type=method_call", f"--dest={item}", "/StatusNotifierItem",
                    "org.kde.StatusNotifierItem.Activate", "int32:1200", "int32:12"], check=True)
    time.sleep(2.5)
    how = "a click on the tray icon"
    if not open_now(MAIN):
        click(next(n.get_name() for n in hand.every(window(hand.PANEL)) if n.get_name().startswith("Open AudioSync")), hand.PANEL)
        how += " and on the tray panel's AudioSync"
    back = pause(lambda: open_now(MAIN), 6)
    time.sleep(1.5)
    place_of.pop(MAIN, None)
    record(NAME, "closed to the tray and back", gone and alive and back and gear(), f"gone {gone}, still running {alive}, back by {how} {back}, and the gear's first click after it")


def kept():
    data = saved()
    return {"theme": data.get("appearance"), "presets": [p["name"] for p in data.get("speaker_presets", [])], "Desk Speaker": volume("Desk Speaker"),
            "Headset": volume("Headset"), "on": [n for n in SWITCHES if (node := find(n, 2, window(MAIN))) and on(node)]}


def start():
    told.forget()
    place_of.clear()
    if UNDER:
        os.environ["WAYLAND_DEBUG"] = "1"
    hand.start()
    os.environ.pop("WAYLAND_DEBUG", None)
    quiet()


def again():
    theme_first = saved().get("appearance")
    slider(0.6)
    time.sleep(1.5)
    before = kept()
    drag_main("moved", 1)
    keys("ctrl", "q")
    try:
        code = hand.state["process"].wait(15)
    except subprocess.TimeoutExpired:
        code = "still running after 15 s"
        hand.state["process"].kill()
    log("before the quit")
    start()
    after = kept()
    record(NAME, "Ctrl+Q and opened again", code == 0 and before == after and theme_first and gear(), f"exit {code}; " + (f"kept: {after}" if before == after else f"before {before}, after {after}"))


def log(when):
    """What the app wrote about an error, a warning or a panic."""
    hand.state["launches"] += 1
    hand.keep(NAME)
    lines = []
    for path in (os.path.join(WORK, f"debug-{hand.state['launches']:02}-{NAME}.log"), wl.RECORD):
        with open(path, encoding="utf-8", errors="replace") as file:
            lines += [line.strip() for line in file if re.search(r"error|warn|panic|fail", line, re.I) and not re.match(r"\s*\[[\d. ]+\]", line)]
    record(NAME, f"the log, {when}", not lines, f"{len(lines)} lines with an error, a warning or a panic" + "".join(f" | {line[:200]}" for line in dict.fromkeys(lines)))


def make():
    """0.9.4 used a little by hand, for a settings file of its own."""
    hand.start(fresh=True)
    hand.turn_on(SWITCHES[1:3])
    hand.move_row("Desk Speaker", 40)
    hand.move_row("Headset", 70)
    hand.open_list()
    hand.click("Save as Preset…")
    hand.need("Preset name")
    hand.write(PRESET)
    hand.key("Return")
    time.sleep(1)
    hand.move_row("Headset", 30)
    time.sleep(1.5)
    print("0.9.4 leaves:", hand.levels(), saved(), flush=True)
    hand.stop("settings")
    shutil.copy(SETTINGS, FILE)


hand.application = application
hand.front = lambda: None if UNDER else (hand.xdo("search", "--onlyvisible", "--name", f"^{MAIN}$", "windowactivate"), time.sleep(0.4))
if UNDER:
    hand.main_window = lambda: window(MAIN)
    wl.pointer = {"mutter": wl.MutterPointer, "kwin": wl.KwinPointer}[UNDER]()
    # The keyboard is there before the app starts, as a real one is.
    keys("shift")
else:
    subprocess.Popen(["xfwm4", "--compositor=off"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(3)
    wl.pointer = XPointer()
try:
    if os.environ.get("USE_MAKE"):
        make()
        sys.exit()
    shutil.copy(FILE, SETTINGS)
    start()
    has = kept()
    record(NAME, "the first start with 0.9.4's settings", has["Desk Speaker"] == 40 and has["Headset"] == 30 and has["on"] == SWITCHES[1:3] and PRESET in has["presets"], str(has))
    if os.environ.get("USE_PHOTO"):
        for do in ("moved", "resized", "pressed on its top row"):
            drag_main(do, 0)
        record(NAME, "the gear after the three", gear(), "for the picture")
        picture(f"main-window-after-the-moves-{NAME}")
        sys.exit()
    for step in (controls, lambda: picture(f"main-window-after-the-moves-{NAME}"), others, sound, tray, again, lambda: log("after it")):
        try:
            step()
        except Exception as error:  # noqa: BLE001 - the next part still runs
            record(NAME, getattr(step, "__name__", "step"), False, f"stopped: {type(error).__name__} {error} (line {error.__traceback__.tb_next.tb_lineno if error.__traceback__.tb_next else '?'})")
            picture(f"stopped-{getattr(step, '__name__', 'step')}")
finally:
    if hand.state["process"] and hand.state["process"].poll() is None:
        hand.state["process"].terminate()
