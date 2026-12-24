#!/usr/bin/env python3
"""Uses the app by hand in the session scripts/stranger/linux_by_hand.sh made:
the preset in use after a restart, and Tab through an open zone that doesn't
fit, in the main window and the tray panel, light and dark. The pointer and
the keys are xdotool's; AT-SPI only says where a control is and what it reads.
results.txt has a line per step, the pictures are numbered in order, and each
launch leaves its debug log and settings file.

    linux_by_hand.py <audiosync> <work folder>
"""

import glob
import json
import os
import shutil
import subprocess
import sys
import time

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib  # noqa: E402
from PIL import Image, ImageDraw  # noqa: E402

APP, WORK = sys.argv[1], sys.argv[2]
SETTINGS = os.path.join(os.environ["XDG_DATA_HOME"], "audiosync", "settings.json")
SPEAKERS = ["Speakers", "Desk Speaker", "Headset", "Kitchen", "Bedroom", "Garden"]
# What their switches are called: null sinks are virtual outputs.
SWITCHES = [f"{name}, Virtual" for name in SPEAKERS]
PANEL = "AudioSync tray panel"
RING = {"light": (0x14, 0x71, 0x67), "dark": (0x63, 0xDA, 0xC2)}
results = []
state = {"shots": 0, "launches": 0, "process": None}


def record(leg, step, ok, text):
    results.append(f"{'PASS' if ok else 'FAIL'} | {leg} | {step} | {text}")
    print(results[-1], flush=True)
    with open(os.path.join(WORK, "results.txt"), "w", encoding="utf-8") as out:
        out.write("\n".join(results) + "\n")


def xdo(*words):
    subprocess.run(["xdotool", *map(str, words)], check=True, stdout=subprocess.DEVNULL)


def key(name, times=1):
    for _ in range(times):
        xdo("key", name)
        time.sleep(0.12)
    time.sleep(0.2)


def write(text):
    xdo("type", "--delay", "40", text)
    time.sleep(0.2)


def pause(test, seconds):
    end = time.time() + seconds
    while time.time() < end:
        if test():
            return True
        time.sleep(0.25)
    return False


def application():
    desktop = Atspi.get_desktop(0)
    for i in range(desktop.get_child_count()):
        try:
            app = desktop.get_child_at_index(i)
            if app and app.get_process_id() == state["process"].pid:
                return app
        except GLib.Error:
            continue
    return None


def drawn(title):
    """Whether X shows the window: AT-SPI calls the closed panel showing too."""
    return subprocess.run(["xdotool", "search", "--onlyvisible", "--name", f"^{title}$"], stdout=subprocess.DEVNULL, check=False).returncode == 0


def windows():
    app = application()
    shown = []
    for i in range(app.get_child_count() if app else 0):
        window = app.get_child_at_index(i)
        if window and window.get_state_set().contains(Atspi.StateType.SHOWING) and (window.get_name() != PANEL or drawn(PANEL)):
            shown.append(window)
    return shown


def walk(node):
    yield node
    try:
        count = node.get_child_count()
    except GLib.Error:
        return
    for i in range(count):
        try:
            child = node.get_child_at_index(i)
        except GLib.Error:
            continue
        if child:
            yield from walk(child)


def box(node):
    try:
        e = node.get_extents(Atspi.CoordType.SCREEN)
        return (e.x, e.y, e.width, e.height)
    except GLib.Error:
        return (0, 0, 0, 0)


def every(where=None):
    for window in [where] if where else windows():
        for node in walk(window):
            try:
                if node.get_name() and box(node)[2] > 0:
                    yield node
            except GLib.Error:
                continue


def has(node, what):
    return node.get_state_set().contains(what)


def interactive(node):
    actions = node.get_action_iface()
    return bool(actions and actions.get_n_actions()) or node.get_role() == Atspi.Role.SLIDER


def find(name, seconds=5, where=None):
    end = time.time() + seconds
    while True:
        named = [n for n in every(where) if n.get_name() == name]
        for node in named:
            if interactive(node):
                return node
        if named:
            return named[0]
        if time.time() > end:
            return None
        time.sleep(0.3)


