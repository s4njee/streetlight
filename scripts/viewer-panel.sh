#!/usr/bin/env bash
# The Linux viewer's clipboard and chat panel against `streetlight-host serve`. The real viewer,
# scripted through its web UI, chats with the host through the bridge and through the panel;
# the host answers through its web API. Runs itself in a private network namespace, so it can
# run beside an installed host. Sends no input.
#
# The viewer runs in an invisible nested KWin, so it has a clipboard of its own and the host has
# the desktop's. The host advertises a clipboard only with wl-clipboard installed:
# - with it, the panel's buttons move text each way between the two clipboards. The desktop
#   clipboard is saved first and put back afterwards (one type of it: the text if there is some).
#   The last hop, into the viewer's own clipboard, needs a real click (see below)
# - with a host that has formatted text and pictures too (DESK-3), HTML and a PNG go each way
# - without it, the viewer must refuse before touching any clipboard
# Needs a KDE Wayland session and release builds of the host and the webview viewer.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_IN_NETNS:-} ]]; then
    run=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
    display=${WAYLAND_DISPLAY:-wayland-0}
    [[ $display == /* ]] || display="$run/$display"
    export SL_IN_NETNS=1 SL_RUN="$run" SL_DISPLAY="$display"
    keep=$(mktemp -d /tmp/sl-keep.XXXXXX) type=
    if command -v wl-paste >/dev/null; then
        types=$(WAYLAND_DISPLAY=$display timeout 5 wl-paste --list-types 2>/dev/null || true)
        if [[ -n $types ]]; then
            type=$(grep -m1 -xF 'text/plain;charset=utf-8' <<<"$types" || head -1 <<<"$types")
            WAYLAND_DISPLAY=$display timeout 5 wl-paste -n -t "$type" > "$keep/data" || type=
        fi
    fi
    restore() {
        if command -v wl-copy >/dev/null; then
            # wl-copy stays behind to hold the clipboard: it must not hold this script's output too.
            if [[ -n $type ]]; then WAYLAND_DISPLAY=$display wl-copy -t "$type" < "$keep/data" >/dev/null 2>&1
            else WAYLAND_DISPLAY=$display wl-copy --clear >/dev/null 2>&1; fi
            echo "Put the desktop clipboard back${type:+ ($type)}"
        fi
        rm -rf "$keep"
    }
    trap restore EXIT
    timeout 200 unshare -rn "$0" "$@"
    exit
fi
ip link set lo up
S=$(mktemp -d /tmp/streetlight-panel.XXXXXXXX)
export XDG_CONFIG_HOME="$S/config" WAYLAND_DISPLAY="$SL_DISPLAY" PIPEWIRE_RUNTIME_DIR="$SL_RUN"
export XDG_RUNTIME_DIR="$S/runtime" RUST_LOG=info NO_COLOR=1
mkdir -m700 "$XDG_RUNTIME_DIR"
# A short path: a Wayland socket's path must fit in 108 bytes.
N=$(mktemp -d /tmp/sl-view.XXXXXX)
mkdir -m700 "$N/run" "$N/config"
export SL_VIEWER_DISPLAY="$N/run/sl-viewer"
HP= CP=
cleanup() {
    for p in "$CP" "$HP"; do [[ -n $p ]] && { kill "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true; }; done
    rm -rf "$N"
}
trap cleanup EXIT
echo "Artifacts: $S"
timeout 120 ./target/release/streetlight-host serve > "$S/host.log" 2>&1 & HP=$!
for _ in {1..150}; do [[ -f "$XDG_RUNTIME_DIR/streetlight/token" ]] && break; kill -0 "$HP" || { cat "$S/host.log"; exit 1; }; sleep .1; done
# Pair with a short stream, then grant chat and the clipboard.
timeout 40 ./target/release/streetlight-client 127.0.0.1 --windowed --no-input --no-audio --dump "$S/video.hevc" --seconds 2 --size 1280x720 --fps 30 > "$S/pair.log" 2>&1 & CP=$!
for _ in {1..100}; do
    pin=$(sed -n 's/.*Pairing PIN: \([0-9]\{4\}\).*/\1/p' "$S/pair.log" | head -1)
    if [[ -n $pin ]] && ./target/release/streetlight-host pair "$pin" --control | grep -q 'PIN accepted'; then break; fi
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
  const say = async text => {
    for (let i = 0; i < 12; i++) {
      // Past five messages in three seconds the host refuses, in more than one form.
      if ((await sl.call("chat", { text }).catch(() => null))?.Posted) return;
      await pause(700);
    }
  };
  const heard = async text => {
    for (let i = 0; i < 80; i++) {
      for (let after = 0, page; ; after = page.at(-1).id) {
        page = (await sl.call("chat", { after }).catch(() => null))?.Page ?? [];
        if (page.some(m => m.author === "Host" && m.text === text)) return;
        if (!page.length) break;
      }
      await pause(250);
    }
    throw Error("the host never said " + text);
  };
  setTimeout(() => sl.call("quit"), 60000);
  try {
    const w = await sl.call("connect", { host: "127.0.0.1" });
    if (!w.paired) throw Error("not paired");
    await start({ id: "desktop", name: "Desktop" });
    if (document.body.className !== "streaming") throw Error("the page did not start streaming");
    const posted = await sl.call("chat", { text: "bridge post" });
    if (!posted.Posted) throw Error("post: " + JSON.stringify(posted));
    const clip = w.capabilities.extensions.includes(2);
    const rich = clip && w.capabilities.extensions.includes(9);
    if (!clip) {
      let clip;
      try { await sl.call("clipboardToLocal"); clip = "copied"; } catch (e) { clip = e.message; }
      await say("clipboard refused: " + clip);
    }
    await pause(800);
    // What the native side sends on Ctrl+Alt+Shift+C, which a script cannot press.
    sl.__event("streamPanel", { clipboard_read: clip, clipboard_write: clip, rich, chat: true });
    const input = document.querySelector("#panel input");
    input.value = "panel post";
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter" }));
    const texts = () => [...document.querySelectorAll("#panel .chat-line .text")].map(e => e.textContent);
    for (let i = 0; i < 60 && !texts().includes("hello viewer"); i++) await pause(250);
    await pause(800);
    await say("panel saw: " + JSON.stringify(texts()));
    if (clip) {
      const press = async label => {
        const button = [...document.querySelectorAll("#panel button")].find(b => b.textContent === label);
        if (!button) throw Error("no button " + label);
        button.click();
        await pause(100);
        for (let i = 0; i < 40 && button.disabled; i++) await pause(250);
        return document.querySelector("#panel [role=status]").textContent;
      };
      await say("clipboard ready" + (rich ? " rich" : ""));
      await heard("send");
      const fetch = rich ? "Copy the host\x27s clipboard here" : "Copy host text here";
      await say("sent: " + await press("Send my clipboard to the host"));
      await heard("fetch");
      await say("fetched: " + await press(fetch));
      // Formatted text and pictures (DESK-3), when the host has them.
      for (const step of rich ? ["formatted", "picture"] : []) {
        await heard("send " + step);
        await say(`sent ${step}: ` + await press("Send my clipboard to the host"));
        await heard("fetch " + step);
        await say(`fetched ${step}: ` + await press(fetch));
      }
    }
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    await say("after escape: " + JSON.stringify({ panel: document.body.className }));
  } catch (e) { await say("error: " + e.message); }
  setTimeout(() => sl.call("quit"), 1000);
})();'
cat > "$N/viewer.sh" <<SH
#!/usr/bin/env bash
export XDG_CONFIG_HOME="$S/config" RUST_LOG=info NO_COLOR=1
${SL_PANEL_DEBUG:+export WAYLAND_DEBUG=client}  # SL_PANEL_DEBUG=1 logs the viewer's Wayland traffic
exec timeout 80 "$PWD/target/release/streetlight-client" --windowed --no-input --no-audio > "$S/ui.log" 2>&1
SH
chmod +x "$N/viewer.sh"
env -u DISPLAY -u WAYLAND_DISPLAY XDG_RUNTIME_DIR="$N/run" XDG_CONFIG_HOME="$N/config" QT_QPA_PLATFORM=wayland \
    timeout 95 dbus-run-session -- kwin_wayland --virtual --socket sl-viewer --width 1600 --height 1000 --no-lockscreen \
    --no-global-shortcuts --no-kactivities --exit-with-session "$N/viewer.sh" > "$S/kwin.log" 2>&1 & CP=$!
