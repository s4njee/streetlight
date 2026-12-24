#!/usr/bin/env bash
# The Linux viewer and a game that outlives its stream (GAME-2), against `streetlight-host serve`
# with one gamescope app, vkcube, in a headless gamescope: nothing shows on the desktop and no real
# game starts. A network blip cuts the viewer off mid-game; the viewer reconnects by itself and
# must land back in the same game. Then it leaves the stream, finds the game marked running in its app
# list, and quits it from there. The viewer reports through session chat and sends no input.
# Runs itself in private network and mount namespaces, so it can run beside an installed host.
# Needs a KDE Wayland session, gamescope, vkcube and release builds of the host and webview viewer.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_IN_NETNS:-} ]]; then
    run=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
    display=${WAYLAND_DISPLAY:-wayland-0}
    [[ $display == /* ]] || display="$run/$display"
    export SL_IN_NETNS=1 SL_RUN="$run" SL_DISPLAY="$display"
    exec timeout 200 unshare -rnm "$0" "$@"
fi
ip link set lo up
# gamescope's Xwayland wants an X socket directory owned by us: give it a private one.
mount -t tmpfs -o mode=1777 tmpfs /tmp/.X11-unix
S=$(mktemp -d /tmp/streetlight-vgames.XXXXXXXX)
export XDG_CONFIG_HOME="$S/config" WAYLAND_DISPLAY="$SL_DISPLAY" PIPEWIRE_RUNTIME_DIR="$SL_RUN"
export XDG_RUNTIME_DIR="$S/runtime" RUST_LOG=info NO_COLOR=1
mkdir -m700 "$XDG_RUNTIME_DIR"
mkdir -p "$XDG_CONFIG_HOME/streetlight"
cat > "$XDG_CONFIG_HOME/streetlight/settings.json" <<JSON
{"game_keepalive_secs": 120, "apps": [
  {"id": "desktop", "name": "Desktop", "command": null},
  {"id": "cube", "name": "Cube", "command": "exec vkcube", "compositor": "gamescope"}]}
JSON
N=$(mktemp -d /tmp/sl-view.XXXXXX)
mkdir -m700 "$N/run" "$N/config"
HP= CP=
before=$(pgrep -f '^gamescope ' | sort || true)
ours() { comm -13 <(echo "$before") <(pgrep -f '^gamescope ' | sort || true) | grep . || true; }
cleanup() {
    for p in "$CP" "$HP"; do [[ -n $p ]] && { kill "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true; }; done
    for p in $(ours); do kill "$p" 2>/dev/null || true; done
    rm -rf "$N"
}
trap cleanup EXIT
echo "Artifacts: $S"
timeout 180 ./target/release/streetlight-host serve > "$S/host.log" 2>&1 & HP=$!
for _ in {1..150}; do [[ -f "$XDG_RUNTIME_DIR/streetlight/token" ]] && break; kill -0 "$HP" || { cat "$S/host.log"; exit 1; }; sleep .1; done
timeout 40 ./target/release/streetlight-client 127.0.0.1 --windowed --no-input --no-audio --dump "$S/pair.hevc" --seconds 2 --size 1280x720 > "$S/pair.log" 2>&1 & CP=$!
for _ in {1..100}; do
    pin=$(sed -n 's/.*Pairing PIN: \([0-9]\{4\}\).*/\1/p' "$S/pair.log" | head -1)
    if [[ -n $pin ]] && ./target/release/streetlight-host pair "$pin" --control | grep -q 'PIN accepted'; then break; fi
    kill -0 "$CP"; sleep .1
done
wait "$CP"; CP=
cat > "$S/api.py" <<'PY'
import json, subprocess, sys, time, urllib.request
token = open(sys.argv[1]).read().strip()
def call(method, path, body=None):
    req = urllib.request.Request("http://127.0.0.1:47990" + path, method=method, data=None if body is None else json.dumps(body).encode(),
        headers={"content-type": "application/json", "x-streetlight-token": token})
    with urllib.request.urlopen(req) as r: raw = r.read(); return json.loads(raw) if raw else None
def check(what, ok):
    print(("ok   " if ok else "FAIL ") + what)
    if not ok: sys.exit(1)
PY
python3 - "$XDG_RUNTIME_DIR/streetlight/token" <<PY
exec(open("$S/api.py").read())
dev = call("GET", "/api/status")["clients"][0]
call("PUT", "/api/clients/" + dev["fingerprint"], {**dev["permissions"], "chat": True, "apps": True})
PY
export SL_UI_EVAL='(async () => {
  const sl = streetlight, pause = ms => new Promise(r => setTimeout(r, ms));
  const say = async text => {
    for (let i = 0; i < 12; i++) {
      if (await sl.call("chat", { text }).catch(() => null) !== "RateLimited") return;
      await pause(700);
    }
  };
  const heard = async text => {
    for (let i = 0; i < 120; i++) {
      const r = await sl.call("chat", { after: 0 }).catch(() => null);
      if (r?.Page?.some(m => m.author === "Host" && m.text === text)) return;
      await pause(250);
    }
    throw Error("the host never said " + text);
  };
  const until = async (test, what, tries = 120) => {
    for (let i = 0; i < tries; i++) { if (test()) return; await pause(250); }
    throw Error("timed out waiting for " + what);
  };
  setTimeout(() => sl.call("quit"), 100000);
  try {
    const w = await sl.call("connect", { host: "127.0.0.1" });
    if (!w.paired) throw Error("not paired");
    connected = { addr: "127.0.0.1", ...w };
    await start({ id: "cube", name: "Cube" });
    if (document.body.className !== "streaming") throw Error("the game did not start");
    await say("playing");
    // A network blip cuts this viewer off now; it must come back into the game by itself.
    await until(() => document.body.className !== "streaming", "the cut", 160);
    await until(() => document.body.className === "streaming" && activeApp?.id === "cube", "the reconnect", 160);
    await say("back: " + document.querySelector("#toast")?.textContent);
    await heard("leave");
    // Chat lives with a stream: what happens next is reported over a desktop stream afterwards.
    await sl.call("stop");
    await until(() => document.querySelector(".app-tile.running"), "the app list");
    const tile = document.querySelector(".app-tile.running");
    const quit = [...document.querySelectorAll("button")].find(b => b.textContent === "Quit Cube");
    const list = { running: tile.dataset.app, label: tile.querySelector(".sub").textContent, quit: !!quit };
    quit.click();
    await until(() => !document.querySelector(".app-tile.running") && document.querySelector(".app-tile"), "the quit");
    const after = await sl.call("appSession");
    await start({ id: "desktop", name: "Desktop" });
    await say("list: " + JSON.stringify(list));
    await say("quit: " + JSON.stringify(after));
  } catch (e) { await say("error: " + e.message); }
  setTimeout(() => sl.call("quit"), 1000);
})();'
cat > "$N/viewer.sh" <<SH
#!/usr/bin/env bash
export XDG_CONFIG_HOME="$S/config" RUST_LOG=info NO_COLOR=1
exec timeout 110 "$PWD/target/release/streetlight-client" --windowed --no-input --no-audio > "$S/ui.log" 2>&1
SH
chmod +x "$N/viewer.sh"
env -u DISPLAY -u WAYLAND_DISPLAY XDG_RUNTIME_DIR="$N/run" XDG_CONFIG_HOME="$N/config" QT_QPA_PLATFORM=wayland \
    timeout 125 dbus-run-session -- kwin_wayland --virtual --socket sl-viewer --width 1600 --height 1000 --no-lockscreen \
    --no-global-shortcuts --no-kactivities --exit-with-session "$N/viewer.sh" > "$S/kwin.log" 2>&1 & CP=$!