def need(name, seconds=5, where=None):
    node = find(name, seconds, where)
    if node is None:
        raise RuntimeError(f"nothing named '{name}'")
    return node


def in_sight(name, where=None):
    """A control the window has scrolled away, which AT-SPI doesn't list, comes into view by Tab."""
    node = find(name, 2, where)
    if node is not None:
        x, y, w, h = box(node)
        for window in windows():
            left, top, wide, high = box(window)
            if left <= x + w // 2 <= left + wide and top + 32 <= y and y + h <= top + high - 4:
                return
    tab_to(name)


def press(name, where=None):
    """A click once the control has stopped moving: a notice coming in pushes the rows down."""
    at = None
    for _ in range(10):
        x, y, w, h = box(need(name, 5, where))
        if (x, y, w, h) == at:
            break
        at = (x, y, w, h)
        xdo("mousemove", x + w // 2, y + h // 2)
        time.sleep(0.25)
    xdo("click", 1)
    time.sleep(0.7)


def click(name, where=None):
    in_sight(name, where)
    press(name, where)


def quiet():
    """The notices read and closed, which leaves the rows their room."""
    for _ in range(6):
        said = next((n.get_name() for n in every(main_window()) if n.get_name().startswith("Dismiss: ")), None)
        if said is None:
            return
        click(said)


def drag(x, y, to_x, to_y):
    xdo("mousemove", x, y)
    time.sleep(0.15)
    xdo("mousedown", 1)
    for i in range(1, 11):
        xdo("mousemove", x + (to_x - x) * i // 10, y + (to_y - y) * i // 10)
        time.sleep(0.03)
    time.sleep(0.15)
    xdo("mouseup", 1)
    time.sleep(0.7)


def level(node):
    value = node.get_value_iface()
    return round(value.get_current_value(), 1) if value else None


def move_row(name, to):
    in_sight(f"{name} volume")
    node = need(f"{name} volume")
    x, y, w, h = box(node)
    at = level(node)
    drag(int(x + 9 + (w - 18) * at / 100), y + h // 2, int(x + 9 + (w - 18) * to / 100), y + h // 2)
    return at, level(need(f"{name} volume"))


def on(node):
    return has(node, Atspi.StateType.CHECKED) or has(node, Atspi.StateType.PRESSED)


def focused():
    for node in every():
        if has(node, Atspi.StateType.FOCUSED) and node.get_role() not in (Atspi.Role.FRAME, Atspi.Role.WINDOW):
            return node
    return None


def tab_to(name, most=110):
    for _ in range(most):
        node = focused()
        if node is not None and node.get_name() == name:
            return
        key("Tab")
    raise RuntimeError(f"Tab never reached '{name}'")


def saved():
    for _ in range(10):
        try:
            with open(SETTINGS, encoding="utf-8") as file:
                return json.load(file)
        except (OSError, ValueError):
            time.sleep(0.2)
    raise RuntimeError("the settings file can not be read")


def grab():
    path = os.path.join(os.environ["TMPDIR"], "screen.png")
    subprocess.run(["import", "-window", "root", path], check=True)
    return Image.open(path).convert("RGB")


def shot(name, window=None):
    state["shots"] += 1
    picture = grab()
    if window is not None:
        x, y, w, h = box(window)
        picture = picture.crop((max(0, x), max(0, y), min(picture.width, x + w), min(picture.height, y + h)))
    picture.save(os.path.join(WORK, f"{state['shots']:02}-{name}.png"))


def save_tree(name):
    with open(os.path.join(WORK, f"tree-{name}.txt"), "w", encoding="utf-8") as out:
        for node in every():
            text = node.get_text_iface()
            said = Atspi.Text.get_text(text, 0, -1) if text else ""
            out.write(f"{node.get_role_name()} '{node.get_name()}' {box(node)} level {level(node)} on {on(node)} text '{said}' about '{node.get_description()}' {node.get_attributes()}\n")


def main_window():
    return next((w for w in windows() if w.get_name() == "AudioSync"), None)


def panel():
    return next((w for w in windows() if w.get_name() == PANEL), None)


def start(fresh=False, appearance="light"):
    if fresh:
        with open(SETTINGS, "w", encoding="utf-8") as file:
            json.dump({"version": 3, "appearance": appearance, "show_virtual_devices": True}, file)
    # Software rendering: Xvfb has no GPU.
    with open(os.path.join(WORK, "session", "app.out"), "ab") as out:
        state["process"] = subprocess.Popen([APP], stdout=out, stderr=out,
                                            env={**os.environ, "AUDIOSYNC_DEBUG": "1", "SLINT_BACKEND": "winit-software"})
    if not pause(lambda: main_window() is not None, 30):
        shot("no-window")
        raise RuntimeError("no main window within 30 s")
    time.sleep(4)
    front()


def front():
    """In front by the window manager, as Alt+Tab leaves it."""
    xdo("search", "--onlyvisible", "--name", "^AudioSync$", "windowactivate", "--sync")
    time.sleep(0.4)


def stop(name):
    process = state["process"]
    state["launches"] += 1
    front()
    key("ctrl+q")
    try:
        code = process.wait(15)
        record(name, "Ctrl+Q", code == 0, f"the app quits by itself (exit code {code})")
    except subprocess.TimeoutExpired:
        record(name, "Ctrl+Q", False, "the app is still running after 15 s")
        process.kill()
        process.wait()
    keep(name)


def keep(name):
    label = f"{state['launches']:02}-{name}"
    for log in glob.glob(os.path.join(os.environ["XDG_STATE_HOME"], "**", "*debug.log"), recursive=True):
        shutil.move(log, os.path.join(WORK, f"debug-{label}.log"))
    if os.path.exists(SETTINGS):
        shutil.copy(SETTINGS, os.path.join(WORK, f"settings-{label}.json"))


def levels():
    rows = [f"{n.get_name()} {level(n)}" for n in every(main_window()) if n.get_role() == Atspi.Role.SLIDER]
    rows += [f"{n.get_name()} {'on' if on(n) else 'off'}" for n in every(main_window()) if n.get_name() in SWITCHES and interactive(n)]
    out = subprocess.run(["pactl", "get-sink-volume", "@DEFAULT_SINK@"], capture_output=True, text=True, check=False).stdout
    return "; ".join(rows) + "; system " + out.split("/")[1].strip()


def turn_on(names):
    for i, name in enumerate(names):
        if i == 1:
            # The notices of a first start come a second or two after the sound.
            time.sleep(4)
            quiet()
        in_sight(name)
        if not on(need(name)):
            click(name)
        if not pause(lambda n=name: on(need(n)), 5):
            raise RuntimeError(f"'{name}' did not go on")


def named_pick():
    """The preset the settings file names as picked."""
    data = saved()
    pick = data.get("picked_preset")
    return next((p["name"] for p in data.get("speaker_presets", []) if pick in (p.get("id"), p.get("name"))), pick or "")


def open_list():
    if find("Save as Preset…", 0.5) is None:
        click("Presets")


def whole_window():
    """Every speaker's row fits, so levels() reads all of them."""
    if find("Maximize", 1):
        press("Maximize")
    quiet()


def restart_and_look(what, want):
    time.sleep(2)
    quiet()
    before = levels()
    stop(f"preset-{what}")
    start()
    time.sleep(3)
    whole_window()
    shot(f"{what}-started", main_window())
    open_list()
    shot(f"{what}-list", main_window())
    save_tree(f"{what}-list")
    after = levels()
    record("preset", f"{what}, quit and start: the pick", named_pick() == want, f"the settings file names '{named_pick()}'; the picture has the row")
    record("preset", f"{what}, quit and start: the levels", after == before, after if after == before else f"before: {before} | after: {after}")


def presets():
    start(fresh=True)
    save_tree("start")
    shot("start", main_window())
    whole_window()
    turn_on(SWITCHES[:2])
    open_list()
    for name, first, second in (("Evening mix", 60, 45), ("Party", 25, 70)):
        move_row(SPEAKERS[0], first)
        move_row(SPEAKERS[1], second)
        click("Save as Preset…")
        need("Preset name")
        write(name)
        key("Return")
        if not pause(lambda n=name: n in [p["name"] for p in saved().get("speaker_presets", [])], 5):
            raise RuntimeError(f"the preset '{name}' was not saved")
    party = levels()
    click("Evening mix")
    time.sleep(1)
    picked = levels()
    record("preset", "pick by a click", picked != party and named_pick() == "Evening mix", f"picked '{named_pick()}'; {picked}")
    shot("preset-picked", main_window())
    restart_and_look("picked", "Evening mix")
    click("Options for Evening mix")
    click("Rename…")
    need("Preset name")
    write("Late night")
    key("Return")
    time.sleep(1)
    restart_and_look("renamed", "Late night")
    was, now = move_row(SPEAKERS[0], 80)
    record("preset", "move a speaker after the pick", was != now, f"{was} to {now}; the pick is '{named_pick()}'")
    restart_and_look("moved", "Late night")
    click("Options for Late night")
    click("Delete")
    time.sleep(1)
    record("preset", "delete", named_pick() == "", f"the settings file names '{named_pick()}'")
    restart_and_look("deleted", "")
    stop("preset-end")


def tabs(name, window, theme, back=False, most=110):
    """Tab until the focus is back at the first stop: each in view, each with the ring."""
    frame = box(window)
    xdo("mousemove", 2, 2)
    stops, cuts = [], []
    around = False

    def ring(picture, at):
        x, y, w, h = at
        cut = picture.crop((max(0, x - 5), max(0, y - 5), min(picture.width, x + w + 5), min(picture.height, y + h + 5)))
        want = RING[theme]
        return sum(1 for p in cut.getdata() if sum(abs(a - b) for a, b in zip(p, want)) <= 60)

    for i in range(1, most + 1):
        key("shift+Tab" if back else "Tab")
        node = focused()
        picture = grab()
        if stops and stops[-1]["node"] is not None:
            old = box(stops[-1]["node"])
            if old[2] > 0 and old[1] >= frame[1] and old[1] + old[3] <= frame[1] + frame[3]:
                stops[-1]["drop"] = stops[-1]["ring"] - ring(picture, old)
        if node is None:
            stops.append({"name": "(nothing has the focus)", "node": None, "at": (0, 0, 0, 0), "in": False, "ring": 0, "drop": None})
            continue
        at = box(node)
        if stops and stops[0]["node"] is not None and node == stops[0]["node"]:
            around = True
            break
        inside = at[2] > 0 and at[0] >= frame[0] - 1 and at[1] >= frame[1] - 1 and at[0] + at[2] <= frame[0] + frame[2] + 1 and at[1] + at[3] <= frame[1] + frame[3] + 1
        stops.append({"name": node.get_name(), "node": node, "at": at, "in": inside, "ring": ring(picture, at), "drop": None})
        cuts.append((f"{i} {node.get_name()}", picture.crop((max(0, at[0] - 12), max(0, at[1] - 12), at[0] + min(318, at[2] + 12), at[1] + min(58, at[3] + 12)))))
    with open(os.path.join(WORK, f"stops-{name}.txt"), "w", encoding="utf-8") as out:
        for s in stops:
            out.write(f"'{s['name']}' {s['at']} in view {s['in']}, ring {s['ring']} px, {s['drop']} gone with the focus\n")
    sheet = Image.new("RGB", (1020, 92 * ((len(cuts) + 2) // 3) or 92), "white")
    draw = ImageDraw.Draw(sheet)
    for i, (text, cut) in enumerate(cuts):
        x, y = i % 3 * 340 + 4, i // 3 * 92 + 2
        draw.text((x, y), text[:52].encode("ascii", "replace").decode(), fill="black")
        sheet.paste(cut, (x, y + 16))
    sheet.save(os.path.join(WORK, f"stops-{name}.png"))
    far = [f"'{s['name']}' {s['at']}" for s in stops if not s["in"]]
    bare = [f"'{s['name']}' ({s['ring']} px, drop {s['drop']})" for s in stops if s["ring"] < 20 or (s["drop"] is not None and 0 <= s["drop"] < 20)]
    record(f"Tab, {name}", "around", around, f"{len(stops)} stops")
    record(f"Tab, {name}", "each stop in view", not far, "; ".join(far) or "all of them")
    record(f"Tab, {name}", "each stop has the ring", not bare, "; ".join(bare) or "all of them")
    return stops


def compare(name, forward, backward, wanted):
    there, back = [s["name"] for s in forward], [s["name"] for s in backward]
    missed = [f"{n} by Tab" for n in wanted if n not in there] + [f"{n} by Shift+Tab" for n in wanted if n not in back]
    record("zone", f"{name}, every speaker", not missed, f"skipped: {'; '.join(missed)}" if missed else f"{len(wanted)} controls of {len(SPEAKERS)} speakers, by Tab and by Shift+Tab")
    turned = [s["name"] for s in reversed(backward)]
    if there and there[0] in turned:
        at = turned.index(there[0])
        same = any(turned[i:] + turned[:i] == there for i in range(at, len(turned)) if turned[i] == there[0])
    else:
        same = False
    record("zone", f"{name}, Shift+Tab goes the same way back", same, f"{len(there)} stops by Tab, {len(back)} by Shift+Tab")


def open_gear():
    """The gear's menu, and which way it takes to open."""
    for way in ("pointer", "pointer again", "keys"):
        if way == "keys":
            tab_to("Options")
            key("Return")
        else:
            press("Options")
        opened = find("Settings…", 2) is not None
        record("gear", f"the menu opens, {way}", opened, f"the focus is on '{getattr(focused(), 'name', None)}'")
        if opened:
            return
        shot(f"gear-{way.replace(' ', '-')}", main_window())
    raise RuntimeError("the gear's menu did not open")


def set_theme(name):
    front()
    open_gear()
    # The menu hangs out of a low window, so its rows are not looked for inside it.
    press("Settings…")
    if not pause(lambda: any(w.get_name() == "Settings" for w in windows()), 8):
        raise RuntimeError("no Settings window")
    click(name.capitalize(), next(w for w in windows() if w.get_name() == "Settings"))
    if not pause(lambda: saved().get("appearance") == name, 5):
        raise RuntimeError(f"the theme did not go {name}")
    key("Escape")
    front()


def open_panel():
    """As the tray's host tells the app of a click on its icon; this session's host draws none."""
    names = subprocess.run(["dbus-send", "--session", "--print-reply", "--dest=org.freedesktop.DBus", "/org/freedesktop/DBus",
                            "org.freedesktop.DBus.ListNames"], capture_output=True, text=True, check=True).stdout
    item = next((w.strip('"') for w in names.split() if "StatusNotifierItem" in w), None)
    if item is None:
        raise RuntimeError("no tray icon on the session bus")
    xdo("mousemove", 1200, 12)
    subprocess.run(["dbus-send", "--session", "--type=method_call", f"--dest={item}", "/StatusNotifierItem",
                    "org.kde.StatusNotifierItem.Activate", "int32:1200", "int32:12"], check=True)
    if not pause(lambda: panel() is not None, 8):
        shot("no-panel")
        raise RuntimeError("no tray panel")
    time.sleep(1)


def zones():
    start(fresh=True)
    turn_on(SWITCHES)
    tab_to("Options")
    key("Return")
    time.sleep(0.3)
    key("Down")
    key("Return")
    time.sleep(1)
    write("Upstairs")
    key("Return")
    time.sleep(1)
    if find("Show speakers in Upstairs", 1):
        click("Show speakers in Upstairs")
    members = len(saved()["speaker_zones"][0]["members"])
    record("zone", "made and open", members == 6 and find("Hide speakers in Upstairs", 2) is not None, f"{members} of 6 speakers in the zone Upstairs")
    before = box(main_window())
    drag(before[0] + before[2] // 2, before[1] + before[3] - 4, before[0] + before[2] // 2, before[1] + 436)
    time.sleep(1)
    record("zone", "the window made low", box(main_window())[3] <= 480, f"it was {before}, pulled up by its lower edge it is {box(main_window())}")
    wanted = SWITCHES + [f"{n} volume" for n in SPEAKERS] + [f"Options for {n}" for n in SPEAKERS]
    for theme in ("light", "dark"):
        if theme == "dark":
            set_theme(theme)
        front()
        there = tabs(f"zone-main-{theme}", main_window(), theme)
        back = tabs(f"zone-main-{theme}-back", main_window(), theme, back=True)
        compare(f"main window, {theme}", there, back, wanted)
        last = [s["name"] for s in there if s["name"] in SWITCHES][-1]
        tab_to(last)
        shot(f"zone-main-{theme}-last-speaker", main_window())
    save_tree("zone-main")
    for theme in ("dark", "light"):
        if theme == "light":
            set_theme(theme)
        open_panel()
        if find("Hide speakers in Upstairs", 1, panel()) is None:
            tab_to("Show speakers in Upstairs")
            key("Return")
            time.sleep(1)
        shot(f"zone-panel-{theme}")
        there = tabs(f"zone-panel-{theme}", panel(), theme)
        back = tabs(f"zone-panel-{theme}-back", panel(), theme, back=True)
        # The panel may name a zone's speaker with its zone.
        met = [s["name"] for s in there]
        here = [f"{n}, in Upstairs" if f"{n}, in Upstairs" in met else f"{n}, Virtual" for n in SPEAKERS]
        compare(f"tray panel, {theme}", there, back, here)
        last = [n for n in met if n in here][-1]
        tab_to(last)
        shot(f"zone-panel-{theme}-last-speaker", panel())
        if theme == "dark":
            save_tree("zone-panel")
        key("Escape")
        record("zone", f"tray panel, {theme}, Escape", pause(lambda: panel() is None, 4), "the panel closes")
    stop("zone")


def clicks():
    """How many real clicks a control takes, before and after the window manager has had the pointer."""
    start(fresh=True)

    def gear(when):
        for i in range(1, 5):
            press("Options")
            if find("Settings…", 1.5) is not None:
                key("Escape")
                time.sleep(0.5)
                break
            shot(f"clicks-{i}-{when.replace(' ', '-')}", main_window())
        else:
            i = "more than 4"
        record("clicks", f"the gear, {when}", i == 1, f"its menu opened at click {i}")

    def switch(when):
        for i in range(1, 5):
            was = on(need("Bedroom, Virtual"))
            press("Bedroom, Virtual")
            if pause(lambda w=was: on(need("Bedroom, Virtual")) != w, 2):
                break
        else:
            i = "more than 4"
        record("clicks", f"a speaker's switch, {when}", i == 1, f"it went over at click {i}")

    def edge(by):
        x, y, w, h = box(main_window())
        drag(x + w // 2, y + h - 4, x + w // 2, y + h - 4 + by)
        time.sleep(1)
        return f"{h} to {box(main_window())[3]} high"

    gear("in a new window")
    print("resize:", edge(-80))
    gear("after a resize by the lower edge")
    gear("once more")
    print("resize:", edge(60))
    switch("after a resize by the lower edge")
    switch("once more")
    x, y, w, _ = box(main_window())
    drag(x + 300, y + 14, x + 260, y + 10)
    time.sleep(1)
    print("moved:", (x, y), "to", box(main_window())[:2])
    gear("after a move by the top row")
    stop("clicks")


for leg in (presets, zones, clicks) if __name__ == "__main__" else ():
    try:
        leg()
    except Exception as error:  # noqa: BLE001 - a stopped leg is a line, the next one still runs
        record(leg.__name__, "leg", False, f"stopped: {type(error).__name__} {error} (line {error.__traceback__.tb_next.tb_lineno if error.__traceback__.tb_next else '?'})")
        try:
            shot(f"stopped-{leg.__name__}")
            save_tree(f"stopped-{leg.__name__}")
        finally:
            state["process"].kill()
            state["process"].wait()
            state["launches"] += 1
            keep(f"stopped-{leg.__name__}")
