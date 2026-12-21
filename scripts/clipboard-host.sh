#!/usr/bin/env bash
# The KDE host's clipboard against an invisible nested KWin, never the desktop's: plain text, and
# formatted text and pictures (DESK-3), as other apps see them. Runs the ignored tests in
# crates/host/src/clipboard.rs. Needs kwin_wayland, dbus-run-session and wl-clipboard 2.3 or later.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build -q -p streetlight-host --lib --tests
N=$(mktemp -d /dev/shm/streetlight-clipboard-XXXXXX)
mkdir -m700 "$N/run"
trap 'rm -rf "$N"' EXIT
cat > "$N/tests.sh" <<SH
#!/usr/bin/env bash
cd "$PWD"
exec timeout 120 cargo test -q -p streetlight-host --lib -- --ignored --test-threads 1 isolated_wayland_clipboard isolated_rich_clipboard > "$N/tests.log" 2>&1
SH
chmod +x "$N/tests.sh"
env -u DISPLAY -u WAYLAND_DISPLAY XDG_RUNTIME_DIR="$N/run" QT_QPA_PLATFORM=wayland \
    timeout 150 dbus-run-session -- kwin_wayland --virtual --socket streetlight-clipboard-test --width 800 --height 600 \
    --no-lockscreen --no-global-shortcuts --no-kactivities --exit-with-session "$N/tests.sh" > "$N/kwin.log" 2>&1 || true
grep -E "^test |test result|panicked|assert" "$N/tests.log" || cat "$N/tests.log"
grep -q "test result: ok. 2 passed" "$N/tests.log"
echo "PASS: the host's clipboard, plain and rich, on a nested KWin"