S_API="$S/api.py" BEFORE="$before" python3 - "$XDG_RUNTIME_DIR/streetlight/token" "$S/host.log" <<'PY'
import os
exec(open(os.environ["S_API"]).read())
before = set(os.environ["BEFORE"].split())
def games():
    out = subprocess.run(["pgrep", "-f", "^gamescope "], capture_output=True, text=True).stdout.split()
    return sorted(set(out) - before)
def room():
    for _ in range(300):
        st = call("GET", "/api/status")["status"]
        if st["streaming"] and st["chat_room"]: return st["chat_room"]
        time.sleep(.1)
def said(room, prefix, tries=600):
    for _ in range(tries):
        try: page = call("POST", "/api/chat", {"room": room, "action": {"Since": 0}})["Page"]
        except Exception: page = []
        lines = [m["text"] for m in page if m["author"] == "Viewer"]
        err = [t for t in lines if t.startswith("error")]
        if err: check("no errors in the viewer: " + err[0], False)
        hit = [t for t in lines if t.startswith(prefix)]
        if hit: return hit[0]
        time.sleep(.1)
first = room()
check("the viewer is playing the game", first is not None and said(first, "playing") is not None)
game = games()
check("one gamescope of ours runs", len(game) == 1)
# A network blip longer than the 6 s idle timeout: both sides give up on the connection.
def lo(*args): subprocess.run(["tc", "qdisc", *args, "dev", "lo", "root", "netem", "loss", "100%"], check=True)
lo("add")
time.sleep(8)
lo("del")
second = None
for _ in range(300):
    st = call("GET", "/api/status")["status"]
    if st["streaming"] and st["chat_room"] and st["chat_room"] != first: second = st["chat_room"]; break
    time.sleep(.1)
check("the viewer reconnected by itself", second is not None)
back = said(second, "back: ")
check(f"it came back into the game: {back}", back is not None and "Cube" in back)
log = open(sys.argv[2]).read()
check("the host resumed the kept game", "resuming the kept game" in log)
check("the same gamescope", games() == game)
call("POST", "/api/chat", {"room": second, "action": {"Post": "leave"}})
third = None
for _ in range(300):
    st = call("GET", "/api/status")["status"]
    if st["streaming"] and st["chat_room"] and st["chat_room"] not in (first, second): third = st["chat_room"]; break
    time.sleep(.1)
check("the viewer came back on the desktop", third is not None)
listed = said(third, "list: ")
info = json.loads(listed[len("list: "):]) if listed else {}
check(f"the app list shows it running, with Quit: {info}", info.get("running") == "cube" and info.get("quit") and "Resume" in info.get("label", ""))
quit = said(third, "quit: ")
check(f"Quit ends it: {quit}", quit == "quit: null")
for _ in range(50):
    if not games(): break
    time.sleep(.1)
check("gamescope is gone", not games())
PY
wait "$CP" || true; CP=
grep -q 'bad bridge message' "$S/ui.log" && { echo "FAIL: bridge errors"; exit 1; }
echo "PASS: the Linux viewer returns to a kept game, and quits it"