python3 - "$XDG_RUNTIME_DIR/streetlight/token" <<PY
exec(open("$S/api.py").read())
import os, secrets, subprocess
def check(what, ok):
    print(("ok   " if ok else "FAIL ") + what)
    if not ok:
        if room: print("viewer said:", json.dumps([m["text"] for m in log() if m["author"] == "Viewer"]))
        sys.exit(1)
room = None
for _ in range(200):
    st = call("GET", "/api/status")["status"]
    if st["streaming"] and st["chat_room"]: room = st["chat_room"]; break
    time.sleep(.1)
check("viewer streaming with a chat room", room is not None)
last_log = []
def log():
    # The room closes with the stream: keep what the viewer last said.
    # A page holds 16 messages: read them all.
    global last_log
    messages = []
    while True:
        page = call("POST", "/api/chat", {"room": room, "action": {"Since": messages[-1]["id"] if messages else 0}})
        if not (isinstance(page, dict) and "Page" in page): return last_log
        if not page["Page"]: break
        messages += page["Page"]
    last_log = messages
    return last_log
for _ in range(100):
    if any(m["text"] == "bridge post" for m in log()): break
    time.sleep(.1)
check("viewer posts through the bridge", any(m["text"] == "bridge post" and m["author"] == "Viewer" for m in log()))
def post(text):
    return "Posted" in call("POST", "/api/chat", {"room": room, "action": {"Post": text}})
