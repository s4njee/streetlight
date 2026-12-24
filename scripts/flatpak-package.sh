#!/usr/bin/env bash
# Build the Linux viewer's Flatpak from this checkout's HEAD in a container and start it there once.
# Changes nothing on this computer. Needs Docker, and a privileged container: Flatpak makes sandboxes.
#   scripts/flatpak-package.sh [folder]     the bundle lands in target/flatpak, or the folder given
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p "${1:-target/flatpak}"
OUT=$(cd "${1:-target/flatpak}" && pwd)
IMAGE=${IMAGE:-ghcr.io/flathub-infra/flatpak-github-actions:freedesktop-25.08}
JOBS=${JOBS:-$(getconf _NPROCESSORS_ONLN)}
[ -z "$(git status --porcelain)" ] || echo "note: uncommitted changes are not in the package"
W=$(mktemp -d "$PWD/target/flatpak-work.XXXXXX")
trap 'rm -rf "$W"' EXIT
mkdir "$W/src" "$W/out"
git archive HEAD | tar x -C "$W/src"
cat > "$W/build.sh" <<'SH'
set -euo pipefail
export CARGO_BUILD_JOBS=$JOBS
cp -r /work/src /build && cd /build
flatpak remote-add --user --if-not-exists flathub https://flathub.org/repo/flathub.flatpakrepo
flatpak-builder --disable-rofiles-fuse --install-deps-from=flathub --install --user --force-clean --repo=/repo --jobs="$JOBS" \
  /app-build packaging/flatpak/dev.streetlight.Client.yml > /tmp/build.log 2>&1 || { tail -60 /tmp/build.log; exit 1; }
flatpak run --user --command=sh dev.streetlight.Client -c 'ldd /app/bin/streetlight-client | grep "not found"; streetlight-client --help 2>&1 | grep -i usage'
flatpak run --user --command=sh dev.streetlight.Client -c 'ls /usr/lib/*/libva.so.2 /usr/lib/*/libva-drm.so.2'
flatpak build-bundle /repo /out/streetlight-client.flatpak dev.streetlight.Client --runtime-repo=https://flathub.org/repo/flathub.flatpakrepo
SH
docker run --rm --privileged --cpus "$JOBS" -e JOBS="$JOBS" -v "$W:/work:ro" -v "$W/out:/out" "$IMAGE" dbus-run-session bash /work/build.sh
cp "$W/out/streetlight-client.flatpak" "$OUT/"
echo "PASS: Flatpak built and started in a container: $OUT"
