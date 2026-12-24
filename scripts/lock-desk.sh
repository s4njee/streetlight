#!/usr/bin/env bash
# Unlocking a locked PC from a viewer (DESK-13). All of it runs in a hidden KWin, whose lock screen
# checks a password made up here: the namespace has its own /etc/pam.d, so no try ever reaches the
# real account or counts against it.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_LOCK_STAGE:-} ]]; then
    N=$(mktemp -d /tmp/sll.XXXX)
    S=$(mktemp -d /tmp/streetlight-lock.XXXXXXXX)
    trap 'rm -rf "$N"' EXIT
    mkdir -m700 "$N/run" "$N/config"
    echo "Artifacts: $S"
    export SL_LOCK_STAGE=sealed SL_S="$S"
    env -u DISPLAY -u WAYLAND_DISPLAY -u PULSE_SERVER XDG_RUNTIME_DIR="$N/run" PIPEWIRE_RUNTIME_DIR="/run/user/$(id -u)" \
        XDG_CONFIG_HOME="$N/config" XDG_STATE_HOME="$N/state" timeout 150 unshare -rnm "$0" > "$S/kwin.log" 2>&1 || true
    cat "$S/result.log" 2>/dev/null || tail -20 "$S/kwin.log"
    grep -qx PASS "$S/result.log"
    exit
fi
if [[ $SL_LOCK_STAGE == sealed ]]; then
    mount -t tmpfs none /etc/pam.d
    mount -t tmpfs none /run/faillock
    cat > "$SL_S/password.sh" <<PAM
#!/bin/bash
IFS= read -r -d '' got
if [[ \$got == 'Made-up 7?' ]]; then echo right; else echo wrong; fi >> "$SL_S/tries.log"
[[ \$got == 'Made-up 7?' ]]
PAM
    chmod +x "$SL_S/password.sh"
    for service in kde other; do
        printf 'auth required pam_exec.so expose_authtok quiet %s\naccount required pam_permit.so\n' "$SL_S/password.sh" > /etc/pam.d/$service
    done
    for service in kde-fingerprint kde-smartcard; do printf 'auth required pam_deny.so\n' > /etc/pam.d/$service; done
    SL_LOCK_STAGE=inside QT_QPA_PLATFORM=wayland KWIN_WAYLAND_NO_PERMISSION_CHECKS=1 \
        dbus-run-session -- kwin_wayland --virtual --socket sl-lock --width 1280 --height 720 \
        --no-kactivities --exit-with-session "$PWD/scripts/lock-desk.sh"
    exit
fi

S=$SL_S
exec > "$S/result.log" 2> "$S/script.log"
grep -q "$S/password.sh" /etc/pam.d/kde || { echo "FAIL the lock screen would check the real password"; exit 1; }
ip link set lo up
export RUST_LOG=info NO_COLOR=1
HP=
trap 'kill $HP 2>/dev/null || true' EXIT
ok=1
check() { if [[ $1 == "$2" ]]; then echo "ok   $3"; else echo "FAIL $3: got '$1', not '$2'"; ok=0; fi; }
has() { grep -q -- "$2" "$S/$1.log" && echo yes || { tail -3 "$S/$1.log" >&2; echo no; }; }
saver() { busctl --user call org.freedesktop.ScreenSaver /ScreenSaver org.freedesktop.ScreenSaver "$1"; }
active() { [[ $(saver GetActive) == "b true" ]] && echo locked || echo open; }
settle() { local now; for _ in $(seq "${2:-50}"); do now=$(active); [[ $now == "$1" ]] && break; sleep .1; done; echo "$now"; }
tries() { [[ -f $S/tries.log ]] && tr '\n' ' ' < "$S/tries.log"; true; }
host() {
    rm -f "$XDG_RUNTIME_DIR/streetlight/token"
    XDG_CONFIG_HOME="$S/config" ./target/release/streetlight-host serve >> "$S/host.log" 2>&1 & HP=$!
    for _ in {1..200}; do [[ -f "$XDG_RUNTIME_DIR/streetlight/token" ]] && return; sleep .1; done
    echo "FAIL the host did not start"; exit 1
}
probe() { local log=$1; shift; timeout 60 ./target/release/examples/lock_probe 127.0.0.1 "$S/viewer" "$@" > "$S/$log.log" 2>&1; }
api() { # method, path, JSON made by a Python expression from what the path's page has now
    python3 - "$(cat "$XDG_RUNTIME_DIR/streetlight/token")" "$@" <<'PY'
import json, sys, urllib.request
token, what, change = sys.argv[1:4]
def call(path, method="GET", body=None):
    request = urllib.request.Request("http://127.0.0.1:47990/api/" + path, method=method, data=body and json.dumps(body).encode(),
        headers={"content-type": "application/json", "x-streetlight-token": token})
    return urllib.request.urlopen(request).read()
if what == "device":
    device = json.loads(call("status"))["clients"][0]
    call("clients/" + device["fingerprint"], "PUT", {**device["permissions"], "unlock": device["unlock"], **json.loads(change)})
else:
    call("settings", "PUT", {**json.loads(call("settings")), **json.loads(change)})
PY
}

