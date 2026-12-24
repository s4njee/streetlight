#!/usr/bin/env bash
# High refresh rates (GAME-3), against `streetlight-host serve` with vkcube as the game, in a
# headless gamescope and on a KWin virtual monitor that no real screen shows.
# - at 1440p and each of RATES (default 120 144 165), both paths deliver the rate asked for, and
#   the viewer is told it: received ≥ 97% of the rate, no frames lost
# - a host killed mid-stream leaves its custom refresh mode in KWin's saved settings for virtual
#   monitors; the next stream removes it, and its new monitor gets the size asked for
# - afterwards, KWin's saved settings for virtual monitors hold no custom modes
# SOAK=seconds instead runs one 1440p stream at RATE (default 120) on APP (kw or gs, default kw)
# for that long, and fails if any 10 s stretch falls below 97% of the rate.
# Runs itself in private network and mount namespaces, so it can run beside an installed host.
# Needs a KDE Wayland session with kscreen-doctor, gamescope, vkcube and release builds of the
# host and viewer.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_IN_NETNS:-} ]]; then
    run=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
    display=${WAYLAND_DISPLAY:-wayland-0}
    [[ $display == /* ]] || display="$run/$display"
    export SL_IN_NETNS=1 SL_RUN="$run" SL_DISPLAY="$display"
    exec timeout $(( ${SOAK:-0} + 600 )) unshare -rnm "$0" "$@"
fi
ip link set lo up
# gamescope's Xwayland wants an X socket directory owned by us: give it a private one.
mount -t tmpfs -o mode=1777 tmpfs /tmp/.X11-unix
S=$(mktemp -d /tmp/streetlight-refresh.XXXXXXXX)
export XDG_CONFIG_HOME="$S/config" WAYLAND_DISPLAY="$SL_DISPLAY" PIPEWIRE_RUNTIME_DIR="$SL_RUN"
export XDG_RUNTIME_DIR="$S/runtime" RUST_LOG=${RUST_LOG:-info} NO_COLOR=1
mkdir -m700 "$XDG_RUNTIME_DIR"
mkdir -p "$XDG_CONFIG_HOME/streetlight"
cat > "$XDG_CONFIG_HOME/streetlight/settings.json" <<JSON
{"game_keepalive_secs": 0, "apps": [
  {"id": "desktop", "name": "Desktop", "command": null},
  {"id": "gs", "name": "Cube in gamescope", "command": "exec vkcube", "compositor": "gamescope"},
  {"id": "kw", "name": "Cube on KWin", "command": "exec vkcube", "stop_on_disconnect": true}]}
JSON
HP= SAVED_CHECK=0
# Custom modes KWin keeps in its one saved entry for all virtual monitors.
saved_modes() {
    python3 -c '
import json, os, sys
d = json.load(open(os.path.join(sys.argv[1], "kwinoutputconfig.json")))
print(sum(len(o.get("customModes") or []) for sec in d if sec.get("name") == "outputs"
          for o in sec["data"] if o.get("connectorName", "").startswith("Virtual-streetlight")))' "${SL_CONFIG:-$HOME/.config}"
}
games() { pgrep -f '^gamescope |^vkcube' | sort || true; }
before=$(games)
cleanup() {
    [[ -n $HP ]] && { kill "$HP" 2>/dev/null || true; wait "$HP" 2>/dev/null || true; }
    # Only games this test started.
    for p in $(comm -13 <(echo "$before") <(games) | grep . || true); do kill "$p" 2>/dev/null || true; done
    if [[ $SAVED_CHECK == 1 ]] && [[ $(saved_modes) -gt 0 ]]; then
        echo "WARNING: KWin still has a custom mode saved for virtual monitors. The next stream from a"
        echo "GAME-3 host removes it; until then, older hosts make new monitors at the wrong size."
    fi
}
trap cleanup EXIT
fail() { echo "FAIL: $*"; echo "load average: $(cut -d" " -f1-3 /proc/loadavg)"; echo "Artifacts: $S"; exit 1; }
echo "Artifacts: $S"
echo "load average at start: $(cut -d" " -f1-3 /proc/loadavg) on $(nproc) threads"

serve() {
    rm -f "$XDG_RUNTIME_DIR/streetlight/token"
    timeout $(( ${SOAK:-0} + 560 )) ./target/release/streetlight-host serve >> "$S/host.log" 2>&1 & HP=$!
    for _ in {1..150}; do [[ -f "$XDG_RUNTIME_DIR/streetlight/token" ]] && break; sleep .1; done
    TOKEN=$(cat "$XDG_RUNTIME_DIR/streetlight/token")
}
serve
V=(./target/release/streetlight-client 127.0.0.1 --windowed --no-input --no-audio)
timeout 40 "${V[@]}" --dump "$S/pair.hevc" --seconds 2 --size 1280x720 > "$S/pair.log" 2>&1 & CP=$!
for _ in {1..100}; do
    pin=$(sed -n 's/.*Pairing PIN: \([0-9]\{4\}\).*/\1/p' "$S/pair.log" | head -1)
    if [[ -n $pin ]] && ./target/release/streetlight-host pair "$pin" --control | grep -q 'PIN accepted'; then break; fi
    sleep .1
done
wait "$CP" || fail "pairing"
curl -sf -H "X-Streetlight-Token: $TOKEN" http://127.0.0.1:47990/api/status | python3 -c '
import json, sys, urllib.request
dev = json.load(sys.stdin)["clients"][0]
urllib.request.urlopen(urllib.request.Request("http://127.0.0.1:47990/api/clients/" + dev["fingerprint"], method="PUT",
    data=json.dumps({**dev["permissions"], "apps": True}).encode(), headers={"content-type": "application/json", "x-streetlight-token": sys.argv[1]}))' "$TOKEN"

# One stream of `app` at `fps` for `seconds`; prints a summary and fails on a short rate.
measure() {
    local app=$1 fps=$2 seconds=$3 out="$S/$1-$2.json"
    timeout $(( seconds + 30 )) "${V[@]}" --app "$app" --size 2560x1440 --fps "$fps" --decode-only \
        --seconds "$seconds" --report json > "$out" 2>"$S/$app-$fps.err" || true
    python3 - "$out" "$app" "$fps" <<'PY' || fail "$app at $fps fps"
import json, sys
path, app, fps = sys.argv[1], sys.argv[2], int(sys.argv[3])
lines = open(path).read().splitlines()
told = next((l.split()[1] for l in lines if l.startswith("stream:")), "?")
rows = [json.loads(l) for l in lines if l.startswith("{")][5:]  # past start-up
if not rows: print(f"{app} at {fps}: no stream ({told})"); sys.exit(1)
rates = [r["capture_fps"] for r in rows]
windows = [sum(rates[i:i + 10]) / 10 for i in range(max(1, len(rates) - 9))]
lost = rows[-1]["frames_lost"] - rows[0]["frames_lost"]
avg = lambda k: sum(r[k] for r in rows) / len(rows)
print(f"{app} at {fps}: told {told}, {avg('capture_fps'):.1f} fps on average, worst 10 s {min(windows):.1f}, "
      f"decode {avg('decode_ms'):.2f} ms, {avg('mbps'):.0f} Mbit/s, {lost} frames lost, {len(rows)} s")
sys.exit(0 if told == f"2560x1440@{fps}" and min(windows) >= 0.97 * fps and lost == 0 else 1)
PY
}

if [[ ${SOAK:-0} -gt 0 ]]; then
    measure "${APP:-kw}" "${RATE:-120}" "$SOAK"
    echo "PASS: 1440p at ${RATE:-120} fps for $SOAK s on ${APP:-kw}"
    exit 0
fi

for fps in ${RATES:-120 144 165}; do for app in gs kw; do measure "$app" "$fps" 15; done; done

# A crash leaves the custom mode saved in KWin; the next stream cleans it up.
SAVED_CHECK=1
timeout 40 "${V[@]}" --app kw --size 2560x1440 --fps 144 --decode-only --seconds 20 > "$S/crash.log" 2>&1 & CP=$!
sleep 6
# The host itself, not the `timeout` around it.
host=$(pgrep -P "$HP" -f 'streetlight-host serve' | head -1)
[[ -n $host ]] || fail "no host process under $HP"
kill -9 "$host"; wait "$HP" 2>/dev/null || true; HP=
wait "$CP" 2>/dev/null || true
for _ in {1..50}; do [[ $(saved_modes) -gt 0 ]] && break; sleep .1; done
[[ $(saved_modes) -gt 0 ]] || fail "the killed host left no custom mode behind, so cleanup isn't tested"
echo "ok   a host killed mid-stream left $(saved_modes) custom mode(s) in KWin's saved settings"
serve
timeout 30 "${V[@]}" --dump "$S/after.hevc" --seconds 3 --size 1280x720 --fps 60 > "$S/after.log" 2>&1 || true
grep -q '^stream: 1280x720@60' "$S/after.log" || fail "the next stream after the crash: $(tail -1 "$S/after.log")"
grep -q 'removing custom modes an earlier stream left' "$S/host.log" || fail "the host didn't say it removed the leftover"
echo "ok   the next stream removed it and got its own size"
[[ $(saved_modes) -eq 0 ]] || fail "KWin still has $(saved_modes) custom mode(s) saved for virtual monitors"
echo "ok   KWin's saved settings for virtual monitors hold no custom modes"
if grep -E ' (WARN|ERROR) streetlight' "$S/host.log" | grep -v 'connection lost'; then fail "host warnings"; fi
echo "PASS: 1440p at ${RATES:-120 144 165} fps through gamescope and KWin"
