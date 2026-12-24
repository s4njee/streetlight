#!/usr/bin/env bash
# Pairing from a notification, the tray icon's menu (UX-2), pairing by a link (TRUST-2) and the setup
# check (UX-1), against `streetlight-host serve` on a hidden desktop with a stand-in for Plasma's
# notifications and tray. Takes about 20 seconds. Needs what hidden-desktop.sh needs, python-gobject
# and release builds of the host and the viewer.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_HIDDEN:-} ]]; then exec ./scripts/hidden-desktop.sh --seconds 100 ./scripts/pair-desk.sh; fi
S=$(mktemp -d /tmp/streetlight-pair.XXXXXXXX)
echo "Artifacts: $S"
export RUST_LOG=info NO_COLOR=1 S
trap 'kill $HP 2>/dev/null || true' EXIT
XDG_CONFIG_HOME="$S/config" timeout 90 ./target/release/streetlight-host serve > "$S/host.log" 2>&1 & HP=$!
timeout 80 python3 - <<'PY'
import json, os, re, subprocess, time, urllib.request
from gi.repository import Gio, GLib
S, failed = os.environ["S"], []
loop, bus = GLib.MainContext.default(), Gio.bus_get_sync(Gio.BusType.SESSION)
notes, closed, items = [], [], []

def check(what, ok):
    print(("ok   " if ok else "FAIL ") + what, flush=True)
    if not ok: failed.append(what)
def until(test, seconds=15):
    end = time.time() + seconds
    while time.time() < end:
        while loop.iteration(False): pass
        value = test()
        if value: return value
        time.sleep(.05)

NOTES = """<node><interface name='org.freedesktop.Notifications'>
<method name='GetCapabilities'><arg type='as' direction='out'/></method>
<method name='Notify'><arg type='s' direction='in'/><arg type='u' direction='in'/><arg type='s' direction='in'/><arg type='s' direction='in'/><arg type='s' direction='in'/><arg type='as' direction='in'/><arg type='a{sv}' direction='in'/><arg type='i' direction='in'/><arg type='u' direction='out'/></method>
<method name='CloseNotification'><arg type='u' direction='in'/></method>
</interface></node>"""
TRAY = """<node><interface name='org.kde.StatusNotifierWatcher'>
<method name='RegisterStatusNotifierItem'><arg type='s' direction='in'/></method>
<property name='IsStatusNotifierHostRegistered' type='b' access='read'/>
<signal name='StatusNotifierHostRegistered'/>
</interface></node>"""
def noted(conn, sender, path, iface, method, args, call):
    if method == "GetCapabilities": call.return_value(GLib.Variant("(as)", (["body", "actions", "inline-reply"],)))
    elif method == "Notify": notes.append(args.unpack()); call.return_value(GLib.Variant("(u)", (len(notes),)))
    else: closed.append(args.unpack()[0]); call.return_value(None)
def tray(conn, sender, path, iface, method, args, call): items.append((sender, args.unpack()[0])); call.return_value(None)
bus.register_object("/org/freedesktop/Notifications", Gio.DBusNodeInfo.new_for_xml(NOTES).interfaces[0], noted, None, None)
bus.register_object("/StatusNotifierWatcher", Gio.DBusNodeInfo.new_for_xml(TRAY).interfaces[0], tray, lambda *_: GLib.Variant("b", True), None)
for name in ["org.freedesktop.Notifications", "org.kde.StatusNotifierWatcher"]: Gio.bus_own_name_on_connection(bus, name, 0, None, None)

page = "http://127.0.0.1:47990"
token_file = os.environ["XDG_RUNTIME_DIR"] + "/streetlight/token"
check("the host runs", until(lambda: os.path.exists(token_file), 20))
def api(path, body=None, method=None):
    request = urllib.request.Request(page + path, None if body is None else json.dumps(body).encode(), {"X-Streetlight-Token": open(token_file).read().strip(), "Content-Type": "application/json"}, method=method)
    with urllib.request.urlopen(request, timeout=10) as reply:
        text = reply.read()
        return json.loads(text) if text else None
