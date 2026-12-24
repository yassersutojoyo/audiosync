#!/usr/bin/env python3
"""Counts the clicks a control takes right after the window was resized by its
lower edge or moved by its top row, in the session linux_by_hand.sh made: ten
times each, under the window managers LOST_CLICKS_UNDER names, and what gives
a window that lost them its clicks back. A click is xdotool's own, which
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
DIRECTIONS = {0: "top left corner", 1: "top edge", 2: "top right corner", 3: "right edge", 4: "lower right corner",
              5: "lower edge", 6: "lower left corner", 7: "left edge", 8: "move", 11: "cancel"}
MANAGERS = {"openbox": ["openbox"], "xfwm4": ["xfwm4", "--compositor=off"], "metacity": ["metacity"]}
UNDER = os.environ.get("LOST_CLICKS_UNDER", " ".join(MANAGERS)).split()
# To check a repaired app: "resize" or "move" for one hundred of those alone, "rest" for
# twenty presses on the top row and everything else a hand does with the window. "red" is
# ten resizes, ten moves, five presses and each grip once, for the app without the repair.
ONLY = os.environ.get("LOST_CLICKS_ONLY")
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
    result = {"plain": plain, "dragged": before[:2] == after[:2] and before[3] != after[3] if do == "resize" else before[:2] != after[:2] and before[2:] == after[2:] if do == "move" else before == after, "took": took, "drag": requests[dragging:asked], "asked": requests[asked:], "changed": place() != after}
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
    dragged = sum(t["dragged"] for t in trials)
    what = {"resize": "really changed its size", "move": "really moved"}.get(do, "stayed where it was")
    record(now["manager"], label, first == dragged == times,
           f"the first click counted {first} of {times}; the click that counted: {', '.join(f'{k} ({v}x)' for k, v in needed.items())}; "
           f"{lost} clicks lost; requests to the window manager by the drag: {drag}, by the clicks after it: {asked}; "
           f"window changed meanwhile {sum(t['changed'] for t in trials)}x; "
           f"control, a click before the drag: {sum(t['plain'] for t in trials)} of {times}; the window {what} {dragged} of {times}")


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


def identify():
    ids = subprocess.run(["xdotool", "search", "--onlyvisible", "--name", f"^{TITLE}$"], capture_output=True, text=True, check=True).stdout.split()
    now["id"] = max(ids, key=lambda one: (now.update(id=one), place()[2] * place()[3])[1])


def again():
    """AudioSync started once more, as from the desktop's menu: the running one shows its window."""
    subprocess.run([APP], stdout=now["log"], stderr=now["log"], timeout=20, check=False)
    time.sleep(1.5)
    identify()


def closed_and_opened():
    hand.key("alt+F4")
    if not pause(lambda: not hand.drawn(TITLE), 5):
        raise RuntimeError("Alt+F4 did not close the window")
    again()


def minimized_and_back():
    xdo("windowminimize", now["id"])
    time.sleep(1)
    xdo("windowactivate", now["id"])
    time.sleep(1)


def tray_panel():
    hand.open_panel()
    hand.key("Escape")
    xdo("windowactivate", now["id"])
    time.sleep(0.7)


def by_keyboard():
    """The gear by Tab and Return; the click comes after its menu closed again."""
    hand.tab_to(CONTROL)
    hand.key("Return")
    opened = find("Settings…", 2) is not None
    now["keys"] += opened
    if opened:
        hand.key("Escape")


def another_window():
    other = subprocess.Popen([sys.executable, "-I", os.path.join(os.path.dirname(os.path.abspath(__file__)), "click_counter.py"),
                              os.path.join(WORK, "session", "other-clicks.txt")], stdout=now["log"], stderr=now["log"])
    try:
        pause(lambda: hand.drawn("Click counter"), 10)
        xdo("search", "--onlyvisible", "--name", "^Click counter$", "windowactivate")
        time.sleep(1)
        xdo("windowactivate", now["id"])
        time.sleep(0.7)
    finally:
        other.terminate()
        other.wait()


def out_and_in():
    xdo("mousemove", 2, 2)
    time.sleep(0.7)


