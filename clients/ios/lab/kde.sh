#!/usr/bin/env bash
# Real KWin/PipeWire capture with a private compositor, pattern, and host trust.
# Run as the signed-in Linux user. Enter the viewer PIN on stdin to approve it.
set -euo pipefail
root=$(cd "$(dirname "$0")/../../.." && pwd)
if [[ ${1:-} != --isolated ]]; then
    if (( $# != 2 )); then printf 'Usage: %s CONTROL_PORT MEDIA_PORT\n' "$0" >&2; exit 2; fi
    for port in "$@"; do
        if [[ ! "$port" =~ ^[0-9]{4,5}$ ]] || (( 10#$port < 1024 || 10#$port > 65535 )); then
            printf 'Choose distinct alternate ports in 1024–65535.\n' >&2
            exit 2
        fi
    done
    if (( 10#$1 == 10#$2 )); then printf 'Ports must differ.\n' >&2; exit 2; fi
    target=${CARGO_TARGET_DIR:-"$root/target"}
    target=$(realpath -m "$target")
    host="$target/debug/examples/desktop_lab"
    CARGO_TARGET_DIR="$target" cargo build --manifest-path "$root/Cargo.toml" --locked -p streetlight-host --example desktop_lab
    scratch=$(mktemp -d "${TMPDIR:-/tmp}/sl-ios-kde.XXXXXXXX")
    printf 'KDE lab files: %s\n' "$scratch"
    ffmpeg -v error -f lavfi -i testsrc2=size=1280x720:rate=30 -t 8 \
        -c:v libx264 -threads 2 -preset ultrafast -pix_fmt yuv420p "$scratch/pattern.mp4"
    exec dbus-run-session -- bash "$root/clients/ios/lab/kde.sh" --isolated "$scratch" "$host" "$((10#$1))" "$((10#$2))"
fi

shift
scratch=$1
host=$2
shift 2
if [[ ! -f "$scratch/pattern.mp4" || ! -x "$host" ]]; then exit 2; fi

export XDG_RUNTIME_DIR="$scratch/run" XDG_CONFIG_HOME="$scratch/config" XDG_STATE_HOME="$scratch/state"
export WAYLAND_DISPLAY=wayland-ios-lab QT_QPA_PLATFORM=wayland
unset DISPLAY PIPEWIRE_REMOTE PIPEWIRE_RUNTIME_DIR
mkdir -m 700 "$XDG_RUNTIME_DIR" "$XDG_CONFIG_HOME" "$XDG_STATE_HOME"

children=()
cleanup() {
    if (( ${#children[@]} )); then kill "${children[@]}" 2>/dev/null || true; fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
pipewire >"$scratch/pipewire.log" 2>&1 &
children+=("$!")
kwin_wayland --virtual --socket "$WAYLAND_DISPLAY" --width 1280 --height 720 \
    --no-lockscreen --no-global-shortcuts --no-kactivities >"$scratch/kwin.log" 2>&1 &
children+=("$!")
ready=false
for _ in {1..50}; do
    if [[ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" && -S "$XDG_RUNTIME_DIR/pipewire-0" ]]; then
        ready=true
        break
    fi
    sleep 0.2
done
if ! "$ready"; then
    printf 'The isolated compositor or PipeWire socket did not start. Check %s.\n' "$scratch" >&2
    exit 1
fi
# Policy links the screencast stream without starting hardware monitors.
wireplumber -p policy >"$scratch/wireplumber.log" 2>&1 &
children+=("$!")
mpv --no-config --no-audio --really-quiet --fullscreen --loop-file=inf --vo=gpu --gpu-context=wayland \
    "$scratch/pattern.mp4" >"$scratch/mpv.log" 2>&1 &
children+=("$!")
"$host" "$@" 2>&1 | tee "$scratch/host.log"
