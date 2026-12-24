#!/usr/bin/env bash
# The host page's web API against `streetlight-host serve`: status, PIN, chat, the file
# room, settings and device grants, while a viewer streams. Runs itself in a private network
# namespace, so it can run beside an installed host. Opens no file picker and sends no input.
# Needs a KDE Wayland session and a release build. Run it as `scripts/hidden-desktop.sh
# scripts/web-api.sh`: the host has to hear from a lock screen that the PC isn't locked (DESK-13).
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_IN_NETNS:-} ]]; then
    run=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
    display=${WAYLAND_DISPLAY:-wayland-0}
    [[ $display == /* ]] || display="$run/$display"
    export SL_IN_NETNS=1 SL_RUN="$run" SL_DISPLAY="$display"
    exec timeout 150 unshare -rn "$0" "$@"
fi
ip link set lo up
S=$(mktemp -d /tmp/streetlight-api.XXXXXXXX)
export XDG_CONFIG_HOME="$S/config" WAYLAND_DISPLAY="$SL_DISPLAY" PIPEWIRE_RUNTIME_DIR="$SL_RUN"
export XDG_RUNTIME_DIR="$S/runtime" RUST_LOG=info NO_COLOR=1
mkdir -m700 "$XDG_RUNTIME_DIR"
HP= CP=
cleanup() { for p in "$CP" "$HP"; do [[ -n $p ]] && { kill "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true; }; done; }
trap cleanup EXIT
echo "Artifacts: $S"
timeout 90 ./target/release/streetlight-host serve > "$S/host.log" 2>&1 & HP=$!
for _ in {1..150}; do [[ -f "$XDG_RUNTIME_DIR/streetlight/token" ]] && break; kill -0 "$HP" || { cat "$S/host.log"; exit 1; }; sleep .1; done
# Pair with a short stream, grant chat and files, then stream again for the checks.
timeout 40 ./target/release/streetlight-client 127.0.0.1 --windowed --no-input --no-audio --dump "$S/video.hevc" --seconds 3 --size 1920x1080 --fps 60 --bitrate 30000 --report json --report json > "$S/video.log" 2>&1 & CP=$!
for _ in {1..100}; do
    pin=$(sed -n 's/.*Pairing PIN: \([0-9]\{4\}\).*/\1/p' "$S/video.log" | head -1)
    if [[ -n $pin ]] && ./target/release/streetlight-host pair "$pin" --control | grep -q 'PIN accepted'; then break; fi
    kill -0 "$CP"; sleep .1
done
for _ in {1..120}; do grep -q '^stream:' "$S/video.log" && break; kill -0 "$CP" || { cat "$S/video.log" "$S/host.log"; exit 1; }; sleep .1; done
wait "$CP"; CP=
python3 - "$XDG_RUNTIME_DIR/streetlight/token" <<'PY'
import json, sys, urllib.request
token = open(sys.argv[1]).read().strip()
def call(method, path, body=None):
    req = urllib.request.Request("http://127.0.0.1:47990" + path, method=method, data=None if body is None else json.dumps(body).encode(),
        headers={"content-type": "application/json", "x-streetlight-token": token})
    with urllib.request.urlopen(req) as r: raw = r.read(); return json.loads(raw) if raw else None
dev = call("GET", "/api/status")["clients"][0]
call("PUT", "/api/clients/" + dev["fingerprint"], {**dev["permissions"], "chat": True, "file_send": True, "file_receive": True})
print("granted:", call("GET", "/api/status")["clients"][0]["permissions"])
PY
timeout 40 ./target/release/streetlight-client 127.0.0.1 --windowed --no-input --no-audio --dump "$S/video2.hevc" --seconds 20 --size 1920x1080 --fps 60 --bitrate 30000 --report json > "$S/video2.log" 2>&1 & CP=$!
for _ in {1..120}; do grep -q '^stream:' "$S/video2.log" && break; kill -0 "$CP" || { cat "$S/video2.log" "$S/host.log"; exit 1; }; sleep .1; done
sleep 1
python3 - "$XDG_RUNTIME_DIR/streetlight/token" <<'PY'
import json, sys, urllib.request, urllib.error
token = open(sys.argv[1]).read().strip()
def call(method, path, body=None, auth=True):
    req = urllib.request.Request("http://127.0.0.1:47990" + path, method=method,
        data=None if body is None else json.dumps(body).encode(),
        headers={"content-type": "application/json", **({"x-streetlight-token": token} if auth else {})})
    try:
        with urllib.request.urlopen(req) as r:
            raw = r.read()
            return r.status, (json.loads(raw) if raw else None)
    except urllib.error.HTTPError as e:
        return e.code, None
def check(what, ok):
    print(("ok   " if ok else "FAIL ") + what)
    if not ok: sys.exit(1)
code, s = call("GET", "/api/status")
st, dev = s["status"], s["clients"][0]
check("status: streaming, chat and file rooms", st["streaming"] and st["chat_room"] and st["files_room"] and s["files_available"])
check("new device has controllers and apps", dev["gamepad"] and dev["apps"] and "certificate_der" not in dev)
check("grants offered: " + json.dumps(s["grants"]), s["grants"]["gamepad"] and s["grants"]["apps"])
check("mutation without the token refused", call("POST", "/api/sharing", {"enabled": True}, auth=False)[0] in (401, 403))
code, reply = call("POST", "/api/chat", {"room": st["chat_room"], "action": {"Post": "hello from the host"}})
check(f"host chat posts: {reply}", code == 200 and "Posted" in reply)
code, reply = call("POST", "/api/chat", {"room": st["chat_room"], "action": {"Since": 0}})
check("host chat reads back", code == 200 and any(m.get("text") == "hello from the host" for m in reply["Page"]))
code, reply = call("POST", "/api/files", {"action": "status", "room": st["files_room"]})
check(f"file room status: {reply}", code == 200 and reply["status"]["room"] == st["files_room"])
code, settings = call("GET", "/api/settings")
check("settings read", code == 200 and "render_node" in settings)
code, reply = call("PUT", "/api/settings", {**settings, "rc_mode": "CBR"})
check(f"rate control applies without a restart: {reply}", code == 200 and reply["restart"] is False)
code, reply = call("PUT", "/api/settings", {**settings, "max_bitrate_kbps": settings["max_bitrate_kbps"] + 1000})
check(f"bitrate cap needs a restart: {reply}", code == 200 and reply["restart"] is True)
apps = settings["apps"] + [{"id": "probe", "name": "Probe", "command": "true"}]
check("new app command needs confirmation", call("PUT", "/api/settings", {**settings, "apps": apps})[0] == 409)
check("unknown device is 404", call("PUT", "/api/clients/" + "0" * 64, dev["permissions"])[0] == 404)
code, _ = call("PUT", "/api/clients/" + dev["fingerprint"], {**dev["permissions"], "apps": False})
check("app grant taken away", code == 204 and not call("GET", "/api/status")[1]["clients"][0]["apps"])
check("stream kept: only the app grant changed", call("GET", "/api/status")[1]["status"]["streaming"])
code, _ = call("PUT", "/api/clients/" + dev["fingerprint"], {**dev["permissions"], "control": False})
after = call("GET", "/api/status")[1]["clients"][0]
check("control off leaves controllers, which are their own grant (GAME-13)", code == 204 and not after["permissions"]["control"] and after["gamepad"])
PY
./target/release/streetlight-host files status | sed -n 1,3p
# A hidden desktop has nothing that puts a PC to sleep.
if grep -E 'WARN|ERROR' "$S/host.log" | grep -v 'may go to sleep'; then echo "FAIL: the host logged warnings"; exit 1; fi
echo "PASS: web API on the desktop service"