def viewer(name, where, seconds="1"):
    out = open(f"{S}/{name}.log", "w")
    return subprocess.Popen(["./target/release/streetlight-client", where, "--no-input", "--no-audio", "--dump", "/dev/null", "--size", "1280x720", "--seconds", seconds],
        env={**os.environ, "XDG_CONFIG_HOME": f"{S}/{name}", "SL_CLIENT_NAME": name}, stdout=out, stderr=out)
def answer(signal, value): bus.emit_signal(None, "/org/freedesktop/Notifications", "org.freedesktop.Notifications", signal, GLib.Variant("(us)", (len(notes), value)))
def pin(name): return until(lambda: re.search(r"PIN: (\d{4})", open(f"{S}/{name}.log").read()))

setup = {c["name"]: c for c in api("/api/setup")}
check("the setup check sees the GPU and sound", setup["GPU"]["state"] == "good" and setup["Sound"]["state"] == "good")
check("the tray icon is there", until(lambda: items))

first = viewer("Tablet", "127.0.0.1")
code = pin("Tablet")
check("a new device shows a notification", until(lambda: notes) and "Tablet wants to pair" in notes[0][3])
check("it takes a reply", "inline-reply" in notes[0][5] and "x-kde-reply-placeholder-text" in notes[0][6])
answer("NotificationReplied", code[1])
device = until(lambda: api("/api/status")["clients"])
check("the PIN in the reply pairs it, to see and hear only", device and not device[0]["permissions"]["control"] and device[0]["permissions"]["view"])
check("the notification goes", until(lambda: 1 in closed))
until(lambda: first.poll() is not None)
second = viewer("Phone", "127.0.0.1")
pin("Phone")
until(lambda: len(notes) > 1)
answer("ActionInvoked", "deny")
check("Deny refuses", until(lambda: second.poll() is not None) and len(api("/api/status")["clients"]) == 1)

made = api("/api/invite", {"control": True, "keep_secs": 3600})
check("a pairing code is made", made["link"].startswith("streetlight://pair?") and made["path"].startswith("M4,4"))
# The viewer in this network of its own reaches only this address.
local = re.sub(r"&a=[^&]*", "", made["link"]) + "&a=127.0.0.1:47800"
third = viewer("Scanner", local, "12")
devices = until(lambda: [d for d in api("/api/status")["clients"] if d["name"] == "Scanner"])
check("its link pairs without a PIN, with control and an end", devices and devices[0]["permissions"]["control"] and devices[0]["expires_at"])
check("and is used up", api("/api/status")["status"]["invitation"] is None and len(notes) == 2)
check("it streams", until(lambda: api("/api/status")["status"]["client"] == "Scanner"))

# With the viewer connected, the menu offers to disconnect it.
sender = items[0][0]
def call(path, iface, method, args, kind=None): return bus.call_sync(sender, path, iface, method, args, kind and GLib.VariantType(kind), 0, 5000, None)
def prop(name): return call("/StatusNotifierItem", "org.freedesktop.DBus.Properties", "Get", GLib.Variant("(ss)", ("org.kde.StatusNotifierItem", name)), "(v)").unpack()[0]
def menu():
    layout = call(prop("Menu"), "com.canonical.dbusmenu", "GetLayout", GLib.Variant("(iias)", (0, -1, [])), "(u(ia{sv}av))").unpack()[1]
    return {item[1]["label"]: item[0] for item in layout[2] if "label" in item[1]}
def click(label): call(prop("Menu"), "com.canonical.dbusmenu", "Event", GLib.Variant("(isvu)", (menu()[label], "clicked", GLib.Variant("i", 0), 0)))
check("the tray names the viewer", until(lambda: "Scanner is connected" in menu(), 6))
check("and is active", prop("Status") == "Active")
click("Disconnect")
check("Disconnect ends the stream", until(lambda: api("/api/status")["status"]["client"] is None))
third.kill()
click("Pause sharing")
check("Pause sharing pauses", until(lambda: "Resume sharing" in menu(), 6) and api("/api/status")["sharing"] is False)
click("Resume sharing")
check("and resumes", until(lambda: "Pause sharing" in menu(), 6))
print("FAILED" if failed else "PASS")
raise SystemExit(bool(failed))
PY
