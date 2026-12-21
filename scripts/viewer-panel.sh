#!/usr/bin/env bash
# The Linux viewer's clipboard and chat panel against `streetlight-host serve`. The real viewer,
# scripted through its web UI, chats with the host through the bridge and through the panel;
# the host answers through its web API. Runs itself in a private network namespace, so it can
# run beside an installed host. Sends no input.
#
# Clipboard: the host advertises it only with wl-clipboard installed. Without it, this checks
# that the viewer refuses before touching any clipboard. With it, it skips the clipboard rather
# than overwrite the desktop's.
# Needs a KDE Wayland session and release builds of the host and the webview viewer.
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
S=$(mktemp -d /tmp/streetlight-panel.XXXXXXXX)
export XDG_CONFIG_HOME="$S/config" WAYLAND_DISPLAY="$SL_DISPLAY" PIPEWIRE_RUNTIME_DIR="$SL_RUN"
export XDG_RUNTIME_DIR="$S/runtime" RUST_LOG=info NO_COLOR=1
mkdir -m700 "$XDG_RUNTIME_DIR"
HP= CP=
cleanup() { for p in "$CP" "$HP"; do [[ -n $p ]] && { kill "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true; }; done; }
trap cleanup EXIT
echo "Artifacts: $S"
timeout 90 ./target/release/streetlight-host serve > "$S/host.log" 2>&1 & HP=$!
for _ in {1..150}; do [[ -f "$XDG_RUNTIME_DIR/streetlight/token" ]] && break; kill -0 "$HP" || { cat "$S/host.log"; exit 1; }; sleep .1; done
# Pair with a short stream, then grant chat and the clipboard.
timeout 40 ./target/release/streetlight-client 127.0.0.1 --windowed --no-input --no-audio --dump "$S/video.hevc" --seconds 2 --size 1280x720 --fps 30 > "$S/pair.log" 2>&1 & CP=$!
for _ in {1..100}; do
    pin=$(sed -n 's/.*Pairing PIN: \([0-9]\{4\}\).*/\1/p' "$S/pair.log" | head -1)
    if [[ -n $pin ]] && ./target/release/streetlight-host pair "$pin" | grep -q 'PIN accepted'; then break; fi
    kill -0 "$CP"; sleep .1
done
wait "$CP"; CP=
cat > "$S/api.py" <<'PY'
import json, sys, time, urllib.request
token = open(sys.argv[1]).read().strip()
def call(method, path, body=None):
    req = urllib.request.Request("http://127.0.0.1:47990" + path, method=method, data=None if body is None else json.dumps(body).encode(),
        headers={"content-type": "application/json", "x-streetlight-token": token})
    with urllib.request.urlopen(req) as r: raw = r.read(); return json.loads(raw) if raw else None
PY
python3 - "$XDG_RUNTIME_DIR/streetlight/token" <<PY
exec(open("$S/api.py").read())
dev = call("GET", "/api/status")["clients"][0]
call("PUT", "/api/clients/" + dev["fingerprint"], {**dev["permissions"], "chat": True, "clipboard_read": True, "clipboard_write": True})
PY
# The viewer reports what it saw as chat messages, which the host reads back.
export SL_UI_EVAL='(async () => {
  const sl = streetlight, pause = ms => new Promise(r => setTimeout(r, ms));
  const say = text => sl.call("chat", { text }).catch(() => {});
  setTimeout(() => sl.call("quit"), 40000);
  try {
    const w = await sl.call("connect", { host: "127.0.0.1" });
    if (!w.paired) throw Error("not paired");
    await start({ id: "desktop", name: "Desktop" });
    if (document.body.className !== "streaming") throw Error("the page did not start streaming");
    const posted = await sl.call("chat", { text: "bridge post" });
    if (!posted.Posted) throw Error("post: " + JSON.stringify(posted));
    if (!w.capabilities.extensions.includes(2)) {
      let clip;
      try { await sl.call("clipboardToLocal"); clip = "copied"; } catch (e) { clip = e.message; }
      await say("clipboard refused: " + clip);
    }
    await pause(800);
    // What the native side sends on Ctrl+Alt+Shift+C, which a script cannot press.
    sl.__event("streamPanel", { clipboard_read: false, clipboard_write: false, chat: true });
    const input = document.querySelector("#panel input");
    input.value = "panel post";
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter" }));
    const texts = () => [...document.querySelectorAll("#panel .chat-line .text")].map(e => e.textContent);
    for (let i = 0; i < 60 && !texts().includes("hello viewer"); i++) await pause(250);
    await pause(800);
    await say("panel saw: " + JSON.stringify(texts()));
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    await say("after escape: " + JSON.stringify({ panel: document.body.className }));
  } catch (e) { await say("error: " + e.message); }
  setTimeout(() => sl.call("quit"), 1000);
})();'
timeout 60 ./target/release/streetlight-client --windowed --no-input --no-audio > "$S/ui.log" 2>&1 & CP=$!
python3 - "$XDG_RUNTIME_DIR/streetlight/token" <<PY
exec(open("$S/api.py").read())
def check(what, ok):
    print(("ok   " if ok else "FAIL ") + what)
    if not ok: sys.exit(1)
room = None
for _ in range(200):
    st = call("GET", "/api/status")["status"]
    if st["streaming"] and st["chat_room"]: room = st["chat_room"]; break
    time.sleep(.1)
check("viewer streaming with a chat room", room is not None)
def log():
    return call("POST", "/api/chat", {"room": room, "action": {"Since": 0}})["Page"]
for _ in range(100):
    if any(m["text"] == "bridge post" for m in log()): break
    time.sleep(.1)
check("viewer posts through the bridge", any(m["text"] == "bridge post" and m["author"] == "Viewer" for m in log()))
check("host answers", "Posted" in call("POST", "/api/chat", {"room": room, "action": {"Post": "hello viewer"}}))
for _ in range(300):
    if any(m["text"].startswith(("after escape", "error")) for m in log()): break
    time.sleep(.1)
lines = [m["text"] for m in log() if m["author"] == "Viewer"]
print("viewer said:", json.dumps(lines))
check("no errors in the viewer", not any(t.startswith("error") for t in lines))
check("viewer posts through the panel", "panel post" in lines)
seen = next(json.loads(t[len("panel saw: "):]) for t in lines if t.startswith("panel saw: "))
check("panel shows both sides: " + json.dumps(seen), {"bridge post", "hello viewer", "panel post"} <= set(seen))
refused = [t for t in lines if t.startswith("clipboard refused: ")]
if refused:
    check("no host clipboard: refused before the local one: " + refused[0], "does not support" in refused[0])
else:
    print("skip clipboard: this host has one, and the check won't overwrite the desktop's")
after = next(json.loads(t[len("after escape: "):]) for t in lines if t.startswith("after escape: "))
check("Escape closes the panel and keeps the stream", after["panel"] == "streaming")
PY
wait "$CP" || true; CP=
grep -q 'bad bridge message' "$S/ui.log" && { echo "FAIL: bridge errors"; exit 1; }
if grep -E 'WARN|ERROR' "$S/host.log"; then echo "FAIL: the host logged warnings"; exit 1; fi
echo "PASS: clipboard and chat panel in the Linux viewer"
