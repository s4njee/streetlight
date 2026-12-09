"""Focus and input target for desktop_lab's isolated headless Gamescope session."""
import math
import time

import gi

gi.require_version("Gtk", "4.0")
from gi.repository import Gio, GLib, Gtk  # noqa: E402


def activate(app):
    window = Gtk.ApplicationWindow(application=app, title="Streetlight isolated input probe")
    area = Gtk.DrawingArea(focusable=True)

    def draw(_widget, cr, width, height):
        cr.set_source_rgb(0.08, 0.11, 0.16)
        cr.paint()
        cr.set_source_rgb(0.97, 0.64, 0.12)
        cr.rectangle(width * (0.45 + math.sin(time.monotonic() * 2) * 0.25), height * 0.33,
                     width * 0.08, height * 0.28)
        cr.fill()

    area.set_draw_func(draw)
    GLib.timeout_add(16, lambda: (area.queue_draw(), True)[1])
    keys = Gtk.EventControllerKey()
    keys.connect("key-pressed", lambda _e, _k, code, _s: (print("KEY_DOWN", code - 8, flush=True), True)[1])
    keys.connect("key-released", lambda _e, _k, code, _s: print("KEY_UP", code - 8, flush=True))
    area.add_controller(keys)
    click = Gtk.GestureClick(button=0)
    click.connect("pressed", lambda _e, _n, x, y: print("BUTTON_DOWN", round(x), round(y), flush=True))
    click.connect("released", lambda _e, _n, x, y: print("BUTTON_UP", round(x), round(y), flush=True))
    area.add_controller(click)
    move = Gtk.EventControllerMotion()
    move.connect("motion", lambda _e, x, y: print("POINTER", round(x), round(y), flush=True))
    area.add_controller(move)
    scroll = Gtk.EventControllerScroll(flags=Gtk.EventControllerScrollFlags.BOTH_AXES)
    scroll.connect("scroll", lambda _e, x, y: (print("SCROLL", x, y, flush=True), True)[1])
    area.add_controller(scroll)
    window.set_child(area)
    window.connect("notify::is-active", lambda w, _p: print("ACTIVE", w.is_active(), flush=True))
    window.fullscreen()
    window.present()
    area.grab_focus()


if __name__ == "__main__":
    application = Gtk.Application(application_id="dev.streetlight.IsolatedMacProbe",
                                  flags=Gio.ApplicationFlags.NON_UNIQUE)
    application.connect("activate", activate)
    application.run([])