check("host answers", post("hello viewer"))
def said(prefix):
    for _ in range(300):
        page = log()
        hit = [m["text"] for m in page if m["author"] == "Viewer" and m["text"].startswith(prefix)]
        if hit: return hit[0]
        if any(m["text"].startswith("error") for m in page): return None
        time.sleep(.1)
    return None
viewer, desktop = os.environ["SL_VIEWER_DISPLAY"], os.environ["WAYLAND_DISPLAY"]
def put(display, text, mime=None):
    data = text if isinstance(text, bytes) else text.encode()
    subprocess.run(["wl-copy"] + (["-t", mime] if mime else []), input=data, env={**os.environ, "WAYLAND_DISPLAY": display},
                   check=True, timeout=5, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
def get(display, mime=None, raw=False):
    out = subprocess.run(["wl-paste", "-n"] + (["-t", mime] if mime else []), env={**os.environ, "WAYLAND_DISPLAY": display},
                         capture_output=True, timeout=5).stdout
    return out if raw else out.decode()
def png(width, height, rgb):
    import struct, zlib
    def chunk(kind, data): return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    rows = b"".join(b"\0" + bytes(rgb) * width for _ in range(height))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))
ready = said(("clipboard ready", "clipboard refused", "error"))
if (ready or "").startswith("clipboard ready"):
    tag = secrets.token_hex(4)
    there = f"streetlight test {tag}: from the viewer"
    put(viewer, there)
    check("the viewer's clipboard is its own", get(desktop) != there)
    post("send")
    sent = said("sent: ")
    check(f"the panel sends the viewer's text: {sent}", sent is not None and "Sent" in sent)
    check("the desktop clipboard has the viewer's text", get(desktop) == there)
    here = f"streetlight test {tag}: from the host"
    put(desktop, here)
    post("fetch")
    fetched = said("fetched: ")
    check(f"the panel copies the host's text: {fetched}", fetched is not None and "Copied" in fetched)
    # Wayland compositors ignore a clipboard change that no real input caused, and a scripted
    # click isn't one: KWin cancels GTK's selection at once (SL_PANEL_DEBUG=1 shows it).
    if get(viewer) == here: check("the viewer's clipboard has the host's text", True)
    else: print("note the viewer's own clipboard needs a real click to change; check that hop by hand")
if (ready or "").endswith(" rich"):
    # Formatted text: an editor's copy on the viewer arrives as formatted text on the host.
    html = f"<b>streetlight {tag}</b> <i>formatted</i>"
    put(viewer, html, "text/html")
    post("send formatted")
    sent = said("sent formatted: ")
    check(f"the panel sends formatted text: {sent}", sent is not None and "formatted text" in sent)
    check("the desktop clipboard has it as HTML", get(desktop, "text/html") == html)
    put(desktop, html + " back", "text/html")
    post("fetch formatted")
    fetched = said("fetched formatted: ")
    check(f"the panel copies the host's formatted text: {fetched}", fetched is not None and "formatted text" in fetched)
    # A picture: a screenshot on the viewer arrives on the host as the same PNG.
    picture = png(40, 30, (255, 0, 255))
    put(viewer, picture, "image/png")
    post("send picture")
    sent = said("sent picture: ")
    check(f"the panel sends a picture: {sent}", sent is not None and "picture" in sent)
    check("the desktop clipboard has the same PNG", get(desktop, "image/png", True) == picture)
    put(desktop, png(8, 8, (0, 128, 255)), "image/png")
    post("fetch picture")
    fetched = said("fetched picture: ")
    check(f"the panel copies the host's picture: {fetched}", fetched is not None and "picture" in fetched)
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
    check("the clipboard went both ways", any(t.startswith("fetched: ") for t in lines))
after = next(json.loads(t[len("after escape: "):]) for t in lines if t.startswith("after escape: "))
check("Escape closes the panel and keeps the stream", after["panel"] == "streaming")
PY
wait "$CP" || true; CP=
grep -q 'bad bridge message' "$S/ui.log" && { echo "FAIL: bridge errors"; exit 1; }
if grep -E 'WARN|ERROR' "$S/host.log"; then echo "FAIL: the host logged warnings"; exit 1; fi
echo "PASS: clipboard and chat panel in the Linux viewer"
