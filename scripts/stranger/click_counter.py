#!/usr/bin/env python3
"""An ordinary GTK window with a header bar of its own, which GTK moves and
resizes through the window manager as AudioSync does. It writes a line for each
click its button takes, for lost_clicks.py to compare with.

    click_counter.py <file for the clicks>
"""

import sys

import gi

gi.require_version("Gtk", "3.0")
from gi.repository import Gtk  # noqa: E402

out = open(sys.argv[1], "a", buffering=1, encoding="utf-8")
window = Gtk.Window(title="Click counter", default_width=600, default_height=460)
window.set_titlebar(Gtk.HeaderBar(title="Click counter", show_close_button=True))
button = Gtk.Button(label="Count", halign=Gtk.Align.CENTER, valign=Gtk.Align.START, margin_top=40)
button.connect("clicked", lambda _: out.write("clicked\n"))
window.add(button)
window.connect("destroy", Gtk.main_quit)
window.show_all()
Gtk.main()