def ways_back(times=3):
    """Each way three times: a resize, a held click that is lost, the way back, then one held click."""
    ways = {"nothing": lambda: None, "the pointer out of the window and in again": out_and_in, "minimized and back": minimized_and_back,
            "another window in front and back": another_window, "the tray panel opened and closed": tray_panel,
            "the gear by the keyboard": by_keyboard, "AudioSync started once more": again,
            "closed with Alt+F4 and opened again": closed_and_opened, "one right click": lambda: xdo("click", 3)}
    for name, way in ways.items():
        dead = back = now["keys"] = 0
        try:
            for _ in range(times):
                x, y, w, h = frame()
                slide(x + w // 2, y + h - now["edge"], 0, -60)
                xdo("mousemove", *middle(CONTROL))
                click(True)
                dead += not counted(CONTROL, None)
                way()
                xdo("mousemove", *middle(CONTROL))
                time.sleep(0.3)
                click(True)
                back += counted(CONTROL, None)
                put_back()
            record(now["manager"], f"way back: {name}", back == times,
                   f"the click after the resize lost {dead} of {times}, the click after this counted {back} of {times}"
                   + (f", the keys opened the menu {now['keys']} of {times}" if way is by_keyboard else ""))
        except Exception as error:  # noqa: BLE001 - the next way is still tried
            record(now["manager"], f"way back: {name}", False, f"stopped after {back} of {times}: {type(error).__name__} {error}")
            hand.shot(f"stopped-way-back-{name.replace(' ', '-')}")
            again()
            put_back()


def grips(times=3):
    """Every edge and corner: the window follows the one that is held, and the next click counts."""
    for name, across, down, by_x, by_y in (
            ("top edge", 0.5, 0, 0, 40), ("lower edge", 0.5, 1, 0, -40), ("left edge", 0, 0.5, -40, 0), ("right edge", 1, 0.5, 40, 0),
            ("top left corner", 0, 0, -40, 40), ("top right corner", 1, 0, 40, 40),
            ("lower left corner", 0, 1, -40, -40), ("lower right corner", 1, 1, 40, -40)):
        followed = count = 0
        wrong = []
        for _ in range(times):
            x, y, w, h = frame()
            # The strip of the top edge lies 8 to 16 px down in some versions.
            for inset in (4, 12):
                before, asked = place(), len(requests)
                at_x = x + w // 2 if across == 0.5 else x + 4 if across == 0 else x + w - 5
                at_y = y + h // 2 if down == 0.5 else y + inset if down == 0 else y + h - 5
                slide(at_x, at_y, by_x, by_y)
                after = place()
                if requests[asked:] == [name]:
                    break
                put_back()
            # Held on its left or its top, the opposite side stays where it was.
            wanted = (before[0] + (by_x if across == 0 else 0), before[1] + (by_y if down == 0 else 0),
                      before[2] + (by_x if across == 1 else -by_x if across == 0 else 0), before[3] + (by_y if down == 1 else -by_y if down == 0 else 0))
            right = requests[asked:] == [name] and all(abs(a - b) <= 2 for a, b in zip(after, wanted, strict=True))
            followed += right
            if not right:
                wrong.append(f"asked {requests[asked:]}, {before} to {after}, not {wanted}")
            xdo("mousemove", *middle(CONTROL))
            click(True)
            count += counted(CONTROL, None)
            put_back()
        record(now["manager"], f"resize by the {name}", followed == count == times,
               f"the window followed {followed} of {times}, the click after it counted {count} of {times}" + (f"; {wrong[0]}" if wrong else ""))


def held(name, where=None):
    xdo("mousemove", *(lambda b: (b[0] + b[2] // 2, b[1] + b[3] // 2))(box(need(name, 5, where))))
    time.sleep(0.3)
    click(True)


def minimize_button():
    held("Minimize")
    gone = pause(lambda: not hand.drawn(TITLE), 3)
    xdo("windowactivate", now["id"])
    return gone and pause(lambda: hand.drawn(TITLE), 3)


def close_button():
    """The window's Close, then the tray panel, whose logo opens the window."""
    held("Close")
    gone = pause(lambda: not hand.drawn(TITLE), 3)
    hand.open_panel()
    hand.shot("tray-panel")
    held(next(n.get_name() for n in hand.every(hand.panel()) if n.get_name().startswith("Open AudioSync")), hand.panel())
    back = pause(lambda: hand.drawn(TITLE), 5)
    if not back:
        again()
    time.sleep(1)
    identify()
    return gone and back


def right_click_menu():
    """Beside the speaker's name: its switch and its slider keep a right click for themselves."""
    x, y, w, h = box(need("Desk Speaker volume"))
    xdo("mousemove", x + w * 6 // 10, y + h // 2 - 21)
    time.sleep(0.3)
    xdo("click", 3)
    opened = find("Hide Speaker", 2) is not None
    hand.shot(f"{now['manager']}-speaker-menu-{'open' if opened else 'missing'}")
    hand.key("Escape")
    return opened and pause(lambda: find("Hide Speaker", 0) is None, 2)


def menu_without_a_drag(times=5):
    worked = sum(bool(right_click_menu()) for _ in range(times))
    record(now["manager"], "a right click opens a speaker's menu, no drag before it", worked == times, f"it worked {worked} of {times}")


def slider_outside():
    """A volume dragged to its end and let go outside the window: it stays there when the pointer comes back in."""
    if not on(need(SWITCH)):
        hand.turn_on([SWITCH])
    hand.move_row("Desk Speaker", 40)
    x, y, w, h = box(need("Desk Speaker volume"))
    at = hand.level(need("Desk Speaker volume"))
    from_x = int(x + 9 + (w - 18) * at / 100)
    slide(from_x, y + h // 2, frame()[0] + frame()[2] + 60 - from_x, 0)
    time.sleep(0.4)
    end = hand.level(need("Desk Speaker volume"))
    xdo("mousemove", x + w // 3, y + h // 2)
    time.sleep(0.4)
    after = hand.level(need("Desk Speaker volume"))
    print("slider at", at, "let go outside at", end, "pointer back in", after, flush=True)
    return at < 60 and end == after == 100


def everyday(times=5):
    """The rest of what a hand does with the window, each after a resize, and the click that follows."""
    for name, act in (("minimized by its button and back", minimize_button), ("closed to the tray and opened from it", close_button),
                      ("a right click opens a speaker's menu", right_click_menu), ("a slider let go outside the window", slider_outside)):
        worked = count = 0
        try:
            for _ in range(times):
                x, y, w, h = frame()
                slide(x + w // 2, y + h - now["edge"], 0, -20)
                worked += bool(act())
                held(CONTROL)
                count += counted(CONTROL, None)
                put_back()
            text = ""
        except Exception as error:  # noqa: BLE001 - the next thing is still tried
            text = f"; stopped: {type(error).__name__} {error}"
            hand.shot(f"stopped-{name.replace(' ', '-')}")
            again()
            put_back()
        record(now["manager"], name, worked == count == times, f"it worked {worked} of {times}, the click after it counted {count} of {times}{text}")


def reopened(times=10, resized=False):
    """Closed with Alt+F4 and opened again: the first click after that."""
    count = second = 0
    for i in range(times):
        if resized:
            x, y, w, h = frame()
            slide(x + w // 2, y + h - now["edge"], 0, -60)
            xdo("mousemove", *middle(CONTROL))
            click(True)
            if not counted(CONTROL, None):
                # Without the repair: they end what the resize left behind.
                for _ in range(2):
                    xdo("click", 3)
                    time.sleep(0.2)
        closed_and_opened()
        told, real, aim = frame(), place(), middle(CONTROL)
        # Over other spots first, as a hand: winit leaves out a jump to the very spot it last knew.
        for off in (40, 20, 5, 0):
            xdo("mousemove", aim[0] - off, aim[1] + off)
            time.sleep(0.03)
        time.sleep(0.3)
        click(True)
        first = counted(CONTROL, None)
        count += first
        if not first:
            hand.shot(f"{now['manager']}-reopened-lost-{i + 1}")
            click(True)
            second += counted(CONTROL, None)
        print("reopened", i + 1, "by its own word", told, "for X", real, "gear", aim, "then", middle(CONTROL), "place", place(), "counted", first, flush=True)
        put_back()
    record(now["manager"], f"closed with Alt+F4 and opened again, {'after a resize' if resized else 'no drag'}", count == times,
           f"the first click counted {count} of {times}, of the others the second counted {second}")


def help_for_lost_clicks(times=5):
    """What the changelog tells somebody to do whose clicks a move has ended: one right click, or quit and open again."""
    def dead():
        x, y, _, _ = frame()
        slide(x + 300, y + TOP_ROW, 40, 20)
        xdo("mousemove", *middle(CONTROL))
        click(True)
        return not counted(CONTROL, None)

    for spot in ("the top row", "a speaker", "an empty spot"):
        lost = 0
        took = collections.Counter()
        for i in range(times):
            lost += dead()
            x, y, w, h = frame()
            volume = box(need("Desk Speaker volume"))
            xdo("mousemove", *{"the top row": (x + 300, y + TOP_ROW), "a speaker": (volume[0] + volume[2] * 6 // 10, volume[1] + volume[3] // 2 - 21),
                               "an empty spot": (x + 120, y + h - 60)}[spot])
            time.sleep(0.3)
            xdo("click", 3)
            time.sleep(0.5)
            if i == 0:
                hand.shot(f"{now['manager']}-right-click-on-{spot.replace(' ', '-')}")
            xdo("mousemove", *middle(CONTROL))
            for n in range(1, 4):
                click(True)
                if counted(CONTROL, None):
                    break
            else:
                n = 0
            took[n or "none of 3"] += 1
            put_back()
        record(now["manager"], f"one right click on {spot}", took[1] == lost == times,
               f"dead before it {lost} of {times}; the left click that counted: {', '.join(f'{k} ({v}x)' for k, v in took.items())}")
    lost = ended = back = 0
    for _ in range(times):
        lost += dead()
        hand.key("ctrl+q")
        process = hand.state["process"]
        try:
            ended += process.wait(10) == 0
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
        hand.start()
        identify()
        aim = middle(CONTROL)
        for off in (40, 20, 5, 0):
            xdo("mousemove", aim[0] - off, aim[1] + off)
            time.sleep(0.03)
        time.sleep(0.3)
        click(True)
        back += counted(CONTROL, None)
        put_back()
    record(now["manager"], "quit with Ctrl+Q and opened again", lost == ended == back == times,
           f"dead before it {lost} of {times}; it really ended {ended} of {times}; the first click counted {back} of {times}")


def top_row_menu(times=3):
    """A right click on the top row. winit has no window menu on X11, so none is expected; the click after it counts."""
    def shown():
        out = subprocess.run(["xdotool", "search", "--onlyvisible", "--name", ""], capture_output=True, text=True, check=False).stdout
        return set(out.split())

    opened = count = 0
    for _ in range(times):
        x, y, _, _ = frame()
        xdo("mousemove", x + 300, y + TOP_ROW)
        time.sleep(0.3)
        before = shown()
        xdo("click", 3)
        time.sleep(0.7)
        opened += bool(shown() - before)
        held(CONTROL)
        count += counted(CONTROL, None)
    record(now["manager"], "right click on the top row", count == times, f"a menu opened {opened} of {times}, the click after it counted {count} of {times}")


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
    identify()
    xdo("windowactivate", now["id"])
    time.sleep(0.5)
    if place()[0] < 60:
        # xfwm4 puts it against the screen's edge, where its left edge has no room to be dragged.
        xdo("windowmove", now["id"], 292, 14)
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
    if ONLY in ("resize", "move"):
        cell(ONLY, times=100)
        return
    if ONLY == "help":
        help_for_lost_clicks()
        return
    if ONLY == "reopened":
        reopened(resized=True)
        reopened()
        return
    if ONLY == "red":
        cell("resize")
        cell("move")
        cell("press on the top row without moving", times=5)
        grips(1)
        put_back()
        menu_without_a_drag()
        top_row_menu()
        reopened()
        return
    if ONLY == "rest":
        cell("press on the top row without moving", times=20)
        grips()
        menu_without_a_drag()
        everyday()
        top_row_menu()
        reopened()
        return
    for do in ("resize", "move"):
        cell(do)
        cell(do, held=False)
        if manager == "openbox":
            cell(do, "1 s later", times=5)
            cell(do, "after a pointer move", times=5)
            cell(do, times=1, most=15)
    if manager == "openbox" and not OTHER:
        cell("press on the top row without moving", times=5)
        cell("resize", control=SWITCH)
        double_clicks()
    if manager != "metacity" and not OTHER:
        ways_back()


# Without --sync, which waits forever where a window manager keeps the focus.
hand.front = lambda: (xdo("search", "--onlyvisible", "--name", f"^{TITLE}$", "windowactivate"), time.sleep(0.4))
threading.Thread(target=listen, daemon=True).start()
with open(os.path.join(WORK, "session", "managers.out"), "ab") as now["log"]:
    for name in UNDER:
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
