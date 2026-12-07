#!/usr/bin/env python3
"""A fullscreen GTK 4 window that logs what reaches it, for the headless input test.

Each line of stdout is one event: `READY` once the window is on screen, `ACTIVE True`, `PRESS <button> <clicks> <x> <y>`,
`SCROLL <dx> <dy> <unit>`, `KINETIC <vx> <vy>`, `SCROLLEND`, `KEY <keycode> <keyval> <state>` and
`TEXT <repr of the whole text>`. It quits after the seconds given as its argument (default 30).
"""
import sys

import gi

gi.require_version("Gtk", "4.0")
from gi.repository import GLib, Gtk  # noqa: E402


def log(*parts):
    print(*parts, flush=True)


def activate(app):
    win = Gtk.ApplicationWindow(application=app, title="Sill input probe")
    view = Gtk.TextView()
    buf = view.get_buffer()
    buf.connect("changed", lambda b: log("TEXT", repr(b.get_text(b.get_start_iter(), b.get_end_iter(), False))))
    scroller = Gtk.ScrolledWindow()
    scroller.set_child(view)
    win.set_child(scroller)

    click = Gtk.GestureClick(button=0)
    click.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
    click.connect("pressed", lambda g, n, x, y: log("PRESS", g.get_current_button(), n, round(x), round(y)))
    win.add_controller(click)

    flags = Gtk.EventControllerScrollFlags.BOTH_AXES | Gtk.EventControllerScrollFlags.KINETIC
    scroll = Gtk.EventControllerScroll(flags=flags)
    scroll.connect("scroll", lambda c, dx, dy: log("SCROLL", round(dx, 1), round(dy, 1), int(c.get_unit())) or False)
    scroll.connect("decelerate", lambda c, vx, vy: log("KINETIC", round(vx), round(vy)))
    scroll.connect("scroll-end", lambda c: log("SCROLLEND"))
    win.add_controller(scroll)

    keys = Gtk.EventControllerKey()
    keys.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
    keys.connect("key-pressed", lambda c, kv, kc, st: log("KEY", kc, hex(kv), int(st)) or False)
    win.add_controller(keys)

    win.connect("notify::is-active", lambda w, p: log("ACTIVE", w.is_active()))
    win.connect("map", lambda w: GLib.timeout_add(300, lambda: log("READY") or False))
    win.fullscreen()
    win.present()
    view.grab_focus()
    GLib.timeout_add_seconds(int(sys.argv[1]) if len(sys.argv) > 1 else 30, app.quit)


app = Gtk.Application(application_id="io.github.shinben0327.SillLinux.InputProbe")
app.connect("activate", activate)
app.run([])
