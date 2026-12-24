#!/usr/bin/env bash
# Files between the Linux viewer and `streetlight-host serve` (DESK-4). The real viewer, scripted
# through its web UI, sends a folder to the host, which accepts it through `streetlight-host
# files`, and then receives the host's offered file through a relay that cuts the connection in the
# middle. The viewer reconnects by itself and the download goes on from where it stopped.
# Runs itself in a private network namespace beside an installed host, and the viewer in an
# invisible nested KWin. Sends no input. The file dialogs and drops need a person: the script
# uses the bridge's test calls, which exist only with SL_UI_EVAL.
# Needs a KDE Wayland session and release builds of the host and the webview viewer.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_IN_NETNS:-} ]]; then
    run=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
    display=${WAYLAND_DISPLAY:-wayland-0}
    [[ $display == /* ]] || display="$run/$display"
    export SL_IN_NETNS=1 SL_RUN="$run" SL_DISPLAY="$display"
    timeout 260 unshare -rn "$0" "$@"
    exit
fi
ip link set lo up
S=$(mktemp -d /tmp/streetlight-files.XXXXXXXX)
export XDG_CONFIG_HOME="$S/config" WAYLAND_DISPLAY="$SL_DISPLAY" PIPEWIRE_RUNTIME_DIR="$SL_RUN"
export XDG_RUNTIME_DIR="$S/runtime" RUST_LOG=info NO_COLOR=1
mkdir -m700 "$XDG_RUNTIME_DIR"
# A short path: a Wayland socket's path must fit in 108 bytes.
N=$(mktemp -d /tmp/sl-view.XXXXXX)
mkdir -m700 "$N/run" "$N/config"
export SL_VIEWER_DISPLAY="$N/run/sl-viewer"
HP= CP= RP=
cleanup() {
    for p in "$CP" "$HP" "$RP"; do [[ -n $p ]] && { kill "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true; }; done
    rm -rf "$N"
}
trap cleanup EXIT
echo "Artifacts: $S"
timeout 200 ./target/release/streetlight-host serve > "$S/host.log" 2>&1 & HP=$!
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
call("PUT", "/api/clients/" + dev["fingerprint"], {**dev["permissions"], "chat": True, "file_send": True, "file_receive": True})
PY
# What moves: a folder to the host, and a file from it, large enough to cut in the middle.
mkdir -p "$S/outgoing/notes" "$S/inbox" "$S/downloads"
printf 'first file\n' > "$S/outgoing/readme.txt"
head -c 300000 /dev/urandom > "$S/outgoing/notes/picture.bin"
head -c $((96 * 1024 * 1024)) /dev/urandom > "$S/offered.bin"
# The viewer reaches the host through this relay. Armed with a byte count, it cuts the
# connection once that much has passed, for 10 s, and counts what passes before and after.
cat > "$S/relay.py" <<'PY'
import os, socket, sys, time
listen, host, ctl = int(sys.argv[1]), ("127.0.0.1", int(sys.argv[2])), sys.argv[3]
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.bind(("127.0.0.1", listen)); s.settimeout(0.05)
viewer, armed, moved, cut_until, after = None, None, 0, 0.0, None
while True:
    if armed is None and os.path.exists(ctl + "/arm"): armed, moved = int(open(ctl + "/arm").read()), 0
    try: data, src = s.recvfrom(65536)
    except socket.timeout: data = None
    now = time.time()
    if cut_until and now >= cut_until and after is None:
        after = 0; open(ctl + "/restored", "w").write("1")
    if not data: continue
    if cut_until and now < cut_until: continue
    if armed is not None:
        moved += len(data)
        if after is not None: after += len(data); open(ctl + "/after", "w").write(str(after))
        elif moved >= armed and not cut_until:
            cut_until = now + 10; open(ctl + "/cut", "w").write(str(moved)); continue
    if src == host:
        if viewer: s.sendto(data, viewer)
    else:
        viewer = src; s.sendto(data, host)
PY
mkdir "$S/relay"
timeout 230 python3 "$S/relay.py" 47900 47800 "$S/relay" & RP=$!
export SL_OUTGOING="$S/outgoing" SL_DOWNLOADS="$S/downloads"
export SL_UI_EVAL='(async () => {
  const sl = streetlight, pause = ms => new Promise(r => setTimeout(r, ms));
  const say = async text => {
    for (let i = 0; i < 40; i++) {
      if ((await sl.call("chat", { text }).catch(() => null))?.Posted) return;
      await pause(700);
    }
  };
  const heard = async text => {
    for (let i = 0; i < 400; i++) {
      for (let after = 0, page; ; after = page.at(-1).id) {
        page = (await sl.call("chat", { after }).catch(() => null))?.Page ?? [];
        if (page.some(m => m.author === "Host" && m.text === text)) return;
        if (!page.length) break;
      }
      await pause(250);
    }
    throw Error("the host never said " + text);
  };
  setTimeout(() => sl.call("quit"), 170000);
  try {
    sl.on("fileProgress", d => {
      if (["done", "failed", "cancelled", "paused"].includes(d.state)) say(`file ${d.state}: ${d.message ?? d.name}`);
    });
    const w = await sl.call("connect", { host: "127.0.0.1:47900" });
    if (!w.paired) throw Error("not paired");
    connected = { addr: "127.0.0.1:47900", ...w };  // as the page does, so it reconnects by itself
    await start({ id: "desktop", name: "Desktop" });
    await say("files ready");
    await heard("send");
    await sl.call("fileSendPath", { path: "OUTGOING" });
    await heard("receive");
    const offer = await sl.call("fileOffered");
    await say("offered: " + JSON.stringify(offer));
    await sl.call("fileReceiveTo", { path: "DOWNLOADS" });
  } catch (e) { await say("error: " + e.message); setTimeout(() => sl.call("quit"), 1000); }
})();'
SL_UI_EVAL=${SL_UI_EVAL/OUTGOING/$S/outgoing}
SL_UI_EVAL=${SL_UI_EVAL/DOWNLOADS/$S/downloads}
cat > "$N/viewer.sh" <<SH
#!/usr/bin/env bash
export XDG_CONFIG_HOME="$S/config" RUST_LOG=info NO_COLOR=1
exec timeout 190 "$PWD/target/release/streetlight-client" --windowed --no-input --no-audio > "$S/ui.log" 2>&1
SH
chmod +x "$N/viewer.sh"
env -u DISPLAY -u WAYLAND_DISPLAY XDG_RUNTIME_DIR="$N/run" XDG_CONFIG_HOME="$N/config" QT_QPA_PLATFORM=wayland \
    timeout 200 dbus-run-session -- kwin_wayland --virtual --socket sl-viewer --width 1280 --height 800 --no-lockscreen \
    --no-global-shortcuts --no-kactivities --exit-with-session "$N/viewer.sh" > "$S/kwin.log" 2>&1 & CP=$!
python3 - "$XDG_RUNTIME_DIR/streetlight/token" "$S" <<PY
exec(open("$S/api.py").read())
import os, filecmp, subprocess
S = sys.argv[2]
def check(what, ok):
    print(("ok   " if ok else "FAIL ") + what)
    if not ok:
        print("viewer said:", json.dumps(said_all()))
        sys.exit(1)
def room():
    return call("GET", "/api/status")["status"].get("chat_room")
heard_log = []
def said_all():
    # Each stream has its own chat room: keep what every room said.
    r = room()
    if r:
        page, after = [], 0
        while True:
            p = call("POST", "/api/chat", {"room": r, "action": {"Since": after}})
            if not (isinstance(p, dict) and p.get("Page")): break
            page += p["Page"]; after = p["Page"][-1]["id"]
        for m in page:
            key = (r, m["id"])
            if m["author"] == "Viewer" and key not in {k for k, _ in heard_log}: heard_log.append((key, m["text"]))
    return [t for _, t in heard_log]
def said(prefix, seconds=60):
    deadline = time.time() + seconds
    while time.time() < deadline:
        try: lines = said_all()
        except Exception: lines = [t for _, t in heard_log]
        hit = [t for t in lines if t.startswith(prefix)]
        if hit: return hit[0]
        if any(t.startswith("error") for t in lines): return None
        time.sleep(.2)
    return None
def post(text):
    for _ in range(100):
        r = room()
        if r and "Posted" in call("POST", "/api/chat", {"room": r, "action": {"Post": text}}): return
        time.sleep(.2)
def files(*args):
    out = subprocess.run(["./target/release/streetlight-host", "files", *args], capture_output=True, text=True, timeout=20)
    return json.loads(out.stdout) if out.returncode == 0 and out.stdout.strip() else None

check("the viewer streams through the relay with file grants", said("files ready") is not None)
post("send")
incoming = None
for _ in range(100):
    st = files("status") or {}
    incoming = (st.get("incoming") or {}).get("id")
    if incoming: break
    time.sleep(.1)
check("the viewer's folder is offered to the host", incoming is not None)
files("approve", incoming, S + "/inbox")
done = said("file done: outgoing")
check(f"the folder arrives: {done}", done is not None)
same = filecmp.dircmp(S + "/outgoing", S + "/inbox/outgoing")
check("the host has the same tree", not same.diff_files and not same.left_only and not same.right_only
      and filecmp.cmp(S + "/outgoing/notes/picture.bin", S + "/inbox/outgoing/notes/picture.bin", shallow=False))

size = os.path.getsize(S + "/offered.bin")
files("offer", S + "/offered.bin")
open(S + "/relay/arm", "w").write(str(size // 3))
post("receive")
offered = said("offered: ")
check(f"the viewer sees the offer: {offered}", offered is not None and "offered.bin" in offered)
for _ in range(600):
    if os.path.exists(S + "/relay/cut"): break
    time.sleep(.1)
check("the relay cut the connection a third of the way in", os.path.exists(S + "/relay/cut"))
check("nothing is saved half-way", not os.path.exists(S + "/downloads/offered.bin"))
done = said("file done: offered.bin", 120)
check(f"the download goes on after the viewer reconnects: {done}", done is not None)
check("the file is whole", filecmp.cmp(S + "/offered.bin", S + "/downloads/offered.bin", shallow=False))
after = int(open(S + "/relay/after").read())
check(f"it resumed, not restarted: {after >> 20} MiB after the cut, of {size >> 20}", after < size * 3 // 4)
print("viewer said:", json.dumps(said_all()))
PY
kill "$CP" 2>/dev/null || true; wait "$CP" 2>/dev/null || true; CP=
kill "$RP" 2>/dev/null || true; wait "$RP" 2>/dev/null || true
grep -q 'bad bridge message' "$S/ui.log" && { echo "FAIL: bridge errors"; exit 1; }
echo "PASS: files each way in the Linux viewer, and a download resumed after a dropout"
