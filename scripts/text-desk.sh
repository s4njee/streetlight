#!/usr/bin/env bash
# Typing any text (DESK-11), against `streetlight-host serve`: a viewer types accents, Japanese,
# emoji and corrections into dialogs on a hidden KWin, which print what they got. The host listens in
# a private network namespace, beside an installed one. Takes about half a minute. Needs KWin 6.8
# with Xwayland, kdialog, zenity, a GPU, a release build of the host and of the text_probe example.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_TEXT_STAGE:-} ]]; then
    N=$(mktemp -d /tmp/slt.XXXX)
    S=$(mktemp -d /tmp/streetlight-text.XXXXXXXX)
    trap 'rm -rf "$N"' EXIT
    mkdir -m700 "$N/run" "$N/config"
    echo "Artifacts: $S"
    export SL_TEXT_STAGE=sealed SL_S="$S" PIPEWIRE_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
    env -u DISPLAY -u WAYLAND_DISPLAY XDG_RUNTIME_DIR="$N/run" XDG_CONFIG_HOME="$N/config" \
        timeout 100 unshare -rnm "$0" > "$S/kwin.log" 2>&1 || true
    cat "$S/result.log" 2>/dev/null || tail -20 "$S/kwin.log"
    grep -qx PASS "$S/result.log"
    exit
fi
if [[ $SL_TEXT_STAGE == sealed ]]; then
    # Its own X11 sockets, so the hidden KWin's Xwayland is apart from the desktop's
    mount -t tmpfs -o mode=1777 none /tmp/.X11-unix
    SL_TEXT_STAGE=inside QT_QPA_PLATFORM=wayland KWIN_WAYLAND_NO_PERMISSION_CHECKS=1 \
        dbus-run-session -- kwin_wayland --virtual --xwayland --socket sl-text --width 1280 --height 720 \
        --no-lockscreen --no-kactivities --exit-with-session "$PWD/scripts/text-desk.sh"
    exit
fi

S=$SL_S
exec > "$S/result.log" 2> "$S/script.log"
ip link set lo up
export RUST_LOG=info NO_COLOR=1
HP= VP= DP=
trap 'kill $VP $DP $HP 2>/dev/null || true' EXIT
ok=1
check() { if [[ $1 == "$2" ]]; then echo "ok   $3"; else echo "FAIL $3: got '$1', not '$2'"; ok=0; fi; }
probe() { timeout 20 ./target/release/examples/text_probe 127.0.0.1 "$S/viewer" "$@"; }
# program, what it should get, what this checks, then what the viewer types
dialog() {
    local program=$1 want=$2 what=$3; shift 3
    $program > "$S/dialog.txt" & DP=$!
    sleep 2.5
    probe "$@" >&2 || true
    for _ in {1..30}; do kill -0 "$DP" 2>/dev/null || break; sleep .1; done
    kill "$DP" 2>/dev/null || true
    wait "$DP" 2>/dev/null || true; DP=
    check "$(cat "$S/dialog.txt")" "$want" "$what"
}

XDG_CONFIG_HOME="$S/config" timeout 90 ./target/release/streetlight-host serve > "$S/host.log" 2>&1 & HP=$!
for _ in {1..100}; do [[ -f "$XDG_RUNTIME_DIR/streetlight/token" ]] && break; sleep .1; done
probe > "$S/pair.log" 2>&1 & VP=$!
for _ in {1..100}; do
    pin=$(sed -n 's/.*Pairing PIN: \([0-9]\{4\}\).*/\1/p' "$S/pair.log" | head -1)
    if [[ -n $pin ]] && ./target/release/streetlight-host pair "$pin" --control | grep -q 'PIN accepted'; then break; fi
    sleep .1
done
wait "$VP" || true; VP=
python3 - "$(cat "$XDG_RUNTIME_DIR/streetlight/token")" <<'PY'
import json, sys, urllib.request
head = {"content-type": "application/json", "x-streetlight-token": sys.argv[1]}
url = "http://127.0.0.1:47990/api/"
status = json.load(urllib.request.urlopen(urllib.request.Request(url + "status", headers=head)))
device = (status.get("clients") or status.get("devices"))[0]
urllib.request.urlopen(urllib.request.Request(url + "clients/" + device["fingerprint"], method="PUT", headers=head,
    data=json.dumps({**device["permissions"], "control": True}).encode()))
PY

text='Grüße, 日本語 и 👍🏽 €5'
dialog "kdialog --inputbox T" "$text" "a Qt program gets accents, Japanese, Cyrillic and emoji" "$text\n"
dialog "env GDK_BACKEND=wayland zenity --entry" "$text" "and a GTK one" "$text\n"
dialog "kdialog --inputbox T" "the 한" "a keyboard's corrections replace the word being typed" t te teh "the " "the 하" "the 한" "the 한\n"
dialog "env QT_QPA_PLATFORM=xcb kdialog --inputbox T" "Hello, X11!" "an X11 program gets what the PC's keyboard has" "Hello, X11!\n"
dialog "kdialog --inputbox T" "$text" "a phone's trackpad screen types with no picture (DESK-14)" --no-picture "$text\n"
if (( ok )); then echo PASS; else echo FAIL; fi
