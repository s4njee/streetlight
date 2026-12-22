#!/usr/bin/env bash
# The privacy screen (DESK-8) and the PC's way out of it, against `streetlight-host serve`. All of
# it runs in a hidden KWin of two outputs with a D-Bus of its own, which stand in for the PC and its
# monitors, so the real ones never go dark and the real session is never locked. The host listens in
# a private network namespace, beside an installed one. Takes about a minute. Needs kwin_wayland,
# kscreen-doctor, a GPU, and release builds of the host and the viewer.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_PRIVACY_STAGE:-} ]]; then
    N=$(mktemp -d /tmp/slp.XXXX)
    S=$(mktemp -d /tmp/streetlight-privacy.XXXXXXXX)
    trap 'rm -rf "$N"' EXIT
    mkdir -m700 "$N/run" "$N/config"
    echo "Artifacts: $S"
    export SL_PRIVACY_STAGE=inside SL_S="$S" SL_PIPEWIRE="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
    env -u DISPLAY -u WAYLAND_DISPLAY XDG_RUNTIME_DIR="$N/run" XDG_CONFIG_HOME="$N/config" QT_QPA_PLATFORM=wayland \
        KWIN_WAYLAND_NO_PERMISSION_CHECKS=1 PIPEWIRE_RUNTIME_DIR="$SL_PIPEWIRE" \
        timeout 150 unshare -rn dbus-run-session -- kwin_wayland --virtual --socket sl-privacy --output-count 2 --width 1280 --height 720 \
        --no-kactivities --exit-with-session "$PWD/scripts/privacy-desk.sh" > "$S/kwin.log" 2>&1 || true
    cat "$S/result.log" 2>/dev/null || tail -20 "$S/kwin.log"
    grep -qx PASS "$S/result.log"
    exit
fi

S=$SL_S
exec > "$S/result.log" 2> "$S/script.log"
ip link set lo up
export RUST_LOG=info NO_COLOR=1
HP= VP=
trap 'kill $VP $HP 2>/dev/null || true' EXIT
ok=1
check() { if [[ $1 == "$2" ]]; then echo "ok   $3"; else echo "FAIL $3: got '$1', not '$2'"; ok=0; fi; }
# The PC's own monitors that are on
own() {
    timeout 10 kscreen-doctor -j | python3 -c '
import json, sys
print(sum(o.get("enabled", True) and "streetlight" not in o["name"] for o in json.load(sys.stdin)["outputs"]))'
}
settle() { local n; for _ in {1..60}; do n=$(own); [[ $n == "$1" ]] && break; sleep .1; done; echo "$n"; }
host() {
    rm -f "$XDG_RUNTIME_DIR/streetlight/token"
    XDG_CONFIG_HOME="$S/config" timeout 120 ./target/release/streetlight-host serve >> "$S/host.log" 2>&1 & HP=$!
    for _ in {1..100}; do [[ -f "$XDG_RUNTIME_DIR/streetlight/token" ]] && return; sleep .1; done
    echo "FAIL the host did not start"; exit 1
}
viewer() { # log, options
    local log=$1; shift
    env XDG_CONFIG_HOME="$S/viewer" SL_CLIENT_NAME=Desk timeout 30 ./target/release/streetlight-client 127.0.0.1 \
        --no-input --no-audio --dump /dev/null --size 1280x720 "$@" > "$S/$log.log" 2>&1 & VP=$!
}
finished() { local status=0; wait "$VP" || status=$?; VP=; return "$status"; }
said() { grep -q "$2" "$S/$1.log" && echo yes || { tail -2 "$S/$1.log" >&2; echo no; }; }
streaming() { for _ in {1..100}; do grep -q '^fps' "$S/$1.log" && return; sleep .1; done; }

host
check "$(own)" 2 "the PC starts with its two monitors on"
viewer pair --seconds 1
for _ in {1..100}; do
    pin=$(sed -n 's/.*Pairing PIN: \([0-9]\{4\}\).*/\1/p' "$S/pair.log" | head -1)
    if [[ -n $pin ]] && ./target/release/streetlight-host pair "$pin" | grep -q 'PIN accepted'; then break; fi
    sleep .1
done
finished || true

viewer refused --privacy blank --seconds 2
finished || true
check "$(said refused 'not allowed to use the privacy screen')" yes "a device without the right is refused"
check "$(own)" 2 "and the monitors stay on"
python3 - "$(cat "$XDG_RUNTIME_DIR/streetlight/token")" <<'PY'
import json, sys, urllib.request
head = {"content-type": "application/json", "x-streetlight-token": sys.argv[1]}
url = "http://127.0.0.1:47990/api/"
status = json.load(urllib.request.urlopen(urllib.request.Request(url + "status", headers=head)))
device = (status.get("clients") or status.get("devices"))[0]
urllib.request.urlopen(urllib.request.Request(url + "clients/" + device["fingerprint"], method="PUT", headers=head,
    data=json.dumps({**device["permissions"], "curtain": True}).encode()))
PY

viewer blank --privacy blank --seconds 5
streaming blank
check "$(settle 0)" 0 "the PC's monitors go dark during the stream"
finished || true
check "$(said blank '^stream: 1280x720')" yes "the viewer gets its picture"
check "$(settle 2)" 2 "they come back when the stream ends"

viewer crash --privacy blank --seconds 20
streaming crash
check "$(settle 0)" 0 "dark again for a second stream"
pkill -KILL -P "$HP" || true; wait "$HP" 2>/dev/null || true
check "$(settle 2)" 2 "they come back when the host is killed"
kill "$VP" 2>/dev/null || true; finished || true
host
check "$(settle 2)" 2 "and are on after it starts again"

viewer escape --privacy blank --seconds 20
streaming escape
check "$(settle 0)" 0 "dark for a third stream"
busctl --user call org.kde.kglobalaccel /component/streetlight_host org.kde.kglobalaccel.Component invokeShortcut s end-privacy-screen >&2
check "$(settle 2)" 2 "the PC's shortcut brings them back"
check "$(busctl --user call org.freedesktop.ScreenSaver /ScreenSaver org.freedesktop.ScreenSaver GetActive)" "b true" "with the PC locked"
finished || true
check "$(said escape 'ended at the PC')" yes "the viewer is told why its stream ended"
viewer again --privacy blank --seconds 2
finished || true
check "$(said again 'someone at the PC ended')" yes "it can't start another at once"
check "$(own)" 2 "and the monitors stay on"
if (( ok )); then echo PASS; else echo FAIL; fi
