#!/usr/bin/env python3
"""Counts, on Wayland, the clicks the gear takes right after the window was
resized by its lower edge or moved by its top row, in the session
linux_by_hand.sh made with the compositor WAYLAND_UNDER names: labwc, GNOME's
mutter or KDE's kwin_wayland. The pointer is the one each offers programs that
control it from afar. Wayland tells no program where its window is, so the place
comes from the pointer's place on the screen and on the window, which the app's
own record of its Wayland traffic has. That record also says whether the
button's release after a drag ever reached the app.

    wayland_clicks.py <audiosync> <work folder>
"""

import collections
import os
import re
import socket
import struct
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import linux_by_hand as hand  # noqa: E402
from linux_by_hand import WORK, box, find, need, pause, record  # noqa: E402
from gi.repository import Gio, GLib  # noqa: E402
from PIL import Image, ImageChops  # noqa: E402

TOP_ROW = 24
TIMES = int(os.environ.get("WAYLAND_TIMES", "30"))
LEFT, RIGHT = 0x110, 0x111
UNDER = os.environ.get("WAYLAND_UNDER", "labwc")
SCREEN = 1600, 1000
RECORD = os.path.join(WORK, "session", "app.out")


class Wire:
    """A client on Wayland's wire format: object, opcode, size, arguments."""

    def __init__(self, interface, version=1):
        self.wire = socket.socket(socket.AF_UNIX)
        self.wire.settimeout(10)
        self.wire.connect(os.path.join(os.environ["XDG_RUNTIME_DIR"], os.environ["WAYLAND_DISPLAY"]))
        self.last = 2
        self.names = {}
        self.send(1, 1, 2)  # wl_display.get_registry
        self.done()
        if interface not in self.names:
            raise RuntimeError(f"{UNDER} offers no {interface}, only {sorted(self.names)}")
        self.last += 1
        self.id = self.last
        self.send(2, 0, self.names[interface], interface, version, self.id)  # wl_registry.bind

    def send(self, what, opcode, *arguments):
        body = b""
        for one in arguments:
            if isinstance(one, str):
                text = one.encode() + b"\0"
                body += struct.pack("<I", len(text)) + text.ljust((len(text) + 3) // 4 * 4, b"\0")
            else:
                body += struct.pack("<i" if one < 0 else "<I", one)
        self.wire.sendall(struct.pack("<IHH", what, opcode, 8 + len(body)) + body)

    def take(self, count):
        out = b""
        while len(out) < count:
            more = self.wire.recv(count - len(out))
            if not more:
                raise RuntimeError("the compositor closed the pointer's connection")
            out += more
        return out

    def done(self):
        """wl_display.sync: comes back once the compositor has handled everything before it."""
        self.last += 1
        self.send(1, 0, self.last)
        while True:
            what, opcode, size = struct.unpack("<IHH", self.take(8))
            body = self.take(size - 8)
            if what == 1 and opcode == 0:
                raise RuntimeError(f"the compositor refused: {body[12:].decode(errors='replace')}")
            if what == 2 and opcode == 0:
                name, length = struct.unpack("<II", body[:8])
                self.names[body[8:8 + length - 1].decode()] = name
            if what == self.last:
                return


class LabwcPointer(Wire):
    """wlr-virtual-pointer-unstable-v1."""

    def __init__(self):
        super().__init__("zwlr_virtual_pointer_manager_v1")
        manager = self.id
        self.last += 1
        self.id = self.last
        self.send(manager, 0, 0, self.id)  # create_virtual_pointer, on the seat there is
        self.done()

    def now(self):
        return int(time.monotonic() * 1000) & 0xFFFFFFFF

    def to(self, x, y):
        self.at = int(x), int(y)
        self.send(self.id, 1, self.now(), *self.at, *SCREEN)
        self.send(self.id, 4)
        self.done()

    def button(self, down, which=LEFT):
        self.send(self.id, 2, self.now(), which, int(down))
        self.send(self.id, 4)
        self.done()


class KwinPointer(Wire):
    """org_kde_kwin_fake_input, which KDE Connect's remote pointer uses."""

    def __init__(self):
        super().__init__("org_kde_kwin_fake_input", 4)
        self.send(self.id, 0, "AudioSync by hand", "counting clicks")  # authenticate
        self.by(-9999, -9999)
        self.at = 0, 0

    def by(self, x, y):
        self.send(self.id, 1, x * 256, y * 256)
        self.done()

    def to(self, x, y):
        was, self.at = self.at, (int(x), int(y))
        self.by(self.at[0] - was[0], self.at[1] - was[1])

    def button(self, down, which=LEFT):
        self.send(self.id, 2, which, int(down))
        self.done()

    def key(self, code, down):
        self.send(self.id, 10, code, int(down))
        self.done()


class MutterPointer:
    """The pointer GNOME's remote desktop moves, over the session bus."""

    def __init__(self):
        self.bus = Gio.bus_get_sync(Gio.BusType.SESSION)
        self.session = "/org/gnome/Mutter/RemoteDesktop"
        self.session = self.ask("org.gnome.Mutter.RemoteDesktop", "CreateSession")[0]
        self.tell("Start")
        self.tell("NotifyPointerMotionRelative", "(dd)", -9999, -9999)
        self.at = 0, 0

    def ask(self, interface, method, arguments=None):
        return self.bus.call_sync("org.gnome.Mutter.RemoteDesktop", self.session, interface, method, arguments, None, Gio.DBusCallFlags.NONE, 10000).unpack()

    def tell(self, method, kind=None, *arguments):
        self.ask("org.gnome.Mutter.RemoteDesktop.Session", method, GLib.Variant(kind, arguments) if kind else None)

    def to(self, x, y):
        was, self.at = self.at, (int(x), int(y))
        self.tell("NotifyPointerMotionRelative", "(dd)", self.at[0] - was[0], self.at[1] - was[1])

    def button(self, down, which=LEFT):
        self.tell("NotifyPointerButton", "(ib)", which, down)

    def key(self, code, down):
        self.tell("NotifyKeyboardKeycode", "(ub)", code, down)


def grab():
    """The screen; only labwc lets another program take it."""
    if UNDER != "labwc":
        return Image.new("RGB", SCREEN)
    path = os.path.join(os.environ["TMPDIR"], "screen.png")
    subprocess.run(["grim", path], check=True)
    return Image.open(path).convert("RGB")


def on_window():
    """The pointer's place on the window by the app's record, or None beside it."""
    with open(RECORD, "rb") as lines:
        lines.seek(max(0, os.path.getsize(RECORD) - 400_000))
        said = re.findall(rb"wl_pointer[@#]\d+\.(enter|motion|leave)\(([^)]*)\)", lines.read())
    if not said or said[-1][0] == b"leave":
        return None
    x, y = said[-1][1].decode().split(", ")[-2:]
    return round(float(x)), round(float(y))


def place():
    """The window on the screen, while the pointer is over it: x, y, width, height."""
    time.sleep(0.2)
    local = on_window()
    if local is None:
        raise RuntimeError(f"the pointer at {pointer.at} is not over the window")
    _, _, w, h = box(hand.main_window())
    return pointer.at[0] - local[0], pointer.at[1] - local[1], w, h


def look_for_window():
    for y in range(100, SCREEN[1], 150):
        for x in range(100, SCREEN[0], 150):
            pointer.to(x, y)
            time.sleep(0.1)
            if on_window():
                return
    raise RuntimeError("the pointer found no window on the screen")


def click(which=LEFT):
    pointer.button(True, which)
    time.sleep(0.1)
    pointer.button(False, which)


def slide(x, y, by_x, by_y):
    pointer.to(x, y)
    time.sleep(0.15)
    pointer.button(True)
    time.sleep(0.1)
    for i in range(1, 11) if by_x or by_y else ():
        pointer.to(x + by_x * i // 10, y + by_y * i // 10)
        time.sleep(0.03)
    time.sleep(0.15)
    pointer.button(False)


def gear_opens():
    """One held click opens the gear's menu; a second one closes it again."""
    click()
    if find("Settings…", 0.8) is None:
        return False
    click()
    if not pause(lambda: find("Settings…", 0) is None, 2):
        raise RuntimeError("the gear's menu stays open")
    return True


def over_gear(at):
    pointer.to(at[0] + gear[0], at[1] + gear[1])


def cell(do, times=TIMES, most=3):
    plain = real = 0
    took = collections.Counter()
    for i in range(times):
        x, y, w, h = was = place()
        over_gear(was)
        time.sleep(0.3)
        plain += gear_opens()
        # There and back, so the window stays about where it started.
        way = -1 if i % 2 else 1
        by = {"resize": (0, -60 * way), "move": (40 * way, 20 * way)}.get(do, (0, 0))
        slide(*((x + w // 2, y + h - edge) if do == "resize" else (x + 300, y + TOP_ROW)), *by)
        over_gear((x + by[0], y + by[1]) if do == "move" else was)
        now = place()
        moved = [b - a for a, b in zip(was, now, strict=True)]
        real += all(abs(a - b) <= 3 for a, b in zip(moved, (0, 0, 0, by[1]) if do == "resize" else (*by, 0, 0), strict=True))
        over_gear(now)
        count = next((n for n in range(1, most + 1) if gear_opens()), 0)
        took[count or f"none of {most}"] += 1
        if count != 1 and took[1] == i:
            grab().save(os.path.join(WORK, f"{do.split()[0]}-{i + 1}.png"))
        print(do, i + 1, "window", was, "to", now, "click that counted", count, flush=True)
        if count != 1:
            for _ in range(2):
                click(RIGHT)
                time.sleep(0.2)
    lost = sum((n - 1 if isinstance(n, int) else most) * v for n, v in took.items())
    what = {"resize": "really changed its size", "move": "really moved"}.get(do, "stayed where it was")
    record(UNDER, do, took[1] == real == times,
           f"the first click counted {took[1]} of {times}; the click that counted: {', '.join(f'{k} ({v}x)' for k, v in took.items())}; {lost} clicks lost; "
           f"the window {what} {real} of {times}; control, a click before it: {plain} of {times}")


def menus_asked():
    with open(RECORD, "rb") as lines:
        return lines.read().count(b"show_window_menu(")


def help_for_lost_clicks(times=5):
    """What the changelog tells somebody to do whose clicks a move has ended: one right click, or quit and open again."""
    def dead(i):
        x, y, w, h = was = place()
        by = (-40, -20) if i % 2 else (40, 20)
        slide(x + 300, y + TOP_ROW, *by)
        over_gear((x + by[0], y + by[1]))
        at = place()
        over_gear(at)
        return at, not gear_opens()

    turn = 0
    for spot in ("the top row", "a speaker", "an empty spot"):
        lost = 0
        took = collections.Counter()
        asked = menus_asked()
        for _ in range(times):
            at, was_dead = dead(turn)
            turn += 1
            lost += was_dead
            pointer.to(*{"the top row": (at[0] + 300, at[1] + TOP_ROW), "a speaker": (at[0] + speaker[0], at[1] + speaker[1]),
                         "an empty spot": (at[0] + 120, at[1] + at[3] - 60)}[spot])
            time.sleep(0.3)
            click(RIGHT)
            time.sleep(0.7)
            over_gear(at)
            time.sleep(0.3)
            count = next((n for n in range(1, 4) if gear_opens()), 0)
            took[count or "none of 3"] += 1
            if not count:
                for _ in range(2):
                    click(RIGHT)
                    time.sleep(0.2)
        record(UNDER, f"one right click on {spot}", took[1] == lost == times,
               f"dead before it {lost} of {times}; the left click that counted: {', '.join(f'{k} ({v}x)' for k, v in took.items())}; "
               f"the desktop's window menu asked for {menus_asked() - asked} times")
    lost = ended = back = 0
    for _ in range(times):
        lost += dead(turn)[1]
        turn += 1
        for code, down in ((29, True), (16, True), (16, False), (29, False)):  # Ctrl+Q
            pointer.key(code, down)
            time.sleep(0.05)
        process = hand.state["process"]
        try:
            ended += process.wait(10) == 0
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
        with open(RECORD, "ab") as lines:
            lines.write(b"\nwl_pointer#0.leave(ended)\n")
        os.environ["WAYLAND_DEBUG"] = "1"
        hand.start()
        del os.environ["WAYLAND_DEBUG"]
        look_for_window()
        over_gear(place())
        time.sleep(0.3)
        back += gear_opens()
    record(UNDER, "quit with Ctrl+Q and opened again", lost == ended == back == times,
           f"dead before it {lost} of {times}; it really ended {ended} of {times}; the first click counted {back} of {times}")


def window_menu(times=3):
    """A right click on the top row: the desktop's own window menu, and the click that counts after it is closed."""
    opened = after = 0
    for i in range(times):
        x, y, w, h = was = place()
        pointer.to(x + 300, y + TOP_ROW)
        time.sleep(0.5)
        before = grab()
        click(RIGHT)
        time.sleep(0.5)
        picture = grab()
        changed = ImageChops.difference(before, picture).getbbox()
        opened += bool(changed) and changed[2] - changed[0] > 40 and changed[3] - changed[1] > 40
        if i == 0:
            picture.save(os.path.join(WORK, "window-menu.png"))
        # Beside the window, which closes the menu.
        pointer.to(3, 3)
        click()
        time.sleep(0.4)
        over_gear(was)
        time.sleep(0.3)
        after += gear_opens()
    record(UNDER, "right click on the top row", opened == after == times, f"a menu opened {opened} of {times}; the click after it counted {after} of {times}")


def answers():
    """What the compositor sent the app after each drag it asked for, up to the next press."""
    after, seen = None, collections.Counter()
    with open(RECORD, encoding="utf-8", errors="replace") as lines:
        for line in lines:
            asked = re.search(r"xdg_toplevel[@#]\d+\.(move|resize)\(", line)
            got = re.search(r"wl_pointer[@#]\d+\.(enter|leave|button)\(([^)]*)\)", line)
            if after is not None and (asked or (got and got[1] == "button" and got[2].endswith("1"))):
                seen[", ".join(after) or "nothing"] += 1
                after = None
            if asked:
                after = [f"{asked[1]} asked"]
            elif after is not None and got:
                after.append("the release" if got[1] == "button" else got[1])
    return seen


if __name__ == "__main__":
    hand.grab, hand.front = grab, lambda: None
    # The tray panel stays closed here, and xdotool can't ask Wayland.
    hand.drawn = lambda title: False
    try:
        pointer = {"labwc": LabwcPointer, "mutter": MutterPointer, "gnome-shell": MutterPointer, "kwin": KwinPointer}[UNDER]()
        os.environ["WAYLAND_DEBUG"] = "1"
        hand.start(fresh=True)
        del os.environ["WAYLAND_DEBUG"]
        window, button = box(hand.main_window()), box(need("Options"))
        gear = (button[0] - window[0] + button[2] // 2, button[1] - window[1] + button[3] // 2)
        look_for_window()
        first = place()
        grab().save(os.path.join(WORK, "start.png"))
        print("window", first, "gear", gear, flush=True)
        if os.environ.get("WAYLAND_ONLY") == "help":
            volume = box(need("Desk Speaker volume"))
            speaker = (volume[0] - window[0] + volume[2] * 6 // 10, volume[1] - window[1] + volume[3] // 2 - 21)
            help_for_lost_clicks()
            raise SystemExit
        for edge in (4, 2, 1, 6, 9, 12):
            over_gear(first)
            x, y, w, h = place()
            slide(x + w // 2, y + h - edge, 0, -60)
            over_gear(first)
            shorter = h - place()[3]
            for _ in range(2):
                click(RIGHT)
                time.sleep(0.2)
            if shorter > 20:
                x, y, w, h = place()
                slide(x + w // 2, y + h - edge, 0, 60)
                over_gear(first)
                for _ in range(2):
                    click(RIGHT)
                    time.sleep(0.2)
                break
        else:
            raise RuntimeError("no edge that resizes the window")
        print("edge", edge, "px in", flush=True)
        for name in ("resize", "move", "press on the top row without moving"):
            cell(name)
        if UNDER == "labwc":
            window_menu()
        asked = answers()
        record(UNDER, "what came back after each drag the app asked for", bool(asked), "; ".join(f"{what} ({count}x)" for what, count in asked.items()) or "no request in its record")
    except Exception as error:  # noqa: BLE001 - what was counted stays, and the picture says where it stopped
        record(UNDER, "leg", False, f"stopped: {type(error).__name__} {error} (line {error.__traceback__.tb_lineno})")
        grab().save(os.path.join(WORK, "stopped.png"))
    finally:
        if hand.state["process"] and hand.state["process"].poll() is None:
            hand.state["process"].terminate()
            hand.state["process"].wait(10)
        hand.keep(UNDER)