# Plasma's own setting doesn't lock this one, so the host must before it lets anyone in.
mkdir -p "$S/config/streetlight"
echo '{"start_locked": true}' > "$S/config/streetlight/settings.json"
check "$(settle open)" open "the desktop starts open, as one that signs in by itself does"
host
check "$(active)" locked "with Start locked on, the host locks it before it listens"
probe pair & VP=$!
for _ in {1..100}; do
    pin=$(sed -n 's/.*Pairing PIN: \([0-9]\{4\}\).*/\1/p' "$S/pair.log" | head -1)
    if [[ -n $pin ]] && ./target/release/streetlight-host pair "$pin" --control | grep -q 'PIN accepted'; then break; fi
    sleep .1
done
wait $VP || true
probe refused wait=1 || true
check "$(has refused 'Connect while locked')" yes "a device without the right can't connect"

api device '{"unlock": true}'
probe wrong wait=1.5 key=1 key=125 'type=nope\n' wait=5 || true
check "$(has wrong 'wait: [1-9][0-9]* frames; The PC is locked. Type its password')" yes "one with it sees the lock screen"
check "$(tries)" "wrong " "a wrong password reaches PAM"
check "$(active)" locked "and the PC stays locked"
probe right 'type=Made-up 7?\n' wait=4 'type=x' || true
check "$(tries)" "wrong right " "the right one does too, at once after connecting"
check "$(has right 'wait: .*The PC is open')" yes "and opens the PC"
check "$(settle locked 150)" locked "which locks again when the device has left"

probe twice 'type=no\n' wait=5 'type=no\n' wait=1 'type=Made-up 7?\n' wait=4 || true
check "$(tries)" "wrong right wrong wrong " "after two wrong ones, the right one isn't tried"
check "$(has twice "wait: .*can't try again for 15 minutes")" yes "and the viewer is told"
check "$(active)" locked "and the PC stays locked"
kill $HP; wait $HP 2>/dev/null || true
host

# Killed while a viewer has it open: the next host locks it. This one starts with its tries unused.
timeout 60 ./target/release/examples/lock_probe 127.0.0.1 "$S/viewer" 'type=Made-up 7?\n' wait=20 > "$S/killed.log" 2>&1 & VP=$!
check "$(settle open 100)" open "a viewer opens the PC"
sleep .5
kill -KILL $HP; wait $HP 2>/dev/null || true
kill $VP 2>/dev/null || true; wait $VP 2>/dev/null || true
check "$(active)" open "the host is killed with the PC open"
host
check "$(active)" locked "and locks it as it starts again"

# The right taken away pauses the picture at once.
timeout 60 ./target/release/examples/lock_probe 127.0.0.1 "$S/viewer" wait=2 wait=4 > "$S/paused.log" 2>&1 & VP=$!
for _ in {1..80}; do grep -q '^wait' "$S/paused.log" && break; sleep .1; done
api device '{"unlock": false}'
wait $VP || true
check "$(tail -1 "$S/paused.log" | grep -c 'someone unlocks it')" 1 "without the right, the stream pauses"
check "$(grep -c 'Made-up' "$S/host.log")" 0 "the host's log has no password"
api settings '{"start_locked": false}'
check "$(XDG_CONFIG_HOME="$S/config" kreadconfig6 --file kscreenlockerrc --group Daemon --key LockOnStart)" false "the page's setting changes Plasma's"
if (( ok )); then echo PASS; else echo FAIL; fi
