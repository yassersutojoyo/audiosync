#!/usr/bin/env python3
"""Counts, on Wayland, the clicks the gear takes right after the window was
resized by its lower edge or moved by its top row, in the session
linux_by_hand.sh made with labwc. The pointer is a virtual one the compositor
offers (wlr-virtual-pointer-unstable-v1), and the window's place comes from
pictures of the screen, since Wayland tells no program where its window is. The
app's own record of what it asked the compositor and got back says whether the
button's release after a drag ever reached it.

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
from PIL import Image, ImageChops  # noqa: E402

TOP_ROW = 24
TIMES = int(os.environ.get("WAYLAND_TIMES", "30"))
LEFT, RIGHT = 0x110, 0x111


class Pointer:
    """The virtual pointer over Wayland's wire format: object, opcode, size, arguments."""

    def __init__(self, size):
        self.size = size
        self.wire = socket.socket(socket.AF_UNIX)
        self.wire.settimeout(10)
        self.wire.connect(os.path.join(os.environ["XDG_RUNTIME_DIR"], os.environ["WAYLAND_DISPLAY"]))
        self.last = 2
        self.names = {}
        self.send(1, 1, 2)  # wl_display.get_registry
        self.done()
        name, kind = self.names["zwlr_virtual_pointer_manager_v1"], b"zwlr_virtual_pointer_manager_v1\0"
        manager, self.id = self.last + 1, self.last + 2
        self.last += 2
        self.send(2, 0, name, len(kind), kind.ljust((len(kind) + 3) // 4 * 4, b"\0"), 1, manager)  # wl_registry.bind
        self.send(manager, 0, 0, self.id)  # create_virtual_pointer, on the seat there is
        self.done()

    def send(self, what, opcode, *arguments):
        body = b"".join(a if isinstance(a, bytes) else struct.pack("<I", a) for a in arguments)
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

    def now(self):
        return int(time.monotonic() * 1000) & 0xFFFFFFFF

    def to(self, x, y):
        self.send(self.id, 1, self.now(), int(x), int(y), *self.size)
        self.send(self.id, 4)
        self.done()

    def button(self, down, which=LEFT):
        self.send(self.id, 2, self.now(), which, int(down))
        self.send(self.id, 4)
        self.done()


def grab():
    path = os.path.join(os.environ["TMPDIR"], "screen.png")
    subprocess.run(["grim", path], check=True)
    return Image.open(path).convert("RGB")


def lit(picture):
    """The first and one past the last row the window fills; the pointer, which the pictures show too, fills none."""
    wide, data = picture.width, picture.tobytes()
    rows = [y for y in range(picture.height) if data[y * wide:(y + 1) * wide].count(255) > 300]
    return rows[0], rows[-1] + 1


def place():
    """The window on the empty black screen: x, y, width, height."""
    picture = grab().convert("L").point(lambda v: 255 if v > 24 else 0)
    top, bottom = lit(picture)
    left, right = lit(picture.transpose(Image.Transpose.TRANSPOSE))
    return left, top, right - left, bottom - top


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
    record("labwc", do, took[1] == real == times,
           f"the first click counted {took[1]} of {times}; the click that counted: {', '.join(f'{k} ({v}x)' for k, v in took.items())}; {lost} clicks lost; "
           f"the window {what} {real} of {times}; control, a click before it: {plain} of {times}")


def window_menu(times=3):
    """A right click on the top row: the desktop's own window menu, and the click that counts after it is closed."""
    opened = after = 0
    for i in range(times):
        x, y, w, h = place()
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
        over_gear(place())
        time.sleep(0.3)
        after += gear_opens()
    record("labwc", "right click on the top row", opened == after == times, f"a menu opened {opened} of {times}; the click after it counted {after} of {times}")


def answers():
    """What the compositor sent the app after each drag it asked for, up to the next press."""
    after, seen = None, collections.Counter()
    with open(os.path.join(WORK, "session", "app.out"), encoding="utf-8", errors="replace") as lines:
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


hand.grab, hand.front = grab, lambda: None
# The tray panel stays closed here, and xdotool can't ask Wayland.
hand.drawn = lambda title: False
size = grab().size
pointer = Pointer(size)
try:
    os.environ["WAYLAND_DEBUG"] = "1"
    hand.start(fresh=True)
    del os.environ["WAYLAND_DEBUG"]
    window, button = box(hand.main_window()), box(need("Options"))
    gear = (button[0] - window[0] + button[2] // 2, button[1] - window[1] + button[3] // 2)
    first = place()
    grab().save(os.path.join(WORK, "start.png"))
    print("screen", size, "window", first, "by its own word", window, "gear", gear, flush=True)
    for edge in (4, 2, 1, 6, 9, 12):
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
    window_menu()
    asked = answers()
    record("labwc", "what came back after each drag the app asked for", bool(asked), "; ".join(f"{what} ({count}x)" for what, count in asked.items()) or "no request in its record")
except Exception as error:  # noqa: BLE001 - what was counted stays, and the picture says where it stopped
    record("labwc", "leg", False, f"stopped: {type(error).__name__} {error} (line {error.__traceback__.tb_lineno})")
    grab().save(os.path.join(WORK, "stopped.png"))
finally:
    if hand.state["process"] and hand.state["process"].poll() is None:
        hand.state["process"].terminate()
        hand.state["process"].wait(10)
    hand.keep("labwc")
