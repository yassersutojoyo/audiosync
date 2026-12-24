#!/usr/bin/env python3
"""Counts the clicks a control takes right after the window was resized by its
lower edge or moved by its top row, in the session linux_by_hand.sh made: ten
times each, under openbox, xfwm4 and metacity. A click is xdotool's own, which
lets the button go after 12 ms, or held 100 ms as a hand does. A listener on
the root window writes down every request to move or resize a window, so a lost
click that made the app ask for another one shows.

    lost_clicks.py <audiosync, or click_counter.py> <work folder>
"""

import collections
import json
import os
import subprocess
import sys
import threading
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import linux_by_hand as hand  # noqa: E402
from linux_by_hand import APP, WORK, box, find, need, on, pause, record, xdo  # noqa: E402
from Xlib import X, display  # noqa: E402

OTHER = APP.endswith(".py")
TITLE = "Click counter" if OTHER else "AudioSync"
CONTROL = "Count" if OTHER else "Options"
SWITCH = "Desk Speaker, Virtual"
# How far down a press takes the top row: the strip that resizes the top edge ends 16 px down.
TOP_ROW = 24
COUNTED = os.path.join(WORK, "counted.txt")
DIRECTIONS = {1: "top edge", 5: "lower edge", 8: "move", 11: "cancel"}
MANAGERS = {"openbox": ["openbox"], "xfwm4": ["xfwm4", "--compositor=off"], "metacity": ["metacity"]}
requests = []
now = {}


def listen():
    """A SubstructureNotify listener on the root window gets a copy of each _NET_WM_MOVERESIZE."""
    connection = display.Display()
    wanted = connection.intern_atom("_NET_WM_MOVERESIZE")
    connection.screen().root.change_attributes(event_mask=X.SubstructureNotifyMask)
    connection.flush()
    while True:
        event = connection.next_event()
        if event.type == X.ClientMessage and event.client_type == wanted:
            direction = event.data[1][2]
            requests.append(DIRECTIONS.get(direction, f"direction {direction}"))


def place():
    """The window as X has it: x, y, width, height."""
    out = subprocess.run(["xdotool", "getwindowgeometry", "--shell", now["id"]], capture_output=True, text=True, check=True).stdout
    values = dict(line.split("=", 1) for line in out.split())
    return tuple(int(values[name]) for name in ("X", "Y", "WIDTH", "HEIGHT"))


def frame():
    return box(next(w for w in hand.windows() if w.get_name() == TITLE))


def middle(name):
    x, y, w, h = box(need(name))
    return x + w // 2, y + h // 2


def click(held):
    if held:
        xdo("mousedown", 1)
        time.sleep(0.1)
        xdo("mouseup", 1)
    else:
        xdo("click", 1)


