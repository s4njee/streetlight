#!/usr/bin/env bash
# Runs a command on a hidden desktop: a KWin without a monitor, with a D-Bus, a PipeWire and a
# private network of its own, so a check neither shows on the real desktop nor changes it, and runs
# beside an installed host. The output and the exit status are the command's.
#   scripts/hidden-desktop.sh [--seconds N] <command...>
# Needs kwin_wayland, PipeWire, WirePlumber and a GPU.
set -euo pipefail
cd "$(dirname "$0")/.."
case ${SL_HIDDEN_STAGE:-} in
    "")
        limit=150
        if [[ $1 == --seconds ]]; then limit=$2; shift 2; fi
        N=$(mktemp -d /tmp/slh.XXXX)
        trap 'rm -rf "$N"' EXIT
        mkdir -m700 "$N/run" "$N/config"
        export SL_HIDDEN_STAGE=sealed SL_HIDDEN="$N"
        env -u DISPLAY -u WAYLAND_DISPLAY -u PULSE_SERVER XDG_RUNTIME_DIR="$N/run" PIPEWIRE_RUNTIME_DIR="$N/run" \
            XDG_CONFIG_HOME="$N/config" XDG_STATE_HOME="$N/state" timeout "$limit" unshare -rnm "$0" "$@" > "$N/kwin.log" 2>&1 || true
        cat "$N/output" 2>/dev/null || tail -20 "$N/kwin.log"
        exit "$(cat "$N/status" 2>/dev/null || echo 124)" ;;
    sealed)
        mount -t tmpfs none /dev/snd
        ip link set lo up
        # An address like a network's, which the host gives to viewers
        ip link add sl0 type dummy && ip addr add 10.77.0.1/24 dev sl0 && ip link set sl0 up
        export DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent
        pipewire > "$SL_HIDDEN/pipewire.log" 2>&1 & PW=$!
        WP=
        trap 'kill $PW $WP 2>/dev/null || true' EXIT
        for _ in {1..50}; do [[ -S "$XDG_RUNTIME_DIR/pipewire-0" ]] && break; sleep .1; done
        wireplumber > "$SL_HIDDEN/wireplumber.log" 2>&1 & WP=$!
        # KWin starts a program, not a command with arguments.
        printf '%s\0' "$@" > "$SL_HIDDEN/command"
        env -u DBUS_SESSION_BUS_ADDRESS SL_HIDDEN_STAGE=inside QT_QPA_PLATFORM=wayland KWIN_WAYLAND_NO_PERMISSION_CHECKS=1 \
            dbus-run-session -- kwin_wayland --virtual --socket sl-hidden --width 1280 --height 720 \
            --no-kactivities --no-lockscreen --exit-with-session "$PWD/scripts/hidden-desktop.sh" ;;
    inside)
        mapfile -d '' -t command < "$SL_HIDDEN/command"
        status=0
        env -u SL_HIDDEN_STAGE "${command[@]}" > "$SL_HIDDEN/output" 2>&1 || status=$?
        echo "$status" > "$SL_HIDDEN/status" ;;
esac