def slide(x, y, by_x, by_y):
    """A drag with the hand; it ends as the button goes up."""
    xdo("mousemove", x, y)
    time.sleep(0.15)
    xdo("mousedown", 1)
    time.sleep(0.1)
    for i in range(1, 11):
        xdo("mousemove", x + by_x * i // 10, y + by_y * i // 10)
        time.sleep(0.03)
    time.sleep(0.15)
    xdo("mouseup", 1)


def reading(control):
    """What a click that counts changes, read before it."""
    if control == SWITCH:
        return on(need(SWITCH))
    if OTHER:
        return os.path.getsize(COUNTED) if os.path.exists(COUNTED) else 0
    return None


def counted(control, was):
    if control == SWITCH or OTHER:
        return pause(lambda: reading(control) != was, 0.8)
    if find("Settings…", 0.8) is None:
        return False
    hand.key("Escape")
    pause(lambda: find("Settings…", 0) is None, 2)
    return True


def put_back():
    """Two right clicks end what a press left behind, then the window goes where it was."""
    xdo("mousemove", *middle(CONTROL))
    for _ in range(2):
        xdo("click", 3)
        time.sleep(0.2)
    if place() != now["home"]:
        x, y, w, h = now["home"]
        xdo("windowsize", now["id"], w, h)
        xdo("windowmove", now["id"], x, y)
        time.sleep(0.5)


def trial(do, way, held, control, most, picture):
    aim = middle(control)
    xdo("mousemove", *aim)
    time.sleep(0.3)
    was = reading(control)
    click(held)
    plain = counted(control, was)
    for _ in range(0 if plain else 6):
        was = reading(control)
        click(False)
        if counted(control, was):
            break
    was = reading(control)
    dragging = len(requests)
    before = place()
    x, y, w, h = frame()
    if do == "resize":
        slide(x + w // 2, y + h - now["edge"], 0, -60)
    elif do == "move":
        slide(x + 100 if OTHER else x + 300, y + TOP_ROW, 40, 20)
    else:
        xdo("mousemove", x + 300, y + TOP_ROW)
        time.sleep(0.2)
        click(True)
    after = place()
    aim = (aim[0] + after[0] - before[0], aim[1] + after[1] - before[1])
    if way == "1 s later":
        time.sleep(1)
    elif way == "after a pointer move":
        for off in (60, 45, 30, 15, 5):
            xdo("mousemove", aim[0] - off, aim[1] + off)
            time.sleep(0.05)
    asked = len(requests)
    xdo("mousemove", *aim)
    took = 0
    for i in range(1, most + 1):
        click(held)
        if counted(control, was):
            took = i
            break
        if picture and i == 1:
            hand.shot(picture)
    time.sleep(0.1)
    result = {"plain": plain, "dragged": before != after, "took": took, "drag": requests[dragging:asked], "asked": requests[asked:], "changed": place() != after}
    put_back()
    return result


def cell(do, way="at once", held=True, control=CONTROL, times=10, most=3):
    label = f"{do}, {way}, {'held' if held else 'quick'} click" + (" on a speaker's switch" if control == SWITCH else "") + (f", up to {most} clicks" if most > 3 else "")
    trials = []
    for i in range(times):
        lost_before = any(t["took"] != 1 for t in trials)
        picture = None if lost_before else f"{now['manager']}-{label.replace(', ', '-').replace(' ', '-')}"
        trials.append(trial(do, way, held, control, most, picture))
        with open(os.path.join(WORK, "trials.jsonl"), "a", encoding="utf-8") as out:
            out.write(json.dumps({"manager": now["manager"], "cell": label, **trials[-1]}) + "\n")
    first = sum(t["took"] == 1 for t in trials)
    needed = collections.Counter(t["took"] or f"none of {most}" for t in trials)
    drag, asked = (dict(collections.Counter(d for t in trials for d in t[when])) or "none" for when in ("drag", "asked"))
    lost = sum((t["took"] - 1) if t["took"] else most for t in trials)
    record(now["manager"], label, first == times,
           f"the first click counted {first} of {times}; the click that counted: {', '.join(f'{k} ({v}x)' for k, v in needed.items())}; "
           f"{lost} clicks lost; requests to the window manager by the drag: {drag}, by the clicks after it: {asked}; "
           f"window changed meanwhile {sum(t['changed'] for t in trials)}x; "
           f"control, a click before the drag: {sum(t['plain'] for t in trials)} of {times}; window dragged {sum(t['dragged'] for t in trials)} of {times}")


def double_clicks():
    """Four double clicks on the top row: each one makes the window large or gives it its size back."""
    worked = 0
    for _ in range(4):
        x, y, *size = frame()
        xdo("mousemove", x + 300, y + TOP_ROW)
        time.sleep(0.6)
        for _ in range(2):
            click(True)
            time.sleep(0.1)
        worked += pause(lambda s=size: list(frame()[2:]) != s, 1.5)
        xdo("mousemove", *middle(CONTROL))
        for _ in range(2):
            xdo("click", 3)
            time.sleep(0.2)
    record(now["manager"], "double click on the top row", worked == 4, f"the window changed its size {worked} of 4 times")


def begin(manager):
    now.update(manager=manager, wm=subprocess.Popen(MANAGERS[manager], stdout=now["log"], stderr=now["log"]))
    time.sleep(3)
    owner = subprocess.run("xprop -id $(xprop -root _NET_SUPPORTING_WM_CHECK | sed 's/.*# //') _NET_WM_NAME", shell=True, capture_output=True, text=True, check=False).stdout.strip()
    print(manager, "runs as:", owner, flush=True)
    if now["wm"].poll() is not None:
        raise RuntimeError(f"{manager} did not stay up")
    if OTHER:
        hand.state["process"] = subprocess.Popen([sys.executable, "-I", APP, COUNTED], stdout=now["log"], stderr=now["log"])
        if not pause(lambda: any(w.get_name() == TITLE for w in hand.windows()), 20):
            raise RuntimeError("no window")
        time.sleep(1)
    else:
        hand.start(fresh=True)
    ids = subprocess.run(["xdotool", "search", "--onlyvisible", "--name", f"^{TITLE}$"], capture_output=True, text=True, check=True).stdout.split()
    now["id"] = max(ids, key=lambda one: (now.update(id=one), place()[2] * place()[3])[1])
    xdo("windowactivate", now["id"])
    time.sleep(0.5)
    now["home"] = place()
    for inset in (4, 2, 1, 6, 9, 12):
        x, y, w, h = frame()
        slide(x + w // 2, y + h - inset, 0, -60)
        time.sleep(0.5)
        smaller = place()[3] < now["home"][3] - 20
        put_back()
        if smaller:
            now["edge"] = inset
            break
    else:
        raise RuntimeError("no edge that resizes the window")
    print("window", now["home"], "edge", now["edge"], "px in", flush=True)


def end():
    for process in (hand.state["process"], now.get("wm")):
        if process and process.poll() is None:
            process.terminate()
            try:
                process.wait(10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
    hand.state["launches"] += 1
    if not OTHER:
        hand.keep(now["manager"])


def measure(manager):
    begin(manager)
    for do in ("resize", "move"):
        cell(do)
        cell(do, held=False)
        if manager == "openbox":
            cell(do, "1 s later")
            cell(do, "after a pointer move")
            cell(do, times=1, most=15)
    if manager == "openbox" and not OTHER:
        cell("press on the top row without moving")
        cell("resize", control=SWITCH)
        double_clicks()


# Without --sync, which waits forever where a window manager keeps the focus.
hand.front = lambda: (xdo("search", "--onlyvisible", "--name", f"^{TITLE}$", "windowactivate"), time.sleep(0.4))
threading.Thread(target=listen, daemon=True).start()
with open(os.path.join(WORK, "session", "managers.out"), "ab") as now["log"]:
    for name in MANAGERS:
        try:
            measure(name)
        except Exception as error:  # noqa: BLE001 - the next window manager still runs
            record(name, "leg", False, f"stopped: {type(error).__name__} {error} (line {error.__traceback__.tb_next.tb_lineno if error.__traceback__.tb_next else '?'})")
            try:
                hand.shot(f"stopped-{name}")
            except Exception as again:  # noqa: BLE001
                print("no picture:", again)
        finally:
            end()
